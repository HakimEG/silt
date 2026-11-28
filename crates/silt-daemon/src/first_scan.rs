//! A new thread's first scan of its checkout starts from a listing (#333).
//! Files that still hold `HEAD`'s content, as the folder's records or
//! `git status` say, are recorded as matching the import without being
//! read; capture reads only the rest.

use std::collections::{HashMap, HashSet};

use silt_checkout::{DiskEntry, ImportFile};
use silt_git::{ListedFile, Repo};
use silt_os::FileStat;
use silt_store::{CheckoutId, FolderFile};
use silt_types::{BlobHash, GitOid};
use tracing::warn;

use crate::core::{Core, CoreError};
use crate::disk;

/// A listed file found to equal `HEAD`'s.
#[derive(Debug, PartialEq, Eq)]
struct Same<'a> {
    path: &'a str,
    stat: FileStat,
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
                return Some(Same { path, stat, oid, hash: row.hash, recorded: true });
            }
            let held = rows.get(path).filter(|row| row.holds_for(&stat)).and_then(|row| row.hash);
            differing.is_some_and(|differing| !differing.contains(path)).then_some(Same {
                path,
                stat,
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
    /// the listing taken for the scan that follows.
    pub(crate) async fn list_first(&mut self, checkout_id: CheckoutId, files: &[ImportFile]) -> Result<(), CoreError> {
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
        self.listed_first(checkout_id, listing, unchanged);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OID: GitOid = GitOid([1; 20]);
    const OTHER: GitOid = GitOid([2; 20]);

    fn stat(mtime_ns: i64) -> FileStat {
        FileStat { size: 1, mtime_ns, ctime_ns: mtime_ns, ino: 7, mode: 0o100_644 }
    }

    fn listed(path: &str, mtime_ns: i64) -> ListedFile {
        ListedFile { path: path.to_owned(), stat: Some(stat(mtime_ns)) }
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
