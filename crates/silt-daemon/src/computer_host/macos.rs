//! The person's own desktop on macOS: the same rules as on X11, over
//! ScreenCaptureKit, Quartz events and AXUIElement. An app is granted by
//! its name, such as `Safari`, or its bundle id, such as
//! `com.apple.Safari`; its windows are those of its process. Unlike on
//! X11, the accessibility tree is offered: macOS reaches it one app at a
//! time, so only an app the person allowed is read.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;
use silt_access::computer::{App, RunRef};
use silt_computer::host::Stacked;
use silt_computer::{AxNode, AxVerb, Capture, Display, Input, OsPoint, Window};
use silt_os::quartz;

use super::{Driver, HostDesktop, machine_lock, told};
use crate::CoreError;

const NOT_GRANTED: &str = "That isn't a window of an app the person allowed; it's black in your screenshots.";
const NOT_FOCUSED: &str = "The app with the keyboard's focus isn't one the person allowed; click into one of theirs first.";

/// The apps with windows on the screen now, by name, with their windows'
/// titles. Asks for the permissions driving it needs, once, and says
/// what's missing.
pub(super) async fn open_apps() -> Result<Vec<(String, Vec<String>)>, String> {
    tokio::task::spawn_blocking(|| {
        quartz::access().map_err(|error| error.to_string())?;
        let windows = quartz::windows().map_err(|error| error.to_string())?;
        let mut open: Vec<(String, Vec<String>)> = Vec::new();
        for app in quartz::apps(&windows) {
            // Only apps with a window of their own: the menu bar, the Dock
            // and the like sit above them.
            let titles: Vec<String> = windows
                .iter()
                .filter(|window| window.pid == app.pid && window.layer == 0)
                .map(|window| window.title.clone())
                .collect();
            if titles.is_empty() || app.name.is_empty() {
                continue;
            }
            let titles: Vec<String> = titles.into_iter().filter(|title| !title.is_empty()).collect();
            match open.iter_mut().find(|(name, _)| App::new(name) == App::new(&app.name)) {
                Some((_, known)) => {
                    for title in titles {
                        if !known.contains(&title) {
                            known.push(title);
                        }
                    }
                }
                None => open.push((app.name, titles)),
            }
        }
        Ok(open)
    })
    .await
    .map_err(|error| error.to_string())?
}

pub(super) async fn start(run: RunRef, host: HostDesktop) -> Result<Driver, String> {
    let stopped = Arc::new(AtomicBool::new(false));
    let on_escape = stopped.clone();
    let handle = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        quartz::access().map_err(|error| error.to_string())?;
        let lock = machine_lock()?;
        let watch = quartz::EscapeWatch::start(move || {
            on_escape.store(true, Ordering::SeqCst);
            let _entered = handle.enter();
            host.held_escape();
        })
        .map_err(|error| error.to_string())?;
        Ok(Driver {
            run,
            stopped,
            last_call: std::sync::Mutex::new(std::time::Instant::now()),
            sessions: std::sync::Mutex::default(),
            _lock: lock,
            poster: std::sync::Mutex::default(),
            _watch: watch,
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

/// A computer call on the host desktop, through the run's session.
pub(crate) async fn call(
    driver: Arc<Driver>,
    apps: Vec<App>,
    profile: &str,
    tool: &str,
    arguments: Value,
) -> Result<Value, CoreError> {
    let profile: silt_computer::Profile =
        profile.parse().map_err(|error: silt_computer::profile::UnknownProfile| CoreError::Invalid(error.to_string()))?;
    if tool == crate::computer_calls::LAUNCH_TOOL {
        return Ok(told("Programs aren't started on the person's desktop; ask them to open the app, then take a screenshot."));
    }
    let tool = tool.to_owned();
    driver.called();
    tokio::task::spawn_blocking(move || {
        let display = quartz::main_display().map_err(|error| CoreError::Invalid(error.to_string()))?;
        let mut poster = driver.poster.lock().map_err(|_| CoreError::Invalid("the desktop's input broke".into()))?;
        let mut computer =
            MacComputer { display, poster: &mut poster, apps: &apps, stopped: &driver.stopped, known: HashMap::new() };
        let mut sessions = driver.sessions.lock().map_err(|_| CoreError::Invalid("the desktop's session broke".into()))?;
        let session = sessions.entry(profile).or_insert_with(|| {
            silt_computer::Session::new(
                silt_computer::Computer::display(&computer),
                silt_computer::DEFAULT_CANVAS,
                profile.grid(),
            )
        });
        let result = match profile.parse(&tool, &arguments, session.frame(), silt_computer::Target::Desktop) {
            Ok(call) => {
                let outcome = session.run(&mut computer, &call.actions, profile.lists_windows(&tool));
                profile.answer(&call, &outcome, session.frame())
            }
            Err(error) => profile.invalid(&tool, &error),
        };
        serde_json::to_value(result).map_err(|error| CoreError::Invalid(error.to_string()))
    })
    .await
    .map_err(|error| CoreError::Invalid(error.to_string()))?
}

/// The person's Mac, kept to the granted apps.
struct MacComputer<'a> {
    display: Display,
    poster: &'a mut quartz::Poster,
    apps: &'a [App],
    stopped: &'a AtomicBool,
    /// The apps met in this call, by process.
    known: HashMap<i32, quartz::App>,
}

/// The window stack in points, each window's app named by its process.
struct Stack {
    windows: Vec<quartz::Win>,
    stacked: Vec<Stacked>,
}

impl MacComputer<'_> {
    fn app(&mut self, pid: i32, owner: &str) -> &quartz::App {
        self.known
            .entry(pid)
            .or_insert_with(|| quartz::app(pid).unwrap_or_else(|| quartz::App { pid, name: owner.to_owned(), bundle: None }))
    }

    /// Whether the process `pid` is an app the person allowed: by its name
    /// or its bundle id, and neither of them one no agent may drive.
    fn granted_pid(&mut self, pid: i32, owner: &str) -> bool {
        let apps = self.apps;
        let app = self.app(pid, owner);
        let names: Vec<App> = std::iter::once(App::new(&app.name)).chain(app.bundle.as_deref().map(App::new)).collect();
        names.iter().all(|name| !name.never()) && names.iter().any(|name| apps.contains(name))
    }

    fn stack(&self) -> Result<Stack, String> {
        let windows = quartz::windows().map_err(|error| error.to_string())?;
        let stacked = windows.iter().map(|window| Stacked { app: window.pid.to_string(), bounds: window.bounds }).collect();
        Ok(Stack { windows, stacked })
    }

    /// The processes of the stack's windows the person allowed.
    fn granted_pids(&mut self, stack: &Stack) -> Vec<i32> {
        let mut granted = Vec::new();
        for window in &stack.windows {
            if !granted.contains(&window.pid) && self.granted_pid(window.pid, &window.owner) {
                granted.push(window.pid);
            }
        }
        granted
    }

    fn still_on(&self) -> Result<(), String> {
        if self.stopped.load(Ordering::SeqCst) {
            return Err("The person stopped your use of their desktop.".into());
        }
        Ok(())
    }

    fn focused_granted(&mut self) -> Result<Option<i32>, String> {
        let Some(pid) = quartz::focused_app().map_err(|error| error.to_string())? else { return Ok(None) };
        Ok(self.granted_pid(pid, "").then_some(pid))
    }

    /// Whether `input` lands in a granted app's window: the pointer's by
    /// the topmost window under it, the keyboard's by the app with the
    /// focus. Letting go of a button or key always may, so none is left
    /// held down.
    fn admits(&mut self, input: &Input) -> Result<(), String> {
        let admitted = match input {
            Input::Release(_) | Input::KeyUp(_) => true,
            Input::MoveTo(at) => self.pointer_in(*at)?,
            Input::Press(_) | Input::Wheel { .. } => {
                let at = quartz::cursor().map_err(|error| error.to_string())?;
                self.pointer_in(at)?
            }
            Input::KeyDown(_) | Input::Text(_) => self.focused_granted()?.is_some(),
        };
        if admitted { Ok(()) } else { Err(NOT_GRANTED.into()) }
    }

    fn pointer_in(&mut self, at: OsPoint) -> Result<bool, String> {
        let stack = self.stack()?;
        let granted: Vec<String> = self.granted_pids(&stack).iter().map(i32::to_string).collect();
        Ok(silt_computer::host::admits(&stack.stacked, |pid| granted.iter().any(|granted| granted == pid), at))
    }
}

impl silt_computer::Computer for MacComputer<'_> {
    type Error = String;

    fn display(&self) -> Display {
        self.display
    }

    fn capture(&mut self) -> Result<Capture, String> {
        self.still_on()?;
        let stack = self.stack()?;
        let pids = self.granted_pids(&stack);
        let mut capture = quartz::capture(&self.display, &pids).map_err(|error| error.to_string())?;
        let granted: Vec<String> = pids.iter().map(i32::to_string).collect();
        let in_pixels = quartz::screen::stack_in_pixels(&stack.stacked, &self.display);
        silt_computer::host::black_out(&mut capture, &in_pixels, |pid| granted.iter().any(|granted| granted == pid));
        Ok(capture)
    }

    fn inject(&mut self, input: &Input) -> Result<(), String> {
        self.still_on()?;
        self.admits(input)?;
        self.poster.post(input).map_err(|error| error.to_string())
    }

    fn cursor(&mut self) -> Result<OsPoint, String> {
        quartz::cursor().map_err(|error| error.to_string())
    }

    fn ax_tree(&mut self) -> Result<AxNode, String> {
        self.still_on()?;
        let pid = self.focused_granted()?.ok_or(NOT_FOCUSED)?;
        let tree = quartz::tree(pid, silt_computer::ax::MAX_NODES + 1).map_err(|error| error.to_string())?;
        Ok(ax_node(tree))
    }

    fn ax_act(&mut self, handle: &str, verb: AxVerb, value: Option<&str>) -> Result<(), String> {
        self.still_on()?;
        let handle: quartz::tree::Handle = handle.parse().map_err(|error: quartz::tree::BadHandle| error.to_string())?;
        if !self.granted_pid(handle.pid, "") {
            return Err(NOT_GRANTED.into());
        }
        let act = match verb {
            AxVerb::Click => quartz::Act::Press,
            AxVerb::Focus => quartz::Act::Focus,
            AxVerb::SetValue => quartz::Act::SetValue(value.unwrap_or_default()),
            AxVerb::Select => quartz::Act::Select,
            AxVerb::Expand => quartz::Act::Expand,
            AxVerb::Collapse => quartz::Act::Collapse,
        };
        quartz::act(&handle, act).map_err(|error| error.to_string())
    }

    fn windows(&mut self) -> Result<Vec<Window>, String> {
        let stack = self.stack()?;
        let granted = self.granted_pids(&stack);
        let focused = quartz::focused_app().ok().flatten();
        let mut listed = Vec::new();
        for window in stack.windows.into_iter().filter(|window| window.layer == 0 && granted.contains(&window.pid)) {
            let app = self.app(window.pid, &window.owner).name.clone();
            listed.push(Window { title: window.title, app, bounds: window.bounds, focused: focused == Some(window.pid) });
        }
        Ok(listed)
    }

    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

fn ax_node(node: quartz::Node) -> AxNode {
    AxNode {
        handle: node.handle.to_string(),
        role: node.role,
        name: node.name,
        value: node.value,
        bounds: node.bounds,
        states: node.states,
        children: node.children.into_iter().map(ax_node).collect(),
    }
}
