# 0146: Text bases as blobs, binaries by reference, and files too large to record

- Status: accepted
- Date: 2026-11-28
- Amends: [ADR 0121](0121-videos-and-images-without-a-size-limit.md) (which tree files upload, and when)
- Builds on: [ADR 0009](0009-sync-and-handoff.md), [ADR 0016](0016-untrusted-peer-content.md), [ADR 0018](0018-daemon-optional-capture.md)

## Context
A thread opened in a 209 GB folder of game data never started its agent: the daemon copied 69 GB into `blobs/` and used 28 GB of memory doing it (#311). The research note `docs/research/large-working-trees.md` traces why. Three of its causes are about what a thread records for a file, not how capture reads it:
- **Untracked text is stored whole, per thread.** A text file not in git becomes a `Create` and one `Insert` of its whole content. The log stores that, `files/` stores it again at the next snapshot, and each new thread in the same folder does it all again.
- **Every binary is copied**, whatever its size, into `blobs/`, then uploaded before its delta. Every machine that pulls it stores it again.
- **Nothing is too large to record.** A 76 GB file is read, hashed, stored and uploaded like a 2 KB one.

Silt already handles one kind of file by reference: a file git tracks is `Content::GitText(oid)`, read through `BaseText` only when someone edits it. This record extends that to everything else. It also uses the fact that only text has edits. A binary is replaced whole, so its history is a list of identities and needs no copy until someone asks for an old version.

The person decided the open questions on #334:
1. Files over **100 MiB** are recorded by path and size only. The limit is configurable per workspace and per project.
2. **Text, and files up to 8 MiB** (`BLOB_CHUNK`), upload eagerly. Larger files upload on **Hand off**.
3. A binary held by reference that changes before it was uploaded loses its earlier version, which is marked **"not kept"**.
4. The server keeps **every version** it received. Retention is a later setting (#336).

Streaming capture and taking it off the core (#325, PR #347), not recording unchanged tracked binaries (#326, PR #350), and uploading large tree files after their deltas (#328, PR #341) need no change of model. They're in progress separately, and this record builds on them.

## Decision
### Three kinds of content
| Kind | For | Held how | A change is |
|---|---|---|---|
| **Text** | UTF-8, up to `TEXT_LIMIT` (5 MiB) | a base by reference: git's object (`GitText`), or a compressed, content-addressed blob (`TextBlob`) | CRDT edits on that base, as today |
| **Binary** | everything else, up to the record limit | `Blob(hash)`: a copy, a copy-on-write clone, or the working file itself (adopted) | a new `SetContent` with the new hash |
| **Unrecorded** | over the record limit | `Unrecorded { size }`: path and size, never read | a new `SetContent` |

`Content` gains two variants, last, since postcard encodes by position:
```rust
pub enum Content {
    Empty,
    GitText(GitOid),
    Blob(BlobHash),
    /// Text whose base is the blob `hash`, edited as `GitText` is.
    TextBlob(BlobHash),
    /// A file over the record limit: its size when found, nothing else.
    Unrecorded { size: u64 },
}
```
`FileContent` and `FileView` gain the same two. `Delta::blob` returns a `TextBlob`'s hash, as it does a `Blob`'s. Everything keyed on it then counts a text base as a blob: the order of uploads, the server's index, `readable_blob`, the server's collection when a thread is purged, and erasure. `Unrecorded` names no blob.

### Text bases
- **A text file not in git** is created as `Content::TextBlob(hash)`, with no `Insert`. `hash` is BLAKE3 of the file's bytes as found (after git's clean filter, as text is today).
- **The blob store compresses at rest.** It tries zstd level 1 on each blob and keeps it raw when that doesn't save anything. Hashes are always of the raw bytes, and readers always get raw bytes. The wire carries raw bytes, as today.
- **Content addressing.** A second thread in the same folder that finds the same file costs one more row and no bytes.
- **Editing.** The first edit materializes the base into a `TextDoc` with deterministic ids, as `GitText` does. `BaseText` becomes keyed by a base:
  ```rust
  pub enum Base { Git(GitOid), Blob(BlobHash) }
  pub trait BaseText { fn text(&mut self, base: Base) -> Option<String>; }
  ```
  `LogError::MissingBase` takes a `Base`. A refused text delta leaves a `TextBlob` file as it found it, as it does a `GitText` one.
- **A file replaced with new text** (binary to text, or text that can't be diffed) is a `SetContent { TextBlob }` rather than `SetContent { Empty }` and an `Insert`.
- **A pulling machine fetches a missing base before the edits on it.** On pull (`apply_remote`) and on resume, a text delta whose file is a `TextBlob` this machine doesn't hold has its base fetched from the server first. The pull doesn't stop at that delta. A text base always goes before its delta on push, so the server has it whenever it has the edit. If the fetch fails, the pull stops there and retries, as for any failed pull, rather than skipping the delta.
- **Text bases are never evicted** (see "Local blobs"), as every replay of the log may need them.
- `SNAPSHOT_FORMAT` goes from 6 to 7. Snapshots in format 6 still decode, since the new variants are last. The new number keeps an older build from reading a newer snapshot.

### Binaries by reference
`Content::Blob` doesn't change on the wire. What changes is how this machine's blob store holds one. Each blob is in one of three forms:
- **Copied**, as today. This is for binaries up to 8 MiB: they upload eagerly anyway, and a copy keeps their history whole until then.
- **Cloned.** Where `$SILT_HOME` and the folder share a volume with copy-on-write clones (`FICLONE` on btrfs and XFS, `clonefile` on APFS, block cloning on ReFS), Silt clones files of any size instead of copying. A clone is the store's own file, so it's as safe as a copy and costs no blocks until the working file changes. `silt-os` probes each volume once and keeps the answer. A clone that fails falls back to a copy or to adopting, never to an error.
- **Adopted.** A binary over 8 MiB, on a volume without clones, isn't copied. The store keeps a row of (hash, path, size, mtime in ns, inode) pointing at the working file. Reading an adopted blob checks the stat, then the hash as it streams. If either differs, the read fails with `NotKept`, and the row is dropped.

**"Not kept."** An adopted blob whose file changed before anything uploaded it is gone, and history says so instead of failing partway:
- The store keeps a tombstone for that hash: "not kept: changed on this machine before it was uploaded".
- Push sends the tombstone to the server, which notes it beside `refused` in the blob's notes (ADR 0121). `BlobState` gains `not_kept: bool`.
- Every surface shows that state. Machines stop asking for the blob, as they do for a refused one.

The server keeps every version it received (#336 adds retention). So "not kept" only ever means "never uploaded".

### Files too large to record
- **The record limit** is 100 MiB by default. A workspace sets it (`Workspace.defaults.record_limit_mib`), and a project may override it. Capture checks a file's size before reading it, with the stat it already has, in the shared capture step, so the limit holds with or without a daemon (ADR 0018).
- **A file over the limit** is `Create { Unrecorded { size } }`: its path, kind, executable bit and size. Its bytes are never read.
- **A change to it is a change.** When its stat (size or mtime) moves, capture records a new `SetContent { Unrecorded { size } }`, even at the same size, so history shows it changed. The checkout's entry keeps the stat, so an unchanged one isn't looked at again.
- **Recording it on request.** "Record this file" (CLI and UI) hashes it, off the core and streamed, and records a `SetContent` with whatever it is: `Blob`, or `TextBlob` when the limit was set low enough for text. Deltas never change; the earlier versions stay unrecorded.
- **Changing the limit.** Raising it records the unrecorded files now under it, at the next scan, as above. Lowering it leaves recorded files recorded. A later change to one over the new limit is `Unrecorded`.
- The same kind covers a file the first scan hasn't hashed yet, once the agent starts after a listing (#333).

### Uploads: eager while cheap, otherwise at Hand off
- **Eager:** deltas, text bases, and blobs up to 8 MiB. Text bases and small blobs still go before their deltas, so every machine can apply them and the server's views can read them.
- **On Hand off:** blobs over 8 MiB that a thread's files name (`Create`, `SetContent`). This replaces PR #341's background upload of them after their deltas. Attachments over 8 MiB keep that background upload, as ADR 0121 has it, since the conversation shows them.
- **Hand off** is a thread action (`silt handoff <thread>`, and the button in the thread's Handoff section). It uploads the thread's held-back blobs with the resumable chunked upload, adopted ones streamed from the working file. It reports progress and which files were not kept.
- **The thread says what's only here.** Its view lists the held-back files, with their count, size and machine ("3 files, 76 GB, only on desktop"). Both serving modes give it through `silt_proto::view`. The server works it out from blobs named and not stored, with the device whose push named them, which its blob notes already keep.

### Materializing and managed checkouts
- **A managed checkout holds what's recorded.** Text and blobs are written as today, cloned from the store or from the adopted file where the volume allows, and copied otherwise.
- **`Unrecorded` files aren't written**, since there's no content to write. The checkout records no entry for them. A file this checkout never wrote is missing, not deleted (`reconcile` already treats it so), so its absence never becomes a `Delete`.
- **A blob not on this machine** is fetched in the background, streamed, as PR #341 does. When the server doesn't have it (held back, refused, not kept), the file is left as it is on disk and the thread shows why.
- **A `TextBlob` is never written without its base.** A checkout writes it only from the base text, through git's smudge filter, as it does `GitText`. Until the base arrives, the write waits, parked like a missing blob's, and the file is left as it is on disk. It is never written empty or as raw stored bytes.
- **Writes still go through `is_writable`** (ADR 0016).

### Local blobs are a cache
- **Eviction.** A copied or cloned blob that the server has acknowledged may be evicted, least recently read first, when the store is over its budget (`blob_budget_gib` in `$SILT_HOME/storage.json`, 20 GiB by default).
- **Never evicted:**
  - text bases;
  - blobs not yet uploaded;
  - blobs a live checkout's current files need and its disk doesn't hold.
- **Adopted rows cost no disk** and are dropped only when their file no longer matches.
- **A read of an evicted blob fetches it again** from the server, as for a blob that came from another machine. Eviction runs with the collection of unreferenced blobs (#330).

### Where each kind is handled
| Site | `TextBlob` | `Unrecorded` | `Blob`, not kept |
|---|---|---|---|
| Projection (`silt-log` `family.rs`: `file`, `file_at`, `file_where`, `based_on_current_content`, `check`, `materialize`, `file_content`) | like `GitText`, through `Base::Blob` | like `Blob`: no text edits apply | unchanged; "not kept" is a store fact, not the log's |
| Blame (`lines_at`, `lines_where`, `blame.rs`) | lines from the base, attributed to the delta that set it, as git's are | no lines | no lines |
| Snapshots (`family/snapshot.rs`) | format 7 | format 7 | — |
| Capture (`silt-checkout` `bridge.rs`: `create`, `update`, `text_at`; daemon `disk_file`) | new and replaced text stored as a base, in the capture batch's transaction | the size checked before reading; `DiskContent::Unrecorded { size }` | adoption, clone or copy chosen by size and volume |
| Import (`import.rs`) | unchanged: git's files stay `GitText` | — | — |
| Writing checkouts (`reconcile`, `current_content`, `perform_action`, resume's `materialize`) | written from the base | not written, no entry | left as on disk, shown as not kept |
| Revert (`revert.rs`) | written from the base | can't be restored | can't be restored |
| Fork from a turn (`fork`, `bring_unread`) | written from the base | copied from the source's checkout here when the same version, unchanged on disk since; else named, and left out | left as now |
| Permalinks (`file_for_link`) | the text | "Not recorded: 76 GB, over the record limit" | "Not kept: it changed on desktop before it was uploaded" |
| Diffs (`diff_against_git`, `changes_in`) | text | a whole-file change, marked unrecorded, with sizes | a whole-file change, marked binary |
| Merge-request conflicts (`forks.rs` `conflicts`) | lines, as text | both sides replacing it is a conflict, as for binaries (#329) | the same |
| Daemon's `Request::GitText` route (`protocol.rs`, `web.rs`, `lan/needs.rs`) | not used: a base is fetched through the thread's blob route (ADR 0121) | — | — |
| Push order (`sync.rs` `referenced_blobs`) | before its delta | no blob | over 8 MiB: on Hand off |
| Erase (`erase.rs`), server index and purge (`index.rs` `observe`, `lifecycle.rs` `blob_of`) | through `Delta::blob` | nothing to remove | the tombstone goes too |
| Server's views (`browse.rs` `projected_files`) | read from the server's own blob store, so no device needs to be online | "isn't text" | as above |
| `silt-wasm` (`needed_base`, `text`) | `needed_base` returns a `Base`; the UI fetches it by the blob route | no text, the size | no text |

`DiskContent` gains `Unrecorded { size }`. `DiskContent::Text` carries its hash, so the bridge, which stays pure, names the base the shell stores.

### Invariants kept
- **Deltas never change.** Bytes may only arrive later, behind a hash. Recording an unrecorded file, or losing an adopted one, adds deltas or store facts, never edits one.
- **The projection stays pure** and builds for wasm32. Base text comes in through `BaseText`, as today.
- **Capture is one step**, with or without a daemon (ADR 0018). The limit, text bases and adoption are in that step.
- **Reading bytes is allowed by the delta that names them** (`readable_blob`), for text bases too.
- **A file not written is never recorded as deleted.**
- **Both serving modes answer alike**, through `silt_proto::view`.

### The protocol version goes to 27
The new `Content` variants, `not_kept` in `BlobState`, and the tombstone push change the wire.

## Consequences
- Every machine and the server update together, as for any protocol change. A machine on 26 can't read a family that has a `TextBlob` or an `Unrecorded`.
- A thread in a large folder costs about one row per file until something needs a file's bytes. A second thread in the same folder costs nothing more for text, and nothing for adopted binaries.
- History can now have holes. An adopted binary changed before Hand off, and anything over the record limit, can't be restored. Revert, fork-from-turn and permalinks name such files and go on with the rest, rather than failing partway.
- A thread can be resumed elsewhere with its first machine off, except for its large binaries. The thread says which ones, and Hand off sends them.
- The server stores every version it receives until retention exists (#336), so a server with many large binaries needs disk to match. `max_file_mib` still caps one file.
- Copy-on-write clones help most macOS users and a minority of Linux ones (btrfs, XFS). On ext4 and NTFS, large binaries are adopted, so they depend on the working file until Hand off.
- Chunked, deduplicated uploads (#336) and a lazily expanded base tree for very large repositories (#338) stay separate.
