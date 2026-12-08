//! The daemon's two sides and how one reaches the other (ADR 0169). The
//! agent's side holds the conversation: threads, sessions and agents. The
//! files' side holds the checkouts and what's recorded of them. Each is a
//! [`Core`] on a loop and a thread of its own, with its own copy of every
//! family it holds; they share the store, the log service and the bus.
//!
//! One side asks the other by sending it work to do in a turn of its own:
//! - the agent's side never waits for the files' side. What it asks is done
//!   whenever the files' side gets to it, and an answer comes back as work
//!   for the agent's side in turn;
//! - the files' side may wait for the agent's side, whose turns are short;
//! - a request that needs both in order is carried from one to the other by
//!   the task that took it, which waits on neither's behalf.
//!
//! A process with one side, a hook's or a test's, does the same work in
//! place.

use std::future::Future;
use std::pin::Pin;

use tokio::sync::{mpsc, oneshot};

use silt_types::FamilyId;

use crate::core::{Core, CoreError, Event};
use crate::log_hub::{LogHub, Side};

/// Which side of a daemon a core is, and what it shares with the other.
pub(crate) struct Role {
    pub(crate) side: Side,
    /// The way to the other side.
    pub(crate) other: Reach,
    pub(crate) log: LogHub,
    /// What the agent's side tells of its sessions.
    pub(crate) told: crate::activity::Told,
    /// What the files' side says it still has to record.
    pub(crate) behind: crate::activity::Behind,
    /// What's asked of each checkout.
    pub(crate) files: crate::files_queue::FilesQueues,
    /// The blobs file pages show.
    pub(crate) media_files: crate::media::MediaFiles,
    /// Who each thread is shared with.
    pub(crate) collaborators: crate::activity::Collaborators,
}

impl Role {
    /// The two sides of one daemon, the agent's then the files', sharing
    /// `log` and what each tells the other; `agents` and `files` are their
    /// loops' queues.
    pub(crate) fn pair(
        log: &LogHub,
        agents: &mpsc::UnboundedSender<Event>,
        files: &mpsc::UnboundedSender<Event>,
    ) -> (Self, Self) {
        let (told, behind) = (crate::activity::Told::default(), crate::activity::Behind::default());
        let asked = crate::files_queue::FilesQueues::default();
        let shown = crate::media::MediaFiles::default();
        let shared_with = crate::activity::Collaborators::default();
        let role = |side, other: &mpsc::UnboundedSender<Event>| Self {
            side,
            other: Reach::new(other.clone()),
            log: log.clone(),
            told: told.clone(),
            behind: behind.clone(),
            files: asked.clone(),
            media_files: shown.clone(),
            collaborators: shared_with.clone(),
        };
        (role(Side::Agent, files), role(Side::Files, agents))
    }
}

/// Work for a side to do in a turn of its own.
pub(crate) type Job = Box<dyn for<'core> FnOnce(&'core mut Core) -> Doing<'core, ()> + Send>;

/// What a job does with the core it's given.
pub(crate) type Doing<'core, T> = Pin<Box<dyn Future<Output = T> + 'core>>;

/// The way to one side's loop.
#[derive(Clone)]
pub(crate) struct Reach {
    events: mpsc::UnboundedSender<Event>,
}

impl Reach {
    pub(crate) fn new(events: mpsc::UnboundedSender<Event>) -> Self {
        Self { events }
    }

    /// That side's queue of events.
    pub(crate) fn events(&self) -> &mpsc::UnboundedSender<Event> {
        &self.events
    }

    /// Has that side do `job` in a turn of its own, without waiting for it.
    pub(crate) fn send(&self, job: impl for<'core> FnOnce(&'core mut Core) -> Doing<'core, ()> + Send + 'static) {
        let _ = self.events.send(Event::Job(Box::new(job)));
    }

    /// Has that side do `job` in a turn of its own, and waits for what it
    /// gives. Only for a task with no side of its own, and for the files'
    /// side asking the agent's.
    pub(crate) async fn call<T: Send + 'static>(
        &self,
        job: impl for<'core> FnOnce(&'core mut Core) -> Doing<'core, T> + Send + 'static,
    ) -> Result<T, CoreError> {
        self.call_holding(None, job).await
    }

    /// [`Self::call`], once that side holds `family`, which the job reads.
    async fn call_holding<T: Send + 'static>(
        &self,
        family: Option<FamilyId>,
        job: impl for<'core> FnOnce(&'core mut Core) -> Doing<'core, T> + Send + 'static,
    ) -> Result<T, CoreError> {
        let (reply, answer) = oneshot::channel();
        let job: Job = Box::new(move |core| {
            Box::pin(async move {
                let done = job(core).await;
                // Whoever hears this goes on at once.
                core.tell_other_side();
                let _ = reply.send(done);
            })
        });
        let _ = self.events.send(match family {
            Some(family) => Event::JobFor { family, job },
            None => Event::Job(job),
        });
        answer.await.map_err(|_| CoreError::Invalid("the daemon is stopping".into()))
    }
}

impl Core {
    /// Refuses work on files in a daemon's agent's side, which holds its
    /// checkouts only to know where they are: reaching here is a mistake in
    /// which side was asked.
    pub(crate) fn files_side(&self) -> Result<(), CoreError> {
        if self.is_files() {
            Ok(())
        } else {
            Err(CoreError::Invalid("that's work for the files' side, asked of the agent's".into()))
        }
    }

    /// Whether this core does the agent's side's work: all but a daemon's
    /// files' side.
    pub(crate) fn is_agents(&self) -> bool {
        self.side != Some(Side::Files)
    }

    /// Whether this core does the files' side's work: all but a daemon's
    /// agent's side.
    pub(crate) fn is_files(&self) -> bool {
        self.side != Some(Side::Agent)
    }

    /// Publishes what this side keeps for the other to read, as at the end
    /// of each of its turns, before something is answered that lets its
    /// asker go on: an agent's side started on a new checkout reads at once
    /// whether its first scan is still running.
    pub(crate) fn tell_other_side(&self) {
        match self.side {
            Some(Side::Agent) => self.tell_files(),
            Some(Side::Files) => self.tell_agents(),
            None => {}
        }
    }

    /// Has the files' side do `job`: in a turn of its own once it gets to
    /// it, or here and now in a process with one side. Never waited for.
    pub(crate) async fn send_files(&mut self, job: impl for<'core> FnOnce(&'core mut Core) -> Doing<'core, ()> + Send + 'static) {
        match (self.side, &self.other) {
            (Some(Side::Agent), Some(files)) => files.send(job),
            _ => job(self).await,
        }
    }

    /// Has the agent's side do `job`, without waiting for it.
    pub(crate) async fn send_agent(&mut self, job: impl for<'core> FnOnce(&'core mut Core) -> Doing<'core, ()> + Send + 'static) {
        match (self.side, &self.other) {
            (Some(Side::Files), Some(agent)) => agent.send(job),
            _ => job(self).await,
        }
    }

    /// Has the agent's side do `job` and waits for what it gives, as its
    /// turns are short: for what only it may write, such as a thread's own
    /// deltas, in the middle of work on files.
    pub(crate) async fn on_agent<T: Send + 'static>(
        &mut self,
        job: impl for<'core> FnOnce(&'core mut Core) -> Doing<'core, T> + Send + 'static,
    ) -> Result<T, CoreError> {
        self.on_agent_holding(None, job).await
    }

    /// [`Self::on_agent`] for what reads `family` there: the agent's side
    /// holds it by then. Its copy has the log in the store's order, which
    /// is what says where a turn ended.
    pub(crate) async fn on_agent_reading<T: Send + 'static>(
        &mut self,
        family: FamilyId,
        job: impl for<'core> FnOnce(&'core mut Core) -> Doing<'core, T> + Send + 'static,
    ) -> Result<T, CoreError> {
        self.on_agent_holding(Some(family), job).await
    }

    async fn on_agent_holding<T: Send + 'static>(
        &mut self,
        family: Option<FamilyId>,
        job: impl for<'core> FnOnce(&'core mut Core) -> Doing<'core, T> + Send + 'static,
    ) -> Result<T, CoreError> {
        match (self.side, &self.other) {
            (Some(Side::Files), Some(agent)) => {
                let done = agent.call_holding(family, job).await?;
                // What it wrote is taken in before going on from it.
                Box::pin(self.catch_up_with_store()).await?;
                Ok(done)
            }
            _ => Ok(job(self).await),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use serde_json::json;
    use silt_log::{ConvOp, Delta, Op, TurnMark};
    use silt_store::Store;
    use silt_types::{ActorId, DeltaSpan, FamilyId, ThreadId};

    use super::*;
    use crate::capture_lock::CaptureLock;
    use crate::core::Views;
    use crate::front::FrontDoor;
    use crate::protocol::{Request, Response};
    use crate::route::{Door, Doors};
    use crate::server::turn;

    pub(crate) const SESSION: &str = "s1";

    /// A daemon's two sides over one store, each given its turns by the
    /// test, with Claude Code's session `s1` in a clone of one committed
    /// file, all of it recorded.
    pub(crate) struct Pair {
        pub(crate) agent: Core,
        pub(crate) files: Core,
        agent_inbox: mpsc::UnboundedReceiver<Event>,
        files_inbox: mpsc::UnboundedReceiver<Event>,
        doors: Doors,
        lock: CaptureLock,
        pub(crate) root: PathBuf,
        pub(crate) family: FamilyId,
        pub(crate) thread: ThreadId,
        dirs: (tempfile::TempDir, tempfile::TempDir),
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

    impl Pair {
        pub(crate) async fn start() -> Self {
            let (data, clone) = (tempfile::tempdir().expect("temp dir"), tempfile::tempdir().expect("temp dir"));
            git(clone.path(), &["init", "-q", "-b", "main"]);
            std::fs::write(clone.path().join("README.md"), "hello\n").expect("writes");
            git(clone.path(), &["add", "."]);
            git(clone.path(), &["commit", "-q", "-m", "init"]);
            let store = Store::open(data.path()).await.expect("opens");
            let ((agent_events, agent_inbox), (files_events, files_inbox)) =
                (mpsc::unbounded_channel(), mpsc::unbounded_channel());
            let (agent_views, files_views) = (Views::default(), Views::default());
            let doors = Doors::two(
                Door::new(agent_events.clone(), agent_views.sender.clone()),
                Door::new(files_events.clone(), files_views.sender.clone()),
            );
            let front = FrontDoor::new(data.path(), store.clone(), doors.clone(), false);
            let log = LogHub::new(store.clone());
            log.start().await.expect("starts");
            log.join(Side::Agent).await;
            log.join(Side::Files).await;
            log.wakes(Side::Agent, agent_events.clone()).await;
            log.wakes(Side::Files, files_events.clone()).await;
            let (agents_role, files_role) = Role::pair(&log, &agent_events, &files_events);
            let mut agent =
                Core::load_behind(front.clone(), store.clone(), ActorId(1), data.path(), agent_events, Some(agents_role))
                    .await
                    .expect("the agent's side loads");
            let mut files = Core::load_behind(front, store, ActorId(1), data.path(), files_events, Some(files_role))
                .await
                .expect("the files' side loads");
            (agent.views, files.views) = (agent_views, files_views);
            (agent.defers_files, files.defers_files) = (true, true);
            let lock = CaptureLock::open(data.path()).expect("opens");
            let root = silt_os::canonicalize(clone.path()).expect("resolves");
            let mut pair = Self {
                agent,
                files,
                agent_inbox,
                files_inbox,
                doors,
                lock,
                root,
                family: FamilyId(0),
                thread: ThreadId(0),
                dirs: (data, clone),
            };
            let started = pair
                .ask(Request::StartSession {
                    cwd: pair.root.clone(),
                    agent: "claude-code".into(),
                    session_id: Some(SESSION.into()),
                    isolated: false,
                    existing: false,
                    cloud: None,
                })
                .await;
            let Response::Ok { data } = started else {
                panic!("the session starts: {started:?}");
            };
            pair.settle().await;
            pair.thread = pair.agent.find_thread(data["thread"].as_str().expect("its thread")).expect("the thread");
            pair.family = pair.agent.threads[&pair.thread].family;
            pair
        }

        pub(crate) fn data_dir(&self) -> &Path {
            self.dirs.0.path()
        }

        /// Gives the agent's side a turn for each event it has now, and
        /// says how many that was.
        pub(crate) async fn agent_turns(&mut self) -> usize {
            Self::turns(&mut self.agent, &mut self.agent_inbox, &self.lock).await
        }

        /// The same for the files' side.
        pub(crate) async fn files_turns(&mut self) -> usize {
            Self::turns(&mut self.files, &mut self.files_inbox, &self.lock).await
        }

        async fn turns(core: &mut Core, inbox: &mut mpsc::UnboundedReceiver<Event>, lock: &CaptureLock) -> usize {
            let mut taken = 0;
            // The tasks that carry a request from side to side go on first.
            tokio::task::yield_now().await;
            while let Ok(event) = core.views.receiver.try_recv().or_else(|_| inbox.try_recv()) {
                assert!(turn(core, event, lock).await.expect("takes its turn").is_none(), "nothing asks it to stop");
                taken += 1;
                tokio::task::yield_now().await;
            }
            taken
        }

        /// Sends a request as a connection would, without giving either
        /// side a turn.
        pub(crate) fn send(&self, request: Request) -> oneshot::Receiver<Response> {
            let (reply, answer) = oneshot::channel();
            assert!(self.doors.send(request, reply), "the daemon takes requests");
            answer
        }

        /// A hook of the session, sent as its connection would.
        pub(crate) fn hook(&self, event: &str, input: serde_json::Value) -> oneshot::Receiver<Response> {
            let mut input = input;
            input["session_id"] = json!(SESSION);
            input["hook_event_name"] = json!(event);
            self.send(Request::Hook { event: event.to_owned(), input })
        }

        /// Sends a request and gives both sides turns until it's answered.
        pub(crate) async fn ask(&mut self, request: Request) -> Response {
            let mut answer = self.send(request);
            loop {
                if let Ok(response) = answer.try_recv() {
                    return response;
                }
                if self.agent_turns().await + self.files_turns().await == 0 {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            }
        }

        /// Gives both sides turns until neither has anything left to do:
        /// no event, nothing asked of a checkout, and no file of a first
        /// scan still being read off the loop.
        pub(crate) async fn settle(&mut self) {
            let mut quiet = 0;
            while quiet < 10 {
                let busy = self.agent_turns().await + self.files_turns().await > 0
                    || !self.files.first_captures.is_empty()
                    || self.files.checkouts.keys().any(|checkout| self.files.files.pending(*checkout));
                quiet = if busy { 0 } else { quiet + 1 };
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        }

        fn spans(core: &Core, family: FamilyId) -> Vec<DeltaSpan> {
            core.families.get(&family).expect("held").log().iter().map(|delta| delta.span).collect()
        }

        fn log(&self) -> Vec<Delta> {
            self.agent.families.get(&self.family).expect("held").log().to_vec()
        }

        /// The session's marks and the files made since the agent's log
        /// was `before` long, in the order it took them.
        fn since(&self, before: usize) -> Vec<String> {
            self.log()[before..]
                .iter()
                .filter_map(|delta| match &delta.op {
                    Op::Conv(ConvOp::Turn { mark: TurnMark::PromptSubmitted, .. }) => Some("prompt".to_owned()),
                    Op::Conv(ConvOp::Turn { mark: TurnMark::ToolStarted { tool_use_id, .. }, .. }) => {
                        Some(format!("started {tool_use_id}"))
                    }
                    Op::Conv(ConvOp::Turn { mark: TurnMark::ToolFinished { tool_use_id }, .. }) => {
                        Some(format!("finished {tool_use_id}"))
                    }
                    Op::Create { name, .. } => Some(format!("created {name}")),
                    _ => None,
                })
                .collect()
        }

        /// Both copies hold what the store does, the agent's in the
        /// store's order, and a daemon started now reads the same.
        async fn agree(&mut self) {
            self.settle().await;
            let stored: Vec<DeltaSpan> =
                self.agent.store.deltas_after(self.family, -1).await.expect("reads").iter().map(|delta| delta.span).collect();
            assert_eq!(Self::spans(&self.agent, self.family), stored, "the agent's copy is in the store's order");
            let mut files = Self::spans(&self.files, self.family);
            let mut sorted = stored.clone();
            let key = |span: &DeltaSpan| (span.actor, span.start);
            files.sort_by_key(key);
            sorted.sort_by_key(key);
            assert_eq!(files, sorted, "the files' copy holds the same deltas");
            let paths = |core: &Core| {
                let family = core.families.get(&self.family).expect("held");
                family.thread_view(self.thread).paths().keys().cloned().collect::<Vec<String>>()
            };
            assert_eq!(paths(&self.agent), paths(&self.files), "both show the same files");
            let again = Store::open(self.data_dir()).await.expect("opens");
            let (events, _inbox) = mpsc::unbounded_channel();
            let reloaded = Core::load(again, ActorId(1), self.data_dir(), events).await.expect("loads");
            assert_eq!(Self::spans(&reloaded, self.family), stored, "a reload reads them in that order");
            assert_eq!(paths(&reloaded), paths(&self.agent));
        }
    }

    /// Runs a test of a pair on a stack as deep as the daemon gives each
    /// side: a turn's future is far deeper than a test's thread allows.
    pub(crate) fn on_a_deep_stack<F: Future<Output = ()>>(test: impl FnOnce() -> F + Send + 'static) {
        let ran = std::thread::Builder::new()
            .stack_size(32 << 20)
            .spawn(|| {
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("builds");
                runtime.block_on(test());
            })
            .expect("spawns")
            .join();
        if let Err(panic) = ran {
            std::panic::resume_unwind(panic);
        }
    }

    fn answered(answer: &mut oneshot::Receiver<Response>) -> bool {
        matches!(answer.try_recv(), Ok(Response::Ok { .. }))
    }

    #[test]
    fn the_agents_side_goes_on_while_the_files_side_is_behind() {
        on_a_deep_stack(|| async {
            let mut pair = Pair::start().await;
            let mut prompt = pair.hook("UserPromptSubmit", json!({"prompt": "write it"}));
            pair.settle().await;
            assert!(answered(&mut prompt));
            let mut started = pair.hook("PreToolUse", json!({"tool_name": "Bash", "tool_use_id": "t1"}));
            pair.settle().await;
            assert!(answered(&mut started));

            let before = pair.log().len();
            std::fs::write(pair.root.join("made.txt"), "by the tool\n").expect("writes");
            let mut ended = pair.hook("PostToolUse", json!({"tool_name": "Bash", "tool_use_id": "t1"}));
            assert_eq!(pair.agent_turns().await, 1);
            assert!(!answered(&mut ended), "the agent waits for its hook's scan");
            // Whatever names no checkout is answered meanwhile.
            let mut threads = pair.send(Request::Threads);
            assert_eq!(pair.agent_turns().await, 1);
            assert!(answered(&mut threads), "a request is answered with the files' side yet to take a turn");
            assert!(pair.since(before).is_empty());

            pair.settle().await;
            assert!(answered(&mut ended));
            assert_eq!(pair.since(before), ["created made.txt", "finished t1"], "the mark comes after what it marks");
            pair.agree().await;
        });
    }

    #[test]
    fn a_prompts_mark_goes_ahead_of_a_files_side_far_behind() {
        on_a_deep_stack(|| async {
            let mut pair = Pair::start().await;
            let before = pair.log().len();
            std::fs::write(pair.root.join("meanwhile.txt"), "by the person\n").expect("writes");
            let mut prompt = pair.hook("UserPromptSubmit", json!({"prompt": "go on"}));
            assert_eq!(pair.agent_turns().await, 1);
            assert!(!answered(&mut prompt), "it waits for what it asked of its checkout");

            // As when it has waited as long as a prompt does.
            let waited = *pair.agent.parked.keys().next().expect("the hook waits");
            pair.agent.waited_enough(waited).await;
            assert!(answered(&mut prompt));
            assert_eq!(pair.since(before), ["prompt"]);

            pair.settle().await;
            assert_eq!(pair.since(before), ["prompt", "created meanwhile.txt"], "what's recorded late shows under the new turn");
            assert!(pair.agent.parked.is_empty());
            pair.agree().await;
        });
    }

    #[test]
    fn the_agents_side_says_when_the_files_side_is_behind_without_asking_it() {
        on_a_deep_stack(|| async {
            let mut pair = Pair::start().await;
            let _prompt = pair.hook("UserPromptSubmit", json!({"prompt": "write it"}));
            pair.settle().await;
            let caught_up = silt_proto::view::FilesBehind::default();
            assert_eq!(pair.agent.files_behind(pair.thread), caught_up);

            let _started = pair.hook("PreToolUse", json!({"tool_name": "Bash", "tool_use_id": "t1"}));
            std::fs::write(pair.root.join("made.txt"), "by the tool\n").expect("writes");
            let _ended = pair.hook("PostToolUse", json!({"tool_name": "Bash", "tool_use_id": "t1"}));
            pair.agent_turns().await;
            assert_eq!(pair.agent.files_behind(pair.thread), caught_up, "a scan just asked for isn't behind yet");

            // The files' side takes no turn for longer than a scan does.
            tokio::time::sleep(Duration::from_millis(1100)).await;
            let mut asked = pair.send(Request::FilesBehind { thread: pair.thread.to_string() });
            pair.agent_turns().await;
            let Ok(Response::Ok { data }) = asked.try_recv() else {
                panic!("the agent's side answers by itself");
            };
            assert_eq!(data, json!({"files": 0, "looking": true}));

            pair.settle().await;
            assert_eq!(pair.agent.files_behind(pair.thread), caught_up);
        });
    }

    #[test]
    fn a_tools_end_is_answered_once_what_git_did_during_it_is_recorded() {
        on_a_deep_stack(|| async {
            let mut pair = Pair::start().await;
            std::fs::write(pair.root.join("later.txt"), "committed later\n").expect("writes");
            git(&pair.root, &["add", "."]);
            git(&pair.root, &["commit", "-q", "-m", "later"]);
            let _prompt = pair.hook("UserPromptSubmit", json!({"prompt": "go back a commit"}));
            pair.settle().await;
            let _started = pair.hook("PreToolUse", json!({"tool_name": "Bash", "tool_use_id": "t1"}));
            pair.settle().await;

            git(&pair.root, &["reset", "-q", "--hard", "HEAD~1"]);
            let mut ended = pair.hook("PostToolUse", json!({"tool_name": "Bash", "tool_use_id": "t1"}));
            let rewrote =
                |pair: &Pair| pair.log().iter().any(|delta| matches!(delta.op, Op::Git(silt_log::GitOp::Rewrote { .. })));
            // Its scan, then its mark, which asks what git did meanwhile.
            pair.agent_turns().await;
            pair.files_turns().await;
            pair.agent_turns().await;
            assert!(!answered(&mut ended) && !rewrote(&pair), "the answer waits for what the mark asked");
            pair.settle().await;
            assert!(answered(&mut ended));
            assert!(rewrote(&pair), "whoever hears the answer reads that git rewrote the worktree");
            pair.agree().await;
        });
    }

    #[test]
    fn a_sessions_end_is_answered_once_its_last_scan_is_recorded() {
        on_a_deep_stack(|| async {
            let mut pair = Pair::start().await;
            let _prompt = pair.hook("UserPromptSubmit", json!({"prompt": "write it"}));
            pair.settle().await;
            let before = pair.log().len();
            std::fs::write(pair.root.join("last.txt"), "as the agent left\n").expect("writes");
            let mut ended = pair.send(Request::EndSession { thread: pair.thread.to_string() });
            pair.agent_turns().await;
            assert!(!answered(&mut ended), "whoever hears it ended may change the checkout next");
            pair.settle().await;
            assert!(answered(&mut ended));
            assert_eq!(pair.since(before), ["created last.txt"]);
        });
    }

    #[test]
    fn who_a_thread_is_shared_with_is_known_to_both_sides() {
        on_a_deep_stack(|| async {
            let pair = Pair::start().await;
            // As the server's listing tells the agent's side.
            pair.agent.collaborators.set(pair.thread, vec!["bob".to_owned()]);
            assert!(pair.files.collaborators.has(pair.thread, "bob"), "the files' side takes a collaborator's edits");
        });
    }

    #[test]
    fn a_side_that_commits_gives_the_other_a_turn() {
        on_a_deep_stack(|| async {
            let mut pair = Pair::start().await;
            let _prompt = pair.hook("UserPromptSubmit", json!({"prompt": "write it"}));
            pair.settle().await;
            let before = pair.log().len();

            // A change the files' side finds by itself, as a watcher's or a
            // browser's edit is: no hook has the agent's side take a turn.
            std::fs::write(pair.root.join("found.txt"), "by the person\n").expect("writes");
            let checkout = *pair.files.checkouts.keys().next().expect("its checkout");
            pair.files.rescan(checkout).await.expect("records it");
            assert!(pair.since(before).is_empty(), "the agent's side has yet to take it in");
            assert_eq!(pair.agent_turns().await, 1, "it's given a turn for it, once");
            assert_eq!(pair.since(before), ["created found.txt"]);
            pair.agree().await;
        });
    }

    #[test]
    fn both_copies_and_a_reload_agree_however_the_sides_turns_fall() {
        on_a_deep_stack(|| async {
            let mut pair = Pair::start().await;
            let _prompt = pair.hook("UserPromptSubmit", json!({"prompt": "write them"}));
            pair.settle().await;
            // Which side takes its turns first, and how often, each round.
            for (round, order) in ["af", "fa", "aaf", "ffa", "afaf", "faaf"].iter().enumerate() {
                let tool = format!("t{round}");
                let _started = pair.hook("PreToolUse", json!({"tool_name": "Bash", "tool_use_id": tool}));
                std::fs::write(pair.root.join(format!("{tool}.txt")), format!("round {round}\n")).expect("writes");
                let _ended = pair.hook("PostToolUse", json!({"tool_name": "Bash", "tool_use_id": tool}));
                // The files' side records a change of its own between them.
                std::fs::write(pair.root.join(format!("{tool}-more.txt")), "more\n").expect("writes");
                for side in order.chars() {
                    match side {
                        'a' => pair.agent_turns().await,
                        _ => pair.files_turns().await,
                    };
                }
            }
            pair.agree().await;
            let family = pair.agent.families.get(&pair.family).expect("held");
            let paths = family.thread_view(pair.thread).paths().len();
            assert_eq!(paths, 1 + 2 * 6, "every file made is recorded once");
        });
    }
}
