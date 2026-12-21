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

#[derive(Deserialize)]
struct Neighbour {
    artist_mbid: String,
    name: String,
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
                // Nearest first.
                let similar: Vec<Similar> = near
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|n| n.artist_mbid != subject.mbid)
                    .take(MAX_SIMILAR)
                    .map(|n| Similar {
                        mbid: Some(n.artist_mbid),
                        name: n.name,
                        source: "ListenBrainz".into(),
                    })
                    .collect();
                answers.push((!similar.is_empty()).then(|| Found {
                    similar,
                    ..Found::default()
                }));
            }
            Ok(answers)
        })
    }
}
