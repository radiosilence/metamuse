//! Lookups from end to end: the real workers, client and store, against one
//! local server standing in for every source.

use std::collections::HashMap;

use axum::http::{StatusCode, Uri};
use axum::response::IntoResponse;
use serde_json::{Value, json};
use tokio::task::JoinSet;

use super::*;
use crate::net::Net;
use crate::sources::registry;
use crate::worker;

pub const RADIOHEAD: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
pub const OK_COMPUTER: &str = "b1392450-e666-3926-a536-22c65f834433";
const LIMITS: Limits = Limits {
    entities: 1000,
    refs: 1000,
};
pub const LONG: Duration = Duration::from_secs(10);

/// Answers by host and path, and keeps count of what it was asked. A path may
/// be followed by `?` and words that have to be in the query.
#[derive(Clone, Default)]
pub struct StandIn {
    routes: Arc<Mutex<HashMap<String, (StatusCode, Value)>>>,
    asked: Arc<Mutex<Vec<String>>>,
    silent: Arc<Mutex<Option<String>>>,
    busy: Arc<Mutex<Option<Busy>>>,
    /// Path and query of every request that was not refused.
    answered: Arc<Mutex<Vec<String>>>,
}

/// A host that answers one request in so many.
struct Busy {
    host: &'static str,
    one_in: usize,
    asked: usize,
}

impl StandIn {
    /// From here on, `host` refuses all but one request in `one_in`.
    fn busy(&self, host: &'static str, one_in: usize) {
        *self.busy.lock() = Some(Busy {
            host,
            one_in,
            asked: 0,
        });
    }

    fn refuses(&self, path: &str) -> bool {
        let mut busy = self.busy.lock();
        let Some(busy) = busy.as_mut().filter(|busy| path.starts_with(busy.host)) else {
            return false;
        };
        busy.asked += 1;
        !busy.asked.is_multiple_of(busy.one_in)
    }

    /// The searches that were answered, in order.
    fn searches(&self) -> Vec<String> {
        let answered = self.answered.lock();
        let searches = answered.iter().filter(|path| path.contains("?query="));
        searches.cloned().collect()
    }

    pub fn on(&self, path: &str, body: Value) {
        self.fails(path, StatusCode::OK, body);
    }

    /// Never answers at this path, or at any where it is `None`.
    pub fn hangs(&self, path: Option<&str>) {
        *self.silent.lock() = path.map(Into::into);
    }

    pub fn fails(&self, path: &str, status: StatusCode, body: Value) {
        self.routes.lock().insert(path.into(), (status, body));
    }

    pub fn asked(&self, host: &str) -> usize {
        self.asked
            .lock()
            .iter()
            .filter(|p| p.starts_with(host))
            .count()
    }
}

pub struct Test {
    pub service: Arc<Service>,
    pub sources: StandIn,
    base: String,
    workers: JoinSet<()>,
    _tasks: JoinSet<()>,
    _dir: tempfile::TempDir,
}

impl Test {
    pub async fn new() -> Self {
        Self::idling(0).await
    }

    /// Spending so much of each host's pace on idle work.
    async fn idling(percent: u32) -> Self {
        let sources = StandIn::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let answering = sources.clone();
        let app = axum::Router::new().fallback(move |uri: Uri| {
            let path = uri.path().trim_start_matches('/').to_string();
            let query = uri.query().unwrap_or_default();
            let routes = answering.routes.lock();
            let narrower = routes.iter().find(|(route, _)| {
                route
                    .split_once('?')
                    .is_some_and(|(at, words)| at == path && query.contains(words))
            });
            let answer = narrower
                .map(|(_, answer)| answer)
                .or_else(|| routes.get(&path));
            let answer = answer.cloned();
            drop(routes);
            let silent = answering.silent.lock().as_ref() == Some(&path);
            let refused = answering.refuses(&path);
            if !refused {
                let asked = format!("{path}?{query}");
                answering.answered.lock().push(asked);
            }
            answering.asked.lock().push(path);
            async move {
                if refused {
                    let at_once = [("retry-after", "0")];
                    return (StatusCode::SERVICE_UNAVAILABLE, at_once).into_response();
                }
                if silent {
                    std::future::pending::<()>().await;
                }
                let (status, body) = answer.unwrap_or((StatusCode::NOT_FOUND, json!({})));
                (status, axum::Json(body)).into_response()
            }
        });
        let mut tasks = JoinSet::new();
        tasks.spawn(async move { axum::serve(listener, app).await.unwrap() });

        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("test.db")).await.unwrap();
        let service = Service::new(db, registry(None), LIMITS);
        let workers = worker::start(&service, Net::against(base.clone(), percent));
        Self {
            service,
            sources,
            base,
            workers,
            _tasks: tasks,
            _dir: dir,
        }
    }

    /// Stops the workers wherever they are, and starts others that do idle work.
    pub async fn restart(&mut self) {
        self.workers.shutdown().await;
        self.workers = worker::start(&self.service, Net::against(self.base.clone(), 50));
    }

    /// Knowing Radiohead and OK Computer, as MusicBrainz and the Cover Art
    /// Archive have them. No other source does.
    pub async fn stocked() -> Self {
        Self::new().await.stock()
    }

    /// As `stocked`, and improving what is held while nobody asks.
    pub async fn idle() -> Self {
        Self::idling(50).await.stock()
    }

    fn stock(self) -> Self {
        let test = self;
        test.sources.on(
            "musicbrainz.org/ws/2/artist",
            json!({"count": 1, "artists": [{"id": RADIOHEAD, "name": "Radiohead"}]}),
        );
        test.sources.on(
            &format!("musicbrainz.org/ws/2/artist/{RADIOHEAD}"),
            json!({"name": "Radiohead", "genres": [
                {"name": "art rock", "count": 30}, {"name": "alternative rock", "count": 43}
            ]}),
        );
        test.sources.on(
            &format!("musicbrainz.org/ws/2/release-group/{OK_COMPUTER}"),
            json!({"title": "OK Computer", "artist-credit": [
                {"name": "Radiohead", "artist": {"id": RADIOHEAD, "name": "Radiohead"}}
            ]}),
        );
        test.sources.on(
            &format!("coverartarchive.org/release-group/{OK_COMPUTER}"),
            json!({"images": [{"image": "https://x/1.png", "front": true, "approved": true}]}),
        );
        test
    }

    /// As `stocked`, and Wikidata knows Radiohead too.
    async fn identified() -> Self {
        let test = Self::stocked().await;
        let value = |value: &str| json!([{"mainsnak": {"datavalue": {"value": value}}}]);
        test.sources.on(
            "www.wikidata.org/w/api.php",
            json!({"query": {"search": [{"title": "Q1"}]}, "entities": {"Q1": {
                "id": "Q1",
                "sitelinks": {"enwiki": {"title": "Radiohead"}},
                "claims": {"P434": value(RADIOHEAD), "P18": value("Chosen.jpg")}
            }}}),
        );
        test
    }

    async fn outcome(&self, source: &'static str) -> String {
        let outcome = move |c: &mut rusqlite::Connection| {
            let outcome = "SELECT outcome FROM facts WHERE source = ?1";
            c.query_row(outcome, [source], |r| r.get(0))
        };
        self.service.db.run(outcome).await.unwrap()
    }

    pub async fn one(&self, ask: Ask, wait: Duration) -> Answer {
        let mut answers = self
            .service
            .lookup(vec![ask], Caller::local(), wait)
            .await
            .unwrap();
        assert_eq!(answers.len(), 1);
        answers.remove(0)
    }
}

pub fn radiohead() -> Ask {
    Ask::Entity {
        kind: Kind::Artist,
        mbid: RADIOHEAD.into(),
    }
}

fn artist(name: &str) -> Query {
    Query::Artist {
        name: name.into(),
        albums: Vec::new(),
    }
}

/// Radiohead, by name and three titles nobody has heard of. The name takes two
/// pages of results.
async fn searched_for() -> (Test, Ask) {
    let test = Test::stocked().await;
    let nothing = json!({"count": 0, "release-groups": []});
    let titles = "musicbrainz.org/ws/2/release-group";
    test.sources.on(titles, nothing);
    for (offset, id, name) in [(0, OK_COMPUTER, "On a Friday"), (1, RADIOHEAD, "Radiohead")] {
        test.sources.on(
            &format!("musicbrainz.org/ws/2/artist?offset={offset}"),
            json!({"count": 2, "artists": [{"id": id, "name": name}]}),
        );
    }
    let ask = Ask::Words(Query::Artist {
        name: "Radiohead".into(),
        albums: ["One", "Two", "Three"].map(Into::into).into(),
    });
    (test, ask)
}

/// Looks something up without the pause between one try at a job and the next.
async fn without_pauses(test: &Test, ask: Ask) -> Answer {
    let hurry = async {
        loop {
            let due =
                |c: &mut rusqlite::Connection| c.execute("UPDATE jobs SET not_before = 0", []);
            test.service.db.run(due).await.unwrap();
            test.service.changed();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        answer = test.one(ask, LONG) => answer,
        () = hurry => unreachable!("it goes on for ever"),
    }
}

#[tokio::test]
async fn a_refusal_costs_only_the_request_that_was_refused() {
    let (test, ask) = searched_for().await;
    test.sources.busy("musicbrainz.org", 2);
    let answer = without_pauses(&test, ask).await;
    assert_eq!(answer.status, LookupStatus::Ready);
    assert_eq!(answer.found.expect("by name").mbid, RADIOHEAD);
    let mut searches = test.sources.searches();
    assert_eq!(searches.len(), 5, "{searches:#?}");
    searches.sort();
    searches.dedup();
    assert_eq!(searches.len(), 5, "one was sent again after its answer");
}

#[tokio::test]
async fn a_name_that_takes_many_searches_has_as_many_tries_at_each() {
    let (test, ask) = searched_for().await;
    // Fifty-five refusals in all.
    test.sources.busy("musicbrainz.org", 12);
    let answer = without_pauses(&test, ask).await;
    assert_eq!(answer.found.expect("by name").mbid, RADIOHEAD);
    assert_eq!(test.sources.searches().len(), 5);
}

#[tokio::test]
async fn what_was_answered_is_forgotten_once_a_name_is_given_up_on() {
    let (test, ask) = searched_for().await;
    let second = "musicbrainz.org/ws/2/artist?offset=1";
    test.sources
        .fails(second, StatusCode::BAD_REQUEST, json!({}));
    let answer = test.one(ask.clone(), LONG).await;
    assert_eq!(answer.status, LookupStatus::Pending);
    let expire = |c: &mut rusqlite::Connection| c.execute("UPDATE refs SET expires_at = 0", []);
    test.service.db.run(expire).await.unwrap();
    test.one(ask, LONG).await;
    assert_eq!(test.sources.searches().len(), 10);
}

fn named(name: &str) -> Ask {
    Ask::Words(artist(name))
}

#[tokio::test]
async fn a_first_lookup_answers_at_once_and_says_when_to_come_back() {
    let test = Test::stocked().await;
    let answer = test.one(radiohead(), Duration::ZERO).await;
    assert_eq!(answer.status, LookupStatus::Pending);
    assert!(answer.retry_after.is_some());
    assert!(answer.expires_at.is_none());
}

#[tokio::test]
async fn an_artist_is_found_by_name_and_then_served_without_asking_anybody() {
    let test = Test::stocked().await;
    let answer = test.one(named("radiohead"), LONG).await;
    assert_eq!(answer.status, LookupStatus::Ready);
    let known = answer.found.expect("ready");
    assert_eq!((&*known.mbid, &*known.name), (RADIOHEAD, "Radiohead"));
    assert_eq!(known.all.genres, ["alternative rock", "art rock"]);

    let asked = test.sources.asked("");
    for ask in [named("RADIOHEAD"), radiohead()] {
        let again = test.one(ask, LONG).await;
        assert_eq!(again.status, LookupStatus::Ready);
    }
    assert_eq!(test.sources.asked(""), asked, "the cache was not used");
}

#[tokio::test]
async fn what_a_source_no_longer_asked_said_does_not_age_an_answer() {
    let test = Test::stocked().await;
    let before = test.one(radiohead(), LONG).await;
    let left = |c: &mut rusqlite::Connection| {
        c.execute(
            "INSERT INTO facts (entity_id, source, outcome, fetched_at, expires_at)
             SELECT id, 'discogs', 'failed', 0, 0 FROM entities",
            [],
        )
    };
    assert_eq!(test.service.db.run(left).await.unwrap(), 1);
    let after = test.one(radiohead(), LONG).await;
    assert_eq!(after.status, LookupStatus::Ready);
    assert_eq!(after.expires_at, before.expires_at);
}

#[tokio::test]
async fn a_name_two_artists_share_is_ambiguous_and_lists_them() {
    let test = Test::new().await;
    test.sources.on(
        "musicbrainz.org/ws/2/artist",
        json!({"count": 2, "artists": [
            {"id": "1", "name": "Low", "disambiguation": "US slowcore"},
            {"id": "2", "name": "Low"}
        ]}),
    );
    let answer = test.one(named("Low"), LONG).await;
    assert_eq!(answer.status, LookupStatus::Ambiguous);
    assert_eq!(answer.candidates.len(), 2);
    assert_eq!(
        answer.candidates[0].disambiguation.as_deref(),
        Some("US slowcore")
    );
}

#[tokio::test]
async fn an_id_nobody_knows_is_not_found_and_stays_so() {
    let test = Test::new().await;
    let answer = test.one(radiohead(), LONG).await;
    assert_eq!(answer.status, LookupStatus::NotFound);
    let asked = test.sources.asked("");
    test.one(radiohead(), LONG).await;
    assert_eq!(test.sources.asked(""), asked);
}

#[tokio::test]
async fn a_source_that_cannot_be_read_does_not_hold_up_the_rest() {
    let test = Test::stocked().await;
    test.sources.on(
        "www.theaudiodb.com/api/v1/json/123/artist-mb.php",
        json!("gibberish"),
    );
    test.sources.fails(
        "labs.api.listenbrainz.org/similar-artists/json",
        StatusCode::BAD_REQUEST,
        json!({}),
    );
    let answer = test.one(radiohead(), LONG).await;
    assert_eq!(answer.status, LookupStatus::Ready);
    assert!(answer.found.is_some());
}

#[tokio::test]
async fn a_busy_source_is_asked_again() {
    let test = Test::stocked().await;
    let path = format!("musicbrainz.org/ws/2/artist/{RADIOHEAD}");
    test.sources
        .fails(&path, StatusCode::SERVICE_UNAVAILABLE, json!({}));
    let answer = test.one(radiohead(), Duration::from_millis(600)).await;
    assert_ne!(answer.status, LookupStatus::Ready);
    test.sources.on(&path, json!({"name": "Radiohead"}));
    let answer = test.one(radiohead(), LONG).await;
    assert_eq!(answer.status, LookupStatus::Ready);
}

#[tokio::test]
async fn answers_come_back_in_the_order_asked() {
    let test = Test::stocked().await;
    let album = Ask::Entity {
        kind: Kind::Album,
        mbid: OK_COMPUTER.into(),
    };
    let asks = vec![album, Ask::Nothing, radiohead()];
    let answers = test
        .service
        .lookup(asks, Caller::local(), LONG)
        .await
        .unwrap();
    let names: Vec<Option<&str>> = answers
        .iter()
        .map(|a| a.found.as_ref().map(|k| k.name.as_str()))
        .collect();
    assert_eq!(names, [Some("OK Computer"), None, Some("Radiohead")]);
    assert_eq!(answers[1].status, LookupStatus::NotFound);
    let by = &answers[0].found.as_ref().expect("ready").all.artists;
    assert_eq!(by[0].mbid.as_deref(), Some(RADIOHEAD));
}

#[tokio::test]
async fn a_caller_past_its_allowance_is_put_off_and_others_are_not() {
    let test = Test::new().await;
    let new = |n: usize| Work::NewRef(artist(&n.to_string()));
    let mut work: Vec<Work> = (0..ALLOWANCE as usize + 10).map(new).collect();
    work.push(Work::TouchRef(1));
    let greedy = Caller::new("203.0.113.1".parse().unwrap(), false);
    test.service.allow(greedy, &mut work);
    assert_eq!(work.len(), ALLOWANCE as usize + 1);
    let mut work = vec![new(1)];
    let other = Caller::new("203.0.113.2".parse().unwrap(), false);
    test.service.allow(other, &mut work);
    assert_eq!(work.len(), 1);
}

#[tokio::test]
async fn a_newcomer_is_served_however_many_callers_there_are() {
    let test = Test::new().await;
    let new = || vec![Work::NewRef(artist("Low"))];
    for n in 0..=MAX_CALLERS as u32 {
        let mut work = new();
        let caller = Caller::new(std::net::Ipv4Addr::from(n).into(), false);
        test.service.allow(caller, &mut work);
        assert_eq!(work.len(), 1, "caller {n} was refused");
    }
    assert_eq!(test.service.callers.lock().len(), MAX_CALLERS);
}

#[tokio::test]
async fn an_id_that_was_merged_is_answered_under_the_current_one() {
    const OLD: &str = "d8777deb-67a6-4670-83a7-335667c31f49";
    let test = Test::stocked().await;
    test.sources.on(
        &format!("musicbrainz.org/ws/2/artist/{OLD}"),
        json!({"id": RADIOHEAD, "name": "Radiohead"}),
    );
    let old = Ask::Entity {
        kind: Kind::Artist,
        mbid: OLD.into(),
    };
    let answer = test.one(old, LONG).await;
    assert_eq!(answer.status, LookupStatus::Ready);
    let known = answer.found.expect("ready");
    assert_eq!(known.mbid, RADIOHEAD);
    assert_eq!(known.all.genres, ["alternative rock", "art rock"]);
}

#[tokio::test]
async fn a_source_never_asked_leaves_an_answer_incomplete() {
    let test = Test::stocked().await;
    test.one(radiohead(), LONG).await;
    let forget = |c: &mut rusqlite::Connection| {
        c.execute("DELETE FROM facts WHERE source = 'theaudiodb'", [])
    };
    test.service.db.run(forget).await.unwrap();
    let answer = test.one(radiohead(), Duration::ZERO).await;
    assert_eq!(answer.status, LookupStatus::Partial);
    assert_eq!(answer.expires_at, None);
    let answer = test.one(radiohead(), LONG).await;
    assert_eq!(answer.status, LookupStatus::Ready);
}

#[tokio::test]
async fn what_could_not_be_asked_is_waited_for_once_it_may_be_again() {
    let test = Test::stocked().await;
    let path = format!("coverartarchive.org/release-group/{OK_COMPUTER}");
    test.sources
        .fails(&path, StatusCode::BAD_REQUEST, json!({}));
    let album = || Ask::Entity {
        kind: Kind::Album,
        mbid: OK_COMPUTER.into(),
    };
    let without = test.one(album(), LONG).await;
    assert_eq!(without.status, LookupStatus::Ready);
    assert!(without.found.expect("named").all.images.is_empty());

    test.sources.on(
        &path,
        json!({"images": [{"image": "https://x/1.png", "front": true, "approved": true}]}),
    );
    let expire = |c: &mut rusqlite::Connection| {
        c.execute(
            "UPDATE facts SET expires_at = 1 WHERE outcome = 'failed'",
            [],
        )
    };
    assert_eq!(test.service.db.run(expire).await.unwrap(), 1);
    let meanwhile = test.one(album(), Duration::ZERO).await;
    assert_eq!(meanwhile.status, LookupStatus::Partial);
    assert_eq!(meanwhile.found.expect("still served").name, "OK Computer");
    let with = test.one(album(), LONG).await;
    assert_eq!(with.status, LookupStatus::Ready);
    assert_eq!(with.found.expect("ready").all.images.len(), 1);
}

#[tokio::test]
async fn a_name_whose_search_failed_is_waited_for_when_tried_again() {
    let test = Test::stocked().await;
    let path = "musicbrainz.org/ws/2/artist";
    test.sources.fails(path, StatusCode::BAD_REQUEST, json!({}));
    let answer = test.one(named("Radiohead"), LONG).await;
    assert_eq!(answer.status, LookupStatus::Pending);
    test.sources.on(
        path,
        json!({"count": 1, "artists": [{"id": RADIOHEAD, "name": "Radiohead"}]}),
    );
    let expire = |c: &mut rusqlite::Connection| c.execute("UPDATE refs SET expires_at = 0", []);
    test.service.db.run(expire).await.unwrap();
    let answer = test.one(named("Radiohead"), LONG).await;
    assert_eq!(answer.status, LookupStatus::Ready);
}

/// Every answer held as though it had been given a day ago.
async fn a_day_later(test: &Test) {
    let changed = test.service.db.run(|c| {
        c.execute_batch(
            "UPDATE facts SET fetched_at = fetched_at - 86400000;
             UPDATE refs SET resolved_at = resolved_at - 86400000;",
        )
    });
    changed.await.unwrap();
}

#[tokio::test]
async fn a_refresh_replaces_an_answer_but_not_one_just_given() {
    let test = Test::stocked().await;
    let first = test.one(radiohead(), LONG).await;
    assert_eq!(first.status, LookupStatus::Ready);
    let path = format!("musicbrainz.org/ws/2/artist/{RADIOHEAD}");
    test.sources.on(&path, json!({"name": "On a Friday"}));
    let asks = [radiohead()];
    let refresh = || test.service.refresh(&asks, Caller::local());

    refresh().await.unwrap();
    let soon = test.one(radiohead(), LONG).await;
    assert_eq!(soon.found.expect("known").name, "Radiohead");

    a_day_later(&test).await;
    refresh().await.unwrap();
    let old = test.one(radiohead(), Duration::ZERO).await;
    assert_eq!(old.status, LookupStatus::Partial);
    assert_eq!(old.found.expect("still served").name, "Radiohead");
    let new = test.one(radiohead(), LONG).await;
    assert_eq!(new.status, LookupStatus::Ready);
    assert_eq!(new.found.expect("known").name, "On a Friday");
}

#[tokio::test]
async fn a_refresh_looks_again_for_a_name_that_led_nowhere() {
    let test = Test::stocked().await;
    let search = "musicbrainz.org/ws/2/artist";
    test.sources.on(search, json!({"count": 0, "artists": []}));
    let missing = test.one(named("Radiohead"), LONG).await;
    assert_eq!(missing.status, LookupStatus::NotFound);
    test.sources.on(
        search,
        json!({"count": 1, "artists": [{"id": RADIOHEAD, "name": "Radiohead"}]}),
    );
    a_day_later(&test).await;
    let asks = [named("Radiohead")];
    test.service.refresh(&asks, Caller::local()).await.unwrap();
    let found = test.one(named("Radiohead"), LONG).await;
    assert_eq!(found.status, LookupStatus::Ready);
}

#[tokio::test]
async fn a_refresh_looks_again_for_a_name_that_led_to_the_wrong_artist() {
    let test = Test::stocked().await;
    let first = test.one(named("Radiohead"), LONG).await;
    assert_eq!(first.status, LookupStatus::Ready);
    let other = "11111111-71a5-4011-9441-d0b5e4122711";
    test.sources.on(
        "musicbrainz.org/ws/2/artist",
        json!({"count": 1, "artists": [{"id": other, "name": "Radiohead"}]}),
    );
    a_day_later(&test).await;
    let asks = [named("Radiohead")];
    test.service.refresh(&asks, Caller::local()).await.unwrap();
    let doubted = test.one(named("Radiohead"), Duration::ZERO).await;
    assert_eq!(doubted.status, LookupStatus::Partial);
    let found = test.one(named("Radiohead"), LONG).await;
    assert_eq!(found.found.expect("known").mbid, other);
}

#[tokio::test]
async fn text_under_no_licence_gives_way_to_an_article() {
    let test = Test::stocked().await;
    test.sources.on(
        "www.theaudiodb.com/api/v1/json/123/artist-mb.php",
        json!({"artists": [{"idArtist": "1", "strMusicBrainzID": RADIOHEAD,
                            "strBiographyEN": "A band."}]}),
    );
    let sources = |answer: Answer| -> Vec<String> {
        let texts = answer.found.expect("known").all.texts;
        texts.into_iter().map(|text| text.source).collect()
    };
    let without = test.one(radiohead(), LONG).await;
    assert_eq!(sources(without), ["TheAudioDB"]);

    test.sources.on(
        "www.wikidata.org/w/api.php",
        json!({"query": {"search": [{"title": "Q1"}]}, "entities": {"Q1": {
            "sitelinks": {"enwiki": {"title": "Radiohead"}},
            "claims": {"P434": [{"mainsnak": {"datavalue": {"value": RADIOHEAD}}}]}
        }}}),
    );
    test.sources.on(
        "en.wikipedia.org/w/api.php",
        json!({"query": {"pages": [{
            "extract": "Radiohead are an English rock band formed in Abingdon, Oxfordshire, in 1985.",
            "fullurl": "https://en.wikipedia.org/wiki/Radiohead"
        }]}}),
    );
    a_day_later(&test).await;
    let asks = [radiohead()];
    test.service.refresh(&asks, Caller::local()).await.unwrap();
    let with = test.one(radiohead(), LONG).await;
    assert_eq!(sources(with), ["Wikipedia"]);
}

#[tokio::test]
async fn a_failed_search_does_not_lose_the_photograph_wikidata_chose() {
    let test = Test::identified().await;
    let photograph = |name: &str| {
        json!({"title": format!("File:{name}"), "imageinfo": [{
            "mime": "image/jpeg", "width": 600, "height": 600, "url": format!("https://x/{name}")
        }]})
    };
    let commons = "commons.wikimedia.org/w/api.php";
    test.sources.on(
        &format!("{commons}?titles="),
        json!({"query": {"pages": [photograph("Chosen.jpg")]}}),
    );
    test.sources.on(
        &format!("{commons}?generator=search"),
        json!({"error": {"code": "badvalue", "info": "It cannot be searched."}}),
    );
    let answer = test.one(radiohead(), LONG).await;
    assert_eq!(answer.status, LookupStatus::Ready);
    let known = answer.found.expect("known");
    let urls: Vec<&str> = known.all.images.iter().map(|i| i.url.as_str()).collect();
    assert_eq!(urls, ["https://x/Chosen.jpg"]);
    // It is a failure still, and will be asked again.
    assert_eq!(test.outcome("commons_photographs").await, "failed");
    assert_eq!(known.unavailable, ["commons_photographs"]);

    test.sources
        .on(&format!("{commons}?generator=search"), json!({}));
    let expire = |c: &mut rusqlite::Connection| {
        c.execute(
            "UPDATE facts SET expires_at = 0 WHERE outcome = 'failed'",
            [],
        )
    };
    test.service.db.run(expire).await.unwrap();
    let answer = test.one(radiohead(), LONG).await;
    assert_eq!(answer.status, LookupStatus::Ready);
    assert!(answer.found.expect("known").unavailable.is_empty());
}

#[tokio::test]
async fn an_article_that_is_not_there_is_an_absence() {
    let test = Test::identified().await;
    let answer = test.one(radiohead(), LONG).await;
    assert_eq!(answer.status, LookupStatus::Ready);
    assert_eq!(test.outcome("wikipedia").await, "missing");
}

#[tokio::test]
async fn articles_on_an_artist_are_read_until_one_has_a_controversy() {
    let test = Test::identified().await;
    let page = |title: &str, extract: &str, notes: &str| {
        json!({"query": {"pages": [{
            "title": title,
            "extract": extract,
            "fullurl": "https://en.wikipedia.org/wiki/X",
            "revisions": [{"slots": {"main": {"content": notes}}}]
        }]}})
    };
    let notes = "== Life ==\n{{main|Personal life of Radiohead}}\n\
                 == Image ==\n{{main|Public image of Radiohead}}";
    let wikipedia = "en.wikipedia.org/w/api.php";
    test.sources
        .on(wikipedia, page("Radiohead", "A band.", notes));
    test.sources.on(
        &format!("{wikipedia}?titles=Personal"),
        page("Personal life of Radiohead", "They live.", ""),
    );
    test.sources.on(
        &format!("{wikipedia}?titles=Public"),
        page(
            "Public image of Radiohead",
            "They are seen.\n== Controversies ==\nThere was one.",
            "",
        ),
    );
    let answer = test.one(radiohead(), LONG).await;
    let controversies = answer.found.expect("known").all.controversies;
    let texts: Vec<&str> = controversies.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(texts, ["There was one."]);
}

#[test]
fn one_household_is_one_caller() {
    let caller = |a: &str| Caller::new(a.parse().unwrap(), false);
    assert_eq!(
        caller("2001:db8:1:200::1"),
        caller("2001:db8:1:2ff:ffff::9")
    );
    assert_ne!(caller("2001:db8:1:200::1"), caller("2001:db8:1:300::1"));
    assert_eq!(caller("::ffff:203.0.113.1"), caller("203.0.113.1"));
}

/// What has been listed since a position, which is moved past it.
async fn listed(test: &Test, position: &mut Position) -> Vec<(changes::Changed, bool)> {
    let page = test.service.changes(Some(position.clone()), 100);
    let page = page.await.unwrap().expect("a position it gave");
    *position = page.position;
    let changes = page.changes.into_iter();
    changes.map(|c| (c.of, c.finished)).collect()
}

#[tokio::test]
async fn a_name_asked_about_before_it_resolved_is_listed_once_it_does() {
    let test = Test::stocked().await;
    let start = test.service.changes(None, 100).await.unwrap().unwrap();
    let mut position = start.position;
    let first = test.one(named("Radiohead"), Duration::ZERO).await;
    assert_eq!(first.status, LookupStatus::Pending);
    assert_eq!(
        test.one(named("Radiohead"), LONG).await.status,
        LookupStatus::Ready
    );
    let radiohead = |finished| {
        let (kind, mbid) = (Kind::Artist, RADIOHEAD.into());
        (changes::Changed::Entity { kind, mbid }, finished)
    };
    let words = (changes::Changed::Words(artist("Radiohead")), true);
    assert_eq!(listed(&test, &mut position).await, [words, radiohead(true)]);

    // Told that it is unfinished again, somebody waits to hear that it is not.
    a_day_later(&test).await;
    let asks = [super::tests::radiohead()];
    test.service.refresh(&asks, Caller::local()).await.unwrap();
    assert!(listed(&test, &mut position).await.is_empty());
    let partial = test.one(super::tests::radiohead(), Duration::ZERO).await;
    assert_eq!(partial.status, LookupStatus::Partial);
    test.one(super::tests::radiohead(), LONG).await;
    assert_eq!(listed(&test, &mut position).await, [radiohead(true)]);
}
