//! Recording a file over the record limit on request (ADR 0146): capture
//! reads it, streamed and off the core, as if the limit didn't hold for it,
//! and records what it is. Its earlier versions stay unrecorded.

use std::path::Path;
use std::sync::Arc;

use silt_log::FileView;
use silt_proto::view::{Recorded, Recording};
use silt_types::ThreadId;

use crate::core::{Core, CoreError};
use crate::disk;

/// Files being recorded, by thread and path, each with how far it's read
/// and its size.
pub(crate) type Recordings = std::collections::HashMap<(ThreadId, String), (Arc<disk::Progress>, u64)>;

impl Core {
    /// Records `path`, relative to `cwd` when that's in the thread's
    /// checkout, else to the checkout's root.
    pub(crate) async fn record(&mut self, selector: Option<&str>, cwd: &Path, path: &str) -> Result<Recorded, CoreError> {
        let thread = self.thread_at(selector, cwd)?;
        self.ensure_writer(thread)?;
        let (checkout_id, root) = self
            .checkouts
            .values()
            .find(|checkout| checkout.record.thread == thread)
            .map(|checkout| (checkout.record.id, checkout.record.path.clone()))
            .ok_or_else(|| {
                CoreError::Invalid("this machine doesn't have the thread's checkout; record it where the thread is".into())
            })?;
        let path = relative_to(&root, cwd, path)?;
        match self.file_now(thread, &path) {
            Some(FileView::Unrecorded { .. }) => {}
            Some(_) => return Err(CoreError::Invalid(format!("{path} is recorded already"))),
            None => return Err(CoreError::Invalid(format!("the thread has no {path}"))),
        }
        let before = disk::stat(&root, &path)?.ok_or_else(|| CoreError::Invalid(format!("{path} isn't on disk here")))?;
        let key = (thread, path.clone());
        if self.recordings.contains_key(&key) {
            return Err(CoreError::Invalid(format!("{path} is being recorded already")));
        }
        let progress = Arc::new(disk::Progress::default());
        self.recordings.insert(key.clone(), (progress.clone(), before.0));
        let again = self.ingest_files_recording(checkout_id, vec![path.clone()], Some((&path, progress.clone()))).await;
        self.recordings.remove(&key);
        let after = disk::stat(&root, &path)?;
        if !again.is_empty() {
            self.ingest_files(checkout_id, again).await;
        }
        let now = self.file_now(thread, &path);
        if progress.stopped() && matches!(now, Some(FileView::Unrecorded { .. })) {
            return Err(CoreError::Invalid("stopped; nothing was recorded".into()));
        }
        if after.map(|(size, mtime, _)| (size, mtime)) != Some((before.0, before.1)) {
            return Err(CoreError::Invalid("the file changed while it was read".into()));
        }
        match now {
            Some(FileView::Unrecorded { .. }) | None => {
                Err(CoreError::Invalid(format!("{path} couldn't be read; the daemon's log says why")))
            }
            Some(view) => Ok(Recorded {
                thread: thread.to_string(),
                path,
                size: before.0,
                text: matches!(view, FileView::Text(_) | FileView::GitText(_) | FileView::TextBlob(_)),
            }),
        }
    }

    /// How far recording `path` has read it, while it's being recorded.
    pub(crate) fn recording(&self, selector: &str, path: &str) -> Result<Option<Recording>, CoreError> {
        let thread = self.find_thread(selector)?;
        Ok(self.recordings.get(&(thread, path.to_owned())).map(|(progress, size)| Recording {
            path: path.to_owned(),
            read: progress.read.load(std::sync::atomic::Ordering::Relaxed),
            size: *size,
        }))
    }

    /// Stops recording `path`; nothing of it is recorded.
    pub(crate) fn stop_recording(&self, selector: &str, path: &str) -> Result<(), CoreError> {
        let thread = self.find_thread(selector)?;
        if let Some((progress, _)) = self.recordings.get(&(thread, path.to_owned())) {
            progress.stop.store(true, std::sync::atomic::Ordering::Relaxed);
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
