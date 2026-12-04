//! The computer tools' calls a run makes, through `silt mcp --computer`
//! (ADR 0161): each runs on its thread's virtual desktop, started on the
//! first call, through the session that holds the rules around them.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::core::{Core, CoreError, to_response};
use crate::protocol::Response;

/// The tool Silt adds to every profile's: a program started on the desktop.
pub const LAUNCH_TOOL: &str = "launch";

/// [`LAUNCH_TOOL`] as `tools/list` gives it.
pub fn launch_tool() -> Value {
    json!({
        "name": LAUNCH_TOOL,
        "description": "Start a program on this desktop, such as a browser or the app you built: a shell command, run in the \
    desktop's sandbox with the checkout read-only. It returns at once; take a screenshot to see the program's window.",
        "inputSchema": {
            "type": "object",
            "required": ["command"],
            "properties": {"command": {"type": "string", "description": "The shell command, such as `firefox https://example.com`"}},
        },
    })
}

/// Each thread's desktop, by thread id: starting, failed, or running.
#[derive(Clone, Default)]
pub(crate) struct Desktops(Arc<tokio::sync::Mutex<HashMap<String, Slot>>>);

/// One thread's desktop, set once its start ends, with why when it failed.
type Slot = Arc<tokio::sync::OnceCell<Result<Arc<Driven>, String>>>;

/// What starts a desktop, outside the core.
struct Starting {
    data_dir: std::path::PathBuf,
    thread: String,
    checkout: std::path::PathBuf,
    reach: silt_workspace::Reach,
}

/// A desktop and the session each format's calls go through on it.
pub(crate) struct Driven {
    #[cfg(target_os = "linux")]
    desktop: crate::computer::Desktop,
    #[cfg(target_os = "linux")]
    sessions: std::sync::Mutex<HashMap<silt_computer::Profile, silt_computer::Session>>,
    /// The person has control: the agent's input waits (ADR 0161).
    taken_over: std::sync::atomic::AtomicBool,
}

/// What an agent's input is told while the person has the desktop.
#[cfg(target_os = "linux")]
const TAKEN_OVER: &str = "The person has taken control of the desktop, so your input wasn't sent. Wait for them to hand it \
back, then take a screenshot before acting: the screen may have changed.";

/// What a call or a start is told in a thread without computer use.
const NOT_ADDED: &str =
    "computer use isn't on in this thread; the person adds it from the composer's + menu, or with `silt thread computer`";

impl Core {
    /// Runs `tool`'s call on the run's desktop, in `profile`'s format,
    /// answering with an MCP `tools/call` result: the person's own when the
    /// run chose it and they granted it, else the thread's virtual one.
    pub(crate) async fn computer_call(
        &mut self,
        token: &str,
        profile: &str,
        tool: &str,
        arguments: Value,
        reply: oneshot::Sender<Response>,
    ) {
        let found = match self.computer_run(token).await {
            Ok(found) => found,
            Err(error) => {
                let _ = reply.send(to_response::<()>(Err(error)));
                return;
            }
        };
        let from = self.host_run(token, &found);
        let host = self.host_desktop.clone();
        if tool == crate::computer_host::DESKTOP_TOOL {
            tokio::spawn(async move {
                let _ = reply.send(to_response(host.choose(from, &arguments).await));
            });
            return;
        }
        let (profile, tool) = (profile.to_owned(), tool.to_owned());
        match host.route(&from).await {
            Some(Ok((driver, apps))) => {
                tokio::spawn(async move {
                    let answer = crate::computer_host::call(driver, apps, &profile, &tool, arguments).await;
                    let _ = reply.send(to_response(answer));
                });
                return;
            }
            Some(Err(why)) => {
                let _ = reply.send(Response::ok(crate::computer_host::told(&why)));
                return;
            }
            None => {}
        }
        let started = self.desktop_for(found);
        tokio::spawn(async move {
            let answer = match started {
                Ok(start) => match start.await {
                    Ok(driven) => call(driven, &profile, &tool, arguments).await,
                    Err(error) => Err(error),
                },
                Err(error) => Err(error),
            };
            let _ = reply.send(to_response(answer));
        });
    }

    /// The run `token` is, once it has a thread a desktop is kept for.
    async fn computer_run(&self, token: &str) -> Result<silt_store::RunToken, CoreError> {
        let found = self
            .store
            .run_token(blake3::hash(token.as_bytes()).as_bytes())
            .await?
            .ok_or_else(|| CoreError::Invalid("this run's token isn't known here".into()))?;
        if found.thread == silt_types::ThreadId(0) {
            return Err(CoreError::Invalid("this run has no thread to keep a desktop for; start the agent again".into()));
        }
        // Removing it takes effect at once, though the run still lists the tools.
        if !self.computer_added(found.thread) {
            return Err(CoreError::Invalid(NOT_ADDED.into()));
        }
        Ok(found)
    }

    /// The run as the person's desktop sees it: only one outside Silt's
    /// sandbox, whose workspace's rules reach the host, may ask for it. The
    /// daemon decides it from what it kept of the run, never from the
    /// arguments the run's tools were started with.
    fn host_run(&self, token: &str, found: &silt_store::RunToken) -> crate::computer_host::HostRun {
        let policy = self.workspace_policy(&found.workspace).unwrap_or_default();
        let allowed = if !cfg!(any(target_os = "linux", target_os = "macos", windows)) {
            Err("Only Linux's X11 desktop, macOS's and Windows' can be driven so far; use your virtual desktop.".to_owned())
        } else if found.sandboxed {
            Err("This run is in Silt's sandbox, which never reaches the person's own desktop; use your virtual desktop."
                .to_owned())
        } else if silt_workspace::ComputerRules::of(&policy).computer != silt_workspace::Computer::Host {
            Err(format!(
                "The {} workspace's rules don't allow the person's own desktop; use your virtual desktop.",
                found.workspace
            ))
        } else {
            Ok(())
        };
        let (_, agent) = self.agent_in(found.thread);
        crate::computer_host::HostRun { run: crate::computer_host::run_ref(found.thread, token), allowed, agent }
    }

    /// What starts, or finds, the thread's virtual desktop, once its
    /// workspace's rules allow computer use; it runs outside the core.
    fn desktop_for(
        &self,
        found: silt_store::RunToken,
    ) -> Result<impl Future<Output = Result<Arc<Driven>, CoreError>> + Send + 'static, CoreError> {
        let starting = self.starting(found.thread, &found.workspace)?;
        let desktops = self.desktops.clone();
        Ok(async move { desktops.get_or_start(starting).await.map_err(CoreError::Invalid) })
    }

    /// What starts `thread`'s desktop, when it added computer use and
    /// `workspace`'s rules allow one.
    fn starting(&self, thread: silt_types::ThreadId, workspace: &str) -> Result<Starting, CoreError> {
        let policy = self.workspace_policy(workspace).unwrap_or_default();
        if silt_workspace::ComputerRules::of(&policy).computer == silt_workspace::Computer::Off {
            return Err(CoreError::Invalid(format!("the {workspace} workspace's rules don't allow computer use")));
        }
        if !self.computer_added(thread) {
            return Err(CoreError::Invalid(NOT_ADDED.into()));
        }
        let checkout =
            self.checkout_of(thread).ok_or_else(|| CoreError::Invalid(format!("thread {thread} has no checkout here")))?;
        Ok(Starting {
            data_dir: self.data_dir.clone(),
            thread: thread.to_string(),
            checkout,
            reach: silt_workspace::Reach::of(&policy),
        })
    }

    /// The person's own desktop, for the UI: the cards asking for it and
    /// who drives it, and the person's answers.
    pub(crate) fn host_desktop_request(
        &self,
        request: crate::protocol::Request,
    ) -> Result<impl Future<Output = Result<Value, CoreError>> + Send + 'static, CoreError> {
        use crate::protocol::Request;
        let thread = match &request {
            Request::HostDesktop { thread: Some(thread) } => Some(self.find_thread(thread)?.to_string()),
            _ => None,
        };
        let host = self.host_desktop.clone();
        Ok(async move {
            match request {
                Request::HostDesktop { .. } => serde_json::to_value(host.view(thread.as_deref()).await)
                    .map_err(|error| CoreError::Invalid(error.to_string())),
                Request::HostAnswer { id, grant } => host.answer(id, grant).await.map(Value::from),
                _ => Err(CoreError::Invalid("not the person's desktop's request".into())),
            }
        })
    }

    /// The Computer panel's requests: the desktop, its screen, and the
    /// person's control of it.
    pub(crate) fn computer_request(
        &self,
        request: crate::protocol::Request,
    ) -> Result<impl Future<Output = Result<Value, CoreError>> + Send + 'static, CoreError> {
        use crate::protocol::{ComputerControl, Request};
        let thread = match &request {
            Request::Computer { thread }
            | Request::ComputerFrame { thread }
            | Request::ComputerControl { thread, .. }
            | Request::ComputerInput { thread, .. } => thread,
            _ => return Err(CoreError::Invalid("not a desktop's request".into())),
        };
        let id = self.find_thread(thread)?;
        let workspace = self
            .threads
            .get(&id)
            .map(|record| self.family_workspace(record.family).id.to_string())
            .ok_or_else(|| CoreError::Invalid(format!("no thread matches {thread}")))?;
        let policy = self.workspace_policy(&workspace).unwrap_or_default();
        let rules = silt_workspace::ComputerRules::of(&policy);
        let start = match &request {
            Request::ComputerControl { control: ComputerControl::Start, .. } => Some(self.starting(id, &workspace)?),
            _ => None,
        };
        let shown = Shown {
            allowed: rules.computer != silt_workspace::Computer::Off && self.computer_added(id),
            profile: rules.profile,
            network: silt_workspace::Reach::of(&policy).network,
            sync_screenshots: rules.sync_screenshots,
        };
        let (desktops, thread, host) = (self.desktops.clone(), id.to_string(), self.host_desktop.clone());
        Ok(async move {
            if matches!(request, Request::ComputerControl { control: ComputerControl::Stop, .. }) {
                host.stop_thread(&thread, "they pressed Stop").await;
            }
            match request {
                Request::Computer { .. } => desktops.view(&thread, shown).await,
                Request::ComputerFrame { .. } => frame_of(desktops.running(&thread).await?).await,
                Request::ComputerControl { control, .. } => desktops.control(&thread, control, start).await,
                Request::ComputerInput { input, .. } => {
                    let driven = desktops.running(&thread).await?;
                    if !driven.taken_over.load(std::sync::atomic::Ordering::SeqCst) {
                        return Err(CoreError::Invalid("take over the desktop before using it".into()));
                    }
                    person_input(driven, input).await
                }
                _ => Err(CoreError::Invalid("not a desktop's request".into())),
            }
        })
    }
}

/// What the panel shows of the workspace's rules, beside the desktop.
struct Shown {
    allowed: bool,
    profile: Option<silt_workspace::ComputerProfile>,
    network: silt_workspace::Network,
    sync_screenshots: bool,
}

impl Desktops {
    /// The thread's desktop, started when it has none or its last start
    /// failed; calls during a start wait for it.
    async fn get_or_start(&self, starting: Starting) -> Result<Arc<Driven>, String> {
        let slot = {
            let mut held = self.0.lock().await;
            let slot = held.entry(starting.thread.clone()).or_default();
            if matches!(slot.get(), Some(Err(_))) {
                *slot = Slot::default();
            }
            slot.clone()
        };
        slot.get_or_init(|| async move {
            start(&starting.data_dir, &starting.thread, &starting.checkout, &starting.reach)
                .await
                .map(Arc::new)
                .map_err(|error| error.to_string())
        })
        .await
        .clone()
    }

    async fn running(&self, thread: &str) -> Result<Arc<Driven>, CoreError> {
        match self.0.lock().await.get(thread).and_then(|slot| slot.get()) {
            Some(Ok(driven)) => Ok(driven.clone()),
            _ => Err(CoreError::Invalid("the thread's desktop isn't running".into())),
        }
    }

    async fn view(&self, thread: &str, shown: Shown) -> Result<Value, CoreError> {
        use crate::protocol::{ComputerView, DesktopState};
        let slot = self.0.lock().await.get(thread).cloned();
        let mut view = ComputerView {
            allowed: shown.allowed,
            state: DesktopState::Off,
            error: None,
            taken_over: false,
            width: 0,
            height: 0,
            profile: shown.profile,
            network: shown.network,
            sync_screenshots: shown.sync_screenshots,
        };
        match slot.as_ref().map(|slot| slot.get()) {
            None => {}
            Some(None) => view.state = DesktopState::Starting,
            Some(Some(Err(error))) => {
                view.state = DesktopState::Failed;
                view.error = Some(error.clone());
            }
            Some(Some(Ok(driven))) => {
                view.state = DesktopState::Running;
                (view.width, view.height) = size_of(driven);
                view.taken_over = driven.taken_over.load(std::sync::atomic::Ordering::SeqCst);
            }
        }
        serde_json::to_value(view).map_err(|error| CoreError::Invalid(error.to_string()))
    }

    async fn control(
        &self,
        thread: &str,
        control: crate::protocol::ComputerControl,
        start: Option<Starting>,
    ) -> Result<Value, CoreError> {
        use crate::protocol::ComputerControl;
        match control {
            ComputerControl::Start => {
                let starting = start.ok_or_else(|| CoreError::Invalid("nothing to start".into()))?;
                // It answers once the start began, so the panel shows it starting.
                let desktops = self.clone();
                tokio::spawn(async move {
                    let _ = desktops.get_or_start(starting).await;
                });
                Ok(json!("starting"))
            }
            ComputerControl::Stop => {
                let slot = self.0.lock().await.remove(thread);
                // A call waiting on its start still holds it; its X server
                // is killed once that drops it.
                if let Some(Ok(Some(Ok(driven)))) = slot.map(|slot| Arc::try_unwrap(slot).map(tokio::sync::OnceCell::into_inner))
                {
                    stop(driven).await;
                }
                Ok(json!("stopped"))
            }
            ComputerControl::TakeOver | ComputerControl::ReturnControl => {
                let driven = self.running(thread).await?;
                let taking = control == ComputerControl::TakeOver;
                driven.taken_over.store(taking, std::sync::atomic::Ordering::SeqCst);
                Ok(json!(if taking { "taken over" } else { "returned" }))
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn size_of(driven: &Driven) -> (u32, u32) {
    driven.desktop.display().lock().map_or((0, 0), |display| {
        let (width, height) = display.size();
        (width.into(), height.into())
    })
}

#[cfg(not(target_os = "linux"))]
fn size_of(_: &Driven) -> (u32, u32) {
    (0, 0)
}

/// The screen as a PNG, base64-encoded for the web API to send as bytes.
#[cfg(target_os = "linux")]
async fn frame_of(driven: Arc<Driven>) -> Result<Value, CoreError> {
    use base64::Engine as _;
    tokio::task::spawn_blocking(move || {
        let display = driven.desktop.display();
        let mut display = display.lock().map_err(|_| CoreError::Invalid("the desktop's display broke".into()))?;
        let capture = silt_computer::Computer::capture(&mut crate::computer::X11Computer::new(&mut display, Err("")))
            .map_err(CoreError::Invalid)?;
        let shot = silt_computer::image::shot(&capture, silt_computer::image::whole(&capture), capture.size)
            .map_err(|error| CoreError::Invalid(error.to_string()))?;
        Ok(json!(base64::engine::general_purpose::STANDARD.encode(&shot.png)))
    })
    .await
    .map_err(|error| CoreError::Invalid(error.to_string()))?
}

#[cfg(not(target_os = "linux"))]
async fn frame_of(_: Arc<Driven>) -> Result<Value, CoreError> {
    Err(CoreError::Invalid("only Linux has a virtual desktop so far".into()))
}

/// The person's input as the desktop's own events, from the frame's
/// pixels to its OS units.
#[cfg(target_os = "linux")]
fn inputs_of(
    input: crate::protocol::ComputerInput,
    display: &silt_computer::Display,
) -> Result<Vec<silt_computer::Input>, CoreError> {
    use crate::protocol::{ComputerInput, PointerButton};
    use silt_computer::{Button, Input};
    let at = |x: f64, y: f64| {
        let within = |value: f64, size: u32| value.clamp(0.0, f64::from(size.saturating_sub(1)));
        let (x, y) = (within(x, display.physical.width), within(y, display.physical.height));
        Input::MoveTo(silt_computer::OsPoint { x: display.origin.x + x / display.scale, y: display.origin.y + y / display.scale })
    };
    let button = |button: PointerButton| match button {
        PointerButton::Left => Button::Left,
        PointerButton::Middle => Button::Middle,
        PointerButton::Right => Button::Right,
    };
    Ok(match input {
        ComputerInput::Move { x, y } => vec![at(x, y)],
        ComputerInput::Press { x, y, button: pressed } => vec![at(x, y), Input::Press(button(pressed))],
        ComputerInput::Release { x, y, button: released } => vec![at(x, y), Input::Release(button(released))],
        ComputerInput::Wheel { x, y, dx, dy } => {
            vec![at(x, y), Input::Wheel { dx: dx.clamp(-20, 20), dy: dy.clamp(-20, 20) }]
        }
        ComputerInput::Keys { keys } => {
            let combo = silt_computer::Combo::parse(&keys).map_err(|error| CoreError::Invalid(error.to_string()))?;
            let down = combo.0.iter().copied().map(Input::KeyDown);
            down.chain(combo.0.iter().rev().copied().map(Input::KeyUp)).collect()
        }
        ComputerInput::Text { text } => vec![Input::Text(text)],
    })
}

#[cfg(target_os = "linux")]
async fn person_input(driven: Arc<Driven>, input: crate::protocol::ComputerInput) -> Result<Value, CoreError> {
    tokio::task::spawn_blocking(move || {
        let display = driven.desktop.display();
        let mut display = display.lock().map_err(|_| CoreError::Invalid("the desktop's display broke".into()))?;
        let mut computer = crate::computer::X11Computer::new(&mut display, Err(""));
        for event in inputs_of(input, &silt_computer::Computer::display(&computer))? {
            silt_computer::Computer::inject(&mut computer, &event).map_err(CoreError::Invalid)?;
        }
        Ok(json!("sent"))
    })
    .await
    .map_err(|error| CoreError::Invalid(error.to_string()))?
}

#[cfg(not(target_os = "linux"))]
async fn person_input(_: Arc<Driven>, _: crate::protocol::ComputerInput) -> Result<Value, CoreError> {
    Err(CoreError::Invalid("only Linux has a virtual desktop so far".into()))
}

#[cfg(target_os = "linux")]
async fn stop(driven: Arc<Driven>) {
    // A call still running holds it; its X server is killed once that ends
    // and drops it.
    if let Ok(driven) = Arc::try_unwrap(driven) {
        driven.desktop.stop().await;
    }
}

#[cfg(not(target_os = "linux"))]
async fn stop(_: Arc<Driven>) {}

#[cfg(target_os = "linux")]
async fn start(
    data_dir: &std::path::Path,
    thread: &str,
    checkout: &std::path::Path,
    reach: &silt_workspace::Reach,
) -> Result<Driven, CoreError> {
    let silt = crate::acp::silt_exe();
    let start = crate::computer::DesktopStart { data_dir, thread, checkout, reach, silt: &silt };
    let desktop = crate::computer::Desktop::start(start).await.map_err(|error| CoreError::Invalid(error.to_string()))?;
    Ok(Driven { desktop, sessions: std::sync::Mutex::default(), taken_over: std::sync::atomic::AtomicBool::new(false) })
}

#[cfg(not(target_os = "linux"))]
async fn start(_: &std::path::Path, _: &str, _: &std::path::Path, _: &silt_workspace::Reach) -> Result<Driven, CoreError> {
    Err(CoreError::Invalid(format!(
        "only Linux has a virtual desktop so far; call `{}` with `host` to ask for the person's own",
        crate::computer_host::DESKTOP_TOOL
    )))
}

#[cfg(target_os = "linux")]
async fn call(driven: Arc<Driven>, profile: &str, tool: &str, arguments: Value) -> Result<Value, CoreError> {
    let profile: silt_computer::Profile =
        profile.parse().map_err(|error: silt_computer::profile::UnknownProfile| CoreError::Invalid(error.to_string()))?;
    let taken_over = driven.taken_over.load(std::sync::atomic::Ordering::SeqCst);
    if tool == LAUNCH_TOOL {
        if taken_over {
            return Ok(json!({"content": [{"type": "text", "text": TAKEN_OVER}], "isError": true}));
        }
        let command = arguments["command"].as_str().unwrap_or_default();
        if command.trim().is_empty() {
            return Ok(json!({"content": [{"type": "text", "text": "give `command`, the program to start"}], "isError": true}));
        }
        let pid = driven.desktop.launch(command).map_err(|error| CoreError::Invalid(error.to_string()))?;
        let said = format!("Started (process {pid}). Take a screenshot to see its window once it opens.");
        return Ok(json!({"content": [{"type": "text", "text": said}], "isError": false}));
    }
    let tool = tool.to_owned();
    tokio::task::spawn_blocking(move || {
        let display = driven.desktop.display();
        let mut display = display.lock().map_err(|_| CoreError::Invalid("the desktop's display broke".into()))?;
        let mut computer = crate::computer::X11Computer::new(&mut display, driven.desktop.accessibility());
        let mut sessions = driven.sessions.lock().map_err(|_| CoreError::Invalid("the desktop's session broke".into()))?;
        let session = sessions.entry(profile).or_insert_with(|| {
            silt_computer::Session::new(
                silt_computer::Computer::display(&computer),
                silt_computer::DEFAULT_CANVAS,
                profile.grid(),
            )
        });
        let result = match profile.parse(&tool, &arguments, session.frame(), silt_computer::Target::Desktop) {
            Ok(call) if taken_over && call.actions.iter().any(silt_computer::Action::is_input) => {
                return Ok(json!({"content": [{"type": "text", "text": TAKEN_OVER}], "isError": true}));
            }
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

#[cfg(not(target_os = "linux"))]
async fn call(_: Arc<Driven>, _: &str, _: &str, _: Value) -> Result<Value, CoreError> {
    Err(CoreError::Invalid("only Linux has a virtual desktop so far".into()))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::protocol::{ComputerInput, PointerButton};
    use silt_computer::{Button, Input, Key, OsPoint, Size};

    fn display() -> silt_computer::Display {
        silt_computer::Display { physical: Size { width: 2560, height: 1600 }, origin: OsPoint { x: 0.0, y: 0.0 }, scale: 2.0 }
    }

    #[test]
    fn the_person_s_clicks_land_where_the_frame_shows_them() {
        let pressed = inputs_of(ComputerInput::Press { x: 200.0, y: 100.0, button: PointerButton::Right }, &display());
        assert_eq!(pressed.unwrap(), vec![Input::MoveTo(OsPoint { x: 100.0, y: 50.0 }), Input::Press(Button::Right)]);
        let outside = inputs_of(ComputerInput::Move { x: -5.0, y: 9000.0 }, &display()).unwrap();
        assert_eq!(outside, vec![Input::MoveTo(OsPoint { x: 0.0, y: 799.5 })], "kept on the screen");
    }

    #[test]
    fn the_person_s_keys_press_together_and_let_go_in_reverse() {
        let keys = inputs_of(ComputerInput::Keys { keys: "ctrl+s".into() }, &display()).unwrap();
        assert_eq!(
            keys,
            vec![
                Input::KeyDown(Key::Ctrl),
                Input::KeyDown(Key::Char('s')),
                Input::KeyUp(Key::Char('s')),
                Input::KeyUp(Key::Ctrl)
            ]
        );
        assert!(inputs_of(ComputerInput::Keys { keys: "hyper".into() }, &display()).is_err());
    }
}
