//! Small blobs as rows of `small_blobs` (ADR 0152): a blob of a few hundred
//! bytes kept as a file of its own took a block of 4 KiB, and a create,
//! rename and sync to write.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use silt_types::BlobHash;
use sqlx::{QueryBuilder, Sqlite};

/// The most bytes a blob kept as a row holds. A row up to this size fits a
/// leaf page of 4 KiB with its hash, so it never spills into an overflow
/// page; a larger blob is a file, compressed where that saves anything.
pub const ROW_MAX: usize = 4000;

/// Rows in each insert: three parameters each, well within SQLite's limit.
const ROWS_PER_INSERT: usize = 1000;

/// A connection to a database, opened when first used and kept, for reads
/// and writes that can't wait on sqlx's pool, as on a runtime's thread.
#[derive(Debug, Clone)]
pub(crate) struct Lazy {
    database: PathBuf,
    writes: bool,
    connection: Arc<Mutex<Option<rusqlite::Connection>>>,
}

impl Lazy {
    pub(crate) fn reading(database: PathBuf) -> Self {
        Self { database, writes: false, connection: Arc::default() }
    }

    pub(crate) fn writing(database: PathBuf) -> Self {
        Self { database, writes: true, connection: Arc::default() }
    }

    pub(crate) fn with<T>(&self, use_it: impl FnOnce(&mut rusqlite::Connection) -> rusqlite::Result<T>) -> io::Result<T> {
        let mut held = self.connection.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if held.is_none() {
            *held = Some(open(&self.database, self.writes).map_err(io::Error::other)?);
        }
        use_it(held.as_mut().expect("opened above")).map_err(io::Error::other)
    }
}

fn open(database: &Path, writes: bool) -> rusqlite::Result<rusqlite::Connection> {
    use rusqlite::OpenFlags;
    let access = if writes { OpenFlags::SQLITE_OPEN_READ_WRITE } else { OpenFlags::SQLITE_OPEN_READ_ONLY };
    let connection = rusqlite::Connection::open_with_flags(database, access | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    connection.busy_timeout(Duration::from_secs(10))?;
    if writes {
        // As the pool has it: with WAL, a crash can't corrupt the store at
        // NORMAL, and the WAL keeps commits in order, so a delta that
        // survives a power cut has its blob, stored before it.
        connection.pragma_update(None, "synchronous", "NORMAL")?;
        // The pool's connections own checkpointing: in the background for
        // the daemon, in their commits otherwise.
        connection.pragma_update(None, "wal_autocheckpoint", 0)?;
    }
    Ok(connection)
}

/// The rows of `small_blobs` in a database: the store's, or a server's.
#[derive(Debug, Clone)]
pub(crate) struct Rows {
    database: PathBuf,
    reader: Lazy,
    writer: Lazy,
}

impl Rows {
    pub(crate) fn new(database: PathBuf) -> Self {
        Self { reader: Lazy::reading(database.clone()), writer: Lazy::writing(database.clone()), database }
    }

    pub(crate) fn database(&self) -> &Path {
        &self.database
    }

    pub(crate) fn get(&self, hash: BlobHash) -> io::Result<Option<Vec<u8>>> {
        self.reader.with(|connection| {
            let mut statement = connection.prepare_cached("SELECT data FROM small_blobs WHERE hash = ?1")?;
            let mut rows = statement.query([hash.0.as_slice()])?;
            rows.next()?.map(|row| row.get(0)).transpose()
        })
    }

    pub(crate) fn len(&self, hash: BlobHash) -> io::Result<Option<u64>> {
        self.reader.with(|connection| {
            let mut statement = connection.prepare_cached("SELECT length(data) FROM small_blobs WHERE hash = ?1")?;
            let mut rows = statement.query([hash.0.as_slice()])?;
            rows.next()?.map(|row| row.get::<_, i64>(0).map(|len| u64::try_from(len).unwrap_or_default())).transpose()
        })
    }

    /// Stores `blobs` in one transaction, renewing the time of those stored
    /// already, and their bytes, so a damaged one is mended.
    pub(crate) fn put(&self, blobs: &[(BlobHash, &[u8])]) -> io::Result<()> {
        let now = millis(SystemTime::now());
        let rows: Vec<(BlobHash, &[u8], i64)> = blobs.iter().map(|(hash, bytes)| (*hash, *bytes, now)).collect();
        self.insert(&rows, Renew::Always)
    }

    /// Stores blobs moved in from files, each with when its file was last
    /// written; one stored since keeps the later time.
    fn put_moved(&self, blobs: &[(BlobHash, Vec<u8>, i64)]) -> io::Result<()> {
        let rows: Vec<(BlobHash, &[u8], i64)> =
            blobs.iter().map(|(hash, bytes, written)| (*hash, bytes.as_slice(), *written)).collect();
        self.insert(&rows, Renew::Later)
    }

    fn insert(&self, rows: &[(BlobHash, &[u8], i64)], renew: Renew) -> io::Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        self.writer.with(|connection| {
            let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            {
                let mut statement = tx.prepare_cached(match renew {
                    Renew::Always => {
                        "INSERT INTO small_blobs (hash, data, written_ms) VALUES (?1, ?2, ?3)
                         ON CONFLICT (hash) DO UPDATE SET data = excluded.data, written_ms = excluded.written_ms"
                    }
                    Renew::Later => {
                        "INSERT INTO small_blobs (hash, data, written_ms) VALUES (?1, ?2, ?3)
                         ON CONFLICT (hash) DO UPDATE SET written_ms = MAX(written_ms, excluded.written_ms)"
                    }
                })?;
                for (hash, data, written) in rows {
                    statement.execute(rusqlite::params![hash.0.as_slice(), data, written])?;
                }
            }
            tx.commit()
        })
    }

    /// Every blob kept as a row, and when it was last written.
    pub(crate) fn list(&self) -> io::Result<Vec<(BlobHash, SystemTime)>> {
        self.reader.with(|connection| {
            let mut statement = connection.prepare("SELECT hash, written_ms FROM small_blobs")?;
            let rows = statement.query_map([], |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, i64>(1)?)))?;
            let mut found = Vec::new();
            for row in rows {
                let (hash, written) = row?;
                if let Ok(hash) = <[u8; 32]>::try_from(hash) {
                    found.push((BlobHash(hash), time(written)));
                }
            }
            Ok(found)
        })
    }

    pub(crate) fn remove(&self, hash: BlobHash) -> io::Result<()> {
        self.writer.with(|connection| {
            connection.prepare_cached("DELETE FROM small_blobs WHERE hash = ?1")?.execute([hash.0.as_slice()]).map(drop)
        })
    }

    /// Removes the row if it was last written before `before`. One statement,
    /// so a store racing it either renewed it first, and it stays, or writes
    /// it again after.
    pub(crate) fn remove_if_older(&self, hash: BlobHash, before: SystemTime) -> io::Result<bool> {
        self.writer.with(|connection| {
            let removed = connection
                .prepare_cached("DELETE FROM small_blobs WHERE hash = ?1 AND written_ms < ?2")?
                .execute(rusqlite::params![hash.0.as_slice(), millis(before)])?;
            Ok(removed > 0)
        })
    }

    /// Moves `blobs/`'s files that hold a blob a row now would into rows,
    /// a batch at a time: each batch's rows are committed before its files
    /// go, so a move cut short starts again where it was. Says how many
    /// moved.
    pub(crate) fn move_in(&self, store: &crate::BlobStore, files: Vec<(BlobHash, SystemTime)>) -> io::Result<usize> {
        let mut moved = 0;
        for batch in files.chunks(ROWS_PER_INSERT) {
            let read: Vec<(BlobHash, Vec<u8>, i64)> = batch
                .iter()
                .filter_map(|(hash, written)| {
                    let bytes = store.read_small_file(*hash)?;
                    Some((*hash, bytes, millis(*written)))
                })
                .collect();
            self.put_moved(&read)?;
            for (hash, _, _) in &read {
                store.remove_files(*hash);
            }
            moved += read.len();
        }
        Ok(moved)
    }
}

#[derive(Debug, Clone, Copy)]
enum Renew {
    /// Stored now: its time is now, and its bytes are written again.
    Always,
    /// Moved in: the later of the two times.
    Later,
}

pub(crate) fn millis(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX))
}

pub(crate) fn time(millis: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(millis).unwrap_or_default())
}

/// Stores `blobs` as rows within a transaction of the pool's, such as a
/// capture batch's, so the deltas naming them are stored with them.
pub(crate) async fn insert_in(tx: &mut sqlx::SqliteConnection, blobs: &[&[u8]]) -> Result<(), sqlx::Error> {
    let now = millis(SystemTime::now());
    let rows: Vec<(BlobHash, &[u8])> = blobs.iter().map(|bytes| (crate::BlobStore::hash(bytes), *bytes)).collect();
    for batch in rows.chunks(ROWS_PER_INSERT) {
        let mut query = QueryBuilder::<Sqlite>::new("INSERT INTO small_blobs (hash, data, written_ms) ");
        query.push_values(batch, |mut row, (hash, data)| {
            row.push_bind(hash.0.as_slice()).push_bind(*data).push_bind(now);
        });
        query.push(" ON CONFLICT (hash) DO UPDATE SET data = excluded.data, written_ms = excluded.written_ms");
        query.build().execute(&mut *tx).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Seek as _};

    use super::*;
    use crate::{BlobStore, Store};

    fn files(root: &Path) -> usize {
        std::fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|dir| dir.file_name().len() == 2)
            .flat_map(|dir| std::fs::read_dir(dir.path()).into_iter().flatten().flatten())
            .count()
    }

    #[tokio::test]
    async fn small_blobs_are_rows_and_larger_ones_files() {
        let dir = tempfile::tempdir().expect("dir");
        let store = Store::open(dir.path()).await.expect("opens");
        let blobs = store.blobs();
        let (small, edge, large) = (vec![b'a'; 240], vec![b'b'; ROW_MAX], vec![b'c'; ROW_MAX + 1]);
        for bytes in [&small, &edge, &large] {
            let hash = blobs.put(bytes).await.expect("put");
            assert_eq!(blobs.get(hash).await.expect("get"), *bytes);
            assert_eq!(blobs.size(hash), Some(bytes.len() as u64));
            assert!(blobs.contains(hash));
        }
        assert_eq!(files(&dir.path().join("blobs")), 1, "only the larger one is a file");
        assert_eq!(blobs.size_on_disk(BlobStore::hash(&small)), Some(240));
        assert!(!blobs.clone_to(BlobStore::hash(&small), &dir.path().join("out")).expect("tries"), "copied out");

        // Streams, files and clones of small blobs are rows too.
        let (hash, size) = blobs.put_reader(&b"streamed"[..]).expect("streams");
        assert_eq!((blobs.read(hash).expect("read"), size), (b"streamed".to_vec(), 8));
        let source = dir.path().join("note.txt");
        std::fs::write(&source, b"a note").expect("writes");
        let file = std::fs::File::open(&source).expect("opens");
        assert_eq!(blobs.put_clone(&file, &source, None).expect("tries"), None, "for the caller to copy");
        let (hash, _) = blobs.put_file(&source, true).await.expect("takes");
        assert!(!source.exists());
        assert_eq!(blobs.read(hash).expect("read"), b"a note");
        blobs.put_all(vec![b"one".to_vec(), b"two".to_vec(), large.clone()]).await.expect("puts all");
        assert!(blobs.contains(BlobStore::hash(b"two")));
        assert_eq!(files(&dir.path().join("blobs")), 1);

        let mut blob = blobs.open(BlobStore::hash(&edge)).expect("opens");
        assert_eq!(blob.len(), ROW_MAX as u64);
        blob.seek(io::SeekFrom::End(-3)).expect("seeks");
        let mut tail = Vec::new();
        blob.read_to_end(&mut tail).expect("reads");
        assert_eq!(tail, b"bbb");
        assert!(blob.seek(io::SeekFrom::Current(-(ROW_MAX as i64) - 1)).is_err());

        let hash = BlobStore::hash(&small);
        blobs.remove(hash).await.expect("removes");
        assert!(!blobs.contains(hash));
        assert_eq!(blobs.read(hash).expect_err("gone").kind(), io::ErrorKind::NotFound);
    }

    #[tokio::test]
    async fn a_capture_batch_stores_its_small_blobs_with_its_deltas() {
        let dir = tempfile::tempdir().expect("dir");
        let store = Store::open(dir.path()).await.expect("opens");
        store
            .append_captured(silt_types::FamilyId(1), &[], crate::CheckoutId(1), &[], &[b"a base", b"a base", b"another"])
            .await
            .expect("stores");
        assert_eq!(store.blobs().read(BlobStore::hash(b"a base")).expect("read"), b"a base");
        assert_eq!(store.blobs().list().await.expect("lists").len(), 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn rows_and_the_pool_write_at_once_and_leave_the_wal_free_to_truncate() {
        let dir = tempfile::tempdir().expect("dir");
        let store = Store::open(dir.path()).await.expect("opens");
        let writers: Vec<_> = (0..4)
            .map(|writer| {
                let blobs = store.blobs().clone();
                tokio::task::spawn_blocking(move || {
                    for blob in 0..200 {
                        blobs.put_blocking(format!("row {writer} {blob}").as_bytes()).expect("stores");
                    }
                })
            })
            .collect();
        for batch in 0..50 {
            let texts: Vec<Vec<u8>> = (0..10).map(|blob| format!("batch {batch} {blob}").into_bytes()).collect();
            let texts: Vec<&[u8]> = texts.iter().map(Vec::as_slice).collect();
            store.append_captured(silt_types::FamilyId(1), &[], crate::CheckoutId(1), &[], &texts).await.expect("stores");
        }
        for writer in writers {
            writer.await.expect("joins");
        }
        let blobs = store.blobs();
        assert_eq!(blobs.list().await.expect("lists").len(), 4 * 200 + 50 * 10);
        assert_eq!(blobs.read(BlobStore::hash(b"row 3 199")).expect("reads"), b"row 3 199");

        // Neither of its connections holds a transaction once idle, so a
        // checkpoint copies the whole WAL and empties it.
        let (busy, _, _): (i64, i64, i64) =
            sqlx::query_as("PRAGMA wal_checkpoint(TRUNCATE)").fetch_one(&store.pool).await.expect("checkpoints");
        assert_eq!(busy, 0);
        let wal = std::fs::metadata(dir.path().join("silt.sqlite-wal")).map(|meta| meta.len()).unwrap_or_default();
        assert_eq!(wal, 0, "the WAL is emptied");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_long_lived_store_empties_its_wal_after_rows_are_written_with_their_connections_open() {
        let dir = tempfile::tempdir().expect("dir");
        let store = Store::open_long_lived(dir.path()).await.expect("opens");
        let blobs = store.blobs();
        let texts: Vec<Vec<u8>> = (0..3_000u32).map(|n| format!("{n:04} ").repeat(500).into_bytes()).collect();
        for batch in texts.chunks(100) {
            blobs.put_all(batch.to_vec()).await.expect("stores");
        }
        assert_eq!(blobs.read(BlobStore::hash(&texts[7])).expect("reads"), texts[7]);
        let wal = || std::fs::metadata(dir.path().join("silt.sqlite-wal")).map_or(0, |meta| meta.len());
        assert!(wal() > 8 << 20, "the burst went through the WAL: {} bytes", wal());
        let mut emptied = false;
        for _ in 0..100 {
            if wal() < 1 << 20 {
                emptied = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(emptied, "the WAL stayed at {} bytes", wal());
        assert!(blobs.contains(BlobStore::hash(&texts[2_999])), "its connections still read");
    }

    #[tokio::test]
    async fn a_damaged_row_counts_as_missing_until_stored_again() {
        let dir = tempfile::tempdir().expect("dir");
        let store = Store::open(dir.path()).await.expect("opens");
        let hash = store.blobs().put(b"a base").await.expect("put");
        sqlx::query("UPDATE small_blobs SET data = ?").bind(b"other".as_slice()).execute(&store.pool).await.expect("damages");
        assert_eq!(store.blobs().read(hash).expect_err("damaged").kind(), io::ErrorKind::NotFound);
        assert!(!store.blobs().contains(hash), "dropped");
        store.blobs().put(b"a base").await.expect("again");
        assert_eq!(store.blobs().read(hash).expect("mended"), b"a base");
    }

    #[tokio::test]
    async fn only_rows_written_before_the_cutoff_are_swept() {
        let dir = tempfile::tempdir().expect("dir");
        let store = Store::open(dir.path()).await.expect("opens");
        let blobs = store.blobs();
        let hash = blobs.put(b"unnamed").await.expect("put");
        let after = SystemTime::now() + Duration::from_secs(1);
        let listed = blobs.list().await.expect("lists");
        assert_eq!(listed.iter().map(|(hash, _)| *hash).collect::<Vec<_>>(), vec![hash]);
        assert!(listed[0].1 < after);
        assert!(!blobs.remove_if_older(hash, UNIX_EPOCH).await.expect("looks"), "written since");
        assert!(blobs.contains(hash));
        assert!(blobs.remove_if_older(hash, after).await.expect("looks"));
        assert!(!blobs.contains(hash));
    }

    #[tokio::test]
    async fn small_blobs_kept_as_files_are_read_then_moved_in() {
        let dir = tempfile::tempdir().expect("dir");
        let earlier = BlobStore::new(dir.path().join("blobs"));
        let (small, large) = (b"a note an earlier build kept".to_vec(), vec![b'x'; 20_000]);
        let hash = earlier.put(&small).await.expect("put");
        earlier.put(&large).await.expect("put");
        let old = SystemTime::now() - Duration::from_secs(3600);
        let (path, _) = crate::blobs::stored_for_tests(&dir.path().join("blobs"), hash).expect("a file");
        std::fs::File::options().write(true).open(path).and_then(|file| file.set_modified(old)).expect("ages");

        let store = Store::open(dir.path()).await.expect("opens");
        let blobs = store.blobs();
        assert_eq!(blobs.read(hash).expect("read where it is"), small);
        assert_eq!(blobs.list().await.expect("lists").len(), 2);
        assert_eq!(blobs.move_in_rows().await.expect("moves"), 1);
        assert_eq!(files(&dir.path().join("blobs")), 1, "the larger one stays a file");
        assert_eq!(blobs.read(hash).expect("read as a row"), small);
        let listed = blobs.list().await.expect("lists");
        assert_eq!(listed.len(), 2, "listed once");
        let written = listed.iter().find(|(listed, _)| *listed == hash).map(|(_, time)| *time).expect("listed");
        assert_eq!(millis(written), millis(old), "it keeps when it was written");
        assert_eq!(blobs.move_in_rows().await.expect("nothing left"), 0);
    }
}
