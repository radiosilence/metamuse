-- How many times a source, or one it needs, has been raised to a later revision,
-- and how many of those each answer came after. One from before the last is out
-- of date, which is read from here and never written to each answer: that would
-- rewrite most of the database before anything listens.
ALTER TABLE revisions ADD COLUMN generation INTEGER NOT NULL DEFAULT 0;
ALTER TABLE facts ADD COLUMN generation INTEGER NOT NULL DEFAULT 0;
ALTER TABLE refs ADD COLUMN generation INTEGER NOT NULL DEFAULT 0;

-- What says whether an answer still holds, without the row, where most of it
-- comes after the whole of `body`. By source first, since each looks for its own.
CREATE INDEX facts_validity ON facts (source, entity_id, expires_at, generation, outcome);
