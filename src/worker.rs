//! Works through the queues: one task for each source, and one that turns
//! names into ids. A task asks one thing at a time, stores the answer, and with
//! nothing left to ask turns to [`idle`](crate::idle) work.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::idle::Idle;
use crate::lookup::{Service, now};
use crate::model::Found;
use crate::net::{FetchError, Net};
use crate::sources::{Source, Subject, musicbrainz};
use crate::store::{self, RESOLVE};

/// Between tries when the database itself fails.
const DATABASE_PAUSE: Duration = Duration::from_secs(5);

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
        loop {
            changes.mark_unchanged();
            match resolve(&service, &net).await {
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
        Err(e) => failed(service, source.name(), targets, &e).await?,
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
                    None => store::answer(&tx, &*source, *target, found.as_ref(), at)?,
                }
            }
            tx.commit()
        })
        .await
}

async fn resolve(service: &Service, net: &Arc<Net>) -> anyhow::Result<bool> {
    let at = now();
    let Some(job) = service.db.run(move |c| store::next_query(c, at)).await? else {
        return Ok(false);
    };
    let asked = {
        let (net, query) = (net.clone(), job.subject.clone());
        guarded(async move { musicbrainz::resolve(&net, &query).await }).await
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
        Err(e) => failed(service, RESOLVE, vec![job.target], &e).await?,
    }
    Ok(true)
}

/// Puts off whatever a source could not answer about, or gives up on it for a
/// while where asking again is no use.
pub async fn failed(
    service: &Service,
    source: &'static str,
    targets: Vec<i64>,
    error: &FetchError,
) -> anyhow::Result<()> {
    let (transient, at) = (error.is_transient(), now());
    let gave_up = service
        .db
        .run(move |c| {
            let tx = store::write(c)?;
            let mut gave_up = 0;
            for target in targets {
                gave_up += usize::from(store::failed(&tx, source, target, transient, at)?);
            }
            tx.commit()?;
            Ok(gave_up)
        })
        .await?;
    if gave_up > 0 {
        tracing::warn!(source, %error, gave_up, "left out for now");
    } else {
        tracing::debug!(source, %error, "to be retried");
    }
    Ok(())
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
