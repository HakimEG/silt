//! `capture.view_wait`: how long a page's view waits while a new thread's
//! first scan captures a large file, which is read, hashed and stored off
//! the daemon's core (ADR 0128).

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use exn::{Exn, ResultExt};
use silt_daemon::client;
use silt_daemon::protocol::Request;

use super::daemon::session_transcript;
use crate::budgets::Measured;
use crate::daemon::Home;
use crate::fixtures::{small_transcript, write_repo};
use crate::{BenchError, fail};

const SESSION: &str = "5e1f0000-0000-4000-8000-000000000004";
/// Sparse, so it takes no room on disk, nor once stored.
const LARGE: u64 = 2 << 30;
const ASKED_EVERY: Duration = Duration::from_millis(10);

pub fn measure(silt: &Path, root: &Path) -> Result<Measured, Exn<BenchError>> {
    let home = Home::new(silt, root);
    let repo = root.join("assets");
    write_repo(&repo, 100).or_raise(|| BenchError("cannot write the repository".into()))?;
    let repo = silt_os::canonicalize(&repo).or_raise(|| BenchError("cannot resolve the repository".into()))?;
    let large = fs::File::create(repo.join("assets.pak")).or_raise(|| BenchError("cannot write the large file".into()))?;
    large.set_len(LARGE).or_raise(|| BenchError("cannot size the large file".into()))?;
    drop(large);
    let transcript = session_transcript(&home, &repo, SESSION);
    small_transcript(&transcript, &repo, 5).or_raise(|| BenchError("cannot write the transcript".into()))?;
    let daemon = home.start()?;

    let (socket, done) = (home.socket(), Arc::new(AtomicBool::new(false)));
    let asking = std::thread::spawn({
        let done = done.clone();
        move || {
            let mut longest = Duration::ZERO;
            while !done.load(Ordering::Relaxed) {
                let asked = Instant::now();
                if client::send(&socket, &Request::Threads, Some(Duration::from_secs(60))).is_err() {
                    return None;
                }
                longest = longest.max(asked.elapsed());
                std::thread::sleep(ASKED_EVERY);
            }
            Some(longest)
        }
    });
    let tracked = home.silt(&repo, &["track"]);
    done.store(true, Ordering::Relaxed);
    let longest = asking.join().map_err(|_| fail("the thread asking for views panicked"))?;
    tracked?;
    daemon.stop()?;
    let longest = longest.ok_or_else(|| fail("the daemon stopped answering views"))?;
    Ok(Measured::Time(longest))
}
