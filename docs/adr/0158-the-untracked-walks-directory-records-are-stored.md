# 0158: The untracked walk's directory records are stored

- Status: accepted
- Date: 2026-12-01
- Amends: [ADR 0034](0034-performance-budgets.md) (what the walk keeps, and for how long)
- Builds on: [ADR 0150](0150-a-new-threads-agent-starts-after-a-listing.md) (the per-folder stat cache)

## Context
A daemon compares each of its checkouts with the disk when it starts. The files' stats were already stored (`disk_files`, and `folder_files` per ADR 0150), so a restart read no unchanged file, but listing the worktree still read every directory and looked every untracked name up in the ignore rules: the untracked walk kept what each directory held in memory only. It also threw all of it away whenever the index's mtime changed, so any `git add`, commit or `git status` that refreshed the index meant a whole walk (#337).

Git's untracked cache and Mercurial's dirstate-v2 keep, per directory, its stat, whether all its children are recorded, and what the ignore rules were, so a warm `status` costs about one stat per directory.

## Decision
- **Each directory's record** holds what the walk found in it (the names that aren't ignored or tracked, and which are directories), with what it depends on:
  - the directory's stat: size, mtime, ctime, inode and mode, so a directory replaced, or one whose mtime was put back, is read again;
  - its `.gitignore`'s stat, which also decides whether the directories below it are read again;
  - a digest of the names git tracks in it, worked out from the index in one pass when the index changes. A `git add` reads again only the directory of what was added, and a commit, which rewrites the index with the same names, reads none;
  - a key of the rules from outside the worktree: `.git/info/exclude`, the user's excludes file and its path, `core.ignoreCase`, and in a sparse checkout the index, whose ignore files git reads there;
  - whether it is another repository, decided when it's read rather than by its parent, so a `git init` inside a directory is found.
- **The racy rule.** A record holds only if the directory's and its `.gitignore`'s mtimes were more than 2 s before it was read, git's rule with FAT's 2 s margin, as ADR 0150's rows. While a global rule file changed in the last 2 s, the key is one no later walk shares. A clock running ahead of the filesystem's only means directories are read again; one running behind by more than the filesystem's time resolution could keep a change made in the same tick unseen, as with git.
- **The records are stored** in `folder_dirs`, per folder and directory, as `silt-git` encodes them, shared by every thread at that folder. The daemon loads them before its first walk of a checkout, and after each walk stores the records it read again and forgets the directories it no longer reached. A record is only a claim about the disk: it's used only while everything it depends on still matches, and one that can't be decoded, or names a path outside its directory, is read again from the disk.
- **Without a daemon nothing changes**: a hook capturing on its own lists with `git ls-files`, as before, and neither reads nor writes the records (ADR 0018).
- **Watcher cursors come later.** Only macOS's FSEvents keeps history for an unprivileged process (event id and volume UUID, `sinceWhen`), which needs FSEvents code of our own in `silt-os`; it's a separate change, tested on macOS. Windows' USN journal needs Administrators and Linux has nothing, so there a restart stays the stat walk this makes cheap.

## Consequences
- A daemon restart on an unchanged tree costs a stat of each directory and its `.gitignore`, and of each file, which nothing but a watcher's cursor or git's fsmonitor can avoid: no `readdir`, and no ignore lookups.
- Measured in the perf build on a cloud session's 4 cores, on ADR 0145's large repository (20,000 tracked files, 5% modified, 2,000 untracked, in about 230 directories), restarted on the unchanged tree and then given the agent's first Bash call, which compares the checkout: the walk reads about 5 directories rather than all of them (`getdents64` calls 1,432 → 978, `openat` 1,141 → 890, of which about 968 and 880 are the daemon's own start), while the files' stats stay about 23,700. The time to that first comparison, now `tree.repo.restart`, goes from 231–237 ms to 205–215 ms, and in the folder of sparse files, `tree.folder.restart`, from 54–62 ms to 45–55 ms: at this size stat'ing the files is most of it. Both budgets are new and enforced, with `tree.*.start`'s limits: < 500 ms here, < 2 s on a cloud session, < 1.3 s on a runner. The bench measures the second restart, as the first finds the tree as capture left it.
- A directory written to in the last 2 s is read on every walk until it settles, as before.
- The store keeps a row per directory of each folder a daemon has walked, a few hundred bytes plus its untracked names.
