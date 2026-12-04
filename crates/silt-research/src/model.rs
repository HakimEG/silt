//! Core domain types for Deep Research runs (ADR 0164).

use serde::{Deserialize, Serialize};

/// Effort tier routing subagent fan-out, rounds, and verification depth.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum Effort {
    Quick,
    #[default]
    Standard,
    Thorough,
}

impl Effort {
    pub fn target_sub_questions(self) -> (usize, usize) {
        match self {
            Self::Quick => (1, 2),
            Self::Standard => (3, 5),
            Self::Thorough => (6, 8),
        }
    }

    pub fn default_max_parallel(self) -> u8 {
        match self {
            Self::Quick => 2,
            Self::Standard => 4,
            Self::Thorough => 6,
        }
    }

    pub fn runs_critic(self) -> bool {
        !matches!(self, Self::Quick)
    }

    pub fn includes_counter_check(self) -> bool {
        !matches!(self, Self::Quick)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Quick => "Quick",
            Self::Standard => "Standard",
            Self::Thorough => "Thorough",
        }
    }
}

/// Source classes a deep research run or sub-question may consult.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum SourceScope {
    Web,
    Repo,
    Attachments,
    PastReports,
    Plugins,
}

/// Isolation boundary a worker runs inside (CaMeL-inspired information-flow split).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum WorkerIsolation {
    /// Public web inside Silt's sandbox: no repo mount, no private plugins, no host credentials.
    #[default]
    WebSandboxed,
    /// Public web when sandbox isn't required or available (explicitly warned in UI).
    WebUnsandboxed,
    /// Read-only local/repo/attachments worker with network off so private code cannot exfiltrate.
    LocalOffline,
}

impl WorkerIsolation {
    pub fn is_web(self) -> bool {
        matches!(self, Self::WebSandboxed | Self::WebUnsandboxed)
    }
}

/// One planned angle of investigation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SubQuestion {
    pub id: String,
    pub question: String,
    #[serde(default)]
    pub sources: Vec<SourceScope>,
    #[serde(default)]
    pub counter_check: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub isolation: WorkerIsolation,
}

fn default_true() -> bool {
    true
}

/// The Lead's proposed investigation plan, editable before workers start.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ResearchPlan {
    pub refined_question: String,
    #[serde(default)]
    pub sub_questions: Vec<SubQuestion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related_reports: Vec<RelatedReport>,
}

/// A previously completed report in the workspace related to this question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct RelatedReport {
    pub thread: String,
    pub artifact_id: String,
    pub title: String,
    pub verified_claims: u32,
    pub total_claims: u32,
    pub created_ms: i64,
}

/// Origin kind of a source in the Source Ledger.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    #[default]
    Web,
    Repo,
    Attachment,
    Doi,
    PastReport,
    Plugin,
}

/// Reachability / access status of a retrieved source.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum SourceStatus {
    #[default]
    Ok,
    Paywalled,
    Blocked,
    Broken,
}

/// One retrieved source captured in Silt's Source Ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SourceRecord {
    pub id: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_url: Option<String>,
    pub domain: String,
    pub title: String,
    #[serde(default)]
    pub kind: SourceKind,
    #[serde(default)]
    pub status: SourceStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    pub fetched_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_hash: Option<String>,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default)]
    pub excerpt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<String>,
}

/// A distilled evidence card saved by a worker via `silt_research_note`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct EvidenceNote {
    pub id: String,
    pub worker_id: String,
    #[serde(default)]
    pub source_ids: Vec<String>,
    pub finding: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
    pub created_ms: i64,
}

/// Lifecycle state of one research worker.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum WorkerState {
    #[default]
    Queued,
    Running,
    Done,
    Failed,
    Stopped,
}

/// A single isolated research worker spawned by the daemon over ACP.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct WorkerView {
    pub id: String,
    pub sub_question_id: String,
    pub question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    pub agent: String,
    pub agent_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub isolation: WorkerIsolation,
    #[serde(default)]
    pub counter_check: bool,
    #[serde(default)]
    pub state: WorkerState,
    #[serde(default)]
    pub sources_count: u32,
    #[serde(default)]
    pub blocked_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brief: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_ms: Option<i64>,
}

/// Current stage of a deep research run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum ResearchStage {
    #[default]
    Scoping,
    AwaitingPlan,
    Investigating,
    Synthesizing,
    Verifying,
    Done,
    Failed,
    Stopped,
}

impl ResearchStage {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Scoping | Self::Investigating | Self::Synthesizing | Self::Verifying)
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Stopped)
    }
}

/// Summary counts from verification, shown on progress & report cards.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct VerificationStats {
    pub total_claims: u32,
    pub verified: u32,
    pub partial: u32,
    pub contradicted: u32,
    pub unverified: u32,
    pub broken: u32,
    pub urls_checked: u32,
    pub urls_ok: u32,
    pub dois_checked: u32,
    pub dois_valid: u32,
    pub quotes_checked: u32,
    pub quotes_matched: u32,
    pub questions_covered: u32,
    pub questions_total: u32,
}

/// Complete live & persisted view of one deep research run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ResearchRunView {
    pub id: String,
    pub thread: String,
    pub workspace: String,
    pub question: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub effort: Effort,
    #[serde(default)]
    pub sources_enabled: Vec<SourceScope>,
    #[serde(default = "default_true")]
    pub review_plan: bool,
    #[serde(default)]
    pub max_parallel: u8,
    #[serde(default)]
    pub stage: ResearchStage,
    pub lead_agent: String,
    pub lead_agent_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_model: Option<String>,
    pub worker_agent: String,
    pub worker_agent_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier_agent_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier_model: Option<String>,
    /// The person allowed this run's web workers, writer and critic outside
    /// Silt's sandbox, where it has none (ADR 0164).
    #[serde(default)]
    pub unisolated_web: bool,
    /// An agent started the run with `silt_research`, so it never runs web workers unsandboxed.
    #[serde(default)]
    pub started_by_agent: bool,
    /// Nothing of this run may leave Silt's sandbox: the workspace's rules
    /// require it, or an agent started the run.
    #[serde(default)]
    pub sandbox_required: bool,
    #[serde(default)]
    pub sandbox_available: bool,
    #[serde(default)]
    pub offline: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<ResearchPlan>,
    #[serde(default)]
    pub workers: Vec<WorkerView>,
    #[serde(default)]
    pub sources: Vec<SourceRecord>,
    #[serde(default)]
    pub notes: Vec<EvidenceNote>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_artifact_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<VerificationStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub sandbox_blocked: bool,
    pub started_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_ms: Option<i64>,
}

/// Request payload to start a new deep research run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ResearchStartInput {
    pub question: String,
    #[serde(default)]
    pub effort: Effort,
    #[serde(default)]
    pub sources: Vec<SourceScope>,
    #[serde(default = "default_true")]
    pub review_plan: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parallel: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier_model: Option<String>,
    /// Start inside an existing thread rather than creating a new chat/project thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    /// Create a new project thread in this clone path when `thread` is unset and `chat` is false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clone: Option<String>,
    #[serde(default)]
    pub chat: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default)]
    pub worktree: bool,
}

/// Request payload when approving (and optionally editing) a drafted research plan.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ResearchApproveInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parallel: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_questions: Option<Vec<SubQuestion>>,
    #[serde(default)]
    pub local_only_fallback: bool,
    /// Run web workers, the writer and the critic outside Silt's sandbox
    /// where this machine has none. Only the person can choose this, and
    /// never for a run an agent started or a workspace that requires the sandbox.
    #[serde(default)]
    pub allow_unisolated_web: bool,
}

/// What Deep Research is to a thread (ADR 0164), which decides the tools
/// its agent gets and the requests Silt answers for it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum ResearchRole {
    /// The person never added Deep Research to the thread.
    #[default]
    Off,
    /// The person added it: the thread's agent may start and follow runs.
    On,
    /// A run's public web worker: only the ledger's tools, nothing private.
    WebWorker,
    /// A run's offline worker on the repository and attachments.
    LocalWorker,
    /// A run's writer or critic, which works from its prompt alone.
    Stage,
}

impl ResearchRole {
    /// One of a run's own threads, kept apart from the person's workspace.
    pub fn isolated(self) -> bool {
        matches!(self, Self::WebWorker | Self::LocalWorker | Self::Stage)
    }
}
