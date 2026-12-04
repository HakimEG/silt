//! Desktop grants (ADR 0161): the person grants a virtual desktop to a run
//! or a thread, and their own desktop app by app to a run. Each grant is
//! bound to its request's [`Canonical`] hash, as plugin approvals are, and
//! actions inside a granted desktop run without asking: screenshots, zooms
//! and accessibility reads as reads, input as execute. Starting a program is
//! a command, which the run's preset still decides (ADR 0114).

use serde::{Deserialize, Serialize};

use crate::Canonical;

/// A run, by the hash of its token in hex.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(transparent)]
pub struct RunKey(pub String);

/// A thread, by its id.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(transparent)]
pub struct ThreadKey(pub String);

/// An app on the person's desktop, by its window class on Linux and its
/// executable without `.exe` on Windows, such as `firefox`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(transparent)]
pub struct App(String);

impl App {
    /// Window classes compare without case, as window managers match them.
    pub fn new(class: &str) -> Self {
        Self(class.trim().to_ascii_lowercase())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Apps no agent may drive, whatever the person grants: a terminal runs
    /// anything, and Silt is where grants are given and runs are stopped.
    pub fn never(&self) -> bool {
        NEVER.contains(&self.0.as_str())
    }
}

/// Window classes, and app names or executables, lower-cased, of
/// terminals, shells and Silt itself, on macOS what grants an agent more
/// reach, and the names terminals give their accessibility trees, which
/// name apps on a Wayland session.
const NEVER: &[&str] = &[
    "silt",
    "console",
    "dev.silt.desktop",
    // macOS, by app name and by bundle id. Script Editor and Automator run
    // anything as a terminal does, and System Settings grants the privacy
    // permissions an agent's reach rests on.
    "terminal",
    "com.apple.terminal",
    "iterm2",
    "com.googlecode.iterm2",
    "warp",
    "dev.warp.warp-stable",
    "net.kovidgoyal.kitty",
    "io.alacritty",
    "com.github.wez.wezterm",
    "hyper",
    "co.zeit.hyper",
    "tabby",
    "org.tabby",
    "script editor",
    "com.apple.scripteditor2",
    "automator",
    "com.apple.automator",
    "system settings",
    "system preferences",
    "com.apple.systempreferences",
    "gnome-terminal",
    "gnome-terminal-server",
    "org.gnome.terminal",
    "org.gnome.console",
    "kgx",
    "org.gnome.ptyxis",
    "ptyxis",
    "konsole",
    "org.kde.konsole",
    "xterm",
    "uxterm",
    "urxvt",
    "rxvt",
    "st",
    "st-256color",
    "alacritty",
    "kitty",
    "foot",
    "footclient",
    "org.wezfurlong.wezterm",
    "wezterm",
    "terminator",
    "tilix",
    "com.gexperts.tilix",
    "xfce4-terminal",
    "lxterminal",
    "qterminal",
    "mate-terminal",
    "sakura",
    "terminology",
    "guake",
    "yakuake",
    "tilda",
    "cool-retro-term",
    "ghostty",
    "com.mitchellh.ghostty",
    "rio",
    "contour",
    "blackbox",
    "com.raggesilver.blackbox",
    "x-terminal-emulator",
    // Windows names apps by executable. Explorer is its shell: the taskbar,
    // Start and Run reach every program.
    "silt-desktop",
    "windowsterminal",
    "wt",
    "openconsole",
    "conhost",
    "cmd",
    "powershell",
    "powershell_ise",
    "pwsh",
    "mintty",
    "wezterm-gui",
    "explorer",
    "searchhost",
    "startmenuexperiencehost",
    "shellexperiencehost",
];

/// Whom a grant is for.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case", tag = "for")]
pub enum Scope {
    Run {
        thread: ThreadKey,
        run: RunKey,
    },
    /// Every run of the thread on this machine.
    Thread {
        thread: ThreadKey,
    },
}

impl Scope {
    fn target(&self) -> String {
        match self {
            Self::Run { thread, run } => format!("thread:{}/run:{}", thread.0, run.0),
            Self::Thread { thread } => format!("thread:{}", thread.0),
        }
    }

    fn covers(&self, run: &RunRef) -> bool {
        match self {
            Self::Run { thread, run: key } => *thread == run.thread && *key == run.run,
            Self::Thread { thread } => *thread == run.thread,
        }
    }
}

/// What a grant gives.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case", tag = "desktop")]
pub enum Granted {
    /// The thread's virtual desktop.
    Virtual,
    /// One app on the person's own desktop.
    HostApp { app: App },
}

/// What the person is asked to grant.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Request {
    pub granted: Granted,
    pub scope: Scope,
}

impl Request {
    /// The person's desktop is granted to one run only (ADR 0161).
    pub fn new(granted: Granted, scope: Scope) -> Result<Self, NotGrantable> {
        match (&granted, &scope) {
            (Granted::HostApp { app }, _) if app.never() => Err(NotGrantable::Never(app.clone())),
            (Granted::HostApp { .. }, Scope::Thread { .. }) => Err(NotGrantable::HostForThread),
            _ => Ok(Self { granted, scope }),
        }
    }

    pub fn canonical(&self) -> Canonical {
        let (tool, input) = match &self.granted {
            Granted::Virtual => ("virtual_desktop", serde_json::json!({})),
            Granted::HostApp { app } => ("host_app", serde_json::json!({ "app": app.as_str() })),
        };
        Canonical { plugin: "computer".into(), tool: tool.into(), environment: String::new(), target: self.scope.target(), input }
    }

    pub fn hash(&self) -> String {
        self.canonical().hash()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NotGrantable {
    #[error("the person's own desktop is granted to one run at a time, not to a thread")]
    HostForThread,
    #[error("{} is a terminal or Silt itself, which an agent never drives", .0.as_str())]
    Never(App),
}

/// A grant as kept: the request and the hash the person approved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Grant {
    pub request: Request,
    pub hash: String,
}

impl Grant {
    /// The person approved `hash`: it grants only if it is `request`'s.
    pub fn approved(request: Request, hash: &str) -> Result<Self, Mismatch> {
        if request.hash() != hash {
            return Err(Mismatch);
        }
        Ok(Self { hash: hash.to_owned(), request })
    }

    /// A kept grant whose request was changed since it was approved holds
    /// nothing, nor does one of an app no agent may drive.
    fn holds(&self) -> bool {
        self.request.hash() == self.hash && !matches!(&self.request.granted, Granted::HostApp { app } if app.never())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("what was approved isn't what was asked")]
pub struct Mismatch;

/// The run an action comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRef {
    pub thread: ThreadKey,
    pub run: RunKey,
}

/// What an action reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Virtual,
    /// A window of this app on the person's desktop.
    HostApp(App),
    /// The person's desktop as a whole, as a screenshot sees it.
    HostScreen,
}

/// What kind of action it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    /// A screenshot, a zoom or an accessibility read.
    Read,
    /// Pointer, keys, scrolling.
    Input,
    /// Starting a program on the desktop.
    Launch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Go,
    /// A command: the run's preset decides it, as any other.
    UnderPreset,
    /// Nothing granted covers it yet.
    Ask(Request),
    Refuse(&'static str),
}

/// The grants a machine holds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Grants {
    #[serde(default)]
    pub grants: Vec<Grant>,
}

impl Grants {
    pub fn add(&mut self, grant: Grant) {
        if !self.grants.contains(&grant) {
            self.grants.push(grant);
        }
    }

    /// Forgets the run's grants of the person's desktop, as Stop does.
    pub fn end_host(&mut self, run: &RunRef) {
        self.grants
            .retain(|grant| !(matches!(grant.request.granted, Granted::HostApp { .. }) && grant.request.scope.covers(run)));
    }

    /// Forgets a run's grants once it ends; the thread's stay.
    pub fn end_run(&mut self, run: &RunRef) {
        self.grants.retain(|grant| !matches!(&grant.request.scope, Scope::Run { .. } if grant.request.scope.covers(run)));
    }

    pub fn revoke(&mut self, hash: &str) {
        self.grants.retain(|grant| grant.hash != hash);
    }

    fn held(&self, run: &RunRef) -> impl Iterator<Item = &Granted> {
        self.grants
            .iter()
            .filter(move |grant| grant.holds() && grant.request.scope.covers(run))
            .map(|grant| &grant.request.granted)
    }

    /// The apps of the person's desktop this run may see and drive; captures
    /// black out every other window.
    pub fn apps(&self, run: &RunRef) -> Vec<&App> {
        let mut apps: Vec<&App> = self
            .held(run)
            .filter_map(|granted| match granted {
                Granted::HostApp { app } => Some(app),
                Granted::Virtual => None,
            })
            .collect();
        apps.sort();
        apps.dedup();
        apps
    }

    pub fn decide(&self, run: &RunRef, target: &Target, act: Act) -> Decision {
        let granted = match target {
            Target::Virtual => self.held(run).any(|granted| *granted == Granted::Virtual),
            Target::HostApp(app) if app.never() => return Decision::Refuse("an agent never drives a terminal or Silt"),
            Target::HostApp(app) => {
                self.held(run).any(|granted| matches!(granted, Granted::HostApp { app: held } if held == app))
            }
            Target::HostScreen => match act {
                Act::Read => !self.apps(run).is_empty(),
                Act::Input | Act::Launch => {
                    return Decision::Refuse("input on the person's desktop goes to a granted app's window");
                }
            },
        };
        match (granted, act) {
            (true, Act::Read | Act::Input) => Decision::Go,
            (true, Act::Launch) => Decision::UnderPreset,
            (false, _) => match target {
                Target::Virtual => Decision::Ask(Request {
                    granted: Granted::Virtual,
                    scope: Scope::Run { thread: run.thread.clone(), run: run.run.clone() },
                }),
                Target::HostApp(app) => Decision::Ask(Request {
                    granted: Granted::HostApp { app: app.clone() },
                    scope: Scope::Run { thread: run.thread.clone(), run: run.run.clone() },
                }),
                Target::HostScreen => Decision::Refuse("no app on the person's desktop is granted to this run"),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(thread: &str, run: &str) -> RunRef {
        RunRef { thread: ThreadKey(thread.into()), run: RunKey(run.into()) }
    }

    fn for_run(at: &RunRef) -> Scope {
        Scope::Run { thread: at.thread.clone(), run: at.run.clone() }
    }

    fn grant(granted: Granted, scope: Scope) -> Grant {
        let request = Request::new(granted, scope).expect("grantable");
        let hash = request.hash();
        Grant::approved(request, &hash).expect("its own hash")
    }

    #[test]
    fn the_hash_binds_what_is_granted_and_to_whom() {
        let one = run("t1", "r1");
        let virtual_run = Request::new(Granted::Virtual, for_run(&one)).unwrap();
        let virtual_thread = Request::new(Granted::Virtual, Scope::Thread { thread: one.thread.clone() }).unwrap();
        let firefox = Request::new(Granted::HostApp { app: App::new("Firefox") }, for_run(&one)).unwrap();
        let gimp = Request::new(Granted::HostApp { app: App::new("gimp") }, for_run(&one)).unwrap();
        let hashes = [virtual_run.hash(), virtual_thread.hash(), firefox.hash(), gimp.hash()];
        for (index, hash) in hashes.iter().enumerate() {
            assert!(!hashes[index + 1..].contains(hash), "{index}");
        }
        assert_eq!(firefox.hash(), Request::new(Granted::HostApp { app: App::new(" firefox ") }, for_run(&one)).unwrap().hash());
        assert_eq!(Grant::approved(gimp, &firefox.hash()), Err(Mismatch));
        assert_eq!(
            Request::new(Granted::HostApp { app: App::new("firefox") }, Scope::Thread { thread: one.thread }),
            Err(NotGrantable::HostForThread)
        );
    }

    #[test]
    fn inside_a_granted_desktop_actions_do_not_ask() {
        let one = run("t1", "r1");
        let mut grants = Grants::default();
        let Decision::Ask(request) = grants.decide(&one, &Target::Virtual, Act::Input) else { panic!("asks first") };
        assert_eq!(request.scope, for_run(&one));
        grants.add(Grant::approved(request.clone(), &request.hash()).unwrap());
        assert_eq!(grants.decide(&one, &Target::Virtual, Act::Read), Decision::Go);
        assert_eq!(grants.decide(&one, &Target::Virtual, Act::Input), Decision::Go);
        assert_eq!(grants.decide(&one, &Target::Virtual, Act::Launch), Decision::UnderPreset);
        assert!(matches!(grants.decide(&run("t1", "r2"), &Target::Virtual, Act::Read), Decision::Ask(_)), "another run");
        grants.end_run(&one);
        assert!(grants.grants.is_empty());
    }

    #[test]
    fn a_thread_grant_outlives_its_runs() {
        let mut grants = Grants::default();
        grants.add(grant(Granted::Virtual, Scope::Thread { thread: ThreadKey("t1".into()) }));
        grants.end_run(&run("t1", "r1"));
        assert_eq!(grants.decide(&run("t1", "r2"), &Target::Virtual, Act::Input), Decision::Go);
        assert!(matches!(grants.decide(&run("t2", "r2"), &Target::Virtual, Act::Input), Decision::Ask(_)));
        let hash = grants.grants[0].hash.clone();
        grants.revoke(&hash);
        assert!(matches!(grants.decide(&run("t1", "r2"), &Target::Virtual, Act::Input), Decision::Ask(_)));
    }

    #[test]
    fn the_persons_desktop_goes_app_by_app() {
        let one = run("t1", "r1");
        let mut grants = Grants::default();
        assert!(matches!(grants.decide(&one, &Target::HostScreen, Act::Read), Decision::Refuse(_)));
        grants.add(grant(Granted::HostApp { app: App::new("firefox") }, for_run(&one)));
        assert_eq!(grants.decide(&one, &Target::HostScreen, Act::Read), Decision::Go);
        assert!(matches!(grants.decide(&one, &Target::HostScreen, Act::Input), Decision::Refuse(_)));
        assert_eq!(grants.decide(&one, &Target::HostApp(App::new("Firefox")), Act::Input), Decision::Go);
        let Decision::Ask(asked) = grants.decide(&one, &Target::HostApp(App::new("thunderbird")), Act::Input) else {
            panic!("each app asks")
        };
        assert_eq!(asked.granted, Granted::HostApp { app: App::new("thunderbird") });
        assert_eq!(grants.apps(&one), [&App::new("firefox")]);
        assert!(matches!(grants.decide(&one, &Target::Virtual, Act::Read), Decision::Ask(_)), "the virtual desktop is its own");
    }

    #[test]
    fn terminals_and_silt_are_never_granted() {
        let one = run("t1", "r1");
        for class in [
            "Alacritty",
            "gnome-terminal-server",
            "Silt",
            "dev.silt.desktop",
            "XTerm",
            "Terminal",
            "com.apple.Terminal",
            "iTerm2",
            "System Settings",
            "WindowsTerminal",
            "pwsh",
            "explorer",
        ] {
            let app = App::new(class);
            assert!(app.never(), "{class}");
            assert_eq!(Request::new(Granted::HostApp { app: app.clone() }, for_run(&one)), Err(NotGrantable::Never(app.clone())));
            assert!(matches!(Grants::default().decide(&one, &Target::HostApp(app.clone()), Act::Read), Decision::Refuse(_)));
            let request = Request { granted: Granted::HostApp { app: app.clone() }, scope: for_run(&one) };
            let mut grants = Grants::default();
            grants.add(Grant { hash: request.hash(), request });
            assert!(grants.apps(&one).is_empty(), "{class} kept from before holds nothing");
        }
        assert!(!App::new("firefox").never());
        assert!(!App::new("Safari").never() && !App::new("com.apple.Safari").never());
        assert!(App::new("Console").never(), "a terminal's name in an accessibility tree");
    }

    #[test]
    fn stopping_the_host_desktop_drops_its_apps_only() {
        let one = run("t1", "r1");
        let mut grants = Grants::default();
        grants.add(grant(Granted::HostApp { app: App::new("firefox") }, for_run(&one)));
        grants.add(grant(Granted::HostApp { app: App::new("gimp") }, for_run(&run("t2", "r2"))));
        grants.add(grant(Granted::Virtual, for_run(&one)));
        grants.end_host(&one);
        assert!(grants.apps(&one).is_empty());
        assert_eq!(grants.apps(&run("t2", "r2")), [&App::new("gimp")]);
        assert_eq!(grants.decide(&one, &Target::Virtual, Act::Input), Decision::Go);
    }

    #[test]
    fn a_kept_grant_changed_after_approval_holds_nothing() {
        let one = run("t1", "r1");
        let mut grants = Grants::default();
        let mut changed = grant(Granted::HostApp { app: App::new("firefox") }, for_run(&one));
        changed.request.granted = Granted::HostApp { app: App::new("thunderbird") };
        grants.add(changed);
        assert!(matches!(grants.decide(&one, &Target::HostApp(App::new("thunderbird")), Act::Input), Decision::Ask(_)));
        assert!(grants.apps(&one).is_empty());
    }

    #[test]
    fn grants_read_back() {
        let mut grants = Grants::default();
        grants.add(grant(Granted::HostApp { app: App::new("firefox") }, for_run(&run("t1", "r1"))));
        grants.add(grant(Granted::Virtual, Scope::Thread { thread: ThreadKey("t1".into()) }));
        let json = serde_json::to_string(&grants).unwrap();
        assert_eq!(serde_json::from_str::<Grants>(&json).unwrap(), grants);
        assert!(json.contains(r#""granted":{"desktop":"host_app","app":"firefox"}"#), "{json}");
    }
}
