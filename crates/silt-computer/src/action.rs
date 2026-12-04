//! The actions every profile's calls parse into: one list, whatever the
//! model's format, in canvas pixels.

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::frame::{Point, Rect};
use crate::key::{Combo, Key};

/// The longest a single wait or held key may last: Claude's 300 s.
pub const MAX_DURATION: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Button {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Action {
    /// `count` clicks: 2 is a double click, 3 a triple. `at` is where the
    /// pointer moves first, or where it is.
    Click {
        at: Option<Point>,
        button: Button,
        count: u8,
        modifiers: Combo,
    },
    /// Press at the path's first point, move through the rest, release.
    Drag {
        path: Vec<Point>,
        button: Button,
        modifiers: Combo,
    },
    Move {
        to: Point,
        modifiers: Combo,
    },
    MouseDown {
        at: Option<Point>,
        button: Button,
    },
    MouseUp {
        at: Option<Point>,
        button: Button,
    },
    /// Wheel notches: positive `dy` scrolls down, positive `dx` right.
    Scroll {
        at: Option<Point>,
        dx: i32,
        dy: i32,
        modifiers: Combo,
    },
    Type {
        text: String,
    },
    /// The combination pressed and released `repeat` times.
    Key {
        combo: Combo,
        repeat: u16,
    },
    /// The combination held down for `duration`.
    HoldKey {
        combo: Combo,
        duration: Duration,
    },
    KeyDown {
        key: Key,
    },
    KeyUp {
        key: Key,
    },
    Wait(Wait),
    Screenshot,
    /// The region at full resolution, fitted to the canvas.
    Zoom {
        region: Rect,
    },
    CursorPosition,
    AxSnapshot,
    AxAct {
        target: AxRef,
        verb: AxVerb,
        value: Option<String>,
    },
}

impl Action {
    /// Whether it acts on the desktop, so the halt and stale rules apply.
    pub const fn is_input(&self) -> bool {
        matches!(
            self,
            Action::Click { .. }
                | Action::Drag { .. }
                | Action::Move { .. }
                | Action::MouseDown { .. }
                | Action::MouseUp { .. }
                | Action::Scroll { .. }
                | Action::Type { .. }
                | Action::Key { .. }
                | Action::HoldKey { .. }
                | Action::KeyDown { .. }
                | Action::KeyUp { .. }
                | Action::AxAct { .. }
        )
    }

    /// Whether it shows the model the screen as it is now, which lifts a
    /// halt.
    pub const fn is_look(&self) -> bool {
        matches!(self, Action::Screenshot | Action::Zoom { .. } | Action::AxSnapshot)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Wait {
    For(Duration),
    /// Until the screen stops changing, at most this long.
    Settled(Duration),
}

/// An accessibility node's short name in the last snapshot: `r12`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AxRef(u32);

impl AxRef {
    pub const fn new(n: u32) -> Self {
        Self(n)
    }

    pub const fn index(&self) -> u32 {
        self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} isn't a ref such as r12")]
pub struct BadRef(String);

impl FromStr for AxRef {
    type Err = BadRef;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.strip_prefix('r')
            .filter(|n| !n.starts_with('0'))
            .and_then(|n| n.parse().ok())
            .map(AxRef)
            .ok_or_else(|| BadRef(s.to_owned()))
    }
}

impl TryFrom<String> for AxRef {
    type Error = BadRef;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<AxRef> for String {
    fn from(r: AxRef) -> Self {
        r.to_string()
    }
}

impl fmt::Display for AxRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "r{}", self.0)
    }
}

/// What an accessibility action does to its node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AxVerb {
    /// Its default action: press a button, follow a link, toggle a box.
    Click,
    Focus,
    /// Replace its text or value with `value`.
    SetValue,
    /// Select it, in a list or a tab strip.
    Select,
    Expand,
    Collapse,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs() {
        assert_eq!("r12".parse::<AxRef>().unwrap(), AxRef::new(12));
        assert_eq!(AxRef::new(3).to_string(), "r3");
        for bad in ["12", "r", "r0", "r01", "w1", "r-1", "r1x"] {
            assert!(bad.parse::<AxRef>().is_err(), "{bad}");
        }
    }
}
