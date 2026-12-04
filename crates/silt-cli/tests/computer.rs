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
    assert_eq!(replies[2]["result"]["isError"], true, "{}", replies[2]);

    let forged = exchange(
        &laptop,
        &["mcp", "--thread", &thread, "--computer", "openai", "--token", "not-a-token"],
        &[json!({"method": "tools/call", "params": {"name": "computer", "arguments": {"actions": [{"type": "screenshot"}]}}})],
    );
    let said = forged[0]["result"]["content"][0]["text"].as_str().unwrap_or_default();
    assert!(said.contains("this run's token isn't known here"), "{said}");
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
