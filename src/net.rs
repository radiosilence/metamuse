//! The only way out: every request to a source goes through [`Net`], which
//! paces each host on its own.
//!
//! A host has an interval between requests, and a refusal (429, any 5xx, a
//! dropped connection) pauses that host alone: for as long as `Retry-After`
//! says, else for twice as long after each refusal in a row. Callers ask for
//! nothing but an answer; how fast to ask is decided here.

use std::collections::HashMap;
use std::time::Duration;

use parking_lot::Mutex;
use reqwest::{RequestBuilder, StatusCode, header};
use serde::de::DeserializeOwned;
use tokio::sync::Semaphore;
use tokio::time::Instant;

/// Names the service and where to complain about it. Wikimedia allows 200
/// requests a minute to a client that says how to reach its owner, 10 to one
/// that does not.
const USER_AGENT: &str = concat!(
    "metamuse/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/radiosilence/metamuse)"
);

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_REDIRECTS: usize = 5;
/// The largest answer seen is an artist's recordings at 1.5 MB; past this a
/// response is a mistake or an attack.
const MAX_BODY: usize = 8 * 1024 * 1024;
/// The longest a host is left alone, whatever its `Retry-After` says.
const MAX_PAUSE: Duration = Duration::from_secs(24 * 60 * 60);
/// The longest pause for refusals that name no time.
const MAX_BACKOFF: Duration = Duration::from_secs(10 * 60);

pub struct Policy {
    pub host: &'static str,
    /// Between the start of one request and the next.
    pub interval: Duration,
    pub concurrency: usize,
}

const fn policy(host: &'static str, interval_ms: u64) -> Policy {
    Policy {
        host,
        interval: Duration::from_millis(interval_ms),
        concurrency: 1,
    }
}

/// Every host that may be asked. One not listed here is refused.
const POLICIES: &[Policy] = &[
    // One request a second, and it answers 503 to some of those.
    policy("musicbrainz.org", 1100),
    policy("www.wikidata.org", 500),
    // 200 requests a minute, one at a time.
    policy("en.wikipedia.org", 350),
    policy("commons.wikimedia.org", 350),
    policy("coverartarchive.org", 500),
    policy("labs.api.listenbrainz.org", 1000),
    policy("critiquebrainz.org", 1000),
    // 50 requests in 5 seconds.
    policy("api.deezer.com", 200),
    // About 20 requests a minute.
    policy("itunes.apple.com", 3100),
    // 30 requests a minute on the free key.
    policy("www.theaudiodb.com", 2100),
    // 60 requests a minute to a token, which others may be using too.
    policy("api.discogs.com", 2100),
    // Names no limit. Each artist's pages are at a name of their own before it.
    policy("bandcamp.com", 1000),
];

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    /// Worth asking again, once the host's pause is over.
    #[error("{host} is unavailable: {reason}")]
    Unavailable { host: String, reason: String },
    /// Asking again changes nothing until this program or the source does.
    #[error("{host} rejected the request: {reason}")]
    Rejected { host: String, reason: String },
    /// As `Rejected`: the answer was not in the shape expected.
    #[error("{host} sent something unreadable: {reason}")]
    Unreadable { host: String, reason: String },
}

impl FetchError {
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Unavailable { .. })
    }
}

struct Host {
    interval: Duration,
    permits: Semaphore,
    clock: Mutex<Clock>,
}

/// When a host may next be asked. Takes the time rather than reading it, so
/// its arithmetic is tested without waiting.
struct Clock {
    next: Instant,
    refusals: u32,
    /// `refusals` before the last answer, in case that turns out to be one.
    before: u32,
}

impl Clock {
    /// Claims the next slot, or says when to try for it.
    fn take(&mut self, now: Instant, interval: Duration) -> Result<(), Instant> {
        if now < self.next {
            return Err(self.next);
        }
        self.next = now + interval;
        Ok(())
    }

    fn answered(&mut self) {
        self.before = std::mem::take(&mut self.refusals);
    }

    /// The last answer was a refusal in other words.
    fn refused_after_all(&mut self, now: Instant, interval: Duration) {
        self.refusals = self.before;
        self.refused(now, interval, None);
    }

    fn refused(&mut self, now: Instant, interval: Duration, retry_after: Option<Duration>) {
        self.refusals = self.refusals.saturating_add(1);
        let backoff = interval
            .max(Duration::from_millis(500))
            .saturating_mul(1 << self.refusals.min(16))
            .min(MAX_BACKOFF);
        let pause = retry_after.map_or(backoff, |asked| asked.max(interval).min(MAX_PAUSE));
        self.next = self.next.max(now + pause);
    }
}

pub struct Net {
    http: reqwest::Client,
    hosts: HashMap<&'static str, Host>,
    /// A test's stand-in for every host, addressed `<base>/<host>/<path>`.
    stand_in: Option<String>,
}

impl Net {
    pub fn new() -> reqwest::Result<Self> {
        Ok(Self {
            http: client(true)?,
            hosts: hosts(|p| p.interval),
            stand_in: None,
        })
    }

    #[cfg(test)]
    pub fn against(base: String) -> Self {
        Self {
            http: client(false).expect("static client configuration"),
            hosts: hosts(|_| Duration::ZERO),
            stand_in: Some(base),
        }
    }

    /// Reads JSON from `https://<host><path>`; `None` when it is not there.
    pub async fn get<T: DeserializeOwned>(
        &self,
        host: &str,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<Option<T>, FetchError> {
        let request = self.http.get(self.address(host, path)).query(query);
        self.json(host, request).await
    }

    /// Reads the page at `https://<name>.<host><path>`, at `host`'s pace.
    pub async fn page(
        &self,
        host: &str,
        name: &str,
        path: &str,
    ) -> Result<Option<String>, FetchError> {
        let request = self.http.get(self.address(&format!("{name}.{host}"), path));
        let body = self.body(host, request).await?;
        Ok(body.map(|body| String::from_utf8_lossy(&body).into_owned()))
    }

    /// As [`Net::get`], with the parameters in the body, for lists of ids too
    /// long for an address.
    pub async fn post<T: DeserializeOwned>(
        &self,
        host: &str,
        path: &str,
        form: &[(&str, &str)],
    ) -> Result<Option<T>, FetchError> {
        let request = self.http.post(self.address(host, path)).form(form);
        self.json(host, request).await
    }

    fn address(&self, host: &str, path: &str) -> String {
        match &self.stand_in {
            Some(base) => format!("{base}/{host}{path}"),
            None => format!("https://{host}{path}"),
        }
    }

    async fn json<T: DeserializeOwned>(
        &self,
        name: &str,
        request: RequestBuilder,
    ) -> Result<Option<T>, FetchError> {
        let Some(body) = self.body(name, request).await? else {
            return Ok(None);
        };
        serde_json::from_slice(&body)
            .map(Some)
            .map_err(|e| FetchError::Unreadable {
                host: name.to_string(),
                reason: e.to_string(),
            })
    }

    async fn body(
        &self,
        name: &str,
        request: RequestBuilder,
    ) -> Result<Option<Vec<u8>>, FetchError> {
        let host = self.hosts.get(name).ok_or_else(|| FetchError::Rejected {
            host: name.to_string(),
            reason: "not a host this service contacts".to_string(),
        })?;
        let _permit = host
            .permits
            .acquire()
            .await
            .expect("the semaphore is never closed");
        loop {
            let slot = host.clock.lock().take(Instant::now(), host.interval);
            match slot {
                Ok(()) => break,
                Err(at) => tokio::time::sleep_until(at).await,
            }
        }
        let unavailable = |reason: String, retry_after: Option<Duration>| {
            host.clock
                .lock()
                .refused(Instant::now(), host.interval, retry_after);
            FetchError::Unavailable {
                host: name.to_string(),
                reason,
            }
        };
        let mut response = match request.send().await {
            Ok(response) => response,
            // It answered, by sending us somewhere that is not listed.
            Err(e) if e.is_redirect() => {
                host.clock.lock().answered();
                return Err(FetchError::Rejected {
                    host: name.to_string(),
                    reason: "redirected elsewhere".to_string(),
                });
            }
            Err(e) => return Err(unavailable(e.without_url().to_string(), None)),
        };
        let status = response.status();
        if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
            let retry_after = response
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(retry_after);
            return Err(unavailable(status.to_string(), retry_after));
        }
        if status == StatusCode::NOT_FOUND {
            host.clock.lock().answered();
            return Ok(None);
        }
        if !status.is_success() {
            host.clock.lock().answered();
            return Err(FetchError::Rejected {
                host: name.to_string(),
                reason: status.to_string(),
            });
        }
        let mut body = Vec::new();
        loop {
            match response.chunk().await {
                Ok(None) => break,
                Ok(Some(chunk)) if body.len() + chunk.len() <= MAX_BODY => {
                    body.extend_from_slice(&chunk);
                }
                Ok(Some(_)) => {
                    return Err(FetchError::Unreadable {
                        host: name.to_string(),
                        reason: format!("more than {MAX_BODY} bytes"),
                    });
                }
                Err(e) => return Err(unavailable(e.without_url().to_string(), None)),
            }
        }
        host.clock.lock().answered();
        Ok(Some(body))
    }

    /// Pauses `host` for a refusal sent as something else: Wikimedia's come
    /// with a 200, and Apple's with a 403.
    pub fn refused(&self, host: &str, reason: String) -> FetchError {
        if let Some(h) = self.hosts.get(host) {
            h.clock.lock().refused_after_all(Instant::now(), h.interval);
        }
        FetchError::Unavailable {
            host: host.to_string(),
            reason,
        }
    }
}

/// How long one request to `host` occupies it, for estimating a queue.
pub fn interval(host: &str) -> Duration {
    POLICIES
        .iter()
        .find(|p| p.host == host)
        .map_or(Duration::from_secs(1), |p| p.interval)
}

/// Whether a redirect to `host` is followed. The Cover Art Archive keeps its
/// covers at archive.org, on whichever of its machines has them.
fn followed(host: &str) -> bool {
    POLICIES.iter().any(|p| p.host == host)
        || host == "archive.org"
        || host.ends_with(".archive.org")
        || host.ends_with(".bandcamp.com")
}

fn client(https_only: bool) -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(TIMEOUT)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() > MAX_REDIRECTS {
                attempt.error("too many redirects")
            } else if attempt.url().host_str().is_some_and(followed) {
                attempt.follow()
            } else {
                attempt.error("redirected to a host that is not listed")
            }
        }))
        .https_only(https_only)
        .build()
}

fn hosts(interval: impl Fn(&Policy) -> Duration) -> HashMap<&'static str, Host> {
    POLICIES
        .iter()
        .map(|p| {
            let host = Host {
                interval: interval(p),
                permits: Semaphore::new(p.concurrency),
                clock: Mutex::new(Clock {
                    next: Instant::now(),
                    refusals: 0,
                    before: 0,
                }),
            };
            (p.host, host)
        })
        .collect()
}

/// `Retry-After` in either of its forms, seconds or a date.
fn retry_after(value: &str) -> Option<Duration> {
    if let Ok(seconds) = value.trim().parse() {
        return Some(Duration::from_secs(seconds));
    }
    let at = jiff::fmt::rfc2822::parse(value.trim()).ok()?.timestamp();
    Some(Duration::try_from(at.duration_since(jiff::Timestamp::now())).unwrap_or(Duration::ZERO))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    fn clock(now: Instant) -> Clock {
        Clock {
            next: now,
            refusals: 0,
            before: 0,
        }
    }

    #[test]
    fn requests_to_a_host_are_spaced_by_its_interval() {
        let now = Instant::now();
        let mut clock = clock(now);
        assert_eq!(clock.take(now, SECOND), Ok(()));
        assert_eq!(clock.take(now, SECOND), Err(now + SECOND));
        assert_eq!(clock.take(now + SECOND, SECOND), Ok(()));
    }

    #[test]
    fn refusals_in_a_row_double_the_pause_up_to_a_limit() {
        let now = Instant::now();
        let mut clock = clock(now);
        clock.refused(now, SECOND, None);
        assert_eq!(clock.next, now + 2 * SECOND);
        clock.refused(now, SECOND, None);
        assert_eq!(clock.next, now + 4 * SECOND);
        for _ in 0..40 {
            clock.refused(now, SECOND, None);
        }
        assert_eq!(clock.next, now + MAX_BACKOFF);
        clock.answered();
        assert_eq!(clock.refusals, 0);
    }

    #[test]
    fn a_refusal_sent_as_an_answer_doubles_the_pause_too() {
        let now = Instant::now();
        let mut clock = clock(now);
        for pause in [2, 4, 8] {
            clock.answered();
            clock.refused_after_all(now, SECOND);
            assert_eq!(clock.next, now + pause * SECOND);
        }
    }

    #[test]
    fn retry_after_is_honoured_over_the_backoff() {
        let now = Instant::now();
        let mut clock = clock(now);
        clock.refused(now, SECOND, Some(90 * SECOND));
        assert_eq!(clock.next, now + 90 * SECOND);
    }

    #[test]
    fn retry_after_is_read_as_seconds_or_a_date() {
        assert_eq!(retry_after("120"), Some(120 * SECOND));
        assert_eq!(
            retry_after("Wed, 21 Oct 2015 07:28:00 GMT"),
            Some(Duration::ZERO)
        );
        assert_eq!(retry_after("soon"), None);
    }

    #[test]
    fn redirects_are_followed_only_to_known_hosts() {
        assert!(followed("ia800100.us.archive.org"));
        assert!(followed("musicbrainz.org"));
        assert!(!followed("notarchive.org"));
        assert!(!followed("10.0.0.1"));
    }

    #[tokio::test]
    async fn a_host_without_a_policy_is_never_contacted() {
        let net = Net::new().unwrap();
        let answer = net.get::<serde_json::Value>("example.com", "/", &[]).await;
        assert!(matches!(answer, Err(FetchError::Rejected { .. })));
    }
}
