# 0145: Budgets for large working trees, reported until they're met

- Status: accepted
- Date: 2026-11-28
- Amends: [ADR 0034](0034-performance-budgets.md) (the gate reports pending budgets)
- Builds on: [ADR 0037](0037-cloud-machine-budgets.md), [ADR 0126](0126-budgets-for-a-github-actions-runner.md), [ADR 0143](0143-capture-reads-files-off-the-core.md) (`capture.view_wait`, #347)

## Context
Opening a thread in a large folder, with git or without, is slow today, and the daemon copies what it finds (#311, #324, docs/research/large-working-trees.md). No budget measured any of it: `checkout.rescan` compares a 50,000-file checkout already recorded, of small text files only, and nothing timed a new thread, its memory, or what its capture adds to the data dir. A fix could land without showing what it gained, and a later change could undo it unseen.

Under ADR 0034 a pending budget isn't measured by the gate at all, only by `silt-bench report` when someone runs it. So a pending budget couldn't track anything from one pull request to the next.

## Decision
**Two fixtures**, generated with no randomness:
- **A large repository out of sync with git:** 20,000 tracked text files and 20 tracked binaries in one commit, then one tracked file in twenty modified and 2,000 untracked files, of them 10 binaries of 1 MiB, 4 binaries of 32 MiB, over the 8 MiB that ADR 0146 adopts above (added with #359), and 2 text files of 6 MiB (over the 5 MiB text limit). The commit is cached in `target/silt-bench`; each run clones it into `/tmp` and changes the clone.
- **A folder of large files in a repository with no commits**, what a folder without git costs today: 1,000 notes and four 256 MiB files made of a few bytes at each end around a hole, each file its own bytes. They take next to no disk, while reading them takes the time their size does. It's written for each run, as that takes no time, so nothing is cached.

`--trees large` makes them 1,000,000 files with 10,000 untracked, and 100,000 notes with sixteen 4 GiB files, for runs by hand. A run refuses to start without the folder's size free, plus 1 GiB, as today's capture copies what it reads.

**Four measures each**, through what people run, so they keep measuring as capture, watchers, sync and blob collection change underneath:
- **`start`:** the time `StartSession` takes to answer, as `silt claude` waits for it before starting the agent.
- **`memory`:** the daemon's peak memory (`VmHWM`), from its start through the thread's capture.
- **`disk`:** what the data dir gained (blocks allocated, logs left out), over the folder's size without `.git`, holes counted.
- **`view_wait`:** the longest wait for the thread list, asked for every 10 ms from before `StartSession` until the capture ends. It is `capture.view_wait`'s measure ([ADR 0143](0143-capture-reads-files-off-the-core.md), #347), one 2 GB file in a small repository, taken on a whole tree instead: that one is enforced with its fix, and these stay pending until the rest of the capture is off the way of views.

The capture ends when the daemon has used under a quarter of a core, and its data dir hasn't grown, for three half-seconds in a row. So it's measured to its end whether it happens before `StartSession` answers, as today, or after.

**The gate reports pending budgets.** `silt-bench check` measures the pending budgets along with the enforced ones and prints them, and never fails on them. Only enforced budgets fail it, and only they are measured again when over. A pending budget's numbers are then in every gate's output and, on a runner, in the job's summary.

**The limits are targets, not measurements.** All eight start pending, "until the stage 1 fixes of #324 land":

| Budget | Dev | Cloud | CI |
|---|---|---|---|
| `tree.repo.start`, `tree.folder.start` | < 500 ms | < 2 s | < 1.3 s |
| `tree.repo.memory`, `tree.folder.memory` | ≤ 256 MiB | ≤ 256 MiB | ≤ 256 MiB |
| `tree.repo.disk`, `tree.folder.disk` | ≤ 0.1× | ≤ 0.1× | ≤ 0.1× |
| `tree.repo.view_wait`, `tree.folder.view_wait` | < 100 ms | < 300 ms | < 300 ms |

The dev targets come from the design: the agent waits only for a listing, capture holds no file whole in memory, what git has or the folder has is held by reference, and views are answered during capture. The cloud and CI limits scale them as `checkout.rescan`'s are scaled (ADR 0037, ADR 0126), and the views' are `capture.view_wait`'s. Sizes aren't throughput, so they're the same on every machine.

**How one becomes enforced.** The pull request whose fix brings a measure within its dev target:
1. measures it on the development machine, a cloud session and a GitHub Actions runner, three runs each;
2. sets each machine's limit from what it measured, with the margin ADR 0037 and ADR 0126 use for that machine, and never looser than the target unless this table changes with a reason;
3. turns its status to `Enforced`, and records the numbers here.

A measure that's met before the others turns enforced alone.

## Baseline
On a cloud session's machine (4 cores, ext4), 2026-11-28, at `5bff6aee` with the gate's sizes, over three runs:

| Budget | Measured | Cloud limit |
|---|---|---|
| `tree.repo.start` | 19.5–23.7 s | < 2 s |
| `tree.repo.memory` | 210–221 MiB | ≤ 256 MiB |
| `tree.repo.disk` | 7.27× (203 MiB added for 27.9 MiB of files) | ≤ 0.1× |
| `tree.repo.view_wait` | 5.2–8.3 s | < 300 ms |
| `tree.folder.start` | 3.0–11.0 s | < 2 s |
| `tree.folder.memory` | 302 MiB | ≤ 256 MiB |
| `tree.folder.disk` | 1.04× (1.04 GiB added for 1 GiB) | ≤ 0.1× |
| `tree.folder.view_wait` | 0.83–2.5 s | < 300 ms |

The repository's disk includes the store's WAL, which isn't checkpointed while it's written (ADR 0034), and its small files, which each take a block. The folder's memory is about one of its large files, read whole.

## Consequences
- Each gate shows where the large-tree work stands, and a fix shows what it gained in its own pull request.
- The two scenarios add about 50 s to the gate on a cloud session's machine today. They get faster as the fixes land.
- The first run on a machine writes the repository's commit into `target/silt-bench`, about 30 MiB of files and their git objects.
- A run copies about 1 GiB into its scratch data dir while today's capture copies what it reads, and removes it when it ends.
