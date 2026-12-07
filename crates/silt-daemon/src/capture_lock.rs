//! Turns at writing to the store (ADR 0018). Whoever records something, the
//! daemon handling one event or a hook capturing without it, holds
//! `capture.lock` while it does, so writers take turns and each catches up
//! with the others before it writes. `daemon.lock` only says that a daemon
//! runs.

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use silt_types::ThreadId;

use crate::log_hub::Side;

/// How long a writer waits between tries: steps take milliseconds.
const RETRY: Duration = Duration::from_millis(2);

/// The two locks writers take turns through. A daemon with two sides
/// (ADR 0169) takes one for each side's turns, so neither waits out the
/// other's; any other writer, which writes as both sides' actors, takes
/// both.
pub struct CaptureLock {
    /// `capture.lock`: the conversation's side, and every writer from
    /// before there were two.
    agents: File,
    /// `files.lock`: the files' side.
    files: File,
}

/// Writing is this process's turn until it is dropped.
pub struct Turn<'a>(Vec<&'a File>);

impl CaptureLock {
    pub fn open(data_dir: &Path) -> io::Result<Self> {
        let open = |name: &str| fs::OpenOptions::new().create(true).truncate(false).write(true).open(data_dir.join(name));
        Ok(Self { agents: open("capture.lock")?, files: open("files.lock")? })
    }

    /// Waits for this process's turn, without holding up the runtime.
    pub async fn turn(&self) -> io::Result<Turn<'_>> {
        self.turn_of(None).await
    }

    /// Waits for the turn of one side of a daemon, or with none of a
    /// process that writes as both.
    pub(crate) async fn turn_of(&self, side: Option<Side>) -> io::Result<Turn<'_>> {
        let wanted: &[&File] = match side {
            Some(Side::Agent) => &[&self.agents],
            Some(Side::Files) => &[&self.files],
            None => &[&self.agents, &self.files],
        };
        loop {
            // Never holding one while waiting for the other: a side of a
            // daemon may be waiting for its own.
            let mut held = Turn(Vec::new());
            let mut failed = None;
            for file in wanted {
                match file.try_lock() {
                    Ok(()) => held.0.push(file),
                    Err(TryLockError::WouldBlock) => break,
                    Err(TryLockError::Error(error)) => {
                        failed = Some(error);
                        break;
                    }
                }
            }
            if let Some(error) = failed {
                return Err(error);
            }
            if held.0.len() == wanted.len() {
                return Ok(held);
            }
            drop(held);
            tokio::time::sleep(RETRY).await;
        }
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        for file in &self.0 {
            let _ = file.unlock();
        }
    }
}

/// Held by a wrapper recording its agent's thread on its own, for as long
/// as it does: a daemon leaves that thread's checkout and transcripts to
/// it, unless it took the session over.
pub struct RecordingLock {
    file: File,
    path: PathBuf,
}

impl RecordingLock {
    pub fn hold(data_dir: &Path, thread: ThreadId) -> io::Result<Self> {
        let path = recording_lock_path(data_dir, thread);
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let file = fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path)?;
        file.try_lock()?;
        Ok(Self { file, path })
    }

    /// Whether a wrapper records `thread` on its own.
    pub(crate) fn held(data_dir: &Path, thread: ThreadId) -> bool {
        fs::OpenOptions::new()
            .write(true)
            .open(recording_lock_path(data_dir, thread))
            .is_ok_and(|file| matches!(file.try_lock(), Err(TryLockError::WouldBlock)))
    }
}

impl Drop for RecordingLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = self.file.unlock();
    }
}

fn recording_lock_path(data_dir: &Path, thread: ThreadId) -> PathBuf {
    data_dir.join("recording").join(format!("{thread}.lock"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn writers_take_turns() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (daemon, hook) = (CaptureLock::open(dir.path()).expect("opens"), CaptureLock::open(dir.path()).expect("opens"));
        let turn = daemon.turn().await.expect("takes");
        let waiting = tokio::time::timeout(Duration::from_millis(50), hook.turn()).await;
        assert!(waiting.is_err(), "the hook waits while the daemon writes");
        drop(turn);
        let _turn = tokio::time::timeout(Duration::from_secs(1), hook.turn()).await.expect("gets its turn").expect("takes");
    }

    #[tokio::test]
    async fn a_daemons_sides_take_turns_apart_and_another_writer_waits_for_both() {
        let dir = tempfile::tempdir().expect("temp dir");
        let open = || CaptureLock::open(dir.path()).expect("opens");
        let (agents, files, hook) = (open(), open(), open());
        let agents_turn = agents.turn_of(Some(Side::Agent)).await.expect("takes");
        let files_turn = tokio::time::timeout(Duration::from_secs(1), files.turn_of(Some(Side::Files))).await;
        let files_turn = files_turn.expect("the files' side doesn't wait for the agent's").expect("takes");
        let waiting = tokio::time::timeout(Duration::from_millis(50), hook.turn()).await;
        assert!(waiting.is_err(), "a hook waits while either side writes");
        drop(agents_turn);
        let waiting = tokio::time::timeout(Duration::from_millis(50), hook.turn()).await;
        assert!(waiting.is_err(), "and holds neither lock meanwhile");
        let again = tokio::time::timeout(Duration::from_secs(1), agents.turn_of(Some(Side::Agent))).await;
        drop(again.expect("the agent's side gets its next turn").expect("takes"));
        drop(files_turn);
        let _turn = tokio::time::timeout(Duration::from_secs(1), hook.turn()).await.expect("gets its turn").expect("takes");
    }

    #[test]
    fn a_thread_is_recorded_elsewhere_while_its_lock_is_held() {
        let dir = tempfile::tempdir().expect("temp dir");
        let thread = ThreadId(7);
        assert!(!RecordingLock::held(dir.path(), thread));
        let lock = RecordingLock::hold(dir.path(), thread).expect("holds");
        assert!(RecordingLock::held(dir.path(), thread));
        assert!(!RecordingLock::held(dir.path(), ThreadId(8)));
        drop(lock);
        assert!(!RecordingLock::held(dir.path(), thread));
    }
}
