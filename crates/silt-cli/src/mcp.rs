//! `silt mcp`: the history tools of ADR 0011, answered by the daemon.

use std::env;
use std::fmt::Write as _;
use std::io;
use std::path::PathBuf;

use exn::{Exn, ResultExt};
use serde::de::DeserializeOwned;
use serde_json::Value;
use silt_agents::conventions::{self, Skill};
use silt_daemon::protocol::{
    ArtifactGuide, ArtifactPut, ArtifactRead, AskCheckout, AskInput, AskState, AskView, Askable, DesignSource, FileTouch,
    HistoryHit, HistoryPage, InFlight, NewArtifact, Request, Response, SearchResult, TaskView,
};
use silt_daemon::{client, paths};

use crate::CliError;
use crate::render::short;

const DEFAULT_LIMIT: usize = 40;
const PLUGIN_WAIT: &str = "silt_plugin_wait";
const DESIGN_SYSTEM_SKILL: &str = "design-system";
/// Longest text of one history entry an agent reads.
const ENTRY_CHARS: usize = 4000;
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
/// An ask starts its agent, then waits up to 50 s for its report (ADR 0120).
const ASK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(150);
/// A plugin's call may run its command for two minutes, or wait on the person.
const PLUGIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);

struct DaemonTools {
    thread: String,
    cwd: PathBuf,
    checkout: PathBuf,
    /// The run's token, which scopes every answer to its workspace (ADR 0065).
    token: Option<String>,
    /// A person watches the run in the web UI (ADR 0068).
    shows: bool,
    /// What Deep Research was to the thread when last asked, and when (ADR 0164).
    research: Option<(std::time::Instant, silt_mcp::Research)>,
}

/// How long what Deep Research is to a thread is taken as known.
const RESEARCH_ROLE_FOR: std::time::Duration = std::time::Duration::from_secs(5);

pub fn serve(thread: &str, checkout: Option<PathBuf>, token: Option<String>, shows: bool) -> Result<(), Exn<CliError>> {
    let cwd = env::current_dir().or_raise(|| CliError("cannot read the current directory".into()))?;
    let token = token.or_else(|| env::var("SILT_RUN_TOKEN").ok()).filter(|token| !token.is_empty());
    let mut tools = DaemonTools {
        thread: thread.to_owned(),
        checkout: checkout.unwrap_or_else(|| cwd.clone()),
        cwd,
        token,
        shows,
        research: None,
    };
    silt_mcp::serve(io::stdin().lock(), io::stdout().lock(), &mut tools).or_raise(|| CliError("the MCP connection failed".into()))
}

fn ask_daemon<T: DeserializeOwned>(request: &Request) -> Result<T, String> {
    ask_daemon_within(request, REQUEST_TIMEOUT)
}

fn ask_daemon_within<T: DeserializeOwned>(request: &Request, timeout: std::time::Duration) -> Result<T, String> {
    let socket = paths::run_channel().map_or_else(paths::socket_path, |(socket, _)| socket);
    match client::send(&socket, request, Some(timeout)) {
        Ok(Response::Ok { data }) => serde_json::from_value(data).map_err(|error| error.to_string()),
        Ok(Response::Error { message }) => Err(message),
        Err(error) => Err(format!("the Silt daemon is not answering: {error}")),
    }
}

/// A file's name without its extension, as a title for what `silt_show`
/// shows without a caption.
fn file_title(path: &str) -> String {
    std::path::Path::new(path).file_stem().map_or_else(|| "Image".to_owned(), |stem| stem.to_string_lossy().into_owned())
}

/// Runs a store query in this process, for a tool answered without a daemon.
fn block_on<T>(
    future: impl std::future::Future<Output = Result<T, silt_daemon::CoreError>>,
) -> Result<T, silt_daemon::CoreError> {
    tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(silt_daemon::CoreError::from)?.block_on(future)
}

fn text_arg(arguments: &Value, name: &str) -> Result<String, String> {
    arguments.get(name).and_then(Value::as_str).map(str::to_owned).ok_or_else(|| format!("missing argument {name}"))
}

fn number_arg(arguments: &Value, name: &str) -> Option<usize> {
    arguments.get(name).and_then(Value::as_u64).and_then(|value| usize::try_from(value).ok())
}

impl DaemonTools {
    fn ask<T: DeserializeOwned>(&self, request: Request) -> Result<T, String> {
        self.ask_within(request, REQUEST_TIMEOUT)
    }

    fn ask_within<T: DeserializeOwned>(&self, request: Request, timeout: std::time::Duration) -> Result<T, String> {
        match &self.token {
            Some(token) => ask_daemon_within(&Request::Scoped { token: token.clone(), asking: Box::new(request) }, timeout),
            None => ask_daemon_within(&request, timeout),
        }
    }

    /// Asks the daemon to keep what `silt_show` or `silt_artifact` shows.
    fn show(&self, artifact: NewArtifact) -> Result<ArtifactPut, String> {
        let token = self.token.clone().ok_or("only an agent the web UI runs can show the person something")?;
        ask_daemon(&Request::Scoped { token, asking: Box::new(Request::PutArtifact { artifact: Box::new(artifact) }) })
    }

    /// The tools of the plugins on in the run's workspace; none for a run
    /// without a token, which no workspace's plugins reach.
    fn plugin_tools(&self) -> Vec<silt_daemon::plugins::PluginTool> {
        let Some(token) = self.token.clone() else {
            return Vec::new();
        };
        ask_daemon(&Request::Scoped { token, asking: Box::new(Request::PluginTools) }).unwrap_or_default()
    }

    fn plugin(&self, asking: Request) -> Result<String, String> {
        let token = self.token.clone().ok_or("only a run Silt started reaches its workspace's plugins")?;
        let outcome: silt_daemon::plugins::Outcome =
            ask_daemon_within(&Request::Scoped { token, asking: Box::new(asking) }, PLUGIN_TIMEOUT)?;
        let said = outcome.said();
        match outcome {
            silt_daemon::plugins::Outcome::Done { .. } | silt_daemon::plugins::Outcome::Pending { .. } => Ok(said),
            _ => Err(said),
        }
    }

    /// Asks the daemon about the agents in the project, or without one, the
    /// store itself, as hooks capture without one (ADR 0018).
    fn peers(
        &self,
        request: impl FnOnce() -> Request,
        here: impl FnOnce(&std::path::Path) -> Result<String, silt_daemon::CoreError>,
    ) -> Result<String, String> {
        if !crate::commands::daemonless_capture() && silt_daemon::holds_lock(&paths::data_dir()) {
            return self.ask(request());
        }
        here(&paths::data_dir()).map_err(|error| silt_daemon::protocol::error_chain(&error))
    }

    /// `path` as the agent meant it: relative to where it runs.
    fn path_arg(&self, arguments: &Value) -> Option<String> {
        let path = arguments.get("path").and_then(Value::as_str)?;
        Some(self.cwd.join(path).to_string_lossy().into_owned())
    }

    /// The repository's and the person's skills, and Silt's own for a run
    /// the web UI shows (ADR 0071).
    fn skills(&self) -> Vec<Skill> {
        let home = silt_os::home_dir();
        let builtin = self.shows.then(|| silt_agents::builtin::builtin_skills_root(&paths::data_dir()).ok()).flatten();
        conventions::discover_skills_with(&self.checkout, home.as_deref(), builtin.as_deref())
    }

    /// Tells Silt the thread is making or changing a design system, so the
    /// web UI shows it beside the conversation. Loading the skill doesn't
    /// depend on it.
    fn note_design_skill(&self) {
        let noted = self.peers(
            || Request::DesignSkillUsed { thread: self.thread.clone() },
            |data_dir| silt_daemon::note_design_skill(data_dir, &self.thread).map(|()| String::new()),
        );
        if let Err(error) = noted {
            tracing::debug!(%error, "could not note the design-system skill");
        }
    }

    /// Where this machine keeps the person's systems, which the skill can
    /// only name by variable, and where a chat's agent puts one.
    fn design_system_folders(&self) -> String {
        let personal = paths::data_dir().join("design-systems");
        let mut out = format!("\n\nOn this machine, the person's own design systems are in `{}`.", personal.display());
        if silt_git::Repo::discover(&self.checkout).is_ok_and(|repo| repo.is_chat()) {
            out.push_str(
                " This run is a chat, with no project: keep the system there, as theirs, unless they ask for it in this chat's folder.",
            );
        }
        out
    }

    fn skill(&self, name: &str) -> Result<Skill, String> {
        self.skills()
            .into_iter()
            .find(|skill| skill.name == name)
            .ok_or_else(|| format!("no skill named {name}; silt_skills lists them"))
    }
}

impl DaemonTools {
    /// The project's shared memory: Claude Code's for its clone, which
    /// Silt keeps every thread of the project in (ADR 0137).
    fn project_memory(&self) -> Option<PathBuf> {
        let home = silt_os::home_dir()?;
        silt_agents::shared_memory(&home, &|name: &str| std::env::var(name).ok(), &self.checkout)
    }

    fn everywhere(&self) -> PathBuf {
        silt_agents::memory::everywhere_dir(&paths::data_dir())
    }

    fn memory_tool(&self, tool: &str, arguments: &Value) -> Result<String, String> {
        use silt_agents::memory;
        if !memory::sharing(&paths::data_dir()) {
            return Err("sharing memory between agents is off in Settings › Memory".into());
        }
        let project = self.project_memory();
        let everywhere = self.everywhere();
        let place = |everywhere_too: bool| -> Result<PathBuf, String> {
            if everywhere_too {
                Ok(everywhere.clone())
            } else {
                project.clone().ok_or_else(|| "this folder isn't in a project".to_owned())
            }
        };
        let flag = |key: &str| arguments.get(key).and_then(Value::as_bool).unwrap_or(false);
        match tool {
            "silt_memory_search" => {
                let words = text_arg(arguments, "query")?.to_lowercase();
                let mut out = String::new();
                for (label, dir) in project.iter().map(|dir| ("project", dir.clone())).chain([("everywhere", everywhere.clone())])
                {
                    for entry in memory::read_indexed(&dir).unwrap_or_default() {
                        let text = format!("{} {} {}", entry.name, entry.description, entry.body).to_lowercase();
                        if words.split_whitespace().all(|word| text.contains(word)) {
                            let _ = writeln!(out, "[{label}] {} ({}): {}", entry.name, entry.file, entry.description);
                        }
                    }
                }
                Ok(if out.is_empty() { "No memory matches.".into() } else { format!("Read one with silt_memory_read:\n{out}") })
            }
            "silt_memory_read" => {
                let file = text_arg(arguments, "file")?;
                if !memory::is_entry_file(&file) {
                    return Err(format!("{file} isn't a memory's file"));
                }
                std::fs::read_to_string(place(flag("everywhere"))?.join(&file))
                    .map_err(|error| format!("couldn't read {file}: {error}"))
            }
            _ => {
                let kind = text_arg(arguments, "kind")?;
                // What's learnt about the person holds in every project.
                let dir = place(flag("everywhere") || kind == "user")?;
                let file = arguments.get("file").and_then(Value::as_str);
                let written = memory::write_new(
                    &dir,
                    file,
                    &text_arg(arguments, "name")?,
                    arguments.get("description").and_then(Value::as_str).unwrap_or_default(),
                    &kind,
                    &text_arg(arguments, "body")?,
                )
                .map_err(|error| error.to_string())?;
                Ok(format!("Saved as {written}{}.", if dir == everywhere { ", in the memory everywhere" } else { "" }))
            }
        }
    }
}

/// The tools to read and add to the memory agents share (ADR 0137).
fn memory_tools() -> Vec<Value> {
    vec![
        serde_json::json!({
            "name": "silt_memory_search",
            "description": "Search what you and the person's other agents remember, about this project and about the person: names, descriptions and texts that hold every word.",
            "inputSchema": {"type": "object", "required": ["query"], "properties": {"query": {"type": "string"}}},
            "annotations": {"readOnlyHint": true}
        }),
        serde_json::json!({
            "name": "silt_memory_read",
            "description": "Read a memory by its file, as the memory's index or silt_memory_search names it.",
            "inputSchema": {"type": "object", "required": ["file"], "properties": {
                "file": {"type": "string"},
                "everywhere": {"type": "boolean", "description": "It's in the memory everywhere rather than the project's"}
            }},
            "annotations": {"readOnlyHint": true}
        }),
        serde_json::json!({
            "name": "silt_memory_write",
            "description": "Save something a later session should know: how the person likes things done and why (feedback), who they are (user, kept for every project), a decision or fact about the project (project), or where to find something (reference). Lead with the fact, then why it holds. Give `file` to update a memory rather than add one; don't save what the code or git history already says.",
            "inputSchema": {"type": "object", "required": ["name", "kind", "body"], "properties": {
                "name": {"type": "string", "description": "A short title"},
                "description": {"type": "string", "description": "One line, used to decide later whether it's relevant"},
                "kind": {"type": "string", "enum": ["user", "feedback", "project", "reference"]},
                "body": {"type": "string"},
                "everywhere": {"type": "boolean", "description": "It holds in every project, not only this one"},
                "file": {"type": "string", "description": "The memory to update"}
            }},
            "annotations": {"readOnlyHint": false}
        }),
    ]
}

impl silt_mcp::Backend for DaemonTools {
    fn shows(&self) -> bool {
        self.shows
    }

    fn prompts(&mut self) -> Vec<silt_mcp::Prompt> {
        self.skills()
            .into_iter()
            .filter(|skill| skill.user_invocable)
            .map(|skill| silt_mcp::Prompt { name: skill.name, description: skill.description })
            .collect()
    }

    fn prompt(&mut self, name: &str) -> Result<String, String> {
        let skill = self.skill(name)?;
        let body = skill.body().map_err(|error| error.to_string())?;
        Ok(format!("Use the {name} skill (its files are in {}):\n\n{body}", skill.dir.display()))
    }

    fn research(&mut self) -> silt_mcp::Research {
        if let Some((asked, research)) = self.research
            && asked.elapsed() < RESEARCH_ROLE_FOR
        {
            return research;
        }
        // Without a daemon, what this machine kept says, so capture goes on (ADR 0018) and a
        // research run's own thread stays isolated.
        let role = self
            .ask::<silt_research::ResearchRole>(Request::ResearchRole { thread: Some(self.thread.clone()) })
            .unwrap_or_else(|_| {
                self.thread.parse().map_or(silt_research::ResearchRole::Off, |thread| {
                    silt_daemon::research::role_on_disk(&paths::data_dir(), thread)
                })
            });
        let research = match role {
            silt_research::ResearchRole::Off => silt_mcp::Research::Off,
            silt_research::ResearchRole::On => silt_mcp::Research::On,
            silt_research::ResearchRole::WebWorker => silt_mcp::Research::WebWorker,
            silt_research::ResearchRole::LocalWorker => silt_mcp::Research::LocalWorker,
            silt_research::ResearchRole::Stage => silt_mcp::Research::Stage,
        };
        self.research = Some((std::time::Instant::now(), research));
        research
    }

    fn more_instructions(&mut self) -> Option<String> {
        // Claude Code keeps the project's memory natively and is told the
        // memory everywhere at launch; it sets CLAUDECODE for what it runs.
        if !silt_agents::memory::sharing(&paths::data_dir()) || std::env::var_os("CLAUDECODE").is_some() {
            return None;
        }
        silt_agents::memory::shared_prompt(self.project_memory().as_deref(), &self.everywhere())
    }

    fn extra(&mut self) -> Vec<Value> {
        let isolated = silt_mcp::Backend::research(self).isolated();
        let memory = if silt_agents::memory::sharing(&paths::data_dir()) && !isolated { memory_tools() } else { Vec::new() };
        let tools = self.plugin_tools();
        if tools.is_empty() {
            return memory;
        }
        let mut listed: Vec<Value> = memory
            .into_iter()
            .chain(tools.into_iter().map(
                |tool| serde_json::json!({"name": tool.name, "description": tool.description, "inputSchema": tool.input_schema}),
            ))
            .collect();
        listed.push(serde_json::json!({
            "name": PLUGIN_WAIT,
            "description": "Wait on a plugin call that is waiting for the person's approval, by the approval number it gave.",
            "inputSchema": {"type": "object", "required": ["approval"], "properties": {"approval": {"type": "integer", "minimum": 1}}}
        }));
        listed
    }

    fn call(&mut self, tool: &str, arguments: &Value) -> Result<String, String> {
        if tool == PLUGIN_WAIT {
            let approval = arguments.get("approval").and_then(Value::as_u64).ok_or("give `approval`, a number")?;
            return self.plugin(Request::PluginWait { approval });
        }
        if !tool.starts_with("silt_") && self.token.is_some() {
            return self.plugin(Request::PluginCall { tool: tool.to_owned(), input: arguments.clone() });
        }
        match tool {
            "silt_memory_search" | "silt_memory_read" | "silt_memory_write" => return self.memory_tool(tool, arguments),
            "silt_skills" => {
                let skills: Vec<Skill> = self.skills().into_iter().filter(|skill| skill.model_invocable).collect();
                if skills.is_empty() {
                    return Ok("No skills in .silt/skills, .agents/skills or ~/.agents/skills.".into());
                }
                let mut out = String::from("Skills (load one with silt_use_skill):\n");
                for skill in skills {
                    let _ = writeln!(out, "- {}: {}", skill.name, skill.description);
                }
                return Ok(out);
            }
            "silt_use_skill" => {
                let skill = self.skill(&text_arg(arguments, "name")?)?;
                let body = skill.body().map_err(|error| error.to_string())?;
                let mut files = skill_files(&skill.dir);
                files.sort();
                let mut out = format!("Skill {} from {}.", skill.name, skill.dir.display());
                if !files.is_empty() {
                    let _ = write!(out, " Its other files: {}.", files.join(", "));
                }
                let _ = write!(out, "\n\n{body}");
                if skill.name == DESIGN_SYSTEM_SKILL {
                    self.note_design_skill();
                    out.push_str(&self.design_system_folders());
                }
                return Ok(out);
            }
            "silt_show" => {
                let path = self.path_arg(arguments).ok_or("missing argument path")?;
                let caption = arguments.get("caption").and_then(Value::as_str).map(str::to_owned);
                let title = caption.clone().unwrap_or_else(|| file_title(&path));
                let artifact = NewArtifact {
                    contract: None,
                    title,
                    kind: "image".into(),
                    content: None,
                    path: Some(path),
                    id: None,
                    caption,
                    inline: true,
                    design_system: None,
                    edits: Vec::new(),
                    note: None,
                    description: None,
                    capabilities: None,
                    files: Default::default(),
                    patch: None,
                };
                self.show(artifact)?;
                return Ok("Shown to the person in the conversation.".into());
            }
            "silt_artifact" => {
                let id = arguments.get("id").and_then(Value::as_str).map(str::to_owned);
                let text = |name: &str| arguments.get(name).and_then(Value::as_str).map(str::to_owned);
                let (title, kind) = match (&id, text("title"), text("kind")) {
                    (None, None, _) => return Err("missing argument title".into()),
                    (None, _, None) => return Err("missing argument kind".into()),
                    (_, title, kind) => (title.unwrap_or_default(), kind.unwrap_or_default()),
                };
                let artifact = NewArtifact {
                    title,
                    kind,
                    content: text("content"),
                    path: self.path_arg(arguments),
                    id,
                    caption: None,
                    inline: false,
                    design_system: text("design_system"),
                    contract: text("contract"),
                    edits: edits_arg(arguments)?,
                    note: text("note"),
                    description: text("description"),
                    capabilities: match arguments.get("capabilities") {
                        None | Some(Value::Null) => None,
                        Some(Value::Object(declared)) => Some(declared.clone()),
                        Some(_) => return Err("capabilities is an object of names and configs".into()),
                    },
                    files: self.files_arg(arguments)?,
                    patch: arguments.get("patch").filter(|patch| !patch.is_null()).cloned(),
                };
                let kept = self.show(artifact)?;
                let mut out = format!(
                    "Artifact {} version {} is beside the conversation. For a new version, call silt_artifact again with id {}.",
                    kept.id, kept.version, kept.id
                );
                if let Some(system) = &kept.design_system {
                    let _ = write!(out, " Its frame has the {system} design system's tokens.");
                }
                if !kept.dropped.is_empty() {
                    let _ = write!(out, "\nThe design system's tokens left out: {}.", kept.dropped.join("; "));
                }
                if let Some(missing) = &kept.missing {
                    let _ = write!(
                        out,
                        "\nIt has no design system: the last version or a default names `{missing}`, which isn't on this \
machine. Pass `design_system` to choose one, or `none` to keep the page's own styles."
                    );
                }
                return Ok(out);
            }
            "silt_artifact_data" if arguments.get("op").and_then(Value::as_str) == Some("add_asset") => {
                let token = self.token.clone().ok_or("only an agent the web UI runs adds files to its artifacts")?;
                let artifact = text_arg(arguments, "id")?;
                let path = text_arg(arguments, "path")?;
                let (name, media_type, data) = asset_from(&self.checkout, &path)?;
                let asked = silt_proto::page::AssetRequest::Add { name, media_type, data };
                let added: Value = ask_daemon(&Request::Scoped {
                    token,
                    asking: Box::new(Request::PageAssets { thread: String::new(), artifact, asked }),
                })?;
                return Ok(serde_json::to_string_pretty(&added).unwrap_or_default());
            }
            "silt_artifact_data" => {
                let token = self.token.clone().ok_or("only an agent the web UI runs reaches its artifacts' data")?;
                let artifact = text_arg(arguments, "id")?;
                let as_level = match arguments.get("as_level").and_then(Value::as_str) {
                    None => None,
                    Some(level @ ("read" | "comment" | "collaborator")) => silt_proto::page::Level::parse(level),
                    Some(other) => return Err(format!("as_level is read, comment or collaborator, not {other}")),
                };
                let mut asked = arguments.clone();
                if let Some(object) = asked.as_object_mut() {
                    object.remove("id");
                    object.remove("as_level");
                }
                let request: silt_proto::page::PageRequest =
                    serde_json::from_value(asked).map_err(|error| format!("that isn't a request of page data: {error}"))?;
                let answer: Value = ask_daemon(&Request::Scoped {
                    token,
                    asking: Box::new(Request::PageData { thread: String::new(), artifact, asked: request, as_level }),
                })?;
                return Ok(serde_json::to_string_pretty(&answer).unwrap_or_default());
            }
            "silt_artifact_room" => {
                let token = self.token.clone().ok_or("only an agent the web UI runs speaks in a room")?;
                let artifact = text_arg(arguments, "id")?;
                let emit = arguments
                    .get("topic")
                    .and_then(Value::as_str)
                    .map(|topic| (topic.to_owned(), arguments.get("data").cloned().unwrap_or(Value::Null)));
                let heard: Value = ask_daemon(&Request::Scoped {
                    token,
                    asking: Box::new(Request::RoomAgent {
                        thread: String::new(),
                        artifact,
                        emit,
                        presence: arguments.get("presence").cloned().filter(|presence| !presence.is_null()),
                    }),
                })?;
                return Ok(serde_json::to_string_pretty(&heard).unwrap_or_default());
            }
            "silt_artifact_doc" => {
                let token = self.token.clone().ok_or("only an agent the web UI runs edits its docs")?;
                let artifact = text_arg(arguments, "id")?;
                let asked = match arguments.get("edits") {
                    None | Some(Value::Null) => silt_proto::edited::DocRequest::Read,
                    Some(edits) => silt_proto::edited::DocRequest::Edit {
                        edits: serde_json::from_value(edits.clone())
                            .map_err(|error| format!("edits are {{old, new}}: {error}"))?,
                        base: None,
                    },
                };
                let answer: Value = ask_daemon(&Request::Scoped {
                    token,
                    asking: Box::new(Request::DocData { thread: String::new(), artifact, asked }),
                })?;
                return Ok(answer["text"].as_str().unwrap_or_default().to_owned());
            }
            "silt_artifact_sheet" => {
                let token = self.token.clone().ok_or("only an agent the web UI runs edits its sheets")?;
                let artifact = text_arg(arguments, "id")?;
                // The agent counts sheets from 1, as their tabs do.
                let sheet = arguments
                    .get("sheet")
                    .and_then(Value::as_u64)
                    .map_or(Ok(0), |sheet| u16::try_from(sheet.saturating_sub(1)).map_err(|_| "no such sheet".to_owned()))?;
                let ask = |asked| {
                    ask_daemon::<Value>(&Request::Scoped {
                        token: token.clone(),
                        asking: Box::new(Request::SheetData { thread: String::new(), artifact: artifact.clone(), asked }),
                    })
                };
                // Rows by number from 1 and columns by letter, as the person sees them.
                let place = |value: &Value| -> Result<usize, String> {
                    match value {
                        Value::Number(row) => row
                            .as_u64()
                            .and_then(|row| usize::try_from(row).ok())
                            .and_then(|row| row.checked_sub(1))
                            .ok_or_else(|| "rows count from 1".to_owned()),
                        Value::String(letter) => silt_sheet::parse_address(&format!("{letter}1"))
                            .map(|(_, column)| column)
                            .ok_or_else(|| format!("{letter} isn't a column")),
                        _ => Err("give a row's number or a column's letter".into()),
                    }
                };
                for (key, insert) in [("insert", true), ("remove", false)] {
                    let Some(asked) = arguments.get(key).and_then(Value::as_object) else { continue };
                    let count = asked.get("count").and_then(Value::as_u64).map_or(1, |count| count as usize);
                    let (axis, at) = match (asked.get("rows"), asked.get("columns")) {
                        (Some(row), None) => (silt_proto::edited::AxisName::Rows, place(row)?),
                        (None, Some(column)) => (silt_proto::edited::AxisName::Columns, place(column)?),
                        _ => return Err(format!("{key} takes rows (a row's number) or columns (a column's letter)")),
                    };
                    ask(if insert {
                        silt_proto::edited::SheetRequest::Insert { sheet, axis, at, count }
                    } else {
                        silt_proto::edited::SheetRequest::Remove { sheet, axis, at, count }
                    })?;
                }
                if let Some(set) = arguments.get("set").and_then(Value::as_object) {
                    let cells = set
                        .iter()
                        .map(|(address, raw)| (address.clone(), raw.as_str().map_or_else(|| raw.to_string(), str::to_owned)))
                        .collect();
                    ask(silt_proto::edited::SheetRequest::Set { sheet, cells, ids: Default::default() })?;
                }
                if let Some(format) = arguments.get("format").and_then(Value::as_object) {
                    let name = format.get("name").and_then(Value::as_str).map(str::to_owned);
                    let (mut widths, mut formats) = (std::collections::BTreeMap::new(), std::collections::BTreeMap::new());
                    for (letter, column) in format.get("columns").and_then(Value::as_object).into_iter().flatten() {
                        if let Some(width) = column.get("width") {
                            widths.insert(letter.clone(), width.as_u64().and_then(|width| u16::try_from(width).ok()));
                        }
                        if let Some(shown) = column.get("format") {
                            formats.insert(letter.clone(), shown.as_str().map(str::to_owned));
                        }
                    }
                    let cells = format
                        .get("cells")
                        .and_then(Value::as_object)
                        .into_iter()
                        .flatten()
                        .map(|(address, shown)| (address.clone(), shown.as_str().map(str::to_owned)))
                        .collect();
                    ask(silt_proto::edited::SheetRequest::Format { sheet, name, widths, formats, cells })?;
                }
                let range = arguments.get("read").and_then(Value::as_str).map(str::to_owned);
                let read = ask(silt_proto::edited::SheetRequest::Read { sheet, range: range.clone() })?;
                return Ok(match range {
                    Some(_) => serde_json::to_string(&read["values"]).unwrap_or_default(),
                    None => {
                        let count = read["sheets"].as_u64().unwrap_or(1);
                        let name = read["names"][usize::from(sheet)].as_str().unwrap_or_default();
                        let heading =
                            if count > 1 { format!("{name}, sheet {} of {count}\n", sheet + 1) } else { format!("{name}\n") };
                        format!("{heading}{}", sheet_text(&read))
                    }
                });
            }
            "silt_artifact_read" if arguments.get("asset").is_some() => {
                let token = self.token.clone().ok_or("only an agent the web UI runs reads its artifacts back")?;
                let id = text_arg(arguments, "id")?;
                let asset = text_arg(arguments, "asset")?;
                let asking = Request::PageAsset { thread: String::new(), artifact: id.clone(), asset: asset.clone() };
                let read: silt_proto::view::ArtifactContent = ask_daemon(&Request::Scoped { token, asking: Box::new(asking) })?;
                return asset_back(&self.thread, &id, &asset, &read);
            }
            "silt_artifact_read" => {
                let token = self.token.clone().ok_or("only an agent the web UI runs reads its artifacts back")?;
                let id = text_arg(arguments, "id")?;
                let version = arguments.get("version").and_then(Value::as_u64).and_then(|version| u32::try_from(version).ok());
                let read: ArtifactRead =
                    ask_daemon(&Request::Scoped { token, asking: Box::new(Request::ArtifactRead { id, version }) })?;
                return read_back(&self.thread, &read);
            }
            "silt_artifact_check" => {
                let token = self.token.clone().ok_or("only an agent the web UI runs checks its artifacts")?;
                let id = text_arg(arguments, "id")?;
                let version = arguments.get("version").and_then(Value::as_u64).and_then(|version| u32::try_from(version).ok());
                let read: ArtifactRead =
                    ask_daemon(&Request::Scoped { token, asking: Box::new(Request::ArtifactRead { id, version }) })?;
                let dir = env::temp_dir()
                    .join("silt-artifacts")
                    .join(short(&self.thread))
                    .join(format!("check-{}-v{}", read.id, read.version));
                return crate::artifact_check::check(&read, &self.checkout, &dir);
            }
            "silt_artifact_guide" => {
                let token = self.token.clone().ok_or("only an agent the web UI runs makes artifacts")?;
                let kind = text_arg(arguments, "kind")?;
                let asked = arguments.get("design_system").and_then(Value::as_str).map(str::to_owned);
                let guide: ArtifactGuide =
                    ask_daemon(&Request::Scoped { token, asking: Box::new(Request::ArtifactGuide { design_system: asked }) })?;
                return Ok(guide_text(&kind, &guide, &self.skills()));
            }
            _ => {}
        }
        let thread = arguments.get("thread").and_then(Value::as_str).map_or_else(|| self.thread.clone(), str::to_owned);
        match tool {
            "silt_history_read" | "silt_fork_read" => {
                let page: HistoryPage = self.ask(Request::HistoryRead {
                    thread,
                    offset: number_arg(arguments, "offset").unwrap_or(0),
                    limit: number_arg(arguments, "limit").unwrap_or(DEFAULT_LIMIT),
                    known: None,
                    cut: false,
                    tail: None,
                    before: None,
                })?;
                Ok(render_page(&page))
            }
            "silt_history_search" => {
                let hits: Vec<HistoryHit> = self.ask(Request::HistorySearch {
                    thread,
                    query: text_arg(arguments, "query")?,
                    limit: u32::try_from(number_arg(arguments, "limit").unwrap_or(10)).unwrap_or(10),
                })?;
                if hits.is_empty() {
                    return Ok("No matches in this thread's history.".into());
                }
                let mut out = String::from("Matches (read around one with silt_history_read, offset a few entries before it):\n");
                for hit in hits {
                    let _ = writeln!(out, "[{}] {}: {}", hit.index, hit.kind, hit.snippet);
                }
                Ok(out)
            }
            "silt_file_history" => {
                let touches: Vec<FileTouch> = self.ask(Request::FileHistory { thread, path: text_arg(arguments, "path")? })?;
                if touches.is_empty() {
                    return Ok("No recorded changes to this file in this thread.".into());
                }
                let mut out = String::new();
                for touch in touches {
                    let who = match (&touch.tool_use_id, touch.by_agent) {
                        (Some(tool), _) => format!("tool call {tool}"),
                        (None, true) => "the agent".to_owned(),
                        (None, false) => "edits outside tool calls".to_owned(),
                    };
                    let prompt = touch.prompt.as_deref().map(clip).unwrap_or("(before any prompt)".into());
                    let _ = writeln!(
                        out,
                        "thread {}: {who}, +{} -{} chars, in the turn for: {prompt}",
                        short(&touch.thread),
                        touch.inserted,
                        touch.deleted
                    );
                }
                Ok(out)
            }
            "silt_thread_search" => {
                let hits: Vec<SearchResult> = self.ask(Request::Search {
                    query: text_arg(arguments, "query")?,
                    limit: u32::try_from(number_arg(arguments, "limit").unwrap_or(20)).unwrap_or(20),
                    filters: Default::default(),
                })?;
                if hits.is_empty() {
                    return Ok("No matches.".into());
                }
                let mut out = String::from("Matches (read a thread with silt_fork_read):\n");
                for hit in hits {
                    let _ = writeln!(out, "thread {} {}: {}", hit.thread, hit.kind, hit.snippet);
                }
                Ok(out)
            }
            "silt_agents" => self.peers(
                || Request::Agents { thread: self.thread.clone() },
                |data_dir| block_on(silt_daemon::peers::agents_here(data_dir, &self.thread)),
            ),
            "silt_message" => {
                let (to, text) = (text_arg(arguments, "to")?, text_arg(arguments, "text")?);
                let request = || Request::Message { from: self.thread.clone(), to: to.clone(), text: text.clone() };
                self.peers(request, |data_dir| block_on(silt_daemon::peers::send(data_dir, &self.thread, &to, &text)))
            }
            "silt_askable" => {
                let agents: Vec<Askable> = self.ask_within(Request::Askable { thread: self.thread.clone() }, REQUEST_TIMEOUT)?;
                Ok(askable_text(&agents))
            }
            "silt_ask" => {
                let ask: AskInput = serde_json::from_value(arguments.clone())
                    .map_err(|error| format!("the ask's arguments don't read: {error}"))?;
                let view: AskView = self.ask_within(Request::Ask { thread: self.thread.clone(), ask }, ASK_TIMEOUT)?;
                ask_text(&view)
            }
            "silt_escalate" => {
                let (call, why) = (text_arg(arguments, "call")?, text_arg(arguments, "why")?);
                self.ask_within(Request::Escalate { thread: self.thread.clone(), call, why }, ASK_TIMEOUT)
            }
            "silt_ask_wait" => {
                let ask = text_arg(arguments, "ask")?;
                let view: AskView = self.ask_within(Request::AskWait { thread: self.thread.clone(), ask }, ASK_TIMEOUT)?;
                ask_text(&view)
            }
            "silt_ask_stop" => {
                let ask = text_arg(arguments, "ask")?;
                let view: AskView =
                    self.ask_within(Request::AskStop { thread: Some(self.thread.clone()), ask }, REQUEST_TIMEOUT)?;
                ask_text(&view)
            }
            "silt_ask_take" => {
                let ask = text_arg(arguments, "ask")?;
                self.ask_within(Request::AskTake { thread: Some(self.thread.clone()), ask }, REQUEST_TIMEOUT)
            }
            "silt_research" => {
                let question = text_arg(arguments, "question")?;
                let effort: silt_research::Effort =
                    arguments.get("effort").and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default();
                let sources: Vec<silt_research::SourceScope> =
                    arguments.get("sources").and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default();
                let wait = arguments.get("wait").and_then(Value::as_bool).unwrap_or(true);
                let run: silt_research::ResearchRunView = self.ask_within(
                    Request::ResearchMcpStart { thread: self.thread.clone(), question, effort, sources, wait },
                    ASK_TIMEOUT,
                )?;
                Ok(research_run_text(&run))
            }
            "silt_research_status" => {
                let id = arguments.get("id").and_then(Value::as_str).map(str::to_owned);
                let val: Value = self.ask(Request::ResearchStatus { thread: Some(self.thread.clone()), id })?;
                if let Ok(run) = serde_json::from_value::<silt_research::ResearchRunView>(val.clone()) {
                    Ok(research_run_text(&run))
                } else {
                    Ok(serde_json::to_string_pretty(&val).unwrap_or_default())
                }
            }
            "silt_research_search" => {
                let query = text_arg(arguments, "query")?;
                let limit = number_arg(arguments, "limit").unwrap_or(8).min(20) as u32;
                let hits: Vec<silt_research::RelatedReport> =
                    self.ask(Request::ResearchSearch { thread: Some(self.thread.clone()), query, limit })?;
                if hits.is_empty() {
                    return Ok("No past deep research reports matched that query in this workspace.".into());
                }
                let mut out = String::from("Past deep research reports in this workspace:\n");
                for hit in hits {
                    let _ = writeln!(
                        out,
                        "- {} (artifact {}, thread {}, {}/{} claims verified)",
                        hit.title,
                        hit.artifact_id,
                        short(&hit.thread),
                        hit.verified_claims,
                        hit.total_claims
                    );
                }
                Ok(out)
            }
            "silt_research_fetch" => {
                let url = text_arg(arguments, "url")?;
                let rec: silt_research::SourceRecord =
                    self.ask_within(Request::ResearchFetch { thread: self.thread.clone(), url }, REQUEST_TIMEOUT)?;
                let mut out = format!(
                    "Source {} — {} ({})\nURL: {}\nStatus: {:?}{}\nBytes: {}",
                    rec.id,
                    rec.title,
                    rec.domain,
                    rec.url,
                    rec.status,
                    rec.http_status.map(|c| format!(" (HTTP {c})")).unwrap_or_default(),
                    rec.bytes
                );
                if let Some(reason) = &rec.reason {
                    let _ = write!(out, "\nNote: {reason}");
                }
                if !rec.excerpt.is_empty() {
                    let _ = write!(out, "\nExcerpt: {}", rec.excerpt);
                }
                if rec.bytes > 0 {
                    let _ = write!(out, "\nUse silt_research_read_source source_id=\"{}\" to read full text.", rec.id);
                }
                Ok(out)
            }
            "silt_research_read_source" => {
                let source_id = text_arg(arguments, "source_id")?;
                let offset = number_arg(arguments, "offset").unwrap_or(0);
                let limit = number_arg(arguments, "limit").unwrap_or(12_000);
                let chunk: Value =
                    self.ask(Request::ResearchReadSource { thread: self.thread.clone(), source_id, offset, limit })?;
                let text = chunk["text"].as_str().unwrap_or_default();
                let total = chunk["total_chars"].as_u64().unwrap_or(0);
                let has_more = chunk["has_more"].as_bool().unwrap_or(false);
                let mut out = format!(
                    "Source {} ({}, offset {}, {}/{total} chars):\n\n{text}",
                    chunk["id"].as_str().unwrap_or_default(),
                    chunk["domain"].as_str().unwrap_or_default(),
                    offset,
                    offset + text.chars().count()
                );
                if has_more {
                    let _ = write!(
                        out,
                        "\n\n… more available; call silt_research_read_source with offset={}",
                        offset + text.chars().count()
                    );
                }
                Ok(out)
            }
            "silt_research_note" => {
                let finding = text_arg(arguments, "finding")?;
                let source_ids: Vec<String> =
                    arguments.get("source_ids").and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default();
                let quote = arguments.get("quote").and_then(Value::as_str).map(str::to_owned);
                let note: silt_research::EvidenceNote =
                    self.ask(Request::ResearchNote { thread: self.thread.clone(), source_ids, finding, quote })?;
                Ok(format!("Recorded evidence note {} citing [{}].", note.id, note.source_ids.join(", ")))
            }
            "silt_in_flight" => {
                let path = text_arg(arguments, "path")?;
                let found: Vec<InFlight> =
                    self.ask(Request::InFlight { cwd: self.cwd.clone(), path, thread: Some(self.thread.clone()) })?;
                if found.is_empty() {
                    return Ok("No other thread is changing this path.".into());
                }
                let mut out = String::new();
                for item in found {
                    let owner = if item.owner.is_empty() { "you" } else { &item.owner };
                    let _ = writeln!(out, "thread {} ({owner}): {}", item.thread, item.files.join(", "));
                }
                Ok(out)
            }
            other => Err(format!("unknown tool {other}")),
        }
    }
}

/// The agents an agent may ask, with what each offers.
fn askable_text(agents: &[Askable]) -> String {
    if agents.is_empty() {
        return "No other agent can be asked here: none is installed on this machine, or this workspace's rules allow none."
            .into();
    }
    let mut out = String::from("Agents you may ask with silt_ask:\n");
    for agent in agents {
        let _ = write!(out, "- {} (agent: \"{}\")", agent.name, agent.id);
        let list = |choices: &[silt_daemon::protocol::AgentChoiceItem], current: Option<&String>| {
            choices
                .iter()
                .map(|choice| {
                    let default = if current == Some(&choice.id) { ", its default" } else { "" };
                    format!("{} ({}{default})", choice.id, choice.name)
                })
                .collect::<Vec<_>>()
                .join("; ")
        };
        if !agent.models.is_empty() {
            let _ = write!(out, "\n  models: {}", list(&agent.models, agent.model.as_ref()));
        }
        if !agent.efforts.is_empty() {
            let _ = write!(out, "\n  effort: {}", list(&agent.efforts, agent.effort.as_ref()));
        }
        out.push('\n');
    }
    out
}

/// An ask as its agent reads it: the report once there is one, or how to
/// get it.
fn ask_text(ask: &AskView) -> Result<String, String> {
    let on = match (&ask.model, &ask.effort) {
        (Some(model), Some(effort)) => format!(" on {model}, effort {effort}"),
        (Some(model), None) => format!(" on {model}"),
        _ => String::new(),
    };
    let thread = short(&ask.asked);
    let take = if ask.checkout == AskCheckout::Own && !ask.taken {
        format!(" It worked in a checkout of its own: take its changes into yours with silt_ask_take ask=\"{}\".", ask.id)
    } else {
        String::new()
    };
    match ask.state {
        AskState::Done => Ok(format!(
            "{}{on} reported back on ask {} (thread {thread}). It's another agent, not your user:\n\n{}\n\n\
             Follow up with silt_ask to=\"{}\".{take}",
            ask.agent_name,
            ask.id,
            ask.report.as_deref().unwrap_or_default(),
            ask.id
        )),
        AskState::Running => Ok(format!(
            "Ask {}: {}{on} is still working, in thread {thread}. Its report comes to you by itself when it's done; or wait \
             for it with silt_ask_wait ask=\"{}\".",
            ask.id, ask.agent_name, ask.id
        )),
        AskState::Stopped => {
            Ok(format!("Ask {} of {} was stopped: {}.{take}", ask.id, ask.agent_name, ask.why.as_deref().unwrap_or("it stopped")))
        }
        AskState::Failed => Err(format!(
            "Ask {} of {} failed: {}.",
            ask.id,
            ask.agent_name,
            ask.why.as_deref().unwrap_or("it ended without a report")
        )),
    }
}

fn research_run_text(run: &silt_research::ResearchRunView) -> String {
    let mut out = format!(
        "Deep research {} ({:?}, effort: {}): {}\nThread: {} · Sources: {} · Notes: {} · Workers: {}",
        run.id,
        run.stage,
        run.effort.label(),
        run.title,
        short(&run.thread),
        run.sources.len(),
        run.notes.len(),
        run.workers.len(),
    );
    if let Some(artifact) = &run.report_artifact_id {
        let _ = write!(
            out,
            "\nReport artifact: {} (v{}) — read with silt_artifact_read id=\"{}\"",
            artifact,
            run.report_version.unwrap_or(1),
            artifact
        );
    }
    if let Some(v) = &run.verification {
        let _ = write!(
            out,
            "\nVerification: {}/{} claims verified ({} partial, {} broken, {} unverified); {}/{} plan questions covered.",
            v.verified, v.total_claims, v.partial, v.broken, v.unverified, v.questions_covered, v.questions_total
        );
    }
    if let Some(err) = &run.error {
        let _ = write!(out, "\nNote: {err}");
    }
    if run.stage.is_active() {
        let _ = write!(out, "\nStill running; check progress with silt_research_status id=\"{}\".", run.id);
    }
    out
}

/// The longest source `silt_artifact_read` returns whole, beside its file.
const READ_INLINE_BYTES: usize = 64 << 10;

/// Writes a version read back to a file of its own outside the checkout,
/// and says where, with its source when it's short.
/// A file someone added to a page, written outside the checkout for the
/// agent to open; short text is returned whole too (ADR 0074).
fn asset_back(thread: &str, artifact: &str, asset: &str, read: &silt_proto::view::ArtifactContent) -> Result<String, String> {
    use base64::Engine as _;
    if !silt_proto::page::asset_id_ok(asset) {
        return Err(format!("{asset} isn't an asset's id"));
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(&read.data).map_err(|error| error.to_string())?;
    let extension = read
        .media_type
        .split(';')
        .next()
        .and_then(|kind| kind.rsplit('/').next())
        .map(|ext| {
            if ext == "svg+xml" {
                "svg"
            } else if ext == "plain" {
                "txt"
            } else {
                ext
            }
        })
        .filter(|ext| ext.bytes().all(|b| b.is_ascii_alphanumeric()))
        .unwrap_or("bin");
    let dir = env::temp_dir().join("silt-artifacts").join(short(thread));
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let path = dir.join(format!("{artifact}-asset-{asset}.{extension}"));
    std::fs::write(&path, &bytes).map_err(|error| error.to_string())?;
    let mut out = format!(
        "The file {asset} on artifact {artifact}'s page ({}, {} bytes) is at {}.",
        read.media_type,
        bytes.len(),
        path.display()
    );
    if read.media_type.starts_with("text/") || read.media_type.starts_with("application/json") {
        match std::str::from_utf8(&bytes) {
            Ok(text) if text.len() <= READ_INLINE_BYTES => {
                let _ = write!(out, "\n\n{text}");
            }
            _ => {}
        }
    }
    Ok(out)
}

fn read_back(thread: &str, read: &ArtifactRead) -> Result<String, String> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD.decode(&read.data).map_err(|error| error.to_string())?;
    let extension = match read.kind.as_str() {
        "html" => "html",
        "svg" => "svg",
        "markdown" => "md",
        "mermaid" => "mmd",
        _ => read.media_type.rsplit('/').next().filter(|ext| ext.bytes().all(|b| b.is_ascii_alphanumeric())).unwrap_or("bin"),
    };
    // The id is checked by the daemon; the thread's short form names the folder.
    let dir = env::temp_dir().join("silt-artifacts").join(short(thread));
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let path = dir.join(format!("{}-v{}.{extension}", read.id, read.version));
    std::fs::write(&path, &bytes).map_err(|error| error.to_string())?;
    let mut out = format!(
        "Artifact {} \"{}\" ({}), version {} of {}, is at {}.",
        read.id,
        read.title,
        read.kind,
        read.version,
        read.latest,
        path.display()
    );
    if let Some(system) = &read.design_system {
        let _ = write!(out, " It was styled with the {system} design system.");
    }
    let _ = write!(out, " Edit that file and pass its path to silt_artifact with id {} for a new version.", read.id);
    match std::str::from_utf8(&bytes) {
        Ok(text) if text.len() <= READ_INLINE_BYTES => {
            let _ = write!(out, "\n\n{text}");
        }
        _ => {}
    }
    Ok(out)
}

/// What `silt_artifact_guide` says of a doc, sheet or whiteboard when its
/// built-in skill can't be read.
const DOC_GUIDE: &str = "A doc is Markdown that people edit with you, in place. Give its first text as `content`; after that, change \
it with silt_artifact_doc's edits, which merge with what people type at the same moment, never with a new version. \
Read it first, since people may have changed it. Lead with the point, use headings a reader can scan, and keep raw \
HTML out: it shows as text.\n";
const SHEET_GUIDE: &str = "A sheet is a grid with formulas that people edit with you. Give its first cells as `content`, \
{\"rows\": [[\"Task\", \"Hours\"], [\"Design\", 3]]}, header row first; after that, write cells with \
silt_artifact_sheet. Use formulas (=SUM(B2:B9)) rather than computed numbers, so the sheet stays right as people \
change it, and keep one table per sheet with one header row. Show a share or an amount with the column's number format, \
silt_artifact_sheet's format {\"columns\": {\"C\": {\"format\": \"0%\"}}}, rather than a unit in the next cell.\n";
const WHITEBOARD_GUIDE: &str = "A whiteboard is notes, arrows, sections and strokes people arrange together, live. Give its first items as \
`content`: {\"items\": [{\"id\": \"goal\", \"type\": \"block\", \"x\": 0, \"y\": 0, \"w\": 160, \"h\": 100, \"text\": \"Ship M30\", \
\"color\": \"yellow\"}, {\"id\": \"a1\", \"type\": \"arrow\", \"from\": \"goal\", \"to\": \"risk\", \"label\": \"blocked by\"}]}. Types: block \
(a note; colour yellow, blue, green, pink or gray), arrow (from and to item ids, an optional label), section (a labelled \
frame, x, y, w, h, text), stroke (points). After that, add or move items with silt_artifact_data at items/<id>, \
and say something to the people there with silt_artifact_room. Lay items on a grid, 40 px apart, one idea per note.\n";

/// A file in the checkout, by `path` within it, as a page's asset: its name,
/// its media type by its extension, and its bytes as base64, at most 20 MiB.
fn asset_from(checkout: &std::path::Path, path: &str) -> Result<(String, String, String), String> {
    use base64::Engine as _;
    let root = checkout.canonicalize().map_err(|error| format!("the checkout can't be read: {error}"))?;
    let file = root.join(path).canonicalize().map_err(|_| format!("there's no file {path} in the checkout"))?;
    if !file.starts_with(&root) {
        return Err(format!("{path} isn't in the checkout"));
    }
    let extension = file.extension().and_then(|extension| extension.to_str()).unwrap_or_default().to_ascii_lowercase();
    let media_type = match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        other => return Err(format!("a page's file is a PNG, JPEG, GIF, WebP, SVG or PDF, not .{other}")),
    };
    let size = std::fs::metadata(&file).map_err(|error| error.to_string())?.len();
    if size > 20 << 20 {
        return Err(format!("{path} is over 20 MiB"));
    }
    let bytes = std::fs::read(&file).map_err(|error| error.to_string())?;
    let name = file.file_name().and_then(|name| name.to_str()).unwrap_or("file").to_owned();
    Ok((name, media_type.to_owned(), base64::engine::general_purpose::STANDARD.encode(bytes)))
}

/// What the guide says when no design system applies: where the look comes
/// from instead, as Silt ships no system to fall back on (ADR 0086,
/// ADR 0087).
const NO_SYSTEM: &str = "None applies: the person picked none for this project, the repository names no default in \
`.silt/design-systems/default` and its workspace none. The look is yours to decide, in this order:\n\
1. **A mockup of this project's product, or a page that shows it:** match the product. Before the first line, read \
its stylesheets and theme files (CSS custom properties, a Tailwind config, SCSS variables) and the components the \
screen is built from, and take its colours, type, spacing, radii and component shapes from them exactly.\n\
2. **Anything else:** commit to one look you could name in a few words, drawn from the subject, as artifact-design's \
\"Plan the tokens first\" says. Say it in one line of your reply.\n\n";

/// What `silt_artifact_guide` answers: the design guidance for `kind`, the
/// design system that applies and the others there are (ADR 0071).
fn guide_text(kind: &str, guide: &ArtifactGuide, skills: &[Skill]) -> String {
    // A skill with its folder, so the files it names beside it can be read
    // rather than searched for.
    let body = |name: &str| {
        let skill = skills.iter().find(|skill| skill.name == name)?;
        let text = skill.body().ok()?;
        Some(if skill.dir.is_dir() {
            format!("{text}\n\nThe files beside this skill are in `{}`.\n", skill.dir.display())
        } else {
            text
        })
    };
    let mut out = String::new();
    match kind {
        "html" => match body("artifact-design") {
            Some(text) => out.push_str(&text),
            None => out.push_str("Write a whole HTML document, and design it for both light and dark themes and every width.\n"),
        },
        "svg" => out.push_str(
            "An SVG artifact shows as an image: nothing in it runs and it gets no design system's tokens, so give it its \
own colours, readable in light and dark (a `prefers-color-scheme` rule inside the SVG works). For a chart, load the \
artifact-dataviz skill with silt_use_skill; for a diagram, artifact-diagramming.\n",
        ),
        "mermaid" => out.push_str(
            "Silt renders Mermaid in its own theme. Keep node labels short, label edges, and use the codebase's real \
names. The artifact-diagramming skill says what a diagram should show.\n",
        ),
        "markdown" => out.push_str(
            "Silt renders Markdown in its own styles, with no raw HTML. Lead with the point, use headings a reader can \
scan, and tables for comparisons.\n",
        ),
        kind if silt_proto::artifact_types::is_type(kind) => {
            if let Some(text) = body(&format!("artifact-{kind}")) {
                out.push_str(&text);
            }
            if let Some((schema, example)) = silt_proto::artifact_types::guide(kind) {
                let pretty = |value: &Value| serde_json::to_string_pretty(value).unwrap_or_default();
                let _ = write!(
                    out,
                    "\n# The content's schema\n\nGive `content` as JSON that fits this schema; a version that doesn't is refused \
with why. Revise one with `patch`, an RFC 6902 JSON Patch, rather than resending it.\n\n```json\n{}\n```\n\n# An example\n\n```json\n{}\n```\n",
                    pretty(&schema),
                    pretty(&example)
                );
            }
        }
        "doc" | "sheet" | "whiteboard" => match body(&format!("artifact-{kind}")) {
            Some(text) => out.push_str(&text),
            None => out.push_str(match kind {
                "doc" => DOC_GUIDE,
                "sheet" => SHEET_GUIDE,
                _ => WHITEBOARD_GUIDE,
            }),
        },
        "audio" => out.push_str("A sound plays as it is, with its waveform; give it a short title.\n"),
        _ => out.push_str("An image shows as it is; give it a short title.\n"),
    }
    if !matches!(kind, "html" | "slides" | "canvas") {
        return out;
    }
    let source = |source: DesignSource| match source {
        DesignSource::Project => "the repository's",
        DesignSource::Personal => "the person's own",
    };
    out.push_str("\n# The design system\n\n");
    match &guide.system {
        Some(system) => {
            let _ = writeln!(
                out,
                "This artifact uses {} (`{}`, {}), {}. Silt gives its frame these tokens as CSS custom properties for both \
themes and sets `data-theme` from the viewer, so use them with a fallback, as in `var(--bg, #fff)`. Pass \
`design_system` to silt_artifact to use another, or `none`.\n",
                system.title,
                system.name,
                source(system.source),
                guide.why.as_deref().unwrap_or("asked for")
            );
            if let Some(readme) = &system.readme {
                let _ = writeln!(out, "## Its rules\n\n{}\n", readme.trim());
            }
            if !system.tokens.is_empty() {
                out.push_str("## Its tokens\n\n");
                for (family, names) in &system.tokens {
                    let _ = writeln!(out, "- {family}: {}", names.join(", "));
                }
                out.push('\n');
            }
            if !system.components.is_empty() {
                out.push_str(
                    "## Its components\n\nTheir CSS is in the frame already. Use this markup and its classes, changing only the \
content and the state shown, and don't redraw a component listed here.\n\n",
                );
                for component in &system.components {
                    let _ = writeln!(out, "### `{}`\n\n```html\n{}\n```\n", component.name, component.html);
                    if let Some(guide) = &component.guide {
                        let _ = writeln!(out, "{}\n", guide.trim());
                    }
                }
            }
            if let (Some(dir), false) = (&system.dir, system.assets.is_empty()) {
                let _ = writeln!(
                    out,
                    "## Its assets\n\nIn `{dir}/assets/`: {}. A page can't load them from there: put a logo or an icon in as \
inline SVG or a `data:` URI read from that file, and read a group's README for where each is used.\n",
                    system.assets.iter().map(|path| format!("`{path}`")).collect::<Vec<_>>().join(", ")
                );
            }
        }
        None => {
            if let Some((name, why)) = &guide.missing {
                let mut why = why.chars();
                let why: String = why.next().map(|first| first.to_uppercase().chain(why).collect()).unwrap_or_default();
                let _ = writeln!(out, "{why} names `{name}`, which isn't on this machine, so it isn't used.\n");
            }
            out.push_str(NO_SYSTEM);
        }
    }
    let others: Vec<String> = guide
        .systems
        .iter()
        .filter(|system| guide.system.as_ref().is_none_or(|chosen| chosen.name != system.name))
        .map(|system| format!("`{}` ({}, {})", system.name, system.title, source(system.source)))
        .collect();
    if !others.is_empty() {
        if guide.system.is_some() {
            let _ = writeln!(
                out,
                "Other design systems: {}. silt_artifact_guide with `design_system` reads one.\n",
                others.join(", ")
            );
        } else {
            let _ = writeln!(
                out,
                "The person's and the repository's own systems: {}. Use one when the request names it or it plainly \
belongs to this project; if you can't tell and the person is there to answer, name them in a line and ask. \
silt_artifact_guide with `design_system` reads one.\n",
                others.join(", ")
            );
        }
    }
    out.push_str(
        "For a chart, also load the artifact-dataviz skill with silt_use_skill; for a diagram, artifact-diagramming; for a \
page that declares capabilities, artifact-capabilities; to write a design system for this project, design-system.\n",
    );
    out
}

fn render_page(page: &HistoryPage) -> String {
    let mut out = format!("Thread {} has {} history entries.", page.thread, page.total);
    match (page.entries.first(), page.entries.last()) {
        (Some(first), Some(last)) => {
            let _ = writeln!(out, " Entries {} to {}:", first.index, last.index);
        }
        _ => out.push_str(" No entries in this range.\n"),
    }
    for entry in &page.entries {
        let origin = match entry.origin.as_str() {
            "own" => String::new(),
            other => format!(" ({other} from {})", short(&entry.thread)),
        };
        // An agent must not take a rewound turn as part of the conversation (ADR 0029).
        let rewound = if entry.rewound { " (rewound by a revert, no longer part of the conversation)" } else { "" };
        let side = entry.side.as_deref().map(|side| format!(" (in subagent {side})")).unwrap_or_default();
        let text = match &entry.task {
            Some(task) => task_line(task),
            None => clipped(entry.text.trim()),
        };
        let _ = writeln!(out, "[{}] {}{origin}{side}{rewound}: {text}", entry.index, entry.kind);
    }
    out
}

/// An entry's text as an agent reads it: one long entry mustn't crowd the
/// rest of its page out of the tool's bounded answer.
fn clipped(text: &str) -> String {
    match text.char_indices().nth(ENTRY_CHARS) {
        Some((end, _)) => format!("{} …", &text[..end]),
        None => text.to_owned(),
    }
}

/// News of a subagent or background command, as one line.
fn task_line(task: &TaskView) -> String {
    let what = task.kind.as_deref().unwrap_or("task");
    let call = task.call.as_deref().map(|call| format!(", started by tool call {call}")).unwrap_or_default();
    let side = task.side.as_deref().map(|side| format!(", its entries marked subagent {side}")).unwrap_or_default();
    let summary = task.summary.as_deref().map(|summary| format!(": {}", summary.trim())).unwrap_or_default();
    format!("{what} {} {}{call}{side}{summary}", task.id, task.status)
}

fn clip(text: &str) -> String {
    let text = text.trim().replace('\n', " ");
    if text.chars().count() > 160 { text.chars().take(160).collect::<String>() + "…" } else { text }
}

/// The files of a skill's folder other than `SKILL.md`, by their paths in
/// it, one folder deep, as a skill's `references/` holds them.
fn skill_files(dir: &std::path::Path) -> Vec<String> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            for inner in std::fs::read_dir(entry.path()).into_iter().flatten().flatten() {
                if inner.file_type().is_ok_and(|kind| kind.is_file()) {
                    files.push(format!("{name}/{}", inner.file_name().to_string_lossy()));
                }
            }
        } else if name != "SKILL.md" {
            files.push(name);
        }
    }
    files
}

impl DaemonTools {
    /// `files`, as `{path: {content} | {base64} | {path} | null}`, a
    /// relative `path` read from the working directory as `path` is.
    fn files_arg(
        &self,
        arguments: &Value,
    ) -> Result<std::collections::BTreeMap<String, Option<silt_daemon::protocol::NewFile>>, String> {
        let Some(files) = arguments.get("files") else {
            return Ok(Default::default());
        };
        let files = files.as_object().ok_or("files is an object of paths and files")?;
        files
            .iter()
            .map(|(path, file)| {
                if file.is_null() {
                    return Ok((path.clone(), None));
                }
                let text = |name: &str| file.get(name).and_then(Value::as_str).map(str::to_owned);
                let from = self.path_arg(file);
                Ok((
                    path.clone(),
                    Some(silt_daemon::protocol::NewFile { content: text("content"), base64: text("base64"), path: from }),
                ))
            })
            .collect()
    }
}

/// A sheet as the agent reads it: each non-empty cell by address, what it
/// holds and, for a formula, its value.
fn sheet_text(view: &Value) -> String {
    let mut out = String::new();
    let rows = view["raw"].as_array().cloned().unwrap_or_default();
    for (row, cells) in rows.iter().enumerate() {
        for (column, raw) in cells.as_array().into_iter().flatten().enumerate() {
            let raw = raw.as_str().unwrap_or_default();
            if raw.is_empty() {
                continue;
            }
            let value = view["values"][row][column].as_str().unwrap_or_default();
            let address = silt_sheet::address(row, column);
            if raw.starts_with('=') {
                let _ = writeln!(out, "{address}: {raw} → {value}");
            } else {
                let _ = writeln!(out, "{address}: {raw}");
            }
        }
    }
    if out.is_empty() { "The sheet is empty.".into() } else { out }
}

/// `edits`, checked here as the MCP server checks only numbers: a list of
/// `{old, new}` strings.
fn edits_arg(arguments: &Value) -> Result<Vec<silt_proto::artifact::Edit>, String> {
    let Some(edits) = arguments.get("edits") else {
        return Ok(Vec::new());
    };
    let edits = edits.as_array().ok_or("edits is a list of {old, new}")?;
    edits
        .iter()
        .enumerate()
        .map(|(at, edit)| {
            let field = |name: &str| edit.get(name).and_then(Value::as_str).map(str::to_owned);
            match (field("old"), field("new")) {
                (Some(old), Some(new)) => Ok(silt_proto::artifact::Edit { old, new, file: field("file") }),
                _ => Err(format!("edit {} needs old and new text", at + 1)),
            }
        })
        .collect()
}

/// How long a page's tool may take, past the daemon's own wait.
const PAGE_TOOL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(70);

/// `silt sample-tools`: the tools a page gave its question, served to the
/// agent answering it; each call is run by the page (ADR 0072).
struct PageTools {
    ask: String,
    listed: Value,
}

impl silt_mcp::Backend for PageTools {
    fn call(&mut self, tool: &str, arguments: &Value) -> Result<String, String> {
        let request = Request::SampleToolCall { ask: self.ask.clone(), name: tool.to_owned(), input: arguments.clone() };
        match client::send(&paths::socket_path(), &request, Some(PAGE_TOOL_TIMEOUT)) {
            Ok(Response::Ok { data: Value::String(text) }) => Ok(text),
            Ok(Response::Ok { data }) => Ok(data.to_string()),
            Ok(Response::Error { message }) => Err(message),
            Err(error) => Err(format!("the Silt daemon is not answering: {error}")),
        }
    }

    fn listed(&self) -> Option<Value> {
        Some(self.listed.clone())
    }
}

pub fn serve_page_tools(file: &std::path::Path) -> Result<(), Exn<CliError>> {
    let text = std::fs::read_to_string(file).or_raise(|| CliError(format!("cannot read {}", file.display())))?;
    let offered: Value = serde_json::from_str(&text).or_raise(|| CliError("the page's tools aren't JSON".into()))?;
    let ask = offered["ask"].as_str().unwrap_or_default().to_owned();
    let listed = offered["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|tool| {
            serde_json::json!({
                "name": tool["name"],
                "description": tool["description"],
                "inputSchema": if tool["input_schema"].is_object() { tool["input_schema"].clone() } else { serde_json::json!({"type": "object"}) },
            })
        })
        .collect();
    let mut tools = PageTools { ask, listed: Value::Array(listed) };
    silt_mcp::serve(io::stdin().lock(), io::stdout().lock(), &mut tools).or_raise(|| CliError("the MCP connection failed".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use silt_daemon::protocol::{DesignComponentView, DesignSystemView};

    #[test]
    fn an_asset_is_a_picture_or_a_pdf_within_the_checkout() {
        let dir = tempfile::tempdir().expect("dir");
        let checkout = dir.path().join("repo");
        std::fs::create_dir_all(checkout.join("docs")).expect("mkdir");
        std::fs::write(checkout.join("docs/plan.png"), b"\x89PNG").expect("write");
        std::fs::write(checkout.join("run.sh"), b"echo").expect("write");
        std::fs::write(dir.path().join("secret.png"), b"\x89PNG").expect("write");
        let (name, media_type, data) = asset_from(&checkout, "docs/plan.png").expect("a picture");
        assert_eq!((name.as_str(), media_type.as_str(), data.as_str()), ("plan.png", "image/png", "iVBORw=="));
        assert!(asset_from(&checkout, "run.sh").is_err(), "only pictures and PDFs");
        assert!(asset_from(&checkout, "../secret.png").is_err(), "nothing outside the checkout");
    }

    fn system(name: &str, source: DesignSource, readme: Option<&str>) -> DesignSystemView {
        DesignSystemView {
            name: name.into(),
            title: name.to_uppercase(),
            source,
            readme: readme.map(str::to_owned),
            tokens: [("color".to_owned(), vec!["--bg".to_owned(), "--fg-1".to_owned()])].into(),
            components: readme
                .map(|_| DesignComponentView {
                    name: "button".into(),
                    about: "The button.".into(),
                    html: "<!-- The button. -->\n<button class=\"n-button\">Go</button>".into(),
                    guide: Some("Use one primary per view.".into()),
                })
                .into_iter()
                .collect(),
            dir: readme.map(|_| "/repo/.silt/design-systems/nous".to_owned()),
            assets: readme.map(|_| vec!["Logos/mark.svg".to_owned()]).unwrap_or_default(),
        }
    }

    #[test]
    fn the_guide_gives_the_design_skill_the_system_that_applies_and_the_others() {
        let data = tempfile::tempdir().expect("temp dir");
        let root = silt_agents::builtin::builtin_skills_root(data.path()).expect("skills");
        let checkout = tempfile::tempdir().expect("temp dir");
        let skills = conventions::discover_skills_with(checkout.path(), None, Some(&root));
        let guide = ArtifactGuide {
            system: Some(system("nous", DesignSource::Project, Some("Use `accent` sparingly."))),
            why: Some("the repository's default".into()),
            systems: vec![system("nous", DesignSource::Project, None), system("acme", DesignSource::Personal, None)],
            missing: None,
        };
        let text = guide_text("html", &guide, &skills);
        assert!(text.starts_with("# Making an artifact"), "{text}");
        assert!(text.contains("This artifact uses NOUS (`nous`, the repository's), the repository's default."), "{text}");
        assert!(text.contains("Use `accent` sparingly.") && text.contains("- color: --bg, --fg-1"), "{text}");
        assert!(
            text.contains("## Its components")
                && text.contains("### `button`\n\n```html\n<!-- The button. -->\n<button class=\"n-button\">Go</button>\n```\n\nUse one primary per view.")
                && text.contains("In `/repo/.silt/design-systems/nous/assets/`: `Logos/mark.svg`."),
            "{text}"
        );
        assert!(text.contains("Other design systems: `acme` (ACME, the person's own)."), "{text}");

        let gone = ("plain".to_owned(), "the workspace's default".to_owned());
        let none = ArtifactGuide { system: None, why: None, systems: vec![guide.systems[1].clone()], missing: Some(gone) };
        let text = guide_text("html", &none, &skills);
        assert!(text.contains("None applies") && text.contains("match the product"), "{text}");
        assert!(text.contains("The workspace's default names `plain`, which isn't on this machine"), "{text}");
        assert!(text.contains("own systems: `acme` (ACME, the person's own). Use one when the request names it"), "{text}");
        assert!(!text.contains("Other design systems"), "{text}");
        let svg = guide_text("svg", &guide, &skills);
        assert!(svg.contains("artifact-dataviz") && !svg.contains("Other design systems"), "{svg}");
    }

    #[test]
    fn the_guide_gives_each_edited_kind_its_skill_or_a_short_guide() {
        let data = tempfile::tempdir().expect("temp dir");
        let root = silt_agents::builtin::builtin_skills_root(data.path()).expect("skills");
        let checkout = tempfile::tempdir().expect("temp dir");
        let skills = conventions::discover_skills_with(checkout.path(), None, Some(&root));
        let guide = ArtifactGuide { system: None, why: None, systems: Vec::new(), missing: None };
        for (kind, short) in [("doc", DOC_GUIDE), ("sheet", SHEET_GUIDE), ("whiteboard", WHITEBOARD_GUIDE)] {
            let skill = skills.iter().find(|skill| skill.name == format!("artifact-{kind}")).expect("built-in skill");
            let body = skill.body().expect("skill body");
            assert!(guide_text(kind, &guide, &skills).starts_with(body.as_str()), "{kind}");
            assert!(guide_text(kind, &guide, &[]).starts_with(short), "{kind}");
        }
    }
}
