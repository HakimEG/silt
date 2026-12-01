use std::io::{self, Seek as _};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use silt_types::{BlobHash, FamilyId};
use tokio::fs;

use crate::acknowledged::Acknowledgements;
use crate::adopted::{Adopted, Adoptions, NotKept};
use crate::not_kept::{self, NotKeptNote};
use crate::packed::{FRAME, Packer, saves, table_size};
use crate::rows::{ROW_MAX, Rows};

/// Content-addressed blobs, named by their BLAKE3 hash: those up to
/// [`ROW_MAX`] as rows of a database where it has one (ADR 0152), the rest
/// as files on disk, and large binaries by reference to the working file
/// they were found in where its database adopts them (ADR 0146).
#[derive(Debug, Clone)]
pub struct BlobStore {
    root: PathBuf,
    /// Whether a blob is synced before it's renamed into place.
    durable: bool,
    rows: Option<Rows>,
    adoptions: Option<Adoptions>,
    acknowledgements: Option<Acknowledgements>,
}

/// A blob kept as a file of its own, as eviction weighs it (ADR 0155).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeptFile {
    pub hash: BlobHash,
    /// Its size on disk, compressed or not.
    pub size: u64,
    /// When it was last written or read, give or take [`READ_TOUCH`].
    pub used: SystemTime,
}

/// How stale a blob's time may be before a read makes it new again: a read
/// a moment after another costs no write.
pub const READ_TOUCH: std::time::Duration = std::time::Duration::from_secs(10 * 60);

impl BlobStore {
    /// Blobs as files only.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into(), durable: true, rows: None, adoptions: None, acknowledgements: None }
    }

    /// Blobs under `root`, small ones as rows of `database`'s `small_blobs`,
    /// which its migrations made. Files of small blobs stored before are
    /// still read until [`Self::move_in_rows`] moves them in. Where its
    /// migrations made `adopted_blobs`, as the store's do and a server's
    /// don't, it adopts too.
    pub fn with_rows(root: impl Into<PathBuf>, database: impl Into<PathBuf>) -> Self {
        let database = database.into();
        Self {
            root: root.into(),
            durable: true,
            rows: Some(Rows::new(database.clone())),
            adoptions: Some(Adoptions::new(database.clone())),
            acknowledgements: Some(Acknowledgements::new(database)),
        }
    }

    /// The database its small blobs are rows of, for another holder of the
    /// same store.
    pub fn database(&self) -> Option<&Path> {
        self.rows.as_ref().map(Rows::database)
    }

    /// Whether a blob of `len` bytes is kept as a row, for a caller storing
    /// it in a transaction of its own ([`crate::Store::append_captured`]).
    pub fn keeps_as_row(&self, len: usize) -> bool {
        self.rows.is_some() && len <= ROW_MAX
    }

    fn row_for(&self, len: usize) -> Option<&Rows> {
        self.rows.as_ref().filter(|_| len <= ROW_MAX)
    }

    /// Blobs whose loss a reader recovers from, kept without syncing each:
    /// a family's files' states, whose family is replayed when one is
    /// missing or damaged (ADR 0116). A snapshot writes thousands at once.
    pub fn recoverable(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into(), durable: false, rows: None, adoptions: None, acknowledgements: None }
    }

    /// Where its blobs are, for another holder of the same store.
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn hash(bytes: &[u8]) -> BlobHash {
        BlobHash(*blake3::hash(bytes).as_bytes())
    }

    /// [`Self::put`] for many blobs, on one blocking thread rather than a
    /// few round trips to one for each, as a snapshot of a family of many
    /// files stores thousands at once.
    pub async fn put_all(&self, blobs: Vec<Vec<u8>>) -> io::Result<()> {
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            let (small, large): (Vec<&Vec<u8>>, Vec<&Vec<u8>>) = blobs.iter().partition(|bytes| store.keeps_as_row(bytes.len()));
            if let Some(rows) = &store.rows {
                let small: Vec<(BlobHash, &[u8])> = small.iter().map(|bytes| (Self::hash(bytes), bytes.as_slice())).collect();
                rows.put(&small)?;
            }
            large.iter().try_for_each(|bytes| store.put_blocking(bytes).map(drop))
        })
        .await
        .map_err(io::Error::other)?
    }

    /// Stores `bytes` as [`Self::put`] does, for a caller already on a
    /// blocking thread: a blob already stored is only made fresh again.
    pub fn put_blocking(&self, bytes: &[u8]) -> io::Result<BlobHash> {
        let hash = Self::hash(bytes);
        if let Some(rows) = self.row_for(bytes.len()) {
            rows.put(&[(hash, bytes)])?;
            return Ok(hash);
        }
        if fresh(&self.root, hash)? {
            return Ok(hash);
        }
        let (stored, _) = put_reader(&self.root, self.durable, bytes)?;
        debug_assert_eq!(stored, hash);
        Ok(hash)
    }

    /// Stores `bytes` durably: written to a file of this call's own, synced,
    /// then renamed into place, so concurrent stores of one blob and crashes
    /// never leave a partial blob behind.
    pub async fn put(&self, bytes: &[u8]) -> io::Result<BlobHash> {
        if self.keeps_as_row(bytes.len()) {
            let (store, bytes) = (self.clone(), bytes.to_vec());
            return tokio::task::spawn_blocking(move || store.put_blocking(&bytes)).await.map_err(io::Error::other)?;
        }
        let hash = Self::hash(bytes);
        // Fresh again: garbage collection spares recently stored blobs, and a
        // delta referring to this one may be on its way.
        let root = self.root.clone();
        if tokio::task::spawn_blocking(move || fresh(&root, hash)).await.map_err(io::Error::other)?? {
            return Ok(hash);
        }
        let (root, durable, bytes) = (self.root.clone(), self.durable, bytes.to_vec());
        let (stored, _) =
            tokio::task::spawn_blocking(move || put_reader(&root, durable, &bytes[..])).await.map_err(io::Error::other)??;
        debug_assert_eq!(stored, hash);
        Ok(hash)
    }

    /// The blob's bytes. One damaged on disk counts as missing, so it gets
    /// stored again rather than handed out.
    pub async fn get(&self, hash: BlobHash) -> io::Result<Vec<u8>> {
        let store = self.clone();
        tokio::task::spawn_blocking(move || store.read(hash)).await.map_err(io::Error::other)?
    }

    /// [`Self::get`] for a caller that can't wait on the runtime, such as a
    /// family reading a file's state when first used (ADR 0116).
    pub fn read(&self, hash: BlobHash) -> io::Result<Vec<u8>> {
        let whole = self.open(hash).and_then(|mut blob| {
            let mut bytes = Vec::with_capacity(usize::try_from(blob.len()).unwrap_or_default());
            io::Read::read_to_end(&mut blob, &mut bytes)?;
            Ok(bytes)
        });
        match whole {
            Ok(bytes) if Self::hash(&bytes) == hash => Ok(bytes),
            Err(error) if error.kind() != io::ErrorKind::InvalidData => Err(error),
            _ => {
                self.remove_files(hash);
                if let Some(rows) = &self.rows {
                    let _ = rows.remove(hash);
                }
                Err(io::Error::new(io::ErrorKind::NotFound, format!("blob {hash} was damaged")))
            }
        }
    }

    /// Whether it holds the blob: kept, or adopted from a file that still
    /// matches by its stat, whose hash a read checks.
    pub fn contains(&self, hash: BlobHash) -> bool {
        self.row_len(hash).is_some() || stored(&self.root, hash).is_some() || self.adopted_matching(hash).is_some()
    }

    /// Whether it evicts what servers have, and so notes reads (ADR 0155):
    /// a machine's store does, a server's doesn't.
    fn evicts(&self) -> bool {
        self.acknowledgements.as_ref().is_some_and(Acknowledgements::exists)
    }

    /// Whether it adopts large binaries rather than copying them (ADR 0146).
    pub fn adopts(&self) -> bool {
        self.adoptions.as_ref().is_some_and(Adoptions::exists)
    }

    /// Holds blob `hash` by reference to the working file at `path`, whose
    /// stat, taken as it was hashed, is `stat`, rather than copying it (ADR
    /// 0146). A blob kept already is only made fresh again. `false` when it
    /// isn't adopted, for the caller to copy it: this store doesn't adopt,
    /// or the path isn't UTF-8. It blocks.
    pub fn adopt(&self, hash: BlobHash, path: &Path, stat: &silt_os::FileStat) -> io::Result<bool> {
        let Some(adoptions) = self.adoptions.as_ref().filter(|adoptions| adoptions.exists()) else {
            return Ok(false);
        };
        if self.row_len(hash).is_some() || fresh(&self.root, hash)? {
            return Ok(true);
        }
        if path.to_str().is_none() {
            return Ok(false);
        }
        let adopted = Adopted { hash, path: path.to_owned(), size: stat.size, mtime_ns: stat.mtime_ns, inode: stat.ino };
        let new = adoptions.get(hash)?.is_empty();
        adoptions.put(&adopted)?;
        // Nothing has uploaded it, so it's held back from now on: a change
        // to the file before its delta is even pushed loses it (ADR 0146).
        // The push naming it says for which family.
        let held = self.root.join(HELD).join(hash.to_string());
        if new && !held.exists() && not_kept::read(&self.root, hash).is_none() {
            std::fs::create_dir_all(self.root.join(HELD))?;
            std::fs::write(held, "")?;
        }
        Ok(true)
    }

    /// The working files blob `hash` is adopted from, as they were adopted,
    /// latest first; a file may have changed since, which reading it finds.
    pub fn adopted(&self, hash: BlobHash) -> io::Result<Vec<Adopted>> {
        self.adoptions.as_ref().map_or_else(|| Ok(Vec::new()), |adoptions| adoptions.get(hash))
    }

    /// How many blobs are adopted from working files, and their sizes,
    /// which take no disk of their own here (ADR 0154). It blocks.
    pub fn adopted_totals(&self) -> io::Result<(usize, u64)> {
        self.adoptions.as_ref().map_or(Ok((0, 0)), Adoptions::totals)
    }

    /// Whether the blob is held only by an adopted file, with no bytes of
    /// its own here.
    pub fn is_adopted(&self, hash: BlobHash) -> bool {
        self.row_len(hash).is_none() && stored(&self.root, hash).is_none() && self.adopted_matching(hash).is_some()
    }

    /// The latest adopted file of `hash` whose stat still matches, dropping
    /// the rows of those that don't.
    fn adopted_matching(&self, hash: BlobHash) -> Option<Adopted> {
        let adoptions = self.adoptions.as_ref()?;
        let rows = adoptions.get(hash).ok()?;
        let size = rows.first().map(|adopted| adopted.size);
        let found = rows.into_iter().find(|adopted| {
            let matches = std::fs::symlink_metadata(&adopted.path)
                .is_ok_and(|metadata| metadata.is_file() && adopted.matches(&silt_os::FileStat::of(&metadata)));
            if !matches {
                let _ = adoptions.drop_row(hash, &adopted.path);
            }
            matches
        });
        if found.is_none()
            && let Some(size) = size
            && self.row_len(hash).is_none()
        {
            lost(&self.root, adoptions, hash, size);
        }
        found
    }

    /// Blob `hash` read from a file it was adopted from: `None` when it
    /// isn't adopted, and `NotKept` when it was and no file matches now,
    /// whose rows are dropped.
    fn open_adopted(&self, hash: BlobHash) -> io::Result<Option<Blob>> {
        let Some(adoptions) = &self.adoptions else {
            return Ok(None);
        };
        let rows = adoptions.get(hash)?;
        if rows.is_empty() {
            return Ok(None);
        }
        let size = rows[0].size;
        for adopted in rows {
            match adopted.open()? {
                Some(file) => return Ok(Some(Blob::adopted(file, adopted, adoptions.clone(), self.root.clone()))),
                None => adoptions.drop_row(hash, &adopted.path)?,
            }
        }
        lost(&self.root, adoptions, hash, size);
        Err(NotKept(hash).into())
    }

    fn row_len(&self, hash: BlobHash) -> Option<u64> {
        self.rows.as_ref().and_then(|rows| rows.len(hash).ok().flatten())
    }

    /// The size in raw bytes of blob `hash`'s file, without counting as a
    /// read of it, as eviction asks before it lets it go.
    pub fn file_size(&self, hash: BlobHash) -> Option<u64> {
        let (path, form) = stored(&self.root, hash)?;
        Blob::open(&path, form).ok().map(|blob| blob.len())
    }

    /// The blob's raw bytes, to stream or read a range of rather than hold
    /// whole, however it's kept.
    pub fn open(&self, hash: BlobHash) -> io::Result<Blob> {
        if let Some(rows) = &self.rows
            && let Some(bytes) = rows.get(hash)?
        {
            return Ok(Blob::row(bytes));
        }
        if let Some((path, form)) = stored(&self.root, hash) {
            let blob = Blob::open(&path, form)?;
            if self.evicts() && blob.len() > ROW_MAX as u64 {
                used(&path);
            }
            return Ok(blob);
        }
        match self.open_adopted(hash)? {
            Some(blob) => Ok(blob),
            None if not_kept::read(&self.root, hash).is_some() => Err(NotKept(hash).into()),
            None => Err(io::Error::new(io::ErrorKind::NotFound, format!("blob {hash} isn't stored"))),
        }
    }

    /// The blob's size in raw bytes, when it's stored.
    pub fn size(&self, hash: BlobHash) -> Option<u64> {
        self.row_len(hash).or_else(|| self.open(hash).ok().map(|blob| blob.len()))
    }

    /// The blob's size on disk, compressed or not, when it's stored: a
    /// row's is its bytes, and an adopted one's nothing.
    pub fn size_on_disk(&self, hash: BlobHash) -> Option<u64> {
        self.row_len(hash)
            .or_else(|| stored(&self.root, hash).and_then(|(path, _)| std::fs::metadata(path).ok()).map(|meta| meta.len()))
            .or_else(|| self.adopted_matching(hash).map(|_| 0))
    }

    /// Stores the file at `source` without holding it in memory, hashing it
    /// as it's read. `take` moves the file in where it can, as for an upload
    /// already written to a file of its own.
    pub async fn put_file(&self, source: &Path, take: bool) -> io::Result<(BlobHash, u64)> {
        let (source, store) = (source.to_owned(), self.clone());
        tokio::task::spawn_blocking(move || {
            if store.rows.is_some() && std::fs::metadata(&source)?.len() <= ROW_MAX as u64 {
                let stored = store.put_reader(std::fs::File::open(&source)?)?;
                if take {
                    std::fs::remove_file(&source)?;
                }
                return Ok(stored);
            }
            put_file(&store.root, store.durable, &source, take)
        })
        .await
        .map_err(io::Error::other)?
    }

    /// Stores what `reader` gives without holding it in memory, hashing it
    /// once as it's copied. It blocks, for a caller already on a blocking
    /// thread, such as capture reading a checkout's files.
    pub fn put_reader(&self, mut reader: impl io::Read) -> io::Result<(BlobHash, u64)> {
        let Some(rows) = &self.rows else {
            return put_reader(&self.root, self.durable, reader);
        };
        let mut head = Vec::new();
        io::Read::read_to_end(&mut io::Read::take(io::Read::by_ref(&mut reader), ROW_MAX as u64 + 1), &mut head)?;
        if head.len() > ROW_MAX {
            return put_reader(&self.root, self.durable, io::Read::chain(&head[..], reader));
        }
        let hash = Self::hash(&head);
        rows.put(&[(hash, &head)])?;
        Ok((hash, head.len() as u64))
    }

    /// Stores the open file `source`, found at `path`, as a copy-on-write
    /// clone of it where it and the store share a volume that clones (ADR
    /// 0146): its blocks are shared until the file changes. The clone is
    /// hashed, not the file, so a file changed meanwhile stores what was
    /// cloned, unless that isn't `expect`. `None` when it isn't cloned, for
    /// the caller to copy it. It blocks.
    pub fn put_clone(
        &self,
        source: &std::fs::File,
        path: &Path,
        expect: Option<BlobHash>,
    ) -> io::Result<Option<(BlobHash, u64)>> {
        // A row shares no blocks with the file, and costs less than a clone.
        if self.rows.is_some() && source.metadata()?.len() <= ROW_MAX as u64 {
            return Ok(None);
        }
        put_clone(&self.root, self.durable, source, path, expect)
    }

    /// Writes blob `hash` to `to`, a new file, as a copy-on-write clone of
    /// it, where it's kept raw, `to`'s folder is on the store's volume and
    /// that volume clones; `false` when it isn't, for the caller to copy it
    /// instead. A compressed blob's file isn't its bytes, so it's never
    /// cloned out. It blocks.
    /// An adopted blob is cloned from its working file where that and
    /// `to` share such a volume, while the file still matches.
    pub fn clone_to(&self, hash: BlobHash, to: &Path) -> io::Result<bool> {
        let Some(dir) = to.parent() else {
            return Ok(false);
        };
        let Some((path, Form::Raw)) = stored(&self.root, hash) else {
            return self.clone_adopted_to(hash, dir, to);
        };
        if !silt_os::clones_between(dir, &self.root) {
            return Ok(false);
        }
        let blob = match std::fs::File::open(&path) {
            Ok(blob) => blob,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        let cloned = silt_os::clone_file(&blob, to).is_ok();
        if cloned && self.evicts() {
            used(&path);
        }
        Ok(cloned)
    }

    fn clone_adopted_to(&self, hash: BlobHash, dir: &Path, to: &Path) -> io::Result<bool> {
        if self.row_len(hash).is_some() || stored(&self.root, hash).is_some() {
            return Ok(false);
        }
        let Some(adoptions) = &self.adoptions else {
            return Ok(false);
        };
        for adopted in adoptions.get(hash)? {
            if !adopted.path.parent().is_some_and(|from| silt_os::clones_between(dir, from)) {
                continue;
            }
            let Some(file) = adopted.open()? else {
                adoptions.drop_row(hash, &adopted.path)?;
                continue;
            };
            if silt_os::clone_file(&file, to).is_err() {
                continue;
            }
            // A clone is the file as it was then: unchanged after, it was
            // unchanged throughout.
            if adopted.matches(&silt_os::FileStat::of(&file.metadata()?)) {
                return Ok(true);
            }
            std::fs::remove_file(to)?;
            adoptions.drop_row(hash, &adopted.path)?;
        }
        Ok(false)
    }

    /// How much of blob `hash` an upload by `owner` has sent so far.
    pub async fn received(&self, owner: &str, hash: BlobHash) -> io::Result<u64> {
        let path = self.partial(owner, hash)?;
        match fs::metadata(&path).await {
            Ok(meta) => Ok(meta.len()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
            Err(error) => Err(error),
        }
    }

    /// The most of blob `hash` any upload of it has sent, to say how much of
    /// it has arrived.
    pub async fn received_any(&self, hash: BlobHash) -> io::Result<u64> {
        let (root, name) = (self.root.join(PARTIAL), hash.to_string());
        tokio::task::spawn_blocking(move || {
            let Ok(owners) = std::fs::read_dir(root) else {
                return Ok(0);
            };
            let mut most = 0;
            for owner in owners.flatten() {
                if let Ok(meta) = std::fs::metadata(owner.path().join(&name)) {
                    most = most.max(meta.len());
                }
            }
            Ok(most)
        })
        .await
        .map_err(io::Error::other)?
    }

    /// Adds a chunk of blob `hash`, `size` bytes in all, to `owner`'s upload
    /// of it at `offset`, and once it's whole and its hash checks out,
    /// stores it (ADR 0121). Chunks arrive in order: one at any other
    /// offset is refused with what has been received.
    pub async fn append(&self, owner: &str, hash: BlobHash, offset: u64, chunk: &[u8], size: u64) -> Result<Chunked, ChunkError> {
        if self.contains(hash) {
            return Ok(Chunked::Stored);
        }
        let end = offset.checked_add(chunk.len() as u64).ok_or(ChunkError::Exceeds)?;
        if end > size {
            return Err(ChunkError::Exceeds);
        }
        let path = self.partial(owner, hash)?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).await?;
        }
        let received = self.received(owner, hash).await?;
        if received != offset {
            return Err(ChunkError::Offset { received });
        }
        let mut file = fs::OpenOptions::new().create(true).append(true).open(&path).await?;
        tokio::io::AsyncWriteExt::write_all(&mut file, chunk).await?;
        if self.durable {
            file.sync_data().await?;
        }
        drop(file);
        if end < size {
            return Ok(Chunked::Received(end));
        }
        let stored = self.put_file(&path, true).await;
        let _ = fs::remove_file(&path).await;
        match stored {
            Ok((stored, _)) if stored == hash => Ok(Chunked::Stored),
            Ok((stored, _)) => {
                self.remove(stored).await?;
                Err(ChunkError::Damaged)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Drops uploads left unfinished since before `before`.
    pub async fn drop_stale_uploads(&self, before: SystemTime) -> io::Result<usize> {
        let root = self.root.join(PARTIAL);
        tokio::task::spawn_blocking(move || {
            let mut dropped = 0;
            let Ok(owners) = std::fs::read_dir(&root) else {
                return Ok(0);
            };
            for owner in owners.flatten() {
                for upload in std::fs::read_dir(owner.path())?.flatten() {
                    if upload.metadata()?.modified()? < before {
                        std::fs::remove_file(upload.path())?;
                        dropped += 1;
                    }
                }
            }
            Ok(dropped)
        })
        .await
        .map_err(io::Error::other)?
    }

    /// Notes that blob `hash` waits to be uploaded for `family`, after the
    /// deltas naming it (ADR 0121); kept on disk, so a restart goes on.
    pub async fn defer_upload(&self, hash: BlobHash, family: &str) -> io::Result<()> {
        let dir = self.root.join(DEFERRED);
        fs::create_dir_all(&dir).await?;
        fs::write(dir.join(hash.to_string()), family).await
    }

    /// The blobs waiting to be uploaded, each with its family; a few small
    /// files, read where a sync loop can't wait.
    pub fn deferred_uploads(&self) -> io::Result<Vec<(BlobHash, String)>> {
        let Ok(entries) = std::fs::read_dir(self.root.join(DEFERRED)) else {
            return Ok(Vec::new());
        };
        let mut found = Vec::new();
        for entry in entries.flatten() {
            if let Ok(hash) = entry.file_name().to_string_lossy().parse::<BlobHash>() {
                found.push((hash, std::fs::read_to_string(entry.path())?.trim().to_owned()));
            }
        }
        Ok(found)
    }

    /// Notes that blob `hash` of `family` is held back on this machine until
    /// someone hands the thread off (ADR 0146): the server hasn't had it, and
    /// nothing uploads it by itself. Kept on disk, so a restart keeps it.
    pub async fn hold_upload(&self, hash: BlobHash, family: &str) -> io::Result<()> {
        let dir = self.root.join(HELD);
        fs::create_dir_all(&dir).await?;
        fs::write(dir.join(hash.to_string()), family).await
    }

    /// The blobs held back until Hand off, each with its family: the server
    /// hasn't acknowledged them, so this machine's copy is the only one.
    pub fn held_uploads(&self) -> io::Result<Vec<(BlobHash, String)>> {
        let Ok(entries) = std::fs::read_dir(self.root.join(HELD)) else {
            return Ok(Vec::new());
        };
        let mut found = Vec::new();
        for entry in entries.flatten() {
            if let Ok(hash) = entry.file_name().to_string_lossy().parse::<BlobHash>() {
                found.push((hash, std::fs::read_to_string(entry.path())?.trim().to_owned()));
            }
        }
        Ok(found)
    }

    /// Whether blob `hash` is held back until Hand off.
    pub fn is_held(&self, hash: BlobHash) -> bool {
        self.root.join(HELD).join(hash.to_string()).is_file()
    }

    /// Notes that the server has acknowledged blob `hash`, whether it waited
    /// after its deltas or was held back.
    pub async fn uploaded(&self, hash: BlobHash) -> io::Result<()> {
        for dir in [DEFERRED, HELD] {
            match fs::remove_file(self.root.join(dir).join(hash.to_string())).await {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                other => other?,
            }
        }
        Ok(())
    }

    /// Drops the note that blob `hash` is held back, as for a version no
    /// Hand off sends whose bytes went (ADR 0155).
    pub async fn unhold(&self, hash: BlobHash) -> io::Result<()> {
        match fs::remove_file(self.root.join(HELD).join(hash.to_string())).await {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }

    /// Notes that `family`'s home server has the blobs `hashes`, as it
    /// acknowledged their upload or gave them here, so eviction may drop
    /// them (ADR 0155). A store without the table notes nothing.
    pub async fn acknowledge(&self, family: FamilyId, hashes: Vec<BlobHash>) -> io::Result<()> {
        let Some(acknowledgements) = self.acknowledgements.clone() else {
            return Ok(());
        };
        tokio::task::spawn_blocking(move || acknowledgements.put(family, &hashes)).await.map_err(io::Error::other)?
    }

    /// Every blob some family's home server has, with those families.
    pub async fn acknowledged(&self) -> io::Result<std::collections::HashMap<BlobHash, std::collections::HashSet<FamilyId>>> {
        let Some(acknowledgements) = self.acknowledgements.clone() else {
            return Ok(std::collections::HashMap::new());
        };
        tokio::task::spawn_blocking(move || acknowledgements.all()).await.map_err(io::Error::other)?
    }

    /// The blobs kept as files of their own, with their sizes on disk and
    /// when each was last used; neither rows nor adopted files, which cost
    /// no disk of their own to speak of. It blocks.
    pub fn kept_files(&self) -> io::Result<Vec<KeptFile>> {
        walk_files(&self.root)
    }

    /// Evicts blob `hash`'s file when it wasn't used since `unused_since`,
    /// along with any note that it's held back, and says how many bytes on
    /// disk went (ADR 0155). Rows and adopted files stay, as does what the
    /// server has noted. Set aside first, as a sweep does, so a read or
    /// store racing it keeps it.
    pub async fn evict(&self, hash: BlobHash, unused_since: SystemTime) -> io::Result<Option<u64>> {
        let root = self.root.clone();
        let evicted = tokio::task::spawn_blocking(move || -> io::Result<Option<u64>> {
            let Some((aside, form)) = set_aside(&root, hash)? else {
                return Ok(None);
            };
            let size = std::fs::metadata(&aside).map(|meta| meta.len()).unwrap_or_default();
            Ok(finish_sweep(&root, hash, (&aside, form), unused_since)?.then_some(size))
        })
        .await
        .map_err(io::Error::other)??;
        if evicted.is_some() {
            self.unhold(hash).await?;
        }
        Ok(evicted)
    }

    /// Notes that a server refused blob `hash`, and why, so this machine
    /// says so rather than wait for it to arrive elsewhere (ADR 0121).
    pub async fn note_refused(&self, hash: BlobHash, why: &str) -> io::Result<()> {
        let dir = self.root.join(REFUSED);
        fs::create_dir_all(&dir).await?;
        fs::write(dir.join(hash.to_string()), why).await
    }

    /// Why a server refused blob `hash`, when one did.
    pub fn refused(&self, hash: BlobHash) -> Option<String> {
        std::fs::read_to_string(self.root.join(REFUSED).join(hash.to_string())).ok()
    }

    fn partial(&self, owner: &str, hash: BlobHash) -> io::Result<PathBuf> {
        if owner.is_empty() || !owner.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_') {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "an upload's owner is letters, digits, - and _"));
        }
        Ok(self.root.join(PARTIAL).join(owner).join(hash.to_string()))
    }

    /// Every stored blob and when it was written, listed on one blocking
    /// thread rather than one for each blob.
    pub async fn list(&self) -> io::Result<Vec<(BlobHash, SystemTime)>> {
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut found = match &store.rows {
                Some(rows) => rows.list()?,
                None => Vec::new(),
            };
            found.extend(list_blobs(&store.root)?);
            if let Some(adoptions) = &store.adoptions {
                found.extend(adoptions.list()?);
            }
            Ok(found)
        })
        .await
        .map_err(io::Error::other)?
    }

    /// Removes blob `hash` if it was last written before `before`. It's set
    /// aside first and its time read after, so a store racing it, in this
    /// process or another, either touched it in time to keep it or finds it
    /// gone and writes it again ([`touch`]).
    pub async fn remove_if_older(&self, hash: BlobHash, before: SystemTime) -> io::Result<bool> {
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            let row = match &store.rows {
                Some(rows) => rows.remove_if_older(hash, before)?,
                None => false,
            };
            let file = match set_aside(&store.root, hash)? {
                Some((aside, form)) => finish_sweep(&store.root, hash, (&aside, form), before)?,
                None => false,
            };
            let adopted = match &store.adoptions {
                Some(adoptions) => adoptions.remove_if_older(hash, before)?,
                None => false,
            };
            Ok(row || file || adopted)
        })
        .await
        .map_err(io::Error::other)?
    }

    /// Puts back the blobs a sweep set aside and never finished with, as when
    /// it stopped midway; the next sweep looks at them again.
    pub async fn restore_set_aside(&self) -> io::Result<usize> {
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || restore_set_aside(&root)).await.map_err(io::Error::other)?
    }

    /// Notes that no one has blob `hash` (ADR 0146), as a server said of it.
    pub fn note_not_kept(&self, hash: BlobHash, note: &NotKeptNote) -> io::Result<()> {
        not_kept::write(&self.root, hash, note)
    }

    /// What's known of blob `hash` when no one has it: it changed here
    /// before it was uploaded, or a server said so.
    pub fn not_kept(&self, hash: BlobHash) -> Option<NotKeptNote> {
        not_kept::read(&self.root, hash)
    }

    /// Every blob no one has, with what's known of it.
    pub fn not_kept_blobs(&self) -> Vec<(BlobHash, NotKeptNote)> {
        not_kept::list(&self.root)
    }

    /// Notes that the server has heard blob `hash` wasn't kept.
    pub fn sent_not_kept(&self, hash: BlobHash) -> io::Result<()> {
        match not_kept::read(&self.root, hash) {
            Some(note) if !note.sent => not_kept::write(&self.root, hash, &NotKeptNote { sent: true, ..note }),
            _ => Ok(()),
        }
    }

    /// Forgets that blob `hash` wasn't kept, as when the deltas naming it
    /// are erased.
    pub fn forget_not_kept(&self, hash: BlobHash) -> io::Result<()> {
        not_kept::forget(&self.root, hash)
    }

    /// The blobs a server refused, which stay: no server has them.
    pub fn refused_blobs(&self) -> io::Result<Vec<BlobHash>> {
        let Ok(entries) = std::fs::read_dir(self.root.join(REFUSED)) else {
            return Ok(Vec::new());
        };
        Ok(entries.flatten().filter_map(|entry| entry.file_name().to_string_lossy().parse().ok()).collect())
    }

    pub async fn remove(&self, hash: BlobHash) -> io::Result<()> {
        if let Some(rows) = self.rows.clone() {
            tokio::task::spawn_blocking(move || rows.remove(hash)).await.map_err(io::Error::other)??;
        }
        if let Some(adoptions) = self.adoptions.clone() {
            tokio::task::spawn_blocking(move || adoptions.remove(hash)).await.map_err(io::Error::other)??;
        }
        if let Some(acknowledgements) = self.acknowledgements.clone() {
            tokio::task::spawn_blocking(move || acknowledgements.remove(hash)).await.map_err(io::Error::other)??;
        }
        for form in [Form::Raw, Form::Packed] {
            match fs::remove_file(form.path(&self.root, hash)).await {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        Ok(())
    }

    pub(crate) fn remove_files(&self, hash: BlobHash) {
        for form in [Form::Raw, Form::Packed] {
            let _ = std::fs::remove_file(form.path(&self.root, hash));
        }
    }

    /// The bytes of blob `hash`'s file, when it's small enough to be a row
    /// and they match its hash.
    pub(crate) fn read_small_file(&self, hash: BlobHash) -> Option<Vec<u8>> {
        let (path, form) = stored(&self.root, hash)?;
        let mut blob = Blob::open(&path, form).ok()?;
        if blob.len() > ROW_MAX as u64 {
            return None;
        }
        let mut bytes = Vec::new();
        io::Read::read_to_end(&mut blob, &mut bytes).ok()?;
        (Self::hash(&bytes) == hash).then_some(bytes)
    }

    /// Moves the files of blobs small enough to be rows, as earlier builds
    /// stored them, into rows, and says how many moved (ADR 0152). Until
    /// then they're read where they are. Cut short, it starts again where
    /// it was; the daemon runs it in the background once it starts.
    pub async fn move_in_rows(&self) -> io::Result<usize> {
        let Some(rows) = self.rows.clone() else {
            return Ok(0);
        };
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            let files = list_blobs(&store.root)?;
            rows.move_in(&store, files)
        })
        .await
        .map_err(io::Error::other)?
    }
}

/// How a blob is kept on disk, which its file's name says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Form {
    /// The bytes as they are, as every blob was before compression.
    Raw,
    /// Compressed frames and their seek table (`packed`).
    Packed,
}

/// What a compressed blob's file name ends with.
const PACKED_SUFFIX: &str = ".zst";

impl Form {
    fn path(self, root: &Path, hash: BlobHash) -> PathBuf {
        let hex = hash.to_string();
        let dir = root.join(&hex[..2]);
        match self {
            Self::Raw => dir.join(&hex[2..]),
            Self::Packed => dir.join(format!("{}{PACKED_SUFFIX}", &hex[2..])),
        }
    }
}

/// Where blob `hash` is, and how it's kept, when it's stored. A blob kept
/// in both forms keeps its raw one, which every writer settles on alike,
/// so concurrent writers never remove both.
fn stored(root: &Path, hash: BlobHash) -> Option<(PathBuf, Form)> {
    let (raw, packed) = (Form::Raw.path(root, hash), Form::Packed.path(root, hash));
    if raw.is_file() {
        if packed.is_file() {
            let _ = std::fs::remove_file(packed);
        }
        return Some((raw, Form::Raw));
    }
    packed.is_file().then_some((packed, Form::Packed))
}

#[cfg(test)]
pub(crate) fn stored_for_tests(root: &Path, hash: BlobHash) -> Option<(PathBuf, Form)> {
    stored(root, hash)
}

/// Makes blob `hash` new again if it's stored, in whichever form; `false`
/// when it isn't, or a sweep removed it just now, for the caller to write it.
fn fresh(root: &Path, hash: BlobHash) -> io::Result<bool> {
    let Some((path, _)) = stored(root, hash) else {
        return Ok(false);
    };
    match touch(&path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Makes the blob at `path` new again, or fails with `NotFound` for a caller
/// to write it again. It's looked for once more after: a sweep that set it
/// aside since it was opened reads its time after setting it aside, so it
/// either sees this touch and puts it back, or set it aside before this look.
/// Windows changes a file's times only through a handle that may write.
fn touch(path: &Path) -> io::Result<()> {
    std::fs::File::options().write(true).open(path)?.set_modified(SystemTime::now())?;
    std::fs::metadata(path).map(drop)
}

/// Notes a read of the blob at `path`, so eviction drops what was read
/// longest ago (ADR 0155): its time is made new again unless it is already
/// within [`READ_TOUCH`]. A store that can't be written to reads all the same.
fn used(path: &Path) {
    let stale = std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .is_ok_and(|used| used.elapsed().is_ok_and(|since| since > READ_TOUCH));
    if stale {
        let _ = touch(path);
    }
}

/// Where a sweep sets blob `hash`, kept in `form`, aside while it decides:
/// named so [`list_blobs`] passes it by, and so it's put back in its form.
fn aside_path(root: &Path, hash: BlobHash, form: Form) -> PathBuf {
    let suffix = if form == Form::Packed { PACKED_SUFFIX } else { "" };
    form.path(root, hash).with_file_name(format!("{SET_ASIDE}{hash}{suffix}-{}", std::process::id()))
}

/// Moves blob `hash` aside; `None` when it isn't stored.
fn set_aside(root: &Path, hash: BlobHash) -> io::Result<Option<(PathBuf, Form)>> {
    for form in [Form::Raw, Form::Packed] {
        let aside = aside_path(root, hash, form);
        match std::fs::rename(form.path(root, hash), &aside) {
            Ok(()) => return Ok(Some((aside, form))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

/// Removes the blob set aside at `aside` if it was last written before
/// `before`, else puts it back. Putting it back may replace a copy a store
/// wrote meanwhile: their bytes are the same.
fn finish_sweep(root: &Path, hash: BlobHash, (aside, form): (&Path, Form), before: SystemTime) -> io::Result<bool> {
    let written = std::fs::metadata(aside).and_then(|meta| meta.modified());
    if written.as_ref().is_ok_and(|written| *written < before) {
        std::fs::remove_file(aside)?;
        return Ok(true);
    }
    match std::fs::rename(aside, form.path(root, hash)) {
        Ok(()) => {
            // A store may have written the other form meanwhile.
            stored(root, hash);
            written.map(|_| false)
        }
        // Put back already, by a sweep restoring what an earlier one left.
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn restore_set_aside(root: &Path) -> io::Result<usize> {
    let mut restored = 0;
    let Ok(dirs) = std::fs::read_dir(root) else {
        return Ok(0);
    };
    for dir in dirs.flatten() {
        if !dir.file_type()?.is_dir() {
            continue;
        }
        for file in std::fs::read_dir(dir.path())?.flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            let Some((kept, _)) = name.strip_prefix(SET_ASIDE).and_then(|rest| rest.rsplit_once('-')) else {
                continue;
            };
            let (hash, form) = match kept.strip_suffix(PACKED_SUFFIX) {
                Some(hash) => (hash, Form::Packed),
                None => (kept, Form::Raw),
            };
            if let Ok(hash) = hash.parse::<BlobHash>() {
                std::fs::rename(file.path(), form.path(root, hash))?;
                stored(root, hash);
                restored += 1;
            }
        }
    }
    Ok(restored)
}

/// A stored blob's raw bytes, read and seeked as a file's, whether it's
/// kept raw or compressed.
pub struct Blob {
    kept: Kept,
    len: u64,
    position: u64,
}

enum Kept {
    File(std::fs::File),
    Packed(std::fs::File, crate::packed::Unpacker),
    Row(Vec<u8>),
    Adopted(Box<Adopting>),
}

/// An adopted blob's working file, hashed as it's read from the start, so
/// a file changed with its stat kept fails rather than gives other bytes.
struct Adopting {
    file: std::fs::File,
    /// `None` once a seek skipped some of it: a range read checks the stat
    /// alone.
    hasher: Option<blake3::Hasher>,
    adopted: Adopted,
    adoptions: Adoptions,
    root: PathBuf,
}

impl Adopting {
    fn not_kept(&self) -> io::Error {
        let hash = self.adopted.hash;
        let _ = self.adoptions.drop_row(hash, &self.adopted.path);
        if self.adoptions.get(hash).is_ok_and(|rows| rows.is_empty()) {
            lost(&self.root, &self.adoptions, hash, self.adopted.size);
        }
        NotKept(hash).into()
    }
}

/// Notes that adopted blob `hash` has no file left that matches, when it
/// was held back until Hand off: nothing uploaded it, so no one has it
/// (ADR 0146). One the server had is only no longer here.
fn lost(root: &Path, adoptions: &Adoptions, hash: BlobHash, size: u64) {
    let held = root.join(HELD).join(hash.to_string());
    if stored(root, hash).is_some() || adoptions.get(hash).is_ok_and(|rows| !rows.is_empty()) {
        return;
    }
    let Ok(family) = std::fs::read_to_string(&held) else {
        return;
    };
    let family = Some(family.trim().to_owned()).filter(|family| !family.is_empty());
    let note = NotKeptNote { size: Some(size), here: true, family, ..NotKeptNote::default() };
    if not_kept::write(root, hash, &note).is_ok() {
        let _ = std::fs::remove_file(held);
    }
}

impl std::fmt::Debug for Blob {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kept = match self.kept {
            Kept::File(_) => "raw",
            Kept::Packed(..) => "compressed",
            Kept::Row(_) => "row",
            Kept::Adopted(_) => "adopted",
        };
        formatter.debug_struct("Blob").field("len", &self.len).field("kept", &kept).finish()
    }
}

impl Blob {
    fn open(path: &Path, form: Form) -> io::Result<Self> {
        let mut file = std::fs::File::open(path)?;
        match form {
            Form::Raw => {
                let len = file.metadata()?.len();
                Ok(Self { kept: Kept::File(file), len, position: 0 })
            }
            Form::Packed => {
                let unpacker = crate::packed::Unpacker::new(crate::packed::Frames::read(&mut file)?)?;
                file.seek(io::SeekFrom::Start(0))?;
                Ok(Self { len: unpacker.len(), kept: Kept::Packed(file, unpacker), position: 0 })
            }
        }
    }

    fn row(bytes: Vec<u8>) -> Self {
        Self { len: bytes.len() as u64, kept: Kept::Row(bytes), position: 0 }
    }

    fn adopted(file: std::fs::File, adopted: Adopted, adoptions: Adoptions, root: PathBuf) -> Self {
        let len = adopted.size;
        let adopting = Adopting { file, hasher: Some(blake3::Hasher::new()), adopted, adoptions, root };
        Self { kept: Kept::Adopted(Box::new(adopting)), len, position: 0 }
    }

    /// Its size in raw bytes.
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl io::Read for Blob {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let read = match &mut self.kept {
            Kept::File(file) => file.read(out)?,
            Kept::Packed(file, unpacker) => unpacker.read_at(file, self.position, out)?,
            Kept::Row(bytes) => {
                let from = usize::try_from(self.position).unwrap_or(usize::MAX).min(bytes.len());
                let read = out.len().min(bytes.len() - from);
                out[..read].copy_from_slice(&bytes[from..from + read]);
                read
            }
            Kept::Adopted(adopting) => {
                // A file grown since gives what it held when adopted.
                let left = self.len.saturating_sub(self.position);
                let most = usize::try_from(left).unwrap_or(usize::MAX).min(out.len());
                if most == 0 {
                    return Ok(0);
                }
                // Before each read, so a file written to meanwhile gives
                // nothing more, not only fails once it's read whole.
                if !adopting.adopted.matches(&silt_os::FileStat::of(&adopting.file.metadata()?)) {
                    return Err(adopting.not_kept());
                }
                let read = adopting.file.read(&mut out[..most])?;
                if read == 0 {
                    return Err(adopting.not_kept());
                }
                if let Some(hasher) = &mut adopting.hasher {
                    hasher.update(&out[..read]);
                }
                if self.position + read as u64 == self.len
                    && let Some(hasher) = adopting.hasher.take()
                    && BlobHash(*hasher.finalize().as_bytes()) != adopting.adopted.hash
                {
                    return Err(adopting.not_kept());
                }
                read
            }
        };
        self.position += read as u64;
        Ok(read)
    }
}

impl io::Seek for Blob {
    fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
        if let Kept::File(file) = &mut self.kept {
            self.position = file.seek(to)?;
            return Ok(self.position);
        }
        let position = match to {
            io::SeekFrom::Start(offset) => Some(offset),
            io::SeekFrom::End(delta) => self.len.checked_add_signed(delta),
            io::SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
        };
        let position = position.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "a seek before the start"))?;
        if let Kept::Adopted(adopting) = &mut self.kept {
            adopting.file.seek(io::SeekFrom::Start(position))?;
            if position == 0 {
                adopting.hasher = Some(blake3::Hasher::new());
            } else if position != self.position {
                adopting.hasher = None;
            }
        }
        self.position = position;
        Ok(self.position)
    }
}

/// Uploads under way, by owner; named so [`list_blobs`] passes them by.
const PARTIAL: &str = ".partial";
/// Blobs waiting to be uploaded after their deltas.
const DEFERRED: &str = ".deferred";
/// Blobs held back until Hand off (ADR 0146).
const HELD: &str = ".held";
/// Blobs a server refused, with why.
const REFUSED: &str = ".refused";
/// How a blob a sweep set aside is named, before its hash and the sweep's
/// process.
const SET_ASIDE: &str = ".sweep-";

/// How a chunk of an upload went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chunked {
    /// So much of the blob has arrived.
    Received(u64),
    /// The blob is whole and stored.
    Stored,
}

#[derive(Debug, thiserror::Error)]
pub enum ChunkError {
    #[error("the upload has {received} bytes so far")]
    Offset { received: u64 },
    #[error("the chunk runs past the blob's size")]
    Exceeds,
    #[error("the blob's content doesn't match its hash")]
    Damaged,
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// The file's hash and length, read a block at a time.
pub fn hash_file(path: &Path) -> io::Result<(BlobHash, u64)> {
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(std::fs::File::open(path)?)?;
    let size = std::fs::metadata(path)?.len();
    Ok((BlobHash(*hasher.finalize().as_bytes()), size))
}

fn put_file(root: &Path, durable: bool, source: &Path, take: bool) -> io::Result<(BlobHash, u64)> {
    // A file that stays raw, as most uploads (videos, images) do, is moved
    // rather than written again.
    if take
        && !compresses(std::fs::File::open(source)?)?
        && let Some(moved) = move_file(root, durable, source)?
    {
        return Ok(moved);
    }
    let stored = put_reader(root, durable, std::fs::File::open(source)?)?;
    if take {
        std::fs::remove_file(source)?;
    }
    Ok(stored)
}

/// Whether the blob `reader` gives is kept compressed, by its first frame.
fn compresses(mut reader: impl io::Read) -> io::Result<bool> {
    let mut frame = vec![0; FRAME];
    let read = read_block(&mut reader, &mut frame)?;
    if read == 0 {
        return Ok(false);
    }
    let packed = Packer::new()?.compress(&frame[..read])?;
    Ok(saves(read as u64, packed.len() as u64 + table_size(1)))
}

/// Moves the file at `source` in as its blob, so a large file isn't written
/// twice; `None` when it can't be moved, as across file systems.
fn move_file(root: &Path, durable: bool, source: &Path) -> io::Result<Option<(BlobHash, u64)>> {
    let (hash, size) = hash_file(source)?;
    if fresh(root, hash)? {
        std::fs::remove_file(source)?;
        return Ok(Some((hash, size)));
    }
    let path = Form::Raw.path(root, hash);
    let dir = path.parent().expect("blob paths have a parent");
    std::fs::create_dir_all(dir)?;
    let temporary = dir.join(temporary_name());
    if std::fs::rename(source, &temporary).is_err() {
        return Ok(None);
    }
    let kept = (|| {
        if durable {
            // Windows flushes a file only through a handle that may write to it.
            std::fs::File::options().write(true).open(&temporary)?.sync_all()?;
        }
        std::fs::rename(&temporary, &path)
    })();
    if let Err(error) = kept {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    if durable {
        silt_os::sync_dir(dir)?;
    }
    stored(root, hash);
    Ok(Some((hash, size)))
}

/// Blocks of zeros this long are skipped rather than written, so a sparse
/// file, such as a disk image, stays sparse when it's kept raw.
const BLOCK: usize = 256 * 1024;

/// Stores what `reader` gives, hashed as it's copied, so it's read once and
/// never held whole: into a file of this call's own, synced, then renamed
/// into place.
fn put_reader(root: &Path, durable: bool, mut reader: impl io::Read) -> io::Result<(BlobHash, u64)> {
    std::fs::create_dir_all(root)?;
    let mut temporaries = vec![root.join(temporary_name())];
    let stored = (|| {
        let mut file = std::fs::File::create(&temporaries[0])?;
        let (hash, size, mut form) = copy_hashing(&mut reader, &mut file)?;
        if form == Form::Packed && !saves(size, file.metadata()?.len()) {
            // The first frame compressed and the rest didn't: kept raw after all.
            temporaries.push(root.join(temporary_name() + "-raw"));
            let mut raw = std::fs::File::create(&temporaries[1])?;
            drop(file);
            let mut blob = Blob::open(&temporaries[0], Form::Packed)?;
            copy_raw(&mut blob, &mut raw, Sparse::default())?;
            file = raw;
            temporaries.swap(0, 1);
            form = Form::Raw;
        }
        if durable {
            file.sync_all()?;
        }
        drop(file);
        if fresh(root, hash)? {
            return Ok((hash, size));
        }
        let path = form.path(root, hash);
        let dir = path.parent().expect("blob paths have a parent");
        std::fs::create_dir_all(dir)?;
        std::fs::rename(&temporaries[0], &path)?;
        if durable {
            silt_os::sync_dir(dir)?;
        }
        // Another writer may have kept it in the other form meanwhile.
        stored(root, hash);
        Ok((hash, size))
    })();
    for temporary in &temporaries {
        let _ = std::fs::remove_file(temporary);
    }
    stored
}

/// Clones `source` into the store, kept raw: only a blob kept as it is can
/// share its blocks with the file it came from. A clone that compresses is
/// packed from the clone instead, which, unlike the file, can't change.
fn put_clone(
    root: &Path,
    durable: bool,
    source: &std::fs::File,
    path: &Path,
    expect: Option<BlobHash>,
) -> io::Result<Option<(BlobHash, u64)>> {
    std::fs::create_dir_all(root)?;
    if !silt_os::clones_between(path, root) {
        return Ok(None);
    }
    let temporary = root.join(temporary_name());
    // A clone that fails is only a copy not saved.
    if silt_os::clone_file(source, &temporary).is_err() {
        return Ok(None);
    }
    let stored = (|| {
        let (hash, size) = hash_file(&temporary)?;
        if expect.is_some_and(|expect| expect != hash) {
            return Ok(None);
        }
        if fresh(root, hash)? {
            return Ok(Some((hash, size)));
        }
        if compresses(std::fs::File::open(&temporary)?)? {
            return put_reader(root, durable, std::fs::File::open(&temporary)?).map(Some);
        }
        if durable {
            // Windows flushes a file only through a handle that may write to it.
            std::fs::File::options().write(true).open(&temporary)?.sync_all()?;
        }
        let path = Form::Raw.path(root, hash);
        let dir = path.parent().expect("blob paths have a parent");
        std::fs::create_dir_all(dir)?;
        std::fs::rename(&temporary, &path)?;
        if durable {
            silt_os::sync_dir(dir)?;
        }
        // Another writer may have kept it compressed meanwhile.
        stored(root, hash);
        Ok(Some((hash, size)))
    })();
    let _ = std::fs::remove_file(&temporary);
    stored
}

/// Copies what `reader` gives into `file`, hashing it: compressed when its
/// first frame compresses, else raw.
fn copy_hashing(reader: &mut impl io::Read, file: &mut std::fs::File) -> io::Result<(BlobHash, u64, Form)> {
    let (mut hasher, mut frame, mut size) = (blake3::Hasher::new(), vec![0; FRAME], 0u64);
    let read = read_block(reader, &mut frame)?;
    hasher.update(&frame[..read]);
    size += read as u64;
    let mut packer = Packer::new()?;
    let first = packer.compress(&frame[..read])?;
    if read == 0 || !saves(read as u64, first.len() as u64 + table_size(1)) {
        let mut sparse = Sparse::default();
        sparse.write(file, &frame[..read])?;
        let mut tee = Hashing { inner: reader, hasher: &mut hasher, size: &mut size };
        copy_raw(&mut tee, file, sparse)?;
        return Ok((BlobHash(*hasher.finalize().as_bytes()), size, Form::Raw));
    }
    let mut out = io::BufWriter::new(file);
    packer.write(&mut out, &first, read)?;
    loop {
        let read = read_block(reader, &mut frame)?;
        if read == 0 {
            break;
        }
        hasher.update(&frame[..read]);
        size += read as u64;
        let packed = packer.compress(&frame[..read])?;
        packer.write(&mut out, &packed, read)?;
    }
    packer.finish(&mut out)?;
    io::Write::flush(&mut out)?;
    Ok((BlobHash(*hasher.finalize().as_bytes()), size, Form::Packed))
}

/// A reader that hashes and counts what passes through it.
struct Hashing<'a, R> {
    inner: R,
    hasher: &'a mut blake3::Hasher,
    size: &'a mut u64,
}

impl<R: io::Read> io::Read for Hashing<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(out)?;
        self.hasher.update(&out[..read]);
        *self.size += read as u64;
        Ok(read)
    }
}

/// Copies `reader` to `file` raw after what `sparse` wrote, a block at a
/// time, with blocks of zeros left as holes.
fn copy_raw(reader: &mut impl io::Read, file: &mut std::fs::File, mut sparse: Sparse) -> io::Result<()> {
    let mut block = vec![0; BLOCK];
    loop {
        let read = read_block(reader, &mut block)?;
        if read == 0 {
            break;
        }
        sparse.write(file, &block[..read])?;
    }
    sparse.finish(file)
}

/// Writes raw bytes, seeking past blocks of zeros.
#[derive(Default)]
struct Sparse {
    written: u64,
    skipped: bool,
}

impl Sparse {
    fn write(&mut self, file: &mut std::fs::File, bytes: &[u8]) -> io::Result<()> {
        use std::io::Write as _;
        for block in bytes.chunks(BLOCK) {
            if block.len() == BLOCK && block.iter().all(|byte| *byte == 0) {
                file.seek(io::SeekFrom::Current(i64::try_from(block.len()).expect("a block fits")))?;
                self.skipped = true;
            } else {
                file.write_all(block)?;
                self.skipped = false;
            }
            self.written += block.len() as u64;
        }
        Ok(())
    }

    fn finish(&self, file: &mut std::fs::File) -> io::Result<()> {
        // Zeros at the end are a hole only by setting the length. A file
        // system may allocate that tail anyway, which costs its space and
        // nothing else: the blob reads the same either way.
        if self.skipped {
            file.set_len(self.written)?;
        }
        Ok(())
    }
}

/// Fills `block` as far as the reader goes, so a block of zeros is seen
/// whole even from a reader that gives less at a time.
fn read_block(reader: &mut impl io::Read, block: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < block.len() {
        match reader.read(&mut block[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

fn temporary_name() -> String {
    // The clock alone can repeat between threads: macOS's counts microseconds.
    static TAKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let unique = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |since| since.as_nanos());
    let taken = TAKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!(".{}-{unique}-{taken}.tmp", std::process::id())
}

fn list_blobs(root: &Path) -> io::Result<Vec<(BlobHash, SystemTime)>> {
    Ok(walk_files(root)?.into_iter().map(|file| (file.hash, file.used)).collect())
}

fn walk_files(root: &Path) -> io::Result<Vec<KeptFile>> {
    let mut found = Vec::new();
    let Ok(dirs) = std::fs::read_dir(root) else {
        return Ok(found);
    };
    for dir in dirs {
        let dir = dir?;
        let prefix = dir.file_name().to_string_lossy().into_owned();
        if prefix.len() != 2 || !dir.file_type()?.is_dir() {
            continue;
        }
        for file in std::fs::read_dir(dir.path())? {
            let file = file?;
            let name = file.file_name().to_string_lossy().into_owned();
            let name = format!("{prefix}{}", name.strip_suffix(PACKED_SUFFIX).unwrap_or(&name));
            if let Ok(hash) = name.parse::<BlobHash>() {
                let meta = file.metadata()?;
                found.push(KeptFile { hash, size: meta.len(), used: meta.modified()? });
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temporary_names_never_repeat_across_threads() {
        let names: Vec<String> = std::thread::scope(|scope| {
            let threads: Vec<_> =
                (0..8).map(|_| scope.spawn(|| (0..2_000).map(|_| temporary_name()).collect::<Vec<_>>())).collect();
            threads.into_iter().flat_map(|thread| thread.join().expect("joins")).collect()
        });
        let unique: std::collections::HashSet<&String> = names.iter().collect();
        assert_eq!(unique.len(), names.len());
    }

    #[test]
    fn blobs_stored_from_many_threads_at_once_are_all_kept() {
        let dir = tempfile::tempdir().expect("dir");
        let blobs = BlobStore::new(dir.path().join("blobs"));
        // Half the same blob on every thread, half each thread's own.
        let texts: Vec<Vec<u8>> = (0..16).map(|thread| format!("blob {}\n", thread % 2 * thread).into_bytes()).collect();
        std::thread::scope(|scope| {
            for text in &texts {
                let blobs = &blobs;
                scope.spawn(move || {
                    for _ in 0..20 {
                        blobs.put_reader(&text[..]).expect("stored");
                    }
                });
            }
        });
        for text in &texts {
            assert_eq!(blobs.read(BlobStore::hash(text)).expect("read"), *text);
        }
        let left: Vec<_> = walk(&dir.path().join("blobs")).into_iter().filter(|name| name.ends_with(".tmp")).collect();
        assert!(left.is_empty(), "no temporary file is left behind: {left:?}");
    }

    fn walk(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .flat_map(|entry| {
                if entry.path().is_dir() { walk(&entry.path()) } else { vec![entry.file_name().to_string_lossy().into_owned()] }
            })
            .collect()
    }

    #[tokio::test]
    async fn a_file_is_stored_by_its_hash_and_taken_when_asked() {
        let dir = tempfile::tempdir().expect("dir");
        let blobs = BlobStore::new(dir.path().join("blobs"));
        let source = dir.path().join("clip.webm");
        std::fs::write(&source, b"\x1a\x45\xdf\xa3 a clip").expect("write");
        let (hash, size) = blobs.put_file(&source, false).await.expect("put");
        assert_eq!((hash, size), (BlobStore::hash(b"\x1a\x45\xdf\xa3 a clip"), 11));
        assert!(source.exists());
        assert_eq!(blobs.put_file(&source, true).await.expect("again").0, hash);
        assert!(!source.exists());
        assert_eq!(blobs.get(hash).await.expect("get"), b"\x1a\x45\xdf\xa3 a clip");
        assert!(blobs.contains(hash));
    }

    /// Bytes zstd can't make smaller.
    fn noise(len: usize) -> Vec<u8> {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 32) as u8
            })
            .collect()
    }

    /// Text zstd makes much smaller, `len` bytes of it.
    fn text(len: usize) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(len);
        let mut line = 0u64;
        while bytes.len() < len {
            bytes.extend(format!("{line:>6}: fn handle(request: Request) -> Response {{ todo!() }}\n").bytes());
            line += 1;
        }
        bytes.truncate(len);
        bytes
    }

    fn packed(dir: &Path, hash: BlobHash) -> bool {
        Form::Packed.path(dir, hash).is_file()
    }

    #[test]
    fn a_stream_is_stored_by_its_hash_and_stays_sparse_when_raw() {
        let dir = tempfile::tempdir().expect("dir");
        let blobs = BlobStore::new(dir.path().join("blobs"));
        // The first frame doesn't compress, so it's kept raw, holes and all.
        let mut bytes = noise(FRAME);
        bytes.resize(FRAME + BLOCK * 3 + 17, 0);
        bytes[FRAME + BLOCK + 5] = 7;
        // A reader giving a few bytes at a time still has its zeros seen whole.
        let trickle = io::Read::chain(&bytes[..10], &bytes[10..]);
        let (hash, size) = blobs.put_reader(trickle).expect("put");
        assert_eq!((hash, size), (BlobStore::hash(&bytes), bytes.len() as u64));
        assert!(!packed(&dir.path().join("blobs"), hash));
        assert_eq!(blobs.read(hash).expect("read"), bytes);
        assert_eq!(blobs.put_reader(&bytes[..]).expect("again"), (hash, size), "once stored, it's only touched");
        assert_eq!(blobs.put_reader(&[][..]).expect("empty").0, BlobStore::hash(b""));
        // Ending in a hole, it's still as long as it was.
        let mut ending = noise(FRAME);
        ending.resize(FRAME + BLOCK * 2, 0);
        let (ending_hash, _) = blobs.put_reader(&ending[..]).expect("put");
        assert_eq!(blobs.size(ending_hash), Some(ending.len() as u64));
        assert_eq!(blobs.read(ending_hash).expect("read"), ending);
        let left: Vec<_> = std::fs::read_dir(dir.path().join("blobs"))
            .expect("lists")
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(left.is_empty(), "no temporary file is left behind");
        // Only where the file system keeps holes: the same bytes, written the
        // same way into a plain file and synced as the store syncs, say
        // whether it does. Measured unsynced, a file system that allocates
        // late, as APFS does, reports fewer blocks than it will keep.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            let allocated = |path: &Path| std::fs::metadata(path).expect("stat").blocks() * 512;
            let probe = dir.path().join("blobs").join("probe");
            let mut file = std::fs::File::create(&probe).expect("creates");
            copy_raw(&mut &bytes[..], &mut file, Sparse::default()).expect("writes");
            file.sync_all().expect("syncs");
            drop(file);
            let keeps_holes = allocated(&probe) < bytes.len() as u64;
            let sparse = allocated(&Form::Raw.path(&dir.path().join("blobs"), hash)) < bytes.len() as u64;
            assert_eq!(sparse, keeps_holes, "zeros take no space where the file system keeps holes");
        }
    }

    fn temporaries(root: &Path) -> usize {
        std::fs::read_dir(root)
            .map_or(0, |entries| entries.flatten().filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp")).count())
    }

    #[test]
    fn a_file_is_cloned_only_where_its_volume_clones() {
        let dir = tempfile::tempdir().expect("dir");
        let blobs = BlobStore::new(dir.path().join("blobs"));
        let source = dir.path().join("asset.bin");
        std::fs::write(&source, b"\x89PNG an image").expect("write");
        let file = std::fs::File::open(&source).expect("opens");
        let cloned = blobs.put_clone(&file, &source, None).expect("tries");
        let clones = silt_os::clones_between(&source, &dir.path().join("blobs"));
        assert_eq!(cloned.is_some(), clones, "a clone only where the volume clones");
        assert_eq!(temporaries(&dir.path().join("blobs")), 0);
        if !clones {
            assert!(!blobs.contains(BlobStore::hash(b"\x89PNG an image")), "left for the caller to copy");
        }
    }

    /// Run it with `SILT_TEST_CLONE_DIR` set to a folder on btrfs, XFS with
    /// reflinks or APFS (see `silt-daemon`'s disk tests).
    #[test]
    #[ignore = "needs a volume with clones, named by SILT_TEST_CLONE_DIR"]
    fn a_clone_is_stored_as_its_own_blob() {
        let dir = std::env::var_os("SILT_TEST_CLONE_DIR").expect("SILT_TEST_CLONE_DIR names a volume with clones");
        let dir = tempfile::tempdir_in(dir).expect("dir");
        let root = dir.path().join("blobs");
        let blobs = BlobStore::new(&root);
        let source = dir.path().join("asset.bin");
        std::fs::write(&source, b"\x89PNG an image").expect("write");
        let mut read_only = std::fs::metadata(&source).expect("stat").permissions();
        read_only.set_readonly(true);
        std::fs::set_permissions(&source, read_only).expect("chmod");
        let file = std::fs::File::open(&source).expect("opens");
        let hash = BlobStore::hash(b"\x89PNG an image");

        assert_eq!(blobs.put_clone(&file, &source, Some(BlobStore::hash(b"other"))).expect("tries"), None, "not as expected");
        assert!(!blobs.contains(hash));
        assert_eq!(blobs.put_clone(&file, &source, Some(hash)).expect("clones"), Some((hash, 13)));
        assert_eq!(blobs.read(hash).expect("stored"), b"\x89PNG an image");
        // A read-only file's clone is still the store's to touch and sweep.
        assert_eq!(blobs.put_clone(&file, &source, None).expect("again"), Some((hash, 13)));
        assert!(blobs.put_reader(&b"\x89PNG an image"[..]).is_ok());
        assert_eq!(temporaries(&root), 0);

        let out = dir.path().join("checkout.bin");
        assert!(blobs.clone_to(hash, &out).expect("clones out"));
        assert_eq!(std::fs::read(&out).expect("reads"), b"\x89PNG an image");
        assert!(!blobs.clone_to(BlobStore::hash(b"missing"), &dir.path().join("missing")).expect("tries"));

        // A clone that compresses is packed from the clone, and a packed blob
        // isn't cloned out: its file isn't its bytes.
        let notes = dir.path().join("notes.log");
        let bytes = text(FRAME * 2);
        std::fs::write(&notes, &bytes).expect("write");
        let file = std::fs::File::open(&notes).expect("opens");
        let (hash, _) = blobs.put_clone(&file, &notes, None).expect("tries").expect("stored");
        assert!(packed(&root, hash), "kept compressed");
        assert_eq!(blobs.read(hash).expect("read"), bytes);
        assert!(!blobs.clone_to(hash, &dir.path().join("notes.out")).expect("tries"), "copied out instead");
        assert!(!dir.path().join("notes.out").exists());
        assert_eq!(temporaries(&root), 0);
    }

    #[tokio::test]
    async fn text_is_kept_compressed_and_read_back_raw() {
        let dir = tempfile::tempdir().expect("dir");
        let blobs = BlobStore::new(dir.path());
        let bytes = text(100_000);
        let hash = blobs.put(&bytes).await.expect("put");
        assert_eq!(hash, BlobStore::hash(&bytes), "named by its raw bytes");
        assert!(packed(dir.path(), hash));
        assert_eq!(blobs.get(hash).await.expect("get"), bytes);
        assert_eq!(blobs.read(hash).expect("read"), bytes);
        assert_eq!(blobs.size(hash), Some(bytes.len() as u64));
        let on_disk = blobs.size_on_disk(hash).expect("stored");
        assert!(on_disk * 10 < bytes.len() as u64, "{on_disk} bytes on disk for {} of text", bytes.len());
        // Any zstd reads it: the seek table is a frame decoders skip.
        let file = std::fs::read(Form::Packed.path(dir.path(), hash)).expect("file");
        assert_eq!(zstd::stream::decode_all(&file[..]).expect("decodes"), bytes);
        assert_eq!(blobs.put(&bytes).await.expect("again"), hash);
        assert_eq!(blobs.list().await.expect("list").iter().map(|(hash, _)| *hash).collect::<Vec<_>>(), vec![hash]);
        blobs.remove(hash).await.expect("remove");
        assert!(!blobs.contains(hash));
    }

    #[test]
    fn incompressible_and_empty_blobs_are_kept_raw() {
        let dir = tempfile::tempdir().expect("dir");
        let blobs = BlobStore::new(dir.path());
        for bytes in [noise(3 * FRAME + 5), noise(100), Vec::new(), b"tiny".to_vec()] {
            let (hash, size) = blobs.put_reader(&bytes[..]).expect("put");
            assert_eq!(size, bytes.len() as u64);
            assert!(!packed(dir.path(), hash), "{} bytes kept raw", bytes.len());
            assert_eq!(blobs.read(hash).expect("read"), bytes);
            assert_eq!(blobs.size(hash), Some(size));
        }
        // Text first and noise after: compressing saves too little, so it's
        // rewritten raw.
        let mut mixed = text(FRAME / 4);
        mixed.extend(noise(8 * FRAME));
        let (hash, _) = blobs.put_reader(&mixed[..]).expect("put");
        assert!(!packed(dir.path(), hash));
        assert_eq!(blobs.read(hash).expect("read"), mixed);
        let names: Vec<_> = std::fs::read_dir(dir.path().join(&hash.to_string()[..2]))
            .expect("lists")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 1, "no temporary file is left behind: {names:?}");
    }

    #[test]
    fn a_compressed_blob_is_read_by_range_from_any_frame() {
        use std::io::{Read as _, Seek as _};
        let dir = tempfile::tempdir().expect("dir");
        let blobs = BlobStore::new(dir.path());
        let bytes = text(FRAME * 5 / 2);
        let (hash, _) = blobs.put_reader(&bytes[..]).expect("put");
        assert!(packed(dir.path(), hash));
        let mut blob = blobs.open(hash).expect("open");
        assert_eq!(blob.len(), bytes.len() as u64);
        for (start, len) in [(0, 10), (FRAME - 3, 7), (FRAME * 2 + 100, 5000), (bytes.len() - 4, 4), (17, FRAME * 2)] {
            blob.seek(io::SeekFrom::Start(start as u64)).expect("seek");
            let mut part = Vec::new();
            (&mut blob).take(len as u64).read_to_end(&mut part).expect("read");
            assert_eq!(part, &bytes[start..start + len], "{len} bytes from {start}");
        }
        assert_eq!(blob.seek(io::SeekFrom::End(-2)).expect("from the end"), bytes.len() as u64 - 2);
        let mut tail = Vec::new();
        blob.read_to_end(&mut tail).expect("read");
        assert_eq!(tail, &bytes[bytes.len() - 2..]);
        assert_eq!(blob.read(&mut [0; 8]).expect("past the end"), 0);
        assert!(blob.seek(io::SeekFrom::Current(-(bytes.len() as i64) - 1)).is_err());
    }

    #[tokio::test]
    async fn a_blob_stored_raw_before_compression_reads_as_it_is() {
        let dir = tempfile::tempdir().expect("dir");
        let blobs = BlobStore::new(dir.path());
        let bytes = text(50_000);
        let hash = BlobStore::hash(&bytes);
        let path = Form::Raw.path(dir.path(), hash);
        std::fs::create_dir_all(path.parent().expect("dir")).expect("dir");
        std::fs::write(&path, &bytes).expect("write");
        assert!(blobs.contains(hash));
        assert_eq!(blobs.get(hash).await.expect("get"), bytes);
        assert_eq!(blobs.size(hash), Some(bytes.len() as u64));
        assert_eq!(blobs.put(&bytes).await.expect("put"), hash);
        assert!(!packed(dir.path(), hash), "nothing is rewritten");
    }

    #[tokio::test]
    async fn a_blob_is_never_kept_in_both_forms() {
        let dir = tempfile::tempdir().expect("dir");
        let blobs = BlobStore::new(dir.path());
        let bytes = text(FRAME + 10);
        let hash = blobs.put(&bytes).await.expect("put");
        assert!(packed(dir.path(), hash));
        // Written raw meanwhile, as an older build or a racing writer would.
        std::fs::write(Form::Raw.path(dir.path(), hash), &bytes).expect("raw");
        assert_eq!(blobs.put(&bytes).await.expect("again"), hash);
        assert!(!packed(dir.path(), hash), "the raw one stays, and only it");
        assert_eq!(blobs.read(hash).expect("read"), bytes);
        let names = std::fs::read_dir(dir.path().join(&hash.to_string()[..2])).expect("lists").count();
        assert_eq!(names, 1);
        assert_eq!(blobs.list().await.expect("list").len(), 1);
        // A stream of the same bytes, stored where the raw one is, adds none.
        assert_eq!(blobs.put_reader(&bytes[..]).expect("stream").0, hash);
        assert!(!packed(dir.path(), hash));
        blobs.remove(hash).await.expect("remove");
        assert!(!blobs.contains(hash));
    }

    #[tokio::test]
    async fn a_damaged_compressed_blob_counts_as_missing() {
        let dir = tempfile::tempdir().expect("dir");
        let blobs = BlobStore::new(dir.path());
        let bytes = text(FRAME * 2);
        let hash = blobs.put(&bytes).await.expect("put");
        let path = Form::Packed.path(dir.path(), hash);
        let mut file = std::fs::read(&path).expect("file");
        file[100] ^= 0xff;
        std::fs::write(&path, &file).expect("damage");
        assert_eq!(blobs.get(hash).await.expect_err("damaged").kind(), io::ErrorKind::NotFound);
        assert!(!blobs.contains(hash), "dropped, to be stored again");
        let hash = blobs.put(&bytes).await.expect("again");
        std::fs::write(Form::Packed.path(dir.path(), hash), b"short").expect("truncate");
        assert_eq!(blobs.read(hash).expect_err("damaged").kind(), io::ErrorKind::NotFound);
    }

    #[tokio::test]
    async fn a_file_taken_in_is_moved_when_raw_and_compressed_when_text() {
        let dir = tempfile::tempdir().expect("dir");
        let blobs = BlobStore::new(dir.path().join("blobs"));
        let (video, notes) = (dir.path().join("clip.webm"), dir.path().join("notes.txt"));
        std::fs::write(&video, noise(FRAME + 3)).expect("write");
        std::fs::write(&notes, text(FRAME + 3)).expect("write");
        #[cfg(unix)]
        let inode = std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(&video).expect("stat"));
        let (raw, _) = blobs.put_file(&video, true).await.expect("video");
        let (text_hash, _) = blobs.put_file(&notes, true).await.expect("notes");
        assert!(!video.exists() && !notes.exists());
        assert!(!packed(&dir.path().join("blobs"), raw), "noise is kept raw");
        #[cfg(unix)]
        assert_eq!(
            std::os::unix::fs::MetadataExt::ino(
                &std::fs::metadata(Form::Raw.path(&dir.path().join("blobs"), raw)).expect("stat")
            ),
            inode,
            "moved, not written again"
        );
        assert!(packed(&dir.path().join("blobs"), text_hash));
        assert_eq!(blobs.read(text_hash).expect("read"), text(FRAME + 3));
    }

    #[tokio::test]
    async fn an_upload_in_chunks_resumes_where_it_stopped_and_is_checked_whole() {
        let dir = tempfile::tempdir().expect("dir");
        let blobs = BlobStore::new(dir.path());
        let bytes: Vec<u8> = (0..10_000u32).map(|n| (n % 251) as u8).collect();
        let hash = BlobStore::hash(&bytes);
        let size = bytes.len() as u64;
        assert_eq!(blobs.append("7", hash, 0, &bytes[..4000], size).await.expect("first"), Chunked::Received(4000));
        assert!(matches!(blobs.append("7", hash, 0, &bytes[..4000], size).await, Err(ChunkError::Offset { received: 4000 })));
        assert_eq!(blobs.received("7", hash).await.expect("received"), 4000);
        assert_eq!(blobs.received("8", hash).await.expect("another's"), 0);
        assert_eq!(blobs.received_any(hash).await.expect("any"), 4000);
        assert!(matches!(blobs.append("7", hash, 4000, &bytes[4000..], size - 1).await, Err(ChunkError::Exceeds)));
        assert_eq!(blobs.append("7", hash, 4000, &bytes[4000..], size).await.expect("last"), Chunked::Stored);
        assert_eq!(blobs.get(hash).await.expect("whole"), bytes);
        assert_eq!(blobs.received("7", hash).await.expect("done"), 0);
        assert_eq!(blobs.list().await.expect("list").len(), 1);
    }

    #[tokio::test]
    async fn an_upload_that_doesnt_match_its_hash_is_dropped() {
        let dir = tempfile::tempdir().expect("dir");
        let blobs = BlobStore::new(dir.path());
        let hash = BlobStore::hash(b"what was promised");
        assert!(matches!(blobs.append("7", hash, 0, b"something else", 14).await, Err(ChunkError::Damaged)));
        assert!(!blobs.contains(hash));
        assert!(blobs.list().await.expect("list").is_empty());
        assert!(blobs.append("../x", hash, 0, b"a", 1).await.is_err());
    }

    fn age(blobs: &BlobStore, hash: BlobHash) {
        let old = SystemTime::now() - std::time::Duration::from_secs(60);
        let (path, _) = stored(&blobs.root, hash).expect("stored");
        std::fs::File::options().write(true).open(path).and_then(|file| file.set_modified(old)).expect("ages");
    }

    #[tokio::test]
    async fn a_store_racing_a_sweep_keeps_its_blob() {
        let dir = tempfile::tempdir().expect("dir");
        let (root, blobs) = (dir.path(), BlobStore::new(dir.path()));
        // Raw and compressed alike.
        for bytes in [b"named by a delta on its way".to_vec(), text(FRAME + 7)] {
            let hash = blobs.put(&bytes).await.expect("put");
            let before = SystemTime::now() - std::time::Duration::from_secs(1);

            // Stored while the sweep has it aside: written again, and the
            // sweep removes only its own copy.
            age(&blobs, hash);
            let (aside, form) = set_aside(root, hash).expect("sets aside").expect("stored");
            assert!(!blobs.contains(hash));
            assert_eq!(blobs.put(&bytes).await.expect("put"), hash);
            assert!(finish_sweep(root, hash, (&aside, form), before).expect("finishes"));
            assert_eq!(blobs.get(hash).await.expect("kept"), bytes);

            // Touched through a handle opened before it was set aside: the
            // sweep reads its time after, sees the touch and puts it back.
            age(&blobs, hash);
            let opened = std::fs::File::options().write(true).open(stored(root, hash).expect("stored").0).expect("opens");
            let (aside, form) = set_aside(root, hash).expect("sets aside").expect("stored");
            opened.set_modified(SystemTime::now()).expect("touches");
            assert!(!finish_sweep(root, hash, (&aside, form), before).expect("finishes"));
            assert_eq!(blobs.get(hash).await.expect("kept"), bytes);

            // Streamed or moved in while it's aside: written again too.
            let source = dir.path().join("upload");
            for take in [false, true] {
                age(&blobs, hash);
                let (aside, form) = set_aside(root, hash).expect("sets aside").expect("stored");
                std::fs::write(&source, &bytes).expect("writes");
                assert_eq!(blobs.put_file(&source, take).await.expect("put").0, hash);
                assert!(finish_sweep(root, hash, (&aside, form), before).expect("finishes"));
                assert!(blobs.contains(hash), "taken: {take}");
            }
            age(&blobs, hash);
            let (aside, form) = set_aside(root, hash).expect("sets aside").expect("stored");
            assert_eq!(blobs.put_reader(&bytes[..]).expect("put").0, hash);
            assert!(finish_sweep(root, hash, (&aside, form), before).expect("finishes"));
            assert_eq!(blobs.read(hash).expect("read"), bytes);
            let names = std::fs::read_dir(root.join(&hash.to_string()[..2])).expect("dir").count();
            assert_eq!(names, 1, "one file for the blob, nothing set aside left");
        }
        assert_eq!(blobs.list().await.expect("list").len(), 2);
    }

    #[tokio::test]
    async fn a_compressed_blob_a_sweep_sets_aside_keeps_its_form() {
        let dir = tempfile::tempdir().expect("dir");
        let blobs = BlobStore::new(dir.path());
        let bytes = text(FRAME * 2);
        let hash = blobs.put(&bytes).await.expect("put");
        assert!(packed(dir.path(), hash));
        let (aside, form) = set_aside(dir.path(), hash).expect("sets aside").expect("stored");
        assert_eq!(form, Form::Packed);
        assert!(aside.file_name().expect("named").to_string_lossy().starts_with(SET_ASIDE));
        assert!(blobs.list().await.expect("list").is_empty(), "set aside, it isn't listed");
        assert_eq!(blobs.restore_set_aside().await.expect("restores"), 1);
        assert!(packed(dir.path(), hash), "put back compressed, under its .zst name");
        assert_eq!(blobs.read(hash).expect("read"), bytes);
        // Kept when newer than the sweep's cutoff, removed when older.
        assert!(!blobs.remove_if_older(hash, SystemTime::now() - std::time::Duration::from_secs(60)).await.expect("looks"));
        assert!(packed(dir.path(), hash));
        assert!(blobs.remove_if_older(hash, SystemTime::now() + std::time::Duration::from_secs(1)).await.expect("removes"));
        assert!(!blobs.contains(hash));
        assert_eq!(std::fs::read_dir(dir.path().join(&hash.to_string()[..2])).expect("dir").count(), 0, "nothing left aside");
    }

    #[tokio::test]
    async fn a_blob_a_stopped_sweep_set_aside_is_put_back() {
        let dir = tempfile::tempdir().expect("dir");
        let blobs = BlobStore::new(dir.path());
        let hash = blobs.put(b"set aside").await.expect("put");
        set_aside(dir.path(), hash).expect("sets aside").expect("stored");
        assert!(blobs.list().await.expect("list").is_empty(), "set aside, it isn't listed");
        assert_eq!(blobs.restore_set_aside().await.expect("restores"), 1);
        assert_eq!(blobs.get(hash).await.expect("back"), b"set aside");
        assert_eq!(blobs.restore_set_aside().await.expect("again"), 0);
        assert!(!blobs.remove_if_older(hash, SystemTime::now() - std::time::Duration::from_secs(60)).await.expect("looks"));
        assert!(blobs.remove_if_older(hash, SystemTime::now() + std::time::Duration::from_secs(1)).await.expect("removes"));
        assert!(!blobs.contains(hash));
        assert_eq!(std::fs::read_dir(dir.path().join(&hash.to_string()[..2])).expect("dir").count(), 0, "nothing left aside");
    }

    #[tokio::test]
    async fn held_uploads_are_kept_until_handed_off() {
        let dir = tempfile::tempdir().expect("tempdir");
        let blobs = BlobStore::new(dir.path());
        let hash = blobs.put(b"large").await.expect("put");
        blobs.hold_upload(hash, "family-1").await.expect("hold");
        assert!(blobs.is_held(hash));
        assert_eq!(blobs.held_uploads().expect("list"), vec![(hash, "family-1".to_owned())]);
        assert!(blobs.deferred_uploads().expect("list").is_empty(), "nothing uploads it by itself");
        assert!(blobs.list().await.expect("list").iter().all(|(listed, _)| *listed == hash), "it isn't listed as a blob");
        blobs.uploaded(hash).await.expect("uploaded");
        assert!(!blobs.is_held(hash));
        assert!(blobs.held_uploads().expect("list").is_empty());
    }

    #[tokio::test]
    async fn deferred_uploads_are_kept_until_done() {
        let dir = tempfile::tempdir().expect("dir");
        let blobs = BlobStore::new(dir.path());
        let hash = blobs.put(b"a long video").await.expect("put");
        blobs.defer_upload(hash, "family-1").await.expect("defer");
        assert_eq!(blobs.deferred_uploads().expect("list"), vec![(hash, "family-1".to_owned())]);
        assert_eq!(blobs.list().await.expect("blobs").len(), 1);
        blobs.uploaded(hash).await.expect("done");
        assert!(blobs.deferred_uploads().expect("list").is_empty());
        assert_eq!(blobs.refused(hash), None);
        blobs.note_refused(hash, "at most 1 MiB").await.expect("note");
        assert_eq!(blobs.refused(hash).as_deref(), Some("at most 1 MiB"));
        assert_eq!(blobs.list().await.expect("blobs").len(), 1);
    }
}
