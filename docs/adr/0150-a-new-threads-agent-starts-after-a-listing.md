# 0150: A new thread's agent starts after a listing

- Status: accepted
- Date: 2026-11-28
- Amends: [ADR 0018](0018-daemon-optional-capture.md) (what a new thread's first scan reads), [ADR 0143](0143-capture-reads-files-off-the-core.md) (when it reads it)
- Builds on: [ADR 0146](0146-text-bases-binaries-by-reference-and-unrecorded-files.md)

## Context
A new thread imported `HEAD` and then scanned its checkout with no record of its files, so it read and hashed every one, the tenth thread in a clone as much as the first, and `StartSession`, and so the agent, waited for it (#333). Git's index already knows which tracked files match `HEAD`, and a folder Silt has seen has been read before.

## Decision
- **A per-folder stat cache** (`folder_files` in the store), shared by every thread whose checkout is that folder: path → size, mtime, ctime, inode, mode, and the BLAKE3 hash of the bytes or the git object they equal. Capture writes a row for each file it reads; the first scan, for each file it finds equal to `HEAD`. A row counts only while the stat matches and the mtime is more than 2 s before the stat was taken: git's racy rule, with the margin of the coarsest file times a filesystem keeps (FAT's).
- **The first scan starts from a listing.** A tracked file the folder's rows say holds `HEAD`'s object, or that `git status --porcelain=v2 -z --untracked-files=no --no-renames` doesn't name, is recorded as matching the import without being read. Its record has no hash until it's read (`DiskEntry.hash` is optional); a write over it checks the disk by size and mtime instead, as a scan would. Git is asked only when some tracked file isn't vouched for by the rows.
  - `git status` runs with `--no-optional-locks`, so it never writes the index under the person, and with Silt's hardened config: no fsmonitor hook runs (ADR 0016). Untracked files come from Silt's own listing, which walks them already.
  - Files marked `skip-worktree` or `assume-unchanged` are read, as git doesn't look at them.
- **A daemon starts the agent after the listing.** `create_thread` plans the scan (which files to read, what's gone) and answers. The files to read are read in later turns of the core, 1024 at a time, so the agent's hooks and other requests are answered between them.
- **PreToolUse reads ahead.** When Claude Code's `PreToolUse` names the file an Edit, Write, MultiEdit or NotebookEdit is about to change, and it's still to be read, it's read then, before the hook answers.
- **The race rule.** A file still to be read that's read with the stat it was listed with is the thread's base, by `Author::Import`, as before. One whose stat changed since the listing was changed during the scan, and is credited as any change found then is (the agent's tool, the person). Until `Content::Unrecorded` (ADR 0146), its earlier content isn't recorded at all, rather than recorded as a base it may not have been.
- **Without a daemon nothing changes but the listing:** a process recording on its own has no later turn to read in, so it reads the rest before the agent starts (ADR 0018).

## Consequences
- In the perf build on a cloud session's 4 cores, `StartSession` in ADR 0145's large repository (20,000 files, 5% modified, 2,000 untracked) answers in 0.47–0.49 s, from 15.4–16.5 s, and in its folder of sparse files in 18–25 ms, from 1.37 s. `tree.repo.start` and `tree.folder.start` are enforced from here. Most of what's left is importing `HEAD` and storing the records of the files found unchanged.
- A new family's first snapshot waits until its first capture has read its files, rather than holding the agent's start: for 20,000 files it held the core for 7.9 s, and now for 2.8 s after the agent started (#379). The files' states a snapshot stores go in on one blocking thread.
- A new thread in a clean clone reads only what differs from `HEAD`, plus untracked files, until #334 holds those by reference too. A later thread in the same folder doesn't ask git when nothing changed.
- A file recorded unread can't be recognised as moved until it's read, so moving one before that is a delete and a create.
- A thread's files can be read while its agent works. A daemon that stops before they're all read leaves the rest to the next whole scan, which credits what it finds to whoever the hooks say, not to the import.
- ACP agents start the same way, but their pending tool calls don't read ahead yet.
