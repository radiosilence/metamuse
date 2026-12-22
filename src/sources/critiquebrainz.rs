//! CritiqueBrainz: album reviews under Creative Commons licences, the BBC's
//! archive among them, so they are given whole.

use futures_util::future::BoxFuture;
use serde::Deserialize;

use super::{Answers, Source, Subject, excerpt, filled};
use crate::model::{Found, Kind, Review};
use crate::net::Net;

const HOST: &str = "critiquebrainz.org";
const EXCERPT: usize = 280;

pub struct CritiqueBrainz;

#[derive(Deserialize)]
struct Page {
    reviews: Vec<Written>,
}

#[derive(Deserialize)]
struct Written {
    id: String,
    text: Option<String>,
    rating: Option<f64>,
    license_id: Option<String>,
    language: Option<String>,
    published_on: Option<String>,
    source: Option<String>,
    #[serde(default)]
    is_draft: bool,
    #[serde(default)]
    is_hidden: bool,
    user: Option<User>,
}

#[derive(Deserialize)]
struct User {
    display_name: Option<String>,
}

impl Source for CritiqueBrainz {
    fn name(&self) -> &'static str {
        "critiquebrainz"
    }

    fn revision(&self) -> i64 {
        2
    }

    fn host(&self) -> &'static str {
        HOST
    }

    fn kinds(&self) -> &'static [Kind] {
        &[Kind::Album]
    }

    fn fetch<'a>(&'a self, net: &'a Net, subjects: &'a [Subject]) -> BoxFuture<'a, Answers> {
        Box::pin(async move {
            let mut answers = Vec::with_capacity(subjects.len());
            for subject in subjects {
                let query = [
                    ("entity_id", subject.mbid.as_str()),
                    ("entity_type", "release_group"),
                    ("limit", "50"),
                ];
                let page: Option<Page> = net.get(HOST, "/ws/1/review/", &query).await?;
                let reviews: Vec<Review> = page
                    .map(|p| p.reviews)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(review)
                    .collect();
                answers.push((!reviews.is_empty()).then(|| Found {
                    reviews,
                    ..Found::default()
                }));
            }
            Ok(answers)
        })
    }
}

fn review(written: Written) -> Option<Review> {
    let english = written.language.as_deref().is_none_or(|l| l == "en");
    if written.is_draft || written.is_hidden || !english {
        return None;
    }
    let text = filled(written.text);
    if text.is_none() && written.rating.is_none() {
        return None;
    }
    Some(Review {
        publication: filled(written.source).unwrap_or_else(|| "CritiqueBrainz".into()),
        // The BBC's own pages have gone, so a review is linked where it is kept.
        url: format!("https://critiquebrainz.org/review/{}", written.id),
        rating: written.rating.map(|r| format!("{r}/5")),
        score: written.rating,
        best: written.rating.map(|_| 5.0),
        author: written.user.and_then(|u| filled(u.display_name)),
        published_at: written
            .published_on
            .and_then(|on| jiff::fmt::rfc2822::parse(&on).ok())
            .map(|at| at.date().to_string()),
        excerpt: text.as_deref().map(|t| excerpt(&unmarked(t), EXCERPT)),
        text,
        licence: written.license_id,
    })
}

/// Markdown as the words it shows. The marks are often not quite right, as in
/// `*OK Computer *is`, which a parser would leave as they are; and `s***` is
/// not one.
fn unmarked(text: &str) -> String {
    let paragraphs = text.replace("\r\n", "\n");
    let paragraphs = paragraphs.split("\n\n").map(|paragraph| {
        let lines: Vec<&str> = paragraph.lines().map(unprefixed).collect();
        unemphasised(&unlinked(&lines.join(" ")))
    });
    paragraphs.collect::<Vec<_>>().join(" ")
}

/// A line without the marks of a heading, a quotation or a list, and without
/// the one that breaks it.
fn unprefixed(line: &str) -> &str {
    let line = line.trim().trim_end_matches('\\');
    let text = line.trim_start_matches(['#', '>', '-', '*', '+']);
    if text.starts_with(' ') || text.is_empty() {
        text.trim()
    } else {
        line
    }
}

/// `[words](address)` as its words, and pictures as nothing.
fn unlinked(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(middle) = rest.find("](") {
        let (before, after) = (&rest[..middle], &rest[middle + 2..]);
        // An address can have brackets of its own: `/wiki/Vespertine_(album)`.
        let mut depth = 1;
        let close = after.find(|c| {
            depth += match c {
                '(' => 1,
                ')' => -1,
                _ => 0,
            };
            depth == 0
        });
        let (Some(open), Some(close)) = (before.rfind('['), close) else {
            out.push_str(&rest[..middle + 2]);
            rest = after;
            continue;
        };
        match before[..open].strip_suffix('!') {
            Some(before) => out.push_str(before),
            None => out.extend([&before[..open], &before[open + 1..]]),
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

/// A paragraph without the asterisks and underscores around its words. Those
/// that come in no pair, or inside a word, are part of what it says.
fn unemphasised(text: &str) -> String {
    let marks: Vec<(usize, &str)> = runs(text);
    let mut dropped = vec![false; marks.len()];
    let mut open: Option<usize> = None;
    for (i, (at, mark)) in marks.iter().enumerate() {
        let before = text[..*at].chars().next_back();
        let after = text[at + mark.len()..].chars().next();
        let inside = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
        if inside(before) && inside(after) {
            continue;
        }
        match open {
            Some(opened) if marks[opened].1 == *mark => {
                (dropped[opened], dropped[i]) = (true, true);
                open = None;
            }
            _ if !inside(before) && after.is_some_and(|c| !c.is_whitespace()) => open = Some(i),
            _ => {}
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for ((at, mark), _) in marks.iter().zip(dropped).filter(|(_, dropped)| *dropped) {
        out.push_str(&text[from..*at]);
        from = at + mark.len();
    }
    out.push_str(&text[from..]);
    out
}

/// Each run of asterisks or of underscores in a text, and where it starts.
fn runs(text: &str) -> Vec<(usize, &str)> {
    let mut runs: Vec<(usize, &str)> = Vec::new();
    for (at, mark) in text.match_indices(['*', '_']) {
        match runs.last_mut() {
            Some((start, run)) if *start + run.len() == at && run.ends_with(mark) => {
                *run = &text[*start..=at];
            }
            _ => runs.push((at, mark)),
        }
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_excerpt_is_words_and_the_text_is_as_it_was_written() {
        let text = "# Classic\n\nThe fact that *OK Computer *is considered [a **great** record](http://x/y).  \nIt is.";
        let written = serde_json::from_value(serde_json::json!({"id": "1", "text": text}));
        let review = review(written.expect("a review")).expect("a review");
        assert_eq!(
            review.excerpt.as_deref(),
            Some("Classic The fact that OK Computer is considered a great record. It is.")
        );
        assert_eq!(review.text.as_deref(), Some(text));
    }

    #[test]
    fn marks_that_are_not_markdowns_are_kept() {
        for text in [
            "A diet of s*** sandwiches, f***ed up, and n*****.",
            "Rated 5 * 4 by [Sic] (them)",
            "The file_name_here is odd",
            "One star* and a note",
        ] {
            assert_eq!(unmarked(text), text);
        }
        assert_eq!(
            unmarked("_Kid A_'s **best**, ***by far***"),
            "Kid A's best, by far"
        );
        assert_eq!(
            unmarked("![Sleeve](http://x/s.jpg) > one\n> two\n- three"),
            " > one two three"
        );
        assert_eq!(
            unmarked("[Björk](http://x)[Low](http://y_(band)) ](z"),
            "BjörkLow ](z"
        );
    }

    #[test]
    fn a_review_keeps_its_publication_date_and_licence() {
        let written: Written = serde_json::from_str(
            r#"{"id":"c508","text":"A classic.","rating":null,"license_id":"CC BY-NC-SA 3.0","language":"en",
                "published_on":"Wed, 25 Apr 2007 00:00:00 GMT","source":"BBC","user":{"display_name":"Jon Lusk"}}"#,
        )
        .unwrap();
        let review = review(written).expect("a review");
        assert_eq!(review.publication, "BBC");
        assert_eq!(review.published_at.as_deref(), Some("2007-04-25"));
        assert_eq!(review.licence.as_deref(), Some("CC BY-NC-SA 3.0"));
        assert_eq!((review.rating, review.score), (None, None));
    }

    #[test]
    fn drafts_are_left_out() {
        let written: Written =
            serde_json::from_str(r#"{"id":"1","text":"x","is_draft":true}"#).unwrap();
        assert_eq!(review(written), None);
    }
}
