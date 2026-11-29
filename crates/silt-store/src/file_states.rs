//! Families' files' states, as rows of `file_states` (ADR 0151): a few
//! hundred bytes each, which a file each rounded up to a block of 4 KiB.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use silt_types::BlobHash;
use sqlx::{QueryBuilder, Sqlite};

use crate::{BlobStore, Store, StoreError};

/// Rows in each insert: three parameters each, well within SQLite's limit.
const ROWS_PER_INSERT: usize = 1000;

/// Reads files' states where a family uses a file, which may be on a
/// runtime's thread, so through a connection of its own that doesn't wait
/// on the pool's.
#[derive(Debug, Clone)]
pub struct FileStates {
    database: PathBuf,
    connection: Arc<Mutex<Option<rusqlite::Connection>>>,
    /// Where states were kept before, read until the daemon moves them in.
    legacy: BlobStore,
}

impl FileStates {
    pub(crate) fn new(database: PathBuf, legacy: PathBuf) -> Self {
        Self { database, connection: Arc::default(), legacy: BlobStore::recoverable(legacy) }
    }

    /// The state's bytes. One whose hash doesn't match counts as missing,
    /// so the family replays and stores it again.
    pub fn read(&self, hash: BlobHash) -> io::Result<Vec<u8>> {
        match self.row(hash)? {
            Some(bytes) if BlobStore::hash(&bytes) == hash => Ok(bytes),
            Some(_) => Err(io::Error::new(io::ErrorKind::NotFound, format!("file state {hash} was damaged"))),
            None => self.legacy.read(hash),
        }
    }

    pub fn contains(&self, hash: BlobHash) -> bool {
        self.with(|connection| {
            let mut statement = connection.prepare_cached("SELECT 1 FROM file_states WHERE hash = ?1")?;
            statement.exists([hash.0.as_slice()])
        })
        .unwrap_or(false)
            || self.legacy.contains(hash)
    }

    fn row(&self, hash: BlobHash) -> io::Result<Option<Vec<u8>>> {
        self.with(|connection| {
            let mut statement = connection.prepare_cached("SELECT data FROM file_states WHERE hash = ?1")?;
            let mut rows = statement.query([hash.0.as_slice()])?;
            rows.next()?.map(|row| row.get(0)).transpose()
        })
    }

    fn with<T>(&self, read: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<T>) -> io::Result<T> {
        let mut held = self.connection.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if held.is_none() {
            *held = Some(open(&self.database).map_err(io::Error::other)?);
        }
        read(held.as_ref().expect("opened above")).map_err(io::Error::other)
    }
}

fn open(database: &Path) -> rusqlite::Result<rusqlite::Connection> {
    use rusqlite::OpenFlags;
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let connection = rusqlite::Connection::open_with_flags(database, flags)?;
    connection.busy_timeout(Duration::from_secs(10))?;
    Ok(connection)
}

fn millis(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX))
}

fn hash_of(bytes: &[u8]) -> Result<BlobHash, StoreError> {
    Ok(BlobHash(bytes.try_into().map_err(|_| StoreError::Corrupt { what: "file state hash" })?))
}

/// Inserts `states`, renewing the time of those stored already and their
/// bytes, so a damaged one is mended. `keep` instead leaves a stored one as
/// it is, as moving older states in does.
async fn insert(tx: &mut sqlx::SqliteConnection, states: &[(BlobHash, &[u8], i64)], keep: bool) -> Result<(), StoreError> {
    for batch in states.chunks(ROWS_PER_INSERT) {
        let mut query = QueryBuilder::<Sqlite>::new("INSERT INTO file_states (hash, data, written_ms) ");
        query.push_values(batch, |mut row, (hash, data, written)| {
            row.push_bind(hash.0.as_slice()).push_bind(*data).push_bind(*written);
        });
        query.push(if keep {
            " ON CONFLICT (hash) DO NOTHING"
        } else {
            " ON CONFLICT (hash) DO UPDATE SET data = excluded.data, written_ms = excluded.written_ms"
        });
        query.build().execute(&mut *tx).await?;
    }
    Ok(())
}

impl Store {
    pub fn file_states(&self) -> &FileStates {
        &self.file_states
    }

    /// Stores a family's snapshot and the files' states it names that
    /// aren't stored yet, together, so it never names a state not stored.
    pub async fn put_snapshot_with_states(
        &self,
        family: silt_types::FamilyId,
        snapshot: &crate::Snapshot,
        states: &[&[u8]],
    ) -> Result<(), StoreError> {
        let now = millis(SystemTime::now());
        let rows: Vec<(BlobHash, &[u8], i64)> = states.iter().map(|data| (BlobStore::hash(data), *data, now)).collect();
        let mut tx = self.write_transaction().await?;
        insert(&mut tx, &rows, false).await?;
        crate::put_snapshot_in(&mut tx, family, snapshot).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Every file's state stored, and when it was last written.
    pub async fn stored_file_states(&self) -> Result<Vec<(BlobHash, SystemTime)>, StoreError> {
        let rows = sqlx::query!("SELECT hash, written_ms FROM file_states").fetch_all(&self.pool).await?;
        rows.into_iter()
            .map(|row| {
                let written = UNIX_EPOCH + Duration::from_millis(u64::try_from(row.written_ms).unwrap_or_default());
                Ok((hash_of(&row.hash)?, written))
            })
            .collect()
    }

    /// Removes the states among `hashes` last written before `before`, and
    /// says how many went; one stored again since stays.
    pub async fn remove_file_states(&self, hashes: &[BlobHash], before: SystemTime) -> Result<usize, StoreError> {
        let before = millis(before);
        let mut removed = 0;
        for batch in hashes.chunks(ROWS_PER_INSERT) {
            let mut query = QueryBuilder::<Sqlite>::new("DELETE FROM file_states WHERE written_ms < ");
            query.push_bind(before).push(" AND hash IN (");
            let mut each = query.separated(", ");
            for hash in batch {
                each.push_bind(hash.0.as_slice());
            }
            query.push(")");
            removed += query.build().execute(&self.pool).await?.rows_affected();
        }
        Ok(usize::try_from(removed).unwrap_or(usize::MAX))
    }

    /// Moves the states an earlier build kept in `files/` into the table,
    /// then removes the directory; says how many it moved. A state written
    /// since stays as it is. Cut short, it starts again where it was.
    pub async fn move_in_file_states(&self) -> Result<usize, StoreError> {
        let legacy = self.file_states.legacy.clone();
        if !tokio::fs::try_exists(legacy.root()).await? {
            return Ok(0);
        }
        let listed = legacy.list().await?;
        let mut moved = 0;
        for batch in listed.chunks(ROWS_PER_INSERT) {
            let reading = legacy.clone();
            let hashes: Vec<(BlobHash, SystemTime)> = batch.to_vec();
            let read: Vec<(BlobHash, Vec<u8>, i64)> = tokio::task::spawn_blocking(move || {
                hashes
                    .into_iter()
                    .filter_map(|(hash, written)| reading.read(hash).ok().map(|bytes| (hash, bytes, millis(written))))
                    .collect()
            })
            .await
            .map_err(io::Error::other)?;
            let rows: Vec<(BlobHash, &[u8], i64)> =
                read.iter().map(|(hash, bytes, written)| (*hash, bytes.as_slice(), *written)).collect();
            let mut tx = self.write_transaction().await?;
            insert(&mut tx, &rows, true).await?;
            tx.commit().await?;
            moved += rows.len();
        }
        tokio::fs::remove_dir_all(legacy.root()).await?;
        Ok(moved)
    }
}

#[cfg(test)]
mod tests {
    use silt_types::FamilyId;

    use super::*;
    use crate::Snapshot;

    fn snapshot() -> Snapshot {
        Snapshot { format: 7, covers: 3, data: b"snapshot".to_vec() }
    }

    async fn store(dir: &Path) -> Store {
        let store = Store::open(dir).await.expect("opens");
        let family = crate::id_bytes(1);
        sqlx::query("INSERT INTO families (id, created_ms) VALUES (?, 0)")
            .bind(family)
            .execute(&store.pool)
            .await
            .expect("a family");
        store
    }

    #[tokio::test]
    async fn a_snapshot_and_its_states_are_stored_together_and_read_one_at_a_time() {
        let dir = tempfile::tempdir().expect("dir");
        let store = store(dir.path()).await;
        let (a, b) = (b"state a".as_slice(), b"state b".as_slice());
        assert!(!store.file_states().contains(BlobStore::hash(a)), "read before the table has a row");
        store.put_snapshot_with_states(FamilyId(1), &snapshot(), &[a, b]).await.expect("stores");
        assert_eq!(store.snapshot(FamilyId(1)).await.expect("reads"), Some(snapshot()));
        let states = store.file_states();
        assert_eq!(states.read(BlobStore::hash(b)).expect("stored"), b);
        assert!(states.contains(BlobStore::hash(a)));
        assert!(!states.contains(BlobStore::hash(b"another")));
        assert_eq!(states.read(BlobStore::hash(b"another")).expect_err("not stored").kind(), io::ErrorKind::NotFound);
        assert!(!dir.path().join("files").exists(), "nothing is written under files/");
    }

    #[tokio::test]
    async fn a_damaged_state_counts_as_missing_until_stored_again() {
        let dir = tempfile::tempdir().expect("dir");
        let store = store(dir.path()).await;
        let state = b"state".as_slice();
        let hash = BlobStore::hash(state);
        store.put_snapshot_with_states(FamilyId(1), &snapshot(), &[state]).await.expect("stores");
        sqlx::query("UPDATE file_states SET data = ?").bind(b"other".as_slice()).execute(&store.pool).await.expect("damages");
        assert!(store.file_states().read(hash).is_err());
        store.put_snapshot_with_states(FamilyId(1), &snapshot(), &[state]).await.expect("stores again");
        assert_eq!(store.file_states().read(hash).expect("mended"), state);
    }

    #[tokio::test]
    async fn only_states_written_before_the_cutoff_are_removed() {
        let dir = tempfile::tempdir().expect("dir");
        let store = store(dir.path()).await;
        let (old, kept) = (b"old".as_slice(), b"kept".as_slice());
        store.put_snapshot_with_states(FamilyId(1), &snapshot(), &[old, kept]).await.expect("stores");
        let after = SystemTime::now() + Duration::from_secs(1);
        let listed = store.stored_file_states().await.expect("lists");
        assert_eq!(listed.len(), 2);
        assert!(listed.iter().all(|(_, written)| *written < after));
        let hashes = [BlobStore::hash(old), BlobStore::hash(kept)];
        assert_eq!(store.remove_file_states(&hashes, UNIX_EPOCH).await.expect("removes"), 0, "written since");
        assert_eq!(store.remove_file_states(&hashes[..1], after).await.expect("removes"), 1);
        assert!(!store.file_states().contains(hashes[0]));
        assert!(store.file_states().contains(hashes[1]));
    }

    #[tokio::test]
    async fn states_kept_under_files_are_read_then_moved_in() {
        let dir = tempfile::tempdir().expect("dir");
        let legacy = BlobStore::recoverable(dir.path().join("files"));
        let (moved, newer) = (b"moved".as_slice(), b"newer".as_slice());
        legacy.put(moved).await.expect("stores");
        legacy.put(newer).await.expect("stores");
        let written = legacy.list().await.expect("lists");
        let store = store(dir.path()).await;
        assert_eq!(store.file_states().read(BlobStore::hash(moved)).expect("read from files/"), moved);
        store.put_snapshot_with_states(FamilyId(1), &snapshot(), &[newer]).await.expect("stores");

        assert_eq!(store.move_in_file_states().await.expect("moves"), 2);
        assert!(!dir.path().join("files").exists());
        assert_eq!(store.file_states().read(BlobStore::hash(moved)).expect("moved in"), moved);
        let listed = store.stored_file_states().await.expect("lists");
        let time = |hash| listed.iter().find(|(stored, _)| *stored == hash).map(|(_, time)| *time).expect("listed");
        let was = written.iter().find(|(hash, _)| *hash == BlobStore::hash(moved)).map(|(_, time)| *time).expect("listed");
        assert_eq!(millis(time(BlobStore::hash(moved))), millis(was), "it keeps when it was written");
        assert!(time(BlobStore::hash(newer)) >= was, "a state stored since keeps its own time");
        assert_eq!(store.move_in_file_states().await.expect("nothing left"), 0);
    }
}
