//! Each thread's virtual desktop (ADR 0161): an Xvfb in a sandbox of its
//! own, which the daemon drives through the X socket the sandbox shares
//! out. The agent's sandbox never gets that socket; it reaches the desktop
//! only through the `computer` tools.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use silt_os::x11::{Display, X11Error};
use silt_workspace::{DesktopPaths, Network, Reach, SandboxPlan};

/// The desktop's screen: inside every profile's recommended range, and what
/// the agnostic profile's screenshots come at without scaling.
pub const SIZE: (u16, u16) = (1280, 800);
/// The X server's sandbox plan, and that of what's launched on the desktop.
const SERVER_PLAN: &str = "server.json";
const LAUNCH_PLAN: &str = "launch.json";
/// How long a new X server has to answer.
const READY: Duration = Duration::from_secs(15);

#[derive(Debug, thiserror::Error)]
pub enum DesktopError {
    #[error("{0:?} isn't a thread id a desktop can be kept under")]
    BadThread(String),
    #[error("Xvfb isn't installed, so there's no virtual desktop; install it (the xvfb package on Debian and Ubuntu)")]
    NoXvfb,
    #[error("the desktop's files: {0}")]
    Io(#[from] std::io::Error),
    #[error("the desktop's X server didn't start: {0}")]
    NotStarted(String),
    #[error(transparent)]
    X11(#[from] X11Error),
}

/// What a desktop needs to start.
pub struct DesktopStart<'a> {
    pub data_dir: &'a Path,
    pub thread: &'a str,
    pub checkout: &'a Path,
    pub reach: &'a Reach,
    /// The `silt` whose `sandbox-run` starts its programs.
    pub silt: &'a Path,
}

pub struct Desktop {
    dir: PathBuf,
    silt: PathBuf,
    home: Option<PathBuf>,
    server: tokio::process::Child,
    display: Arc<Mutex<Display>>,
}

/// Where a thread's desktop keeps its sandbox plan, home and socket.
pub fn desktop_dir(data_dir: &Path, thread: &str) -> Result<PathBuf, DesktopError> {
    let fits = !thread.is_empty()
        && thread.len() <= 64
        && thread.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
    if !fits {
        return Err(DesktopError::BadThread(thread.to_owned()));
    }
    Ok(data_dir.join("desktops").join(thread))
}

impl Desktop {
    /// Starts the thread's X server in its sandbox and connects once it
    /// answers.
    pub async fn start(start: DesktopStart<'_>) -> Result<Self, DesktopError> {
        let dir = desktop_dir(start.data_dir, start.thread)?;
        let xvfb = silt_os::find_program("Xvfb", &silt_os::program_path()).ok_or(DesktopError::NoXvfb)?;
        let (sockets, desktop_home) = (dir.join("x11"), dir.join("home"));
        std::fs::create_dir_all(&sockets)?;
        std::fs::create_dir_all(&desktop_home)?;
        let socket = sockets.join("X0");
        // A socket left by an earlier server that wasn't stopped.
        let _ = std::fs::remove_file(&socket);
        let home = silt_os::home_dir();
        let paths = DesktopPaths {
            home: home.clone(),
            desktop_home,
            sockets,
            checkout: start.checkout.to_owned(),
            data_dir: Some(start.data_dir.to_owned()),
            read_only: vec![xvfb.clone()],
        };
        let plan = silt_workspace::desktop_plan(&paths, start.reach);
        // The X server itself needs no network, only what's launched on it.
        let server_plan = SandboxPlan { network: Network::None, ..plan.clone() };
        for (file, plan) in [(SERVER_PLAN, &server_plan), (LAUNCH_PLAN, &plan)] {
            std::fs::write(dir.join(file), serde_json::to_vec(plan).map_err(std::io::Error::other)?)?;
        }
        let log = std::fs::File::create(dir.join("xvfb.log"))?;
        let size = format!("{}x{}x24", SIZE.0, SIZE.1);
        let mut server = sandboxed(start.silt, &dir.join(SERVER_PLAN), home.as_deref())
            .arg(&xvfb)
            // The X server's shared memory lives in the sandbox's own IPC
            // namespace, which the daemon and launched programs don't share.
            .args([":0", "-screen", "0", &size, "-nolisten", "tcp", "-extension", "MIT-SHM"])
            .stdout(Stdio::null())
            .stderr(log)
            .kill_on_drop(true)
            .spawn()?;
        let began = Instant::now();
        while std::os::unix::net::UnixStream::connect(&socket).is_err() {
            if let Some(status) = server.try_wait()? {
                let said = std::fs::read_to_string(dir.join("xvfb.log")).unwrap_or_default();
                let last = said.lines().rev().take(5).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("; ");
                return Err(DesktopError::NotStarted(format!("it exited ({status}): {last}")));
            }
            if began.elapsed() > READY {
                return Err(DesktopError::NotStarted(format!("it didn't answer within {}s", READY.as_secs())));
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let display = tokio::task::spawn_blocking(move || Display::connect(&socket))
            .await
            .map_err(|error| DesktopError::NotStarted(error.to_string()))??;
        Ok(Self { dir, silt: start.silt.to_owned(), home, server, display: Arc::new(Mutex::new(display)) })
    }

    /// The X display, for one call's actions at a time.
    pub fn display(&self) -> Arc<Mutex<Display>> {
        self.display.clone()
    }

    /// Starts `command` on the desktop, in its sandbox, with the checkout
    /// read-only; what it prints goes to the desktop's `launched.log`.
    pub fn launch(&self, command: &str) -> Result<u32, DesktopError> {
        let log = std::fs::OpenOptions::new().create(true).append(true).open(self.dir.join("launched.log"))?;
        let child = sandboxed(&self.silt, &self.dir.join(LAUNCH_PLAN), self.home.as_deref())
            .args(["/bin/sh", "-c", command])
            .env("DISPLAY", ":0")
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()?;
        Ok(child.id().unwrap_or_default())
    }

    /// Stops the X server, and with it everything on the desktop.
    pub async fn stop(mut self) {
        let _ = self.server.kill().await;
    }
}

/// `silt sandbox-run` with the desktop's plan, given only what a desktop
/// needs of the daemon's variables.
fn sandboxed(silt: &Path, plan: &Path, home: Option<&Path>) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(silt);
    command.args(["sandbox-run", "--plan"]).arg(plan).arg("--").env_clear();
    for name in ["PATH", "LANG", "LC_ALL", "TZ"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    if let Some(home) = home {
        command.env("HOME", home);
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_desktop_is_kept_only_under_a_plain_thread_id() {
        let data = Path::new("/d");
        assert_eq!(desktop_dir(data, "0b7c-thread_1").expect("plain"), Path::new("/d/desktops/0b7c-thread_1"));
        for bad in ["", "..", "a/b", "a b", &"x".repeat(65)] {
            assert!(matches!(desktop_dir(data, bad), Err(DesktopError::BadThread(_))), "{bad:?}");
        }
    }
}
