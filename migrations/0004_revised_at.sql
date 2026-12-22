-- When a source, or one it needs, was last raised to a later revision. What it
-- said before then is out of date, which is read from here and never written to
-- each answer: that would rewrite most of the database before anything listens.
ALTER TABLE revisions ADD COLUMN revised_at INTEGER NOT NULL DEFAULT 0;
