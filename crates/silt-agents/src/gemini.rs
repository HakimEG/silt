//! Gemini CLI: sessions are append-only JSONL in
//! `~/.gemini/tmp/<project slug>/chats/session-<time>-<id8>.jsonl`. A
//! message is written again whenever it grows, so the reader keys messages
//! by id (docs/research/agents.md).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::conventions::NativeConventions;
use crate::{
    Agent, AgentError, CheckedSession, Entry, Found, Launch, LaunchPlan, Mark, OnDisk, Read, Reader, Restore, Rewrites, Role,
    SessionIds, Start, Task, TaskKind, TaskStatus, Write, translated_text,
};

pub const AGENT: &str = "gemini-cli";

/// The directory holding `.gemini`: `$GEMINI_CLI_HOME` or the home dir.
pub fn home() -> Option<PathBuf> {
    std::env::var_os("GEMINI_CLI_HOME").map(PathBuf::from).or_else(crate::home)
}

fn gemini_dir() -> Option<PathBuf> {
    home().map(|home| home.join(".gemini"))
}

/// The directory holding the run's `.gemini`: its workspace's
/// `GEMINI_CLI_HOME` or `HOME` where it gives one, else this process's.
fn gemini_home(plan: &LaunchPlan) -> Option<PathBuf> {
    plan.given("GEMINI_CLI_HOME").or_else(|| plan.given("HOME")).or_else(home)
}

/// The slug Gemini CLI derives from a project's directory name.
pub fn base_slug(cwd: &Path) -> String {
    let name = cwd.file_name().map(|name| name.to_string_lossy().to_lowercase()).unwrap_or_default();
    let mut slug = String::new();
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-').to_owned();
    if slug.is_empty() { "project".to_owned() } else { slug }
}

fn registry(gemini: &Path) -> Map<String, Value> {
    fs::read_to_string(gemini.join("projects.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.get("projects").and_then(Value::as_object).cloned())
        .unwrap_or_default()
}

/// The project's chats directory if Gemini has registered `cwd`, in its
/// registry or by the owner marker in a project directory, as Gemini
/// itself looks it up.
fn chats_dir(gemini: &Path, cwd: &Path) -> Option<PathBuf> {
    let path = cwd.to_string_lossy();
    let slug = registry(gemini).get(&*path).and_then(Value::as_str).map(str::to_owned).or_else(|| {
        fs::read_dir(gemini.join("tmp")).ok()?.flatten().find_map(|entry| {
            let owner = fs::read_to_string(entry.path().join(".project_root")).ok()?;
            (owner.trim() == path).then(|| entry.file_name().to_string_lossy().into_owned())
        })
    })?;
    Some(gemini.join("tmp").join(slug).join("chats"))
}

/// What Gemini records as a session's `projectHash`: the SHA-256 of the
/// project directory, in hex.
pub fn project_hash(cwd: &Path) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(cwd.to_string_lossy().as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Registers `cwd` the way Gemini CLI does, so a restored session is found
/// where Gemini will look for it.
fn claim_chats_dir(gemini: &Path, cwd: &Path) -> io::Result<PathBuf> {
    if let Some(dir) = chats_dir(gemini, cwd) {
        return Ok(dir);
    }
    let path = cwd.to_string_lossy().into_owned();
    let mut projects = registry(gemini);
    let taken: HashSet<String> = projects.values().filter_map(Value::as_str).map(str::to_owned).collect();
    let base = base_slug(cwd);
    let slug = (0..)
        .map(|n| if n == 0 { base.clone() } else { format!("{base}-{n}") })
        .find(|slug| match fs::read_to_string(gemini.join("tmp").join(slug).join(".project_root")) {
            Ok(owner) => owner.trim() == path,
            Err(_) => !taken.contains(slug),
        })
        .expect("some slug is free");
    for root in ["tmp", "history"] {
        let dir = gemini.join(root).join(&slug);
        fs::create_dir_all(&dir)?;
        fs::write(dir.join(".project_root"), &path)?;
    }
    projects.insert(path, Value::String(slug.clone()));
    let text = json!({ "projects": projects }).to_string();
    let temporary = gemini.join("projects.json.silt");
    fs::write(&temporary, text)?;
    fs::rename(temporary, gemini.join("projects.json"))?;
    Ok(gemini.join("tmp").join(slug).join("chats"))
}

fn session_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|extension| extension == "jsonl")
                && path.file_name().is_some_and(|name| name.to_string_lossy().starts_with("session-"))
        })
        .collect()
}

fn file_session_id(path: &Path) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    let mut line = String::new();
    BufReader::new(file).read_line(&mut line).ok()?;
    let value: Value = serde_json::from_str(&line).ok()?;
    value.get("sessionId")?.as_str().map(str::to_owned)
}

/// Every session in the `.gemini` directory `gemini`, with the project
/// directory its chats belong to and when it started.
pub fn on_disk_in(gemini: &Path) -> Vec<OnDisk> {
    let Ok(slugs) = fs::read_dir(gemini.join("tmp")) else {
        return Vec::new();
    };
    let registered: HashMap<String, String> =
        registry(gemini).into_iter().filter_map(|(path, slug)| Some((slug.as_str()?.to_owned(), path))).collect();
    let mut found = Vec::new();
    for slug in slugs.flatten() {
        let name = slug.file_name().to_string_lossy().into_owned();
        let cwd = fs::read_to_string(slug.path().join(".project_root"))
            .ok()
            .map(|owner| owner.trim().to_owned())
            .or_else(|| registered.get(&name).cloned())
            .map(PathBuf::from);
        for path in session_files(&slug.path().join("chats")) {
            let Some(id) = file_session_id(&path) else {
                continue;
            };
            let first = crate::first_line(&path).unwrap_or_default();
            let started_ms = serde_json::from_str::<Value>(&first)
                .ok()
                .and_then(|start| start.get("startTime")?.as_str().and_then(crate::time::parse_timestamp))
                .or_else(|| crate::record_time(&first));
            found.push(OnDisk { id, transcript: path, cwd: cwd.clone(), started_ms });
        }
    }
    found.sort_by(|a, b| a.started_ms.cmp(&b.started_ms).then_with(|| a.id.cmp(&b.id)));
    found
}

/// The newest session of `cwd` written since `since_ms` in the `.gemini`
/// directory `gemini`, whose id isn't in `known`.
pub fn discover_in(gemini: &Path, cwd: &Path, since_ms: i64, known: &[String]) -> Option<Found> {
    let dir = chats_dir(gemini, cwd)?;
    session_files(&dir)
        .into_iter()
        .filter(|path| crate::modified_ms(path).is_some_and(|modified| modified >= since_ms))
        .filter_map(|path| Some((file_session_id(&path)?, path)))
        .filter(|(id, _)| !known.contains(id))
        .max_by_key(|(_, path)| crate::modified_ms(path))
        .map(|(id, transcript)| Found { id, transcript })
}

/// Writes `session` where the `.gemini` directory `gemini` finds it for
/// `cwd`, with its subagents' sessions.
pub fn restore_into(gemini: &Path, root: &Path, cwd: &Path, session: &CheckedSession) -> Result<PathBuf, AgentError> {
    let dir = claim_chats_dir(gemini, cwd)?;
    let existing = session_files(&dir).into_iter().find(|path| file_session_id(path).as_deref() == Some(&*session.id));
    let restore = plan_restore(&dir, existing, root, cwd, session, crate::now_ms());
    restore.apply()?;
    Ok(restore.transcript)
}

/// The files restoring `session` into the chats directory `dir` writes:
/// over `existing`, the file Gemini has of this id, or else a new one
/// dated `now_ms`.
pub fn plan_restore(
    dir: &Path,
    existing: Option<PathBuf>,
    root: &Path,
    cwd: &Path,
    session: &CheckedSession,
    now_ms: i64,
) -> Restore {
    let path = existing.unwrap_or_else(|| {
        let stamp = crate::time::file_stamp(now_ms);
        let short: String = session.id.chars().take(8).collect();
        dir.join(format!("session-{}-{short}.jsonl", &stamp[..16]))
    });
    let rewrites = Rewrites::new(session, None, &cwd.to_string_lossy(), &root.to_string_lossy());
    let mut restore =
        Restore { transcript: path.clone(), writes: vec![Write::Transcript { path, lines: rewrites.lines(&session.main) }] };
    for (name, lines) in &session.subagents {
        let path = dir.join(&session.id).join(format!("{name}.jsonl"));
        restore.writes.push(Write::Transcript { path, lines: rewrites.lines(lines) });
    }
    restore
}

/// Where the session in `transcript` keeps its subagents' sessions.
fn subagents_dir(transcript: &Path) -> Option<PathBuf> {
    let id = file_session_id(transcript).filter(|id| crate::is_safe_id(id))?;
    Some(transcript.parent()?.join(id))
}

#[derive(Default)]
struct Seen {
    kind: String,
    text: bool,
    thoughts: usize,
    calls: HashSet<String>,
    stopped: bool,
}

/// Folds a session file's records.
#[derive(Default)]
pub struct GeminiReader {
    messages: HashMap<String, Seen>,
    results: HashSet<String>,
    /// Calls whose subagent was already named.
    subagents: HashSet<String>,
}

impl GeminiReader {
    fn result(&mut self, read: &mut Read, id: &str, text: String, is_error: bool) {
        if self.results.insert(id.to_owned()) {
            read.marks.push(Mark::ToolFinished { tool_use_id: id.to_owned() });
            read.entries.push(Entry::ToolResult { tool_use_id: id.to_owned(), text, is_error });
        }
    }
}

impl Reader for GeminiReader {
    fn push(&mut self, line: &str) -> Read {
        let mut read = Read::default();
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Read::unparseable();
        };
        if value.get("id").is_some() {
            self.message(&value, &mut read);
            return read;
        }
        let kind =
            ["$set", "$patch", "$rewindTo", "sessionId"].into_iter().find(|key| value.get(key).is_some()).unwrap_or("unknown");
        read.entries.push(Entry::Other { kind: kind.trim_start_matches('$').to_owned() });
        // An update carries what a message gained, like a copy of it.
        let updates = value.pointer("/$patch/updates").and_then(Value::as_array).cloned().unwrap_or_default();
        for mut update in updates {
            let known =
                update.get("id").and_then(Value::as_str).and_then(|id| self.messages.get(id)).map(|seen| seen.kind.clone());
            if let (Some(kind), Some(fields)) = (known, update.as_object_mut()) {
                fields.entry("type").or_insert(Value::String(kind));
                self.message(&update, &mut read);
            }
        }
        read
    }
}

impl GeminiReader {
    fn message(&mut self, value: &Value, read: &mut Read) {
        let Some(id) = value.get("id").and_then(Value::as_str) else {
            return;
        };
        let kind = value.get("type").and_then(Value::as_str).unwrap_or_default();
        let content = value.get("content");
        // On resume Gemini repeats the tool results of the last turn under
        // `<message id>_response`; they were read with the turn.
        if id.ends_with("_response") {
            read.entries.push(Entry::Other { kind: "replayed".into() });
            return;
        }
        let seen = self.messages.entry(id.to_owned()).or_default();
        kind.clone_into(&mut seen.kind);
        match kind {
            "user" => {
                let responses: Vec<(String, String)> = parts(content)
                    .iter()
                    .filter_map(|part| {
                        let response = part.get("functionResponse")?;
                        Some((
                            response.get("id").and_then(Value::as_str).unwrap_or_default().to_owned(),
                            response_text(response.get("response")),
                        ))
                    })
                    .collect();
                let text = content_text(content);
                if !seen.text && !text.is_empty() {
                    seen.text = true;
                    let trimmed = text.trim_start();
                    if trimmed.starts_with("<session_context>") || trimmed.starts_with("<hook_context>") {
                        read.entries.push(Entry::Other { kind: "context".into() });
                    } else if trimmed.starts_with("<state_snapshot>") {
                        read.entries.push(Entry::Compaction { summary: Some(text) });
                    } else {
                        read.marks.push(Mark::PromptSubmitted);
                        read.entries.push(Entry::user(text));
                    }
                }
                for (call, text) in responses {
                    self.result(read, &call, text, false);
                }
            }
            "gemini" => {
                let thoughts = value.get("thoughts").and_then(Value::as_array).cloned().unwrap_or_default();
                for thought in thoughts.iter().skip(seen.thoughts) {
                    let subject = thought.get("subject").and_then(Value::as_str).unwrap_or_default();
                    let description = thought.get("description").and_then(Value::as_str).unwrap_or_default();
                    read.entries
                        .push(Entry::Thinking { text: format!("{subject}: {description}").trim_matches([' ', ':']).to_owned() });
                }
                seen.thoughts = seen.thoughts.max(thoughts.len());
                let calls = value.get("toolCalls").and_then(Value::as_array).cloned().unwrap_or_default();
                let text = content_text(content);
                if !seen.text && !text.is_empty() {
                    seen.text = true;
                    read.entries.push(Entry::Assistant { text });
                }
                // Gemini writes a reply as it streams and adds its tool calls
                // only once they ran, so a reply without calls ends the turn
                // only once its tokens, which come at the end, are counted.
                let requests_tools = !calls.is_empty() || parts(content).iter().any(|part| part.get("functionCall").is_some());
                if seen.text && !requests_tools && value.get("tokens").is_some() && !seen.stopped {
                    seen.stopped = true;
                    read.marks.push(Mark::Stopped);
                }
                let mut results = Vec::new();
                for call in &calls {
                    let call_id = call.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
                    if seen.calls.insert(call_id.clone()) {
                        let name = call.get("name").and_then(Value::as_str).unwrap_or_default().to_owned();
                        read.marks.push(Mark::ToolStarted { tool_use_id: call_id.clone(), tool: name.clone() });
                        read.entries.push(Entry::ToolCall {
                            id: call_id.clone(),
                            name,
                            input: call.get("args").cloned().unwrap_or(Value::Null),
                            kind: None,
                        });
                    }
                    let agent = call.get("agentId").and_then(Value::as_str).filter(|agent| crate::is_safe_id(agent));
                    if let Some(agent) = agent
                        && self.subagents.insert(call_id.clone())
                    {
                        read.entries.push(Entry::Task(subagent(agent, &call_id, TaskStatus::Running)));
                    }
                    if let Some(result) = call.get("result").filter(|result| !result.is_null()) {
                        let text = parts(Some(result))
                            .iter()
                            .map(|part| response_text(part.pointer("/functionResponse/response")))
                            .collect::<Vec<_>>()
                            .join("\n");
                        let failed = call.get("status").and_then(Value::as_str).is_some_and(|status| status == "error");
                        let background = call.pointer("/args/is_background").and_then(Value::as_bool) == Some(true);
                        results.push((call_id, text, failed, agent.map(str::to_owned), background));
                    }
                }
                for (call, text, failed, agent, background) in results {
                    if self.results.contains(&call) {
                        continue;
                    }
                    let task = match agent {
                        Some(agent) => {
                            Some(subagent(&agent, &call, if failed { TaskStatus::Failed } else { TaskStatus::Completed }))
                        }
                        None if background && !failed => background_pid(&text).map(|pid| Task {
                            id: pid,
                            call: Some(call.clone()),
                            kind: Some(TaskKind::Background),
                            status: TaskStatus::Running,
                            side: None,
                            summary: None,
                        }),
                        None => None,
                    };
                    self.result(read, &call, text, failed);
                    read.entries.extend(task.map(Entry::Task));
                }
            }
            "error" => {
                // The request failed, which ends the turn.
                if !seen.stopped {
                    seen.stopped = true;
                    read.marks.push(Mark::Stopped);
                }
                read.entries.push(Entry::Other { kind: "error".into() });
            }
            other => read.entries.push(Entry::Other { kind: other.to_owned() }),
        }
    }
}

/// News of the subagent `agent` a call started, whose session is the side
/// file of that name.
fn subagent(agent: &str, call: &str, status: TaskStatus) -> Task {
    Task {
        id: agent.to_owned(),
        call: Some(call.to_owned()),
        kind: Some(TaskKind::Subagent),
        status,
        side: Some(agent.to_owned()),
        summary: None,
    }
}

/// The process a command moved to the background runs as, from what
/// `run_shell_command` answers: `Command moved to background (PID: 4242)`.
fn background_pid(text: &str) -> Option<String> {
    let after = &text[text.find("PID:")? + 4..];
    let pid: String = after.trim_start().chars().take_while(char::is_ascii_digit).collect();
    (!pid.is_empty()).then_some(pid)
}

fn parts(content: Option<&Value>) -> Vec<Value> {
    match content {
        Some(Value::Array(parts)) => parts.clone(),
        Some(part @ Value::Object(_)) => vec![part.clone()],
        _ => Vec::new(),
    }
}

/// Text of a message, leaving out thought parts.
fn content_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        other => parts(other)
            .iter()
            .filter(|part| part.get("thought").and_then(Value::as_bool) != Some(true))
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
    }
}

fn response_text(response: Option<&Value>) -> String {
    match response {
        Some(Value::Object(fields)) => match fields.get("output").or_else(|| fields.get("error")) {
            Some(Value::String(text)) => text.clone(),
            Some(other) => other.to_string(),
            None => Value::Object(fields.clone()).to_string(),
        },
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

/// Session lines holding `messages` as plain text. Gemini skips sessions
/// without a `projectHash`.
pub fn session_lines(messages: &[(Role, String)], cwd: &Path, id: &str) -> Vec<String> {
    let timestamp = crate::time::timestamp_now();
    let mut lines = vec![
        json!({"sessionId": id, "projectHash": project_hash(cwd), "startTime": timestamp, "lastUpdated": timestamp, "kind": "main"}).to_string(),
    ];
    for (index, (role, text)) in messages.iter().enumerate() {
        let message = match role {
            Role::User => {
                json!({"id": format!("silt-{index}"), "timestamp": timestamp, "type": "user", "content": [{"text": text}]})
            }
            Role::Assistant => {
                json!({"id": format!("silt-{index}"), "timestamp": timestamp, "type": "gemini", "content": text, "thoughts": []})
            }
        };
        lines.push(message.to_string());
    }
    lines
}

/// The Gemini CLI adapter.
pub struct Gemini;

impl Agent for Gemini {
    fn model_apis(&self) -> &'static [crate::ModelApi] {
        &crate::GEMINI_APIS
    }
    fn model_hosts(&self) -> &'static [&'static str] {
        &["generativelanguage.googleapis.com", "cloudcode-pa.googleapis.com", "oauth2.googleapis.com", "accounts.google.com"]
    }
    fn homes(&self, home: &Path, env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
        let own = crate::home_from(home, env, "GEMINI_CLI_HOME", "").join(".gemini");
        let mut homes = vec![home.join(".gemini")];
        if !homes.contains(&own) {
            homes.push(own);
        }
        homes
    }

    fn sign_in(&self, home: &Path, env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
        self.homes(home, env).into_iter().map(|dir| dir.join("oauth_creds.json")).collect()
    }

    fn memory(&self, home: &Path, env: &dyn Fn(&str) -> Option<String>, cwd: &Path) -> Option<PathBuf> {
        let clone = crate::managed_clone(cwd)?;
        let gemini = crate::home_from(home, env, "GEMINI_CLI_HOME", "").join(".gemini");
        chats_dir(&gemini, &clone).and_then(|chats| chats.parent().map(|dir| dir.join("memory")))
    }

    fn gather_memory(
        &self,
        home: &Path,
        env: &dyn Fn(&str) -> Option<String>,
        cwd: &Path,
        shared: Option<&Path>,
    ) -> io::Result<Vec<String>> {
        // Gemini CLI keys its private memory by the cwd, with no setting to
        // move it, so its folders become links: a managed checkout's to its
        // clone's, and while agents share memory, both to the shared one.
        let Some(clone) = crate::project_root(cwd) else { return Ok(Vec::new()) };
        let managed = crate::managed_clone(cwd).is_some();
        let gemini = crate::home_from(home, env, "GEMINI_CLI_HOME", "").join(".gemini");
        let project_dir = |chats: PathBuf| chats.parent().map(Path::to_path_buf).unwrap_or(chats);
        if shared.is_none() {
            // Not sharing any more: the clone's folder is its own again.
            if let Some(chats) = chats_dir(&gemini, &clone) {
                unlink_memory(&project_dir(chats))?;
            }
            if !managed {
                return Ok(Vec::new());
            }
        }
        let clone_project = project_dir(claim_chats_dir(&gemini, &clone)?);
        let mut gathered = Vec::new();
        let target = match shared {
            Some(shared) => {
                gathered.extend(link_memory(&clone_project, shared)?);
                shared.to_path_buf()
            }
            None => clone_project.join("memory"),
        };
        if managed {
            gathered.extend(link_memory(&project_dir(claim_chats_dir(&gemini, cwd)?), &target)?);
        }
        Ok(gathered)
    }

    fn bring_in_everywhere(
        &self,
        home: &Path,
        env: &dyn Fn(&str) -> Option<String>,
        everywhere: &Path,
        brought: &Path,
    ) -> io::Result<Vec<String>> {
        // Gemini CLI 0.43 and older saved what it learnt about the person
        // under this heading of the person's GEMINI.md.
        let gemini_md = crate::home_from(home, env, "GEMINI_CLI_HOME", "").join(".gemini/GEMINI.md");
        let Ok(text) = fs::read_to_string(gemini_md) else { return Ok(Vec::new()) };
        crate::memory::bring_in_lines(&gemini_added(&text), everywhere, brought)
    }

    fn memory_stores(
        &self,
        home: &Path,
        env: &dyn Fn(&str) -> Option<String>,
        project: Option<&Path>,
    ) -> Vec<crate::memory::Store> {
        use crate::memory::{Kind, Scope, Store};
        let gemini = crate::home_from(home, env, "GEMINI_CLI_HOME", "").join(".gemini");
        match project {
            // Its private memory sits beside the project's chats, once it
            // has registered the project.
            Some(clone) => chats_dir(&gemini, clone)
                .and_then(|chats| chats.parent().map(|dir| dir.join("memory")))
                .map(|dir| Store::new(Scope::Project, Kind::Memory, dir))
                .into_iter()
                .collect(),
            None => vec![Store::new(Scope::Everywhere, Kind::Rules, gemini.join("GEMINI.md"))],
        }
    }

    fn read_only_home(&self, home: &Path, env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
        self.homes(home, env).into_iter().map(|dir| dir.join("settings.json")).collect()
    }

    fn id(&self) -> &'static str {
        AGENT
    }

    fn command(&self) -> &'static str {
        "gemini"
    }

    fn display_name(&self) -> &'static str {
        "Gemini CLI"
    }

    fn native(&self) -> NativeConventions {
        NativeConventions {
            rules: &["GEMINI.md"],
            skill_dirs: &[".agents/skills", ".gemini/skills"],
            personal_skills: true,
            given_skills: false,
        }
    }

    fn reader(&self) -> Box<dyn Reader> {
        Box::<GeminiReader>::default()
    }

    fn session_ids(&self) -> SessionIds {
        SessionIds::Chosen
    }

    /// Subagent sessions, in `chats/<session id>/<subagent id>.jsonl`.
    fn side_transcripts(&self, transcript: &Path) -> Vec<(String, PathBuf)> {
        let Some(dir) = subagents_dir(transcript) else {
            return Vec::new();
        };
        let Ok(entries) = fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut found: Vec<(String, PathBuf)> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "jsonl"))
            .filter_map(|path| Some((path.file_stem()?.to_string_lossy().into_owned(), path.clone())))
            .filter(|(name, _)| crate::is_safe_id(name))
            .collect();
        found.sort();
        found
    }

    fn transcript(&self, cwd: &Path, id: &str) -> Option<PathBuf> {
        let dir = chats_dir(&gemini_dir()?, cwd)?;
        session_files(&dir).into_iter().find(|path| file_session_id(path).as_deref() == Some(id))
    }

    fn discover(&self, cwd: &Path, since_ms: i64, known: &[String]) -> Option<Found> {
        discover_in(&gemini_dir()?, cwd, since_ms, known)
    }

    fn on_disk(&self, _dirs: &[PathBuf]) -> Vec<OnDisk> {
        gemini_dir().map(|gemini| on_disk_in(&gemini)).unwrap_or_default()
    }

    fn restore(&self, root: &Path, cwd: &Path, session: &CheckedSession) -> Result<PathBuf, AgentError> {
        let gemini = gemini_dir().ok_or(AgentError::NoHome)?;
        restore_into(&gemini, root, cwd, session)
    }

    fn translate(&self, entries: &[Entry], cwd: &Path, id: &str) -> Option<Vec<String>> {
        Some(session_lines(&translated_text(entries), cwd, id))
    }

    fn bypass_flag(&self, args: &[String]) -> Option<String> {
        crate::flag_in(args, &["--yolo", "-y"], &[("--approval-mode", &["yolo"])])
    }

    fn sandbox_support(&self) -> crate::SandboxSupport {
        crate::SandboxSupport::Sandbox
    }

    fn launch(&self, plan: &LaunchPlan) -> Result<Launch, AgentError> {
        let mut launch = Launch::new(self.command());
        let mut prompt = None;
        match &plan.start {
            Start::New { id: Some(id) } => {
                launch.arg("--session-id").arg(id);
            }
            Start::New { id: None } => {}
            Start::Resume { id, .. } => {
                launch.arg("--resume").arg(id);
            }
            Start::Primed { id, prompt: text } => {
                if let Some(id) = id {
                    launch.arg("--session-id").arg(id);
                }
                prompt = Some(text.clone());
            }
        }
        // Registered before the run: Gemini's own registration replaces
        // the overlay's copy, which is dropped afterwards.
        claim_chats_dir(&gemini_home(plan).ok_or(AgentError::NoHome)?.join(".gemini"), &plan.cwd)?;
        let overlay = overlay_home(plan)?;
        launch.env("GEMINI_CLI_HOME", overlay);
        if plan.locks.sandbox {
            launch.arg("--sandbox");
        }
        for arg in &plan.args {
            launch.arg(arg);
        }
        if let Some(prompt) = prompt {
            launch.arg("--prompt-interactive").arg(prompt);
        }
        Ok(launch)
    }
}

/// Gemini CLI takes no per-run settings, so it runs with a home of its own
/// that links everything to the real `~/.gemini` except the settings,
/// which add Silt's MCP server, the global context file, which adds the
/// session's instructions, and the project registry, which Gemini replaces
/// by renaming a new file over it. Sessions still land in the real home.
fn overlay_home(plan: &LaunchPlan) -> Result<PathBuf, AgentError> {
    let base = gemini_home(plan).ok_or(AgentError::NoHome)?;
    let real = base.join(".gemini");
    fs::create_dir_all(&real)?;
    let overlay = plan.scratch.join("gemini-home");
    if overlay.exists() {
        fs::remove_dir_all(&overlay)?;
    }
    let dir = overlay.join(".gemini");
    fs::create_dir_all(&dir)?;
    if let Some(agents) = Some(base.join(".agents")).filter(|path| path.exists()) {
        crate::symlink(&agents, &overlay.join(".agents"))?;
    }
    for entry in fs::read_dir(&real)?.flatten() {
        let name = entry.file_name();
        if name != "settings.json" && name != "GEMINI.md" && name != "projects.json" {
            crate::symlink(&entry.path(), &dir.join(&name))?;
        }
    }
    for shared in ["tmp", "history"] {
        let path = real.join(shared);
        if !dir.join(shared).exists() {
            fs::create_dir_all(&path)?;
            crate::symlink(&path, &dir.join(shared))?;
        }
    }
    // Gemini replaces it by renaming a new file over it, so it may be gone.
    match fs::copy(real.join("projects.json"), dir.join("projects.json")) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    let mut settings: Value = fs::read_to_string(real.join("settings.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let servers = settings.as_object_mut().expect("checked above").entry("mcpServers").or_insert_with(|| json!({}));
    if let Some(servers) = servers.as_object_mut() {
        for (name, server) in plan.servers() {
            servers.insert(name.into(), json!({"command": server.command.to_string_lossy(), "args": server.args}));
        }
    }
    fs::write(dir.join("settings.json"), settings.to_string())?;
    let mut context = fs::read_to_string(real.join("GEMINI.md")).unwrap_or_default();
    if let Some(instructions) = &plan.instructions {
        if !context.is_empty() {
            context.push_str("\n\n");
        }
        context.push_str(instructions);
    }
    if !context.is_empty() {
        fs::write(dir.join("GEMINI.md"), context)?;
    }
    Ok(overlay)
}

/// Makes the `memory` folder of the Gemini project folder `project` a link
/// to `target`, after bringing over what it held, which is kept as
/// `memory-before-silt`. Gives the memories brought over.
fn link_memory(project: &Path, target: &Path) -> io::Result<Vec<String>> {
    let own = project.join("memory");
    fs::create_dir_all(target)?;
    let mut gathered = Vec::new();
    match fs::symlink_metadata(&own) {
        Ok(meta) if meta.file_type().is_symlink() => {
            if fs::canonicalize(&own).ok() == fs::canonicalize(target).ok() {
                return Ok(gathered);
            }
            silt_os::unlink(&own)?;
        }
        Ok(_) => {
            let tag = project.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            gathered = crate::memory::merge_into(&own, target, &tag)?.copied;
            let kept = (0..)
                .map(|n| project.join(format!("memory-before-silt{}", if n == 0 { String::new() } else { format!("-{n}") })));
            let kept = kept.into_iter().find(|path| !path.exists()).expect("some name is free");
            fs::rename(&own, kept)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    crate::symlink(target, &own)?;
    Ok(gathered)
}

/// Undoes [`link_memory`] for a clone once agents stop sharing memory: the
/// folder it kept from before is its own again, else an empty one.
fn unlink_memory(project: &Path) -> io::Result<()> {
    let own = project.join("memory");
    if !fs::symlink_metadata(&own).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Ok(());
    }
    silt_os::unlink(&own)?;
    let kept = project.join("memory-before-silt");
    if kept.is_dir() { fs::rename(kept, own) } else { fs::create_dir_all(own) }
}

/// The facts under `## Gemini Added Memories` in a `GEMINI.md`.
fn gemini_added(text: &str) -> Vec<String> {
    let mut lines = text.lines().skip_while(|line| line.trim() != "## Gemini Added Memories").skip(1);
    std::iter::from_fn(|| lines.next())
        .take_while(|line| !line.starts_with("## "))
        .filter_map(|line| line.trim().strip_prefix("- ").map(|fact| fact.trim().to_owned()))
        .filter(|fact| !fact.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn while_agents_share_memory_gemini_reads_and_writes_the_shared_one() {
        let dir = tempfile::tempdir().unwrap();
        let clone = dir.path().join("clone");
        fs::create_dir_all(clone.join(".git")).unwrap();
        let home = dir.path().join("home");
        let gemini = home.join(".gemini");
        let env = |_: &str| None;
        // What Gemini CLI kept of the clone before Silt.
        let own = claim_chats_dir(&gemini, &clone).unwrap().parent().unwrap().join("memory");
        fs::create_dir_all(&own).unwrap();
        fs::write(own.join("MEMORY.md"), "- [Lint](lint.md) — clippy first\n").unwrap();
        fs::write(own.join("lint.md"), "Run clippy first.").unwrap();
        let shared = dir.path().join("claude/projects/-clone/memory");

        assert_eq!(Gemini.gather_memory(&home, &env, &clone, Some(&shared)).unwrap(), ["lint.md"]);
        assert_eq!(fs::read_to_string(shared.join("lint.md")).unwrap(), "Run clippy first.");
        assert_eq!(fs::canonicalize(&own).unwrap(), fs::canonicalize(&shared).unwrap(), "Gemini reads the shared memory");
        assert!(Gemini.gather_memory(&home, &env, &clone, Some(&shared)).unwrap().is_empty());

        // Off, the clone's own folder is its own again.
        Gemini.gather_memory(&home, &env, &clone, None).unwrap();
        assert!(!fs::symlink_metadata(&own).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_to_string(own.join("lint.md")).unwrap(), "Run clippy first.");
    }

    #[test]
    fn what_gemini_added_about_the_person_is_brought_in_once() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        fs::create_dir_all(home.join(".gemini")).unwrap();
        fs::write(
            home.join(".gemini/GEMINI.md"),
            "# My rules\n\n- Be brief.\n\n## Gemini Added Memories\n- I prefer pnpm over npm\n- My name is Alex\n\n## Later\n- not a memory\n",
        )
        .unwrap();
        assert_eq!(
            gemini_added(&fs::read_to_string(home.join(".gemini/GEMINI.md")).unwrap()),
            ["I prefer pnpm over npm", "My name is Alex"]
        );
        let (everywhere, brought) = (dir.path().join("everywhere"), dir.path().join("brought.json"));
        let env = |_: &str| None;
        let written = Gemini.bring_in_everywhere(&home, &env, &everywhere, &brought).unwrap();
        assert_eq!(written, ["user-i-prefer-pnpm-over-npm.md", "user-my-name-is-alex.md"]);
        fs::remove_file(everywhere.join("user-my-name-is-alex.md")).unwrap();
        assert!(
            Gemini.bring_in_everywhere(&home, &env, &everywhere, &brought).unwrap().is_empty(),
            "once, even when forgotten since"
        );
    }

    #[test]
    fn a_managed_checkout_reads_its_clones_private_memory() {
        let dir = tempfile::tempdir().unwrap();
        let clone = dir.path().join("clone");
        let git_dir = clone.join(".git/silt/clones/t1.git");
        let checkout = clone.join(".silt/checkouts/t1");
        fs::create_dir_all(&git_dir).unwrap();
        fs::create_dir_all(&checkout).unwrap();
        fs::write(checkout.join(".git"), format!("gitdir: {}\n", git_dir.display())).unwrap();
        let home = dir.path().join("home");
        let gemini = home.join(".gemini");
        // What the checkout's own folder held before Silt linked it.
        let own = claim_chats_dir(&gemini, &checkout).unwrap().parent().unwrap().join("memory");
        fs::create_dir_all(&own).unwrap();
        fs::write(own.join("MEMORY.md"), "- [pnpm](pnpm.md) — never npm\n").unwrap();
        fs::write(own.join("pnpm.md"), "Use pnpm.").unwrap();
        let env = |_: &str| None;

        assert_eq!(Gemini.gather_memory(&home, &env, &checkout, None).unwrap(), ["pnpm.md"]);
        let shared = Gemini.memory(&home, &env, &checkout).unwrap();
        assert_eq!(fs::read_to_string(shared.join("pnpm.md")).unwrap(), "Use pnpm.");
        assert!(fs::symlink_metadata(&own).unwrap().file_type().is_symlink());
        assert_eq!(fs::canonicalize(&own).unwrap(), fs::canonicalize(&shared).unwrap());
        assert!(own.parent().unwrap().join("memory-before-silt/pnpm.md").exists(), "kept as it was");
        assert!(Gemini.gather_memory(&home, &env, &checkout, None).unwrap().is_empty(), "once");
        assert!(Gemini.gather_memory(&home, &env, &clone, None).unwrap().is_empty(), "the clone is its own");
    }

    #[test]
    fn slugs_follow_gemini() {
        assert_eq!(base_slug(Path::new("/w/My_Proj")), "my-proj");
        assert_eq!(base_slug(Path::new("/w/other.repo")), "other-repo");
    }

    #[test]
    fn repeated_messages_are_read_once() {
        let mut reader = GeminiReader::default();
        let lines = [
            r#"{"sessionId":"s","projectHash":"h","startTime":"t","lastUpdated":"t","kind":"main"}"#,
            r#"{"id":"c","timestamp":"t","type":"user","content":[{"text":"<session_context>\nGemini</session_context>"}]}"#,
            r#"{"id":"u","timestamp":"t","type":"user","content":[{"text":"list files in src"}]}"#,
            r#"{"id":"g","timestamp":"t","type":"gemini","content":"","thoughts":[]}"#,
            r#"{"id":"g","timestamp":"t","type":"gemini","content":"","thoughts":[],"toolCalls":[{"id":"ls_1","name":"list_directory","args":{"dir_path":"src"},"result":[{"functionResponse":{"id":"ls_1","name":"list_directory","response":{"output":"main.rs"}}}],"status":"success"}]}"#,
            r#"{"id":"r","timestamp":"t","type":"user","content":[{"functionResponse":{"id":"ls_1","name":"list_directory","response":{"output":"main.rs"}}}]}"#,
            r#"{"id":"g_response","timestamp":"t","type":"user","content":[{"functionResponse":{"id":"old_1","name":"x","response":{"output":"again"}}}]}"#,
            r#"{"$set":{"lastUpdated":"t"}}"#,
            r#"{"id":"a","timestamp":"t","type":"gemini","content":"There is one file.","thoughts":[{"subject":"Looking","description":"at src"}]}"#,
            r#"{"id":"a","timestamp":"t","type":"gemini","content":"There is one file.","thoughts":[{"subject":"Looking","description":"at src"}],"tokens":{"total":1}}"#,
        ];
        let reads: Vec<Read> = lines.iter().map(|line| reader.push(line)).collect();
        let entries: Vec<Entry> =
            reads.iter().flat_map(|read| read.entries.clone()).filter(|entry| !matches!(entry, Entry::Other { .. })).collect();
        assert_eq!(
            entries,
            vec![
                Entry::User { text: "list files in src".into() },
                Entry::ToolCall {
                    id: "ls_1".into(),
                    name: "list_directory".into(),
                    input: json!({"dir_path": "src"}),
                    kind: None
                },
                Entry::ToolResult { tool_use_id: "ls_1".into(), text: "main.rs".into(), is_error: false },
                Entry::Thinking { text: "Looking: at src".into() },
                Entry::Assistant { text: "There is one file.".into() },
            ]
        );
        let marks: Vec<Mark> = reads.into_iter().flat_map(|read| read.marks).collect();
        assert_eq!(marks.first(), Some(&Mark::PromptSubmitted));
        assert_eq!(marks.last(), Some(&Mark::Stopped));
    }

    #[test]
    fn a_subagent_or_background_command_a_call_started_is_named() {
        let mut reader = GeminiReader::default();
        let tasks = |reader: &mut GeminiReader, line: &str| -> Vec<Task> {
            reader
                .push(line)
                .entries
                .into_iter()
                .filter_map(|entry| if let Entry::Task(task) = entry { Some(task) } else { None })
                .collect()
        };
        let running = r#"{"id":"g","timestamp":"t","type":"gemini","content":"","toolCalls":[{"id":"c1","name":"invoke_agent","args":{"agent_name":"codebase_investigator","prompt":"look"},"agentId":"a-1"}]}"#;
        assert_eq!(tasks(&mut reader, running), vec![subagent("a-1", "c1", TaskStatus::Running)]);
        assert_eq!(tasks(&mut reader, running), vec![], "named once");
        let done = r#"{"id":"g","timestamp":"t","type":"gemini","content":"","toolCalls":[{"id":"c1","name":"invoke_agent","args":{},"agentId":"a-1","result":[{"functionResponse":{"id":"c1","response":{"output":"found it"}}}],"status":"success"}]}"#;
        assert_eq!(tasks(&mut reader, done), vec![subagent("a-1", "c1", TaskStatus::Completed)]);
        assert_eq!(tasks(&mut reader, done), vec![]);
        let shell = r#"{"id":"h","timestamp":"t","type":"gemini","content":"","toolCalls":[{"id":"c2","name":"run_shell_command","args":{"command":"npm run dev","is_background":true},"result":[{"functionResponse":{"id":"c2","response":{"output":"Command moved to background (PID: 4242). Output: /tmp/x.log"}}}],"status":"success"}]}"#;
        let started = tasks(&mut reader, shell);
        assert_eq!(
            (started[0].id.as_str(), started[0].call.as_deref(), started[0].kind),
            ("4242", Some("c2"), Some(TaskKind::Background))
        );
    }

    #[test]
    fn a_reply_ends_the_turn_only_once_it_finished_without_tools() {
        let mut reader = GeminiReader::default();
        let marks = |reader: &mut GeminiReader, line: &str| reader.push(line).marks;
        marks(&mut reader, r#"{"id":"u","timestamp":"t","type":"user","content":[{"text":"fix it"}]}"#);
        let streaming = r#"{"id":"g","timestamp":"t","type":"gemini","content":"I'll edit the file.","thoughts":[]}"#;
        assert_eq!(marks(&mut reader, streaming), Vec::new());
        let counted = r#"{"id":"g","timestamp":"t","type":"gemini","content":[{"text":"I'll edit the file."},{"functionCall":{"name":"replace","args":{}}}],"thoughts":[],"tokens":{"total":1}}"#;
        assert_eq!(marks(&mut reader, counted), Vec::new(), "a reply that asked for tools");
        let ran = r#"{"$patch":{"updates":[{"id":"g","toolCalls":[{"id":"e1","name":"replace","args":{},"result":[{"functionResponse":{"id":"e1","response":{"output":"ok"}}}],"status":"success"}]}]}}"#;
        assert_eq!(
            marks(&mut reader, ran),
            vec![
                Mark::ToolStarted { tool_use_id: "e1".into(), tool: "replace".into() },
                Mark::ToolFinished { tool_use_id: "e1".into() }
            ],
            "a patch is read like a copy of the message"
        );
        let answer = r#"{"id":"a","timestamp":"t","type":"gemini","content":"Done.","thoughts":[]}"#;
        assert_eq!(marks(&mut reader, answer), Vec::new());
        let finished = r#"{"id":"a","timestamp":"t","type":"gemini","content":"Done.","thoughts":[],"tokens":{"total":2}}"#;
        assert_eq!(marks(&mut reader, finished), vec![Mark::Stopped]);
        assert_eq!(marks(&mut reader, finished), Vec::new(), "once");
    }

    #[test]
    fn subagent_sessions_are_listed_and_restored_with_their_parent() {
        let gemini = tempfile::tempdir().expect("temp dir");
        let session = crate::RecordedSession {
            id: "new-session".into(),
            former_ids: vec!["old-session".into()],
            former_cwds: vec!["/old/repo".into()],
            main: vec![r#"{"sessionId":"old-session","projectHash":"h","kind":"main"}"#.into()],
            subagents: vec![(
                "helper-1".into(),
                vec![r#"{"sessionId":"helper-1","kind":"subagent","directories":["/old/repo"]}"#.into()],
            )],
            ..Default::default()
        }
        .checked()
        .expect("safe");
        let main = restore_into(gemini.path(), Path::new("/new"), Path::new("/new/repo"), &session).expect("restores");
        let side = Gemini.side_transcripts(&main);
        assert_eq!(side.len(), 1);
        assert_eq!(side[0].0, "helper-1");
        assert_eq!(side[0].1, main.parent().expect("chats").join("new-session/helper-1.jsonl"));
        assert!(fs::read_to_string(&side[0].1).expect("reads").contains("/new/repo"));
    }

    #[test]
    fn translated_sessions_name_their_project() {
        let lines = session_lines(&[(Role::User, "hi".into())], Path::new("/w/repo"), "s");
        let meta: Value = serde_json::from_str(&lines[0]).expect("json");
        assert_eq!(meta["projectHash"].as_str().map(str::len), Some(64));
    }

    #[test]
    fn restored_sessions_are_registered_where_gemini_looks() {
        let gemini = tempfile::tempdir().expect("temp dir");
        let dir = claim_chats_dir(gemini.path(), Path::new("/w/My_Proj")).expect("claims");
        assert_eq!(dir, gemini.path().join("tmp/my-proj/chats"));
        let other = claim_chats_dir(gemini.path(), Path::new("/x/my-proj")).expect("claims");
        assert_eq!(other, gemini.path().join("tmp/my-proj-1/chats"));
        assert_eq!(chats_dir(gemini.path(), Path::new("/w/My_Proj")), Some(dir.clone()));
        fs::write(gemini.path().join("projects.json"), r#"{"projects":{}}"#).expect("write");
        assert_eq!(chats_dir(gemini.path(), Path::new("/w/My_Proj")), Some(dir), "found by its marker");
    }

    #[test]
    fn chats_on_disk_are_listed_with_their_project() {
        let gemini = tempfile::tempdir().expect("temp dir");
        let chats = claim_chats_dir(gemini.path(), Path::new("/w/repo")).expect("claims");
        fs::create_dir_all(&chats).expect("mkdir");
        fs::write(
            chats.join("session-2026-01-02T03-04-abcd1234.jsonl"),
            "{\"sessionId\":\"abcd1234-0000\",\"startTime\":\"2026-01-02T03:04:05.000Z\",\"kind\":\"main\"}\n",
        )
        .expect("writes");
        let found = on_disk_in(gemini.path());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].id, "abcd1234-0000");
        assert_eq!(found[0].cwd.as_deref(), Some(Path::new("/w/repo")));
        assert_eq!(found[0].started_ms, crate::time::parse_timestamp("2026-01-02T03:04:05.000Z"));
    }
}
