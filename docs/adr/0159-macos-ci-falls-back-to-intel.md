# 0159: macOS CI falls back to Intel when arm64 has no runner

- Status: accepted
- Date: 2026-12-01
- Amends: [ADR 0139](0139-macos-and-windows-ci-advisory-at-first.md) (where macOS is checked)

## Context
`platforms.yml` checks macOS on `macos-15`, which is arm64. GitHub has been short of arm64 macOS runners: a job often waits about 25 minutes for one, and then GitHub cancels it with no steps run ("The job was not acquired by Runner of type hosted even after multiple attempts"). The pull request is left with a cancelled macOS check, which is neither a pass nor a failure.

Over the workflow's last 90 runs, about 4 macOS jobs in 5 that got a runner got it within 10 minutes, the rest within 20, and 17 jobs never got one.

What GitHub offers to deal with this:
- `timeout-minutes` counts from when a runner takes the job, so it can't bound the wait.
- The REST API cancels a whole run, not a job, and cancelling needs `actions: write`, which a fork's pull request doesn't get. This workflow runs fork pull requests without approval, so it may need no write permission (ADR 0139).
- A job that joins a concurrency group with `cancel-in-progress: true` cancels the job already in it, whether or not a runner has taken that job yet. This needs no token.
- `macos-13` is retired. `macos-15-intel` is GitHub's Intel macOS image, and its last.
- YAML anchors and aliases work in workflows, but merge keys don't.

## Decision
**arm64 first, Intel after 10 minutes.**
- `macOS (advisory)` runs on `macos-15` as before.
- `macOS arm64 runner (advisory)`, on Linux with `actions: read`, reads the run's jobs every 30 seconds. If a runner takes the arm64 job within 10 minutes of its queueing, it's done, and no Intel job runs. If not, or if GitHub drops the job first, it says so in a notice.
- `macOS Intel (advisory)` then runs the same steps on `macos-15-intel`, and its result is the run's macOS result. It joins the arm64 job's concurrency group, which cancels the waiting arm64 job.
- The steps are shared through a YAML anchor, so they're written once.

10 minutes covers most arm64 jobs that get a runner at all. A longer wait mostly delays the result, since the arm64 jobs that wait longer are often dropped anyway.

## Consequences
- Every macOS run ends with a pass or a failure from one runner or the other. When Intel ran, the arm64 check reads cancelled, at 10 minutes instead of 25, and the run's notice says why.
- If an arm64 runner takes the job just after the watcher gave up, the Intel job cancels it, and Intel's result stands.
- An Intel result can miss a failure only arm64 shows. arm64 is still tried first on every run.
- A pull request has one more check: the Linux job that waits, for up to 10 minutes. Like the others it's advisory, so `/claude merge` doesn't wait for it.
- When GitHub retires `macos-15-intel` (planned for August 2027), the fallback goes, or moves to another Intel label if GitHub offers one.
