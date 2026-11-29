# 0152: Small blobs as rows in the store

- Status: accepted
- Date: 2026-11-29
- Amends: [ADR 0146](0146-text-bases-binaries-by-reference-and-unrecorded-files.md) (every new text file is a text base, however short), [ADR 0149](0149-blobs-compressed-in-seekable-frames.md) (where a small blob is kept), [ADR 0151](0151-files-states-as-rows-in-the-store.md) (its table's shape, for blobs)

## Context
ADR 0146 makes new text that git doesn't track a text base, a blob held once however many threads find the file. Each blob is a file of its own under `blobs/`, and a small one costs a block of 4 KiB, a create, a rename and a sync. #393 measured it on `silt-bench`'s folder of 1,000 notes of about 240 bytes: the data dir went from 8 to 26 MiB and starting a thread from about 1 s to about 2 s, most of it creating the files. So #393 kept text under 4 KiB as a `Create` and an `Insert`, and gave up the one base per file for small files.

ADR 0151 had the same problem with files' states, a few hundred bytes each, and moved them into `silt.sqlite` as rows. It said small blobs fit the same table, reader, inserts and sweep.

Blobs differ from files' states in a few ways:
- **More holders.** Capture, uploads, fetches, attachments, artifacts and the server all store blobs through `BlobStore`, by hash, and read them whole or by range, streamed or seeked.
- **Some are large**, up to whatever the record limit allows, and those want compression and copy-on-write clones, which rows don't give.
- **The server keeps them too**, in its own database, for every machine.

## Decision
**A blob of up to `ROW_MAX` (4,000) bytes is a row of `small_blobs`** in the database beside its `blobs/`: `silt.sqlite` on a machine, `server.sqlite` on a server. Its hash, its raw bytes, and when it was last written. Larger blobs are files, as before.

**`BlobStore`'s API doesn't change.** `put`, `put_blocking`, `put_all`, `put_reader`, `put_file` and chunked uploads keep a small blob as a row; `open`, `read`, `get`, `contains`, `size`, `list`, `remove` and `remove_if_older` look at the row first, then the files. `open` gives a row's bytes as a `Blob`, read and seeked as a file's. `put_clone` and `clone_to` decline a row, for the caller to copy: a row shares no blocks with the file it came from, and costs less than a clone. A store opened without a database (`BlobStore::new`) keeps every blob as a file.

**A rowid table, not one keyed by its hash.** A `WITHOUT ROWID` table, as `file_states` is, is a b-tree of its keys, and keeps at most about 1 KB of a row in its leaf; the rest goes to an overflow page. A rowid table keeps up to about 4 KB in its leaf. Measured on 1,000 rows each: rows of 1,000 bytes take 1.4 times their bytes in a rowid table and 4.7 times without rowid; rows of 4,000 bytes take 1.04 and 1.17 times. The hash has a unique index of its own, 32 bytes a row more. `ROW_MAX` is what fits a leaf of 4 KiB with its hash and time, so no row overflows. Past it a file is no worse, and text gets compressed.

**Stored raw.** zstd saves little on a few hundred bytes, and a file's block was the cost, not its bytes. Rows aren't compressed.

**A capture batch's small text bases are written in its transaction.** Capture stores a base kept as a file as it reads it, off the core, as before (ADR 0146). One kept as a row waits for its batch and goes in the batch's transaction with its deltas and its files' records, so a batch of files is one commit, and a delta is never stored without its base. While the batch is staged, the family reads it from the batch. Other holders store a small blob in a transaction of its own, through a connection of the store's own.

**A connection of its own, synchronous.** As for files' states (ADR 0151), blobs are read where a family uses a file, which may be on a runtime's thread. `BlobStore` keeps two `rusqlite` connections to the database, opened when first used: one read-only, and one that writes, at `synchronous = NORMAL` and with the busy timeout the pool has, so the two writers wait on each other rather than fail. Neither holds a transaction once idle, and the writer never checkpoints (`wal_autocheckpoint = 0`): the pool's connections own that, so emptying the WAL stays in one place. WAL keeps commits in order, so a delta that survives a power cut has the blob stored before it, which a file synced on its own didn't promise. There's still one SQLite in the process.

**The sweep deletes rows.** A row nothing names, written before the cutoff, is deleted in one statement, `DELETE … WHERE written_ms < cutoff`, so a store racing it renewed its time first and it stays, or writes it again after. Files keep the set-aside dance of #340. The server's sweep is the same.

**Small blob files are read where they are, then moved in.** A blob not in the table is looked for in `blobs/`, so a store an earlier build wrote reads as it did. In the background once it starts, the daemon, and the server, copies each blob file of up to `ROW_MAX` raw bytes into a row, keeping the later of its file's time and any row's, a thousand at a time; each batch is committed before its files go. A move cut short starts again at the next start, and does nothing once there's nothing left.

**Every new text file is a text base.** #393's `TEXT_BASE_MIN` goes: text that git doesn't track, new to a thread, or replacing a binary or text too long to edit, is a `TextBlob` however short. An empty file is still `Empty`, with no base. A second thread in the same folder that finds the same notes costs a row in its batch, renewed, and no bytes.

### Rejected
- **A kind column on `file_states`.** Files' states and blobs are swept by different rules, read by different holders, and blobs live on the server too, where `file_states` doesn't. Two tables keep each sweep to its own rows.
- **Packing small blobs into files of many,** as git packs objects. As small, but they need an index, compaction as packs fill with dead blobs, and a lock when a hook and the daemon write at once (ADR 0151's reasons).
- **Rows up to 16 KiB,** compressed. Text of 8 KiB compresses to under 4 KiB and so fits a leaf, but rows would then need a codec column and reads a decode, for files already cheap at that size.

## Consequences
- On the folder of 1,000 notes, the notes cost about their bytes, and starting a thread doesn't create 1,000 files (numbers in the pull request).
- `silt.sqlite` holds every small blob, so `silt daemon compact` is what gives back the space of swept ones. Eviction, when it comes (ADR 0146), counts a row's bytes as its size on disk.
- An older build reading a store this build moved can't find its small blobs: it reads them as missing and fetches them from the server, or, for a base the server never got, can't apply the delta.
- No change to the wire, so `PROTOCOL` stays as it is.
