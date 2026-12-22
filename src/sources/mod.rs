//! Where the data comes from. Each API is one file implementing [`Source`]
//! and one line in [`registry`].

mod bandcamp;
mod commons;
mod cover_art;
mod critiquebrainz;
mod deezer;
mod discogs;
mod itunes;
mod listenbrainz;
pub mod musicbrainz;
pub mod previews;
mod quotations;
mod theaudiodb;
mod wikidata;
mod wikimedia;
mod wikipedia;
mod wikitext;

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use unicode_normalization::UnicodeNormalization;

use crate::model::{Found, Ids, Kind, Review, fold};
use crate::net::{FetchError, Net};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// What a source is asked about: an entity, and where the sources it
/// [`needs`](Source::needs) said to look, with the reviews they found.
#[derive(Debug, Clone)]
pub struct Subject {
    pub kind: Kind,
    pub mbid: String,
    pub ids: Ids,
    pub reviews: Vec<Review>,
}

/// One answer for each subject asked about, in the same order; `None` where
/// the source has nothing, which is remembered as such.
pub type Answers = Result<Vec<Option<Found>>, FetchError>;

pub trait Source: Send + Sync {
    /// Stored beside everything it said, so it never changes.
    fn name(&self) -> &'static str;

    /// Raised when a change here would answer better. What earlier ones said,
    /// absences included, is then served only until it has been asked again.
    fn revision(&self) -> i64 {
        1
    }

    /// The host whose pace decides how long its queue takes.
    fn host(&self) -> &'static str;

    fn kinds(&self) -> &'static [Kind] {
        &[Kind::Artist, Kind::Album]
    }

    /// Sources to hear from first, because they give the ids or the reviews this
    /// one needs.
    fn needs(&self) -> &'static [&'static str] {
        &[]
    }

    /// Subjects one round of requests can cover.
    fn batch(&self) -> usize {
        1
    }

    /// How long an answer is served before it is asked for again.
    fn fresh_for(&self) -> Duration {
        30 * DAY
    }

    fn fetch<'a>(&'a self, net: &'a Net, subjects: &'a [Subject]) -> BoxFuture<'a, Answers>;
}

/// Every source, in the order their answers are preferred: the first with a
/// name names the entity, and lists run in this order. Discogs answers only to
/// a token.
pub fn registry(discogs: Option<String>) -> Vec<Arc<dyn Source>> {
    let mut sources: Vec<Arc<dyn Source>> = vec![
        Arc::new(musicbrainz::MusicBrainz),
        Arc::new(wikidata::Wikidata),
        Arc::new(wikipedia::Wikipedia),
        Arc::new(commons::Chosen),
        Arc::new(commons::Photographs),
        Arc::new(bandcamp::Bandcamp),
        Arc::new(cover_art::CoverArtArchive),
        Arc::new(theaudiodb::TheAudioDb),
        // Before Deezer, since its similar artists carry ids.
        Arc::new(listenbrainz::ListenBrainz),
        Arc::new(deezer::Deezer),
        Arc::new(itunes::Itunes),
        Arc::new(critiquebrainz::CritiqueBrainz),
    ];
    for preview in previews::all() {
        sources.push(Arc::new(preview));
    }
    if let Some(token) = discogs {
        // After Bandcamp, whose notes are more often about the music.
        let bandcamp = sources.iter().position(|s| s.name() == "bandcamp");
        sources.insert(
            bandcamp.map_or(sources.len(), |at| at + 1),
            Arc::new(discogs::Discogs { token }),
        );
    }
    sources
}

/// The text of a fragment of HTML, on one line.
fn plain(html: &str) -> String {
    let mut text = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            c if !in_tag => text.push(c),
            _ => {}
        }
    }
    // `&amp;` last, so that an escaped entity is not unescaped twice.
    let text = text
        .replace("&nbsp;", " ")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#039;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
}

/// A title less any `(band)` after it.
fn bare(title: &str) -> &str {
    title.split(" (").next().unwrap_or(title)
}

/// Whether a text holds the whole of a name, less any `(band)` after it and
/// without regard to accents. "The" may be missing from the front of a name,
/// unless that leaves one word: "Fall" is in the titles of much besides The
/// Fall.
fn holds(title: &str, name: &str) -> bool {
    let folded = |text: &str| -> Vec<String> {
        // Composed, or a word would end at each accent.
        let text: String = text.replace('&', " and ").nfc().collect();
        words(&text).map(fold).collect()
    };
    let (name, title) = (folded(bare(name)), folded(title));
    let name = match &name[..] {
        [the, rest @ ..] if the == "the" && rest.len() > 1 => rest,
        name => name,
    };
    !name.is_empty() && title.windows(name.len()).any(|run| run == name)
}

/// The first `limit` characters or so of a text, ending on a whole word.
fn excerpt(text: &str, limit: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let Some((cut, _)) = text.char_indices().nth(limit) else {
        return text;
    };
    let end = text[..cut].rfind(' ').unwrap_or(cut);
    format!("{}…", text[..end].trim_end_matches([',', ';', ':', '.']))
}

fn filled(value: Option<String>) -> Option<String> {
    value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_is_registered_after_the_sources_it_needs() {
        let mut seen = Vec::new();
        for source in registry(Some("token".into())) {
            for need in source.needs() {
                assert!(seen.contains(need), "{} needs {need}", source.name());
            }
            assert!(!seen.contains(&source.name()), "{} twice", source.name());
            seen.push(source.name());
        }
    }

    #[test]
    fn html_becomes_its_text() {
        assert_eq!(
            plain("<a href=\"//x\">Michell\n Zappa</a> &amp; co &amp;lt;"),
            "Michell Zappa & co &lt;"
        );
    }

    #[test]
    fn a_title_holds_a_name_as_whole_words() {
        assert!(holds("File:low live 2011.jpg", "Low (band)"));
        assert!(!holds("Yellow stage.jpg", "Low (band)"));
        assert!(!holds("Yellow stage.jpg", "!!!"));
    }

    #[test]
    fn a_name_is_held_however_its_accents_are_written() {
        for title in [
            "Sigur Ros live 2005.jpg",
            "Sigur Rós, Leeds.jpg",
            "Sigur Ro\u{301}s.jpg",
        ] {
            assert!(holds(title, "Sigur Rós"), "{title}");
        }
        assert!(holds("Sigur Rós.jpg", "Sigur Ros"));
        assert!(holds("Belle and Sebastian.jpg", "Belle & Sebastian"));
    }

    #[test]
    fn a_name_may_lose_its_article_where_more_than_a_word_is_left() {
        assert!(holds(
            "Velvet Underground 1966.jpg",
            "The Velvet Underground"
        ));
        assert!(holds("The Fall, Manchester 1984.jpg", "The Fall (band)"));
        assert!(!holds("Fall, Manchester 1984.jpg", "The Fall (band)"));
        assert!(!holds("Underground 1966.jpg", "The Velvet Underground"));
    }

    #[test]
    fn an_excerpt_ends_on_a_whole_word() {
        assert_eq!(excerpt("one two, three", 10), "one two…");
        assert_eq!(excerpt("one  two", 10), "one two");
        assert_eq!(excerpt("ééééé", 3), "ééé…");
    }
}
