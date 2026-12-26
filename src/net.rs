//! The only way out: every request to a source goes through [`Net`], which
//! paces each host on its own.
//!
//! A host has an interval between requests, and a refusal (429, any 5xx, a
//! dropped connection) pauses that host alone: for as long as `Retry-After`
//! says, else for twice as long after each refusal in a row. Callers ask for
//! nothing but an answer; how fast to ask is decided here.
//!
//! Requests that nobody is waiting for go through [`Net::idle`]. They keep to a
//! share of each host's pace, begin only when nobody has asked the host for a
//! while, and are dropped as soon as somebody does.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use reqwest::{RequestBuilder, StatusCode, header};
use serde::de::DeserializeOwned;
use tokio::sync::{Semaphore, watch};
use tokio::time::Instant;

/// Names the service and where to complain about it, to APIs. Wikimedia allows
/// 200 requests a minute to a client that says how to reach its owner, 10 to one
/// that does not.
const USER_AGENT: &str = concat!(
    "metamuse/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/radiosilence/metamuse)"
);
/// A publication's page is read for its owner, as a browser reads it for them,
/// so it is asked for as one.
const BROWSER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36";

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
/// How long after somebody's request to a host it counts as idle.
pub const QUIET: Duration = if cfg!(test) {
    Duration::from_millis(10)
} else {
    Duration::from_secs(30)
};
/// How long idle work leaves a host alone after a refusal, unless that names a
/// longer time. Each in a row that it meets itself doubles this, up to
/// `MAX_IDLE_PAUSE`. MusicBrainz can refuse half of what it is asked, for a limit
/// that everybody shares, so much longer would leave next to nothing done.
const IDLE_PAUSE: Duration = Duration::from_secs(60);
const MAX_IDLE_PAUSE: Duration = Duration::from_secs(60 * 60);

/// For how long idle work stops after so many refusals in a row.
pub fn idle_pause(refusals: u32) -> Duration {
    IDLE_PAUSE
        .saturating_mul(1 << (refusals.clamp(1, 16) - 1))
        .min(MAX_IDLE_PAUSE)
}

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
    // Publications, whose pages are for people, read no faster than a person
    // would.
    policy("pitchfork.com", 3000),
    policy("www.theguardian.com", 3000),
    policy("www.nme.com", 10_000),
    policy("www.slantmagazine.com", 5000),
    policy("drownedinsound.com", 3000),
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
    /// An idle request that was dropped, or not sent, for somebody's.
    #[error("{host} is wanted by somebody")]
    GaveWay { host: String },
}

impl FetchError {
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Unavailable { .. })
    }
}

struct Host {
    pace: Pace,
    permits: Semaphore,
    clock: Mutex<Clock>,
    /// Requests in line or under way that somebody is waiting for.
    callers: watch::Sender<usize>,
}

impl Host {
    fn called(&self) -> Called<'_> {
        self.callers.send_modify(|n| *n += 1);
        Called(&self.callers)
    }
}

struct Called<'a>(&'a watch::Sender<usize>);

impl Drop for Called<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}

#[derive(Clone, Copy)]
struct Pace {
    /// From one request to the next.
    interval: Duration,
    /// From one idle request to the next.
    idle: Duration,
    /// From somebody's request to an idle one.
    quiet: Duration,
}

/// When a host may next be asked. Takes the time rather than reading it, so
/// its arithmetic is tested without waiting.
struct Clock {
    next: Instant,
    /// As `next`, for an idle request, which waits for both.
    next_idle: Instant,
    refusals: Refusals,
    /// `refusals` before the last answer, in case that turns out to be one.
    before: Refusals,
}

/// In a row. Those of idle work are apart, since somebody waits through the
/// pause that the others make.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Refusals {
    asked: u32,
    idle: u32,
}

impl Clock {
    fn new(now: Instant, pace: Pace) -> Self {
        Self {
            next: now,
            next_idle: now + pace.quiet,
            refusals: Refusals::default(),
            before: Refusals::default(),
        }
    }

    /// Claims the next slot, or says when to try for it.
    fn take(&mut self, now: Instant, pace: Pace, idle: bool) -> Result<(), Instant> {
        let (next, rest) = if idle {
            (self.next.max(self.next_idle), pace.idle)
        } else {
            (self.next, pace.quiet)
        };
        if now < next {
            return Err(next);
        }
        self.next = now + pace.interval;
        self.next_idle = self.next_idle.max(now + rest);
        Ok(())
    }

    fn answered(&mut self) {
        self.before = std::mem::take(&mut self.refusals);
    }

    /// The last answer was a refusal in other words.
    fn refused_after_all(&mut self, now: Instant, pace: Pace, idle: bool) {
        self.refusals = self.before;
        self.refused(now, pace, None, idle);
    }

    fn refused(&mut self, now: Instant, pace: Pace, retry_after: Option<Duration>, idle: bool) {
        let Refusals { asked, idle: idly } = &mut self.refusals;
        let backoff = if idle {
            *idly = idly.saturating_add(1);
            pace.interval
        } else {
            *asked = asked.saturating_add(1);
            pace.interval
                .max(Duration::from_millis(500))
                .saturating_mul(1 << (*asked).min(16))
                .min(MAX_BACKOFF)
        };
        let pause = retry_after.map_or(backoff, |asked| asked.max(pace.interval).min(MAX_PAUSE));
        self.next = self.next.max(now + pause);
        self.next_idle = self.next_idle.max(now + idle_pause(self.refusals.idle));
    }
}

#[derive(Clone)]
pub struct Net {
    http: reqwest::Client,
    hosts: Arc<HashMap<&'static str, Host>>,
    /// A test's stand-in for every host, addressed `<base>/<host>/<path>`.
    stand_in: Option<String>,
    /// Of each host's pace, what idle requests may use.
    idle_percent: u32,
    /// Set where nobody is waiting for what this one asks.
    idle: Option<Arc<Idle>>,
}

struct Idle {
    host: &'static str,
    /// Requests to it that were answered.
    answered: AtomicUsize,
}

impl Net {
    /// `idle_percent` of each host's pace is for idle requests; at 0 there are
    /// none.
    pub fn new(idle_percent: u32) -> reqwest::Result<Self> {
        Ok(Self {
            http: client(true)?,
            hosts: hosts(idle_percent, |p| p.interval),
            stand_in: None,
            idle_percent,
            idle: None,
        })
    }

    #[cfg(test)]
    pub fn against(base: String, idle_percent: u32) -> Self {
        Self {
            http: client(false).expect("static client configuration"),
            hosts: hosts(idle_percent, |_| Duration::ZERO),
            stand_in: Some(base),
            idle_percent,
            idle: None,
        }
    }

    /// The same hosts, for requests that nobody is waiting for by a source at
    /// `host`. `None` where there are to be none.
    pub fn idle(&self, host: &'static str) -> Option<Self> {
        (self.idle_percent > 0).then(|| Self {
            idle: Some(Arc::new(Idle {
                host,
                answered: AtomicUsize::new(0),
            })),
            ..self.clone()
        })
    }

    /// How many idle requests the source's own host has answered.
    pub fn answered(&self) -> usize {
        let idle = self.idle.as_ref();
        idle.map_or(0, |idle| idle.answered.load(Ordering::Relaxed))
    }

    /// Waits until `host` has a request to spare.
    pub async fn spare(&self, host: &str) {
        let Some(host) = self.hosts.get(host) else {
            return;
        };
        loop {
            let at = {
                let clock = host.clock.lock();
                clock.next.max(clock.next_idle)
            };
            if at <= Instant::now() {
                return;
            }
            tokio::time::sleep_until(at).await;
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

    /// Reads a publication's page at `https://<host><path>`, as a browser.
    pub async fn site(&self, host: &str, path: &str) -> Result<Option<String>, FetchError> {
        let request = self
            .http
            .get(self.address(host, path))
            .header(header::USER_AGENT, BROWSER_AGENT)
            .header(header::ACCEPT, "text/html,application/xhtml+xml,*/*;q=0.8")
            .header(header::ACCEPT_LANGUAGE, "en-GB,en;q=0.9");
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
        let Some(idle) = &self.idle else {
            let _called = host.called();
            return self.send(name, host, request).await;
        };
        let mut callers = host.callers.subscribe();
        let body = tokio::select! {
            biased;
            _ = callers.wait_for(|callers| *callers > 0) => Err(FetchError::GaveWay {
                host: name.to_string(),
            }),
            body = self.send(name, host, request) => body,
        };
        if body.is_ok() && name == idle.host {
            idle.answered.fetch_add(1, Ordering::Relaxed);
        }
        body
    }

    async fn send(
        &self,
        name: &str,
        host: &Host,
        request: RequestBuilder,
    ) -> Result<Option<Vec<u8>>, FetchError> {
        let _permit = host
            .permits
            .acquire()
            .await
            .expect("the semaphore is never closed");
        loop {
            let slot = host
                .clock
                .lock()
                .take(Instant::now(), host.pace, self.idle.is_some());
            match slot {
                Ok(()) => break,
                Err(at) => tokio::time::sleep_until(at).await,
            }
        }
        let unavailable = |reason: String, retry_after: Option<Duration>| {
            host.clock
                .lock()
                .refused(Instant::now(), host.pace, retry_after, self.idle.is_some());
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
            h.clock
                .lock()
                .refused_after_all(Instant::now(), h.pace, self.idle.is_some());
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
/// covers at archive.org, on whichever of its machines has them, and Drowned in
/// Sound its reviews at another name.
fn followed(host: &str) -> bool {
    POLICIES.iter().any(|p| p.host == host)
        || host == "archive.org"
        || host.ends_with(".archive.org")
        || host.ends_with(".bandcamp.com")
        || host == "www.drownedinsound.org"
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

fn hosts(
    idle_percent: u32,
    interval: impl Fn(&Policy) -> Duration,
) -> Arc<HashMap<&'static str, Host>> {
    let hosts = POLICIES.iter().map(|p| {
        let interval = interval(p);
        let pace = Pace {
            interval,
            idle: interval * 100 / idle_percent.max(1),
            quiet: QUIET,
        };
        let host = Host {
            pace,
            permits: Semaphore::new(p.concurrency),
            clock: Mutex::new(Clock::new(Instant::now(), pace)),
            callers: watch::Sender::new(0),
        };
        (p.host, host)
    });
    Arc::new(hosts.collect())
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
    const PACE: Pace = Pace {
        interval: SECOND,
        idle: Duration::from_secs(4),
        quiet: Duration::from_secs(30),
    };

    #[test]
    fn requests_to_a_host_are_spaced_by_its_interval() {
        let now = Instant::now();
        let mut clock = Clock::new(now, PACE);
        assert_eq!(clock.take(now, PACE, false), Ok(()));
        assert_eq!(clock.take(now, PACE, false), Err(now + SECOND));
        assert_eq!(clock.take(now + SECOND, PACE, false), Ok(()));
    }

    #[test]
    fn an_idle_request_waits_for_quiet_and_then_keeps_a_slower_pace() {
        let start = Instant::now();
        let mut clock = Clock::new(start, PACE);
        assert_eq!(clock.take(start, PACE, true), Err(start + PACE.quiet));
        let now = start + PACE.quiet;
        assert_eq!(clock.take(now, PACE, true), Ok(()));
        assert_eq!(clock.take(now, PACE, true), Err(now + PACE.idle));
        // Somebody asks, and waits no longer than after any other request.
        assert_eq!(clock.take(now, PACE, false), Err(now + SECOND));
        let now = now + SECOND;
        assert_eq!(clock.take(now, PACE, false), Ok(()));
        assert_eq!(clock.take(now, PACE, true), Err(now + PACE.quiet));
    }

    #[test]
    fn refusals_in_a_row_double_the_pause_up_to_a_limit() {
        let now = Instant::now();
        let mut clock = Clock::new(now, PACE);
        clock.refused(now, PACE, None, false);
        assert_eq!(clock.next, now + 2 * SECOND);
        clock.refused(now, PACE, None, false);
        assert_eq!(clock.next, now + 4 * SECOND);
        for _ in 0..40 {
            clock.refused(now, PACE, None, false);
        }
        assert_eq!(clock.next, now + MAX_BACKOFF);
        assert_eq!(clock.next_idle, now + IDLE_PAUSE);
        clock.answered();
        assert_eq!(clock.refusals, Refusals::default());
    }

    #[test]
    fn refusals_of_idle_work_pause_it_for_longer_and_nobody_else() {
        let now = Instant::now();
        let mut clock = Clock::new(now, PACE);
        for _ in 0..12 {
            clock.refused(now, PACE, None, false);
        }
        // Long after, with the host still down.
        let now = now + 2 * MAX_BACKOFF;
        for times in [1, 2, 4, 8] {
            clock.refused(now, PACE, None, true);
            assert_eq!(clock.next_idle, now + times * IDLE_PAUSE);
            assert_eq!(clock.take(now, PACE, false), Err(now + SECOND));
        }
        for _ in 0..40 {
            clock.refused(now, PACE, None, true);
        }
        assert_eq!(clock.next_idle, now + MAX_IDLE_PAUSE);
        // The host's own word, which holds for everybody.
        let asked = 2 * MAX_IDLE_PAUSE;
        clock.refused(now, PACE, Some(asked), true);
        assert_eq!(clock.take(now, PACE, true), Err(now + asked));
    }

    #[test]
    fn a_refusal_sent_as_an_answer_doubles_the_pause_too() {
        let now = Instant::now();
        let mut clock = Clock::new(now, PACE);
        for pause in [2, 4, 8] {
            clock.answered();
            clock.refused_after_all(now, PACE, false);
            assert_eq!(clock.next, now + pause * SECOND);
        }
    }

    #[test]
    fn retry_after_is_honoured_over_the_backoff() {
        let now = Instant::now();
        let mut clock = Clock::new(now, PACE);
        clock.refused(now, PACE, Some(90 * SECOND), false);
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
        let net = Net::new(0).unwrap();
        let answer = net.get::<serde_json::Value>("example.com", "/", &[]).await;
        assert!(matches!(answer, Err(FetchError::Rejected { .. })));
    }
}
