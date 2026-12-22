-- Every start of the service, and the number of the last change there was before
-- the next. A backup knows nothing of what followed it, so a position from then
-- is past the end of its run here, or of a run that is not here at all.
CREATE TABLE runs (
    id   INTEGER PRIMARY KEY,
    mark TEXT NOT NULL UNIQUE,
    last INTEGER NOT NULL
) STRICT;

-- `changed` is the number of the latest change to what a caller is answered; 0
-- for none since this column. `awaited` is whether anybody was last told that
-- the answer is unfinished, and so is to hear when it is.
ALTER TABLE entities ADD COLUMN changed INTEGER NOT NULL DEFAULT 0;
ALTER TABLE entities ADD COLUMN awaited INTEGER NOT NULL DEFAULT 0;
ALTER TABLE refs ADD COLUMN changed INTEGER NOT NULL DEFAULT 0;
ALTER TABLE refs ADD COLUMN awaited INTEGER NOT NULL DEFAULT 0;
CREATE INDEX entities_changed ON entities (changed) WHERE changed > 0;
CREATE INDEX refs_changed ON refs (changed) WHERE changed > 0;
