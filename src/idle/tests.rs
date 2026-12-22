//! Idle work from end to end, against the stand-in that lookups are tested with.

use axum::http::StatusCode;
use serde_json::json;

use super::*;
use crate::lookup::tests::{LONG, OK_COMPUTER, RADIOHEAD, Test, radiohead};
use crate::lookup::{Ask, Caller, LookupStatus};
use crate::model::Kind;

fn ok_computer() -> Ask {
    Ask::Entity {
        kind: Kind::Album,
        mbid: OK_COMPUTER.into(),
    }
}

async fn number(test: &Test, sql: &'static str) -> i64 {
    let read = move |c: &mut rusqlite::Connection| c.query_row(sql, [], |r| r.get(0));
    test.service.db.run(read).await.unwrap()
}

/// Waits for a count to come to this.
async fn until(test: &Test, sql: &'static str, wanted: i64) {
    let reached = async {
        while number(test, sql).await != wanted {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let waited = tokio::time::timeout(LONG, reached).await;
    assert!(waited.is_ok(), "{sql} never came to {wanted}");
}

/// Leaves everything held as an earlier revision's, asked for an hour ago.
async fn supersede(test: &Test) {
    let sql = "UPDATE facts SET expires_at = 0; UPDATE entities SET asked_at = asked_at - 3600000;";
    let run = move |c: &mut rusqlite::Connection| c.execute_batch(sql);
    test.service.db.run(run).await.unwrap();
}

const ASKED_AT: &str = "SELECT max(asked_at) FROM entities WHERE kind = 'artist'";
const SUPERSEDED: &str = "SELECT count(*) FROM facts WHERE expires_at = 0";

#[tokio::test]
async fn what_an_earlier_revision_said_is_replaced_with_nobody_asking() {
    let mut test = Test::stocked().await;
    test.one(radiohead(), LONG).await;
    supersede(&test).await;
    let asked_at = number(&test, ASKED_AT).await;
    let path = format!("musicbrainz.org/ws/2/artist/{RADIOHEAD}");
    test.sources.on(&path, json!({"name": "On a Friday"}));

    // Stopped part way through a request, and started again.
    test.sources.hangs(Some(&path));
    test.restart().await;
    let asked = test.sources.asked(&path);
    while test.sources.asked(&path) == asked {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    test.sources.hangs(None);
    test.restart().await;

    until(&test, SUPERSEDED, 0).await;
    assert_eq!(number(&test, ASKED_AT).await, asked_at);
    let answer = test.one(radiohead(), Duration::ZERO).await;
    assert_eq!(answer.status, LookupStatus::Ready);
    assert_eq!(answer.found.expect("ready").name, "On a Friday");
}

#[tokio::test]
async fn somebody_asking_goes_ahead_of_a_request_nobody_is_waiting_for() {
    let mut test = Test::stocked().await;
    test.one(radiohead(), LONG).await;
    supersede(&test).await;
    let path = format!("musicbrainz.org/ws/2/artist/{RADIOHEAD}");
    let asked = test.sources.asked(&path);
    test.sources.hangs(Some(&path));
    test.restart().await;
    while test.sources.asked(&path) == asked {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    assert_eq!(number(&test, "SELECT count(*) FROM jobs").await, 0);
    let answer = test.one(ok_computer(), LONG).await;
    assert_eq!(answer.status, LookupStatus::Ready);
    let held = "SELECT count(*) FROM facts WHERE source = 'musicbrainz' AND expires_at = 0";
    assert_eq!(
        number(&test, held).await,
        1,
        "the idle request was answered"
    );
}

#[tokio::test]
async fn the_other_records_of_an_artist_are_fetched_and_lead_no_further() {
    let test = Test::idle().await;
    test.sources.on(
        "musicbrainz.org/ws/2/release-group?release-group-status=website-default",
        json!({"release-groups": [
            {"id": OK_COMPUTER, "title": "OK Computer", "primary-type": "Album"},
            {"id": "live", "title": "I Might Be Wrong", "secondary-types": ["Live"]}
        ]}),
    );
    test.one(radiohead(), LONG).await;
    let covers = "SELECT count(*) FROM facts WHERE source = 'coverartarchive'";
    until(&test, covers, 1).await;
    let unasked = "SELECT count(*) FROM entities WHERE asked_at = 0";
    assert_eq!(number(&test, unasked).await, 1);
    let sources = test.service.sources.iter();
    let sources = sources.filter(|s| s.kinds().contains(&Kind::Album)).count();
    let answers = "SELECT count(*) FROM facts WHERE entity_id = 2";
    until(&test, answers, i64::try_from(sources).unwrap()).await;

    // Asked for at last, it is there, and counts as any other from then on.
    let answer = test.one(ok_computer(), Duration::ZERO).await;
    assert_eq!(answer.status, LookupStatus::Ready);
    assert_eq!(number(&test, unasked).await, 0);
    let listings = test.sources.asked("musicbrainz.org/ws/2/release-group");
    assert_eq!(listings, 2, "one for the list, one for the record");
}

#[tokio::test]
async fn a_refusal_that_nobody_asked_for_is_not_an_answer() {
    let mut test = Test::stocked().await;
    test.one(radiohead(), LONG).await;
    supersede(&test).await;
    let path = format!("musicbrainz.org/ws/2/artist/{RADIOHEAD}");
    let asked = test.sources.asked(&path);
    test.sources
        .fails(&path, StatusCode::SERVICE_UNAVAILABLE, json!({}));
    test.restart().await;
    while test.sources.asked(&path) == asked {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // Wikidata needs nothing of MusicBrainz, which is left alone meanwhile.
    let wikidata = "SELECT count(*) FROM facts WHERE source = 'wikidata' AND expires_at = 0";
    until(&test, wikidata, 0).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(test.sources.asked(&path), asked + 1);
    let held = "SELECT count(*) FROM facts WHERE source = 'musicbrainz'
        AND expires_at = 0 AND outcome = 'found'";
    assert_eq!(number(&test, held).await, 1);
}

#[tokio::test]
async fn a_source_that_rejects_everything_is_left_alone_and_one_bad_answer_is_not_everything() {
    let mut test = Test::new().await;
    // Deezer has a page for every other artist, and nothing to be asked for the
    // rest.
    for n in 0..6 {
        let page = format!("https://www.deezer.com/artist/{n}");
        let links = json!([{"type": "free streaming", "url": {"resource": page}}]);
        test.sources.on(
            &format!("musicbrainz.org/ws/2/artist/artist-{n}"),
            json!({"name": n.to_string(), "relations": if n % 2 == 0 { links } else { json!([]) }}),
        );
        let path = format!("api.deezer.com/artist/{n}");
        test.sources.fails(&path, StatusCode::FORBIDDEN, json!({}));
    }
    // TheAudioDB cannot be read about one of them, and has never heard of the rest.
    test.sources.on(
        "www.theaudiodb.com/api/v1/json/123/artist-mb.php?i=artist-3",
        json!("gibberish"),
    );
    let at = now();
    let add = move |c: &mut rusqlite::Connection| {
        for n in 0..6 {
            c.execute(
                "INSERT INTO entities (kind, mbid, asked_at) VALUES ('artist', ?1, ?2)",
                rusqlite::params![format!("artist-{n}"), at - n],
            )?;
        }
        Ok(())
    };
    test.service.db.run(add).await.unwrap();
    test.restart().await;
    let audio = "SELECT count(*) FROM facts WHERE source = 'theaudiodb'";
    until(&test, audio, 6).await;
    let musicbrainz = "SELECT count(*) FROM facts WHERE source = 'musicbrainz'";
    until(&test, musicbrainz, 6).await;
    let deezer = "SELECT count(*) FROM facts WHERE source = 'deezer' AND outcome = 'failed'";
    until(&test, deezer, 2).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(test.sources.asked("api.deezer.com"), 2);
}

#[tokio::test]
async fn nothing_is_asked_of_anybody_where_it_is_switched_off() {
    let test = Test::stocked().await;
    test.one(radiohead(), LONG).await;
    supersede(&test).await;
    let asked = test.sources.asked("");
    test.service.changed();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(test.sources.asked(""), asked);
    // A caller still has it renewed.
    let asks = vec![radiohead()];
    let answers = test.service.lookup(asks, Caller::local(), LONG).await;
    assert_eq!(answers.unwrap()[0].status, LookupStatus::Ready);
}
