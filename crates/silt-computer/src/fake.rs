//! A desktop in memory, for tests here and in the crates that build on
//! this one.

use std::time::Duration;

use crate::action::AxVerb;
use crate::computer::{AxNode, Capture, Computer, Input, Window};
use crate::frame::{Display, OsPoint, Size};

/// Records what it's sent; its screen changes only when a test says so.
#[derive(Debug, Clone)]
pub struct FakeComputer {
    pub display: Display,
    pub screen: Capture,
    /// The screen the next input leaves, as a click that opens a dialog.
    pub next_screen: Option<Capture>,
    pub cursor: OsPoint,
    pub tree: AxNode,
    /// The tree the next accessibility action leaves.
    pub next_tree: Option<AxNode>,
    pub windows: Vec<Window>,
    /// The next input fails with this.
    pub fail: Option<String>,
    pub inputs: Vec<Input>,
    pub acted: Vec<(String, AxVerb, Option<String>)>,
    pub slept: Duration,
}

impl FakeComputer {
    /// A `width`x`height` physical display at `scale`, in a flat grey.
    pub fn new(width: u32, height: u32, scale: f64) -> Self {
        let size = Size::new(width, height);
        Self {
            display: Display { physical: size, origin: OsPoint { x: 0.0, y: 0.0 }, scale },
            screen: pattern(size, 0),
            next_screen: None,
            cursor: OsPoint { x: 0.0, y: 0.0 },
            tree: AxNode {
                handle: "root".to_owned(),
                role: "desktop frame".to_owned(),
                name: "Desktop".to_owned(),
                value: None,
                bounds: None,
                states: Vec::new(),
                children: Vec::new(),
            },
            next_tree: None,
            windows: Vec::new(),
            fail: None,
            inputs: Vec::new(),
            acted: Vec::new(),
            slept: Duration::ZERO,
        }
    }
}

/// A screen of vertical bands, a different one for each `seed`, so their
/// difference hashes are far apart.
pub fn pattern(size: Size, seed: u32) -> Capture {
    let band = (size.width / 9).max(1);
    let mut rgba = Vec::with_capacity(size.width as usize * size.height as usize * 4);
    for y in 0..size.height {
        for x in 0..size.width {
            let v = (x / band).wrapping_mul(37).wrapping_add(seed * 101 + (y / 97) * 13) % 256;
            let v = u8::try_from(v).unwrap_or(0);
            rgba.extend([v, v, v, 255]);
        }
    }
    Capture { size, rgba }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct FakeError(String);

impl Computer for FakeComputer {
    type Error = FakeError;

    fn display(&self) -> Display {
        self.display
    }

    fn capture(&mut self) -> Result<Capture, FakeError> {
        Ok(self.screen.clone())
    }

    fn inject(&mut self, input: &Input) -> Result<(), FakeError> {
        if let Some(message) = self.fail.take() {
            return Err(FakeError(message));
        }
        if let Input::MoveTo(p) = input {
            self.cursor = *p;
        }
        if let Some(next) = self.next_screen.take() {
            self.screen = next;
        }
        self.inputs.push(input.clone());
        Ok(())
    }

    fn cursor(&mut self) -> Result<OsPoint, FakeError> {
        Ok(self.cursor)
    }

    fn ax_tree(&mut self) -> Result<AxNode, FakeError> {
        Ok(self.tree.clone())
    }

    fn ax_act(&mut self, handle: &str, verb: AxVerb, value: Option<&str>) -> Result<(), FakeError> {
        if let Some(message) = self.fail.take() {
            return Err(FakeError(message));
        }
        self.acted.push((handle.to_owned(), verb, value.map(str::to_owned)));
        if let Some(next) = self.next_tree.take() {
            self.tree = next;
        }
        Ok(())
    }

    fn windows(&mut self) -> Result<Vec<Window>, FakeError> {
        Ok(self.windows.clone())
    }

    fn sleep(&mut self, duration: Duration) {
        self.slept += duration;
    }
}
