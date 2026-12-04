//! Computer use (ADR 0161): a thread that adds it, in a workspace whose
//! rules allow it, gives its agent the computer tools, as a server of their
//! own beside Silt's, in their model family's format.

mod common;

use std::fs;
use std::io::Write as _;
use std::process::Stdio;

use common::{Machine, Server, origin};
use serde_json::{Value, json};

fn exchange(machine: &Machine, args: &[&str], calls: &[Value]) -> Vec<Value> {
    let mut server = machine.command(args, &[]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().expect("silt mcp runs");
    {
        let mut stdin = server.stdin.take().expect("stdin");
        for (id, call) in calls.iter().enumerate() {
            let mut call = call.clone();
            call["jsonrpc"] = json!("2.0");
            call["id"] = json!(id);
            writeln!(stdin, "{call}").expect("write");
        }
    }
    let output = server.wait_with_output().expect("mcp exits");
    String::from_utf8_lossy(&output.stdout).lines().map(|line| serde_json::from_str(line).expect("json")).collect()
}

fn servers(machine: &Machine) -> Value {
    let config = fs::read_to_string(machine.claude_dir.join("mcp-config.json")).expect("Claude got its MCP servers");
    serde_json::from_str::<Value>(&config).expect("json")["mcpServers"].clone()
}

fn args(server: &Value) -> Vec<String> {
    server["args"].as_array().into_iter().flatten().filter_map(|arg| arg.as_str().map(str::to_owned)).collect()
}

#[test]
fn a_thread_that_adds_computer_use_gives_its_agent_the_computer_tools() {
    let root = tempfile::tempdir().expect("temp dir");
    let origin = origin(root.path());
    let server = Server::start(&root.path().join("server"));
    let laptop = Machine::new(root.path(), "laptop", &origin, &server);

    let refused = laptop.run_with(&["claude", "--computer"], &[]);
    assert!(!refused.status.success(), "a workspace whose rules keep it off refuses adding it");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("off in Default's rules"), "{refused:?}");

    assert!(laptop.silt(&["workspace", "policy", "Default", "--computer", "virtual"]).status.success());
    laptop.silt(&["claude"]);
    let listed = servers(&laptop);
    assert!(listed["computer"].is_null(), "off in a thread until it's added, whatever the rules allow: {listed}");
    let after = |args: &[String], flag: &str| args.iter().skip_while(|arg| *arg != flag).nth(1).cloned().expect(flag);
    let first = after(&args(&listed["silt"]), "--thread");

    assert!(laptop.silt(&["thread", "computer", &first]).status.success());
    laptop.silt(&["resume", &first]);
    let resumed = servers(&laptop);
    if cfg!(target_os = "linux") {
        assert!(!resumed["computer"].is_null(), "added, its next start gets it: {resumed}");
        let token = after(&args(&resumed["computer"]), "--token");
        assert!(laptop.silt(&["thread", "computer", &first, "--remove"]).status.success());
        let removed = exchange(
            &laptop,
            &["mcp", "--thread", &first, "--computer", "claude", "--token", &token],
            &[json!({"method": "tools/call", "params": {"name": "screenshot", "arguments": {}}})],
        );
        let said = removed[0]["result"]["content"][0]["text"].as_str().unwrap_or_default();
        assert!(said.contains("isn't on in this thread"), "a run that started with it is refused once removed: {said}");
        laptop.silt(&["resume", &first]);
        assert!(servers(&laptop)["computer"].is_null(), "removed, its next start goes without: {}", servers(&laptop));
    }

    laptop.silt(&["claude", "--computer"]);
    let listed = servers(&laptop);
    if !cfg!(target_os = "linux") {
        assert!(listed["computer"].is_null(), "only Linux has a desktop to drive so far: {listed}");
        return;
    }
    let computer = args(&listed["computer"]);
    let silt = args(&listed["silt"]);
    assert_eq!(after(&computer, "--computer"), "claude", "Claude Code gets Claude's own format");
    assert_eq!(after(&computer, "--token"), after(&silt, "--token"), "the run's token");
    let thread = after(&silt, "--thread");

    let computer_args: Vec<&str> = computer.iter().map(String::as_str).collect();
    let replies = exchange(
        &laptop,
        &computer_args,
        &[
            json!({"method": "initialize", "params": {"protocolVersion": "2025-06-18"}}),
            json!({"method": "tools/list"}),
            json!({"method": "tools/call", "params": {"name": "screenshot", "arguments": {}}}),
        ],
    );
    assert_eq!(replies[0]["result"]["serverInfo"]["name"], "computer");
    let told = replies[0]["result"]["instructions"].as_str().unwrap_or_default();
    assert!(told.contains("not the person's") && !told.contains("silt_history_search"), "{told}");
    let names: Vec<&str> =
        replies[1]["result"]["tools"].as_array().into_iter().flatten().filter_map(|tool| tool["name"].as_str()).collect();
    for name in ["screenshot", "left_click", "key", "ax"] {
        assert!(names.contains(&name), "{name} in {names:?}");
    }
    assert!(!names.iter().any(|name| name.starts_with("silt_")), "none of Silt's history tools: {names:?}");
    let answered = replies[2]["result"]["content"].as_array().map_or(0, Vec::len);
    assert!(answered > 0, "the daemon answers the call, with the desktop or why there's none: {}", replies[2]);

    let forged = exchange(
        &laptop,
        &["mcp", "--thread", &thread, "--computer", "openai", "--token", "not-a-token"],
        &[json!({"method": "tools/call", "params": {"name": "computer", "arguments": {"actions": [{"type": "screenshot"}]}}})],
    );
    let said = forged[0]["result"]["content"][0]["text"].as_str().unwrap_or_default();
    assert!(said.contains("this run's token isn't known here"), "{said}");
}

/// The PNG's width and height, from its header.
#[cfg(target_os = "linux")]
fn png_size(png: &[u8]) -> (u32, u32) {
    let at = |offset: usize| u32::from_be_bytes(png[offset..offset + 4].try_into().expect("four bytes"));
    assert_eq!(&png[1..4], b"PNG", "a PNG");
    (at(16), at(20))
}

#[cfg(target_os = "linux")]
fn wait_for(file: &std::path::Path, wanted: &str) -> String {
    let began = std::time::Instant::now();
    loop {
        let text = fs::read_to_string(file).unwrap_or_default();
        if text.contains(wanted) {
            return text;
        }
        assert!(began.elapsed() < std::time::Duration::from_secs(20), "{wanted:?} in {}: {text}", file.display());
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// An agent sees the thread's desktop and drives a window on it, in its
/// family's format, from outside its own sandbox (ADR 0161).
#[cfg(target_os = "linux")]
#[test]
fn an_agent_drives_a_window_on_its_thread_s_desktop() {
    use base64::Engine as _;

    let missing = silt_daemon::sandbox::unavailable(silt_workspace::Backend::Bubblewrap)
        .map(str::to_owned)
        .or_else(|| silt_os::find_program("Xvfb", &silt_os::program_path()).is_none().then(|| "no Xvfb".to_owned()));
    if let Some(why) = missing {
        assert!(std::env::var_os("SILT_REQUIRE_XVFB").is_none(), "CI has the desktop's tools: {why}");
        eprintln!("skipped: {why}");
        return;
    }
    let root = tempfile::tempdir().expect("temp dir");
    let origin = origin(root.path());
    let server = Server::start(&root.path().join("server"));
    let laptop = Machine::new(root.path(), "laptop", &origin, &server);
    // The network pasta makes needs a user namespace this machine may not give.
    let policy = ["workspace", "policy", "Default", "--computer", "virtual", "--network", "none"];
    assert!(laptop.silt(&policy).status.success());
    assert!(laptop.silt(&["daemon", "start"]).status.success());
    laptop.silt(&["claude", "--computer"]);
    let computer = args(&servers(&laptop)["computer"]);
    let after = |flag: &str| computer.iter().skip_while(|arg| *arg != flag).nth(1).cloned().expect(flag);
    let (thread, token) = (after("--thread"), after("--token"));
    let call_as = |profile: &str, tool: &str, arguments: Value| -> Value {
        let args = ["mcp", "--thread", &thread, "--computer", profile, "--token", &token];
        let replies =
            exchange(&laptop, &args, &[json!({"method": "tools/call", "params": {"name": tool, "arguments": arguments}})]);
        replies[0]["result"].clone()
    };
    let mcp = |tool: &str, arguments: Value| call_as("claude", tool, arguments);

    // The desktop's home, where the window logs, is the thread's own.
    let home = laptop.silt_home.join("desktops").join(&thread).join("home");
    fs::create_dir_all(&home).expect("the desktop's home");
    fs::copy(common::fake_agent("window"), home.join("fake-window")).expect("the window's program");
    let launched = mcp("launch", json!({"command": "$HOME/fake-window"}));
    assert_eq!(launched["isError"], false, "{launched}");
    let log = home.join("fake-window.log");
    wait_for(&log, "ready");

    let refused = mcp("left_click", json!({"coordinate": [10, 10]}));
    assert_eq!(refused["isError"], true, "input before a look is refused: {refused}");

    let shot = mcp("screenshot", json!({}));
    assert_eq!(shot["isError"], false, "{shot}");
    let image = shot["content"].as_array().into_iter().flatten().find(|block| block["type"] == "image").expect("an image");
    let png = base64::engine::general_purpose::STANDARD.decode(image["data"].as_str().expect("data")).expect("base64");
    let (width, height) = png_size(&png);
    assert!(width <= 1280 && height <= 800 && width * 800 == height * 1280, "the desktop's 1280×800, scaled: {width}×{height}");

    // The window is at (100, 100) and 400×300; click 200, 150 inside it.
    let at = |x: u32, y: u32| json!([x * width / 1280, y * height / 800]);
    let clicked = mcp("left_click", json!({"coordinate": at(300, 250)}));
    assert_eq!(clicked["isError"], false, "{clicked}");
    let said = wait_for(&log, "click ");
    let line = said.lines().find(|line| line.starts_with("click ")).expect("a click");
    let parts: Vec<i32> = line.split_whitespace().skip(1).map(|part| part.parse().expect("a number")).collect();
    assert!((parts[0] - 200).abs() <= 2 && (parts[1] - 150).abs() <= 2 && parts[2] == 1, "{line}");

    let typed = mcp("type", json!({"text": "hi"}));
    assert_eq!(typed["isError"], false, "{typed}");
    wait_for(&log, "key 0x69");
    let said = fs::read_to_string(&log).expect("log");
    assert!(said.contains("key 0x68\nkey 0x69"), "h then i: {said}");

    // Each family's format drives it too, each in its own coordinates.
    let clicks = || fs::read_to_string(&log).unwrap_or_default().lines().filter(|line| line.starts_with("click ")).count();
    let pixels = |x: u32, y: u32| (x * width / 1280, y * height / 800);
    let (x, y) = pixels(400, 300);
    for (profile, look, look_arguments, click, click_arguments) in [
        (
            "openai",
            "computer",
            json!({"actions": [{"type": "screenshot"}]}),
            "computer",
            json!({"actions": [{"type": "click", "x": x, "y": y, "button": "left"}]}),
        ),
        (
            "gemini",
            "take_screenshot",
            json!({"intent": "Look."}),
            "click",
            json!({"intent": "Click the window.", "x": 400 * 1000 / 1280, "y": 300 * 1000 / 800}),
        ),
        (
            "agnostic",
            "gui",
            json!({"actions": [{"type": "screenshot"}]}),
            "gui",
            json!({"actions": [{"type": "click", "x": x, "y": y}]}),
        ),
    ] {
        let before = clicks();
        let looked = call_as(profile, look, look_arguments);
        assert_eq!(looked["isError"], false, "{profile}: {looked}");
        let clicked = call_as(profile, click, click_arguments);
        assert_eq!(clicked["isError"], false, "{profile}: {clicked}");
        wait_for(&log, "click ");
        let began = std::time::Instant::now();
        while clicks() == before {
            assert!(began.elapsed() < std::time::Duration::from_secs(10), "{profile}'s click arrives");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let last = fs::read_to_string(&log).expect("log").lines().rfind(|line| line.starts_with("click ")).map(str::to_owned);
        let parts: Vec<i32> =
            last.expect("a click").split_whitespace().skip(1).map(|part| part.parse().expect("a number")).collect();
        assert!((parts[0] - 300).abs() <= 3 && (parts[1] - 200).abs() <= 3, "{profile} clicks where it meant: {parts:?}");
    }

    // The person watches it, takes it over and uses it, hands it back, and stops it.
    let panel = format!("/api/threads/{thread}/computer");
    let view = laptop.web("GET", &panel, None);
    assert_eq!(
        (&view["allowed"], &view["state"], &view["taken_over"]),
        (&json!(true), &json!("running"), &json!(false)),
        "{view}"
    );
    assert_eq!((&view["width"], &view["height"], &view["network"]), (&json!(1280), &json!(800), &json!("none")), "{view}");
    let (status, frame) = laptop.web_answer("GET", &format!("{panel}/frame"), None);
    assert!(status == "200" && frame.contains("PNG"), "{status}");
    let input = format!("{panel}/input");
    let (status, _) = laptop.web_answer("POST", &input, Some(json!({"kind": "press", "x": 300, "y": 250, "button": "left"})));
    assert_ne!(status, "200", "the person's input waits for them to take over");
    laptop.web("POST", &panel, Some(json!({"control": "take_over"})));
    assert_eq!(laptop.web("GET", &panel, None)["taken_over"], true);
    let held = mcp("type", json!({"text": "x"}));
    assert_eq!(held["isError"], true, "{held}");
    assert!(held.to_string().contains("taken control"), "{held}");
    assert!(mcp("screenshot", json!({}))["isError"] == false, "looking still works");
    let before = clicks();
    for kind in ["press", "release"] {
        laptop.web("POST", &input, Some(json!({"kind": kind, "x": 300, "y": 250, "button": "left"})));
    }
    let began = std::time::Instant::now();
    while clicks() == before {
        assert!(began.elapsed() < std::time::Duration::from_secs(10), "the person's click arrives");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let last = fs::read_to_string(&log).expect("log").lines().rfind(|line| line.starts_with("click ")).map(str::to_owned);
    let parts: Vec<i32> = last.expect("a click").split_whitespace().skip(1).map(|part| part.parse().expect("a number")).collect();
    assert!((parts[0] - 200).abs() <= 2 && (parts[1] - 150).abs() <= 2, "where the person clicked: {parts:?}");
    laptop.web("POST", &panel, Some(json!({"control": "return_control"})));
    assert_eq!(mcp("type", json!({"text": "x"}))["isError"], false);
    laptop.web("POST", &panel, Some(json!({"control": "stop"})));
    assert_eq!(laptop.web("GET", &panel, None)["state"], "off");

    // The person starts it again before the agent's next call.
    laptop.web("POST", &panel, Some(json!({"control": "start"})));
    let began = std::time::Instant::now();
    loop {
        let view = laptop.web("GET", &panel, None);
        if view["state"] == "running" {
            break;
        }
        assert!(view["state"] == "starting", "{view}");
        assert!(began.elapsed() < std::time::Duration::from_secs(20), "it starts");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    laptop.web("POST", &panel, Some(json!({"control": "stop"})));
}

/// With `--computer-builtin on`, a CLI that has computer use of its own
/// on this system keeps it and gets no `computer` server. Elsewhere, such
/// as Claude Code anywhere but macOS, it gets Silt's as the rules allow
/// (ADR 0161). With it off, Claude Code is denied its own.
#[test]
fn a_cli_s_own_computer_use_is_used_only_where_it_has_one() {
    let root = tempfile::tempdir().expect("temp dir");
    let origin = origin(root.path());
    let server = Server::start(&root.path().join("server"));
    let laptop = Machine::new(root.path(), "laptop", &origin, &server);
    let settings = || fs::read_to_string(laptop.agents.join("logs/claude-settings")).expect("Claude got settings");

    assert!(laptop.silt(&["workspace", "policy", "Default", "--computer", "virtual"]).status.success());
    laptop.silt(&["claude", "--computer"]);
    assert!(settings().contains("mcp__computer-use"), "its own is off unless given: {}", settings());

    assert!(laptop.silt(&["workspace", "policy", "Default", "--computer-builtin", "on"]).status.success());
    let run = laptop.silt(&["claude", "--computer"]);
    let listed = servers(&laptop);
    if cfg!(target_os = "macos") {
        assert!(listed["computer"].is_null(), "its own instead of Silt's: {listed}");
        assert!(!settings().contains("mcp__computer-use"), "{}", settings());
        assert!(String::from_utf8_lossy(&run.stderr).contains("/mcp"), "says how to turn it on");
    } else {
        assert!(settings().contains("mcp__computer-use"), "it has none here: {}", settings());
        if cfg!(target_os = "linux") {
            assert_eq!(
                args(&listed["computer"]).iter().skip_while(|arg| *arg != "--computer").nth(1).map(String::as_str),
                Some("claude")
            );
        }
    }
}

/// A Python that has GTK 3's bindings; distributions pin them to their own
/// Python, which needn't be the first on `PATH`.
#[cfg(target_os = "linux")]
fn gtk_python() -> Option<std::path::PathBuf> {
    ["python3", "/usr/bin/python3", "/usr/bin/python3.12", "/usr/bin/python3.13", "/usr/bin/python3.11"]
        .iter()
        .filter_map(|python| {
            let path = std::path::Path::new(python);
            if path.is_absolute() {
                path.exists().then(|| path.to_owned())
            } else {
                silt_os::find_program(python, &silt_os::program_path())
            }
        })
        .find(|python| {
            std::process::Command::new(python)
                .args(["-c", "import gi; gi.require_version('Gtk', '3.0'); from gi.repository import Gtk"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        })
}

/// An agent reads a real GTK window's accessibility tree through the `ax`
/// tool and acts on its refs, over the accessibility bus the desktop runs
/// in its sandbox (ADR 0161).
#[cfg(target_os = "linux")]
#[test]
fn an_agent_reads_and_acts_on_a_window_s_accessibility_tree() {
    let python = gtk_python();
    let missing = silt_daemon::sandbox::unavailable(silt_workspace::Backend::Bubblewrap)
        .map(str::to_owned)
        .or_else(|| silt_os::find_program("Xvfb", &silt_os::program_path()).is_none().then(|| "no Xvfb".to_owned()))
        .or_else(|| silt_os::find_program("dbus-daemon", &silt_os::program_path()).is_none().then(|| "no dbus-daemon".to_owned()))
        .or_else(|| {
            (!std::path::Path::new("/usr/share/defaults/at-spi2/accessibility.conf").exists())
                .then(|| "no at-spi2-core".to_owned())
        })
        .or_else(|| python.is_none().then(|| "no python3-gi with GTK 3".to_owned()));
    if let Some(why) = missing {
        assert!(std::env::var_os("SILT_REQUIRE_XVFB").is_none(), "CI has the desktop's tools: {why}");
        eprintln!("skipped: {why}");
        return;
    }
    let root = tempfile::tempdir().expect("temp dir");
    let origin = origin(root.path());
    let server = Server::start(&root.path().join("server"));
    let laptop = Machine::new(root.path(), "laptop", &origin, &server);
    let policy = ["workspace", "policy", "Default", "--computer", "virtual", "--network", "none"];
    assert!(laptop.silt(&policy).status.success());
    assert!(laptop.silt(&["daemon", "start"]).status.success());
    laptop.silt(&["claude", "--computer"]);
    let computer = args(&servers(&laptop)["computer"]);
    let after = |flag: &str| computer.iter().skip_while(|arg| *arg != flag).nth(1).cloned().expect(flag);
    let (thread, token) = (after("--thread"), after("--token"));
    let mcp = |tool: &str, arguments: Value| -> Value {
        let args = ["mcp", "--thread", &thread, "--computer", "claude", "--token", &token];
        exchange(&laptop, &args, &[json!({"method": "tools/call", "params": {"name": tool, "arguments": arguments}})])[0]["result"]
            .clone()
    };
    let texts = |answer: &Value| -> String {
        answer["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    };

    let home = laptop.silt_home.join("desktops").join(&thread).join("home");
    fs::create_dir_all(&home).expect("the desktop's home");
    let counter = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../silt-os/tests/fixtures/counter.py");
    fs::copy(counter, home.join("counter.py")).expect("the window's program");
    let command = format!("{} \"$HOME/counter.py\"", python.expect("checked").display());
    let launched = mcp("launch", json!({"command": command}));
    assert_eq!(launched["isError"], false, "{launched}");

    let began = std::time::Instant::now();
    let tree = loop {
        let seen = mcp("ax", json!({"mode": "observe"}));
        let text = texts(&seen);
        if seen["isError"] == false && text.contains("label \"clicks: 0\"") {
            break text;
        }
        assert!(began.elapsed() < std::time::Duration::from_secs(30), "the window's tree: {seen}");
        std::thread::sleep(std::time::Duration::from_millis(200));
    };
    let ref_of = |role_and_name: &str| -> String {
        let line = tree.lines().find(|line| line.contains(role_and_name)).unwrap_or_else(|| panic!("{role_and_name} in {tree}"));
        line.rsplit_once("[r").and_then(|(_, rest)| rest.split_once(']')).map(|(n, _)| format!("r{n}")).expect("a ref")
    };
    let (count, note) = (ref_of("button \"Count\""), ref_of("text \"Note\""));
    assert!(tree.contains("value=\"draft\""), "{tree}");

    let acted = mcp(
        "ax",
        json!({"mode": "act", "actions": [
            {"type": "click", "ref": count},
            {"type": "set_value", "ref": note, "value": "final"},
        ]}),
    );
    assert_eq!(acted["isError"], false, "{acted}");
    let changed = texts(&acted);
    assert!(changed.contains("~ label \"clicks: 1\"") && changed.contains("was label \"clicks: 0\""), "{changed}");
    assert!(changed.contains("value=\"final\""), "{changed}");

    let gone = mcp("ax", json!({"mode": "act", "actions": [{"type": "click", "ref": "r999"}]}));
    assert_eq!(gone["isError"], true, "{gone}");
    assert!(texts(&gone).contains("stale_ref"), "{gone}");
    laptop.web("POST", &format!("/api/threads/{thread}/computer"), Some(json!({"control": "stop"})));
}

/// An Xvfb standing in for the person's own display, and the windows on it.
#[cfg(target_os = "linux")]
struct PersonsDisplay {
    xvfb: std::process::Child,
    windows: Vec<std::process::Child>,
    name: String,
}

#[cfg(target_os = "linux")]
impl PersonsDisplay {
    fn start() -> Self {
        use std::io::BufRead as _;
        // Xvfb says which display it took once it answers on it.
        let mut xvfb = std::process::Command::new("Xvfb")
            .args(["-displayfd", "1", "-screen", "0", "1280x800x24", "-nolisten", "tcp"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("Xvfb starts");
        let mut number = String::new();
        std::io::BufReader::new(xvfb.stdout.take().expect("its stdout")).read_line(&mut number).expect("its display");
        Self { xvfb, windows: Vec::new(), name: format!(":{}", number.trim()) }
    }

    /// A window of `class`, logging what it gets to `log`.
    fn window(&mut self, class: &str, geometry: &str, color: &str, focus: bool, log: &std::path::Path) {
        let window = std::process::Command::new(common::fake_agent("window"))
            .env("DISPLAY", &self.name)
            .env("FAKE_WINDOW_CLASS", class)
            .env("FAKE_WINDOW_GEOMETRY", geometry)
            .env("FAKE_WINDOW_COLOR", color)
            .env("FAKE_WINDOW_FOCUS", if focus { "1" } else { "0" })
            .env("FAKE_WINDOW_LOG", log)
            .spawn()
            .expect("the window starts");
        self.windows.push(window);
        wait_for(log, "ready");
    }

    /// Escape held on a keyboard of the person's, not Silt's.
    fn hold_escape(&self) {
        let held = std::process::Command::new(common::fake_agent("window"))
            .args(["hold-escape", "1500"])
            .env("DISPLAY", &self.name)
            .status()
            .expect("holds Escape");
        assert!(held.success(), "Escape held");
    }
}

#[cfg(target_os = "linux")]
impl Drop for PersonsDisplay {
    fn drop(&mut self) {
        for window in &mut self.windows {
            let _ = window.kill();
            let _ = window.wait();
        }
        let _ = self.xvfb.kill();
        let _ = self.xvfb.wait();
    }
}

/// The PNG's pixel at `x`, `y`, as RGB.
#[cfg(target_os = "linux")]
fn png_pixel(png: &[u8], x: u32, y: u32) -> [u8; 3] {
    let mut reader = png::Decoder::new(std::io::Cursor::new(png)).read_info().expect("a PNG");
    let mut pixels = vec![0; reader.output_buffer_size().expect("its size")];
    let info = reader.next_frame(&mut pixels).expect("its pixels");
    let channels = info.color_type.samples();
    let at = (y as usize * info.width as usize + x as usize) * channels;
    [pixels[at], pixels[at + 1], pixels[at + 2]]
}

/// An agent outside Silt's sandbox drives the person's own desktop: only
/// the apps the person grants it, one run at a time, until they stop it
/// (ADR 0161).
#[cfg(target_os = "linux")]
#[test]
fn an_agent_drives_only_the_apps_the_person_grants_on_their_desktop() {
    use base64::Engine as _;

    if silt_os::find_program("Xvfb", &silt_os::program_path()).is_none() {
        assert!(std::env::var_os("SILT_REQUIRE_XVFB").is_none(), "CI has Xvfb");
        eprintln!("skipped: no Xvfb");
        return;
    }
    let root = tempfile::tempdir().expect("temp dir");
    let origin = origin(root.path());
    let server = Server::start(&root.path().join("server"));
    let laptop = Machine::new(root.path(), "laptop", &origin, &server);
    let mut person = PersonsDisplay::start();
    let (ledger_log, secret_log) = (root.path().join("ledger.log"), root.path().join("secret.log"));
    // The ledger has the focus; the secret window covers its lower right.
    person.window("Ledger", "400x300+100+100", "ffffff", true, &ledger_log);
    person.window("Secret", "300x300+400+300", "ff0000", false, &secret_log);

    // The daemon is started from the person's session, which has their display.
    assert!(laptop.silt_with(&["daemon", "start"], &[("DISPLAY", &person.name)]).status.success());
    let policy = ["workspace", "policy", "Default", "--computer", "host", "--silt-sandbox", "off", "--network", "none"];
    assert!(laptop.silt(&policy).status.success());
    laptop.silt(&["claude", "--computer"]);
    let computer = args(&servers(&laptop)["computer"]);
    assert!(computer.contains(&"--host".to_owned()), "a run outside the sandbox may ask: {computer:?}");
    let after = |flag: &str| computer.iter().skip_while(|arg| *arg != flag).nth(1).cloned().expect(flag);
    let (thread, token) = (after("--thread"), after("--token"));
    let mcp_args = ["mcp", "--thread", &thread, "--computer", "claude", "--token", &token, "--host"];
    let mcp = |tool: &str, arguments: Value| -> Value {
        let replies =
            exchange(&laptop, &mcp_args, &[json!({"method": "tools/call", "params": {"name": tool, "arguments": arguments}})]);
        replies[0]["result"].clone()
    };
    let text = |result: &Value| result["content"][0]["text"].as_str().unwrap_or_default().to_owned();
    let listed = exchange(&laptop, &mcp_args, &[json!({"method": "tools/list"})]);
    assert!(listed[0].to_string().contains("\"desktop\""), "the tool that asks: {}", listed[0]);

    // The agent asks; the person sees the card and grants the ledger only.
    let ask_and_grant = |check: bool| {
        std::thread::scope(|scope| {
            let asked = scope.spawn(|| mcp("desktop", json!({"desktop": "host", "apps": ["ledger"], "why": "check the export"})));
            let card = {
                let began = std::time::Instant::now();
                loop {
                    let view = laptop.web("GET", &format!("/api/host-desktop?thread={thread}"), None);
                    if let Some(card) = view["asks"].as_array().and_then(|asks| asks.first()) {
                        break card.clone();
                    }
                    assert!(!asked.is_finished(), "the call waits for the card: {:?}", asked.join());
                    assert!(began.elapsed() < std::time::Duration::from_secs(20), "the card shows: {view}");
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            };
            let apps = card["apps"].as_array().expect("apps");
            let choice = |class: &str| apps.iter().find(|app| app["class"] == class).cloned().expect(class);
            let answer = format!("/api/host-desktop/asks/{}", card["id"]);
            if check {
                assert_eq!(card["why"], "check the export");
                assert_eq!((choice("Ledger")["asked"].clone(), choice("Secret")["asked"].clone()), (json!(true), json!(false)));
                let forged = json!({"grant": [{"app": "Secret", "hash": choice("Ledger")["hash"]}]});
                let (status, _) = laptop.web_answer("POST", &answer, Some(forged));
                assert_ne!(status, "200", "a hash grants only the app it was made for");
            }
            laptop.web("POST", &answer, Some(json!({"grant": [{"app": "Ledger", "hash": choice("Ledger")["hash"]}]})));
            asked.join().expect("the call answers")
        })
    };
    let asking = ask_and_grant(true);
    assert_eq!(asking["isError"], false, "{asking}");
    assert!(text(&asking).contains("ledger"), "{asking}");
    let view = laptop.web("GET", &format!("/api/host-desktop?thread={thread}"), None);
    assert_eq!(view["driving"]["apps"], json!(["ledger"]), "{view}");

    // Its screenshots show the ledger, and nothing that isn't granted.
    let shot = mcp("screenshot", json!({}));
    assert_eq!(shot["isError"], false, "{shot}");
    let image = shot["content"].as_array().into_iter().flatten().find(|block| block["type"] == "image").expect("an image");
    let png = base64::engine::general_purpose::STANDARD.decode(image["data"].as_str().expect("data")).expect("base64");
    assert_eq!(png_size(&png), (1280, 800), "the person's 1280×800 screen, unscaled");
    assert_eq!(png_pixel(&png, 150, 150), [255, 255, 255], "the ledger shows");
    assert_eq!(png_pixel(&png, 650, 550), [0, 0, 0], "the secret window is black");
    assert_eq!(png_pixel(&png, 450, 350), [0, 0, 0], "so is where it covers the ledger");
    assert_eq!(png_pixel(&png, 20, 20), [0, 0, 0], "and the desktop behind");

    // Input reaches the ledger, and nothing else.
    let clicked = mcp("left_click", json!({"coordinate": [200, 150]}));
    assert_eq!(clicked["isError"], false, "{clicked}");
    let said = wait_for(&ledger_log, "click ");
    let line = said.lines().find(|line| line.starts_with("click ")).expect("a click");
    let parts: Vec<i32> = line.split_whitespace().skip(1).map(|part| part.parse().expect("a number")).collect();
    assert!(
        (parts[0] - 100).abs() <= 2 && (parts[1] - 50).abs() <= 2 && parts[2] == 1,
        "in the ledger's own coordinates: {line}"
    );
    let refused = mcp("left_click", json!({"coordinate": [450, 350]}));
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(text(&refused).contains("isn't a window of an app the person allowed"), "{refused}");
    assert!(!fs::read_to_string(&secret_log).unwrap_or_default().contains("click"), "the secret window got nothing");
    assert_eq!(mcp("screenshot", json!({}))["isError"], false);
    assert_eq!(mcp("type", json!({"text": "hi"}))["isError"], false);
    wait_for(&ledger_log, "key 0x69");
    assert!(mcp("launch", json!({"command": "xterm"}))["isError"] == true, "nothing is started on the person's desktop");

    // One run at a time: another run of the workspace is told so.
    laptop.silt(&["claude", "--computer"]);
    let other = args(&servers(&laptop)["computer"]);
    let other_token = other.iter().skip_while(|arg| *arg != "--token").nth(1).cloned().expect("its token");
    assert_ne!(other_token, token);
    let other_args = ["mcp", "--thread", &thread, "--computer", "claude", "--token", &other_token, "--host"];
    let second = exchange(
        &laptop,
        &other_args,
        &[json!({"method": "tools/call", "params": {"name": "desktop", "arguments": {"desktop": "host", "apps": ["ledger"]}}})],
    );
    let said = second[0]["result"].to_string();
    assert!(said.contains("is driving the person's desktop"), "{said}");

    // Escape held on the person's keyboard stops it at once.
    person.hold_escape();
    let began = std::time::Instant::now();
    let stopped = loop {
        let looked = mcp("screenshot", json!({}));
        if looked["isError"] == true {
            break looked;
        }
        assert!(began.elapsed() < std::time::Duration::from_secs(10), "Escape stops it: {looked}");
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    assert!(text(&stopped).contains("held Escape"), "{stopped}");
    assert!(laptop.web("GET", &format!("/api/host-desktop?thread={thread}"), None)["driving"].is_null());

    // Asked again and granted again, Stop in the UI stops it too.
    assert_eq!(ask_and_grant(false)["isError"], false);
    assert_eq!(mcp("screenshot", json!({}))["isError"], false, "driving again");
    laptop.web("POST", &format!("/api/threads/{thread}/computer"), Some(json!({"control": "stop"})));
    let stopped = mcp("screenshot", json!({}));
    assert!(stopped["isError"] == true && text(&stopped).contains("pressed Stop"), "{stopped}");

    // Back on its own desktop; and a run whose rules don't reach the host is refused it.
    let back = mcp("desktop", json!({"desktop": "virtual"}));
    assert_eq!(back["isError"], false, "{back}");
    assert!(laptop.silt(&["workspace", "policy", "Default", "--computer", "virtual"]).status.success());
    let refused = mcp("desktop", json!({"desktop": "host", "apps": ["ledger"]}));
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(text(&refused).contains("don't allow the person's own desktop"), "{refused}");
}

/// A run in Silt's sandbox is never offered the person's desktop, and is
/// refused it when it asks anyway.
#[cfg(target_os = "linux")]
#[test]
fn a_sandboxed_run_never_reaches_the_persons_desktop() {
    if let Some(why) = silt_daemon::sandbox::unavailable(silt_workspace::Backend::Bubblewrap) {
        eprintln!("skipped: {why}");
        return;
    }
    let root = tempfile::tempdir().expect("temp dir");
    let origin = origin(root.path());
    let server = Server::start(&root.path().join("server"));
    let laptop = Machine::new(root.path(), "laptop", &origin, &server);
    let policy = ["workspace", "policy", "Default", "--computer", "host", "--silt-sandbox", "on", "--network", "none"];
    assert!(laptop.silt(&policy).status.success());
    assert!(laptop.silt(&["daemon", "start"]).status.success());
    laptop.silt(&["claude", "--computer"]);
    let computer = args(&servers(&laptop)["computer"]);
    assert!(!computer.contains(&"--host".to_owned()), "not offered: {computer:?}");
    let after = |flag: &str| computer.iter().skip_while(|arg| *arg != flag).nth(1).cloned().expect(flag);
    let (thread, token) = (after("--thread"), after("--token"));
    // Asked anyway, by a server started with the flag by hand.
    let replies = exchange(
        &laptop,
        &["mcp", "--thread", &thread, "--computer", "claude", "--token", &token, "--host"],
        &[json!({"method": "tools/call", "params": {"name": "desktop", "arguments": {"desktop": "host", "apps": ["firefox"]}}})],
    );
    let said = replies[0]["result"].to_string();
    assert!(said.contains("in Silt's sandbox, which never reaches the person's own desktop"), "{said}");
}

/// A GGUF header naming its architecture.
#[cfg(target_os = "linux")]
fn gguf(architecture: &str, name: &str) -> Vec<u8> {
    let mut bytes = b"GGUF".to_vec();
    bytes.extend(3u32.to_le_bytes());
    bytes.extend(0u64.to_le_bytes());
    bytes.extend(2u64.to_le_bytes());
    for (key, value) in [("general.architecture", architecture), ("general.name", name)] {
        bytes.extend((key.len() as u64).to_le_bytes());
        bytes.extend(key.as_bytes());
        bytes.extend(8u32.to_le_bytes());
        bytes.extend((value.len() as u64).to_le_bytes());
        bytes.extend(value.as_bytes());
    }
    bytes
}

/// Hugging Face with one vision model: its weights and its projector.
#[cfg(target_os = "linux")]
fn vision_hub() -> String {
    use axum::Router;
    use axum::extract::Path as UrlPath;
    use axum::routing::get;
    use sha2::{Digest, Sha256};

    let (weights, projector) = (gguf("qwen3vl", "Seer VL"), b"a projector".to_vec());
    let sha = |bytes: &[u8]| Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let file = |path: &str, bytes: &[u8]| json!({"rfilename": path, "size": bytes.len(), "lfs": {"sha256": sha(bytes), "size": bytes.len()}});
    let model = json!({
        "id": "owner/Seer-VL-GGUF",
        "gguf": {"architecture": "qwen3vl"},
        "siblings": [file("Seer-VL-Q4_K_M.gguf", &weights), file("mmproj-F16.gguf", &projector)],
    });
    let app = Router::new().route("/api/models/{owner}/{name}", get(move || async move { axum::Json(model) })).route(
        "/{owner}/{name}/resolve/main/{*file}",
        get(move |UrlPath((_, _, file)): UrlPath<(String, String, String)>| async move {
            if file == "mmproj-F16.gguf" { projector } else { weights }
        }),
    );
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    std::thread::spawn(move || {
        tokio::runtime::Runtime::new().expect("runtime").block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).expect("listener");
            axum::serve(listener, app).await.expect("serves");
        });
    });
    url
}

/// Silt's own agent, on a vision model it downloaded with its projector,
/// gets the computer tools as function calls in its family's format and
/// grid, and drives a window on the thread's desktop through the daemon
/// like any agent (ADR 0161, ADR 0092).
#[cfg(target_os = "linux")]
#[test]
fn the_local_agent_sees_and_drives_the_desktop_in_its_models_own_format() {
    let missing = silt_daemon::sandbox::unavailable(silt_workspace::Backend::Bubblewrap)
        .map(str::to_owned)
        .or_else(|| silt_os::find_program("Xvfb", &silt_os::program_path()).is_none().then(|| "no Xvfb".to_owned()));
    if let Some(why) = missing {
        assert!(std::env::var_os("SILT_REQUIRE_XVFB").is_none(), "CI has the desktop's tools: {why}");
        eprintln!("skipped: {why}");
        return;
    }
    let root = tempfile::tempdir().expect("temp dir");
    let origin = origin(root.path());
    let server = Server::start(&root.path().join("server"));
    let laptop = Machine::new(root.path(), "laptop", &origin, &server);
    let policy = ["workspace", "policy", "Default", "--computer", "virtual", "--network", "none"];
    assert!(laptop.silt(&policy).status.success());
    let hub = vision_hub();
    laptop.silt(&["daemon", "stop"]);
    laptop.silt_with(&["daemon", "start"], &[("SILT_HUGGINGFACE_URL", &hub)]);
    laptop.silt_with(&["model", "pull", "owner/Seer-VL-GGUF:Seer-VL-Q4_K_M.gguf"], &[("SILT_HUGGINGFACE_URL", &hub)]);

    let log = laptop.agents.join("logs/model-requests.jsonl");
    let requests = || -> Vec<Value> {
        fs::read_to_string(&log).unwrap_or_default().lines().filter_map(|line| serde_json::from_str(line).ok()).collect()
    };
    let replied = |thread: &str, start: &str| {
        common::eventually(|| {
            let history = laptop.web("GET", &format!("/api/threads/{thread}/history"), None);
            let said = history["entries"].as_array().is_some_and(|entries| {
                entries.iter().any(|entry| entry["text"].as_str().is_some_and(|text| text.starts_with(start)))
            });
            said && laptop.web("GET", &format!("/api/threads/{thread}/live"), None)["agent"]["state"] == "idle"
        })
    };
    let start = json!({"agent": "local", "chat": true, "prompt": "Hello", "preset": "full_access", "computer": true});
    let thread = laptop.web("POST", "/api/agents/start", Some(start)).as_str().expect("the new chat").to_owned();
    assert!(replied(&thread, "Heard: Hello"), "{}", laptop.daemon_log());
    let first = requests().remove(0);
    let tools = first["body"]["tools"].as_array().cloned().unwrap_or_default();
    let offered = |name: &str| tools.iter().find(|tool| tool["function"]["name"] == name).cloned();
    let computer_use = offered("computer_use").expect("Qwen's own tool, for a Qwen3-VL model");
    let described = computer_use["function"]["description"].as_str().unwrap_or_default();
    assert!(described.contains("0–1000 grid"), "on the grid Qwen3-VL was trained on: {described}");
    assert!(offered("ax").is_some() && offered("launch").is_some() && offered("read_file").is_some(), "{tools:?}");
    assert!(offered("gui").is_none(), "not the agnostic format");

    let home = laptop.silt_home.join("desktops").join(&thread).join("home");
    fs::create_dir_all(&home).expect("the desktop's home");
    fs::copy(common::fake_agent("window"), home.join("fake-window")).expect("the window's program");
    let script = laptop.agents.join("logs/model-tools.json");
    let prompt = |text: &str| laptop.web("POST", &format!("/api/threads/{thread}/agent/prompt"), Some(json!({"text": text})));
    fs::write(&script, json!([{"name": "launch", "arguments": {"command": "$HOME/fake-window"}}]).to_string()).expect("script");
    prompt("Open the app");
    assert!(replied(&thread, "Done: "), "{}", laptop.web("GET", &format!("/api/threads/{thread}/history"), None));
    let window = home.join("fake-window.log");
    wait_for(&window, "ready");

    // The window is at (100, 100), 400×300 on the 1280×800 desktop: (300, 250) is 234, 312 on the grid.
    let look = json!({"name": "computer_use", "arguments": {"action": "screenshot"}});
    let click = json!({"name": "computer_use", "arguments": {"action": "left_click", "coordinate": [234, 312]}});
    fs::write(&script, json!([look, click]).to_string()).expect("script");
    prompt("Click it");
    assert!(
        replied(&thread, "Done: Done. (saw a 1280x800 image)"),
        "the screenshot after the click reached the model: {}",
        laptop.web("GET", &format!("/api/threads/{thread}/history"), None)
    );
    let said = wait_for(&window, "click ");
    let line = said.lines().find(|line| line.starts_with("click ")).expect("a click");
    let parts: Vec<i32> = line.split_whitespace().skip(1).map(|part| part.parse().expect("a number")).collect();
    assert!((parts[0] - 200).abs() <= 3 && (parts[1] - 150).abs() <= 3, "it clicks where it meant: {line}");

    let seen = requests()
        .into_iter()
        .filter(|request| request["body"].to_string().contains("data:image/png;base64,"))
        .collect::<Vec<_>>();
    assert!(!seen.is_empty(), "screenshots went to the model");
    assert!(seen.iter().all(|request| request["projector"] == "mmproj-F16.gguf"), "llama-server had the projector to see them");
    let history = laptop.web("GET", &format!("/api/threads/{thread}/history"), None).to_string();
    assert!(history.contains("Computer: left_click"), "the calls are in the thread: {history}");
    laptop.web("POST", &format!("/api/threads/{thread}/computer"), Some(json!({"control": "stop"})));
}
