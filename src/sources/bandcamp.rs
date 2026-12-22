//! Bandcamp: what an artist or label wrote about a record on its page. Asked
//! only about records without a Wikipedia article, since finding the page costs
//! a request to MusicBrainz, which links it from a release and not from the
//! album.

use futures_util::future::BoxFuture;
use serde::Deserialize;

use super::{Answers, Source, Subject, excerpt, musicbrainz};
use crate::model::{Found, Kind, Text};
use crate::net::{FetchError, Net};

const HOST: &str = "bandcamp.com";
const NAME: &str = "Bandcamp";
/// In characters. The notes are the artist's own, under no licence.
const EXCERPT: usize = 500;
/// Shorter notes are "Out now" and the like.
const SHORTEST: usize = 60;

pub struct Bandcamp;

#[derive(Deserialize)]
struct Releases {
    releases: Vec<Release>,
}

#[derive(Deserialize)]
struct Release {
    #[serde(default)]
    relations: Vec<Relation>,
}

#[derive(Deserialize)]
struct Relation {
    #[serde(default)]
    ended: bool,
    url: Option<Url>,
}

#[derive(Deserialize)]
struct Url {
    resource: String,
}

/// The page's own description of itself, for search engines.
#[derive(Deserialize)]
struct Page {
    description: Option<String>,
}

impl Source for Bandcamp {
    fn name(&self) -> &'static str {
        "bandcamp"
    }

    fn host(&self) -> &'static str {
        HOST
    }

    fn kinds(&self) -> &'static [Kind] {
        &[Kind::Album]
    }

    fn needs(&self) -> &'static [&'static str] {
        &["wikidata"]
    }

    fn fetch<'a>(&'a self, net: &'a Net, subjects: &'a [Subject]) -> BoxFuture<'a, Answers> {
        Box::pin(async move {
            let mut answers = Vec::with_capacity(subjects.len());
            for subject in subjects {
                if subject.ids.wikipedia.is_some() {
                    answers.push(None);
                    continue;
                }
                let query = [
                    ("release-group", subject.mbid.as_str()),
                    ("inc", "url-rels"),
                    ("limit", "100"),
                    ("fmt", "json"),
                ];
                let releases: Option<Releases> =
                    net.get(musicbrainz::HOST, "/ws/2/release", &query).await?;
                let Some((artist, path)) = releases.as_ref().and_then(page) else {
                    answers.push(None);
                    continue;
                };
                let html = net.page(HOST, artist, path).await?;
                let url = format!("https://{artist}.{HOST}{path}");
                answers.push(match html {
                    Some(html) => found(&html, url)?,
                    None => None,
                });
            }
            Ok(answers)
        })
    }
}

/// The first page linked from any of a record's releases: the name before
/// `.bandcamp.com`, and the path.
fn page(releases: &Releases) -> Option<(&str, &str)> {
    releases
        .releases
        .iter()
        .flat_map(|release| &release.relations)
        .filter(|relation| !relation.ended)
        .find_map(|relation| address(&relation.url.as_ref()?.resource))
}

/// Anybody may edit the link, so nothing but the address of a record at
/// Bandcamp is accepted.
fn address(url: &str) -> Option<(&str, &str)> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let (host, path) = rest.split_at(rest.find('/')?);
    let artist = host.strip_suffix(".bandcamp.com")?;
    let slug = path.strip_prefix("/album/")?;
    let named = |name: &str| {
        !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    };
    (named(artist) && named(slug)).then_some((artist, path))
}

/// Every record's page describes itself, so one that does not is something else
/// served in its place.
fn found(html: &str, url: String) -> Result<Option<Found>, FetchError> {
    let page: Page = html
        .split_once("<script type=\"application/ld+json\">")
        .and_then(|(_, rest)| rest.split_once("</script>"))
        .and_then(|(data, _)| serde_json::from_str(data).ok())
        .ok_or_else(|| FetchError::Unreadable {
            host: HOST.into(),
            reason: "the page does not describe a record".into(),
        })?;
    let text = excerpt(&page.description.unwrap_or_default(), EXCERPT);
    Ok((text.chars().count() >= SHORTEST).then(|| Found {
        texts: vec![Text {
            text,
            source: NAME.into(),
            url,
            licence: None,
        }],
        ..Found::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_record_at_bandcamp_is_an_address() {
        assert_eq!(
            address("https://a-band.bandcamp.com/album/a-record"),
            Some(("a-band", "/album/a-record"))
        );
        for url in [
            "https://bandcamp.com/album/x",
            "https://a.b.bandcamp.com/album/x",
            "https://evil.com/.bandcamp.com/album/x",
            "https://evil.com#.bandcamp.com/album/x",
            "https://user@band.bandcamp.com/album/x",
            "https://band.bandcamp.com/album/../api/x",
            "https://band.bandcamp.com/album/x?y",
            "https://band.bandcamp.com/track/x",
            "https://band.bandcamp.com",
        ] {
            assert_eq!(address(url), None, "{url}");
        }
    }

    #[test]
    fn the_page_is_the_first_that_still_stands_on_any_release() {
        let releases: Releases = serde_json::from_str(
            r#"{"releases":[{"relations":[{"url":{"resource":"https://www.discogs.com/release/1"}}]},
                {},
                {"relations":[{"ended":true,"url":{"resource":"https://old.bandcamp.com/album/x"}},
                              {"url":{"resource":"https://band.bandcamp.com/album/x"}}]}]}"#,
        )
        .unwrap();
        assert_eq!(page(&releases), Some(("band", "/album/x")));
    }

    #[test]
    fn the_notes_are_cut_short_and_the_shortest_left_out() {
        let html = |notes: &str| {
            format!(
                "<head><script type=\"application/ld+json\">{}</script></head>",
                serde_json::json!({"@type": "MusicAlbum", "description": notes})
            )
        };
        let read = |notes: &str| found(&html(notes), "u".into()).unwrap();
        let long = read(&"Recorded in a barn.\r\n\r\n".repeat(60)).expect("notes");
        let text = &long.texts[0].text;
        assert!(text.starts_with("Recorded in a barn. Recorded"), "{text}");
        assert!(text.ends_with('…') && text.chars().count() <= EXCERPT + 1);
        assert_eq!(read("Out now!"), None);
        assert!(found("<html></html>", "u".into()).is_err());
    }
}
