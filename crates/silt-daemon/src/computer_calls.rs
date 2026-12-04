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

/// Each thread's desktop, by thread id.
#[derive(Clone, Default)]
pub(crate) struct Desktops(Arc<tokio::sync::Mutex<HashMap<String, Arc<Driven>>>>);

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
const TAKEN_OVER: &str = "The person has taken control of the desktop, so your input wasn't sent. Wait for them to hand it \
back, then take a screenshot before acting: the screen may have changed.";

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
        match host.route(&from.run).await {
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
        Ok(found)
    }

    /// The run as the person's desktop sees it: only one outside Silt's
    /// sandbox, whose workspace's rules reach the host, may ask for it. The
    /// daemon decides it from what it kept of the run, never from the
    /// arguments the run's tools were started with.
    fn host_run(&self, token: &str, found: &silt_store::RunToken) -> crate::computer_host::HostRun {
        let policy = self.workspace_policy(&found.workspace).unwrap_or_default();
        let allowed = if !cfg!(target_os = "linux") {
            Err("Only Linux's X11 desktop can be driven so far; use your virtual desktop.".to_owned())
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
        let silt_store::RunToken { thread, workspace, .. } = found;
        let policy = self.workspace_policy(&workspace).unwrap_or_default();
        if silt_workspace::ComputerRules::of(&policy).computer == silt_workspace::Computer::Off {
            return Err(CoreError::Invalid(format!("the {workspace} workspace's rules don't allow computer use")));
        }
        let checkout =
            self.checkout_of(thread).ok_or_else(|| CoreError::Invalid(format!("thread {thread} has no checkout here")))?;
        let (desktops, data_dir) = (self.desktops.clone(), self.data_dir.clone());
        let reach = silt_workspace::Reach::of(&policy);
        let thread = thread.to_string();
        Ok(async move {
            let mut held = desktops.0.lock().await;
            if let Some(driven) = held.get(&thread) {
                return Ok(driven.clone());
            }
            let driven = Arc::new(start(&data_dir, &thread, &checkout, &reach).await?);
            held.insert(thread, driven.clone());
            Ok(driven)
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
}

impl Core {
    /// The Computer panel's requests: the desktop, its screen, and the
    /// person's control of it.
    pub(crate) fn computer_request(
        &self,
        request: crate::protocol::Request,
    ) -> Result<impl Future<Output = Result<Value, CoreError>> + Send + 'static, CoreError> {
        use crate::protocol::{ComputerControl, ComputerView, Request};
        let (thread, control) = match &request {
            Request::Computer { thread } | Request::ComputerFrame { thread } => (thread, None),
            Request::ComputerControl { thread, control } => (thread, Some(*control)),
            _ => return Err(CoreError::Invalid("not a desktop's request".into())),
        };
        let thread = self.find_thread(thread)?.to_string();
        let frame = matches!(request, Request::ComputerFrame { .. });
        let (desktops, host) = (self.desktops.clone(), self.host_desktop.clone());
        Ok(async move {
            if control == Some(ComputerControl::Stop) {
                host.stop_thread(&thread, "they pressed Stop").await;
            }
            let mut held = desktops.0.lock().await;
            let driven = held.get(&thread).cloned();
            let view = |view: ComputerView| serde_json::to_value(view).map_err(|error| CoreError::Invalid(error.to_string()));
            match (driven, control) {
                (None, Some(ComputerControl::Stop)) => Ok(json!("stopped")),
                (None, Some(_)) => Err(CoreError::Invalid("the thread's desktop isn't running".into())),
                (None, None) if frame => Err(CoreError::Invalid("the thread's desktop isn't running".into())),
                (None, None) => view(ComputerView { running: false, taken_over: false, width: 0, height: 0 }),
                (Some(driven), Some(ComputerControl::Stop)) => {
                    held.remove(&thread);
                    drop(held);
                    stop(driven).await;
                    Ok(json!("stopped"))
                }
                (Some(driven), Some(control)) => {
                    let taking = control == ComputerControl::TakeOver;
                    driven.taken_over.store(taking, std::sync::atomic::Ordering::SeqCst);
                    Ok(json!(if taking { "taken over" } else { "returned" }))
                }
                (Some(driven), None) if frame => {
                    drop(held);
                    frame_of(driven).await
                }
                (Some(driven), None) => {
                    let (width, height) = size_of(&driven);
                    let taken_over = driven.taken_over.load(std::sync::atomic::Ordering::SeqCst);
                    view(ComputerView { running: true, taken_over, width, height })
                }
            }
        })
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
        let capture =
            silt_computer::Computer::capture(&mut crate::computer::X11Computer(&mut display)).map_err(CoreError::Invalid)?;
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
    Err(CoreError::Invalid("only Linux has a virtual desktop so far".into()))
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
        let mut computer = crate::computer::X11Computer(&mut display);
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
