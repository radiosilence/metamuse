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

pub mod changes;

/// Migrations in order; `PRAGMA user_version` counts those applied.
const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/0001_init.sql"),
    include_str!("../migrations/0002_revisions.sql"),
    include_str!("../migrations/0003_idle_work.sql"),
    include_str!("../migrations/0004_generations.sql"),
    include_str!("../migrations/0005_changes.sql"),
];
/// Idle connections kept for reuse; a burst past it opens and drops extras.
const KEEP_IDLE: usize = 8;

/// The queue that turns names into entities; its jobs name refs.
pub const RESOLVE: &str = "resolve";
/// The `expires_at` of an answer to be replaced as soon as it can be: one a
/// caller asked to have refreshed, or as [`entity`] and [`reference`] read it,
/// from an earlier revision of its source. Until then it is served as
/// incomplete.
pub const SUPERSEDED: i64 = 0;
/// How old an answer has to be for a caller to have it refreshed.
const REFRESHABLE_AFTER: i64 = 10 * 60 * SECOND;

/// Somebody is waiting for the answer.
pub const INTERACTIVE: i64 = 0;
/// A library is being synced, or old data refreshed.
pub const BACKGROUND: i64 = 1;

const SECOND: i64 = 1000;
const DAY: i64 = 24 * 60 * 60 * SECOND;
/// Tries that got no further than the one before, until a source is given up on
/// for a while. MusicBrainz can refuse two thirds of what it is asked when busy,
/// so ten would lose one job in sixty.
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

/// The `asked_at` of a record that idle work found, which makes it the first to
/// be dropped.
const UNASKED: i64 = 0;
/// Idle work is for what somebody has asked about this lately.
const WANTED_FOR: i64 = 90 * DAY;
/// Before an artist's records are listed again.
const LISTED_FOR: i64 = 90 * DAY;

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
            changes::begin(&conn)?;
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
    /// Whether anybody was last told that this is unfinished.
    pub awaited: bool,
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

/// Whether an answer stands, stale or not. One that is to be replaced does not,
/// nor one that could not be given and may be now.
pub fn counts(outcome: Outcome, expires_at: i64, now: i64) -> bool {
    match outcome {
        Outcome::Failed => expires_at > now,
        _ => expires_at != SUPERSEDED,
    }
}

/// Both answer for an id merged into another with the one that replaced it.
const ENTITY_BY_MBID: &str =
    "SELECT id, name, mbid, asked_at, kind, awaited FROM entities WHERE id =
    (SELECT coalesce(merged_into, id) FROM entities WHERE kind = ?1 AND mbid = ?2)";
const ENTITY_BY_ID: &str = "SELECT id, name, mbid, asked_at, kind, awaited FROM entities WHERE id =
    (SELECT coalesce(merged_into, id) FROM entities WHERE id = ?1)";
const FACTS: &str = "SELECT f.source, f.outcome, f.body,
        CASE WHEN f.generation < r.generation THEN ?2 ELSE f.expires_at END
    FROM facts f LEFT JOIN revisions r ON r.source = f.source WHERE f.entity_id = ?1";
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
        awaited: row.get(5)?,
        facts: Vec::new(),
        jobs: Vec::new(),
    })
}

fn filled(conn: &Connection, mut entity: Entity) -> Result<Entity> {
    entity.facts = conn
        .prepare_cached(FACTS)?
        .query_map([entity.id, SUPERSEDED], |r| {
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
    /// Whether anybody was last told that it is being looked up again.
    pub awaited: bool,
    /// The priority it is queued at, if it is.
    pub job: Option<i64>,
}

const REF: &str = "SELECT r.id, r.outcome, r.entity_id, r.candidates,
        CASE WHEN r.generation < v.generation THEN ?3 ELSE r.expires_at END,
        r.asked_at, r.awaited,
        (SELECT priority FROM jobs WHERE source = ?2 AND target = r.id)
    FROM refs r LEFT JOIN revisions v ON v.source = ?2 WHERE r.key = ?1";

pub fn reference(conn: &Connection, key: &str) -> Result<Option<Ref>> {
    conn.prepare_cached(REF)?
        .query_row(params![key, RESOLVE, SUPERSEDED], |r| {
            Ok(Ref {
                id: r.get(0)?,
                outcome: r.get::<_, Option<String>>(1)?.map(|o| Outcome::read(&o)),
                entity_id: r.get(2)?,
                candidates: json(r, 3)?.unwrap_or_default(),
                expires_at: r.get::<_, Option<i64>>(4)?.unwrap_or(0),
                asked_at: r.get(5)?,
                awaited: r.get(6)?,
                job: r.get(7)?,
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
        tx.execute(
            "INSERT INTO revisions (source, revision) VALUES (?1, ?2)
             ON CONFLICT (source) DO UPDATE SET revision = excluded.revision",
            params![source, revision],
        )?;
        if held > revision {
            continue;
        }
        let needing = sources.iter().filter(|s| s.needs().contains(&source));
        for affected in needing.map(|s| s.name()).chain([source]) {
            tx.execute(
                "INSERT INTO revisions (source, revision, generation) VALUES (?1, 1, 1)
                 ON CONFLICT (source) DO UPDATE SET generation = generation + 1",
                [affected],
            )?;
        }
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
    /// Has an entity or ref that somebody is being told is unfinished listed
    /// among the changes once it is.
    AwaitEntity(i64),
    AwaitRef(i64),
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
     ON CONFLICT (kind, mbid) DO UPDATE SET name = coalesce(excluded.name, name),
         asked_at = max(asked_at, excluded.asked_at)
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
                let id = add_entity(tx, *kind, mbid, None, sources, priority, limits, now)?;
                // Idle work may have added it since the lookup found nothing.
                changes::awaited(tx, id)?;
                changes::note(tx, sources, id, false, now)?;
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
            Work::AwaitEntity(id) => {
                changes::awaited(tx, *id)?;
                // Its last answer may have come since the lookup read it.
                changes::note(tx, sources, *id, false, now)?;
            }
            Work::AwaitRef(id) => changes::awaited_ref(tx, *id)?,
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
) -> Result<Vec<(i64, Subject)>> {
    let [first, second] = needs(source);
    let targets: Vec<i64> = conn
        .prepare_cached(NEXT)?
        .query_map(
            params![source.name(), now, first, second, source.batch() as i64],
            |r| r.get(0),
        )?
        .collect::<Result<_>>()?;
    subjects(conn, source, &targets)
}

/// The sources one needs, with '' for a place unused.
fn needs(source: &dyn Source) -> [&'static str; 2] {
    let needs = source.needs();
    debug_assert!(needs.len() <= 2, "the queries have room for two");
    [0, 1].map(|i| needs.get(i).copied().unwrap_or(""))
}

/// What to ask a source about each of these, but for any evicted meanwhile.
fn subjects(
    conn: &Connection,
    source: &dyn Source,
    targets: &[i64],
) -> Result<Vec<(i64, Subject)>> {
    let mut subjects = Vec::with_capacity(targets.len());
    for &target in targets {
        let kind_and_mbid = conn
            .prepare_cached("SELECT kind, mbid FROM entities WHERE id = ?1")?
            .query_row([target], |r| Ok((kind(r, 0)?, r.get(1)?)))
            .optional()?;
        let Some((kind, mbid)) = kind_and_mbid else {
            continue;
        };
        // Wikidata's ids are checked by people more than MusicBrainz's links,
        // so the last source named is preferred.
        let mut ids = Ids::default();
        let mut reviews = Vec::new();
        for need in source.needs().iter().rev() {
            let found: Option<Found> = conn
                .prepare_cached("SELECT body FROM facts WHERE entity_id = ?1 AND source = ?2")?
                .query_row(params![target, need], |r| json(r, 0))
                .optional()?
                .flatten();
            let found = found.unwrap_or_default();
            ids = ids.or(found.ids);
            reviews.extend(found.reviews);
        }
        let subject = Subject {
            kind,
            mbid,
            ids,
            reviews,
        };
        subjects.push((target, subject));
    }
    Ok(subjects)
}

/// Whether any of these sources has a job, due or not.
pub fn queued(conn: &Connection, sources: &[&str]) -> Result<bool> {
    let mut any = conn.prepare_cached("SELECT 1 FROM jobs WHERE source = ?1 LIMIT 1")?;
    for source in sources {
        if any.exists([source])? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Entities a source has no valid answer about, though those it needs do. One
/// is valid that has yet to expire and is of generation ?10, or where ?13 says
/// so, any but a failure that has expired. The planner would rather sort the
/// whole table, and read each answer to its end.
const UNANSWERED: &str = "SELECT e.id FROM entities e INDEXED BY entities_asked
    WHERE e.asked_at BETWEEN ?1 AND ?2 AND e.merged_into IS NULL AND e.kind IN (?3, ?4)
      AND NOT EXISTS (SELECT 1 FROM facts f INDEXED BY facts_validity
          WHERE f.entity_id = e.id AND f.source = ?5 AND f.generation >= ?10
              AND (f.expires_at > ?6 OR (?13 AND f.outcome <> 'failed')))
      AND (?7 = '' OR EXISTS (SELECT 1 FROM facts f INDEXED BY facts_validity
          WHERE f.entity_id = e.id AND f.source = ?7 AND f.generation >= ?11
              AND (f.expires_at > ?6 OR (?13 AND f.outcome <> 'failed'))))
      AND (?8 = '' OR EXISTS (SELECT 1 FROM facts f INDEXED BY facts_validity
          WHERE f.entity_id = e.id AND f.source = ?8 AND f.generation >= ?12
              AND (f.expires_at > ?6 OR (?13 AND f.outcome <> 'failed'))))
    ORDER BY e.asked_at DESC LIMIT ?9";

/// Up to `limit` entities for a source to improve while nobody asks, but for
/// `except`: those asked about lately whose answer is out of date or absent, the
/// latest first, and once there are none, records nobody has asked for that it
/// has never been asked about.
pub fn unanswered(
    conn: &Connection,
    source: &dyn Source,
    except: &[i64],
    limit: usize,
    now: i64,
) -> Result<Vec<i64>> {
    let [first, second] = needs(source);
    let kinds = source.kinds();
    let (Some(kind), Some(other)) = (kinds.first(), kinds.last()) else {
        return Ok(Vec::new());
    };
    let generation = |source: &str| -> Result<i64> {
        let generation = conn
            .prepare_cached("SELECT generation FROM revisions WHERE source = ?1")?
            .query_row([source], |r| r.get(0))
            .optional()?;
        Ok(generation.unwrap_or(0))
    };
    let current = [
        generation(source.name())?,
        generation(first)?,
        generation(second)?,
    ];
    let mut query = conn.prepare_cached(UNANSWERED)?;
    let wanted = (now - WANTED_FOR, i64::MAX, current, false);
    // Any answer about one of these does until somebody asks.
    let unasked = (UNASKED, UNASKED, [0; 3], true);
    for (from, to, generations, any) in [wanted, unasked] {
        let mut found: Vec<i64> = query
            .query_map(
                params![
                    from,
                    to,
                    kind.as_str(),
                    other.as_str(),
                    source.name(),
                    now,
                    first,
                    second,
                    i64::try_from(limit + except.len()).unwrap_or(i64::MAX),
                    generations[0],
                    generations[1],
                    generations[2],
                    any
                ],
                |r| r.get(0),
            )?
            .collect::<Result<_>>()?;
        found.retain(|target| !except.contains(target));
        found.truncate(limit);
        if !found.is_empty() {
            return Ok(found);
        }
    }
    Ok(Vec::new())
}

/// What to ask a source about those of these it has not answered about since.
pub fn still_unanswered(
    conn: &Connection,
    source: &dyn Source,
    targets: &[i64],
    since: i64,
) -> Result<Vec<(i64, Subject)>> {
    let mut answered = conn.prepare_cached(
        "SELECT 1 FROM facts WHERE entity_id = ?1 AND source = ?2 AND fetched_at >= ?3",
    )?;
    let mut left = Vec::with_capacity(targets.len());
    for target in targets {
        if !answered.exists(params![target, source.name(), since])? {
            left.push(*target);
        }
    }
    subjects(conn, source, &left)
}

/// Room left for records that nobody has asked for, which stop short of a full
/// table so that they never make anything give way.
fn room(conn: &Connection, limits: Limits) -> Result<usize> {
    let held: i64 = conn
        .prepare_cached("SELECT count(*) FROM entities")?
        .query_row([], |r| r.get(0))?;
    Ok(usize::try_from(limits.entities * 9 / 10 - held).unwrap_or(0))
}

/// The artist asked about latest whose other records are to be listed, unless
/// there is no room for them.
pub fn next_unlisted(
    conn: &Connection,
    except: &[i64],
    limits: Limits,
    now: i64,
) -> Result<Option<(i64, String)>> {
    if room(conn, limits)? == 0 {
        return Ok(None);
    }
    let mut query = conn.prepare_cached(
        "SELECT id, mbid FROM entities INDEXED BY entities_asked
         WHERE asked_at > ?1 AND kind = 'artist' AND merged_into IS NULL AND records_due <= ?2
         ORDER BY asked_at DESC",
    )?;
    let mut rows = query.query_map([now - WANTED_FOR, now], |r| Ok((r.get(0)?, r.get(1)?)))?;
    rows.find(|row| {
        row.as_ref()
            .map_or(true, |(id, _): &(i64, String)| !except.contains(id))
    })
    .transpose()
}

/// Adds the records an artist was found to have, as ones nobody has asked for.
/// `None` where they could not be read, to be tried again as any failure is.
pub fn listed(
    tx: &Transaction<'_>,
    artist: i64,
    records: Option<&[Candidate]>,
    limits: Limits,
    now: i64,
) -> Result<()> {
    let mut add = tx.prepare_cached(
        "INSERT INTO entities (kind, mbid, name, asked_at) VALUES ('album', ?1, ?2, ?3)
         ON CONFLICT DO NOTHING",
    )?;
    for record in records.unwrap_or_default().iter().take(room(tx, limits)?) {
        add.execute(params![record.mbid, record.name, UNASKED])?;
    }
    let due = now + records.map_or(FAILED_FOR, |_| spread(LISTED_FOR));
    tx.prepare_cached("UPDATE entities SET records_due = ?2 WHERE id = ?1")?
        .execute([artist, due])?;
    Ok(())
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
const ANSWER: &str = "INSERT INTO facts
        (entity_id, source, outcome, body, fetched_at, expires_at, generation)
    SELECT ?1, ?2, ?3, ?4, ?5, ?6,
        coalesce((SELECT generation FROM revisions WHERE source = ?2), 0)
    WHERE EXISTS (SELECT 1 FROM entities WHERE id = ?1)
    ON CONFLICT (entity_id, source) DO UPDATE SET outcome = excluded.outcome,
        body = excluded.body, fetched_at = excluded.fetched_at,
        expires_at = excluded.expires_at, generation = excluded.generation";

/// When a source this one needs is to be tried again, if it could not be asked.
const NEED_FAILED: &str = "SELECT max(expires_at) FROM facts
    WHERE entity_id = ?1 AND source IN (?2, ?3) AND outcome = 'failed'";

/// Stores what a source said and takes the job off its queue.
pub fn answer(
    tx: &Transaction<'_>,
    sources: &[Arc<dyn Source>],
    source: &dyn Source,
    target: i64,
    found: Option<&Found>,
    now: i64,
) -> Result<()> {
    if found.is_none() {
        // It was not told where to look, so finding nothing means nothing.
        let [first, second] = needs(source);
        let until: Option<i64> = tx
            .prepare_cached(NEED_FAILED)?
            .query_row(params![target, first, second], |r| r.get(0))?;
        if let Some(until) = until {
            return give_up(tx, sources, source.name(), target, now, until);
        }
    }
    let (outcome, fresh_for) = match found {
        Some(_) => (
            Outcome::Found,
            i64::try_from(source.fresh_for().as_millis()).unwrap_or(i64::MAX / 4),
        ),
        None => (Outcome::Missing, MISSING_FOR),
    };
    let body = found.map(to_json);
    let held: Option<String> = tx
        .prepare_cached("SELECT body FROM facts WHERE entity_id = ?1 AND source = ?2")?
        .query_row(params![target, source.name()], |r| r.get(0))
        .optional()?
        .flatten();
    let differs = held != body && {
        let held = held.and_then(|held| serde_json::from_str::<Found>(&held).ok());
        held.unwrap_or_default().shown() != found.cloned().unwrap_or_default().shown()
    };
    tx.prepare_cached(ANSWER)?.execute(params![
        target,
        source.name(),
        outcome.as_str(),
        body,
        now,
        now + spread(fresh_for)
    ])?;
    tx.prepare_cached(DONE)?
        .execute(params![source.name(), target])?;
    changes::note(tx, sources, target, differs, now)
}

/// Moves an entity to the id MusicBrainz merged its own into. Every source is
/// asked again with that, since few of them know an id that was given up. With
/// nobody waiting that is left to idle work: nothing is queued, the entity is as
/// lately asked for as it was, and what was said of the old id stands in.
pub fn merged(
    tx: &Transaction<'_>,
    target: i64,
    current: &str,
    sources: &[Arc<dyn Source>],
    limits: Limits,
    now: i64,
) -> Result<()> {
    let old: Option<(Kind, i64, Option<i64>)> = tx
        .prepare_cached(
            "SELECT kind, asked_at,
                 (SELECT min(priority) FROM jobs WHERE target = ?1 AND source <> ?2)
             FROM entities WHERE id = ?1",
        )?
        .query_row(params![target, RESOLVE], |r| {
            Ok((kind(r, 0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    if let Some((kind, asked_at, priority)) = old {
        let id = if let Some(priority) = priority {
            add_entity(tx, kind, current, None, sources, priority, limits, now)?
        } else {
            let name: Option<&str> = None;
            let id = tx
                .prepare_cached(INSERT_ENTITY)?
                .query_row(params![kind.as_str(), current, name, asked_at], |r| {
                    r.get(0)
                })?;
            tx.prepare_cached(
                "INSERT OR IGNORE INTO facts
                     (entity_id, source, outcome, body, fetched_at, expires_at, generation)
                 SELECT ?2, source, outcome, body, fetched_at, ?3, generation
                 FROM facts WHERE entity_id = ?1",
            )?
            .execute(params![target, id, SUPERSEDED])?;
            id
        };
        tx.prepare_cached("UPDATE entities SET merged_into = NULL WHERE id = ?1")?
            .execute([id])?;
        tx.prepare_cached(
            "UPDATE entities SET merged_into = ?2
             WHERE (id = ?1 OR merged_into = ?1) AND id <> ?2",
        )?
        .execute([target, id])?;
        changes::note(tx, sources, id, true, now)?;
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
const GIVE_UP: &str = "INSERT INTO facts
        (entity_id, source, outcome, body, fetched_at, expires_at, generation)
    SELECT ?1, ?2, 'failed', NULL, ?3, ?4,
        coalesce((SELECT generation FROM revisions WHERE source = ?2), 0)
    WHERE EXISTS (SELECT 1 FROM entities WHERE id = ?1)
    ON CONFLICT (entity_id, source) DO UPDATE SET fetched_at = excluded.fetched_at,
        expires_at = excluded.expires_at, generation = excluded.generation";
const GIVE_UP_REF: &str = "UPDATE refs SET outcome = coalesce(outcome, 'failed'), expires_at = ?2,
        resolved_at = ?3,
        generation = coalesce((SELECT generation FROM revisions WHERE source = ?4), 0)
    WHERE id = ?1";

/// Puts a job that failed off until later, or gives up on it for some hours.
/// Says which: `true` when it gave up.
pub fn failed(
    tx: &Transaction<'_>,
    sources: &[Arc<dyn Source>],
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
    give_up(tx, sources, source, target, now, now + FAILED_FOR)?;
    Ok(true)
}

/// Counts the tries at a job from here, since the last of them got further than
/// those before it.
pub fn got_further(conn: &Connection, source: &str, target: i64) -> Result<()> {
    conn.prepare_cached("UPDATE jobs SET attempts = 0 WHERE source = ?1 AND target = ?2")?
        .execute(params![source, target])?;
    Ok(())
}

/// What a job is about, for the log: the words, or the id with any name
/// MusicBrainz has matched to it.
pub fn asked_for(conn: &Connection, source: &str, target: i64) -> Result<String> {
    let words = if source == RESOLVE {
        conn.prepare_cached("SELECT query FROM refs WHERE id = ?1")?
            .query_row([target], |r| json::<Query>(r, 0))
            .optional()?
            .flatten()
            .map(|query| query.to_string())
    } else {
        conn.prepare_cached("SELECT mbid, name FROM entities WHERE id = ?1")?
            .query_row([target], |r| {
                let (mbid, name): (String, Option<String>) = (r.get(0)?, r.get(1)?);
                Ok(name.map_or(mbid.clone(), |name| format!("{name} ({mbid})")))
            })
            .optional()?
    };
    Ok(words.unwrap_or_else(|| "dropped meanwhile".into()))
}

fn give_up(
    tx: &Transaction<'_>,
    sources: &[Arc<dyn Source>],
    source: &str,
    target: i64,
    now: i64,
    until: i64,
) -> Result<()> {
    if source == RESOLVE {
        tx.prepare_cached(GIVE_UP_REF)?
            .execute(params![target, until, now, RESOLVE])?;
        changes::note_ref(tx, target, false)?;
    } else {
        tx.prepare_cached(GIVE_UP)?
            .execute(params![target, source, now, until])?;
        changes::note(tx, sources, target, false, now)?;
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
            let held = entity(tx, kind, mbid)?;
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
            // An answer that no source names goes by this, and without it is none.
            let renamed = held.is_some_and(|held| {
                let mut found = held.facts.iter().filter_map(|f| f.found.as_ref());
                held.name.as_ref() != Some(name) && found.all(|f| f.name.is_none())
            });
            if renamed {
                changes::note(tx, sources, id, true, now)?;
            }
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
    let meant = changes::meaning(tx, job.target)?;
    tx.prepare_cached(
        "UPDATE refs SET outcome = ?2, entity_id = ?3, candidates = ?4, expires_at = ?5,
             resolved_at = ?6,
             generation = coalesce((SELECT generation FROM revisions WHERE source = ?7), 0)
         WHERE id = ?1",
    )?
    .execute(params![
        job.target,
        outcome.as_str(),
        entity_id,
        candidates,
        now + spread(valid_for),
        now,
        RESOLVE
    ])?;
    tx.prepare_cached(DONE)?
        .execute(params![RESOLVE, job.target])?;
    let differs = changes::meaning(tx, job.target)? != meant;
    if changes::note_ref(tx, job.target, differs)?
        && let Some(id) = entity_id
        && !changes::finished(tx, sources, job.subject.kind(), id, now)?
    {
        changes::awaited(tx, id)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::registry;

    pub const LIMITS: Limits = Limits {
        entities: 1000,
        refs: 1000,
    };
    pub const RADIOHEAD: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";

    pub(super) struct Test {
        pub dir: tempfile::TempDir,
        pub conn: Connection,
        pub sources: Vec<Arc<dyn Source>>,
    }

    impl Test {
        pub fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let mut conn = Connection::open(dir.path().join("test.db")).unwrap();
            configure(&conn).unwrap();
            migrate(&mut conn).unwrap();
            changes::begin(&conn).unwrap();
            Self {
                dir,
                conn,
                sources: registry(None),
            }
        }

        pub fn source(&self, name: &str) -> Arc<dyn Source> {
            let found = self.sources.iter().find(|s| s.name() == name);
            found.expect("a registered source").clone()
        }

        pub fn ask(&mut self, kind: Kind, mbid: &str, priority: i64, limits: Limits, now: i64) {
            let work = [Work::NewEntity {
                kind,
                mbid: mbid.into(),
            }];
            let tx = write(&mut self.conn).unwrap();
            queue(&tx, &work, &self.sources, priority, limits, now).unwrap();
            tx.commit().unwrap();
        }

        pub fn radiohead(&self) -> Entity {
            entity(&self.conn, Kind::Artist, RADIOHEAD)
                .unwrap()
                .expect("asked for")
        }

        fn next(&self, source: &str, now: i64) -> Vec<String> {
            next_subjects(&self.conn, &*self.source(source), now)
                .unwrap()
                .into_iter()
                .map(|(_, subject)| subject.mbid)
                .collect()
        }

        pub fn answer(&mut self, source: &str, found: Option<Found>, now: i64) {
            let (source, id) = (self.source(source), self.radiohead().id);
            let tx = write(&mut self.conn).unwrap();
            answer(&tx, &self.sources, &*source, id, found.as_ref(), now).unwrap();
            tx.commit().unwrap();
        }

        pub fn fail(&mut self, source: &str, worth_retrying: bool, now: i64) -> bool {
            let id = self.radiohead().id;
            let tx = write(&mut self.conn).unwrap();
            let gave_up = failed(&tx, &self.sources, source, id, worth_retrying, now).unwrap();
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
        // By a clock since put back, which says nothing about the revision.
        test.answer("theaudiodb", None, 0);
        revise(&mut test);
        assert_ne!(expiry(&test, "theaudiodb"), SUPERSEDED);
    }

    /// Wikidata, with a revision of the test's choosing.
    pub struct Wikidata(pub i64);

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
    fn a_later_resolver_doubts_the_names_looked_up_before_it() {
        let mut test = Test::new();
        let query = Query::Artist {
            name: "Low".into(),
            albums: Vec::new(),
        };
        let tx = write(&mut test.conn).unwrap();
        let work = [Work::NewRef(query.clone())];
        queue(&tx, &work, &test.sources, INTERACTIVE, LIMITS, 1).unwrap();
        let look_up = || {
            let id = reference(&tx, &query.key()).unwrap().unwrap().id;
            push(&tx, RESOLVE, id, INTERACTIVE, 1).unwrap();
            let job = next_query(&tx, 1).unwrap().unwrap();
            resolved(&tx, &job, &Resolution::Missing, &[], LIMITS, 1).unwrap();
        };
        let expiry = || reference(&tx, &query.key()).unwrap().unwrap().expires_at;
        look_up();
        revise(&tx, &[], 1).unwrap();
        assert_ne!(expiry(), SUPERSEDED);
        revise(&tx, &[], 2).unwrap();
        assert_eq!(expiry(), SUPERSEDED);
        look_up();
        assert_ne!(expiry(), SUPERSEDED);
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
        let subjects = next_subjects(&test.conn, &*test.source("deezer"), 1).unwrap();
        assert_eq!(subjects[0].1.ids.deezer.as_deref(), Some("399"));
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
    fn a_try_that_got_further_is_not_held_against_a_job() {
        let mut test = Test::new();
        test.ask(Kind::Artist, RADIOHEAD, INTERACTIVE, LIMITS, 0);
        let id = test.radiohead().id;
        for _ in 0..3 {
            for _ in 1..MAX_ATTEMPTS {
                assert!(!test.fail("musicbrainz", true, 0));
            }
            got_further(&test.conn, "musicbrainz", id).unwrap();
        }
        while !test.fail("musicbrainz", true, 0) {}
    }

    #[test]
    fn the_log_says_what_was_asked_for() {
        let mut test = Test::new();
        test.ask(Kind::Artist, RADIOHEAD, INTERACTIVE, LIMITS, 0);
        let id = test.radiohead().id;
        let asked_for = |test: &Test, source, id| asked_for(&test.conn, source, id).unwrap();
        assert_eq!(asked_for(&test, "wikipedia", id), RADIOHEAD);
        let name = "UPDATE entities SET name = 'Radiohead'";
        test.conn.execute(name, []).unwrap();
        let named = format!("Radiohead ({RADIOHEAD})");
        assert_eq!(asked_for(&test, "wikipedia", id), named);

        let queries = [
            Query::Artist {
                name: "Low".into(),
                albums: vec!["Hey What".into()],
            },
            Query::Album {
                artist: "Low".into(),
                title: "Hey What".into(),
            },
        ];
        let tx = write(&mut test.conn).unwrap();
        let work = queries.clone().map(Work::NewRef);
        queue(&tx, &work, &test.sources, INTERACTIVE, LIMITS, 1).unwrap();
        tx.commit().unwrap();
        let words = queries.map(|query| {
            let id = reference(&test.conn, &query.key()).unwrap().unwrap().id;
            asked_for(&test, RESOLVE, id)
        });
        assert_eq!(words, ["Low", "Hey What by Low"]);
        assert_eq!(asked_for(&test, RESOLVE, 99), "dropped meanwhile");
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

    /// Long enough after nought for that to be long ago.
    const NOW: i64 = 1000 * DAY;

    fn asked_at(test: &Test, mbid: &str) -> i64 {
        let sql = "SELECT asked_at FROM entities WHERE mbid = ?1";
        test.conn.query_row(sql, [mbid], |r| r.get(0)).unwrap()
    }

    impl Test {
        /// Asked for so long ago, with nothing queued.
        fn held(&mut self, kind: Kind, mbid: &str, ago: i64) -> i64 {
            self.ask(kind, mbid, BACKGROUND, LIMITS, NOW - ago);
            self.conn.execute("DELETE FROM jobs", []).unwrap();
            let held = entity(&self.conn, kind, mbid).unwrap();
            held.expect("asked for").id
        }

        fn says(&mut self, source: &str, target: i64, expires_at: i64) {
            self.reports(source, target, Outcome::Missing, expires_at);
        }

        fn reports(&mut self, source: &str, target: i64, outcome: Outcome, expires_at: i64) {
            let sql = "INSERT OR REPLACE INTO facts
                (entity_id, source, outcome, fetched_at, expires_at) VALUES (?1, ?2, ?3, 0, ?4)";
            let params = params![target, source, outcome.as_str(), expires_at];
            self.conn.execute(sql, params).unwrap();
        }

        fn unanswered(&self, source: &str) -> Vec<i64> {
            self.unanswered_except(source, &[])
        }

        fn unanswered_except(&self, source: &str, except: &[i64]) -> Vec<i64> {
            unanswered(&self.conn, &*self.source(source), except, 2, NOW).unwrap()
        }

        fn list(&mut self, artist: i64, records: Option<&[&str]>, limits: Limits) {
            let records: Option<Vec<Candidate>> = records.map(|records| {
                let candidate = |mbid: &&str| Candidate {
                    mbid: mbid.to_string(),
                    name: mbid.to_string(),
                    disambiguation: None,
                };
                records.iter().map(candidate).collect()
            });
            let tx = write(&mut self.conn).unwrap();
            listed(&tx, artist, records.as_deref(), limits, NOW).unwrap();
            tx.commit().unwrap();
        }
    }

    #[test]
    fn idle_work_begins_with_what_was_asked_for_last_and_is_out_of_date() {
        let mut test = Test::new();
        let expired = test.held(Kind::Artist, "expired", 3 * DAY);
        let superseded = test.held(Kind::Artist, "superseded", DAY);
        let absent = test.held(Kind::Album, "absent", 2 * DAY);
        let fresh = test.held(Kind::Artist, "fresh", DAY);
        let forgotten = test.held(Kind::Artist, "forgotten", WANTED_FOR + DAY);
        test.says("wikidata", expired, NOW - 1);
        test.says("wikidata", superseded, SUPERSEDED);
        test.says("wikidata", fresh, NOW + 1);
        test.says("wikidata", forgotten, SUPERSEDED);
        assert_eq!(test.unanswered("wikidata"), [superseded, absent]);
        assert_eq!(
            test.unanswered_except("wikidata", &[superseded]),
            [absent, expired]
        );
        // It is asked about artists alone, and has answered about none.
        assert_eq!(
            test.unanswered_except("listenbrainz", &[fresh]),
            [superseded, expired]
        );
        assert_eq!(
            test.unanswered("wikipedia"),
            [fresh],
            "it needs what Wikidata says"
        );
    }

    #[test]
    fn idle_work_replaces_what_an_earlier_revision_said() {
        let mut test = Test::new();
        let artist = test.held(Kind::Artist, RADIOHEAD, DAY);
        for source in ["wikidata", "wikipedia"] {
            test.says(source, artist, NOW + 1);
        }
        assert!(test.unanswered("wikipedia").is_empty());
        let mut sources = registry(None);
        sources.retain(|s| s.name() != "wikidata");
        sources.push(Arc::new(Wikidata(99)));
        let tx = write(&mut test.conn).unwrap();
        revise(&tx, &sources, 1).unwrap();
        tx.commit().unwrap();
        assert_eq!(test.unanswered("wikidata"), [artist]);
        assert!(
            test.unanswered("wikipedia").is_empty(),
            "what it needs is out of date too"
        );
        test.answer("wikidata", None, NOW);
        assert_eq!(test.unanswered("wikipedia"), [artist]);
    }

    #[test]
    fn records_nobody_asked_for_come_last_and_are_asked_about_once() {
        let mut test = Test::new();
        let artist = test.held(Kind::Artist, RADIOHEAD, DAY);
        test.list(artist, Some(&["one", "two"]), LIMITS);
        assert_eq!(test.unanswered("musicbrainz"), [artist]);
        let records = test.unanswered_except("musicbrainz", &[artist]);
        assert_eq!(records.len(), 2);
        test.says("musicbrainz", artist, NOW + 1);
        assert_eq!(test.unanswered("musicbrainz"), records);
        test.says("musicbrainz", records[0], SUPERSEDED);
        assert_eq!(test.unanswered("musicbrainz"), records[1..]);
        // But for a failure, which says nothing, and so is tried again.
        test.reports("musicbrainz", records[1], Outcome::Failed, NOW + 1);
        assert!(test.unanswered("musicbrainz").is_empty());
        test.reports("musicbrainz", records[1], Outcome::Failed, NOW);
        assert_eq!(test.unanswered("musicbrainz"), records[1..]);
    }

    #[test]
    fn what_was_answered_since_it_was_chosen_is_not_asked_again() {
        let mut test = Test::new();
        let [one, two] = ["one", "two"].map(|mbid| test.held(Kind::Artist, mbid, DAY));
        let source = test.source("listenbrainz");
        let tx = write(&mut test.conn).unwrap();
        answer(&tx, &test.sources, &*source, one, None, NOW).unwrap();
        tx.commit().unwrap();
        let left = still_unanswered(&test.conn, &*source, &[one, two, 99], NOW).unwrap();
        let left: Vec<i64> = left.into_iter().map(|(target, _)| target).collect();
        assert_eq!(left, [two]);
    }

    #[test]
    fn an_artists_records_are_listed_once_and_again_after_a_failure() {
        let mut test = Test::new();
        let first = test.held(Kind::Artist, "first", DAY);
        let second = test.held(Kind::Artist, "second", 2 * DAY);
        test.held(Kind::Album, "album", 0);
        test.held(Kind::Artist, "forgotten", WANTED_FOR + DAY);
        let next = |test: &Test, except: &[i64], now| {
            let next = next_unlisted(&test.conn, except, LIMITS, now).unwrap();
            next.map(|(artist, _)| artist)
        };
        assert_eq!(next(&test, &[], NOW), Some(first));
        assert_eq!(next(&test, &[first], NOW), Some(second));
        test.list(first, Some(&[]), LIMITS);
        test.list(second, None, LIMITS);
        assert_eq!(next(&test, &[], NOW), None);
        assert_eq!(next(&test, &[], NOW + FAILED_FOR), Some(second));
    }

    #[test]
    fn records_nobody_asked_for_never_make_others_give_way() {
        let mut test = Test::new();
        let limits = Limits {
            entities: 10,
            refs: 10,
        };
        let artist = test.held(Kind::Artist, RADIOHEAD, DAY);
        let found: Vec<String> = (0..20).map(|n| format!("found {n}")).collect();
        let found: Vec<&str> = found.iter().map(String::as_str).collect();
        test.list(artist, Some(&found), limits);
        let count =
            |test: &Test, sql: &str| -> i64 { test.conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(count(&test, "SELECT count(*) FROM entities"), 9);
        let next = next_unlisted(&test.conn, &[], limits, NOW + LISTED_FOR).unwrap();
        assert!(next.is_none(), "there is no room for more");
        // They are what makes way, before the artist asked for long ago.
        for n in 0..9 {
            let new = format!("new {n}");
            test.ask(Kind::Album, &new, BACKGROUND, limits, NOW + n);
        }
        let unasked = "SELECT count(*) FROM entities WHERE asked_at = 0";
        assert_eq!(count(&test, unasked), 0);
        assert_eq!(asked_at(&test, RADIOHEAD), NOW - DAY);
    }

    #[test]
    fn a_record_found_first_counts_as_asked_for_once_a_name_leads_to_it() {
        let mut test = Test::new();
        let artist = test.held(Kind::Artist, RADIOHEAD, DAY);
        test.list(artist, Some(&["record"]), LIMITS);
        test.ask(Kind::Album, "record", INTERACTIVE, LIMITS, NOW);
        assert_eq!(asked_at(&test, "record"), NOW);
    }

    #[test]
    fn an_id_found_merged_with_nobody_waiting_keeps_its_place_and_its_answers() {
        let mut test = Test::new();
        let old = test.held(Kind::Artist, "old", DAY);
        test.says("wikidata", old, NOW + 1);
        let tx = write(&mut test.conn).unwrap();
        merged(&tx, old, RADIOHEAD, &test.sources, LIMITS, NOW).unwrap();
        tx.commit().unwrap();
        assert_eq!(asked_at(&test, RADIOHEAD), NOW - DAY);
        let held = entity(&test.conn, Kind::Artist, "old").unwrap().unwrap();
        assert_eq!(held.mbid, RADIOHEAD);
        assert!(held.jobs.is_empty());
        assert_eq!(held.facts.len(), 1);
        assert_eq!(held.facts[0].expires_at, SUPERSEDED);
        assert_eq!(test.unanswered("wikidata"), [held.id]);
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
