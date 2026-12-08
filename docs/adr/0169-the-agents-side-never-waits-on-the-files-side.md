# 0169: The agent's side never waits on the files' side

- Status: accepted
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
  - the store, and the log service that appends to it in small transactions;
  - the bus, and the front door of step 1.

A request goes to the side that owns what it names. One that needs both in order, such as starting an agent (checked by the agent's side, its checkout made by the files' side, then started by the agent's side), is carried from one to the other by the task that took it off its connection: that task waits for each in turn, so neither side waits for the other.

### How the two share a family
- **Two in-memory copies, one log.** Each side holds its own copy of a family. It applies its own deltas at once, and the other side's at the start of its next turn, as two machines' copies do.
- **Each actor has one writing side.** An actor's deltas must form one chain: the graph refuses a delta that doesn't descend from its actor's previous one (`CausalGraph::validate`), and version vectors rely on it. So the two sides can't write as one actor. The log already keeps them apart:
  - the agent's side writes as the thread's actor: the conversation, turn marks, the lease, forks, merges, merge requests, comments and page data;
  - the files' side writes as each checkout's actor and its files' actors, as checkouts always have, and as one more actor per thread for what it learns that is no checkout's tree: git's commits, bundles and rewrites, and a tree imported later. That actor is derived from the machine's own, as the thread's is, not from the thread's, which anyone who reads the thread knows and could claim it from (ADR 0016).

  Each copy takes its lamports from its own graph; ids differ by actor, so no clock is shared. A process recording on its own (ADR 0018) uses the same actors with one copy.
- **One append path, and the store's order is the order.** A log service shared by both sides is the only thing that appends deltas. It writes one transaction at a time, bounded by size, and hands each side at the start of its turn what anyone else committed since. A delta so reaches the other side only once its transaction is committed. The other side then always holds a delta's parents, and the store's order stays the one a reload, a push and every other machine take the deltas in. The service also notices what another process stored, and hands it to both sides.
- **Each side has its own lock for its turn.** A hook recording in its own process (ADR 0018) writes as the same actors as the daemon, so it mustn't write between a side's catching up and its storing: a lock held for each transaction alone wouldn't do. The agent's side holds the capture lock for each of its turns, as the daemon always has; the files' side holds a lock of its own for each of its; another process takes both, without holding one while it waits for the other. So neither side waits for the other's turn, and a hook waits for no longer than the longer of the two.
- **The agent's copy is in the store's order, and the files' side commits between its turns.** A snapshot covers the first deltas of a log as the store has them, and a push sends from a position in it, so whoever takes snapshots and pushes must hold the log in exactly that order. That is the agent's side: it holds the log's order for each of its turns, which are short, and the files' side's transactions wait for the one in progress to end. The agent's side never waits for a transaction of the files' side: those are bounded by size, and it takes the order between two of them. The files' copy may hold the two sides' deltas in another order, as another machine's would; it converges, and nothing reads positions from it.
- **A side that commits gives the other a turn.** Each side takes in what the other committed at the start of its turn, and a side with nothing to do takes none. So the log service sends every other side a turn after a commit, once until it has taken it: a change the files' side records by itself, a watcher's or a browser's edit, reaches pages and sync at once rather than at the agent's side's next tick.
- **What the agent's side hears from a server, and both need, is kept where both read it:** who a thread is shared with, which says whose edits the files' side takes. What it stores, such as an org's policy, the other side reads again.
- **Where a turn ended is the agent's side's to say.** A turn's end is a place in the log, and the files' copy may hold the log in another order. What the files' side reads of a family is by version, which is the same in either copy. When it needs a turn's end, to revert to one or to fork at one, it asks the agent's side, which loads the family first if it had let go of it. A turn's diff and `silt blame` are answered by the agent's side. Notes on commits still count turns on the files' side (#596).
- **A log replaced in the store is read again by the other side.** Purging a thread rewrites its family's log. The side that did it holds the family as it is now; the log service refuses the other side's appends to that family until it has read it again, at the start of its next turn.
- **Both copies are whole, for now.** The agent's side takes the snapshots and the digests and serves the files' views until step 6 moves them, so its copy keeps the files' texts. A copy without them (ADR 0078's, as the server holds) comes once the files' side takes snapshots from a copy re-read in the store's order; until then a family with a checkout here costs its memory twice.
- **Applying is cheap; producing is slow.** The slow part of a file change is the disk: listing, reading, hashing, comparing. That stays on the files' side. The agent's side only applies the deltas that come of it, a batch per turn, so 75,000 moves reach the thread's history without holding its conversation.
- **The files' side works from a queue per checkout,** a step per turn of its loop, in the order things were asked or noticed:
  - a scan asked for when a tool or a turn ended, **its author fixed when asked** (as #581 does for a large change);
  - a watcher's change, credited by when it was noticed, from what the agent's side publishes at the end of each of its turns: each session's open tool, and the tool and the turn it last closed and when;
  - a file read ahead of an edit. Only a thread's first scan has files whose content before the edit isn't recorded yet. While one runs, the agent's side copies the file as it is, with its stat, on a blocking thread straight away, and queues that copy; the files' side records from the copy whenever it gets to the file, in an earlier scan still queued too. So the edit is still an edit, and a change before it still its own, when both are recorded late;
  - git's state at a tool's start and end, which then comes after that tool's scan, as it must;
  - other machines' deltas to write to disk;
  - a flush, answered once everything queued before it is recorded.
- **Sync stays on the agent's side,** which holds the log in the store's order: it pushes and pulls, so another machine follows the conversation, and this one another's, without waiting for files. What's pulled reaches the files' side as any of the agent's side's deltas do, and the files' side writes it to the checkouts.
- **What isn't in the log** (threads' and checkouts' rows, clones, workspaces' settings) is read again from the store by a side when the other has written it: the store counts those writes, each once its row is there. Counted as it began, a write was read too early by the other side, which then never heard of the checkout.
- **Each side publishes what the other reads before it answers anyone,** and the agent's side as soon as it has loaded: whoever hears an answer may act on it at once, and the other side would decide by what it was told a turn ago. The agent's side tells of every session not ended, one it found in the store as it started included.
- **A write that breaks its actor's chain starts the recovery.** A machine restored from a backup writes with ids its server already has under other deltas (ADR 0009). It found that out on a push; now also when a local write is refused after a pull came first, at most once a minute for a family. The log refuses it where the writing side's copy holds what was pulled, and the store where it doesn't yet, as the agent's side pulled while the files' side wrote: the store then holds another delta under the same id.

### What waits, and for how long
Who made a change and which turn it belongs to follow from the order the log took things in: a turn's changes are those its next prompt's mark comes after. Three rules keep that:
- **A hook's answer waits for its own scan,** as it always has, and its mark is recorded after it. The agent's side doesn't wait: it sets the answer aside until the files' side is done. A hook that stops waiting is left to itself, as today. A tool's end also asks whether git rewrote the worktree during it, and a session's end asks for a last scan of its checkout: each is answered once the files' side has recorded that, as whoever hears the answer may read the diff or change the checkout next. If the files' side ends by itself, the daemon stops with it rather than answer for half of itself.
- **A prompt's mark waits for the scans already asked for, for at most 2 s,** then goes ahead. A rescan of a 137k-file folder takes about 0.6 s, so ordinary turns keep their boundaries. Past that, the last turn's late changes show under the new turn, and the Changes tab says the files are behind. That holds for a prompt a hook reports and for one sent from the app or another machine. A prompt Silt sends by itself as a turn ends, from the thread's queue, goes at once. The same bound lets a thread's first prompt be marked before its first scan is recorded. What that scan imports is where the thread starts, not a change of its first turn: a prompt's version holds, with its mark, the imports recorded before anything changed a file of the thread. So does a turn's end, which reverting goes back to: it removes what wasn't there then, and those files were.
- **What needs the files recorded waits for them, and says so.** Handing a thread to another machine, forking it, pulling, opening or merging a merge request, and reverting all flush the thread's queue first, while showing how many files are left.

Nothing else on the agent's side waits.

### What the page shows
The Changes tab says when the files' side is behind and by how many files ("Recording 12,400 files. The changes here are those recorded so far."). It updates as chunks land. When something asked of the thread's checkout has waited more than a second with no count to give yet, as during a long listing, it says it is looking for changes. Everything else on the thread's page goes on as usual.

### In order, each its own pull request
1. **The front door off the core.** Answer `Ping`, `AgentHomes`, `DaemonBuild`, `RestartWhenIdle`, `OpenWeb` and `ThemeCss` without queueing behind the core. That alone ends the hangs of `silt` commands and of switching machines.
2. **A boundary in the code, with one loop still.** The files' side's entry points are named, and the agent's side's modules call only those; a test fails when one reaches past them.
3. **Scans become queued work, with one loop still:** the queue per checkout, authors fixed when asked, the hook's answer set aside, and the files' side's own actor. A daemon does what's queued right after the event that asked, so nothing is behind yet. This is where the order changes, so it lands, and is tested, by itself.
4. **The log service:** one append path, and each side handed what the other committed.
5. **The files' side as its own loop,** on its own thread, with its own copy of each family. The entry points of step 2 become messages, the sessions' state is published for the watcher's changes, and the prompt's bound starts to matter. `SILT_TWO_SIDES=0` keeps a daemon on one loop while this is new.
6. **The Changes tab's whole-thread views move to the files' side**: the diff and its files' counts, which a page asks for again with every delta, and a file at a version. The counts are kept until a delta other than an agent's line lands. The page says when files are behind, answered by the agent's side from what the files' side last published. A turn's diff stays with the agent's side.
7. **A budget per event on each side, enforced by the perf tests:** 100 ms in the perf build, 300 ms on a cloud session or a runner, as `capture.view_wait` allows. The daemon keeps each side's longest event and says it when asked, without a turn of either side. `silt-bench` reads it after a command has moved 9,000 of a checkout's 20k files: `daemon.agent_event` and `daemon.files_event`. Both start pending: the turn that ends a large change records every moved file at once, and the agent's side takes that in one turn (#599).

## Consequences
- The agent's thread, its permissions and questions, switching machines and `silt` commands stay responsive whatever the files' side is doing. A slow disk shows as a Changes tab that's behind and says so.
- A family with a checkout here is in memory twice, whole for now: 260 MiB against 216 MiB on the large repository `silt-bench` starts a thread in, where a page's view then waits 145 ms rather than 430 ms. A copy without the files' texts for the agent's side follows (#593).
- The files' side's transactions wait for the agent's side's turn in progress to end. That turn is short, and step 7's budget holds it to that.
- A thread's log gets one more actor on each machine, for the files' side's git facts. Earlier deltas keep theirs.
- Some actions wait on the files' side by design (handoff, fork, merge requests, revert): they need the files.
- A thread's history may show a turn's file summary later than its messages. When the files' side is more than 2 s behind at a prompt, the last turn's late changes count to the new turn, in its diff and for a fork or a revert at that turn.
- Another machine's deltas wait for the files' side to apply them, so they can arrive late while a large change is recorded, until step 7 bounds its events.
- A process recording on its own (ADR 0018) still runs both in one process, one after the other, as it has nothing to answer meanwhile.
- More moving parts: two loops, messages between them and a log service. Tests drive each side's events, as `first_scan` and `large_change` already do with one, and check over interleavings of the two sides' commits that both copies and a reload from the store agree.
- Other long work on the agent's side isn't files and isn't moved by this: a server asked inside an event, a snapshot encoded, the store vacuumed. Step 7's budget names what is left.
