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

/// Sets the blob budget in `storage.json`, keeping whatever else it says.
/// A budget is a finite number of GiB, nothing below zero.
pub(crate) fn set_blob_budget(data_dir: &Path, gib: f64) -> Result<(), crate::core::CoreError> {
    use crate::core::CoreError;
    if !gib.is_finite() || gib < 0.0 {
        return Err(CoreError::Invalid("a budget is a number of GB, 0 or more".into()));
    }
    let path = data_dir.join(FILE);
    let mut settings = match std::fs::read(&path) {
        Ok(text) => match serde_json::from_slice::<serde_json::Value>(&text) {
            Ok(serde_json::Value::Object(settings)) => settings,
            // Rewritten whole: the sweep reads such a file as the defaults anyway.
            _ => serde_json::Map::new(),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => serde_json::Map::new(),
        Err(error) => return Err(error.into()),
    };
    settings.insert("blob_budget_gib".into(), serde_json::json!(gib));
    let json = serde_json::to_vec_pretty(&settings).map_err(|error| CoreError::Invalid(error.to_string()))?;
    crate::design::write_atomically(&path, &json)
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

    #[test]
    fn setting_the_budget_keeps_the_rest() {
        let dir = tempfile::tempdir().expect("dir");
        set_blob_budget(dir.path(), 8.0).expect("sets");
        assert_eq!(Storage::load(dir.path()).blob_budget(), 8 << 30);
        std::fs::write(dir.path().join(FILE), r#"{"blob_budget_gib": 20, "later": true}"#).expect("writes");
        set_blob_budget(dir.path(), 0.5).expect("sets");
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.path().join(FILE)).expect("reads")).expect("json");
        assert_eq!(saved, serde_json::json!({ "blob_budget_gib": 0.5, "later": true }));
        assert!(set_blob_budget(dir.path(), -1.0).is_err());
        assert!(set_blob_budget(dir.path(), f64::NAN).is_err());
        assert_eq!(Storage::load(dir.path()).blob_budget(), 512 << 20);
    }
}
