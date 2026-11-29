//! Copy-on-write clones: `FICLONE` on btrfs and XFS, `clonefile` on APFS,
//! block cloning on ReFS and Dev Drives (ADR 0146).

use std::collections::HashMap;
use std::fs;
use std::io::{self, Write as _};
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

/// A mounted file system, as the OS numbers it: `st_dev` on Unix, the
/// volume's serial number on Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VolumeId(pub u64);

/// The volume `path` is on.
pub fn volume(path: &Path) -> io::Result<VolumeId> {
    crate::imp::volume(path).map(VolumeId)
}

/// What each volume's probe found, so each is probed once in a process.
static PROBED: Mutex<Option<HashMap<VolumeId, bool>>> = Mutex::new(None);

/// Whether files on the volume `dir` is on can be cloned there. The first
/// ask for a volume clones a file of its own in `dir`, so `dir` is one this
/// process writes to, such as the blob store, never a user's folder. Any
/// failure counts as "no": a clone is only ever a faster copy.
pub fn clones(dir: &Path) -> bool {
    let Ok(volume) = volume(dir) else {
        return false;
    };
    if let Some(known) = PROBED.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_default().get(&volume) {
        return *known;
    }
    let found = probe(dir);
    PROBED.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_default().insert(volume, found);
    found
}

/// Whether `path` and `dir` are on one volume, one that clones, probed in
/// `dir` ([`clones`]): whether a file can be cloned from one to the other.
pub fn clones_between(path: &Path, dir: &Path) -> bool {
    matches!((volume(path), volume(dir)), (Ok(path), Ok(dir)) if path == dir) && clones(dir)
}

fn probe(dir: &Path) -> bool {
    let unique = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |since| since.as_nanos());
    let source = dir.join(format!(".clone-probe-{}-{unique}", std::process::id()));
    let target = source.with_extension("clone");
    let cloned = (|| {
        fs::File::create_new(&source)?.write_all(b"cloned, not copied")?;
        clone_file(&fs::File::open(&source)?, &target)
    })();
    let _ = fs::remove_file(&source);
    let _ = fs::remove_file(&target);
    cloned.is_ok()
}

/// Clones the open file `from` into `to`, a new file, sharing its blocks
/// until either changes. `to` is writable by its owner, as a copy std makes
/// would be, whatever `from`'s permissions. It fails, leaving no `to`, where
/// the volume can't clone, or `from` and `to` are on different volumes.
pub fn clone_file(from: &fs::File, to: &Path) -> io::Result<()> {
    reflink_copy::reflink_file_to_path(from, to)?;
    let writable = writable_by_owner(to);
    if writable.is_err() {
        let _ = fs::remove_file(to);
    }
    writable
}

#[cfg(unix)]
fn writable_by_owner(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = fs::metadata(path)?.permissions().mode();
    if mode & 0o200 == 0 { fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o200)) } else { Ok(()) }
}

#[cfg(windows)]
fn writable_by_owner(path: &Path) -> io::Result<()> {
    let mut permissions = fs::metadata(path)?.permissions();
    if !permissions.readonly() {
        return Ok(());
    }
    #[expect(clippy::permissions_set_readonly_false, reason = "Windows' read-only attribute isn't a mode for others")]
    permissions.set_readonly(false);
    fs::set_permissions(path, permissions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_volume_without_clones_says_so_and_leaves_nothing() {
        let dir = tempfile::tempdir().expect("dir");
        // Whatever the volume, the answer holds and the probe cleans up.
        let first = clones(dir.path());
        assert_eq!(clones(dir.path()), first, "asked again, the same answer");
        assert_eq!(fs::read_dir(dir.path()).expect("lists").count(), 0, "no probe file is left");
        let source = dir.path().join("a");
        fs::write(&source, b"bytes").expect("writes");
        let cloned = clone_file(&fs::File::open(&source).expect("opens"), &dir.path().join("b"));
        assert_eq!(cloned.is_ok(), first, "a clone works where the probe found clones");
        assert_eq!(dir.path().join("b").exists(), first, "a failed clone leaves nothing");
        assert_eq!(volume(&source).expect("volume"), volume(dir.path()).expect("volume"));
        assert_eq!(clones_between(&source, dir.path()), first);
    }
}
