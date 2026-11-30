# 0154: Adopted blobs: range reads, several files and sweeps

- Status: accepted
- Date: 2026-11-29
- Amends: [ADR 0146](0146-text-bases-binaries-by-reference-and-unrecorded-files.md) (when an adopted row is dropped)
- Builds on: [ADR 0018](0018-daemon-optional-capture.md), [ADR 0121](0121-videos-and-images-without-a-size-limit.md)

## Context
ADR 0146 has a binary over 8 MiB, on a volume without copy-on-write clones, held by an adopted row of (hash, path, size, mtime in ns, inode) that points at the working file. A read checks the stat, then the hash as it streams, and fails with `NotKept` when either differs. Building it (#359) met three questions the record doesn't answer:
- A range read, as a video's player or a resumed upload makes, never sees the whole file, so it can't check the hash.
- The same bytes can be found at two paths: a file copied in the tree, or two threads in one folder.
- ADR 0146 says adopted rows "are dropped only when their file no longer matches", while the sweep of unnamed blobs (#330) removes every blob no delta names.

## Decision
- **What a read checks.** Opening an adopted blob checks the path's stat, then the open file's, against the row, so a path replaced meanwhile isn't read. A read from the start hashes as it goes, and the read that reaches the end fails with `NotKept`, its bytes withheld, unless the hash matches. A seek anywhere but where the read is, or to the start, stops the check: a range read checks the stat alone. A seek to the start begins hashing again, and a resumed upload, which seeks to where it is, keeps it. The server checks a whole upload's hash anyway.
- **Several files.** The table is keyed by (hash, path). A read tries the rows latest first and drops each that no longer matches. It fails with `NotKept` only when none matches.
- **Adopted beats compressed.** A large binary that would compress is adopted all the same where the volume doesn't clone: no copy is smaller than any compressed copy. The bytes go raw on the wire as ever, and a machine that downloads it keeps it compressed where that saves anything.
- **Kept already beats adopted.** A blob kept as a row or a file isn't adopted, only made fresh again, and a read prefers what's kept.
- **Sweeps.** An adopted row is a blob as far as the sweep goes. `list` gives it with when it was last adopted, and a sweep drops it when no delta names it and it was adopted before the cutoff. The working file is never touched. Re-adopting the same file renews its time.
- **Where it holds.** The store's database has `adopted_blobs`; a server's doesn't, so a `BlobStore` adopts only where the table exists, checked once.
- **What a caller sees.** `NotKept` reaches callers as an `io::Error` of kind `NotFound`, so one that fetches a missing blob from elsewhere does. `silt_store::not_kept` tells it apart, for #360's tombstone.

## Consequences
- A range read of a file changed in place with its size, mtime and inode kept gives the new bytes. Only a tool that restores mtime by hand does that. A whole read, a checkout write and an upload still fail.
- A blob found at two paths survives one of them changing.
- Purging a thread drops its adopted rows with its other blobs, without touching the files.
