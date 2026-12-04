//! The person's own desktop on Windows: the rules X11's follows, with apps
//! named by executable, such as `firefox`, and their UI Automation trees
//! read only for the apps the person allowed.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;
use silt_access::computer::App;
use silt_computer::host::Stacked;
use silt_computer::{AxNode, AxVerb, Capture, Computer, Display, Input, OsPoint, Profile, Session, Window};
use silt_os::win32::{Acted, Desktop, EscapeWatch, TopWindow};

use crate::CoreError;

const NOT_GRANTED: &str = "That isn't a window of an app the person allowed; it's black in your screenshots.";

/// The desktop, the machine's lock and the Escape watch, for a run that
/// drives it.
pub(super) fn start(held: impl FnOnce() + Send + 'static) -> Result<(Desktop, std::fs::File, EscapeWatch), String> {
    let lock = machine_lock()?;
    let desktop = Desktop::open().map_err(|error| error.to_string())?;
    let watch = EscapeWatch::start(held).map_err(|error| error.to_string())?;
    Ok((desktop, lock, watch))
}

/// One run at a time on this machine, across every Silt this user runs:
/// a lock on a file in their temporary directory, held while the run
/// drives the desktop.
fn machine_lock() -> Result<std::fs::File, String> {
    let path = std::env::temp_dir().join("silt-desktop.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|error| format!("can't make the desktop's lock {}: {error}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => {
            Err("another Silt on this machine is driving its desktop; one run at a time does".into())
        }
        Err(std::fs::TryLockError::Error(error)) => Err(format!("can't lock the desktop: {error}")),
    }
}

/// The apps with windows on the desktop now, with their windows' titles.
pub(super) fn open_apps() -> Result<Vec<(String, Vec<String>)>, String> {
    let desktop = Desktop::open().map_err(|error| error.to_string())?;
    let stack = desktop.stack().map_err(|error| error.to_string())?;
    Ok(apps_of(&stack))
}

/// Windows grouped by app, topmost first, without those whose process
/// couldn't be read.
fn apps_of(stack: &[TopWindow]) -> Vec<(String, Vec<String>)> {
    let mut apps: Vec<(String, Vec<String>)> = Vec::new();
    for window in stack.iter().rev().filter(|window| !window.app.is_empty()) {
        let title = Some(window.title.clone()).filter(|title| !title.is_empty());
        match apps.iter_mut().find(|(app, _)| App::new(app) == App::new(&window.app)) {
            Some((_, titles)) => titles.extend(title.filter(|title| !titles.contains(title))),
            None => apps.push((window.app.clone(), title.into_iter().collect())),
        }
    }
    apps
}

/// A computer call through the run's session for `profile`.
pub(super) fn call(
    mut computer: HostComputer<'_>,
    sessions: &mut HashMap<Profile, Session>,
    profile: Profile,
    tool: &str,
    arguments: &Value,
) -> Result<Value, CoreError> {
    let session = sessions
        .entry(profile)
        .or_insert_with(|| Session::new(computer.display(), silt_computer::DEFAULT_CANVAS, profile.grid()));
    let result = match profile.parse(tool, arguments, session.frame(), silt_computer::Target::Desktop) {
        Ok(call) => {
            let outcome = session.run(&mut computer, &call.actions, profile.lists_windows(tool));
            profile.answer(&call, &outcome, session.frame())
        }
        Err(error) => profile.invalid(tool, &error),
    };
    serde_json::to_value(result).map_err(|error| CoreError::Invalid(error.to_string()))
}

fn granted(apps: &[App], app: &str) -> bool {
    let app = App::new(app);
    !app.never() && apps.contains(&app)
}

/// The person's desktop, kept to the granted apps.
pub(super) struct HostComputer<'a> {
    desktop: &'a Desktop,
    apps: &'a [App],
    stopped: &'a AtomicBool,
}

impl<'a> HostComputer<'a> {
    pub(super) const fn new(desktop: &'a Desktop, apps: &'a [App], stopped: &'a AtomicBool) -> Self {
        Self { desktop, apps, stopped }
    }

    fn still_on(&self) -> Result<(), String> {
        if self.stopped.load(Ordering::SeqCst) {
            return Err("The person stopped your use of their desktop.".into());
        }
        Ok(())
    }

    fn stack(&self) -> Result<Vec<TopWindow>, String> {
        self.desktop.stack().map_err(|error| error.to_string())
    }

    fn admits(&self, input: &Input) -> Result<(), String> {
        let stacked = |stack: &[TopWindow]| -> Vec<Stacked> {
            stack.iter().map(|window| Stacked { app: window.app.clone(), bounds: window.bounds }).collect()
        };
        let at_point = |at: OsPoint| -> Result<bool, String> {
            let stack = stacked(&self.stack()?);
            Ok(silt_computer::host::admits(&stack, |app| granted(self.apps, app), at))
        };
        let admitted = match input {
            Input::Release(_) | Input::KeyUp(_) => true,
            Input::MoveTo(at) => at_point(*at)?,
            Input::Press(_) | Input::Wheel { .. } => at_point(self.desktop.cursor().map_err(|error| error.to_string())?)?,
            Input::KeyDown(_) | Input::Text(_) => match self.desktop.focus().map_err(|error| error.to_string())? {
                Some((_, app)) => granted(self.apps, &app),
                None => false,
            },
        };
        if admitted { Ok(()) } else { Err(NOT_GRANTED.into()) }
    }

    fn granted_check(&self) -> impl Fn(&str) -> bool + Send + 'static {
        let apps = self.apps.to_vec();
        move |app| granted(&apps, app)
    }
}

impl Computer for HostComputer<'_> {
    type Error = String;

    fn display(&self) -> Display {
        self.desktop.display()
    }

    fn capture(&mut self) -> Result<Capture, String> {
        self.still_on()?;
        let stack = self.stack()?;
        let (mut capture, _) = self.desktop.capture().map_err(|error| error.to_string())?;
        let stack: Vec<Stacked> = stack.into_iter().map(|window| Stacked { app: window.app, bounds: window.bounds }).collect();
        silt_computer::host::black_out(&mut capture, &stack, |app| granted(self.apps, app));
        Ok(capture)
    }

    fn inject(&mut self, input: &Input) -> Result<(), String> {
        self.still_on()?;
        self.admits(input)?;
        self.desktop.inject(input).map_err(|error| error.to_string())
    }

    fn cursor(&mut self) -> Result<OsPoint, String> {
        self.desktop.cursor().map_err(|error| error.to_string())
    }

    fn ax_tree(&mut self) -> Result<AxNode, String> {
        self.still_on()?;
        self.desktop.ax_tree(silt_computer::ax::MAX_NODES + 1, self.granted_check()).map_err(|error| error.to_string())
    }

    fn ax_act(&mut self, handle: &str, verb: AxVerb, value: Option<&str>) -> Result<(), String> {
        self.still_on()?;
        match self.desktop.ax_act(handle, verb, value, self.granted_check()).map_err(|error| error.to_string())? {
            Acted::Done => Ok(()),
            Acted::ClickAt(at) => {
                let button = silt_computer::Button::Left;
                [Input::MoveTo(at), Input::Press(button), Input::Release(button)].iter().try_for_each(|input| self.inject(input))
            }
        }
    }

    fn windows(&mut self) -> Result<Vec<Window>, String> {
        Ok(self
            .stack()?
            .into_iter()
            .filter(|window| granted(self.apps, &window.app))
            .map(|window| Window { title: window.title, app: window.app, bounds: window.bounds, focused: window.focused })
            .collect())
    }

    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}
