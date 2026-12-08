//! What's asked of each checkout, in the order it was asked (ADR 0169). A
//! scan after a tool or a turn ended, the files a tool named and git's
//! state at a tool's end wait here, each with who made the change fixed
//! when it was asked, rather than being done inside the event that asks.
//! The conversation's own deltas are then recorded at once, and the files'
//! after them.
//!
//! A daemon works through the queues after each of its events. A process
//! recording on its own, and a core driven by a test, does each piece of
//! work as it's asked, since nothing else is waiting on it.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use silt_log::{Author, SessionRef};
use silt_store::CheckoutId;
use silt_types::{FamilyId, ThreadId};
use tracing::warn;

use crate::core::{Core, CoreError};
use crate::log_hub::Side;

/// One thing asked of a checkout.
#[derive(Debug)]
pub(crate) enum Work {
    /// Compare the whole checkout: what changed was made by `author`.
    Scan { author: Author },
    /// Compare these paths: what changed in them was made by `author`.
    Named { paths: Vec<PathBuf>, author: Author },
    /// A tool is about to edit these files: they're read first. With two
    /// sides, they were kept under `kept` as they were when asked, and are
    /// read from there, as the edit may be made by the time this is done.
    Ahead { paths: Vec<PathBuf>, kept: Option<KeptAhead> },
    /// A tool of `session` ended: whether git rewrote the worktree during
    /// it, now that what it changed is recorded.
    ToolGit(ToolEnded),
    /// Everything asked before this is done: tell whoever waits on it.
    Reached(Waited),
}

/// Files kept as they were ahead of an edit: copies under `root`, at the
/// paths they have in their checkout, each with the stat its own file had
/// then, which is what a new thread's listing is compared with.
#[derive(Debug)]
pub(crate) struct KeptAhead {
    pub(crate) root: PathBuf,
    pub(crate) stats: HashMap<String, silt_os::FileStat>,
}

/// A tool call's end, as `Core::tool_git` reads it when the mark is made.
#[derive(Debug)]
pub(crate) struct ToolEnded {
    pub(crate) session: SessionRef,
    pub(crate) family: FamilyId,
    pub(crate) thread: ThreadId,
    pub(crate) tool_use_id: String,
    /// git's state when the tool started.
    pub(crate) started: silt_git::GitState,
}

/// What waits for a checkout's queue to reach it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Waited(pub(crate) u64);

/// The queues, shared by a daemon's two sides (ADR 0169): the agent's
/// side adds to them as it asks, and the files' side sees all that's asked
/// of a checkout when it gets to any of it, a file kept ahead of an edit
/// asked for since included.
#[derive(Clone, Default)]
pub(crate) struct FilesQueues(Arc<Mutex<Queues>>);

#[derive(Default)]
struct Queues {
    /// Each with when it was asked.
    work: HashMap<CheckoutId, VecDeque<(Instant, Work)>>,
    next: u64,
}

/// How long something asked of a checkout waits before a page says the
/// files are behind: a scan of an ordinary checkout takes less.
const WAITED_LONG: Duration = Duration::from_secs(1);

impl FilesQueues {
    fn queues(&self) -> std::sync::MutexGuard<'_, Queues> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn push(&self, checkout: CheckoutId, work: Work) {
        self.queues().work.entry(checkout).or_default().push_back((Instant::now(), work));
    }

    /// Whether what's asked of `checkout` has waited long enough to say
    /// its files are behind.
    pub(crate) fn waited_long(&self, checkout: CheckoutId) -> bool {
        let queues = self.queues();
        queues.work.get(&checkout).and_then(VecDeque::front).is_some_and(|(asked, _)| asked.elapsed() >= WAITED_LONG)
    }

    /// A new thing to wait for a checkout's queue to reach.
    pub(crate) fn waited(&self) -> Waited {
        let mut queues = self.queues();
        queues.next += 1;
        Waited(queues.next)
    }

    /// Whether anything is still asked of `checkout`.
    pub(crate) fn pending(&self, checkout: CheckoutId) -> bool {
        self.queues().work.get(&checkout).is_some_and(|queue| !queue.is_empty())
    }

    /// The files of `checkout` kept as they were ahead of an edit that is
    /// still queued, each with where its copy is and the stat it had: the
    /// earliest kept of each. Whatever reads one of them before that
    /// reads the copy, as the edit may be on disk already.
    pub(crate) fn kept_ahead(&self, checkout: CheckoutId) -> HashMap<String, (PathBuf, silt_os::FileStat)> {
        let mut kept = HashMap::new();
        for (_, work) in self.queues().work.get(&checkout).into_iter().flatten() {
            if let Work::Ahead { kept: Some(ahead), .. } = work {
                for (path, stat) in &ahead.stats {
                    kept.entry(path.clone()).or_insert_with(|| (ahead.root.clone(), *stat));
                }
            }
        }
        kept
    }

    /// The next work of a checkout `ready` says can take it.
    fn next(&self, ready: impl Fn(CheckoutId) -> bool) -> Option<(CheckoutId, Work)> {
        let mut queues = self.queues();
        let checkout = *queues.work.iter().find(|(checkout, queue)| !queue.is_empty() && ready(**checkout))?.0;
        let queue = queues.work.get_mut(&checkout)?;
        let (_, work) = queue.pop_front()?;
        if queue.is_empty() {
            queues.work.remove(&checkout);
        }
        Some((checkout, work))
    }
}

impl Core {
    /// Queues `work` for `checkout`, and does it now unless this is a
    /// daemon, which gets to it after the event that asked: on its files'
    /// side, when it has two.
    pub(crate) async fn ask_files(&mut self, checkout: CheckoutId, work: Work) -> Result<(), CoreError> {
        self.files.push(checkout, work);
        if self.side == Some(Side::Agent) {
            // Its turn works through the queues.
            self.send_files(|_| Box::pin(async {})).await;
            return Ok(());
        }
        if self.defers_files { Ok(()) } else { Box::pin(self.work_through_files()).await }
    }

    /// Does what's asked of every checkout, in each one's order. A checkout
    /// whose large change is still being recorded keeps the rest of its
    /// queue until that's done (#579). Returns the first failure; the work
    /// after it is still done.
    pub(crate) async fn work_through_files(&mut self) -> Result<(), CoreError> {
        if !self.is_files() {
            return Ok(());
        }
        let mut failed = None;
        loop {
            let recording = &self.large_changes;
            let Some((checkout, work)) = self.files.next(|checkout| !recording.contains_key(&checkout)) else {
                break;
            };
            if let Err(error) = self.do_work(checkout, work).await {
                warn!(%error, %checkout, "could not do what was asked of a checkout");
                failed.get_or_insert(error);
            }
        }
        failed.map_or(Ok(()), Err)
    }

    /// Records all that was asked of the thread's checkouts so far, a large
    /// change still queued too: for what needs the thread's files as they
    /// are, such as a fork of it (ADR 0169).
    pub(crate) async fn files_recorded(&mut self, thread: ThreadId) {
        let checkouts: Vec<CheckoutId> =
            self.checkouts.iter().filter(|(_, checkout)| checkout.record.thread == thread).map(|(id, _)| *id).collect();
        for checkout in checkouts {
            self.finish_large_change(checkout).await;
        }
        let _ = self.work_through_files().await;
    }

    async fn do_work(&mut self, checkout: CheckoutId, work: Work) -> Result<(), CoreError> {
        match work {
            // A checkout let go of since has nothing left to compare.
            Work::Scan { .. } | Work::Named { .. } | Work::Ahead { .. } | Work::ToolGit(_) if !self.holds_checkout(checkout) => {
                Ok(())
            }
            Work::Scan { author } => {
                let before = self.recording_as.replace(author);
                let scanned = self.rescan_ended(checkout).await;
                self.recording_as = before;
                scanned
            }
            Work::Named { paths, author } => {
                let before = self.recording_as.replace(author);
                let scanned = self.ingest_paths(checkout, paths).await;
                self.recording_as = before;
                scanned
            }
            Work::Ahead { paths, kept } => {
                self.ahead_now = kept;
                let read = self.capture_ahead(checkout, &paths).await;
                if let Some(kept) = self.ahead_now.take() {
                    let _ = std::fs::remove_dir_all(kept.root);
                }
                read
            }
            Work::ToolGit(ended) => self.tool_ended_git(checkout, ended).await,
            // Whoever waits is on the agent's side.
            Work::Reached(waited) => {
                self.send_agent(move |agents| Box::pin(agents.reached(waited))).await;
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Instant;

    use serde_json::json;
    use silt_agents::Mark;
    use silt_log::{ConvOp, Delta, GitOp, Op, TurnMark};
    use silt_store::Store;
    use silt_types::ActorId;
    use tokio::sync::{mpsc, oneshot};

    use super::*;
    use crate::core::Event;
    use crate::protocol::Response;

    const SESSION: &str = "s1";

    /// A daemon's thread with Claude Code's session `s1` in a clone of one
    /// committed file, all of it recorded, asking of its checkout as a
    /// daemon does: after the event that asks.
    struct Daemon {
        core: Core,
        root: std::path::PathBuf,
        family: FamilyId,
        thread: ThreadId,
        _dirs: (tempfile::TempDir, tempfile::TempDir),
    }

    fn git(dir: &Path, args: &[&str]) {
        let done = std::process::Command::new("git")
            .args(["-c", "user.name=Silt", "-c", "user.email=silt@example.invalid"])
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git runs");
        assert!(done.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&done.stderr));
    }

    async fn daemon() -> Daemon {
        let (data, clone) = (tempfile::tempdir().expect("temp dir"), tempfile::tempdir().expect("temp dir"));
        git(clone.path(), &["init", "-q", "-b", "main"]);
        std::fs::write(clone.path().join("README.md"), "hello\n").expect("writes");
        git(clone.path(), &["add", "."]);
        git(clone.path(), &["commit", "-q", "-m", "init"]);
        let store = Store::open(data.path()).await.expect("opens");
        let (events, mut inbox) = mpsc::unbounded_channel();
        let mut core = Core::load(store, ActorId(1), data.path(), events).await.expect("loads");
        let started = core.start_session(clone.path(), "claude-code", Some(SESSION), false, false).await.expect("starts");
        while let Ok(event) = inbox.try_recv() {
            if let Event::FirstCapture { checkout } = event {
                core.capture_first(checkout).await;
            }
        }
        let thread = core.find_thread(&started.thread).expect("the thread");
        let family = core.threads[&thread].family;
        let root = silt_os::canonicalize(clone.path()).expect("resolves");
        core.defers_files = true;
        Daemon { core, root, family, thread, _dirs: (data, clone) }
    }

    impl Daemon {
        /// Sends a hook, as its connection would.
        async fn hook(&mut self, event: &str, input: serde_json::Value) -> oneshot::Receiver<Response> {
            let mut input = input;
            input["session_id"] = json!(SESSION);
            input["hook_event_name"] = json!(event);
            let (reply, answer) = oneshot::channel();
            self.core.hook_asked(event, input, reply).await;
            answer
        }

        fn log(&self) -> Vec<Delta> {
            self.core.families.get(&self.family).expect("held").log().to_vec()
        }

        /// The thread's tool marks and file changes since the log was
        /// `before` long, in the order it took them.
        fn since(&self, before: usize) -> Vec<String> {
            self.log()[before..]
                .iter()
                .filter_map(|delta| match &delta.op {
                    Op::Conv(ConvOp::Turn { mark: TurnMark::ToolStarted { tool_use_id, .. }, .. }) => {
                        Some(format!("started {tool_use_id}"))
                    }
                    Op::Conv(ConvOp::Turn { mark: TurnMark::ToolFinished { tool_use_id }, .. }) => {
                        Some(format!("finished {tool_use_id}"))
                    }
                    Op::Create { name, .. } => Some(format!("created {name} by {}", tool_of(&delta.author))),
                    _ => None,
                })
                .collect()
        }
    }

    fn tool_of(author: &Author) -> String {
        match author {
            Author::Agent { tool_use_id: Some(tool), .. } => tool.clone(),
            other => format!("{other:?}"),
        }
    }

    fn answered(answer: &mut oneshot::Receiver<Response>) -> bool {
        matches!(answer.try_recv(), Ok(Response::Ok { .. }))
    }

    #[tokio::test]
    async fn a_hooks_mark_and_answer_wait_for_what_it_asked_of_its_checkout() {
        let mut daemon = daemon().await;
        let mut prompt = daemon.hook("UserPromptSubmit", json!({"prompt": "write it"})).await;
        daemon.core.work_through_files().await.expect("compares");
        assert!(answered(&mut prompt));
        let mut started = daemon.hook("PreToolUse", json!({"tool_name": "Bash", "tool_use_id": "t1"})).await;
        assert!(answered(&mut started), "a tool starting asks nothing of the checkout, and nothing waits before it");

        let before = daemon.log().len();
        std::fs::write(daemon.root.join("made.txt"), "by the tool\n").expect("writes");
        let mut ended = daemon.hook("PostToolUse", json!({"tool_name": "Bash", "tool_use_id": "t1"})).await;
        assert!(!answered(&mut ended), "the agent waits for its hook");
        assert!(daemon.since(before).is_empty(), "nothing of it is recorded within the event");

        daemon.core.work_through_files().await.expect("compares");
        assert!(answered(&mut ended));
        assert_eq!(daemon.since(before), ["created made.txt by t1", "finished t1"], "the mark comes after what it marks");
    }

    #[tokio::test]
    async fn hooks_are_marked_in_the_order_they_came() {
        let mut daemon = daemon().await;
        let _prompt = daemon.hook("UserPromptSubmit", json!({"prompt": "write it"})).await;
        let _first = daemon.hook("PreToolUse", json!({"tool_name": "Bash", "tool_use_id": "t1"})).await;
        daemon.core.work_through_files().await.expect("compares");

        let before = daemon.log().len();
        std::fs::write(daemon.root.join("made.txt"), "by the tool\n").expect("writes");
        let mut ended = daemon.hook("PostToolUse", json!({"tool_name": "Bash", "tool_use_id": "t1"})).await;
        // The next tool's start asks nothing of the checkout, but the one
        // before it still waits.
        let mut next = daemon.hook("PreToolUse", json!({"tool_name": "Bash", "tool_use_id": "t2"})).await;
        assert!(!answered(&mut ended) && !answered(&mut next));

        daemon.core.work_through_files().await.expect("compares");
        assert!(answered(&mut ended) && answered(&mut next));
        assert_eq!(daemon.since(before), ["created made.txt by t1", "finished t1", "started t2"]);
    }

    #[tokio::test]
    async fn a_tools_end_read_from_a_transcript_is_marked_at_once_and_its_changes_stay_its_own() {
        let mut daemon = daemon().await;
        let at = Instant::now();
        daemon.core.apply_mark(SESSION, Mark::PromptSubmitted, at).await.expect("marks");
        daemon
            .core
            .apply_mark(SESSION, Mark::ToolStarted { tool_use_id: "t1".into(), tool: "Bash".into() }, at)
            .await
            .expect("marks");
        let before = daemon.log().len();
        std::fs::write(daemon.root.join("made.txt"), "by the tool\n").expect("writes");
        daemon.core.apply_mark(SESSION, Mark::ToolFinished { tool_use_id: "t1".into() }, at).await.expect("marks");
        assert_eq!(daemon.since(before), ["finished t1"], "the conversation goes on at once");
        // Another tool is open by the time the files are compared.
        daemon
            .core
            .apply_mark(SESSION, Mark::ToolStarted { tool_use_id: "t2".into(), tool: "Bash".into() }, at)
            .await
            .expect("marks");

        daemon.core.work_through_files().await.expect("compares");
        assert_eq!(
            daemon.since(before),
            ["finished t1", "started t2", "created made.txt by t1"],
            "who made it was settled when the tool ended"
        );
    }

    #[tokio::test]
    async fn what_git_says_of_a_thread_is_the_files_sides_own_actors() {
        let mut daemon = daemon().await;
        let (files, conversation) = (daemon.core.files_actor(daemon.thread), daemon.core.thread_actor(daemon.thread));
        assert_ne!(files, conversation);
        let committed = |daemon: &Daemon| -> Vec<ActorId> {
            daemon
                .log()
                .iter()
                .filter(|delta| matches!(delta.op, Op::Git(GitOp::Committed { .. })))
                .map(|delta| delta.span.actor)
                .collect()
        };
        for round in 0..2 {
            // The conversation writes between git's commits, as its own actor.
            daemon.core.apply_mark(SESSION, Mark::PromptSubmitted, Instant::now()).await.expect("marks");
            std::fs::write(daemon.root.join("README.md"), format!("round {round}\n")).expect("writes");
            git(&daemon.root, &["commit", "-q", "-am", "more"]);
            daemon.core.check_commits().await.expect("notes the commit");
            daemon.core.apply_mark(SESSION, Mark::Stopped, Instant::now()).await.expect("marks");
            daemon.core.work_through_files().await.expect("compares");
        }
        assert_eq!(committed(&daemon), [files, files], "each actor's deltas stay one chain, whichever wrote last");
        let marks: Vec<ActorId> = daemon
            .log()
            .iter()
            .filter(|delta| matches!(delta.op, Op::Conv(ConvOp::Turn { .. })))
            .map(|delta| delta.span.actor)
            .collect();
        assert!(!marks.is_empty() && marks.iter().all(|actor| *actor == conversation));
    }
}
