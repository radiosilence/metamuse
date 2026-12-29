# Changelog

## 0.12.1

### Internal

- **One formatting check before a push.** The Claude Code hook that ran before a push is gone, because hk's pre-push hook checks the formatting whoever pushes.

## 0.12.0

### Added

- **The public address can be opened to strangers.** With `PUBLIC_OPEN`, or `open: true` in the Pulumi package, requests without the key are answered there too, for artists and albums but not for `changes`, which says what others asked about. Every request to the public address is now logged with its caller's address, and so is how many new things a stranger had looked up.

## 0.11.2

### Internal

- **Renovate alone updates dependencies.** Dependabot opened the same updates beside it.

## 0.11.1

### Changed

- **Publications' pages are read as their owner's browser would read them.** Review previews are fetched with a browser's User-Agent and no longer consult `robots.txt`, which is for crawlers and indexes: metamuse reads a page for one person and neither indexes nor republishes it. Answers from earlier revisions are fetched again. AllMusic, PopMatters and Uncut still refuse, and are only linked to.

### Internal

- **Git hooks shared from repo-tools.** `hk.pkl` replaces `lefthook.yml` and amends the hooks every Rust repository uses, so a fix to them reaches this one without a pull request. Commits now set unstaged changes aside while formatting, and check staged workflows and scripts with actionlint and shellcheck. Run `mise run setup:hooks` to install them.

## 0.11.0

### Added

- **Controversies told only in a chapter of a career.** Where an artist has none under a heading of their own and a chapter's heading names a charge, `controversies` gives that chapter's paragraphs on the charge and on what was answered, as for Crystal Castles.

## 0.10.0

### Added

- **Reviews that nobody quotes say something of their own.** `excerpt` is the line a review's page gives for link previews, or how the review begins, for Pitchfork, The Guardian, NME, Slant and Drowned in Sound. Their `robots.txt` is followed. A quotation from Wikipedia is still preferred.

## 0.9.1

### Fixed

- **Reviews linked beside their score lead to the review.** Older Wikipedia articles write a score as `8/10 [address link]`. The address was given as part of the score, and the review linked to the article. Robert Christgau's marks, which were left out, are given too. Wikipedia's answers are asked for again.

## 0.9.0

### Added

- **Sources that were down are named.** `unavailable` on an artist or album lists the sources that could not be asked and have never answered, so a client keeping a copy can tell a picture or text that does not exist from one that could not be fetched.

## 0.8.0

### Added

- **What has changed since a position.** `changes(after:)` lists the artists, albums and names that are now answered differently or have been finished, so that a program with its own copy of answers need not ask about everything each time. The README says what it still has to ask about, and how often.

### Fixed

- **Similar artists.** One artist without a name in what ListenBrainz sends no longer loses all the others.

## 0.7.1

### Changed

- **The log says what was left out.** The warning for a source given up on for now names the artist or album it was about.

### Fixed

- **Names while MusicBrainz is busy.** Looking up an artist by name with album titles takes several searches, and one refusal used to begin them all again, so that few finished while MusicBrainz refused half of them. What was answered is now kept from one try to the next.

## 0.7.0

### Added

- **Album artists.** An album's `artists` are those it is credited to, each with the MusicBrainz id, the name as printed and the words that join it to the next.
- **What is held improves while nobody asks.** `serve` now sends requests of its own accord. Once nobody has asked a source for 30 seconds, it brings the artists and albums asked for in the last 90 days up to date, then fetches the other albums and EPs of those artists. It keeps to a quarter of each source's pace, gives way to any lookup, and never makes a full table drop anything. `IDLE_PERCENT=0`, or `idlePercent: 0` in the Pulumi package, switches it off.

### Fixed

- **Sources that failed earlier.** A lookup of something a source could not answer about some hours ago is `PARTIAL` while the source is asked again, where it was `READY` without that source's part.
- **Starting after an upgrade.** An upgrade that improves a source no longer rewrites everything that source has said before the service listens, which could take a minute on a full database. The Pulumi package gives a start ten minutes, for the versions that add an index.

## 0.6.1

### Fixed

- **One-line biographies.** Where the opening of an artist's Wikipedia article is under 300 characters, the biography goes on with the prose of the sections after it, such as "History".
- **Scores printed in brackets.** `(5.1/10)` in the table of reviews of a Wikipedia article came with its brackets and without `score` or `best`.

## 0.6.0

### Added

- **What critics said.** The reviews listed in an album's Wikipedia article have an `excerpt` where the article quotes the critic, taken only where the sentence names no other critic or publication and cites the same review as the score.
- **Discogs.** With a token, an album has the styles Discogs gives it, and an artist or album without a Wikipedia article has its profile or notes there.

### Fixed

- **Excerpts of reviews in plain text.** Those from CritiqueBrainz came with the Markdown of the review: emphasis, links, headings and line breaks. The full text is still as it was written.

## 0.5.0

### Fixed

- **More controversies, and fewer that are not.** Controversies with a Wikipedia article of their own are included, as are sections on sexual offences and criminal convictions. A chapter of a career that mentions a controversy among other things is no longer called one.
- **Fewer pictures that are not of the artist.** Wikimedia Commons is asked for the files whose structured data says that they depict the artist, and their category is read only where few do. Most tickets, sleeves, houses, statues and fan art are left out, and pictures from different occasions come first.

## 0.4.0

### Added

- **Album descriptions beyond Wikipedia.** An album without a Wikipedia article is described by the start of its notes at Bandcamp or its text at TheAudioDB, with a link to the page. Artists without an article have TheAudioDB's text too.
- **`refresh` on lookups.** `refresh: true` asks the sources again for anything they were not asked for in the last ten minutes.

### Changed

- **Upgrades replace old answers.** When a source is improved, what it said before, absences included, is served as incomplete until it has been asked again.

## 0.3.0

### Added

- **An artist's name can be asked about with their records.** `albums` on an artist's ref takes up to three titles, which decide between artists who share the name.

## 0.2.1

### Fixed

- **Controversies under other headings are found.** Sections such as "Legal issues", "Abuse allegations" and "Antisemitism" count, where only a heading containing "controversy" did.
- **Fewer pictures that are not of the artist.** Sheet music, charts and signatures from an artist's Commons category are left out, and files named after the artist come before the others.

## 0.2.0

### Added

- **It ships as a container image, Linux binaries and a Pulumi package.** `@radiosilence/metamuse-pulumi` runs it in Kubernetes for the pods it is told may call it, and at a public hostname only where it is given one.
- **Artists and albums are looked up from one shared cache.** GraphQL over HTTP and two MCP tools answer for up to a hundred artists or albums at once, by MusicBrainz id or by name, with biographies, pictures, genres, review scores, similar artists, controversies and links. What is known comes back immediately; what is missing is fetched from nine sources at the pace each allows, and the answer says when to ask again.
- **Artists have moving pictures.** `motion` lists previews of the artist's own music videos from iTunes, each an MP4 with a still and a link to the whole video.
- **It can be published behind a key.** `PUBLIC_BIND_ADDR` opens a second address where every request must carry `PUBLIC_KEY` as a bearer token. The Pulumi package's `published` option puts that address behind Traefik, and pods inside the cluster still need no key.

### Fixed

- **An album is found when its printed credit spells the artist differently.** Fela Kuti's *Zombie* is credited to "Fẹla and Afrika 70" and came back as not found.
- **Two scores from one publication are two reviews.** Where Wikipedia gives an original and a later score in one cell, they were joined into one unreadable rating.
- **A name refused by a busy source is retried within seconds.** MusicBrainz refuses requests at random when it is busy, and each refusal doubled the wait of the name it fell on, up to several minutes. The wait is now at most eight seconds, and a source that is down still pauses its whole queue.

### Internal

- **Pull requests skip the security audit.** Pull requests run formatting, lint and tests; the security audit runs on `main`.
