# 0169: The agent's side never waits on the files' side

- Status: proposed
- Date: 2026-12-07
- Amends: [ADR 0128](0128-a-pages-views-go-ahead-of-an-agents-capture.md) (one core for everything, its views answered between steps)
- Builds on: [ADR 0018](0018-daemon-optional-capture.md), [ADR 0127](0127-switching-threads-waits-for-nothing-else.md), [ADR 0143](0143-capture-reads-files-off-the-core.md)

## Context
The daemon's core handles every event one at a time: the web UI's requests, `silt` commands, hooks, file changes, ACP agents' events and sync. ADR 0127, 0128 and 0143 took pieces of long work off it. ADR 0128 lets a page's views go ahead, but only where long work stops to answer them.

On Windows, an agent moved a cache of 75,000 files in a 137k-file folder thread (#579). The rescan after its tool ended held the core for 51 minutes (one `Acp` event of 3,052,899 ms). For all of it:
- the agent's thread showed nothing new;
- its permission requests and questions were parked;
- `silt` commands hung;
- the desktop app couldn't switch to that machine.

Only the thread's files were being worked on. Everything else waited because it shares the core with them.

#581 records a large change a chunk per turn, and other steps can be made shorter. But as long as the conversation and the files share one core, anything slow on the files' side, such as listing a large folder on NTFS, a burst of writes, or a merge request's checkout, stops the agent's thread too.

## Decision
**The daemon is split in two: the agent's side and the files' side.** Each runs its own event loop. Talking to an agent, following its thread, switching machines and running `silt` commands never wait on files. When the files' side is behind, only what shows files is: the Changes tab, diffs and merge requests.

### What each side owns
- **The agent's side:**
  - threads, sessions, transcripts and ACP runs, including permissions, questions and streamed text;
  - hooks' turn and tool marks;
  - the queue, asks, inbox, memory and plugins;
  - the app's and the CLI's front door: `OpenWeb`, `AgentHomes`, `DaemonBuild`, `ThemeCss`, status;
  - the history and the conversation's views.
- **The files' side:**
  - watchers and checkouts with their bridges;
  - capture: listing, reading, hashing, moves, large changes a chunk at a time;
  - disk writes (`perform`) and propagation between a family's checkouts;
  - the Changes tab's views: diffs, `DiffStats`, a file at a version, commits;
  - git's side of a thread.
- **Shared services, kept short:**
  - the store, its writes in small transactions;
  - sync;
  - the lamport clock;
  - the bus.

### How the two share a family
- **Two in-memory copies, one log.** Each side holds its own copy of a family. It applies its own deltas at once, and the other side's as they arrive in-process, as two machines' copies do. A delta's id is `(actor, lamport)`, not a per-actor chain, so both sides write as the machine's one actor. A shared lamport counter keeps their ids distinct. Concurrent deltas from the two sides merge as any concurrent edits do.
- **Applying is cheap; producing is slow.** The slow part of a file change is the disk: listing, reading, hashing. That stays on the files' side. The agent's side only applies the deltas that come of it, a chunk per turn, so 75,000 moves reach the thread's history without holding its conversation.
- **Who made a change crosses as a fact.** The agent's side publishes when each run's tools opened and closed. The files' side credits a change by when it was noticed, or by the author fixed when a tool's end asked for a rescan (as #581 does).
- **A tool's end asks; it doesn't wait.** The rescan after a tool or a turn ended is a message to the files' side, merged with any already in flight for that checkout.
- **Reading ahead of an edit doesn't wait on a queue.** A file a tool is about to edit is read on a blocking thread straight away, and its content handed to the files' side as the base to record, so the edit is still an edit when the files' side is behind.
- **What needs the files recorded waits for them, and says so.** Handing a thread to another machine, forking it, opening or merging a merge request, and reverting all wait for the files' side to catch up on that thread, while showing how many files are left.
- **The store isn't held long by either side.** SQLite has one writer at a time. The files' side writes in batches bounded by time as well as size, so the agent's side's writes get in between.

### What the page shows
The Changes tab says when the files' side is behind and by how many files ("Recording 12,400 files…"). It updates as chunks land. Everything else on the thread's page goes on as usual.

### In order, each its own pull request
1. **The front door off the core.** Answer `Ping`, `AgentHomes`, `DaemonBuild`, `OpenWeb` and `ThemeCss` without queueing behind the core. That alone ends the hangs of `silt` commands and of switching machines.
2. **The shared lamport clock and a store writer** that keeps transactions short, with both sides' writes going through it.
3. **The files' side as its own loop.** It takes checkouts, watchers, bridges, capture and disk writes, with its own copy of each family. Deltas, tool marks and rescan requests cross between the sides as messages.
4. **The Changes tab's views move to the files' side**, with the "behind" state on the page.
5. **A budget per event on each side, enforced by the perf tests:** 100 ms in the perf build, 300 ms on a cloud session or a runner, as `capture.view_wait` allows.

## Consequences
- The agent's thread, its permissions and questions, switching machines and `silt` commands stay responsive whatever the files' side is doing. A slow disk shows as a Changes tab that's behind and says so.
- Each held family is in memory twice. The agent's copy doesn't need file contents, only the tree and the conversation, so a copy that leaves them unmaterialized is the first thing to measure in step 3.
- Some actions wait on the files' side by design (handoff, fork, merge requests, revert): they need the files.
- A thread's history may show a turn's file summary later than its messages.
- A process recording on its own (ADR 0018) still runs both in one process, one after the other, as it has nothing to answer meanwhile.
- More moving parts: two loops, messages between them and a shared clock. Tests drive each side's events, as `first_scan` and `large_change` already do with one.
