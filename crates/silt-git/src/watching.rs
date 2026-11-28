//! Which directories of a worktree a watcher needs: a watch for each of a
//! build's output directories would use up the system's budget of them for
//! changes Silt never records.

use std::fs;
use std::path::{Path, PathBuf};

use gix::bstr::ByteSlice;
use gix::index::entry::Mode;

use crate::{GitError, Repo};

impl Repo {
    /// `dir` and the directories below it whose changes can matter, by
    /// absolute path: all but `.git`, other repositories, and those git
    /// ignores that hold no tracked file. `dir` is skipped as well when it's
    /// one of those, so a directory that appears can be asked about, unless
    /// it's `top`, the directory watched as a whole.
    pub fn dirs_to_watch(&self, top: &Path, dir: &Path) -> Result<Vec<PathBuf>, GitError> {
        let Ok(start) = dir.strip_prefix(&self.root) else {
            return Ok(Vec::new());
        };
        let index = self.repo.index_or_empty().map_err(GitError::gix)?;
        let mut excludes = self
            .repo
            .excludes(&index, None, gix::worktree::stack::state::ignore::Source::WorktreeThenIdMappingIfNotSkipped)
            .map_err(GitError::gix)?;
        let mut skips = |relative: &Path, at: &Path| -> Result<bool, GitError> {
            if relative.as_os_str().is_empty() || at == top {
                return Ok(false);
            }
            if relative.file_name().is_some_and(|name| name == ".git") || at.join(".git").exists() {
                return Ok(true);
            }
            if !excludes.at_path(relative, Some(Mode::DIR)).map_err(GitError::gix)?.is_excluded() {
                return Ok(false);
            }
            // Git still tracks what was added before a rule ignored it.
            let Some(relative) = relative.to_str() else {
                return Ok(true);
            };
            let prefix = format!("{}/", relative.replace('\\', "/"));
            Ok(index.prefixed_entries(prefix.as_bytes().as_bstr()).is_none_or(<[_]>::is_empty))
        };
        let mut dirs = Vec::new();
        if !dir.is_dir() || skips(start, dir)? {
            return Ok(dirs);
        }
        let mut pending = vec![dir.to_owned()];
        while let Some(at) = pending.pop() {
            let Ok(entries) = fs::read_dir(&at) else {
                continue;
            };
            for entry in entries.flatten() {
                if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    continue;
                }
                let path = entry.path();
                let relative = path.strip_prefix(&self.root).expect("under the root");
                if !skips(relative, &path)? {
                    pending.push(path);
                }
            }
            dirs.push(at);
        }
        Ok(dirs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        assert!(std::process::Command::new("git").args(args).current_dir(dir).status().expect("git").success());
    }

    #[test]
    fn ignored_directories_and_other_repositories_are_left_out() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = silt_os::canonicalize(dir.path()).expect("canonical");
        git(&root, &["init", "-q"]);
        fs::write(root.join(".gitignore"), "/target/\nvendor/\n").expect("ignore");
        for sub in ["src/a", "target/debug/deps", "vendor/kept", "nested/.git", "empty"] {
            fs::create_dir_all(root.join(sub)).expect("mkdir");
        }
        fs::write(root.join("vendor/kept/lib.rs"), "").expect("write");
        git(&root, &["add", "-f", "vendor/kept/lib.rs"]);
        fs::write(root.join("src/.gitignore"), "a/\n").expect("nested ignore");

        let repo = Repo::discover(&root).expect("repo");
        let mut dirs: Vec<String> = repo
            .dirs_to_watch(&root, &root)
            .expect("dirs")
            .iter()
            .map(|path| path.strip_prefix(&root).expect("under").to_string_lossy().replace('\\', "/"))
            .collect();
        dirs.sort();
        assert_eq!(dirs, ["", "empty", "src", "vendor", "vendor/kept"]);
        assert!(repo.dirs_to_watch(&root, &root.join("target")).expect("dirs").is_empty(), "an ignored directory");
        assert_eq!(repo.dirs_to_watch(&root, &root.join("empty")).expect("dirs"), [root.join("empty")]);
        let target = root.join("target");
        assert_eq!(repo.dirs_to_watch(&target, &target).expect("dirs"), [target], "unless it is what's watched");
    }
}
