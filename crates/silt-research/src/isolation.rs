//! CaMeL-inspired information-flow isolation partitioning (ADR 0164).
//!
//! Public web workers never share a sandbox with private repositories or
//! private workspace plugins, and local/repo workers run offline so private
//! code cannot be exfiltrated to public hosts.

use crate::model::{SourceScope, SubQuestion, WorkerIsolation};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IsolationError {
    #[error(
        "public web workers need Silt's sandbox, which isn't available on this machine; run `silt access doctor`, continue with local sources only, or allow this run outside the sandbox"
    )]
    SandboxRequiredForWeb,
    #[error(
        "public web workers need Silt's sandbox, which isn't available on this machine, and this workspace's rules or the run's starter don't allow them outside it; run `silt access doctor` or continue with local sources only"
    )]
    SandboxRequiredByPolicy,
    #[error("no enabled sub-questions remain after applying workspace source rules")]
    NoTasksRemaining,
}

#[derive(Debug, Clone, Copy)]
pub struct IsolationInput {
    pub sandbox_available: bool,
    /// The workspace requires the sandbox, or an agent started the run: no opt-out.
    pub sandbox_required_by_policy: bool,
    /// The person allowed web workers outside the sandbox for this run.
    pub allow_unisolated_web: bool,
    pub local_only: bool,
    pub offline: bool,
    pub has_repo: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionedTask {
    pub id: String,
    pub sub_question_id: String,
    pub question: String,
    pub sources: Vec<SourceScope>,
    pub isolation: WorkerIsolation,
    pub counter_check: bool,
}

/// Partitions approved sub-questions into strictly isolated worker tasks:
/// - In `local_only` or `offline` mode, `Web` is stripped automatically.
/// - Any sub-question requesting both `Web` and local/private sources (`Repo`,
///   `Attachments`, `PastReports`, `Plugins`) is split into two independent
///   tasks so public webpages never share a context/sandbox with private files.
/// - Web tasks run in Silt's sandbox. Where there is none, they run outside it
///   only when the person allowed it and nothing requires the sandbox; else
///   this returns [`IsolationError::SandboxRequiredForWeb`] or
///   [`IsolationError::SandboxRequiredByPolicy`].
pub fn partition_sub_questions(
    sub_questions: &[SubQuestion],
    input: IsolationInput,
) -> Result<Vec<PartitionedTask>, IsolationError> {
    let web_allowed = !input.local_only && !input.offline;
    let mut tasks = Vec::new();
    let mut seq = 0usize;

    for sq in sub_questions.iter().filter(|sq| sq.enabled && !sq.question.trim().is_empty()) {
        let mut web = false;
        let mut local = Vec::new();
        for &scope in &sq.sources {
            match scope {
                SourceScope::Web => {
                    if web_allowed {
                        web = true;
                    }
                }
                SourceScope::Repo if input.has_repo => local.push(scope),
                SourceScope::Repo => {}
                other => local.push(other),
            }
        }
        // If no sources remained after filtering, fall back to whichever class is legal.
        if !web && local.is_empty() {
            if web_allowed {
                web = true;
            } else if input.has_repo {
                local.push(SourceScope::Repo);
            } else {
                local.push(SourceScope::Attachments);
            }
        }

        if web && !local.is_empty() {
            // Hybrid split: one offline local worker + one sandboxed public-web worker.
            seq += 1;
            tasks.push(PartitionedTask {
                id: format!("w{seq}"),
                sub_question_id: sq.id.clone(),
                question: format!("{} (local repository & workspace evidence only)", sq.question.trim()),
                sources: local,
                isolation: WorkerIsolation::LocalOffline,
                counter_check: false,
            });
            seq += 1;
            tasks.push(PartitionedTask {
                id: format!("w{seq}"),
                sub_question_id: sq.id.clone(),
                question: format!("{} (public web evidence only)", sq.question.trim()),
                sources: vec![SourceScope::Web],
                isolation: web_isolation(input)?,
                counter_check: sq.counter_check,
            });
        } else if web {
            seq += 1;
            tasks.push(PartitionedTask {
                id: format!("w{seq}"),
                sub_question_id: sq.id.clone(),
                question: sq.question.trim().to_owned(),
                sources: vec![SourceScope::Web],
                isolation: web_isolation(input)?,
                counter_check: sq.counter_check,
            });
        } else {
            seq += 1;
            tasks.push(PartitionedTask {
                id: format!("w{seq}"),
                sub_question_id: sq.id.clone(),
                question: sq.question.trim().to_owned(),
                sources: local,
                isolation: WorkerIsolation::LocalOffline,
                counter_check: sq.counter_check,
            });
        }
    }

    if tasks.is_empty() {
        return Err(IsolationError::NoTasksRemaining);
    }
    Ok(tasks)
}

fn web_isolation(input: IsolationInput) -> Result<WorkerIsolation, IsolationError> {
    match (input.sandbox_available, input.sandbox_required_by_policy, input.allow_unisolated_web) {
        (true, _, _) => Ok(WorkerIsolation::WebSandboxed),
        (false, true, _) => Err(IsolationError::SandboxRequiredByPolicy),
        (false, false, true) => Ok(WorkerIsolation::WebUnsandboxed),
        (false, false, false) => Err(IsolationError::SandboxRequiredForWeb),
    }
}
