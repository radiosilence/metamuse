//! TheAudioDB: artist and album pictures made for media players. Its text is
//! left alone, since it names no licence and is mostly Wikipedia's.

use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Map, Value};

use super::{Answers, Source, Subject};
use crate::model::{Found, Image, ImageKind, Kind};
use crate::net::Net;

const HOST: &str = "www.theaudiodb.com";
const NAME: &str = "TheAudioDB";

const ARTIST: &[(&str, ImageKind)] = &[
    ("strArtistThumb", ImageKind::Photo),
    ("strArtistWideThumb", ImageKind::Photo),
    ("strArtistLogo", ImageKind::Logo),
    ("strArtistBanner", ImageKind::Banner),
    ("strArtistFanart", ImageKind::Background),
    ("strArtistFanart2", ImageKind::Background),
    ("strArtistFanart3", ImageKind::Background),
    ("strArtistFanart4", ImageKind::Background),
];
const ALBUM: &[(&str, ImageKind)] = &[
    ("strAlbumThumbHQ", ImageKind::Cover),
    ("strAlbumThumb", ImageKind::Cover),
];

pub struct TheAudioDb;

#[derive(Deserialize)]
struct Answer {
    #[serde(alias = "artists", alias = "album")]
    rows: Option<Vec<Map<String, Value>>>,
}

impl Source for TheAudioDb {
    fn name(&self) -> &'static str {
        "theaudiodb"
    }

    fn host(&self) -> &'static str {
        HOST
    }

    fn fetch<'a>(&'a self, net: &'a Net, subjects: &'a [Subject]) -> BoxFuture<'a, Answers> {
        Box::pin(async move {
            let mut answers = Vec::with_capacity(subjects.len());
            for subject in subjects {
                let (page, pictures) = match subject.kind {
                    Kind::Artist => ("artist-mb", ARTIST),
                    Kind::Album => ("album-mb", ALBUM),
                };
                // 123 is the key it gives everybody.
                let path = format!("/api/v1/json/123/{page}.php");
                let answer: Option<Answer> = net.get(HOST, &path, &[("i", &subject.mbid)]).await?;
                let row = answer
                    .and_then(|a| a.rows)
                    .and_then(|r| r.into_iter().next());
                answers.push(row.and_then(|row| found(&row, &subject.mbid, pictures)));
            }
            Ok(answers)
        })
    }
}

fn found(row: &Map<String, Value>, mbid: &str, pictures: &[(&str, ImageKind)]) -> Option<Found> {
    if row.get("strMusicBrainzID")?.as_str()? != mbid {
        return None;
    }
    let images: Vec<Image> = pictures
        .iter()
        .filter_map(|(field, kind)| {
            let url = row.get(*field)?.as_str()?;
            url.starts_with("https://").then(|| Image {
                url: url.to_string(),
                thumbnail_url: None,
                width: None,
                height: None,
                kind: *kind,
                source: NAME.into(),
                credit: Some(NAME.into()),
                licence: None,
            })
        })
        .collect();
    (!images.is_empty()).then(|| Found {
        images,
        ..Found::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_and_missing_pictures_are_left_out() {
        let answer: Answer = serde_json::from_str(
            r#"{"artists":[{"strMusicBrainzID":"a","strArtistThumb":"https://x/t.jpg","strArtistLogo":"","strArtistBanner":null}]}"#,
        )
        .unwrap();
        let row = &answer.rows.unwrap()[0];
        assert_eq!(
            found(row, "a", ARTIST).expect("one picture").images.len(),
            1
        );
        assert_eq!(found(row, "b", ARTIST), None, "another artist's pictures");
    }

    #[test]
    fn an_unknown_artist_is_a_null_list() {
        let answer: Answer = serde_json::from_str(r#"{"artists":null}"#).unwrap();
        assert!(answer.rows.is_none());
    }
}
