//! Where dictation goes (ADR 0168): this machine's choices in `voice.json`,
//! Scribe's keys in the keyring, and how a take in a workspace goes under
//! its rules. Scribe's own API is in [`crate::scribe`].

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use silt_workspace::{DictationEngine, Workspace, WorkspaceId};

use crate::core::{Core, CoreError};
use crate::protocol::{DictationPlan, KeptKey, VoiceSettings, VoiceSettingsView, WorkspaceVoice};

const FILE: &str = "voice.json";
/// The machine's key, where the environment gives one: for machines with no
/// keyring, and the tests.
pub(crate) const KEY_VARIABLE: &str = "SILT_ELEVENLABS_KEY";
const KEYRING: &str = "voice:elevenlabs";
/// `keys`' entry for the machine's key; a workspace's goes by its id.
const MACHINE: &str = "";

#[derive(Debug, Default, Serialize, Deserialize)]
struct Stored {
    #[serde(flatten)]
    settings: VoiceSettings,
    /// What's known of each key kept, never the key itself.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    keys: BTreeMap<String, KeptKey>,
}

fn stored(data_dir: &Path) -> Stored {
    std::fs::read(data_dir.join(FILE)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

fn save(data_dir: &Path, stored: &Stored) -> Result<(), CoreError> {
    let json = serde_json::to_vec_pretty(stored).map_err(|error| CoreError::Invalid(error.to_string()))?;
    crate::design::write_atomically(&data_dir.join(FILE), &json)
}

pub(crate) fn settings(data_dir: &Path) -> VoiceSettings {
    stored(data_dir).settings
}

/// An ISO 639-1 or 639-3 code, as Scribe takes it.
fn valid_language(code: &str) -> bool {
    (2..=3).contains(&code.len()) && code.bytes().all(|byte| byte.is_ascii_lowercase())
}

pub(crate) fn set_settings(data_dir: &Path, settings: VoiceSettings) -> Result<(), CoreError> {
    if let Some(language) = settings.language.as_deref().filter(|language| !valid_language(language)) {
        return Err(CoreError::Invalid(format!("{language} isn't a language code, such as en or deu")));
    }
    let mut all = stored(data_dir);
    all.settings = settings;
    save(data_dir, &all)
}

fn keyring_name(workspace: Option<&WorkspaceId>) -> String {
    workspace.map_or_else(|| KEYRING.to_owned(), |id| format!("{KEYRING}:{}", id.as_str()))
}

fn entry(workspace: Option<&WorkspaceId>) -> &str {
    workspace.map_or(MACHINE, WorkspaceId::as_str)
}

fn env_key() -> Option<String> {
    std::env::var(KEY_VARIABLE).ok().map(|key| key.trim().to_owned()).filter(|key| !key.is_empty())
}

/// The key Scribe uses for the machine, or for `workspace` where it keeps
/// its own. Reads the keyring, which can block.
pub(crate) fn key(workspace: Option<&WorkspaceId>) -> Option<String> {
    if workspace.is_none()
        && let Some(key) = env_key()
    {
        return Some(key);
    }
    silt_os::secret(&keyring_name(workspace)).ok().flatten()
}

/// Whether a key is kept for the machine or `workspace`, from what was
/// written down when it was, so asking never waits on the keyring.
fn kept(stored: &Stored, workspace: Option<&WorkspaceId>) -> bool {
    (workspace.is_none() && env_key().is_some()) || stored.keys.contains_key(entry(workspace))
}

/// What tells keys apart without showing them.
fn tail(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    chars[chars.len().saturating_sub(4)..].iter().collect()
}

/// Keeps `key` in the keyring for the machine or `workspace`, or forgets it.
pub(crate) fn keep_key(data_dir: &Path, workspace: Option<&WorkspaceId>, key: Option<&str>, now: u64) -> Result<(), CoreError> {
    silt_os::set_secret(&keyring_name(workspace), key)
        .map_err(|error| CoreError::Invalid(format!("the keyring refused it: {error}")))?;
    let mut all = stored(data_dir);
    match key {
        Some(key) => all.keys.insert(entry(workspace).to_owned(), KeptKey { tail: tail(key), checked: now }),
        None => all.keys.remove(entry(workspace)),
    };
    save(data_dir, &all)
}

/// How a take in `workspace` goes, with the machine's choices and whether
/// it's offline.
fn plan(workspace: &Workspace, rules: &silt_workspace::Rules<'_>, stored: &Stored, offline: bool) -> DictationPlan {
    let refused = |engine| rules.check_dictation(engine).err().map(|refusal| refusal.message());
    let own_key = workspace.dictation.own_key;
    DictationPlan {
        workspace: workspace.id.as_str().to_owned(),
        workspace_name: workspace.name.clone(),
        engine: workspace.dictation.engine_or(stored.settings.engine),
        refused_local: refused(DictationEngine::Local),
        refused_elevenlabs: refused(DictationEngine::Elevenlabs),
        offline,
        own_key,
        key: kept(stored, own_key.then_some(&workspace.id)),
    }
}

impl Core {
    /// The workspace a take is in: its thread's, the one named, or the
    /// default.
    fn voice_workspace(&self, thread: Option<&str>, workspace: Option<&str>) -> Result<Workspace, CoreError> {
        if let Some(thread) = thread {
            let thread = self.find_thread(thread)?;
            let family = self.threads.get(&thread).map(|record| record.family);
            return Ok(match family {
                Some(family) => self.family_workspace(family),
                None => self.workspaces().default_workspace().clone(),
            });
        }
        let all = self.workspaces();
        match workspace {
            Some(id) => {
                let id = WorkspaceId::new(id).map_err(|error| CoreError::Invalid(error.to_string()))?;
                all.get(&id).cloned().ok_or_else(|| CoreError::Invalid(format!("there's no workspace {}", id.as_str())))
            }
            None => Ok(all.default_workspace().clone()),
        }
    }

    pub(crate) fn dictation_plan(&self, thread: Option<&str>, workspace: Option<&str>) -> Result<DictationPlan, CoreError> {
        let workspace = self.voice_workspace(thread, workspace)?;
        let offline = crate::network::allowed(&self.data_dir).offline;
        Ok(plan(&workspace, &self.rules(&workspace), &stored(&self.data_dir), offline))
    }

    pub(crate) fn voice_settings_view(&self) -> VoiceSettingsView {
        let stored = stored(&self.data_dir);
        let workspaces = self
            .workspaces()
            .workspaces
            .iter()
            .map(|workspace| {
                let rules = self.rules(workspace);
                let refused = |engine| rules.check_dictation(engine).err().map(|refusal| refusal.message());
                WorkspaceVoice {
                    id: workspace.id.as_str().to_owned(),
                    name: workspace.name.clone(),
                    dictation: workspace.dictation.clone(),
                    key: stored.keys.get(workspace.id.as_str()).cloned(),
                    refused_local: refused(DictationEngine::Local),
                    refused_elevenlabs: refused(DictationEngine::Elevenlabs),
                }
            })
            .collect();
        VoiceSettingsView {
            settings: stored.settings.clone(),
            key: stored.keys.get(MACHINE).cloned(),
            key_env: env_key().is_some(),
            offline: crate::network::allowed(&self.data_dir).offline,
            workspaces,
        }
    }

    /// Keeps or forgets Scribe's key for the machine or a workspace here.
    pub(crate) fn set_voice_key(&self, workspace: Option<&str>, key: Option<&str>) -> Result<&'static str, CoreError> {
        let workspace = match workspace {
            Some(id) => Some(self.voice_workspace(None, Some(id))?.id),
            None => None,
        };
        let key = key.map(str::trim).filter(|key| !key.is_empty());
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_secs());
        keep_key(&self.data_dir, workspace.as_ref(), key, now)?;
        Ok(if key.is_some() { "key kept" } else { "key forgotten" })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use silt_workspace::{OrgPolicy, Policy, Rules, WorkspaceDictation};

    use super::*;

    fn work(dictation: WorkspaceDictation) -> Workspace {
        Workspace { dictation, ..Workspace::new(WorkspaceId::new("work").expect("an id"), "Work") }
    }

    #[test]
    fn a_take_uses_the_workspaces_engine_and_names_what_its_rules_refuse() {
        let stored = Stored {
            settings: VoiceSettings { engine: DictationEngine::Elevenlabs, language: None },
            keys: BTreeMap::from([(MACHINE.to_owned(), KeptKey { tail: "3f9a".into(), checked: 1 })]),
        };
        let workspace = work(WorkspaceDictation::default());
        let org = OrgPolicy {
            org: "acme".into(),
            server: "https://silt.acme.dev".into(),
            policy: Policy { dictation: Some(BTreeSet::from([DictationEngine::Local])), ..Policy::default() },
        };
        let rules = Rules { workspace: "Work", local: &workspace.policy, org: Some(Ok(&org)) };
        let plan = plan(&workspace, &rules, &stored, false);
        assert_eq!(plan.engine, DictationEngine::Elevenlabs, "the machine's, as Work sets none");
        assert!(plan.key && !plan.own_key);
        assert_eq!(plan.refused_local, None);
        assert!(plan.refused(DictationEngine::Elevenlabs).is_some_and(|why| why.contains("acme's policy")));

        let own = work(WorkspaceDictation { engine: Some(DictationEngine::Elevenlabs), own_key: true });
        let open = Rules { workspace: "Work", local: &own.policy, org: None };
        let plan = super::plan(&own, &open, &stored, true);
        assert!(plan.own_key && !plan.key, "Work keeps no key of its own yet");
        assert!(plan.offline && plan.refused_elevenlabs.is_none());
    }

    #[test]
    fn settings_keep_a_language_code_and_never_a_key() {
        let dir = tempfile::tempdir().expect("a dir");
        assert_eq!(settings(dir.path()), VoiceSettings::default());
        let bad = VoiceSettings { engine: DictationEngine::Elevenlabs, language: Some("English".into()) };
        assert!(set_settings(dir.path(), bad).is_err());
        let good = VoiceSettings { engine: DictationEngine::Elevenlabs, language: Some("da".into()) };
        set_settings(dir.path(), good.clone()).expect("saved");
        assert_eq!(settings(dir.path()), good);
        let mut all = stored(dir.path());
        all.keys.insert(MACHINE.into(), KeptKey { tail: tail("sk_0123456789abcdef"), checked: 7 });
        save(dir.path(), &all).expect("saved");
        let text = std::fs::read_to_string(dir.path().join(FILE)).expect("written");
        assert!(text.contains("\"cdef\"") && !text.contains("sk_0123"), "{text}");
        assert_eq!(settings(dir.path()), good, "the keys' notes leave the settings as they were");
    }

    #[test]
    fn a_tail_is_the_last_four_characters() {
        assert_eq!(tail("sk_abcdef"), "cdef");
        assert_eq!(tail("ab"), "ab");
    }
}
