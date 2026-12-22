//! Works through the queues: one task for each source, and one that turns
//! names into ids. A task asks one thing at a time, stores the answer, and with
//! nothing left to ask turns to [`idle`](crate::idle) work.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::idle::Idle;
use crate::lookup::{Service, now};
use crate::model::Found;
use crate::net::{FetchError, Net};
use crate::sources::musicbrainz::{self, Told};
use crate::sources::{Source, Subject};
use crate::store::{self, RESOLVE};

/// Between tries when the database itself fails.
const DATABASE_PAUSE: Duration = Duration::from_secs(5);
/// Of the names being looked up, how many keep what they were told between
/// tries. At a request a second and at most eight seconds between tries, no more
/// than ten of each priority can be between two; any others were evicted.
const MAX_UNFINISHED: usize = 32;

/// Starts every worker. They stop when the set is dropped, and lose nothing by
/// it: a job is on its queue until its answer is stored.
pub fn start(service: &Arc<Service>, net: Net) -> JoinSet<()> {
    let net = Arc::new(net);
    let mut workers = JoinSet::new();
    for source in service.sources.iter() {
        let (service, net, source) = (service.clone(), net.clone(), source.clone());
        workers.spawn(async move {
            let name = source.name();
            let mut changes = service.changes.subscribe();
            let mut idle = Idle::new(&service, &source, &net);
            loop {
                changes.mark_unchanged();
                let worked = match (fetch(&service, &net, &source).await, &mut idle) {
                    (Ok(true), idle) => {
                        if let Some(idle) = idle {
                            idle.was_busy();
                        }
                        service.changed();
                        Ok(true)
                    }
                    (Ok(false), Some(idle)) => idle.work(&service, &mut changes).await,
                    (fetched, _) => fetched,
                };
                match worked {
                    Ok(true) => {}
                    Ok(false) => wait(&service, name, &mut changes).await,
                    Err(e) => {
                        tracing::error!(source = name, error = format!("{e:#}"), "worker failed");
                        tokio::time::sleep(DATABASE_PAUSE).await;
                    }
                }
            }
        });
    }
    let service = service.clone();
    workers.spawn(async move {
        let mut changes = service.changes.subscribe();
        let mut unfinished = Unfinished::default();
        loop {
            changes.mark_unchanged();
            match resolve(&service, &net, &mut unfinished).await {
                Ok(true) => service.changed(),
                Ok(false) => wait(&service, RESOLVE, &mut changes).await,
                Err(e) => {
                    tracing::error!(source = RESOLVE, error = format!("{e:#}"), "worker failed");
                    tokio::time::sleep(DATABASE_PAUSE).await;
                }
            }
        }
    });
    workers
}

/// Waits for something to be queued or answered, or for a postponed job to
/// come due.
async fn wait(service: &Service, source: &'static str, changes: &mut watch::Receiver<()>) {
    let at = now();
    let due = service
        .db
        .run(move |c| store::next_retry(c, source, at))
        .await;
    let changed = async {
        // The sender lives in `service`, so this never fails.
        let _ = changes.changed().await;
    };
    match due {
        Ok(None) => changed.await,
        Ok(Some(due)) => {
            let wait = Duration::from_millis(u64::try_from(due - now()).unwrap_or(0));
            let _ = tokio::time::timeout(wait, changed).await;
        }
        Err(_) => tokio::time::sleep(DATABASE_PAUSE).await,
    }
}

/// Asks a source its next question. `false` when it has none.
async fn fetch(
    service: &Service,
    net: &Arc<Net>,
    source: &Arc<dyn Source>,
) -> anyhow::Result<bool> {
    let at = now();
    let next = source.clone();
    let subjects = service
        .db
        .run(move |c| store::next_subjects(c, &*next, at))
        .await?;
    if subjects.is_empty() {
        return Ok(false);
    }
    let (targets, subjects): (Vec<i64>, Vec<Subject>) = subjects.into_iter().unzip();
    let asked = {
        let (net, source) = (net.clone(), source.clone());
        guarded(async move { source.fetch(&net, &subjects).await }).await
    };
    match asked {
        Ok(answers) => store(service, source, targets, answers).await?,
        Err(e) => {
            failed(service, source.name(), targets, &e).await?;
        }
    }
    Ok(true)
}

/// Stores what a source said about each of `targets`.
pub async fn store(
    service: &Service,
    source: &Arc<dyn Source>,
    targets: Vec<i64>,
    answers: Vec<Option<Found>>,
) -> anyhow::Result<()> {
    let (source, sources) = (source.clone(), service.sources.clone());
    let (limits, at) = (service.limits, now());
    service
        .db
        .run(move |c| {
            let tx = store::write(c)?;
            for (target, found) in targets.iter().zip(&answers) {
                match found.as_ref().and_then(|f| f.merged_into.as_deref()) {
                    Some(id) => store::merged(&tx, *target, id, &sources, limits, at)?,
                    None => {
                        store::answer(&tx, &sources, &*source, *target, found.as_ref(), at)?;
                    }
                }
            }
            tx.commit()
        })
        .await
}

/// What names still to be tried again have been told, by their ref's id, which
/// is never used twice. In memory alone: after a restart they begin again.
#[derive(Default)]
struct Unfinished(VecDeque<(i64, Told)>);

impl Unfinished {
    fn take(&mut self, target: i64) -> Told {
        let at = self.0.iter().position(|(id, _)| *id == target);
        let held = at.and_then(|at| self.0.remove(at));
        held.map(|(_, told)| told).unwrap_or_default()
    }

    fn keep(&mut self, target: i64, told: Told) {
        self.0.push_back((target, told));
        if self.0.len() > MAX_UNFINISHED {
            self.0.pop_front();
        }
    }
}

async fn resolve(
    service: &Service,
    net: &Arc<Net>,
    unfinished: &mut Unfinished,
) -> anyhow::Result<bool> {
    let at = now();
    let Some(job) = service.db.run(move |c| store::next_query(c, at)).await? else {
        return Ok(false);
    };
    let mut told = unfinished.take(job.target);
    let reached = told.reached();
    let (asked, told) = {
        let (net, query) = (net.clone(), job.subject.clone());
        guarded(async move {
            let asked = musicbrainz::resolve(&net, &query, &mut told).await;
            Ok((asked, told))
        })
        .await
        .unwrap_or_else(|panicked| (Err(panicked), Told::default()))
    };
    match asked {
        Ok(resolution) => {
            let (sources, limits, at) = (service.sources.clone(), service.limits, now());
            service
                .db
                .run(move |c| {
                    let tx = store::write(c)?;
                    store::resolved(&tx, &job, &resolution, &sources, limits, at)?;
                    tx.commit()
                })
                .await?;
        }
        Err(e) => {
            let target = job.target;
            if told.reached() > reached {
                let further = move |c: &mut _| store::got_further(c, RESOLVE, target);
                service.db.run(further).await?;
            }
            if !failed(service, RESOLVE, vec![target], &e).await? {
                unfinished.keep(target, told);
            }
        }
    }
    Ok(true)
}

/// Puts off whatever a source could not answer about, or gives up on it for a
/// while where asking again is no use. Says whether it gave up on any.
pub async fn failed(
    service: &Service,
    source: &'static str,
    targets: Vec<i64>,
    error: &FetchError,
) -> anyhow::Result<bool> {
    let (sources, transient, at) = (service.sources.clone(), error.is_transient(), now());
    let gave_up = service
        .db
        .run(move |c| {
            let tx = store::write(c)?;
            let mut gave_up = Vec::new();
            for target in targets {
                if store::failed(&tx, &sources, source, target, transient, at)? {
                    gave_up.push(store::asked_for(&tx, source, target)?);
                }
            }
            tx.commit()?;
            Ok(gave_up)
        })
        .await?;
    if gave_up.is_empty() {
        tracing::debug!(source, %error, "to be retried");
    } else {
        let count = gave_up.len();
        tracing::warn!(source, %error, gave_up = count, asked_for = ?gave_up, "left out for now");
    }
    Ok(!gave_up.is_empty())
}

/// Runs a request in a task of its own, so that a parser that panics on
/// something unforeseen loses one answer and not the worker.
pub async fn guarded<T: Send + 'static>(
    request: impl Future<Output = Result<T, FetchError>> + Send + 'static,
) -> Result<T, FetchError> {
    // Dropped with the worker, so a request does not outlive it.
    let mut task = JoinSet::new();
    task.spawn(request);
    match task.join_next().await {
        Some(Ok(answer)) => answer,
        _ => Err(FetchError::Unreadable {
            host: "the parser".into(),
            reason: "it panicked".into(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_so_many_names_keep_what_they_were_told() {
        let mut unfinished = Unfinished::default();
        for target in 0..100 {
            unfinished.keep(target, Told::default());
        }
        assert_eq!(unfinished.0.len(), MAX_UNFINISHED);
        unfinished.take(99);
        assert_eq!(unfinished.0.len(), MAX_UNFINISHED - 1);
        assert_eq!(unfinished.0.back().map(|(id, _)| *id), Some(98));
    }
}
