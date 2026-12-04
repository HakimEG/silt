//! Computer use (ADR 0161): a workspace whose rules allow it gives its
//! agents the computer tools, as a server of their own beside Silt's, in
//! their model family's format.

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
fn a_workspace_that_allows_computer_use_gives_its_agents_the_computer_tools() {
    let root = tempfile::tempdir().expect("temp dir");
    let origin = origin(root.path());
    let server = Server::start(&root.path().join("server"));
    let laptop = Machine::new(root.path(), "laptop", &origin, &server);

    laptop.silt(&["claude"]);
    assert!(servers(&laptop)["computer"].is_null(), "off unless the rules allow it: {}", servers(&laptop));

    assert!(laptop.silt(&["workspace", "policy", "Default", "--computer", "virtual"]).status.success());
    laptop.silt(&["claude"]);
    let listed = servers(&laptop);
    if !cfg!(target_os = "linux") {
        assert!(listed["computer"].is_null(), "only Linux has a desktop to drive so far: {listed}");
        return;
    }
    let computer = args(&listed["computer"]);
    let silt = args(&listed["silt"]);
    let after = |args: &[String], flag: &str| args.iter().skip_while(|arg| *arg != flag).nth(1).cloned().expect(flag);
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
    laptop.silt(&["claude"]);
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
    laptop.silt(&["claude"]);
    assert!(settings().contains("mcp__computer-use"), "its own is off unless given: {}", settings());

    assert!(laptop.silt(&["workspace", "policy", "Default", "--computer-builtin", "on"]).status.success());
    let run = laptop.silt(&["claude"]);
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
    laptop.silt(&["claude"]);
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
