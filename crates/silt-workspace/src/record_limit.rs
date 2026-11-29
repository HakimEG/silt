//! The record limit (ADR 0146): files over it are recorded by path and
//! size, never read.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::Workspace;

/// The size above which a file isn't read to be recorded, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RecordLimit(u64);

impl RecordLimit {
    pub const DEFAULT_MIB: u32 = 100;
    pub const DEFAULT: Self = Self::from_mib(Self::DEFAULT_MIB);
    /// The least that can be set: a file at or under it was never over a
    /// limit, so it's never unrecorded.
    pub const MIN: Self = Self::from_mib(1);

    pub const fn from_mib(mib: u32) -> Self {
        Self((mib as u64) << 20)
    }

    /// For tests and the record limit's own checks, which need one smaller
    /// than a MiB.
    pub const fn from_bytes(bytes: u64) -> Self {
        Self(bytes)
    }

    pub const fn bytes(self) -> u64 {
        self.0
    }

    /// Whether a file of `size` bytes is over the limit.
    pub const fn exceeded_by(self, size: u64) -> bool {
        size > self.0
    }
}

impl Default for RecordLimit {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Settings of one project on this machine, above its workspace's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ProjectSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_limit_mib: Option<u32>,
}

impl ProjectSettings {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Every project's settings on a machine, by project.
pub type ProjectsSettings = BTreeMap<String, ProjectSettings>;

/// The record limit of a project in `workspace`: the project's own, else
/// the workspace's, else [`RecordLimit::DEFAULT`].
pub fn record_limit(workspace: Option<&Workspace>, project: Option<&ProjectSettings>) -> RecordLimit {
    project
        .and_then(|project| project.record_limit_mib)
        .or_else(|| workspace.and_then(|workspace| workspace.defaults.record_limit_mib))
        .map_or(RecordLimit::DEFAULT, RecordLimit::from_mib)
}

/// The largest limit that can be set, in MiB: 1 TiB.
pub const MAX_RECORD_LIMIT_MIB: u32 = 1 << 20;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the record limit is between 1 and {MAX_RECORD_LIMIT_MIB} MiB, not {0}")]
pub struct BadRecordLimit(pub u32);

/// Checks a limit the person set.
pub fn check_record_limit(mib: u32) -> Result<u32, BadRecordLimit> {
    if (1..=MAX_RECORD_LIMIT_MIB).contains(&mib) { Ok(mib) } else { Err(BadRecordLimit(mib)) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WorkspaceId;

    #[test]
    fn the_project_beats_the_workspace_which_beats_the_default() {
        let mut workspace = Workspace::new(WorkspaceId::new("w").unwrap(), "W");
        assert_eq!(record_limit(Some(&workspace), None), RecordLimit::from_mib(100));
        workspace.defaults.record_limit_mib = Some(20);
        assert_eq!(record_limit(Some(&workspace), None).bytes(), 20 << 20);
        let project = ProjectSettings { record_limit_mib: Some(500) };
        assert_eq!(record_limit(Some(&workspace), Some(&project)), RecordLimit::from_mib(500));
        assert_eq!(record_limit(None, Some(&ProjectSettings::default())), RecordLimit::DEFAULT);
    }

    #[test]
    fn a_file_at_the_limit_is_recorded() {
        let limit = RecordLimit::from_mib(1);
        assert!(!limit.exceeded_by(1 << 20));
        assert!(limit.exceeded_by((1 << 20) + 1));
    }

    #[test]
    fn limits_are_checked() {
        assert_eq!(check_record_limit(0), Err(BadRecordLimit(0)));
        assert_eq!(check_record_limit(100), Ok(100));
        assert!(check_record_limit(MAX_RECORD_LIMIT_MIB + 1).is_err());
    }

    #[test]
    fn an_unset_limit_isnt_written() {
        let workspace = Workspace::new(WorkspaceId::new("w").unwrap(), "W");
        let json = serde_json::to_string(&workspace.defaults).unwrap();
        assert!(!json.contains("record_limit"), "{json}");
        let read: crate::Defaults = serde_json::from_str(r#"{"record_limit_mib": 50}"#).unwrap();
        assert_eq!(read.record_limit_mib, Some(50));
    }
}
