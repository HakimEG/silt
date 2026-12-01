//! Which directories of a worktree a watcher needs: a watch for each of a
//! build's output directories would use up the system's budget of them for
//! changes Silt never records. Where one watch takes in a whole worktree,
//! the directories left out are what its events are filtered by instead.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use gix::bstr::ByteSlice;
use gix::index::entry::Mode;

use crate::{GitError, Repo};

/// When what decides which directories are left out last changed: the
/// repository's exclude file and its index. A `.gitignore` is in the
/// worktree, where a watcher hears of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchRulesStamp(Option<std::time::SystemTime>, Option<(std::time::SystemTime, u64)>);

/// The rules [`Repo::dirs_to_watch`] leaves directories out by.
struct Rules<'r> {
    root: &'r Path,
    top: &'r Path,
    index: gix::worktree::Index,
    excludes: gix::AttributeStack<'r>,
}

impl Rules<'_> {
    /// Whether the directory `at`, `relative` to the worktree, is left out:
    /// `.git`, another repository, or ignored and holding no tracked file.
    /// `look` allows looking on disk for a `.git` in it.
    fn skips(&mut self, relative: &Path, at: &Path, look: bool) -> Result<bool, GitError> {
        if relative.as_os_str().is_empty() || at == self.top {
            return Ok(false);
        }
        if relative.file_name().is_some_and(|name| name == ".git") || (look && at.join(".git").exists()) {
            return Ok(true);
        }
        if !self.excludes.at_path(relative, Some(Mode::DIR)).map_err(GitError::gix)?.is_excluded() {
            return Ok(false);
        }
        // Git still tracks what was added before a rule ignored it.
        let Some(relative) = relative.to_str() else {
            return Ok(true);
        };
        let prefix = format!("{}/", relative.replace('\\', "/"));
        Ok(self.index.prefixed_entries(prefix.as_bytes().as_bstr()).is_none_or(<[_]>::is_empty))
    }

    /// The directories at and below `dir` that are watched, and the
    /// outermost of those left out.
    fn walk(&mut self, dir: &Path) -> Result<(Vec<PathBuf>, Vec<PathBuf>), GitError> {
        let (mut watched, mut skipped) = (Vec::new(), Vec::new());
        let Ok(start) = dir.strip_prefix(self.root) else {
            return Ok((watched, skipped));
        };
        if !dir.is_dir() {
            return Ok((watched, skipped));
        }
        if self.skips(start, dir, true)? {
            skipped.push(dir.to_owned());
            return Ok((watched, skipped));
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
                let relative = path.strip_prefix(self.root).expect("under the root");
                if self.skips(relative, &path, true)? {
                    skipped.push(path);
                } else {
                    pending.push(path);
                }
            }
            watched.push(at);
        }
        Ok((watched, skipped))
    }
}

impl Repo {
    fn watch_rules<'r>(&'r self, top: &'r Path) -> Result<Rules<'r>, GitError> {
        let index = self.repo.index_or_empty().map_err(GitError::gix)?;
        let excludes = self
            .repo
            .excludes(&index, None, gix::worktree::stack::state::ignore::Source::WorktreeThenIdMappingIfNotSkipped)
            .map_err(GitError::gix)?;
        Ok(Rules { root: &self.root, top, index, excludes })
    }

    /// `dir` and the directories below it whose changes can matter, by
    /// absolute path: all but `.git`, other repositories, and those git
    /// ignores that hold no tracked file. `dir` is skipped as well when it's
    /// one of those, so a directory that appears can be asked about, unless
    /// it's `top`, the directory watched as a whole.
    pub fn dirs_to_watch(&self, top: &Path, dir: &Path) -> Result<Vec<PathBuf>, GitError> {
        Ok(self.watch_rules(top)?.walk(dir)?.0)
    }

    /// The outermost directories at or below `dir` that
    /// [`Repo::dirs_to_watch`] leaves out, by absolute path.
    pub fn dirs_to_skip(&self, top: &Path, dir: &Path) -> Result<Vec<PathBuf>, GitError> {
        Ok(self.watch_rules(top)?.walk(dir)?.1)
    }

    /// The directories, below `top`, that [`Repo::dirs_to_watch`] would
    /// leave out among `paths` and the directories they're in. Each is
    /// judged from its path, and only one git ignores is looked at on disk,
    /// to tell whether it's a directory: one being written can't be looked
    /// at without waiting for it on some systems. Another repository is
    /// known by the `.git` in a path.
    pub fn skipped_among(&self, top: &Path, paths: &[PathBuf]) -> Result<Vec<PathBuf>, GitError> {
        let mut rules = self.watch_rules(top)?;
        // Whether each directory looked at is left out.
        let mut seen: HashMap<PathBuf, bool> = HashMap::new();
        let mut skipped = Vec::new();
        for path in paths {
            let Ok(relative) = path.strip_prefix(&self.root) else {
                continue;
            };
            if !path.starts_with(top) {
                continue;
            }
            let mut at = self.root.clone();
            let mut inside = PathBuf::new();
            let mut components = relative.components().peekable();
            while let Some(component) = components.next() {
                if component.as_os_str() == ".git" {
                    // A `.git` below the root makes what holds it another
                    // repository.
                    let left_out = if inside.as_os_str().is_empty() || at == top { at.join(".git") } else { at };
                    if left_out.starts_with(top) {
                        skipped.push(left_out);
                    }
                    break;
                }
                at.push(component);
                inside.push(component);
                if !at.starts_with(top) {
                    continue;
                }
                // What a path is in is a directory; the path may not be, so
                // only a directory found is remembered.
                match seen.get(&at) {
                    Some(true) => break,
                    Some(false) => continue,
                    None => {}
                }
                let is_dir = components.peek().is_some();
                if !rules.skips(&inside, &at, false)? {
                    if is_dir {
                        seen.insert(at.clone(), false);
                    }
                    continue;
                }
                if is_dir || fs::symlink_metadata(&at).is_ok_and(|meta| meta.is_dir()) {
                    seen.insert(at.clone(), true);
                    skipped.push(at);
                    break;
                }
            }
        }
        skipped.sort();
        skipped.dedup();
        Ok(skipped)
    }

    /// When the rules [`Repo::dirs_to_watch`] goes by last changed, apart
    /// from the worktree's own `.gitignore` files.
    pub fn watch_rules_stamp(&self) -> WatchRulesStamp {
        let exclude = self.repo.common_dir().join("info").join("exclude");
        WatchRulesStamp(fs::metadata(exclude).and_then(|info| info.modified()).ok(), self.index_info())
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

    #[test]
    fn what_is_left_out_is_known_from_paths_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = silt_os::canonicalize(dir.path()).expect("canonical");
        git(&root, &["init", "-q"]);
        fs::write(root.join(".gitignore"), "/target/\nvendor/\n*.log\n").expect("ignore");
        for sub in ["src/a", "target/debug/deps", "vendor/kept", "vendor/gone", "nested/.git"] {
            fs::create_dir_all(root.join(sub)).expect("mkdir");
        }
        fs::write(root.join("vendor/kept/lib.rs"), "").expect("write");
        git(&root, &["add", "-f", "vendor/kept/lib.rs"]);
        let repo = Repo::discover(&root).expect("repo");

        let skip = |dir: &Path| -> Vec<String> {
            let mut skipped: Vec<String> = repo
                .dirs_to_skip(&root, dir)
                .expect("dirs")
                .iter()
                .map(|path| path.strip_prefix(&root).expect("under").to_string_lossy().replace('\\', "/"))
                .collect();
            skipped.sort();
            skipped
        };
        assert_eq!(skip(&root), [".git", "nested", "target", "vendor/gone"]);
        assert_eq!(skip(&root.join("target")), ["target"]);
        assert!(skip(&root.join("src")).is_empty());

        let paths = [
            "target/debug/deps/a.o",
            "target/debug/deps/b.o",
            "src/a/main.rs",
            "build.log",
            "vendor/kept/lib.rs",
            "vendor/new/x.js",
            "nested/.git/HEAD",
            "elsewhere/new.log",
        ]
        .map(|path| root.join(path));
        let mut skipped: Vec<PathBuf> = repo.skipped_among(&root, &paths).expect("skipped");
        skipped.sort();
        assert_eq!(skipped, [root.join("nested"), root.join("target"), root.join("vendor/new")]);
        assert!(repo.skipped_among(&root, &[root.join("gone.log")]).expect("skipped").is_empty(), "not a directory");
        let target = root.join("target");
        assert_eq!(repo.dirs_to_skip(&target, &target).expect("dirs"), [target.join("debug")], "it is watched as a whole");
        assert_eq!(repo.skipped_among(&target, &[target.join("debug/x")]).expect("skipped"), [target.join("debug")]);
    }
}
