//! CaMeL-inspired information-flow isolation partitioning (ADR 0164).
//!
//! Public web workers never share a sandbox with private repositories or
//! private workspace plugins, and local/repo workers run offline so private
//! code cannot be exfiltrated to public hosts.

use crate::model::{SourceScope, SubQuestion, WorkerIsolation};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IsolationError {
    #[error(
        "public web workers require Silt's sandbox, which isn't available on this machine; run `silt access doctor` or switch to local sources only"
    )]
    SandboxRequiredForWeb,
    #[error("no enabled sub-questions remain after applying workspace source rules")]
    NoTasksRemaining,
}

#[derive(Debug, Clone, Copy)]
pub struct IsolationInput {
    pub sandbox_web_workers: bool,
    pub sandbox_available: bool,
    pub sandbox_required_by_policy: bool,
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
/// - If web tasks exist and policy requires sandboxing them while this machine
///   cannot create Silt's sandbox, returns `Err(IsolationError::SandboxRequiredForWeb)`.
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
    if input.sandbox_web_workers {
        if input.sandbox_available {
            Ok(WorkerIsolation::WebSandboxed)
        } else if input.sandbox_required_by_policy {
            Err(IsolationError::SandboxRequiredForWeb)
        } else {
            Ok(WorkerIsolation::WebUnsandboxed)
        }
    } else if input.sandbox_required_by_policy {
        if input.sandbox_available { Ok(WorkerIsolation::WebSandboxed) } else { Err(IsolationError::SandboxRequiredForWeb) }
    } else {
        Ok(WorkerIsolation::WebUnsandboxed)
    }
}
