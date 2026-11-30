//! How much disk this machine's store may take (ADR 0146, ADR 0155): the
//! settings in `$SILT_HOME/storage.json`, read at each sweep so a change
//! applies without a restart.

use std::path::Path;

use serde::Deserialize;

/// Where the settings are, under the data dir.
const FILE: &str = "storage.json";

/// What `storage.json` sets; anything it leaves out has its default.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(default)]
pub struct Storage {
    /// How much the blobs kept as files may take before those the server
    /// has are evicted, least recently read first, in GiB.
    pub blob_budget_gib: f64,
}

impl Default for Storage {
    fn default() -> Self {
        Self { blob_budget_gib: 20.0 }
    }
}

impl Storage {
    /// The settings under `data_dir`, or the defaults when there are none.
    /// Settings that can't be read are the defaults too, with a warning,
    /// rather than stop the sweep.
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join(FILE);
        let text = match std::fs::read(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "storage settings can't be read; using the defaults");
                return Self::default();
            }
        };
        serde_json::from_slice(&text).unwrap_or_else(|error| {
            tracing::warn!(path = %path.display(), %error, "storage settings aren't valid; using the defaults");
            Self::default()
        })
    }

    /// The blob budget in bytes. One below nothing is nothing.
    pub fn blob_budget(&self) -> u64 {
        const GIB: f64 = (1u64 << 30) as f64;
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to u64's range first")]
        let bytes = (self.blob_budget_gib.max(0.0) * GIB).min(u64::MAX as f64) as u64;
        bytes
    }
}

/// How much disk the blobs kept as files take under `data_dir`, and the
/// budget they're held to, for `silt daemon status`. It blocks.
pub fn blob_use(data_dir: &Path) -> std::io::Result<(u64, u64)> {
    let files = silt_store::BlobStore::new(data_dir.join("blobs")).kept_files()?;
    Ok((files.iter().map(|file| file.size).sum(), Storage::load(data_dir).blob_budget()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_partial_settings_take_the_defaults() {
        let dir = tempfile::tempdir().expect("dir");
        assert_eq!(Storage::load(dir.path()).blob_budget(), 20 << 30);
        std::fs::write(dir.path().join(FILE), "{}").expect("writes");
        assert_eq!(Storage::load(dir.path()), Storage::default());
        std::fs::write(dir.path().join(FILE), r#"{"blob_budget_gib": 0.5}"#).expect("writes");
        assert_eq!(Storage::load(dir.path()).blob_budget(), 512 << 20);
        std::fs::write(dir.path().join(FILE), r#"{"blob_budget_gib": -3}"#).expect("writes");
        assert_eq!(Storage::load(dir.path()).blob_budget(), 0);
        std::fs::write(dir.path().join(FILE), "not json").expect("writes");
        assert_eq!(Storage::load(dir.path()), Storage::default());
    }
}
