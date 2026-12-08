//! Recording survives the daemon (ADR 0018): killed or stopped while a tool
//! runs, a session still keeps every turn mark and credits each edit to
//! its tool, and sessions of one family left without a daemon record side
//! by side.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Output, Stdio};
use std::time::{Duration, Instant};

use common::{Machine, Server, eventually, origin, thread_of};

struct World {
    laptop: Machine,
    _server: Server,
    root: tempfile::TempDir,
}

fn world() -> World {
    let root = common::temp_root("silt-faults");
    let origin = origin(root.path());
    let server = Server::start(&root.path().join("server"));
    let laptop = Machine::new(root.path(), "laptop", &origin, &server);
    laptop.silt(&["daemon", "start"]);
    World { laptop, _server: server, root }
}

/// Runs `silt args` until the agent is inside its tool, at `marker`.
fn in_tool(machine: &Machine, args: &[&str], marker: &Path, envs: &[(&str, &str)]) -> Child {
    let marker_env = marker.to_string_lossy().into_owned();
    let mut envs = envs.to_vec();
    envs.push(("FAKE_IN_TOOL", &marker_env));
    let child = machine.command(args, &envs).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().expect("starts");
    assert!(eventually(|| marker.exists()), "the agent reaches its tool");
    child
}

fn let_go(marker: &Path) {
    fs::write(PathBuf::from(format!("{}.go", marker.display())), "").expect("let the agent go");
}

fn finished(child: Child) -> Output {
    let output = child.wait_with_output().expect("waits");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(!stderr.contains("could not"), "everything was recorded: {stderr}");
    output
}

/// The machine's daemon process: the one serving its socket or pipe.
fn daemon_pid(machine: &Machine) -> u32 {
    common::daemon_serving(&machine.stdout(&["daemon", "status"]))
}

fn kill_daemon(machine: &Machine) {
    silt_os::kill(daemon_pid(machine)).expect("kills");
    assert!(eventually(|| machine.stdout(&["daemon", "status"]).trim() == "not running"));
}

/// Whether every thread of `pid` has stopped. A stop is sent to one thread,
/// which stops the others once it runs: on a busy machine the rest go on
/// for a while after `suspend` returns, and may take the capture lock.
#[cfg(target_os = "linux")]
fn stopped(pid: u32) -> bool {
    fs::read_dir(format!("/proc/{pid}/task")).expect("lists threads").flatten().all(|task| {
        let stat = fs::read_to_string(task.path().join("stat")).unwrap_or_default();
        stat.rsplit_once(')').is_some_and(|(_, rest)| rest.trim_start().starts_with('T'))
    })
}

/// Taken as stopped once `suspend` returns, where threads can't be read as on Linux.
#[cfg(not(target_os = "linux"))]
fn stopped(_pid: u32) -> bool {
    true
}

/// Whether anyone holds a lock writers take turns through right now: the
/// capture lock, or the one a daemon's files' side takes for its turns
/// (ADR 0169).
fn capture_lock_free(machine: &Machine) -> bool {
    ["capture.lock", "files.lock"].iter().all(|name| {
        let file =
            fs::OpenOptions::new().create(true).truncate(false).write(true).open(machine.silt_home.join(name)).expect("opens");
        let free = file.try_lock().is_ok();
        let _ = file.unlock();
        free
    })
}

/// One tool call made the session's only edit, and the turn finished.
fn recorded_once(machine: &Machine, thread: &str, line: &str) {
    let show = machine.stdout(&["show", thread]);
    assert_eq!(show.matches("    ✎ src/main.rs +").count(), 1, "the edit is credited to its tool, once: {show}");
    assert!(!show.contains("outside tool calls"), "{show}");
    let turn = machine.stdout(&["diff", thread, "--turn", "1"]);
    assert!(turn.contains(&format!("+{line}")), "{turn}");
}

#[test]
fn a_daemon_killed_while_a_tool_runs_loses_nothing() {
    let world = world();
    let laptop = &world.laptop;
    let marker = world.root.path().join("in-tool");
    let agent = in_tool(laptop, &["claude"], &marker, &[]);
    kill_daemon(laptop);
    let_go(&marker);
    finished(agent);

    let thread = thread_of(laptop);
    recorded_once(laptop, &thread, "fn farewell() {}");
    assert!(laptop.stdout(&["show", &thread]).contains("Done: farewell added."));
}

#[test]
fn a_daemon_stopped_while_a_tool_runs_loses_nothing() {
    let world = world();
    let laptop = &world.laptop;
    let marker = world.root.path().join("in-tool");
    let agent = in_tool(laptop, &["claude"], &marker, &[]);
    // Stopped between two of its turns at writing: one stopped while it
    // writes holds everyone up, which no capture survives.
    let pid = daemon_pid(laptop);
    loop {
        silt_os::suspend(pid).expect("stops");
        assert!(eventually(|| stopped(pid)), "the daemon stops");
        if capture_lock_free(laptop) {
            break;
        }
        silt_os::resume(pid).expect("goes on");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let_go(&marker);
    let finished = finished(agent);
    silt_os::resume(pid).expect("goes on");
    assert!(!String::from_utf8_lossy(&finished.stderr).contains("error"));

    let thread = thread_of(laptop);
    recorded_once(laptop, &thread, "fn farewell() {}");
    let show = laptop.stdout(&["show", &thread]);
    assert_eq!(show.matches("Done: farewell added.").count(), 1, "{show}");
}

#[test]
fn a_hook_kept_waiting_too_long_is_recorded_by_the_next_one() {
    let world = world();
    let laptop = &world.laptop;
    laptop.silt(&["daemon", "stop"]);
    let marker = world.root.path().join("in-tool");
    let agent = in_tool(laptop, &["claude"], &marker, &[("SILT_DAEMONLESS_CAPTURE", "1")]);
    let holder = fs::OpenOptions::new().write(true).open(laptop.silt_home.join("capture.lock")).expect("opens");
    holder.lock().expect("holds the capture lock, as a stopped writer would");
    let_go(&marker);
    let spooled = laptop.silt_home.join("spooled-hooks");
    assert!(
        eventually(|| fs::read_dir(&spooled).is_ok_and(|mut entries| entries.next().is_some())),
        "the hook that waited too long left itself for later"
    );
    holder.unlock().expect("lets go");
    let finished = agent.wait_with_output().expect("waits");
    let stderr = String::from_utf8_lossy(&finished.stderr);
    assert!(finished.status.success() && stderr.contains("recorded once it lets go"), "{stderr}");

    let thread = thread_of(laptop);
    recorded_once(laptop, &thread, "fn farewell() {}");
    assert!(fs::read_dir(&spooled).expect("lists").next().is_none(), "nothing is left");
}

/// A daemon that starts while a tool is open finds what the tool wrote so
/// far as it looks its checkouts over: that's the tool's, as its session
/// says, not the person's.
#[test]
fn an_edit_a_starting_daemon_finds_while_its_tool_is_open_is_the_tools() {
    let world = world();
    let laptop = &world.laptop;
    laptop.silt(&["claude"]);
    let thread = thread_of(laptop);
    let edited = world.root.path().join("edited");
    let edited_env = edited.to_string_lossy().into_owned();
    let agent = laptop
        .command(&["fork", &thread], &[("FAKE_SAY", "Fork here"), ("FAKE_LINE", "fn forked() {}"), ("FAKE_EDITED", &edited_env)])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("starts");
    assert!(eventually(|| edited.exists()), "the agent's tool writes its line");
    kill_daemon(laptop);
    laptop.silt(&["daemon", "start"]);
    let fork = || {
        let log = laptop.stdout(&["log"]);
        log.lines().find(|line| line.contains("fork of")).and_then(|line| line.split_whitespace().next()).map(str::to_owned)
    };
    assert!(
        eventually(|| fork().is_some_and(|fork| laptop.stdout(&["diff", &fork]).contains("+fn forked() {}"))),
        "the daemon records what it finds in the fork's checkout as it starts"
    );
    let_go(&edited);
    finished(agent);
    let fork = fork().expect("listed above");
    let show = laptop.stdout(&["show", &fork]);
    assert!(!show.contains("outside tool calls"), "{show}");
    let diff = laptop.stdout(&["diff", &fork]);
    assert_eq!(diff.matches("+fn forked() {}").count(), 1, "recorded once: {diff}");
}

#[test]
fn two_sessions_of_one_family_record_side_by_side_without_a_daemon() {
    let world = world();
    let laptop = &world.laptop;
    laptop.silt(&["claude"]);
    let thread = thread_of(laptop);
    let forks: Vec<(PathBuf, Child)> = ["one", "two"]
        .iter()
        .map(|name| {
            let marker = world.root.path().join(format!("in-tool-{name}"));
            let (say, line) = (format!("Fork {name} here"), format!("fn {name}() {{}}"));
            let agent = in_tool(laptop, &["fork", &thread], &marker, &[("FAKE_SAY", &say), ("FAKE_LINE", &line)]);
            (marker, agent)
        })
        .collect();
    kill_daemon(laptop);
    for (marker, _) in &forks {
        let_go(marker);
    }
    let forked: Vec<String> = forks
        .into_iter()
        .map(|(_, agent)| {
            let stderr = String::from_utf8_lossy(&finished(agent).stderr).into_owned();
            let line = stderr.lines().find(|line| line.contains(" as thread ")).expect("names the fork").to_owned();
            line.split(" as thread ").nth(1).and_then(|rest| rest.split(',').next()).expect("fork id").to_owned()
        })
        .collect();

    for (fork, (name, other)) in forked.iter().zip([("one", "two"), ("two", "one")]) {
        let show = laptop.stdout(&["show", fork]);
        assert!(show.contains(&format!("> Fork {name} here")), "{show}");
        recorded_once_after_fork(laptop, fork, name, other);
    }
}

/// The fork's own turn made its edit, credited to its tool.
fn recorded_once_after_fork(machine: &Machine, fork: &str, name: &str, other: &str) {
    let show = machine.stdout(&["show", fork]);
    assert!(!show.contains("outside tool calls"), "{show}");
    let own = machine.stdout(&["diff", fork]);
    assert!(own.contains(&format!("+fn {name}() {{}}")) && !own.contains(&format!("fn {other}()")), "{own}");
}

/// `silt` run from `exe`, as `machine` runs it.
fn silt_from(machine: &Machine, exe: &Path, args: &[&str]) -> Output {
    command_from(machine, exe, args, &[]).output().expect("silt runs")
}

fn command_from(machine: &Machine, exe: &Path, args: &[&str], envs: &[(&str, &str)]) -> std::process::Command {
    let mut command = std::process::Command::new(exe);
    let like = machine.command(&[], envs);
    for (key, value) in like.get_envs() {
        match value {
            Some(value) => command.env(key, value),
            None => command.env_remove(key),
        };
    }
    command.args(args).current_dir(&machine.repo);
    command
}

/// Copies this build to `bin`, as installing Silt there does. Again, the
/// old one is moved aside first, as a running program can't be written over.
fn install(bin: &Path) -> PathBuf {
    fs::create_dir_all(bin).expect("mkdir");
    let installed = bin.join(Path::new(env!("CARGO_BIN_EXE_silt")).file_name().expect("a file name"));
    if installed.exists() {
        // Windows refuses to move a file another process holds for a moment,
        // as a virus scanner does one just written.
        let deadline = Instant::now() + Duration::from_secs(10);
        while let Err(error) = fs::rename(&installed, bin.join("silt.old")) {
            assert!(Instant::now() < deadline, "moves the old one aside: {error}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    fs::write(&installed, fs::read(env!("CARGO_BIN_EXE_silt")).expect("reads silt")).expect("installs");
    silt_os::make_executable(&installed).expect("executable");
    installed
}

/// A session its wrapper records carries on through the restart: the
/// wrapper records it meanwhile and hands it to the new daemon.
#[test]
fn installing_restarts_the_daemon_under_a_session_it_records() {
    let world = world();
    let laptop = &world.laptop;
    laptop.silt(&["daemon", "stop"]);
    let bin = world.root.path().join("bin");
    let installed = install(&bin);
    assert!(silt_from(laptop, &installed, &["daemon", "start"]).status.success());
    let marker = world.root.path().join("in-tool");
    let marker_env = marker.to_string_lossy().into_owned();
    let agent = command_from(laptop, &installed, &["claude"], &[("FAKE_IN_TOOL", &marker_env)])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("starts");
    assert!(eventually(|| marker.exists()), "the agent reaches its tool");
    let before = daemon_pid(laptop);

    install(&bin);
    let restarted = silt_from(laptop, &installed, &["log"]);
    assert!(
        String::from_utf8_lossy(&restarted.stderr).contains("restarted the daemon"),
        "{}",
        String::from_utf8_lossy(&restarted.stderr)
    );
    assert_ne!(daemon_pid(laptop), before, "a new daemon runs");
    let_go(&marker);
    finished(agent);

    let thread = thread_of(laptop);
    recorded_once(laptop, &thread, "fn farewell() {}");
    assert_eq!(laptop.stdout(&["show", &thread]).matches("Done: farewell added.").count(), 1);
}

#[test]
fn a_daemon_whose_program_was_replaced_is_restarted_on_the_new_one() {
    let world = world();
    let laptop = &world.laptop;
    laptop.silt(&["daemon", "stop"]);
    let bin = world.root.path().join("bin");
    let installed = install(&bin);
    assert!(silt_from(laptop, &installed, &["log"]).status.success());
    let before = daemon_pid(laptop);

    // Another build beside it leaves it be.
    let other = laptop.run(&["log"]);
    assert!(String::from_utf8_lossy(&other.stderr).is_empty(), "{}", String::from_utf8_lossy(&other.stderr));

    install(&bin);
    let elsewhere = laptop.run(&["log"]);
    assert!(
        String::from_utf8_lossy(&elsewhere.stderr).contains("`silt daemon stop` restarts it"),
        "another build only says so: {}",
        String::from_utf8_lossy(&elsewhere.stderr)
    );
    assert_eq!(daemon_pid(laptop), before);

    let restarted = silt_from(laptop, &installed, &["log"]);
    assert!(restarted.status.success(), "{}", String::from_utf8_lossy(&restarted.stderr));
    assert!(
        String::from_utf8_lossy(&restarted.stderr).contains("restarted the daemon"),
        "{}",
        String::from_utf8_lossy(&restarted.stderr)
    );
    assert_ne!(daemon_pid(laptop), before, "a new daemon runs");
    let again = silt_from(laptop, &installed, &["log"]);
    assert!(String::from_utf8_lossy(&again.stderr).is_empty(), "once: {}", String::from_utf8_lossy(&again.stderr));
}

/// An agent the web UI started keeps the replaced daemon until its turn
/// ends, which stopping the daemon would cut short; then it restarts on the
/// new build by itself.
#[test]
fn a_replaced_daemon_restarts_once_no_agent_works_in_it() {
    let world = world();
    let laptop = &world.laptop;
    laptop.silt(&["daemon", "stop"]);
    let fake = laptop.fake.with_file_name(format!("silt-fake-agent{}", std::env::consts::EXE_SUFFIX));
    let agents = serde_json::json!([{"id": "v1", "name": "Fake v1", "command": fake}]);
    fs::write(laptop.silt_home.join("agents.json"), agents.to_string()).expect("write agents.json");
    let bin = world.root.path().join("bin");
    let installed = install(&bin);
    assert!(silt_from(laptop, &installed, &["daemon", "start"]).status.success());
    let started = laptop.web(
        "POST",
        "/api/agents/start",
        Some(serde_json::json!({"clone": laptop.repo, "agent": "v1", "prompt": "add acp", "preset": "ask_for_everything"})),
    );
    let thread = started.as_str().map(str::to_owned).unwrap_or_else(|| started["thread"].as_str().expect("thread").to_owned());
    let live = || laptop.web("GET", &format!("/api/threads/{thread}/live"), None);
    assert!(eventually(|| live()["agent"]["state"] == "awaiting_permission"), "the agent asks: {}", live());
    let before = daemon_pid(laptop);

    install(&bin);
    let asked = silt_from(laptop, &installed, &["daemon", "restart", "--if-replaced"]);
    assert!(asked.status.success(), "{}", String::from_utf8_lossy(&asked.stderr));
    assert!(
        String::from_utf8_lossy(&asked.stdout).contains("restarts once no agent works in it"),
        "{}",
        String::from_utf8_lossy(&asked.stdout)
    );
    std::thread::sleep(std::time::Duration::from_secs(1));
    assert_eq!(daemon_pid(laptop), before, "the agent's turn goes on");

    let permission = live()["agent"]["permissions"][0]["id"].clone();
    laptop.web(
        "POST",
        &format!("/api/threads/{thread}/agent/answer"),
        Some(serde_json::json!({"id": permission, "option": "allow"})),
    );
    assert!(eventually(|| daemon_pid(laptop) != before), "a new daemon runs once the turn ended");
    // Its process is there before it answers, which a busy machine shows.
    assert!(eventually(|| laptop.stdout(&["daemon", "status"]).trim().starts_with("running")), "and answers");
    let again = silt_from(laptop, &installed, &["daemon", "restart", "--if-replaced"]);
    assert_eq!(String::from_utf8_lossy(&again.stdout).trim(), "the daemon runs the build installed");
    assert!(laptop.stdout(&["show", &thread]).contains("Done: add acp"), "the turn was recorded");
}
