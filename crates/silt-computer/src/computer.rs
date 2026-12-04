//! What a backend does: the one trait the virtual desktop and the
//! person's own implement in `silt-os` (ADR 0045, ADR 0161).

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::action::{AxVerb, Button};
use crate::frame::{Display, OsPoint, Size};
use crate::key::Key;

/// One input event, in OS units. Actions turn into these
/// ([`crate::run::Session::run`]), so a backend only injects primitives.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Input {
    MoveTo(OsPoint),
    Press(Button),
    Release(Button),
    /// Wheel notches: positive `dy` down, positive `dx` right.
    Wheel {
        dx: i32,
        dy: i32,
    },
    KeyDown(Key),
    KeyUp(Key),
    /// Text typed as it is, whatever the keyboard layout.
    Text(String),
}

/// A capture of the whole display at its physical size.
#[derive(Clone, PartialEq, Eq)]
pub struct Capture {
    pub size: Size,
    /// Row-major RGBA, 4 bytes a pixel.
    pub rgba: Vec<u8>,
}

impl fmt::Debug for Capture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Capture").field("size", &self.size).field("bytes", &self.rgba.len()).finish()
    }
}

/// A rectangle in OS units.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct OsRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// A top-level window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub title: String,
    pub app: String,
    pub bounds: OsRect,
    pub focused: bool,
}

/// A node of the accessibility tree, as AT-SPI2, AXUIElement and UI
/// Automation each describe one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AxNode {
    /// The backend's handle for it, opaque to everything else.
    pub handle: String,
    pub role: String,
    pub name: String,
    pub value: Option<String>,
    pub bounds: Option<OsRect>,
    /// Such as `focused`, `checked`, `disabled`, `expanded`.
    pub states: Vec<String>,
    pub children: Vec<AxNode>,
}

/// A desktop the model drives. Every call blocks until done; the
/// [`crate::run::Session`] holds the rules around them.
pub trait Computer {
    type Error: fmt::Display;

    fn display(&self) -> Display;

    fn capture(&mut self) -> Result<Capture, Self::Error>;

    fn inject(&mut self, input: &Input) -> Result<(), Self::Error>;

    fn cursor(&mut self) -> Result<OsPoint, Self::Error>;

    /// The focused window's tree, or the desktop's.
    fn ax_tree(&mut self) -> Result<AxNode, Self::Error>;

    fn ax_act(&mut self, handle: &str, verb: AxVerb, value: Option<&str>) -> Result<(), Self::Error>;

    fn windows(&mut self) -> Result<Vec<Window>, Self::Error>;

    /// Waits. A backend's tests can make it pass no time at all.
    fn sleep(&mut self, duration: Duration);
}
