//! What the agent's side tells the files' side of its sessions (ADR 0169):
//! who is at work where, and which tool of theirs is open or just closed.
//! The files' side credits what a watcher finds from it, as the one core
//! did from its own sessions, without asking the agent's side anything.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Instant;

use silt_agents::Capture;
use silt_store::CheckoutId;
use silt_types::ThreadId;

use crate::attribution;
use crate::core::Core;

/// One session as attribution reads it.
#[derive(Debug, Clone)]
pub(crate) struct Working {
    pub(crate) agent: String,
    pub(crate) session: String,
    pub(crate) thread: ThreadId,
    pub(crate) checkout: CheckoutId,
    pub(crate) capture: Capture,
    pub(crate) live: bool,
    pub(crate) in_turn: bool,
    pub(crate) open_tool: Option<String>,
    pub(crate) closed_tool: Option<(String, Instant)>,
    pub(crate) turn_closed: Option<Instant>,
}

/// An agent that is running but hasn't written its session yet.
#[derive(Debug, Clone)]
pub(crate) struct Starting {
    pub(crate) agent: String,
    pub(crate) thread: ThreadId,
    pub(crate) checkout: CheckoutId,
}

#[derive(Debug, Default)]
pub(crate) struct Activity {
    pub(crate) sessions: Vec<Working>,
    pub(crate) pending: Vec<Starting>,
    /// The threads an agent works in.
    pub(crate) at_work: HashSet<ThreadId>,
    /// The servers that have answered a listing since the daemon started.
    pub(crate) listed_from: HashSet<String>,
}

impl Activity {
    /// The sessions at any of the checkouts `here`, as attribution takes
    /// them, for a change in `thread`'s checkout.
    pub(crate) fn states(&self, here: &HashSet<CheckoutId>, thread: ThreadId) -> Vec<attribution::SessionState<'_>> {
        self.sessions
            .iter()
            .filter(|session| here.contains(&session.checkout))
            .map(|session| attribution::SessionState {
                agent: &session.agent,
                session: &session.session,
                own: session.thread == thread,
                capture: session.capture,
                live: session.live,
                in_turn: session.in_turn,
                open_tool: session.open_tool.as_deref(),
                closed_tool: session.closed_tool.as_ref().map(|(tool, at)| (tool.as_str(), *at)),
                turn_closed: session.turn_closed,
            })
            .collect()
    }

    /// The agent starting at one of the checkouts `here`, its own thread's
    /// before another's.
    pub(crate) fn starting(&self, here: &HashSet<CheckoutId>, thread: ThreadId) -> Option<attribution::Pending<'_>> {
        self.pending
            .iter()
            .filter(|pending| here.contains(&pending.checkout))
            .min_by_key(|pending| pending.thread != thread)
            .map(|pending| attribution::Pending { agent: &pending.agent, own: pending.thread == thread })
    }

    /// Whether a running agent on `checkout` marks its turns only in its
    /// transcript.
    pub(crate) fn marks_from_transcripts(&self, checkout: CheckoutId) -> bool {
        self.pending.iter().any(|pending| pending.checkout == checkout)
            || self
                .sessions
                .iter()
                .any(|session| session.checkout == checkout && session.live && session.capture != Capture::Hooks)
    }
}

/// The latest the agent's side told, shared with the files' side.
#[derive(Clone, Default)]
pub(crate) struct Told(Arc<RwLock<Arc<Activity>>>);

impl Told {
    pub(crate) fn now(&self) -> Arc<Activity> {
        Arc::clone(&self.0.read().unwrap_or_else(PoisonError::into_inner))
    }

    fn tell(&self, activity: Activity) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(activity);
    }
}

/// Who each thread is shared with, as its server last listed it. The
/// agent's side hears it; both sides read it to tell who may write.
#[derive(Clone, Default)]
pub(crate) struct Collaborators(Arc<RwLock<HashMap<ThreadId, Vec<String>>>>);

impl Collaborators {
    pub(crate) fn of(&self, thread: ThreadId) -> Vec<String> {
        self.0.read().unwrap_or_else(PoisonError::into_inner).get(&thread).cloned().unwrap_or_default()
    }

    pub(crate) fn has(&self, thread: ThreadId, user: &str) -> bool {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&thread)
            .is_some_and(|names| names.iter().any(|name| name == user))
    }

    pub(crate) fn set(&self, thread: ThreadId, names: Vec<String>) {
        self.0.write().unwrap_or_else(PoisonError::into_inner).insert(thread, names);
    }
}

/// What the files' side still has to record of one checkout.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Left {
    /// Files found changed and not read yet: a new thread's first scan, or
    /// a large change recorded a chunk at a time.
    pub(crate) files: usize,
    /// Whether those are of the thread's first scan, whose files' content
    /// as found is where the thread starts.
    pub(crate) first_scan: bool,
}

/// How far behind the files' side is, as it last said: shared with the
/// agent's side, which reads it without asking (ADR 0169).
#[derive(Clone, Default)]
pub(crate) struct Behind(Arc<RwLock<Arc<HashMap<CheckoutId, Left>>>>);

impl Behind {
    pub(crate) fn of(&self, checkout: CheckoutId) -> Left {
        self.0.read().unwrap_or_else(PoisonError::into_inner).get(&checkout).copied().unwrap_or_default()
    }

    /// Says it, and returns the checkouts it differs for from what was
    /// last said.
    fn say(&self, left: HashMap<CheckoutId, Left>) -> Vec<CheckoutId> {
        let mut said = self.0.write().unwrap_or_else(PoisonError::into_inner);
        let changed: Vec<CheckoutId> = said
            .keys()
            .chain(left.keys())
            .filter(|checkout| said.get(checkout) != left.get(checkout))
            .copied()
            .collect::<HashSet<CheckoutId>>()
            .into_iter()
            .collect();
        if !changed.is_empty() {
            *said = Arc::new(left);
        }
        changed
    }
}

impl Core {
    /// How far behind this machine is in recording `thread`'s files, as
    /// the files' side last said: read without asking it (ADR 0169).
    pub(crate) fn files_behind(&self, thread: ThreadId) -> silt_proto::view::FilesBehind {
        let mut behind = silt_proto::view::FilesBehind::default();
        for (id, _) in self.checkouts.iter().filter(|(_, checkout)| checkout.record.thread == thread) {
            behind.files += self.behind.of(*id).files as u64;
            behind.looking |= self.files.waited_long(*id);
        }
        behind.looking &= behind.files == 0;
        behind
    }

    /// Says how much the files' side still has to record, at the end of
    /// each of its turns, and tells the pages of the threads it changed
    /// for.
    pub(crate) fn tell_agents(&self) {
        let mut left: HashMap<CheckoutId, Left> = HashMap::new();
        for (checkout, queued) in &self.first_captures {
            left.insert(*checkout, Left { files: queued.len(), first_scan: true });
        }
        for (checkout, files) in self.large_changes_left() {
            left.entry(checkout).or_default().files += files;
        }
        for checkout in self.behind.say(left) {
            if let Some(held) = self.checkouts.get(&checkout) {
                self.announce(crate::protocol::BusEvent::Files { thread: held.record.thread.to_string() });
            }
        }
    }

    /// Tells the files' side how the sessions stand, at the end of each of
    /// the agent's side's turns.
    pub(crate) fn tell_files(&self) {
        // Every session not ended, live or not: one a daemon found as it
        // started may have a tool open, as its log says, before anything
        // here has heard from it.
        let sessions = self
            .sessions
            .iter()
            .map(|session| Working {
                agent: session.record.agent.clone(),
                session: session.record.session_id.clone(),
                thread: session.record.thread,
                checkout: session.record.checkout_id,
                capture: session.agent.capture(),
                live: session.live,
                in_turn: session.in_turn,
                open_tool: self.open_tool(&session.record.session_id).map(str::to_owned),
                closed_tool: session.closed_tool.clone(),
                turn_closed: session.turn_closed,
            })
            .collect();
        let pending = self
            .pending
            .iter()
            .map(|pending| Starting {
                agent: pending.agent.id().to_owned(),
                thread: pending.thread,
                checkout: pending.checkout_id,
            })
            .collect();
        let at_work = self
            .acp
            .keys()
            .copied()
            .chain(self.pending.iter().map(|pending| pending.thread))
            .chain(self.sessions.iter().filter(|session| session.live).map(|session| session.record.thread))
            .collect();
        self.told.tell(Activity { sessions, pending, at_work, listed_from: self.listed_from.clone() });
    }
}
