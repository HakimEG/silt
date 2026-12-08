mod blobs;
mod capture;
mod daemon;
mod hook;
mod pages;
mod rescan;
mod sides;
mod sync;
mod tree;

use std::path::Path;

use exn::{Exn, ResultExt};

use crate::BenchError;
use crate::budgets::{
    AGENT_EVENT, APP_HISTORY, APP_THREADS, BLOB_RANGE, BLOB_READ, BLOB_SIZE, BLOB_STORE, CAPTURE_VIEW_WAIT, CHECKOUT_RESCAN,
    DAEMON_IDLE, DAEMON_READY, DAEMON_STARTUP, DOC_REPLAY, FILES_EVENT, FOLDER_DISK, FOLDER_MEMORY, FOLDER_RESTART, FOLDER_START,
    FOLDER_VIEW, IMPORT_SESSION, Measured, PAGE_FOLD, RECORD_HOOK, RECORD_HOOK_DAEMONLESS, RECORD_IMPORT, REPO_DISK, REPO_MEMORY,
    REPO_RESTART, REPO_START, REPO_VIEW, SHEET_EVAL, STORE_SIZE, SYNC_PULL, SYNC_PUSH,
};
use crate::fixtures::{Fixtures, TreeSize};

/// A set of budgets measured together, on the same setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scenario {
    Hook,
    Rescan,
    Daemon,
    Sync,
    Pages,
    Capture,
    /// The daemon's two sides while a command moves thousands of files.
    Sides,
    /// A new thread in a large git repository out of sync with git.
    LargeRepo,
    /// A new thread in a folder of large files with no commits.
    LargeFolder,
    Blobs,
}

impl Scenario {
    pub const ALL: [Self; 10] = [
        Self::Hook,
        Self::Rescan,
        Self::Daemon,
        Self::Sync,
        Self::Pages,
        Self::Capture,
        Self::Sides,
        Self::LargeRepo,
        Self::LargeFolder,
        Self::Blobs,
    ];

    pub fn budgets(self) -> &'static [&'static str] {
        match self {
            Self::Hook => &[RECORD_HOOK, RECORD_HOOK_DAEMONLESS],
            Self::Rescan => &[CHECKOUT_RESCAN],
            Self::Daemon => &[RECORD_IMPORT, STORE_SIZE, IMPORT_SESSION, DAEMON_STARTUP, DAEMON_READY, DAEMON_IDLE],
            Self::Sync => &[SYNC_PUSH, SYNC_PULL, APP_THREADS, APP_HISTORY],
            Self::Pages => &[PAGE_FOLD, DOC_REPLAY, SHEET_EVAL],
            Self::Capture => &[CAPTURE_VIEW_WAIT],
            Self::Sides => &[AGENT_EVENT, FILES_EVENT],
            Self::LargeRepo => &[REPO_START, REPO_MEMORY, REPO_DISK, REPO_VIEW, REPO_RESTART],
            Self::LargeFolder => &[FOLDER_START, FOLDER_MEMORY, FOLDER_DISK, FOLDER_VIEW, FOLDER_RESTART],
            Self::Blobs => &[BLOB_SIZE, BLOB_STORE, BLOB_READ, BLOB_RANGE],
        }
    }

    /// Measures this scenario's budgets: at least those `wanted` names.
    pub async fn run(
        self,
        silt: &Path,
        fixtures: &Fixtures,
        wanted: &[&str],
        keep: bool,
        trees: TreeSize,
    ) -> Result<Vec<(&'static str, Measured)>, Exn<BenchError>> {
        // In /tmp, so the daemon's socket path stays short enough to sit in
        // its data dir.
        let root = tempfile::Builder::new()
            .prefix("silt-bench")
            .tempdir_in("/tmp")
            .or_raise(|| BenchError("cannot make a scratch dir".into()))?;
        let measured = match self {
            Self::Hook => hook::measure(silt, root.path()).await,
            Self::Rescan => {
                let repo = fixtures.big_repo().or_raise(|| BenchError("cannot write the 50k-file repository".into()))?;
                rescan::measure(root.path(), &repo).await.map(|time| vec![(CHECKOUT_RESCAN, time)])
            }
            Self::Daemon => daemon::measure(silt, root.path(), fixtures, wanted).await,
            Self::Sync => sync::measure(silt, root.path(), fixtures).await,
            Self::Pages => Ok(pages::measure()),
            Self::Capture => capture::measure(silt, root.path()).map(|wait| vec![(CAPTURE_VIEW_WAIT, wait)]),
            Self::Sides => sides::measure(silt, root.path()).await,
            Self::LargeRepo => tree::repo(silt, root.path(), fixtures, trees),
            Self::LargeFolder => tree::folder(silt, root.path(), trees),
            Self::Blobs => {
                let transcript = fixtures.transcript().or_raise(|| BenchError("cannot write the transcript".into()))?;
                blobs::measure(root.path(), &transcript)
            }
        };
        if keep {
            eprintln!("silt-bench: kept {self:?} in {}", root.keep().display());
        }
        measured
    }
}
