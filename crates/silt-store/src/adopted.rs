//! Adopted blobs (ADR 0146): a binary over 8 MiB on a volume without
//! copy-on-write clones is held by reference to the working file it was
//! found in, as a row of `adopted_blobs`, rather than copied.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

use silt_types::BlobHash;

use crate::rows::{Lazy, millis, time};

/// A working file that holds a blob's bytes, as it was when adopted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adopted {
    pub hash: BlobHash,
    pub path: PathBuf,
    pub size: u64,
    pub mtime_ns: i64,
    pub inode: u64,
}

impl Adopted {
    /// Whether `stat` is the file's as it was adopted.
    pub fn matches(&self, stat: &silt_os::FileStat) -> bool {
        stat.size == self.size && stat.mtime_ns == self.mtime_ns && stat.ino == self.inode
    }

    /// Opens the file, checking its stat before and once it's open, so a
    /// path replaced meanwhile isn't read; `None` when it no longer matches.
    pub(crate) fn open(&self) -> io::Result<Option<std::fs::File>> {
        let matches_now = |metadata: &std::fs::Metadata| metadata.is_file() && self.matches(&silt_os::FileStat::of(metadata));
        match std::fs::symlink_metadata(&self.path) {
            Ok(metadata) if matches_now(&metadata) => {}
            Ok(_) => return Ok(None),
            Err(error) if gone(&error) => return Ok(None),
            Err(error) => return Err(error),
        }
        let file = match std::fs::File::open(&self.path) {
            Ok(file) => file,
            Err(error) if gone(&error) => return Ok(None),
            Err(error) => return Err(error),
        };
        Ok(matches_now(&file.metadata()?).then_some(file))
    }
}

fn gone(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
}

/// A read of an adopted blob whose working file changed since it was
/// adopted: its bytes are gone from this machine (ADR 0146). It reaches a
/// caller as an [`io::Error`] of kind `NotFound`, so one that fetches a
/// missing blob from elsewhere does; [`not_kept`] tells it apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("blob {0} isn't kept: the file it was read from changed")]
pub struct NotKept(pub BlobHash);

impl From<NotKept> for io::Error {
    fn from(not_kept: NotKept) -> Self {
        Self::new(io::ErrorKind::NotFound, not_kept)
    }
}

/// The blob an error says wasn't kept, when it's a [`NotKept`].
pub fn not_kept(error: &io::Error) -> Option<BlobHash> {
    error.get_ref().and_then(|inner| inner.downcast_ref::<NotKept>()).map(|not_kept| not_kept.0)
}

/// The rows of `adopted_blobs` in the store's database. A database
/// without the table, as a server's, adopts nothing.
#[derive(Debug, Clone)]
pub(crate) struct Adoptions {
    reader: Lazy,
    writer: Lazy,
    exists: Arc<OnceLock<bool>>,
}

impl Adoptions {
    pub(crate) fn new(database: PathBuf) -> Self {
        Self { reader: Lazy::reading(database.clone()), writer: Lazy::writing(database), exists: Arc::default() }
    }

    pub(crate) fn exists(&self) -> bool {
        if let Some(exists) = self.exists.get() {
            return *exists;
        }
        let found = self.reader.with(|connection| {
            connection.prepare_cached("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'adopted_blobs'")?.exists([])
        });
        // Not kept when the database can't be read yet: it may be made.
        match found {
            Ok(found) => *self.exists.get_or_init(|| found),
            Err(_) => false,
        }
    }

    pub(crate) fn put(&self, adopted: &Adopted) -> io::Result<()> {
        let Some(path) = adopted.path.to_str() else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "only a UTF-8 path is adopted"));
        };
        self.writer.with(|connection| {
            connection
                .prepare_cached(
                    "INSERT INTO adopted_blobs (hash, path, size, mtime_ns, inode, adopted_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT (hash, path) DO UPDATE SET size = excluded.size, mtime_ns = excluded.mtime_ns,
                         inode = excluded.inode, adopted_ms = excluded.adopted_ms",
                )?
                .execute(rusqlite::params![
                    adopted.hash.0.as_slice(),
                    path,
                    i64::try_from(adopted.size).unwrap_or(i64::MAX),
                    adopted.mtime_ns,
                    // Its bits as they are: SQLite's integers are signed.
                    i64::from_ne_bytes(adopted.inode.to_ne_bytes()),
                    millis(SystemTime::now()),
                ])
                .map(drop)
        })
    }

    pub(crate) fn get(&self, hash: BlobHash) -> io::Result<Vec<Adopted>> {
        if !self.exists() {
            return Ok(Vec::new());
        }
        self.reader.with(|connection| {
            let mut statement = connection.prepare_cached(
                "SELECT path, size, mtime_ns, inode FROM adopted_blobs WHERE hash = ?1 ORDER BY adopted_ms DESC",
            )?;
            let rows = statement.query_map([hash.0.as_slice()], |row| {
                Ok(Adopted {
                    hash,
                    path: PathBuf::from(row.get::<_, String>(0)?),
                    size: u64::try_from(row.get::<_, i64>(1)?).unwrap_or_default(),
                    mtime_ns: row.get(2)?,
                    inode: u64::from_ne_bytes(row.get::<_, i64>(3)?.to_ne_bytes()),
                })
            })?;
            rows.collect()
        })
    }

    /// Drops the row of `hash` at `path`, whose file no longer matches.
    pub(crate) fn drop_row(&self, hash: BlobHash, path: &Path) -> io::Result<()> {
        let Some(path) = path.to_str() else {
            return Ok(());
        };
        self.writer.with(|connection| {
            connection
                .prepare_cached("DELETE FROM adopted_blobs WHERE hash = ?1 AND path = ?2")?
                .execute(rusqlite::params![hash.0.as_slice(), path])
                .map(drop)
        })
    }

    pub(crate) fn remove(&self, hash: BlobHash) -> io::Result<()> {
        if !self.exists() {
            return Ok(());
        }
        self.writer.with(|connection| {
            connection.prepare_cached("DELETE FROM adopted_blobs WHERE hash = ?1")?.execute([hash.0.as_slice()]).map(drop)
        })
    }

    /// Removes the rows of `hash` adopted before `before`, as a sweep of
    /// unnamed blobs does.
    pub(crate) fn remove_if_older(&self, hash: BlobHash, before: SystemTime) -> io::Result<bool> {
        if !self.exists() {
            return Ok(false);
        }
        self.writer.with(|connection| {
            let removed = connection
                .prepare_cached("DELETE FROM adopted_blobs WHERE hash = ?1 AND adopted_ms < ?2")?
                .execute(rusqlite::params![hash.0.as_slice(), millis(before)])?;
            Ok(removed > 0)
        })
    }

    /// How many blobs are adopted, and how large they are, each once.
    pub(crate) fn totals(&self) -> io::Result<(usize, u64)> {
        if !self.exists() {
            return Ok((0, 0));
        }
        self.reader.with(|connection| {
            connection
                .prepare_cached(
                    "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM (SELECT MAX(size) AS size FROM adopted_blobs GROUP BY hash)",
                )?
                .query_row([], |row| {
                    let (count, size) = (row.get::<_, i64>(0)?, row.get::<_, i64>(1)?);
                    Ok((usize::try_from(count).unwrap_or_default(), u64::try_from(size).unwrap_or_default()))
                })
        })
    }

    /// Every adopted blob, once, with when it was last adopted.
    pub(crate) fn list(&self) -> io::Result<Vec<(BlobHash, SystemTime)>> {
        if !self.exists() {
            return Ok(Vec::new());
        }
        self.reader.with(|connection| {
            let mut statement = connection.prepare("SELECT hash, MAX(adopted_ms) FROM adopted_blobs GROUP BY hash")?;
            let rows = statement.query_map([], |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, i64>(1)?)))?;
            let mut found = Vec::new();
            for row in rows {
                let (hash, adopted) = row?;
                if let Ok(hash) = <[u8; 32]>::try_from(hash) {
                    found.push((BlobHash(hash), time(adopted)));
                }
            }
            Ok(found)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Seek as _};
    use std::time::Duration;

    use super::*;
    use crate::{BlobStore, Store};

    fn adopt(blobs: &BlobStore, path: &Path) -> BlobHash {
        let (hash, _) = crate::hash_file(path).expect("hashes");
        let stat = silt_os::FileStat::of(&std::fs::metadata(path).expect("stat"));
        assert!(blobs.adopt(hash, path, &stat).expect("adopts"));
        hash
    }

    /// The blobs' files under `dir`, past the notes of which are held back.
    fn walk(dir: &Path) -> usize {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_name() != ".held")
            .map(|entry| if entry.path().is_dir() { walk(&entry.path()) } else { 1 })
            .sum()
    }

    fn bytes(len: usize, seed: u8) -> Vec<u8> {
        (0..len).map(|index| (index as u8).wrapping_mul(31).wrapping_add(seed)).collect()
    }

    #[tokio::test]
    async fn an_adopted_blob_is_read_from_its_working_file_with_no_bytes_in_the_store() {
        let (dir, work) = (tempfile::tempdir().expect("dir"), tempfile::tempdir().expect("work"));
        let store = Store::open(dir.path()).await.expect("opens");
        let blobs = store.blobs();
        assert!(blobs.adopts());
        let (path, content) = (work.path().join("level.pak"), bytes(3 << 20, 7));
        std::fs::write(&path, &content).expect("writes");
        let hash = adopt(blobs, &path);
        assert_eq!(walk(&dir.path().join("blobs")), 0, "nothing copied");
        assert!(blobs.contains(hash) && blobs.is_adopted(hash));
        assert_eq!(blobs.size(hash), Some(content.len() as u64));
        assert_eq!(blobs.size_on_disk(hash), Some(0));
        assert_eq!(blobs.get(hash).await.expect("reads"), content);
        let mut blob = blobs.open(hash).expect("opens");
        blob.seek(io::SeekFrom::Start(1000)).expect("seeks");
        let mut range = vec![0; 10];
        blob.read_exact(&mut range).expect("a range");
        assert_eq!(range, content[1000..1010]);
        assert_eq!(blobs.adopted(hash).expect("rows")[0].path, path);
    }

    #[tokio::test]
    async fn a_working_file_changed_in_place_is_not_kept_and_its_row_is_dropped() {
        let (dir, work) = (tempfile::tempdir().expect("dir"), tempfile::tempdir().expect("work"));
        let store = Store::open(dir.path()).await.expect("opens");
        let blobs = store.blobs();
        let path = work.path().join("model.bin");
        std::fs::write(&path, bytes(1 << 20, 1)).expect("writes");
        let hash = adopt(blobs, &path);
        let stat = std::fs::metadata(&path).expect("stat");
        // Changed in place with its size and times kept: only the hash
        // tells, as the read streams it.
        let mut file = std::fs::File::options().write(true).open(&path).expect("opens");
        io::Write::write_all(&mut file, b"changed").expect("writes");
        file.set_modified(stat.modified().expect("mtime")).expect("keeps the time");
        drop(file);
        let error = blobs.get(hash).await.expect_err("not kept");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(crate::not_kept(&error), Some(hash));
        assert!(blobs.adopted(hash).expect("rows").is_empty(), "dropped");
        assert!(!blobs.contains(hash));
        assert_eq!(crate::not_kept(&blobs.open(hash).expect_err("gone")), Some(hash), "nothing uploaded it, so no one has it");
    }

    #[tokio::test]
    async fn a_held_back_file_changed_before_upload_is_noted_not_kept_for_good() {
        let (dir, work) = (tempfile::tempdir().expect("dir"), tempfile::tempdir().expect("work"));
        let store = Store::open(dir.path()).await.expect("opens");
        let blobs = store.blobs();
        let path = work.path().join("harbour.uasset");
        std::fs::write(&path, bytes(1 << 20, 3)).expect("writes");
        let hash = adopt(blobs, &path);
        blobs.hold_upload(hash, "family-1").await.expect("its push names it");
        assert_eq!(blobs.not_kept(hash), None);
        std::fs::write(&path, bytes(2 << 20, 4)).expect("rebaked");
        assert!(!blobs.contains(hash));
        let note = blobs.not_kept(hash).expect("noted");
        assert_eq!((note.size, note.here, note.family.as_deref(), note.sent), (Some(1 << 20), true, Some("family-1"), false));
        assert!(!blobs.is_held(hash), "no longer only here: nowhere");
        assert_eq!(crate::not_kept(&blobs.open(hash).expect_err("gone")), Some(hash), "still said, after the row went");
        blobs.sent_not_kept(hash).expect("sent");
        assert!(blobs.not_kept(hash).expect("kept").sent);
        assert_eq!(blobs.not_kept_blobs().len(), 1);
        assert_eq!(blobs.list().await.expect("lists"), Vec::new(), "no blob for a sweep to see");
        blobs.forget_not_kept(hash).expect("forgets");
        assert_eq!(blobs.not_kept(hash), None);
    }

    #[tokio::test]
    async fn an_uploaded_file_changed_since_is_only_gone_from_here() {
        let (dir, work) = (tempfile::tempdir().expect("dir"), tempfile::tempdir().expect("work"));
        let store = Store::open(dir.path()).await.expect("opens");
        let blobs = store.blobs();
        let path = work.path().join("harbour.uasset");
        std::fs::write(&path, bytes(1 << 20, 5)).expect("writes");
        let hash = adopt(blobs, &path);
        assert!(blobs.is_held(hash), "held back from when it's adopted");
        blobs.uploaded(hash).await.expect("uploaded");
        std::fs::write(&path, bytes(1 << 20, 6)).expect("changed");
        let error = blobs.get(hash).await.expect_err("not here");
        assert_eq!(crate::not_kept(&error), Some(hash));
        assert_eq!(blobs.not_kept(hash), None, "the server has it");
    }

    #[tokio::test]
    async fn a_file_written_to_mid_read_gives_nothing_more() {
        let (dir, work) = (tempfile::tempdir().expect("dir"), tempfile::tempdir().expect("work"));
        let store = Store::open(dir.path()).await.expect("opens");
        let blobs = store.blobs();
        let path = work.path().join("stream.bin");
        std::fs::write(&path, bytes(1 << 20, 8)).expect("writes");
        let hash = adopt(blobs, &path);
        let mut blob = blobs.open(hash).expect("opens");
        let mut first = vec![0; 4096];
        blob.read_exact(&mut first).expect("the first part");
        let later = std::fs::metadata(&path).and_then(|meta| meta.modified()).expect("mtime") + Duration::from_secs(5);
        let file = std::fs::File::options().write(true).open(&path).expect("opens");
        file.set_modified(later).expect("written to");
        drop(file);
        let mut next = vec![0; 4096];
        let error = blob.read(&mut next).expect_err("no more");
        assert_eq!(crate::not_kept(&error), Some(hash));
        assert!(blobs.adopted(hash).expect("rows").is_empty(), "dropped");
    }

    #[tokio::test]
    async fn a_same_size_file_with_a_new_mtime_is_not_kept() {
        let (dir, work) = (tempfile::tempdir().expect("dir"), tempfile::tempdir().expect("work"));
        let store = Store::open(dir.path()).await.expect("opens");
        let blobs = store.blobs();
        let path = work.path().join("video.mp4");
        std::fs::write(&path, bytes(1 << 20, 2)).expect("writes");
        let hash = adopt(blobs, &path);
        let replaced = work.path().join("next.mp4");
        std::fs::write(&replaced, bytes(1 << 20, 3)).expect("writes");
        let later = std::fs::metadata(&path).and_then(|meta| meta.modified()).expect("mtime") + Duration::from_secs(5);
        std::fs::File::options().write(true).open(&replaced).and_then(|file| file.set_modified(later)).expect("dates");
        std::fs::rename(&replaced, &path).expect("replaces");
        assert_eq!(crate::not_kept(&blobs.open(hash).expect_err("not kept")), Some(hash));
        assert!(blobs.adopted(hash).expect("rows").is_empty(), "dropped");
    }

    #[tokio::test]
    async fn a_blob_stored_already_is_not_adopted_and_a_server_adopts_nothing() {
        let (dir, work) = (tempfile::tempdir().expect("dir"), tempfile::tempdir().expect("work"));
        let store = Store::open(dir.path()).await.expect("opens");
        let content = bytes(64 << 10, 4);
        let path = work.path().join("kept.bin");
        std::fs::write(&path, &content).expect("writes");
        let hash = store.blobs().put(&content).await.expect("put");
        adopt(store.blobs(), &path);
        assert!(store.blobs().adopted(hash).expect("rows").is_empty(), "the copy is enough");

        let server = BlobStore::with_rows(dir.path().join("server-blobs"), dir.path().join("server.sqlite"));
        rusqlite::Connection::open(dir.path().join("server.sqlite")).expect("a database without the table");
        let stat = silt_os::FileStat::of(&std::fs::metadata(&path).expect("stat"));
        assert!(!server.adopts());
        assert!(!server.adopt(hash, &path, &stat).expect("tries"));
        assert!(!server.contains(hash));
    }

    #[tokio::test]
    async fn an_unnamed_adopted_blob_is_swept_like_a_stored_one() {
        let (dir, work) = (tempfile::tempdir().expect("dir"), tempfile::tempdir().expect("work"));
        let store = Store::open(dir.path()).await.expect("opens");
        let blobs = store.blobs();
        let path = work.path().join("a.bin");
        std::fs::write(&path, bytes(1 << 16, 5)).expect("writes");
        let hash = adopt(blobs, &path);
        assert_eq!(blobs.list().await.expect("lists").iter().map(|(hash, _)| *hash).collect::<Vec<_>>(), vec![hash]);
        assert!(!blobs.remove_if_older(hash, SystemTime::UNIX_EPOCH).await.expect("looks"));
        assert!(blobs.remove_if_older(hash, SystemTime::now() + Duration::from_secs(1)).await.expect("sweeps"));
        assert!(!blobs.contains(hash));
        assert!(path.is_file(), "the working file stays");
    }

    #[tokio::test]
    async fn one_blob_adopted_from_two_files_is_kept_while_either_matches() {
        let (dir, work) = (tempfile::tempdir().expect("dir"), tempfile::tempdir().expect("work"));
        let store = Store::open(dir.path()).await.expect("opens");
        let blobs = store.blobs();
        let content = bytes(1 << 16, 6);
        let (first, second) = (work.path().join("one.bin"), work.path().join("two.bin"));
        std::fs::write(&first, &content).expect("writes");
        std::fs::write(&second, &content).expect("writes");
        let hash = adopt(blobs, &first);
        adopt(blobs, &second);
        std::fs::remove_file(&second).expect("removes one");
        assert_eq!(blobs.get(hash).await.expect("from the other"), content);
        std::fs::remove_file(&first).expect("removes the other");
        assert_eq!(crate::not_kept(&blobs.open(hash).expect_err("neither")), Some(hash));
        assert!(blobs.adopted(hash).expect("rows").is_empty());
    }
}
