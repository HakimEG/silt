# 0140: Capture reads files off the core, in batches

- Status: accepted
- Date: 2026-11-28
- Amends: [ADR 0128](0128-a-pages-views-go-ahead-of-an-agents-capture.md) (what still held the core), [ADR 0018](0018-daemon-optional-capture.md) (how the shared capture step records files)

## Context
ADR 0128 answered pages' views between the files capture records, but each file was still read whole with `std::fs::read`, hashed, and put in the blob store on the core, one at a time. A file of several GB held every request for as long as it took, an agent's start included, and one larger than memory couldn't be recorded at all. Storing it hashed it a second time, and `BlobStore::put_file`, which streams, hashed the source and then the copy. Each file then cost two SQLite transactions, empty ones included (#26), and when a file vanished, every new file was read whole into one `Vec` to look for where it went.

## Decision
**Capture reads, hashes and stores files on blocking threads**, a few at a time (as many as the machine has cores, from 2 to 8), and the core applies what they read in order. It's the same step with or without a daemon.
- **Never more than `TEXT_LIMIT` (5 MiB) of a file in memory.** A text candidate is read whole, as before. Anything larger is streamed into the blob store as it's hashed, once. A file expected to be unchanged (its recorded hash) is only hashed, and stored only when it differs.
- **The blob store copies while hashing** (`BlobStore::put_reader`), into a file of its own that's synced and renamed into place, and skips blocks of zeros so a sparse file stays sparse. `put_file` uses it, so it reads its source once.
- **Batches, one transaction each.** The core applies files to the family in memory and stores their deltas with the checkout's records of them in one transaction (`Store::append_captured`): up to 256 files or 32 MiB of text, or what's read so far whenever the core would otherwise wait for the next file. It then answers views while it waits, so a view sees only what's stored.
- **A file written meanwhile is read again.** When an earlier file's writes changed another's record after it was read, what was read is dropped and the file goes to the next pass.
- **Moves compare hashes only.** When files vanished, only new files of a vanished file's size are hashed, streamed, off the core; a match is then read as any file is.

## Consequences
- A 1 GiB file is captured holding under 100 MiB, and the thread listing, asked every 10 ms meanwhile, waits a few ms instead of the whole read. With a 2 GB file in the perf build on a cloud session's 4 cores, the longest wait is 40 to 95 ms (`capture.view_wait`, enforced at 100 ms on the development box and 300 ms on a cloud session or a runner).
- A rescan costs a transaction for each batch rather than two for each file.
- What a disk action writes (`perform`, `disk::replace`) still reads whole; streaming it is separate work.
