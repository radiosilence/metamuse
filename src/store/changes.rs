//! What has changed since a position, for clients that keep their own copy of
//! answers.
//!
//! A change takes the next number in the transaction that stores it. There is
//! one writer, so no number appears after a later one has been read. Something
//! that changes again moves to its new number, ahead of any reader.

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, Result, Transaction, params};

use super::{Outcome, RESOLVE, SUPERSEDED, counts, json, kind};
use crate::model::{Kind, Query};
use crate::sources::Source;

/// How far a client has read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Position {
    /// The run of the service that gave it out.
    run: String,
    read: i64,
    /// The last number there was at the time: past `read` where there was more.
    /// What had moved beyond `read` by then was not shown, so a backup without
    /// all of it cannot be read on from.
    of: i64,
}

impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}-{}", self.run, self.read, self.of)
    }
}

impl FromStr for Position {
    type Err = ();

    fn from_str(text: &str) -> std::result::Result<Self, ()> {
        let mut parts = text.splitn(3, '-');
        let mut part = || parts.next().ok_or(());
        let run = part()?.to_string();
        let mut number = || part()?.parse::<u32>().map(i64::from).map_err(|_| ());
        let (read, of) = (number()?, number()?);
        (read <= of).then_some(Self { run, read, of }).ok_or(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Change {
    pub of: Changed,
    /// Whether every source had answered.
    pub finished: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Changed {
    Entity { kind: Kind, mbid: String },
    Words(Query),
}

#[derive(Debug)]
pub struct Page {
    pub changes: Vec<Change>,
    pub position: Position,
    pub more: bool,
}

/// Marks a start of the service. Run once, before anything is stored.
pub fn begin(conn: &Connection) -> Result<()> {
    conn.execute(
        "INSERT INTO runs (mark, last) SELECT lower(hex(randomblob(8))),
             coalesce((SELECT last FROM runs ORDER BY id DESC LIMIT 1), 0)",
        [],
    )?;
    Ok(())
}

const LIST: &str = "SELECT changed, awaited = 0, kind, mbid, NULL FROM entities
        WHERE changed > ?1 AND changed > 0
    UNION ALL
    SELECT r.changed, r.awaited = 0 AND coalesce(e.awaited, 0) = 0, NULL, NULL, r.query
        FROM refs r LEFT JOIN entities e ON e.id = r.entity_id
        WHERE r.changed > ?1 AND r.changed > 0
    ORDER BY 1 LIMIT ?2";

/// Up to `limit` changes after a position, or without one, where to begin.
/// `None` for a position that this database never gave out, or has lost.
pub fn since(conn: &Connection, after: Option<&Position>, limit: usize) -> Result<Option<Page>> {
    let (run, last): (String, i64) = conn
        .prepare_cached("SELECT mark, last FROM runs ORDER BY id DESC LIMIT 1")?
        .query_row([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let read = match after {
        None => last,
        Some(after) => {
            let end = if after.run == run {
                Some(last)
            } else {
                conn.prepare_cached("SELECT last FROM runs WHERE mark = ?1")?
                    .query_row([&after.run], |r| r.get(0))
                    .optional()?
            };
            if end.is_none_or(|end| after.of > end) {
                return Ok(None);
            }
            after.read
        }
    };
    let mut listed: Vec<(i64, Change)> = Vec::new();
    if read < last {
        listed = conn
            .prepare_cached(LIST)?
            .query_map(
                params![read, i64::try_from(limit + 1).unwrap_or(i64::MAX)],
                |r| {
                    let of = match json(r, 4)? {
                        Some(query) => Changed::Words(query),
                        None => Changed::Entity {
                            kind: kind(r, 2)?,
                            mbid: r.get(3)?,
                        },
                    };
                    let finished = r.get(1)?;
                    Ok((r.get(0)?, Change { of, finished }))
                },
            )?
            .collect::<Result<_>>()?;
    }
    let more = listed.len() > limit;
    listed.truncate(limit);
    let read = match listed.last() {
        Some((number, _)) if more => *number,
        _ => last,
    };
    Ok(Some(Page {
        changes: listed.into_iter().map(|(_, change)| change).collect(),
        position: Position {
            run,
            read,
            of: last,
        },
        more,
    }))
}

fn number(tx: &Transaction<'_>) -> Result<i64> {
    tx.prepare_cached(
        "UPDATE runs SET last = last + 1 WHERE id = (SELECT max(id) FROM runs) RETURNING last",
    )?
    .query_row([], |r| r.get(0))
}

/// Whether every source has answered about an entity, as a lookup would say.
pub(super) fn finished(
    conn: &Connection,
    sources: &[Arc<dyn Source>],
    kind: Kind,
    target: i64,
    now: i64,
) -> Result<bool> {
    let mut held = conn.prepare_cached(
        "SELECT f.outcome, CASE WHEN f.generation < r.generation THEN ?3 ELSE f.expires_at END
         FROM facts f INDEXED BY facts_validity LEFT JOIN revisions r ON r.source = f.source
         WHERE f.source = ?1 AND f.entity_id = ?2",
    )?;
    for source in sources.iter().filter(|s| s.kinds().contains(&kind)) {
        let answered = held
            .query_row(params![source.name(), target, SUPERSEDED], |r| {
                let outcome = Outcome::read(&r.get::<_, String>(0)?);
                Ok(counts(outcome, r.get(1)?, now))
            })
            .optional()?;
        if answered != Some(true) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Lists an entity, and every id merged into it, where what a caller sees of it
/// `differs`, or where it is finished and somebody was told that it was not.
pub(super) fn note(
    tx: &Transaction<'_>,
    sources: &[Arc<dyn Source>],
    target: i64,
    differs: bool,
    now: i64,
) -> Result<()> {
    let held: Option<(Kind, bool)> = tx
        .prepare_cached("SELECT kind, awaited FROM entities WHERE id = ?1 AND merged_into IS NULL")?
        .query_row([target], |r| Ok((kind(r, 0)?, r.get(1)?)))
        .optional()?;
    let Some((kind, awaited)) = held.filter(|(_, awaited)| differs || *awaited) else {
        return Ok(());
    };
    let finished = finished(tx, sources, kind, target, now)?;
    if !differs && !(awaited && finished) {
        return Ok(());
    }
    let ids: Vec<i64> = tx
        .prepare_cached("SELECT id FROM entities WHERE id = ?1 OR merged_into = ?1")?
        .query_map([target], |r| r.get(0))?
        .collect::<Result<_>>()?;
    for id in ids {
        tx.prepare_cached("UPDATE entities SET changed = ?2, awaited = ?3 WHERE id = ?1")?
            .execute(params![id, number(tx)?, !finished])?;
    }
    Ok(())
}

/// Somebody is being told that an entity is unfinished.
pub(super) fn awaited(tx: &Transaction<'_>, target: i64) -> Result<()> {
    tx.prepare_cached("UPDATE entities SET awaited = 1 WHERE id = ?1 OR merged_into = ?1")?
        .execute([target])?;
    Ok(())
}

/// What some words mean: how looking them up went, and to which entity or
/// candidates it led.
#[derive(PartialEq, Eq)]
pub(super) struct Meaning(Option<String>, Option<i64>, Option<String>);

pub(super) fn meaning(conn: &Connection, target: i64) -> Result<Option<Meaning>> {
    conn.prepare_cached(
        "SELECT r.outcome, coalesce(e.merged_into, e.id), r.candidates
         FROM refs r LEFT JOIN entities e ON e.id = r.entity_id WHERE r.id = ?1",
    )?
    .query_row([target], |r| Ok(Meaning(r.get(0)?, r.get(1)?, r.get(2)?)))
    .optional()
}

/// As [`note`], for some words. Says whether it listed them.
pub(super) fn note_ref(tx: &Transaction<'_>, target: i64, differs: bool) -> Result<bool> {
    let awaited: Option<bool> = tx
        .prepare_cached("SELECT awaited FROM refs WHERE id = ?1 AND outcome <> 'failed'")?
        .query_row([target], |r| r.get(0))
        .optional()?;
    let listed = awaited.is_some_and(|awaited| differs || awaited);
    if listed {
        tx.prepare_cached("UPDATE refs SET changed = ?2, awaited = 0 WHERE id = ?1")?
            .execute([target, number(tx)?])?;
    }
    Ok(listed)
}

/// Somebody is being told that some words are being looked up again. They have
/// been already if they are no longer in doubt.
pub(super) fn awaited_ref(tx: &Transaction<'_>, target: i64) -> Result<()> {
    let doubted = tx
        .prepare_cached(
            "UPDATE refs SET awaited = 1 WHERE id = ?1 AND (expires_at = ?3 OR generation <
                 coalesce((SELECT generation FROM revisions WHERE source = ?2), 0))",
        )?
        .execute(params![target, RESOLVE, SUPERSEDED])?;
    if doubted == 0 {
        note_ref(tx, target, true)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
