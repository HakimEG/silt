//! Memory agents share through Silt's MCP server (ADR 0137).

mod common;

use std::fs;
use std::io::Write;
use std::process::Stdio;

use common::{Machine, Server, eventually, origin, thread_of};
use serde_json::{Value, json};

/// Sends `calls` to `silt mcp` for the machine's thread, as an agent other
/// than Claude Code would, and gives its replies.
fn mcp(machine: &Machine, thread: &str, calls: &[Value]) -> Vec<Value> {
    let mut command = machine.command(&["mcp", "--thread", thread, "--checkout"], &[]);
    let mut server = command
        .arg(&machine.repo)
        .env_remove("CLAUDECODE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("silt mcp runs");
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

fn text(reply: &Value) -> String {
    reply["result"]["content"][0]["text"].as_str().unwrap_or_default().to_owned()
}

fn names(reply: &Value) -> Vec<String> {
    reply["result"]["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn agents_read_and_add_to_the_memory_they_share() {
    let root = tempfile::tempdir().expect("temp dir");
    let origin = origin(root.path());
    let server = Server::start(&root.path().join("server"));
    let machine = Machine::new(root.path(), "laptop", &origin, &server);
    machine.silt(&["claude"]);
    let thread = thread_of(&machine);
    let slug: String =
        machine.repo.to_string_lossy().chars().map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' }).collect();
    let project = machine.claude_dir.join("projects").join(slug).join("memory");
    let everywhere = machine.silt_home.join("memory/everywhere");

    let write = |name: &str, kind: &str, body: &str| json!({"method": "tools/call", "params": {"name": "silt_memory_write", "arguments": {"name": name, "kind": kind, "body": body, "description": "one line"}}});
    let replies = mcp(
        &machine,
        &thread,
        &[
            json!({"method": "initialize", "params": {"protocolVersion": "2025-06-18"}}),
            json!({"method": "tools/list"}),
            write("The gate runs on the pull request", "project", "CI runs it whole."),
            write("Writes British English", "user", "Colour, not color."),
            json!({"method": "tools/call", "params": {"name": "silt_memory_search", "arguments": {"query": "gate"}}}),
            json!({"method": "tools/call", "params": {"name": "silt_memory_read", "arguments": {"file": "user-writes-british-english.md", "everywhere": true}}}),
            json!({"method": "tools/call", "params": {"name": "silt_memory_read", "arguments": {"file": "../secrets.md"}}}),
        ],
    );
    let instructions = replies[0]["result"]["instructions"].as_str().unwrap_or_default();
    assert!(instructions.contains("# Memory") && instructions.contains("Nothing is remembered yet"), "{instructions}");
    assert!(names(&replies[1]).iter().any(|name| name == "silt_memory_write"), "{:?}", names(&replies[1]));
    assert_eq!(text(&replies[2]), "Saved as project-the-gate-runs-on-the-pull-request.md.");
    assert!(project.join("project-the-gate-runs-on-the-pull-request.md").exists(), "in the project's shared memory");
    assert_eq!(text(&replies[3]), "Saved as user-writes-british-english.md, in the memory everywhere.");
    assert!(everywhere.join("user-writes-british-english.md").exists(), "what's about the person holds everywhere");
    assert!(text(&replies[4]).contains("[project] The gate runs on the pull request"), "{}", text(&replies[4]));
    assert!(text(&replies[5]).contains("Colour, not color."), "{}", text(&replies[5]));
    assert!(replies[6].to_string().contains("isn't a memory's file"), "{}", replies[6]);

    // The next agent is told what's remembered.
    let replies = mcp(&machine, &thread, &[json!({"method": "initialize", "params": {"protocolVersion": "2025-06-18"}})]);
    let instructions = replies[0]["result"]["instructions"].as_str().unwrap_or_default();
    assert!(instructions.contains("## This project") && instructions.contains("## Everywhere"), "{instructions}");
    assert!(instructions.contains("(user-writes-british-english.md) — one line"), "{instructions}");

    // Off, each agent keeps its own memory, and Silt gives none.
    fs::write(machine.silt_home.join("memory.json"), r#"{"share":false}"#).expect("write");
    let replies = mcp(
        &machine,
        &thread,
        &[json!({"method": "initialize", "params": {"protocolVersion": "2025-06-18"}}), json!({"method": "tools/list"})],
    );
    assert!(!replies[0]["result"]["instructions"].as_str().unwrap_or_default().contains("# Memory"));
    assert!(!names(&replies[1]).iter().any(|name| name.starts_with("silt_memory")), "{:?}", names(&replies[1]));
}

/// Claude Code's memory folder of a machine's clone, which agents share.
fn shared_folder(machine: &Machine) -> std::path::PathBuf {
    let slug: String =
        machine.repo.to_string_lossy().chars().map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' }).collect();
    machine.claude_dir.join("projects").join(slug).join("memory")
}

#[test]
fn a_projects_memory_follows_its_person_to_their_other_machines() {
    let root = tempfile::tempdir().expect("temp dir");
    let origin = origin(root.path());
    let server = Server::start(&root.path().join("server"));
    let laptop = Machine::new(root.path(), "laptop", &origin, &server);
    let desktop = Machine::new(root.path(), "desktop", &origin, &server);
    laptop.silt(&["claude"]);
    let on_laptop = shared_folder(&laptop);
    fs::create_dir_all(&on_laptop).expect("dir");
    fs::write(on_laptop.join("MEMORY.md"), "- [Gate](project-gate.md) — CI runs it\n").expect("write");
    fs::write(on_laptop.join("project-gate.md"), "---\nname: Gate\nmetadata:\n  type: project\n---\n\nCI runs the gate.\n")
        .expect("write");
    laptop.web("GET", "/api/memory", None);

    desktop.silt(&["claude"]);
    desktop.web("GET", "/api/memory", None);
    let on_desktop = shared_folder(&desktop);
    assert!(
        eventually(|| fs::read_to_string(on_desktop.join("project-gate.md")).is_ok_and(|text| text.contains("CI runs the gate."))),
        "the laptop's memory reaches the desktop\nlaptop:\n{}\ndesktop:\n{}",
        laptop.daemon_log(),
        desktop.daemon_log()
    );

    fs::write(on_desktop.join("feedback-tests.md"), "---\nname: Tests\nmetadata:\n  type: feedback\n---\n\nA real store.\n")
        .expect("write");
    assert!(
        eventually(|| on_laptop.join("feedback-tests.md").exists()),
        "and the desktop's comes back\nlaptop:\n{}\ndesktop:\n{}",
        laptop.daemon_log(),
        desktop.daemon_log()
    );
    assert!(on_desktop.join(".git").is_dir(), "the desktop's folder is the memory thread's checkout");
    for machine in [&laptop, &desktop] {
        assert!(!machine.stdout(&["log"]).contains("silt:memory"), "a memory is no thread to list");
    }

    // Someone else working on the same project gets none of it.
    let other = Machine::new_for(root.path(), "theirs", "someone", &origin, &server);
    other.silt(&["claude"]);
    other.web("GET", "/api/memory", None);
    let on_theirs = shared_folder(&other);
    assert!(eventually(|| on_theirs.join(".git").is_dir()), "their own memory gets a thread of its own\n{}", other.daemon_log());
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert!(!on_theirs.join("project-gate.md").exists() && !on_theirs.join("feedback-tests.md").exists());
}

/// Two machines that start at once may each make the project's memory
/// thread before hearing of the other's; they still end up sharing one.
#[test]
fn two_machines_starting_at_once_end_up_sharing_one_memory() {
    let root = tempfile::tempdir().expect("temp dir");
    let origin = origin(root.path());
    let server = Server::start(&root.path().join("server"));
    let laptop = Machine::new(root.path(), "laptop", &origin, &server);
    let desktop = Machine::new(root.path(), "desktop", &origin, &server);
    let (on_laptop, on_desktop) = (shared_folder(&laptop), shared_folder(&desktop));
    for (folder, name, body) in
        [(&on_laptop, "project-gate.md", "CI runs the gate."), (&on_desktop, "feedback-tests.md", "A real store.")]
    {
        fs::create_dir_all(folder).expect("dir");
        fs::write(folder.join(name), format!("---\nname: {name}\nmetadata:\n  type: project\n---\n\n{body}\n")).expect("write");
    }
    std::thread::scope(|scope| {
        for machine in [&laptop, &desktop] {
            scope.spawn(move || {
                machine.silt(&["claude"]);
                machine.web("GET", "/api/memory", None);
            });
        }
    });

    for (folder, name, body) in [
        (&on_desktop, "project-gate.md", "CI runs the gate."),
        (&on_laptop, "feedback-tests.md", "A real store."),
        (&on_laptop, "project-gate.md", "CI runs the gate."),
        (&on_desktop, "feedback-tests.md", "A real store."),
    ] {
        assert!(
            eventually(|| fs::read_to_string(folder.join(name)).is_ok_and(|text| text.contains(body))),
            "{name} in {}\nlaptop:\n{}\ndesktop:\n{}",
            folder.display(),
            laptop.daemon_log(),
            desktop.daemon_log()
        );
    }
}
