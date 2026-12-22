//! Deezer: an artist's press picture, and related artists. Reached only by an
//! id Wikidata or MusicBrainz vouches for, never by searching a name.

use futures_util::future::BoxFuture;
use serde::Deserialize;

use super::{Answers, Source, Subject};
use crate::model::{Found, Image, ImageKind, Kind, Similar};
use crate::net::{FetchError, Net};

const HOST: &str = "api.deezer.com";
const NAME: &str = "Deezer";
/// The largest side its image server makes.
const LARGEST: i32 = 1900;

pub struct Deezer;

/// It reports errors with a 200.
#[derive(Deserialize)]
#[serde(untagged)]
enum Answer<T> {
    Error { error: Problem },
    Ok(T),
}

#[derive(Deserialize)]
struct Problem {
    code: Option<i64>,
    message: Option<String>,
}

#[derive(Deserialize)]
struct Artist {
    picture_xl: Option<String>,
    picture_big: Option<String>,
}

#[derive(Deserialize)]
struct Related {
    data: Vec<Name>,
}

#[derive(Deserialize)]
struct Name {
    name: String,
}

impl Source for Deezer {
    fn name(&self) -> &'static str {
        "deezer"
    }

    fn host(&self) -> &'static str {
        HOST
    }

    fn kinds(&self) -> &'static [Kind] {
        &[Kind::Artist]
    }

    fn needs(&self) -> &'static [&'static str] {
        &["musicbrainz", "wikidata"]
    }

    fn fetch<'a>(&'a self, net: &'a Net, subjects: &'a [Subject]) -> BoxFuture<'a, Answers> {
        Box::pin(async move {
            let mut answers = Vec::with_capacity(subjects.len());
            for subject in subjects {
                let Some(id) = &subject.ids.deezer else {
                    answers.push(None);
                    continue;
                };
                let path = format!("/artist/{id}");
                let Some(artist) = ok::<Artist>(net, net.get(HOST, &path, &[]).await?)? else {
                    answers.push(None);
                    continue;
                };
                let path = format!("/artist/{id}/related");
                let related = ok::<Related>(net, net.get(HOST, &path, &[("limit", "25")]).await?)?;
                answers.push(Some(Found {
                    images: picture(artist).into_iter().collect(),
                    similar: related
                        .map(|r| r.data)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|a| Similar {
                            mbid: None,
                            name: a.name,
                            source: NAME.into(),
                        })
                        .collect(),
                    ..Found::default()
                }));
            }
            Ok(answers)
        })
    }
}

fn ok<T>(net: &Net, answer: Option<Answer<T>>) -> Result<Option<T>, FetchError> {
    match answer {
        None => Ok(None),
        Some(Answer::Ok(value)) => Ok(Some(value)),
        Some(Answer::Error { error }) => {
            let reason = error.message.unwrap_or_else(|| "unexplained".into());
            match error.code {
                // No such artist.
                Some(800) => Ok(None),
                // Over quota, or busy.
                Some(4 | 700) => Err(net.refused(HOST, reason)),
                _ => Err(FetchError::Rejected {
                    host: HOST.into(),
                    reason,
                }),
            }
        }
    }
}

fn picture(artist: Artist) -> Option<Image> {
    let url = artist.picture_xl?;
    // An artist with no picture has an address with no picture's id in it.
    if !url.starts_with("https://") || url.contains("/artist//") {
        return None;
    }
    // The size is part of the address, and any up to the largest is made.
    let largest = url.replacen("1000x1000", &format!("{LARGEST}x{LARGEST}"), 1);
    let side = if largest == url { 1000 } else { LARGEST };
    Some(Image {
        url: largest,
        thumbnail_url: artist.picture_big,
        width: Some(side),
        height: Some(side),
        kind: ImageKind::Photo,
        source: NAME.into(),
        credit: None,
        licence: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_asked_for_at_its_largest() {
        let image = picture(Artist {
            picture_xl: Some("https://cdn/artist/0d58/1000x1000-000000-80-0-0.jpg".into()),
            picture_big: None,
        })
        .expect("a picture");
        assert_eq!(
            image.url,
            "https://cdn/artist/0d58/1900x1900-000000-80-0-0.jpg"
        );
    }

    #[test]
    fn a_placeholder_is_not_a_picture() {
        let placeholder = Artist {
            picture_xl: Some("https://cdn/artist//1000x1000-000000-80-0-0.jpg".into()),
            picture_big: None,
        };
        assert_eq!(picture(placeholder), None);
    }

    #[test]
    fn an_error_sent_as_a_success_is_still_an_error() {
        let net = Net::new(0).unwrap();
        let answer = |json| ok::<Related>(&net, serde_json::from_str(json).unwrap());
        assert!(matches!(
            answer(r#"{"error":{"type":"DataException","message":"no data","code":800}}"#),
            Ok(None)
        ));
        assert!(matches!(
            answer(r#"{"error":{"type":"Exception","message":"Quota limit exceeded","code":4}}"#),
            Err(FetchError::Unavailable { .. })
        ));
    }
}
