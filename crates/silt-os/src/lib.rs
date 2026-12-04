//! What each operating system does its own way, behind one interface:
//! private files, detached processes, links, finding programs, file
//! systems that need polling, and on Windows the control channel's pipe
//! (ADR 0045).

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

mod clone;
mod secrets;
mod wsl;

#[cfg(target_os = "linux")]
pub mod sandbox;
#[cfg(unix)]
pub mod seatbelt;
#[cfg(unix)]
pub mod serial;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as imp;
#[cfg(unix)]
pub use unix::{owned_by_me, uid};

#[cfg(windows)]
#[expect(unsafe_code, reason = "Win32 has no safe interface for security descriptors, tokens or a pipe's server")]
mod windows;
#[cfg(windows)]
use windows as imp;
#[cfg(windows)]
pub use windows::pipe;

pub use wsl::{WslPath, in_wsl, is_distribution_name, linux_path, wsl_path};

/// Makes `dir`, or an existing one, reachable by this user alone. One that
/// isn't a plain directory of this user's is refused: in a shared place it
/// could be a trap.
pub use clone::{VolumeId, clone_file, clones, clones_between, volume};
pub use secrets::{secret, set_secret};

pub fn make_private_dir(dir: &Path) -> io::Result<()> {
    imp::make_private_dir(dir)
}

/// Creates `dir` closed to other users. An existing one is left as it is,
/// since someone else, such as a service's user, may own it on purpose.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    imp::make_private_dir(dir)
}

/// Writes `bytes` to `path`, replacing what was there, for this user's eyes
/// only.
pub fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    imp::write_private(path, bytes)
}

/// `path` with links and `..` resolved, as the file system names it. On
/// Windows that's without the `\\?\` prefix `std::fs::canonicalize` adds,
/// which git, agents and shells don't write: a clone found at `C:\src\app`
/// must compare equal to the `C:\src\app` a session records.
pub fn canonicalize(path: &Path) -> io::Result<PathBuf> {
    Ok(simplified(fs::canonicalize(path)?))
}

/// A verbatim Windows path as plainly as it can be written: `\\?\C:\x` as
/// `C:\x` and `\\?\UNC\host\share` as `\\host\share`. Paths a plain form
/// can't hold, too long or with a reserved name, stay verbatim.
pub fn simplified(path: PathBuf) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path;
    };
    let plain = if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = text.strip_prefix(r"\\?\")
        && rest.as_bytes().get(1) == Some(&b':')
    {
        rest.to_owned()
    } else {
        return path;
    };
    let fits = plain.len() < 260 && plain.split('\\').skip(1).all(|part| part.is_empty() || windows_name(part));
    if fits { PathBuf::from(plain) } else { path }
}

/// A name Windows takes as written outside a verbatim path: no trailing dot
/// or space, no device name.
fn windows_name(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part).to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit());
    !part.ends_with(['.', ' ']) && !device
}

/// Hands memory freed since back to the system. glibc keeps what a long
/// process frees in its arenas, and a family the daemon lets go of can be
/// hundreds of MB it would otherwise hold for good (ADR 0116).
pub fn return_freed_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[expect(unsafe_code, reason = "glibc's malloc_trim has no safe wrapper")]
    // SAFETY: malloc_trim only releases free memory and is thread-safe.
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Where this program is installed, to run it again. Linux names a program
/// replaced since it started `<path> (deleted)`, which no longer exists;
/// what's at `<path>` now is the build installed over it, and running that
/// is what installing asked for.
pub fn current_exe() -> io::Result<PathBuf> {
    std::env::current_exe().map(installed)
}

fn installed(exe: PathBuf) -> PathBuf {
    match exe.to_str().and_then(|text| text.strip_suffix(" (deleted)")) {
        Some(path) if cfg!(target_os = "linux") => PathBuf::from(path),
        _ => exe,
    }
}

/// Makes a rename into `dir` durable, as a directory's fsync does on Unix.
/// Windows can't open a directory as a file, and NTFS journals renames
/// itself, so there it does nothing.
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    if cfg!(windows) { Ok(()) } else { fs::File::open(dir)?.sync_all() }
}

/// Whether the file can be run as it is. Windows decides by extension, not
/// by a bit on the file, so nothing on disk says so there.
pub fn is_executable(metadata: &fs::Metadata) -> bool {
    imp::is_executable(metadata)
}

/// What a file's `stat` says beyond its size and modification time: the
/// change time, the file's number on its volume and its mode, which git's
/// index also compares, as a file replaced by another of the same size and
/// time keeps neither. Zero where the platform doesn't say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FileStat {
    pub size: u64,
    pub mtime_ns: i64,
    pub ctime_ns: i64,
    pub ino: u64,
    pub mode: u32,
}

impl FileStat {
    pub fn of(metadata: &fs::Metadata) -> Self {
        let mtime_ns = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |duration| i64::try_from(duration.as_nanos()).unwrap_or(i64::MAX));
        let (ctime_ns, ino, mode) = imp::stat_extra(metadata);
        Self { size: metadata.len(), mtime_ns, ctime_ns, ino, mode }
    }

    /// Whether the file it was taken of could be run, as [`is_executable`]
    /// says of its metadata.
    pub fn is_executable(&self) -> bool {
        imp::mode_is_executable(self.mode)
    }
}

/// Lets the owner run `path`, and everyone who can read it.
pub fn make_executable(path: &Path) -> io::Result<()> {
    imp::make_executable(path)
}

/// Starts `command` so it outlives this process and whatever started it:
/// its own process group, and on Windows out of this console and job. On
/// Windows it inherits no handles, so its stdio is not `command`'s.
pub fn spawn_detached(command: &mut std::process::Command) -> io::Result<()> {
    imp::spawn_detached(command)
}

/// Puts the process `command` starts in its own group, so `kill_tree` stops
/// what it starts too.
pub fn own_group(command: &mut tokio::process::Command) {
    imp::own_group(command);
}

/// [`own_group`] for a process started without tokio.
pub fn own_group_std(command: &mut std::process::Command) {
    imp::own_group_std(command);
}

/// [`own_group_std`], and on Unix a session of its own too, with no
/// controlling terminal: an interactive shell in a background group of a
/// terminal's session is stopped when it takes the terminal.
pub fn own_session_std(command: &mut std::process::Command) {
    imp::own_session_std(command);
}

/// Stops the process `pid` started with `own_group`, and everything it
/// started.
pub fn kill_tree(pid: u32) {
    imp::kill_tree(pid);
}

/// A process running on this machine, as [`processes`] lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    pub parent: Option<u32>,
    /// Its program and arguments, where the system lets this user read them.
    pub command: Vec<String>,
    /// When it started, in seconds since the epoch.
    pub started: u64,
}

/// The processes running on this machine.
pub fn processes() -> io::Result<Vec<Process>> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let mut system = System::new().map_err(io::Error::other)?;
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always));
    let listed = system
        .processes()
        .values()
        // Linux lists each thread of a process too.
        .filter(|process| process.thread_kind().is_none())
        .map(|process| Process {
            pid: process.pid().as_u32(),
            parent: process.parent().map(sysinfo::Pid::as_u32),
            command: process.cmd().iter().map(|part| part.to_string_lossy().into_owned()).collect(),
            started: process.start_time(),
        })
        .collect();
    Ok(listed)
}

/// Where `program` is, given directly or found on `path`, as the system
/// would run it: on Windows that tries `PATHEXT`'s extensions too.
pub fn find_program(program: &str, path: &OsStr) -> Option<PathBuf> {
    if program.is_empty() {
        return None;
    }
    let cwd = std::env::current_dir().ok()?;
    which::which_in(program, Some(path), cwd).ok()
}

/// The `PATH` to look for programs on: this process's, and on Windows the
/// directories the machine's and the user's `Path` list that it lacks.
/// Windows gives a process the environment of the one that started it, and
/// the daemon passes its own on when it restarts, so a program installed
/// since the person signed in would otherwise stay unseen until they sign
/// in again.
pub fn program_path() -> std::ffi::OsString {
    with_dirs(&std::env::var_os("PATH").unwrap_or_default(), imp::configured_path_dirs())
}

/// `path`, and after it those of `dirs` it lacks.
fn with_dirs(path: &OsStr, dirs: Vec<PathBuf>) -> std::ffi::OsString {
    let key = |dir: &Path| {
        let text = dir.to_string_lossy();
        program_key(text.trim_end_matches(['/', std::path::MAIN_SEPARATOR]))
    };
    let mut seen: std::collections::HashSet<String> = std::env::split_paths(path).map(|dir| key(&dir)).collect();
    let added: Vec<PathBuf> = dirs.into_iter().filter(|dir| seen.insert(key(dir))).collect();
    if added.is_empty() {
        return path.to_owned();
    }
    std::env::join_paths(std::env::split_paths(path).filter(|dir| !dir.as_os_str().is_empty()).chain(added))
        .unwrap_or_else(|_| path.to_owned())
}

/// What's on a `PATH`, each directory listed once, for asking about many
/// programs: [`find_program`] looks in every directory for each one, which
/// is slow where a directory is, such as a Windows drive seen from WSL.
pub struct Programs {
    path: std::ffi::OsString,
    names: std::collections::HashSet<String>,
}

impl Programs {
    pub fn on(path: &OsStr) -> Self {
        let names = std::env::split_paths(path)
            .filter_map(|dir| fs::read_dir(dir).ok())
            .flatten()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .flat_map(|name| {
                let bare = imp::without_run_extension(&name).map(program_key);
                std::iter::once(program_key(&name)).chain(bare)
            })
            .collect();
        Self { path: path.to_owned(), names }
    }

    /// As [`find_program`], with a name on no listed directory refused at once.
    pub fn find(&self, program: &str) -> Option<PathBuf> {
        let named = !program.contains(['/', std::path::MAIN_SEPARATOR]);
        if named && !self.names.contains(&program_key(program)) {
            return None;
        }
        find_program(program, &self.path)
    }
}

/// A program's name as the system compares it: Windows ignores case.
fn program_key(name: &str) -> String {
    if cfg!(windows) { name.to_ascii_lowercase() } else { name.to_owned() }
}

/// Ends the process `pid` at once, as `kill -KILL` does.
pub fn kill(pid: u32) -> io::Result<()> {
    imp::kill(pid)
}

/// Stops every thread of the process `pid` until [`resume`], as `kill -STOP`
/// does. On Windows the calling thread holds the process as its debugger,
/// so `resume` must come from the same thread.
pub fn suspend(pid: u32) -> io::Result<()> {
    imp::suspend(pid)
}

pub fn resume(pid: u32) -> io::Result<()> {
    imp::resume(pid)
}

/// `cp`'s flags for copying a tree with its links, modes and times, sharing
/// blocks where the file system can. macOS' BSD `cp` has no `--reflink`.
pub const COPY_TREE: &[&str] = if cfg!(target_os = "macos") { &["-a"] } else { &["-a", "--reflink=auto"] };

/// Makes `link` point at `target`. Where Windows refuses a symlink without
/// Developer Mode, a directory gets a junction and a file a copy.
pub fn link(target: &Path, link: &Path) -> io::Result<()> {
    imp::link(target, link)
}

/// Removes a link [`link`] made, leaving what it points at.
pub fn unlink(link: &Path) -> io::Result<()> {
    imp::unlink(link)
}

/// The user's home: `$HOME`, else on Windows `%USERPROFILE%`, where the
/// agents keep `.claude`, `.codex` and the rest.
pub fn home_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|home| !home.is_empty());
    let home = if cfg!(windows) { home.or_else(|| std::env::var_os("USERPROFILE")) } else { home };
    home.filter(|home| !home.is_empty()).map(PathBuf::from)
}

/// Where Silt keeps its data: `$SILT_HOME`, else `$XDG_DATA_HOME/silt`, else
/// `~/.local/share/silt`; on Windows `%LOCALAPPDATA%\silt\data`, which
/// doesn't roam, as the store and blobs are too big to. Not
/// `%LOCALAPPDATA%\silt` itself: the desktop app's installer puts the app
/// there, as Windows doesn't tell `Silt` from `silt`.
pub fn data_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("SILT_HOME") {
        return PathBuf::from(home);
    }
    if cfg!(windows)
        && let Some(local) = std::env::var_os("LOCALAPPDATA")
    {
        return PathBuf::from(local).join("silt").join("data");
    }
    if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
        return PathBuf::from(data).join("silt");
    }
    let home = home_dir().unwrap_or_else(|| PathBuf::from("."));
    home.join(".local").join("share").join("silt")
}

/// The machine's memory in bytes, which a CPU-only model runs in.
/// This machine's name on its network, as the OS gives it.
pub fn host_name() -> Option<String> {
    sysinfo::System::host_name().ok().map(|name| name.trim().to_owned()).filter(|name| !name.is_empty())
}

pub fn total_memory() -> io::Result<u64> {
    let mut system = sysinfo::System::new().map_err(io::Error::other)?;
    system.refresh_memory();
    Ok(system.total_memory())
}

/// Whether this process runs as the superuser.
pub fn is_root() -> bool {
    imp::is_root()
}

/// Whether file events can't be relied on under `root`, so it must be
/// polled: network shares everywhere, and on Linux 9p (WSL's `/mnt/c`) and
/// FUSE too (docs/research/probes.md).
pub fn needs_polling(root: &Path) -> bool {
    imp::needs_polling(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_replaced_since_it_started_runs_again_from_where_it_was_installed() {
        let replaced = installed(PathBuf::from("/home/me/.cargo/bin/silt (deleted)"));
        let expected = if cfg!(target_os = "linux") { "/home/me/.cargo/bin/silt" } else { "/home/me/.cargo/bin/silt (deleted)" };
        assert_eq!(replaced, PathBuf::from(expected));
        assert_eq!(installed(PathBuf::from("/usr/bin/silt")), PathBuf::from("/usr/bin/silt"));
    }

    #[test]
    fn a_stat_says_a_file_could_run_as_its_metadata_does() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("script");
        fs::write(&path, "echo\n").expect("writes");
        let mut read_only = fs::metadata(&path).expect("stats").permissions();
        read_only.set_readonly(true);
        fs::set_permissions(&path, read_only).expect("sets");
        let metadata = fs::metadata(&path).expect("stats");
        assert!(!FileStat::of(&metadata).is_executable(), "read-only isn't runnable, Windows' attributes included");
        let mut writable = metadata.permissions();
        #[expect(clippy::permissions_set_readonly_false, reason = "the temp dir has to be removable")]
        writable.set_readonly(false);
        fs::set_permissions(&path, writable).expect("sets");
        make_executable(&path).expect("makes executable");
        let metadata = fs::metadata(&path).expect("stats");
        assert_eq!(FileStat::of(&metadata).is_executable(), is_executable(&metadata));
        assert_eq!(is_executable(&metadata), cfg!(unix));
    }

    #[test]
    fn a_path_gains_only_the_directories_it_lacks() {
        let path = std::env::join_paths(["/usr/bin", "/opt/tools/"]).expect("joins");
        let dirs = ["/opt/tools", "/home/me/.local/bin", "/home/me/.local/bin"].map(PathBuf::from).to_vec();
        let found: Vec<PathBuf> = std::env::split_paths(&with_dirs(&path, dirs)).collect();
        assert_eq!(found, ["/usr/bin", "/opt/tools/", "/home/me/.local/bin"].map(PathBuf::from));
        assert_eq!(with_dirs(&path, vec![PathBuf::from("/usr/bin")]), path, "unchanged when nothing is new");
    }

    #[test]
    fn processes_name_their_parent_and_command() {
        let listed = processes().expect("lists processes");
        let me = listed.iter().find(|process| process.pid == std::process::id()).expect("this process is listed");
        assert!(me.parent.is_some());
        #[cfg(unix)]
        assert_eq!(me.parent, Some(std::os::unix::process::parent_id()));
        assert!(me.command.first().is_some_and(|program| program.contains("silt_os")), "{:?}", me.command);
    }

    #[test]
    fn programs_are_found_on_the_path_given_and_directly() {
        let bin = tempfile::tempdir().expect("tempdir");
        let program = bin.path().join(if cfg!(windows) { "tool.exe" } else { "tool" });
        fs::write(&program, "#!/bin/sh\n").expect("write");
        make_executable(&program).expect("chmod");
        let found = find_program("tool", bin.path().as_os_str()).expect("found on the path");
        assert_eq!(found.file_stem(), Some(OsStr::new("tool")));
        assert!(find_program(&program.to_string_lossy(), OsStr::new("")).is_some(), "by its path");
        assert!(find_program("not-here", bin.path().as_os_str()).is_none());
        assert!(find_program("", bin.path().as_os_str()).is_none());
    }

    #[test]
    fn verbatim_paths_are_written_plainly_when_they_can_be() {
        let plain = |text: &str| simplified(PathBuf::from(text)).to_string_lossy().into_owned();
        assert_eq!(plain(r"\\?\C:\Users\me\repo"), r"C:\Users\me\repo");
        assert_eq!(plain(r"\\?\UNC\wsl.localhost\Ubuntu\home"), r"\\wsl.localhost\Ubuntu\home");
        assert_eq!(plain(r"\\?\C:\a\aux"), r"\\?\C:\a\aux", "a device name needs the verbatim form");
        assert_eq!(plain(r"\\?\C:\a\trailing."), r"\\?\C:\a\trailing.");
        assert_eq!(plain(&format!(r"\\?\C:\{}", "x".repeat(300))), format!(r"\\?\C:\{}", "x".repeat(300)));
        assert_eq!(plain("/home/me/repo"), "/home/me/repo");
        assert_eq!(plain(r"C:\already"), r"C:\already");
    }

    #[test]
    fn private_files_replace_what_was_there() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("token");
        write_private(&path, b"first, and longer").expect("writes");
        write_private(&path, b"second").expect("replaces");
        assert_eq!(fs::read(&path).expect("reads"), b"second");
    }

    #[test]
    fn links_reach_their_targets() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("skills");
        fs::create_dir(&target).expect("mkdir");
        fs::write(target.join("SKILL.md"), "hi").expect("write");
        link(&target, &dir.path().join("linked")).expect("links");
        assert_eq!(fs::read_to_string(dir.path().join("linked").join("SKILL.md")).expect("reads"), "hi");
        link(&target.join("SKILL.md"), &dir.path().join("file")).expect("links a file");
        assert_eq!(fs::read_to_string(dir.path().join("file")).expect("reads"), "hi");
    }

    #[test]
    fn private_directories_are_made_and_traps_refused() {
        let root = tempfile::tempdir().expect("tempdir");
        let made = root.path().join("silt");
        make_private_dir(&made).expect("makes");
        assert!(made.is_dir());
        make_private_dir(&made).expect("again");
        let file = root.path().join("file");
        fs::write(&file, "").expect("write");
        assert!(make_private_dir(&file).is_err(), "a file is not a directory");
    }
}
