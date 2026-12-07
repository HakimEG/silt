//! Where a workspace's dictation goes (ADR 0168): the engine it chooses,
//! and the key Scribe uses there. Which engines it may use is a rule, in
//! [`crate::Policy`].

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// What turns speech into text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum DictationEngine {
    /// `silt-voice`'s model, on this machine (ADR 0061).
    #[default]
    Local,
    /// ElevenLabs' Scribe, which the voice is sent to.
    Elevenlabs,
}

impl DictationEngine {
    pub const ALL: [Self; 2] = [Self::Local, Self::Elevenlabs];

    /// As rules and the CLI name it.
    pub fn key(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Elevenlabs => "elevenlabs",
        }
    }

    /// As people call it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Local => "dictation on this machine",
            Self::Elevenlabs => "ElevenLabs Scribe",
        }
    }
}

impl fmt::Display for DictationEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.key())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0} isn't a dictation engine: local or elevenlabs")]
pub struct UnknownEngine(String);

impl FromStr for DictationEngine {
    type Err = UnknownEngine;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::ALL.into_iter().find(|engine| engine.key() == name.trim()).ok_or_else(|| UnknownEngine(name.to_owned()))
    }
}

/// A workspace's own dictation, which the machine's choices fill in where
/// it sets none. A choice, not a rule: what its rules refuse stays refused.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct WorkspaceDictation {
    /// The machine's when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<DictationEngine>,
    /// Scribe uses a key kept for this workspace, rather than the machine's.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub own_key: bool,
}

impl WorkspaceDictation {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// The engine a take here uses, given the machine's.
    pub fn engine_or(&self, machine: DictationEngine) -> DictationEngine {
        self.engine.unwrap_or(machine)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engines_are_named_as_rules_write_them() {
        for engine in DictationEngine::ALL {
            assert_eq!(engine.key().parse::<DictationEngine>(), Ok(engine));
            assert_eq!(serde_json::to_string(&engine).expect("json"), format!("\"{}\"", engine.key()));
        }
        assert!("whisper".parse::<DictationEngine>().is_err());
    }

    #[test]
    fn a_workspace_takes_the_machines_engine_unless_it_chooses() {
        assert_eq!(WorkspaceDictation::default().engine_or(DictationEngine::Elevenlabs), DictationEngine::Elevenlabs);
        let own = WorkspaceDictation { engine: Some(DictationEngine::Local), own_key: false };
        assert_eq!(own.engine_or(DictationEngine::Elevenlabs), DictationEngine::Local);
        assert_eq!(serde_json::to_string(&WorkspaceDictation::default()).expect("json"), "{}");
    }
}
