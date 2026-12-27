//! The GraphQL schema: many artists or many albums at once, and what has changed.

use std::sync::Arc;
use std::time::Duration;

use async_graphql::{
    Context, EmptyMutation, EmptySubscription, Error, ErrorExtensions, ID, InputObject, Object,
    Request, Result, Schema, SimpleObject,
};
use parking_lot::Mutex;

use crate::lookup::{Answer, Ask, Caller, Known, LookupStatus, Service};
use crate::model::{
    Candidate, Controversy, Credited, Image, Kind, Link, Motion, Query as Words, Review, Similar,
    Text, mbid,
};
use crate::store::changes::{Change, Changed};

pub type MusicSchema = Schema<Query, EmptyMutation, EmptySubscription>;

/// The most one query may look up.
const MAX_REFS: usize = 100;
/// The longest a query may wait for the sources, well inside the server's own
/// request timeout.
const MAX_WAIT: Duration = Duration::from_secs(10);
/// In characters. The longest album titles come to about 450, and a longer
/// search would not fit in an address.
const MAX_NAME: usize = 500;
/// Albums used to tell who an artist's name means. Each may be another search,
/// at a source that allows one a second.
const MAX_ALBUMS: usize = 3;
/// The most changes in one answer.
const MAX_CHANGES: i32 = 1000;
/// Introspection by the usual tools nests 13 deep; a lookup nests 5.
const MAX_DEPTH: usize = 15;
/// Each ref costs one, and each field one, so this is several full queries.
const MAX_COMPLEXITY: usize = 1000;

pub fn schema(service: Arc<Service>) -> MusicSchema {
    Schema::build(Query, EmptyMutation, EmptySubscription)
        .data(service)
        .limit_depth(MAX_DEPTH)
        .limit_complexity(MAX_COMPLEXITY)
        .finish()
}

/// How long a whole response stays true: until the first part of it expires,
/// or not at all if anything in it was unfinished.
#[derive(Clone, Default)]
pub struct Freshness(Arc<Mutex<Option<Expiry>>>);

#[derive(Clone, Copy)]
enum Expiry {
    At(i64),
    Unfinished,
}

impl Freshness {
    fn note(&self, expires_at: Option<i64>) {
        let mut held = self.0.lock();
        *held = Some(match (*held, expires_at) {
            (Some(Expiry::Unfinished), _) | (_, None) => Expiry::Unfinished,
            (Some(Expiry::At(held)), Some(at)) => Expiry::At(held.min(at)),
            (None, Some(at)) => Expiry::At(at),
        });
    }

    /// `None` when the response must not be reused.
    pub fn expires_at(&self) -> Option<i64> {
        match *self.0.lock() {
            Some(Expiry::At(at)) => Some(at),
            _ => None,
        }
    }
}

/// Every request carries these, whichever way it came in.
pub fn prepare(request: Request, caller: Caller) -> (Request, Freshness) {
    let freshness = Freshness::default();
    (request.data(caller).data(freshness.clone()), freshness)
}

/// An artist, by MusicBrainz id or by name. The id wins where both are given.
#[derive(InputObject)]
struct ArtistRef {
    mbid: Option<ID>,
    name: Option<String>,
    /// Titles of records by them, which tell apart artists of one name. The
    /// first three are used, so put the most distinctive first.
    #[graphql(default)]
    albums: Vec<String>,
}

/// An album, by the most exact thing known: its release group's id, a
/// release's, or its artist and title.
#[derive(InputObject)]
struct AlbumRef {
    release_group_mbid: Option<ID>,
    release_mbid: Option<ID>,
    artist: Option<String>,
    title: Option<String>,
}

#[derive(SimpleObject)]
struct ArtistLookup {
    status: LookupStatus,
    /// When to ask again, while anything is still being fetched.
    retry_after_ms: Option<i32>,
    artist: Option<Artist>,
    /// Who the name might mean, when it is ambiguous. Ask again by `mbid`.
    candidates: Vec<Candidate>,
}

#[derive(SimpleObject)]
struct AlbumLookup {
    status: LookupStatus,
    /// When to ask again, while anything is still being fetched.
    retry_after_ms: Option<i32>,
    album: Option<Album>,
    /// What the title might mean, when it is ambiguous. Ask again by `releaseGroupMbid`.
    candidates: Vec<Candidate>,
}

#[derive(SimpleObject)]
struct Artist {
    mbid: ID,
    name: String,
    /// MusicBrainz's note telling apart artists of one name.
    disambiguation: Option<String>,
    /// Most agreed on first.
    genres: Vec<String>,
    biographies: Vec<Text>,
    images: Vec<Image>,
    /// Moving pictures, each to be shown with its `link`.
    motion: Vec<Motion>,
    similar: Vec<Similar>,
    /// As others have reported them, each with its source.
    controversies: Vec<Controversy>,
    /// The artist elsewhere, as MusicBrainz lists it.
    links: Vec<Link>,
    /// Sources that could not be asked and have never answered, so what is missing
    /// here may exist. They are tried again when this is next asked for after some
    /// hours, `READY` or not.
    unavailable: Vec<&'static str>,
}

#[derive(SimpleObject)]
struct Album {
    release_group_mbid: ID,
    title: String,
    /// Who it is by. Each `name` followed by its `joinPhrase` makes the credit
    /// as printed.
    artists: Vec<Credited>,
    /// Most agreed on first.
    genres: Vec<String>,
    descriptions: Vec<Text>,
    images: Vec<Image>,
    reviews: Vec<Review>,
    /// As others have reported them, each with its source.
    controversies: Vec<Controversy>,
    /// The album elsewhere, as MusicBrainz lists it.
    links: Vec<Link>,
    /// Sources that could not be asked and have never answered, so what is missing
    /// here may exist. They are tried again when this is next asked for after some
    /// hours, `READY` or not.
    unavailable: Vec<&'static str>,
}

impl From<Known> for Artist {
    fn from(known: Known) -> Self {
        let all = known.all;
        Self {
            mbid: known.mbid.into(),
            name: known.name,
            disambiguation: all.disambiguation,
            genres: all.genres,
            biographies: all.texts,
            images: all.images,
            motion: all.motion,
            similar: all.similar,
            controversies: all.controversies,
            links: all.links,
            unavailable: known.unavailable,
        }
    }
}

impl From<Known> for Album {
    fn from(known: Known) -> Self {
        let all = known.all;
        Self {
            release_group_mbid: known.mbid.into(),
            title: known.name,
            artists: all.artists,
            genres: all.genres,
            descriptions: all.texts,
            images: all.images,
            reviews: all.reviews,
            controversies: all.controversies,
            links: all.links,
            unavailable: known.unavailable,
        }
    }
}

#[derive(SimpleObject)]
struct Changes {
    /// Oldest first. Something that changed several times is here once, at its
    /// latest.
    changed: Vec<ChangedAnswer>,
    /// What to pass as `after` next time. Its form means nothing.
    position: String,
    /// Whether there are more already.
    more: bool,
}

/// An artist or album that is now answered differently, by the id or by the
/// words it is asked for with.
#[derive(SimpleObject)]
struct ChangedAnswer {
    kind: Kind,
    /// The id it was asked for by. `null` where `asked` is given.
    mbid: Option<ID>,
    /// Words that have now been looked up, or that turned out to mean something
    /// else. Ask with them again whatever `finished` says: that gives the id
    /// under which later changes are listed.
    asked: Option<Asked>,
    /// Whether every source has answered. If not, it is mostly listed again once
    /// they have, but ask about it every day until then.
    finished: bool,
}

/// The words of a ref, as somebody first wrote them: compare them without regard
/// to case or spacing.
#[derive(SimpleObject, Default)]
struct Asked {
    /// Of an artist. The albums sent with it are not given, so ask again about
    /// every artist of that name.
    name: Option<String>,
    /// Of an album, with its `title`.
    artist: Option<String>,
    title: Option<String>,
    release_mbid: Option<ID>,
}

impl From<Change> for ChangedAnswer {
    fn from(change: Change) -> Self {
        let (kind, mbid, asked) = match change.of {
            Changed::Entity { kind, mbid } => (kind, Some(mbid.into()), None),
            Changed::Words(words) => (words.kind(), None, Some(words.into())),
        };
        Self {
            kind,
            mbid,
            asked,
            finished: change.finished,
        }
    }
}

impl From<Words> for Asked {
    fn from(words: Words) -> Self {
        match words {
            Words::Artist { name, .. } => Self {
                name: Some(name),
                ..Self::default()
            },
            Words::Album { artist, title } => Self {
                artist: Some(artist),
                title: Some(title),
                ..Self::default()
            },
            Words::Release { mbid } => Self {
                release_mbid: Some(mbid.into()),
                ..Self::default()
            },
        }
    }
}

pub struct Query;

/// Music metadata from many sources, answered from one cache.
#[Object]
impl Query {
    /// Artists, in the order of `refs` (at most 100). Returns what is known at
    /// once; `waitMs`, up to 10000, waits that long for whatever is missing.
    /// `refresh` asks the sources again for anything they were not asked for in
    /// the last ten minutes; what is known is `PARTIAL` until they answer.
    #[graphql(complexity = "refs.len() + child_complexity")]
    async fn artists(
        &self,
        ctx: &Context<'_>,
        refs: Vec<ArtistRef>,
        #[graphql(default)] wait_ms: i32,
        #[graphql(default)] refresh: bool,
    ) -> Result<Vec<ArtistLookup>> {
        let asks = refs.into_iter().map(|r| {
            if let Some(mbid) = valid(r.mbid) {
                return Ok(Ask::Entity {
                    kind: Kind::Artist,
                    mbid,
                });
            }
            let Some(artist) = name(r.name)? else {
                return Ok(Ask::Nothing);
            };
            let albums = r.albums.into_iter().map(|title| name(Some(title)));
            let albums = albums
                .filter_map(Result::transpose)
                .take(MAX_ALBUMS)
                .collect::<Result<_>>()?;
            let name = artist;
            Ok(Ask::Words(Words::Artist { name, albums }))
        });
        let answers = lookup(ctx, asks.collect::<Result<_>>()?, wait_ms, refresh).await?;
        Ok(answers
            .into_iter()
            .map(|a| ArtistLookup {
                status: a.status,
                retry_after_ms: a.retry_after.map(millis),
                artist: a.found.map(Artist::from),
                candidates: a.candidates,
            })
            .collect())
    }

    /// Albums, in the order of `refs` (at most 100). Returns what is known at
    /// once; `waitMs`, up to 10000, waits that long for whatever is missing.
    /// `refresh` asks the sources again for anything they were not asked for in
    /// the last ten minutes; what is known is `PARTIAL` until they answer.
    #[graphql(complexity = "refs.len() + child_complexity")]
    async fn albums(
        &self,
        ctx: &Context<'_>,
        refs: Vec<AlbumRef>,
        #[graphql(default)] wait_ms: i32,
        #[graphql(default)] refresh: bool,
    ) -> Result<Vec<AlbumLookup>> {
        let asks = refs.into_iter().map(|r| {
            if let Some(mbid) = valid(r.release_group_mbid) {
                return Ok(Ask::Entity {
                    kind: Kind::Album,
                    mbid,
                });
            }
            if let Some(mbid) = valid(r.release_mbid) {
                return Ok(Ask::Words(Words::Release { mbid }));
            }
            Ok(match (name(r.artist)?, name(r.title)?) {
                (Some(artist), Some(title)) => Ask::Words(Words::Album { artist, title }),
                _ => Ask::Nothing,
            })
        });
        let answers = lookup(ctx, asks.collect::<Result<_>>()?, wait_ms, refresh).await?;
        Ok(answers
            .into_iter()
            .map(|a| AlbumLookup {
                status: a.status,
                retry_after_ms: a.retry_after.map(millis),
                album: a.found.map(Album::from),
                candidates: a.candidates,
            })
            .collect())
    }

    /// What has changed since `after`, for a program that keeps its own copy of
    /// answers and wants to know what to ask about again. Without `after` it
    /// gives only the position to begin from: take that, ask about everything
    /// you hold, then come back with it. A position is good for as long as the
    /// database. One it does not know, as after it was restored from a backup, is
    /// refused with the code `POSITION_UNKNOWN`: begin again. `first` is at most
    /// 1000. Some things it may never mention: the README says under Keeping a
    /// copy what else to ask about, and how often. Only for callers with the key,
    /// where strangers are answered too.
    #[graphql(
        complexity = "usize::try_from(first).unwrap_or(0) / 10 + child_complexity",
        visible = "trusted"
    )]
    async fn changes(
        &self,
        ctx: &Context<'_>,
        after: Option<String>,
        #[graphql(default = 100)] first: i32,
    ) -> Result<Changes> {
        // `visible` only keeps it out of introspection. This is how a server
        // without it words it, which clients that can do without look for.
        if !trusted(ctx) {
            return Err(r#"Unknown field "changes" on type "Query" without the key"#.into());
        }
        // Asked for again, it has to reach us.
        ctx.data::<Freshness>()?.note(None);
        let unknown = || {
            Error::new("this position is not one of this database's; begin again without one")
                .extend_with(|_, e| e.set("code", "POSITION_UNKNOWN"))
        };
        let after = after.map(|after| after.parse().map_err(|()| unknown()));
        let limit = usize::try_from(first.clamp(1, MAX_CHANGES))?;
        let service = ctx.data::<Arc<Service>>()?;
        let page = service.changes(after.transpose()?, limit).await;
        let page = page
            .map_err(|e| failed("listing changes", &e))?
            .ok_or_else(unknown)?;
        Ok(Changes {
            changed: page.changes.into_iter().map(Into::into).collect(),
            position: page.position.to_string(),
            more: page.more,
        })
    }
}

/// Whether the caller may be told what others asked about.
fn trusted(ctx: &Context<'_>) -> bool {
    ctx.data::<Caller>().is_ok_and(|caller| caller.trusted)
}

fn failed(what: &'static str, e: &anyhow::Error) -> Error {
    tracing::error!(error = format!("{e:#}"), "{what} failed");
    Error::new(format!("{what} failed; try again"))
}

fn valid(id: Option<ID>) -> Option<String> {
    mbid(&id?)
}

fn name(name: Option<String>) -> Result<Option<String>> {
    let name = name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
    if name.as_ref().is_some_and(|n| n.chars().count() > MAX_NAME) {
        return Err(format!("a name may have at most {MAX_NAME} characters").into());
    }
    Ok(name)
}

fn millis(duration: Duration) -> i32 {
    i32::try_from(duration.as_millis()).unwrap_or(i32::MAX)
}

async fn lookup(
    ctx: &Context<'_>,
    asks: Vec<Ask>,
    wait_ms: i32,
    refresh: bool,
) -> Result<Vec<Answer>> {
    if asks.len() > MAX_REFS {
        return Err(format!("at most {MAX_REFS} refs in one query, not {}", asks.len()).into());
    }
    let wait = Duration::from_millis(u64::try_from(wait_ms).unwrap_or(0)).min(MAX_WAIT);
    let service = ctx.data::<Arc<Service>>()?;
    let caller = *ctx.data::<Caller>()?;
    let answers = async {
        if refresh {
            service.refresh(&asks, caller).await?;
        }
        service.lookup(asks, caller, wait).await
    };
    let answers = answers.await.map_err(|e| failed("the lookup", &e))?;
    let freshness = ctx.data::<Freshness>()?;
    if refresh {
        // Asked for again, it has to reach us.
        freshness.note(None);
    }
    for answer in &answers {
        freshness.note(answer.expires_at);
    }
    Ok(answers)
}
