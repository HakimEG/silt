-- Binaries over 8 MiB held by reference to the working file they were found
-- in, on a volume without copy-on-write clones, rather than copied into
-- blobs/ (ADR 0146). A read checks the file's stat, then its hash as it
-- streams, and drops the row when either differs. One blob may be adopted
-- from several files. inode is the stat's u64 as SQLite's signed integer,
-- and adopted_ms is when it was last adopted, which sweeps spare for a while.
CREATE TABLE adopted_blobs (
    hash BLOB NOT NULL,
    path TEXT NOT NULL,
    size INTEGER NOT NULL,
    mtime_ns INTEGER NOT NULL,
    inode INTEGER NOT NULL,
    adopted_ms INTEGER NOT NULL,
    PRIMARY KEY (hash, path)
) WITHOUT ROWID;
