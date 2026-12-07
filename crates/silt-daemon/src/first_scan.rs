//! A new thread's first scan of its checkout starts from a listing (#333).
//! Files that still hold `HEAD`'s content, as the folder's records or
//! `git status` say, are recorded as matching the import without being
//! read; capture reads only the rest.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use silt_checkout::{DiskEntry, ImportFile};
use silt_git::{ListedFile, Repo};
use silt_os::FileStat;
use silt_store::{CheckoutId, FolderFile};
use silt_types::{BlobHash, GitOid};
use tracing::warn;

use crate::core::{Core, CoreError, Event, Planned};
use crate::disk;

/// A listed file found to equal `HEAD`'s.
#[derive(Debug, PartialEq, Eq)]
struct Same<'a> {
    path: &'a str,
    stat: FileStat,
    executable: bool,
    oid: GitOid,
    hash: Option<BlobHash>,
    /// The folder's records already said so.
    recorded: bool,
}

/// Whether the folder's row for a file says it holds `oid`, with `stat`.
fn recorded_as(rows: &HashMap<String, FolderFile>, path: &str, stat: &FileStat, oid: GitOid) -> Option<FolderFile> {
    rows.get(path).filter(|row| row.holds_for(stat) && row.oid == Some(oid)).copied()
}

/// The tracked files of `listing` the folder's rows can't vouch for, which
/// git is asked about.
fn unanswered(listing: &[ListedFile], head: &HashMap<&str, GitOid>, rows: &HashMap<String, FolderFile>) -> bool {
    listing.iter().any(|file| match (head.get(file.path.as_str()), &file.stat) {
        (Some(oid), Some(stat)) => recorded_as(rows, &file.path, stat, *oid).is_none(),
        _ => false,
    })
}

/// The listed files that equal `HEAD`'s: those the rows say hold the same
/// object, and those `git status` didn't name (`differing`, when asked).
fn same_as_head<'a>(
    listing: &'a [ListedFile],
    head: &HashMap<&str, GitOid>,
    rows: &HashMap<String, FolderFile>,
    differing: Option<&HashSet<String>>,
) -> Vec<Same<'a>> {
    listing
        .iter()
        .filter_map(|file| {
            let (oid, stat) = (*head.get(file.path.as_str())?, file.stat?);
            let path = file.path.as_str();
            if let Some(row) = recorded_as(rows, path, &stat, oid) {
                return Some(Same { path, stat, executable: file.executable, oid, hash: row.hash, recorded: true });
            }
            let held = rows.get(path).filter(|row| row.holds_for(&stat)).and_then(|row| row.hash);
            differing.is_some_and(|differing| !differing.contains(path)).then_some(Same {
                path,
                stat,
                executable: file.executable,
                oid,
                hash: held,
                recorded: false,
            })
        })
        .collect()
}

impl Core {
    /// Records the files of a new thread's checkout that equal `files`,
    /// the `HEAD` it was imported from, without reading them, and leaves
    /// the listing taken for the scan that follows. Returns each listed
    /// file's stat.
    pub(crate) async fn list_first(
        &mut self,
        checkout_id: CheckoutId,
        files: &[ImportFile],
    ) -> Result<HashMap<String, FileStat>, CoreError> {
        let observed_ns = disk::now_ns();
        let listing = self.files_under(checkout_id, "").await?;
        let checkout = self.checkout(checkout_id)?;
        let (folder, family_id, thread) = (checkout.record.path.clone(), checkout.family, checkout.record.thread);
        let rows = self.store.folder_files(&folder).await?;
        let head: HashMap<&str, GitOid> = files.iter().map(|file| (file.path.as_str(), file.oid)).collect();
        let differing = if unanswered(&listing, &head, &rows) {
            let root = folder.clone();
            let asked = tokio::task::spawn_blocking(move || Repo::discover(&root)?.differing_from_head());
            match self.answering_views(asked).await.map_err(CoreError::from) {
                Ok(Ok(differing)) => Some(differing),
                Ok(Err(error)) => {
                    warn!(%error, "git status failed; the first scan reads every file");
                    None
                }
                Err(error) => {
                    warn!(%error, "git status failed; the first scan reads every file");
                    None
                }
            }
        } else {
            None
        };
        let same = same_as_head(&listing, &head, &rows, differing.as_ref());
        let family =
            self.families.get(&family_id).ok_or_else(|| CoreError::Invalid("the thread's family isn't loaded".into()))?;
        let (paths, version) = (family.thread_view(thread).paths(), family.thread_head(thread));
        let entries: Vec<(&str, DiskEntry)> = same
            .iter()
            .filter_map(|same| {
                let inode = *paths.get(same.path)?;
                let entry = DiskEntry {
                    inode,
                    hash: same.hash,
                    size: same.stat.size,
                    mtime_ns: same.stat.mtime_ns,
                    executable: same.executable,
                    version: version.clone(),
                };
                Some((same.path, entry))
            })
            .collect();
        let stored: Vec<_> = entries.iter().map(|(path, entry)| (*path, crate::core::stored_entry(entry))).collect();
        self.store.put_disk_files(checkout_id, &stored).await?;
        let bridge = &mut self.checkouts.get_mut(&checkout_id).expect("checked above").bridge;
        let unchanged: HashSet<String> = entries
            .into_iter()
            .map(|(path, entry)| {
                bridge.record_written(path, entry);
                path.to_owned()
            })
            .collect();
        let found: Vec<_> = same
            .iter()
            .filter(|same| !same.recorded)
            .map(|same| (same.path, FolderFile { stat: same.stat, hash: same.hash, oid: Some(same.oid), observed_ns }))
            .collect();
        let listed: HashSet<&str> = listing.iter().map(|file| file.path.as_str()).collect();
        let gone: Vec<&str> = rows.keys().map(String::as_str).filter(|path| !listed.contains(path)).collect();
        let kept = async {
            self.store.put_folder_files(&folder, &found).await?;
            self.store.forget_folder_files(&folder, &gone).await
        };
        if let Err(error) = kept.await {
            warn!(%error, "could not keep what the listing found in the folder");
        }
        let stats = listing.iter().filter_map(|file| Some((file.path.clone(), file.stat?))).collect();
        self.listed_first(checkout_id, listing, unchanged);
        Ok(stats)
    }

    /// Plans a new thread's first scan and leaves the reading to later
    /// turns, a chunk at a time, so the agent starts once its checkout is
    /// listed. `listed` is what the listing found.
    pub(crate) async fn defer_first_capture(
        &mut self,
        checkout_id: CheckoutId,
        listed: &HashMap<String, FileStat>,
    ) -> Result<(), CoreError> {
        let worklist = self.plan_first(checkout_id, listed).await?;
        if worklist.is_empty() {
            self.as_listed.remove(&checkout_id);
            return Ok(());
        }
        self.first_captures.insert(checkout_id, worklist.into());
        let _ = self.events.send(Event::FirstCapture { checkout: checkout_id });
        Ok(())
    }

    /// Reads a new thread's files now, as a process recording on its own
    /// does, by the same race rule as a daemon's later turns (ADR 0018).
    pub(crate) async fn capture_first_here(
        &mut self,
        checkout_id: CheckoutId,
        listed: &HashMap<String, FileStat>,
    ) -> Result<(), CoreError> {
        let worklist = self.plan_first(checkout_id, listed).await?;
        let read =
            self.ingest_planned(checkout_id, Planned { worklist, ignores_changed: false, unsettled: HashSet::new() }).await;
        self.as_listed.remove(&checkout_id);
        read
    }

    /// The files a new thread's first scan reads, each kept with the stat
    /// it was listed with for the race rule.
    async fn plan_first(
        &mut self,
        checkout_id: CheckoutId,
        listed: &HashMap<String, FileStat>,
    ) -> Result<Vec<String>, CoreError> {
        let root = self.checkout(checkout_id)?.record.path.clone();
        let planned = self.plan_ingest(checkout_id, vec![root]).await?;
        self.note_git_since(checkout_id).await?;
        let as_listed = planned.worklist.iter().map(|path| (path.clone(), listed.get(path).copied())).collect();
        self.as_listed.insert(checkout_id, as_listed);
        Ok(planned.worklist)
    }

    /// Reads the next chunk of a new thread's files; another turn reads the
    /// next, so hooks and requests are answered between them.
    pub(crate) async fn capture_first(&mut self, checkout_id: CheckoutId) {
        let Some(queue) = self.first_captures.get_mut(&checkout_id) else {
            return;
        };
        let chunk: Vec<String> = queue.drain(..queue.len().min(FIRST_CHUNK)).collect();
        let planned = Planned { worklist: chunk, ignores_changed: false, unsettled: HashSet::new() };
        if let Err(error) = self.ingest_planned(checkout_id, planned).await {
            warn!(%error, "could not record a new thread's files");
        }
        let more = self.first_captures.get(&checkout_id).is_some_and(|queue| !queue.is_empty());
        if more && self.checkouts.contains_key(&checkout_id) {
            let _ = self.events.send(Event::FirstCapture { checkout: checkout_id });
        } else {
            self.first_captures.remove(&checkout_id);
            self.as_listed.remove(&checkout_id);
            if let Ok(checkout) = self.checkout(checkout_id) {
                let family = checkout.family;
                self.snapshot_if_due(family).await;
            }
        }
    }

    /// Leaves out of `worklist` the files a new thread's first scan will
    /// still read that are as listed, so a rescan meanwhile, as a hook or
    /// the watcher's first look asks for, only stats them. Those changed
    /// since are read now, and no longer wait.
    pub(crate) fn leave_to_first_capture(&mut self, checkout_id: CheckoutId, worklist: &mut Vec<String>) {
        // A file kept as it was ahead of an edit still to be read is as it
        // was kept, whatever the edit has made of it since (ADR 0169).
        let mut kept = self.files.kept_ahead(checkout_id);
        if let Some(now) = &self.ahead_now {
            kept.extend(now.stats.iter().map(|(path, stat)| (path.clone(), (now.root.clone(), *stat))));
        }
        let (Some(queue), Some(listed), Some(checkout)) =
            (self.first_captures.get_mut(&checkout_id), self.as_listed.get(&checkout_id), self.checkouts.get(&checkout_id))
        else {
            return;
        };
        let root = &checkout.record.path;
        let as_listed = |path: &str| {
            let found = match kept.get(path) {
                Some((_, kept)) => Some(*kept),
                None => {
                    std::fs::symlink_metadata(root.join(path)).ok().filter(std::fs::Metadata::is_file).as_ref().map(FileStat::of)
                }
            };
            listed.get(path).is_some_and(|listed| *listed == found)
        };
        let waiting: HashSet<&str> = queue.iter().map(String::as_str).collect();
        let mut reading = HashSet::new();
        worklist.retain(|path| {
            if !waiting.contains(path.as_str()) {
                return true;
            }
            if as_listed(path) {
                return false;
            }
            reading.insert(path.clone());
            true
        });
        queue.retain(|queued| !reading.contains(queued));
    }

    /// How the race rule takes a new thread's file still to read, read with
    /// `found`'s stat (`None`: not there). It's asked once per file.
    pub(crate) fn race(&mut self, checkout_id: CheckoutId, path: &str, found: Option<FileStat>) -> Race {
        let Some(listed) = self.as_listed.get_mut(&checkout_id).and_then(|listed| listed.remove(path)) else {
            return Race::Not;
        };
        match listed {
            listed if listed == found => Race::AsListed,
            Some(listed) => Race::Changed(listed),
            None => Race::Not,
        }
    }

    /// Whether a new thread's listing found `path`, still to read.
    pub(crate) fn listed_present(&self, checkout_id: CheckoutId, path: &str) -> bool {
        self.as_listed.get(&checkout_id).is_some_and(|listed| matches!(listed.get(path), Some(Some(_))))
    }

    /// Reads the files a tool is about to edit, ahead of the rest of a new
    /// thread's first scan, so their content before the edit is the
    /// thread's base (#333).
    pub(crate) async fn capture_ahead(&mut self, checkout_id: CheckoutId, paths: &[PathBuf]) -> Result<(), CoreError> {
        let rows: Vec<CheckoutId> = std::iter::once(checkout_id).chain(self.sharing(checkout_id)).collect();
        for row in rows {
            let root = self.checkout(row)?.record.path.clone();
            let Some(queue) = self.first_captures.get_mut(&row) else {
                continue;
            };
            let ahead: Vec<PathBuf> = paths
                .iter()
                .filter_map(|path| {
                    let relative = checkout_relative(&root, path)?;
                    let waiting = queue.len();
                    queue.retain(|queued| *queued != relative);
                    (queue.len() != waiting).then(|| root.join(&relative))
                })
                .collect();
            if !ahead.is_empty() {
                self.ingest_paths(row, ahead).await?;
            }
        }
        Ok(())
    }
}

/// `path` as a checkout path under `root`, `/`-separated. An agent may name
/// it otherwise than the checkout's record does, as Windows' `\\?\` form or
/// through a link, so its canonical form is tried too.
pub(crate) fn checkout_relative(root: &Path, path: &Path) -> Option<String> {
    let of = |root: &Path, path: &Path| {
        let relative = path.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/");
        (!relative.is_empty()).then_some(relative)
    };
    of(root, &silt_os::simplified(path.to_owned())).or_else(|| {
        let (root, path) = (silt_os::canonicalize(root).ok()?, silt_os::canonicalize(path).ok()?);
        of(&root, &path)
    })
}

/// How a file of a new thread's first scan stands against its listing
/// (ADR 0146).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Race {
    /// Not one still to read: a change like any other.
    Not,
    /// As listed: the thread's base, the import's.
    AsListed,
    /// Changed since the listing found it with this stat: there, unread, as
    /// the import found it, then changed by whoever changed it.
    Changed(FileStat),
}

/// Files a turn of a new thread's first scan reads.
const FIRST_CHUNK: usize = 1024;

#[cfg(test)]
mod tests {
    use super::*;

    const OID: GitOid = GitOid([1; 20]);
    const OTHER: GitOid = GitOid([2; 20]);

    fn stat(mtime_ns: i64) -> FileStat {
        FileStat { size: 1, mtime_ns, ctime_ns: mtime_ns, ino: 7, mode: 0o100_644 }
    }

    fn listed(path: &str, mtime_ns: i64) -> ListedFile {
        ListedFile { path: path.to_owned(), stat: Some(stat(mtime_ns)), executable: false }
    }

    #[test]
    fn what_equals_head_is_found_from_the_folders_rows_or_git() {
        let listing = [listed("kept", 1), listed("changed", 1), listed("named", 1), listed("racy", 1), listed("new", 1)];
        let head: HashMap<&str, GitOid> = [("kept", OID), ("changed", OID), ("named", OID), ("racy", OID)].into();
        let row = |oid, mtime_ns, observed_ns| FolderFile {
            stat: stat(mtime_ns),
            hash: Some(BlobHash([3; 32])),
            oid: Some(oid),
            observed_ns,
        };
        let later = 10_000_000_000;
        let rows: HashMap<String, FolderFile> = [
            ("kept".to_owned(), row(OID, 1, later)),
            ("changed".to_owned(), row(OTHER, 1, later)),
            ("racy".to_owned(), row(OID, 1, 2)),
        ]
        .into();
        assert!(unanswered(&listing, &head, &rows));
        fn paths<'a>(same: &[Same<'a>]) -> Vec<(&'a str, bool, bool)> {
            same.iter().map(|same| (same.path, same.recorded, same.hash.is_some())).collect()
        }
        assert_eq!(paths(&same_as_head(&listing, &head, &rows, None)), [("kept", true, true)], "git not asked");
        let differing = HashSet::from(["named".to_owned()]);
        assert_eq!(
            paths(&same_as_head(&listing, &head, &rows, Some(&differing))),
            [("kept", true, true), ("changed", false, true), ("racy", false, false)],
            "a hash outlives the object it was found beside; a racy row's doesn't"
        );
        let answered: HashMap<&str, GitOid> = [("kept", OID)].into();
        assert!(!unanswered(&listing, &answered, &rows), "untracked files are read anyway");
    }
}

#[cfg(all(test, unix))]
mod paths {
    use super::*;

    #[test]
    fn a_file_named_through_a_link_to_the_checkout_is_the_checkouts() {
        let place = tempfile::tempdir().expect("temp dir");
        let root = place.path().join("checkout");
        std::fs::create_dir_all(root.join("src")).expect("mkdir");
        std::fs::write(root.join("src/main.rs"), "fn main() {}\n").expect("writes");
        std::os::unix::fs::symlink(&root, place.path().join("link")).expect("links");
        assert_eq!(checkout_relative(&root, &root.join("src/main.rs")).as_deref(), Some("src/main.rs"));
        let linked = place.path().join("link/src/main.rs");
        assert_eq!(checkout_relative(&root, &linked).as_deref(), Some("src/main.rs"));
        assert_eq!(checkout_relative(&root, &root), None, "the checkout itself isn't one of its files");
        assert_eq!(checkout_relative(&root, place.path()), None);
    }
}

#[cfg(test)]
mod deferred {
    use std::path::Path;

    use silt_log::{Author, FileView};
    use silt_store::Store;
    use silt_types::ActorId;
    use tokio::sync::mpsc;

    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(["-c", "user.name=test", "-c", "user.email=test@example.invalid"])
            .args(args)
            .current_dir(dir)
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_daemon_starts_the_agent_once_the_checkout_is_listed() {
        let (data, repo) = (tempfile::tempdir().expect("temp dir"), tempfile::tempdir().expect("temp dir"));
        let root = repo.path();
        git(root, &["init", "-q"]);
        for (path, text) in [("same.txt", "same\n"), ("edited.txt", "before\n"), ("gone.txt", "gone\n")] {
            std::fs::write(root.join(path), text).expect("writes");
        }
        git(root, &["add", "."]);
        git(root, &["commit", "-q", "-m", "init"]);
        std::fs::write(root.join("edited.txt"), "edited by hand\n").expect("writes");
        std::fs::remove_file(root.join("gone.txt")).expect("removes");
        std::fs::write(root.join("new.txt"), "new\n").expect("writes");
        std::fs::write(root.join("racing.txt"), "as listed\n").expect("writes");

        let store = Store::open(data.path()).await.expect("opens");
        let (events, mut inbox) = mpsc::unbounded_channel();
        let mut core = Core::load(store, ActorId(1), data.path(), events).await.expect("loads");
        let created = core.create_thread(root, false, false, None).await.expect("lists");
        let checkout = created.checkout_id;

        let entries = core.checkout(checkout).expect("held").bridge.entries();
        assert_eq!(entries.get("same.txt").map(|entry| entry.hash), Some(None), "recorded as git's, unread");
        let waiting: Vec<&str> = core.first_captures[&checkout].iter().map(String::as_str).collect();
        assert_eq!(waiting, ["edited.txt", "gone.txt", "new.txt", "racing.txt"], "nothing else is read");
        let before = core.families.get(&created.family).expect("held").log().len();

        // Changed after the listing, before it was read: not the base.
        std::fs::write(root.join("racing.txt"), "changed meanwhile, longer\n").expect("writes");
        // A tool about to edit a file has it read first.
        let at = core.checkout(checkout).expect("held").record.path.clone();
        core.capture_ahead(checkout, &[at.join("edited.txt")]).await.expect("reads ahead");
        assert!(!core.first_captures[&checkout].contains(&"edited.txt".to_owned()));
        let family = core.families.get(&created.family).expect("held");
        let ahead = &family.log()[before..];
        assert!(!ahead.is_empty() && ahead.iter().all(|delta| delta.author == Author::Import), "{ahead:?}");
        // A rescan meanwhile, as the watcher's first look or a hook asks for,
        // reads only what changed since the listing.
        core.rescan(checkout).await.expect("rescans");
        let waiting: Vec<&str> = core.first_captures[&checkout].iter().map(String::as_str).collect();
        assert_eq!(waiting, ["gone.txt", "new.txt"]);
        while let Ok(event) = inbox.try_recv() {
            if let Event::FirstCapture { checkout } = event {
                core.capture_first(checkout).await;
            }
        }
        assert!(core.first_captures.is_empty() && core.as_listed.is_empty());

        let family = core.families.get(&created.family).expect("held");
        let view = family.thread_view(created.thread);
        let text = |path: &str| match family.file(view.paths()[path]) {
            Some(FileView::Text(text)) => text,
            // New text is a base, however short (ADR 0152).
            Some(FileView::TextBlob(hash)) => String::from_utf8(core.store.blobs().read(hash).expect("stored")).expect("text"),
            other => panic!("{path} is {other:?}"),
        };
        assert_eq!(text("edited.txt"), "edited by hand\n");
        assert_eq!(text("new.txt"), "new\n");
        assert_eq!(text("racing.txt"), "changed meanwhile, longer\n");
        let authors: HashSet<String> = family.log()[before..].iter().map(|delta| format!("{:?}", delta.author)).collect();
        assert_eq!(authors, HashSet::from(["Import".to_owned(), "User".to_owned()]), "the racing file's change is the person's");

        let folder = core.store.folder_files(&core.checkout(checkout).expect("held").record.path).await.expect("reads");
        // Written just now, so read again by the rescan: the rows stay, but
        // don't vouch for them until they're older than the racy margin.
        assert!(folder.contains_key("same.txt") && folder["new.txt"].hash.is_some(), "kept for the next thread here");
    }

    /// What one delta of a first capture did: the file's path, who by,
    /// and what.
    type Did = (String, String, String);

    /// When a new thread's files are read.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Reading {
        /// In a daemon's later turns.
        Later,
        /// At once, as a process recording on its own does.
        Here,
        /// In later turns, after the watcher's rescan and the look it
        /// leaves for files too recent to trust.
        AfterRescans,
    }

    /// Creates a thread whose checkout changes after its listing, before
    /// the files are read, and returns what reading them recorded.
    async fn first_capture(reading: Reading) -> Vec<Did> {
        let (data, repo) = (tempfile::tempdir().expect("temp dir"), tempfile::tempdir().expect("temp dir"));
        let root = repo.path();
        git(root, &["init", "-q"]);
        for (path, text) in [("same.txt", "same\n"), ("edited.txt", "before\n")] {
            std::fs::write(root.join(path), text).expect("writes");
        }
        git(root, &["add", "."]);
        git(root, &["commit", "-q", "-m", "init"]);
        std::fs::write(root.join("edited.txt"), "edited by hand\n").expect("writes");
        std::fs::write(root.join("new.txt"), "new\n").expect("writes");
        std::fs::write(root.join("racing.txt"), "as listed\n").expect("writes");

        let store = Store::open(data.path()).await.expect("opens");
        let (events, mut inbox) = mpsc::unbounded_channel();
        let mut core = Core::load(store, ActorId(1), data.path(), events).await.expect("loads");
        let created = core.create_thread(root, false, false, None).await.expect("lists");
        let checkout = created.checkout_id;
        let before = core.families.get(&created.family).expect("held").log().len();

        std::fs::write(root.join("racing.txt"), "changed meanwhile, longer\n").expect("writes");
        std::fs::write(root.join("edited.txt"), "edited again, after the listing\n").expect("writes");
        if reading == Reading::AfterRescans {
            let root = core.checkout(checkout).expect("held").record.path.clone();
            core.ingest_changes(checkout, vec![root.clone()]).await.expect("rescans");
            assert!(core.settling.contains(&checkout), "git's files, just written, are left for a look");
            core.ingest_changes(checkout, vec![root]).await.expect("looks again");
        }
        if reading == Reading::Here {
            core.first_captures.remove(&checkout);
            let listed = core.as_listed.remove(&checkout).expect("waiting");
            let listed = listed.into_iter().filter_map(|(path, stat)| Some((path, stat?))).collect();
            core.capture_first_here(checkout, &listed).await.expect("reads");
        } else {
            while let Ok(event) = inbox.try_recv() {
                if let Event::FirstCapture { checkout } = event {
                    core.capture_first(checkout).await;
                }
            }
        }
        assert!(core.first_captures.is_empty() && core.as_listed.is_empty());

        let family = core.families.get(&created.family).expect("held");
        let names: HashMap<silt_crdt::InodeId, String> =
            family.thread_view(created.thread).paths().iter().map(|(path, inode)| (*inode, path.clone())).collect();
        family.log()[before..]
            .iter()
            .map(|delta| {
                let (path, what) = match &delta.op {
                    silt_log::Op::Create { name, content, .. } => (name.clone(), format!("create {content:?}")),
                    silt_log::Op::SetContent { inode, content } => (names[inode].clone(), format!("set {content:?}")),
                    silt_log::Op::Text { inode, .. } => (names[inode].clone(), "text".to_owned()),
                    op => (String::new(), format!("{op:?}")),
                };
                (path, format!("{:?}", delta.author), what)
            })
            .collect()
    }

    fn of<'a>(did: &'a [Did], path: &str) -> Vec<(&'a str, &'a str)> {
        did.iter().filter(|(of, ..)| of == path).map(|(_, author, what)| (author.as_str(), what.as_str())).collect()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_file_changed_after_the_listing_was_there_unrecorded_then_changed() {
        let did = first_capture(Reading::Later).await;
        let racing = of(&did, "racing.txt");
        assert_eq!(racing.len(), 2, "{did:?}");
        assert_eq!(racing[0], ("Import", "create Unrecorded { size: 10 }"), "found as listed, unread");
        assert!(racing[1].0 == "User" && racing[1].1.starts_with("set TextBlob("), "then changed: {racing:?}");
        let edited = of(&did, "edited.txt");
        assert_eq!(edited.len(), 2, "{did:?}");
        assert_eq!(edited[0], ("Import", "set Unrecorded { size: 15 }"), "not git's any more when listed");
        assert!(edited[1].0 == "User" && edited[1].1.starts_with("set TextBlob("), "then changed: {edited:?}");
        // Read as listed: what the thread started from, as before.
        let new = of(&did, "new.txt");
        assert!(matches!(new[..], [("Import", what)] if what.starts_with("create TextBlob(")), "{new:?}");
        assert!(of(&did, "same.txt").is_empty(), "git's, recorded unread at the listing");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_first_capture_without_a_daemon_records_the_same() {
        assert_eq!(first_capture(Reading::Here).await, first_capture(Reading::Later).await);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_watchers_rescans_before_the_first_capture_record_each_file_once_by_the_race_rule() {
        // The rescans read the files changed since the listing first, so
        // only the order differs.
        let (mut rescanned, mut later) = (first_capture(Reading::AfterRescans).await, first_capture(Reading::Later).await);
        rescanned.sort();
        later.sort();
        assert_eq!(rescanned, later);
    }
}
