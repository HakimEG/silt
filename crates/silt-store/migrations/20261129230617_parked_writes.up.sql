-- Checkout writes waiting for a blob this machine lacks, so a restarted
-- daemon still writes them once it arrives (ADR 0146).
CREATE TABLE parked_writes (
    checkout_id INTEGER NOT NULL REFERENCES checkouts (id) ON DELETE CASCADE,
    inode BLOB NOT NULL,
    blob BLOB NOT NULL,
    force INTEGER NOT NULL,
    PRIMARY KEY (checkout_id, inode, blob)
);
