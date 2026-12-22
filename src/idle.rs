//! What a source's worker does while nobody asks: brings what people asked
//! about lately up to date, then fetches the other records of those artists.
//!
//! None of it is queued. What to do next is read from what is stored, so it
//! comes after whatever is queued, is counted in no estimate, and leaves
//! nothing to recover after a restart.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;

use crate::lookup::{Service, now};
use crate::model::{Candidate, Found};
use crate::net::{FetchError, Net, QUIET, idle_pause};
use crate::sources::{Source, musicbrainz};
use crate::store::{self, RESOLVE};
use crate::worker;

/// Rounds of requests chosen at one look, which reads the whole table where
/// most of it is up to date.
const LOOK_FOR: usize = 100;
/// After finding nothing to do, before looking again at the soonest, which is
/// when something has changed.
const LOOK_AGAIN: Duration = if cfg!(test) {
    Duration::from_millis(20)
} else {
    Duration::from_secs(60)
};
/// As `LOOK_AGAIN`, where nothing has. Answers expire all the same.
const LOOK_ANYWAY: Duration = Duration::from_secs(10 * 60);
/// Between one round and the next. Many need no request, and would otherwise
/// keep the database busy.
const BREATH: Duration = Duration::from_millis(50);
/// How long something its source refused to answer about is passed over, so
/// that one it always refuses does not hold up the rest.
const PASS_OVER: i64 = 6 * 60 * 60 * 1000;
const HOUR: Duration = Duration::from_secs(60 * 60);

pub struct Idle {
    net: Arc<Net>,
    source: Arc<dyn Source>,
    /// Of every source on the same host.
    queues: Arc<[&'static str]>,
    /// Chosen at the last look, and when that was.
    chosen: VecDeque<i64>,
    looked_at: i64,
    /// What was refused, and until when it is passed over.
    refused: Vec<(i64, i64)>,
    /// Rounds in a row that came to nothing for another reason, and when to try
    /// the next. `net` slows down only for a host that says it is busy.
    failed: u32,
    resume_at: Instant,
    log: Log,
}

enum Asked {
    Facts(Vec<i64>, Result<Vec<Option<Found>>, FetchError>),
    /// An artist's other records.
    Records(i64, Result<Vec<Candidate>, FetchError>),
}

impl Idle {
    /// `None` where idle work is switched off.
    pub fn new(service: &Service, source: &Arc<dyn Source>, net: &Net) -> Option<Self> {
        let host = source.host();
        let sharing = service.sources.iter().filter(|s| s.host() == host);
        let resolver = (host == musicbrainz::HOST).then_some(RESOLVE);
        Some(Self {
            net: Arc::new(net.idle(host)?),
            source: source.clone(),
            queues: sharing.map(|s| s.name()).chain(resolver).collect(),
            chosen: VecDeque::new(),
            looked_at: 0,
            refused: Vec::new(),
            failed: 0,
            resume_at: Instant::now(),
            log: Log::new(source.name()),
        })
    }

    /// The source answered somebody.
    pub fn was_busy(&mut self) {
        self.log.busy = true;
    }

    /// Asks one thing that nobody asked for, or waits until there may be one,
    /// and drops either as soon as anything is queued for the host. `false`, at
    /// once, where something is already.
    pub async fn work(
        &mut self,
        service: &Service,
        changes: &mut watch::Receiver<()>,
    ) -> anyhow::Result<bool> {
        self.log.hourly();
        let queues = self.queues.clone();
        if queued(service, &queues).await? {
            return Ok(false);
        }
        let asked = tokio::select! {
            biased;
            wanted = wanted(service, &queues, changes) => return wanted.map(|()| true),
            asked = self.ask(service) => asked?,
        };
        let (at, name) = (now(), self.source.name());
        match asked {
            None => return Ok(true),
            Some(Asked::Facts(targets, Ok(answers))) => {
                self.log.stored += targets.len();
                worker::store(service, &self.source, targets, answers).await?;
            }
            Some(Asked::Records(artist, Ok(records))) => {
                self.log.stored += 1;
                listed(service, artist, Some(records)).await?;
            }
            Some(Asked::Facts(targets, Err(error))) if error.is_transient() => {
                tracing::debug!(source = name, %error, "refused while idle");
                let until = at + PASS_OVER;
                self.refused.extend(targets.into_iter().map(|t| (t, until)));
                return Ok(true);
            }
            Some(Asked::Records(artist, Err(error))) if error.is_transient() => {
                tracing::debug!(source = name, %error, "refused while idle");
                self.refused.push((artist, at + PASS_OVER));
                return Ok(true);
            }
            Some(Asked::Facts(targets, Err(error))) => {
                self.slow_down();
                worker::failed(service, name, targets, &error).await?;
            }
            Some(Asked::Records(artist, Err(error))) => {
                self.slow_down();
                tracing::warn!(source = name, %error, "an artist's records could not be read");
                listed(service, artist, None).await?;
            }
        }
        service.changed();
        Ok(true)
    }

    /// A source that rejects one thing may take the next. One that rejects
    /// everything, as Discogs does without a good token, is asked ever less.
    fn slow_down(&mut self) {
        self.failed += 1;
        if self.failed > 1 {
            self.resume_at = Instant::now() + idle_pause(self.failed - 1);
        }
    }

    async fn ask(&mut self, service: &Service) -> anyhow::Result<Option<Asked>> {
        tokio::time::sleep(BREATH).await;
        tokio::time::sleep_until(self.resume_at).await;
        self.net.spare(self.source.host()).await;
        // From before looking, so that nothing answered meanwhile is missed.
        let mut changes = service.changes.subscribe();
        let at = now();
        self.refused.retain(|(_, until)| *until > at);
        if self.chosen.is_empty() {
            self.look(service, at).await?;
        }
        let answered = self.net.answered();
        let asked = if self.chosen.is_empty() {
            let Some((artist, mbid)) = self.unlisted(service, at).await? else {
                tokio::time::sleep(LOOK_AGAIN).await;
                let _ = tokio::time::timeout(LOOK_ANYWAY, changes.changed()).await;
                return Ok(None);
            };
            self.log.begins();
            let net = self.net.clone();
            let records =
                worker::guarded(async move { musicbrainz::records(&net, &mbid).await }).await;
            Asked::Records(artist, records)
        } else {
            let round = self.source.batch().min(self.chosen.len());
            let targets: Vec<i64> = self.chosen.iter().take(round).copied().collect();
            let (source, since) = (self.source.clone(), self.looked_at);
            let subjects = service
                .db
                .run(move |c| store::still_unanswered(c, &*source, &targets, since))
                .await?;
            let (targets, subjects): (Vec<i64>, Vec<_>) = subjects.into_iter().unzip();
            if targets.is_empty() {
                self.chosen.drain(..round);
                return Ok(None);
            }
            self.log.begins();
            let (net, source) = (self.net.clone(), self.source.clone());
            let answers = worker::guarded(async move { source.fetch(&net, &subjects).await }).await;
            // Kept until it is answered, since any of this may be dropped.
            if !matches!(answers, Err(FetchError::GaveWay { .. })) {
                self.chosen.drain(..round);
            }
            Asked::Facts(targets, answers)
        };
        if let Asked::Facts(_, Err(FetchError::GaveWay { .. }))
        | Asked::Records(_, Err(FetchError::GaveWay { .. })) = asked
        {
            tokio::time::sleep(QUIET).await;
            return Ok(None);
        }
        // Many answers need no request, or only one to another host.
        if matches!(asked, Asked::Facts(_, Ok(_)) | Asked::Records(_, Ok(_)))
            && self.net.answered() > answered
        {
            self.failed = 0;
        }
        Ok(Some(asked))
    }

    /// Chooses what to ask about next.
    async fn look(&mut self, service: &Service, at: i64) -> anyhow::Result<()> {
        let (source, except) = (self.source.clone(), self.passed_over());
        let limit = LOOK_FOR * source.batch();
        let found = service
            .db
            .run(move |c| store::unanswered(c, &*source, &except, limit, at))
            .await?;
        self.looked_at = at;
        self.chosen = found.into();
        Ok(())
    }

    fn passed_over(&self) -> Vec<i64> {
        self.refused.iter().map(|(target, _)| *target).collect()
    }

    /// An artist whose other records are yet to be listed, if this is the source
    /// that lists them.
    async fn unlisted(&self, service: &Service, at: i64) -> anyhow::Result<Option<(i64, String)>> {
        if self.source.host() != musicbrainz::HOST {
            return Ok(None);
        }
        let (except, limits) = (self.passed_over(), service.limits);
        service
            .db
            .run(move |c| store::next_unlisted(c, &except, limits, at))
            .await
    }
}

async fn queued(service: &Service, queues: &Arc<[&'static str]>) -> anyhow::Result<bool> {
    let queues = queues.clone();
    service.db.run(move |c| store::queued(c, &queues)).await
}

/// Waits for something to be queued.
async fn wanted(
    service: &Service,
    queues: &Arc<[&'static str]>,
    changes: &mut watch::Receiver<()>,
) -> anyhow::Result<()> {
    loop {
        // The sender lives in `service`, so this never fails.
        let _ = changes.changed().await;
        if queued(service, queues).await? {
            return Ok(());
        }
    }
}

async fn listed(
    service: &Service,
    artist: i64,
    records: Option<Vec<Candidate>>,
) -> anyhow::Result<()> {
    let (limits, at) = (service.limits, now());
    service
        .db
        .run(move |c| {
            let tx = store::write(c)?;
            store::listed(&tx, artist, records.as_deref(), limits, at)?;
            tx.commit()
        })
        .await
}

/// Says that a source has begun idle work after being busy, and once an hour how
/// much came of it.
struct Log {
    source: &'static str,
    /// Of the hour being counted.
    since: Option<Instant>,
    stored: usize,
    /// Whether anybody has asked since it began.
    busy: bool,
}

impl Log {
    fn new(source: &'static str) -> Self {
        Self {
            source,
            since: None,
            stored: 0,
            busy: false,
        }
    }

    fn begins(&mut self) {
        if self.since.is_none() {
            tracing::info!(source = self.source, "idle, so improving what is held");
            self.since = Some(Instant::now());
            self.busy = false;
        }
    }

    fn hourly(&mut self) {
        if self.since.is_none_or(|since| since.elapsed() < HOUR) {
            return;
        }
        let stored = std::mem::take(&mut self.stored);
        if stored > 0 {
            tracing::info!(source = self.source, stored, "idle work in the last hour");
        }
        // Whoever reads the log is told again only of a new beginning, and at
        // most once an hour, however often somebody asks in between.
        self.since = (stored > 0 && !self.busy).then(Instant::now);
    }
}

#[cfg(test)]
mod tests;
