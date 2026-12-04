//! Deep research orchestrator (ADR 0164): 5-stage ACP pipeline
//! (`Scoping` -> `AwaitingPlan` -> `Investigating` -> `Synthesizing` -> `Verifying` -> `Done`),
//! CaMeL-inspired isolation between public web workers and local/repo workers,
//! Source Ledger persistence, deterministic citation/quote verification, and
//! independent Critic passes.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use silt_acp::Command;
use silt_research::{
    CriticOutput, Effort, EvidenceNote, IsolationError, IsolationInput, PartitionedTask, PlanCoverage, RelatedReport,
    ReportDocument, ReportSourceReviewed, ResearchApproveInput, ResearchPlan, ResearchRole, ResearchRunView, ResearchStage,
    ResearchStartInput, SourceKind, SourceRecord, SourceScope, SourceStatus, SubQuestion, VerificationStats, WorkerIsolation,
    WorkerState, WorkerView, apply_critic_verdicts, apply_deterministic_checks, critic_prompt, extract_domain,
    extract_json_block, fallback_report_from_prose, partition_sub_questions, planner_prompt, report_slug, report_to_markdown,
    validate_report, worker_prompt, writer_prompt,
};
use silt_types::{BlobHash, ThreadId};
use silt_workspace::{AgentKey, Judge, Network, Policy, Preset, SandboxChoice, Workspace, agent_key};
use tokio::sync::{oneshot, watch};
use tracing::warn;

use crate::CoreError;
use crate::core::{Core, Event, now_ms, to_response};
use crate::protocol::{AgentChoice, AgentSetting, BusEvent, Response, StartOptions};

const RESEARCH_DIR: &str = "research";
/// What each thread is to Deep Research, beside the runs in [`RESEARCH_DIR`].
const THREADS_FILE: &str = "threads.json";
const QUESTION_CHARS: usize = 20_000;
const MCP_WAIT: Duration = Duration::from_secs(50);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StageRole {
    Planner,
    Writer,
    Critic,
}

#[derive(Default)]
struct RunInternal {
    lead_thread: Option<ThreadId>,
    critic_thread: Option<ThreadId>,
    pending_tasks: Vec<PartitionedTask>,
    draft_report: Option<ReportDocument>,
    search_plugin: Option<String>,
    sandbox_required_by_policy: bool,
    has_repo: bool,
    changes: Option<Arc<watch::Sender<ResearchRunView>>>,
}

/// What each thread is to Deep Research, kept across restarts: the threads
/// the person added it to, and a run's own threads, which stay isolated
/// once their run is over, should anyone resume them.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct ThreadRoles {
    #[serde(default)]
    enabled: BTreeSet<ThreadId>,
    #[serde(default)]
    isolated: BTreeMap<ThreadId, (String, ResearchRole)>,
}

/// All deep research runs on this machine, persisted under `$SILT_HOME/research/`.
#[derive(Default)]
pub(crate) struct ResearchState {
    runs: Vec<ResearchRunView>,
    internal: HashMap<String, RunInternal>,
    /// `worker_thread -> (run_id, worker_id)`
    worker_threads: HashMap<ThreadId, (String, String)>,
    /// Dedicated stage threads (`planner` / `writer` / `critic`) -> `(run_id, role)`.
    stage_threads: HashMap<ThreadId, (String, StageRole)>,
    /// Forked planner threads, which start without their parent's conversation.
    unprimed: HashSet<ThreadId>,
    threads: ThreadRoles,
}

impl ResearchState {
    pub(crate) fn load(data_dir: &Path) -> Self {
        let dir = data_dir.join(RESEARCH_DIR);
        let mut runs = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") || path.file_name() == Some(THREADS_FILE.as_ref()) {
                    continue;
                }
                if let Ok(bytes) = std::fs::read(&path)
                    && let Ok(mut run) = serde_json::from_slice::<ResearchRunView>(&bytes)
                {
                    if run.stage.is_active() {
                        run.stage = ResearchStage::Stopped;
                        run.error.get_or_insert_with(|| "Silt's daemon stopped while this research run was active".into());
                        run.ended_ms.get_or_insert(run.started_ms);
                        for worker in &mut run.workers {
                            if matches!(worker.state, WorkerState::Running | WorkerState::Queued) {
                                worker.state = WorkerState::Stopped;
                                worker.why.get_or_insert_with(|| "Silt's daemon stopped".into());
                                worker.ended_ms.get_or_insert(run.started_ms);
                            }
                        }
                    }
                    runs.push(run);
                }
            }
        }
        runs.sort_by_key(|run| run.started_ms);
        let mut state = Self { runs, threads: Self::threads_on_disk(data_dir), ..Self::default() };
        for run in &state.runs {
            for worker in &run.workers {
                if let Some(tid) = worker.thread.as_deref().and_then(|s| s.parse::<ThreadId>().ok()) {
                    state.worker_threads.insert(tid, (run.id.clone(), worker.id.clone()));
                    let role = if worker.isolation.is_web() { ResearchRole::WebWorker } else { ResearchRole::LocalWorker };
                    state.threads.isolated.entry(tid).or_insert((run.id.clone(), role));
                }
            }
        }
        state
    }

    fn threads_on_disk(data_dir: &Path) -> ThreadRoles {
        std::fs::read(data_dir.join(RESEARCH_DIR).join(THREADS_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<ThreadRoles>(&bytes).ok())
            .unwrap_or_default()
    }

    fn save_threads(&self, data_dir: &Path) {
        let dir = data_dir.join(RESEARCH_DIR);
        let saved = std::fs::create_dir_all(&dir)
            .and_then(|()| serde_json::to_vec_pretty(&self.threads).map_err(std::io::Error::other))
            .map_err(CoreError::from)
            .and_then(|bytes| crate::design::write_atomically(&dir.join(THREADS_FILE), &bytes));
        if let Err(error) = saved {
            warn!(%error, "saving which threads have deep research failed");
        }
    }

    /// What Deep Research is to `thread`.
    pub(crate) fn role(&self, thread: ThreadId) -> ResearchRole {
        match self.threads.isolated.get(&thread) {
            Some((_, role)) => *role,
            None if self.threads.enabled.contains(&thread) => ResearchRole::On,
            None => ResearchRole::Off,
        }
    }

    /// Whether any thread is one of a run's own, so requests need checking.
    pub(crate) fn any_isolated(&self) -> bool {
        !self.threads.isolated.is_empty()
    }

    fn enable(&mut self, data_dir: &Path, thread: ThreadId) {
        if self.threads.enabled.insert(thread) {
            self.save_threads(data_dir);
        }
    }

    fn isolate(&mut self, data_dir: &Path, thread: ThreadId, run_id: &str, role: ResearchRole) {
        self.threads.isolated.insert(thread, (run_id.to_owned(), role));
        self.save_threads(data_dir);
    }

    fn save_run(&self, data_dir: &Path, id: &str) {
        let Some(run) = self.runs.iter().find(|r| r.id == id) else {
            return;
        };
        let dir = data_dir.join(RESEARCH_DIR);
        if let Err(error) = std::fs::create_dir_all(&dir) {
            warn!(%error, "creating research state folder failed");
            return;
        }
        let path = dir.join(format!("{id}.json"));
        match serde_json::to_vec_pretty(run) {
            Ok(bytes) => {
                if let Err(error) = crate::design::write_atomically(&path, &bytes) {
                    warn!(%error, run = %id, "saving research run failed");
                }
            }
            Err(error) => warn!(%error, run = %id, "serializing research run failed"),
        }
    }

    pub(crate) fn views(&self) -> Vec<ResearchRunView> {
        self.runs.clone()
    }

    pub(crate) fn get(&self, id: &str) -> Option<&ResearchRunView> {
        self.runs.iter().find(|r| r.id == id)
    }

    fn get_mut(&mut self, id: &str) -> Option<&mut ResearchRunView> {
        self.runs.iter_mut().find(|r| r.id == id)
    }

    fn notify(&self, id: &str) {
        if let Some(run) = self.get(id)
            && let Some(tx) = self.internal.get(id).and_then(|i| i.changes.as_ref())
        {
            tx.send_replace(run.clone());
        }
    }

    /// True if `thread` is a forked research worker/stage thread that must start
    /// with a clean isolated context window (no parent conversation primer).
    pub(crate) fn is_isolated_thread(&self, thread: ThreadId) -> bool {
        self.role(thread).isolated() || self.unprimed.contains(&thread)
    }

    /// For a run's own thread, the one plugin it may call: a web worker its
    /// run's search plugin, if any, and the rest none. `None` for every
    /// other thread, which the workspace's rules alone decide.
    pub(crate) fn plugin_restriction(&self, thread: ThreadId) -> Option<Option<&str>> {
        let (run_id, role) = self.threads.isolated.get(&thread)?;
        let search = self.internal.get(run_id).and_then(|internal| internal.search_plugin.as_deref());
        Some(if *role == ResearchRole::WebWorker { search } else { None })
    }

    /// The latest run started in `thread`, for following it from there.
    fn latest_run_in(&self, thread: ThreadId) -> Option<&ResearchRunView> {
        let tid = thread.to_string();
        self.runs.iter().rev().find(|run| run.thread == tid)
    }

    /// The run and worker of `thread` while that worker may use the ledger:
    /// a worker of a run still investigating, whose turn is going.
    fn working_worker(&self, thread: ThreadId) -> Result<(String, String, WorkerIsolation), CoreError> {
        let not_now = || CoreError::Invalid("only a running deep research worker uses the Source Ledger".into());
        let (run_id, worker_id) = self.worker_threads.get(&thread).ok_or_else(not_now)?;
        let run = self.get(run_id).filter(|run| run.stage == ResearchStage::Investigating).ok_or_else(not_now)?;
        let worker = run.workers.iter().find(|w| &w.id == worker_id && w.state == WorkerState::Running).ok_or_else(not_now)?;
        Ok((run_id.clone(), worker_id.clone(), worker.isolation))
    }
}

struct ResearchRules {
    workspace_agents: Option<std::collections::BTreeSet<AgentKey>>,
    local_only: bool,
    research_agents: Option<std::collections::BTreeSet<AgentKey>>,
}

impl ResearchRules {
    fn from(policy: &Policy) -> Self {
        Self {
            workspace_agents: policy.agents.clone(),
            local_only: policy.local_only,
            research_agents: policy.research.agents.clone(),
        }
    }

    fn allows_agent(&self, id: &str, automated: bool) -> bool {
        let key = agent_key(id);
        if self.local_only && !matches!(key.as_str(), "local" | "claude") {
            return false;
        }
        if !self.workspace_agents.as_ref().is_none_or(|allowed| allowed.contains(&key)) {
            return false;
        }
        if automated && !self.research_agents.as_ref().is_none_or(|allowed| allowed.contains(&key)) {
            return false;
        }
        true
    }
}

/// What Deep Research is to `thread`, as this machine last kept it: for
/// Silt's MCP server when no daemon answers, as capture goes on without one
/// (ADR 0018). A run's isolated thread stays isolated either way.
pub fn role_on_disk(data_dir: &Path, thread: ThreadId) -> ResearchRole {
    ResearchState { threads: ResearchState::threads_on_disk(data_dir), ..ResearchState::default() }.role(thread)
}

/// The reach of a run's isolated thread: its network as its part and the
/// workspace's rules allow, and none of the machine the person handed others:
/// no folders, ports, address ranges, devices, GPU, Docker or ssh-agent.
pub(crate) fn isolated_reach(reach: silt_workspace::Reach) -> silt_workspace::Reach {
    silt_workspace::Reach {
        devices: silt_workspace::Devices::None,
        device_nodes: Vec::new(),
        ranges: Vec::new(),
        ports: Vec::new(),
        paths: BTreeMap::new(),
        gpu: false,
        docker: false,
        ssh_agent: false,
        ..reach
    }
}

/// What a run's isolated thread may ask of the daemon: its hooks' capture,
/// its one plugin, what it is, and the ledger's tools, which check its part.
pub(crate) fn isolated_may(request: &crate::protocol::Request) -> bool {
    use crate::protocol::Request;
    matches!(
        request,
        Request::Hook { .. }
            | Request::PluginTools
            | Request::PluginCall { .. }
            | Request::PluginWait { .. }
            | Request::ResearchRole { .. }
            | Request::ResearchFetch { .. }
            | Request::ResearchReadSource { .. }
            | Request::ResearchNote { .. }
    )
}

fn find_agent<'a>(agents: &'a [AgentChoice], wanted: &str) -> Option<&'a AgentChoice> {
    let lower = wanted.trim().to_ascii_lowercase();
    let key = agent_key(&lower);
    agents
        .iter()
        .find(|a| a.id.to_ascii_lowercase() == lower)
        .or_else(|| agents.iter().find(|a| agent_key(&a.id) == key || a.name.to_ascii_lowercase() == lower))
}

fn model_setting_pair(agent: &AgentChoice, model: Option<&str>) -> Vec<(String, String)> {
    let Some(wanted) = model.map(str::trim).filter(|m| !m.is_empty()) else {
        return Vec::new();
    };
    let setting: Option<&AgentSetting> =
        agent.settings.iter().find(|s| s.category.as_deref() == Some("model") || s.id == "model");
    if let Some(setting) = setting {
        let lower = wanted.to_ascii_lowercase();
        if let Some(choice) =
            setting.choices.iter().find(|c| c.id.to_ascii_lowercase() == lower || c.name.to_ascii_lowercase() == lower)
        {
            return vec![(setting.id.clone(), choice.id.clone())];
        }
        return vec![(setting.id.clone(), wanted.to_owned())];
    }
    vec![("model".into(), wanted.to_owned())]
}

fn short_title(question: &str) -> String {
    let line = question.lines().find(|l| !l.trim().is_empty()).unwrap_or("Deep research").trim();
    let mut out: String = line.chars().take(76).collect();
    if line.chars().count() > 76 {
        out.push('…');
    }
    out
}

fn judge_pick(judge: &Judge) -> (Option<String>, Option<String>) {
    match judge {
        Judge::Thread => (None, None),
        Judge::Agent { agent, model } => (Some(agent.clone()), model.clone()),
    }
}

struct PickedAgent {
    id: String,
    name: String,
    model: Option<String>,
}

struct PickedAgents {
    lead: PickedAgent,
    worker: PickedAgent,
    verifier: Option<PickedAgent>,
}

fn pick_agents(
    workspace: &Workspace,
    policy: &Policy,
    input: &ResearchStartInput,
    available: &[AgentChoice],
) -> Result<PickedAgents, CoreError> {
    let rules = ResearchRules::from(policy);
    let eligible_any: Vec<&AgentChoice> = available.iter().filter(|a| rules.allows_agent(&a.id, false)).collect();
    let eligible_auto: Vec<&AgentChoice> = available.iter().filter(|a| rules.allows_agent(&a.id, true)).collect();
    if eligible_any.is_empty() {
        return Err(CoreError::Invalid("no allowed ACP agent is installed on this machine to run deep research".into()));
    }

    // Lead (Planner & Writer)
    let (def_lead_id, def_lead_model) = workspace.defaults.research.lead.as_ref().map_or((None, None), judge_pick);
    let lead_wanted = input.lead_agent.as_deref().or(def_lead_id.as_deref()).or(workspace.defaults.agent.as_deref());
    let lead = lead_wanted
        .and_then(|w| find_agent(available, w))
        .filter(|a| rules.allows_agent(&a.id, false))
        .or_else(|| eligible_auto.first().copied())
        .or_else(|| eligible_any.first().copied())
        .ok_or_else(|| CoreError::Invalid("no allowed lead agent is available".into()))?;
    let lead_model = input.lead_model.clone().or(def_lead_model);

    // Worker (governed uniformly by workspace & research agent rules, ADR 0157)
    let (def_worker_id, def_worker_model) = workspace.defaults.research.worker.as_ref().map_or((None, None), judge_pick);
    let worker_wanted = input.worker_agent.as_deref().or(def_worker_id.as_deref());
    if let Some(wanted) = worker_wanted
        && let Some(found) = find_agent(available, wanted)
        && !rules.allows_agent(&found.id, true)
    {
        return Err(CoreError::Invalid(format!("{} isn't allowed for research workers here", found.name)));
    }
    let worker = worker_wanted
        .and_then(|w| find_agent(available, w))
        .filter(|a| rules.allows_agent(&a.id, true))
        .or_else(|| eligible_auto.iter().copied().find(|a| a.id == lead.id))
        .or_else(|| eligible_auto.first().copied())
        .ok_or_else(|| CoreError::Invalid("no allowed worker agent is available for deep research".into()))?;
    let worker_model = input.worker_model.clone().or(def_worker_model);

    // Verifier (prefers distinct model family from Lead, enforces org policy)
    let verifier_judge = policy.research.verifier.as_ref().or(workspace.defaults.research.verifier.as_ref());
    let (def_ver_id, def_ver_model) = verifier_judge.map_or((None, None), judge_pick);
    let verifier_wanted = if policy.research.verifier.is_some() {
        def_ver_id.as_deref()
    } else {
        input.verifier_agent.as_deref().or(def_ver_id.as_deref())
    };
    if let Some(wanted) = verifier_wanted
        && let Some(found) = find_agent(available, wanted)
        && !rules.allows_agent(&found.id, true)
    {
        return Err(CoreError::Invalid(format!("{} isn't allowed for research verifiers here", found.name)));
    }
    let verifier = verifier_wanted
        .and_then(|w| find_agent(available, w))
        .filter(|a| rules.allows_agent(&a.id, true))
        .or_else(|| eligible_auto.iter().copied().find(|a| agent_key(&a.id) != agent_key(&lead.id)))
        .or_else(|| eligible_auto.first().copied())
        .map(|a| {
            let model = if policy.research.verifier.is_some() {
                def_ver_model.clone()
            } else {
                input.verifier_model.clone().or(def_ver_model.clone())
            };
            PickedAgent { id: a.id.clone(), name: a.name.clone(), model }
        });

    Ok(PickedAgents {
        lead: PickedAgent { id: lead.id.clone(), name: lead.name.clone(), model: lead_model },
        worker: PickedAgent { id: worker.id.clone(), name: worker.name.clone(), model: worker_model },
        verifier,
    })
}

/// Up to `limit` characters of `text` from character `offset`: where the
/// window starts, its text, and how many characters `text` has.
fn char_window(text: &str, offset: usize, limit: usize) -> (usize, &str, usize) {
    let total = text.chars().count();
    let start = offset.min(total);
    let byte = |chars: usize| text.char_indices().nth(chars).map_or(text.len(), |(at, _)| at);
    let from = byte(start);
    let to = from + text[from..].char_indices().nth(limit).map_or(text.len() - from, |(at, _)| at);
    (start, &text[from..to], total)
}

fn default_fallback_plan(question: &str, sources: &[SourceScope], effort: Effort) -> ResearchPlan {
    let mut sub_questions = vec![SubQuestion {
        id: "q1".into(),
        question: format!("Core landscape, facts, and primary evidence for: {}", question.trim()),
        sources: sources.to_vec(),
        counter_check: false,
        enabled: true,
        isolation: WorkerIsolation::WebSandboxed,
    }];
    if effort != Effort::Quick {
        sub_questions.push(SubQuestion {
            id: "q2".into(),
            question: format!("Trade-offs, counter-evidence, failure modes, and limitations of: {}", question.trim()),
            sources: sources.to_vec(),
            counter_check: true,
            enabled: true,
            isolation: WorkerIsolation::WebSandboxed,
        });
    }
    ResearchPlan {
        refined_question: question.trim().to_owned(),
        sub_questions,
        notes: Some("Fallback plan generated after scoping turn.".into()),
        related_reports: Vec::new(),
    }
}

impl Core {
    pub(crate) fn research_views(&self) -> Vec<ResearchRunView> {
        self.research.views()
    }

    pub(crate) fn research_status(&self, thread: Option<ThreadId>, id: Option<&str>) -> Result<Value, CoreError> {
        if let Some(id) = id {
            let run = self.research.get(id).ok_or_else(|| CoreError::Invalid(format!("no research run {id}")))?;
            return Ok(serde_json::to_value(run).unwrap_or(Value::Null));
        }
        if let Some(thread) = thread {
            if let Some(run) = self.research.latest_run_in(thread) {
                return Ok(serde_json::to_value(run).unwrap_or(Value::Null));
            }
            return Ok(json!({"runs": []}));
        }
        Ok(serde_json::to_value(self.research.views()).unwrap_or(Value::Null))
    }

    /// Searches previously completed `report` artifacts in the workspace.
    pub(crate) async fn research_search_past(
        &self,
        thread: Option<ThreadId>,
        query: &str,
        limit: u32,
    ) -> Result<Vec<RelatedReport>, CoreError> {
        let workspace_id = thread
            .and_then(|t| self.threads.get(&t))
            .map(|rec| self.family_workspace(rec.family).id)
            .unwrap_or_else(|| self.workspaces().default.clone());
        Ok(self.find_related_reports(&workspace_id, query, limit as usize).await)
    }

    async fn find_related_reports(
        &self,
        workspace_id: &silt_workspace::WorkspaceId,
        query: &str,
        limit: usize,
    ) -> Vec<RelatedReport> {
        let tokens: Vec<String> =
            query.split(|c: char| !c.is_alphanumeric()).map(str::to_ascii_lowercase).filter(|w| w.len() >= 3).collect();
        let mut found = Vec::new();
        for (&tid, rec) in &self.threads {
            if self.deleted.contains(&tid) || &self.family_workspace(rec.family).id != workspace_id {
                continue;
            }
            let entries = self.history_entries(tid);
            let mut latest_by_id: HashMap<String, (silt_proto::view::ArtifactView, i64)> = HashMap::new();
            for (_, entry) in entries.iter() {
                if let Some(art) = &entry.artifact
                    && art.kind == "report"
                {
                    let replace = latest_by_id.get(&art.id).is_none_or(|(prev, _)| art.version > prev.version);
                    if replace {
                        latest_by_id.insert(art.id.clone(), (art.clone(), entry.time_ms));
                    }
                }
            }
            for (art, ts) in latest_by_id.into_values() {
                let hay = format!("{} {}", art.title, art.description.as_deref().unwrap_or("")).to_ascii_lowercase();
                let score = if tokens.is_empty() { 1 } else { tokens.iter().filter(|t| hay.contains(t.as_str())).count() };
                if score == 0 {
                    continue;
                }
                let (mut verified_claims, mut total_claims) = (0u32, 0u32);
                if let Ok(hash) = art.blob.parse::<BlobHash>()
                    && let Ok(bytes) = self.store.blobs().get(hash).await
                    && let Ok(doc) = serde_json::from_slice::<ReportDocument>(&bytes)
                {
                    total_claims = doc.claims.len() as u32;
                    verified_claims =
                        doc.claims.iter().filter(|c| c.verdict == silt_research::ClaimVerdict::Verified).count() as u32;
                }
                found.push((
                    score,
                    RelatedReport {
                        thread: tid.to_string(),
                        artifact_id: art.id,
                        title: art.title,
                        verified_claims,
                        total_claims,
                        created_ms: ts,
                    },
                ));
            }
        }
        found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.created_ms.cmp(&a.1.created_ms)));
        found.into_iter().take(limit.max(1)).map(|(_, item)| item).collect()
    }

    /// Starts a new Deep Research run (from the UI composer `+` menu, CLI, or MCP `silt_research`).
    pub(crate) async fn research_start(
        &mut self,
        input: ResearchStartInput,
        caller: Option<ThreadId>,
    ) -> Result<ResearchRunView, CoreError> {
        let question = input.question.trim().to_owned();
        if question.is_empty() {
            return Err(CoreError::Invalid("enter a research question first".into()));
        }
        if question.chars().count() > QUESTION_CHARS {
            return Err(CoreError::Invalid(format!("the research question exceeds {QUESTION_CHARS} characters")));
        }

        let clone_path = input.clone.as_deref().map(PathBuf::from);
        let thread_ref = input.thread.clone().or_else(|| caller.map(|t| t.to_string()));
        let workspace = self.start_workspace(thread_ref.as_deref(), clone_path.as_deref(), input.workspace.as_deref())?;
        let policy = self.effective_policy(&workspace);
        if let Some(caller) = caller {
            if self.research.role(caller) != ResearchRole::On {
                return Err(CoreError::Invalid(
                    "Deep Research isn't on in this thread; the person adds it from the composer's + menu".into(),
                ));
            }
            if policy.research.mcp_allowed == Some(false) {
                return Err(CoreError::Invalid("this workspace's rules don't allow agents to start deep research".into()));
            }
        }

        let offline = crate::network::allowed(&self.data_dir).offline || policy.local_only;
        let sandbox_available = crate::sandbox::unavailable(policy.backend.unwrap_or_default()).is_none();
        // A run an agent starts never leaves the sandbox: only the person may choose that.
        let sandbox_required_by_policy =
            policy.research.sandbox_web_workers == Some(true) || policy.silt_sandbox || caller.is_some();
        let max_parallel = input
            .max_parallel
            .or(workspace.defaults.research.max_parallel)
            .unwrap_or_else(|| input.effort.default_max_parallel())
            .min(policy.research.max_parallel())
            .max(1);
        let search_plugin = policy.research.search_plugin.clone().or_else(|| workspace.defaults.research.search_plugin.clone());

        let available = self.acp_agents().agents;
        let PickedAgents { lead, worker, verifier } = pick_agents(&workspace, &policy, &input, &available)?;
        let (lead_id, lead_name, lead_model) = (lead.id, lead.name, lead.model);
        let (worker_id, worker_name, worker_model) = (worker.id, worker.name, worker.model);

        // Determine or create the parent thread where the report artifact will live.
        let parent_thread = if let Some(ref selector) = thread_ref {
            self.find_thread(selector)?
        } else if input.chat || clone_path.is_none() {
            let folder = crate::chats::new_folder_in(&self.data_dir, &question, Some(workspace.id.as_str()))?;
            let created = self.create_thread(&folder, false, false, None).await?;
            let family = self.threads[&created.thread].family;
            self.append_conv(family, created.thread, silt_log::Author::User, silt_log::ConvOp::Title(short_title(&question)))
                .await?;
            created.thread
        } else {
            let clone = clone_path.as_deref().expect("checked");
            let created = self.create_thread(clone, input.worktree, false, input.branch.as_deref()).await?;
            if let Some(commit) = created.head {
                self.record_bundle(created.family, created.thread, &created.repo, commit, &[]).await?;
            }
            let family = self.threads[&created.thread].family;
            self.append_conv(family, created.thread, silt_log::Author::User, silt_log::ConvOp::Title(short_title(&question)))
                .await?;
            created.thread
        };

        let has_repo = !self.is_chat(parent_thread) && !self.threads[&parent_thread].repo_root.as_os_str().is_empty();
        let mut sources_enabled = if input.sources.is_empty() {
            let mut defaults = Vec::new();
            if !offline {
                defaults.push(SourceScope::Web);
            }
            if has_repo {
                defaults.push(SourceScope::Repo);
            }
            defaults.push(SourceScope::Attachments);
            defaults.push(SourceScope::PastReports);
            defaults
        } else {
            input.sources.clone()
        };
        if offline {
            sources_enabled.retain(|s| *s != SourceScope::Web);
        }
        if !has_repo {
            sources_enabled.retain(|s| *s != SourceScope::Repo);
        }
        if sources_enabled.is_empty() {
            sources_enabled.push(if has_repo { SourceScope::Repo } else { SourceScope::Attachments });
        }

        let related = if sources_enabled.contains(&SourceScope::PastReports) {
            self.find_related_reports(&workspace.id, &question, 5).await
        } else {
            Vec::new()
        };

        let id = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
        let view = ResearchRunView {
            id: id.clone(),
            thread: parent_thread.to_string(),
            workspace: workspace.id.to_string(),
            question: question.clone(),
            title: short_title(&question),
            effort: input.effort,
            sources_enabled: sources_enabled.clone(),
            review_plan: input.review_plan,
            max_parallel,
            stage: ResearchStage::Scoping,
            lead_agent: lead_id.clone(),
            lead_agent_name: lead_name,
            lead_model: lead_model.clone(),
            worker_agent: worker_id,
            worker_agent_name: worker_name,
            worker_model,
            verifier_agent: verifier.as_ref().map(|v| v.id.clone()),
            verifier_agent_name: verifier.as_ref().map(|v| v.name.clone()),
            verifier_model: verifier.as_ref().and_then(|v| v.model.clone()),
            unisolated_web: false,
            started_by_agent: caller.is_some(),
            sandbox_required: sandbox_required_by_policy,
            sandbox_available,
            offline,
            plan: (!related.is_empty()).then(|| ResearchPlan {
                refined_question: question.clone(),
                sub_questions: Vec::new(),
                notes: None,
                related_reports: related.clone(),
            }),
            workers: Vec::new(),
            sources: Vec::new(),
            notes: Vec::new(),
            steers: Vec::new(),
            report_artifact_id: None,
            report_version: None,
            verification: None,
            error: None,
            sandbox_blocked: false,
            started_ms: now_ms(),
            ended_ms: None,
        };

        // Starting a run is how the person adds Deep Research to a thread.
        if caller.is_none() {
            self.research.enable(&self.data_dir, parent_thread);
        }
        let (tx, _) = watch::channel(view.clone());
        self.research.runs.push(view.clone());
        self.research.internal.insert(
            id.clone(),
            RunInternal {
                lead_thread: None,
                critic_thread: None,
                pending_tasks: Vec::new(),
                draft_report: None,
                search_plugin,
                sandbox_required_by_policy,
                has_repo,
                changes: Some(Arc::new(tx)),
            },
        );
        self.research.save_run(&self.data_dir, &id);
        self.announce(BusEvent::Research);
        self.announce(BusEvent::Threads);

        let prompt = planner_prompt(&question, input.effort, &sources_enabled, has_repo, &related, None);
        if let Err(error) =
            self.start_stage_turn(&id, parent_thread, StageRole::Planner, &lead_id, lead_model.as_deref(), prompt).await
        {
            self.fail_research(&id, format!("Could not start planning agent: {error}"));
            return Err(error);
        }

        Ok(self.research.get(&id).cloned().unwrap_or(view))
    }

    /// MCP `silt_research` handler: starts a run (skipping interactive plan gate
    /// since an agent invoked it) and optionally waits up to 50s for completion.
    pub(crate) async fn research_mcp_start(
        &mut self,
        caller: ThreadId,
        question: String,
        effort: Effort,
        sources: Vec<SourceScope>,
        wait: bool,
        reply: oneshot::Sender<Response>,
    ) {
        let input = ResearchStartInput {
            question,
            effort,
            sources,
            review_plan: false,
            thread: Some(caller.to_string()),
            ..ResearchStartInput::default()
        };
        let run = match self.research_start(input, Some(caller)).await {
            Ok(run) => run,
            Err(error) => {
                let _ = reply.send(to_response::<()>(Err(error)));
                return;
            }
        };
        if !wait {
            let _ = reply.send(Response::ok(run));
            return;
        }
        let Some(rx) = self.research.internal.get(&run.id).and_then(|i| i.changes.as_ref()).map(|tx| tx.subscribe()) else {
            let _ = reply.send(Response::ok(run));
            return;
        };
        tokio::spawn(async move {
            let mut rx = rx;
            let finished = async {
                while !rx.borrow_and_update().stage.is_terminal() {
                    if rx.changed().await.is_err() {
                        break;
                    }
                }
            };
            let _ = tokio::time::timeout(MCP_WAIT, finished).await;
            let latest = rx.borrow().clone();
            let _ = reply.send(Response::ok(latest));
        });
    }

    /// Launches a Planner, Writer, or Critic ACP turn. The planner works from
    /// the question alone, so it runs in the parent thread when that agent is
    /// idle, else in a fork that starts without the parent's conversation. The
    /// writer and critic read what workers brought back from the web: each
    /// runs in an isolated fork of its own, offline in Silt's sandbox (ADR 0164).
    async fn start_stage_turn(
        &mut self,
        run_id: &str,
        parent_thread: ThreadId,
        role: StageRole,
        agent_id: &str,
        model: Option<&str>,
        prompt: String,
    ) -> Result<ThreadId, CoreError> {
        let available = self.acp_agents().agents;
        let agent = find_agent(&available, agent_id)
            .ok_or_else(|| CoreError::Invalid(format!("agent {agent_id} is not available")))?
            .clone();
        let settings = model_setting_pair(&agent, model);
        let isolated = role != StageRole::Planner;
        let sandbox = if isolated { self.stage_sandbox(run_id)? } else { None };

        let use_parent = !isolated && !self.acp.get(&parent_thread).is_some_and(|r| r.working());
        let target_thread = if use_parent {
            parent_thread
        } else {
            let child = self.fork_thread_at(parent_thread, None, None).await?;
            let family = self.threads[&child].family;
            let label = match role {
                StageRole::Planner => "Research planner",
                StageRole::Writer => "Research synthesizer",
                StageRole::Critic => "Research verifier",
            };
            self.append_conv(family, child, silt_log::Author::User, silt_log::ConvOp::Title(label.into())).await?;
            self.register_thread_now(child).await?;
            self.take_lease(child).await?;
            let scratch = self.data_dir.join(RESEARCH_DIR).join(run_id).join(format!("stage-{role:?}").to_lowercase());
            std::fs::create_dir_all(&scratch)?;
            let record = self.bind_checkout(child, &scratch, false).await?;
            self.start_checkout(record, BTreeMap::new())?;
            if isolated {
                self.research.isolate(&self.data_dir, child, run_id, ResearchRole::Stage);
            } else {
                self.research.unprimed.insert(child);
            }
            child
        };

        self.research.stage_threads.insert(target_thread, (run_id.to_owned(), role));
        if let Some(internal) = self.research.internal.get_mut(run_id) {
            match role {
                StageRole::Planner | StageRole::Writer => internal.lead_thread = Some(target_thread),
                StageRole::Critic => internal.critic_thread = Some(target_thread),
            }
        }

        // Send prompt if ACP is already running and idle on target_thread; otherwise start ACP.
        let running_idle = self.acp.get(&target_thread).is_some_and(|r| !r.working())
            && self.agent_state(target_thread) == Some(silt_proto::AgentState::Idle);
        if running_idle {
            self.send_prompt(target_thread, "Silt", &prompt, crate::acp::Given::default()).await?;
        } else {
            let options =
                StartOptions { settings, preset: Some(Preset::Plan), sandbox, prompt: Some(prompt), ..StartOptions::default() };
            self.acp_start(Some(&target_thread.to_string()), None, &agent.id, options).await?;
            self.first_from(target_thread, "Silt Deep Research".into());
        }
        Ok(target_thread)
    }

    /// The sandbox a run's writer or critic starts in: Silt's, offline. Where
    /// there is none, they run outside it only when nothing they read came
    /// from the web, or the person allowed this run outside the sandbox.
    fn stage_sandbox(&self, run_id: &str) -> Result<Option<SandboxChoice>, CoreError> {
        let run = self.research.get(run_id).ok_or_else(|| CoreError::Invalid(format!("no research run {run_id}")))?;
        if run.sandbox_available {
            return Ok(Some(SandboxChoice { on: true, network: Network::None, ..SandboxChoice::default() }));
        }
        if run.unisolated_web || !run.workers.iter().any(|worker| worker.isolation.is_web()) {
            return Ok(None);
        }
        Err(CoreError::Invalid(IsolationError::SandboxRequiredForWeb.to_string()))
    }

    /// Approves a drafted plan (with optional edits/effort/max_parallel overrides)
    /// and dispatches strictly isolated parallel ACP workers.
    pub(crate) async fn research_approve(&mut self, id: &str, input: ResearchApproveInput) -> Result<ResearchRunView, CoreError> {
        let run = self.research.get(id).cloned().ok_or_else(|| CoreError::Invalid(format!("no research run {id}")))?;
        if !matches!(run.stage, ResearchStage::AwaitingPlan | ResearchStage::Failed) && !run.sandbox_blocked {
            return Err(CoreError::Invalid("this research run isn't waiting for plan approval".into()));
        }
        let parent = self.find_thread(&run.thread)?;
        let workspace = self.start_workspace(Some(&run.thread), None, None)?;
        let policy = self.effective_policy(&workspace);
        let max_cap = policy.research.max_parallel();

        let effort = input.effort.unwrap_or(run.effort);
        let max_parallel = input.max_parallel.unwrap_or(run.max_parallel).min(max_cap).max(1);
        let sub_questions = input
            .sub_questions
            .or_else(|| run.plan.as_ref().map(|p| p.sub_questions.clone()))
            .unwrap_or_else(|| default_fallback_plan(&run.question, &run.sources_enabled, effort).sub_questions);

        let (has_repo, sandbox_required_by_policy) = self
            .research
            .internal
            .get(id)
            .map(|i| (i.has_repo, i.sandbox_required_by_policy))
            .unwrap_or((!self.is_chat(parent), policy.research.sandbox_web_workers == Some(true) || policy.silt_sandbox));

        let iso_input = IsolationInput {
            sandbox_available: run.sandbox_available,
            sandbox_required_by_policy: sandbox_required_by_policy || run.started_by_agent,
            allow_unisolated_web: input.allow_unisolated_web,
            local_only: policy.local_only || input.local_only_fallback,
            offline: run.offline,
            has_repo,
        };
        let tasks = match partition_sub_questions(&sub_questions, iso_input) {
            Ok(tasks) => tasks,
            Err(error @ (IsolationError::SandboxRequiredForWeb | IsolationError::SandboxRequiredByPolicy)) => {
                if let Some(r) = self.research.get_mut(id) {
                    r.sandbox_blocked = true;
                    r.error = Some(error.to_string());
                }
                self.research.save_run(&self.data_dir, id);
                self.research.notify(id);
                self.announce(BusEvent::Research);
                return Err(CoreError::Invalid(error.to_string()));
            }
            Err(err) => return Err(CoreError::Invalid(err.to_string())),
        };
        let unisolated_web = tasks.iter().any(|task| task.isolation == WorkerIsolation::WebUnsandboxed);

        let workers: Vec<WorkerView> = tasks
            .iter()
            .map(|task| WorkerView {
                id: task.id.clone(),
                sub_question_id: task.sub_question_id.clone(),
                question: task.question.clone(),
                thread: None,
                agent: run.worker_agent.clone(),
                agent_name: run.worker_agent_name.clone(),
                model: run.worker_model.clone(),
                isolation: task.isolation,
                counter_check: task.counter_check,
                state: WorkerState::Queued,
                sources_count: 0,
                blocked_count: 0,
                brief: None,
                why: None,
                started_ms: None,
                ended_ms: None,
            })
            .collect();

        if let Some(r) = self.research.get_mut(id) {
            r.effort = effort;
            r.max_parallel = max_parallel;
            r.unisolated_web = unisolated_web;
            r.sandbox_blocked = false;
            r.error = None;
            r.stage = ResearchStage::Investigating;
            if let Some(plan) = &mut r.plan {
                plan.sub_questions = sub_questions;
            }
            r.workers = workers;
        }
        self.research.internal.entry(id.to_owned()).or_default().pending_tasks = tasks;
        self.research.save_run(&self.data_dir, id);
        self.research.notify(id);
        self.announce(BusEvent::Research);

        self.dispatch_research_workers(id).await;
        Ok(self.research.get(id).cloned().expect("run exists"))
    }

    async fn dispatch_research_workers(&mut self, run_id: &str) {
        loop {
            let Some(run) = self.research.get(run_id).cloned() else {
                return;
            };
            if run.stage != ResearchStage::Investigating {
                return;
            }
            let running = run.workers.iter().filter(|w| w.state == WorkerState::Running).count();
            if running >= usize::from(run.max_parallel.max(1)) {
                return;
            }
            let Some(next_worker) = run.workers.iter().find(|w| w.state == WorkerState::Queued).cloned() else {
                return;
            };
            let task = self
                .research
                .internal
                .get(run_id)
                .and_then(|i| i.pending_tasks.iter().find(|t| t.id == next_worker.id).cloned())
                .unwrap_or(PartitionedTask {
                    id: next_worker.id.clone(),
                    sub_question_id: next_worker.sub_question_id.clone(),
                    question: next_worker.question.clone(),
                    sources: if next_worker.isolation.is_web() { vec![SourceScope::Web] } else { vec![SourceScope::Repo] },
                    isolation: next_worker.isolation,
                    counter_check: next_worker.counter_check,
                });

            if let Err(error) = self.spawn_one_worker(run_id, &run, &next_worker, &task).await {
                if let Some(r) = self.research.get_mut(run_id)
                    && let Some(w) = r.workers.iter_mut().find(|w| w.id == next_worker.id)
                {
                    w.state = WorkerState::Failed;
                    w.why = Some(error.to_string());
                    w.ended_ms = Some(now_ms());
                }
                self.research.save_run(&self.data_dir, run_id);
                self.research.notify(run_id);
                self.announce(BusEvent::Research);
            }
        }
    }

    async fn spawn_one_worker(
        &mut self,
        run_id: &str,
        run: &ResearchRunView,
        worker: &WorkerView,
        task: &PartitionedTask,
    ) -> Result<(), CoreError> {
        let parent = self.find_thread(&run.thread)?;
        let available = self.acp_agents().agents;
        let agent = find_agent(&available, &worker.agent)
            .ok_or_else(|| CoreError::Invalid(format!("worker agent {} isn't available", worker.agent)))?
            .clone();
        let settings = model_setting_pair(&agent, worker.model.as_deref());

        let child = self.fork_thread_at(parent, None, None).await?;
        let family = self.threads[&child].family;
        self.append_conv(
            family,
            child,
            silt_log::Author::User,
            silt_log::ConvOp::Title(format!("Research: {}", short_title(&worker.question))),
        )
        .await?;
        self.register_thread_now(child).await?;
        self.take_lease(child).await?;

        let search_plugin = self.research.internal.get(run_id).and_then(|i| i.search_plugin.clone());

        // CaMeL-inspired isolation boundary (ADR 0164):
        // - Public web workers get an empty scratch folder in Silt's sandbox, with the
        //   web but none of the workspace: no repository, folders, devices, credentials,
        //   memory or private plugins, and of Silt only the ledger's tools.
        // - Local/repo workers read the parent checkout under `Preset::Plan`, offline
        //   in the sandbox, and never see what came from the web.
        let role = if worker.isolation.is_web() { ResearchRole::WebWorker } else { ResearchRole::LocalWorker };
        let sandbox = match worker.isolation {
            WorkerIsolation::WebSandboxed | WorkerIsolation::WebUnsandboxed => {
                let scratch = self.data_dir.join(RESEARCH_DIR).join(run_id).join(format!("web-{}", worker.id));
                std::fs::create_dir_all(&scratch)?;
                let record = self.bind_checkout(child, &scratch, false).await?;
                self.start_checkout(record, BTreeMap::new())?;
                if worker.isolation == WorkerIsolation::WebSandboxed {
                    Some(SandboxChoice { on: true, network: Network::Full, ..SandboxChoice::default() })
                } else if run.unisolated_web {
                    None
                } else {
                    return Err(CoreError::Invalid(IsolationError::SandboxRequiredForWeb.to_string()));
                }
            }
            WorkerIsolation::LocalOffline => {
                let parent_checkout = self
                    .acp
                    .get(&parent)
                    .map(|r| r.checkout.clone())
                    .or_else(|| self.checkouts.values().find(|c| c.record.thread == parent).map(|c| c.record.path.clone()))
                    .unwrap_or_else(|| self.threads[&parent].repo_root.clone());
                let record = self.bind_checkout(child, &parent_checkout, false).await?;
                self.start_checkout(record, BTreeMap::new())?;
                run.sandbox_available.then(|| SandboxChoice { on: true, network: Network::None, ..SandboxChoice::default() })
            }
        };

        self.research.isolate(&self.data_dir, child, run_id, role);
        self.research.worker_threads.insert(child, (run_id.to_owned(), worker.id.clone()));

        if let Some(r) = self.research.get_mut(run_id)
            && let Some(w) = r.workers.iter_mut().find(|w| w.id == worker.id)
        {
            w.thread = Some(child.to_string());
            w.state = WorkerState::Running;
            w.why = None;
            w.started_ms = Some(now_ms());
            w.ended_ms = None;
        }
        self.research.save_run(&self.data_dir, run_id);
        self.research.notify(run_id);
        self.announce(BusEvent::Research);
        self.announce(BusEvent::Threads);

        let refined = run.plan.as_ref().map_or(run.question.as_str(), |p| p.refined_question.as_str());
        let mut prompt =
            worker_prompt(run_id, &worker.id, refined, &task.question, task.isolation, task.counter_check, &run.steers);
        if let Some(plugin) = search_plugin.as_deref()
            && task.isolation.is_web()
        {
            prompt.push_str(&format!("\nPreferred public search plugin: `{plugin}`.\n"));
        }

        let options =
            StartOptions { settings, preset: Some(Preset::Plan), sandbox, prompt: Some(prompt), ..StartOptions::default() };
        self.acp_start(Some(&child.to_string()), None, &agent.id, options).await?;
        self.first_from(child, format!("Silt Research ({})", worker.id));
        Ok(())
    }

    /// Revises a plan while `AwaitingPlan` using the user's feedback note.
    pub(crate) async fn research_revise(&mut self, id: &str, note: String) -> Result<ResearchRunView, CoreError> {
        let note = note.trim().to_owned();
        if note.is_empty() {
            return Err(CoreError::Invalid("enter revision instructions".into()));
        }
        let run = self.research.get(id).cloned().ok_or_else(|| CoreError::Invalid(format!("no research run {id}")))?;
        if run.stage != ResearchStage::AwaitingPlan {
            return Err(CoreError::Invalid("only a plan awaiting approval can be revised".into()));
        }
        let parent = self.find_thread(&run.thread)?;
        let current_plan = serde_json::to_string_pretty(&run.plan).unwrap_or_default();
        let prompt = format!(
            "Revise the deep research plan below according to the user's feedback, returning ONLY the updated JSON ResearchPlan.\n\nCurrent plan:\n```json\n{current_plan}\n```\n\nUser feedback: {note}"
        );
        if let Some(r) = self.research.get_mut(id) {
            r.stage = ResearchStage::Scoping;
            r.error = None;
        }
        self.research.save_run(&self.data_dir, id);
        self.research.notify(id);
        self.announce(BusEvent::Research);

        self.start_stage_turn(id, parent, StageRole::Planner, &run.lead_agent, run.lead_model.as_deref(), prompt).await?;
        Ok(self.research.get(id).cloned().expect("run exists"))
    }

    /// Steers an in-flight investigation with a note from the user.
    pub(crate) async fn research_steer(&mut self, id: &str, note: String) -> Result<ResearchRunView, CoreError> {
        let note = note.trim().to_owned();
        if note.is_empty() {
            return Err(CoreError::Invalid("enter a steering note".into()));
        }
        let run = self.research.get(id).cloned().ok_or_else(|| CoreError::Invalid(format!("no research run {id}")))?;
        if let Some(r) = self.research.get_mut(id) {
            r.steers.push(note.clone());
        }
        for worker in &run.workers {
            if worker.state == WorkerState::Running
                && let Some(tid) = worker.thread.as_deref().and_then(|s| s.parse::<ThreadId>().ok())
                && self.acp.get(&tid).is_some_and(|r| r.working())
            {
                let _ = self.acp_steer(tid, &format!("Steering note from the user: {note}"), crate::acp::Given::default()).await;
            }
        }
        self.research.save_run(&self.data_dir, id);
        self.research.notify(id);
        self.announce(BusEvent::Research);
        Ok(self.research.get(id).cloned().expect("run exists"))
    }

    /// Retries a single failed or stopped worker (optionally with a different agent/model).
    pub(crate) async fn research_retry_worker(
        &mut self,
        id: &str,
        worker_id: &str,
        agent: Option<String>,
        model: Option<String>,
    ) -> Result<ResearchRunView, CoreError> {
        let run = self.research.get(id).cloned().ok_or_else(|| CoreError::Invalid(format!("no research run {id}")))?;
        let workspace = self.start_workspace(Some(&run.thread), None, None)?;
        let policy = self.effective_policy(&workspace);
        let rules = ResearchRules::from(&policy);

        let chosen_agent = if let Some(ref wanted) = agent {
            let available = self.acp_agents().agents;
            let found =
                find_agent(&available, wanted).ok_or_else(|| CoreError::Invalid(format!("agent {wanted} isn't installed")))?;
            if !rules.allows_agent(&found.id, true) {
                return Err(CoreError::Invalid(format!("{} isn't allowed for research workers here", found.name)));
            }
            Some((found.id.clone(), found.name.clone()))
        } else {
            None
        };

        let Some(r) = self.research.get_mut(id) else {
            return Err(CoreError::Invalid(format!("no research run {id}")));
        };
        let Some(worker) = r.workers.iter_mut().find(|w| w.id == worker_id) else {
            return Err(CoreError::Invalid(format!("no worker {worker_id} in run {id}")));
        };
        if let Some((aid, aname)) = chosen_agent {
            worker.agent = aid;
            worker.agent_name = aname;
        }
        if model.is_some() {
            worker.model = model;
        }
        worker.state = WorkerState::Queued;
        worker.why = None;
        worker.ended_ms = None;
        r.stage = ResearchStage::Investigating;
        r.error = None;

        self.research.save_run(&self.data_dir, id);
        self.research.notify(id);
        self.announce(BusEvent::Research);
        self.dispatch_research_workers(id).await;
        Ok(self.research.get(id).cloned().expect("run exists"))
    }

    /// Cancels any still-running workers and proceeds immediately to Synthesis
    /// with the briefs & Source Ledger gathered so far.
    pub(crate) async fn research_synthesize_now(&mut self, id: &str) -> Result<ResearchRunView, CoreError> {
        let run = self.research.get(id).cloned().ok_or_else(|| CoreError::Invalid(format!("no research run {id}")))?;
        for worker in &run.workers {
            if worker.state == WorkerState::Running
                && let Some(tid) = worker.thread.as_deref()
            {
                let _ = self.acp_command(tid, Command::Cancel).await;
            }
        }
        if let Some(r) = self.research.get_mut(id) {
            for w in &mut r.workers {
                if matches!(w.state, WorkerState::Running | WorkerState::Queued) {
                    w.state = WorkerState::Stopped;
                    w.why = Some("skipped to synthesize now".into());
                    w.ended_ms = Some(now_ms());
                }
            }
            r.error = None;
        }
        self.start_synthesis(id).await?;
        Ok(self.research.get(id).cloned().expect("run exists"))
    }

    /// Stops a research run and cancels any active planner/worker/writer/critic turns.
    pub(crate) async fn research_stop(&mut self, id: &str) -> Result<ResearchRunView, CoreError> {
        let run = self.research.get(id).cloned().ok_or_else(|| CoreError::Invalid(format!("no research run {id}")))?;
        for worker in &run.workers {
            if worker.state == WorkerState::Running
                && let Some(tid) = worker.thread.as_deref()
            {
                let _ = self.acp_command(tid, Command::Cancel).await;
            }
        }
        let (lead, critic) =
            self.research.internal.get(id).map_or((None, None), |internal| (internal.lead_thread, internal.critic_thread));
        if let Some(lead) = lead {
            let _ = self.acp_command(&lead.to_string(), Command::Cancel).await;
        }
        if let Some(critic) = critic {
            let _ = self.acp_command(&critic.to_string(), Command::Cancel).await;
        }
        if let Some(r) = self.research.get_mut(id) {
            r.stage = ResearchStage::Stopped;
            r.ended_ms = Some(now_ms());
            for w in &mut r.workers {
                if matches!(w.state, WorkerState::Running | WorkerState::Queued) {
                    w.state = WorkerState::Stopped;
                    w.why = Some("stopped by user".into());
                    w.ended_ms = Some(now_ms());
                }
            }
        }
        self.research.save_run(&self.data_dir, id);
        self.research.notify(id);
        self.announce(BusEvent::Research);
        Ok(self.research.get(id).cloned().expect("run exists"))
    }

    /// Saves a completed report artifact as clean footnoted Markdown in the
    /// project checkout (default `docs/research/<slug>.md`).
    pub(crate) async fn research_save_to_repo(&mut self, id: &str, path: Option<String>) -> Result<Value, CoreError> {
        let run = self.research.get(id).cloned().ok_or_else(|| CoreError::Invalid(format!("no research run {id}")))?;
        let artifact_id = run
            .report_artifact_id
            .as_deref()
            .ok_or_else(|| CoreError::Invalid("this research run has no report artifact yet".into()))?;
        let thread = self.find_thread(&run.thread)?;
        if self.is_chat(thread) {
            return Err(CoreError::Invalid("this run lives in a standalone chat with no repository checkout".into()));
        }
        let checkout = self
            .acp
            .get(&thread)
            .map(|r| r.checkout.clone())
            .or_else(|| self.checkouts.values().find(|c| c.record.thread == thread).map(|c| c.record.path.clone()))
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| CoreError::Invalid("this thread has no local repository checkout".into()))?;

        let entries = self.history_entries(thread);
        let latest = entries
            .iter()
            .filter_map(|(_, e)| e.artifact.as_ref())
            .filter(|a| a.id == artifact_id)
            .max_by_key(|a| a.version)
            .cloned()
            .ok_or_else(|| CoreError::Invalid("report artifact not found in thread history".into()))?;
        let hash: BlobHash = latest.blob.parse().map_err(|_| CoreError::Invalid("invalid report blob hash".into()))?;
        let bytes = self.store.blobs().get(hash).await?;
        let doc: ReportDocument =
            serde_json::from_slice(&bytes).map_err(|e| CoreError::Invalid(format!("invalid report JSON: {e}")))?;

        let rel = path
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("docs/research/{}.md", report_slug(&doc.title)));
        if !silt_checkout::is_writable(&rel) {
            return Err(CoreError::Invalid(format!("{rel:?} isn't a safe relative path inside the repository")));
        }
        let full = checkout.join(&rel);
        if let Some(parent_dir) = full.parent() {
            std::fs::create_dir_all(parent_dir)?;
        }
        let markdown = report_to_markdown(&doc);
        crate::design::write_atomically(&full, markdown.as_bytes())?;
        Ok(json!({"path": rel, "bytes": markdown.len()}))
    }

    // ---- MCP worker tools: fetch / read_source / note ----

    /// Spawns a clean SSRF-safe HTTP fetch off-core and delivers `Event::ResearchFetched` back to `Core`.
    /// Only a public web worker fetches, while its turn in an investigating run goes on:
    /// anyone else would reach the web through the daemon, past their own sandbox.
    pub(crate) fn research_fetch(&self, thread: ThreadId, url: String, reply: oneshot::Sender<Response>) {
        let (run_id, worker_id) = match self.research.working_worker(thread) {
            Ok((run_id, worker_id, isolation)) if isolation.is_web() => (run_id, worker_id),
            Ok(_) => {
                let _ = reply.send(Response::error(
                    "local/repo workers run offline and cannot fetch public web URLs; use local files only",
                ));
                return;
            }
            Err(error) => {
                let _ = reply.send(to_response::<()>(Err(error)));
                return;
            }
        };
        let offline = self.research.get(&run_id).is_none_or(|run| run.offline);
        let events = self.events.clone();
        tokio::spawn(async move {
            let result = crate::fetch::fetch_url(&url, offline).await;
            let _ = events.send(Event::ResearchFetched { run_id, worker_id: Some(worker_id), result: Box::new(result), reply });
        });
    }

    pub(crate) async fn finish_research_fetch(
        &mut self,
        run_id: String,
        worker_id: Option<String>,
        result: crate::fetch::FetchResult,
        reply: oneshot::Sender<Response>,
    ) {
        let blob_hash = if !result.markdown.is_empty() {
            match self.store.blobs().put(result.markdown.as_bytes()).await {
                Ok(hash) => Some(hash.to_string()),
                Err(error) => {
                    warn!(%error, "storing fetched research source blob failed");
                    None
                }
            }
        } else {
            None
        };

        let Some(run) = self.research.get_mut(&run_id) else {
            let _ = reply.send(Response::error("research run no longer exists"));
            return;
        };
        let next_num = run.sources.len() + 1;
        let sid = format!("s{next_num}");
        let bytes = result.markdown.len() as u64;
        let kind = if silt_research::extract_doi(&result.url).is_some() || silt_research::extract_arxiv_id(&result.url).is_some()
        {
            SourceKind::Doi
        } else {
            SourceKind::Web
        };
        let record = SourceRecord {
            id: sid.clone(),
            url: result.url,
            final_url: result.final_url,
            domain: result.domain,
            title: result.title,
            kind,
            status: result.status,
            http_status: result.http_status,
            fetched_ms: now_ms(),
            blob_hash,
            bytes,
            excerpt: result.excerpt,
            reason: result.reason,
            worker_id: worker_id.clone(),
        };
        if let Some(ref wid) = worker_id
            && let Some(w) = run.workers.iter_mut().find(|w| &w.id == wid)
        {
            w.sources_count += 1;
            if matches!(record.status, SourceStatus::Blocked | SourceStatus::Paywalled | SourceStatus::Broken) {
                w.blocked_count += 1;
            }
        }
        run.sources.push(record.clone());
        self.research.save_run(&self.data_dir, &run_id);
        self.research.notify(&run_id);
        self.announce(BusEvent::Research);
        let _ = reply.send(Response::ok(record));
    }

    pub(crate) async fn research_read_source(
        &self,
        thread: ThreadId,
        source_id: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Value, CoreError> {
        // Only a web worker reads fetched pages: a local worker never sees the web.
        let (run_id, _, isolation) = self.research.working_worker(thread)?;
        if !isolation.is_web() {
            return Err(CoreError::Invalid("local/repo workers don't read fetched web sources".into()));
        }
        let run = self.research.get(&run_id).ok_or_else(|| CoreError::Invalid("research run not found".into()))?;
        let source = run
            .sources
            .iter()
            .find(|s| s.id == source_id)
            .ok_or_else(|| CoreError::Invalid(format!("no source {source_id} in this run's ledger")))?;
        let Some(hash_str) = &source.blob_hash else {
            return Ok(json!({
                "id": source.id,
                "status": source.status,
                "text": "",
                "total_chars": 0,
                "reason": source.reason
            }));
        };
        let hash: BlobHash = hash_str.parse().map_err(|_| CoreError::Invalid("invalid source blob hash".into()))?;
        let bytes = self.store.blobs().get(hash).await?;
        let full = String::from_utf8_lossy(&bytes);
        let (start, chunk, total) = char_window(&full, offset, limit.clamp(256, 32_000));
        let returned = chunk.chars().count();
        Ok(json!({
            "id": source.id,
            "title": source.title,
            "domain": source.domain,
            "url": source.url,
            "offset": start,
            "returned_chars": returned,
            "total_chars": total,
            "has_more": start + returned < total,
            "text": chunk
        }))
    }

    pub(crate) fn research_note(
        &mut self,
        thread: ThreadId,
        source_ids: Vec<String>,
        finding: String,
        quote: Option<String>,
    ) -> Result<EvidenceNote, CoreError> {
        let (run_id, worker_id, _) = self.research.working_worker(thread)?;
        let finding = finding.trim().to_owned();
        if finding.is_empty() {
            return Err(CoreError::Invalid("finding cannot be empty".into()));
        }
        let run = self.research.get_mut(&run_id).ok_or_else(|| CoreError::Invalid("research run not found".into()))?;
        // Register local repo/attachment paths cited directly as `repo://...` if not in ledger yet.
        let mut resolved_ids = Vec::new();
        for sid in source_ids {
            let trimmed = sid.trim();
            if trimmed.is_empty() {
                continue;
            }
            if run.sources.iter().any(|s| s.id == trimmed) {
                resolved_ids.push(trimmed.to_owned());
            } else if trimmed.starts_with("repo://") || trimmed.contains('/') {
                let next = format!("s{}", run.sources.len() + 1);
                let url = if trimmed.starts_with("repo://") { trimmed.to_owned() } else { format!("repo://{trimmed}") };
                run.sources.push(SourceRecord {
                    id: next.clone(),
                    url: url.clone(),
                    final_url: None,
                    domain: extract_domain(&url),
                    title: trimmed.trim_start_matches("repo://").to_owned(),
                    kind: SourceKind::Repo,
                    status: SourceStatus::Ok,
                    http_status: None,
                    fetched_ms: now_ms(),
                    blob_hash: None,
                    bytes: 0,
                    excerpt: quote.clone().unwrap_or_default(),
                    reason: None,
                    worker_id: Some(worker_id.clone()),
                });
                resolved_ids.push(next);
            } else {
                resolved_ids.push(trimmed.to_owned());
            }
        }
        let note = EvidenceNote {
            id: format!("n{}", run.notes.len() + 1),
            worker_id,
            source_ids: resolved_ids,
            finding,
            quote: quote.map(|q| q.trim().to_owned()).filter(|q| !q.is_empty()),
            created_ms: now_ms(),
        };
        run.notes.push(note.clone());
        self.research.save_run(&self.data_dir, &run_id);
        self.research.notify(&run_id);
        self.announce(BusEvent::Research);
        Ok(note)
    }

    // ---- ACP lifecycle hooks (called from acp.rs beside ask_turn_ended / ask_ended_early) ----

    pub(crate) async fn research_turn_ended(
        &mut self,
        thread: ThreadId,
        reason: &silt_acp::StopReason,
        _stopped: bool,
        said: String,
    ) {
        if let Some((run_id, role)) = self.research.stage_threads.remove(&thread) {
            match role {
                StageRole::Planner => self.planner_finished(&run_id, reason, said).await,
                StageRole::Writer => self.writer_finished(&run_id, reason, said).await,
                StageRole::Critic => self.critic_finished(&run_id, reason, said).await,
            }
            return;
        }
        if let Some((run_id, worker_id)) = self.research.worker_threads.get(&thread).cloned() {
            self.worker_finished(&run_id, &worker_id, reason, said).await;
        }
    }

    pub(crate) async fn research_ended_early(&mut self, thread: ThreadId, why: String) {
        if let Some((run_id, role)) = self.research.stage_threads.remove(&thread) {
            match role {
                StageRole::Critic => {
                    // Graceful degradation: keep Pass A deterministic verification if Critic fails!
                    self.finish_without_critic(&run_id, Some(format!("Independent verifier ended early: {why}"))).await;
                }
                StageRole::Planner | StageRole::Writer => {
                    self.fail_research(&run_id, format!("Research agent stopped unexpectedly: {why}"));
                }
            }
            return;
        }
        if let Some((run_id, worker_id)) = self.research.worker_threads.get(&thread).cloned()
            && let Some(run) = self.research.get_mut(&run_id)
            && let Some(w) = run.workers.iter_mut().find(|w| w.id == worker_id)
            && w.state == WorkerState::Running
        {
            w.state = WorkerState::Failed;
            w.why = Some(why);
            w.ended_ms = Some(now_ms());
            self.research.save_run(&self.data_dir, &run_id);
            self.research.notify(&run_id);
            self.announce(BusEvent::Research);
            self.after_worker_settled(&run_id).await;
        }
    }

    async fn planner_finished(&mut self, run_id: &str, reason: &silt_acp::StopReason, said: String) {
        let Some(run) = self.research.get(run_id).cloned() else {
            return;
        };
        if run.stage != ResearchStage::Scoping {
            return;
        }
        if matches!(reason, silt_acp::StopReason::Cancelled) {
            return;
        }
        let related = run.plan.as_ref().map(|p| p.related_reports.clone()).unwrap_or_default();
        let mut plan = extract_json_block(&said)
            .and_then(|json_str| serde_json::from_str::<ResearchPlan>(json_str).ok())
            .filter(|p| !p.sub_questions.is_empty())
            .unwrap_or_else(|| default_fallback_plan(&run.question, &run.sources_enabled, run.effort));
        plan.related_reports = related;
        for (idx, sq) in plan.sub_questions.iter_mut().enumerate() {
            if sq.id.trim().is_empty() {
                sq.id = format!("q{}", idx + 1);
            }
            if sq.sources.is_empty() {
                sq.sources = run.sources_enabled.clone();
            }
        }

        if let Some(r) = self.research.get_mut(run_id) {
            r.plan = Some(plan);
            r.stage = ResearchStage::AwaitingPlan;
            r.error = None;
        }
        self.research.save_run(&self.data_dir, run_id);
        self.research.notify(run_id);
        self.announce(BusEvent::Research);

        if !run.review_plan {
            let _ = self.research_approve(run_id, ResearchApproveInput::default()).await;
        }
    }

    async fn worker_finished(&mut self, run_id: &str, worker_id: &str, reason: &silt_acp::StopReason, said: String) {
        let Some(run) = self.research.get_mut(run_id) else {
            return;
        };
        let Some(worker) = run.workers.iter_mut().find(|w| w.id == worker_id) else {
            return;
        };
        if worker.state != WorkerState::Running {
            return;
        }
        match reason {
            silt_acp::StopReason::Cancelled => {
                worker.state = WorkerState::Stopped;
                worker.why = Some("worker turn was stopped".into());
            }
            silt_acp::StopReason::Refusal => {
                worker.state = WorkerState::Failed;
                worker.why = Some(format!("{} refused the sub-question", worker.agent_name));
            }
            _ => {
                worker.state = WorkerState::Done;
                worker.brief = Some(said.trim().to_owned());
            }
        }
        worker.ended_ms = Some(now_ms());
        self.research.save_run(&self.data_dir, run_id);
        self.research.notify(run_id);
        self.announce(BusEvent::Research);
        self.after_worker_settled(run_id).await;
    }

    async fn after_worker_settled(&mut self, run_id: &str) {
        self.dispatch_research_workers(run_id).await;
        let Some(run) = self.research.get(run_id).cloned() else {
            return;
        };
        if run.stage != ResearchStage::Investigating {
            return;
        }
        let still_going = run.workers.iter().any(|w| matches!(w.state, WorkerState::Running | WorkerState::Queued));
        if still_going {
            return;
        }
        let any_failed = run.workers.iter().any(|w| w.state == WorkerState::Failed);
        if any_failed {
            if let Some(r) = self.research.get_mut(run_id) {
                r.error = Some(
                    "One or more research workers failed. Retry the failed worker, switch its model, or synthesize with completed findings."
                        .into(),
                );
            }
            self.research.save_run(&self.data_dir, run_id);
            self.research.notify(run_id);
            self.announce(BusEvent::Research);
            return;
        }
        if let Err(error) = self.start_synthesis(run_id).await {
            self.fail_research(run_id, format!("Could not start report synthesizer: {error}"));
        }
    }

    async fn start_synthesis(&mut self, run_id: &str) -> Result<(), CoreError> {
        let run = self.research.get(run_id).cloned().ok_or_else(|| CoreError::Invalid(format!("no research run {run_id}")))?;
        let parent = self.find_thread(&run.thread)?;
        let plan = run.plan.clone().unwrap_or_else(|| default_fallback_plan(&run.question, &run.sources_enabled, run.effort));
        let mut prompt = writer_prompt(&run.question, &plan, &run.workers, &run.sources, &run.notes, run.effort);
        if !run.steers.is_empty() {
            prompt.push_str("\nUser steering notes to honor in synthesis:\n");
            for note in &run.steers {
                prompt.push_str(&format!("- {note}\n"));
            }
        }

        if let Some(r) = self.research.get_mut(run_id) {
            r.stage = ResearchStage::Synthesizing;
            r.error = None;
        }
        self.research.save_run(&self.data_dir, run_id);
        self.research.notify(run_id);
        self.announce(BusEvent::Research);

        self.start_stage_turn(run_id, parent, StageRole::Writer, &run.lead_agent, run.lead_model.as_deref(), prompt).await?;
        Ok(())
    }

    async fn writer_finished(&mut self, run_id: &str, reason: &silt_acp::StopReason, said: String) {
        let Some(run) = self.research.get(run_id).cloned() else {
            return;
        };
        if run.stage != ResearchStage::Synthesizing || matches!(reason, silt_acp::StopReason::Cancelled) {
            return;
        }
        let plan_questions = run.plan.as_ref().map(|p| p.sub_questions.as_slice()).unwrap_or(&[]);
        let mut report = extract_json_block(&said)
            .and_then(|json_str| validate_report(json_str).ok())
            .unwrap_or_else(|| fallback_report_from_prose(&run.title, &said, run.effort, &run.sources, plan_questions));

        report.effort = run.effort;
        report.duration_ms = now_ms().saturating_sub(run.started_ms).max(0) as u64;
        report.lead_model = Some(
            run.lead_model.as_ref().map_or_else(|| run.lead_agent_name.clone(), |m| format!("{} ({m})", run.lead_agent_name)),
        );
        report.verifier_model = run
            .verifier_agent_name
            .as_ref()
            .map(|name| run.verifier_model.as_ref().map_or_else(|| name.clone(), |m| format!("{name} ({m})")));
        report.run_id = Some(run.id.clone());

        if report.plan_coverage.is_empty() {
            report.plan_coverage = plan_questions
                .iter()
                .filter(|q| q.enabled)
                .map(|q| PlanCoverage {
                    id: q.id.clone(),
                    question: q.question.clone(),
                    status: silt_research::CoverageStatus::Covered,
                    note: None,
                })
                .collect();
        }
        // Ensure every ledger source not in sources_used is surfaced in sources_reviewed.
        let used_ids: HashSet<String> = report.sources_used.iter().map(|s| s.id.clone()).collect();
        let reviewed_ids: HashSet<String> = report.sources_reviewed.iter().map(|s| s.id.clone()).collect();
        for rec in &run.sources {
            if !used_ids.contains(&rec.id) && !reviewed_ids.contains(&rec.id) {
                report.sources_reviewed.push(ReportSourceReviewed {
                    id: rec.id.clone(),
                    title: rec.title.clone(),
                    domain: rec.domain.clone(),
                    url: rec.url.clone(),
                    kind: rec.kind,
                    status: rec.status,
                    reason: rec.reason.clone().or_else(|| Some("reviewed during investigation; not directly cited".into())),
                });
            }
        }

        // Pass A: deterministic URL/ledger/quote verification against cached snapshots.
        let mut cached_texts = BTreeMap::new();
        for rec in &run.sources {
            if let Some(hash_str) = &rec.blob_hash
                && let Ok(hash) = hash_str.parse::<BlobHash>()
                && let Ok(bytes) = self.store.blobs().get(hash).await
                && let Ok(text) = String::from_utf8(bytes)
            {
                cached_texts.insert(rec.id.clone(), text);
            }
        }
        let summary = apply_deterministic_checks(&mut report, &run.sources, &cached_texts);

        // Publish draft (v1) report artifact onto parent thread immediately so it's visible!
        let parent = match self.find_thread(&run.thread) {
            Ok(t) => t,
            Err(error) => {
                self.fail_research(run_id, format!("Parent thread not found: {error}"));
                return;
            }
        };
        let report_json = serde_json::to_string_pretty(&report).unwrap_or_default();
        let put = match self
            .put_report_artifact(
                parent,
                run.report_artifact_id.clone(),
                report.title.clone(),
                report.summary.clone(),
                report_json,
                Some("Synthesized report (deterministic checks complete)".into()),
            )
            .await
        {
            Ok(put) => put,
            Err(error) => {
                self.fail_research(run_id, format!("Could not store report artifact: {error}"));
                return;
            }
        };

        if let Some(r) = self.research.get_mut(run_id) {
            r.title = report.title.clone();
            r.report_artifact_id = Some(put.id);
            r.report_version = Some(put.version);
            r.verification = Some(summary.stats.clone());
        }

        // Kick off background DOI/arXiv existence checks if online.
        if !run.offline {
            let doi_urls: Vec<(String, String)> = report
                .sources_used
                .iter()
                .filter(|s| silt_research::extract_doi(&s.url).is_some() || silt_research::extract_arxiv_id(&s.url).is_some())
                .map(|s| (s.id.clone(), s.url.clone()))
                .collect();
            if !doi_urls.is_empty() {
                let events = self.events.clone();
                let rid = run_id.to_owned();
                tokio::spawn(async move {
                    let mut results = Vec::new();
                    for (sid, url) in doi_urls {
                        if let Some(valid) = crate::fetch::verify_doi_or_arxiv(&url, false).await {
                            results.push((sid, valid));
                        }
                    }
                    let _ = events.send(Event::ResearchDoiChecked { run_id: rid, results });
                });
            }
        }

        // Pass B: independent Critic session for Standard / Thorough runs.
        if run.effort.runs_critic()
            && let Some(verifier_agent) = run.verifier_agent.clone()
        {
            let prompt = critic_prompt(&report, &cached_texts);
            self.research.internal.entry(run_id.to_owned()).or_default().draft_report = Some(report);
            if let Some(r) = self.research.get_mut(run_id) {
                r.stage = ResearchStage::Verifying;
            }
            self.research.save_run(&self.data_dir, run_id);
            self.research.notify(run_id);
            self.announce(BusEvent::Research);

            if let Err(error) = self
                .start_stage_turn(run_id, parent, StageRole::Critic, &verifier_agent, run.verifier_model.as_deref(), prompt)
                .await
            {
                self.finish_without_critic(run_id, Some(format!("Verifier could not start: {error}"))).await;
            }
            return;
        }

        if let Some(r) = self.research.get_mut(run_id) {
            r.stage = ResearchStage::Done;
            r.ended_ms = Some(now_ms());
        }
        self.research.save_run(&self.data_dir, run_id);
        self.research.notify(run_id);
        self.announce(BusEvent::Research);
    }

    async fn critic_finished(&mut self, run_id: &str, reason: &silt_acp::StopReason, said: String) {
        if matches!(reason, silt_acp::StopReason::Cancelled) {
            return;
        }
        let Some(run) = self.research.get(run_id).cloned() else {
            return;
        };
        let Some(mut report) = self.research.internal.get_mut(run_id).and_then(|i| i.draft_report.take()) else {
            self.finish_without_critic(run_id, None).await;
            return;
        };
        let mut stats = run.verification.clone().unwrap_or_default();
        if let Some(critic) = extract_json_block(&said).and_then(|s| serde_json::from_str::<CriticOutput>(s).ok()) {
            apply_critic_verdicts(&mut report, critic, &mut stats);
        }
        if let Ok(parent) = self.find_thread(&run.thread)
            && let Ok(report_json) = serde_json::to_string_pretty(&report)
            && let Ok(put) = self
                .put_report_artifact(
                    parent,
                    run.report_artifact_id.clone(),
                    report.title.clone(),
                    report.summary.clone(),
                    report_json,
                    Some(format!("Verified report ({}/{} claims verified)", stats.verified, stats.total_claims)),
                )
                .await
            && let Some(r) = self.research.get_mut(run_id)
        {
            r.report_artifact_id = Some(put.id);
            r.report_version = Some(put.version);
        }
        if let Some(r) = self.research.get_mut(run_id) {
            r.verification = Some(stats);
            r.stage = ResearchStage::Done;
            r.ended_ms = Some(now_ms());
            r.error = None;
        }
        self.research.save_run(&self.data_dir, run_id);
        self.research.notify(run_id);
        self.announce(BusEvent::Research);
    }

    async fn finish_without_critic(&mut self, run_id: &str, note: Option<String>) {
        if let Some(r) = self.research.get_mut(run_id) {
            r.stage = ResearchStage::Done;
            r.ended_ms = Some(now_ms());
            if let Some(note) = note {
                r.error = Some(note);
            }
        }
        self.research.save_run(&self.data_dir, run_id);
        self.research.notify(run_id);
        self.announce(BusEvent::Research);
    }

    pub(crate) fn apply_research_doi_checks(&mut self, run_id: String, results: Vec<(String, bool)>) {
        let Some(run) = self.research.get_mut(&run_id) else {
            return;
        };
        let stats = run.verification.get_or_insert_with(VerificationStats::default);
        for (_, valid) in &results {
            stats.dois_checked += 1;
            if *valid {
                stats.dois_valid += 1;
            }
        }
        self.research.save_run(&self.data_dir, &run_id);
        self.research.notify(&run_id);
        self.announce(BusEvent::Research);
    }

    fn fail_research(&mut self, run_id: &str, message: String) {
        if let Some(r) = self.research.get_mut(run_id) {
            r.stage = ResearchStage::Failed;
            r.error = Some(message);
            r.ended_ms = Some(now_ms());
        }
        self.research.save_run(&self.data_dir, run_id);
        self.research.notify(run_id);
        self.announce(BusEvent::Research);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use silt_workspace::WorkspaceId;

    fn agent(id: &str, name: &str) -> AgentChoice {
        AgentChoice {
            id: id.into(),
            name: name.into(),
            description: String::new(),
            modes: None,
            settings: Vec::new(),
            takes_images: None,
            takes_files: None,
            commands: Vec::new(),
        }
    }

    #[test]
    fn workspace_and_research_agent_rules_govern_all_agents_including_agy() {
        let ws = Workspace::new(WorkspaceId::new("default").unwrap(), "Default");
        let policy = Policy::default();
        let available = vec![agent("antigravity-acp", "Antigravity"), agent("claude-acp", "Claude Code")];
        let input = ResearchStartInput { question: "Test".into(), ..ResearchStartInput::default() };

        // By default every workspace-allowed ACP agent (including Antigravity, ADR 0157) can run research,
        // and the verifier prefers a different model family from the lead.
        let picked = pick_agents(&ws, &policy, &input, &available).expect("picks lead and distinct verifier");
        assert_eq!(picked.lead.id, "antigravity-acp");
        assert_eq!(picked.worker.id, "antigravity-acp");
        assert_eq!(picked.verifier.as_ref().map(|v| v.id.as_str()), Some("claude-acp"));

        // Workspace research allow-list restricts workers and verifiers.
        let mut restricted = Policy::default();
        restricted.research.agents = Some(std::collections::BTreeSet::from([AgentKey::new("claude")]));
        let picked_restricted = pick_agents(&ws, &restricted, &input, &available).expect("picks allowed worker");
        assert_eq!(picked_restricted.worker.id, "claude-acp");
        assert_eq!(picked_restricted.verifier.as_ref().map(|v| v.id.as_str()), Some("claude-acp"));

        let bad = ResearchStartInput {
            question: "Test".into(),
            worker_agent: Some("antigravity-acp".into()),
            ..ResearchStartInput::default()
        };
        assert!(pick_agents(&ws, &restricted, &bad, &available).is_err());

        // Workspace-level agent block applies even if research.agents names it.
        let blocked_ws = Policy {
            agents: Some(std::collections::BTreeSet::from([AgentKey::new("claude")])),
            research: silt_workspace::ResearchPolicy {
                agents: Some(std::collections::BTreeSet::from([AgentKey::new("agy")])),
                ..Default::default()
            },
            ..Policy::default()
        };
        assert!(pick_agents(&ws, &blocked_ws, &input, &available).is_err());
    }

    #[test]
    fn verifier_prefers_different_model_family_from_lead() {
        let ws = Workspace::new(WorkspaceId::new("default").unwrap(), "Default");
        let policy = Policy::default();
        let available = vec![agent("claude-acp", "Claude Code"), agent("codex-acp", "Codex")];
        let input = ResearchStartInput {
            question: "Compare CRDTs".into(),
            lead_agent: Some("claude-acp".into()),
            ..ResearchStartInput::default()
        };
        let picked = pick_agents(&ws, &policy, &input, &available).expect("picks both");
        assert_eq!(picked.lead.id, "claude-acp");
        assert_eq!(picked.verifier.as_ref().map(|v| v.id.as_str()), Some("codex-acp"));
    }

    fn sample_run(id: &str, thread: ThreadId, stage: ResearchStage, workers: Vec<WorkerView>) -> ResearchRunView {
        ResearchRunView {
            id: id.into(),
            thread: thread.to_string(),
            workspace: "work".into(),
            question: "How fast is it?".into(),
            title: "How fast is it?".into(),
            effort: Effort::Standard,
            sources_enabled: vec![SourceScope::Web],
            review_plan: true,
            max_parallel: 2,
            stage,
            lead_agent: "claude-acp".into(),
            lead_agent_name: "Claude Code".into(),
            lead_model: None,
            worker_agent: "claude-acp".into(),
            worker_agent_name: "Claude Code".into(),
            worker_model: None,
            verifier_agent: None,
            verifier_agent_name: None,
            verifier_model: None,
            unisolated_web: false,
            started_by_agent: false,
            sandbox_required: false,
            sandbox_available: true,
            offline: false,
            plan: None,
            workers,
            sources: Vec::new(),
            notes: Vec::new(),
            steers: Vec::new(),
            report_artifact_id: None,
            report_version: None,
            verification: None,
            error: None,
            sandbox_blocked: false,
            started_ms: 1,
            ended_ms: None,
        }
    }

    fn sample_worker(id: &str, thread: ThreadId, isolation: WorkerIsolation, state: WorkerState) -> WorkerView {
        WorkerView {
            id: id.into(),
            sub_question_id: "q1".into(),
            question: "Benchmarks".into(),
            thread: Some(thread.to_string()),
            agent: "claude-acp".into(),
            agent_name: "Claude Code".into(),
            model: None,
            isolation,
            counter_check: false,
            state,
            sources_count: 0,
            blocked_count: 0,
            brief: None,
            why: None,
            started_ms: Some(1),
            ended_ms: None,
        }
    }

    #[test]
    fn what_research_is_to_each_thread_outlives_a_restart() {
        let data = tempfile::tempdir().expect("temp dir");
        let mut state = ResearchState::load(data.path());
        let (person, web, local, writer) = (ThreadId(1), ThreadId(2), ThreadId(3), ThreadId(4));
        assert_eq!(state.role(person), ResearchRole::Off, "nothing until the person adds it");
        state.enable(data.path(), person);
        state.isolate(data.path(), web, "r1", ResearchRole::WebWorker);
        state.isolate(data.path(), local, "r1", ResearchRole::LocalWorker);
        state.isolate(data.path(), writer, "r1", ResearchRole::Stage);
        state.internal.insert("r1".into(), RunInternal { search_plugin: Some("brave".into()), ..RunInternal::default() });
        assert_eq!(state.plugin_restriction(web), Some(Some("brave")));
        assert_eq!(state.plugin_restriction(local), Some(None), "private plugins stay out of every worker");
        assert_eq!(state.plugin_restriction(writer), Some(None));
        assert_eq!(state.plugin_restriction(person), None);

        let again = ResearchState::load(data.path());
        assert_eq!(again.role(person), ResearchRole::On);
        assert_eq!(again.role(web), ResearchRole::WebWorker);
        assert_eq!(again.role(local), ResearchRole::LocalWorker);
        assert_eq!(again.role(writer), ResearchRole::Stage);
        assert!(again.is_isolated_thread(writer) && again.any_isolated());
        assert!(again.runs.is_empty(), "the roles file is not read as a run");
        assert_eq!(role_on_disk(data.path(), web), ResearchRole::WebWorker, "as Silt's MCP server reads it without a daemon");
        assert_eq!(role_on_disk(data.path(), ThreadId(9)), ResearchRole::Off);
    }

    #[test]
    fn only_a_running_worker_of_an_investigating_run_uses_the_ledger() {
        let (person, web, done, local) = (ThreadId(1), ThreadId(2), ThreadId(3), ThreadId(4));
        let workers = vec![
            sample_worker("w1", web, WorkerIsolation::WebSandboxed, WorkerState::Running),
            sample_worker("w2", done, WorkerIsolation::WebSandboxed, WorkerState::Done),
            sample_worker("w3", local, WorkerIsolation::LocalOffline, WorkerState::Running),
        ];
        let mut state = ResearchState::default();
        state.runs.push(sample_run("r1", person, ResearchStage::Investigating, workers));
        for (thread, worker) in [(web, "w1"), (done, "w2"), (local, "w3")] {
            state.worker_threads.insert(thread, ("r1".into(), worker.into()));
        }
        assert_eq!(state.working_worker(web).map(|(_, w, i)| (w, i)).ok(), Some(("w1".into(), WorkerIsolation::WebSandboxed)));
        assert!(state.working_worker(done).is_err(), "a worker whose turn ended");
        assert!(state.working_worker(person).is_err(), "the thread that started the run");
        assert!(state.working_worker(local).is_ok_and(|(_, _, isolation)| !isolation.is_web()));
        state.runs[0].stage = ResearchStage::Done;
        assert!(state.working_worker(web).is_err(), "a run that is over");
    }

    #[test]
    fn a_window_of_a_source_counts_characters_not_bytes() {
        assert_eq!(char_window("héllo wörld", 1, 4), (1, "éllo", 11));
        assert_eq!(char_window("héllo", 3, 100), (3, "lo", 5));
        assert_eq!(char_window("héllo", 9, 4), (5, "", 5));
    }

    #[test]
    fn an_isolated_reach_keeps_its_network_and_nothing_else_of_the_machine() {
        let reach = silt_workspace::Reach {
            network: Network::Full,
            devices: silt_workspace::Devices::AllUsb,
            ports: vec![5432],
            paths: BTreeMap::from([("~/secrets".to_owned(), true)]),
            docker: true,
            ssh_agent: true,
            gpu: true,
            ..silt_workspace::Reach::of(&Policy::default())
        };
        let isolated = isolated_reach(reach);
        assert_eq!(isolated.network, Network::Full);
        assert!(isolated.paths.is_empty() && isolated.ports.is_empty() && isolated.ranges.is_empty());
        assert_eq!(isolated.devices, silt_workspace::Devices::None);
        assert!(!isolated.docker && !isolated.ssh_agent && !isolated.gpu);
    }

    #[tokio::test]
    async fn an_isolated_threads_token_reaches_only_its_research_tools() {
        let data = tempfile::tempdir().expect("temp dir");
        let store = silt_store::Store::open(data.path()).await.expect("opens");
        let record = silt_store::ThreadRecord {
            id: ThreadId(7),
            family: silt_types::FamilyId(9),
            repo_root: PathBuf::new(),
            repo: String::new(),
            created_ms: 1,
            owner: String::new(),
        };
        store.create_thread(&record).await.expect("thread");
        store.create_thread(&silt_store::ThreadRecord { id: ThreadId(8), ..record }).await.expect("thread");
        store.add_run_token(blake3::hash(b"worker").as_bytes(), ThreadId(7), "default", None, 1).await.expect("token");
        store.add_run_token(blake3::hash(b"person").as_bytes(), ThreadId(8), "default", None, 1).await.expect("token");
        let (events, _inbox) = tokio::sync::mpsc::unbounded_channel();
        let mut core = Core::load(store, silt_types::ActorId(1), data.path(), events).await.expect("loads");
        core.research.isolate(data.path(), ThreadId(7), "r1", ResearchRole::WebWorker);

        let ask = |token: &str, asking: crate::protocol::Request| crate::protocol::Request::Scoped {
            token: token.into(),
            asking: Box::new(asking),
        };
        let history =
            || crate::protocol::Request::HistorySearch { thread: ThreadId(7).to_string(), query: "key".into(), limit: 5 };
        let role = || crate::protocol::Request::ResearchRole { thread: None };
        let status = || crate::protocol::Request::ResearchStatus { thread: None, id: None };
        let mut answers = Vec::new();
        for request in [ask("worker", history()), ask("worker", role()), ask("person", role()), ask("person", status())] {
            let (reply, answer) = oneshot::channel();
            core.request(request, reply).await;
            answers.push(answer.await.expect("an answer"));
        }
        let error = |response: &Response| match response {
            Response::Error { message } => message.clone(),
            Response::Ok { .. } => String::new(),
        };
        assert!(error(&answers[0]).contains("isolated deep research thread"), "{:?}", answers[0]);
        assert!(matches!(&answers[1], Response::Ok { data } if data == "web_worker"), "{:?}", answers[1]);
        assert!(matches!(&answers[2], Response::Ok { data } if data == "off"), "{:?}", answers[2]);
        assert!(error(&answers[3]).contains("isn't on in this thread"), "{:?}", answers[3]);
    }
}
