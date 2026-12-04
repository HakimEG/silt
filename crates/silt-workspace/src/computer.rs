//! The rules for computer use (ADR 0161): which desktop a workspace's agents
//! may drive, in which family's format, and whether a CLI's own computer use
//! or synced screenshots are allowed. Each is the person's choice, off by
//! default; an org's policy can only cap or refuse it.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::{AgentKey, Policy};

/// Which desktop agents may drive, from least to most.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum Computer {
    #[default]
    Off,
    /// A virtual desktop per thread, in a sandbox of its own.
    Virtual,
    /// The person's own desktop too, app by app.
    Host,
}

impl Computer {
    pub const ALL: [Self; 3] = [Self::Off, Self::Virtual, Self::Host];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Virtual => "virtual",
            Self::Host => "host",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|computer| computer.as_str() == name)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Virtual => "A virtual desktop",
            Self::Host => "Your desktop too",
        }
    }
}

impl fmt::Display for Computer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Whose native computer-use format the `computer` MCP server mirrors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum ComputerProfile {
    Claude,
    #[serde(rename = "openai")]
    #[cfg_attr(feature = "ts", ts(rename = "openai"))]
    OpenAi,
    Gemini,
    /// For models trained on none of the others.
    Agnostic,
}

impl ComputerProfile {
    pub const ALL: [Self; 4] = [Self::Claude, Self::OpenAi, Self::Gemini, Self::Agnostic];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::OpenAi => "openai",
            Self::Gemini => "gemini",
            Self::Agnostic => "agnostic",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|profile| profile.as_str() == name)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::OpenAi => "OpenAI",
            Self::Gemini => "Gemini",
            Self::Agnostic => "Agnostic",
        }
    }

    /// The profile a model was trained on, when Silt knows its family.
    pub fn of_model(model: &str) -> Option<Self> {
        let model = model.to_ascii_lowercase();
        // A local model is open-weight, whichever agent runs it (ADR 0092).
        if model.starts_with("local:") {
            return Some(Self::Agnostic);
        }
        let name = model.rsplit('/').next().unwrap_or(&model);
        if ["claude", "opus", "sonnet", "haiku", "fable"].iter().any(|family| name.contains(family)) {
            Some(Self::Claude)
        } else if name.starts_with("gpt") || name.contains("codex") || is_o_series(name) {
            Some(Self::OpenAi)
        } else if name.contains("gemini") {
            Some(Self::Gemini)
        } else {
            None
        }
    }

    /// The profile for an agent whose model Silt doesn't know, by its rule
    /// key or by its CLI adapter's or ACP registry id (`claude-acp`).
    pub fn of_agent(agent: &AgentKey) -> Self {
        match crate::agent_key(agent.as_str()).as_str() {
            "claude" => Self::Claude,
            "codex" => Self::OpenAi,
            "gemini" | "agy" => Self::Gemini,
            _ => Self::Agnostic,
        }
    }

    /// `auto`: by the model's family when known, else by the agent.
    pub fn auto(agent: &AgentKey, model: Option<&str>) -> Self {
        model.and_then(Self::of_model).unwrap_or_else(|| Self::of_agent(agent))
    }
}

fn is_o_series(name: &str) -> bool {
    name.strip_prefix('o').and_then(|rest| rest.chars().next()).is_some_and(|digit| digit.is_ascii_digit())
}

impl fmt::Display for ComputerProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// A desktop a run may be given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Desktop {
    Virtual,
    Host,
}

/// What a run gets for computer use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunComputer {
    Off,
    /// The `computer` MCP server, in `profile`'s format, on the desktops up
    /// to `most`.
    Silt {
        most: Desktop,
        profile: ComputerProfile,
    },
    /// The CLI's own computer use, and no `computer` server.
    Builtin,
}

/// The computer rules in effect: the person's choices as the caps allow.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ComputerRules {
    pub computer: Computer,
    /// The highest a person may choose.
    pub most: Computer,
    /// `auto` when unset.
    pub profile: Option<ComputerProfile>,
    pub builtin: bool,
    /// Whether the person may turn on the CLI's own computer use.
    pub builtin_allowed: bool,
    pub sync_screenshots: bool,
    pub sync_screenshots_allowed: bool,
}

impl ComputerRules {
    pub fn of(policy: &Policy) -> Self {
        let most = policy.max_computer.unwrap_or(Computer::Host);
        // A CLI's own computer use drives the person's desktop under the
        // CLI's rules, so it needs what the host desktop would.
        let builtin_allowed = !policy.refuse_computer_builtin && most == Computer::Host;
        let sync_screenshots_allowed = !policy.refuse_screenshot_sync;
        Self {
            computer: policy.computer.unwrap_or_default().min(most),
            most,
            profile: policy.computer_profile,
            builtin: policy.computer_builtin && builtin_allowed,
            builtin_allowed,
            sync_screenshots: policy.computer_sync_screenshots && sync_screenshots_allowed,
            sync_screenshots_allowed,
        }
    }

    /// Whether a thread may add computer use: the rules say what threads
    /// may turn on, and only a thread's own choice turns it on (ADR 0161).
    pub fn allows_adding(&self) -> bool {
        self.computer != Computer::Off || self.builtin
    }

    /// The rules for a run in a thread that has, or hasn't, added computer
    /// use: without it, nothing, whatever the workspace allows.
    #[must_use]
    pub fn for_thread(self, added: bool) -> Self {
        if added { self } else { Self { computer: Computer::Off, builtin: false, ..self } }
    }

    /// What one run gets. A sandboxed run never reaches the person's own
    /// desktop, nor a CLI's own computer use, which drives it (ADR 0161).
    pub fn for_run(&self, agent: &AgentKey, model: Option<&str>, sandboxed: bool) -> RunComputer {
        if self.builtin && !sandboxed {
            return RunComputer::Builtin;
        }
        let most = match self.computer {
            Computer::Off => return RunComputer::Off,
            Computer::Host if !sandboxed => Desktop::Host,
            Computer::Virtual | Computer::Host => Desktop::Virtual,
        };
        RunComputer::Silt { most, profile: self.profile.unwrap_or_else(|| ComputerProfile::auto(agent, model)) }
    }

    pub fn summary(&self) -> String {
        let mut parts = vec![match self.computer {
            Computer::Off => "computer use off".to_owned(),
            computer => format!(
                "computer use: {}, {} format",
                computer.label().to_lowercase(),
                self.profile.map_or("each model's own", ComputerProfile::label)
            ),
        }];
        if self.builtin {
            parts.push("the CLI's own computer use".into());
        }
        if self.sync_screenshots {
            parts.push("screenshots synced".into());
        }
        parts.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(key: &str) -> AgentKey {
        AgentKey::new(key)
    }

    #[test]
    fn off_unless_the_person_turns_it_on() {
        let rules = ComputerRules::of(&Policy::default());
        assert_eq!(rules.computer, Computer::Off);
        assert!(!rules.builtin && !rules.sync_screenshots);
        assert_eq!(rules.for_run(&agent("claude"), None, false), RunComputer::Off);
    }

    #[test]
    fn an_org_only_caps_and_refuses() {
        let mine = Policy {
            computer: Some(Computer::Host),
            computer_builtin: true,
            computer_sync_screenshots: true,
            ..Policy::default()
        };
        let org = Policy {
            computer: Some(Computer::Host),
            computer_builtin: true,
            computer_sync_screenshots: true,
            max_computer: Some(Computer::Virtual),
            refuse_screenshot_sync: true,
            ..Policy::default()
        };
        let both = ComputerRules::of(&mine.stricter(&org.as_org()));
        assert_eq!(both.computer, Computer::Virtual);
        assert!(!both.builtin, "a CLI's own drives the host desktop, which the cap refuses");
        assert!(!both.sync_screenshots);
        assert_eq!(mine.stricter(&org.as_org()), org.as_org().stricter(&mine));

        let unset = ComputerRules::of(&Policy::default().stricter(&org.as_org()));
        assert_eq!(unset.computer, Computer::Off, "an org's policy turns nothing on");
        assert!(!unset.builtin && !unset.sync_screenshots);

        let silent = ComputerRules::of(&mine.stricter(&Policy::default()));
        assert_eq!(silent.computer, Computer::Host, "an org that says nothing restricts nothing");
        assert!(silent.builtin && silent.sync_screenshots);
    }

    #[test]
    fn an_orgs_profile_holds() {
        let mine = Policy { computer_profile: Some(ComputerProfile::Claude), ..Policy::default() };
        let org = Policy { computer_profile: Some(ComputerProfile::Agnostic), ..Policy::default() };
        assert_eq!(mine.stricter(&org).computer_profile, Some(ComputerProfile::Agnostic));
        assert_eq!(mine.stricter(&Policy::default()).computer_profile, Some(ComputerProfile::Claude));
    }

    #[test]
    fn a_thread_gets_nothing_until_it_adds_it() {
        let rules = ComputerRules::of(&Policy { computer: Some(Computer::Host), computer_builtin: true, ..Policy::default() });
        assert!(rules.allows_adding());
        assert_eq!(rules.for_thread(false).for_run(&agent("claude"), None, false), RunComputer::Off);
        assert_eq!(rules.for_thread(true).for_run(&agent("claude"), None, false), RunComputer::Builtin);
        let virtual_ = ComputerRules::of(&Policy { computer: Some(Computer::Virtual), ..Policy::default() });
        assert_eq!(
            virtual_.for_thread(true).for_run(&agent("codex"), None, false),
            RunComputer::Silt { most: Desktop::Virtual, profile: ComputerProfile::OpenAi }
        );
        let off = ComputerRules::of(&Policy::default());
        assert!(!off.allows_adding());
        assert_eq!(off.for_thread(true).for_run(&agent("claude"), None, false), RunComputer::Off, "the rules still hold");
    }

    #[test]
    fn a_sandboxed_run_gets_the_virtual_desktop_only() {
        let rules = ComputerRules::of(&Policy { computer: Some(Computer::Host), computer_builtin: true, ..Policy::default() });
        assert_eq!(rules.for_run(&agent("claude"), None, false), RunComputer::Builtin);
        assert_eq!(
            rules.for_run(&agent("claude"), None, true),
            RunComputer::Silt { most: Desktop::Virtual, profile: ComputerProfile::Claude }
        );
        let silt = ComputerRules { builtin: false, ..rules };
        assert_eq!(
            silt.for_run(&agent("codex"), None, false),
            RunComputer::Silt { most: Desktop::Host, profile: ComputerProfile::OpenAi }
        );
        let builtin_only = ComputerRules::of(&Policy { computer_builtin: true, ..Policy::default() });
        assert_eq!(builtin_only.for_run(&agent("claude"), None, true), RunComputer::Off);
    }

    #[test]
    fn auto_goes_by_the_model_then_the_agent() {
        let cases = [
            ("claude", None, ComputerProfile::Claude),
            ("codex", None, ComputerProfile::OpenAi),
            ("gemini", None, ComputerProfile::Gemini),
            ("agy", None, ComputerProfile::Gemini),
            ("copilot", None, ComputerProfile::Agnostic),
            ("opencode", Some("anthropic/claude-sonnet-5-5"), ComputerProfile::Claude),
            ("copilot", Some("gpt-6.1"), ComputerProfile::OpenAi),
            ("opencode", Some("o4-mini"), ComputerProfile::OpenAi),
            ("opencode", Some("google/gemini-3-pro"), ComputerProfile::Gemini),
            ("claude", Some("local:qwen3-vl"), ComputerProfile::Agnostic),
            ("opencode", Some("ollama/llava"), ComputerProfile::Agnostic),
            ("claude", Some("some-new-model"), ComputerProfile::Claude),
        ];
        let registry = [
            ("claude-acp", ComputerProfile::Claude),
            ("codex-acp", ComputerProfile::OpenAi),
            ("gemini", ComputerProfile::Gemini),
            ("antigravity-acp", ComputerProfile::Gemini),
            ("github-copilot-cli", ComputerProfile::Agnostic),
            ("qudiks-acp", ComputerProfile::Agnostic),
            ("local", ComputerProfile::Agnostic),
            ("goose", ComputerProfile::Agnostic),
        ];
        for (id, profile) in registry {
            assert_eq!(ComputerProfile::of_agent(&agent(id)), profile, "{id}");
        }
        for (key, model, profile) in cases {
            assert_eq!(ComputerProfile::auto(&agent(key), model), profile, "{key} on {model:?}");
        }
        let chosen = ComputerRules::of(&Policy {
            computer: Some(Computer::Virtual),
            computer_profile: Some(ComputerProfile::Agnostic),
            ..Policy::default()
        });
        assert_eq!(
            chosen.for_run(&agent("claude"), Some("claude-opus-5-5"), true),
            RunComputer::Silt { most: Desktop::Virtual, profile: ComputerProfile::Agnostic }
        );
    }

    #[test]
    fn names_read_back() {
        for computer in Computer::ALL {
            assert_eq!(Computer::parse(computer.as_str()), Some(computer));
            assert_eq!(serde_json::to_value(computer).unwrap(), computer.as_str());
        }
        for profile in ComputerProfile::ALL {
            assert_eq!(ComputerProfile::parse(profile.as_str()), Some(profile));
            assert_eq!(serde_json::to_value(profile).unwrap(), profile.as_str());
        }
        let policy =
            Policy { computer: Some(Computer::Virtual), computer_profile: Some(ComputerProfile::OpenAi), ..Policy::default() };
        let json = serde_json::to_string(&policy).unwrap();
        assert_eq!(json, r#"{"computer":"virtual","computer_profile":"openai"}"#);
        assert_eq!(serde_json::from_str::<Policy>(&json).unwrap(), policy);
    }
}
