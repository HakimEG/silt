//! Large files written into checkouts off the core (#422). Copying a file
//! of gigabytes takes seconds, which the core would spend answering
//! nothing else. The copy runs on a blocking thread, which checks the file
//! on disk right before the new content takes its place, as every checkout
//! write does (ADR 0016); the core records what it wrote once it's done.
//! The write stays parked in the store until then, so one a restart cut
//! short is written again.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use silt_checkout::DiskAction;
use silt_crdt::InodeId;
use silt_store::CheckoutId;
use silt_types::{BlobHash, Frontier};
use tracing::warn;

use crate::core::{Checked, Core, CoreError, RepoBases, WriteSource, write_checked};
use crate::disk;
use crate::off_core::Done;

/// Whether a stored blob of `size` bytes is written off the core: one
/// large enough to be fetched apart from its delta is (ADR 0121).
pub(crate) fn is_large(size: u64) -> bool {
    size > silt_proto::BLOB_CHUNK
}

/// A checkout write of a large stored blob.
pub(crate) struct LargeWrite {
    pub(crate) path: String,
    pub(crate) inode: InodeId,
    pub(crate) hash: BlobHash,
    pub(crate) executable: bool,
    pub(crate) version: Frontier,
    pub(crate) moved_from: Option<String>,
    pub(crate) force: bool,
}

/// The files being written off the core, by checkout and path.
#[derive(Default)]
pub(crate) struct Writing {
    files: HashMap<(CheckoutId, String), InFlight>,
}

struct InFlight {
    inode: InodeId,
    hash: BlobHash,
    size: u64,
    progress: Arc<disk::Progress>,
    version: Frontier,
    moved_from: Option<String>,
    force: bool,
    /// Files of the thread the checkout was asked to write at this path
    /// meanwhile, written once this write is done.
    again: Vec<InodeId>,
    /// The watcher heard of the file meanwhile: it's taken in once this
    /// write is recorded, so the write itself isn't taken for an edit.
    touched: bool,
}

impl Writing {
    /// Whether the checkout's file `inode` is being written.
    pub(crate) fn has(&self, checkout: CheckoutId, inode: InodeId) -> bool {
        self.files.iter().any(|((at, _), file)| *at == checkout && file.inode == inode)
    }

    /// Whether `path` is being written in the checkout; if so, it's noted
    /// to be taken in once its write is done.
    pub(crate) fn holds_back(&mut self, checkout: CheckoutId, path: &str) -> bool {
        match self.files.get_mut(&(checkout, path.to_owned())) {
            Some(file) => {
                file.touched = true;
                true
            }
            None => false,
        }
    }

    /// Takes out of `paths` those being written in the checkout, noting
    /// that each is to be taken in once its write is done.
    pub(crate) fn hold_back(&mut self, checkout: CheckoutId, paths: &mut Vec<String>) {
        if self.files.is_empty() {
            return;
        }
        paths.retain(|path| match self.files.get_mut(&(checkout, path.clone())) {
            Some(file) => {
                file.touched = true;
                false
            }
            None => true,
        });
    }

    /// The files being written into the checkouts `here` holds for: each
    /// one's path, size and how much of it is written so far. The files
    /// themselves aren't looked at: Windows can hold that up while it
    /// scans a file being written.
    pub(crate) fn progress(&self, here: impl Fn(CheckoutId) -> bool) -> Vec<(String, u64, u64)> {
        self.files
            .iter()
            .filter(|((checkout, _), _)| here(*checkout))
            .map(|((_, path), file)| (path.clone(), file.size, file.progress.read.load(Ordering::Relaxed).min(file.size)))
            .collect()
    }

    /// Stops every write, as the daemon stops: each stays parked, so the
    /// next daemon writes it again.
    pub(crate) fn stop_all(&self) {
        for file in self.files.values() {
            file.progress.stop.store(true, Ordering::Relaxed);
        }
    }
}

/// What a write off the core did: `Some` with what it wrote, `None` when
/// the file changed on disk meanwhile and was left alone.
pub(crate) struct Written {
    checkout: CheckoutId,
    path: String,
    /// `None` when the job panicked.
    outcome: Option<std::io::Result<Option<disk::Hashed>>>,
}

impl Core {
    /// Whether `action` is for a file being written off the core; if so,
    /// it's noted to be done once that write is.
    pub(crate) fn writing_meanwhile(&mut self, checkout: CheckoutId, action: &DiskAction) -> bool {
        let (path, inode) = match action {
            DiskAction::Write { path, inode, .. } | DiskAction::AwaitBase { path, inode, .. } => (path, Some(*inode)),
            DiskAction::Remove { path } => (path, None),
        };
        let Some(file) = self.writing.files.get_mut(&(checkout, path.clone())) else {
            return false;
        };
        let inode = inode.unwrap_or(file.inode);
        if !file.again.contains(&inode) {
            file.again.push(inode);
        }
        true
    }

    /// Starts writing a large stored blob into a checkout off the core.
    pub(crate) async fn write_off_core(&mut self, checkout_id: CheckoutId, write: LargeWrite) -> Result<(), CoreError> {
        let LargeWrite { path, inode, hash, executable, version, moved_from, force } = write;
        // Parked until it's written, so a restart meanwhile writes it again.
        self.store.park_write(checkout_id, inode.0, hash, force).await?;
        let checkout = self.checkout(checkout_id)?;
        let root = checkout.record.path.clone();
        let progress = Arc::new(disk::Progress::default());
        let checked = Checked {
            entry: checkout.bridge.entries().get(&path).cloned(),
            executable,
            force,
            modes_count: checkout.repo.tracks_file_mode(),
            off_core: Some(progress.clone()),
        };
        let size = self.store.blobs().size(hash).unwrap_or(0);
        let blobs = self.store.blobs().clone();
        let job_path = path.clone();
        self.writing.files.insert(
            (checkout_id, path.clone()),
            InFlight { inode, hash, size, progress, version, moved_from, force, again: Vec::new(), touched: false },
        );
        tracing::info!(path, size, "writing a large file into its checkout");
        self.off_core(
            move || write_checked(&WriteSource::Stored(hash), &blobs, &root, &job_path, &checked),
            move |outcome| Done::Written(Written { checkout: checkout_id, path, outcome }),
        );
        Ok(())
    }

    /// Records what a write off the core did, then writes what the thread
    /// asked of the file meanwhile and takes in what changed on disk.
    pub(crate) async fn written(&mut self, written: Written) {
        let Written { checkout: checkout_id, path, outcome } = written;
        let Some(file) = self.writing.files.remove(&(checkout_id, path.clone())) else {
            return;
        };
        if let Err(error) = self.finish_write(checkout_id, path, file, outcome).await {
            warn!(%error, "could not finish writing a large file into its checkout");
        }
    }

    async fn finish_write(
        &mut self,
        checkout_id: CheckoutId,
        path: String,
        file: InFlight,
        outcome: Option<std::io::Result<Option<disk::Hashed>>>,
    ) -> Result<(), CoreError> {
        let InFlight { inode, hash, progress, version, moved_from, force, again, touched, .. } = file;
        // Stopped as the daemon stops: left parked for the next one.
        if progress.stopped() {
            return Ok(());
        }
        let Ok(root) = self.checkout(checkout_id).map(|checkout| checkout.record.path.clone()) else {
            return Ok(());
        };
        let mut changed = Vec::new();
        match outcome {
            Some(Ok(Some(hashed))) => {
                tracing::info!(path, "wrote a large file into its checkout");
                let moved = self.record_write(checkout_id, &root, path.clone(), inode, version, hashed, moved_from).await?;
                changed.extend(moved);
            }
            Some(Ok(None)) => changed.push(path.clone()),
            // Like any write that fails, it's left for the thread's next
            // change of the file.
            Some(Err(error)) => warn!(%error, path, "could not write a large file into its checkout"),
            None => warn!(path, "writing a large file into its checkout stopped short"),
        }
        // Once recorded: a restart before this writes it again, finding it
        // written already.
        self.store.unpark_write(checkout_id, inode.0, hash).await?;
        if touched && !changed.contains(&path) {
            changed.push(path);
        }
        if !again.is_empty() {
            let checkout = self.checkout(checkout_id)?;
            if let Some(family) = self.families.get(&checkout.family) {
                // As the thread has the files now.
                let actions = checkout.bridge.reconcile(family, &mut RepoBases::new(&checkout.repo, self.store.blobs()), again);
                changed.extend(self.perform_with(checkout_id, actions, force).await?);
            }
        }
        self.ingest_changed_meanwhile(checkout_id, changed).await
    }
}
