//! ListenBrainz: artists heard in the same sittings, with their MusicBrainz
//! ids.

use futures_util::future::BoxFuture;
use serde::Deserialize;

use super::{Answers, Source, Subject};
use crate::model::{Found, Kind, Similar};
use crate::net::Net;

const HOST: &str = "labs.api.listenbrainz.org";
/// The dataset ListenBrainz's own artist pages use.
const ALGORITHM: &str =
    "session_based_days_7500_session_300_contribution_5_threshold_10_limit_100_filter_True_skip_30";
const MAX_SIMILAR: usize = 30;

pub struct ListenBrainz;

/// Some are listed with an id and nothing else.
#[derive(Deserialize)]
struct Neighbour {
    artist_mbid: Option<String>,
    name: Option<String>,
}

/// The artists nearest `mbid`, nearest first as they are given.
fn nearest(mbid: &str, near: Vec<Neighbour>) -> Vec<Similar> {
    near.into_iter()
        .filter_map(|n| Some((n.artist_mbid?, n.name?)))
        .filter(|(near, _)| near != mbid)
        .take(MAX_SIMILAR)
        .map(|(mbid, name)| Similar {
            mbid: Some(mbid),
            name,
            source: "ListenBrainz".into(),
        })
        .collect()
}

impl Source for ListenBrainz {
    fn name(&self) -> &'static str {
        "listenbrainz"
    }

    fn host(&self) -> &'static str {
        HOST
    }

    fn kinds(&self) -> &'static [Kind] {
        &[Kind::Artist]
    }

    fn fetch<'a>(&'a self, net: &'a Net, subjects: &'a [Subject]) -> BoxFuture<'a, Answers> {
        Box::pin(async move {
            let mut answers = Vec::with_capacity(subjects.len());
            for subject in subjects {
                let query = [
                    ("artist_mbids", subject.mbid.as_str()),
                    ("algorithm", ALGORITHM),
                ];
                let near: Option<Vec<Neighbour>> =
                    net.get(HOST, "/similar-artists/json", &query).await?;
                let similar = nearest(&subject.mbid, near.unwrap_or_default());
                answers.push((!similar.is_empty()).then(|| Found {
                    similar,
                    ..Found::default()
                }));
            }
            Ok(answers)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_neighbour_without_a_name_is_left_out_and_the_rest_are_kept() {
        let near = serde_json::from_str(
            r#"[{"artist_mbid":"a","name":"Low","score":9},
                {"artist_mbid":"b","name":"Hood","score":8},
                {"artist_mbid":"c","name":null,"score":7},
                {"artist_mbid":null,"name":"Codeine","score":6},
                {"artist_mbid":"d","name":"Bedhead","score":5}]"#,
        )
        .unwrap();
        let names: Vec<_> = nearest("a", near).into_iter().map(|n| n.name).collect();
        assert_eq!(names, ["Hood", "Bedhead"]);
    }
}
