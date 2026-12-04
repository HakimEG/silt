//! OpenCode: sessions live in its SQLite database, so Silt reads them
//! through `opencode export <id>` and writes them back with
//! `opencode import` (docs/research/agents.md). Each finished message and
//! part becomes one record: `{"session": …}`, `{"message": …}` or
//! `{"part": …}`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

use crate::conventions::NativeConventions;
use crate::{
    Agent, AgentError, Capture, CheckedSession, Entry, Found, Launch, LaunchPlan, Mark, OnDisk, Read, Reader, Rewrites,
    SessionIds, Start, Task, TaskKind, TaskStatus,
};

pub const AGENT: &str = "opencode";

/// Runs `opencode` and returns its output. The output goes through a file:
/// OpenCode cuts its output short when writing large amounts to a pipe. It
/// holds a conversation, so the file is private to this user, unique to
/// this call, and never one someone planted.
fn opencode(args: &[&str], cwd: Option<&Path>) -> Result<Vec<u8>, AgentError> {
    let launch = Launch::new("opencode");
    let output = tempfile::Builder::new().prefix("silt-opencode-").suffix(".out").tempfile()?;
    let mut command = Command::new(&launch.program);
    command.args(args).stdin(Stdio::null()).stdout(output.reopen()?).stderr(Stdio::piped());
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    silt_os::own_group_std(&mut command);
    let failed = |stderr: String| AgentError::OpenCode { command: args.first().unwrap_or(&"").to_string(), stderr };
    let mut child = command.spawn()?;
    let mut stderr = child.stderr.take();
    let read_stderr = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(pipe) = stderr.as_mut() {
            let _ = io::Read::read_to_end(pipe, &mut bytes);
        }
        String::from_utf8_lossy(&bytes).trim().to_owned()
    });
    let deadline = std::time::Instant::now() + OPENCODE_WAIT;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if std::time::Instant::now() >= deadline {
            silt_os::kill_tree(child.id());
            let _ = child.wait();
            return Err(failed(format!("gave up after {}s", OPENCODE_WAIT.as_secs())));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let stderr = read_stderr.join().unwrap_or_default();
    if status.success() { Ok(fs::read(output.path())?) } else { Err(failed(stderr)) }
}

/// How long one `opencode` call may take. It starts its whole runtime each
/// time, a few seconds, and may hang offline; whoever waits on it, such as
/// a stopping daemon, mustn't wait forever.
const OPENCODE_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// The records of an export that are worth keeping: the session, every
/// message, and the parts that are finished.
pub fn export_records(export: &Value) -> Vec<String> {
    let mut records = Vec::new();
    if let Some(info) = export.get("info") {
        records.push(json!({ "session": info }).to_string());
    }
    for message in export.get("messages").and_then(Value::as_array).into_iter().flatten() {
        if let Some(info) = message.get("info") {
            records.push(json!({ "message": info }).to_string());
        }
        for part in message.get("parts").and_then(Value::as_array).into_iter().flatten() {
            if part_finished(part) {
                records.push(json!({ "part": part }).to_string());
            }
        }
    }
    records
}

fn part_finished(part: &Value) -> bool {
    match part.get("type").and_then(Value::as_str) {
        Some("text" | "reasoning") => {
            part.pointer("/time/end").is_some() || part.get("time").is_none() || part.get("synthetic").is_some()
        }
        Some("tool") => matches!(part.pointer("/state/status").and_then(Value::as_str), Some("completed" | "error")),
        _ => true,
    }
}

/// What makes a record distinct: one session and message record per id,
/// and each part once.
pub fn key(line: &str) -> Option<String> {
    let value: Value = serde_json::from_str(line).ok()?;
    let (kind, object) = value.as_object()?.iter().next()?;
    match kind.as_str() {
        "session" => Some("session".into()),
        "message" | "part" => Some(format!("{kind}:{}", object.get("id")?.as_str()?)),
        _ => None,
    }
}

/// Reads records, remembering each message's role for its parts.
#[derive(Default)]
pub struct OpenCodeReader {
    roles: HashMap<String, String>,
}

impl Reader for OpenCodeReader {
    fn push(&mut self, line: &str) -> Read {
        let mut read = Read::default();
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Read::unparseable();
        };
        if let Some(message) = value.get("message") {
            let role = message.get("role").and_then(Value::as_str).unwrap_or_default().to_owned();
            if role == "user" {
                read.marks.push(Mark::PromptSubmitted);
            }
            if let Some(id) = message.get("id").and_then(Value::as_str) {
                self.roles.insert(id.to_owned(), role);
            }
            read.entries.push(Entry::Other { kind: "message".into() });
            return read;
        }
        let Some(part) = value.get("part") else {
            read.entries.push(Entry::Other { kind: "session".into() });
            return read;
        };
        let field = |key: &str| part.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
        let role =
            part.get("messageID").and_then(Value::as_str).and_then(|id| self.roles.get(id)).map_or("assistant", String::as_str);
        match field("type").as_str() {
            "text" if part.get("synthetic").and_then(Value::as_bool) == Some(true) => match reported(&field("text")) {
                Some(task) => read.entries.push(Entry::Task(task)),
                None => read.entries.push(Entry::Other { kind: "synthetic".into() }),
            },
            "text" if role == "user" => read.entries.push(Entry::user(field("text"))),
            "text" => read.entries.push(Entry::Assistant { text: field("text") }),
            "reasoning" => read.entries.push(Entry::Thinking { text: field("text") }),
            "tool" => {
                let id = field("callID");
                let state = part.get("state").cloned().unwrap_or(Value::Null);
                let output = state
                    .get("output")
                    .or_else(|| state.get("error"))
                    .map(|value| value.as_str().map_or_else(|| value.to_string(), str::to_owned))
                    .unwrap_or_default();
                let tool = field("tool");
                let task = started(&id, &tool, &state);
                read.marks.push(Mark::ToolStarted { tool_use_id: id.clone(), tool: tool.clone() });
                read.marks.push(Mark::ToolFinished { tool_use_id: id.clone() });
                read.entries.push(Entry::ToolCall {
                    id: id.clone(),
                    name: tool,
                    input: state.get("input").cloned().unwrap_or(Value::Null),
                    kind: None,
                });
                read.entries.push(Entry::ToolResult {
                    tool_use_id: id,
                    text: output,
                    is_error: state.get("status").and_then(Value::as_str) == Some("error"),
                });
                read.entries.extend(task.map(Entry::Task));
            }
            "compaction" => read.entries.push(Entry::Compaction { summary: None }),
            "step-finish" if field("reason") == "stop" => {
                read.marks.push(Mark::Stopped);
                read.entries.push(Entry::Other { kind: "step-finish".into() });
            }
            other => read.entries.push(Entry::Other { kind: other.to_owned() }),
        }
        read
    }
}

/// The child session a `task` (or `subagent`) call runs, or the shell a
/// command left in the background, from the call's state.
fn started(call: &str, tool: &str, state: &Value) -> Option<Task> {
    let metadata = state.get("metadata");
    let from = |keys: &[&str]| {
        keys.iter().find_map(|key| metadata.and_then(|metadata| metadata.get(*key)).and_then(Value::as_str).map(str::to_owned))
    };
    let (id, kind) = match tool {
        "task" | "subagent" => (from(&["sessionId", "sessionID"])?, TaskKind::Subagent),
        _ => (from(&["shellID", "shellId"])?, TaskKind::Background),
    };
    // A subagent in the background goes on after its call answers: 1.x
    // says `background`, 2.x, whose subagents all run so, `status`.
    let background = metadata.and_then(|metadata| metadata.get("background")).and_then(Value::as_bool) == Some(true)
        || from(&["status"]).as_deref() == Some("running");
    let status = match state.get("status").and_then(Value::as_str) {
        Some("error") => TaskStatus::Failed,
        Some("completed") if kind == TaskKind::Subagent && !background => TaskStatus::Completed,
        _ => TaskStatus::Running,
    };
    Some(Task { id, call: Some(call.to_owned()), kind: Some(kind), status, side: None, summary: None })
}

/// What OpenCode tells the agent once a background subagent or shell
/// ends, with what it said inside: 2.x up to 2.3 says
/// `<subagent sessionID="…" state="completed" …>` or
/// `<shell id="…" state="error" …>`, 2.4 on
/// `<background-result kind="subagent" sessionID="…" state="…" …>`, and
/// 1.x `<task id="…" state="…">`, its summary and its result.
fn reported(text: &str) -> Option<Task> {
    let (tag, rest) = text.trim_start().strip_prefix('<')?.split_once(' ')?;
    let head = &rest[..rest.find('>')?];
    let attribute = |name: &str| {
        let start = format!(" {head}").find(&format!(" {name}=\""))? + name.len() + 2;
        Some(head[start..start + head[start..].find('"')?].to_owned())
    };
    let (kind, id) = match tag {
        "subagent" => (TaskKind::Subagent, attribute("sessionID")?),
        "background-result" if attribute("kind").as_deref() == Some("subagent") => (TaskKind::Subagent, attribute("sessionID")?),
        "task" => (TaskKind::Subagent, attribute("id")?),
        "shell" | "background-result" => (TaskKind::Background, attribute("id")?),
        _ => return None,
    };
    let status = attribute("state").map_or(TaskStatus::Completed, |state| match state.as_str() {
        "error" => TaskStatus::Failed,
        other => TaskStatus::parse(other),
    });
    let body = rest[head.len() + 1..].rsplit_once("</").map_or("", |(body, _)| body).trim();
    let summary =
        attribute("description").or_else(|| attribute("command")).or_else(|| within(body, "summary").map(str::to_owned));
    let body = within(body, "task_result").or_else(|| within(body, "task_error")).unwrap_or(body);
    let summary = match (summary, body.is_empty()) {
        (Some(summary), false) => Some(format!("{summary}\n\n{body}")),
        (Some(summary), true) => Some(summary),
        (None, false) => Some(body.to_owned()),
        (None, true) => None,
    };
    Some(Task { id, call: None, kind: Some(kind), status, side: None, summary })
}

/// What `<tag>` holds in `text`, as 1.x reports wrap their summary and result.
fn within<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let start = text.find(&format!("<{tag}>"))? + tag.len() + 2;
    Some(text[start..start + text[start..].find(&format!("</{tag}>"))?].trim())
}

/// The export restoring `session` imports. A fork's records get ids of
/// their own, as OpenCode keeps one copy of each id.
pub fn restored_export(root: &Path, cwd: &Path, session: &CheckedSession) -> Value {
    let mut rewrites = Rewrites::new(session, None, &cwd.to_string_lossy(), &root.to_string_lossy());
    if !session.former_ids.contains(&session.id) {
        for id in record_ids(&session.main) {
            let new = forked_id(&id, &session.id);
            rewrites = rewrites.with(&id, &new);
        }
    }
    let lines: Vec<String> = session.main.iter().map(|line| rewrites.apply(line)).collect();
    export_from_records(&lines)
}

/// Rebuilds an export from records, in the order they were recorded.
pub fn export_from_records(lines: &[String]) -> Value {
    let mut info = Value::Null;
    let mut order: Vec<String> = Vec::new();
    let mut messages: HashMap<String, Value> = HashMap::new();
    let mut parts: HashMap<String, Vec<Value>> = HashMap::new();
    let mut seen_parts: HashSet<String> = HashSet::new();
    for line in lines {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(session) = value.get("session") {
            info = session.clone();
        } else if let Some(message) = value.get("message") {
            let id = message.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
            if !messages.contains_key(&id) {
                order.push(id.clone());
            }
            messages.insert(id, message.clone());
        } else if let Some(part) = value.get("part") {
            let id = part.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
            let message = part.get("messageID").and_then(Value::as_str).unwrap_or_default().to_owned();
            if seen_parts.insert(id) {
                parts.entry(message).or_default().push(part.clone());
            }
        }
    }
    let messages: Vec<Value> =
        order.into_iter().map(|id| json!({"info": messages[&id], "parts": parts.remove(&id).unwrap_or_default()})).collect();
    json!({"info": info, "messages": messages})
}

const ID_TAIL: usize = 14;
const BASE62: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// OpenCode ids are a prefix, twelve hex digits of time and fourteen random
/// characters. A fork keeps the time, so ordering holds, and gets a new
/// random tail derived from the fork's session id.
fn forked_id(id: &str, salt: &str) -> String {
    let keep = id.len().saturating_sub(ID_TAIL);
    // Ids come from recorded lines, so possibly not ASCII.
    let keep = (0..=keep).rev().find(|at| id.is_char_boundary(*at)).unwrap_or(0);
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut tail = String::new();
    for byte in id.bytes().chain(salt.bytes()) {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    }
    for _ in 0..ID_TAIL {
        hash = (hash ^ (hash >> 29)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        tail.push(char::from(BASE62[usize::try_from(hash % 62).expect("small")]));
    }
    format!("{}{tail}", &id[..keep])
}

/// Message and part ids in the records, to give a fork fresh ones: the
/// database keys them globally.
fn record_ids(lines: &[String]) -> Vec<String> {
    let mut ids = Vec::new();
    for line in lines {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        for pointer in ["/message/id", "/part/id"] {
            if let Some(id) = value.pointer(pointer).and_then(Value::as_str) {
                ids.push(id.to_owned());
            }
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

/// The OpenCode adapter.
pub struct OpenCode;

impl Agent for OpenCode {
    fn model_apis(&self) -> &'static [crate::ModelApi] {
        &crate::OPENCODE_APIS
    }
    fn model_hosts(&self) -> &'static [&'static str] {
        &["api.anthropic.com", "api.openai.com", "generativelanguage.googleapis.com", "openrouter.ai", "models.dev"]
    }
    fn homes(&self, home: &Path, _env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
        [".local/share/opencode", ".config/opencode", ".local/state/opencode"].iter().map(|dir| home.join(dir)).collect()
    }

    fn sign_in(&self, home: &Path, _env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
        vec![home.join(".local/share/opencode/auth.json")]
    }

    fn memory_stores(
        &self,
        home: &Path,
        env: &dyn Fn(&str) -> Option<String>,
        project: Option<&Path>,
    ) -> Vec<crate::memory::Store> {
        use crate::memory::{Kind, Scope, Store};
        if project.is_some() {
            return Vec::new();
        }
        let config = env("OPENCODE_CONFIG_DIR")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .or_else(|| env("XDG_CONFIG_HOME").filter(|dir| !dir.is_empty()).map(|dir| PathBuf::from(dir).join("opencode")))
            .unwrap_or_else(|| home.join(".config/opencode"));
        vec![Store::new(Scope::Everywhere, Kind::Rules, config.join("AGENTS.md"))]
    }

    fn id(&self) -> &'static str {
        AGENT
    }

    fn command(&self) -> &'static str {
        "opencode"
    }

    fn display_name(&self) -> &'static str {
        "OpenCode"
    }

    fn native(&self) -> NativeConventions {
        NativeConventions {
            rules: &["AGENTS.md", "CLAUDE.md"],
            skill_dirs: &[".opencode/skills", ".claude/skills", ".agents/skills"],
            personal_skills: false,
            given_skills: false,
        }
    }

    fn reader(&self) -> Box<dyn Reader> {
        Box::<OpenCodeReader>::default()
    }

    fn session_ids(&self) -> SessionIds {
        SessionIds::Discovered
    }

    fn transcript(&self, _cwd: &Path, id: &str) -> Option<PathBuf> {
        Some(PathBuf::from(format!("opencode:{id}")))
    }

    fn discover(&self, cwd: &Path, since_ms: i64, known: &[String]) -> Option<Found> {
        let listed = opencode(&["session", "list", "--format", "json"], Some(cwd)).ok()?;
        let start = listed.iter().position(|byte| *byte == b'[')?;
        let sessions: Vec<Value> = serde_json::from_slice(&listed[start..]).ok()?;
        let cwd = cwd.to_string_lossy();
        sessions
            .into_iter()
            .filter(|session| session.get("directory").and_then(Value::as_str) == Some(&*cwd))
            .filter(|session| session.get("created").and_then(Value::as_i64).is_some_and(|created| created >= since_ms))
            .filter_map(|session| session.get("id").and_then(Value::as_str).map(str::to_owned))
            .find(|id| !known.contains(id))
            .map(|id| Found { transcript: PathBuf::from(format!("opencode:{id}")), id })
    }

    fn on_disk(&self, dirs: &[PathBuf]) -> Vec<OnDisk> {
        let mut found: Vec<OnDisk> = Vec::new();
        for dir in dirs.iter().filter(|dir| dir.is_dir()) {
            let Ok(listed) = opencode(&["session", "list", "--format", "json"], Some(dir)) else {
                continue;
            };
            let Some(start) = listed.iter().position(|byte| *byte == b'[') else {
                continue;
            };
            let sessions: Vec<Value> = serde_json::from_slice(&listed[start..]).unwrap_or_default();
            for session in sessions {
                let Some(id) = session.get("id").and_then(Value::as_str).filter(|id| crate::is_safe_id(id)) else {
                    continue;
                };
                if found.iter().any(|known| known.id == id) {
                    continue;
                }
                found.push(OnDisk {
                    id: id.to_owned(),
                    transcript: PathBuf::from(format!("opencode:{id}")),
                    cwd: session.get("directory").and_then(Value::as_str).map(PathBuf::from),
                    started_ms: session.get("created").and_then(Value::as_i64),
                });
            }
        }
        found.sort_by(|a, b| a.started_ms.cmp(&b.started_ms).then_with(|| a.id.cmp(&b.id)));
        found
    }

    fn capture(&self) -> Capture {
        Capture::Snapshot
    }

    fn snapshot(&self, found: &Found, cwd: &Path) -> Result<Vec<String>, AgentError> {
        let bytes = opencode(&["export", &found.id], Some(cwd).filter(|cwd| cwd.is_dir()))?;
        let start = bytes.iter().position(|byte| *byte == b'{').unwrap_or(0);
        let export: Value = serde_json::from_slice(&bytes[start..]).map_err(AgentError::Export)?;
        Ok(export_records(&export))
    }

    fn record_key(&self, line: &str) -> Option<String> {
        key(line)
    }

    fn fork_id(&self, from: &str) -> String {
        forked_id(from, &crate::now_ms().to_string())
    }

    fn restore(&self, root: &Path, cwd: &Path, session: &CheckedSession) -> Result<PathBuf, AgentError> {
        let export = restored_export(root, cwd, session);
        let mut file = tempfile::Builder::new().prefix("silt-opencode-").suffix(".json").tempfile()?;
        io::Write::write_all(&mut file, export.to_string().as_bytes())?;
        opencode(&["import", &file.path().to_string_lossy()], Some(cwd))?;
        Ok(PathBuf::from(format!("opencode:{}", session.id)))
    }

    fn launch(&self, plan: &LaunchPlan) -> Result<Launch, AgentError> {
        let mut launch = Launch::new(self.command());
        match &plan.start {
            Start::Resume { id, .. } => {
                launch.arg("--session").arg(id);
            }
            Start::Primed { prompt, .. } => {
                launch.arg("--prompt").arg(prompt);
            }
            Start::New { .. } => {}
        }
        let servers: serde_json::Map<String, Value> = plan
            .servers()
            .map(|(name, server)| {
                let command: Vec<String> =
                    std::iter::once(server.command.to_string_lossy().into_owned()).chain(server.args.iter().cloned()).collect();
                (name.to_owned(), json!({"type": "local", "command": command, "enabled": true}))
            })
            .collect();
        let mut config = json!({ "mcp": servers });
        if let Some(instructions) = &plan.instructions {
            fs::create_dir_all(&plan.scratch)?;
            let file = plan.scratch.join("opencode-instructions.md");
            fs::write(&file, instructions)?;
            config["instructions"] = json!([file]);
        }
        launch.env("OPENCODE_CONFIG_CONTENT", config.to_string());
        for arg in &plan.args {
            launch.arg(arg);
        }
        Ok(launch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn export() -> Value {
        json!({
            "info": {"id": "ses_3b6b63d04ffee8Yin4du7J6fyU", "directory": "/w/repo", "title": "t"},
            "messages": [
                {"info": {"id": "msg_c4949c2fd001MQcUSXA3sXpVlA", "role": "user", "sessionID": "ses_3b6b63d04ffee8Yin4du7J6fyU"},
                 "parts": [{"id": "prt_c4949c2fd0026rVbItfVNFab", "messageID": "msg_c4949c2fd001MQcUSXA3sXpVlA", "type": "text", "text": "List files"}]},
                {"info": {"id": "msg_c4949c30b0015PXEwqN1S2BvDp", "role": "assistant", "sessionID": "ses_3b6b63d04ffee8Yin4du7J6fyU", "path": {"cwd": "/w/repo"}},
                 "parts": [
                    {"id": "prt_a", "messageID": "msg_c4949c30b0015PXEwqN1S2BvDp", "type": "step-start"},
                    {"id": "prt_b", "messageID": "msg_c4949c30b0015PXEwqN1S2BvDp", "type": "tool", "callID": "c1", "tool": "glob", "state": {"status": "completed", "input": {"pattern": "*"}, "output": "/w/repo/a.md"}},
                    {"id": "prt_c", "messageID": "msg_c4949c30b0015PXEwqN1S2BvDp", "type": "tool", "callID": "c2", "tool": "read", "state": {"status": "running", "input": {}}},
                    {"id": "prt_d", "messageID": "msg_c4949c30b0015PXEwqN1S2BvDp", "type": "text", "text": "One file.", "time": {"start": 1, "end": 2}},
                    {"id": "prt_e", "messageID": "msg_c4949c30b0015PXEwqN1S2BvDp", "type": "step-finish", "reason": "stop"}
                 ]}
            ]
        })
    }

    #[test]
    fn records_skip_unfinished_parts_and_read_as_a_conversation() {
        let records = export_records(&export());
        assert_eq!(records.len(), 8, "the running tool call waits");
        assert_eq!(key(&records[0]).as_deref(), Some("session"));
        assert_eq!(key(&records[2]).as_deref(), Some("part:prt_c4949c2fd0026rVbItfVNFab"));
        let mut reader = OpenCodeReader::default();
        let reads: Vec<Read> = records.iter().map(|line| reader.push(line)).collect();
        let entries: Vec<Entry> =
            reads.iter().flat_map(|read| read.entries.clone()).filter(|entry| !matches!(entry, Entry::Other { .. })).collect();
        assert_eq!(entries[0], Entry::User { text: "List files".into() });
        assert!(matches!(&entries[1], Entry::ToolCall { name, .. } if name == "glob"));
        assert_eq!(entries[3], Entry::Assistant { text: "One file.".into() });
        assert!(reads.last().expect("reads").marks.contains(&Mark::Stopped));
    }

    #[test]
    fn a_task_call_and_a_report_name_the_work_left_running() {
        let state = json!({"status": "running", "input": {"description": "look"}, "metadata": {"sessionId": "ses_child"}});
        let task = started("c1", "task", &state).expect("a subagent");
        assert_eq!((task.id.as_str(), task.kind, task.status), ("ses_child", Some(TaskKind::Subagent), TaskStatus::Running));
        assert!(started("c2", "bash", &json!({"status": "completed"})).is_none());
        let shell = reported("<shell id=\"job-1\" state=\"error\" command=\"npm test\">1 failed</shell>").expect("a shell");
        assert_eq!(
            (shell.id.as_str(), shell.status, shell.summary.as_deref()),
            ("job-1", TaskStatus::Failed, Some("npm test\n\n1 failed"))
        );
        let child = reported("<subagent sessionID=\"ses_child\" state=\"completed\" description=\"look\">found it</subagent>");
        assert_eq!(child.map(|task| (task.id, task.status)), Some(("ses_child".into(), TaskStatus::Completed)));
        assert!(reported("plain text").is_none());
        let current = reported(
            "<background-result kind=\"subagent\" sessionID=\"ses_child\" state=\"cancelled\" description=\"look\">stopped</background-result>",
        );
        assert_eq!(
            current.map(|task| (task.id, task.kind, task.status)),
            Some(("ses_child".into(), Some(TaskKind::Subagent), TaskStatus::Stopped))
        );
        let one = reported(
            "<task id=\"ses_child\" state=\"completed\"><summary>Background task completed: look</summary><task_result>found it</task_result></task>",
        );
        assert_eq!(
            one.map(|task| (task.id, task.status, task.summary)),
            Some(("ses_child".into(), TaskStatus::Completed, Some("Background task completed: look\n\nfound it".into())))
        );
    }

    #[test]
    fn a_subagent_in_the_background_runs_on_after_its_call_answers() {
        let two = json!({"status": "completed", "metadata": {"sessionID": "ses_child", "status": "running"}});
        assert_eq!(started("c1", "subagent", &two).map(|task| task.status), Some(TaskStatus::Running));
        let one = json!({"status": "completed", "metadata": {"sessionId": "ses_child", "background": true}});
        assert_eq!(started("c1", "task", &one).map(|task| task.status), Some(TaskStatus::Running));
        let waited = json!({"status": "completed", "metadata": {"sessionId": "ses_child"}});
        assert_eq!(started("c1", "task", &waited).map(|task| task.status), Some(TaskStatus::Completed));
    }

    #[test]
    fn records_rebuild_the_export() {
        let rebuilt = export_from_records(&export_records(&export()));
        assert_eq!(rebuilt["info"]["id"], "ses_3b6b63d04ffee8Yin4du7J6fyU");
        assert_eq!(rebuilt["messages"].as_array().expect("messages").len(), 2);
        assert_eq!(rebuilt["messages"][1]["parts"].as_array().expect("parts").len(), 4);
    }

    #[test]
    fn forked_ids_keep_their_time_and_shape() {
        let id = "msg_c4949c2fd001MQcUSXA3sXpVlA";
        let fork = forked_id(id, "ses_new");
        assert_eq!(fork.len(), id.len());
        assert!(fork.starts_with("msg_c4949c2fd001"));
        assert_ne!(fork, id);
        assert_eq!(fork, forked_id(id, "ses_new"));
    }
}
