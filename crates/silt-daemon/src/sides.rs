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
        let (reply, answer) = oneshot::channel();
        self.send(move |core| {
            Box::pin(async move {
                let _ = reply.send(job(core).await);
            })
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

    /// Has the files' side do `job`: in a turn of its own once it gets to
    /// it, or here and now in a process with one side. Never waited for.
    pub(crate) async fn to_files(&mut self, job: impl for<'core> FnOnce(&'core mut Core) -> Doing<'core, ()> + Send + 'static) {
        match (self.side, &self.other) {
            (Some(Side::Agent), Some(files)) => files.send(job),
            _ => job(self).await,
        }
    }

    /// Has the agent's side do `job`, without waiting for it.
    pub(crate) async fn to_agent(&mut self, job: impl for<'core> FnOnce(&'core mut Core) -> Doing<'core, ()> + Send + 'static) {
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
        match (self.side, &self.other) {
            (Some(Side::Files), Some(agent)) => {
                let done = agent.call(job).await?;
                // What it wrote is taken in before going on from it.
                Box::pin(self.catch_up_with_store()).await?;
                Ok(done)
            }
            _ => Ok(job(self).await),
        }
    }
}
