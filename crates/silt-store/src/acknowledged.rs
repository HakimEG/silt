//! Which families' home servers have a blob (ADR 0155): eviction drops a
//! blob only when every family naming it can fetch it again.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use silt_types::{BlobHash, FamilyId};

use crate::rows::Lazy;

/// The rows of `acknowledged_blobs` in the store's database. A database
/// without the table, as a server's, notes nothing.
#[derive(Debug, Clone)]
pub(crate) struct Acknowledgements {
    reader: Lazy,
    writer: Lazy,
    exists: Arc<OnceLock<bool>>,
}

impl Acknowledgements {
    pub(crate) fn new(database: PathBuf) -> Self {
        Self { reader: Lazy::reading(database.clone()), writer: Lazy::writing(database), exists: Arc::default() }
    }

    pub(crate) fn exists(&self) -> bool {
        if let Some(exists) = self.exists.get() {
            return *exists;
        }
        let found = self.reader.with(|connection| {
            connection
                .prepare_cached("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'acknowledged_blobs'")?
                .exists([])
        });
        match found {
            Ok(found) => *self.exists.get_or_init(|| found),
            Err(_) => false,
        }
    }

    pub(crate) fn put(&self, family: FamilyId, hashes: &[BlobHash]) -> io::Result<()> {
        if !self.exists() || hashes.is_empty() {
            return Ok(());
        }
        let family = family.0.to_be_bytes();
        self.writer.with(|connection| {
            let transaction = connection.transaction()?;
            {
                let mut insert = transaction
                    .prepare_cached("INSERT OR IGNORE INTO acknowledged_blobs (hash, family_id) VALUES (?1, ?2)")?;
                for hash in hashes {
                    insert.execute(rusqlite::params![hash.0.as_slice(), family.as_slice()])?;
                }
            }
            transaction.commit()
        })
    }

    /// Every blob noted, with the families whose servers have it.
    pub(crate) fn all(&self) -> io::Result<HashMap<BlobHash, HashSet<FamilyId>>> {
        if !self.exists() {
            return Ok(HashMap::new());
        }
        self.reader.with(|connection| {
            let mut statement = connection.prepare("SELECT hash, family_id FROM acknowledged_blobs")?;
            let rows = statement.query_map([], |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?)))?;
            let mut found: HashMap<BlobHash, HashSet<FamilyId>> = HashMap::new();
            for row in rows {
                let (hash, family) = row?;
                if let (Ok(hash), Ok(family)) = (<[u8; 32]>::try_from(hash), <[u8; 16]>::try_from(family)) {
                    found.entry(BlobHash(hash)).or_default().insert(FamilyId(u128::from_be_bytes(family)));
                }
            }
            Ok(found)
        })
    }

    pub(crate) fn remove(&self, hash: BlobHash) -> io::Result<()> {
        if !self.exists() {
            return Ok(());
        }
        self.writer.with(|connection| {
            connection.prepare_cached("DELETE FROM acknowledged_blobs WHERE hash = ?1")?.execute([hash.0.as_slice()]).map(drop)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use crate::{BlobStore, READ_TOUCH, Store};

    use super::*;

    fn large(seed: u8) -> Vec<u8> {
        (0..64 * 1024).map(|index: usize| (index as u8).wrapping_mul(seed)).collect()
    }

    fn age(blobs: &BlobStore, hash: BlobHash, by: Duration) {
        let file = blobs.kept_files().expect("lists").into_iter().find(|file| file.hash == hash).expect("a file");
        let path = std::fs::read_dir(blobs.root().join(&hash.to_string()[..2]))
            .expect("dir")
            .flatten()
            .map(|entry| entry.path())
            .find(|path| !path.file_name().is_some_and(|name| name.to_string_lossy().starts_with('.')))
            .expect("its file");
        let then = file.used - by;
        std::fs::File::options().write(true).open(path).expect("opens").set_modified(then).expect("ages");
    }

    #[tokio::test]
    async fn what_a_server_has_is_noted_per_family_and_goes_with_the_blob() {
        let dir = tempfile::tempdir().expect("dir");
        let store = Store::open(dir.path()).await.expect("opens");
        let blobs = store.blobs();
        let (one, two) = (FamilyId(1), FamilyId(2));
        for (thread, family) in [(1, one), (2, two)] {
            let record = crate::ThreadRecord {
                id: silt_types::ThreadId(thread),
                family,
                repo_root: dir.path().to_owned(),
                repo: "example.com/repo".into(),
                created_ms: 1,
                owner: String::new(),
            };
            store.create_thread(&record).await.expect("thread");
        }
        let hash = blobs.put(&large(3)).await.expect("put");
        blobs.acknowledge(one, vec![hash]).await.expect("notes");
        blobs.acknowledge(two, vec![hash]).await.expect("notes");
        blobs.acknowledge(one, vec![hash]).await.expect("notes again");
        assert_eq!(blobs.acknowledged().await.expect("reads")[&hash], HashSet::from([one, two]));
        blobs.remove(hash).await.expect("removes");
        assert!(blobs.acknowledged().await.expect("reads").is_empty());
    }

    #[tokio::test]
    async fn a_read_makes_a_stale_file_new_again() {
        let dir = tempfile::tempdir().expect("dir");
        let store = Store::open(dir.path()).await.expect("opens");
        let blobs = store.blobs();
        let hash = blobs.put(&large(5)).await.expect("put");
        age(blobs, hash, READ_TOUCH * 3);
        let before = blobs.kept_files().expect("lists")[0].used;
        blobs.get(hash).await.expect("reads");
        let after = blobs.kept_files().expect("lists")[0].used;
        assert!(after > before + READ_TOUCH, "read again: {before:?} to {after:?}");
    }

    #[tokio::test]
    async fn eviction_takes_a_file_unused_since_and_its_held_note_but_not_one_read_meanwhile() {
        let dir = tempfile::tempdir().expect("dir");
        let store = Store::open(dir.path()).await.expect("opens");
        let blobs = store.blobs();
        let (old, read) = (blobs.put(&large(7)).await.expect("put"), blobs.put(&large(9)).await.expect("put"));
        let small = blobs.put(b"a row").await.expect("put");
        blobs.hold_upload(old, "family").await.expect("holds");
        for hash in [old, read] {
            age(blobs, hash, Duration::from_secs(3 * 60 * 60));
        }
        let cutoff = SystemTime::now() - Duration::from_secs(60 * 60);
        blobs.get(read).await.expect("read since");
        let size = blobs.size_on_disk(old).expect("stored");
        assert_eq!(blobs.evict(old, cutoff).await.expect("evicts"), Some(size));
        assert_eq!(blobs.evict(read, cutoff).await.expect("tries"), None, "read since the cutoff");
        assert_eq!(blobs.evict(small, cutoff).await.expect("tries"), None, "rows aren't files");
        assert!(!blobs.contains(old) && blobs.contains(read) && blobs.contains(small));
        assert!(!blobs.is_held(old), "the note goes with the blob");
        assert_eq!(blobs.kept_files().expect("lists").len(), 1);
    }
}
