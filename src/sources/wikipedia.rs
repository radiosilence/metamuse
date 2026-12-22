//! English Wikipedia: an article's opening as a biography or description, its
//! sections on controversies, and the scores in its table of reviews.

use futures_util::future::BoxFuture;

use super::{Answers, Source, Subject, wikimedia, wikitext};
use crate::model::{Controversy, Found, Text};
use crate::net::Net;

const HOST: &str = "en.wikipedia.org";
const NAME: &str = "Wikipedia";
/// How the words of a heading that names something held against the artist
/// begin. "Assault" and "scandal" are not here: the one may have been suffered,
/// and the other is a common title.
const CHARGES: [&str; 6] = [
    "allegation",
    "accusation",
    "antisemit",
    "racist",
    "misconduct",
    "lawsuit",
];
/// Words beside a charge that put it on somebody else: "Campaign against racist
/// policing", "Allegations against a director".
const OPPOSED: [&str; 5] = ["against", "opposition", "opposing", "fighting", "activis"];

pub struct Wikipedia;

impl Source for Wikipedia {
    fn name(&self) -> &'static str {
        "wikipedia"
    }

    fn host(&self) -> &'static str {
        HOST
    }

    fn needs(&self) -> &'static [&'static str] {
        &["wikidata"]
    }

    fn fetch<'a>(&'a self, net: &'a Net, subjects: &'a [Subject]) -> BoxFuture<'a, Answers> {
        Box::pin(async move {
            let mut answers = Vec::with_capacity(subjects.len());
            for subject in subjects {
                let Some(title) = &subject.ids.wikipedia else {
                    answers.push(None);
                    continue;
                };
                let body = wikimedia::get(
                    net,
                    HOST,
                    &[
                        ("action", "query"),
                        ("prop", "extracts|info|revisions"),
                        ("inprop", "url"),
                        ("explaintext", "1"),
                        ("rvprop", "content|timestamp"),
                        ("rvslots", "main"),
                        ("redirects", "1"),
                        ("titles", title),
                    ],
                )
                .await?;
                let page = &body["query"]["pages"][0];
                let revision = &page["revisions"][0];
                answers.push(article(
                    page["extract"].as_str().unwrap_or_default(),
                    revision["slots"]["main"]["content"]
                        .as_str()
                        .unwrap_or_default(),
                    page["fullurl"].as_str(),
                    revision["timestamp"].as_str(),
                ));
            }
            Ok(answers)
        })
    }
}

fn article(extract: &str, source: &str, url: Option<&str>, revised: Option<&str>) -> Option<Found> {
    let url = url?;
    let sections = sections(extract);
    let opening = sections.first().map(|s| s.text.clone()).unwrap_or_default();
    if opening.is_empty() {
        return None;
    }
    let mut controversies = Vec::new();
    let mut included = 0;
    for (i, section) in sections.iter().enumerate() {
        if i < included || !controversial(section.heading) {
            continue;
        }
        // The section's own text, then that of the sections inside it.
        let inside = sections[i + 1..]
            .iter()
            .take_while(|s| s.level > section.level);
        included = i + 1 + inside.clone().count();
        let text = std::iter::once(section.text.as_str())
            .chain(inside.map(|s| s.text.as_str()))
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if !text.is_empty() {
            controversies.push(Controversy {
                heading: section.heading.to_string(),
                text,
                source: NAME.into(),
                url: format!("{url}#{}", section.heading.replace(' ', "_")),
                as_of: revised.and_then(|r| r.get(..10)).map(String::from),
                licence: Some(wikimedia::LICENCE.into()),
            });
        }
    }
    Some(Found {
        texts: vec![Text {
            text: opening,
            source: NAME.into(),
            url: url.to_string(),
            licence: Some(wikimedia::LICENCE.into()),
        }],
        reviews: wikitext::reviews(source, url),
        controversies,
        ..Found::default()
    })
}

/// Whether a heading says its section is about a controversy. Missing one is
/// better than calling something else one.
fn controversial(heading: &str) -> bool {
    let heading = heading.to_lowercase();
    if heading.contains("controvers") {
        return true;
    }
    // A chapter of a career, "2009–2012: Third album, lawsuit and tour", is
    // mostly about the rest of what it lists.
    if heading.starts_with(|c: char| c.is_ascii_digit()) {
        return false;
    }
    if heading.contains("legal issues") || heading.contains("legal problems") {
        return true;
    }
    let words: Vec<&str> = super::words(&heading).collect();
    let any = |starts: &[&str]| {
        words
            .iter()
            .any(|word| starts.iter().any(|start| word.starts_with(start)))
    };
    // Whole, since "antisemitism" begins with it.
    any(&CHARGES) && !any(&OPPOSED) && !words.contains(&"anti")
}

struct Section<'a> {
    /// 1 for the opening, 2 for `== Heading ==`, and so on.
    level: usize,
    heading: &'a str,
    text: String,
}

/// An article's plain text by section, the opening first.
fn sections(extract: &str) -> Vec<Section<'_>> {
    let mut sections = vec![Section {
        level: 1,
        heading: "",
        text: String::new(),
    }];
    for line in extract.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let level = line.bytes().take_while(|b| *b == b'=').count();
        if level >= 2 && line.len() > 2 * level && line.ends_with(&line[..level]) {
            sections.push(Section {
                level,
                heading: line[level..line.len() - level].trim(),
                text: String::new(),
            });
        } else if let Some(section) = sections.last_mut() {
            if !section.text.is_empty() {
                section.text.push('\n');
            }
            section.text.push_str(line);
        }
    }
    sections
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARTICLE: &str = "An English band.\n\n\nThey formed in 1985.\n\n== History ==\nLong.\n\n== Controversies ==\n\n=== The shirt ===\nIt was worn.\n=== The tour controversy ===\nIt went ahead.\n== Members ==\nFive.";

    #[test]
    fn the_opening_is_the_text_before_the_first_heading() {
        let found = article(
            ARTICLE,
            "",
            Some("https://en.wikipedia.org/wiki/Band"),
            None,
        )
        .expect("an article");
        assert_eq!(
            found.texts[0].text,
            "An English band.\nThey formed in 1985."
        );
        assert_eq!(found.texts[0].licence.as_deref(), Some("CC BY-SA 4.0"));
    }

    #[test]
    fn a_heading_names_a_controversy_only_where_it_is_the_artists_own() {
        for heading in [
            "Controversies",
            "Legal issues",
            "Antisemitism and Nazism",
            "Abuse allegations",
            "Racist comments",
        ] {
            assert!(controversial(heading), "{heading}");
        }
        for heading in [
            "Politics",
            "Public image",
            "Anti-racist activism",
            "Campaign against antisemitism",
            "Sexual harassment allegations against Lars von Trier",
            "Anti-racist work",
            "Scandal",
            "Assault and recovery",
            "2009–2012: Third album, lawsuit and world tour",
        ] {
            assert!(!controversial(heading), "{heading}");
        }
    }

    #[test]
    fn a_controversy_holds_its_subsections_and_nothing_after_them() {
        let found = article(
            ARTICLE,
            "",
            Some("https://en.wikipedia.org/wiki/Band"),
            Some("2026-12-01T10:00:00Z"),
        )
        .expect("an article");
        let [controversy] = &found.controversies[..] else {
            panic!("one section is about controversies");
        };
        assert_eq!(controversy.text, "It was worn.\nIt went ahead.");
        assert_eq!(
            controversy.url,
            "https://en.wikipedia.org/wiki/Band#Controversies"
        );
        assert_eq!(controversy.as_of.as_deref(), Some("2026-12-01"));
    }

    #[test]
    fn a_missing_page_is_nothing() {
        assert_eq!(article("", "", None, None), None);
    }
}
