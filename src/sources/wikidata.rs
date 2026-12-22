//! Wikidata: which item, Wikipedia article, Commons category, Deezer page,
//! Apple artist and Discogs page belong to a MusicBrainz id. Fifty ids to a request, artists and albums mixed, so a
//! whole library is identified in a few hundred requests.

use futures_util::future::BoxFuture;
use serde_json::Value;

use super::{Answers, Source, Subject, wikimedia};
use crate::model::{Found, Ids, Kind};
use crate::net::Net;

const HOST: &str = "www.wikidata.org";
/// The most ids `wbgetentities` takes at once.
const BATCH: usize = 50;

pub struct Wikidata;

impl Source for Wikidata {
    fn name(&self) -> &'static str {
        "wikidata"
    }

    fn revision(&self) -> i64 {
        3
    }

    fn host(&self) -> &'static str {
        HOST
    }

    fn batch(&self) -> usize {
        BATCH
    }

    fn fetch<'a>(&'a self, net: &'a Net, subjects: &'a [Subject]) -> BoxFuture<'a, Answers> {
        Box::pin(async move {
            let statements: Vec<String> = subjects
                .iter()
                .map(|s| format!("{}={}", property(s.kind), s.mbid))
                .collect();
            let search = format!("haswbstatement:{}", statements.join("|"));
            let hits = wikimedia::post(
                net,
                HOST,
                &[
                    ("action", "query"),
                    ("list", "search"),
                    ("srsearch", &search),
                    // An album can have an item for each edition of it.
                    ("srlimit", "150"),
                    ("srprop", ""),
                ],
            )
            .await?;
            let mut items: Vec<&str> = hits["query"]["search"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|hit| hit["title"].as_str())
                .collect();
            // The oldest item first: a reissue's is made after the album's.
            items.sort_by_key(|id| id[1..].parse::<u64>().unwrap_or(u64::MAX));

            let mut answers = vec![None; subjects.len()];
            for ids in items.chunks(BATCH) {
                let body = wikimedia::post(
                    net,
                    HOST,
                    &[
                        ("action", "wbgetentities"),
                        ("ids", &ids.join("|")),
                        ("props", "claims|labels|sitelinks"),
                        ("languages", "en"),
                        ("sitefilter", "enwiki"),
                    ],
                )
                .await?;
                for id in ids {
                    merge(&body["entities"][id], subjects, &mut answers);
                }
            }
            Ok(answers)
        })
    }
}

fn property(kind: Kind) -> &'static str {
    match kind {
        Kind::Artist => "P434",
        Kind::Album => "P436",
    }
}

/// Gives an item's ids to every subject it names, behind what an earlier item
/// already gave.
fn merge(item: &Value, subjects: &[Subject], answers: &mut [Option<Found>]) {
    let first = |property| values(item, property).next().map(String::from);
    let number = |property| first(property).filter(|id| id.bytes().all(|b| b.is_ascii_digit()));
    let ids = Ids {
        wikidata: item["id"].as_str().map(String::from),
        wikipedia: item["sitelinks"]["enwiki"]["title"]
            .as_str()
            .map(String::from),
        commons_category: first("P373"),
        photo: first("P18"),
        logo: first("P154"),
        deezer: number("P2722"),
        apple: number("P2850"),
        discogs_artist: number("P1953"),
        discogs_master: number("P1954"),
    };
    let name = item["labels"]["en"]["value"].as_str().map(String::from);
    for (subject, answer) in subjects.iter().zip(answers) {
        if !values(item, property(subject.kind)).any(|id| id.eq_ignore_ascii_case(&subject.mbid)) {
            continue;
        }
        let held = answer.get_or_insert_default();
        held.name = held.name.take().or_else(|| name.clone());
        held.ids = std::mem::take(&mut held.ids).or(ids.clone());
    }
}

/// The string values an item's claims give a property.
fn values<'a>(item: &'a Value, property: &str) -> impl Iterator<Item = &'a str> {
    item["claims"][property]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|claim| claim["rank"] != "deprecated")
        .filter_map(|claim| claim["mainsnak"]["datavalue"]["value"].as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_album_takes_its_first_items_article_over_a_reissues() {
        let subjects = [Subject {
            kind: Kind::Album,
            mbid: "b1392450-e666-3926-a536-22c65f834433".into(),
            ids: Ids::default(),
            reviews: Vec::new(),
        }];
        let item = |title: &str| {
            json!({
                "id": format!("Q {title}"),
                "sitelinks": {"enwiki": {"title": title}},
                "claims": {"P436": [{"mainsnak": {"datavalue":
                    {"value": "b1392450-e666-3926-a536-22c65f834433"}}}]}
            })
        };
        let mut answers = vec![None];
        merge(&item("OK Computer"), &subjects, &mut answers);
        merge(
            &item("OK Computer OKNOTOK 1997 2017"),
            &subjects,
            &mut answers,
        );
        let found = answers[0].take().expect("the item names the album");
        assert_eq!(found.ids.wikipedia.as_deref(), Some("OK Computer"));
        assert_eq!(found.ids.wikidata.as_deref(), Some("Q OK Computer"));
    }

    #[test]
    fn an_item_for_something_else_is_ignored() {
        let subjects = [Subject {
            kind: Kind::Artist,
            mbid: "a74b1b7f-71a5-4011-9441-d0b5e4122711".into(),
            ids: Ids::default(),
            reviews: Vec::new(),
        }];
        let mut answers = vec![None];
        merge(&json!({"claims": {}}), &subjects, &mut answers);
        assert_eq!(answers, [None]);
    }
}
