//! SQLite: entities, what each source said about them, and the queue of what
//! is still to be asked. This module alone writes any of it.
//!
//! Instants are Unix milliseconds, passed in rather than read here, so that
//! expiry and retries are tested without waiting.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use rusqlite::{
    Connection, OptionalExtension, Result, Row, Transaction, TransactionBehavior, params,
};

use crate::model::{Candidate, Found, Ids, Kind, Query};
use crate::sources::musicbrainz::Resolution;
use crate::sources::{Source, Subject};

/// Migrations in order; `PRAGMA user_version` counts those applied.
const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/0001_init.sql"),
    include_str!("../migrations/0002_revisions.sql"),
];
/// Idle connections kept for reuse; a burst past it opens and drops extras.
const KEEP_IDLE: usize = 8;

/// The queue that turns names into entities; its jobs name refs.
pub const RESOLVE: &str = "resolve";
/// The `expires_at` of an answer to be replaced as soon as it can be: from an
/// earlier revision of its source, or one a caller asked to have refreshed.
/// Until then it is served as incomplete.
pub const SUPERSEDED: i64 = 0;
/// How old an answer has to be for a caller to have it refreshed.
const REFRESHABLE_AFTER: i64 = 10 * 60 * SECOND;

/// Somebody is waiting for the answer.
pub const INTERACTIVE: i64 = 0;
/// A library is being synced, or old data refreshed.
pub const BACKGROUND: i64 = 1;

const SECOND: i64 = 1000;
const DAY: i64 = 24 * 60 * 60 * SECOND;
/// Tries before a source is given up on for a while. MusicBrainz can refuse two
/// thirds of what it is asked when busy, so ten would lose one job in sixty.
const MAX_ATTEMPTS: i64 = 20;
/// The longest a job is put off between tries. A host that is down is paused by
/// `net` for every job, so this only lets others go first: a busy host refuses
/// at random, which says nothing about the job.
const MAX_RETRY_PAUSE: i64 = 8 * SECOND;
/// How long a source that could not be reached is left out before it is tried
/// again.
const FAILED_FOR: i64 = DAY / 4;
/// MusicBrainz gains artists and albums daily, so an absence is rechecked
/// sooner than a presence.
const MISSING_FOR: i64 = 14 * DAY;
const RESOLVED_FOR: i64 = 90 * DAY;

#[derive(Clone)]
pub struct Db(Arc<Pool>);

struct Pool {
    path: PathBuf,
    idle: Mutex<Vec<Connection>>,
}

impl Db {
    pub async fn open(path: &Path) -> anyhow::Result<Self> {
        let path = path.to_path_buf();
        tokio::task::spawn_blocking(move || -> anyhow::Result<Self> {
            let mut conn = Connection::open(&path)?;
            configure(&conn)?;
            conn.pragma_update(None, "journal_mode", "WAL")?;
            migrate(&mut conn)?;
            Ok(Self(Arc::new(Pool {
                path,
                idle: Mutex::new(vec![conn]),
            })))
        })
        .await?
    }

    /// Runs `f` on a pooled connection, on the blocking pool.
    pub async fn run<T, F>(&self, f: F) -> anyhow::Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    {
        let pool = self.0.clone();
        let done = tokio::task::spawn_blocking(move || -> anyhow::Result<T> {
            let pooled = pool.idle.lock().pop();
            let mut conn = match pooled {
                Some(conn) => conn,
                None => {
                    let conn = Connection::open(&pool.path)?;
                    configure(&conn)?;
                    conn
                }
            };
            let out = f(&mut conn);
            let mut idle = pool.idle.lock();
            if idle.len() < KEEP_IDLE {
                idle.push(conn);
            }
            Ok(out?)
        });
        match done.await {
            Ok(out) => out,
            Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
            Err(e) => Err(e.into()),
        }
    }
}

fn configure(conn: &Connection) -> Result<()> {
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.set_prepared_statement_cache_capacity(64);
    conn.execute_batch(
        "PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL; PRAGMA temp_store = MEMORY;",
    )
}

fn migrate(conn: &mut Connection) -> anyhow::Result<()> {
    let applied: u32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let applied = applied as usize;
    anyhow::ensure!(
        applied <= MIGRATIONS.len(),
        "the database's schema, version {applied}, is newer than this build's, {}",
        MIGRATIONS.len()
    );
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(applied) {
        let tx = write(conn)?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", i as i64 + 1)?;
        tx.commit()?;
    }
    Ok(())
}

/// A transaction that takes the write lock at once, so that it waits its turn
/// rather than failing to upgrade a read.
pub fn write(conn: &mut Connection) -> Result<Transaction<'_>> {
    conn.transaction_with_behavior(TransactionBehavior::Immediate)
}

/// A column holding JSON this program wrote.
fn json<T: serde::de::DeserializeOwned>(row: &Row<'_>, column: usize) -> Result<Option<T>> {
    let Some(text) = row.get::<_, Option<String>>(column)? else {
        return Ok(None);
    };
    serde_json::from_str(&text).map(Some).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(column, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn to_json<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("the model has no map with keys that are not strings")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Found,
    Ambiguous,
    Missing,
    /// It could not be asked, which says nothing about what it knows.
    Failed,
}

impl Outcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Found => "found",
            Self::Ambiguous => "ambiguous",
            Self::Missing => "missing",
            Self::Failed => "failed",
        }
    }

    /// The schema's CHECK admits nothing else.
    fn read(text: &str) -> Self {
        match text {
            "found" => Self::Found,
            "ambiguous" => Self::Ambiguous,
            "missing" => Self::Missing,
            _ => Self::Failed,
        }
    }
}

#[derive(Debug)]
pub struct Entity {
    pub id: i64,
    pub kind: Kind,
    pub name: Option<String>,
    pub mbid: String,
    pub asked_at: i64,
    pub facts: Vec<Fact>,
    /// Sources still to answer, and how urgently.
    pub jobs: Vec<(String, i64)>,
}

#[derive(Debug)]
pub struct Fact {
    pub source: String,
    pub outcome: Outcome,
    pub found: Option<Found>,
    pub expires_at: i64,
}

/// Both answer for an id merged into another with the one that replaced it.
const ENTITY_BY_MBID: &str = "SELECT id, name, mbid, asked_at, kind FROM entities WHERE id =
    (SELECT coalesce(merged_into, id) FROM entities WHERE kind = ?1 AND mbid = ?2)";
const ENTITY_BY_ID: &str = "SELECT id, name, mbid, asked_at, kind FROM entities WHERE id =
    (SELECT coalesce(merged_into, id) FROM entities WHERE id = ?1)";
const FACTS: &str = "SELECT source, outcome, body, expires_at FROM facts WHERE entity_id = ?1";
const ENTITY_JOBS: &str = "SELECT source, priority FROM jobs WHERE target = ?1 AND source <> ?2";

pub fn entity(conn: &Connection, kind: Kind, mbid: &str) -> Result<Option<Entity>> {
    let head = conn
        .prepare_cached(ENTITY_BY_MBID)?
        .query_row(params![kind.as_str(), mbid], head)
        .optional()?;
    head.map(|head| filled(conn, head)).transpose()
}

pub fn entity_by_id(conn: &Connection, id: i64) -> Result<Option<Entity>> {
    let head = conn
        .prepare_cached(ENTITY_BY_ID)?
        .query_row([id], head)
        .optional()?;
    head.map(|head| filled(conn, head)).transpose()
}

/// The schema's CHECK admits nothing else.
fn kind(row: &Row<'_>, column: usize) -> Result<Kind> {
    Ok(match row.get::<_, String>(column)?.as_str() {
        "artist" => Kind::Artist,
        _ => Kind::Album,
    })
}

fn head(row: &Row<'_>) -> Result<Entity> {
    Ok(Entity {
        id: row.get(0)?,
        kind: kind(row, 4)?,
        name: row.get(1)?,
        mbid: row.get(2)?,
        asked_at: row.get(3)?,
        facts: Vec::new(),
        jobs: Vec::new(),
    })
}

fn filled(conn: &Connection, mut entity: Entity) -> Result<Entity> {
    entity.facts = conn
        .prepare_cached(FACTS)?
        .query_map([entity.id], |r| {
            Ok(Fact {
                source: r.get(0)?,
                outcome: Outcome::read(&r.get::<_, String>(1)?),
                found: json(r, 2)?,
                expires_at: r.get(3)?,
            })
        })?
        .collect::<Result<_>>()?;
    entity.jobs = conn
        .prepare_cached(ENTITY_JOBS)?
        .query_map(params![entity.id, RESOLVE], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_>>()?;
    Ok(entity)
}

#[derive(Debug)]
pub struct Ref {
    pub id: i64,
    /// `None` until it has been looked up once.
    pub outcome: Option<Outcome>,
    pub entity_id: Option<i64>,
    pub candidates: Vec<Candidate>,
    pub expires_at: i64,
    pub asked_at: i64,
    /// The priority it is queued at, if it is.
    pub job: Option<i64>,
}

const REF: &str = "SELECT r.id, r.outcome, r.entity_id, r.candidates, r.expires_at, r.asked_at,
        (SELECT priority FROM jobs WHERE source = ?2 AND target = r.id)
    FROM refs r WHERE r.key = ?1";

pub fn reference(conn: &Connection, key: &str) -> Result<Option<Ref>> {
    conn.prepare_cached(REF)?
        .query_row(params![key, RESOLVE], |r| {
            Ok(Ref {
                id: r.get(0)?,
                outcome: r.get::<_, Option<String>>(1)?.map(|o| Outcome::read(&o)),
                entity_id: r.get(2)?,
                candidates: json(r, 3)?.unwrap_or_default(),
                expires_at: r.get::<_, Option<i64>>(4)?.unwrap_or(0),
                asked_at: r.get(5)?,
                job: r.get(6)?,
            })
        })
        .optional()
}

/// Supersedes whatever earlier revisions of the sources, or of the resolver,
/// said, and what was said by sources that went by it. An older build puts its
/// own revision back, so that what it says is superseded in turn. Run once,
/// before anything is asked.
pub fn revise(tx: &Transaction<'_>, sources: &[Arc<dyn Source>], resolver: i64) -> Result<()> {
    let revisions = sources.iter().map(|s| (s.name(), s.revision()));
    for (source, revision) in revisions.chain([(RESOLVE, resolver)]) {
        let held: i64 = tx
            .query_row(
                "SELECT revision FROM revisions WHERE source = ?1",
                [source],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(1);
        if held == revision {
            continue;
        }
        if held < revision && source == RESOLVE {
            tx.execute("UPDATE refs SET expires_at = ?1", [SUPERSEDED])?;
        } else if held < revision {
            let affected = sources
                .iter()
                .filter(|s| s.name() == source || s.needs().contains(&source));
            for affected in affected {
                tx.execute(
                    "UPDATE facts SET expires_at = ?2 WHERE source = ?1",
                    params![affected.name(), SUPERSEDED],
                )?;
            }
        }
        tx.execute(
            "INSERT INTO revisions (source, revision) VALUES (?1, ?2)
             ON CONFLICT (source) DO UPDATE SET revision = excluded.revision",
            params![source, revision],
        )?;
    }
    Ok(())
}

/// Something a lookup found wanting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Work {
    /// An id not seen before.
    NewEntity {
        kind: Kind,
        mbid: String,
    },
    /// Words not seen before.
    NewRef(Query),
    Fetch {
        source: &'static str,
        target: i64,
        priority: i64,
    },
    /// Marks an entity or ref as still wanted, so it is not evicted.
    TouchEntity(i64),
    TouchRef(i64),
    /// Supersedes what is known of an entity, or where a ref leads, but for
    /// what was asked too lately to have changed.
    RefreshEntity(i64),
    RefreshRef(i64),
}

/// How much is kept. Past it, what has gone longest without being asked for
/// makes way.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub entities: i64,
    pub refs: i64,
}

const INSERT_ENTITY: &str =
    "INSERT INTO entities (kind, mbid, name, asked_at) VALUES (?1, ?2, ?3, ?4)
     ON CONFLICT (kind, mbid) DO UPDATE SET name = coalesce(excluded.name, name)
     RETURNING id";
const INSERT_REF: &str = "INSERT INTO refs (key, query, asked_at) VALUES (?1, ?2, ?3)
     ON CONFLICT (key) DO UPDATE SET asked_at = excluded.asked_at
     RETURNING id";
const QUEUE: &str = "INSERT INTO jobs (source, target, priority, queued_at, not_before)
     VALUES (?1, ?2, ?3, ?4, ?4)
     ON CONFLICT (source, target) DO UPDATE SET priority = min(priority, excluded.priority)";
const HAS_FACT: &str = "SELECT 1 FROM facts WHERE entity_id = ?1 AND source = ?2";

/// Records what a lookup found wanting. Doing any of it twice is harmless, so
/// two callers after the same thing need not know of each other.
pub fn queue(
    tx: &Transaction<'_>,
    work: &[Work],
    sources: &[Arc<dyn Source>],
    priority: i64,
    limits: Limits,
    now: i64,
) -> Result<()> {
    for item in work {
        match item {
            Work::NewEntity { kind, mbid } => {
                add_entity(tx, *kind, mbid, None, sources, priority, limits, now)?;
            }
            Work::NewRef(query) => {
                make_room(tx, "refs", limits.refs)?;
                let id: i64 = tx
                    .prepare_cached(INSERT_REF)?
                    .query_row(params![query.key(), to_json(query), now], |r| r.get(0))?;
                push(tx, RESOLVE, id, priority, now)?;
            }
            Work::Fetch {
                source,
                target,
                priority,
            } => {
                // It may have been evicted since the lookup read it, and a job
                // for nothing would hold up its queue.
                let table = if *source == RESOLVE {
                    "refs"
                } else {
                    "entities"
                };
                let held = tx
                    .prepare_cached(&format!("SELECT 1 FROM {table} WHERE id = ?1"))?
                    .exists([target])?;
                if held {
                    push(tx, source, *target, *priority, now)?;
                }
            }
            Work::TouchEntity(id) => {
                tx.prepare_cached(
                    "UPDATE entities SET asked_at = ?2 WHERE id = ?1 OR merged_into = ?1",
                )?
                .execute([*id, now])?;
            }
            Work::TouchRef(id) => {
                tx.prepare_cached("UPDATE refs SET asked_at = ?2 WHERE id = ?1")?
                    .execute([*id, now])?;
            }
            Work::RefreshEntity(id) => {
                tx.prepare_cached(
                    "UPDATE facts SET expires_at = ?2 WHERE entity_id = ?1 AND fetched_at < ?3",
                )?
                .execute([*id, SUPERSEDED, now - REFRESHABLE_AFTER])?;
            }
            Work::RefreshRef(id) => {
                tx.prepare_cached(
                    "UPDATE refs SET expires_at = ?2 WHERE id = ?1 AND outcome IS NOT NULL
                       AND coalesce(resolved_at, 0) < ?3",
                )?
                .execute([*id, SUPERSEDED, now - REFRESHABLE_AFTER])?;
            }
        }
    }
    Ok(())
}

fn push(tx: &Transaction<'_>, source: &str, target: i64, priority: i64, now: i64) -> Result<()> {
    tx.prepare_cached(QUEUE)?
        .execute(params![source, target, priority, now])?;
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "the callers have nothing else in common to bundle these into"
)]
fn add_entity(
    tx: &Transaction<'_>,
    kind: Kind,
    mbid: &str,
    name: Option<&str>,
    sources: &[Arc<dyn Source>],
    priority: i64,
    limits: Limits,
    now: i64,
) -> Result<i64> {
    make_room(tx, "entities", limits.entities)?;
    let id = tx
        .prepare_cached(INSERT_ENTITY)?
        .query_row(params![kind.as_str(), mbid, name, now], |r| r.get(0))?;
    for source in sources.iter().filter(|s| s.kinds().contains(&kind)) {
        let known = tx
            .prepare_cached(HAS_FACT)?
            .exists(params![id, source.name()])?;
        if !known {
            push(tx, source.name(), id, priority, now)?;
        }
    }
    Ok(id)
}

/// Drops the hundredth of a full table that has gone longest unasked for.
fn make_room(tx: &Transaction<'_>, table: &'static str, limit: i64) -> Result<()> {
    let held: i64 = tx
        .prepare_cached(&format!("SELECT count(*) FROM {table}"))?
        .query_row([], |r| r.get(0))?;
    if held < limit {
        return Ok(());
    }
    let excess = held - limit + (limit / 100).max(1);
    tx.execute(
        &format!(
            "DELETE FROM {table} WHERE id IN (SELECT id FROM {table} ORDER BY asked_at LIMIT ?1)"
        ),
        [excess],
    )?;
    tx.execute(
        "DELETE FROM jobs WHERE CASE source
             WHEN ?1 THEN target NOT IN (SELECT id FROM refs)
             ELSE target NOT IN (SELECT id FROM entities) END",
        [RESOLVE],
    )?;
    Ok(())
}

pub struct Job<T> {
    pub target: i64,
    pub priority: i64,
    pub subject: T,
}

/// Two sources are the most any other waits for; an unused place is ''.
const NEXT: &str = "SELECT j.target, j.priority FROM jobs j
    WHERE j.source = ?1 AND j.not_before <= ?2
      AND NOT EXISTS (SELECT 1 FROM jobs d WHERE d.target = j.target AND d.source IN (?3, ?4))
    ORDER BY j.priority, j.queued_at LIMIT ?5";
const NEXT_RETRY: &str = "SELECT min(not_before) FROM jobs WHERE source = ?1 AND not_before > ?2";

/// The next entities for a source, most urgent first, passing over any still
/// waiting for a source this one needs to hear from.
pub fn next_subjects(
    conn: &Connection,
    source: &dyn Source,
    now: i64,
) -> Result<Vec<Job<Subject>>> {
    let needs = source.needs();
    debug_assert!(needs.len() <= 2, "NEXT has room for two");
    let need = |i: usize| needs.get(i).copied().unwrap_or("");
    let targets: Vec<(i64, i64)> = conn
        .prepare_cached(NEXT)?
        .query_map(
            params![source.name(), now, need(0), need(1), source.batch() as i64],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
        .collect::<Result<_>>()?;
    let mut jobs = Vec::with_capacity(targets.len());
    for (target, priority) in targets {
        let kind_and_mbid = conn
            .prepare_cached("SELECT kind, mbid FROM entities WHERE id = ?1")?
            .query_row([target], |r| Ok((kind(r, 0)?, r.get(1)?)))
            .optional()?;
        // Evicting an entity takes its jobs with it.
        let Some((kind, mbid)) = kind_and_mbid else {
            continue;
        };
        // Wikidata's ids are checked by people more than MusicBrainz's links,
        // so the last source named is preferred.
        let mut ids = Ids::default();
        for need in needs.iter().rev() {
            let found: Option<Found> = conn
                .prepare_cached("SELECT body FROM facts WHERE entity_id = ?1 AND source = ?2")?
                .query_row(params![target, need], |r| json(r, 0))
                .optional()?
                .flatten();
            ids = ids.or(found.unwrap_or_default().ids);
        }
        jobs.push(Job {
            target,
            priority,
            subject: Subject { kind, mbid, ids },
        });
    }
    Ok(jobs)
}

pub fn next_query(conn: &Connection, now: i64) -> Result<Option<Job<Query>>> {
    let next: Option<(i64, i64)> = conn
        .prepare_cached(NEXT)?
        .query_row(params![RESOLVE, now, "", "", 1], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    let Some((target, priority)) = next else {
        return Ok(None);
    };
    let query = conn
        .prepare_cached("SELECT query FROM refs WHERE id = ?1")?
        .query_row([target], |r| json(r, 0))
        .optional()?
        .flatten();
    Ok(query.map(|subject| Job {
        target,
        priority,
        subject,
    }))
}

/// When a source's next postponed job comes due.
pub fn next_retry(conn: &Connection, source: &str, now: i64) -> Result<Option<i64>> {
    conn.prepare_cached(NEXT_RETRY)?
        .query_row(params![source, now], |r| r.get(0))
}

/// How many jobs each source has at least as urgent as `priority`.
pub fn depths(conn: &Connection, priority: i64) -> Result<Vec<(String, u32)>> {
    conn.prepare_cached("SELECT source, count(*) FROM jobs WHERE priority <= ?1 GROUP BY source")?
        .query_map([priority], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
}

const DONE: &str = "DELETE FROM jobs WHERE source = ?1 AND target = ?2";
/// Nothing is stored for an entity evicted while it was being asked about.
const ANSWER: &str = "INSERT INTO facts (entity_id, source, outcome, body, fetched_at, expires_at)
    SELECT ?1, ?2, ?3, ?4, ?5, ?6 WHERE EXISTS (SELECT 1 FROM entities WHERE id = ?1)
    ON CONFLICT (entity_id, source) DO UPDATE SET outcome = excluded.outcome,
        body = excluded.body, fetched_at = excluded.fetched_at, expires_at = excluded.expires_at";

/// When a source this one needs is to be tried again, if it could not be asked.
const NEED_FAILED: &str = "SELECT max(expires_at) FROM facts
    WHERE entity_id = ?1 AND source IN (?2, ?3) AND outcome = 'failed'";

/// Stores what a source said and takes the job off its queue.
pub fn answer(
    tx: &Transaction<'_>,
    source: &dyn Source,
    target: i64,
    found: Option<&Found>,
    now: i64,
) -> Result<()> {
    if found.is_none() {
        // It was not told where to look, so finding nothing means nothing.
        let needs = source.needs();
        let need = |i: usize| needs.get(i).copied().unwrap_or("");
        let until: Option<i64> = tx
            .prepare_cached(NEED_FAILED)?
            .query_row(params![target, need(0), need(1)], |r| r.get(0))?;
        if let Some(until) = until {
            return give_up(tx, source.name(), target, now, until);
        }
    }
    let (outcome, fresh_for) = match found {
        Some(_) => (
            Outcome::Found,
            i64::try_from(source.fresh_for().as_millis()).unwrap_or(i64::MAX / 4),
        ),
        None => (Outcome::Missing, MISSING_FOR),
    };
    tx.prepare_cached(ANSWER)?.execute(params![
        target,
        source.name(),
        outcome.as_str(),
        found.map(to_json),
        now,
        now + spread(fresh_for)
    ])?;
    tx.prepare_cached(DONE)?
        .execute(params![source.name(), target])?;
    Ok(())
}

/// Moves an entity to the id MusicBrainz merged its own into. Every source is
/// asked again with that, since few of them know an id that was given up.
pub fn merged(
    tx: &Transaction<'_>,
    target: i64,
    current: &str,
    sources: &[Arc<dyn Source>],
    limits: Limits,
    now: i64,
) -> Result<()> {
    let old: Option<(Kind, Option<i64>)> = tx
        .prepare_cached(
            "SELECT kind, (SELECT min(priority) FROM jobs WHERE target = ?1 AND source <> ?2)
             FROM entities WHERE id = ?1",
        )?
        .query_row(params![target, RESOLVE], |r| Ok((kind(r, 0)?, r.get(1)?)))
        .optional()?;
    if let Some((kind, priority)) = old {
        let priority = priority.unwrap_or(BACKGROUND);
        let id = add_entity(tx, kind, current, None, sources, priority, limits, now)?;
        tx.prepare_cached("UPDATE entities SET merged_into = NULL WHERE id = ?1")?
            .execute([id])?;
        tx.prepare_cached(
            "UPDATE entities SET merged_into = ?2
             WHERE (id = ?1 OR merged_into = ?1) AND id <> ?2",
        )?
        .execute([target, id])?;
    }
    tx.prepare_cached("DELETE FROM jobs WHERE target = ?1 AND source <> ?2")?
        .execute(params![target, RESOLVE])?;
    Ok(())
}

/// Up to a tenth sooner, so that a library synced in an hour does not expire
/// in one.
fn spread(duration: i64) -> i64 {
    duration - fastrand::i64(0..=duration / 10)
}

/// Keeps an answer already held: stale data beats none. `fetched_at` is still
/// when it was last asked for.
const GIVE_UP: &str = "INSERT INTO facts (entity_id, source, outcome, body, fetched_at, expires_at)
    SELECT ?1, ?2, 'failed', NULL, ?3, ?4 WHERE EXISTS (SELECT 1 FROM entities WHERE id = ?1)
    ON CONFLICT (entity_id, source) DO UPDATE SET fetched_at = excluded.fetched_at,
        expires_at = excluded.expires_at";
const GIVE_UP_REF: &str = "UPDATE refs SET outcome = coalesce(outcome, 'failed'), expires_at = ?2,
        resolved_at = ?3
    WHERE id = ?1";

/// Puts a job that failed off until later, or gives up on it for some hours.
/// Says which: `true` when it gave up.
pub fn failed(
    tx: &Transaction<'_>,
    source: &str,
    target: i64,
    worth_retrying: bool,
    now: i64,
) -> Result<bool> {
    let attempts: i64 = tx
        .prepare_cached(
            "UPDATE jobs SET attempts = attempts + 1 WHERE source = ?1 AND target = ?2
             RETURNING attempts",
        )?
        .query_row(params![source, target], |r| r.get(0))
        .optional()?
        .unwrap_or(MAX_ATTEMPTS);
    if worth_retrying && attempts < MAX_ATTEMPTS {
        let pause = (SECOND << attempts).min(MAX_RETRY_PAUSE);
        tx.prepare_cached("UPDATE jobs SET not_before = ?3 WHERE source = ?1 AND target = ?2")?
            .execute(params![source, target, now + pause])?;
        return Ok(false);
    }
    give_up(tx, source, target, now, now + FAILED_FOR)?;
    Ok(true)
}

fn give_up(tx: &Transaction<'_>, source: &str, target: i64, now: i64, until: i64) -> Result<()> {
    if source == RESOLVE {
        tx.prepare_cached(GIVE_UP_REF)?
            .execute([target, until, now])?;
    } else {
        tx.prepare_cached(GIVE_UP)?
            .execute(params![target, source, now, until])?;
    }
    tx.prepare_cached(DONE)?.execute(params![source, target])?;
    Ok(())
}

/// Records what some words mean, and queues every source for an entity they
/// are the first to name.
pub fn resolved(
    tx: &Transaction<'_>,
    job: &Job<Query>,
    resolution: &Resolution,
    sources: &[Arc<dyn Source>],
    limits: Limits,
    now: i64,
) -> Result<()> {
    let (outcome, entity_id, candidates, valid_for) = match resolution {
        Resolution::Found { mbid, name } => {
            let kind = job.subject.kind();
            let id = add_entity(
                tx,
                kind,
                mbid,
                Some(name),
                sources,
                job.priority,
                limits,
                now,
            )?;
            (Outcome::Found, Some(id), None, RESOLVED_FOR)
        }
        Resolution::Ambiguous(candidates) => (
            Outcome::Ambiguous,
            None,
            Some(to_json(candidates)),
            MISSING_FOR,
        ),
        Resolution::Missing => (Outcome::Missing, None, None, MISSING_FOR),
    };
    tx.prepare_cached(
        "UPDATE refs SET outcome = ?2, entity_id = ?3, candidates = ?4, expires_at = ?5,
             resolved_at = ?6
         WHERE id = ?1",
    )?
    .execute(params![
        job.target,
        outcome.as_str(),
        entity_id,
        candidates,
        now + spread(valid_for),
        now
    ])?;
    tx.prepare_cached(DONE)?
        .execute(params![RESOLVE, job.target])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::registry;

    const LIMITS: Limits = Limits {
        entities: 1000,
        refs: 1000,
    };
    const RADIOHEAD: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";

    struct Test {
        _dir: tempfile::TempDir,
        conn: Connection,
        sources: Vec<Arc<dyn Source>>,
    }

    impl Test {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let mut conn = Connection::open(dir.path().join("test.db")).unwrap();
            configure(&conn).unwrap();
            migrate(&mut conn).unwrap();
            Self {
                _dir: dir,
                conn,
                sources: registry(None),
            }
        }

        fn source(&self, name: &str) -> Arc<dyn Source> {
            let found = self.sources.iter().find(|s| s.name() == name);
            found.expect("a registered source").clone()
        }

        fn ask(&mut self, kind: Kind, mbid: &str, priority: i64, limits: Limits, now: i64) {
            let work = [Work::NewEntity {
                kind,
                mbid: mbid.into(),
            }];
            let tx = write(&mut self.conn).unwrap();
            queue(&tx, &work, &self.sources, priority, limits, now).unwrap();
            tx.commit().unwrap();
        }

        fn radiohead(&self) -> Entity {
            entity(&self.conn, Kind::Artist, RADIOHEAD)
                .unwrap()
                .expect("asked for")
        }

        fn next(&self, source: &str, now: i64) -> Vec<String> {
            next_subjects(&self.conn, &*self.source(source), now)
                .unwrap()
                .into_iter()
                .map(|j| j.subject.mbid)
                .collect()
        }

        fn answer(&mut self, source: &str, found: Option<Found>, now: i64) {
            let (source, id) = (self.source(source), self.radiohead().id);
            let tx = write(&mut self.conn).unwrap();
            answer(&tx, &*source, id, found.as_ref(), now).unwrap();
            tx.commit().unwrap();
        }

        fn fail(&mut self, source: &str, worth_retrying: bool, now: i64) -> bool {
            let id = self.radiohead().id;
            let tx = write(&mut self.conn).unwrap();
            let gave_up = failed(&tx, source, id, worth_retrying, now).unwrap();
            tx.commit().unwrap();
            gave_up
        }
    }

    #[test]
    fn a_later_revision_supersedes_what_was_said_once() {
        let mut test = Test::new();
        test.ask(Kind::Artist, RADIOHEAD, INTERACTIVE, LIMITS, 1);
        test.answer("listenbrainz", None, 1);
        test.answer("theaudiodb", None, 1);
        let expiry = |test: &Test, source: &str| {
            let facts = test.radiohead().facts;
            let fact = facts.iter().find(|f| f.source == source);
            fact.expect("answered").expires_at
        };
        let revise = |test: &mut Test| {
            let sources = registry(None);
            let tx = write(&mut test.conn).unwrap();
            revise(&tx, &sources, 1).unwrap();
            tx.commit().unwrap();
        };
        // It is past its first revision, and nothing says which this was from.
        revise(&mut test);
        assert_eq!(expiry(&test, "theaudiodb"), SUPERSEDED);
        assert_ne!(expiry(&test, "listenbrainz"), SUPERSEDED);
        test.answer("theaudiodb", None, 2);
        revise(&mut test);
        assert_ne!(expiry(&test, "theaudiodb"), SUPERSEDED);
    }

    /// Wikidata, with a revision of the test's choosing.
    struct Wikidata(i64);

    impl Source for Wikidata {
        fn name(&self) -> &'static str {
            "wikidata"
        }

        fn revision(&self) -> i64 {
            self.0
        }

        fn host(&self) -> &'static str {
            "www.wikidata.org"
        }

        fn fetch<'a>(
            &'a self,
            _: &'a crate::net::Net,
            _: &'a [Subject],
        ) -> futures_util::future::BoxFuture<'a, crate::sources::Answers> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    #[test]
    fn a_revision_reaches_what_went_by_it_and_returns_after_a_rollback() {
        let mut test = Test::new();
        test.ask(Kind::Artist, RADIOHEAD, INTERACTIVE, LIMITS, 1);
        let answered = ["wikidata", "wikipedia", "listenbrainz"];
        let mut superseded_by = |revision: i64| -> Vec<String> {
            for source in answered {
                test.answer(source, None, 1);
            }
            let mut sources = registry(None);
            sources.retain(|s| s.name() != "wikidata");
            sources.push(Arc::new(Wikidata(revision)));
            let tx = write(&mut test.conn).unwrap();
            revise(&tx, &sources, 1).unwrap();
            tx.commit().unwrap();
            let facts = test.radiohead().facts.into_iter();
            let mut names: Vec<String> = facts
                .filter(|f| f.expires_at == SUPERSEDED && answered.contains(&&*f.source))
                .map(|f| f.source)
                .collect();
            names.sort();
            names
        };
        assert_eq!(superseded_by(2), ["wikidata", "wikipedia"]);
        assert!(superseded_by(2).is_empty());
        assert!(superseded_by(1).is_empty());
        assert_eq!(superseded_by(2), ["wikidata", "wikipedia"]);
    }

    #[test]
    fn a_newer_schema_is_refused() {
        let mut test = Test::new();
        test.conn.pragma_update(None, "user_version", 99).unwrap();
        assert!(migrate(&mut test.conn).is_err());
    }

    #[test]
    fn asking_twice_queues_each_source_once() {
        let mut test = Test::new();
        test.ask(Kind::Artist, RADIOHEAD, BACKGROUND, LIMITS, 0);
        let queued = test.radiohead().jobs.len();
        assert!(queued > 0);
        test.ask(Kind::Artist, RADIOHEAD, INTERACTIVE, LIMITS, 1);
        let jobs = test.radiohead().jobs;
        assert_eq!(jobs.len(), queued);
        assert!(
            jobs.iter().all(|(_, priority)| *priority == INTERACTIVE),
            "somebody waiting did not move it up"
        );
    }

    #[test]
    fn somebody_waiting_goes_before_a_library_sync() {
        let mut test = Test::new();
        test.ask(Kind::Artist, "sync", BACKGROUND, LIMITS, 0);
        test.ask(Kind::Artist, "waiting", INTERACTIVE, LIMITS, 5);
        assert_eq!(test.next("musicbrainz", 10), ["waiting"]);
        assert_eq!(test.next("wikidata", 10), ["waiting", "sync"]);
    }

    #[test]
    fn a_source_waits_for_the_ones_it_needs_and_is_given_their_ids() {
        let mut test = Test::new();
        test.ask(Kind::Artist, RADIOHEAD, INTERACTIVE, LIMITS, 0);
        assert!(test.next("deezer", 1).is_empty());
        let found = |deezer: &str| {
            let mut found = Found::default();
            found.ids.deezer = Some(deezer.into());
            Some(found)
        };
        test.answer("musicbrainz", found("323887691"), 1);
        assert!(
            test.next("deezer", 1).is_empty(),
            "Wikidata has not answered"
        );
        test.answer("wikidata", found("399"), 1);
        let jobs = next_subjects(&test.conn, &*test.source("deezer"), 1).unwrap();
        assert_eq!(jobs[0].subject.ids.deezer.as_deref(), Some("399"));
    }

    #[test]
    fn a_failure_is_retried_later_and_then_given_up_on() {
        let mut test = Test::new();
        test.ask(Kind::Artist, RADIOHEAD, INTERACTIVE, LIMITS, 0);
        assert!(!test.fail("musicbrainz", true, 0));
        assert!(test.next("musicbrainz", 1).is_empty(), "retried at once");
        let due = next_retry(&test.conn, "musicbrainz", 0).unwrap().unwrap();
        assert_eq!(test.next("musicbrainz", due), [RADIOHEAD]);
        while !test.fail("musicbrainz", true, due) {}
        let entity = test.radiohead();
        assert_eq!(entity.facts[0].outcome, Outcome::Failed);
        assert!(!entity.jobs.iter().any(|(s, _)| s == "musicbrainz"));
    }

    #[test]
    fn a_job_refused_many_times_is_still_retried_soon() {
        let mut test = Test::new();
        test.ask(Kind::Artist, RADIOHEAD, INTERACTIVE, LIMITS, 0);
        for _ in 1..MAX_ATTEMPTS {
            assert!(!test.fail("musicbrainz", true, 0));
            let due = next_retry(&test.conn, "musicbrainz", 0).unwrap().unwrap();
            assert!(due <= MAX_RETRY_PAUSE, "put off for {due} ms");
        }
        assert!(test.fail("musicbrainz", true, 0));
    }

    #[test]
    fn a_failed_refresh_keeps_the_answer_already_held() {
        let mut test = Test::new();
        test.ask(Kind::Artist, RADIOHEAD, INTERACTIVE, LIMITS, 0);
        let found = Found {
            name: Some("Radiohead".into()),
            ..Found::default()
        };
        test.answer("musicbrainz", Some(found.clone()), 0);
        let id = test.radiohead().id;
        let tx = write(&mut test.conn).unwrap();
        push(&tx, "musicbrainz", id, BACKGROUND, 1).unwrap();
        tx.commit().unwrap();
        assert!(test.fail("musicbrainz", false, 1));
        let fact = &test.radiohead().facts[0];
        assert_eq!(fact.outcome, Outcome::Found);
        assert_eq!(fact.found.as_ref(), Some(&found));
    }

    #[test]
    fn a_full_table_drops_what_was_asked_for_longest_ago_and_its_jobs() {
        let mut test = Test::new();
        let limits = Limits {
            entities: 2,
            refs: 2,
        };
        for (at, mbid) in ["first", "second", "third"].into_iter().enumerate() {
            test.ask(Kind::Album, mbid, BACKGROUND, limits, at as i64);
        }
        assert_eq!(test.next("wikidata", 10), ["second", "third"]);
        let orphans: i64 = test
            .conn
            .query_row(
                "SELECT count(*) FROM jobs WHERE target NOT IN (SELECT id FROM entities)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(orphans, 0);
    }

    #[test]
    fn nothing_is_queued_for_what_was_evicted_meanwhile() {
        let mut test = Test::new();
        test.ask(Kind::Artist, RADIOHEAD, BACKGROUND, LIMITS, 0);
        let target = test.radiohead().id;
        let full = Limits {
            entities: 1,
            refs: 1,
        };
        let work = [
            Work::NewEntity {
                kind: Kind::Artist,
                mbid: "new".into(),
            },
            Work::Fetch {
                source: "musicbrainz",
                target,
                priority: INTERACTIVE,
            },
        ];
        let tx = write(&mut test.conn).unwrap();
        queue(&tx, &work, &test.sources, BACKGROUND, full, 1).unwrap();
        tx.commit().unwrap();
        assert_eq!(test.next("musicbrainz", 2), ["new"]);
    }

    #[test]
    fn a_source_that_was_not_told_where_to_look_has_not_said_there_is_nothing() {
        let mut test = Test::new();
        test.ask(Kind::Artist, RADIOHEAD, INTERACTIVE, LIMITS, 0);
        assert!(test.fail("wikidata", false, 0));
        test.answer("wikipedia", None, 1);
        test.answer("listenbrainz", None, 1);
        let entity = test.radiohead();
        let fact = |name: &str| entity.facts.iter().find(|f| f.source == name).unwrap();
        assert_eq!(fact("wikipedia").outcome, Outcome::Failed);
        assert_eq!(fact("wikipedia").expires_at, fact("wikidata").expires_at);
        assert_eq!(fact("listenbrainz").outcome, Outcome::Missing);
    }

    #[test]
    fn a_merged_id_is_answered_by_the_one_that_replaced_it() {
        let mut test = Test::new();
        test.ask(Kind::Artist, "older", INTERACTIVE, LIMITS, 0);
        test.ask(Kind::Artist, "old", INTERACTIVE, LIMITS, 0);
        for (from, to) in [("older", "old"), ("old", RADIOHEAD)] {
            let id = entity(&test.conn, Kind::Artist, from).unwrap().unwrap().id;
            let tx = write(&mut test.conn).unwrap();
            merged(&tx, id, to, &test.sources, LIMITS, 1).unwrap();
            tx.commit().unwrap();
        }
        for mbid in ["older", "old", RADIOHEAD] {
            let held = entity(&test.conn, Kind::Artist, mbid).unwrap().unwrap();
            assert_eq!(held.mbid, RADIOHEAD);
        }
        assert_eq!(test.next("wikidata", 2), [RADIOHEAD]);
    }

    #[test]
    fn words_lead_to_an_entity_every_source_is_queued_for() {
        let mut test = Test::new();
        let query = Query::Artist {
            name: "Radiohead".into(),
            albums: Vec::new(),
        };
        let tx = write(&mut test.conn).unwrap();
        let work = [Work::NewRef(query.clone())];
        queue(&tx, &work, &test.sources, INTERACTIVE, LIMITS, 0).unwrap();
        let job = next_query(&tx, 0).unwrap().expect("queued");
        let resolution = Resolution::Found {
            mbid: RADIOHEAD.into(),
            name: "Radiohead".into(),
        };
        resolved(&tx, &job, &resolution, &test.sources, LIMITS, 0).unwrap();
        assert!(next_query(&tx, 0).unwrap().is_none());
        tx.commit().unwrap();
        let held = reference(&test.conn, &query.key()).unwrap().unwrap();
        let entity = test.radiohead();
        assert_eq!(held.entity_id, Some(entity.id));
        assert_eq!(entity.name.as_deref(), Some("Radiohead"));
        assert!(entity.jobs.iter().all(|(_, p)| *p == INTERACTIVE));
    }
}
