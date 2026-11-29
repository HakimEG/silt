-- Families' files' states by their BLAKE3 hash, which were a file each
-- under files/ (ADR 0151). written_ms is when one was last stored, which the
-- sweep spares for an hour.
CREATE TABLE file_states (
    hash BLOB PRIMARY KEY NOT NULL,
    data BLOB NOT NULL,
    written_ms INTEGER NOT NULL
) WITHOUT ROWID;
