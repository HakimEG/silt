//! Hand off (ADR 0146): the large files of a thread's tree wait on the
//! machine that made them until someone hands the thread off, which uploads
//! them with the resumable chunked upload, showing how far it got.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use silt_log::FileView;
use silt_proto::view::{HandoffFile, HandoffFileState, HandoffRun, HandoffState, HandoffView, HeldFile, OnlyOn};
use silt_store::{NotKeptNote, Store};
use silt_types::{BlobHash, FamilyId, ThreadId};

use crate::core::{Core, CoreError, now_ms};
use crate::remote::{Remote, RemoteError};

/// The Hand offs of this daemon's threads, the latest of each, kept until
/// the next: what wasn't kept stays listed until then.
#[derive(Debug, Default)]
pub(crate) struct Handoffs {
    runs: HashMap<ThreadId, Running>,
}

#[derive(Debug, Clone)]
struct Running {
    run: Arc<Mutex<HandoffRun>>,
    stop: Arc<AtomicBool>,
}

/// One held-back file of a thread: where, which blob, how large.
struct Held {
    path: String,
    hash: BlobHash,
    size: u64,
}

impl Core {
    /// The thread's files whose content this machine holds back.
    fn held_here(&self, thread: ThreadId) -> Vec<Held> {
        let Some(family) = self.threads.get(&thread).and_then(|record| self.families.get(&record.family)) else {
            return Vec::new();
        };
        let blobs = self.store.blobs();
        let view = family.thread_view(thread);
        view.paths()
            .iter()
            .filter_map(|(path, inode)| match view.file(*inode)? {
                FileView::Blob(hash) if blobs.is_held(hash) => {
                    Some(Held { path: path.clone(), hash, size: blobs.size(hash).unwrap_or_default() })
                }
                _ => None,
            })
            .collect()
    }

    /// The thread's Handoff section as this machine sees it. With no server
    /// to hand off to, it has nothing of its own to say: its files are only
    /// here as all of the thread is.
    pub(crate) fn handoff_view(&self, thread: ThreadId) -> HandoffView {
        let family = self.threads.get(&thread).map(|record| record.family);
        let here = family.and_then(|family| self.remote_of(family)).map(|remote| {
            let files =
                self.held_here(thread).into_iter().map(|held| HeldFile { path: held.path, size: Some(held.size) }).collect();
            OnlyOn::new(Some(remote.config.name.clone()), true, files)
        });
        let run = self.handoffs.runs.get(&thread).map(|running| running.run.lock().expect("never poisoned").clone());
        silt_proto::view::handoff_view(here, &self.waiting_files(thread), run)
    }

    /// Starts uploading the thread's held-back files, going on from what
    /// the server has, unless a Hand off of it is under way.
    pub(crate) fn start_handoff(&mut self, thread: ThreadId) -> Result<HandoffView, CoreError> {
        let family = self.threads[&thread].family;
        let remote = self.remote_of(family).cloned().ok_or_else(|| {
            CoreError::Invalid("this thread isn't synced to a server, so there's nothing to hand off to".into())
        })?;
        let under_way = self
            .handoffs
            .runs
            .get(&thread)
            .is_some_and(|running| running.run.lock().expect("never poisoned").state == HandoffState::Uploading);
        if !under_way {
            let held = self.held_here(thread);
            let files = held
                .iter()
                .map(|held| HandoffFile { path: held.path.clone(), size: held.size, sent: 0, state: HandoffFileState::Next })
                .collect();
            let run = HandoffRun { state: HandoffState::Uploading, error: None, files, not_kept: Vec::new(), ended_ms: None };
            let running = Running { run: Arc::new(Mutex::new(run)), stop: Arc::default() };
            self.handoffs.runs.insert(thread, running.clone());
            let store = self.store.clone();
            tokio::spawn(async move {
                hand_off(&store, (family, &remote), held, &running).await;
                crate::sync::send_not_kept(&remote, &store, family).await;
            });
        }
        Ok(self.handoff_view(thread))
    }

    /// Stops the thread's Hand off after the chunk under way.
    pub(crate) fn stop_handoff(&mut self, thread: ThreadId) -> HandoffView {
        if let Some(running) = self.handoffs.runs.get(&thread) {
            running.stop.store(true, Ordering::Release);
        }
        self.handoff_view(thread)
    }
}

/// Uploads each held-back file in turn, noting how far each got.
async fn hand_off(store: &Store, (family, remote): (FamilyId, &Remote), held: Vec<Held>, running: &Running) {
    let change = |path: &str, change: &mut dyn FnMut(&mut HandoffFile)| {
        let mut run = running.run.lock().expect("never poisoned");
        if let Some(file) = run.files.iter_mut().find(|file| file.path == path) {
            change(file);
        }
    };
    // Gone from here before anything uploaded it, or an adopted file that
    // changed since (ADR 0146): no one has that version, and it's no longer
    // held back. Not an error to try again.
    let not_kept = async |path: String, hash: BlobHash, size: u64| {
        let blobs = store.blobs();
        if blobs.not_kept(hash).is_none() {
            let note = NotKeptNote { size: Some(size), here: true, family: Some(family.to_string()), ..NotKeptNote::default() };
            if let Err(error) = blobs.note_not_kept(hash, &note) {
                tracing::warn!(%hash, %error, "could not note a file as not kept");
            }
        }
        let _ = blobs.uploaded(hash).await;
        let mut run = running.run.lock().expect("never poisoned");
        run.files.retain(|file| file.path != path);
        run.not_kept.push(path);
    };
    let mut ended = None;
    for Held { path, hash, size } in held {
        if running.stop.load(Ordering::Acquire) {
            ended = Some(None);
            break;
        }
        let blob = match store.blobs().open(hash) {
            Ok(blob) => blob,
            Err(error) if is_not_kept(&error) => {
                not_kept(path, hash, size).await;
                continue;
            }
            Err(error) => {
                tracing::warn!(%hash, %error, "Hand off stopped");
                ended = Some(Some(format!("couldn't read {path}: {error}")));
                break;
            }
        };
        change(&path, &mut |file| file.state = HandoffFileState::Moving);
        let watch = |sent: u64| {
            change(&path, &mut |file| file.sent = sent);
            !running.stop.load(Ordering::Acquire)
        };
        match remote.upload_blob_watched(hash, blob, watch).await {
            Ok(()) => {
                let _ = store.blobs().uploaded(hash).await;
                crate::sync::acknowledge(store, family, hash).await;
                change(&path, &mut |file| (file.sent, file.state) = (file.size, HandoffFileState::Done));
            }
            // It stays held back here, and Hand off tries it again.
            Err(RemoteError::TooLarge(reason)) => {
                let _ = store.blobs().note_refused(hash, &reason).await;
                change(&path, &mut |file| file.state = HandoffFileState::Refused { reason: reason.clone() });
            }
            Err(RemoteError::Stopped) => {
                ended = Some(None);
                break;
            }
            Err(RemoteError::Io(error)) if silt_store::not_kept(&error).is_some() => not_kept(path, hash, size).await,
            Err(error) => {
                tracing::warn!(%hash, %error, "Hand off stopped");
                ended = Some(Some(error.to_string()));
                break;
            }
        }
    }
    let mut run = running.run.lock().expect("never poisoned");
    run.ended_ms = Some(now_ms());
    match ended {
        Some(error) => {
            run.state = HandoffState::Stopped;
            run.error = error;
            for file in &mut run.files {
                if file.state == HandoffFileState::Moving {
                    file.state = HandoffFileState::Next;
                }
            }
        }
        None => run.state = HandoffState::Done,
    }
}

/// Whether reading a held-back blob failed because this machine no longer
/// has its bytes, rather than for a reason that may pass.
fn is_not_kept(error: &std::io::Error) -> bool {
    silt_store::not_kept(error).is_some() || error.kind() == std::io::ErrorKind::NotFound
}
