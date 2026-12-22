//! Discogs: an artist's profile and a record's notes where Wikipedia has no
//! article, and a record's styles. These are the fields it also publishes
//! monthly under CC0. Its pictures are not among them, so none are taken.

use futures_util::future::BoxFuture;
use serde::Deserialize;

use super::{Answers, Source, Subject};
use crate::model::{Found, Kind, Text};
use crate::net::Net;

const HOST: &str = "api.discogs.com";
/// In characters. Shorter profiles are "Band from Leeds" and the like.
const SHORTEST: usize = 40;

pub struct Discogs {
    pub token: String,
}

/// An artist or a master, which is a record whatever its pressings.
#[derive(Deserialize)]
struct Page {
    #[serde(alias = "profile")]
    notes: Option<String>,
    #[serde(default)]
    styles: Vec<String>,
}

impl Source for Discogs {
    fn name(&self) -> &'static str {
        "discogs"
    }

    fn host(&self) -> &'static str {
        HOST
    }

    fn needs(&self) -> &'static [&'static str] {
        &["musicbrainz", "wikidata"]
    }

    fn fetch<'a>(&'a self, net: &'a Net, subjects: &'a [Subject]) -> BoxFuture<'a, Answers> {
        Box::pin(async move {
            let mut answers = Vec::with_capacity(subjects.len());
            for subject in subjects {
                let described = subject.ids.wikipedia.is_some();
                let Some(id) = subject.ids.discogs.as_deref() else {
                    answers.push(None);
                    continue;
                };
                let (path, page) = match subject.kind {
                    // An artist has nothing here but the profile.
                    Kind::Artist if described => {
                        answers.push(None);
                        continue;
                    }
                    Kind::Artist => ("artists", "artist"),
                    Kind::Album => ("masters", "master"),
                };
                let answer: Option<Page> = net
                    .get(HOST, &format!("/{path}/{id}"), &[("token", &self.token)])
                    .await?;
                let url = format!("https://www.discogs.com/{page}/{id}");
                answers.push(answer.and_then(|page| found(page, url, described)));
            }
            Ok(answers)
        })
    }
}

fn found(page: Page, url: String, described: bool) -> Option<Found> {
    let text = page
        .notes
        .filter(|_| !described)
        .map(|notes| shown(&notes))
        .filter(|text| text.chars().count() >= SHORTEST);
    let found = Found {
        genres: page.styles,
        texts: text
            .map(|text| Text {
                text,
                source: "Discogs".into(),
                url,
                licence: Some("CC0".into()),
            })
            .into_iter()
            .collect(),
        ..Found::default()
    };
    (found != Found::default()).then_some(found)
}

/// The text without its markup. A sentence that refers to something by number
/// alone, as `[a123]`, would have a hole in it and is left out.
fn shown(text: &str) -> String {
    let mut kept = Vec::new();
    for line in text.lines() {
        let sentences: Vec<String> = line.split_inclusive(". ").filter_map(plain).collect();
        let line = sentences.concat();
        if !line.trim().is_empty() {
            kept.push(line.trim().to_string());
        }
    }
    kept.join("\n\n")
}

fn plain(sentence: &str) -> Option<String> {
    let mut out = String::new();
    let mut rest = sentence;
    while let Some((before, after)) = rest.split_once('[') {
        out.push_str(before);
        let Some((tag, after)) = after.split_once(']') else {
            out.push('[');
            rest = after;
            continue;
        };
        rest = after;
        match tag.split_once('=') {
            Some(("a" | "l" | "m" | "r", name)) if !numbered(name) => {
                out.push_str(unnumbered(name))
            }
            Some(("a" | "l" | "m" | "r", _)) => return None,
            Some(("url", _)) => {}
            _ if matches!(
                tag,
                "b" | "/b" | "i" | "/i" | "u" | "/u" | "s" | "/s" | "url" | "/url"
            ) => {}
            _ if tag.strip_prefix(['a', 'l', 'm', 'r']).is_some_and(numbered) => return None,
            // Somebody's own brackets.
            _ => {
                out.push('[');
                out.push_str(tag);
                out.push(']');
            }
        }
    }
    out.push_str(rest);
    Some(out)
}

fn numbered(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
}

/// A name without the number that tells it from others spelt the same, as in
/// `Low (2)`.
fn unnumbered(name: &str) -> &str {
    name.strip_suffix(')')
        .and_then(|name| name.rsplit_once(" ("))
        .filter(|(_, number)| numbered(number))
        .map_or(name, |(name, _)| name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(json: &str, described: bool) -> Option<Found> {
        found(serde_json::from_str(json).unwrap(), "u".into(), described)
    }

    #[test]
    fn markup_becomes_the_words_it_shows() {
        assert_eq!(
            shown(
                "[b]Side project[/b] of [a=Low (2)] on [l=Kranky], see [url=http://x]here[/url]."
            ),
            "Side project of Low on Kranky, see here."
        );
        assert_eq!(
            shown("Recorded [sic] in 1994 [live"),
            "Recorded [sic] in 1994 [live"
        );
        assert_eq!(shown("One.\r\n\r\nTwo."), "One.\n\nTwo.");
    }

    #[test]
    fn a_sentence_with_a_bare_number_is_left_out() {
        assert_eq!(
            shown("A band from Oxford. Formed by [a12345] in 1999. Split in 2004."),
            "A band from Oxford. Split in 2004."
        );
        assert_eq!(shown("Released on [l=99]."), "");
    }

    #[test]
    fn text_is_taken_only_where_there_is_no_article() {
        let json = r#"{"id":1,"styles":["Post Rock"],"notes":"Recorded over a week in a church near Oxford."}"#;
        let alone = read(json, false).expect("notes");
        assert_eq!(alone.texts.len(), 1);
        assert_eq!(alone.genres, ["Post Rock"]);
        let beside = read(json, true).expect("styles");
        assert!(beside.texts.is_empty());
    }

    #[test]
    fn a_profile_too_short_to_say_anything_is_nothing() {
        assert_eq!(read(r#"{"profile":"Band from Leeds."}"#, false), None);
        assert_eq!(read(r#"{"id":1}"#, false), None);
        let profile = r#"{"profile":"English band from Leeds, active from 1990 to 2005."}"#;
        assert!(read(profile, false).is_some());
    }
}
