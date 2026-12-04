//! Adapters for agent CLIs (ADR 0007, ADR 0012). The session files an
//! agent writes are the record; this crate finds them, reads them
//! incrementally, derives an agent-independent view of the conversation,
//! writes them back on another machine, and turns one agent's conversation
//! into another's.

pub mod acp;
pub mod antigravity;
pub mod builtin;
pub mod claude;
pub mod cloud;
pub mod codex;
pub mod conventions;
pub mod copilot;
mod entry;
mod error;
pub mod gemini;
pub mod history;
pub mod memory;
pub mod oneshot;
pub mod opencode;
pub mod qudiks;
mod render;
mod rewrite;
pub mod screenshot;
pub mod sign_in;
mod tail;
pub mod time;
pub mod tool;
pub mod usage;

use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub use entry::{Entry, Task, TaskKind, TaskStatus, notice, notice_text};
pub use error::AgentError;
pub use render::{Role, render_transcript, translated_text};
pub use rewrite::{CheckedSession, RecordedSession, Rewrites, is_safe_id, is_side_file_name};
pub use silt_workspace::SandboxSupport;
pub use tail::{complete_lines, complete_lines_ending};

use conventions::NativeConventions;

/// A turn boundary read from a transcript, for agents whose hooks Silt
/// doesn't install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mark {
    PromptSubmitted,
    ToolStarted { tool_use_id: String, tool: String },
    ToolFinished { tool_use_id: String },
    Stopped,
}

/// What one transcript record adds to the conversation.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Read {
    pub entries: Vec<Entry>,
    pub marks: Vec<Mark>,
    /// The subagent the record is from, for agents that write a subagent's
    /// records into the session's own file; named as its `Task` news names
    /// its `side`.
    pub side: Option<String>,
}

/// A file that restoring a session writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Write {
    /// A transcript, which replaces the agent's own and keeps a copy of it
    /// when it has lines the recording lacks.
    Transcript {
        path: PathBuf,
        lines: String,
    },
    File {
        path: PathBuf,
        bytes: Vec<u8>,
    },
}

/// What restoring a session writes, decided before anything is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restore {
    /// The transcript the agent resumes from.
    pub transcript: PathBuf,
    pub writes: Vec<Write>,
}

impl Restore {
    pub fn apply(&self) -> Result<(), AgentError> {
        for write in &self.writes {
            let (Write::Transcript { path, .. } | Write::File { path, .. }) = write;
            std::fs::create_dir_all(path.parent().ok_or_else(|| AgentError::NoDirectory(path.clone()))?)?;
            match write {
                Write::Transcript { path, lines } => replace_transcript(path, lines)?,
                Write::File { path, bytes } => std::fs::write(path, bytes)?,
            }
        }
        Ok(())
    }

    /// Side files of the session, kept under `dir`.
    pub(crate) fn side_files(&mut self, dir: &Path, session: &CheckedSession) {
        for (name, bytes) in &session.attachments {
            self.writes.push(Write::File { path: dir.join(name), bytes: bytes.clone() });
        }
    }
}

impl Read {
    pub fn unparseable() -> Self {
        Self { entries: vec![Entry::unparseable()], ..Self::default() }
    }
}

/// Reads one transcript file's records in order. Some agents write a
/// message again when it grows, so a reader may remember what it has seen.
pub trait Reader: Send {
    fn push(&mut self, line: &str) -> Read;

    /// Whether what it read before changes how it reads a line, so a
    /// reader for a session read before must be shown its earlier lines.
    fn remembers(&self) -> bool {
        true
    }
}

/// A reader for agents whose records stand alone.
pub struct Stateless(pub fn(&str) -> Read);

impl Reader for Stateless {
    fn push(&mut self, line: &str) -> Read {
        (self.0)(line)
    }

    fn remembers(&self) -> bool {
        false
    }
}

/// How Silt learns what an agent does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capture {
    /// An append-only transcript, which also marks turns and tools.
    Transcript,
    /// A transcript, with turns and tools reported through Silt's hooks.
    Hooks,
    /// A store, read whole with [`Agent::snapshot`].
    Snapshot,
}

/// How a new session gets its id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionIds {
    /// Silt picks it and passes it to the agent.
    Chosen,
    /// The agent picks it; Silt finds the session once it is written.
    Discovered,
}

/// How a session is started or continued.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    New {
        id: Option<String>,
    },
    Resume {
        id: String,
        /// What to tell it first, where the agent takes a prompt as it
        /// resumes, such as what changed in its sandbox (ADR 0102).
        prompt: Option<String>,
    },
    /// A new session whose first prompt carries the earlier conversation.
    Primed {
        id: Option<String>,
        prompt: String,
    },
}

/// Silt's MCP server for the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServer {
    pub command: PathBuf,
    pub args: Vec<String>,
}

/// The name agents see Silt's tools under: `mcp__silt__…`.
pub const SILT_SERVER: &str = "silt";
/// The name agents see the computer tools under, so they read as the
/// family's own: `mcp__computer__left_click` (ADR 0161).
pub const COMPUTER_SERVER: &str = "computer";

/// Everything Silt adds to an agent run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    pub start: Start,
    /// Where the agent runs.
    pub cwd: PathBuf,
    pub mcp: McpServer,
    /// The computer tools' server, when the workspace allows computer use.
    pub computer: Option<McpServer>,
    /// Shell command that forwards hook events: `<command> <Event>`.
    pub hook_command: String,
    /// The `silt` that command runs, for agents that can start a program
    /// without a shell, which Windows needs: its agents pick Git Bash or
    /// PowerShell, and the two read a quoted path differently.
    pub hook_program: PathBuf,
    /// Rules and skills the agent doesn't read by itself.
    pub instructions: Option<String>,
    /// A directory Silt may use for per-run configuration files.
    pub scratch: PathBuf,
    /// Skill directories to hand the agent natively, where it can load them.
    pub skills: Vec<PathBuf>,
    pub args: Vec<String>,
    /// What its workspace's rules hold the agent to (ADR 0065).
    pub locks: Locks,
    /// Variables its workspace gives every agent, such as its own
    /// `CLAUDE_CONFIG_DIR`.
    pub env: Vec<(String, String)>,
    /// Where it keeps what it remembers of the project, from [`Agent::memory`].
    pub memory: Option<PathBuf>,
    /// Whether it may use its own computer use (ADR 0161). When not, an
    /// adapter whose CLI has one denies it, in case the person turned it on.
    pub own_computer: bool,
}

/// An agent CLI's own computer use (ADR 0161). Only the person can turn one
/// on, in the CLI: none takes it from a flag, a setting or its environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnComputer {
    /// What the CLI calls it.
    pub name: &'static str,
    /// The systems it runs on, as [`std::env::consts::OS`] names them.
    pub systems: &'static [&'static str],
    /// How the person turns it on.
    pub turn_on: &'static str,
}

impl OwnComputer {
    pub fn runs_on(&self, os: &str) -> bool {
        self.systems.contains(&os)
    }
}

/// What a run of `agent` with `args` on `os` gets for computer use: its
/// CLI's own when the rules give it that and it has one there, else Silt's
/// as the rules allow (ADR 0161).
pub fn run_computer(
    rules: &silt_workspace::ComputerRules,
    agent: &dyn Agent,
    args: &[String],
    model: Option<&str>,
    sandboxed: bool,
    os: &str,
) -> silt_workspace::RunComputer {
    let key = silt_workspace::agent_key(agent.id());
    match rules.for_run(&key, model, sandboxed) {
        silt_workspace::RunComputer::Builtin if !agent.own_computer(args).is_some_and(|own| own.runs_on(os)) => {
            silt_workspace::ComputerRules { builtin: false, ..*rules }.for_run(&key, model, sandboxed)
        }
        run => run,
    }
}

impl LaunchPlan {
    /// A variable the run's workspace gives it, such as its own agent home.
    pub fn given(&self, name: &str) -> Option<PathBuf> {
        self.env.iter().rev().find(|(key, _)| key == name).map(|(_, value)| PathBuf::from(value))
    }

    /// The MCP servers to write into the agent's configuration, by name.
    pub fn servers(&self) -> impl Iterator<Item = (&'static str, &McpServer)> {
        std::iter::once((SILT_SERVER, &self.mcp)).chain(self.computer.iter().map(|server| (COMPUTER_SERVER, server)))
    }
}

/// The project's memory every agent shares while they share memory (ADR
/// 0137): Claude Code's folder for the project at `cwd`, which Silt keeps
/// every thread of the project in.
pub fn shared_memory(home: &Path, env: &dyn Fn(&str) -> Option<String>, cwd: &Path) -> Option<PathBuf> {
    let root = project_root(cwd)?;
    claude::ClaudeCode
        .memory_stores(home, env, Some(&root))
        .into_iter()
        .find(|store| store.kind == memory::Kind::Memory)
        .map(|store| store.path)
}

/// The root an agent keys a project by for the folder `cwd`: a managed
/// checkout's clone, a worktree's main working tree, else the nearest
/// folder with a `.git`. `None` outside a repository.
pub fn project_root(cwd: &Path) -> Option<PathBuf> {
    if let Some(clone) = managed_clone(cwd) {
        return Some(clone);
    }
    let dot_git = cwd.ancestors().map(|dir| dir.join(".git")).find(|path| path.exists())?;
    let root = dot_git.parent()?.to_path_buf();
    let Ok(pointer) = std::fs::read_to_string(&dot_git) else { return Some(root) };
    // A worktree's `.git` names `<common>/worktrees/<id>`.
    let git_dir = PathBuf::from(pointer.trim().strip_prefix("gitdir:").unwrap_or_default().trim());
    let git_dir = if git_dir.is_absolute() { git_dir } else { root.join(git_dir) };
    match git_dir.parent() {
        Some(worktrees) if worktrees.file_name().is_some_and(|name| name == "worktrees") => {
            let common = worktrees.parent()?;
            Some(if common.file_name().is_some_and(|name| name == ".git") { common.parent()?.to_path_buf() } else { root })
        }
        _ => Some(root),
    }
}

/// The clone a managed checkout at or above `cwd` was made from: its git dir
/// is `<clone>/.git/silt/clones/<id>.git`, as `silt_git` makes it, or for a
/// checkout made in a checkout, that checkout's git dir's. `None` for any
/// other folder, a clone or a worktree included.
pub fn managed_clone(cwd: &Path) -> Option<PathBuf> {
    let dot_git = cwd.ancestors().map(|dir| dir.join(".git")).find(|path| path.exists())?;
    let pointer = std::fs::read_to_string(&dot_git).ok()?;
    let git_dir = PathBuf::from(pointer.trim().strip_prefix("gitdir:")?.trim());
    let git_dir = if git_dir.is_absolute() { git_dir } else { dot_git.parent()?.join(git_dir) };
    let mut common = managed_source(&git_dir)?;
    while let Some(source) = managed_source(common) {
        common = source;
    }
    (common.file_name()? == ".git").then(|| common.parent().map(Path::to_path_buf)).flatten()
}

fn managed_source(git_dir: &Path) -> Option<&Path> {
    let clones = git_dir.parent()?;
    let silt = clones.parent()?;
    (git_dir.extension()? == "git" && clones.file_name()? == "clones" && silt.file_name()? == "silt").then_some(silt.parent()?)
}

/// What a workspace's rules hold an agent to, passed as the agent's own
/// settings where it has them (ADR 0065).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Locks {
    /// It may not skip asking, nor switch to a mode that does.
    pub no_bypass: bool,
    /// It runs in its own sandbox, failing rather than running without it.
    pub sandbox: bool,
    /// What its sandbox and file tools may not read or write.
    pub deny: Vec<PathBuf>,
}

/// The first of `args` that is one of `flags`, alone or as `--flag=value`,
/// or one of `valued`'s flags with one of its values, as `--flag value` or
/// `--flag=value`.
pub fn flag_in(args: &[String], flags: &[&str], valued: &[(&str, &[&str])]) -> Option<String> {
    for (index, arg) in args.iter().enumerate() {
        if arg == "--" {
            return None;
        }
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value)),
            _ => (arg.as_str(), None),
        };
        if flags.contains(&name) {
            return Some(arg.clone());
        }
        for (flag, values) in valued {
            if name == *flag {
                let value = inline.or_else(|| args.get(index + 1).map(String::as_str));
                if let Some(value) = value.filter(|value| values.contains(value)) {
                    return Some(format!("{flag} {value}"));
                }
            }
        }
    }
    None
}

/// The process to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub program: OsString,
    pub args: Vec<OsString>,
    pub envs: Vec<(OsString, OsString)>,
}

impl Launch {
    /// `SILT_<AGENT>_BIN` overrides the program, as tests and wrappers do.
    pub fn new(command: &str) -> Self {
        let variable = format!("SILT_{}_BIN", command.to_ascii_uppercase());
        Self { program: std::env::var_os(variable).unwrap_or_else(|| command.into()), args: Vec::new(), envs: Vec::new() }
    }

    pub fn arg(&mut self, arg: impl Into<OsString>) -> &mut Self {
        self.args.push(arg.into());
        self
    }

    pub fn env(&mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> &mut Self {
        self.envs.push((key.into(), value.into()));
        self
    }
}

/// A session found on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub id: String,
    pub transcript: PathBuf,
}

/// A session the agent has on disk, which may have ended long ago.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnDisk {
    pub id: String,
    pub transcript: PathBuf,
    /// Where it ran, when its files say.
    pub cwd: Option<PathBuf>,
    pub started_ms: Option<i64>,
}

/// One agent CLI.
/// What [`Agent::project_state`] keeps from a sandboxed run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectState {
    /// Folders holding every project's state, hidden.
    pub hide: Vec<PathBuf>,
    /// This project's own folders inside them, shown again.
    pub own: Vec<PathBuf>,
    /// Files every project writes to, each run given an empty one of its own.
    pub fresh: Vec<PathBuf>,
    /// Files each run gets its own copy of, never written back: what it
    /// writes there would otherwise configure later runs outside the sandbox.
    pub copied: Vec<PathBuf>,
}

pub trait Agent: Send + Sync {
    /// The name recorded with its sessions.
    fn id(&self) -> &'static str;
    /// The command people run.
    fn command(&self) -> &'static str;
    fn display_name(&self) -> &'static str;
    fn native(&self) -> NativeConventions;
    fn reader(&self) -> Box<dyn Reader>;
    fn capture(&self) -> Capture {
        Capture::Transcript
    }
    fn session_ids(&self) -> SessionIds;
    /// Where a session's main transcript is or will be.
    fn transcript(&self, cwd: &Path, id: &str) -> Option<PathBuf>;
    /// Further transcripts next to the main one, such as subagents', keyed
    /// by name.
    fn side_transcripts(&self, _transcript: &Path) -> Vec<(String, PathBuf)> {
        Vec::new()
    }
    /// The directory of side files the transcript refers to by path.
    fn session_dir(&self, _transcript: &Path) -> Option<PathBuf> {
        None
    }
    /// Files to keep with the session, by name relative to the session dir.
    fn attachments(&self, _transcript: &Path) -> Vec<(String, PathBuf)> {
        Vec::new()
    }
    /// The newest session started in `cwd` no earlier than `since_ms` whose
    /// id isn't in `known`.
    fn discover(&self, cwd: &Path, since_ms: i64, known: &[String]) -> Option<Found>;
    /// Every session on disk, for importing (ADR 0043). An agent that can
    /// only be asked per directory is asked in each of `dirs`.
    fn on_disk(&self, _dirs: &[PathBuf]) -> Vec<OnDisk> {
        Vec::new()
    }
    /// The session's records as of now, for agents read by snapshot.
    /// `cwd` is the folder the session ran in, as an agent that keeps its
    /// sessions per project finds them only from there.
    fn snapshot(&self, _found: &Found, _cwd: &Path) -> Result<Vec<String>, AgentError> {
        Err(AgentError::NoSnapshot)
    }
    /// Identifies a snapshot record, so a record is stored once.
    fn record_key(&self, _line: &str) -> Option<String> {
        None
    }
    /// A new id for a fork of session `from`.
    fn fork_id(&self, _from: &str) -> String {
        uuid::Uuid::new_v4().to_string()
    }
    /// Whether [`Agent::restore`] can bring `session` back, or the agent
    /// must start primed with the conversation instead, as an agent that
    /// resumes only from a store of its own which Silt can't write.
    fn can_restore(&self, _session: &CheckedSession) -> bool {
        true
    }
    /// Writes a recorded session so the agent continues it in `cwd`.
    /// Returns the main transcript to keep tailing.
    fn restore(&self, root: &Path, cwd: &Path, session: &CheckedSession) -> Result<PathBuf, AgentError>;
    /// A native session holding `entries`, recorded by any agent, or `None`
    /// when this agent has no translation and needs a primed session.
    fn translate(&self, _entries: &[Entry], _cwd: &Path, _id: &str) -> Option<Vec<String>> {
        None
    }
    fn launch(&self, plan: &LaunchPlan) -> Result<Launch, AgentError>;
    /// The first of `args` that stops the agent asking before it acts, such
    /// as Claude Code's `--dangerously-skip-permissions`.
    fn bypass_flag(&self, _args: &[String]) -> Option<String> {
        None
    }
    /// Its CLI's own computer use, when a run with `args` can have it.
    fn own_computer(&self, _args: &[String]) -> Option<OwnComputer> {
        None
    }
    /// Whether Silt can start it in its own sandbox, and deny it paths there.
    fn sandbox_support(&self) -> SandboxSupport {
        SandboxSupport::None
    }
    /// Where it keeps its sessions and settings, which Silt's sandbox keeps
    /// writable (ADR 0093). `env` reads the run's variables.
    fn homes(&self, _home: &Path, _env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
        Vec::new()
    }
    /// The files in its homes that hold its stored sign-in, hidden in Silt's
    /// sandbox so the agent's own credential never enters it (ADR 0093): the
    /// gateway adds what it needs to reach its model instead. `env` reads the
    /// run's variables.
    fn sign_in(&self, _home: &Path, _env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
        Vec::new()
    }
    /// The files in its homes that configure what it runs — hooks, MCP server
    /// commands, and the like — kept read-only in Silt's sandbox so an agent
    /// can't plant one that runs on the host the next time it starts outside a
    /// sandbox (ADR 0093, CVE-2026-25725). The daemon creates an absent one
    /// first, so pinning it closes the gap either way. Its sessions and other
    /// state stay writable. `env` reads the run's variables.
    fn read_only_home(&self, _home: &Path, _env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
        Vec::new()
    }
    /// What in its homes belongs to every project, which a run in `cwd`
    /// mustn't read: other projects' sessions are another workspace's history
    /// (ADR 0065). `env` reads the run's variables.
    fn project_state(&self, _home: &Path, _env: &dyn Fn(&str) -> Option<String>, _cwd: &Path) -> ProjectState {
        ProjectState::default()
    }
    /// Where it should keep what it remembers of the project at `cwd`, when
    /// it would pick another folder by itself: in a managed checkout, the
    /// one it picks in the checkout's clone, which every thread of the
    /// project shares, rather than the checkout's own, which none reads after
    /// the thread (ADR 0137). `env` reads the run's variables.
    fn memory(&self, _home: &Path, _env: &dyn Fn(&str) -> Option<String>, _cwd: &Path) -> Option<PathBuf> {
        None
    }
    /// Brings what threads remembered in folders of their own into the one
    /// [`Agent::memory`] gives the project at `cwd`, once, before a run there.
    /// Gives the memories brought in. `env` reads the run's variables.
    /// `shared` is the folder every agent shares for the project while
    /// agents share memory (ADR 0137), which its own may be linked to.
    fn gather_memory(
        &self,
        _home: &Path,
        _env: &dyn Fn(&str) -> Option<String>,
        _cwd: &Path,
        _shared: Option<&Path>,
    ) -> std::io::Result<Vec<String>> {
        Ok(Vec::new())
    }
    /// Brings what it remembered about the person outside its memory, such
    /// as Gemini CLI's added lines in `GEMINI.md`, into `everywhere`, once:
    /// `brought` keeps what was. Gives the memories brought in.
    fn bring_in_everywhere(
        &self,
        _home: &Path,
        _env: &dyn Fn(&str) -> Option<String>,
        _everywhere: &Path,
        _brought: &Path,
    ) -> std::io::Result<Vec<String>> {
        Ok(Vec::new())
    }
    /// Moves what it filed about the person under the project at `cwd`,
    /// memories of kind `user`, to the store `everywhere`, which every
    /// project reads (ADR 0137). Gives the memories moved.
    fn move_person_memory(
        &self,
        home: &Path,
        env: &dyn Fn(&str) -> Option<String>,
        cwd: &Path,
        everywhere: &Path,
    ) -> std::io::Result<Vec<String>> {
        let Some(root) = project_root(cwd) else { return Ok(Vec::new()) };
        let mut moved = Vec::new();
        for store in self.memory_stores(home, env, Some(&root)) {
            if store.kind == memory::Kind::Memory {
                moved.extend(memory::move_kind(&store.path, "user", everywhere)?);
            }
        }
        Ok(moved)
    }
    /// It's given the index of what holds in every project, as its own
    /// memory has no place for it.
    fn reads_everywhere(&self) -> bool {
        false
    }
    /// Where it keeps what it remembers of the project whose clone is
    /// `project`, or, without one, what it remembers everywhere (ADR 0137).
    /// `env` reads the run's variables.
    fn memory_stores(&self, _home: &Path, _env: &dyn Fn(&str) -> Option<String>, _project: Option<&Path>) -> Vec<memory::Store> {
        Vec::new()
    }
    /// The model APIs it calls with a key from a variable, which Silt's
    /// gateway adds instead, so its sandbox never holds the key (ADR 0093).
    fn model_apis(&self) -> &'static [ModelApi] {
        &[]
    }
    /// The hosts it needs to work at all, sign-ins included, which a
    /// sandbox that reaches only listed hosts reaches too.
    fn model_hosts(&self) -> &'static [&'static str] {
        &[]
    }
}

/// A model API an agent calls with a key it reads from `variable`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelApi {
    pub variable: &'static str,
    pub host: &'static str,
    /// The header the key goes in, lower-case.
    pub header: &'static str,
    /// What goes before the key in it, such as `Bearer`; empty for none.
    pub scheme: &'static str,
}

const ANTHROPIC: [ModelApi; 3] = [
    ModelApi { variable: "ANTHROPIC_API_KEY", host: "api.anthropic.com", header: "x-api-key", scheme: "" },
    ModelApi { variable: "ANTHROPIC_AUTH_TOKEN", host: "api.anthropic.com", header: "authorization", scheme: "Bearer" },
    ModelApi { variable: "CLAUDE_CODE_OAUTH_TOKEN", host: "api.anthropic.com", header: "authorization", scheme: "Bearer" },
];
const OPENAI: [ModelApi; 2] = [
    ModelApi { variable: "OPENAI_API_KEY", host: "api.openai.com", header: "authorization", scheme: "Bearer" },
    ModelApi { variable: "CODEX_API_KEY", host: "api.openai.com", header: "authorization", scheme: "Bearer" },
];
const GEMINI: [ModelApi; 2] = [
    ModelApi { variable: "GEMINI_API_KEY", host: "generativelanguage.googleapis.com", header: "x-goog-api-key", scheme: "" },
    ModelApi { variable: "GOOGLE_API_KEY", host: "generativelanguage.googleapis.com", header: "x-goog-api-key", scheme: "" },
];
const OPENROUTER: ModelApi =
    ModelApi { variable: "OPENROUTER_API_KEY", host: "openrouter.ai", header: "authorization", scheme: "Bearer" };

pub(crate) const CLAUDE_APIS: [ModelApi; 3] = ANTHROPIC;
pub(crate) const CODEX_APIS: [ModelApi; 2] = OPENAI;
pub(crate) const GEMINI_APIS: [ModelApi; 2] = GEMINI;
pub(crate) const OPENCODE_APIS: [ModelApi; 8] =
    [ANTHROPIC[0], ANTHROPIC[1], ANTHROPIC[2], OPENAI[0], OPENAI[1], GEMINI[0], GEMINI[1], OPENROUTER];

/// `$variable` when the run sets it, else `dir` in the home folder.
pub(crate) fn home_from(home: &Path, env: &dyn Fn(&str) -> Option<String>, variable: &str, dir: &str) -> PathBuf {
    env(variable).filter(|value| !value.is_empty()).map_or_else(|| home.join(dir), PathBuf::from)
}

/// The environment variables that say where agents keep their sessions.
pub const HOME_VARIABLES: [&str; 6] =
    ["HOME", "CLAUDE_CONFIG_DIR", "CODEX_HOME", "QUDIKS_HOME", "GEMINI_CLI_HOME", "COPILOT_HOME"];

pub const AGENTS: [&dyn Agent; 7] = [
    &claude::ClaudeCode,
    &codex::Codex,
    &qudiks::Qudiks,
    &gemini::Gemini,
    &antigravity::Antigravity,
    &opencode::OpenCode,
    &copilot::Copilot,
];

/// The agent recorded as `name`, or run as the command `name`, including
/// the sessions Silt records itself for agents the web UI starts.
pub fn agent(name: &str) -> Option<&'static dyn Agent> {
    AGENTS
        .into_iter()
        .find(|agent| agent.id() == name || agent.command() == name)
        .or_else(|| (name == acp::AGENT).then_some(&acp::Acp as &dyn Agent))
}

/// The reader for an agent's transcripts; unknown agents' records are kept
/// but read as nothing.
pub fn reader(agent_id: &str) -> Box<dyn Reader> {
    match agent(agent_id) {
        Some(agent) => agent.reader(),
        None => Box::new(Stateless(|_| Read::default())),
    }
}

/// Readers for many sessions' transcripts, for reading a log in order.
/// Only the most recently read ones are kept: a long-running reader of every
/// session, like the server's index, would otherwise keep one per session
/// ever seen. A session read again after its reader went starts afresh.
#[derive(Default)]
pub struct Transcripts {
    readers: std::collections::HashMap<TranscriptKey, KeptReader>,
    reads: u64,
}

/// Agent, session and file.
type TranscriptKey = (String, String, String);

struct KeptReader {
    reader: Box<dyn Reader>,
    last_read: u64,
}

/// Readers kept before the least recently used quarter is dropped.
const READERS_KEPT: usize = 1024;

impl std::fmt::Debug for Transcripts {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Transcripts").field("readers", &self.readers.len()).finish()
    }
}

impl Transcripts {
    pub fn push(&mut self, agent: &str, session: &str, file: &str, line: &str) -> Read {
        self.reads += 1;
        let key = (agent.to_owned(), session.to_owned(), file.to_owned());
        if self.readers.len() >= READERS_KEPT && !self.readers.contains_key(&key) {
            self.forget_least_recent();
        }
        let kept = self.readers.entry(key).or_insert_with(|| KeptReader { reader: reader(agent), last_read: 0 });
        kept.last_read = self.reads;
        kept.reader.push(line)
    }

    fn forget_least_recent(&mut self) {
        let mut reads: Vec<u64> = self.readers.values().map(|kept| kept.last_read).collect();
        let (_, cutoff, _) = reads.select_nth_unstable(READERS_KEPT / 4);
        let cutoff = *cutoff;
        self.readers.retain(|_, kept| kept.last_read > cutoff);
    }

    pub fn len(&self) -> usize {
        self.readers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.readers.is_empty()
    }

    pub fn entries(&mut self, agent: &str, session: &str, file: &str, line: &str) -> Vec<Entry> {
        self.push(agent, session, file, line).entries
    }
}

/// An agent's home: `$variable` when set, else `dir` in the user's home.
pub(crate) fn agent_home(variable: &str, dir: &str) -> Option<PathBuf> {
    std::env::var_os(variable).map(PathBuf::from).or_else(|| home().map(|home| home.join(dir)))
}

/// Agent homes that differ by folder, as each workspace sets them for the
/// clones in it (ADR 0065): folder, variable, home.
static WORKSPACE_HOMES: std::sync::RwLock<Vec<(PathBuf, String, PathBuf)>> = std::sync::RwLock::new(Vec::new());

/// Sets the agent homes of the folders workspaces hold, replacing those set
/// before.
pub fn set_workspace_homes(homes: Vec<(PathBuf, String, PathBuf)>) {
    *WORKSPACE_HOMES.write().unwrap_or_else(std::sync::PoisonError::into_inner) = homes;
}

/// `variable`'s home for an agent run in `cwd`: the one its folder's
/// workspace sets, else this process's.
pub(crate) fn agent_home_in(variable: &str, dir: &str, cwd: &Path) -> Option<PathBuf> {
    workspace_home(variable, cwd).or_else(|| agent_home(variable, dir))
}

/// `variable`'s value in the workspace holding `cwd`, when it sets one.
pub(crate) fn workspace_home(variable: &str, cwd: &Path) -> Option<PathBuf> {
    let homes = WORKSPACE_HOMES.read().unwrap_or_else(std::sync::PoisonError::into_inner);
    homes
        .iter()
        .filter(|(folder, name, _)| name == variable && cwd.starts_with(folder))
        .max_by_key(|(folder, _, _)| folder.components().count())
        .map(|(_, _, home)| home.clone())
}

/// Every home `variable` names: this process's, then each workspace's.
pub(crate) fn agent_homes(variable: &str, dir: &str) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = agent_home(variable, dir).into_iter().collect();
    for home in workspace_homes(variable) {
        if !found.contains(&home) {
            found.push(home);
        }
    }
    found
}

/// Each workspace's value of `variable`.
pub(crate) fn workspace_homes(variable: &str) -> Vec<PathBuf> {
    let homes = WORKSPACE_HOMES.read().unwrap_or_else(std::sync::PoisonError::into_inner);
    homes.iter().filter(|(_, name, _)| name == variable).map(|(_, _, home)| home.clone()).collect()
}

pub(crate) fn home() -> Option<PathBuf> {
    silt_os::home_dir()
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
}

/// Writes a restored transcript in place of whatever the agent has there.
/// The new file is renamed into place whole, so a crash leaves the old one.
/// An old one that isn't the start of the new one has lines the recording
/// lacks, written while Silt wasn't looking; it is kept beside the new one.
pub(crate) fn replace_transcript(path: &Path, content: &str) -> Result<(), AgentError> {
    let dir = path.parent().ok_or_else(|| AgentError::NoDirectory(path.to_owned()))?;
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    match std::fs::read(path) {
        Ok(existing) if !content.as_bytes().starts_with(&existing) => {
            let backup = dir.join(format!("{name}.before-silt-{}", now_ms()));
            std::fs::copy(path, &backup)?;
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let staged = dir.join(format!(".{name}.{}.silt-tmp", std::process::id()));
    let mut file = std::fs::File::create(&staged)?;
    std::io::Write::write_all(&mut file, content.as_bytes())?;
    file.sync_all()?;
    Ok(std::fs::rename(&staged, path)?)
}

/// Milliseconds since the epoch of a file's last change.
/// `text` as one word for a POSIX shell.
pub fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// `text` as one argument for PowerShell's call operator, `& '<path>'`.
pub fn powershell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// Links each skill directory into `dir` under its directory name, made
/// safe as a file name. Of skills sharing a name the first is kept, as Silt
/// lists the repository's before the personal ones.
pub(crate) fn link_skills(dir: &Path, skills: &[PathBuf]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    for skill in skills {
        let name: String = skill
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default()
            .chars()
            .map(|char| if char.is_ascii_alphanumeric() || matches!(char, '-' | '_' | '.') { char } else { '-' })
            .collect();
        let name = name.trim_start_matches('.');
        if name.is_empty() {
            continue;
        }
        let link = dir.join(name);
        // A link already there, even a dangling one, is a skill of that name.
        if std::fs::symlink_metadata(&link).is_err() {
            symlink(skill, &link)?;
        }
    }
    Ok(())
}

/// Makes `link` point at `target`, a directory or a file.
pub(crate) fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    silt_os::link(target, link)
}

/// A transcript's first line, which agents start with a record of where
/// the session runs, read without reading the rest.
pub(crate) fn first_line(path: &Path) -> Option<String> {
    const LIMIT: u64 = 4 << 20;
    let file = std::fs::File::open(path).ok()?;
    let mut line = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(std::io::Read::take(file, LIMIT)), &mut line).ok()?;
    Some(line)
}

/// A transcript's first `count` lines, read without reading the rest.
pub(crate) fn first_lines(path: &Path, count: usize) -> Vec<String> {
    const LIMIT: u64 = 4 << 20;
    let Ok(file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    std::io::BufRead::lines(std::io::BufReader::new(std::io::Read::take(file, LIMIT))).take(count).map_while(Result::ok).collect()
}

/// When a transcript record says it was written: its `timestamp`, as RFC
/// 3339 or milliseconds since the epoch.
pub fn record_time(line: &str) -> Option<i64> {
    #[derive(serde::Deserialize)]
    struct Stamped {
        timestamp: serde_json::Value,
    }
    let stamped: Stamped = serde_json::from_str(line).ok()?;
    match stamped.timestamp {
        serde_json::Value::String(text) => time::parse_timestamp(&text),
        serde_json::Value::Number(number) => number.as_i64(),
        _ => None,
    }
}

pub(crate) fn modified_ms(path: &Path) -> Option<i64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let elapsed = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(elapsed.as_millis()).ok()
}

/// A stable UUID-shaped id for the `index`th translated line of a session.
pub(crate) fn derived_uuid(session: &str, index: usize) -> String {
    let mut hash: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    for byte in session.bytes().chain(index.to_le_bytes()) {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013B);
    }
    let hex = format!("{hash:032x}");
    format!("{}-{}-4{}-8{}-{}", &hex[..8], &hex[8..12], &hex[13..16], &hex[17..20], &hex[20..])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan_in(scratch: &Path, own_computer: bool) -> LaunchPlan {
        LaunchPlan {
            start: Start::New { id: None },
            cwd: scratch.to_owned(),
            mcp: McpServer { command: "silt".into(), args: vec!["mcp".into()] },
            computer: None,
            hook_command: "silt hook".into(),
            hook_program: "silt".into(),
            instructions: None,
            scratch: scratch.to_owned(),
            skills: Vec::new(),
            args: Vec::new(),
            locks: Locks::default(),
            env: Vec::new(),
            memory: None,
            own_computer,
        }
    }

    /// A CLI's own computer use is denied to every run not given it, as the
    /// person may have turned it on in the CLI (ADR 0161).
    #[test]
    fn a_cli_s_own_computer_use_is_off_unless_given() {
        for agent in AGENTS {
            let scratch = tempfile::tempdir().expect("temp dir");
            let args = |own: bool| -> String {
                let launch = agent.launch(&plan_in(scratch.path(), own)).expect("launches");
                launch.args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>().join("\n")
            };
            let (off, on) = (args(false), args(true));
            let denied = |args: &str| args.contains("mcp__computer-use") || args.contains("--disable-mcp-server\ncomputer-use");
            assert!(!denied(&on), "{}: {on}", agent.id());
            assert_eq!(denied(&off), agent.own_computer(&[]).is_some(), "{}: {off}", agent.id());
        }
    }

    #[test]
    fn a_run_gets_its_cli_s_own_only_where_it_has_one() {
        use silt_workspace::{Computer, ComputerProfile, ComputerRules, Desktop, Policy, RunComputer};
        let rules = ComputerRules::of(&Policy { computer: Some(Computer::Virtual), computer_builtin: true, ..Policy::default() });
        let claude = agent("claude").expect("claude");
        let silt = |profile| RunComputer::Silt { most: Desktop::Virtual, profile };
        assert_eq!(run_computer(&rules, claude, &[], None, false, "macos"), RunComputer::Builtin);
        assert_eq!(run_computer(&rules, claude, &[], None, true, "macos"), silt(ComputerProfile::Claude), "not sandboxed");
        assert_eq!(run_computer(&rules, claude, &[], None, false, "linux"), silt(ComputerProfile::Claude), "macOS only");
        let print = ["-p".to_owned(), "hi".to_owned()];
        assert_eq!(run_computer(&rules, claude, &print, None, false, "macos"), silt(ComputerProfile::Claude), "interactive only");
        let copilot = agent("copilot").expect("copilot");
        assert_eq!(run_computer(&rules, copilot, &[], None, false, "windows"), RunComputer::Builtin);
        let codex = agent("codex").expect("codex");
        assert_eq!(run_computer(&rules, codex, &[], None, false, "macos"), silt(ComputerProfile::OpenAi), "none in its CLI");
        let builtin_only = ComputerRules::of(&Policy { computer_builtin: true, ..Policy::default() });
        assert_eq!(run_computer(&builtin_only, codex, &[], None, false, "macos"), RunComputer::Off);
    }

    /// Every agent gets the computer tools beside Silt's, as their own
    /// server, so they read as `mcp__computer__…` (ADR 0161).
    #[test]
    fn every_agent_gets_the_computer_server_beside_silt_s() {
        fn texts(dir: &Path, into: &mut String) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    texts(&path, into);
                } else if let Ok(text) = std::fs::read_to_string(&path) {
                    into.push_str(&text);
                }
            }
        }
        for agent in AGENTS {
            let home = tempfile::tempdir().expect("temp home");
            let scratch = tempfile::tempdir().expect("temp dir");
            let plan = |computer: Option<McpServer>| LaunchPlan {
                start: Start::New { id: None },
                cwd: scratch.path().to_owned(),
                mcp: McpServer { command: "silt".into(), args: vec!["mcp".into()] },
                computer,
                hook_command: "silt hook".into(),
                hook_program: "silt".into(),
                instructions: None,
                scratch: scratch.path().to_owned(),
                skills: Vec::new(),
                args: Vec::new(),
                locks: Locks::default(),
                // Each adapter's home of its own: the real one is shared by tests
                // running in parallel, and isn't a test's to write into.
                env: ["HOME", "GEMINI_CLI_HOME", "CODEX_HOME", "COPILOT_HOME", "CLAUDE_CONFIG_DIR"]
                    .map(|name| (name.to_owned(), home.path().to_string_lossy().into_owned()))
                    .to_vec(),
                memory: None,
                own_computer: false,
            };
            let seen = |plan: &LaunchPlan| {
                let launch = agent.launch(plan).expect("launches");
                let mut seen: String = launch
                    .args
                    .iter()
                    .chain(launch.envs.iter().map(|(_, value)| value))
                    .map(|arg| arg.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("\n");
                texts(scratch.path(), &mut seen);
                seen
            };
            let without = seen(&plan(None));
            assert!(without.contains("mcp") && !without.contains("--computer"), "{}: {without}", agent.id());
            let with = seen(&plan(Some(McpServer { command: "silt".into(), args: vec!["mcp".into(), "--computer".into()] })));
            assert!(with.contains("\"computer\"") || with.contains("mcp_servers.computer."), "{}: {with}", agent.id());
            assert!(with.contains("--computer"), "{}: {with}", agent.id());
        }
    }

    fn backups(dir: &Path) -> usize {
        std::fs::read_dir(dir)
            .expect("lists")
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains(".before-silt-"))
            .count()
    }

    #[cfg(unix)]
    #[test]
    fn sessions_translate_into_a_directory_whose_name_is_not_utf8() {
        use std::os::unix::ffi::OsStrExt as _;
        let cwd = Path::new(std::ffi::OsStr::from_bytes(b"/w/caf\xe9"));
        let messages = [(Role::User, "hi".to_owned())];
        assert!(claude::transcript_lines(&messages, cwd, "s")[0].contains("/w/caf\u{fffd}"));
        assert!(codex::rollout_lines(&messages, cwd, "s")[0].contains("/w/caf\u{fffd}"));
        assert!(copilot::event_lines(&messages, cwd, "s")[0].contains("/w/caf\u{fffd}"));
    }

    #[test]
    fn skills_sharing_a_name_link_once() {
        let root = tempfile::tempdir().expect("temp dir");
        let skill = |path: &str| {
            let dir = root.path().join(path);
            std::fs::create_dir_all(&dir).expect("mkdir");
            dir
        };
        let skills = [skill("repo/review"), skill("home/review"), skill("home/odd name"), root.path().join("gone/stale")];
        let linked = root.path().join("plugin/skills");
        link_skills(&linked, &skills).expect("links");
        link_skills(&linked, &skills).expect("links again over dangling links");
        assert_eq!(std::fs::read_link(linked.join("review")).expect("link"), skills[0]);
        assert!(linked.join("odd-name").is_dir());
        assert!(std::fs::symlink_metadata(linked.join("stale")).is_ok());
    }

    #[test]
    fn only_recently_read_transcripts_keep_a_reader() {
        let mut transcripts = Transcripts::default();
        for session in 0..READERS_KEPT * 3 {
            transcripts.push("claude-code", "kept", "main", "{}");
            transcripts.push("claude-code", &session.to_string(), "main", "{}");
        }
        assert!(transcripts.len() <= READERS_KEPT, "{}", transcripts.len());
        assert!(transcripts.readers.contains_key(&("claude-code".to_owned(), "kept".to_owned(), "main".to_owned())));
    }

    #[test]
    fn a_transcript_with_lines_the_recording_lacks_is_kept() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("session.jsonl");
        replace_transcript(&path, "one\n").expect("writes");
        replace_transcript(&path, "one\ntwo\n").expect("extends");
        assert_eq!(backups(dir.path()), 0, "the recording only adds to what is there");
        std::fs::write(&path, "one\ntwo\nwritten outside silt\n").expect("the agent goes on");
        replace_transcript(&path, "one\ntwo\nthree\n").expect("restores");
        assert_eq!(std::fs::read_to_string(&path).expect("reads"), "one\ntwo\nthree\n");
        assert_eq!(backups(dir.path()), 1, "the lines Silt never saw are kept");
    }
}
