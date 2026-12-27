# metamuse

Music metadata from many sources, answered from one shared cache: biographies, pictures, video clips, genres, review scores, similar artists, controversies and links, for artists and albums.

A music player that wants this for a whole library would otherwise have to know a dozen APIs and the rate limit of each. metamuse asks them once, at the pace each allows, and answers from its cache, so a client can ask about ten thousand albums without counting requests.

It is for personal, non-commercial use.

## Running it

```sh
mise run dev                      # http://localhost:8080, database in ./metamuse.db
cargo run --release -- serve      # the same, optimised
cargo run --release -- stdio      # MCP over stdin and stdout
cargo run --release -- schema     # print the GraphQL schema
```

| Variable | Default | Meaning |
|---|---|---|
| `BIND_ADDR` | `127.0.0.1:8080` | Address `serve` listens on |
| `BEHIND_PROXY` | `false` | Take each caller's address from the last `X-Forwarded-For`. Set it only behind a proxy that writes one |
| `PUBLIC_BIND_ADDR` | | A second address, for a proxy to publish. Every request to it needs the key and is logged, and the last `X-Forwarded-For` is believed |
| `PUBLIC_KEY` | | What those requests carry as `Authorization: Bearer`. At least 16 characters |
| `PUBLIC_OPEN` | `false` | Answer requests without the key there too, for [anything but `changes`](#security) |
| `DATABASE_PATH` | `metamuse.db` | SQLite file holding the cache and the queue. One process at a time |
| `MAX_ENTITIES` | `100000` | Artists and albums kept before those longest unasked for make way |
| `IDLE_PERCENT` | `25` | Percent of each source's pace that `serve` spends on [improving what it holds while nobody asks](#while-nobody-asks). At most 50, and 0 switches it off |
| `RUST_LOG` | `metamuse=info,warn` | Log filter |

`serve` answers GraphQL at `/graphql`, MCP at `/mcp`, and `ok` at `/healthz`.

### Deploying it

Each release has a container image, `ghcr.io/radiosilence/metamuse`, and static Linux binaries for amd64 and arm64. The image keeps its database in `/data`.

`@radiosilence/metamuse-pulumi` deploys that image to Kubernetes, as one replica with its database on a node's disk:

```ts
const metamuse = createMetamuse(provider, namespace, {
  node: "my-node",
  callers: [{ "app.kubernetes.io/name": "koan" }],
});
// metamuse.url is where those callers reach it.
```

Only the pods named in `callers` can connect. `published: { hostname, key }` publishes it through Traefik as well, to whoever has the key, and with `open: true` to [strangers](#security) too. `discogsToken` adds Discogs to the sources.

## Asking

```graphql
{
  albums(refs: [{ artist: "Radiohead", title: "OK Computer" }], waitMs: 8000) {
    status
    retryAfterMs
    album {
      title
      artists { mbid name joinPhrase }
      descriptions { text source url licence }
      images { url thumbnailUrl kind source }
      reviews { publication rating score best excerpt author url }
    }
  }
}
```

A lookup returns what is known at once. `status` says how complete that is:

| Status | Meaning |
|---|---|
| `READY` | Every source has answered, or could not be reached and is not to be tried again yet |
| `PARTIAL` | Some have. Ask again after `retryAfterMs` for the rest |
| `PENDING` | Nothing yet. Ask again after `retryAfterMs` |
| `AMBIGUOUS` | The name belongs, or may belong, to more than one; `candidates` lists up to ten, to be asked for by id, or none where there were too many to look through |
| `NOT_FOUND` | No source knows it |

An artist or album that is `READY` may still lack something because a source was down. `unavailable` names those sources, and only those that have never answered about it, since an earlier answer goes on being served. While it is empty, whatever a `READY` answer lacks is known by none of the sources. Otherwise ask again after six hours.

`waitMs`, up to 10,000, holds the answer until it is complete or the time is up. Old data is served while its replacement is fetched. A request for up to 8 things goes ahead of larger ones, which are taken for a library being synced.

`refresh: true` asks the sources again for anything they were not asked for in the last ten minutes. What is known is served as `PARTIAL` until they answer. An upgrade does the same for the sources it improves, so it needs no cache to be cleared.

A MusicBrainz id is the surest way to ask. A name must match exactly, apart from case, accents and punctuation, because text about the wrong artist is worse than none. Sixteen artists are called Low, so with an artist's name give the titles of up to three of their records, which decide between them:

```graphql
{ artists(refs: [{ name: "Low", albums: ["Things We Lost in the Fire"] }]) { status artist { mbid name } } }
```

Over GET, a complete answer carries an `ETag` and a `Cache-Control` that runs until the data in it expires, for a day at most. An incomplete one is `no-store`.

## Keeping a copy

A program that keeps its own copy of answers can ask which have changed, in place of asking about everything each time:

```graphql
{
  changes(after: "9c1f0a7be2d54e66-5120-5120", first: 500) {
    changed { kind mbid asked { name artist title releaseMbid } finished }
    position
    more
  }
}
```

1. Ask for `changes { position }`, without `after`. That lists nothing and gives the position to begin from.
2. Ask about everything held, as [above](#asking).
3. From then on, ask for the changes after the last position, until `more` is false, and ask again about those that are held.
4. Ask again about these as well, which the list may never mention:

| What | When | Why |
|---|---|---|
| Whatever is `PENDING` | After `retryAfterMs` | Past 5,000 new lookups in an hour, nothing is stored of what a caller asks |
| Whatever is `PARTIAL` | Every day | A source that could not be reached may not be tried again until somebody asks |
| Whatever is `READY` with something in `unavailable` | After six hours | The same, and a source that turns out to have nothing changes no answer |
| A name or `releaseMbid` that is `NOT_FOUND` or `AMBIGUOUS` | Every two weeks | It is looked up again only when somebody asks, once that answer has expired |
| Everything, in the way it was first asked about | Every month | What nobody has asked about for 90 days is no longer renewed, and is the first to make way |

Ask with POST, or with `Cache-Control: no-cache`. Over GET a program's own HTTP cache may otherwise hand it the answer from before the change.

What changes several times is listed once, at its latest. Two things are listed: an answer that now says something else, and one that is now finished where the list or a lookup last said that it was not. `finished: false` means that some source has yet to answer, so that the answer is still `PARTIAL` or `PENDING`. An answer that is renewed and says the same is not listed.

- **A name** is listed by the words it was asked with, once it has been looked up, or when it is looked up again and means somebody else. Ask with it again even where it is unfinished, since the answer gives the id that later changes are listed under. Compare the words without regard to case or spacing. The album titles sent with an artist's name are not given, so ask again about each artist held under that name.
- **An album sent with several identifiers** is asked about by the first of a well-formed `releaseGroupMbid`, a well-formed `releaseMbid`, and `artist` with `title`. The others are not looked at, and are not listed. An album asked for by its `releaseGroupMbid` is listed by that. One asked for by a `releaseMbid` or by words is listed by those once they have been looked up, and its later changes are listed under the `releaseGroupMbid` that the answer gave, so match both. An artist's `mbid` likewise goes before its `name`.
- **An id that MusicBrainz merged into another** is listed whenever the other changes, as is the other.
- **After an upgrade** nothing is listed at once. An improved source is asked again as things are looked up and while nobody asks, and only what it answers differently is listed. A lookup in the meantime is `PARTIAL`, and is listed when it is finished.
- **Whatever was dropped** to make room is not listed.
- **A position** stays good across restarts and upgrades. One that the database does not know, as after it was restored from a backup, is refused with the error code `POSITION_UNKNOWN`: begin again from step 1.
- **Every caller sees what the others asked about,** the names and titles they sent included. Where metamuse is [open to strangers](#security), the list is therefore only for callers with the key. Anybody else is told `Unknown field "changes"`, as by a version without it.

The comparison is of what each source says, so an answer is now and then listed that reads the same: where the text that changed is one that a Wikipedia article stands in front of, or where two sources give the same thing. The reverse happens only with a release that puts answers together differently, or a source that is no longer asked, as when `DISCOGS_TOKEN` is taken away. Neither lists anything.

## Sources

| Source | Gives |
|---|---|
| MusicBrainz | Names, the artists an album is credited to, genres, links, and the search that turns a name into an id |
| Wikidata | Which article, pictures, Deezer page, Apple artist and Discogs page belong to an id |
| Wikipedia | Biographies and descriptions, controversies, and the scores in an album's table of reviews, with what critics are quoted as saying |
| Wikimedia Commons | Photographs said to depict the artist, with author and licence |
| Cover Art Archive | Front covers |
| Bandcamp | The start of the notes on an album's page, where it has no Wikipedia article |
| Discogs | Styles of an album, and the profile or notes where there is no Wikipedia article. Asked only with a token in `DISCOGS_TOKEN` |
| TheAudioDB | Pictures, logos, banners and backgrounds, and the start of its text where there is no Wikipedia article |
| ListenBrainz | Similar artists, with their ids |
| Deezer | An artist's picture and related artists |
| iTunes | Previews of an artist's music videos, as MP4 |
| CritiqueBrainz | Reviews under Creative Commons licences, in full |
| Pitchfork, The Guardian, NME, Slant, Drowned in Sound | The line that the page of one of their reviews gives for link previews, for reviews that Wikipedia lists and nobody quotes |

A biography from Wikipedia is the opening of the artist's article. Where that is under 300 characters, as it often is for little-known bands, the prose of the sections after it is added until it no longer is, to the end of a section or about 1,500 characters.

A controversy is a section of the artist's Wikipedia article, or the opening of an article of its own, under Wikipedia's heading. It is included only where that heading says what it is: a chapter of a career that mentions one among other things is left out, so an artist without any here may still have had some. Where nothing else is found and a chapter's heading names a charge, as in "2017: Fifth album, allegations and cancelled dates", its paragraphs on the charge and on what was answered are given alone.

A review's `excerpt` is a few of its own words, for or against. Those of the reviews that Wikipedia lists are quotations from its account of a record's reception. One is included only where its sentence names no other critic or publication and cites the same review as the score, so most reviews have none. For five publications the review's own page is read instead: `excerpt` is then how the page describes the review, or how the review begins, a sentence or two at most. The page is read for metamuse's owner, as their browser would read it, a few seconds apart for each site; nothing is indexed or republished, so `robots.txt` is not consulted. AllMusic, PopMatters and Uncut refuse it even so, and are only linked to.

Every text and picture names its source, and its licence where it has one. Pictures and video are linked to where they are kept. Apple offers its previews for streaming beside a link to the video, so show each `motion` item with its `link`.

## While nobody asks

**`serve` sends requests of its own accord.** Once nobody has asked a source for anything for 30 seconds, metamuse asks it about what is held, in this order:

1. Artists and albums that somebody asked for in the last 90 days and whose answer has expired, was never given, or is from before an upgrade that improved the source. Those asked for latest come first.
2. The other albums and EPs of the artists among them, without bootlegs, live records and compilations, and up to 50 for each artist. They lead to nothing further.

None of this delays a lookup or counts towards `retryAfterMs`. An idle request is dropped as soon as somebody asks the same source for something. Idle work keeps to a quarter of each source's pace, and leaves a source alone for a minute after it refuses a request, then for twice as long each time, up to an hour, or for as long as the source says. A source that turns down two requests in a row for another reason, or answers them with something unreadable, is left alone in the same way.

Records found this way are added only while the table is under nine tenths of `MAX_ENTITIES`, and are the first to make way. Being improved does not count as being asked for, so what people use is kept as before.

The log says when a source begins this after being busy, and once an hour how many answers it stored. `IDLE_PERCENT=0` switches it off, as does `idlePercent: 0` in the Pulumi package. `stdio` never does it.

## How it is put together

```
migrations/      the database schema
src/model.rs     what a source can say, in one shape for all of them
src/sources/     one file for each source
src/net.rs       the HTTP client, which paces each host
src/store.rs     SQLite: entities, facts, and the queue
src/store/       what has changed since a position
src/worker.rs    one task for each source, working through its queue
src/idle.rs      what those tasks do when their queue is empty
src/lookup.rs    answers from the store and queues what is missing
src/api.rs       the GraphQL schema
src/mcp.rs       the same schema as two MCP tools
src/server.rs    HTTP
deploy/pulumi/   the Pulumi package
```

Adding a source is a file implementing `Source`, a line in `registry()` in `src/sources/mod.rs`, and its host's pace in `src/net.rs`. Entities already held are asked about while nobody asks, or the next time somebody looks them up.

## Security

Anybody who can reach `BIND_ADDR` can use it, and `PUBLIC_BIND_ADDR` needs the key. Those who can are taken to trust each other: `changes` lists to every one of them what the others asked about, in their words.

`PUBLIC_OPEN` lets strangers use `PUBLIC_BIND_ADDR` without the key, for artists and albums but not for `changes`. A wrong key is still refused. Strangers get what every source gave, Deezer's pictures and the lines from publications' pages included, though those are gathered on the footing that one person reads them.

Each request to `PUBLIC_BIND_ADDR` is logged with the caller's address, whether it had the key, its method, path and `User-Agent`, and the status and time of the answer. What was asked for is not. A second line says how many new things a stranger had looked up, and how many are left of their hour's allowance. An IPv6 address is cut to its /56, as it is for that allowance.

Either way everything a caller drives is bounded: 100 refs, depth and complexity for each query, 5,000 new or refreshed lookups an hour for each caller, 128 requests in flight, and the number of artists and albums kept. The hosts it asks are those listed in `src/net.rs`, archive.org where the Cover Art Archive redirects to it, and artists' own names under bandcamp.com, which come from MusicBrainz's links; nothing a caller sends chooses one.

## Licence

MIT, for the code. What it returns belongs to its sources, under the licences given with each item.
