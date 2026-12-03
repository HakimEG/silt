//! Each WSL distribution's UI as last found, kept across launches. Finding
//! it with `silt open` runs the person's login shell in the distribution,
//! which can take a second, while asking a kept address takes milliseconds.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use tauri::Url;

use crate::backends::{Backend, Target};
use crate::daemon;

/// The file in the app's local data dir that keeps them. It holds the
/// daemons' lasting tokens, so it's in the local one: the roaming one can
/// follow the person to other computers.
pub const FILE: &str = "uis.json";

/// How long a kept address may take to answer before it's found again.
const WAIT: Duration = Duration::from_millis(500);

pub struct Remembered {
    file: Option<PathBuf>,
    uis: Mutex<BTreeMap<String, Url>>,
}

impl Remembered {
    pub fn load(file: Option<PathBuf>) -> Self {
        let uis = file.as_deref().and_then(|file| fs::read_to_string(file).ok()).map(|text| parse(&text)).unwrap_or_default();
        Self { file, uis: Mutex::new(uis) }
    }

    /// The target's UI as last found, if it still answers its token.
    pub fn answering(&self, target: &Target) -> Option<Url> {
        if !kept_for(target) {
            return None;
        }
        let ui = self.uis.lock().expect("lock").get(&target.backend.id()).cloned()?;
        daemon::answers(&ui, WAIT).then_some(ui)
    }

    pub fn keep(&self, target: &Target, ui: &Url) {
        if !kept_for(target) {
            return;
        }
        let text = {
            let mut uis = self.uis.lock().expect("lock");
            if uis.get(&target.backend.id()) == Some(ui) {
                return;
            }
            uis.insert(target.backend.id(), ui.clone());
            serialize(&uis)
        };
        let Some(file) = &self.file else {
            return;
        };
        if let Err(error) = file.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| fs::write(file, text)) {
            eprintln!("silt-desktop: could not remember {}'s UI: {error}", target.backend.label());
        }
    }
}

/// Only a distribution's is kept, as only finding its UI is slow, and only
/// its UI for no project: `silt open` in a project answers with its page.
fn kept_for(target: &Target) -> bool {
    matches!(target.backend, Backend::Wsl(_)) && target.project.is_none()
}

/// The kept addresses, leaving out any that isn't a distribution's local UI
/// with its token: the file is the person's to edit.
fn parse(text: &str) -> BTreeMap<String, Url> {
    let Ok(serde_json::Value::Object(entries)) = serde_json::from_str(text) else {
        return BTreeMap::new();
    };
    entries
        .into_iter()
        .filter(|(id, _)| matches!(Backend::parse(id), Some(Backend::Wsl(_))))
        .filter_map(|(id, ui)| Some((id, daemon::web_url(ui.as_str()?).ok()?)))
        .collect()
}

fn serialize(uis: &BTreeMap<String, Url>) -> String {
    let entries: serde_json::Map<String, serde_json::Value> =
        uis.iter().map(|(id, ui)| (id.clone(), serde_json::Value::String(ui.to_string()))).collect();
    serde_json::to_string_pretty(&entries).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_distributions_local_ui_with_its_token_is_kept() {
        let text = r#"{
            "wsl:Ubuntu": "http://127.0.0.1:4321/#token=abc",
            "wsl:Debian": "http://example.com:4321/#token=abc",
            "wsl:Alpine": "http://127.0.0.1:4321/",
            "native": "http://127.0.0.1:4321/#token=abc",
            "wsl:Fedora": 7
        }"#;
        let uis = parse(text);
        assert_eq!(uis.keys().collect::<Vec<_>>(), ["wsl:Ubuntu"]);
        assert_eq!(parse(&serialize(&uis)), uis);
        assert!(parse("not json").is_empty());
    }

    #[test]
    fn only_a_distributions_ui_for_no_project_is_kept() {
        let wsl = Target { backend: Backend::Wsl("Ubuntu".into()), ..Target::default() };
        assert!(kept_for(&wsl));
        assert!(!kept_for(&Target { project: Some("/home/me/repo".into()), ..wsl }));
        assert!(!kept_for(&Target::default()));
    }

    #[test]
    fn a_kept_address_that_no_longer_answers_is_not_used() {
        let dir = std::env::temp_dir().join(format!("silt-desktop-remembered-{}", std::process::id()));
        let free = std::net::TcpListener::bind("127.0.0.1:0").expect("bind").local_addr().expect("addr").port();
        let ui = Url::parse(&format!("http://127.0.0.1:{free}/#token=abc")).expect("url");
        let target = Target { backend: Backend::Wsl("Ubuntu".into()), ..Target::default() };
        let remembered = Remembered::load(Some(dir.join(FILE)));
        remembered.keep(&target, &ui);
        let again = Remembered::load(Some(dir.join(FILE)));
        assert_eq!(again.uis.lock().expect("lock").get("wsl:Ubuntu"), Some(&ui));
        assert_eq!(again.answering(&target), None);
        fs::remove_dir_all(&dir).expect("cleaned up");
    }
}
