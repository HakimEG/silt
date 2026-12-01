//! What one scan of a checkout took in, to warn when it's so much that a
//! dependency or cache directory most likely isn't ignored yet (#221).
//!
//! A scan is a first capture, or the watcher's batches added up until
//! [`QUIET`] passes with nothing new. Only files new to the thread count,
//! measured from their stat when the scan is planned, before any is read.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// New files in one scan that warn.
pub(crate) const FILES: u64 = 5_000;
/// New bytes in one scan that warn, counting only files of at most
/// [`SMALL`].
pub(crate) const BYTES: u64 = 1 << 30;
/// The largest file whose bytes count: larger binaries are held by
/// reference to the working file (ADR 0154), so they cost no copy.
pub(crate) const SMALL: u64 = silt_proto::BLOB_CHUNK;
/// How long without new files ends a scan the watcher's batches make up.
pub(crate) const QUIET: Duration = Duration::from_secs(10 * 60);

/// What one scan takes in before it warns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Limits {
    pub files: u64,
    pub bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self { files: FILES, bytes: BYTES }
    }
}

impl Limits {
    /// [`FILES`] and [`BYTES`]; a debug build takes `SILT_LARGE_SCAN_FILES`
    /// instead of [`FILES`], so tests trip the warning with a few files.
    pub(crate) fn from_env() -> Self {
        let mut limits = Self::default();
        if cfg!(debug_assertions)
            && let Some(files) = std::env::var("SILT_LARGE_SCAN_FILES").ok().and_then(|files| files.parse().ok())
        {
            limits.files = files;
        }
        limits
    }
}

/// Files and bytes.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Count {
    pub files: u64,
    pub bytes: u64,
}

impl Count {
    fn add(&mut self, bytes: u64) {
        self.files += 1;
        self.bytes += bytes;
    }

    fn take(&mut self, other: Count) {
        self.files = self.files.saturating_sub(other.files);
        self.bytes = self.bytes.saturating_sub(other.bytes);
    }

    fn over(self, limits: Limits) -> bool {
        self.files >= limits.files || self.bytes >= limits.bytes
    }
}

/// The directory most new files came from, and what came from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Heaviest {
    pub dir: String,
    pub count: Count,
}

/// What a checkout's current scan took in.
#[derive(Debug, Default)]
pub(crate) struct Tally {
    limits: Limits,
    total: Count,
    /// Every directory a new file is under, at each depth, by its path
    /// without a trailing `/`.
    dirs: HashMap<String, Count>,
    last: Option<Instant>,
}

impl Tally {
    pub(crate) fn new(limits: Limits) -> Self {
        Self { limits, ..Self::default() }
    }

    /// Counts a new file at `path`, of `size` bytes, starting a new scan
    /// when the last file came longer than [`QUIET`] ago.
    pub(crate) fn add(&mut self, path: &str, size: u64, now: Instant) {
        if self.last.is_some_and(|last| now.duration_since(last) > QUIET) {
            *self = Self::new(self.limits);
        }
        self.last = Some(now);
        let bytes = if size <= SMALL { size } else { 0 };
        self.total.add(bytes);
        let mut end = 0;
        while let Some(slash) = path[end..].find('/') {
            end += slash;
            self.dirs.entry(path[..end].to_owned()).or_default().add(bytes);
            end += 1;
        }
    }

    pub(crate) fn total(&self) -> Count {
        self.total
    }

    /// Whether this scan took in enough to warn.
    pub(crate) fn over(&self) -> bool {
        self.total.over(self.limits)
    }

    /// Leaves out what came from `dir`, which was ignored or is meant to be
    /// recorded.
    pub(crate) fn drop_dir(&mut self, dir: &str) {
        let Some(count) = self.dirs.get(dir).copied() else {
            return;
        };
        let inside = format!("{dir}/");
        self.dirs.retain(|path, _| path != dir && !path.starts_with(&inside));
        let mut end = 0;
        while let Some(slash) = dir[end..].find('/') {
            end += slash;
            if let Some(parent) = self.dirs.get_mut(&dir[..end]) {
                parent.take(count);
            }
            end += 1;
        }
        self.total.take(count);
        self.dirs.retain(|_, count| count.files > 0);
    }

    /// From the root down, the child directory holding more than half of
    /// what its parent holds, until none does; `None` when the root's files
    /// are spread out. Measured in bytes when only bytes are over, else in
    /// files.
    pub(crate) fn heaviest(&self) -> Option<Heaviest> {
        let by_bytes = self.total.files < self.limits.files && self.total.bytes >= self.limits.bytes;
        let measure = |count: &Count| if by_bytes { count.bytes } else { count.files };
        let mut children: HashMap<&str, Vec<(&str, Count)>> = HashMap::new();
        for (path, count) in &self.dirs {
            let parent = path.rfind('/').map_or("", |slash| &path[..slash]);
            children.entry(parent).or_default().push((path, *count));
        }
        let (mut at, mut held) = ("", self.total);
        loop {
            let next = children
                .get(at)
                .and_then(|under| under.iter().max_by(|a, b| measure(&a.1).cmp(&measure(&b.1)).then(b.0.cmp(a.0))));
            match next {
                Some((dir, count)) if measure(count) * 2 > measure(&held) => (at, held) = (dir, *count),
                _ => break,
            }
        }
        (!at.is_empty()).then(|| Heaviest { dir: at.to_owned(), count: held })
    }
}

/// The rule that ignores exactly the directory `dir` from the checkout's
/// root.
pub(crate) fn rule(dir: &str) -> String {
    format!("{}/", silt_git::conventions::ignore_rule(dir))
}

/// Whether `dir` may name a directory of a checkout: relative, `/`
/// separated, with no `.` or `..` part, and nothing git keeps.
pub(crate) fn is_dir_name(dir: &str) -> bool {
    !dir.is_empty()
        && !dir.starts_with('/')
        && !dir.contains('\\')
        && !dir.contains('\0')
        && dir.split('/').all(|part| !part.is_empty() && part != "." && part != ".." && part != ".git")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tally(files: &[(&str, u64)]) -> Tally {
        let (mut tally, now) = (Tally::default(), Instant::now());
        for (path, size) in files {
            tally.add(path, *size, now);
        }
        tally
    }

    fn many(prefix: &str, count: usize, size: u64) -> Vec<(String, u64)> {
        (0..count).map(|n| (format!("{prefix}{}/f{n}.js", n % 40), size)).collect()
    }

    fn of(files: &[(String, u64)]) -> Vec<(&str, u64)> {
        files.iter().map(|(path, size)| (path.as_str(), *size)).collect()
    }

    #[test]
    fn it_names_the_directory_holding_most_new_files_and_stops_where_none_holds_half() {
        let mut files = many("web/node_modules/pkg", 6_000, 100);
        files.extend(many("src/part", 300, 100));
        let tally = tally(&of(&files));
        assert!(tally.over());
        let heaviest = tally.heaviest().expect("one directory holds most");
        assert_eq!(heaviest.dir, "web/node_modules");
        assert_eq!(heaviest.count, Count { files: 6_000, bytes: 600_000 });
    }

    #[test]
    fn under_both_thresholds_it_does_not_warn() {
        let files = many("node_modules/pkg", (FILES - 1) as usize, 1_000);
        assert!(!tally(&of(&files)).over());
    }

    #[test]
    fn spread_out_files_name_no_directory() {
        let files: Vec<(String, u64)> = (0..6_000).map(|n| (format!("d{}/f{n}", n % 10), 1)).collect();
        let tally = tally(&of(&files));
        assert!(tally.over());
        assert_eq!(tally.heaviest(), None);
    }

    #[test]
    fn bytes_count_only_files_that_are_copied_and_lead_when_only_they_are_over() {
        let mut files = vec![(".cache/huggingface/model.bin".to_owned(), 4 << 30)];
        files.extend((0..200).map(|n| (format!(".cache/hub/blob{n}"), 6 << 20)));
        files.extend((0..1_000).map(|n| (format!("notes/n{n}.md"), 10)));
        let tally = tally(&of(&files));
        assert_eq!(tally.total(), Count { files: 1_201, bytes: 200 * (6 << 20) + 10_000 });
        assert!(tally.over());
        assert_eq!(tally.heaviest().map(|heaviest| heaviest.dir), Some(".cache/hub".to_owned()));
    }

    #[test]
    fn lower_limits_warn_sooner_and_survive_a_new_scan() {
        let limits = Limits { files: 50, ..Limits::default() };
        let (mut tally, now) = (Tally::new(limits), Instant::now());
        for n in 0..49 {
            tally.add(&format!("node_modules/f{n}"), 1, now);
        }
        assert!(!tally.over());
        tally.add("node_modules/f49", 1, now);
        assert!(tally.over());
        tally.add("node_modules/late", 1, now + QUIET + Duration::from_secs(1));
        assert_eq!(tally.limits, limits, "a new scan keeps the limits");
    }

    #[test]
    fn a_quiet_spell_starts_a_new_scan() {
        let (mut tally, now) = (Tally::default(), Instant::now());
        for n in 0..4_000 {
            tally.add(&format!("node_modules/f{n}"), 1, now);
        }
        for n in 0..2_000 {
            tally.add(&format!("node_modules/g{n}"), 1, now + Duration::from_secs(60));
        }
        assert!(tally.over(), "batches a minute apart are one scan");
        tally.add("node_modules/late", 1, now + Duration::from_secs(60) + QUIET + Duration::from_secs(1));
        assert_eq!(tally.total().files, 1);
    }

    #[test]
    fn dropping_a_directory_leaves_the_rest() {
        let mut files = many("a/node_modules/p", 5_500, 1);
        files.extend(many("a/vendor/p", 5_500, 1));
        let mut tally = tally(&of(&files));
        assert_eq!(tally.heaviest().map(|heaviest| heaviest.dir), Some("a".to_owned()), "neither under a holds half");
        tally.drop_dir("a/node_modules");
        assert_eq!(tally.total().files, 5_500);
        assert_eq!(tally.heaviest().map(|heaviest| heaviest.dir), Some("a/vendor".to_owned()));
        tally.drop_dir("a/vendor");
        assert!(!tally.over());
    }

    #[test]
    fn the_rule_is_anchored_escaped_and_for_a_directory() {
        assert_eq!(rule("web/node_modules"), "/web/node_modules/");
        assert_eq!(rule("odd[1]*"), "/odd\\[1]\\*/");
    }

    #[test]
    fn only_plain_relative_directories_are_names() {
        for good in ["node_modules", "web/node_modules", ".cache"] {
            assert!(is_dir_name(good), "{good}");
        }
        for bad in ["", "/etc", "a/../b", "./a", "a//b", ".git", "a/.git", "a\\b"] {
            assert!(!is_dir_name(bad), "{bad}");
        }
    }
}

mod core_side {
    use std::collections::{HashMap, HashSet};
    use std::time::Instant;

    use silt_store::{BlobStore, CheckoutId};

    use super::{is_dir_name, rule};
    use crate::core::{Core, CoreError};
    use crate::disk;
    use crate::protocol::{IgnorePlace, LargeScan, LargeScanIgnored, LargeScans, RecordedDir};

    fn under(path: &str, dir: &str) -> bool {
        path.strip_prefix(dir).is_some_and(|rest| rest.starts_with('/'))
    }

    impl Core {
        async fn dismissed_dirs(&mut self) -> Result<&mut HashMap<String, HashSet<String>>, CoreError> {
            if self.large_scan_dismissed.is_none() {
                let mut dismissed: HashMap<String, HashSet<String>> = HashMap::new();
                for (project, dir) in self.store.large_scan_dismissals().await? {
                    dismissed.entry(project).or_default().insert(dir);
                }
                self.large_scan_dismissed = Some(dismissed);
            }
            Ok(self.large_scan_dismissed.as_mut().expect("loaded above"))
        }

        fn project_of(&self, checkout_id: CheckoutId) -> Option<String> {
            let thread = self.checkouts.get(&checkout_id)?.record.thread;
            self.threads.get(&thread).map(|record| record.repo.clone())
        }

        /// Counts the files of `worklist` new to the thread into its
        /// checkout's scan, by the size `sizes` has from the listing, else
        /// by a stat. Files under a directory the project is meant to
        /// record don't count.
        pub(crate) async fn tally_scan(
            &mut self,
            checkout_id: CheckoutId,
            worklist: &[String],
            sizes: &HashMap<String, u64>,
        ) -> Result<(), CoreError> {
            let checkout = self.checkout(checkout_id)?;
            let (root, entries) = (&checkout.record.path, checkout.bridge.entries());
            // Counted when the first capture was planned, and still to read.
            let queued: HashSet<&str> =
                self.first_captures.get(&checkout_id).map(|queue| queue.iter().map(String::as_str).collect()).unwrap_or_default();
            let new: Vec<(&String, u64)> = worklist
                .iter()
                .filter(|path| !entries.contains_key(*path) && !queued.contains(path.as_str()))
                .filter_map(|path| {
                    let size = match sizes.get(path) {
                        Some(size) => *size,
                        None => disk::stat(root, path).ok().flatten()?.0,
                    };
                    Some((path, size))
                })
                .collect();
            if new.is_empty() {
                return Ok(());
            }
            let new: Vec<(String, u64)> = new.into_iter().map(|(path, size)| (path.clone(), size)).collect();
            let project = self.project_of(checkout_id).unwrap_or_default();
            let dismissed = self.dismissed_dirs().await?.get(&project).cloned().unwrap_or_default();
            let limits = self.large_scan_limits;
            let (tally, now) = (self.large_scans.entry(checkout_id).or_insert_with(|| super::Tally::new(limits)), Instant::now());
            for (path, size) in new {
                if !dismissed.iter().any(|dir| under(&path, dir)) {
                    tally.add(&path, size, now);
                }
            }
            Ok(())
        }

        /// The scans over a threshold, and what projects are meant to record.
        pub(crate) async fn large_scans_view(&mut self) -> Result<LargeScans, CoreError> {
            let mut dismissed: Vec<RecordedDir> = self
                .dismissed_dirs()
                .await?
                .iter()
                .flat_map(|(repo, dirs)| dirs.iter().map(|dir| RecordedDir { repo: repo.clone(), dir: dir.clone() }))
                .collect();
            dismissed.sort_by(|a, b| (&a.repo, &a.dir).cmp(&(&b.repo, &b.dir)));
            let mut scans: Vec<LargeScan> = self
                .large_scans
                .iter()
                .filter(|(_, tally)| tally.over())
                .filter_map(|(checkout_id, tally)| {
                    let checkout = self.checkouts.get(checkout_id)?;
                    let repo = self.threads.get(&checkout.record.thread)?.repo.clone();
                    let (total, heaviest) = (tally.total(), tally.heaviest());
                    Some(LargeScan {
                        repo,
                        thread: checkout.record.thread.to_string(),
                        files: total.files,
                        bytes: total.bytes,
                        dir_files: heaviest.as_ref().map_or(0, |heaviest| heaviest.count.files),
                        dir_bytes: heaviest.as_ref().map_or(0, |heaviest| heaviest.count.bytes),
                        dir: heaviest.map(|heaviest| heaviest.dir),
                        folder: checkout.repo.is_folder(),
                    })
                })
                .collect();
            scans.sort_by(|a, b| (&a.repo, &a.thread).cmp(&(&b.repo, &b.thread)));
            Ok(LargeScans { scans, dismissed })
        }

        /// Ignores `dir`, which a large scan of a checkout of `thread` named,
        /// and takes its files out of the thread through a rescan. In the
        /// root `.gitignore`, written as the thread's change, or in the
        /// clone's own exclude file, the only one a folder without git has.
        pub(crate) async fn ignore_large_scan(
            &mut self,
            thread: &str,
            dir: &str,
            place: IgnorePlace,
        ) -> Result<LargeScanIgnored, CoreError> {
            if !is_dir_name(dir) {
                return Err(CoreError::Invalid(format!("{dir} isn't a directory of a checkout")));
            }
            let thread = self.find_thread(thread)?;
            let checkout_id = self
                .checkouts
                .iter()
                .find(|(id, checkout)| {
                    checkout.record.thread == thread
                        && self.large_scans.get(id).and_then(super::Tally::heaviest).is_some_and(|heaviest| heaviest.dir == dir)
                })
                .map(|(id, _)| *id)
                .ok_or_else(|| CoreError::Invalid(format!("no scan of this thread here names {dir}")))?;
            let held = |core: &Self| {
                core.checkout(checkout_id)
                    .map(|checkout| checkout.bridge.entries().keys().filter(|path| under(path, dir)).count())
            };
            let before = held(self)?;
            // Not yet read by a first capture: left unread.
            let mut unread = 0;
            if let Some(queue) = self.first_captures.get_mut(&checkout_id) {
                let queued = queue.len();
                queue.retain(|path| !under(path, dir));
                unread = queued - queue.len();
            }
            if let Some(listed) = self.as_listed.get_mut(&checkout_id) {
                listed.retain(|path, _| !under(path, dir));
            }
            let checkout = self.checkout(checkout_id)?;
            let (root, folder, rule) = (checkout.record.path.clone(), checkout.repo.is_folder(), rule(dir));
            let file = if place == IgnorePlace::Gitignore && !folder {
                add_to_gitignore(&root, &rule)?;
                self.ingest_paths(checkout_id, vec![root.join(".gitignore")]).await?;
                Some(".gitignore".to_owned())
            } else {
                silt_git::conventions::exclude_rules(&checkout.repo, std::slice::from_ref(&rule))?;
                self.rescan(checkout_id).await?;
                (!folder).then(|| ".git/info/exclude".to_owned())
            };
            if let Some(tally) = self.large_scans.get_mut(&checkout_id) {
                tally.drop_dir(dir);
            }
            let files = (before.saturating_sub(held(self)?) + unread) as u64;
            Ok(LargeScanIgnored { rule, file, files })
        }

        /// Notes that `repo` is meant to record `dir`, so its scans leave it
        /// out; without `dir`, forgets the current scans of `repo`.
        pub(crate) async fn dismiss_large_scan(&mut self, repo: &str, dir: Option<&str>) -> Result<(), CoreError> {
            let checkouts: Vec<CheckoutId> =
                self.checkouts.keys().copied().filter(|id| self.project_of(*id).as_deref() == Some(repo)).collect();
            let Some(dir) = dir else {
                for id in checkouts {
                    self.large_scans.remove(&id);
                }
                return Ok(());
            };
            if !is_dir_name(dir) {
                return Err(CoreError::Invalid(format!("{dir} isn't a directory of a checkout")));
            }
            self.store.dismiss_large_scan(repo, dir).await?;
            self.dismissed_dirs().await?.entry(repo.to_owned()).or_default().insert(dir.to_owned());
            for id in checkouts {
                if let Some(tally) = self.large_scans.get_mut(&id) {
                    tally.drop_dir(dir);
                }
            }
            Ok(())
        }

        /// Lets scans of `repo` warn about `dir` again.
        pub(crate) async fn warn_again(&mut self, repo: &str, dir: &str) -> Result<(), CoreError> {
            self.store.undismiss_large_scan(repo, dir).await?;
            if let Some(dirs) = self.dismissed_dirs().await?.get_mut(repo) {
                dirs.remove(dir);
            }
            Ok(())
        }
    }

    /// Adds `rule` to the checkout's root `.gitignore`, a file the thread may
    /// write, unless it's there; refuses to write when the file changed
    /// while it was read.
    fn add_to_gitignore(root: &std::path::Path, rule: &str) -> Result<(), CoreError> {
        const GITIGNORE: &str = ".gitignore";
        if !silt_checkout::is_writable(GITIGNORE) {
            return Err(CoreError::Invalid("this machine can't write .gitignore".into()));
        }
        let full = root.join(GITIGNORE);
        let existing = match std::fs::symlink_metadata(&full) {
            Ok(metadata) if metadata.is_file() => std::fs::read(&full)?,
            Ok(_) => return Err(CoreError::Invalid(".gitignore isn't a regular file".into())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error.into()),
        };
        let text = String::from_utf8_lossy(&existing);
        if text.lines().any(|line| line.trim_end() == rule) {
            return Ok(());
        }
        let mut new = text.into_owned();
        if !new.is_empty() && !new.ends_with('\n') {
            new.push('\n');
        }
        new.push_str(rule);
        new.push('\n');
        let was = (!existing.is_empty() || full.exists()).then(|| BlobStore::hash(&existing));
        let written = disk::replace(root, GITIGNORE, &mut new.as_bytes(), false, |now| now == was)?;
        if written.is_none() {
            return Err(CoreError::Invalid(".gitignore changed while it was read; try again".into()));
        }
        Ok(())
    }
}
