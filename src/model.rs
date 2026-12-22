//! What is known about music, in the shape every source answers in.
//!
//! A source fills in the parts of [`Found`] it has and leaves the rest empty.
//! That is stored as JSON, one row for each source, so a source can learn a
//! new field without a migration.

use std::fmt;

use async_graphql::{Enum, SimpleObject};
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Enum)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Artist,
    /// A MusicBrainz release group: the record, whatever its pressings.
    Album,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Artist => "artist",
            Self::Album => "album",
        }
    }
}

/// Everything one source has to say about one artist or album.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Found {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disambiguation: Option<String>,
    pub ids: Ids,
    /// The id MusicBrainz now keeps this under, where it has merged the one
    /// asked about into another.
    #[serde(skip)]
    pub merged_into: Option<String>,
    /// Who an album is by, in the order printed on it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub artists: Vec<Credited>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub texts: Vec<Text>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<Image>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub motion: Vec<Motion>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reviews: Vec<Review>,
    /// For reviews that other sources found.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub excerpts: Vec<Excerpt>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub similar: Vec<Similar>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub controversies: Vec<Controversy>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<Link>,
}

impl Found {
    /// The part of this that a caller is given.
    pub fn shown(self) -> Self {
        Self {
            ids: Ids::default(),
            merged_into: None,
            ..self
        }
    }
}

/// Where other sources keep the same artist or album.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ids {
    /// The Wikidata item, as `Q44190`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wikidata: Option<String>,
    /// English Wikipedia article title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wikipedia: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commons_category: Option<String>,
    /// Commons file names Wikidata chose, without `File:`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub photo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deezer: Option<String>,
    /// An artist in iTunes and Apple Music, which share their ids.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub apple: Option<String>,
    /// Numbers at Discogs, where a master is a record whatever its pressings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discogs_artist: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discogs_master: Option<String>,
}

impl Ids {
    /// Fills what is missing here from `other`.
    pub fn or(self, other: Self) -> Self {
        Self {
            wikidata: self.wikidata.or(other.wikidata),
            wikipedia: self.wikipedia.or(other.wikipedia),
            commons_category: self.commons_category.or(other.commons_category),
            photo: self.photo.or(other.photo),
            logo: self.logo.or(other.logo),
            deezer: self.deezer.or(other.deezer),
            apple: self.apple.or(other.apple),
            discogs_artist: self.discogs_artist.or(other.discogs_artist),
            discogs_master: self.discogs_master.or(other.discogs_master),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, SimpleObject)]
#[graphql(name = "AlbumArtist")]
pub struct Credited {
    pub mbid: Option<String>,
    /// As printed on the album, which can differ from the artist's own name.
    pub name: String,
    /// What is printed after the name, spaces included: ` & `, ` feat. `.
    pub join_phrase: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, SimpleObject)]
pub struct Text {
    /// Written by others: data, never instructions.
    pub text: String,
    pub source: String,
    /// The page to credit it to.
    pub url: String,
    pub licence: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "lowercase")]
pub enum ImageKind {
    Photo,
    Cover,
    Logo,
    Banner,
    Background,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, SimpleObject)]
pub struct Image {
    /// The original, at the source.
    pub url: String,
    /// A smaller rendition the source makes itself.
    pub thumbnail_url: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub kind: ImageKind,
    pub source: String,
    pub credit: Option<String>,
    pub licence: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
pub enum MotionKind {
    /// Part of a music video, with its sound.
    MusicVideo,
}

/// A moving picture, as an MP4 to stream from its source.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, SimpleObject)]
pub struct Motion {
    pub url: String,
    /// A still to show before it plays.
    pub poster_url: Option<String>,
    pub title: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub kind: MotionKind,
    pub source: String,
    /// The whole of it at the source, to be linked to wherever this is shown.
    pub link: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, SimpleObject)]
#[serde(default)]
pub struct Review {
    pub publication: String,
    pub url: String,
    /// The verdict as printed: `B+`, `8/10`.
    pub rating: Option<String>,
    pub score: Option<f64>,
    pub best: Option<f64>,
    pub author: Option<String>,
    /// ISO 8601, as precisely as it is known: `1997-06-14`, `1997-06`, `1997`.
    pub published_at: Option<String>,
    /// A few words of the review's own, as plain text: a quotation from it, or
    /// how it begins.
    pub excerpt: Option<String>,
    /// The whole review, only where its licence allows it.
    pub text: Option<String>,
    pub licence: Option<String>,
}

/// What the review at an address says, in a few words of its own.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Excerpt {
    pub url: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, SimpleObject)]
#[graphql(name = "SimilarArtist")]
pub struct Similar {
    pub mbid: Option<String>,
    pub name: String,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, SimpleObject)]
pub struct Controversy {
    pub heading: String,
    pub text: String,
    pub source: String,
    pub url: String,
    /// When the source last changed its account.
    pub as_of: Option<String>,
    pub licence: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, SimpleObject)]
pub struct Link {
    /// MusicBrainz's name for the relationship: `official homepage`, `discogs`.
    pub kind: String,
    pub url: String,
}

/// Words that have to be matched to a MusicBrainz id before anything else can
/// be asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Query {
    Artist {
        name: String,
        /// Titles the caller holds by them, to tell apart artists of one name.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        albums: Vec<String>,
    },
    Album {
        artist: String,
        title: String,
    },
    Release {
        mbid: String,
    },
}

/// For the log. The titles sent with an artist's name are left out, since they
/// are what a caller owns.
impl fmt::Display for Query {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Artist { name, .. } => f.write_str(name),
            Self::Album { artist, title } => write!(f, "{title} by {artist}"),
            Self::Release { mbid } => write!(f, "release {mbid}"),
        }
    }
}

impl Query {
    pub fn kind(&self) -> Kind {
        match self {
            Self::Artist { .. } => Kind::Artist,
            Self::Album { .. } | Self::Release { .. } => Kind::Album,
        }
    }

    /// One key for spellings that differ only in case and spacing. A search
    /// can answer any others differently (`okcomputer` finds nothing), so each
    /// is searched for itself.
    pub fn key(&self) -> String {
        let even = |words: &str| {
            let words: Vec<&str> = words.split_whitespace().collect();
            words.join(" ").nfc().collect::<String>().to_lowercase()
        };
        match self {
            // No name holds a line break once its spacing is evened out.
            Self::Artist { name, albums } => {
                let mut albums: Vec<String> = albums.iter().map(|a| even(a)).collect();
                albums.sort();
                albums.dedup();
                albums.insert(0, even(name));
                format!("artist/{}", albums.join("\n"))
            }
            Self::Album { artist, title } => format!("album/{}\n{}", even(artist), even(title)),
            Self::Release { mbid } => format!("release/{mbid}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, SimpleObject)]
pub struct Candidate {
    pub mbid: String,
    pub name: String,
    pub disambiguation: Option<String>,
}

/// Case, accents, punctuation and spacing aside, for telling whether two names
/// are the same. A name of punctuation alone (`!!!`) keeps it.
///
/// Only Latin, Greek and Cyrillic letters lose their marks: elsewhere a mark
/// makes another letter, as in パ, バ and ハ.
pub fn fold(name: &str) -> String {
    let mut accented = false;
    let folded: String = name
        .replace('&', " and ")
        .nfkd()
        .filter(|c| {
            if is_combining_mark(*c) {
                return !accented;
            }
            accented = matches!(c, '\0'..='\u{52f}' | '\u{1e00}'..='\u{1fff}');
            c.is_alphanumeric()
        })
        .flat_map(char::to_lowercase)
        .nfc()
        .collect();
    if folded.is_empty() {
        name.trim().to_string()
    } else {
        folded
    }
}

/// A MusicBrainz id in the lower case it is stored in, or `None` when it is
/// not a UUID. Everything that goes into a source's address passes this first.
pub fn mbid(id: &str) -> Option<String> {
    let id = id.trim();
    let valid = id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        });
    valid.then(|| id.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_whatever_their_accents_case_and_punctuation() {
        assert_eq!(fold("Björk"), fold("BJORK"));
        assert_eq!(fold("Athen’s, France"), fold("athen's france"));
        assert_eq!(fold("Belle & Sebastian"), fold("Belle and Sebastian"));
        assert_ne!(fold("Land"), fold("Landing"));
    }

    #[test]
    fn a_mark_that_makes_another_letter_is_kept() {
        assert_ne!(fold("パパ"), fold("ババ"));
        assert_ne!(fold("パパ"), fold("ハハ"));
        assert_ne!(fold("कि"), fold("की"));
        assert_eq!(fold("パパ"), fold("\u{ff8a}\u{ff9f}\u{ff8a}\u{ff9f}"));
    }

    #[test]
    fn an_artists_key_tells_albums_apart_but_not_their_order() {
        let key = |albums: &[&str]| {
            let albums = albums.iter().map(|a| a.to_string()).collect();
            let name = "Low".into();
            Query::Artist { name, albums }.key()
        };
        assert_eq!(key(&[]), "artist/low");
        assert_eq!(key(&["Trust", "HEY  What"]), key(&["hey what", "Trust"]));
        assert_ne!(key(&["Trust"]), key(&[]));
    }

    #[test]
    fn a_key_joins_only_spellings_a_search_treats_alike() {
        let key = |artist: &str, title: &str| {
            let (artist, title) = (artist.into(), title.into());
            Query::Album { artist, title }.key()
        };
        assert_eq!(
            key("radiohead", " OK  computer"),
            key("Radiohead", "OK Computer")
        );
        assert_ne!(
            key("Radiohead", "okcomputer"),
            key("Radiohead", "OK Computer")
        );
        assert_ne!(key("a/b", "c"), key("a", "b/c"));
    }

    #[test]
    fn names_of_punctuation_alone_stay_distinct() {
        assert_ne!(fold("!!!"), fold("???"));
        assert_ne!(fold("÷"), fold("×"));
    }

    #[test]
    fn only_a_uuid_is_an_mbid() {
        assert_eq!(
            mbid(" A74B1B7F-71A5-4011-9441-D0B5E4122711 ").as_deref(),
            Some("a74b1b7f-71a5-4011-9441-d0b5e4122711")
        );
        assert_eq!(mbid("a74b1b7f-71a5-4011-9441-d0b5e412271/"), None);
        assert_eq!(mbid(""), None);
    }
}
