//! Running actions on a [`Computer`] under the [`Rules`]: one
//! [`Session`] per desktop, which the computer server calls in order, one
//! call at a time, so MCP calls sent in parallel still queue.

use std::time::Duration;

use crate::action::{Action, AxRef, AxVerb, Button, Wait};
use crate::ax;
use crate::computer::{AxNode, Computer, Input, Window};
use crate::frame::{Display, Frame, Grid, Point, Size};
use crate::image::{self, DHash, Shot};
use crate::key::Combo;
use crate::rules::{Halt, Hint, Rules, Settle, Settled, Settling, TOLERANCE};

/// What a backend is asked to do for one action.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Input(Input),
    Sleep(Duration),
}

/// The inputs `action` is made of, or none for an action that isn't
/// input.
pub fn inputs(action: &Action, frame: &Frame) -> Vec<Step> {
    let to = |p: Point| Step::Input(Input::MoveTo(frame.to_os(p)));
    let moved = |at: Option<Point>| at.map(to).into_iter();
    let mut steps = Vec::new();
    match action {
        Action::Click { at, button, count, modifiers } => {
            steps.extend(moved(*at));
            held(&mut steps, modifiers, |s| {
                for _ in 0..*count {
                    s.push(Step::Input(Input::Press(*button)));
                    s.push(Step::Input(Input::Release(*button)));
                }
            });
        }
        Action::Drag { path, button, modifiers } => held(&mut steps, modifiers, |s| {
            let mut points = path.iter();
            if let Some(first) = points.next() {
                s.push(to(*first));
                s.push(Step::Input(Input::Press(*button)));
                s.extend(points.map(|p| to(*p)));
                s.push(Step::Input(Input::Release(*button)));
            }
        }),
        Action::Move { to: p, modifiers } => held(&mut steps, modifiers, |s| s.push(to(*p))),
        Action::MouseDown { at, button } => {
            steps.extend(moved(*at));
            steps.push(Step::Input(Input::Press(*button)));
        }
        Action::MouseUp { at, button } => {
            steps.extend(moved(*at));
            steps.push(Step::Input(Input::Release(*button)));
        }
        Action::Scroll { at, dx, dy, modifiers } => {
            steps.extend(moved(*at));
            held(&mut steps, modifiers, |s| {
                s.push(Step::Input(Input::Wheel { dx: *dx, dy: *dy }));
            });
        }
        Action::Type { text } => steps.push(Step::Input(Input::Text(text.clone()))),
        Action::Key { combo, repeat } => {
            for _ in 0..*repeat {
                held(&mut steps, combo, |_| {});
            }
        }
        Action::HoldKey { combo, duration } => {
            held(&mut steps, combo, |s| s.push(Step::Sleep(*duration)));
        }
        Action::KeyDown { key } => steps.push(Step::Input(Input::KeyDown(*key))),
        Action::KeyUp { key } => steps.push(Step::Input(Input::KeyUp(*key))),
        Action::Wait(_)
        | Action::Screenshot
        | Action::Zoom { .. }
        | Action::CursorPosition
        | Action::AxSnapshot
        | Action::AxAct { .. } => {}
    }
    steps
}

/// `combo` pressed in order around `inner`, released in reverse.
fn held(steps: &mut Vec<Step>, combo: &Combo, inner: impl FnOnce(&mut Vec<Step>)) {
    steps.extend(combo.0.iter().map(|k| Step::Input(Input::KeyDown(*k))));
    inner(steps);
    steps.extend(combo.0.iter().rev().map(|k| Step::Input(Input::KeyUp(*k))));
}

/// What one action came to.
#[derive(Debug, Clone, PartialEq)]
pub enum Done {
    Ran,
    /// It ran, and shows the model this.
    Seen(Seen),
    Failed(Failure),
    /// Refused under the rules, without running.
    Refused(Halt),
}

impl Done {
    pub const fn ran(&self) -> bool {
        matches!(self, Done::Ran | Done::Seen(_))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Seen {
    Image(Shot),
    /// The pointer, in canvas pixels.
    Cursor(Point),
    /// A snapshot of the accessibility tree, or what an action changed in
    /// it.
    Ax(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub code: Code,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    /// A ref that isn't in the last snapshot.
    StaleRef,
    /// The backend failed: the desktop, its capture or its input.
    Backend,
}

impl Code {
    pub const fn as_str(self) -> &'static str {
        match self {
            Code::StaleRef => "stale_ref",
            Code::Backend => "runtime_error",
        }
    }
}

/// What a call's actions came to, one [`Done`] each.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Outcome {
    pub done: Vec<Done>,
    pub hint: Option<Hint>,
    /// The windows after the call, when asked for.
    pub windows: Option<Vec<Window>>,
}

impl Outcome {
    /// How many actions ran.
    pub fn completed(&self) -> usize {
        self.done.iter().filter(|d| d.ran()).count()
    }

    /// The first action that failed or was refused.
    pub fn first_error(&self) -> Option<(usize, &Done)> {
        self.done.iter().enumerate().find(|(_, d)| !d.ran())
    }
}

/// One desktop as one run's model drives it.
#[derive(Debug, Clone)]
pub struct Session {
    frame: Frame,
    rules: Rules,
    settle: Settle,
    /// The backend handle of each ref: those of the last snapshot, then
    /// those of nodes later diffs showed.
    refs: Vec<String>,
    /// The tree as the model last saw it, in a snapshot or a diff.
    tree: Option<AxNode>,
}

impl Session {
    pub fn new(display: Display, max_canvas: Size, grid: Grid) -> Self {
        Self {
            frame: Frame::new(display, max_canvas, grid),
            rules: Rules::default(),
            settle: Settle::default(),
            refs: Vec::new(),
            tree: None,
        }
    }

    pub const fn frame(&self) -> &Frame {
        &self.frame
    }

    pub const fn rules(&self) -> &Rules {
        &self.rules
    }

    #[must_use]
    pub const fn with_settle(mut self, settle: Settle) -> Self {
        self.settle = settle;
        self
    }

    /// Runs `actions` in order. Once one fails or is refused, later input
    /// is refused too, while later looks still run and lift the halt.
    pub fn run<C: Computer>(&mut self, computer: &mut C, actions: &[Action], windows: bool) -> Outcome {
        let mut outcome = Outcome::default();
        let mut now = None;
        if actions.iter().any(Action::is_input) && self.rules.admit().is_ok() {
            match hash(computer) {
                Ok(h) => {
                    self.rules.check(h);
                    now = Some(h);
                }
                Err(message) => {
                    self.rules.failed();
                    outcome.done.push(Done::Failed(backend(message)));
                }
            }
        }
        for action in actions.iter().skip(outcome.done.len()) {
            let done = if action.is_input() {
                match self.rules.admit() {
                    Ok(()) => self.input(computer, action, &mut now, &mut outcome.hint),
                    Err(halt) => Done::Refused(halt),
                }
            } else {
                self.other(computer, action, &mut now)
            };
            if let Done::Failed(_) = done {
                self.rules.failed();
            }
            outcome.done.push(done);
        }
        if windows {
            outcome.windows = computer.windows().ok();
        }
        outcome
    }

    fn input<C: Computer>(
        &mut self,
        computer: &mut C,
        action: &Action,
        now: &mut Option<DHash>,
        hint: &mut Option<Hint>,
    ) -> Done {
        if let Action::AxAct { target, verb, value } = action {
            return self.ax_act(computer, target, *verb, value.as_deref(), now, hint);
        }
        let before = *now;
        let ran = inputs(action, &self.frame)
            .iter()
            .try_for_each(|step| match step {
                Step::Input(input) => computer.inject(input),
                Step::Sleep(d) => {
                    computer.sleep(*d);
                    Ok(())
                }
            })
            .map_err(|e| e.to_string());
        if let Err(message) = ran {
            return Done::Failed(backend(message));
        }
        let after = match self.settled(computer, self.settle) {
            Ok(h) => h,
            Err(message) => return Done::Failed(backend(message)),
        };
        self.rules.acted(after);
        *now = Some(after);
        if let (Action::Click { at: Some(at), .. }, Some(before)) = (action, before)
            && let Some(h) = self.rules.clicked(*at, before, after)
        {
            *hint = Some(h);
        }
        Done::Ran
    }

    /// Acts on a ref once it's found in the live tree, then waits for the
    /// screen and the tree to settle and shows what changed: refs from an
    /// old snapshot are never acted on blind.
    fn ax_act<C: Computer>(
        &mut self,
        computer: &mut C,
        target: &AxRef,
        verb: AxVerb,
        value: Option<&str>,
        now: &mut Option<DHash>,
        hint: &mut Option<Hint>,
    ) -> Done {
        let stale = |message: String| Done::Failed(Failure { code: Code::StaleRef, message });
        let Some(handle) =
            usize::try_from(target.index()).ok().and_then(|i| i.checked_sub(1)).and_then(|i| self.refs.get(i)).cloned()
        else {
            return stale(format!("{target} isn't in the last snapshot: take a new one"));
        };
        let live = match computer.ax_tree() {
            Ok(tree) => tree,
            Err(e) => return Done::Failed(backend(e.to_string())),
        };
        if !ax::contains(&live, &handle) {
            return stale(format!("{target} is gone from the window: take a new snapshot"));
        }
        let before = *now;
        if let Err(e) = computer.ax_act(&handle, verb, value) {
            return Done::Failed(backend(e.to_string()));
        }
        let settled = self.settled(computer, self.settle).and_then(|h| Ok((h, self.ax_settled(computer)?)));
        let (screen, tree) = match settled {
            Ok(both) => both,
            Err(message) => return Done::Failed(backend(message)),
        };
        let known = self.tree.take().unwrap_or(live);
        let changes = ax::diff(&known, &tree, &mut self.refs);
        self.tree = Some(tree);
        self.rules.acted(screen);
        *now = Some(screen);
        let idle = changes.is_none() && before.is_some_and(|b| b.same(screen, TOLERANCE));
        if let Some(h) = self.rules.ax_acted(target, idle) {
            *hint = Some(h);
        }
        Done::Seen(Seen::Ax(changes.unwrap_or_else(|| "No change in the accessibility tree.\n".to_owned())))
    }

    /// Reads the tree until two reads in a row agree or the time runs out:
    /// a toolkit can update it after the screen has settled.
    fn ax_settled<C: Computer>(&self, computer: &mut C) -> Result<AxNode, String> {
        let mut last = computer.ax_tree().map_err(|e| e.to_string())?;
        let mut waited = Duration::ZERO;
        while waited < self.settle.timeout {
            computer.sleep(self.settle.interval);
            waited += self.settle.interval;
            let next = computer.ax_tree().map_err(|e| e.to_string())?;
            if next == last {
                break;
            }
            last = next;
        }
        Ok(last)
    }

    fn other<C: Computer>(&mut self, computer: &mut C, action: &Action, now: &mut Option<DHash>) -> Done {
        let result = match action {
            Action::Wait(Wait::For(d)) => {
                computer.sleep(*d);
                Ok(Done::Ran)
            }
            Action::Wait(Wait::Settled(timeout)) => {
                let settle = Settle { timeout: *timeout, ..self.settle };
                self.settled(computer, settle).map(|h| {
                    *now = Some(h);
                    Done::Ran
                })
            }
            Action::Screenshot | Action::Zoom { .. } => self.look(computer, action, now),
            Action::CursorPosition => {
                computer.cursor().map(|p| Done::Seen(Seen::Cursor(self.frame.from_os(p)))).map_err(|e| e.to_string())
            }
            Action::AxSnapshot => computer.ax_tree().map_err(|e| e.to_string()).and_then(|tree| {
                let h = hash(computer)?;
                let snapshot = ax::snapshot(&tree);
                self.refs = snapshot.handles;
                self.tree = Some(tree);
                self.rules.looked(h);
                *now = Some(h);
                Ok(Done::Seen(Seen::Ax(snapshot.text)))
            }),
            _ => unreachable!("input is run by Session::input"),
        };
        result.unwrap_or_else(|message| Done::Failed(backend(message)))
    }

    fn look<C: Computer>(&mut self, computer: &mut C, action: &Action, now: &mut Option<DHash>) -> Result<Done, String> {
        let capture = computer.capture().map_err(|e| e.to_string())?;
        let h = DHash::of(&capture).map_err(|e| e.to_string())?;
        let shot = match action {
            Action::Zoom { region } => {
                let crop = self.frame.to_physical(*region);
                let out = Size::new(crop.width, crop.height).fit(self.frame.canvas());
                image::shot(&capture, crop, out)
            }
            _ => image::shot(&capture, image::whole(&capture), self.frame.canvas()),
        }
        .map_err(|e| e.to_string())?;
        self.rules.looked(h);
        *now = Some(h);
        Ok(Done::Seen(Seen::Image(shot)))
    }

    /// Captures until the screen stops changing or the time runs out.
    fn settled<C: Computer>(&self, computer: &mut C, settle: Settle) -> Result<DHash, String> {
        let mut settling = Settling::new(settle);
        loop {
            let h = hash(computer)?;
            match settling.feed(h) {
                Settled::Wait(d) => computer.sleep(d),
                Settled::Yes | Settled::TimedOut => return Ok(h),
            }
        }
    }
}

fn hash<C: Computer>(computer: &mut C) -> Result<DHash, String> {
    let capture = computer.capture().map_err(|e| e.to_string())?;
    DHash::of(&capture).map_err(|e| e.to_string())
}

fn backend(message: String) -> Failure {
    Failure { code: Code::Backend, message }
}

/// The button a profile's name means.
pub(crate) fn button(name: &str) -> Option<Button> {
    Some(match name {
        "left" => Button::Left,
        "right" => Button::Right,
        "middle" | "wheel" => Button::Middle,
        "back" => Button::Back,
        "forward" => Button::Forward,
        _ => return None,
    })
}
