# 0151: Files' states as rows in the store

- Status: accepted
- Date: 2026-11-29
- Amends: [ADR 0116](0116-memory-that-follows-the-work.md) (where a snapshot's files' states are kept), [ADR 0149](0149-blobs-compressed-in-seekable-frames.md) (`files/` no longer shares the `BlobStore`)

## Context
ADR 0116 keeps each file's state apart from its family's snapshot, by hash, so a family reads a file only when something uses it. They went in `$SILT_HOME/files/`, a `BlobStore` of one file each, written without syncing.

Opening a thread on `silt-bench`'s repository fixture (27.9 MiB, about 22k files) adds 5.8 times the tree under `$SILT_HOME`, and `files/` is 90 MiB of it. What's in it:

| | |
|---|---|
| states | 22,113, one for each file |
| their bytes | 2.5 MB: 88 bytes at the median, 405 at the 99th percentile, 427 at most |
| on disk | 90 MiB, a 4 KiB block each |
| shared with another family | none: a state names the delta that set its content |

A state is an index of content held elsewhere (git's objects, blobs, the log), not the content itself, so it's small however large the file. Most of the directory is blocks and inodes. zstd saves nothing on 88 bytes, so #375's frames don't help, and a second thread in the same folder writes 22k more.

How they're used:
- **Written** all at once by a snapshot, a few thousand to tens of thousands, then the snapshot that names them. Later snapshots write the few that changed.
- **Read** one at a time, the first time something uses a file. Every read waits on it, on whichever thread uses the file, inside the runtime or not.
- **Checked** all at once before a snapshot is read: each state it names has to be there.
- **Swept** every six hours: the states no snapshot and no loaded family names, written over an hour ago, are removed (#340).
- **Local only:** the server keeps no states, and the wire carries none.

## Decision
**A file's state is a row of `file_states` in `silt.sqlite`:** its hash, its bytes, and when it was last written. Rows of up to a few hundred bytes are what SQLite stores better than a file system does: a page holds dozens of them, and reading one is a lookup in the primary key's index.

**A snapshot's new states and the snapshot are written in one transaction,** the states as multi-row inserts. A crash leaves both or neither, so a snapshot never names a state that wasn't stored; that is stronger than the order `files/` relied on. A state stored again only has its time renewed, which the sweep reads as `files/` read a file's modification time.

**States are read through a connection of their own,** synchronously: a family reads a state where it uses the file, which may be on a runtime's thread, where waiting on sqlx's pool can't be done. `rusqlite`, already in the workspace and linking the same SQLite, opens `silt.sqlite` read-only once, with the pool's busy timeout, and reads by hash. WAL lets it read while the pool writes. There is one SQLite in the process, as both crates link the same `libsqlite3-sys`: two copies on one WAL file could corrupt it.

**Stored raw.** zstd saves nothing on rows this size, and SQLite has no per-row block to round up to. A state that grows large, as one with a long history of contents might, is still one row; SQLite keeps what passes a page in overflow pages.

**The sweep deletes rows**, in the same cases as before: named by no snapshot and no family loaded here, and written over an hour ago. The space is SQLite's to reuse, and `silt daemon compact` gives it back to the disk.

**An existing `files/` is read as a fallback and moved in.** A state not in the table is looked for in `files/` as before, so a store from an earlier build reads its snapshots straight away. The daemon, in the background once it starts, copies every state in `files/` into the table, keeping its modification time as its written time, then removes the directory. Copying is idempotent, so one cut short starts again at the next start. Hooks never write to `files/` any more.

**Other small objects can follow.** Blobs of a few hundred bytes cost a block each too, as text bases do (#396). The table's shape, rows by hash with their bytes and when they were written, and its reader, inserts and sweep fit them as they are: they can take a table of the same shape beside this one, or this one with a kind, without another design.

### Rejected
- **Packfiles of states with an index,** as git packs objects. As small, but they need their own index loaded or searched, their own compaction as packs fill with dead states, and a lock or one pack per writer when a hook and the daemon snapshot at once. SQLite already does each.
- **#375's frames, a batch per snapshot.** Reading one state would decode its frame, and a frame holds dozens of states that compress poorly anyway. Sweeping a dead state would rewrite its batch.
- **A database of their own** beside `silt.sqlite`. It would keep `silt.sqlite`'s size to the log, but a state and the snapshot naming it couldn't be written in one transaction.

## Consequences
- On the fixture, `files/` goes from 90 MiB to none, and `silt.sqlite` grows by about the states' bytes and their index (numbers in the pull request).
- A snapshot's states are one transaction rather than thousands of files, so writing a large family's first snapshot is faster as well.
- `silt.sqlite` holds every family's states, so it grows with the families kept, as `files/` did; `family_size`, which budgets the families held in memory, still counts only deltas and snapshots.
- A store this build migrated has no `files/`, so an older build replays its families rather than reading their snapshots.
- No change to the wire, so `PROTOCOL` stays as it is.
