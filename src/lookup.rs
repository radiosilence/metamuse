//! Answers lookups from the store, and queues whatever is missing or old.
//!
//! A lookup never waits for a source unless it asked to. What is known is
//! returned at once with a status; expired data is served while its
//! replacement is fetched.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::model::{Candidate, Found, Kind, Query, Review, Similar, fold};
use crate::net;
use crate::sources::{Source, musicbrainz, previews};
use crate::store::changes::{self, Page, Position};
use crate::store::{
    self, BACKGROUND, Db, Entity, INTERACTIVE, Limits, Outcome, RESOLVE, SUPERSEDED, Work,
};

/// A request for more than this many things is a library being synced, and
/// gives way to somebody looking at a page.
const PAGE: usize = 8;
/// How soon to suggest asking again, whatever the queue.
const SOONEST: Duration = Duration::from_secs(1);
const LATEST: Duration = Duration::from_secs(60);
/// Between reads while waiting, since a busy queue changes many times a second.
const SETTLE: Duration = Duration::from_millis(100);
/// How often being asked for is written down.
const TOUCH_EVERY: i64 = 24 * 60 * 60 * 1000;

/// Things not seen before that one caller may add at once, and in an hour. A
/// large library fits in one or two, and MusicBrainz answers 3,600 an hour.
const ALLOWANCE: f64 = 5000.0;
const HOUR: f64 = 3600.0;
/// Allowances kept. Past it, whoever has used least of theirs is forgotten.
const MAX_CALLERS: usize = 10_000;

pub fn now() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// What a caller wants, once its words have been checked.
#[derive(Debug, Clone)]
pub enum Ask {
    Entity {
        kind: Kind,
        mbid: String,
    },
    Words(Query),
    /// Neither an id nor enough of a name to search for.
    Nothing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, async_graphql::Enum)]
pub enum LookupStatus {
    /// Every source has answered.
    Ready,
    /// Some have, and the rest are being asked.
    Partial,
    /// Nothing is known yet. Ask again after `retryAfterMs`.
    Pending,
    /// The name belongs, or may belong, to more than one. `candidates` lists
    /// those found, and is empty where there were too many to look through.
    Ambiguous,
    NotFound,
}

#[derive(Debug)]
pub struct Answer {
    pub status: LookupStatus,
    pub retry_after: Option<Duration>,
    pub found: Option<Known>,
    pub candidates: Vec<Candidate>,
    /// When the first part of this expires; `None` while it is incomplete.
    pub expires_at: Option<i64>,
}

/// Everything known about one thing, from every source.
#[derive(Debug)]
pub struct Known {
    pub mbid: String,
    pub name: String,
    pub all: Found,
    /// The sources that could not be asked and never have answered.
    pub unavailable: Vec<&'static str>,
}

/// Who is asking, as far as fairness needs to know.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Caller {
    pub address: IpAddr,
    /// Whether it may be told what others asked about.
    pub trusted: bool,
}

impl Caller {
    pub fn new(address: IpAddr, trusted: bool) -> Self {
        let address = match address.to_canonical() {
            // One household is often given a whole /56.
            IpAddr::V6(v6) => {
                let [a, b, c, d, ..] = v6.segments();
                IpAddr::V6(Ipv6Addr::new(a, b, c, d & 0xff00, 0, 0, 0, 0))
            }
            v4 => v4,
        };
        Self { address, trusted }
    }

    pub fn local() -> Self {
        Self {
            address: IpAddr::V6(Ipv6Addr::LOCALHOST),
            trusted: true,
        }
    }
}

pub struct Service {
    pub db: Db,
    pub sources: Arc<[Arc<dyn Source>]>,
    pub limits: Limits,
    /// Fires whenever something is queued or answered.
    pub changes: watch::Sender<()>,
    callers: Mutex<HashMap<Caller, Allowance>>,
}

struct Allowance {
    left: f64,
    at: Instant,
}

/// What the store holds for one ask.
enum Held {
    Entity(Option<Entity>),
    Ref(Option<store::Ref>, Option<Entity>),
    Nothing,
}

impl Service {
    pub fn new(db: Db, sources: Vec<Arc<dyn Source>>, limits: Limits) -> Arc<Self> {
        Arc::new(Self {
            db,
            sources: sources.into(),
            limits,
            changes: watch::Sender::new(()),
            callers: Mutex::default(),
        })
    }

    pub fn changed(&self) {
        self.changes.send_replace(());
    }

    /// Has what is known of these asked for again, which `lookup` then does.
    /// Each counts against the caller's allowance, as a new one would.
    pub async fn refresh(&self, asks: &[Ask], caller: Caller) -> anyhow::Result<()> {
        let asks = asks.to_vec();
        let held: Vec<Held> = self
            .db
            .run(move |c| asks.iter().map(|ask| read(c, ask)).collect())
            .await?;
        let mut work: Vec<Work> = held
            .iter()
            .flat_map(|held| {
                let (r, entity) = match held {
                    Held::Entity(entity) => (None, entity.as_ref()),
                    Held::Ref(r, entity) => (r.as_ref(), entity.as_ref()),
                    Held::Nothing => (None, None),
                };
                let r = r.map(|r| Work::RefreshRef(r.id));
                r.into_iter()
                    .chain(entity.map(|entity| Work::RefreshEntity(entity.id)))
            })
            .collect();
        self.allow(caller, &mut work);
        let (sources, limits, at) = (self.sources.clone(), self.limits, now());
        self.db
            .run(move |c| {
                let tx = store::write(c)?;
                store::queue(&tx, &work, &sources, INTERACTIVE, limits, at)?;
                tx.commit()
            })
            .await
    }

    /// Answers every ask, in order, waiting up to `wait` for the sources.
    pub async fn lookup(
        &self,
        asks: Vec<Ask>,
        caller: Caller,
        wait: Duration,
    ) -> anyhow::Result<Vec<Answer>> {
        let asks: Arc<[Ask]> = asks.into();
        let priority = if asks.len() > PAGE {
            BACKGROUND
        } else {
            INTERACTIVE
        };
        let deadline = Instant::now() + wait;
        let mut changes = self.changes.subscribe();
        loop {
            changes.mark_unchanged();
            let at = now();
            let reading = asks.clone();
            let held = self
                .db
                .run(move |c| {
                    // One snapshot, so an entity and its queue agree.
                    let tx = c.transaction()?;
                    reading.iter().map(|ask| read(&tx, ask)).collect()
                })
                .await?;

            let mut work: Vec<Work> = asks
                .iter()
                .zip::<&Vec<Held>>(&held)
                .flat_map(|(ask, held)| self.wanting(ask, held, priority, at))
                .collect();
            self.allow(caller, &mut work);
            if !work.is_empty() {
                let (sources, limits) = (self.sources.clone(), self.limits);
                self.db
                    .run(move |c| {
                        let tx = store::write(c)?;
                        store::queue(&tx, &work, &sources, priority, limits, at)?;
                        tx.commit()
                    })
                    .await?;
                self.changed();
            }

            let unfinished = held.iter().any(|h| self.unfinished(h, at));
            if !unfinished || Instant::now() + SETTLE >= deadline {
                let depths = if unfinished {
                    self.db.run(move |c| store::depths(c, priority)).await?
                } else {
                    Vec::new()
                };
                return Ok(held
                    .into_iter()
                    .map(|h| self.answer(h, &depths, at))
                    .collect());
            }
            tokio::time::sleep(SETTLE).await;
            // Whatever it says, what is known by the deadline is the answer.
            let _ = tokio::time::timeout_at(deadline - SETTLE, changes.changed()).await;
        }
    }

    /// What has changed since a position. `None` where that is not one of this
    /// database's.
    pub async fn changes(
        &self,
        after: Option<Position>,
        limit: usize,
    ) -> anyhow::Result<Option<Page>> {
        self.db
            .run(move |c| changes::since(&*c.transaction()?, after.as_ref(), limit))
            .await
    }

    fn applicable(&self, kind: Kind) -> impl Iterator<Item = &Arc<dyn Source>> {
        self.sources
            .iter()
            .filter(move |s| s.kinds().contains(&kind))
    }

    /// What has to be queued before this ask can be answered in full.
    fn wanting(&self, ask: &Ask, held: &Held, priority: i64, at: i64) -> Vec<Work> {
        let mut work = Vec::new();
        let (kind, entity) = match (ask, held) {
            (Ask::Entity { kind, mbid }, Held::Entity(None)) => {
                return vec![Work::NewEntity {
                    kind: *kind,
                    mbid: mbid.clone(),
                }];
            }
            (Ask::Words(query), Held::Ref(None, _)) => return vec![Work::NewRef(query.clone())],
            (Ask::Entity { kind, .. }, Held::Entity(Some(entity))) => (*kind, Some(entity)),
            (Ask::Words(query), Held::Ref(Some(r), entity)) => {
                let urgency = match r.outcome {
                    None | Some(Outcome::Failed) => priority,
                    Some(_) if r.expires_at == SUPERSEDED => priority,
                    Some(_) => BACKGROUND,
                };
                if r.expires_at <= at && r.job.is_none_or(|queued| queued > urgency) {
                    work.push(Work::Fetch {
                        source: RESOLVE,
                        target: r.id,
                        priority: urgency,
                    });
                }
                if r.asked_at + TOUCH_EVERY < at {
                    work.push(Work::TouchRef(r.id));
                }
                if r.outcome.is_some() && r.expires_at == SUPERSEDED && !r.awaited {
                    work.push(Work::AwaitRef(r.id));
                }
                (query.kind(), entity.as_ref())
            }
            _ => return work,
        };
        let Some(entity) = entity else {
            return work;
        };
        if entity.asked_at + TOUCH_EVERY < at {
            work.push(Work::TouchEntity(entity.id));
        }
        if !entity.awaited && self.outstanding(entity, at).next().is_some() {
            work.push(Work::AwaitEntity(entity.id));
        }
        for source in self.applicable(kind) {
            let fact = entity.facts.iter().find(|f| f.source == source.name());
            let urgency = match fact {
                None => priority,
                Some(fact) if fact.expires_at > at => continue,
                Some(fact) if fact.outcome == Outcome::Failed || fact.expires_at == SUPERSEDED => {
                    priority
                }
                // It has an answer to be going on with.
                Some(_) => BACKGROUND,
            };
            let queued = entity.jobs.iter().find(|(name, _)| name == source.name());
            if queued.is_none_or(|(_, queued)| *queued > urgency) {
                work.push(Work::Fetch {
                    source: source.name(),
                    target: entity.id,
                    priority: urgency,
                });
            }
        }
        work
    }

    /// Drops whatever would take a caller past its allowance of things to fetch.
    /// New ones are answered as pending, and queued when asked for again later.
    fn allow(&self, caller: Caller, work: &mut Vec<Work>) {
        let is_new = |w: &Work| {
            matches!(
                w,
                Work::NewEntity { .. }
                    | Work::NewRef(_)
                    | Work::RefreshEntity(_)
                    | Work::RefreshRef(_)
            )
        };
        if !work.iter().any(is_new) {
            return;
        }
        let at = Instant::now();
        let mut callers = self.callers.lock();
        if callers.len() >= MAX_CALLERS && !callers.contains_key(&caller) {
            // Whoever has been away an hour has a full allowance again anyway.
            callers.retain(|_, a| at.duration_since(a.at).as_secs_f64() < HOUR);
            let fullest = callers
                .iter()
                .max_by(|(_, a), (_, b)| a.left.total_cmp(&b.left));
            if callers.len() >= MAX_CALLERS
                && let Some(fullest) = fullest.map(|(caller, _)| *caller)
            {
                callers.remove(&fullest);
            }
        }
        let allowance = callers.entry(caller).or_insert(Allowance {
            left: ALLOWANCE,
            at,
        });
        let earned = at.duration_since(allowance.at).as_secs_f64() * ALLOWANCE / HOUR;
        allowance.left = (allowance.left + earned).min(ALLOWANCE);
        allowance.at = at;
        let mut new = 0;
        work.retain(|w| {
            if !is_new(w) {
                return true;
            }
            let allowed = allowance.left >= 1.0;
            if allowed {
                allowance.left -= 1.0;
                new += 1;
            }
            allowed
        });
        if !caller.trusted && new > 0 {
            let (address, left) = (caller.address, allowance.left as u32);
            tracing::info!(%address, new, left, "a stranger had new things looked up");
        }
    }

    /// Sources that have yet to answer about an entity, whose answer is to be
    /// replaced before it counts, or that could not be asked and may be again.
    fn outstanding<'a>(
        &'a self,
        entity: &'a Entity,
        at: i64,
    ) -> impl Iterator<Item = &'a Arc<dyn Source>> {
        self.applicable(entity.kind).filter(move |source| {
            let mut facts = entity.facts.iter();
            !facts.any(|f| f.source == source.name() && store::counts(f.outcome, f.expires_at, at))
        })
    }

    fn unfinished(&self, held: &Held, at: i64) -> bool {
        match held {
            Held::Nothing => false,
            Held::Entity(None) | Held::Ref(None, _) => true,
            Held::Ref(Some(r), _) if r.expires_at == SUPERSEDED => true,
            Held::Entity(Some(entity)) | Held::Ref(_, Some(entity)) => {
                self.outstanding(entity, at).next().is_some()
            }
            Held::Ref(Some(r), None) => match r.outcome {
                None => true,
                Some(Outcome::Failed) => r.job.is_some() || r.expires_at <= at,
                Some(_) => false,
            },
        }
    }

    fn answer(&self, held: Held, depths: &[(String, u32)], at: i64) -> Answer {
        let depth = |source: &str| {
            depths
                .iter()
                .find(|(name, _)| name == source)
                .map_or(0, |(_, depth)| *depth)
        };
        let plain = |status, retry_after| Answer {
            status,
            retry_after,
            found: None,
            candidates: Vec::new(),
            expires_at: None,
        };
        let resolved_in = net::interval(musicbrainz::HOST) * (depth(RESOLVE) + 1);
        let resolving = || {
            let retry_after = resolved_in.clamp(SOONEST, LATEST);
            plain(LookupStatus::Pending, Some(retry_after))
        };
        // The words may turn out to mean something else.
        let doubted = matches!(&held, Held::Ref(Some(r), _) if r.expires_at == SUPERSEDED);
        match held {
            Held::Nothing => plain(LookupStatus::NotFound, None),
            Held::Entity(None) | Held::Ref(None, _) => resolving(),
            Held::Ref(Some(r), None) => match r.outcome {
                Some(_) if r.expires_at == SUPERSEDED => resolving(),
                Some(Outcome::Ambiguous) => Answer {
                    candidates: r.candidates,
                    expires_at: Some(r.expires_at),
                    ..plain(LookupStatus::Ambiguous, None)
                },
                Some(Outcome::Missing) => Answer {
                    expires_at: Some(r.expires_at),
                    ..plain(LookupStatus::NotFound, None)
                },
                Some(Outcome::Failed) if r.job.is_none() && r.expires_at > at => {
                    plain(LookupStatus::Pending, Some(LATEST))
                }
                Some(Outcome::Found | Outcome::Failed) | None => resolving(),
            },
            Held::Entity(Some(mut entity)) | Held::Ref(_, Some(mut entity)) => {
                // Nobody renews what a source said that is no longer asked.
                entity
                    .facts
                    .retain(|f| self.sources.iter().any(|s| s.name() == f.source));
                // The soonest any of them could have something to add.
                let retry_after = self
                    .outstanding(&entity, at)
                    .map(|source| {
                        let rounds = depth(source.name()) / source.batch() as u32 + 1;
                        net::interval(source.host()) * rounds
                    })
                    .chain(doubted.then_some(resolved_in))
                    .min()
                    .map(|soonest| soonest.clamp(SOONEST, LATEST));
                let expires_at = entity.facts.iter().map(|f| f.expires_at).min();
                let failed = entity.facts.iter().any(|f| f.outcome == Outcome::Failed);
                let found = self.merge(entity);
                match (&found, retry_after) {
                    (Some(_), None) if expires_at.is_some() => Answer {
                        found,
                        // Stale data is on its way to being replaced.
                        expires_at: expires_at.map(|e| e.max(at)),
                        ..plain(LookupStatus::Ready, None)
                    },
                    (Some(_), _) => Answer {
                        found,
                        ..plain(LookupStatus::Partial, retry_after.or(Some(SOONEST)))
                    },
                    // Nothing has named it, but not everything could be asked.
                    (None, None) if failed => plain(LookupStatus::Pending, Some(LATEST)),
                    (None, None) if expires_at.is_some() => Answer {
                        expires_at,
                        ..plain(LookupStatus::NotFound, None)
                    },
                    (None, _) => plain(LookupStatus::Pending, retry_after.or(Some(SOONEST))),
                }
            }
        }
    }

    /// Every source's answer as one, in the registry's order. `None` until
    /// something has given it a name.
    fn merge(&self, mut entity: Entity) -> Option<Known> {
        let mut all = Found::default();
        let mut unavailable = Vec::new();
        for source in self.sources.iter() {
            let Some(fact) = entity.facts.iter_mut().find(|f| f.source == source.name()) else {
                continue;
            };
            // A failure is stored only where no answer is held.
            if fact.outcome == Outcome::Failed {
                unavailable.push(source.name());
            }
            let Some(found) = fact.found.take() else {
                continue;
            };
            all.name = all.name.or(found.name);
            all.disambiguation = all.disambiguation.or(found.disambiguation);
            if all.artists.is_empty() {
                all.artists = found.artists;
            }
            for genre in found.genres {
                // `post-rock` and `Post Rock`.
                if !all.genres.iter().any(|held| fold(held) == fold(&genre)) {
                    all.genres.push(genre);
                }
            }
            all.texts.extend(found.texts);
            for image in found.images {
                // Two sources can lead to one file.
                if !all.images.iter().any(|held| held.url == image.url) {
                    all.images.push(image);
                }
            }
            all.motion.extend(found.motion);
            all.reviews.extend(found.reviews);
            all.excerpts.extend(found.excerpts);
            all.controversies.extend(found.controversies);
            all.links.extend(found.links);
            for artist in found.similar {
                let known = |held: &Similar| {
                    fold(&held.name) == fold(&artist.name)
                        && (held.mbid.is_none()
                            || artist.mbid.is_none()
                            || held.mbid == artist.mbid)
                };
                if !all.similar.iter().any(known) {
                    all.similar.push(artist);
                }
            }
        }
        for excerpt in all.excerpts.drain(..) {
            let of_it = |r: &&mut Review| previews::is_same_page(&r.url, &excerpt.url);
            for review in all.reviews.iter_mut().filter(of_it) {
                review.excerpt.get_or_insert_with(|| excerpt.text.clone());
            }
        }
        // The others stand in for an article.
        if all.texts.iter().any(|text| text.source == "Wikipedia") {
            all.texts.retain(|text| text.source == "Wikipedia");
        }
        let name = all.name.take().or(entity.name)?;
        Some(Known {
            mbid: entity.mbid,
            name,
            all,
            unavailable,
        })
    }
}

fn read(conn: &rusqlite::Connection, ask: &Ask) -> rusqlite::Result<Held> {
    Ok(match ask {
        Ask::Nothing => Held::Nothing,
        Ask::Entity { kind, mbid } => Held::Entity(store::entity(conn, *kind, mbid)?),
        Ask::Words(query) => {
            let r = store::reference(conn, &query.key())?;
            let entity = match r.as_ref().and_then(|r| r.entity_id) {
                Some(id) => store::entity_by_id(conn, id)?,
                None => None,
            };
            Held::Ref(r, entity)
        }
    })
}

#[cfg(test)]
pub mod tests;
