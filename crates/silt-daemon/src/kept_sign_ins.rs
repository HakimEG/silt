//! The long-lived tokens Silt keeps for agents that sign in with one, in
//! its data folder, which no sandbox sees: the gateway adds an agent's token
//! for a sandboxed run, where its own stored sign-in is hidden (ADR 0167).

use std::path::{Path, PathBuf};

use silt_agents::Agent;

const DIR: &str = "kept-sign-ins";

fn path(data_dir: &Path, agent: &dyn Agent) -> PathBuf {
    data_dir.join(DIR).join(agent.id())
}

/// The variable `agent`'s kept token goes in, and the token, when one is kept.
#[cfg(unix)]
pub(crate) fn kept(data_dir: &Path, agent: &dyn Agent) -> Option<(&'static str, String)> {
    let variable = agent.kept_sign_in()?;
    let token = std::fs::read_to_string(path(data_dir, agent)).ok()?.trim().to_owned();
    (!token.is_empty()).then_some((variable, token))
}

pub(crate) fn keep(data_dir: &Path, agent: &dyn Agent, token: &str) -> std::io::Result<()> {
    let path = path(data_dir, agent);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    silt_os::write_private(&path, token.as_bytes())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_kept_token_is_read_back_for_its_agent_only() {
        let data = tempfile::tempdir().unwrap();
        let claude = silt_agents::AGENTS.iter().copied().find(|agent| agent.kept_sign_in().is_some()).unwrap();
        assert_eq!(kept(data.path(), claude), None);
        keep(data.path(), claude, "sk-ant-oat01-x\n").unwrap();
        assert_eq!(kept(data.path(), claude), Some(("CLAUDE_CODE_OAUTH_TOKEN", "sk-ant-oat01-x".to_owned())));
        let other = silt_agents::AGENTS.iter().copied().find(|agent| agent.kept_sign_in().is_none()).unwrap();
        assert_eq!(kept(data.path(), other), None);
    }
}
