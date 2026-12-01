//! Recording a file over the record limit on request (ADR 0146): capture
//! reads it, streamed and off the core, as if the limit didn't hold for it,
//! and records what it is. Its earlier versions stay unrecorded. The core
//! answers everything else while it's read (#428), and takes in what was
//! read as a capture batch once it's done.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use silt_checkout::DiskEntry;
use silt_log::FileView;
use silt_proto::view::{Recorded, Recording};
use silt_store::CheckoutId;
use silt_types::{BlobHash, ThreadId};
use silt_workspace::RecordLimit;
use tokio::sync::oneshot;
use tracing::warn;

use crate::core::{Captured, Core, CoreError, Looking, look, to_response};
use crate::disk;
use crate::off_core::Done;
use crate::protocol::Response;

/// Files being recorded, by thread and path.
pub(crate) type Recordings = std::collections::HashMap<(ThreadId, String), Underway>;

/// A file being recorded.
pub(crate) struct Underway {
    checkout: CheckoutId,
    progress: Arc<disk::Progress>,
    size: u64,
    /// The watcher or a hook saw the file meanwhile: it's taken in again
    /// once its recording is done, as capture takes any change in.
    touched: bool,
    /// The request to answer once it's recorded.
    reply: Option<oneshot::Sender<Response>>,
}

/// What reading a file to record it found, for the core to take in.
pub(crate) struct Read {
    thread: ThreadId,
    path: String,
    /// The file's size and modification time as recording started.
    before: (u64, i64),
    entry: Option<DiskEntry>,
    /// What was read, and the file's stat right after; `None` when the job
    /// panicked.
    outcome: Option<Outcome>,
}

/// What was read of a file, and its stat right after.
type Outcome = (std::io::Result<(disk::Scan, Option<BlobHash>)>, std::io::Result<Option<(u64, i64, bool)>>);

/// What recording a file starts from, once it's checked it can be.
struct ToRecord {
    thread: ThreadId,
    checkout: CheckoutId,
    root: PathBuf,
    path: String,
    before: (u64, i64, bool),
    entry: Option<DiskEntry>,
    looking: Looking,
}

impl Core {
    /// Starts recording `path`, relative to `cwd` when that's in the
    /// thread's checkout, else to the checkout's root, and answers `reply`
    /// once it's recorded.
    pub(crate) fn record(&mut self, selector: Option<&str>, cwd: &Path, path: &str, reply: oneshot::Sender<Response>) {
        let ToRecord { thread, checkout, root, path, before, entry, looking } = match self.to_record(selector, cwd, path) {
            Ok(started) => started,
            Err(error) => {
                let _ = reply.send(Response::failure(&error));
                return;
            }
        };
        let progress = Arc::new(disk::Progress::default());
        let underway = Underway { checkout, progress: progress.clone(), size: before.0, touched: false, reply: Some(reply) };
        self.recordings.insert((thread, path.clone()), underway);
        tracing::info!(path, size = before.0, "recording a file over the record limit");
        let (blobs, job_entry, job_path) = (self.store.blobs().clone(), entry.clone(), path.clone());
        self.off_core(
            move || {
                let scan = look(&root, &job_path, job_entry.as_ref(), looking, &blobs, &progress);
                (scan, disk::stat(&root, &job_path))
            },
            move |outcome| Done::Recorded(Box::new(Read { thread, path, before: (before.0, before.1), entry, outcome })),
        );
    }

    fn to_record(&self, selector: Option<&str>, cwd: &Path, path: &str) -> Result<ToRecord, CoreError> {
        let thread = self.thread_at(selector, cwd)?;
        self.ensure_writer(thread)?;
        let checkout = self.checkouts.values().find(|checkout| checkout.record.thread == thread).ok_or_else(|| {
            CoreError::Invalid("this machine doesn't have the thread's checkout; record it where the thread is".into())
        })?;
        let root = checkout.record.path.clone();
        let path = relative_to(&root, cwd, path)?;
        match self.file_now(thread, &path) {
            Some(FileView::Unrecorded { .. }) => {}
            Some(_) => return Err(CoreError::Invalid(format!("{path} is recorded already"))),
            None => return Err(CoreError::Invalid(format!("the thread has no {path}"))),
        }
        if self.recordings.contains_key(&(thread, path.clone())) {
            return Err(CoreError::Invalid(format!("{path} is being recorded already")));
        }
        let before = disk::stat(&root, &path)?.ok_or_else(|| CoreError::Invalid(format!("{path} isn't on disk here")))?;
        let entry = checkout.bridge.entries().get(&path).cloned();
        let looking = Looking {
            modes_count: checkout.repo.tracks_file_mode(),
            git: None,
            unread: true,
            limit: RecordLimit::from_bytes(u64::MAX),
        };
        Ok(ToRecord { thread, checkout: checkout.record.id, root, path, before, entry, looking })
    }

    /// Takes in what recording a file read, and answers its request.
    pub(crate) async fn recorded(&mut self, read: Read) {
        let Read { thread, path, before, entry, outcome } = read;
        let Some(mut underway) = self.recordings.remove(&(thread, path.clone())) else {
            return;
        };
        let checkout = underway.checkout;
        let recorded = self.take_in_recorded(thread, &path, before, entry, outcome, &underway).await;
        if let Err(error) = &recorded {
            tracing::info!(%error, path, "did not record a file over the record limit");
        }
        // As capture would have, had the file not been held back.
        if (underway.touched || recorded.is_err())
            && let Err(error) = self.ingest_changed_meanwhile(checkout, vec![path]).await
        {
            warn!(%error, "could not take in a file that changed while it was recorded");
        }
        if let Some(reply) = underway.reply.take() {
            let _ = reply.send(to_response(recorded));
        }
    }

    async fn take_in_recorded(
        &mut self,
        thread: ThreadId,
        path: &str,
        before: (u64, i64),
        entry: Option<DiskEntry>,
        outcome: Option<Outcome>,
        underway: &Underway,
    ) -> Result<Recorded, CoreError> {
        let unread = || CoreError::Invalid(format!("{path} couldn't be read; the daemon's log says why"));
        if underway.progress.stopped() {
            return Err(CoreError::Invalid("stopped; nothing was recorded".into()));
        }
        let Some((scan, after)) = outcome else {
            warn!(path, "reading a file to record it stopped short");
            return Err(unread());
        };
        let (scan, stored) = scan.map_err(|error| {
            warn!(%error, path, "could not read a file to record it");
            unread()
        })?;
        if after.ok().flatten().map(|(size, mtime, _)| (size, mtime)) != Some(before) {
            return Err(CoreError::Invalid("the file changed while it was read".into()));
        }
        let mut batch = Captured::default();
        self.stage(underway.checkout, path, entry, scan, stored, &mut batch).await?;
        let again = self.flush(underway.checkout, &mut batch).await;
        if again.iter().any(|again| again == path) {
            return Err(CoreError::Invalid("the file changed while it was read".into()));
        }
        match self.file_now(thread, path) {
            Some(FileView::Unrecorded { .. }) | None => Err(unread()),
            Some(view) => Ok(Recorded {
                thread: thread.to_string(),
                path: path.to_owned(),
                size: before.0,
                text: matches!(view, FileView::Text(_) | FileView::GitText(_) | FileView::TextBlob(_)),
            }),
        }
    }

    /// Whether `path` is being recorded in the checkout; if so, it's noted
    /// to be taken in again once it's recorded.
    pub(crate) fn recording_holds_back(&mut self, checkout: CheckoutId, path: &str) -> bool {
        if self.recordings.is_empty() {
            return false;
        }
        let held = self.recordings.iter_mut().find(|((_, at), underway)| underway.checkout == checkout && at == path);
        held.map(|(_, underway)| underway.touched = true).is_some()
    }

    /// Stops every recording, as the daemon stops: each file stays
    /// unrecorded, to be recorded again.
    pub(crate) fn stop_recordings(&mut self) {
        for underway in self.recordings.values_mut() {
            underway.progress.stop.store(true, Ordering::Relaxed);
            if let Some(reply) = underway.reply.take() {
                let error = CoreError::Invalid("the daemon stopped; nothing was recorded".into());
                let _ = reply.send(Response::failure(&error));
            }
        }
    }

    /// How far recording `path` has read it, while it's being recorded.
    pub(crate) fn recording(&self, selector: &str, path: &str) -> Result<Option<Recording>, CoreError> {
        let thread = self.find_thread(selector)?;
        Ok(self.recordings.get(&(thread, path.to_owned())).map(|underway| Recording {
            path: path.to_owned(),
            read: underway.progress.read.load(Ordering::Relaxed).min(underway.size),
            size: underway.size,
        }))
    }

    /// Stops recording `path`; nothing of it is recorded.
    pub(crate) fn stop_recording(&self, selector: &str, path: &str) -> Result<(), CoreError> {
        let thread = self.find_thread(selector)?;
        if let Some(underway) = self.recordings.get(&(thread, path.to_owned())) {
            underway.progress.stop.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    /// The file at `path` as the thread has it now.
    fn file_now(&self, thread: ThreadId, path: &str) -> Option<FileView> {
        let family = self.families.get(&self.threads.get(&thread)?.family)?;
        let view = family.thread_view(thread);
        view.file(*view.paths().get(path)?)
    }
}

/// `path` as the checkout at `root` names it: relative to `cwd` when that's
/// inside the checkout, as a command run there gives it.
fn relative_to(root: &Path, cwd: &Path, path: &str) -> Result<String, CoreError> {
    let full = if cwd.starts_with(root) { cwd.join(path) } else { root.join(path) };
    let relative = full
        .strip_prefix(root)
        .map_err(|_| CoreError::Invalid(format!("{path} isn't in the thread's checkout")))?
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    if !silt_checkout::is_writable(&relative) {
        return Err(CoreError::Invalid(format!("{path} isn't a file Silt records")));
    }
    Ok(relative)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_named_from_the_checkout_root() {
        let root = Path::new("/work/repo");
        assert_eq!(relative_to(root, Path::new("/work/repo/data"), "levels.pak").unwrap(), "data/levels.pak");
        assert_eq!(relative_to(root, Path::new(""), "data/levels.pak").unwrap(), "data/levels.pak");
        assert_eq!(relative_to(root, Path::new("/elsewhere"), "data/levels.pak").unwrap(), "data/levels.pak");
        assert!(relative_to(root, Path::new("/work/repo"), ".git/config").is_err());
    }
}
