//! The person's own desktop on a Wayland session (ADR 0161). Wayland
//! tells a client nothing of other windows, so the rules differ from X11's:
//! - **Capture** is only the windows the person picked in the portal's
//!   dialog, side by side: nothing else on the screen is ever read.
//! - **The pointer** only moves within a picked window. A window lying over
//!   it there would take a click, which Silt can't see coming; after each
//!   press, a window of an app that wasn't granted turning active fails the
//!   action, which halts input until the agent looks again.
//! - **Keys** go only while the accessibility tree says a granted app's
//!   window is active.
//! - **A locked screen** refuses everything, so nothing reaches the unlock
//!   prompt.
//! - **Stop** is Silt's, the compositor's sharing indicator, which ends the
//!   portal session, and a global shortcut where the portal offers one.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use silt_access::computer::App;
use silt_computer::{Capture, Computer, Input, OsPoint, OsRect};
use silt_os::atspi::Accessibility;
use silt_os::wayland::eis::button;
use silt_os::wayland::portal::Shared;
use silt_os::wayland::{Desktop, WaylandError, tiles};

/// What a run drives on a Wayland session: the portal's session and what
/// reads and drives the windows it shares.
pub(crate) struct Wayland {
    shared: Shared,
    desktop: Mutex<Desktop>,
    /// The person's own accessibility bus, for which app is active. Never
    /// shown to the agent: it reaches every app of theirs.
    accessibility: Option<Mutex<Accessibility>>,
}

const NOT_SHARED: &str = "That point isn't on a window the person shared; only those show in your screenshots.";
const NO_FOCUS: &str = "Silt can't tell which window has the keyboard here, so it sends no keys: the person's apps don't \
                        publish an accessibility tree. Ask the person to type it, or to turn on their desktop's \
                        accessibility (on GNOME, `gsettings set org.gnome.desktop.interface toolkit-accessibility true`).";
const LOCKED: &str = "The person's screen is locked: nothing can be seen or sent until they unlock it. Wait, or ask them.";

impl Wayland {
    /// Opens what `shared` shares, and waits for its first frames.
    pub(crate) async fn open(mut shared: Shared) -> Result<Self, String> {
        let pipewire = shared.pipewire.take().ok_or("the portal gave no screen")?;
        let eis = shared.eis.take().ok_or("the portal gave no input")?;
        let windows = shared.windows.clone();
        let (desktop, accessibility) = tokio::task::spawn_blocking(move || {
            let desktop = Desktop::on(pipewire, eis, windows).map_err(|error| error.to_string())?;
            Ok::<_, String>((desktop, Accessibility::session().ok()))
        })
        .await
        .map_err(|error| error.to_string())??;
        Ok(Self { shared, desktop: Mutex::new(desktop), accessibility: accessibility.map(Mutex::new) })
    }

    /// Resolves once the person stops sharing from the compositor.
    pub(crate) async fn closed(&self) {
        self.shared.closed().await;
    }

    pub(crate) async fn close(&self) {
        self.shared.close().await;
    }

    /// The computer a call drives, kept to `apps`.
    pub(crate) fn computer<'a>(&'a self, apps: &'a [App], stopped: &'a AtomicBool) -> Result<WaylandComputer<'a>, String> {
        let desktop = self.desktop.lock().map_err(|_| "the desktop's connection broke")?;
        let accessibility = self.accessibility.as_ref().and_then(|bus| bus.lock().ok());
        Ok(WaylandComputer { desktop, accessibility, apps, stopped })
    }
}

pub(crate) struct WaylandComputer<'a> {
    desktop: std::sync::MutexGuard<'a, Desktop>,
    accessibility: Option<std::sync::MutexGuard<'a, Accessibility>>,
    apps: &'a [App],
    stopped: &'a AtomicBool,
}

impl WaylandComputer<'_> {
    fn granted(&self, name: &str) -> bool {
        let app = App::new(name);
        !app.never() && self.apps.contains(&app)
    }

    fn still_on(&self) -> Result<(), String> {
        if self.stopped.load(Ordering::SeqCst) {
            return Err("The person stopped your use of their desktop.".into());
        }
        Ok(())
    }

    /// The app whose window is active, by the accessibility tree; none
    /// when the tree can't tell.
    fn active_app(&self) -> Option<String> {
        self.accessibility.as_ref()?.active_app().ok().flatten()
    }

    /// Keys go only to a granted app's active window.
    fn keyboard_admitted(&self) -> Result<(), String> {
        match self.active_app() {
            Some(app) if self.granted(&app) => Ok(()),
            Some(app) => {
                Err(format!("The keyboard is on a window of {app}, which you weren't allowed; click into a shared window first."))
            }
            None => Err(NO_FOCUS.into()),
        }
    }

    fn told(error: WaylandError) -> String {
        match error {
            WaylandError::Outside => NOT_SHARED.into(),
            WaylandError::Locked => LOCKED.into(),
            error => error.to_string(),
        }
    }
}

const fn button_code(button: silt_computer::Button) -> u32 {
    match button {
        silt_computer::Button::Left => button::LEFT,
        silt_computer::Button::Right => button::RIGHT,
        silt_computer::Button::Middle => button::MIDDLE,
        silt_computer::Button::Back => button::SIDE,
        silt_computer::Button::Forward => button::EXTRA,
    }
}

impl Computer for WaylandComputer<'_> {
    type Error = String;

    fn display(&self) -> silt_computer::Display {
        silt_computer::Display { physical: self.desktop.size(), origin: OsPoint { x: 0.0, y: 0.0 }, scale: 1.0 }
    }

    fn capture(&mut self) -> Result<Capture, String> {
        self.still_on()?;
        self.desktop.capture().map_err(Self::told)
    }

    fn inject(&mut self, input: &Input) -> Result<(), String> {
        self.still_on()?;
        let desktop = &mut self.desktop;
        match input {
            Input::MoveTo(at) => desktop.move_to(*at).map_err(Self::told),
            Input::Press(pressed) => {
                if !desktop.pointer_on_window() {
                    return Err(NOT_SHARED.into());
                }
                let code = button_code(*pressed);
                desktop.button(code, true).map_err(Self::told)?;
                match self.active_app() {
                    Some(app) if !self.granted(&app) => {
                        // Let go, so nothing stays held while input halts.
                        let _ = self.desktop.button(code, false);
                        Err(format!(
                            "A window of {app}, which you weren't allowed, took that click: it lies over the shared \
                             window there. Take a screenshot, and ask the person to move it if it's in the way."
                        ))
                    }
                    _ => Ok(()),
                }
            }
            Input::Release(released) => desktop.button(button_code(*released), false).map_err(Self::told),
            Input::Wheel { dx, dy } => {
                if !desktop.pointer_on_window() {
                    return Err(NOT_SHARED.into());
                }
                desktop.wheel(*dx, *dy).map_err(Self::told)
            }
            Input::KeyDown(key) => {
                self.keyboard_admitted()?;
                self.desktop.key(crate::computer::keysym(*key), true).map_err(Self::told)
            }
            Input::KeyUp(key) => desktop.key(crate::computer::keysym(*key), false).map_err(Self::told),
            Input::Text(text) => {
                self.keyboard_admitted()?;
                self.desktop.text(text).map_err(Self::told)
            }
        }
    }

    fn cursor(&mut self) -> Result<OsPoint, String> {
        Ok(self.desktop.cursor())
    }

    fn ax_tree(&mut self) -> Result<silt_computer::AxNode, String> {
        Err("this desktop has no accessibility tree: the person's desktop is driven by screenshots".into())
    }

    fn ax_act(&mut self, _: &str, _: silt_computer::AxVerb, _: Option<&str>) -> Result<(), String> {
        Err("this desktop has no accessibility tree: the person's desktop is driven by screenshots".into())
    }

    fn windows(&mut self) -> Result<Vec<silt_computer::Window>, String> {
        let sizes = self.desktop.sizes();
        let mut left = 0.0;
        Ok(sizes
            .iter()
            .enumerate()
            .map(|(n, size)| {
                let bounds = OsRect { x: left, y: 0.0, width: size.width.into(), height: size.height.into() };
                left += f64::from(size.width) + f64::from(tiles::GAP);
                silt_computer::Window { title: format!("shared window {}", n + 1), app: String::new(), bounds, focused: false }
            })
            .collect())
    }

    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// The restore token of the portal session last started for a set of
/// apps, so the same set doesn't ask the person again. Another set asks:
/// the windows to share are theirs to pick again.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct Remembered {
    apps: Vec<String>,
    token: String,
}

fn token_path(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("desktop").join("wayland-restore.json")
}

fn app_set(apps: &[App]) -> Vec<String> {
    let mut set: Vec<String> = apps.iter().map(|app| app.as_str().to_owned()).collect();
    set.sort();
    set.dedup();
    set
}

/// The token for `apps`, if the last session was for the same set.
pub(crate) fn restore_token(data_dir: &std::path::Path, apps: &[App]) -> Option<String> {
    let remembered: Remembered = serde_json::from_slice(&std::fs::read(token_path(data_dir)).ok()?).ok()?;
    (remembered.apps == app_set(apps)).then_some(remembered.token)
}

pub(crate) fn remember_token(data_dir: &std::path::Path, apps: &[App], token: Option<&str>) {
    let path = token_path(data_dir);
    match token {
        Some(token) => {
            let remembered = Remembered { apps: app_set(apps), token: token.to_owned() };
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Ok(json) = serde_json::to_vec(&remembered) {
                let _ = std::fs::write(&path, json);
            }
        }
        None => {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// The apps with windows on the person's Wayland desktop, by name, with
/// their windows' titles, as their accessibility trees say. Apps that
/// publish none are missing; the portal's dialog shows every window.
pub(crate) fn open_apps() -> Vec<(String, Vec<String>)> {
    let Ok(bus) = Accessibility::session() else { return Vec::new() };
    bus.apps().unwrap_or_default().into_iter().map(|app| (app.name, app.windows)).collect()
}

/// Whether the shared session's stop shortcut is bound yet.
pub(crate) static STOP_SHORTCUT: tokio::sync::OnceCell<Option<Arc<silt_os::wayland::portal::StopShortcut>>> =
    tokio::sync::OnceCell::const_new();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restore_token_is_kept_for_the_same_apps_only() {
        let dir = tempfile::tempdir().expect("temp dir");
        let apps = [App::new("Firefox"), App::new("ledger")];
        assert_eq!(restore_token(dir.path(), &apps), None);
        remember_token(dir.path(), &apps, Some("t1"));
        let reordered = [App::new("ledger"), App::new("firefox")];
        assert_eq!(restore_token(dir.path(), &reordered).as_deref(), Some("t1"));
        assert_eq!(restore_token(dir.path(), &[App::new("ledger")]), None, "another set asks again");
        remember_token(dir.path(), &apps, None);
        assert_eq!(restore_token(dir.path(), &apps), None, "a session that gave no token forgets the last");
    }
}
