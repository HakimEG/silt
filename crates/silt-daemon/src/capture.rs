//! The capture step for an agent's hook (ADR 0018): read what the agent
//! wrote to its transcript since, take in the checkout's changes, then
//! record the hook's turn mark. It needs no event loop or timer, so a hook
//! can run it in its own process; the daemon runs the same step.
//!
//! Who made an edit follows from when it is found. Changes found at
//! `PostToolUse`, before the tool's finish is recorded, are the tool's;
//! changes found at any other hook were made since the last one, by the
//! person.

use std::path::{Path, PathBuf};
use std::time::Duration;

use silt_agents::Capture;
use silt_agents::claude::HookInput;
use silt_log::TurnMark;
use silt_store::{CheckoutId, Store};
use silt_types::ThreadId;
use tokio::sync::oneshot;

use crate::capture_lock::{CaptureLock, Turn};
use crate::core::{Ahead, Core, CoreError, Event, now_ms, to_response};
use crate::files_queue::{Waited, Work};
use crate::log_hub::Side;
use crate::protocol::{HookReply, Response};

/// How long a hook waits for its turn at writing before it gives up, so a
/// daemon stopped while writing can't hang the agent.
const TURN_WAIT: Duration = Duration::from_secs(10);

/// What a hook captured in its own process.
#[derive(Debug, Default)]
pub struct Captured {
    pub reply: HookReply,
    /// The session's thread, when Silt records the session.
    pub thread: Option<String>,
    /// Another writer kept its turn too long; the hook was left for the
    /// next writer to capture.
    pub deferred: bool,
}

/// Runs a hook's capture step in this process, without the daemon, for the
/// data in `data_dir`.
pub async fn capture_here(data_dir: &Path, event: &str, input: serde_json::Value) -> Result<Captured, CoreError> {
    let parsed: HookInput = serde_json::from_value(input.clone()).map_err(CoreError::HookInput)?;
    let lock = CaptureLock::open(data_dir)?;
    let _turn = match turn_in_time(&lock).await {
        Err(CoreError::LockTimeout) => {
            crate::spool::spool(data_dir, event, &input)?;
            return Ok(Captured { deferred: true, ..Captured::default() });
        }
        turn => turn?,
    };
    let store = Store::open(data_dir).await?;
    let Some(record) = store.sessions().await?.into_iter().find(|record| record.session_id == parsed.session_id) else {
        return Ok(Captured::default());
    };
    let thread = record.thread.to_string();
    let actor = crate::server::load_actor(data_dir)?;
    let scan = scan_for(event, &parsed);
    let ahead = Ahead { compares: scan == Scan::Checkout, records: scan != Scan::Nothing };
    let mut core = Core::for_session(store, actor, data_dir, record, ahead).await?;
    core.capture_spooled().await?;
    let reply = core.capture(event, &parsed).await?;
    // A long family takes a while to free, and the agent is waiting on the
    // hook: the hook's process exits without waiting for it.
    let families = std::mem::replace(&mut core.families, crate::families::Families::new(None));
    std::thread::spawn(move || drop(families));
    let store = core.store.clone();
    drop(core);
    store.close().await;
    Ok(Captured { reply, thread: Some(thread), deferred: false })
}

/// Waits for this process's turn at writing, for at most `TURN_WAIT`.
pub(crate) async fn turn_in_time(lock: &CaptureLock) -> Result<Turn<'_>, CoreError> {
    Ok(tokio::time::timeout(TURN_WAIT, lock.turn()).await.map_err(|_| CoreError::LockTimeout)??)
}

/// Tools that change only the files their input names.
const FILE_TOOLS: [&str; 4] = ["Edit", "Write", "MultiEdit", "NotebookEdit"];
/// Tools that change no file.
const READING_TOOLS: [&str; 8] = ["Read", "Grep", "Glob", "LS", "NotebookRead", "WebFetch", "WebSearch", "TodoWrite"];

/// What a hook compares with the checkout's recorded disk state.
#[derive(Debug, PartialEq, Eq)]
enum Scan {
    Nothing,
    /// As the tool named them: absolute, or relative to the agent's cwd.
    Paths(Vec<PathBuf>),
    Checkout,
}

/// A hook's step up to what it asked of its checkout: done, or with its
/// mark and its answer left for once that's recorded.
pub(crate) enum Begun {
    Done(HookReply),
    Scanning(Marked),
}

/// A hook's mark, to record once what it asked of its checkout is done:
/// the changes found are then the tool's whose end it marks, or the
/// person's before the prompt it marks.
#[derive(Debug)]
pub(crate) struct Marked {
    event: String,
    session_id: String,
    thread: ThreadId,
    pub(crate) checkout: CheckoutId,
    mark: TurnMark,
    /// Whether the hook asked anything of its checkout.
    asked: bool,
}

/// How long a prompt waits for what was asked of its checkout before it
/// (ADR 0169). Past that its turn starts, and what the files' side records
/// late of the turn before shows under it.
pub(crate) const PROMPT_WAIT: Duration = Duration::from_secs(2);

/// A hook whose answer waits for what it asked of its checkout.
pub(crate) struct Parked {
    checkout: CheckoutId,
    session_id: String,
    waits: Waits,
    reply: oneshot::Sender<Response>,
}

/// What a parked hook still has to do once its checkout's queue reaches it.
enum Waits {
    /// Record its mark, then answer.
    ToMark(Marked),
    /// Answer: its mark is recorded, and asked whether git rewrote the
    /// worktree during the tool, which whoever hears the answer may read.
    ToAnswer(Response),
}

impl Core {
    /// Takes a hook: its step up to what it asks of its checkout now, and
    /// its mark and answer once that's done, which in a daemon is after
    /// this event (ADR 0169). The agent waits for its hook as it always
    /// has; nothing else waits with it.
    pub(crate) async fn hook_asked(&mut self, event: &str, input: serde_json::Value, reply: oneshot::Sender<Response>) {
        let begun = match serde_json::from_value::<HookInput>(input) {
            Ok(input) => self.capture_begin(event, &input).await,
            Err(error) => {
                self.answer(reply, Response::error(error));
                return;
            }
        };
        let marked = match begun {
            Ok(Begun::Scanning(marked)) => marked,
            Ok(Begun::Done(answer)) => {
                self.answer(reply, to_response(Ok(answer)));
                return;
            }
            Err(error) => {
                self.answer(reply, to_response::<HookReply>(Err(error)));
                return;
            }
        };
        // What it asked of its checkout is done on the files' side, or
        // after this event. A hook that asked nothing still waits behind an
        // earlier one of its checkout, so marks stay in order.
        let behind = self.parked.values().any(|parked| parked.checkout == marked.checkout);
        let asked = marked.asked && (self.defers_files || self.side.is_some());
        if asked || behind || self.files.pending(marked.checkout) {
            let (waited, checkout) = (self.files.waited(), marked.checkout);
            let session_id = marked.session_id.clone();
            self.parked.insert(waited, Parked { checkout, session_id, waits: Waits::ToMark(marked), reply });
            if let Err(error) = self.ask_files(checkout, Work::Reached(waited)).await {
                tracing::warn!(%error, "could not wait for what a hook asked of its checkout");
            }
            // A prompt goes ahead of a files' side that is far behind.
            if self.side == Some(Side::Agent) && event == "UserPromptSubmit" {
                let events = self.events.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(PROMPT_WAIT).await;
                    let _ = events.send(Event::Job(Box::new(move |core| Box::pin(core.waited_enough(waited)))));
                });
            }
            return;
        }
        self.mark_and_answer(marked, reply).await;
    }

    /// What `waited` for a checkout's queue is reached: a hook's mark is
    /// recorded and the hook answered.
    pub(crate) async fn reached(&mut self, waited: Waited) {
        match self.parked.remove(&waited) {
            Some(Parked { waits: Waits::ToMark(marked), reply, .. }) => self.mark_and_answer(marked, reply).await,
            Some(Parked { waits: Waits::ToAnswer(finished), reply, .. }) => self.answer(reply, finished),
            None => {}
        }
    }

    /// Records a hook's mark and answers it. A tool's or a turn's end asks
    /// of the checkout once more as its mark is made, whether git rewrote
    /// the worktree meanwhile: the agent's side of a daemon answers once
    /// the files' side has recorded that too, as a diff asked for right
    /// after the hook would otherwise not have it yet (ADR 0169).
    async fn mark_and_answer(&mut self, marked: Marked, reply: oneshot::Sender<Response>) {
        let (checkout, session_id) = (marked.checkout, marked.session_id.clone());
        self.git_asked = false;
        let finished = to_response(self.capture_finish(marked).await);
        // Whether it's still queued or the files' side is at it by now.
        if self.side == Some(Side::Agent) && std::mem::take(&mut self.git_asked) {
            let waited = self.files.waited();
            self.parked.insert(waited, Parked { checkout, session_id, waits: Waits::ToAnswer(finished), reply });
            if let Err(error) = self.ask_files(checkout, Work::Reached(waited)).await {
                tracing::warn!(%error, "could not wait for what a hook's mark asked of its checkout");
            }
            return;
        }
        self.answer(reply, finished);
    }

    /// Answers once what was asked of the thread's checkout so far is done.
    /// A session's end asks for a last scan of it, whose changes are that
    /// session's: whoever hears it has ended may change the checkout next,
    /// so the agent's side of a daemon answers once the files' side has
    /// recorded them (ADR 0169).
    pub(crate) async fn answer_once_recorded(&mut self, thread: ThreadId, reply: oneshot::Sender<Response>, response: Response) {
        // Whether its scan is still queued or the files' side is at it by now.
        let asked = self
            .checkouts
            .iter()
            .find(|(_, checkout)| checkout.record.thread == thread)
            .map(|(id, _)| *id)
            .filter(|_| self.side == Some(Side::Agent));
        let Some(checkout) = asked else {
            return self.answer(reply, response);
        };
        let waited = self.files.waited();
        self.parked.insert(waited, Parked { checkout, session_id: String::new(), waits: Waits::ToAnswer(response), reply });
        if let Err(error) = self.ask_files(checkout, Work::Reached(waited)).await {
            tracing::warn!(%error, "could not wait for a session's last scan");
        }
    }

    /// A prompt's hook waited as long as a prompt does (ADR 0169): its mark
    /// is recorded and it's answered now, after its session's earlier hooks
    /// still waiting, so the session's marks stay in order. What's found
    /// later of the turn before shows under the new one.
    pub(crate) async fn waited_enough(&mut self, waited: Waited) {
        let Some(session) = self.parked.get(&waited).map(|parked| parked.session_id.clone()) else {
            return;
        };
        let mut earlier: Vec<Waited> =
            self.parked.iter().filter(|(id, parked)| **id <= waited && parked.session_id == session).map(|(id, _)| *id).collect();
        earlier.sort();
        for waited in earlier {
            self.reached(waited).await;
        }
    }

    /// Captures what `event` of the session in `input` marks, and returns
    /// what the agent should hear. All of it is done once this returns,
    /// what it asks of the checkout too.
    pub(crate) async fn capture(&mut self, event: &str, input: &HookInput) -> Result<HookReply, CoreError> {
        match self.capture_begin(event, input).await? {
            Begun::Done(reply) => Ok(reply),
            Begun::Scanning(marked) => {
                self.work_through_files().await?;
                self.capture_finish(marked).await
            }
        }
    }

    /// The hook's step up to and including what it asks of its checkout,
    /// which a daemon does after this event (ADR 0169).
    pub(crate) async fn capture_begin(&mut self, event: &str, input: &HookInput) -> Result<Begun, CoreError> {
        let session_id = input.session_id.as_str();
        self.read_log_of(session_id);
        let Some(session) = self.session(session_id) else {
            return Ok(Begun::Done(HookReply::default()));
        };
        let (thread, checkout, hooked, cwd, agent) = (
            session.record.thread,
            session.record.checkout_id,
            session.agent.capture() == Capture::Hooks,
            session.agent_cwd.clone(),
            session.record.agent.clone(),
        );
        // Whether the agent is still around, as its peers are told (ADR 0090).
        match event {
            "SessionEnd" => {
                // `/clear` starts the same agent over.
                if input.reason.as_deref() != Some("clear") {
                    self.store.session_ended(&agent, session_id, now_ms()).await?;
                }
                return Ok(Begun::Done(HookReply::default()));
            }
            "SessionStart" => self.store.session_revived(&agent, session_id, now_ms()).await?,
            _ => self.store.session_seen(&agent, session_id, now_ms()).await?,
        }
        match event {
            "UserPromptSubmit" => {
                self.store.session_idle(&agent, session_id, false).await?;
                if let Some(doing) = input.prompt.as_deref().and_then(crate::peers::doing_of) {
                    self.store.session_doing(&agent, session_id, &doing).await?;
                }
            }
            "Stop" => {
                self.store.session_idle(&agent, session_id, true).await?;
                self.move_person_memory(session_id, &cwd);
                // A terminal's agent granted folders this turn is restarted
                // with them (ADR 0102).
                crate::folders::turn_ended(&self.data_dir, &thread.to_string(), now_ms())?;
            }
            _ => {}
        }
        let source = input.source.as_deref();
        if event == "SessionStart" && hooked && matches!(source, Some("startup" | "resume" | "clear")) {
            let greeting = self.greet(thread, source != Some("clear")).await?;
            return Ok(Begun::Done(HookReply { additional_context: greeting }));
        }
        // Agents without hooks mark their turns in their transcripts.
        let mark = hooked.then(|| mark_of(event, input)).flatten();
        let compacted = event == "SessionStart" && source == Some("compact");
        if hooked && mark.is_none() && !compacted {
            return Ok(Begun::Done(HookReply::default()));
        }
        self.tail_session(session_id).await?;
        if compacted && hooked {
            let mut context = format!("{} This session's thread is {thread}.", silt_mcp::INSTRUCTIONS);
            if let Some(peers) = self.greet(thread, false).await? {
                context = format!("{context}\n\n{peers}");
            }
            return Ok(Begun::Done(HookReply { additional_context: Some(context) }));
        }
        let Some(mark) = mark else {
            return Ok(Begun::Done(HookReply { additional_context: self.heard_with(event, thread).await? }));
        };
        let mut asked = false;
        if let Some(path) = edited_by(event, input) {
            asked = self.read_ahead(checkout, &absolute(&cwd, vec![path])).await?;
        }
        match scan_for(event, input) {
            Scan::Nothing => {}
            Scan::Paths(paths) => {
                self.scan_named(checkout, absolute(&cwd, paths), session_id).await?;
                asked = true;
            }
            Scan::Checkout => {
                self.scan_ended(checkout).await?;
                asked = true;
            }
        }
        Ok(Begun::Scanning(Marked { event: event.to_owned(), session_id: session_id.to_owned(), thread, checkout, mark, asked }))
    }

    /// The rest of a hook's step, once what it asked of its checkout is
    /// done: its mark, and what the agent should hear.
    pub(crate) async fn capture_finish(&mut self, marked: Marked) -> Result<HookReply, CoreError> {
        let Marked { event, session_id, thread, mark, .. } = marked;
        self.record_turn(&session_id, mark).await?;
        Ok(HookReply { additional_context: self.heard_with(&event, thread).await? })
    }

    /// What the agent hears with a hook's answer. Other agents' messages
    /// reach a busy agent after its next tool call.
    async fn heard_with(&mut self, event: &str, thread: ThreadId) -> Result<Option<String>, CoreError> {
        Ok(match event {
            "UserPromptSubmit" => {
                let parts: Vec<String> =
                    [self.prompt_context(thread).await, self.take_messages(thread).await?].into_iter().flatten().collect();
                (!parts.is_empty()).then(|| parts.join("\n\n"))
            }
            "PostToolUse" => self.take_messages(thread).await?,
            _ => None,
        })
    }
}

/// What to compare at `event`: after a file tool the files it named, after
/// a tool that changes none nothing, after any other tool and at the turn's
/// start and end the whole checkout. A tool starting has nothing of its
/// own to find yet.
fn scan_for(event: &str, input: &HookInput) -> Scan {
    match event {
        "UserPromptSubmit" | "Stop" => Scan::Checkout,
        "PostToolUse" => {
            let tool = input.tool_name.as_deref().unwrap_or_default();
            if READING_TOOLS.contains(&tool) {
                return Scan::Nothing;
            }
            match named_file(input) {
                Some(path) if FILE_TOOLS.contains(&tool) => Scan::Paths(vec![path]),
                _ => Scan::Checkout,
            }
        }
        _ => Scan::Nothing,
    }
}

/// The file a file tool is about to change, as `PreToolUse` names it.
fn edited_by(event: &str, input: &HookInput) -> Option<PathBuf> {
    let tool = input.tool_name.as_deref()?;
    if event != "PreToolUse" || !FILE_TOOLS.contains(&tool) {
        return None;
    }
    named_file(input)
}

fn named_file(input: &HookInput) -> Option<PathBuf> {
    ["file_path", "notebook_path"].iter().find_map(|key| input.tool_input.as_ref()?.get(key)?.as_str().map(PathBuf::from))
}

fn absolute(cwd: &Path, paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths.into_iter().map(|path| if path.is_absolute() { path } else { cwd.join(path) }).collect()
}

/// The turn mark a hook stands for.
fn mark_of(event: &str, input: &HookInput) -> Option<TurnMark> {
    let tool_use_id = || input.tool_use_id.clone().unwrap_or_default();
    Some(match event {
        "UserPromptSubmit" => TurnMark::PromptSubmitted,
        "PreToolUse" => TurnMark::ToolStarted { tool_use_id: tool_use_id(), tool: input.tool_name.clone().unwrap_or_default() },
        "PostToolUse" => TurnMark::ToolFinished { tool_use_id: tool_use_id() },
        "Stop" => TurnMark::Stopped,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn tool(name: &str, input: serde_json::Value) -> HookInput {
        serde_json::from_value(json!({
            "session_id": "s", "hook_event_name": "PostToolUse", "tool_name": name, "tool_use_id": "t", "tool_input": input
        }))
        .expect("parses")
    }

    #[test]
    fn a_hook_compares_what_could_have_changed() {
        let edit = tool("Edit", json!({ "file_path": "/repo/src/main.rs", "old_string": "a", "new_string": "b" }));
        assert_eq!(scan_for("PostToolUse", &edit), Scan::Paths(vec!["/repo/src/main.rs".into()]));
        let notebook = tool("NotebookEdit", json!({ "notebook_path": "nb.ipynb" }));
        assert_eq!(scan_for("PostToolUse", &notebook), Scan::Paths(vec!["nb.ipynb".into()]));
        assert_eq!(scan_for("PostToolUse", &tool("Read", json!({ "file_path": "/repo/a" }))), Scan::Nothing);
        assert_eq!(scan_for("PostToolUse", &tool("Bash", json!({ "command": "make" }))), Scan::Checkout);
        assert_eq!(scan_for("PostToolUse", &tool("Edit", json!({}))), Scan::Checkout, "a file tool naming no file");
        assert_eq!(scan_for("PostToolUse", &tool("mcp__x__write", json!({ "file_path": "a" }))), Scan::Checkout);
        assert_eq!(scan_for("PreToolUse", &edit), Scan::Nothing);
        assert_eq!(edited_by("PreToolUse", &edit), Some("/repo/src/main.rs".into()), "read ahead of a new thread's scan");
        assert_eq!(edited_by("PostToolUse", &edit), None);
        assert_eq!(edited_by("PreToolUse", &tool("Bash", json!({ "file_path": "a" }))), None);
        assert_eq!(scan_for("Stop", &edit), Scan::Checkout);
        assert_eq!(scan_for("UserPromptSubmit", &edit), Scan::Checkout);
        assert_eq!(absolute(Path::new("/repo/sub"), vec!["a".into(), "/b".into()]), [PathBuf::from("/repo/sub/a"), "/b".into()]);
    }
}
