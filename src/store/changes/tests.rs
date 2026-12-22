use super::super::tests::{LIMITS, RADIOHEAD, Test, Wikidata};
use super::super::{
    BACKGROUND, INTERACTIVE, Limits, MIGRATIONS, Work, answer, entity, merged, migrate, push,
    queue, reference, resolved, revise, write,
};
use super::*;
use crate::model::{Found, Ids};
use crate::sources::musicbrainz::Resolution;
use crate::sources::registry;

const LOW: &str = "23228f18-01d5-493e-94ce-cfcde82a8db2";

fn named(name: &str) -> Option<Found> {
    Some(Found {
        name: Some(name.into()),
        ..Found::default()
    })
}

fn low() -> Query {
    Query::Artist {
        name: "Low".into(),
        albums: vec!["Hey What".into()],
    }
}

fn start(conn: &Connection) -> Position {
    let page = since(conn, None, 10).unwrap().expect("a place to begin");
    assert!(page.changes.is_empty() && !page.more);
    page.position
}

/// Everything after a position, which is moved past it.
fn follow(conn: &Connection, position: &mut Position) -> Vec<(String, bool)> {
    let page = since(conn, Some(position), 1000).unwrap().expect("known");
    assert!(!page.more);
    *position = page.position;
    let of = |change: Change| match change.of {
        Changed::Entity { mbid, .. } => (mbid, change.finished),
        Changed::Words(words) => (words.to_string(), change.finished),
    };
    page.changes.into_iter().map(of).collect()
}

fn id(test: &Test, mbid: &str) -> i64 {
    let held = entity(&test.conn, Kind::Artist, mbid).unwrap();
    held.expect("asked for").id
}

fn says(conn: &mut Connection, target: i64, source: &str, found: Option<&Found>) {
    let sources = registry(None);
    let source = sources.iter().find(|s| s.name() == source).unwrap();
    let tx = write(conn).unwrap();
    answer(&tx, &sources, &**source, target, found, 1).unwrap();
    tx.commit().unwrap();
}

/// Radiohead, with an answer from every source.
fn finished_test() -> Test {
    let mut test = Test::new();
    test.ask(Kind::Artist, RADIOHEAD, INTERACTIVE, LIMITS, 1);
    say_all(&mut test);
    test
}

fn say_all(test: &mut Test) {
    for source in registry(None) {
        if source.kinds().contains(&Kind::Artist) {
            let found = (source.name() == "musicbrainz").then(|| named("Radiohead"));
            test.answer(source.name(), found.flatten(), 1);
        }
    }
}

fn do_work(test: &mut Test, work: Work) {
    let tx = write(&mut test.conn).unwrap();
    queue(&tx, &[work], &test.sources, INTERACTIVE, LIMITS, 1).unwrap();
    tx.commit().unwrap();
}

fn upgrade(test: &mut Test, revision: i64, resolver: i64) {
    test.sources.retain(|s| s.name() != "wikidata");
    test.sources.push(Arc::new(Wikidata(revision)));
    let tx = write(&mut test.conn).unwrap();
    revise(&tx, &test.sources, resolver).unwrap();
    tx.commit().unwrap();
}

#[test]
fn an_answer_that_says_the_same_is_not_a_change() {
    let mut test = Test::new();
    test.ask(Kind::Artist, RADIOHEAD, INTERACTIVE, LIMITS, 1);
    let mut position = start(&test.conn);
    test.answer("musicbrainz", named("Radiohead"), 1);
    assert_eq!(
        follow(&test.conn, &mut position),
        [(RADIOHEAD.into(), false)]
    );
    let before = position.clone();
    test.answer("musicbrainz", named("Radiohead"), 2);
    // An id is for other sources to go by, and no caller sees it.
    let identified = Found {
        ids: Ids {
            wikidata: Some("Q44190".into()),
            ..Ids::default()
        },
        ..Found::default()
    };
    test.answer("wikidata", Some(identified), 2);
    assert!(follow(&test.conn, &mut position).is_empty());
    assert_eq!(position, before);

    test.answer("musicbrainz", named("On a Friday"), 3);
    test.answer("musicbrainz", None, 3);
    let once = [(RADIOHEAD.into(), false)];
    assert_eq!(follow(&test.conn, &mut position), once);
}

#[test]
fn an_answer_that_is_finished_is_listed_as_such_once() {
    let mut test = Test::new();
    test.ask(Kind::Artist, RADIOHEAD, INTERACTIVE, LIMITS, 1);
    let mut position = start(&test.conn);
    let sources = registry(None);
    let names = sources
        .iter()
        .filter(|s| s.kinds().contains(&Kind::Artist))
        .map(|s| s.name());
    let names: Vec<&str> = names.collect();
    let (last, others) = names.split_last().unwrap();
    for source in others {
        test.answer(source, None, 1);
    }
    assert!(follow(&test.conn, &mut position).is_empty());
    // One that is given up on has answered, as far as a lookup goes.
    assert!(test.fail(last, false, 1));
    let finished = [(RADIOHEAD.into(), true)];
    assert_eq!(follow(&test.conn, &mut position), finished);
    test.answer(last, None, 2);
    assert!(follow(&test.conn, &mut position).is_empty());
}

#[test]
fn an_upgrade_lists_only_what_it_changes_and_what_somebody_saw_unfinished() {
    let mut test = finished_test();
    let radiohead = id(&test, RADIOHEAD);
    let mut position = start(&test.conn);
    upgrade(&mut test, 98, 1);
    say_all(&mut test);
    assert!(follow(&test.conn, &mut position).is_empty());

    upgrade(&mut test, 99, 1);
    assert!(
        !entity(&test.conn, Kind::Artist, RADIOHEAD)
            .unwrap()
            .unwrap()
            .awaited
    );
    do_work(&mut test, Work::AwaitEntity(radiohead));
    assert!(follow(&test.conn, &mut position).is_empty());
    say_all(&mut test);
    let finished = [(RADIOHEAD.into(), true)];
    assert_eq!(follow(&test.conn, &mut position), finished);

    // A lookup that read it before the last answer, and says so after.
    do_work(&mut test, Work::AwaitEntity(radiohead));
    assert_eq!(follow(&test.conn, &mut position), finished);

    upgrade(&mut test, 100, 1);
    test.answer("wikidata", None, 1);
    test.answer("wikipedia", named("Radiohead"), 1);
    let unfinished = [(RADIOHEAD.into(), false)];
    assert_eq!(follow(&test.conn, &mut position), unfinished);
    say_all(&mut test);
    assert_eq!(follow(&test.conn, &mut position), finished);
}

#[test]
fn what_was_added_and_answered_while_somebody_asked_is_listed_for_them() {
    let mut test = finished_test();
    let mut position = start(&test.conn);
    let work = Work::NewEntity {
        kind: Kind::Artist,
        mbid: RADIOHEAD.into(),
    };
    do_work(&mut test, work);
    let finished = [(RADIOHEAD.into(), true)];
    assert_eq!(follow(&test.conn, &mut position), finished);
}

#[test]
fn a_reader_that_pages_while_answers_are_stored_misses_none() {
    let mut test = Test::new();
    let mbid = |n: usize| format!("{n:08}-0000-4000-8000-000000000000");
    let ids: Vec<i64> = (0..30)
        .map(|n| {
            test.ask(Kind::Artist, &mbid(n), BACKGROUND, LIMITS, 1);
            id(&test, &mbid(n))
        })
        .collect();
    let answered = |test: &Test, mbid: &str| {
        let held = entity(&test.conn, Kind::Artist, mbid).unwrap().unwrap();
        held.facts.into_iter().find_map(|f| f.found?.name)
    };
    let mut position = start(&test.conn);
    let mut copy = std::collections::HashMap::new();
    let mut random = fastrand::Rng::with_seed(7);
    let mut pages = 0;
    for round in 0.. {
        let page = since(&test.conn, Some(&position), 3).unwrap().unwrap();
        let writing = round < 300;
        if writing {
            for _ in 0..random.usize(0..5) {
                let n = random.usize(0..ids.len());
                let found = named(&format!("{round}"));
                says(&mut test.conn, ids[n], "musicbrainz", found.as_ref());
            }
        }
        pages += usize::from(page.more);
        for change in page.changes {
            let Changed::Entity { mbid, .. } = change.of else {
                panic!("nobody asked by name");
            };
            copy.insert(mbid.clone(), answered(&test, &mbid));
        }
        position = page.position;
        if !writing && !page.more {
            break;
        }
    }
    assert!(pages > 50, "it was seldom behind: {pages}");
    for n in 0..ids.len() {
        assert_eq!(copy[&mbid(n)], answered(&test, &mbid(n)), "{n}");
    }
}

#[test]
fn a_position_outlives_a_restart() {
    let mut test = finished_test();
    let mut position = start(&test.conn);
    let before = position.clone();
    begin(&test.conn).unwrap();
    assert!(follow(&test.conn, &mut position).is_empty());
    assert_ne!(position, before, "it is of the later run");
    test.answer("musicbrainz", named("On a Friday"), 2);
    begin(&test.conn).unwrap();
    let changed = [(RADIOHEAD.into(), true)];
    for mut position in [position, before] {
        assert_eq!(follow(&test.conn, &mut position), changed);
    }
}

#[test]
fn a_position_from_after_a_backup_is_refused_once_it_is_restored() {
    let mut test = Test::new();
    let artists = [RADIOHEAD, LOW];
    for mbid in artists {
        test.ask(Kind::Artist, mbid, INTERACTIVE, LIMITS, 1);
    }
    let [radiohead, low] = artists.map(|mbid| id(&test, mbid));
    let beginning = start(&test.conn);
    for target in [radiohead, low] {
        says(&mut test.conn, target, "musicbrainz", named("1").as_ref());
    }
    let held = start(&test.conn);
    let copy = test.dir.path().join("copy.db");
    let into = "VACUUM INTO ?1";
    test.conn.execute(into, [copy.to_str()]).unwrap();

    says(
        &mut test.conn,
        radiohead,
        "musicbrainz",
        named("2").as_ref(),
    );
    // It has yet to be told of Radiohead, which it passed over in moving.
    let page = since(&test.conn, Some(&beginning), 1).unwrap().unwrap();
    assert!(page.more);
    let (part_way, later) = (page.position, start(&test.conn));

    let mut restored = Connection::open(&copy).unwrap();
    begin(&restored).unwrap();
    for name in ["3", "4", "5"] {
        says(&mut restored, low, "musicbrainz", named(name).as_ref());
    }
    for lost in [&later, &part_way] {
        assert!(since(&restored, Some(lost), 10).unwrap().is_none());
    }
    for mut good in [held, beginning] {
        let changes = follow(&restored, &mut good);
        assert_eq!(changes.last(), Some(&(LOW.into(), false)));
    }
}

#[test]
fn a_position_this_database_never_gave_is_refused() {
    let test = finished_test();
    let position = start(&test.conn).to_string();
    assert_eq!(position.parse(), Ok(start(&test.conn)));
    let (run, _) = position.split_once('-').unwrap();
    for unknown in [
        format!("{run}-99-99"),
        format!("{run}-0-99"),
        "f00-1-1".into(),
    ] {
        let unknown = unknown.parse().unwrap();
        assert!(since(&test.conn, Some(&unknown), 10).unwrap().is_none());
    }
    for nonsense in ["", "x", "x-1", "x-2-1", "x--1-1", "x-1-1-1", "x-1-y"] {
        assert_eq!(nonsense.parse::<Position>(), Err(()), "{nonsense}");
    }
}

#[test]
fn an_id_merged_into_another_changes_with_it() {
    let mut test = finished_test();
    let old = id(&test, RADIOHEAD);
    let mut position = start(&test.conn);
    push_job(&mut test, old);
    let tx = write(&mut test.conn).unwrap();
    merged(&tx, old, LOW, &test.sources, LIMITS, 2).unwrap();
    tx.commit().unwrap();
    // In either order.
    let mut listed = |test: &Test| {
        let mut listed = follow(&test.conn, &mut position);
        listed.sort();
        listed
    };
    let both = [LOW, RADIOHEAD].map(|mbid| (mbid.to_string(), false));
    assert_eq!(listed(&test), both);
    let current = id(&test, LOW);
    says(
        &mut test.conn,
        current,
        "musicbrainz",
        named("Low").as_ref(),
    );
    assert_eq!(listed(&test), both);
}

fn push_job(test: &mut Test, target: i64) {
    let tx = write(&mut test.conn).unwrap();
    push(&tx, "wikipedia", target, INTERACTIVE, 2).unwrap();
    tx.commit().unwrap();
}

fn look_up(test: &mut Test, meaning: &Resolution) {
    let held = reference(&test.conn, &low().key()).unwrap().unwrap();
    let tx = write(&mut test.conn).unwrap();
    push(&tx, RESOLVE, held.id, INTERACTIVE, 1).unwrap();
    let job = super::super::next_query(&tx, 1).unwrap().unwrap();
    resolved(&tx, &job, meaning, &test.sources, LIMITS, 1).unwrap();
    tx.commit().unwrap();
}

#[test]
fn a_name_is_listed_by_its_words_when_it_comes_to_mean_something_else() {
    let mut test = Test::new();
    do_work(&mut test, Work::NewRef(low()));
    let mut position = start(&test.conn);
    let artist = |mbid: &str| Resolution::Found {
        mbid: mbid.into(),
        name: "Low".into(),
    };
    let unfinished = [("Low".into(), false)];
    look_up(&mut test, &artist(LOW));
    assert_eq!(follow(&test.conn, &mut position), unfinished);
    look_up(&mut test, &artist(LOW));
    assert!(follow(&test.conn, &mut position).is_empty());
    look_up(&mut test, &artist(RADIOHEAD));
    assert_eq!(follow(&test.conn, &mut position), unfinished);
    // Nobody is still to be asked about it.
    let finished = [("Low".into(), true)];
    look_up(&mut test, &Resolution::Missing);
    assert_eq!(follow(&test.conn, &mut position), finished);

    // Doubted, and looked up again while somebody waits.
    let held = |test: &Test| reference(&test.conn, &low().key()).unwrap().unwrap();
    upgrade(&mut test, 1, 2);
    look_up(&mut test, &Resolution::Missing);
    assert!(follow(&test.conn, &mut position).is_empty());
    upgrade(&mut test, 1, 3);
    let name = held(&test).id;
    do_work(&mut test, Work::AwaitRef(name));
    assert!(held(&test).awaited);
    assert!(follow(&test.conn, &mut position).is_empty());
    look_up(&mut test, &Resolution::Missing);
    assert_eq!(follow(&test.conn, &mut position), finished);
    // It was, between the lookup reading it and saying so.
    do_work(&mut test, Work::AwaitRef(name));
    assert_eq!(follow(&test.conn, &mut position), finished);
}

#[test]
fn an_id_that_only_a_search_gives_a_name_is_listed_with_it() {
    let mut test = Test::new();
    test.ask(Kind::Artist, RADIOHEAD, INTERACTIVE, LIMITS, 1);
    for source in registry(None) {
        if source.kinds().contains(&Kind::Artist) {
            test.answer(source.name(), None, 1);
        }
    }
    do_work(&mut test, Work::NewRef(low()));
    let mut position = start(&test.conn);
    let called = |name: &str| Resolution::Found {
        mbid: RADIOHEAD.into(),
        name: name.into(),
    };
    let id = (RADIOHEAD.to_string(), true);
    look_up(&mut test, &called("Low"));
    let both = [id.clone(), ("Low".into(), true)];
    assert_eq!(follow(&test.conn, &mut position), both);
    look_up(&mut test, &called("Low"));
    assert!(follow(&test.conn, &mut position).is_empty());
    look_up(&mut test, &called("Lo"));
    assert_eq!(follow(&test.conn, &mut position), [id]);

    // A source's name goes before it.
    test.answer("musicbrainz", named("Radiohead"), 2);
    position = start(&test.conn);
    look_up(&mut test, &called("Low"));
    assert!(follow(&test.conn, &mut position).is_empty());
}

#[test]
fn what_has_made_way_is_not_listed() {
    let mut test = Test::new();
    let limits = Limits {
        entities: 1,
        ..LIMITS
    };
    let mut position = start(&test.conn);
    test.ask(Kind::Artist, RADIOHEAD, INTERACTIVE, limits, 1);
    test.answer("musicbrainz", named("Radiohead"), 1);
    test.ask(Kind::Artist, LOW, INTERACTIVE, limits, 2);
    assert!(follow(&test.conn, &mut position).is_empty());
    // Its number is not given to anything else.
    let low = id(&test, LOW);
    says(&mut test.conn, low, "musicbrainz", named("Low").as_ref());
    assert_eq!(follow(&test.conn, &mut position), [(LOW.into(), false)]);
}

#[test]
fn answers_from_before_there_were_changes_are_listed_when_they_change() {
    let mut conn = Connection::open_in_memory().unwrap();
    for sql in &MIGRATIONS[..4] {
        conn.execute_batch(sql).unwrap();
    }
    conn.pragma_update(None, "user_version", 4).unwrap();
    conn.execute(
        "INSERT INTO entities (id, kind, mbid, asked_at) VALUES (1, 'artist', ?1, 1)",
        [RADIOHEAD],
    )
    .unwrap();
    for source in registry(None)
        .iter()
        .filter(|s| s.kinds().contains(&Kind::Artist))
    {
        conn.execute(
            "INSERT INTO facts (entity_id, source, outcome, body, fetched_at, expires_at)
             VALUES (1, ?1, 'found', '{\"name\":\"Radiohead\",\"ids\":{}}', 1, 9)",
            [source.name()],
        )
        .unwrap();
    }
    migrate(&mut conn).unwrap();
    begin(&conn).unwrap();
    let mut position = start(&conn);
    assert_eq!(position.read, 0);
    says(&mut conn, 1, "musicbrainz", named("Radiohead").as_ref());
    assert!(follow(&conn, &mut position).is_empty());
    says(&mut conn, 1, "musicbrainz", named("On a Friday").as_ref());
    assert_eq!(follow(&conn, &mut position), [(RADIOHEAD.into(), true)]);
}
