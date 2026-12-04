//! Deep research rules and per-workspace defaults (ADR 0164).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{AgentKey, Judge};

/// Default cap on concurrent deep research workers per run when no rule sets one.
pub const RESEARCH_MAX_PARALLEL: u8 = 4;

/// Policy rules governing deep research in a workspace or org. Every rule is
/// optional; combining local and org policies takes the stricter of each.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ResearchPolicy {
    /// Whether agents may start deep research via MCP (`silt_research`); allowed when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_allowed: Option<bool>,
    /// Maximum concurrent workers per research run; [`RESEARCH_MAX_PARALLEL`] when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parallel: Option<u8>,
    /// Require public web workers to run in Silt's sandbox (ADR 0093); refuses web workers if unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_web_workers: Option<bool>,
    /// Restrict automated research workers and verifiers to these agents (and enables explicit ADR 0156 opt-in).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents: Option<BTreeSet<AgentKey>>,
    /// Org-mandated search plugin id (e.g. `brave-search`, `tavily`, `exa`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_plugin: Option<String>,
    /// Org-mandated verifier agent/model (locks the Critic choice).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier: Option<Judge>,
}

impl ResearchPolicy {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Combines two policies, keeping the stricter rule for each field
    /// (with `other` representing an org's binding choice where ordering matters).
    pub fn stricter(&self, other: &Self) -> Self {
        Self {
            mcp_allowed: match (self.mcp_allowed, other.mcp_allowed) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (one, two) => one.or(two),
            },
            max_parallel: match (self.max_parallel, other.max_parallel) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (one, two) => one.or(two),
            },
            sandbox_web_workers: match (self.sandbox_web_workers, other.sandbox_web_workers) {
                (Some(true), _) | (_, Some(true)) => Some(true),
                (one, two) => one.or(two),
            },
            agents: match (&self.agents, &other.agents) {
                (Some(mine), Some(theirs)) => Some(mine.intersection(theirs).cloned().collect()),
                (one, two) => one.clone().or_else(|| two.clone()),
            },
            search_plugin: other.search_plugin.clone().or_else(|| self.search_plugin.clone()),
            verifier: other.verifier.clone().or_else(|| self.verifier.clone()),
        }
    }

    pub fn max_parallel(&self) -> u8 {
        self.max_parallel.unwrap_or(RESEARCH_MAX_PARALLEL).max(1)
    }

    pub fn allows_agent(&self, agent: &AgentKey) -> bool {
        self.agents.as_ref().is_none_or(|allowed| allowed.contains(agent))
    }

    /// Whether `agent` was explicitly named in the workspace's research allow-list
    /// (used for ADR 0156 opt-in checks on personal Antigravity sign-ins).
    pub fn explicitly_names(&self, agent: &AgentKey) -> bool {
        self.agents.as_ref().is_some_and(|allowed| allowed.contains(agent))
    }
}

/// Per-workspace user defaults for deep research runs (Settings › Research).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ResearchDefaults {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<Judge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<Judge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier: Option<Judge>,
    /// `quick`, `standard`, or `thorough`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parallel: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_plugin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_web_workers: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_plan: Option<bool>,
}

impl ResearchDefaults {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(names: &[&str]) -> Option<BTreeSet<AgentKey>> {
        Some(names.iter().map(|n| AgentKey::new(*n)).collect())
    }

    #[test]
    fn stricter_research_policy_caps_parallelism_and_forces_sandbox() {
        let local = ResearchPolicy {
            mcp_allowed: Some(true),
            max_parallel: Some(6),
            sandbox_web_workers: Some(false),
            agents: keys(&["claude", "codex"]),
            search_plugin: Some("brave".into()),
            verifier: None,
        };
        let org = ResearchPolicy {
            mcp_allowed: Some(false),
            max_parallel: Some(2),
            sandbox_web_workers: Some(true),
            agents: keys(&["codex", "gemini"]),
            search_plugin: Some("tavily".into()),
            verifier: Some(Judge::Agent { agent: "codex-acp".into(), model: Some("gpt-5.4".into()) }),
        };
        let combined = local.stricter(&org);
        assert_eq!(combined.mcp_allowed, Some(false));
        assert_eq!(combined.max_parallel(), 2);
        assert_eq!(combined.sandbox_web_workers, Some(true));
        assert_eq!(combined.agents, keys(&["codex"]));
        assert_eq!(combined.search_plugin.as_deref(), Some("tavily"));
        assert_eq!(combined.verifier, Some(Judge::Agent { agent: "codex-acp".into(), model: Some("gpt-5.4".into()) }));
        assert!(combined.explicitly_names(&AgentKey::new("codex")));
        assert!(!combined.explicitly_names(&AgentKey::new("agy")));
    }

    #[test]
    fn empty_defaults_skip_serialization() {
        let defaults = ResearchDefaults::default();
        assert!(defaults.is_empty());
        assert_eq!(serde_json::to_string(&defaults).unwrap(), "{}");
    }
}
