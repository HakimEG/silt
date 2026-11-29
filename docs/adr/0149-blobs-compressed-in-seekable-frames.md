# 0149: Blobs compressed at rest, in seekable frames

- Status: accepted
- Date: 2026-11-28
- Amends: [ADR 0146](0146-text-bases-binaries-by-reference-and-unrecorded-files.md) (how "the blob store compresses at rest" is done), [ADR 0121](0121-videos-and-images-without-a-size-limit.md) (what a range is read from), [ADR 0034](0034-performance-budgets.md) (four more budgets)

## Context
ADR 0146 has the blob store try zstd level 1 on each blob and keep it raw when that saves nothing, with hashes, readers and the wire all on raw bytes. Three things were left open:
- **How a store marks which blobs are compressed.** Stores already hold raw blobs, which mustn't need a migration. A raw blob may itself be a `.zst` file, so its first bytes can't say.
- **How a range is read.** A video seeks by range (ADR 0121). Decoding from the start of a compressed blob to reach a range costs as much as the offset.
- **What readers hold.** Callers took a blob's path and read the file: range serving, uploads in chunks, previews, and the copy a video gets for an agent. A compressed file read that way gives the wrong bytes.

## Decision
**The file's name marks its form.** A raw blob stays `<root>/<2 hex>/<62 hex>`, as every blob was. A compressed one is the same name with `.zst`. Readers look for either, so a store holds both and nothing is rewritten.

**Compressed blobs are independent frames of 1 MiB, then a seek table**, as the zstd seekable format lays it out: each frame's compressed and raw size in a skippable frame at the end. Any zstd decodes the file whole. A reader seeks with the table and decodes only the frames it reads, so a range costs one frame (about 1 ms) wherever it starts. Frames of 1 MiB cost next to nothing in ratio at level 1, whose window is smaller.

**Kept raw when compression saves less than a 32nd.** The first frame decides, so a stream is read once. If the whole then saves less, as when text comes before noise, it's rewritten raw from the compressed file. Media and archives mostly stay raw this way, without a list of their kinds. The empty blob and tiny ones stay raw, as the table's 25 bytes outweigh what they'd save. A raw blob keeps blocks of zeros as holes, as before.

**Readers get a `Blob`, never a path.** `BlobStore::open` gives a `Read + Seek` of the raw bytes, and `BlobStore::size` their length. `silt-media` serves any such reader by range, reading each chunk on a blocking thread of its own so a slow client holds none, and makes previews from one. Uploads read their chunks through it. The daemon's web server opens the blob from the store Core names, rather than a path. An upload taken into the store is still moved rather than written again when it stays raw.

**Both stores do it, and `files/` too:** the daemon's blobs, its snapshots' file states, and the server's blobs share the one `BlobStore`.

**Budgets.** `silt-bench`'s `Blobs` scenario stores the 100 MB transcript as a blob, in process:

| Budget | What's measured | Dev | Cloud | CI |
|---|---|---|---|---|
| `blob.size` | bytes on disk over raw bytes | ≤ 0.5× | ≤ 0.5× | ≤ 0.5× |
| `blob.store` | storing it, compressed and synced | < 250 ms | < 450 ms | < 450 ms |
| `blob.read` | reading it back whole, its hash checked | < 150 ms | < 300 ms | < 300 ms |
| `blob.range` | the slowest of 64 reads of 256 KiB spread over it | < 5 ms | < 10 ms | < 10 ms |

## Consequences
On a cloud session's 4 cores, best of three, against the raw store it replaces:

| | Raw | Compressed |
|---|---|---|
| on disk | 1.00× | 0.17× |
| storing 100 MB | 171 ms | 178 ms |
| reading it whole | 56 ms | 109 ms |
| slowest 256 KiB range | 0.06 ms | 1.0 ms |

- Storing costs no more: writing a sixth of the bytes pays for compressing them. Reading whole decodes at about 2 GB/s, and a range decodes one frame.
- A blob read whole that doesn't decode, or whose hash doesn't match, counts as missing and is dropped, as a damaged raw one is. A range read isn't checked, as before.
- What's sent and received is raw, so `PROTOCOL` doesn't change, and a machine on an older build reads its own store as before; only a store written by this build holds `.zst` files an older one wouldn't find.
