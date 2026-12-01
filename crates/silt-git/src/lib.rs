//! Reads repositories with gix and runs the `git` CLI for writes and for the
//! cases gix doesn't cover, so behaviour matches the user's own git (ADR 0002).

mod bundle;
mod checkout;
pub mod conventions;
mod filters;
mod folder;
mod moves;
mod notes;
mod remote;
mod untracked;
mod watching;

use std::cell::Cell;
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use gix::bstr::ByteSlice;
use silt_types::GitOid;

pub use checkout::ManagedCheckout;
pub use filters::Filters;
pub use folder::{folder_git_dir, folders_dir, is_recorded_folder};
pub use moves::{BadGitState, GitState};
pub use notes::{BlamedLine, NOTES_REF, changed_lines};
pub use remote::{is_folder_project, normalize_remote};
pub use watching::WatchRulesStamp;

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("{path} is not inside a git repository")]
    NotARepository { path: PathBuf },
    #[error("git operation failed")]
    Gix(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("`git {args}` failed: {stderr}")]
    Command { args: String, stderr: String },
    #[error("could not run git")]
    Spawn(#[from] std::io::Error),
    #[error("{} can't be recorded without git: {why}", path.display())]
    FolderRefused { path: PathBuf, why: &'static str },
    #[error("{} has no git of its own, so its threads work in the folder itself", path.display())]
    FolderOnly { path: PathBuf },
    #[error("{} is a checkout Silt made, so its threads' checkouts are made in the clone it came from", path.display())]
    InManagedCheckout { path: PathBuf },
}

impl GitError {
    fn gix(error: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Gix(Box::new(error))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileMode {
    Regular,
    Executable,
    Symlink,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeFile {
    pub path: String,
    pub oid: GitOid,
    pub mode: FileMode,
}

pub struct Repo {
    root: PathBuf,
    repo: gix::Repository,
    /// Whether this is a folder without git, recorded through a git
    /// directory of Silt's own (ADR 0147).
    folder: bool,
    /// Whether filtering needs the git CLI, as of when `.git/info/attributes`
    /// was last modified then.
    needs_git_cli_filters: Cell<Option<(bool, Option<std::time::SystemTime>)>>,
    /// What each directory of the worktree held when it was last walked,
    /// once [`Repo::keep_walks`] asks for it.
    untracked: std::cell::RefCell<Option<untracked::Cache>>,
    /// The attribute lookup [`Repo::filters`] starts from, as of the
    /// attributes and index it was built from. Building it reads the whole
    /// index, so building it per file made a rescan quadratic.
    filter_stack: std::cell::RefCell<Option<(FilterKey, gix::worktree::Stack)>>,
}

/// When `.git/info/attributes` and the index were last modified, and the
/// index's size.
type FilterKey = (Option<std::time::SystemTime>, Option<(std::time::SystemTime, u64)>);

/// What a [`Repo`] keeps of its walks of the worktree, to move to another,
/// and to store for the next process (ADR 0158).
#[derive(Debug, Default)]
pub struct Walks(Option<untracked::Cache>);

pub use untracked::WalkChanges;

impl Walks {
    /// Whether they're kept and haven't been given what was stored yet.
    pub fn wants_stored(&self) -> bool {
        self.0.as_ref().is_some_and(untracked::Cache::wants_stored)
    }

    /// Takes on what an earlier process stored of the walks of this
    /// worktree, by directory, as [`Walks::take_changes`] gave them. Each
    /// is checked against the disk before it's used, and those that can't
    /// be read are forgotten.
    pub fn take_stored(&mut self, stored: impl IntoIterator<Item = (String, Vec<u8>)>) {
        if let Some(cache) = &mut self.0 {
            cache.take_stored(stored);
        }
    }

    /// What changed since this was last asked, to store: each directory's
    /// record, or `None` for one to forget.
    pub fn take_changes(&mut self) -> WalkChanges {
        self.0.as_mut().map(untracked::Cache::take_changes).unwrap_or_default()
    }
}

/// Now, in nanoseconds since the epoch, as file modification times are.
fn now_ns() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_nanos()).unwrap_or(i64::MAX))
}

impl Repo {
    /// The repository containing `path`, which must have a worktree, or the
    /// folder without git containing it that Silt records, as
    /// [`Repo::discover_in`] finds them in [`folders_dir`].
    pub fn discover(path: &Path) -> Result<Self, GitError> {
        Self::discover_in(path, &folders_dir())
    }

    /// The repository containing `path`, or the folder without git
    /// containing it whose git directory is in `folders`. The innermost
    /// wins, as with nested repositories: a repository made around a
    /// recorded folder leaves it recorded as it was, while one made in the
    /// folder itself takes over from its git directory.
    pub fn discover_in(path: &Path, folders: &Path) -> Result<Self, GitError> {
        let not_a_repo = || GitError::NotARepository { path: path.to_owned() };
        let found = gix::discover(path).ok().and_then(|repo| {
            let root = repo.workdir()?.to_owned();
            Some((silt_os::canonicalize(&root).unwrap_or(root), repo))
        });
        let at = silt_os::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        for folder in at.ancestors() {
            if found.as_ref().is_some_and(|(root, _)| root == folder) {
                break;
            }
            if let Some(repo) = Self::open_folder(&folder_git_dir(folders, folder), folder) {
                return Ok(repo);
            }
        }
        let (root, repo) = found.ok_or_else(not_a_repo)?;
        let repo = Self::new(root, repo, false);
        repo.take_over_folder(folders);
        Ok(repo)
    }

    fn new(root: PathBuf, repo: gix::Repository, folder: bool) -> Self {
        Self {
            root,
            repo,
            folder,
            needs_git_cli_filters: Cell::new(None),
            untracked: std::cell::RefCell::default(),
            filter_stack: std::cell::RefCell::default(),
        }
    }

    /// What git needs to find a folder's git directory, which isn't in it.
    fn location(&self) -> Vec<(String, String)> {
        if !self.folder {
            return Vec::new();
        }
        vec![
            ("GIT_DIR".to_owned(), self.repo.git_dir().to_string_lossy().into_owned()),
            ("GIT_WORK_TREE".to_owned(), self.root.to_string_lossy().into_owned()),
        ]
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn git_dir(&self) -> &Path {
        self.repo.git_dir()
    }

    /// The commit HEAD points at, or `None` in a repository without commits.
    pub fn head_commit(&self) -> Result<Option<GitOid>, GitError> {
        match self.repo.head_id() {
            Ok(id) => Ok(Some(oid(id.detach()))),
            Err(_) if self.repo.head().map_err(GitError::gix)?.is_unborn() => Ok(None),
            Err(error) => Err(GitError::gix(error)),
        }
    }

    /// The commit HEAD was at `time_ms`: from the reflog, else the newest
    /// commit HEAD has from before then, else HEAD's own (ADR 0043).
    pub fn commit_at(&self, time_ms: i64) -> Result<Option<GitOid>, GitError> {
        let seconds = time_ms.div_euclid(1000);
        let reflog = self.git(&["reflog", "show", "--date=unix", "--format=%H %gd", "HEAD"], None).unwrap_or_default();
        let from_reflog = String::from_utf8_lossy(&reflog).lines().find_map(|line| {
            let (commit, selector) = line.split_once(' ')?;
            let when: i64 = selector.strip_prefix("HEAD@{")?.strip_suffix('}')?.parse().ok()?;
            (when <= seconds).then(|| commit.parse().ok()).flatten()
        });
        if from_reflog.is_some() {
            return Ok(from_reflog);
        }
        let before = format!("--before={seconds}");
        // git reads a date of 0 as none at all, and so as now.
        let older =
            if seconds > 0 { self.git(&["rev-list", "-1", &before, "HEAD"], None).unwrap_or_default() } else { Vec::new() };
        match String::from_utf8_lossy(&older).trim().parse() {
            Ok(commit) => Ok(Some(commit)),
            Err(_) => self.head_commit(),
        }
    }

    /// When what `head_commit` reads last changed: `HEAD`, the branch it
    /// names and the packed refs. Unchanged, HEAD is the same commit, which
    /// a few `stat`s tell more cheaply than resolving it.
    pub fn head_stamp(&self) -> HeadStamp {
        let modified = |path: &Path| std::fs::symlink_metadata(path).and_then(|metadata| metadata.modified()).ok();
        let head = self.repo.git_dir().join("HEAD");
        let branch = std::fs::read_to_string(&head).ok().and_then(|text| {
            let name = text.trim().strip_prefix("ref: ")?.to_owned();
            modified(&self.repo.common_dir().join(name))
        });
        HeadStamp([modified(&head), branch, modified(&self.repo.common_dir().join("packed-refs"))])
    }

    pub fn head_branch(&self) -> Result<Option<String>, GitError> {
        let name = self.repo.head_name().map_err(GitError::gix)?;
        Ok(name.map(|name| name.shorten().to_str_lossy().into_owned()))
    }

    /// Local branches, then remote-tracking ones such as `origin/main`, by
    /// their short names.
    pub fn branches(&self) -> Result<Vec<String>, GitError> {
        let references = self.repo.references().map_err(GitError::gix)?;
        let mut local = Vec::new();
        let mut remote = Vec::new();
        for reference in references.local_branches().map_err(GitError::gix)?.flatten() {
            local.push(reference.name().shorten().to_str_lossy().into_owned());
        }
        for reference in references.remote_branches().map_err(GitError::gix)?.flatten() {
            let name = reference.name().shorten().to_str_lossy().into_owned();
            if !name.ends_with("/HEAD") {
                remote.push(name);
            }
        }
        local.sort();
        remote.sort();
        local.extend(remote);
        Ok(local)
    }

    /// The commit `rev` (a branch, tag or commit id) names, if any.
    pub fn commit_of(&self, rev: &str) -> Result<Option<GitOid>, GitError> {
        if rev.starts_with('-') {
            return Ok(None);
        }
        let Ok(out) = self.git(&["rev-parse", "--verify", "--quiet", &format!("{rev}^{{commit}}")], None) else {
            return Ok(None);
        };
        Ok(String::from_utf8_lossy(&out).trim().parse().ok())
    }

    /// Whether executable bits on disk mean anything here; git turns this
    /// off where the filesystem can't keep them (WSL's `/mnt/c`).
    pub fn tracks_file_mode(&self) -> bool {
        self.repo.config_snapshot().boolean("core.fileMode").unwrap_or(true)
    }

    /// Whether the filesystem folds case, so `a` and `A` are one file; git
    /// finds out when it makes the repository.
    pub fn ignores_case(&self) -> bool {
        self.repo.config_snapshot().boolean("core.ignoreCase").unwrap_or(false)
    }

    /// The URL as configured, before `insteadOf` rewrites: it names the
    /// project the same way on every machine, and a copy of it into another
    /// repository keeps following the user's rewrites.
    pub fn remote_url(&self, name: &str) -> Result<Option<String>, GitError> {
        Ok(self.repo.config_snapshot().string_by("remote", Some(name.into()), "url").map(|url| url.to_str_lossy().into_owned()))
    }

    /// The project this repository belongs to (ADR 0053): its origin, as
    /// [`normalize_remote`] reduces it, or without one its own folder, as a
    /// clone of it names it by its origin. A managed checkout's is its
    /// source's.
    pub fn project(&self) -> Result<String, GitError> {
        if self.is_chat() {
            return Ok(silt_types::CHATS.to_owned());
        }
        if let Some(memory) = self.memory_project() {
            return Ok(memory);
        }
        if let Some(origin) = self.remote_url("origin")? {
            return Ok(normalize_remote(&origin));
        }
        let source_git_dir = checkout::managed_source_git_dir(&self.common_dir());
        let folder = match source_git_dir.as_deref().and_then(Path::parent) {
            Some(source) => source.to_owned(),
            None => self.root.clone(),
        };
        Ok(normalize_remote(&folder.to_string_lossy()))
    }

    /// Whether this is a chat's own repository (ADR 0059): its local config
    /// names [`silt_types::CHATS`] as its project.
    pub fn is_chat(&self) -> bool {
        self.repo.config_snapshot().string(CHAT_KEY).is_some_and(|project| project.as_slice() == silt_types::CHATS.as_bytes())
    }

    /// The memory project a folder of a person's memory is marked with
    /// (ADR 0137), from its local config, which no delta ever writes.
    pub fn memory_project(&self) -> Option<String> {
        let project = self.repo.config_snapshot().string(CHAT_KEY)?.to_string();
        silt_types::is_memory(&project).then_some(project)
    }

    /// Makes the folder `path` of a person's memory a repository of the
    /// memory project `project` (ADR 0137), with the same first commit as a
    /// chat's, so every machine has it. What the folder holds is left.
    pub fn init_memory(path: &Path, project: &str) -> Result<Self, GitError> {
        if !silt_types::is_memory(project) {
            return Err(GitError::Command { args: "init".into(), stderr: format!("{project} isn't a memory project") });
        }
        std::fs::create_dir_all(path)?;
        run_git(path, &["init", "--quiet", "--initial-branch=main"], None)?;
        run_git(path, &["config", CHAT_KEY, project], None)?;
        let commit = chat_root(path)?;
        run_git(path, &["update-ref", "refs/heads/main", &commit.to_string()], None)?;
        Self::discover(path)
    }

    /// Makes `path` a chat's repository (ADR 0059): marked as one, with
    /// [`chat_root`]'s commit on `main`, the same commit on every machine,
    /// so a chat resumes anywhere without fetching it.
    pub fn init_chat(path: &Path) -> Result<Self, GitError> {
        std::fs::create_dir_all(path)?;
        run_git(path, &["init", "--quiet", "--initial-branch=main"], None)?;
        run_git(path, &["config", CHAT_KEY, silt_types::CHATS], None)?;
        let commit = chat_root(path)?;
        run_git(path, &["update-ref", "refs/heads/main", &commit.to_string()], None)?;
        Self::discover(path)
    }

    /// The workspace a chat was started in (ADR 0065), from its local
    /// config, which no delta ever writes.
    pub fn chat_workspace(&self) -> Option<String> {
        self.repo.config_snapshot().string(WORKSPACE_KEY).map(|id| id.to_string())
    }

    pub fn set_chat_workspace(&self, workspace: &str) -> Result<(), GitError> {
        self.git(&["config", WORKSPACE_KEY, workspace], None)?;
        Ok(())
    }

    /// Makes a chat's repository an ordinary one, a project named by its
    /// folder (ADR 0053).
    pub fn leave_chats(&self) -> Result<(), GitError> {
        self.git(&["config", "--unset", CHAT_KEY], None)?;
        Ok(())
    }

    /// Makes `path` and an empty repository in it, for a new project.
    pub fn init(path: &Path) -> Result<Self, GitError> {
        std::fs::create_dir_all(path)?;
        run_git(path, &["init", "--quiet"], None)?;
        Self::discover(path)
    }

    /// Every file in `commit`'s tree. Submodules are skipped.
    pub fn files_at(&self, commit: GitOid) -> Result<Vec<TreeFile>, GitError> {
        let commit = self.repo.find_commit(object_id(commit)).map_err(GitError::gix)?;
        let tree = commit.tree().map_err(GitError::gix)?;
        let mut recorder = gix::traverse::tree::Recorder::default();
        tree.traverse().breadthfirst(&mut recorder).map_err(GitError::gix)?;
        Ok(recorder
            .records
            .into_iter()
            .filter_map(|entry| {
                let mode = if entry.mode.is_link() {
                    FileMode::Symlink
                } else if entry.mode.is_executable() {
                    FileMode::Executable
                } else if entry.mode.is_blob() {
                    FileMode::Regular
                } else {
                    return None;
                };
                Some(TreeFile { path: utf8_path(&entry.filepath)?, oid: oid(entry.oid), mode })
            })
            .collect())
    }

    /// A blob's size, from its header, without reading it.
    pub fn blob_size(&self, oid: GitOid) -> Result<u64, GitError> {
        Ok(self.repo.find_header(object_id(oid)).map_err(GitError::gix)?.size())
    }

    pub fn blob(&self, oid: GitOid) -> Result<Vec<u8>, GitError> {
        let blob = self.repo.find_blob(object_id(oid)).map_err(GitError::gix)?;
        Ok(blob.data.clone())
    }

    /// Files in the worktree that Silt tracks: everything git tracks that
    /// still exists, plus untracked files that aren't ignored.
    pub fn worktree_files(&self) -> Result<Vec<String>, GitError> {
        self.worktree_files_under("")
    }

    /// `worktree_files` under the directory `dir` (relative, `""` for all),
    /// without listing the rest of the worktree.
    pub fn worktree_files_under(&self, dir: &str) -> Result<Vec<String>, GitError> {
        Ok(self.worktree_listing_under(dir)?.into_iter().map(|file| file.path).collect())
    }

    /// Walks the worktree in this process from now on, keeping what each
    /// directory held so a later walk reads only those that changed, for a
    /// process that lists it again and again, as the daemon does.
    pub fn keep_walks(&self) {
        self.untracked.borrow_mut().get_or_insert_with(untracked::Cache::default);
    }

    /// The walks kept since [`Repo::keep_walks`], taken out, for another
    /// `Repo` of this worktree to list it with on another thread. This one
    /// walks it as if it kept none until they're given back.
    pub fn take_walks(&self) -> Walks {
        Walks(self.untracked.borrow_mut().take())
    }

    /// Walks taken from a `Repo` of this worktree, kept here from now on.
    pub fn give_walks(&self, walks: Walks) {
        *self.untracked.borrow_mut() = walks.0;
    }

    /// `worktree_files_under`, with what each file's `stat` found.
    pub fn worktree_listing_under(&self, dir: &str) -> Result<Vec<ListedFile>, GitError> {
        // Only a whole worktree's walk is kept: below a directory, a rule
        // from one above it may have changed unseen. A walk not kept is
        // git's, which takes about half as long as one in process, cold.
        let kept = dir.is_empty() && self.untracked.borrow().is_some();
        let mut args = vec!["ls-files", "-z", "--others", "--exclude-standard"];
        let pathspec = format!(":(literal){dir}");
        if !dir.is_empty() {
            args.extend(["--", &pathspec]);
        }
        let by_git =
            if kept { None } else { Some(git_command(&self.root, &args, &self.location()).stdin(Stdio::null()).spawn()?) };
        let index = self.repo.index_or_empty().map_err(GitError::gix)?;
        let prefix = format!("{dir}/");
        let mut paths: Vec<String> = index
            .entries()
            .iter()
            .map(|entry| entry.path(&index).as_bytes())
            .filter(|path| dir.is_empty() || *path == dir.as_bytes() || path.starts_with(prefix.as_bytes()))
            .filter_map(utf8_path)
            .collect();
        paths.dedup();
        // The tracked files are looked at while the worktree is walked for
        // the others.
        let (mut found, others) = match by_git {
            Some(untracked) => {
                let found = metadata_of(&self.root, &paths);
                let untracked = finish(untracked, &args)?;
                (found, Ok(untracked.split(|byte| *byte == 0).filter(|path| !path.is_empty()).filter_map(utf8_path).collect()))
            }
            None => std::thread::scope(|scope| {
                let root = self.root.as_path();
                let tracked = scope.spawn(|| metadata_of(root, &paths));
                let walk = untracked::Walk { repo: &self.repo, root: &self.root, index: &index };
                let mut cache = self.untracked.borrow_mut();
                let others = walk.untracked(dir, cache.as_mut(), now_ns());
                (tracked.join().expect("looking at files doesn't panic"), others)
            }),
        };
        let others: Vec<String> = others?;
        found.extend(metadata_of(&self.root, &others));
        paths.extend(others);
        let mut listed: Vec<ListedFile> = paths
            .into_iter()
            .zip(found)
            .filter_map(|(path, metadata)| {
                let metadata = metadata?;
                let stat = metadata.is_file().then(|| silt_os::FileStat::of(&metadata));
                Some(ListedFile { path, stat, executable: silt_os::is_executable(&metadata) })
            })
            .collect();
        listed.sort_unstable_by(|one, other| one.path.cmp(&other.path));
        listed.dedup_by(|one, other| one.path == other.path);
        Ok(listed)
    }

    /// The tracked files whose content may differ from `HEAD`'s, staged or
    /// not, as `git status` finds them: with git's index, the untracked
    /// files left to Silt's own listing. Files marked `skip-worktree` or
    /// `assume-unchanged` are among them, as git doesn't look at those. Any
    /// other tracked file there equals `HEAD`'s, unread. The index isn't
    /// written, as a `git status` the person runs may be at work on it.
    pub fn differing_from_head(&self) -> Result<HashSet<String>, GitError> {
        let output = self.git(
            &[
                "--no-optional-locks",
                "status",
                "--porcelain=v2",
                "-z",
                "--untracked-files=no",
                "--no-renames",
                "--ignore-submodules=all",
            ],
            None,
        )?;
        let mut differing = parse_status(&output);
        let index = self.repo.index_or_empty().map_err(GitError::gix)?;
        let unlooked = gix::index::entry::Flags::SKIP_WORKTREE | gix::index::entry::Flags::ASSUME_VALID;
        differing.extend(
            index
                .entries()
                .iter()
                .filter(|entry| entry.flags.intersects(unlooked))
                .filter_map(|entry| utf8_path(entry.path(&index).as_bytes())),
        );
        Ok(differing)
    }

    /// Which of `paths` git ignores. Tracked files are never ignored, even
    /// when they match an ignore rule, so only the others are asked about.
    pub fn ignored(&self, paths: &[String]) -> Result<HashSet<String>, GitError> {
        let index = self.repo.index_or_empty().map_err(GitError::gix)?;
        let untracked: Vec<&String> =
            paths.iter().filter(|path| index.entry_by_path(path.as_bytes().as_bstr()).is_none()).collect();
        if untracked.is_empty() {
            return Ok(HashSet::new());
        }
        let mut input = Vec::new();
        for path in untracked {
            input.extend_from_slice(path.as_bytes());
            input.push(0);
        }
        let output = match self.git(&["check-ignore", "-z", "--stdin"], Some(&input)) {
            Ok(output) => output,
            Err(GitError::Command { stderr, .. }) if stderr.is_empty() => Vec::new(),
            Err(error) => return Err(error),
        };
        Ok(output
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
            .map(|path| String::from_utf8_lossy(path).into_owned())
            .collect())
    }

    /// Content conversion for this repository. Which attributes its
    /// `.gitattributes` files use is looked up once; call
    /// [`Repo::attributes_changed`] when one of them changes.
    pub fn filters(&self) -> Result<Filters<'_>, GitError> {
        // Not a worktree file, so no rescan sees it change.
        let info = self.attributes_info();
        let use_git_cli = match self.needs_git_cli_filters.get() {
            Some((known, seen)) if seen == info => known,
            _ => {
                let found = filters::uses_attributes_gix_gets_wrong(self);
                self.needs_git_cli_filters.set(Some((found, info)));
                found
            }
        };
        let key = (info, self.index_info());
        let cached = self.filter_stack.borrow().as_ref().filter(|(seen, _)| *seen == key).map(|(_, stack)| stack.clone());
        let (pipeline, index) = match cached {
            Some(stack) => (
                gix::filter::Pipeline::new(&self.repo, stack).map_err(GitError::gix)?,
                gix::worktree::IndexPersistedOrInMemory::Persisted(self.repo.index_or_empty().map_err(GitError::gix)?),
            ),
            None => {
                let (pipeline, index) = self.repo.filter_pipeline(None).map_err(GitError::gix)?;
                let (_, stack) = pipeline.into_parts();
                self.filter_stack.replace(Some((key, stack.clone())));
                (gix::filter::Pipeline::new(&self.repo, stack).map_err(GitError::gix)?, index)
            }
        };
        Ok(Filters::new(pipeline, index, &self.root, self.repo.common_dir(), self.location(), use_git_cli))
    }

    pub fn attributes_changed(&self) {
        self.needs_git_cli_filters.set(None);
        self.filter_stack.replace(None);
    }

    fn index_info(&self) -> Option<(std::time::SystemTime, u64)> {
        let index = std::fs::metadata(self.repo.index_path()).ok()?;
        Some((index.modified().ok()?, index.len()))
    }

    /// Whether the repository's attributes need git's own filters rather
    /// than gix's, as [`Self::filters`] finds out: a walk of the worktree, so
    /// a caller can find it out on another thread meanwhile.
    pub fn needs_git_cli_filters(root: &Path) -> Result<FiltersCheck, GitError> {
        let repo = Self::discover(root)?;
        let info = repo.attributes_info();
        Ok(FiltersCheck { needed: filters::uses_attributes_gix_gets_wrong(&repo), info })
    }

    /// Takes what [`Self::needs_git_cli_filters`] found.
    pub fn knows_git_cli_filters(&self, check: FiltersCheck) {
        self.needs_git_cli_filters.set(Some((check.needed, check.info)));
    }

    /// When the repository's own attributes file last changed.
    fn attributes_info(&self) -> Option<std::time::SystemTime> {
        std::fs::metadata(self.repo.git_dir().join("info").join("attributes")).and_then(|info| info.modified()).ok()
    }

    /// Runs `git` in the worktree, failing on a non-zero exit.
    pub fn git(&self, args: &[&str], stdin: Option<&[u8]>) -> Result<Vec<u8>, GitError> {
        run_git_with(&self.root, args, stdin, &self.location())
    }

    /// Runs git with extra configuration given through the environment, so
    /// values such as tokens don't show up in process listings.
    pub fn git_with_config(&self, args: &[&str], config: &[(&str, &str)]) -> Result<Vec<u8>, GitError> {
        let mut envs = self.location();
        envs.push(("GIT_CONFIG_COUNT".to_owned(), config.len().to_string()));
        for (index, (key, value)) in config.iter().enumerate() {
            envs.push((format!("GIT_CONFIG_KEY_{index}"), (*key).to_owned()));
            envs.push((format!("GIT_CONFIG_VALUE_{index}"), (*value).to_owned()));
        }
        run_git_with(&self.root, args, None, &envs)
    }
}

const CHAT_KEY: &str = "silt.project";
const WORKSPACE_KEY: &str = "silt.workspace";

/// Writes every chat's first commit in the repository at `dir`: the empty
/// tree, with a fixed author, committer, date, message and encoding, so its
/// id is the same everywhere.
fn chat_root(dir: &Path) -> Result<GitOid, GitError> {
    let tree = run_git(dir, &["mktree"], Some(b""))?;
    let tree = String::from_utf8_lossy(&tree).trim().to_owned();
    let envs: Vec<(String, String)> = [
        ("GIT_AUTHOR_NAME", "Silt"),
        ("GIT_AUTHOR_EMAIL", "chats@silt.invalid"),
        ("GIT_AUTHOR_DATE", "@0 +0000"),
        ("GIT_COMMITTER_NAME", "Silt"),
        ("GIT_COMMITTER_EMAIL", "chats@silt.invalid"),
        ("GIT_COMMITTER_DATE", "@0 +0000"),
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", "i18n.commitEncoding"),
        ("GIT_CONFIG_VALUE_0", "UTF-8"),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value.to_owned()))
    .collect();
    let commit = run_git_with(dir, &["commit-tree", "--no-gpg-sign", "-m", "Silt chat", &tree], None, &envs)?;
    String::from_utf8_lossy(&commit)
        .trim()
        .parse()
        .map_err(|_| GitError::Command { args: "commit-tree".into(), stderr: "it named no commit".into() })
}

pub(crate) fn run_git(dir: &Path, args: &[&str], stdin: Option<&[u8]>) -> Result<Vec<u8>, GitError> {
    run_git_with(dir, args, stdin, &[])
}

/// Settings for every git command Silt runs. A checkout holds other
/// people's and agents' work, and git would run hooks and an fsmonitor
/// named in its config; Silt's own git commands run neither (ADR 0016).
#[cfg(not(windows))]
const HARDENED: &[&str] = &["-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false"];

/// On Windows `/dev/null` would be a directory on the current drive, which
/// anyone could make; `NUL` can't be a directory. Paths past 260
/// characters, which deep `node_modules` reach, need `core.longpaths`
/// (ADR 0045).
#[cfg(windows)]
const HARDENED: &[&str] = &["-c", "core.hooksPath=NUL", "-c", "core.fsmonitor=false", "-c", "core.longpaths=true"];

pub(crate) fn run_git_with(
    dir: &Path,
    args: &[&str],
    stdin: Option<&[u8]>,
    envs: &[(String, String)],
) -> Result<Vec<u8>, GitError> {
    let mut child = git_command(dir, args, envs).stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() }).spawn()?;
    // Fed from another thread: git writes output while it still reads
    // input, and both pipes would fill up.
    let feeding = stdin.map(|input| {
        let mut pipe = child.stdin.take().expect("stdin is piped");
        let input = input.to_vec();
        std::thread::spawn(move || pipe.write_all(&input))
    });
    let output = finish(child, args);
    if let Some(feeding) = feeding {
        feeding.join().map_err(|_| std::io::Error::other("feeding git panicked"))??;
    }
    output
}

/// git run in `dir` with Silt's settings and `envs`, its output piped.
fn git_command(dir: &Path, args: &[&str], envs: &[(String, String)]) -> Command {
    let mut command = Command::new("git");
    command
        .args(HARDENED)
        .arg("-C")
        .arg(dir)
        .args(args)
        .envs(envs.iter().map(|(key, value)| (key, value)))
        // The daemon has no terminal: a prompt would wait forever.
        .env("GIT_TERMINAL_PROMPT", "0")
        // Messages Silt reads must not be translated.
        .env("LC_ALL", "C")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if std::env::var_os("GIT_SSH_COMMAND").is_none() {
        command.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    }
    command
}

/// What a git process printed, once it exited well.
fn finish(child: std::process::Child, args: &[&str]) -> Result<Vec<u8>, GitError> {
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(GitError::Command {
            args: args.join(" "),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    Ok(output.stdout)
}

/// See [`Repo::head_stamp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeadStamp([Option<std::time::SystemTime>; 3]);

/// What [`Repo::needs_git_cli_filters`] found, with the repository's own
/// attributes file as it was then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FiltersCheck {
    needed: bool,
    info: Option<std::time::SystemTime>,
}

/// A file in the worktree, as `Repo::worktree_listing_under` found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedFile {
    pub path: String,
    /// A regular file's `stat`; `None` for anything else, such as a symlink.
    pub stat: Option<silt_os::FileStat>,
    pub executable: bool,
}

/// A file's modification time in nanoseconds since the epoch, 0 if unknown.
pub fn mtime_ns(metadata: &std::fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |duration| i64::try_from(duration.as_nanos()).unwrap_or(i64::MAX))
}

/// The paths `git status --porcelain=v2 -z --no-renames` names: changed
/// (`1`) and unmerged (`u`) entries.
fn parse_status(output: &[u8]) -> HashSet<String> {
    output
        .split(|byte| *byte == 0)
        .filter_map(|record| {
            let fields = match record.first()? {
                b'1' => 8,
                b'u' => 10,
                _ => return None,
            };
            let path = record.splitn(fields + 1, |byte| *byte == b' ').nth(fields)?;
            utf8_path(path)
        })
        .collect()
}

/// Each path's `symlink_metadata` under `root`, if it's there: on several
/// threads for a large worktree, whose files are mostly waiting on the
/// kernel one `stat` at a time.
fn metadata_of(root: &Path, paths: &[String]) -> Vec<Option<std::fs::Metadata>> {
    const PER_THREAD: usize = 2048;
    let stat = |paths: &[String]| paths.iter().map(|path| root.join(path).symlink_metadata().ok()).collect::<Vec<_>>();
    if paths.len() <= PER_THREAD {
        return stat(paths);
    }
    std::thread::scope(|scope| {
        let workers: Vec<_> = paths.chunks(PER_THREAD).map(|chunk| scope.spawn(move || stat(chunk))).collect();
        workers.into_iter().flat_map(|worker| worker.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))).collect()
    })
}

/// A path Silt can track. Paths aren't UTF-8 text in the family, so other
/// names are left alone: a lossy copy would be a different file, and the
/// real one would look deleted.
fn utf8_path(path: &[u8]) -> Option<String> {
    match std::str::from_utf8(path) {
        Ok(path) => Some(path.to_owned()),
        Err(_) => {
            tracing::warn!(path = %path.to_str_lossy(), "leaving out a file whose name isn't UTF-8");
            None
        }
    }
}

/// Git's id for a blob of `size` bytes, computed as they go by, so a large
/// file is compared with git's version of it without holding it.
pub struct BlobId {
    hasher: gix::hash::Hasher,
    size: u64,
    seen: u64,
}

impl BlobId {
    pub fn new(size: u64) -> Self {
        let mut hasher = gix::hash::hasher(gix::hash::Kind::Sha1);
        hasher.update(&gix::objs::encode::loose_header(gix::objs::Kind::Blob, size));
        Self { hasher, size, seen: 0 }
    }

    pub fn update(&mut self, bytes: &[u8]) {
        self.hasher.update(bytes);
        self.seen += bytes.len() as u64;
    }

    /// The id, unless the bytes weren't as many as said, or they collide.
    pub fn finish(self) -> Option<GitOid> {
        (self.seen == self.size).then(|| self.hasher.try_finalize().ok().map(oid)).flatten()
    }
}

fn oid(id: gix::ObjectId) -> GitOid {
    let mut bytes = [0u8; 20];
    bytes.copy_from_slice(id.as_bytes());
    GitOid(bytes)
}

fn object_id(oid: GitOid) -> gix::ObjectId {
    gix::ObjectId::from_bytes_or_panic(&oid.0)
}
