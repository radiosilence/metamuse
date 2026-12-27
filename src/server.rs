//! HTTP: GraphQL at `/graphql`, MCP at `/mcp`, and `/healthz`.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::error_handling::HandleErrorLayer;
use axum::extract::{ConnectInfo, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{BoxError, Extension, Json, Router};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use tower::ServiceBuilder;
use tower::limit::GlobalConcurrencyLimitLayer;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::compression::CompressionLayer;
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::timeout::TimeoutLayer;

use crate::api::{self, MusicSchema};
use crate::lookup::{Caller, now};
use crate::mcp::Mcp;

/// A hundred refs with long names come to about 60 KiB.
const MAX_BODY: usize = 256 * 1024;
/// Longer than a lookup may wait, so that it answers for itself.
const TIMEOUT: Duration = Duration::from_secs(30);
/// Past this, requests are refused rather than queued.
const IN_FLIGHT: usize = 128;
/// A day at most, so that a new source is noticed.
const MAX_AGE: i64 = 24 * 60 * 60;

#[derive(Clone, Default)]
pub struct Options {
    /// Believe the last `X-Forwarded-For`, which a proxy in front wrote.
    pub behind_proxy: bool,
    /// Accept any `Host` for MCP. Off when listening on loopback, where a web
    /// page could otherwise reach it by rebinding its own name, unless a proxy
    /// is what connects.
    pub any_host: bool,
    pub access: Access,
}

/// Who may ask.
#[derive(Clone, Default)]
pub enum Access {
    /// Whoever can connect, all of whom are trusted.
    #[default]
    Anybody,
    /// Whoever sends this as `Authorization: Bearer`.
    Key(Arc<str>),
    /// Strangers as well, who are not told what others asked about.
    Open(Arc<str>),
}

pub fn router(schema: MusicSchema, options: Options) -> Router {
    let mut config = StreamableHttpServerConfig::default()
        // Each call stands alone, so there are no sessions for strangers to
        // pile up.
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(MAX_BODY);
    if options.any_host {
        config = config.disable_allowed_hosts();
    }
    let mcp = StreamableHttpService::new(
        {
            let mcp = Mcp::new(schema.clone());
            move || Ok(mcp.clone())
        },
        Arc::new(LocalSessionManager::default()),
        config,
    );
    Router::new()
        .route("/graphql", get(graphql_get).post(graphql_post))
        .with_state(schema)
        .nest_service("/mcp", mcp)
        .layer(
            ServiceBuilder::new()
                .layer(HandleErrorLayer::new(|_: BoxError| async {
                    (
                        StatusCode::SERVICE_UNAVAILABLE,
                        [(header::RETRY_AFTER, "1")],
                    )
                }))
                .load_shed()
                // One count for every route, which are layered separately.
                .layer(GlobalConcurrencyLimitLayer::new(IN_FLIGHT))
                .layer(TimeoutLayer::with_status_code(
                    StatusCode::REQUEST_TIMEOUT,
                    TIMEOUT,
                ))
                .layer(RequestBodyLimitLayer::new(MAX_BODY))
                .layer(CatchPanicLayer::new()),
        )
        // Outside the limits, so that what they refuse is logged.
        .layer(middleware::from_fn(move |request, next| {
            admit(options.clone(), request, next)
        }))
        // Outside the limit, so that a busy server is not restarted for it.
        .route("/healthz", get(|| async { "ok" }))
        .layer(CompressionLayer::new())
}

/// Works out who is asking and whether they may. Where there is a key, the
/// address was published, so what comes of each request is logged.
async fn admit(options: Options, mut request: Request, next: Next) -> Response {
    let address = address(options.behind_proxy, &request);
    let key = match &options.access {
        Access::Anybody => {
            let caller = address.map_or_else(Caller::local, |a| Caller::new(a, true));
            request.extensions_mut().insert(caller);
            return next.run(request).await;
        }
        Access::Key(key) | Access::Open(key) => key,
    };
    let given = request.headers().get(header::AUTHORIZATION);
    let trusted = given.is_some_and(|given| carries(given, key));
    // A wrong key is refused even so, or its owner would never hear of it.
    let welcome = trusted || (given.is_none() && matches!(options.access, Access::Open(_)));
    let caller = Caller::new(address.unwrap_or(Ipv4Addr::UNSPECIFIED.into()), trusted);
    request.extensions_mut().insert(caller);

    let began = Instant::now();
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let agent = request.headers().get(header::USER_AGENT).cloned();
    let response = if welcome {
        next.run(request).await
    } else {
        let challenge = [(header::WWW_AUTHENTICATE, "Bearer")];
        (StatusCode::UNAUTHORIZED, challenge).into_response()
    };
    tracing::info!(
        address = %caller.address,
        keyed = trusted,
        %method,
        ?path,
        status = response.status().as_u16(),
        ms = began.elapsed().as_millis() as u64,
        // Debug escapes what a caller wrote.
        agent = ?agent.unwrap_or_else(|| HeaderValue::from_static("")),
        "asked"
    );
    response
}

fn carries(given: &HeaderValue, key: &str) -> bool {
    let given = given.as_bytes().split_at_checked(7);
    given.is_some_and(|(scheme, given)| {
        scheme.eq_ignore_ascii_case(b"bearer ") && same(given, key.as_bytes())
    })
}

/// Takes as long whichever byte differs, so that its time gives no key away.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |all, (a, b)| all | (a ^ b)) == 0
}

fn address(behind_proxy: bool, request: &Request) -> Option<IpAddr> {
    let forwarded = behind_proxy
        .then(|| forwarded_for(request.headers()))
        .flatten();
    forwarded.or_else(|| {
        let peer = request.extensions().get::<ConnectInfo<SocketAddr>>();
        peer.map(|ConnectInfo(peer)| peer.ip())
    })
}

/// The last address is the one the proxy saw; those before it are only what
/// the client claimed.
fn forwarded_for(headers: &HeaderMap) -> Option<IpAddr> {
    let last = headers.get_all("x-forwarded-for").iter().next_back()?;
    last.to_str().ok()?.rsplit(',').next()?.trim().parse().ok()
}

async fn graphql_post(
    State(schema): State<MusicSchema>,
    Extension(caller): Extension<Caller>,
    Json(request): Json<async_graphql::Request>,
) -> Json<async_graphql::Response> {
    let (request, _) = api::prepare(request, caller);
    Json(schema.execute(request).await)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Params {
    query: String,
    variables: Option<String>,
    operation_name: Option<String>,
}

/// GraphQL over GET, which a client or proxy may cache: complete answers for
/// as long as the data in them stays fresh, anything else not at all.
async fn graphql_get(
    State(schema): State<MusicSchema>,
    Extension(caller): Extension<Caller>,
    headers: HeaderMap,
    Query(params): Query<Params>,
) -> Response {
    let mut request = async_graphql::Request::new(params.query);
    if let Some(variables) = params.variables.filter(|v| !v.is_empty()) {
        let Ok(variables) = serde_json::from_str(&variables) else {
            return (StatusCode::BAD_REQUEST, "variables are not JSON").into_response();
        };
        request = request.variables(async_graphql::Variables::from_json(variables));
    }
    if let Some(name) = params.operation_name {
        request = request.operation_name(name);
    }
    let (request, freshness) = api::prepare(request, caller);
    let response = schema.execute(request).await;
    let max_age = freshness
        .expires_at()
        .filter(|_| response.errors.is_empty())
        .map(|at| ((at - now()) / 1000).clamp(0, MAX_AGE));
    let Some(max_age) = max_age else {
        return ([(header::CACHE_CONTROL, "no-store")], Json(response)).into_response();
    };
    let body = match serde_json::to_vec(&response) {
        Ok(body) => body,
        Err(e) => {
            tracing::error!(error = %e, "a response could not be written");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let mut hasher = DefaultHasher::new();
    body.hash(&mut hasher);
    // Weak, since compression changes the bytes and not the meaning.
    let etag = format!("W/\"{:016x}\"", hasher.finish());
    let unchanged = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|held| held.split(',').any(|tag| tag.trim() == etag));
    let headers = [
        // A shared cache would hand it to callers without the key.
        (header::CACHE_CONTROL, format!("private, max-age={max_age}")),
        (header::ETAG, etag),
    ];
    if unchanged {
        return (StatusCode::NOT_MODIFIED, headers).into_response();
    }
    let json = HeaderValue::from_static("application/json");
    (headers, [(header::CONTENT_TYPE, json)], body).into_response()
}

#[cfg(test)]
mod tests;
