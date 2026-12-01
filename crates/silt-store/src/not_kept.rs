//! Blobs no one has: an adopted binary changed on the machine holding it
//! before anything uploaded it, or one a server says that of (ADR 0146).
//! One small file each, beside the held and refused ones, kept for good:
//! sweeps and eviction pass them by, and only erasing the deltas that name
//! the blob drops one.

use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use silt_types::BlobHash;

/// Under the blob store's root.
pub(crate) const NOT_KEPT: &str = ".not-kept";

/// What's known of a blob that wasn't kept.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NotKeptNote {
    /// Its size, when known.
    pub size: Option<u64>,
    /// The machine it changed on, by its name, as a server said.
    pub from: Option<String>,
    /// It changed on this machine.
    pub here: bool,
    /// The family whose thread held it back, to tell that family's server.
    pub family: Option<String>,
    /// That server has been told.
    pub sent: bool,
}

impl NotKeptNote {
    fn to_json(&self) -> Value {
        json!({ "size": self.size, "from": self.from, "here": self.here, "family": self.family, "sent": self.sent })
    }

    fn from_json(value: &Value) -> Self {
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        let flag = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        Self {
            size: value.get("size").and_then(Value::as_u64),
            from: text("from"),
            here: flag("here"),
            family: text("family"),
            sent: flag("sent"),
        }
    }
}

fn path(root: &Path, hash: BlobHash) -> PathBuf {
    root.join(NOT_KEPT).join(hash.to_string())
}

pub(crate) fn read(root: &Path, hash: BlobHash) -> Option<NotKeptNote> {
    let bytes = std::fs::read(path(root, hash)).ok()?;
    Some(serde_json::from_slice::<Value>(&bytes).map_or_else(|_| NotKeptNote::default(), |value| NotKeptNote::from_json(&value)))
}

pub(crate) fn write(root: &Path, hash: BlobHash, note: &NotKeptNote) -> io::Result<()> {
    let dir = root.join(NOT_KEPT);
    std::fs::create_dir_all(&dir)?;
    let partial = dir.join(format!(".{hash}.partial"));
    std::fs::write(&partial, note.to_json().to_string())?;
    std::fs::rename(partial, path(root, hash))
}

pub(crate) fn forget(root: &Path, hash: BlobHash) -> io::Result<()> {
    match std::fs::remove_file(path(root, hash)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

pub(crate) fn list(root: &Path) -> Vec<(BlobHash, NotKeptNote)> {
    let Ok(entries) = std::fs::read_dir(root.join(NOT_KEPT)) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_string_lossy().parse::<BlobHash>().ok())
        .filter_map(|hash| Some((hash, read(root, hash)?)))
        .collect()
}
