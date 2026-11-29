# 0147: Folders without git, through a git directory of Silt's own

- Status: accepted
- Date: 2026-11-28
- Amends: [ADR 0053](0053-projects-without-a-remote.md) (a folder without git is a project named by its folder)
- Builds on: [ADR 0002](0002-git-strategy.md), [ADR 0016](0016-untrusted-peer-content.md), [ADR 0018](0018-daemon-optional-capture.md), [ADR 0059](0059-chats-without-a-project.md)

## Context
Capture needs git all the way through: `create_thread` discovers the repository around the agent's folder, a checkout always has a `Repo`, and listing, ignores, content filters and file modes come from git. Outside a repository, `silt claude` refused to record and New thread offered nothing to start in. People also keep work in folders that aren't repositories: photos to rename, a Unity or Unreal project, notes, data.

Three ways were weighed (#335):
- `git init` in the folder. It's the simplest, but it leaves a `.git` the person didn't ask for, which their tools, editor and other version control then see.
- Capture without git: listing with the `ignore` crate and a checkout without a `Repo`. Every part that reads git would need a second path, for the same behaviour.
- A git directory kept by Silt, outside the folder, with `core.worktree` pointing at it. Git and gix treat it as any repository, so nothing else changes.

The person chose the last.

## Decision
**A folder that isn't in a git repository is recorded through a git directory of Silt's own.**
- It lives at `$SILT_HOME/folders/<name>-<digest>/`: the folder's own name, so a person can find it, and the first 16 bytes of the SHA-256 of its canonical path in hex. The digest keeps folders of the same name apart, keeps the name short and plain whatever the path holds (Windows' path limit, characters a file name can't hold), and is the same however the folder is reached, as the path is canonical first. A subfolder of the folder finds it by its ancestors, as git finds a `.git`.
- Its config has `core.worktree` set to the folder and `silt.folder` set to the same path. A directory whose `silt.folder` names another folder is never taken for this one, so a stray or colliding directory is ignored rather than trusted.
- Its first commit is the chats' (ADR 0059): the empty tree with a fixed author, date and message, on `main`. Its id is the same everywhere, so a thread of the folder resumes on another machine without fetching it, and its files are all untracked, recorded from disk as any untracked file.
- It's made in a temporary directory beside where it goes and renamed into place, so a half-made one is never found.
- The folder itself gets nothing: no `.git`, no `.silt`.

**What's left out is git's to say.**
- The directory's `info/exclude` starts with other version controls' directories (`.git`, `.hg`, `.svn`, `.jj`, `.bzr`, `.pijul`, `_darcs`, `CVS`, Fossil's checkout file), `node_modules`, `target`, `.venv`, `__pycache__`, `build`, `dist`, Unity's `Library` and `Temp`, and Unreal's `Intermediate`, `DerivedDataCache` and `Saved`. It's the person's to edit, and `silt claude` names it when it starts recording the folder.
- `.gitignore` files in the folder apply too, as do the person's global excludes.

**Such a folder is a project named by its folder (ADR 0053), worked in Local.**
- Its project is the folder's normalized path, as for a repository without a remote, and its threads stay on this machine as that project's do, until the person makes a server its home (Settings › Projects, or `PUT /api/projects/home`).
- Its threads work in the folder itself: a managed checkout of a commit that tracks nothing would hold none of its files. Worktree and a base branch are refused, and resume and fork continue in the folder, as with `--here`. Cloud needs a repository.
- `silt claude`, the web UI's New thread and Open folder, and resume all record such a folder the same way. Capture without a daemon makes the directory itself, from the same step (ADR 0018).
- Silt refuses the filesystem's root, the person's whole home folder, and any folder holding its own data dir.

**The innermost repository wins.** `Repo::discover` looks at the folder and each folder above it for one of Silt's git directories, stopping at the root of a repository git found around it:
- A repository made around a recorded folder, such as dotfiles in the home folder, leaves the folder recorded as it was, as a nested repository would.
- `git init` in the folder itself takes over. Silt writes the first commit's objects into the new repository, and nothing else: its refs and index stay the person's. The threads' project is the same folder path, so they stay where they were; the daemon moves the folder's checkouts onto the repository when it next looks for commits, and records the person's commits from then on as in any repository. Silt's git directory is kept, unused, so nothing recorded through it is lost.

**Another machine records the same folder its own way**, once the project's home is a server it shares. Resume finds no repository there, and the thread's project is the folder's path, so it makes that machine's own git directory for it, with the same first commit, and continues the thread in place.

## Consequences
- Every `Repo::discover` outside a repository's root looks at one directory per folder above it, a `stat` each. A git command run for such a folder is told `GIT_DIR` and `GIT_WORK_TREE`.
- The folder's files are all untracked, so a large one costs what a repository's untracked files cost; #221 warns when a scan takes in too much.
- Once the folder is a repository, Silt's default excludes no longer apply: the person's `.gitignore` decides, as in any repository.
- A folder moved or renamed is another folder, with a git directory of its own; the old one stays until removed.
- Paths still come only from the folder and git, never from a delta; a delta's paths go through `silt_checkout::is_writable` as anywhere (ADR 0016).
