//! Real processes for multi-machine tests: a Silt server, and machines
//! with their own Silt and Claude Code homes, a clone and a scripted
//! stand-ins for the agent CLIs, `silt-fake-agent`'s programs, which run everywhere.
#![allow(dead_code, reason = "each test file uses part of the harness")]

use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

/// The process serving the daemon's socket or pipe that `silt daemon
/// status` names, from its output.
pub fn daemon_serving(status: &str) -> u32 {
    let socket = status.trim().strip_prefix("running (").and_then(|rest| rest.strip_suffix(')')).expect("the daemon runs");
    serving(Path::new(socket))
}

#[cfg(unix)]
fn serving(socket: &Path) -> u32 {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_io().build().expect("a runtime");
    let peer = runtime.block_on(tokio::net::UnixStream::connect(socket)).expect("connects to the daemon");
    let pid = peer.peer_cred().expect("its credentials").pid().expect("its pid");
    u32::try_from(pid).expect("a pid")
}

#[cfg(windows)]
fn serving(pipe: &Path) -> u32 {
    silt_os::pipe::server_pid(pipe).expect("the pipe's server")
}

/// The stand-in for an agent CLI, `silt-fake-<agent>`, built beside `silt`
/// by `cargo build` or `cargo test` of the workspace.
pub fn fake_agent(agent: &str) -> PathBuf {
    let silt = Path::new(env!("CARGO_BIN_EXE_silt"));
    let fake = silt.with_file_name(format!("silt-fake-{agent}{}", std::env::consts::EXE_SUFFIX));
    assert!(fake.is_file(), "{} isn't built; run `cargo build -p silt-fake-agent`", fake.display());
    fake
}

pub fn fake_claude() -> PathBuf {
    fake_agent("claude")
}

/// `path` with links resolved, as a shell's `pwd` names it: on Windows
/// without the `\\?\` prefix `canonicalize` adds, which agents never see.
pub fn canonical(path: &Path) -> PathBuf {
    silt_os::canonicalize(path).expect("canonical")
}

/// A directory for one test's machines: under `TMPDIR` on Unix when its path
/// is short enough for the daemons' sockets beneath it, else under `/tmp`;
/// elsewhere where the system says.
pub fn temp_root(prefix: &str) -> tempfile::TempDir {
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix);
    if cfg!(unix) { builder.tempdir_in(short_temp_dir()) } else { builder.tempdir() }.expect("temp dir")
}

/// The system's temporary directory when its path leaves room for a
/// machine's socket under it, else `/tmp`.
fn short_temp_dir() -> PathBuf {
    let temp = std::env::temp_dir();
    if temp.as_os_str().len() <= 40 { temp } else { PathBuf::from("/tmp") }
}

pub const WAIT: Duration = Duration::from_secs(30);

/// Whether `check` holds within [`WAIT`]. A check that panics, as a command
/// that fails while the daemon catches up does, counts as not yet.
pub fn eventually(mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(&mut check)).unwrap_or(false) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

/// Runs a script a test just wrote. Another test forking while it was being
/// written can hold it open for a moment, which fails the exec.
pub fn output_once_released(command: &mut Command) -> Output {
    (0..50)
        .find_map(|_| match command.output() {
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(Duration::from_millis(20));
                None
            }
            other => Some(other),
        })
        .expect("the script was released")
        .expect("the script runs")
}

pub fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git runs");
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).into_owned()
}

pub fn silt_command() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_silt"));
    command.env_remove("SILT_HOME").env_remove("CLAUDE_CONFIG_DIR");
    command
}

pub struct Server {
    pub data: PathBuf,
    pub url: String,
    listen: String,
    child: Option<Child>,
}

impl Server {
    /// A server on a free port. The port is free when picked but could be
    /// taken before the server binds it, so a server that can't listen is
    /// started again on another.
    pub fn start(data: &Path) -> Self {
        for _ in 0..5 {
            let port = TcpListener::bind("127.0.0.1:0").expect("free port").local_addr().expect("address").port();
            let listen = format!("127.0.0.1:{port}");
            let mut server = Self { data: data.to_owned(), url: format!("http://{listen}"), listen, child: None };
            if server.try_run() {
                return server;
            }
        }
        panic!("the server never listened: {}", fs::read_to_string(Self::log_path(data)).unwrap_or_default());
    }

    /// Starts the server again on its port, which a restart keeps.
    pub fn run(&mut self) {
        assert!(self.try_run(), "the server listens: {}", fs::read_to_string(Self::log_path(&self.data)).unwrap_or_default());
    }

    fn log_path(data: &Path) -> PathBuf {
        data.with_extension("log")
    }

    /// Whether the server listens, rather than exiting first. It says so
    /// once it has the port: something else answering there may be another
    /// test's server that took the port first.
    fn try_run(&mut self) -> bool {
        let log_path = Self::log_path(&self.data);
        let before = fs::metadata(&log_path).map_or(0, |log| usize::try_from(log.len()).unwrap_or(usize::MAX));
        let announced = format!("listening on {}", self.listen);
        let log = fs::OpenOptions::new().create(true).append(true).open(&log_path).expect("server log");
        let mut child = silt_command()
            .args(["server", "run", "--listen", &self.listen, "--data"])
            .arg(&self.data)
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .expect("server starts");
        let says_so = || {
            fs::read(&log_path)
                .is_ok_and(|log| log.get(before..).is_some_and(|new| String::from_utf8_lossy(new).contains(&announced)))
        };
        let listens = eventually(|| says_so() || child.try_wait().is_ok_and(|exited| exited.is_some()))
            && child.try_wait().is_ok_and(|exited| exited.is_none());
        if listens {
            self.child = Some(child);
        }
        listens
    }

    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    pub fn pairing_code(&self) -> String {
        self.pairing_code_for("owner")
    }

    pub fn pairing_code_for(&self, user: &str) -> String {
        let output =
            silt_command().args(["server", "pair", "--user", user, "--data"]).arg(&self.data).output().expect("pair runs");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// Runs `silt server <args> --data <this server's data>` on the host.
    pub fn admin(&self, args: &[&str]) -> String {
        let output = silt_command().arg("server").args(args).arg("--data").arg(&self.data).output().expect("silt server runs");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct Machine {
    pub silt_home: PathBuf,
    pub claude_dir: PathBuf,
    pub repo: PathBuf,
    pub fake: PathBuf,
    /// Homes of the other agents and the fakes' logs.
    pub agents: PathBuf,
}

impl Machine {
    pub fn new(root: &Path, name: &str, origin: &Path, server: &Server) -> Self {
        Self::new_for(root, name, "owner", origin, server)
    }

    /// A machine of `user`, with a clone of `origin`, logged in to `server`.
    pub fn new_for(root: &Path, name: &str, user: &str, origin: &Path, server: &Server) -> Self {
        let machine = Self::without_server(root, name, origin);
        let code = server.pairing_code_for(user);
        machine.silt(&["auth", "login", "--server", &server.url, "--code", &code, "--name", name]);
        machine
    }

    /// A machine with a clone of `origin`, signed in to no server.
    pub fn without_server(root: &Path, name: &str, origin: &Path) -> Self {
        let home = root.join(name);
        let silt_home = home.join("silt");
        let claude_dir = home.join("claude");
        fs::create_dir_all(&claude_dir).expect("mkdir");
        // Git for Windows turns `core.autocrlf` on; off, in the clone and in
        // the clones Silt makes, files have the same bytes everywhere and
        // the tests compare them as they are.
        fs::create_dir_all(&home).expect("mkdir");
        fs::write(home.join(".gitconfig"), "[core]\n\tautocrlf = false\n").expect("git config");
        git(root, &["clone", "-q", "-c", "core.autocrlf=false", &origin.to_string_lossy(), &home.join("repo").to_string_lossy()]);
        let fake = fake_claude();
        let agents = home.join("agents");
        for name in ["codex", "qudiks", "gemini", "copilot", "opencode"] {
            fs::create_dir_all(agents.join(name)).expect("mkdir");
        }
        fs::create_dir_all(agents.join("logs")).expect("mkdir");
        Self { silt_home, claude_dir, repo: canonical(&home.join("repo")), fake, agents }
    }

    pub fn run(&self, args: &[&str]) -> Output {
        self.run_with(args, &[])
    }

    pub fn run_with(&self, args: &[&str], envs: &[(&str, &str)]) -> Output {
        self.command(args, envs).output().expect("silt runs")
    }

    /// `silt` with `args` as this machine runs it, to start and watch.
    pub fn command(&self, args: &[&str], envs: &[(&str, &str)]) -> Command {
        let mut command = silt_command();
        command
            .args(args)
            .current_dir(&self.repo)
            .env("SILT_HOME", &self.silt_home)
            .env("CLAUDE_CONFIG_DIR", &self.claude_dir)
            .env("SILT_CLAUDE_BIN", &self.fake)
            .env("SILT_CODEX_BIN", fake_agent("codex"))
            .env("SILT_QUDIKS_BIN", fake_agent("qudiks"))
            .env("SILT_GEMINI_BIN", fake_agent("gemini"))
            .env("SILT_AGY_BIN", fake_agent("agy"))
            .env("SILT_COPILOT_BIN", fake_agent("copilot"))
            .env("SILT_OPENCODE_BIN", fake_agent("opencode"))
            .env("CODEX_HOME", self.agents.join("codex"))
            .env("QUDIKS_HOME", self.agents.join("qudiks"))
            .env("GEMINI_CLI_HOME", self.agents.join("gemini"))
            .env("COPILOT_HOME", self.agents.join("copilot"))
            .env("FAKE_OPENCODE_DIR", self.agents.join("opencode"))
            .env("FAKE_LOG_DIR", self.agents.join("logs"))
            .env("SILT_LLAMA_SERVER", fake_agent("llama"))
            .env("SILT_LLAMA_FIT_PARAMS", fake_agent("fit-params"))
            .env("FAKE_MODEL_LOG", self.agents.join("logs/model-requests.jsonl"))
            .env("FAKE_MODEL_TOOLS_FILE", self.agents.join("logs/model-tools.json"))
            .env("HOME", self.agents.parent().expect("the machine's home"))
            .envs(envs.iter().copied());
        command
    }

    pub fn silt(&self, args: &[&str]) -> Output {
        self.silt_with(args, &[])
    }

    pub fn silt_with(&self, args: &[&str], envs: &[(&str, &str)]) -> Output {
        let output = self.run_with(args, envs);
        assert!(
            output.status.success(),
            "silt {args:?} failed: {}{}\ndaemon.log:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
            self.daemon_log()
        );
        output
    }

    /// Claude Code's next prompt in the session it last wrote here, as its
    /// `UserPromptSubmit` hook tells Silt: what the person changed in the
    /// clone since the agent finished joins its thread then (ADR 0047).
    pub fn next_turn(&self) {
        let session = fs::read_dir(self.claude_dir.join("projects"))
            .expect("projects")
            .flatten()
            .flat_map(|project| fs::read_dir(project.path()).expect("project").flatten())
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "jsonl"))
            .max_by_key(|path| fs::metadata(path).and_then(|metadata| metadata.modified()).expect("modified"))
            .and_then(|path| Some(path.file_stem()?.to_string_lossy().into_owned()))
            .expect("a session");
        let mut hook = self
            .command(&["hook", "UserPromptSubmit"], &[])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("silt runs");
        let input = format!(r#"{{"session_id":"{session}","hook_event_name":"UserPromptSubmit","prompt":"next"}}"#);
        std::io::Write::write_all(&mut hook.stdin.take().expect("piped"), input.as_bytes()).expect("hook input");
        assert!(hook.wait().expect("hook ran").success(), "{}", self.daemon_log());
    }

    /// The end of this machine's daemon log, to show why a command failed.
    pub fn daemon_log(&self) -> String {
        let log = fs::read_to_string(self.silt_home.join("daemon.log")).unwrap_or_default();
        let lines: Vec<&str> = log.lines().collect();
        lines[lines.len().saturating_sub(40)..].join("\n")
    }

    /// Output of a command that may fail for now, for polling.
    pub fn try_stdout(&self, args: &[&str]) -> String {
        let output = self.run(args);
        if output.status.success() { String::from_utf8_lossy(&output.stdout).into_owned() } else { String::new() }
    }

    pub fn stdout(&self, args: &[&str]) -> String {
        String::from_utf8_lossy(&self.silt(args).stdout).into_owned()
    }

    pub fn log_line(&self, thread: &str) -> Option<String> {
        self.stdout(&["log"]).lines().find(|line| line.starts_with(thread)).map(str::to_owned)
    }

    /// Asks this machine's daemon over HTTP, as the web UI does; panics
    /// unless it answers 200.
    pub fn web(&self, method: &str, path: &str, body: Option<serde_json::Value>) -> serde_json::Value {
        let (status, json) = self.web_answer(method, path, body);
        assert_eq!(status, "200", "{method} {path}: {json}\ndaemon.log:\n{}", self.daemon_log());
        serde_json::from_str(&json).unwrap_or(serde_json::Value::Null)
    }

    /// As [`Machine::web`], the status and body whatever the status.
    pub fn web_answer(&self, method: &str, path: &str, body: Option<serde_json::Value>) -> (String, String) {
        let url = self.stdout(&["open", "--no-browser"]);
        let (base, token) = web_ui(&url);
        let mut command = Command::new("curl");
        command
            .args(["-s", "-w", "\n%{http_code}", "-X", method, "-H", "Content-Type: application/json", "-H"])
            .arg(format!("Authorization: Bearer {token}"));
        if let Some(body) = body {
            command.arg("--data").arg(body.to_string());
        }
        let output = command.arg(format!("{base}{path}")).output().expect("curl runs");
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let (json, status) = text.rsplit_once('\n').expect("a status line");
        (status.to_owned(), json.to_owned())
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        // A test failing under load rarely fails again on its own; what the
        // daemon logged meanwhile is often all that says why.
        if std::thread::panicking() {
            eprintln!("--- {} daemon.log ---\n{}", self.silt_home.display(), self.daemon_log());
        }
        let _ = silt_command().args(["daemon", "stop"]).env("SILT_HOME", &self.silt_home).output();
    }
}

/// An origin with one pushed commit, `main.rs` holding `fn main() {}`.
pub fn origin(root: &Path) -> PathBuf {
    let seed = root.join("seed");
    fs::create_dir_all(seed.join("src")).expect("mkdir");
    git(&seed, &["init", "-q", "-b", "main"]);
    fs::write(seed.join("src/main.rs"), "fn main() {}\n").expect("write");
    git(&seed, &["add", "."]);
    git(&seed, &["commit", "-q", "-m", "init"]);
    let origin = root.join("origin.git");
    git(root, &["clone", "-q", "--bare", &seed.to_string_lossy(), &origin.to_string_lossy()]);
    origin
}

pub fn thread_of(machine: &Machine) -> String {
    machine.stdout(&["log"]).split_whitespace().next().expect("a thread is listed").to_owned()
}

/// The checkout path `silt resume` or `silt fork` reported.
pub fn checkout_from(stderr: &[u8]) -> PathBuf {
    let stderr = String::from_utf8_lossy(stderr);
    let line = stderr
        .lines()
        .find(|line| line.contains("is now here, in ") || line.contains(", in "))
        .expect("the command reports the checkout");
    PathBuf::from(line.rsplit(", in ").next().expect("path").trim_start_matches("is now here, in "))
}

/// The daemon's address and token from `silt open`'s URL, which names the
/// project it ran in when that's a clone.
pub fn web_ui(url: &str) -> (&str, &str) {
    let (page, token) = url.trim().split_once("#token=").expect("a URL with a token");
    (page.split_once("/?").map_or(page.trim_end_matches('/'), |(base, _project)| base), token)
}

/// The deltas of `thread` (its full id) as the browser's replica gets them,
/// each page asked for through `get`.
pub fn replica_deltas(get: impl Fn(&str) -> serde_json::Value, thread: &str) -> Vec<silt_log::Delta> {
    use base64::Engine as _;
    let mut all = Vec::new();
    loop {
        let reply = get(&format!("/api/threads/{thread}/replica?after={}", all.len()));
        let bytes = base64::engine::general_purpose::STANDARD.decode(reply["deltas"].as_str().expect("deltas")).expect("base64");
        let deltas: Vec<silt_log::Delta> = postcard::from_bytes(&bytes).expect("postcard");
        let empty = deltas.is_empty();
        all.extend(deltas);
        if empty || reply["total"].as_u64().is_none_or(|total| all.len() as u64 >= total) {
            return all;
        }
    }
}

/// What the deltas did to the file at `path` of `thread`, in order: its
/// content as created or set, and `text` for each text edit.
/// Paths come from the creates alone, as the edits on a text base can't be
/// applied without it.
pub fn file_ops(deltas: &[silt_log::Delta], thread: silt_types::ThreadId, path: &str) -> Vec<String> {
    use silt_log::Op;
    let mut created = std::collections::HashMap::new();
    for delta in deltas.iter().filter(|delta| delta.thread == thread || matches!(delta.author, silt_log::Author::Import)) {
        if let Op::Create { parent, name, .. } = &delta.op {
            created.insert(silt_crdt::InodeId(delta.span.first()), (*parent, name.clone()));
        }
    }
    let path_of = |mut inode: silt_crdt::InodeId| {
        let mut names = Vec::new();
        loop {
            let (parent, name) = created.get(&inode)?;
            names.push(name.as_str());
            match parent {
                silt_crdt::Parent::Dir(dir) => inode = *dir,
                _ => break,
            }
        }
        names.reverse();
        Some(names.join("/"))
    };
    let Some(inode) = created.keys().copied().filter(|inode| path_of(*inode).as_deref() == Some(path)).max() else {
        return Vec::new();
    };
    deltas
        .iter()
        .filter(|delta| delta.thread == thread)
        .filter_map(|delta| match &delta.op {
            Op::Create { content, .. } if delta.span.first() == inode.0 => Some(format!("{content:?}")),
            Op::SetContent { inode: of, content } if *of == inode => Some(format!("{content:?}")),
            Op::Text { inode: of, .. } if *of == inode => Some("text".to_owned()),
            _ => None,
        })
        .collect()
}

/// Text long enough to be kept as a file of the blob store rather than a
/// row of its database (`silt_store::ROW_MAX`), its lines naming `what`.
pub fn long_text(what: &str) -> String {
    (0..100).map(|line| format!("{what}, line {line:03}, long enough to be a file\n")).collect()
}

/// The hash a text base of `text` is stored under (ADR 0146).
pub fn text_base(text: &str) -> silt_types::BlobHash {
    silt_types::BlobHash(*blake3::hash(text.as_bytes()).as_bytes())
}

/// The blobs kept as rows of `silt_home`'s database (ADR 0152).
fn blob_rows(silt_home: &Path) -> Vec<Vec<u8>> {
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY;
    let Ok(connection) = rusqlite::Connection::open_with_flags(silt_home.join("silt.sqlite"), flags) else {
        return Vec::new();
    };
    let _ = connection.busy_timeout(std::time::Duration::from_secs(10));
    let Ok(mut statement) = connection.prepare("SELECT hash FROM small_blobs") else {
        return Vec::new();
    };
    statement.query_map([], |row| row.get(0)).map(|rows| rows.flatten().collect()).unwrap_or_default()
}

/// Whether the blob store in `silt_home` holds `hash`: as a row, or as a
/// file, raw or compressed.
pub fn holds_blob(silt_home: &Path, hash: silt_types::BlobHash) -> bool {
    let hex = hash.to_string();
    let raw = silt_home.join("blobs").join(&hex[..2]).join(&hex[2..]);
    raw.is_file() || raw.with_extension("zst").is_file() || blob_rows(silt_home).iter().any(|row| row[..] == hash.0)
}

/// How many blobs the blob store in `silt_home` holds, rows and files.
pub fn blob_count(silt_home: &Path) -> usize {
    let rows = blob_rows(silt_home).len();
    let Ok(dirs) = fs::read_dir(silt_home.join("blobs")) else {
        return rows;
    };
    rows + dirs
        .flatten()
        .filter(|dir| dir.file_name().len() == 2)
        .flat_map(|dir| fs::read_dir(dir.path()).into_iter().flatten().flatten())
        .filter(|blob| !blob.file_name().to_string_lossy().starts_with('.'))
        .count()
}

/// The person's browser session on the hosted app, as `curl` keeps it.
pub struct HostedBrowser {
    base: String,
    pub jar: std::path::PathBuf,
}

impl HostedBrowser {
    pub fn sign_in(server: &Server, user: &str, jar: std::path::PathBuf) -> Self {
        use std::io::Write as _;
        let mut passwd = silt_command()
            .args(["server", "user", "passwd", user, "--password-stdin", "--data"])
            .arg(&server.data)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .expect("passwd runs");
        writeln!(passwd.stdin.take().expect("stdin"), "correct horse battery").expect("writes");
        assert!(passwd.wait().expect("waits").success());
        let signed = std::process::Command::new("curl")
            .args(["-s", "-w", "%{http_code}", "-o"])
            .arg(jar.with_extension("page"))
            .arg("-c")
            .arg(&jar)
            .args(["--data-urlencode", &format!("user={user}"), "--data-urlencode", "password=correct horse battery"])
            .args(["--data-urlencode", "next=/app/", &format!("{}/login", server.url)])
            .output()
            .expect("curl runs");
        assert_eq!(String::from_utf8_lossy(&signed.stdout), "303", "signed in");
        Self { base: server.url.clone(), jar }
    }

    pub fn call(&self, method: &str, path: &str, body: Option<serde_json::Value>) -> serde_json::Value {
        let mut curl = std::process::Command::new("curl");
        curl.args(["-s", "-X", method, "-b"]).arg(&self.jar).args(["-H", "x-silt-request: 1"]);
        if let Some(body) = body {
            curl.args(["-H", "content-type: application/json", "--data-binary", &body.to_string()]);
        }
        let output = curl.arg(format!("{}/app/api{path}", self.base)).output().expect("curl runs");
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|_| serde_json::Value::String(String::from_utf8_lossy(&output.stdout).into()))
    }
}
