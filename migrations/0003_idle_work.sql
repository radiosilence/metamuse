-- What a source with nothing to do goes by. An `asked_at` of 0 is a record that
-- nobody has asked for, found among the others of an artist somebody did.

-- When MusicBrainz is next to be asked for an artist's other records.
ALTER TABLE entities ADD COLUMN records_due INTEGER NOT NULL DEFAULT 0;

-- In the table itself these two come after the whole of `body`. By source
-- first, since each looks for its own.
CREATE INDEX facts_expiry ON facts (source, entity_id, expires_at, fetched_at);
