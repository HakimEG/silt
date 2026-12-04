//! Computer use (ADR 0161), with no I/O: the actions every model's calls
//! parse into, the frame that maps its coordinates to the OS's, the
//! profiles that mirror each model family's native tool through MCP, and
//! the rules every call to a desktop goes through. Backends implement
//! [`Computer`]; the computer server runs calls through a [`Session`].
//!
//! A call goes: [`Profile::parse`] into [`Action`]s, [`Session::run`] on
//! the desktop's [`Computer`], [`Profile::answer`] from the [`Outcome`].

pub mod action;
pub mod ax;
pub mod computer;
pub mod fake;
pub mod frame;
pub mod host;
pub mod image;
pub mod key;
pub mod mcp;
pub mod profile;
pub mod rules;
pub mod run;

pub use action::{Action, AxRef, AxVerb, Button, Wait};
pub use computer::{AxNode, Capture, Computer, Input, OsRect, Window};
pub use frame::{DEFAULT_CANVAS, Display, Frame, Grid, OsPoint, Point, Rect, Size, View};
pub use key::{Combo, Key};
pub use mcp::{Content, Tool, ToolResult};
pub use profile::{AX_TOOL, CLAUDE_HALT, Call, CallError, Profile, Target};
pub use rules::{Halt, Hint, Settle};
pub use run::{Done, Outcome, Seen, Session};
