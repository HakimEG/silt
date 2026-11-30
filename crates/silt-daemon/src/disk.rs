use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use silt_checkout::TEXT_LIMIT;
use silt_store::BlobStore;
use silt_types::{BlobHash, GitOid};
use silt_workspace::RecordLimit;

/// A file's bytes and metadata as found on disk.
#[cfg(test)]
#[derive(Debug, Clone)]
pub struct RawFile {
    pub bytes: Vec<u8>,
    pub hash: BlobHash,
    pub executable: bool,
}

/// Whether `bytes` are text Silt can merge character by character.
pub fn is_text(bytes: &[u8]) -> bool {
    bytes.len() <= TEXT_LIMIT && !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok()
}

/// What [`scan`] found at a path.
#[derive(Debug)]
pub enum Scan {
    /// No regular file Silt reads: missing, a symlink, or a path Silt
    /// doesn't write.
    Absent,
    /// A file with the bytes it was expected to have, as found now; nothing
    /// was kept.
    Known {
        size: u64,
        mtime_ns: i64,
    },
    Found(Scanned),
    /// A file over the record limit, by its stat alone: never opened
    /// (ADR 0146).
    Unrecorded {
        size: u64,
        mtime_ns: i64,
        executable: bool,
        stat: silt_os::FileStat,
    },
}

/// A file as read for recording.
#[derive(Debug)]
pub struct Scanned {
    pub hash: BlobHash,
    pub size: u64,
    pub mtime_ns: i64,
    pub executable: bool,
    pub body: Body,
    /// The `stat` the file was opened with, and when it was taken.
    pub stat: silt_os::FileStat,
    pub observed_ns: i64,
}

/// Now, in nanoseconds since the epoch, as file times are.
pub fn now_ns() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_nanos()).unwrap_or(i64::MAX))
}

#[derive(Debug, PartialEq, Eq)]
pub enum Body {
    /// Text, whole.
    Text(Vec<u8>),
    /// Not text, and now in the blob store under the file's hash.
    Stored,
    /// Not text, and byte for byte git's blob, so it wasn't stored.
    Git(GitOid),
}

/// Whether `path` (relative to the checkout) is Silt's or git's own data,
/// or a path Silt never writes.
pub fn is_internal(path: &str) -> bool {
    let first = path.split('/').next().unwrap_or(path);
    first == ".silt" || is_temporary(path) || !silt_checkout::is_writable(path)
}

/// Whether `path` is a write's new content before it takes its file's
/// place ([`temporary`]): a large one is there while the core goes on, and
/// must not be taken for a file of the thread.
fn is_temporary(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.starts_with('.') && name.ends_with(TEMPORARY)
}

/// The full path of `path` in the checkout at `root`, refusing paths Silt
/// must not touch and paths that pass through a symlinked directory, which
/// could lead outside the checkout. With `create`, missing directories are
/// made on the way.
fn inside(root: &Path, path: &str, create: bool) -> io::Result<PathBuf> {
    if !silt_checkout::is_writable(path) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("{path} is not a path Silt writes")));
    }
    let mut full = root.to_owned();
    let mut components = path.split('/').peekable();
    while let Some(component) = components.next() {
        full.push(component);
        if components.peek().is_none() {
            break;
        }
        match fs::symlink_metadata(&full) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("{path} goes through {}, which is not a directory", full.display()),
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound && create => fs::create_dir(&full)?,
            Err(error) => return Err(error),
        }
    }
    Ok(full)
}

/// A regular file's size, modification time and executable bit, without
/// reading it; `None` as for `read`.
pub fn stat(root: &Path, path: &str) -> io::Result<Option<(u64, i64, bool)>> {
    let full = match inside(root, path, false) {
        Ok(full) => full,
        Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied) => return Ok(None),
        Err(error) => return Err(error),
    };
    match fs::symlink_metadata(&full) {
        Ok(metadata) if metadata.is_file() => Ok(Some((metadata.len(), mtime_ns(&metadata), silt_os::is_executable(&metadata)))),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Reads a regular file. Missing files, symlinks and paths Silt doesn't
/// write give `None`.
/// Whether `path` is a file `read` would read.
pub fn is_file(root: &Path, path: &str) -> io::Result<bool> {
    let full = match inside(root, path, false) {
        Ok(full) => full,
        Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied) => return Ok(false),
        Err(error) => return Err(error),
    };
    match fs::symlink_metadata(&full) {
        Ok(metadata) => Ok(metadata.is_file()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
pub fn read(root: &Path, path: &str) -> io::Result<Option<RawFile>> {
    let full = match inside(root, path, false) {
        Ok(full) => full,
        Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied) => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = match fs::symlink_metadata(&full) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !metadata.is_file() {
        return Ok(None);
    }
    let bytes = match fs::read(&full) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    Ok(Some(RawFile { hash: BlobStore::hash(&bytes), executable: silt_os::is_executable(&metadata), bytes }))
}

/// Reads a regular file to record it, holding at most [`TEXT_LIMIT`] of it:
/// a text candidate is read whole, and anything larger is streamed into
/// `blobs` as it's hashed. A file whose bytes hash to `known` is only read,
/// never stored, and so is one that isn't text and is git's blob `git`. A
/// file over `limit` isn't opened. It blocks; capture runs it on blocking
/// threads.
pub fn scan(
    root: &Path,
    path: &str,
    known: Option<BlobHash>,
    git: Option<GitOid>,
    limit: RecordLimit,
    blobs: &BlobStore,
) -> io::Result<Scan> {
    scan_with(root, path, known, git, limit, blobs, &Progress::default())
}

/// How much of a file [`scan_with`] has read, and whether to stop reading
/// it, for a file recorded on request (ADR 0146).
#[derive(Debug, Default)]
pub struct Progress {
    pub read: std::sync::atomic::AtomicU64,
    pub stop: std::sync::atomic::AtomicBool,
}

impl Progress {
    pub fn stopped(&self) -> bool {
        self.stop.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// A file read with its reads counted into a [`Progress`], failing once
/// it's told to stop.
struct Progressing<'a, R = fs::File> {
    file: &'a mut R,
    progress: &'a Progress,
}

impl<R: io::Read> io::Read for Progressing<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.progress.stopped() {
            return Err(io::Error::other("stopped"));
        }
        let read = self.file.read(buffer)?;
        self.progress.read.fetch_add(read as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(read)
    }
}

/// [`scan`], counting what it reads into `progress`.
pub fn scan_with(
    root: &Path,
    path: &str,
    known: Option<BlobHash>,
    git: Option<GitOid>,
    limit: RecordLimit,
    blobs: &BlobStore,
    progress: &Progress,
) -> io::Result<Scan> {
    use std::io::{Read as _, Seek as _};
    let observed_ns = now_ns();
    let Some((full, metadata)) = regular(root, path)? else {
        return Ok(Scan::Absent);
    };
    if limit.exceeded_by(metadata.len()) {
        let (size, mtime_ns, executable) = (metadata.len(), mtime_ns(&metadata), silt_os::is_executable(&metadata));
        return Ok(Scan::Unrecorded { size, mtime_ns, executable, stat: silt_os::FileStat::of(&metadata) });
    }
    let mut file = match fs::File::open(&full) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Scan::Absent),
        Err(error) => return Err(error),
    };
    let (mtime_ns, executable) = (mtime_ns(&metadata), silt_os::is_executable(&metadata));
    // As read, not as stat'ed: the file may have changed size since.
    let limit = TEXT_LIMIT as u64 + 1;
    let mut head = Vec::with_capacity(usize::try_from(metadata.len().min(limit)).unwrap_or(TEXT_LIMIT));
    Progressing { file: &mut file, progress }.take(limit).read_to_end(&mut head)?;
    let stat = silt_os::FileStat::of(&metadata);
    let found = |hash, size, body| Scan::Found(Scanned { hash, size, mtime_ns, executable, body, stat, observed_ns });
    if head.len() <= TEXT_LIMIT {
        let (hash, size) = (BlobStore::hash(&head), head.len() as u64);
        if known == Some(hash) {
            return Ok(Scan::Known { size, mtime_ns });
        }
        if is_text(&head) {
            return Ok(found(hash, size, Body::Text(head)));
        }
        if let Some(git) = git {
            let mut id = silt_git::BlobId::new(size);
            id.update(&head);
            if id.finish() == Some(git) {
                return Ok(found(hash, size, Body::Git(git)));
            }
        }
        if blobs.put_clone(&file, &full, Some(hash))?.is_none() {
            blobs.put_reader(&head[..])?;
        }
        return Ok(found(hash, size, Body::Stored));
    }
    if known.is_some() || git.is_some() {
        let mut hasher = blake3::Hasher::new();
        let mut id = git.map(|_| silt_git::BlobId::new(metadata.len()));
        let mut size = 0;
        let mut feed = |bytes: &[u8]| {
            hasher.update(bytes);
            if let Some(id) = &mut id {
                id.update(bytes);
            }
            size += bytes.len() as u64;
        };
        feed(&head);
        drop(head);
        let mut block = vec![0; 1 << 20];
        loop {
            match (Progressing { file: &mut file, progress }).read(&mut block) {
                Ok(0) => break,
                Ok(read) => feed(&block[..read]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        let hash = BlobHash(*hasher.finalize().as_bytes());
        if known == Some(hash) {
            return Ok(Scan::Known { size, mtime_ns });
        }
        if let Some(git) = git
            && id.and_then(silt_git::BlobId::finish) == Some(git)
        {
            return Ok(found(hash, size, Body::Git(git)));
        }
        file.rewind()?;
        let (hash, size) = store_found(blobs, &full, &metadata, file, &[], Some((hash, size)), progress)?;
        return Ok(found(hash, size, Body::Stored));
    }
    let (hash, size) = store_found(blobs, &full, &metadata, file, &head, None, progress)?;
    Ok(found(hash, size, Body::Stored))
}

/// Stores a found file, `metadata` as it was opened (ADR 0146): a clone of
/// it where it and the store share a volume that clones; else, over
/// [`silt_proto::BLOB_CHUNK`], adopted, held by reference to it after one
/// hash, `hashed` when it was hashed already; else a copy of the `head` read
/// already and the rest of `file`. What it reads is counted into `progress`.
fn store_found(
    blobs: &BlobStore,
    full: &Path,
    metadata: &fs::Metadata,
    mut file: fs::File,
    head: &[u8],
    hashed: Option<(BlobHash, u64)>,
    progress: &Progress,
) -> io::Result<(BlobHash, u64)> {
    use std::io::Seek as _;
    // A pass that reads it again: the count is of that pass.
    let again = || progress.read.store(0, std::sync::atomic::Ordering::Relaxed);
    if let Some(cloned) = blobs.put_clone(&file, full, None)? {
        // Cloned whole, without reading it here.
        progress.read.store(cloned.1, std::sync::atomic::Ordering::Relaxed);
        return Ok(cloned);
    }
    if metadata.len() <= silt_proto::BLOB_CHUNK || !blobs.adopts() {
        if hashed.is_some() {
            again();
        }
        return blobs.put_reader(io::Read::chain(head, Progressing { file: &mut file, progress }));
    }
    let (hash, size) = match hashed {
        Some(hashed) => hashed,
        None => {
            let mut hasher = blake3::Hasher::new();
            hasher.update(head);
            hasher.update_reader(Progressing { file: &mut file, progress })?;
            (BlobHash(*hasher.finalize().as_bytes()), hasher.count())
        }
    };
    let (before, after) = (silt_os::FileStat::of(metadata), silt_os::FileStat::of(&file.metadata()?));
    let unchanged = size == before.size && (after.size, after.mtime_ns, after.ino) == (before.size, before.mtime_ns, before.ino);
    if unchanged && blobs.adopt(hash, full, &before)? {
        return Ok((hash, size));
    }
    // Changed as it was hashed, or not adoptable: copied as it is now.
    file.rewind()?;
    again();
    blobs.put_reader(Progressing { file: &mut file, progress })
}

/// A regular file's hash and size, read a block at a time; `None` as for
/// [`scan`]'s [`Scan::Absent`].
pub fn hash(root: &Path, path: &str) -> io::Result<Option<(BlobHash, u64)>> {
    let Some((full, _)) = regular(root, path)? else {
        return Ok(None);
    };
    let file = match fs::File::open(&full) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut hasher = blake3::Hasher::new();
    let mut counted = Counted { inner: file, read: 0 };
    hasher.update_reader(&mut counted)?;
    Ok(Some((BlobHash(*hasher.finalize().as_bytes()), counted.read)))
}

struct Counted<R> {
    inner: R,
    read: u64,
}

impl<R: io::Read> io::Read for Counted<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buffer)?;
        self.read += read as u64;
        Ok(read)
    }
}

/// The full path and metadata of a regular file inside the checkout.
fn regular(root: &Path, path: &str) -> io::Result<Option<(PathBuf, fs::Metadata)>> {
    let full = match inside(root, path, false) {
        Ok(full) => full,
        Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied) => return Ok(None),
        Err(error) => return Err(error),
    };
    match fs::symlink_metadata(&full) {
        Ok(metadata) if metadata.is_file() => Ok(Some((full, metadata))),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Copies the file at `from` in the checkout at `from_root` to `to` in the
/// one at `to_root`, as a new file: a copy-on-write clone where the volume
/// can, else a copy, unread otherwise (ADR 0146). Only while `from` still
/// has the stat `expect` (size and modification time), and only where `to`
/// has no file. Returns the new file's size and modification time, or
/// `None` when it left things as they are.
pub fn copy_unread(from_root: &Path, from: &str, expect: (u64, i64), to_root: &Path, to: &str) -> io::Result<Option<(u64, i64)>> {
    let Some((source, metadata)) = regular(from_root, from)? else {
        return Ok(None);
    };
    if (metadata.len(), mtime_ns(&metadata)) != expect || regular(to_root, to)?.is_some() {
        return Ok(None);
    }
    let full = inside(to_root, to, true)?;
    let dir = full.parent().unwrap_or(to_root);
    let temporary = Temporary::Core.of(&full);
    let _ = fs::remove_file(&temporary);
    let mut file = fs::File::open(&source)?;
    let copied = (|| {
        if silt_os::clone_file(&file, &temporary).is_err() {
            io::copy(&mut file, &mut fs::File::create_new(&temporary)?)?;
        }
        let copy = fs::File::options().write(true).open(&temporary)?;
        #[cfg(unix)]
        copy.set_permissions(metadata.permissions())?;
        copy.sync_all()?;
        // Changed while it was copied: the copy isn't the version asked for.
        let now = fs::metadata(&source)?;
        if (now.len(), mtime_ns(&now)) != expect || regular(to_root, to)?.is_some() {
            return Ok(false);
        }
        fs::rename(&temporary, &full)?;
        silt_os::sync_dir(dir)?;
        Ok(true)
    })();
    match copied {
        Ok(true) => {
            let written = fs::metadata(&full)?;
            Ok(Some((written.len(), mtime_ns(&written))))
        }
        Ok(false) => {
            let _ = fs::remove_file(&temporary);
            Ok(None)
        }
        Err(error) => {
            let _ = fs::remove_file(&temporary);
            Err(error)
        }
    }
}

/// What [`replace`] wrote: its hash and metadata, the bytes not kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hashed {
    pub hash: BlobHash,
    pub size: u64,
    pub mtime_ns: i64,
    pub executable: bool,
}

/// [`hash`] and [`stat`] together, for a file a write may leave alone.
pub fn hashed(root: &Path, path: &str) -> io::Result<Option<Hashed>> {
    let (Some((_, mtime_ns, executable)), Some((hash, size))) = (stat(root, path)?, hash(root, path)?) else {
        return Ok(None);
    };
    Ok(Some(Hashed { hash, size, mtime_ns, executable }))
}

/// Writes the file atomically and durably (a synced temporary file, renamed
/// into place), creating directories, unless, checked right before the new
/// content takes its place, `unchanged` says someone changed it meanwhile
/// (it gets the current content's hash, `None` if there is no file).
/// Returns `None` when it left the file alone. A file keeps its permission
/// bits; only whether it is executable follows the thread. `source` is
/// copied as it's read, so a large file is never held whole.
pub fn replace(
    root: &Path,
    path: &str,
    source: &mut dyn io::Read,
    executable: bool,
    unchanged: impl FnOnce(Option<BlobHash>) -> bool,
) -> io::Result<Option<Hashed>> {
    replace_with(root, path, Temporary::Core, |temporary| copy_into(temporary, source), executable, unchanged)
}

/// [`replace`] with blob `hash`: a copy-on-write clone of it where the
/// checkout and the store share a volume that clones (ADR 0146), else a
/// copy of it.
pub fn replace_from_blob(
    root: &Path,
    path: &str,
    blobs: &BlobStore,
    hash: BlobHash,
    executable: bool,
    writing: Temporary<'_>,
    unchanged: impl FnOnce(Option<BlobHash>) -> bool,
) -> io::Result<Option<Hashed>> {
    let fill = |temporary: &Path| {
        // Left by a write that stopped; a clone makes its file anew.
        match fs::remove_file(temporary) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        if blobs.clone_to(hash, temporary)? {
            // The store wrote the blob under its hash, so its clone is that
            // hash without reading it all back.
            let file = fs::File::options().write(true).open(temporary)?;
            let size = file.metadata()?.len();
            if let Temporary::OffCore(progress) = writing {
                progress.read.store(size, std::sync::atomic::Ordering::Relaxed);
            }
            return Ok((file, hash, size));
        }
        let mut blob = blobs.open(hash)?;
        match writing {
            Temporary::Core => copy_into(temporary, &mut blob),
            Temporary::OffCore(progress) => copy_into(temporary, &mut Progressing { file: &mut blob, progress }),
        }
    };
    replace_with(root, path, writing, fill, executable, unchanged)
}

/// Copies `source` into a new file at `temporary`, hashing it as it goes.
fn copy_into(temporary: &Path, source: &mut dyn io::Read) -> io::Result<(fs::File, BlobHash, u64)> {
    let mut file = fs::File::create(temporary)?;
    let mut hasher = blake3::Hasher::new();
    let size = io::copy(source, &mut Tee { file: &mut file, hasher: &mut hasher })?;
    Ok((file, BlobHash(*hasher.finalize().as_bytes()), size))
}

/// [`replace`], with the new content put at the temporary path by `fill`,
/// which gives back the file, its hash and its size.
fn replace_with(
    root: &Path,
    path: &str,
    temporary: Temporary<'_>,
    fill: impl FnOnce(&Path) -> io::Result<(fs::File, BlobHash, u64)>,
    executable: bool,
    unchanged: impl FnOnce(Option<BlobHash>) -> bool,
) -> io::Result<Option<Hashed>> {
    let full = inside(root, path, true)?;
    let dir = full.parent().unwrap_or(root);
    let temporary = temporary.of(&full);
    let (file, written, size) = match fill(&temporary) {
        Ok(filled) => filled,
        Err(error) => {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
    };
    // Windows has no executable bit; git keeps a file's mode there.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = match fs::metadata(&full) {
            Ok(metadata) => metadata.permissions().mode(),
            Err(_) => file.metadata()?.permissions().mode(),
        };
        // Executable where readable, as git checks out an executable file.
        let mode = if executable { mode | ((mode & 0o444) >> 2) } else { mode & !0o111 };
        file.set_permissions(fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = executable;
    file.sync_all()?;
    drop(file);
    let current = match hash(root, path) {
        Ok(current) => current.map(|(hash, _)| hash),
        Err(error) => {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
    };
    if !unchanged(current) {
        fs::remove_file(&temporary)?;
        return Ok(None);
    }
    fs::rename(&temporary, &full)?;
    silt_os::sync_dir(dir)?;
    let metadata = fs::metadata(&full)?;
    Ok(Some(Hashed { hash: written, size, mtime_ns: mtime_ns(&metadata), executable }))
}

/// Which temporary file a write fills: the core's writes take turns, while
/// one off the core needs its own, as the core may write the same file
/// meanwhile, as a revert does. One off the core counts what it copies
/// into its [`Progress`], which can stop it.
#[derive(Debug, Clone, Copy)]
pub enum Temporary<'a> {
    Core,
    OffCore(&'a Progress),
}

impl Temporary<'_> {
    pub fn of(self, full: &Path) -> PathBuf {
        let file_name = full.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        match self {
            Self::Core => full.with_file_name(format!(".{file_name}{TEMPORARY}")),
            Self::OffCore(_) => full.with_file_name(format!(".{file_name}.off-core{TEMPORARY}")),
        }
    }
}

const TEMPORARY: &str = ".silt-tmp";

/// Writes to a file and hashes what it wrote.
struct Tee<'a> {
    file: &'a mut fs::File,
    hasher: &'a mut blake3::Hasher,
}

impl io::Write for Tee<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = io::Write::write(self.file, bytes)?;
        self.hasher.update(&bytes[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        io::Write::flush(self.file)
    }
}

pub fn remove(root: &Path, path: &str) -> io::Result<()> {
    let full = match inside(root, path, false) {
        Ok(full) => full,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    match fs::remove_file(full) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// As a worktree listing reports it, so a file compares equal to its entry.
fn mtime_ns(metadata: &fs::Metadata) -> i64 {
    silt_git::mtime_ns(metadata)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str, mut bytes: &[u8], executable: bool) -> io::Result<Hashed> {
        Ok(replace(root, path, &mut bytes, executable, |_| true)?.expect("an unconditional write happens"))
    }

    #[cfg(unix)]
    #[test]
    fn a_rewritten_file_keeps_its_permissions() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("temp dir");
        write(dir.path(), "secret.env", b"a\n", false).expect("writes");
        let path = dir.path().join("secret.env");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("chmod");
        write(dir.path(), "secret.env", b"b\n", false).expect("rewrites");
        assert_eq!(fs::metadata(&path).expect("stat").permissions().mode() & 0o777, 0o600);
        write(dir.path(), "secret.env", b"c\n", true).expect("makes executable");
        assert_eq!(fs::metadata(&path).expect("stat").permissions().mode() & 0o777, 0o700, "executable only where readable");
    }

    #[test]
    fn a_file_changed_meanwhile_is_left_alone() {
        let dir = tempfile::tempdir().expect("temp dir");
        let first = write(dir.path(), "a.txt", b"recorded\n", false).expect("writes");
        std::fs::write(dir.path().join("a.txt"), "edited meanwhile\n").expect("edits");
        let replaced = replace(dir.path(), "a.txt", &mut &b"from the thread\n"[..], false, |current| current == Some(first.hash))
            .expect("checks");
        assert!(replaced.is_none());
        assert_eq!(std::fs::read_to_string(dir.path().join("a.txt")).expect("reads"), "edited meanwhile\n");
        assert!(!dir.path().join(".a.txt.silt-tmp").exists(), "the new content is thrown away");
    }

    #[test]
    fn write_then_read_round_trips_with_mode() {
        let dir = tempfile::tempdir().expect("temp dir");
        let written = write(dir.path(), "a/b/run.sh", b"#!/bin/sh\n", true).expect("writes");
        let read_back = read(dir.path(), "a/b/run.sh").expect("reads").expect("exists");
        assert_eq!(read_back.hash, written.hash);
        assert!(is_text(&read_back.bytes));
        assert_eq!(read_back.executable, cfg!(unix), "Windows has no executable bit");
        assert!(read(dir.path(), "missing").expect("reads").is_none());
        remove(dir.path(), "a/b/run.sh").expect("removes");
        remove(dir.path(), "a/b/run.sh").expect("removing twice is fine");
    }

    #[test]
    fn a_scan_keeps_text_and_stores_the_rest_once() {
        let (dir, data) = (tempfile::tempdir().expect("temp dir"), tempfile::tempdir().expect("temp dir"));
        let blobs = BlobStore::new(data.path());
        write(dir.path(), "a.txt", b"text\n", false).expect("writes");
        let Scan::Found(text) = scan(dir.path(), "a.txt", None, None, RecordLimit::DEFAULT, &blobs).expect("scans") else {
            panic!("found")
        };
        assert_eq!(text.body, Body::Text(b"text\n".to_vec()));
        assert!(!blobs.contains(text.hash), "text isn't stored as a blob");

        write(dir.path(), "img.bin", &[1, 0, 2], false).expect("writes");
        let Scan::Found(binary) = scan(dir.path(), "img.bin", None, None, RecordLimit::DEFAULT, &blobs).expect("scans") else {
            panic!("found")
        };
        assert!(binary.body == Body::Stored && blobs.contains(binary.hash) && binary.size == 3);

        let large: Vec<u8> = (0..TEXT_LIMIT + 4096).map(|n| b'a' + (n % 26) as u8).collect();
        std::fs::write(dir.path().join("large.txt"), &large).expect("writes");
        let Scan::Found(streamed) = scan(dir.path(), "large.txt", None, None, RecordLimit::DEFAULT, &blobs).expect("scans")
        else {
            panic!("found")
        };
        assert_eq!((streamed.hash, streamed.size), (BlobStore::hash(&large), large.len() as u64));
        assert_eq!(streamed.body, Body::Stored, "over the limit, text is kept whole as a blob");
        assert_eq!(blobs.read(streamed.hash).expect("stored"), large);

        let empty = tempfile::tempdir().expect("temp dir");
        let none = BlobStore::new(empty.path());
        for (path, hash) in [("img.bin", binary.hash), ("large.txt", streamed.hash), ("a.txt", text.hash)] {
            assert!(
                matches!(
                    scan(dir.path(), path, Some(hash), None, RecordLimit::DEFAULT, &none).expect("scans"),
                    Scan::Known { .. }
                ),
                "{path} as expected"
            );
        }
        assert!(std::fs::read_dir(empty.path()).map_or(true, |mut entries| entries.next().is_none()), "and nothing stored");
        let Scan::Found(changed) =
            scan(dir.path(), "large.txt", Some(binary.hash), None, RecordLimit::DEFAULT, &none).expect("scans")
        else {
            panic!("found")
        };
        assert_eq!(changed.hash, streamed.hash, "a large file not as expected is stored");
        assert!(none.contains(changed.hash));

        assert!(matches!(scan(dir.path(), "missing", None, None, RecordLimit::DEFAULT, &blobs).expect("scans"), Scan::Absent));
        assert_eq!(hash(dir.path(), "large.txt").expect("hashes"), Some((streamed.hash, large.len() as u64)));
        assert_eq!(hash(dir.path(), "missing").expect("hashes"), None);
    }

    /// This process's bytes read and peak resident memory, where Linux
    /// says.
    #[cfg(target_os = "linux")]
    fn read_and_peak() -> (u64, u64) {
        let field = |file: &str, name: &str| {
            let text = std::fs::read_to_string(file).expect("reads /proc");
            let line = text.lines().find(|line| line.starts_with(name)).expect("has the field");
            line[name.len()..].trim().trim_end_matches(" kB").trim().parse::<u64>().expect("a number")
        };
        (field("/proc/self/io", "rchar:"), field("/proc/self/status", "VmHWM:") << 10)
    }

    #[test]
    fn a_file_over_the_record_limit_is_never_read() {
        let (dir, data) = (tempfile::tempdir().expect("temp dir"), tempfile::tempdir().expect("temp dir"));
        let blobs = BlobStore::new(data.path());
        // Sparse: a terabyte on record, nothing on disk. NTFS has sparse
        // files only when asked, and allocates what `set_len` gives.
        let size = if cfg!(windows) { 256 << 20 } else { 1 << 40 };
        fs::File::create(dir.path().join("big.iso")).and_then(|file| file.set_len(size)).expect("makes a sparse file");
        #[cfg(target_os = "linux")]
        let before = read_and_peak();
        let limit = RecordLimit::from_bytes(1 << 20);
        let scanned = scan(dir.path(), "big.iso", None, None, limit, &blobs).expect("scans");
        assert!(matches!(scanned, Scan::Unrecorded { size: found, .. } if found == size), "{scanned:?}");
        #[cfg(target_os = "linux")]
        {
            let after = read_and_peak();
            // Other tests read meanwhile, but nothing near the file's size.
            assert!(after.0 - before.0 < 1 << 30, "read {} bytes", after.0 - before.0);
            assert!(after.1 - before.1 < 256 << 20, "peak memory grew by {} bytes", after.1 - before.1);
        }
        assert!(std::fs::read_dir(data.path()).map_or(true, |mut entries| entries.next().is_none()), "nothing stored");
    }

    /// Bytes that don't compress.
    fn noise(len: usize) -> Vec<u8> {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect()
    }

    /// Folders for a checkout, beside a store in the temporary folder: the
    /// temporary folder itself, which clones only on some file systems (APFS
    /// on macOS, not ext4 or tmpfs), and tmpfs where there is one, another
    /// volume, so never cloned.
    #[test]
    fn an_unread_file_is_copied_only_while_it_is_as_recorded_and_never_over_another() {
        let (from, to) = (tempfile::tempdir().expect("temp dir"), tempfile::tempdir().expect("temp dir"));
        fs::create_dir(from.path().join("data")).expect("mkdir");
        fs::write(from.path().join("data/levels.pak"), noise(4096)).expect("writes");
        let (size, mtime, _) = stat(from.path(), "data/levels.pak").expect("stats").expect("a file");
        let stale = copy_unread(from.path(), "data/levels.pak", (size, mtime - 1), to.path(), "data/levels.pak");
        assert_eq!(stale.expect("no error"), None, "changed since recorded");
        let copied = copy_unread(from.path(), "data/levels.pak", (size, mtime), to.path(), "data/levels.pak").expect("copies");
        assert_eq!(copied.map(|(size, _)| size), Some(4096));
        assert_eq!(fs::read(to.path().join("data/levels.pak")).expect("reads"), noise(4096));
        fs::write(to.path().join("data/levels.pak"), b"its own").expect("writes");
        let again = copy_unread(from.path(), "data/levels.pak", (size, mtime), to.path(), "data/levels.pak");
        assert_eq!(again.expect("no error"), None);
        assert_eq!(fs::read(to.path().join("data/levels.pak")).expect("reads"), b"its own", "left as it was");
        assert!(copy_unread(from.path(), "data/levels.pak", (size, mtime), to.path(), ".git/levels.pak").is_err());
    }

    #[tokio::test]
    async fn a_scan_counts_what_it_reads_and_stops_when_told() {
        let data = tempfile::tempdir().expect("temp dir");
        let store = silt_store::Store::open(data.path()).await.expect("opens");
        let folder = tempfile::tempdir().expect("temp dir");
        let bytes = noise(TEXT_LIMIT + 4096);
        fs::write(folder.path().join("big.bin"), &bytes).expect("writes");
        let progress = Progress::default();
        let read = |progress: &Progress| {
            scan_with(folder.path(), "big.bin", Some(BlobStore::hash(b"x")), None, RecordLimit::DEFAULT, store.blobs(), progress)
        };
        assert!(matches!(read(&progress).expect("scans"), Scan::Found(_)));
        assert_eq!(progress.read.load(std::sync::atomic::Ordering::Relaxed), bytes.len() as u64);
        let stopped = Progress::default();
        stopped.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(read(&stopped).is_err(), "nothing is read once stopped");
    }

    #[tokio::test]
    async fn recording_a_file_that_is_adopted_counts_its_one_read_and_stops_when_told() {
        let data = tempfile::tempdir().expect("temp dir");
        let store = silt_store::Store::open(data.path()).await.expect("opens");
        let blobs = store.blobs().clone();
        let bytes = noise(silt_proto::BLOB_CHUNK as usize + 4096);
        for folder in checkout_folders() {
            if silt_os::clones_between(folder.path(), data.path()) {
                continue;
            }
            fs::write(folder.path().join("level.pak"), &bytes).expect("writes");
            let unlimited = RecordLimit::from_bytes(u64::MAX);
            let stopped = Progress::default();
            stopped.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            assert!(scan_with(folder.path(), "level.pak", None, None, unlimited, &blobs, &stopped).is_err());
            assert!(!blobs.is_adopted(BlobStore::hash(&bytes)), "nothing is kept once stopped");
            let progress = Progress::default();
            let Scan::Found(found) =
                scan_with(folder.path(), "level.pak", None, None, unlimited, &blobs, &progress).expect("scans")
            else {
                panic!("found")
            };
            assert!(blobs.is_adopted(found.hash));
            assert_eq!(progress.read.load(std::sync::atomic::Ordering::Relaxed), bytes.len() as u64, "read once, whole");
        }
    }

    fn checkout_folders() -> Vec<tempfile::TempDir> {
        let mut folders = vec![tempfile::tempdir().expect("temp dir")];
        if Path::new("/dev/shm").is_dir() {
            folders.push(tempfile::tempdir_in("/dev/shm").expect("tmpfs dir"));
        }
        folders
    }

    #[test]
    fn a_binary_is_cloned_in_and_out_only_where_the_volume_clones() {
        let data = tempfile::tempdir().expect("temp dir");
        let blobs = BlobStore::new(data.path().join("blobs"));
        // Noise, kept raw: a compressed blob is never cloned out anyway.
        let bytes = noise(TEXT_LIMIT + 4096);
        for folder in checkout_folders() {
            let cloned = silt_os::clones_between(folder.path(), data.path());
            fs::write(folder.path().join("asset.bin"), &bytes).expect("writes");
            let Scan::Found(found) = scan(folder.path(), "asset.bin", None, None, RecordLimit::DEFAULT, &blobs).expect("scans")
            else {
                panic!("found")
            };
            assert_eq!((found.hash, found.body), (BlobStore::hash(&bytes), Body::Stored));
            assert_eq!(blobs.read(found.hash).expect("stored"), bytes);
            let written = replace_from_blob(folder.path(), "copy.bin", &blobs, found.hash, false, Temporary::Core, |_| true)
                .expect("writes")
                .expect("an unconditional write happens");
            assert_eq!((written.hash, written.size), (found.hash, bytes.len() as u64));
            assert_eq!(fs::read(folder.path().join("copy.bin")).expect("reads"), bytes);
            let into = folder.path().join("into");
            assert_eq!(blobs.clone_to(found.hash, &into).expect("tries"), cloned, "cloned only where the volume clones");
            assert_eq!(into.exists(), cloned);
        }
    }

    /// Files under `dir`, in its subfolders too.
    /// The blobs' files under `dir`, past the notes of what's held back and
    /// what wasn't kept.
    fn files_in(dir: &Path) -> usize {
        fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| ![".held", ".not-kept"].contains(&entry.file_name().to_string_lossy().as_ref()))
            .map(|entry| if entry.path().is_dir() { files_in(&entry.path()) } else { 1 })
            .sum()
    }

    #[tokio::test]
    async fn a_large_binary_is_adopted_where_the_volume_does_not_clone() {
        let data = tempfile::tempdir().expect("temp dir");
        let store = silt_store::Store::open(data.path()).await.expect("opens");
        let blobs = store.blobs().clone();
        let bytes = noise(silt_proto::BLOB_CHUNK as usize + 4096);
        for folder in checkout_folders() {
            if silt_os::clones_between(folder.path(), data.path()) {
                continue;
            }
            fs::write(folder.path().join("level.pak"), &bytes).expect("writes");
            let other = BlobStore::hash(b"what it was before");
            for known in [None, Some(other)] {
                let Scan::Found(found) =
                    scan(folder.path(), "level.pak", known, None, RecordLimit::DEFAULT, &blobs).expect("scans")
                else {
                    panic!("found")
                };
                assert_eq!((found.hash, found.body), (BlobStore::hash(&bytes), Body::Stored));
                assert_eq!(files_in(&data.path().join("blobs")), 0, "recorded with no bytes in blobs/");
                assert!(blobs.is_adopted(found.hash));
            }
            let hash = BlobStore::hash(&bytes);
            assert_eq!(blobs.read(hash).expect("read from the working file"), bytes);
            let written = replace_from_blob(folder.path(), "copy.pak", &blobs, hash, false, Temporary::Core, |_| true)
                .expect("writes")
                .expect("an unconditional write happens");
            assert_eq!(written.hash, hash);
            assert_eq!(fs::read(folder.path().join("copy.pak")).expect("reads"), bytes);

            // Changed in place: the blob's bytes are gone from here.
            let mut file = fs::File::options().write(true).open(folder.path().join("level.pak")).expect("opens");
            io::Write::write_all(&mut file, b"patched").expect("writes");
            drop(file);
            let error = blobs.read(hash).expect_err("not kept");
            assert_eq!(silt_store::not_kept(&error), Some(hash));
            assert!(!blobs.contains(hash) && blobs.adopted(hash).expect("rows").is_empty());
        }
    }

    #[tokio::test]
    async fn a_binary_up_to_a_chunk_is_still_copied() {
        let data = tempfile::tempdir().expect("temp dir");
        let store = silt_store::Store::open(data.path()).await.expect("opens");
        let blobs = store.blobs().clone();
        let bytes = noise(silt_proto::BLOB_CHUNK as usize);
        let folder = tempfile::tempdir().expect("temp dir");
        fs::write(folder.path().join("small.pak"), &bytes).expect("writes");
        let Scan::Found(found) = scan(folder.path(), "small.pak", None, None, RecordLimit::DEFAULT, &blobs).expect("scans")
        else {
            panic!("found")
        };
        assert!(!blobs.is_adopted(found.hash) && blobs.contains(found.hash));
        fs::write(folder.path().join("small.pak"), b"changed").expect("writes");
        assert_eq!(blobs.read(found.hash).expect("its own copy"), bytes);
    }

    /// Bytes on the volume `dir` is on, as `df` counts them once written out.
    #[cfg(unix)]
    fn used(dir: &Path) -> u64 {
        let synced = std::process::Command::new("sync").status().expect("syncs");
        assert!(synced.success());
        let output = std::process::Command::new("df").arg("-Pk").arg(dir).output().expect("runs df");
        let text = String::from_utf8(output.stdout).expect("utf-8");
        let line = text.lines().nth(1).expect("a volume's line");
        line.split_whitespace().nth(2).and_then(|used| used.parse::<u64>().ok()).expect("used blocks") * 1024
    }

    /// Run it with `SILT_TEST_CLONE_DIR` set to a folder on btrfs, XFS with
    /// reflinks or APFS, e.g. as root on Linux:
    /// `truncate -s 1G xfs.img && mkfs.xfs -m reflink=1 xfs.img && mount -o loop xfs.img /mnt/clones`.
    #[cfg(unix)]
    #[test]
    #[ignore = "needs a volume with clones, named by SILT_TEST_CLONE_DIR"]
    fn a_large_binary_is_cloned_in_and_out_with_no_new_blocks() {
        const SIZE: usize = 64 << 20;
        let dir = std::env::var_os("SILT_TEST_CLONE_DIR").expect("SILT_TEST_CLONE_DIR names a volume with clones");
        let dir = tempfile::tempdir_in(dir).expect("dir");
        let (folder, checkout) = (dir.path().join("folder"), dir.path().join("checkout"));
        fs::create_dir_all(&folder).expect("creates");
        fs::create_dir_all(&checkout).expect("creates");
        let blobs = BlobStore::new(dir.path().join("blobs"));
        assert!(silt_os::clones(dir.path()), "SILT_TEST_CLONE_DIR is on a volume with clones");
        // Kept raw, as compressing noise saves nothing, and with no block of
        // zeros to leave as a hole.
        let bytes = noise(SIZE);
        fs::write(folder.join("model.bin"), &bytes).expect("writes");
        let before = used(dir.path());

        let Scan::Found(found) = scan(&folder, "model.bin", None, None, RecordLimit::DEFAULT, &blobs).expect("scans") else {
            panic!("found")
        };
        assert_eq!((found.hash, found.size), (BlobStore::hash(&bytes), SIZE as u64));
        let written = replace_from_blob(&checkout, "model.bin", &blobs, found.hash, false, Temporary::Core, |_| true)
            .expect("writes")
            .expect("an unconditional write happens");
        assert_eq!(written.hash, found.hash);
        let grown = used(dir.path()).saturating_sub(before);
        assert!(grown < SIZE as u64 / 8, "stored and checked out, {} MiB more is used", grown >> 20);
        assert_eq!(blobs.read(found.hash).expect("stored"), bytes);
        assert_eq!(fs::read(checkout.join("model.bin")).expect("reads"), bytes);

        // Changing the working file leaves the stored blob as it was.
        fs::write(folder.join("model.bin"), b"retrained").expect("rewrites");
        assert_eq!(blobs.read(found.hash).expect("still stored"), bytes);
    }

    #[test]
    fn binary_and_internal_files_are_recognised() {
        let dir = tempfile::tempdir().expect("temp dir");
        write(dir.path(), "img.bin", &[1, 0, 2], false).expect("writes");
        assert!(!is_text(&read(dir.path(), "img.bin").expect("reads").expect("exists").bytes));
        assert!(is_internal(".git/HEAD") && is_internal(".silt/checkouts/x/a") && !is_internal("src/.gitignore"));
        assert!(is_internal("vendor/.GIT/config"));
        assert!(is_internal("assets/.model.bin.silt-tmp") && !is_internal("assets/model.bin.silt-tmp"));
        assert!(is_internal(&Temporary::OffCore(&Progress::default()).of(Path::new("assets/model.bin")).to_string_lossy()));
    }

    #[test]
    fn never_writes_into_git_data_or_through_symlinks() {
        let dir = tempfile::tempdir().expect("temp dir");
        let outside = tempfile::tempdir().expect("temp dir");
        assert!(write(dir.path(), ".git/hooks/pre-commit", b"x", true).is_err());
        assert!(write(dir.path(), "a/../../escape", b"x", false).is_err());
        silt_os::link(outside.path(), &dir.path().join("linked")).expect("symlink");
        assert!(write(dir.path(), "linked/planted", b"x", false).is_err());
        assert!(!outside.path().join("planted").exists());
        std::fs::write(outside.path().join("secret"), "s").expect("writes");
        assert!(read(dir.path(), "linked/secret").expect("reads").is_none());
        remove(dir.path(), "linked/secret").expect_err("refuses");
        assert!(outside.path().join("secret").exists());
    }
}
