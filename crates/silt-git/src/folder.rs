//! Folders that aren't git repositories, recorded through a git directory
//! Silt keeps for each under its data dir, so the folder gets no `.git`
//! (ADR 0147).

use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::{GitError, Repo, chat_root, run_git};

/// The folder a git directory of [`folders_dir`] records, in its own config.
pub(crate) const FOLDER_KEY: &str = "silt.folder";

/// What a folder recorded without git leaves out unless its exclude file is
/// edited: other version controls' directories, and what builds and
/// package managers make.
const EXCLUDES: &str = "\
# Silt records this folder without adding a .git to it (ADR 0147).
# Files matching these lines aren't recorded; edit them as any git exclude
# file. .gitignore files in the folder apply too.
.git/
.hg/
.svn/
.jj/
.bzr/
.pijul/
_darcs/
CVS/
.fslckout
_FOSSIL_
node_modules/
target/
.venv/
__pycache__/
build/
dist/
# Unity
Library/
Temp/
# Unreal
Intermediate/
DerivedDataCache/
Saved/
";

/// Where the git directories of folders without git go: `folders` in
/// Silt's data dir, which the environment chooses.
pub fn folders_dir() -> PathBuf {
    silt_os::data_dir().join("folders")
}

/// The git directory under `folders` for the canonical `folder`: its name,
/// for a person looking for it, then a digest of its whole path, which
/// keeps folders of the same name apart and the name short and plain
/// whatever the path holds.
pub fn folder_git_dir(folders: &Path, folder: &Path) -> PathBuf {
    let digest = Sha256::digest(folder.as_os_str().as_encoded_bytes());
    let hex: String = digest[..16].iter().map(|byte| format!("{byte:02x}")).collect();
    let name: String = folder
        .file_name()
        .map(|name| {
            name.to_string_lossy()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                .take(32)
                .collect()
        })
        .unwrap_or_default();
    let name = name.trim_start_matches('.');
    folders.join(if name.is_empty() { hex } else { format!("{name}-{hex}") })
}

impl Repo {
    /// The repository at `git_dir` when it is Silt's own for `folder`: its
    /// config names that folder, so a stray or colliding directory is never
    /// taken for it.
    pub(crate) fn open_folder(git_dir: &Path, folder: &Path) -> Option<Self> {
        if !git_dir.is_dir() {
            return None;
        }
        let repo = gix::open(git_dir).ok()?;
        let named = repo.config_snapshot().string(FOLDER_KEY)?;
        (Path::new(&*named.to_string()) == folder).then(|| Self::new(folder.to_owned(), repo, true))
    }

    /// Records the folder `folder` without git: a git directory of its own
    /// under `folders`, with `core.worktree` pointing at the folder and
    /// [`chat_root`]'s commit on `main`, the same commit on every machine,
    /// so a thread there resumes on another without fetching it. The
    /// folder itself is left as it is. One already made is returned.
    pub fn init_folder(folder: &Path, folders: &Path) -> Result<Self, GitError> {
        let folder = silt_os::canonicalize(folder)?;
        let refuse = |why: &'static str| Err(GitError::FolderRefused { path: folder.clone(), why });
        if !folder.is_dir() {
            return refuse("it isn't a folder");
        }
        if folder.parent().is_none() {
            return refuse("it's the whole filesystem");
        }
        if silt_os::home_dir().and_then(|home| silt_os::canonicalize(&home).ok()).is_some_and(|home| home == folder) {
            return refuse("it's your whole home folder; pick a folder inside it");
        }
        fs::create_dir_all(folders)?;
        let folders = silt_os::canonicalize(folders)?;
        if folders.starts_with(&folder) {
            return refuse("it holds Silt's own data");
        }
        let git_dir = folder_git_dir(&folders, &folder);
        if let Some(repo) = Self::open_folder(&git_dir, &folder) {
            return Ok(repo);
        }
        if git_dir.exists() {
            return Err(GitError::FolderRefused { path: folder, why: "Silt's git directory for it is taken by another" });
        }
        // Made beside it and moved in place whole, so a half-made one is never found.
        let making = tempfile::Builder::new().prefix(".making-").tempdir_in(&folders)?;
        let dir = making.path();
        let folder_text = folder.to_string_lossy();
        run_git(dir, &["init", "--quiet", "--bare", "--initial-branch=main", "."], None)?;
        for (key, value) in [("core.bare", "false"), ("core.worktree", &*folder_text), (FOLDER_KEY, &*folder_text)] {
            run_git(dir, &["config", key, value], None)?;
        }
        fs::create_dir_all(dir.join("info"))?;
        fs::write(dir.join("info").join("exclude"), EXCLUDES)?;
        let commit = chat_root(dir)?;
        run_git(dir, &["update-ref", "refs/heads/main", &commit.to_string()], None)?;
        fs::rename(making.keep(), &git_dir)?;
        Self::open_folder(&git_dir, &folder)
            .ok_or(GitError::FolderRefused { path: folder, why: "its git directory couldn't be opened once made" })
    }

    /// Whether this is a folder without git, recorded through a git
    /// directory of Silt's own.
    pub fn is_folder(&self) -> bool {
        self.folder
    }

    /// The file whose lines say what of the folder isn't recorded.
    pub fn excludes_file(&self) -> PathBuf {
        self.repo.git_dir().join("info").join("exclude")
    }

    /// Takes over from the git directory the folder was recorded through
    /// before it became a repository of its own: what its threads recorded
    /// starts from that directory's first commit, [`chat_root`]'s, which is
    /// written here too, so they go on from it. Only objects are written;
    /// refs and the index stay the person's.
    pub(crate) fn take_over_folder(&self, folders: &Path) {
        let Some(hidden) = Self::open_folder(&folder_git_dir(folders, &self.root), &self.root) else {
            return;
        };
        let Ok(Some(first)) = hidden.head_commit() else {
            return;
        };
        if self.repo.find_commit(crate::object_id(first)).is_ok() {
            return;
        }
        if let Err(error) = chat_root(&self.root) {
            tracing::warn!(%error, root = %self.root.display(), "could not carry a folder's first commit into its repository");
        }
    }
}

/// Whether `root` is a folder recorded without git, as cheaply as a look
/// for its `.git` tells a repository's root.
pub fn is_recorded_folder(root: &Path) -> bool {
    folder_git_dir(&folders_dir(), root).is_dir()
}
