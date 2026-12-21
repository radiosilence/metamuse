//! MusicBrainz: names, genres, links to everything else, and the search that
//! turns a caller's words into an id.

use futures_util::future::BoxFuture;
use serde::Deserialize;

use super::{Answers, Source, Subject, filled};
use crate::model::{Candidate, Found, Ids, Kind, Link, Query, fold};
use crate::net::{FetchError, Net};

pub const HOST: &str = "musicbrainz.org";
/// The most a search returns at once. An exact name does not always score
/// highest: sixteen artists are called Low, and all but one rank below others
/// that only contain the word.
const SEARCHED: &str = "100";
const MAX_CANDIDATES: usize = 10;
const MAX_GENRES: usize = 12;
const MAX_LINKS: usize = 80;

pub struct MusicBrainz;

#[derive(Deserialize)]
struct Entity {
    #[serde(alias = "title")]
    name: String,
    disambiguation: Option<String>,
    #[serde(default)]
    genres: Vec<Genre>,
    #[serde(default)]
    relations: Vec<Relation>,
}

#[derive(Deserialize)]
struct Genre {
    name: String,
    count: i64,
}

#[derive(Deserialize)]
struct Relation {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    ended: bool,
    url: Option<Url>,
}

#[derive(Deserialize)]
struct Url {
    resource: String,
}

impl Source for MusicBrainz {
    fn name(&self) -> &'static str {
        "musicbrainz"
    }

    fn host(&self) -> &'static str {
        HOST
    }

    fn fetch<'a>(&'a self, net: &'a Net, subjects: &'a [Subject]) -> BoxFuture<'a, Answers> {
        Box::pin(async move {
            let mut answers = Vec::with_capacity(subjects.len());
            for subject in subjects {
                let entity = match subject.kind {
                    Kind::Artist => "artist",
                    Kind::Album => "release-group",
                };
                let path = format!("/ws/2/{entity}/{}", subject.mbid);
                let query = [("inc", "url-rels genres"), ("fmt", "json")];
                let answer: Option<Entity> = net.get(HOST, &path, &query).await?;
                answers.push(answer.map(found));
            }
            Ok(answers)
        })
    }
}

fn found(entity: Entity) -> Found {
    let mut genres = entity.genres;
    genres.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
    let mut links: Vec<Link> = Vec::new();
    for relation in entity.relations.into_iter().filter(|r| !r.ended) {
        if let Some(url) = relation.url
            && !links.iter().any(|l| l.url == url.resource)
        {
            links.push(Link {
                kind: relation.kind,
                url: url.resource,
            });
        }
    }
    links.truncate(MAX_LINKS);
    let deezer = links.iter().find_map(|link| {
        let id = link.url.split_once("deezer.com/artist/")?.1;
        (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then(|| id.to_string())
    });
    Found {
        name: Some(entity.name),
        disambiguation: filled(entity.disambiguation),
        ids: Ids {
            deezer,
            ..Ids::default()
        },
        genres: genres
            .into_iter()
            .take(MAX_GENRES)
            .map(|g| g.name)
            .collect(),
        links,
        ..Found::default()
    }
}

/// What a caller's words turned out to mean.
#[derive(Debug, PartialEq, Eq)]
pub enum Resolution {
    Found { mbid: String, name: String },
    Ambiguous(Vec<Candidate>),
    Missing,
}

#[derive(Deserialize)]
struct ArtistSearch {
    count: usize,
    artists: Vec<ArtistHit>,
}

#[derive(Deserialize)]
struct ArtistHit {
    id: String,
    name: String,
    disambiguation: Option<String>,
    #[serde(default)]
    aliases: Vec<Alias>,
}

#[derive(Deserialize)]
struct Alias {
    name: String,
}

#[derive(Deserialize)]
struct AlbumSearch {
    count: usize,
    #[serde(rename = "release-groups")]
    albums: Vec<AlbumHit>,
}

#[derive(Deserialize)]
struct AlbumHit {
    id: String,
    title: String,
    disambiguation: Option<String>,
    #[serde(rename = "primary-type")]
    primary: Option<String>,
    #[serde(rename = "secondary-types")]
    secondary: Option<Vec<String>>,
    #[serde(rename = "artist-credit", default)]
    credit: Vec<Credit>,
}

#[derive(Deserialize)]
struct Credit {
    name: String,
    #[serde(default)]
    joinphrase: Option<String>,
    artist: Option<CreditedArtist>,
}

#[derive(Deserialize)]
struct CreditedArtist {
    name: String,
}

#[derive(Deserialize)]
struct Release {
    #[serde(rename = "release-group")]
    album: Option<ReleaseGroup>,
}

#[derive(Deserialize)]
struct ReleaseGroup {
    id: String,
    title: String,
}

/// Looks a caller's words up. Only an exact name (as [`fold`] sees it) counts:
/// text about another artist of a similar name is worse than none.
pub async fn resolve(net: &Net, query: &Query) -> Result<Resolution, FetchError> {
    match query {
        Query::Artist { name } => {
            let phrase = phrase(name);
            let lucene = format!("artist:{phrase} OR alias:{phrase}");
            let query = [("query", &*lucene), ("limit", SEARCHED), ("fmt", "json")];
            let hits: Option<ArtistSearch> = net.get(HOST, "/ws/2/artist", &query).await?;
            Ok(hits.map_or(Resolution::Missing, |h| {
                let all = h.count <= h.artists.len();
                choose_artist(name, h.artists, all)
            }))
        }
        Query::Album { artist, title } => {
            let lucene = format!(
                "releasegroup:{} AND artist:{}",
                phrase(title),
                phrase(artist)
            );
            let query = [("query", &*lucene), ("limit", SEARCHED), ("fmt", "json")];
            let hits: Option<AlbumSearch> = net.get(HOST, "/ws/2/release-group", &query).await?;
            Ok(hits.map_or(Resolution::Missing, |h| {
                let all = h.count <= h.albums.len();
                choose_album(artist, title, h.albums, all)
            }))
        }
        Query::Release { mbid } => {
            let path = format!("/ws/2/release/{mbid}");
            let query = [("inc", "release-groups"), ("fmt", "json")];
            let release: Option<Release> = net.get(HOST, &path, &query).await?;
            Ok(match release.and_then(|r| r.album) {
                Some(album) => Resolution::Found {
                    mbid: album.id,
                    name: album.title,
                },
                None => Resolution::Missing,
            })
        }
    }
}

/// A phrase in MusicBrainz's search syntax, where nothing a caller sends can
/// end the quotation.
fn phrase(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// `all` says whether `hits` is everything the search found.
fn choose_artist(name: &str, hits: Vec<ArtistHit>, all: bool) -> Resolution {
    let asked = fold(name);
    let (named, others): (Vec<_>, Vec<_>) =
        hits.into_iter().partition(|hit| fold(&hit.name) == asked);
    // An alias decides only where nobody goes by the name itself.
    let matches = if named.is_empty() {
        others
            .into_iter()
            .filter(|hit| hit.aliases.iter().any(|a| fold(&a.name) == asked))
            .collect()
    } else {
        named
    };
    let matches = matches
        .into_iter()
        .map(|hit| Candidate {
            mbid: hit.id,
            name: hit.name,
            disambiguation: filled(hit.disambiguation),
        })
        .collect();
    one(matches, all)
}

fn choose_album(artist: &str, title: &str, hits: Vec<AlbumHit>, all: bool) -> Resolution {
    let (artist, title) = (fold(artist), fold(title));
    let matches: Vec<AlbumHit> = hits
        .into_iter()
        .filter(|hit| fold(&hit.title) == title && credited(&hit.credit, &artist))
        .collect();
    // A record often shares its title with its own single, or with a live or
    // remixed version of itself. The plain album is what the title means.
    let plain = |kind: &str| -> Vec<&AlbumHit> {
        matches
            .iter()
            .filter(|hit| {
                hit.primary.as_deref() == Some(kind)
                    && hit.secondary.as_ref().is_none_or(Vec::is_empty)
            })
            .collect()
    };
    let preferred = ["Album", "EP", "Single"]
        .into_iter()
        .map(plain)
        .find(|hits| !hits.is_empty())
        .unwrap_or_else(|| matches.iter().collect());
    let matches = preferred
        .into_iter()
        .map(|hit| Candidate {
            mbid: hit.id.clone(),
            name: hit.title.clone(),
            disambiguation: filled(hit.disambiguation.clone()),
        })
        .collect();
    one(matches, all)
}

/// Whether `artist` is the whole credit, or one of the artists in it.
fn credited(credit: &[Credit], artist: &str) -> bool {
    let whole: String = credit
        .iter()
        .flat_map(|c| [c.name.as_str(), c.joinphrase.as_deref().unwrap_or("")])
        .collect();
    fold(&whole) == artist
        || credit.iter().any(|c| {
            fold(&c.name) == artist || c.artist.as_ref().is_some_and(|a| fold(&a.name) == artist)
        })
}

/// The only match, if it is known to be the only one: among hits that were cut
/// short, another of the same name may be missing.
fn one(mut matches: Vec<Candidate>, all: bool) -> Resolution {
    match matches.len() {
        0 => Resolution::Missing,
        1 if all => {
            let only = matches.remove(0);
            Resolution::Found {
                mbid: only.mbid,
                name: only.name,
            }
        }
        _ => {
            matches.truncate(MAX_CANDIDATES);
            Resolution::Ambiguous(matches)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn artist(id: &str, name: &str, alias: &str) -> ArtistHit {
        ArtistHit {
            id: id.into(),
            name: name.into(),
            disambiguation: None,
            aliases: vec![Alias { name: alias.into() }],
        }
    }

    fn album(id: &str, title: &str, by: &str, primary: &str, secondary: &[&str]) -> AlbumHit {
        AlbumHit {
            id: id.into(),
            title: title.into(),
            disambiguation: None,
            primary: Some(primary.into()),
            secondary: Some(secondary.iter().map(|s| s.to_string()).collect()),
            credit: vec![Credit {
                name: by.into(),
                joinphrase: None,
                artist: None,
            }],
        }
    }

    fn id(resolution: Resolution) -> Option<String> {
        match resolution {
            Resolution::Found { mbid, .. } => Some(mbid),
            _ => None,
        }
    }

    #[test]
    fn an_artist_is_matched_by_whole_name_only() {
        let hits = vec![
            artist("1", "Radiohead", ""),
            artist("2", "Radiohead Tribute", ""),
        ];
        assert_eq!(
            id(choose_artist("radiohead", hits, true)).as_deref(),
            Some("1")
        );
        let hits = vec![artist("2", "Radiohead Tribute", "")];
        assert_eq!(choose_artist("Radiohead", hits, true), Resolution::Missing);
    }

    #[test]
    fn two_artists_of_one_name_are_ambiguous() {
        let hits = vec![artist("1", "Low", ""), artist("2", "LOW", "")];
        let Resolution::Ambiguous(candidates) = choose_artist("Low", hits, true) else {
            panic!("a guess was made between two artists");
        };
        assert_eq!(candidates.len(), 2);
    }

    #[test]
    fn one_match_among_hits_cut_short_is_not_taken_for_the_only_one() {
        let hits = vec![artist("1", "Low", ""), artist("2", "Low Roar", "")];
        let Resolution::Ambiguous(candidates) = choose_artist("Low", hits, false) else {
            panic!("other artists called Low were never seen");
        };
        assert_eq!(candidates.len(), 1);
    }

    #[test]
    fn an_alias_decides_only_where_no_name_matches() {
        let hits = vec![artist("1", "Prince", ""), artist("2", "Somebody", "Prince")];
        assert_eq!(
            id(choose_artist("Prince", hits, true)).as_deref(),
            Some("1")
        );
        let hits = vec![artist("2", "Sigur Rós", "Victory Rose")];
        assert_eq!(
            id(choose_artist("Victory Rose", hits, true)).as_deref(),
            Some("2")
        );
    }

    #[test]
    fn a_title_means_the_album_before_its_single_or_a_live_version() {
        let hits = vec![
            album("1", "Blue", "Joni Mitchell", "Single", &[]),
            album("2", "Blue", "Joni Mitchell", "Album", &[]),
            album("3", "Blue", "Joni Mitchell", "Album", &["Live"]),
            album("4", "Blue", "Somebody Else", "Album", &[]),
        ];
        let chosen = choose_album("Joni Mitchell", "Blue", hits, true);
        assert_eq!(id(chosen).as_deref(), Some("2"));
    }

    #[test]
    fn a_shared_credit_matches_whole_or_by_either_artist() {
        let credit = [
            Credit {
                name: "Brian Eno".into(),
                joinphrase: Some(" & ".into()),
                artist: None,
            },
            Credit {
                name: "David Byrne".into(),
                joinphrase: None,
                artist: None,
            },
        ];
        assert!(credited(&credit, &fold("Brian Eno and David Byrne")));
        assert!(credited(&credit, &fold("David Byrne")));
        assert!(!credited(&credit, &fold("Brian")));
    }

    #[test]
    fn a_name_cannot_leave_its_quotation() {
        assert_eq!(phrase(r#"a" OR b\"#), r#""a\" OR b\\""#);
    }
}
