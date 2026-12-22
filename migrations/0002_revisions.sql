-- Which revision of each source, and of the resolver, the stored answers came
-- from. One not listed is at 1.
CREATE TABLE revisions (
    source   TEXT PRIMARY KEY,
    revision INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

-- When the words were last looked up; NULL for those from before this column.
ALTER TABLE refs ADD COLUMN resolved_at INTEGER;
