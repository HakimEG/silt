//! The large working trees' budgets (#331): a new thread in a large git
//! repository out of sync with git, and in a folder of large files with no
//! commits. Each is measured through what people run: `StartSession`, as
//! `silt claude` asks for it, and the thread list, as a view asks for it.
//! Whatever capture does in the background, the run waits until the
//! daemon is quiet, so the measures hold as capture moves off the way to
//! the agent's start.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use exn::{Exn, ResultExt};
use silt_daemon::client;
use silt_daemon::protocol::Request;

use super::daemon::cpu_ns;
use super::hook::run_hook;
use crate::budgets::{
    FOLDER_DISK, FOLDER_MEMORY, FOLDER_RESTART, FOLDER_START, FOLDER_VIEW, Measured, REPO_DISK, REPO_MEMORY, REPO_RESTART,
    REPO_START, REPO_VIEW,
};
use crate::daemon::{Daemon, Home};
use crate::fixtures::{Fixtures, TreeSize, clone_repo, dirty, sparse_folder};
use crate::{BenchError, fail};

const START_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const SETTLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const SETTLE_WINDOW: Duration = Duration::from_millis(500);
/// Quiet windows in a row that end a capture.
const QUIET_WINDOWS: usize = 3;
/// As `capture.view_wait` asks.
const ASKED_EVERY: Duration = Duration::from_millis(10);
/// Disk the run keeps free beyond what capture may copy.
const SPARE_DISK: u64 = 1 << 30;
/// How long a restart waits for the tree to look as one left alone does:
/// a directory changed in the last 2 s is read again whatever was kept.
const LEFT_ALONE: Duration = Duration::from_millis(2_500);

struct Names {
    start: &'static str,
    memory: &'static str,
    disk: &'static str,
    view: &'static str,
    restart: &'static str,
}

pub fn repo(
    silt: &Path,
    root: &Path,
    fixtures: &Fixtures,
    size: TreeSize,
) -> Result<Vec<(&'static str, Measured)>, Exn<BenchError>> {
    let shape = size.shape();
    let repo = fixtures.tree_repo(size).or_raise(|| BenchError("cannot write the large repository".into()))?;
    let checkout = root.join("repo");
    clone_repo(&repo, &checkout).or_raise(|| BenchError("cannot clone the large repository".into()))?;
    dirty(&checkout, &shape).or_raise(|| BenchError("cannot change the large repository".into()))?;
    let names = Names { start: REPO_START, memory: REPO_MEMORY, disk: REPO_DISK, view: REPO_VIEW, restart: REPO_RESTART };
    measure(silt, root, &checkout, &names)
}

pub fn folder(silt: &Path, root: &Path, size: TreeSize) -> Result<Vec<(&'static str, Measured)>, Exn<BenchError>> {
    let folder = root.join("folder");
    sparse_folder(&folder, &size.shape()).or_raise(|| BenchError("cannot write the folder of sparse files".into()))?;
    let names =
        Names { start: FOLDER_START, memory: FOLDER_MEMORY, disk: FOLDER_DISK, view: FOLDER_VIEW, restart: FOLDER_RESTART };
    measure(silt, root, &folder, &names)
}

fn measure(silt: &Path, root: &Path, tree: &Path, names: &Names) -> Result<Vec<(&'static str, Measured)>, Exn<BenchError>> {
    let tree = silt_os::canonicalize(tree).or_raise(|| BenchError("cannot resolve the working tree".into()))?;
    let size = apparent(&tree)?;
    // Today capture copies what it reads into `blobs/`, sparse or not.
    let free = free_bytes(root)?;
    if free < size + SPARE_DISK {
        return Err(fail(format!(
            "{} needs {} free for capture to copy it, and {} is free",
            tree.display(),
            Measured::Bytes(size + SPARE_DISK),
            Measured::Bytes(free)
        )));
    }
    let home = Home::new(silt, root);
    let daemon = home.start()?;
    let before = allocated(&home.data)?;
    let views = Views::watch(home.socket());

    let start = Instant::now();
    let session = uuid::Uuid::new_v4().to_string();
    let request = Request::StartSession {
        cwd: tree.clone(),
        agent: "claude".into(),
        session_id: Some(session.clone()),
        isolated: false,
        existing: false,
        cloud: None,
    };
    match client::send(&home.socket(), &request, Some(START_TIMEOUT)) {
        Ok(silt_daemon::protocol::Response::Ok { .. }) => {}
        Ok(silt_daemon::protocol::Response::Error { message }) => {
            return Err(fail(format!("StartSession was refused: {message}")));
        }
        Err(error) => return Err(fail(format!("StartSession went unanswered: {error}"))),
    }
    let started = start.elapsed();
    settle(&daemon, &home.data)?;
    let waited = views.stop();
    let peak = peak_memory(daemon.pid())?;
    let added = allocated(&home.data)?.saturating_sub(before);
    daemon.stop()?;

    #[expect(clippy::cast_precision_loss, reason = "a ratio of sizes")]
    let share = added as f64 / size.max(1) as f64;
    let mut measured =
        vec![(names.start, Measured::Time(started)), (names.memory, Measured::Bytes(peak)), (names.disk, Measured::Ratio(share))];
    if let Some(waited) = waited {
        measured.push((names.view, Measured::Time(waited)));
    }
    eprintln!("silt-bench: {} of {} took {} more in the data dir", tree.display(), Measured::Bytes(size), Measured::Bytes(added));

    // The first restart finds the tree as capture left it; the second, as
    // the first did, which is what a restart costs from then on.
    std::thread::sleep(LEFT_ALONE);
    let first = restart(&home, &tree, &session, 0)?;
    let again = restart(&home, &tree, &session, 1)?;
    for (which, restarted) in [("first", &first), ("second", &again)] {
        eprintln!(
            "silt-bench: {} restarted ({which}): ready {}, first view {}, the unchanged tree compared at the first Bash call {}",
            tree.display(),
            Measured::Time(restarted.ready),
            Measured::Time(restarted.view),
            Measured::Time(restarted.compared)
        );
    }
    measured.push((names.restart, Measured::Time(again.compared)));
    Ok(measured)
}

struct Restarted {
    ready: Duration,
    view: Duration,
    compared: Duration,
}

/// Starts the daemon again on the unchanged tree: how long until it
/// answers, shows the thread list, and has compared the checkout, as the
/// agent's first Bash call after the restart has it do.
fn restart(home: &Home, tree: &Path, session: &str, run: usize) -> Result<Restarted, Exn<BenchError>> {
    let start = Instant::now();
    let mut daemon = home.spawn()?;
    daemon.ready()?;
    let ready = start.elapsed();
    home.request(&Request::Threads)?;
    let view = start.elapsed();
    for event in ["PreToolUse", "PostToolUse"] {
        let input = serde_json::json!({
            "session_id": session,
            "hook_event_name": event,
            "tool_name": "Bash",
            "tool_use_id": format!("toolu_restart_{run}"),
            "tool_input": { "command": "true" },
        });
        run_hook(home, tree, event, &input)?;
    }
    let compared = start.elapsed();
    daemon.stop()?;
    Ok(Restarted { ready, view, compared })
}

/// Asks for the thread list over and over, from before `StartSession` to
/// the end of its capture, keeping the longest wait.
struct Views {
    stop: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<Option<Duration>>,
}

impl Views {
    fn watch(socket: PathBuf) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            let mut longest = None;
            while !stopping.load(Ordering::Relaxed) {
                let start = Instant::now();
                if client::send(&socket, &Request::Threads, Some(START_TIMEOUT)).is_ok() {
                    longest = longest.max(Some(start.elapsed()));
                }
                std::thread::sleep(ASKED_EVERY);
            }
            longest
        });
        Self { stop, thread }
    }

    fn stop(self) -> Option<Duration> {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.join().ok().flatten()
    }
}

/// Waits until the daemon uses under a quarter of a core and writes nothing
/// more to its data dir, for a few windows in a row. Not next to none, as
/// it answers the thread list every 10 ms meanwhile.
fn settle(daemon: &Daemon, data: &Path) -> Result<(), Exn<BenchError>> {
    let deadline = Instant::now() + SETTLE_TIMEOUT;
    let mut quiet = 0;
    let mut stored = allocated(data)?;
    while Instant::now() < deadline {
        let ran = cpu_ns(daemon.pid())?;
        std::thread::sleep(SETTLE_WINDOW);
        let busy = Duration::from_nanos(cpu_ns(daemon.pid())?.saturating_sub(ran));
        let now = allocated(data)?;
        quiet = if busy < SETTLE_WINDOW / 4 && now == stored { quiet + 1 } else { 0 };
        stored = now;
        if quiet == QUIET_WINDOWS {
            return Ok(());
        }
    }
    Err(fail(format!("the daemon was still capturing after {SETTLE_TIMEOUT:?}")))
}

/// The most memory the process has held at once, from its high-water mark.
fn peak_memory(pid: u32) -> Result<u64, Exn<BenchError>> {
    let status =
        fs::read_to_string(format!("/proc/{pid}/status")).or_raise(|| BenchError("cannot read the daemon's memory".into()))?;
    let kib = status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|rest| rest.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
        .ok_or_else(|| fail("the daemon's status has no VmHWM"))?;
    Ok(kib * 1024)
}

/// What the files under `dir` hold, holes included, leaving out `.git`.
fn apparent(dir: &Path) -> Result<u64, Exn<BenchError>> {
    walk(dir, &|metadata: &fs::Metadata| metadata.len(), true)
}

/// The disk the files under `dir` take, which a sparse file's holes don't.
fn allocated(dir: &Path) -> Result<u64, Exn<BenchError>> {
    #[cfg(unix)]
    let size = |metadata: &fs::Metadata| std::os::unix::fs::MetadataExt::blocks(metadata) * 512;
    #[cfg(not(unix))]
    let size = |metadata: &fs::Metadata| metadata.len();
    walk(dir, &size, false)
}

fn walk(dir: &Path, size: &dyn Fn(&fs::Metadata) -> u64, skip_git: bool) -> Result<u64, Exn<BenchError>> {
    let failed = || BenchError(format!("cannot measure {}", dir.display()));
    let mut total = 0;
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(0);
    };
    for entry in entries {
        let entry = entry.or_raise(failed)?;
        let kind = entry.file_type().or_raise(failed)?;
        if kind.is_dir() {
            if skip_git && entry.file_name() == ".git" {
                continue;
            }
            total += walk(&entry.path(), size, skip_git)?;
        } else if kind.is_file() && entry.path().extension().is_none_or(|extension| extension != "log") {
            // A file the daemon removed meanwhile adds nothing.
            if let Ok(metadata) = entry.metadata() {
                total += size(&metadata);
            }
        }
    }
    Ok(total)
}

fn free_bytes(dir: &Path) -> Result<u64, Exn<BenchError>> {
    let output = Command::new("stat")
        .args(["-f", "-c", "%a %S"])
        .arg(dir)
        .output()
        .or_raise(|| BenchError("cannot see how much disk is free".into()))?;
    let text = String::from_utf8_lossy(&output.stdout);
    let mut numbers = text.split_whitespace().filter_map(|number| number.parse::<u64>().ok());
    match (numbers.next(), numbers.next()) {
        (Some(blocks), Some(block)) => Ok(blocks * block),
        _ => Err(fail(format!("cannot read how much disk is free from {text:?}"))),
    }
}
