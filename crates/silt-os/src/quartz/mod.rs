//! The person's own Mac desktop (ADR 0161): its screen through
//! ScreenCaptureKit, input as Quartz events posted where the hardware's
//! enter, its windows and apps, their accessibility trees through
//! AXUIElement, Escape held on a real keyboard as the kill switch, and the
//! privacy permissions all of it needs.
//!
//! What needs no Mac (key codes, the pointer's state, geometry, the tree's
//! words) builds and is tested on Linux too.

pub mod keys;
pub mod permissions;
pub mod pointer;
pub mod screen;
pub mod tree;

#[cfg(target_os = "macos")]
#[expect(unsafe_code, reason = "Quartz, ScreenCaptureKit and the accessibility API are C and Objective-C")]
mod ax;
#[cfg(target_os = "macos")]
#[expect(unsafe_code, reason = "Quartz, ScreenCaptureKit and the accessibility API are C and Objective-C")]
mod desktop;
#[cfg(target_os = "macos")]
#[expect(unsafe_code, reason = "an event tap's callback is C")]
mod tap;

#[cfg(target_os = "macos")]
pub use ax::{Act, Node, act, focused_app, tree};
#[cfg(target_os = "macos")]
pub use desktop::{App, Poster, Win, access, app, apps, capture, cursor, main_display, windows};
#[cfg(target_os = "macos")]
pub use tap::EscapeWatch;

#[derive(Debug, thiserror::Error)]
pub enum QuartzError {
    #[error("{0}")]
    Missing(permissions::Missing),
    #[error("the window server gave no {0}")]
    Nothing(&'static str),
    #[error("ScreenCaptureKit failed: {0}")]
    Capture(String),
    #[error("ScreenCaptureKit didn't answer in time")]
    TimedOut,
    #[error("the main display isn't one ScreenCaptureKit can capture")]
    NoDisplay,
    #[error("the accessibility API failed with error {0}")]
    Ax(i32),
    #[error(transparent)]
    BadHandle(#[from] tree::BadHandle),
    #[error("no element is at {0} any more; take a new snapshot")]
    Gone(String),
    #[error("driving a Mac's desktop needs macOS 14 or later")]
    TooOld,
    #[error("a Mac keyboard has no {0} key")]
    NoKey(String),
    #[error("can't start the Escape watch: {0}")]
    Watch(String),
}
