//! metamuse: music metadata from many sources, answered from one cache.

mod api;
mod idle;
mod lookup;
mod mcp;
mod model;
mod net;
mod server;
mod sources;
mod store;
mod worker;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use tokio::signal::unix::{Signal, SignalKind, signal};
use tracing_subscriber::EnvFilter;

/// How long the listener stays open after SIGTERM, while the proxy in front
/// learns that this instance is going.
const DRAIN: Duration = Duration::from_secs(5);
/// How long requests in flight then have to finish.
const FINISH: Duration = Duration::from_secs(10);

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Serve GraphQL at /graphql and MCP at /mcp
    Serve {
        /// Address to listen on
        #[arg(long, env = "BIND_ADDR", default_value = "127.0.0.1:8080")]
        bind: SocketAddr,
        /// Take each caller's address from the last X-Forwarded-For, as a
        /// proxy in front writes it
        #[arg(long, env = "BEHIND_PROXY")]
        behind_proxy: bool,
        /// A second address, for a proxy that publishes this: every request to
        /// it is logged and needs the key, and its callers' addresses are the
        /// proxy's word
        #[arg(long, env = "PUBLIC_BIND_ADDR", requires = "public_key")]
        public_bind: Option<SocketAddr>,
        /// What requests to the public address carry, as a bearer token
        #[arg(
            long,
            env = "PUBLIC_KEY",
            hide_env_values = true,
            requires = "public_bind"
        )]
        public_key: Option<String>,
        /// Answer requests without the key at the public address too, for anything
        /// but `changes`, which says what others asked about
        #[arg(long, env = "PUBLIC_OPEN", requires = "public_bind")]
        public_open: bool,
        /// Percent of each source's pace spent on improving what is held while
        /// nobody asks for anything. 0 switches that off
        #[arg(long, env = "IDLE_PERCENT", default_value_t = 25,
              value_parser = clap::value_parser!(u32).range(0..=50))]
        idle_percent: u32,
        #[command(flatten)]
        store: Store,
    },
    /// Speak MCP over stdin and stdout
    Stdio {
        #[command(flatten)]
        store: Store,
    },
    /// Print the GraphQL schema
    Schema,
}

#[derive(Args)]
struct Store {
    /// SQLite file holding the cache and the queue
    #[arg(long, env = "DATABASE_PATH", default_value = "metamuse.db")]
    database: PathBuf,
    /// Artists and albums to keep before the longest unasked for make way
    #[arg(long, env = "MAX_ENTITIES", default_value_t = 100_000,
          value_parser = clap::value_parser!(i64).range(1000..))]
    max_entities: i64,
    /// A Discogs personal access token. Discogs is not asked without one
    #[arg(long, env = "DISCOGS_TOKEN", hide_env_values = true)]
    discogs_token: Option<String>,
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        // stdout carries MCP.
        .with_writer(std::io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| "metamuse=info,warn".into()),
        )
        .init();
    if let Err(e) = run(Cli::parse()).await {
        tracing::error!("{e:#}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Schema => {
            let sdl = async_graphql::Schema::new(
                api::Query,
                async_graphql::EmptyMutation,
                async_graphql::EmptySubscription,
            )
            .sdl();
            println!("{sdl}");
            Ok(())
        }
        Command::Stdio { store } => {
            // It runs only as long as somebody is using it.
            let (schema, _workers) = open(store, 0).await?;
            mcp::stdio(schema).await
        }
        Command::Serve {
            bind,
            behind_proxy,
            public_bind,
            public_key,
            public_open,
            idle_percent,
            store,
        } => {
            let public_key = public_key.as_deref().map(key).transpose()?;
            // Before the database opens, so that a SIGTERM meanwhile is heard.
            let term = signal(SignalKind::terminate()).context("installing the SIGTERM handler")?;
            let (schema, _workers) = open(store, idle_percent).await?;
            let options = server::Options {
                behind_proxy,
                // A proxy passes on the name it is reached by.
                any_host: behind_proxy || !bind.ip().is_loopback(),
                access: server::Access::Anybody,
            };
            let (stopping, stopped) = tokio::sync::watch::channel(false);
            let mut serving = tokio::task::JoinSet::new();
            serving.spawn(listen(bind, schema.clone(), options, stopped.clone()).await?);
            if let Some((bind, key)) = public_bind.zip(public_key) {
                let options = server::Options {
                    behind_proxy: true,
                    any_host: true,
                    access: if public_open {
                        server::Access::Open(key.into())
                    } else {
                        server::Access::Key(key.into())
                    },
                };
                serving.spawn(listen(bind, schema, options, stopped).await?);
            }
            tokio::spawn({
                let stopping = stopping.clone();
                async move {
                    stop(term).await;
                    stopping.send_replace(true);
                }
            });
            let mut stopped = stopping.subscribe();
            tokio::select! {
                served = async {
                    while let Some(served) = serving.join_next().await {
                        served.context("serving")?.context("serving")?;
                    }
                    Ok(())
                } => served,
                () = async {
                    let _ = stopped.wait_for(|stopping| *stopping).await;
                    tokio::time::sleep(FINISH).await;
                } => {
                    tracing::warn!("requests were still open after {FINISH:?}");
                    Ok(())
                }
            }
        }
    }
}

async fn listen(
    bind: SocketAddr,
    schema: api::MusicSchema,
    options: server::Options,
    mut stopped: tokio::sync::watch::Receiver<bool>,
) -> Result<impl Future<Output = std::io::Result<()>> + use<>> {
    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .with_context(|| format!("binding {bind}"))?;
    tracing::info!(%bind, "listening");
    let app = server::router(schema, options).into_make_service_with_connect_info::<SocketAddr>();
    Ok(axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let _ = stopped.wait_for(|stopping| *stopping).await;
        })
        .into_future())
}

/// An empty key would let in anybody who sent an empty one. Checked here, since
/// clap's own message for a bad value quotes it.
fn key(key: &str) -> Result<String> {
    let key = key.trim();
    anyhow::ensure!(
        key.len() >= 16 && key.bytes().all(|b| b.is_ascii_graphic()),
        "PUBLIC_KEY must be at least 16 printable characters without spaces"
    );
    Ok(key.to_string())
}

async fn open(
    store: Store,
    idle_percent: u32,
) -> Result<(api::MusicSchema, tokio::task::JoinSet<()>)> {
    let db = store::Db::open(&store.database)
        .await
        .with_context(|| format!("opening {}", store.database.display()))?;
    let limits = store::Limits {
        entities: store.max_entities,
        // Several spellings lead to one thing, and a ref is small.
        refs: store.max_entities.saturating_mul(3),
    };
    let discogs = store.discogs_token.map(|token| token.trim().to_string());
    let sources = sources::registry(discogs.filter(|token| !token.is_empty()));
    let revised = sources.clone();
    db.run(move |c| {
        let tx = store::write(c)?;
        store::revise(&tx, &revised, sources::musicbrainz::RESOLVER)?;
        tx.commit()
    })
    .await
    .context("marking what older sources said")?;
    let service = lookup::Service::new(db, sources, limits);
    let net = net::Net::new(idle_percent).context("building the client")?;
    let workers = worker::start(&service, net);
    Ok((api::schema(service), workers))
}

/// Returns `DRAIN` after SIGTERM, or at once on Ctrl-C. As PID 1 in a scratch
/// image nothing installs a default handler, so without this SIGTERM is
/// ignored and every rollout waits out the grace period.
async fn stop(mut term: Signal) {
    tokio::select! {
        _ = term.recv() => {
            tracing::info!("SIGTERM, draining for {DRAIN:?}");
            tokio::time::sleep(DRAIN).await;
        }
        _ = tokio::signal::ctrl_c() => {}
    }
    tracing::info!("stopping");
}

/// musl's allocator, which the static Linux builds otherwise use, serialises
/// threads that allocate at once.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;
