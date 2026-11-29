-- Blobs of up to silt_store::ROW_MAX bytes by their BLAKE3 hash, which were a
-- file each under blobs/ (ADR 0152). A rowid table rather than one keyed by
-- the hash: its leaf pages hold a row of up to about 4 KB whole, where a
-- WITHOUT ROWID table spills one over about 1 KB into an overflow page.
-- written_ms is when one was last stored, which sweeps spare for a while.
CREATE TABLE small_blobs (
    id INTEGER PRIMARY KEY,
    hash BLOB NOT NULL UNIQUE,
    data BLOB NOT NULL,
    written_ms INTEGER NOT NULL
);
