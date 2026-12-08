//! Which side of a daemon with two answers a request (ADR 0169), and the
//! requests that need both in order, which the task that took one carries
//! from side to side: it waits for each, so neither side waits for the
//! other.

use tokio::sync::{mpsc, oneshot};

use crate::capture::PROMPT_WAIT;
use crate::core::{CoreError, Event, to_response};
use crate::protocol::{Request, Response};
use crate::sides::Reach;

/// Who answers a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Routed {
    /// The agent's side: the conversation, and whatever names no checkout.
    Agent,
    /// The files' side: what reads or writes a checkout.
    Files,
    /// Both, in order.
    Carried,
    /// The agent's side, once the files' side has done what was asked of
    /// it so far, or after as long as a prompt waits.
    Prompt,
}

impl Request {
    pub(crate) fn routed(&self) -> Routed {
        match self {
            Self::Scoped { asking, .. } | Self::OnServer { asking, .. } => match asking.routed() {
                // Its wrapper is checked where its first part is.
                Routed::Carried => Routed::Agent,
                side => side,
            },
            Self::StartSession { .. } | Self::AcpStart { .. } | Self::DesignStart(_) => Routed::Carried,
            Self::AcpPrompt { .. } => Routed::Prompt,
            Self::Record { .. }
            | Self::Recording { .. }
            | Self::StopRecording { .. }
            | Self::Unwritten { .. }
            | Self::Waiting { .. }
            // What a checkout waits for is known where it's written.
            | Self::Handoff { .. }
            | Self::HandOff { .. }
            | Self::StopHandoff { .. }
            | Self::LargeScans
            | Self::IgnoreLargeScan { .. }
            | Self::DismissLargeScan { .. }
            | Self::WarnAgain { .. }
            // The Changes tab's whole-thread views, which a page asks for
            // again with every delta: they read versions, so either copy
            // gives the same. A turn's diff reads where turns ended, which
            // only the agent's side's copy says.
            | Self::Diff { turn: None, .. }
            | Self::DiffStats { turn: None, .. }
            | Self::FileAt { .. }
            | Self::BrowserDeltas { .. }
            | Self::Fork { .. }
            | Self::Resume { .. }
            | Self::Pull { .. }
            | Self::Revert { .. }
            | Self::MrCreate { .. }
            | Self::MrApprove { .. } => Routed::Files,
            _ => Routed::Agent,
        }
    }
}

/// One side's queues: what only reads a page's view ahead of the rest
/// (ADR 0127).
#[derive(Clone)]
pub(crate) struct Door {
    events: mpsc::UnboundedSender<Event>,
    views: mpsc::UnboundedSender<Event>,
}

impl Door {
    pub(crate) fn new(events: mpsc::UnboundedSender<Event>, views: mpsc::UnboundedSender<Event>) -> Self {
        Self { events, views }
    }

    fn send(&self, request: Request, reply: oneshot::Sender<Response>) -> bool {
        let to = if request.is_view() { &self.views } else { &self.events };
        to.send(Event::Request(request, reply)).is_ok()
    }

    fn reach(&self) -> Reach {
        Reach::new(self.events.clone())
    }
}

/// The ways into a daemon's sides.
#[derive(Clone)]
pub(crate) struct Doors {
    agent: Door,
    files: Option<Door>,
}

impl Doors {
    /// A daemon with one side, which answers everything.
    pub(crate) fn one(agent: Door) -> Self {
        Self { agent, files: None }
    }

    pub(crate) fn two(agent: Door, files: Door) -> Self {
        Self { agent, files: Some(files) }
    }

    /// The agent's side's queue of events, for what is its alone.
    pub(crate) fn agents_events(&self) -> &mpsc::UnboundedSender<Event> {
        &self.agent.events
    }

    /// Sends `request` to whoever answers it, to answer on `reply`.
    /// Whether the daemon still takes requests.
    pub(crate) fn send(&self, request: Request, reply: oneshot::Sender<Response>) -> bool {
        let Some(files) = &self.files else {
            return self.agent.send(request, reply);
        };
        match request.routed() {
            Routed::Agent => self.agent.send(request, reply),
            Routed::Files => files.send(request, reply),
            Routed::Prompt => {
                let (agent, files) = (self.agent.clone(), files.reach());
                tokio::spawn(async move {
                    // Its turn comes after those that did what was asked
                    // before now.
                    let _ = tokio::time::timeout(PROMPT_WAIT, files.call(|_| Box::pin(async {}))).await;
                    agent.send(request, reply);
                });
                true
            }
            Routed::Carried => {
                let (agent, files) = (self.agent.reach(), files.reach());
                tokio::spawn(async move {
                    let _ = reply.send(carry(&agent, &files, request).await);
                });
                true
            }
        }
    }
}

/// Starts an agent: checked by the agent's side, its place made ready by
/// the files' side unless its thread has a checkout here already, then
/// started by the agent's side.
async fn start_agent(
    agents: &Reach,
    files: &Reach,
    thread: Option<String>,
    clone: Option<std::path::PathBuf>,
    agent: String,
    options: crate::protocol::StartOptions,
) -> Result<String, CoreError> {
    let (plan, placed) = agents
        .call(move |core| {
            Box::pin(async move {
                let plan = core.acp_start_plan(thread.as_deref(), clone.as_deref(), &agent, options)?;
                let placed = core.placed_already(&plan.place).await?;
                Ok::<_, CoreError>((plan, placed))
            })
        })
        .await??;
    let placed = match placed {
        Some(placed) => placed,
        None => {
            let place = plan.place.clone();
            files.call(move |core| Box::pin(core.place_agent(place))).await??
        }
    };
    agents.call(move |core| Box::pin(core.acp_start_placed(plan, placed))).await?
}

/// Answers a request that needs both sides, asking each for its part in
/// turn.
async fn carry(agents: &Reach, files: &Reach, request: Request) -> Response {
    match request {
        Request::StartSession { cwd, agent, session_id, isolated, existing, cloud } => {
            let started = async {
                let (asked, id) = (agent.clone(), session_id.clone());
                let known = agents
                    .call(move |core| Box::pin(async move { core.session_known(&asked, id.as_deref(), existing) }))
                    .await??;
                if let Some(known) = known {
                    return Ok(known);
                }
                let placed =
                    files.call(move |core| Box::pin(async move { core.place_session(&cwd, isolated, existing).await })).await??;
                let (asked, to_bundle) = (agent.clone(), placed.clone());
                let started = agents
                    .call(move |core| {
                        Box::pin(async move {
                            let started = core.session_placed(&asked, session_id.as_deref(), &placed).await?;
                            match cloud {
                                Some(cloud) => core.mark_cloud(started, &asked, cloud).await,
                                None => Ok(started),
                            }
                        })
                    })
                    .await??;
                files.send(move |core| {
                    Box::pin(async move {
                        if let Err(error) = core.bundle_placed(&to_bundle).await {
                            tracing::warn!(%error, "could not keep the clone's commit for other machines");
                        }
                    })
                });
                Ok(started)
            }
            .await;
            to_response(started)
        }
        Request::AcpStart { thread, clone, agent, options } => {
            to_response(start_agent(agents, files, thread, clone, agent, options).await)
        }
        Request::DesignStart(start) => {
            let started = async {
                let plan = agents.call(move |core| Box::pin(async move { core.design_plan(start) })).await??;
                let thread = start_agent(agents, files, None, plan.clone, plan.agent, plan.options).await?;
                let (noted, made) = (thread.clone(), plan.made);
                agents.call(move |core| Box::pin(async move { core.design_started(&noted, made) })).await??;
                Ok::<_, CoreError>(thread)
            }
            .await;
            to_response(started)
        }
        request => Response::error(format!("no side answers {request:?} alone")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_is_answered_where_what_it_needs_is() {
        assert_eq!(Request::Threads.routed(), Routed::Agent);
        assert_eq!(Request::LargeScans.routed(), Routed::Files);
        let stats =
            Request::DiffStats { thread: "t".into(), turn: None, to_turn: None, base: None, hide_git: false, hide_others: false };
        assert_eq!(stats.routed(), Routed::Files, "a diff is read where the files are recorded");
        let of_a_turn = Request::DiffStats {
            thread: "t".into(),
            turn: Some(2),
            to_turn: None,
            base: None,
            hide_git: false,
            hide_others: false,
        };
        assert_eq!(of_a_turn.routed(), Routed::Agent, "where a turn ended is the agent's side's to say");
        let behind = Request::FilesBehind { thread: "t".into() };
        assert_eq!(behind.routed(), Routed::Agent, "how far behind the files are is said without waiting for them");
        let hook = Request::Hook { event: "Stop".into(), input: serde_json::Value::Null };
        assert_eq!(hook.routed(), Routed::Agent, "a hook's mark is the conversation's; what it asks of files is sent on");
        let wrapped = Request::OnServer { server: "https://silt.example".into(), asking: Box::new(Request::LargeScans) };
        assert_eq!(wrapped.routed(), Routed::Files);
    }
}
