//! The person's own desktop on a Wayland session (ADR 0161), which a
//! client can neither read nor drive directly: xdg-desktop-portal's
//! RemoteDesktop session asks the person which windows to share and
//! whether to allow input. Frames come over PipeWire, input goes over EIS,
//! and the shared windows are laid side by side as the agent's screen.

pub mod eis;
pub mod keymap;
pub mod lock;
#[expect(unsafe_code, reason = "libpipewire's C interface, loaded at run time, has no safe wrapper")]
pub mod pipewire;
pub mod pod;
pub mod portal;
pub mod tiles;

use std::os::fd::OwnedFd;
use std::time::Duration;

use silt_computer::{Capture, OsPoint, Size};

use self::eis::{EisError, Input};
use self::lock::LockWatch;
use self::pipewire::{PipeWireError, Screen};
use self::portal::{Shared, SharedWindow};
use self::tiles::Placement;

/// How long a capture waits for every shared window's first frame.
const FIRST_FRAMES: Duration = Duration::from_secs(5);

/// Whether this is a Wayland session, which the X11 desktop can't drive:
/// `WAYLAND_DISPLAY` is set and the session doesn't say it's X11. XWayland
/// sets `DISPLAY` too, but XTest there reaches only X11 windows.
pub fn is_session() -> bool {
    session_is_wayland(std::env::var_os("WAYLAND_DISPLAY").as_deref(), std::env::var("XDG_SESSION_TYPE").ok().as_deref())
}

fn session_is_wayland(wayland_display: Option<&std::ffi::OsStr>, session_type: Option<&str>) -> bool {
    wayland_display.is_some_and(|display| !display.is_empty()) && session_type != Some("x11")
}

#[derive(Debug, thiserror::Error)]
pub enum WaylandError {
    #[error(transparent)]
    Screen(#[from] PipeWireError),
    #[error(transparent)]
    Input(#[from] EisError),
    #[error("the session has no {0} connection left")]
    Taken(&'static str),
    #[error("the person's screen is locked")]
    Locked,
    #[error("that point isn't on a shared window")]
    Outside,
}

/// The shared windows, read and driven.
pub struct Desktop {
    screen: Screen,
    input: Input,
    windows: Vec<SharedWindow>,
    /// Each window's place as last captured, which is the screen's layout.
    placements: Vec<Placement>,
    cursor: OsPoint,
    lock: LockWatch,
}

impl Desktop {
    /// Opens the session's frames and input, and waits for the first
    /// frames, which give the layout.
    pub fn open(shared: &mut Shared) -> Result<Self, WaylandError> {
        let pipewire = shared.pipewire.take().ok_or(WaylandError::Taken("PipeWire"))?;
        let eis = shared.eis.take().ok_or(WaylandError::Taken("input"))?;
        Self::on(pipewire, eis, shared.windows.clone())
    }

    /// Reads `windows` from the PipeWire remote `pipewire` and sends input
    /// over the EIS connection `eis`.
    pub fn on(pipewire: OwnedFd, eis: OwnedFd, windows: Vec<SharedWindow>) -> Result<Self, WaylandError> {
        let nodes: Vec<u32> = windows.iter().map(|window| window.node).collect();
        let screen = Screen::open(pipewire, &nodes)?;
        let input = Input::connect(eis)?;
        let placements = screen.frames(FIRST_FRAMES)?.into_iter().map(|tile| tile.placement).collect();
        Ok(Self { screen, input, windows, placements, cursor: OsPoint { x: 0.0, y: 0.0 }, lock: LockWatch::new() })
    }

    /// The screen's size as last captured.
    pub fn size(&self) -> Size {
        tiles::screen(&self.sizes())
    }

    /// The tiles' sizes, left to right.
    pub fn sizes(&self) -> Vec<Size> {
        self.placements.iter().map(|placement| placement.size).collect()
    }

    /// Refuses while the screen is locked. A screen whose state nothing
    /// reports, as on a desktop without logind, counts as unlocked.
    pub fn unlocked(&self) -> Result<(), WaylandError> {
        if self.lock.locked() == Some(true) { Err(WaylandError::Locked) } else { Ok(()) }
    }

    pub fn capture(&mut self) -> Result<Capture, WaylandError> {
        self.unlocked()?;
        let tiles = self.screen.frames(FIRST_FRAMES)?;
        self.placements = tiles.iter().map(|tile| tile.placement).collect();
        Ok(tiles::compose(&tiles))
    }

    /// Moves the pointer to `at` on the screen, which must be on a window.
    pub fn move_to(&mut self, at: OsPoint) -> Result<(), WaylandError> {
        self.unlocked()?;
        let hit = tiles::hit(&self.sizes(), at).ok_or(WaylandError::Outside)?;
        let regions = self.input.regions()?;
        let window = &self.windows[hit.tile];
        let region = match &window.mapping_id {
            Some(id) => regions.iter().find(|region| region.mapping_id.as_deref() == Some(id)),
            // An older portal names no mapping: one window and one region
            // can only be each other.
            None if self.windows.len() == 1 && regions.len() == 1 => regions.first(),
            None => None,
        };
        let region = region.ok_or(EisError::NoRegion)?;
        let (x, y) = self.placements[hit.tile].in_frame(hit);
        self.input.move_to(region.x + x * region.width, region.y + y * region.height)?;
        self.cursor = at;
        Ok(())
    }

    /// Where Silt last put the pointer: Wayland doesn't tell a client
    /// where it is.
    pub const fn cursor(&self) -> OsPoint {
        self.cursor
    }

    /// Whether Silt's pointer is on a window now.
    pub fn pointer_on_window(&self) -> bool {
        tiles::hit(&self.sizes(), self.cursor).is_some()
    }

    pub fn button(&mut self, code: u32, down: bool) -> Result<(), WaylandError> {
        self.unlocked()?;
        Ok(self.input.button(code, down)?)
    }

    pub fn wheel(&mut self, dx: i32, dy: i32) -> Result<(), WaylandError> {
        self.unlocked()?;
        Ok(self.input.wheel(dx, dy)?)
    }

    pub fn key(&mut self, keysym: u32, down: bool) -> Result<(), WaylandError> {
        self.unlocked()?;
        Ok(self.input.key(keysym, down)?)
    }

    pub fn text(&mut self, text: &str) -> Result<(), WaylandError> {
        self.unlocked()?;
        Ok(self.input.text(text)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wayland_session_is_told_from_an_x11_one() {
        let display = Some(std::ffi::OsStr::new("wayland-0"));
        assert!(session_is_wayland(display, Some("wayland")));
        assert!(session_is_wayland(display, None), "a compositor started by hand sets no session type");
        assert!(!session_is_wayland(display, Some("x11")), "a nested compositor in an X11 session");
        assert!(!session_is_wayland(None, Some("wayland")));
        assert!(!session_is_wayland(Some(std::ffi::OsStr::new("")), None));
    }
}
