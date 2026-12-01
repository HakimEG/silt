//! Untracked files, as `git ls-files --others --exclude-standard` lists them,
//! found by walking the worktree in this process with git's ignore rules.
//! A long-lived [`crate::Repo`] keeps what each directory held and reads a
//! directory again only when it, a rule that applies to it, or which of its
//! files git tracks changed: comparing a big checkout was mostly this walk
//! (ADR 0034). What it keeps can be stored and given to the next process,
//! so a restart reads only the directories that changed (ADR 0158).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use gix::bstr::ByteSlice;
use gix::index::entry::Mode;
use sha2::{Digest, Sha256};
use silt_os::FileStat;

use crate::GitError;

/// How long before it was read a directory or ignore file must have last
/// changed for what was read to be kept: a change within the same tick of
/// its mtime wouldn't show, and FAT keeps times to 2 s. Git's rule for
/// racily clean files.
const SETTLED_NS: i64 = 2_000_000_000;

/// The encoding of a stored [`Dir`]. A record in another one is read again.
const FORMAT: u8 = 1;

type Key = [u8; 16];

/// What each directory held, as last read.
#[derive(Debug, Default)]
pub(crate) struct Cache {
    dirs: HashMap<String, Dir>,
    /// The digests of each directory's tracked names, as of the index whose
    /// stat is kept with them, so they're worked out again only when the
    /// index changes.
    tracked: Option<(FileStat, HashMap<String, Key>)>,
    /// Whether what was stored has been given to it, or it was asked for
    /// and there was none.
    loaded: bool,
    /// Directories read or forgotten since the changes were last taken.
    changed: HashSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Dir {
    /// The rules from outside the worktree it was read under.
    rules: Key,
    stat: FileStat,
    /// Its `.gitignore`'s stat, if it has one.
    ignore: Option<FileStat>,
    /// When it was read, in nanoseconds since the epoch.
    read_ns: i64,
    /// The digest of the names in it that git tracked.
    tracked: Key,
    /// Whether it's another repository, which git lists as a whole.
    repository: bool,
    /// What isn't ignored or tracked in it, by name, and whether each is a
    /// directory. A tracked directory is a submodule's.
    entries: Vec<(String, bool)>,
}

impl Dir {
    /// Whether what was read of it still holds, found with `stat` and
    /// `ignore`: neither changed, under the same rules and with the same
    /// files tracked, and both had settled when it was read.
    fn holds(&self, rules: &Key, stat: &FileStat, ignore: Option<&FileStat>, tracked: &Key) -> bool {
        self.rules == *rules
            && self.stat == *stat
            && self.ignore.as_ref() == ignore
            && self.tracked == *tracked
            && settled(stat, self.read_ns)
            && ignore.is_none_or(|ignore| settled(ignore, self.read_ns))
    }

    /// Whether the rules it adds for what's below it are those it had.
    fn same_rules(&self, rules: &Key, ignore: Option<&FileStat>) -> bool {
        self.rules == *rules && self.ignore.as_ref() == ignore && ignore.is_none_or(|ignore| settled(ignore, self.read_ns))
    }

    fn encode(&self) -> Vec<u8> {
        let mut bytes = vec![FORMAT];
        bytes.extend_from_slice(&self.rules);
        put_stat(&mut bytes, &self.stat);
        match &self.ignore {
            Some(ignore) => {
                bytes.push(1);
                put_stat(&mut bytes, ignore);
            }
            None => bytes.push(0),
        }
        bytes.extend_from_slice(&self.read_ns.to_le_bytes());
        bytes.extend_from_slice(&self.tracked);
        bytes.push(u8::from(self.repository));
        for (name, is_dir) in &self.entries {
            bytes.push(u8::from(*is_dir));
            bytes.extend_from_slice(&u32::try_from(name.len()).unwrap_or(u32::MAX).to_le_bytes());
            bytes.extend_from_slice(name.as_bytes());
        }
        bytes
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let mut reader = Reader(bytes);
        if reader.byte()? != FORMAT {
            return None;
        }
        let rules = reader.key()?;
        let stat = reader.stat()?;
        let ignore = match reader.byte()? {
            0 => None,
            1 => Some(reader.stat()?),
            _ => return None,
        };
        let read_ns = i64::from_le_bytes(reader.array()?);
        let tracked = reader.key()?;
        let repository = reader.flag()?;
        let mut entries = Vec::new();
        while !reader.0.is_empty() {
            let is_dir = reader.flag()?;
            let len = usize::try_from(u32::from_le_bytes(reader.array()?)).ok()?;
            let name = std::str::from_utf8(reader.take(len)?).ok()?;
            // A stored name never leads out of its directory.
            if name.is_empty() || name == "." || name == ".." || name.contains('/') {
                return None;
            }
            entries.push((name.to_owned(), is_dir));
        }
        Some(Self { rules, stat, ignore, read_ns, tracked, repository, entries })
    }
}

fn settled(stat: &FileStat, read_ns: i64) -> bool {
    stat.mtime_ns != 0 && stat.mtime_ns < read_ns.saturating_sub(SETTLED_NS)
}

fn put_stat(bytes: &mut Vec<u8>, stat: &FileStat) {
    bytes.extend_from_slice(&stat.size.to_le_bytes());
    bytes.extend_from_slice(&stat.mtime_ns.to_le_bytes());
    bytes.extend_from_slice(&stat.ctime_ns.to_le_bytes());
    bytes.extend_from_slice(&stat.ino.to_le_bytes());
    bytes.extend_from_slice(&stat.mode.to_le_bytes());
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take(&mut self, len: usize) -> Option<&[u8]> {
        if self.0.len() < len {
            return None;
        }
        let (taken, rest) = self.0.split_at(len);
        self.0 = rest;
        Some(taken)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    fn byte(&mut self) -> Option<u8> {
        Some(self.array::<1>()?[0])
    }

    fn flag(&mut self) -> Option<bool> {
        match self.byte()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    fn key(&mut self) -> Option<Key> {
        self.array()
    }

    fn stat(&mut self) -> Option<FileStat> {
        Some(FileStat {
            size: u64::from_le_bytes(self.array()?),
            mtime_ns: i64::from_le_bytes(self.array()?),
            ctime_ns: i64::from_le_bytes(self.array()?),
            ino: u64::from_le_bytes(self.array()?),
            mode: u32::from_le_bytes(self.array()?),
        })
    }
}

/// What changed in a [`Cache`] since it was last asked: each directory's
/// record to store, by its path, or `None` for one to forget.
pub type WalkChanges = Vec<(String, Option<Vec<u8>>)>;

impl Cache {
    /// Whether it should be given what was stored before it walks.
    pub(crate) fn wants_stored(&self) -> bool {
        !self.loaded
    }

    /// Takes on the records stored by an earlier process, leaving out any
    /// it can't read. Each is checked against the disk before it's used.
    pub(crate) fn take_stored(&mut self, stored: impl IntoIterator<Item = (String, Vec<u8>)>) {
        self.loaded = true;
        for (dir, bytes) in stored {
            match Dir::decode(&bytes) {
                Some(record) if !self.dirs.contains_key(&dir) && valid_dir(&dir) => {
                    self.dirs.insert(dir, record);
                }
                Some(_) => {}
                None => {
                    self.changed.insert(dir);
                }
            }
        }
    }

    pub(crate) fn take_changes(&mut self) -> WalkChanges {
        let mut changes: WalkChanges =
            self.changed.drain().map(|dir| (dir.clone(), self.dirs.get(&dir).map(Dir::encode))).collect();
        changes.sort_unstable_by(|one, other| one.0.cmp(&other.0));
        changes
    }

    /// The digest of each directory's tracked names, taken out, worked out
    /// again only when the index changed. Given back once the walk is done.
    fn take_tracked(&mut self, index: &gix::index::File, now_ns: i64) -> (FileStat, HashMap<String, Key>) {
        let stat = fs::metadata(index.path()).ok().map(|metadata| FileStat::of(&metadata));
        match (self.tracked.take(), stat) {
            (Some((kept, digests)), Some(stat)) if kept == stat && settled(&stat, now_ns) => (kept, digests),
            _ => (stat.unwrap_or_default(), tracked_digests(index)),
        }
    }
}

/// A directory's path as the walk names it: relative, `/`-separated, with
/// no `.` or `..` in it.
fn valid_dir(dir: &str) -> bool {
    dir.is_empty() || dir.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
}

/// For each directory with tracked entries in it, the digest of their names.
fn tracked_digests(index: &gix::index::File) -> HashMap<String, Key> {
    let mut hashers: HashMap<&[u8], Sha256> = HashMap::new();
    let mut last: &[u8] = &[];
    for entry in index.entries() {
        let path = entry.path(index).as_bytes();
        // A conflict's stages are one name.
        if path == last {
            continue;
        }
        last = path;
        let (dir, name) = match path.iter().rposition(|byte| *byte == b'/') {
            Some(at) => (&path[..at], &path[at + 1..]),
            None => (&[][..], path),
        };
        let hasher = hashers.entry(dir).or_default();
        hasher.update(name);
        hasher.update([0]);
    }
    hashers.into_iter().filter_map(|(dir, hasher)| Some((std::str::from_utf8(dir).ok()?.to_owned(), key(hasher)))).collect()
}

fn key(hasher: Sha256) -> Key {
    let digest = hasher.finalize();
    let mut key = Key::default();
    let len = key.len();
    key.copy_from_slice(&digest[..len]);
    key
}

/// What a walk needs of the repository.
pub(crate) struct Walk<'a> {
    pub(crate) repo: &'a gix::Repository,
    pub(crate) root: &'a Path,
    pub(crate) index: &'a gix::index::File,
}

impl Walk<'_> {
    /// The untracked files under `start`, sorted. With `cache`, directories
    /// that didn't change since it was filled aren't read again.
    pub(crate) fn untracked(&self, start: &str, mut cache: Option<&mut Cache>, now_ns: i64) -> Result<Vec<String>, GitError> {
        let mut excludes = self
            .repo
            .excludes(self.index, None, gix::worktree::stack::state::ignore::Source::WorktreeThenIdMappingIfNotSkipped)
            .map_err(GitError::gix)?;
        let rules = self.rules(now_ns);
        let kept_tracked = cache.as_deref_mut().map(|cache| cache.take_tracked(self.index, now_ns));
        let tracked = kept_tracked.as_ref().map(|(_, digests)| digests);
        let untracked_digest = key(Sha256::new());
        let mut untracked = Vec::new();
        let mut visited = HashSet::new();
        // Each directory, with whether a rule over it may have changed.
        let mut pending = vec![(start.to_owned(), false)];
        while let Some((dir, rules_changed)) = pending.pop() {
            let at = self.root.join(&dir);
            let Ok(metadata) = fs::metadata(&at) else {
                continue;
            };
            let stat = FileStat::of(&metadata);
            let ignore = fs::metadata(at.join(".gitignore")).ok().map(|ignore| FileStat::of(&ignore));
            let digest = tracked.and_then(|tracked| tracked.get(&dir)).copied().unwrap_or(untracked_digest);
            let kept = cache.as_deref().and_then(|cache| cache.dirs.get(&dir));
            let fresh = kept.filter(|kept| !rules_changed && kept.holds(&rules, &stat, ignore.as_ref(), &digest));
            let rules_changed = rules_changed || kept.is_none_or(|kept| !kept.same_rules(&rules, ignore.as_ref()));
            let (repository, entries) = match fresh {
                Some(kept) => (kept.repository, kept.entries.clone()),
                None => {
                    let repository = dir != start && at.join(".git").exists();
                    let entries = if repository { Vec::new() } else { self.read(&at, &dir, &mut excludes)? };
                    if let Some(cache) = cache.as_deref_mut() {
                        let record =
                            Dir { rules, stat, ignore, read_ns: now_ns, tracked: digest, repository, entries: entries.clone() };
                        cache.dirs.insert(dir.clone(), record);
                        cache.changed.insert(dir.clone());
                    }
                    (repository, entries)
                }
            };
            if cache.is_some() {
                visited.insert(dir.clone());
            }
            if repository {
                if self.index.entry_by_path(dir.as_bytes().as_bstr()).is_none() {
                    untracked.push(format!("{dir}/"));
                }
                continue;
            }
            for (name, is_dir) in entries {
                let path = if dir.is_empty() { name } else { format!("{dir}/{name}") };
                if is_dir {
                    pending.push((path, rules_changed));
                } else {
                    untracked.push(path);
                }
            }
        }
        if let Some(cache) = cache.as_deref_mut() {
            cache.tracked = kept_tracked;
        }
        // What a whole walk didn't reach is gone or ignored now.
        if let Some(cache) = cache.filter(|_| start.is_empty()) {
            let gone: Vec<String> = cache.dirs.keys().filter(|dir| !visited.contains(*dir)).cloned().collect();
            for dir in gone {
                cache.dirs.remove(&dir);
                cache.changed.insert(dir);
            }
        }
        untracked.sort_unstable();
        Ok(untracked)
    }

    /// What `at`, the directory `dir`, holds that isn't ignored or tracked,
    /// and whether each is a directory, which may be another repository.
    fn read(&self, at: &Path, dir: &str, excludes: &mut gix::AttributeStack<'_>) -> Result<Vec<(String, bool)>, GitError> {
        let mut entries = Vec::new();
        for entry in fs::read_dir(at)? {
            let entry = entry?;
            // As git's paths reach the rest of Silt only when they're UTF-8.
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name == ".git" {
                continue;
            }
            let path = if dir.is_empty() { name.clone() } else { format!("{dir}/{name}") };
            let is_dir = entry.file_type()?.is_dir();
            // Tracked files are most of a worktree, and never untracked
            // whatever the rules say, so they're not looked up in them. A
            // tracked directory is a submodule's, walked into in case it
            // isn't checked out.
            let tracked = self.index.entry_by_path(path.as_bytes().as_bstr()).is_some();
            if tracked && !is_dir {
                continue;
            }
            let mode = if is_dir { Mode::DIR } else { Mode::FILE };
            if !tracked && excludes.at_path(Path::new(&path), Some(mode)).map_err(GitError::gix)?.is_excluded() {
                continue;
            }
            entries.push((name, is_dir));
        }
        Ok(entries)
    }

    /// A key for what decides what is ignored everywhere: the repository's
    /// own exclude file, the user's, and how names are compared. In a
    /// sparse checkout, the ignore files git reads from the index rather
    /// than the disk too. While one of them changed too recently to tell a
    /// later change apart, a key no walk shares.
    fn rules(&self, now_ns: i64) -> Key {
        let config = self.repo.config_snapshot();
        let configured = config.trusted_path("core.excludesFile").ok().flatten();
        let user = configured.or_else(default_excludes_file);
        let mut paths = vec![Some(self.repo.git_dir().join("info").join("exclude")), user];
        let sparse = self.index.entries().iter().any(|entry| entry.flags.contains(gix::index::entry::Flags::SKIP_WORKTREE));
        if sparse {
            paths.push(Some(self.index.path().to_owned()));
        }
        let mut hasher = Sha256::new();
        hasher.update(format!("{:?}", config.boolean("core.ignoreCase")));
        let mut unsettled = false;
        for path in &paths {
            let stat = path.as_ref().and_then(|path| fs::metadata(path).ok()).map(|metadata| FileStat::of(&metadata));
            hasher.update(format!("{path:?} {stat:?}\0"));
            unsettled |= stat.is_some_and(|stat| !settled(&stat, now_ns));
        }
        if unsettled {
            hasher.update(now_ns.to_le_bytes());
        }
        key(hasher)
    }
}

/// Where git looks for the user's excludes when no config names a file.
fn default_excludes_file() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| silt_os::home_dir().map(|home| home.join(".config")))
        .map(|config| config.join("git").join("ignore"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_reads_back_as_it_was_written() {
        let stat = FileStat { size: 4096, mtime_ns: 1, ctime_ns: -2, ino: u64::MAX, mode: 0o40755 };
        let dir = Dir {
            rules: [7; 16],
            stat,
            ignore: Some(FileStat { size: 9, ..stat }),
            read_ns: 3,
            tracked: [9; 16],
            repository: false,
            entries: vec![("a.txt".into(), false), ("sub".into(), true), ("ünï".into(), false)],
        };
        assert_eq!(Dir::decode(&dir.encode()), Some(dir.clone()));
        let none = Dir { ignore: None, repository: true, entries: Vec::new(), ..dir.clone() };
        assert_eq!(Dir::decode(&none.encode()), Some(none));
    }

    #[test]
    fn a_damaged_or_hostile_record_is_left_out() {
        let dir = Dir {
            rules: [0; 16],
            stat: FileStat::default(),
            ignore: None,
            read_ns: 0,
            tracked: [0; 16],
            repository: false,
            entries: vec![("a".into(), false)],
        };
        let bytes = dir.encode();
        assert_eq!(Dir::decode(&bytes[..bytes.len() - 1]), None, "cut short");
        let mut other = bytes.clone();
        other[0] = FORMAT + 1;
        assert_eq!(Dir::decode(&other), None, "another format");
        for name in ["..", "a/b", ""] {
            let hostile = Dir { entries: vec![(name.into(), true)], ..dir.clone() };
            assert_eq!(Dir::decode(&hostile.encode()), None, "{name:?}");
        }
        let mut cache = Cache::default();
        cache.take_stored([("../up".to_owned(), bytes.clone()), ("ok".to_owned(), bytes)]);
        assert_eq!(cache.dirs.keys().collect::<Vec<_>>(), ["ok"]);
    }

    #[test]
    fn a_record_holds_only_once_what_it_saw_had_settled() {
        let stat = FileStat { mtime_ns: 10_000_000_000, ..FileStat::default() };
        let record = |read_ns| Dir {
            rules: [0; 16],
            stat,
            ignore: None,
            read_ns,
            tracked: [0; 16],
            repository: false,
            entries: Vec::new(),
        };
        assert!(record(13_000_000_000).holds(&[0; 16], &stat, None, &[0; 16]));
        assert!(!record(11_000_000_000).holds(&[0; 16], &stat, None, &[0; 16]), "read within 2 s of its change");
        assert!(!record(13_000_000_000).holds(&[1; 16], &stat, None, &[0; 16]), "other rules");
        assert!(!record(13_000_000_000).holds(&[0; 16], &stat, None, &[1; 16]), "other files tracked");
        let touched = FileStat { ctime_ns: 1, ..stat };
        assert!(!record(13_000_000_000).holds(&[0; 16], &touched, None, &[0; 16]), "its mtime put back");
        assert!(!record(13_000_000_000).holds(&[0; 16], &stat, Some(&stat), &[0; 16]), "an ignore file added");
    }
}
