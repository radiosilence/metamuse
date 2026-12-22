//! MusicBrainz: names, who albums are by, genres, links to everything else, and the search that
//! turns a caller's words into an id.

use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::{Answers, Source, Subject, filled};
use crate::model::{Candidate, Credited, Found, Ids, Kind, Link, Query, fold, mbid};
use crate::net::{FetchError, Net};

pub const HOST: &str = "musicbrainz.org";
/// As [`Source::revision`], for how names are turned into ids.
pub const RESOLVER: i64 = 1;
/// The most a search returns at once. An exact name does not always score
/// highest: sixteen artists are called Low, and all but one rank below others
/// that only contain the word.
const SEARCHED: &str = "100";
/// Pages of results read before settling for not knowing. Each is another
/// request MusicBrainz may refuse.
const MAX_PAGES: usize = 3;
const MAX_CANDIDATES: usize = 10;
const MAX_GENRES: usize = 12;
const MAX_LINKS: usize = 80;
/// Of one artist's records, how many are listed.
const MAX_RECORDS: usize = 50;

pub struct MusicBrainz;

#[derive(Deserialize)]
struct Entity {
    /// Not the one asked for, where that has been merged into another.
    id: Option<String>,
    #[serde(alias = "title")]
    name: String,
    disambiguation: Option<String>,
    #[serde(rename = "artist-credit", default)]
    credit: Vec<Credit>,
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

    fn revision(&self) -> i64 {
        3
    }

    fn host(&self) -> &'static str {
        HOST
    }

    fn fetch<'a>(&'a self, net: &'a Net, subjects: &'a [Subject]) -> BoxFuture<'a, Answers> {
        Box::pin(async move {
            let mut answers = Vec::with_capacity(subjects.len());
            for subject in subjects {
                let (entity, inc) = match subject.kind {
                    Kind::Artist => ("artist", "url-rels genres"),
                    Kind::Album => ("release-group", "url-rels genres artist-credits"),
                };
                let path = format!("/ws/2/{entity}/{}", subject.mbid);
                let query = [("inc", inc), ("fmt", "json")];
                let answer: Option<Entity> = net.get(HOST, &path, &query).await?;
                answers.push(answer.map(|entity| {
                    let id = entity.id.as_deref().and_then(mbid);
                    Found {
                        merged_into: id.filter(|id| *id != subject.mbid),
                        ..found(entity)
                    }
                }));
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
    let deezer = links
        .iter()
        .find_map(|link| number(link.url.split_once("deezer.com/artist/")?.1));
    let apple = links.iter().find_map(|link| apple(&link.url));
    let discogs = |page| links.iter().find_map(|link| discogs(&link.url, page));
    let (discogs_artist, discogs_master) = (discogs("artist/"), discogs("master/"));
    Found {
        name: Some(entity.name),
        disambiguation: filled(entity.disambiguation),
        ids: Ids {
            deezer,
            apple,
            discogs_artist,
            discogs_master,
            ..Ids::default()
        },
        artists: entity.credit.into_iter().map(credited_to).collect(),
        genres: genres
            .into_iter()
            .take(MAX_GENRES)
            .map(|g| g.name)
            .collect(),
        links,
        ..Found::default()
    }
}

fn credited_to(credit: Credit) -> Credited {
    Credited {
        mbid: credit.artist.and_then(|artist| mbid(&artist.id)),
        name: credit.name,
        // Not trimmed: its spaces are part of the credit.
        join_phrase: credit.joinphrase.filter(|phrase| !phrase.is_empty()),
    }
}

fn number(id: &str) -> Option<String> {
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then(|| id.to_string())
}

/// The number in the address of a page at Discogs, which may have a name after
/// it.
fn discogs(url: &str, page: &str) -> Option<String> {
    let path = url.strip_prefix("https://www.discogs.com/")?;
    number(path.strip_prefix(page)?.split('-').next()?)
}

/// The artist's id in an address at Apple: `/us/artist/657515`, with a name
/// before it, or `id` as iTunes wrote them.
fn apple(url: &str) -> Option<String> {
    let (host, path) = url.strip_prefix("https://")?.split_once('/')?;
    if !matches!(host, "music.apple.com" | "itunes.apple.com") || !path.contains("artist/") {
        return None;
    }
    let last = path.split(['?', '#']).next()?.rsplit('/').next()?;
    number(last.strip_prefix("id").unwrap_or(last))
}

/// What a caller's words turned out to mean.
#[derive(Debug, PartialEq, Eq)]
pub enum Resolution {
    Found { mbid: String, name: String },
    Ambiguous(Vec<Candidate>),
    Missing,
}

#[derive(Deserialize)]
struct Page<T> {
    /// Of every hit, on this page or not.
    count: usize,
    #[serde(alias = "artists", alias = "release-groups")]
    hits: Vec<T>,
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
    id: String,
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

#[derive(Deserialize)]
struct Records {
    #[serde(rename = "release-groups", default)]
    albums: Vec<AlbumHit>,
}

/// Official albums and EPs an artist is credited with.
pub async fn records(net: &Net, artist: &str) -> Result<Vec<Candidate>, FetchError> {
    let query = [
        ("artist", artist),
        ("type", "album|ep"),
        // Without bootlegs, which can be nine in ten.
        ("release-group-status", "website-default"),
        ("limit", SEARCHED),
        ("fmt", "json"),
    ];
    let listed: Option<Records> = net.get(HOST, "/ws/2/release-group", &query).await?;
    Ok(listed.map(studio).unwrap_or_default())
}

/// Leaves out live records and compilations, which can be most of a list and
/// have little written about them.
fn studio(listed: Records) -> Vec<Candidate> {
    let secondary = |hit: &AlbumHit, kind: &str| {
        let kinds = hit.secondary.iter().flatten();
        kinds.into_iter().any(|k| k == kind)
    };
    listed
        .albums
        .into_iter()
        .filter(|hit| !secondary(hit, "Live") && !secondary(hit, "Compilation"))
        .take(MAX_RECORDS)
        .map(|hit| Candidate {
            mbid: hit.id,
            name: hit.title,
            disambiguation: filled(hit.disambiguation),
        })
        .collect()
}

/// What has been answered about a query so far. A try that is refused leaves it
/// for the next, which goes on from there.
#[derive(Default)]
pub struct Told {
    /// Of an artist's titles, how many have been searched for and named nobody.
    titles: usize,
    albums: Pages<AlbumHit>,
    artists: Pages<ArtistHit>,
}

impl Told {
    /// Greater after every request that was answered.
    pub fn reached(&self) -> (usize, usize) {
        (self.titles, self.albums.read + self.artists.read)
    }
}

/// The results of one search, as far as they have been read.
struct Pages<T> {
    hits: Vec<T>,
    read: usize,
}

impl<T> Default for Pages<T> {
    fn default() -> Self {
        Self {
            hits: Vec::new(),
            read: 0,
        }
    }
}

/// Looks a caller's words up. Only an exact name (as [`fold`] sees it) counts:
/// text about another artist of a similar name is worse than none.
pub async fn resolve(net: &Net, query: &Query, told: &mut Told) -> Result<Resolution, FetchError> {
    match query {
        Query::Artist { name, albums } => {
            for title in albums.iter().skip(told.titles) {
                let chosen = search(
                    net,
                    "/ws/2/release-group",
                    &record(name, title),
                    &mut told.albums,
                    |hits, all| choose_by_album(name, title, hits, all),
                )
                .await?;
                if matches!(chosen, Resolution::Found { .. }) {
                    return Ok(chosen);
                }
                told.titles += 1;
                told.albums = Pages::default();
            }
            let phrase = phrase(name);
            let lucene = format!("artist:{phrase} OR alias:{phrase}");
            let read = &mut told.artists;
            search(net, "/ws/2/artist", &lucene, read, |hits, all| {
                choose_artist(name, hits, all)
            })
            .await
        }
        Query::Album { artist, title } => {
            search(
                net,
                "/ws/2/release-group",
                &record(artist, title),
                &mut told.albums,
                |hits, all| choose_album(artist, title, hits, all),
            )
            .await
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

/// Reads on from `pages` until `choose`, given the results and whether they are
/// all there are, can say who is meant or that there are several.
async fn search<T: DeserializeOwned>(
    net: &Net,
    path: &str,
    lucene: &str,
    pages: &mut Pages<T>,
    choose: impl Fn(&[T], bool) -> Resolution,
) -> Result<Resolution, FetchError> {
    loop {
        let offset = pages.hits.len().to_string();
        let query = [
            ("query", lucene),
            ("limit", SEARCHED),
            ("offset", &offset),
            ("fmt", "json"),
        ];
        let page: Option<Page<T>> = net.get(HOST, path, &query).await?;
        let Some(page) = page else {
            return Ok(Resolution::Missing);
        };
        pages.read += 1;
        let ended = page.hits.is_empty();
        pages.hits.extend(page.hits);
        let all = ended || page.count <= pages.hits.len();
        let chosen = choose(&pages.hits, all);
        let several = matches!(&chosen, Resolution::Ambiguous(found) if found.len() > 1);
        if all || several || pages.read == MAX_PAGES {
            return Ok(chosen);
        }
    }
}

/// A phrase in MusicBrainz's search syntax, where nothing a caller sends can
/// end the quotation.
fn phrase(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The search for a record. `artist` is the credit as printed on it, which can
/// be spelt unlike the name of the artist it credits.
fn record(artist: &str, title: &str) -> String {
    let (title, by) = (phrase(title), phrase(artist));
    format!("releasegroup:{title} AND (artist:{by} OR artistname:{by})")
}

/// The artist called `name` with a record called `title`.
fn choose_by_album(name: &str, title: &str, hits: &[AlbumHit], all: bool) -> Resolution {
    let (name, title) = (fold(name), fold(title));
    let mut matches: Vec<Candidate> = Vec::new();
    for hit in hits.iter().filter(|hit| fold(&hit.title) == title) {
        for credit in &hit.credit {
            let Some(artist) = &credit.artist else {
                continue;
            };
            let named = fold(&credit.name) == name || fold(&artist.name) == name;
            if named && matches.iter().all(|m| m.mbid != artist.id) {
                matches.push(Candidate {
                    mbid: artist.id.clone(),
                    name: artist.name.clone(),
                    disambiguation: None,
                });
            }
        }
    }
    one(matches, all)
}

/// `all` says whether `hits` is everything the search found.
fn choose_artist(name: &str, hits: &[ArtistHit], all: bool) -> Resolution {
    let asked = fold(name);
    let (named, others): (Vec<_>, Vec<_>) = hits.iter().partition(|hit| fold(&hit.name) == asked);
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
            mbid: hit.id.clone(),
            name: hit.name.clone(),
            disambiguation: filled(hit.disambiguation.clone()),
        })
        .collect();
    one(matches, all)
}

fn choose_album(artist: &str, title: &str, hits: &[AlbumHit], all: bool) -> Resolution {
    let (artist, title) = (fold(artist), fold(title));
    let matches: Vec<&AlbumHit> = hits
        .iter()
        .filter(|hit| fold(&hit.title) == title && credited(&hit.credit, &artist))
        .collect();
    // A record often shares its title with its own single, or with a live or
    // remixed version of itself. The plain album is what the title means.
    let plain = |kind: &str| -> Vec<&AlbumHit> {
        matches
            .iter()
            .copied()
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
        .unwrap_or_else(|| matches.clone());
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

/// The only match, if it is known to be the only one. Among hits that were cut
/// short, `all` being false, another of the same name may be missing, or the
/// only one.
fn one(mut matches: Vec<Candidate>, all: bool) -> Resolution {
    match matches.len() {
        0 if all => Resolution::Missing,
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

    #[test]
    fn an_artists_records_are_those_made_as_such() {
        let listed = r#"{"release-group-count": 4, "release-groups": [
            {"id": "1", "title": "OK Computer", "primary-type": "Album", "secondary-types": []},
            {"id": "2", "title": "I Might Be Wrong", "secondary-types": ["Live"]},
            {"id": "3", "title": "The Best Of", "secondary-types": ["Compilation"]},
            {"id": "4", "title": "Airbag / How Am I Driving?", "primary-type": "EP"}
        ]}"#;
        let titles: Vec<String> = studio(serde_json::from_str(listed).unwrap())
            .into_iter()
            .map(|record| record.name)
            .collect();
        assert_eq!(titles, ["OK Computer", "Airbag / How Am I Driving?"]);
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
            id(choose_artist("radiohead", &hits, true)).as_deref(),
            Some("1")
        );
        let hits = vec![artist("2", "Radiohead Tribute", "")];
        assert_eq!(choose_artist("Radiohead", &hits, true), Resolution::Missing);
    }

    #[test]
    fn two_artists_of_one_name_are_ambiguous() {
        let hits = vec![artist("1", "Low", ""), artist("2", "LOW", "")];
        let Resolution::Ambiguous(candidates) = choose_artist("Low", &hits, true) else {
            panic!("a guess was made between two artists");
        };
        assert_eq!(candidates.len(), 2);
    }

    #[test]
    fn one_match_among_hits_cut_short_is_not_taken_for_the_only_one() {
        let hits = vec![artist("1", "Low", ""), artist("2", "Low Roar", "")];
        let Resolution::Ambiguous(candidates) = choose_artist("Low", &hits, false) else {
            panic!("other artists called Low were never seen");
        };
        assert_eq!(candidates.len(), 1);
    }

    #[test]
    fn no_match_among_hits_cut_short_is_not_an_absence() {
        let hits = [artist("2", "Low Roar", "")];
        let chosen = choose_artist("Low", &hits, false);
        assert_eq!(chosen, Resolution::Ambiguous(Vec::new()));
    }

    #[test]
    fn an_alias_decides_only_where_no_name_matches() {
        let hits = vec![artist("1", "Prince", ""), artist("2", "Somebody", "Prince")];
        assert_eq!(
            id(choose_artist("Prince", &hits, true)).as_deref(),
            Some("1")
        );
        let hits = vec![artist("2", "Sigur Rós", "Victory Rose")];
        assert_eq!(
            id(choose_artist("Victory Rose", &hits, true)).as_deref(),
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
        let chosen = choose_album("Joni Mitchell", "Blue", &hits, true);
        assert_eq!(id(chosen).as_deref(), Some("2"));
    }

    #[test]
    fn a_record_tells_apart_artists_of_one_name() {
        let by = |id: &str, title: &str| {
            let mut hit = album("", title, "Low", "Album", &[]);
            let (id, name) = (id.into(), "Low".into());
            hit.credit[0].artist = Some(CreditedArtist { id, name });
            hit
        };
        let hits = [
            by("1", "Trust"),
            by("1", "Trust"),
            by("2", "Trust Me"),
            by("1", "Live"),
            by("2", "Live"),
        ];
        let chosen = |title| choose_by_album("Low", title, &hits, true);
        assert_eq!(id(chosen("Trust")).as_deref(), Some("1"));
        assert!(matches!(chosen("Live"), Resolution::Ambiguous(_)));
        assert_eq!(chosen("Blue"), Resolution::Missing);
        let elsewhere = choose_by_album("Lower", "Trust", &hits, true);
        assert_eq!(elsewhere, Resolution::Missing);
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
    fn an_album_says_who_it_is_by_as_printed() {
        let entity = serde_json::json!({
            "title": "Everything That Happens Will Happen Today",
            "artist-credit": [
                {"name": "David Byrne", "joinphrase": " & ",
                 "artist": {"id": "D4659EFB-B8EB-4F03-95E9-F69CE35967A9", "name": "David Byrne"}},
                {"name": "Eno", "joinphrase": "",
                 "artist": {"id": "ff95eb47-41c4-4f7f-a104-cdc30f02e872", "name": "Brian Eno"}}
            ]
        });
        let artists = found(serde_json::from_value(entity).unwrap()).artists;
        let credit: String = artists
            .iter()
            .flat_map(|a| [a.name.as_str(), a.join_phrase.as_deref().unwrap_or("")])
            .collect();
        assert_eq!(credit, "David Byrne & Eno");
        let ids: Vec<Option<&str>> = artists.iter().map(|a| a.mbid.as_deref()).collect();
        assert_eq!(
            ids,
            [
                Some("d4659efb-b8eb-4f03-95e9-f69ce35967a9"),
                Some("ff95eb47-41c4-4f7f-a104-cdc30f02e872")
            ]
        );
    }

    #[test]
    fn an_artists_id_is_read_from_either_of_apples_addresses() {
        let id = |url| apple(url);
        for url in [
            "https://music.apple.com/us/artist/657515",
            "https://music.apple.com/gb/artist/radiohead/657515?uo=4",
            "https://itunes.apple.com/us/artist/id657515",
        ] {
            assert_eq!(id(url).as_deref(), Some("657515"), "{url}");
        }
        assert_eq!(id("https://music.apple.com/us/album/657515"), None);
        assert_eq!(id("https://apple.example/us/artist/657515"), None);
    }

    #[test]
    fn a_name_cannot_leave_its_quotation() {
        assert_eq!(phrase(r#"a" OR b\"#), r#""a\" OR b\\""#);
    }

    #[test]
    fn a_discogs_number_is_of_the_page_asked_for() {
        let artist = |path: &str| discogs(&format!("https://www.discogs.com/{path}"), "artist/");
        assert_eq!(artist("artist/3840-Radiohead").as_deref(), Some("3840"));
        assert_eq!(artist("master/29748"), None);
        assert_eq!(artist("artist/../1"), None);
        assert_eq!(
            discogs("https://evil.com/www.discogs.com/artist/1", "artist/"),
            None
        );
    }
}
