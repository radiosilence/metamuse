-- An artist or an album (a release group), known by its MusicBrainz id.
-- AUTOINCREMENT, so that a job left behind by an evicted row can never name
-- the row that would otherwise have taken its id.
CREATE TABLE entities (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    kind       TEXT NOT NULL CHECK (kind IN ('artist', 'album')),
    mbid       TEXT NOT NULL,
    -- As MusicBrainz gave it when a name was matched; NULL when a caller gave
    -- the id. A caller's own spelling is never stored: it is not evidence.
    name       TEXT,
    -- Where MusicBrainz has merged this id into another: the row that answers
    -- for it, which is never itself merged.
    merged_into INTEGER REFERENCES entities (id) ON DELETE CASCADE,
    asked_at   INTEGER NOT NULL,
    UNIQUE (kind, mbid)
) STRICT;
CREATE INDEX entities_asked ON entities (asked_at);
CREATE INDEX entities_merged ON entities (merged_into);

-- What one source said about one entity, whole.
CREATE TABLE facts (
    entity_id  INTEGER NOT NULL REFERENCES entities (id) ON DELETE CASCADE,
    source     TEXT NOT NULL,
    outcome    TEXT NOT NULL CHECK (outcome IN ('found', 'missing', 'failed')),
    -- JSON of `model::Found`; NULL unless found.
    body       TEXT,
    fetched_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (entity_id, source)
) STRICT;

-- A caller's words for something, and which entity they turned out to mean.
CREATE TABLE refs (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    -- The words with case and spacing evened out: `model::Query::key`.
    key        TEXT NOT NULL UNIQUE,
    -- JSON of `model::Query`: the words as given, which the search sends.
    query      TEXT NOT NULL,
    -- NULL until it has been looked up once.
    outcome    TEXT CHECK (outcome IN ('found', 'ambiguous', 'missing', 'failed')),
    entity_id  INTEGER REFERENCES entities (id) ON DELETE CASCADE,
    -- JSON of `Vec<model::Candidate>` when ambiguous.
    candidates TEXT,
    asked_at   INTEGER NOT NULL,
    expires_at INTEGER
) STRICT;
CREATE INDEX refs_asked ON refs (asked_at);
CREATE INDEX refs_entity ON refs (entity_id);

-- Work not yet done. `target` is a ref's id for the resolver and an entity's
-- for every other source. A row leaves only when its answer is stored, so a
-- restart loses nothing.
CREATE TABLE jobs (
    source     TEXT NOT NULL,
    target     INTEGER NOT NULL,
    -- 0 somebody is waiting, 1 a library is being synced or data refreshed.
    priority   INTEGER NOT NULL,
    queued_at  INTEGER NOT NULL,
    not_before INTEGER NOT NULL,
    attempts   INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (source, target)
) STRICT, WITHOUT ROWID;
CREATE INDEX jobs_next ON jobs (source, priority, queued_at);
CREATE INDEX jobs_target ON jobs (target);
