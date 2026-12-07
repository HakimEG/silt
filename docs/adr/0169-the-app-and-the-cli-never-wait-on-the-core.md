# 0169: The app and the CLI never wait on the core

- Status: proposed
- Date: 2026-12-07
- Amends: [ADR 0128](0128-a-pages-views-go-ahead-of-an-agents-capture.md) (views answered from a published read model rather than between steps of the core's work)
- Builds on: [ADR 0127](0127-switching-threads-waits-for-nothing-else.md), [ADR 0143](0143-capture-reads-files-off-the-core.md), [ADR 0018](0018-daemon-optional-capture.md)

## Context
The daemon's core handles every event one at a time: the web UI's requests, `silt` commands, hooks, file changes, ACP agents' events and sync. ADR 0127, 0128 and 0143 took pieces of long work off it. ADR 0128 lets a page's views go ahead, but only where long work stops to answer them. Every new step has to remember to yield, and the steps that don't still block everything.

On Windows, a tool moved a cache of 75,000 files in a 137k-file folder thread (#579). The core spent over 40 minutes recording the move. Meanwhile:
- **`silt` commands hung.** Every command first asks `AgentHomes` and `DaemonBuild`, which aren't views.
- **The desktop app couldn't switch to that machine.** `silt open --no-browser` also asks `OpenWeb`, and serving `index.html` asks the core for `ThemeCss`.
- **The thread's page froze.** Its agent status (`Live`) isn't a view, and an agent's streamed words reach the page only through the core.
- **The agent couldn't go on.** Its permission requests and questions were parked until the core answered.

Some of the core's load is self-inflicted:
- An ACP agent's every tool result rescans its whole checkout: about 600 ms in that folder.
- Each new delta makes the thread page refetch everything, including `DiffStats` (about 500 ms there, a full diff of every changed file only to count lines).

#581 records a large change a chunk per turn, which fixes that case. It's still one more step that has to remember.

## Decision
**Nothing the app or the CLI needs waits on the core's work.** It's a property of how the daemon is built, held by a budget, not by each step remembering to yield.

1. **A front door off the core.** The connection tasks answer `Ping`, `AgentHomes`, `DaemonBuild`, `OpenWeb` and `ThemeCss` from state the core publishes, without queueing an event. Starting the app, switching machines and every `silt` command's handshake never wait.

2. **A read model the core publishes, for views to read off the core.**
   - **What's in it:** after each event, the core publishes an immutable read model (`watch` of an `Arc`). It holds the thread listing and statuses, each run's live state and streamed text, the inbox and queue counts, and the families' digests.
   - **Who reads it:** views that need only it are answered by the connection tasks; the store, a pool of readers in WAL, serves searches and history pages directly.
   - **Views that need a family's state** (diffs, a file at a version, history not yet stored) read a snapshot of it, published with the model. That needs the family's log and tree to be cheap to share: chunks of the log behind `Arc`s, and the tree and file maps as persistent structures, as file text already is (`SumTree`). Until a family is, its views stay on the core, as ADR 0128 has them.
   - **Freshness:** a view sees what the last finished event published, never part of one.

3. **Capture is an actor of its own per checkout.**
   - **What moves into it:** listing, reading, hashing, matching moves and coalescing rescans.
   - **What the core does:** only applies the batches it prepares, one bounded batch per event, as #581 does for a large change.
   - **Rescans coalesce:** at most one is in flight per checkout. A tool result's rescan asked for meanwhile is merged into it, and keeps its author (ADR 0018's shared step is unchanged for a process recording on its own).

4. **A budget for every event, enforced.**
   - **Measured:** the core times every event, as it logs slow ones today, and `Status` shows the longest hold since start.
   - **Enforced:** the perf tests run the capture fixtures and fail when any event holds the core past 100 ms in the perf build (300 ms on a cloud session or a runner, as `capture.view_wait` allows).
   - **Rule:** work that can't fit is chunked across events or done off the core.

5. **The page stops multiplying the core's load.** Refetches after the bus's events coalesce per thread. `DiffStats` is counted from the CRDT's edits, or kept per thread and frontier, rather than computed with a full diff each time.

Each step stands alone and lands as its own pull request, in this order. Step 1 removes the hangs from the CLI and from switching machines. Step 4 keeps new work honest.

## Consequences
- The app opens, switches machines and lists threads, and `silt` commands answer, however long the core's current event takes.
- A view can be one event behind. The bus's next event brings the page up to date, as ADR 0128 already accepts for views answered between steps.
- Permission requests, questions and streamed text still go through the core, since each changes state. The budget keeps them prompt.
- Persistent structures cost some memory and constant time on each edit. That's measured with step 2's own benchmarks before families move to them.
- A change that exceeds the budget fails the perf tests instead of reaching someone's machine.
