# 0155: Evicting local blobs the server has

- Status: accepted
- Date: 2026-11-30
- Amends: [ADR 0146](0146-text-bases-binaries-by-reference-and-unrecorded-files.md) (what "acknowledged" and "least recently read" are, what eviction may take, and what happens to held-back versions no Hand off sends)
- Builds on: [ADR 0018](0018-daemon-optional-capture.md), [ADR 0121](0121-videos-and-images-without-a-size-limit.md), [ADR 0154](0154-adopted-blobs-range-reads-several-files-and-sweeps.md)

## Context
ADR 0146 makes local blobs a cache: over a budget (`blob_budget_gib` in `$SILT_HOME/storage.json`, 20 GiB by default), a copied or cloned blob the server has acknowledged may be evicted, least recently read first, and a read fetches it again. Building it (#362) met questions the record leaves open:
- **Acknowledged by whom.** A blob in neither `.held` nor `.deferred` isn't necessarily on a server: a small blob uploads with its deltas' push, which may not have happened yet, and a family in a Local only workspace never uploads at all. The same bytes can be named by families with different home servers.
- **Read when.** The store had no record of reads.
- **Which blobs.** Some readers fetch a missing blob from the server (checkout writes, revert, fork, resume, the file page's blob route). Others read the store and fail without it: artifacts, previews, thumbnails, attachments sent to an agent.
- **Held-back versions no Hand off sends.** A large file changed before Hand off leaves its older version in `.held`; Hand off sends only what current files name, and the sweep of unnamed blobs (#330) keeps every blob a delta names, so nothing ever drops it.

## Decision
- **Acknowledged is a fact noted per family.** The store's `acknowledged_blobs` (hash, family) records that a family's home server has a blob: once a push whose blobs went first is answered without error, once an upload after its deltas or a Hand off finishes, and once a fetch from the family's server stores it. A blob may be evicted only when every family whose deltas name it has noted it. Blobs stored before this have no such note and are kept until they're uploaded or fetched again.
- **Last read is the file's time.** A blob's file already has a time, which stores renew and sweeps compare. A read of a blob kept as a file now renews it too, unless it's within 10 minutes (`READ_TOUCH`), so the least recently used is the least recently written or read. Hooks reading without a daemon renew it alike (ADR 0018), and no read writes to the database. Only a machine's store does this: a server's never evicts.
- **What may be evicted.** Only blobs kept as files: rows (up to 4,000 bytes) and adopted files take no disk of their own to speak of, and aren't counted against the budget. Of those, only a blob every delta names as a binary file's content (`Content::Blob`), which its readers fetch again. Text bases (`TextBlob`), attachments, bundles, translated lines, page assets, and any blob whose hash is written out in a delta's text are kept, as for the sweep.
- **Never evicted, besides:** a blob waiting to upload (`.deferred`), held back (`.held`, but see below), refused by a server (`.refused`), shown on a file page now, a blob a checkout's write waits for (`parked_writes`), and one written or read in the last hour, as the sweep spares (`BLOB_GRACE`).
- **A held-back version no current file names** is evictable over the budget, as any other: a family whose threads' current files don't name a blob it holds back needs no acknowledgement of it, since no Hand off will send it. Its `.held` note goes with it, so the thread doesn't list it. A family not loaded keeps its own. No server has that version, so it's then gone as a not-kept one is.
- **Notes go with their blobs.** Eviction and the sweep drop a blob's `.held` note when they drop the blob, and the sweep drops a note whose blob is gone already (erased, or an adopted file that changed).
- **When.** Eviction runs right after the sweep of unnamed blobs, an hour after the daemon starts and every six hours after, reading `storage.json` each time. `silt daemon evict` runs it at once and says how much the blobs take of their budget. Like the sweep, it reads every family's deltas; if any can't be read, nothing goes.

## Consequences
- A machine's blobs settle under the budget with what the server has, and what's evicted comes back on the next read that needs it, from the family's home server.
- A family in a Local only workspace never evicts: nothing acknowledges its blobs. Nor does a store whose blobs all predate this record until they're uploaded or fetched again.
- A blob read in the last 10 minutes may count as read a little earlier than it was, which only changes the order within those minutes.
- Artifacts, previews and attachments aren't evicted. A later change can make their readers fetch from the server and then let them go.
- A storage page in the web UI showing the budget and its use is a separate piece of work, with mockups first.
