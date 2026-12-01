-- Which families' home servers have a blob: they acknowledged its upload,
-- or gave it to this machine. Eviction drops a blob's file only when every
-- family naming it can fetch it again (ADR 0155).
CREATE TABLE acknowledged_blobs (
    hash BLOB NOT NULL,
    family_id BLOB NOT NULL REFERENCES families (id) ON DELETE CASCADE,
    PRIMARY KEY (hash, family_id)
) WITHOUT ROWID;
