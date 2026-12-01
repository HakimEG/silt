//! How each WSL distribution's daemon stands as the app brings it up, which
//! the page shows as it shows a machine over SSH (ADR 0160): starting the
//! distribution, then Silt, then connected, or why it couldn't start.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Standing {
    /// Not brought up by this app yet, or stopped since.
    #[default]
    Idle,
    Starting(Step),
    Connected,
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// WSL boots the distribution, and its VM first if it's down.
    Distribution,
    /// Its daemon starts, through the person's login shell.
    Silt,
}

impl Step {
    fn said(self) -> &'static str {
        match self {
            Self::Distribution => "starting the distribution",
            Self::Silt => "starting Silt",
        }
    }
}

#[derive(Default)]
pub struct Distributions {
    standing: Mutex<HashMap<String, Standing>>,
    /// One bring-up per distribution at a time: the launch, the window and
    /// the gathering of threads wait on the same one.
    gates: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl Distributions {
    /// Notes how the distribution stands, and whether that changed.
    pub fn set(&self, distribution: &str, standing: Standing) -> bool {
        self.standing.lock().expect("lock").insert(distribution.to_owned(), standing.clone()) != Some(standing)
    }

    pub fn standing(&self, distribution: &str) -> Standing {
        self.standing.lock().expect("lock").get(distribution).cloned().unwrap_or_default()
    }

    /// The lock a bring-up of the distribution holds.
    pub fn gate(&self, distribution: &str) -> Arc<Mutex<()>> {
        self.gates.lock().expect("lock").entry(distribution.to_owned()).or_default().clone()
    }
}

/// The fields the page reads of a machine's connection, for a distribution.
pub fn fields(standing: &Standing) -> serde_json::Value {
    let (state, step, reason) = match standing {
        Standing::Idle => ("idle", None, None),
        Standing::Starting(step) => ("connecting", Some(step.said()), None),
        Standing::Connected => ("connected", None, None),
        Standing::Failed(reason) => ("failed", None, Some(reason.as_str())),
    };
    serde_json::json!({ "state": state, "step": step, "reason": reason })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_distribution_reads_as_a_machine_does() {
        use serde_json::json;
        let read = |standing: Standing| fields(&standing);
        assert_eq!(read(Standing::Idle), json!({ "state": "idle", "step": null, "reason": null }));
        assert_eq!(
            read(Standing::Starting(Step::Distribution)),
            json!({ "state": "connecting", "step": "starting the distribution", "reason": null })
        );
        assert_eq!(
            read(Standing::Starting(Step::Silt)),
            json!({ "state": "connecting", "step": "starting Silt", "reason": null })
        );
        assert_eq!(read(Standing::Connected), json!({ "state": "connected", "step": null, "reason": null }));
        assert_eq!(read(Standing::Failed("no silt".into())), json!({ "state": "failed", "step": null, "reason": "no silt" }));
    }

    #[test]
    fn only_a_change_is_told() {
        let distributions = Distributions::default();
        assert_eq!(distributions.standing("Ubuntu"), Standing::Idle);
        assert!(distributions.set("Ubuntu", Standing::Starting(Step::Distribution)));
        assert!(!distributions.set("Ubuntu", Standing::Starting(Step::Distribution)));
        assert!(distributions.set("Ubuntu", Standing::Connected));
        assert_eq!(distributions.standing("Ubuntu"), Standing::Connected);
        assert!(Arc::ptr_eq(&distributions.gate("Ubuntu"), &distributions.gate("Ubuntu")));
    }
}
