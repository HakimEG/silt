//! The rules every call to one desktop goes through (ADR 0161), kept
//! apart from running actions so they can be checked on their own.
//!
//! - **Halt.** After a failed action, input is refused until the model
//!   looks again: a screenshot, a zoom or an accessibility snapshot.
//! - **Stale state.** So is input once the screen changed since the model
//!   last looked, or since its own last action settled: a dialog that
//!   opened on its own moves what the model would click.
//! - **Loops.** Clicks near one spot that leave the screen as it was earn a
//!   hint to try something else, as do accessibility actions on one ref
//!   that change neither the screen nor the accessibility tree.

use std::time::Duration;

use crate::action::AxRef;
use crate::frame::Point;
use crate::image::DHash;

/// Bits of a [`DHash`] two captures may differ by and still be the same
/// screen: a caret, a clock, a spinner.
pub const TOLERANCE: u32 = 3;

/// Clicks within this many canvas pixels count as the same spot.
pub const LOOP_RADIUS: f64 = 50.0;

/// How many such clicks on an unchanged screen make a loop.
pub const LOOP_CLICKS: usize = 3;

/// Why input is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Halt {
    /// The model hasn't looked at this desktop yet.
    Unseen,
    /// An earlier action failed.
    Failed,
    /// The screen changed since the model last saw it.
    Changed,
}

impl Halt {
    /// Why, for the model, and what to do.
    pub const fn message(self) -> &'static str {
        match self {
            Halt::Unseen => "Not executed: take a screenshot or an accessibility snapshot of this desktop first.",
            Halt::Failed => {
                "Not executed: an earlier computer action failed. Take a screenshot or an accessibility snapshot, then plan from it."
            }
            Halt::Changed => {
                "Not executed: the screen changed since you last looked. Take a screenshot or an accessibility snapshot, then plan from it."
            }
        }
    }
}

/// A hint for the model beside an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hint {
    /// Clicks near one spot haven't changed the screen.
    Loop,
    /// Actions on one ref changed neither the screen nor the tree.
    AxLoop,
}

impl Hint {
    pub const fn message(self) -> &'static str {
        match self {
            Hint::Loop => {
                "The last clicks near this spot left the screen unchanged. Look again and try something else: another target, a key, or the accessibility tree."
            }
            Hint::AxLoop => {
                "The last actions on this ref changed neither the screen nor the accessibility tree. Look again and try something else: another node, another action, a key, or a screenshot."
            }
        }
    }
}

/// One desktop's rules state.
#[derive(Debug, Clone)]
pub struct Rules {
    halt: Option<Halt>,
    /// The screen as the model last saw it or its last action left it.
    known: Option<DHash>,
    /// Recent clicks that left the screen unchanged.
    idle_clicks: Vec<Point>,
    /// Recent accessibility actions that changed nothing.
    idle_acts: Vec<AxRef>,
}

impl Default for Rules {
    fn default() -> Self {
        Self { halt: Some(Halt::Unseen), known: None, idle_clicks: Vec::new(), idle_acts: Vec::new() }
    }
}

impl Rules {
    pub const fn halt(&self) -> Option<Halt> {
        self.halt
    }

    /// The screen as it is at the start of a call that has input.
    pub fn check(&mut self, now: DHash) {
        if self.halt.is_none() && self.known.is_some_and(|k| !k.same(now, TOLERANCE)) {
            self.halt = Some(Halt::Changed);
        }
    }

    /// Whether input may run now.
    pub const fn admit(&self) -> Result<(), Halt> {
        match self.halt {
            Some(halt) => Err(halt),
            None => Ok(()),
        }
    }

    /// The model was shown the screen as `now`.
    pub fn looked(&mut self, now: DHash) {
        self.halt = None;
        self.known = Some(now);
        self.idle_clicks.clear();
        self.idle_acts.clear();
    }

    /// The model's own action settled with the screen as `now`.
    pub fn acted(&mut self, now: DHash) {
        self.known = Some(now);
    }

    pub fn failed(&mut self) {
        self.halt = Some(Halt::Failed);
    }

    /// A click at `at` that took the screen from `before` to `after`.
    pub fn clicked(&mut self, at: Point, before: DHash, after: DHash) -> Option<Hint> {
        if !before.same(after, TOLERANCE) {
            self.idle_clicks.clear();
            return None;
        }
        self.idle_clicks.retain(|p| p.distance(at) <= LOOP_RADIUS);
        self.idle_clicks.push(at);
        (self.idle_clicks.len() >= LOOP_CLICKS).then_some(Hint::Loop)
    }

    /// An accessibility action on `target`; `idle` when it left both the
    /// screen and the tree as they were.
    pub fn ax_acted(&mut self, target: &AxRef, idle: bool) -> Option<Hint> {
        if !idle {
            self.idle_acts.clear();
            return None;
        }
        self.idle_acts.retain(|r| r == target);
        self.idle_acts.push(target.clone());
        (self.idle_acts.len() >= LOOP_CLICKS).then_some(Hint::AxLoop)
    }
}

/// How settling waits for the screen to stop changing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settle {
    pub interval: Duration,
    /// Consecutive unchanged captures that count as settled.
    pub stable: u32,
    pub timeout: Duration,
}

impl Default for Settle {
    fn default() -> Self {
        Self { interval: Duration::from_millis(100), stable: 2, timeout: Duration::from_secs(2) }
    }
}

/// Settling, without a clock: fed each capture's hash, it says how long to
/// wait for the next, or that the screen settled.
#[derive(Debug, Clone)]
pub struct Settling {
    settle: Settle,
    last: Option<DHash>,
    stable: u32,
    waited: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settled {
    Wait(Duration),
    Yes,
    /// Still changing when the time ran out: an animation, a video.
    TimedOut,
}

impl Settling {
    pub const fn new(settle: Settle) -> Self {
        Self { settle, last: None, stable: 0, waited: Duration::ZERO }
    }

    pub fn feed(&mut self, hash: DHash) -> Settled {
        if self.last.is_some_and(|l| l.same(hash, TOLERANCE)) {
            self.stable += 1;
        } else {
            self.stable = 0;
        }
        self.last = Some(hash);
        if self.stable >= self.settle.stable {
            return Settled::Yes;
        }
        if self.waited >= self.settle.timeout {
            return Settled::TimedOut;
        }
        self.waited += self.settle.interval;
        Settled::Wait(self.settle.interval)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: DHash = DHash(0);
    const B: DHash = DHash(u64::MAX);

    #[test]
    fn input_waits_for_a_first_look() {
        let mut r = Rules::default();
        assert_eq!(r.admit(), Err(Halt::Unseen));
        r.looked(A);
        assert_eq!(r.admit(), Ok(()));
    }

    #[test]
    fn halt_after_a_failure_until_a_look() {
        let mut r = Rules::default();
        r.looked(A);
        r.failed();
        assert_eq!(r.admit(), Err(Halt::Failed));
        r.check(A);
        assert_eq!(r.admit(), Err(Halt::Failed));
        r.looked(A);
        assert_eq!(r.admit(), Ok(()));
    }

    #[test]
    fn stale_when_the_screen_changed_on_its_own() {
        let mut r = Rules::default();
        r.looked(A);
        r.check(DHash(0b11));
        assert_eq!(r.admit(), Ok(()), "a caret's few bits");
        r.check(B);
        assert_eq!(r.admit(), Err(Halt::Changed));
        r.looked(B);
        r.acted(A);
        r.check(A);
        assert_eq!(r.admit(), Ok(()), "the model's own action changed it");
    }

    #[test]
    fn loops_of_idle_clicks() {
        let mut r = Rules::default();
        r.looked(A);
        assert_eq!(r.clicked(Point::new(100, 100), A, A), None);
        assert_eq!(r.clicked(Point::new(120, 110), A, A), None);
        assert_eq!(r.clicked(Point::new(400, 400), A, A), None, "far away");
        assert_eq!(r.clicked(Point::new(410, 390), A, A), None);
        assert_eq!(r.clicked(Point::new(405, 420), A, A), Some(Hint::Loop));
        assert_eq!(r.clicked(Point::new(405, 420), A, B), None, "it changed");
        assert_eq!(r.clicked(Point::new(405, 420), B, B), None);
    }

    #[test]
    fn loops_of_idle_ax_actions() {
        let mut r = Rules::default();
        let (r2, r3) = (AxRef::new(2), AxRef::new(3));
        assert_eq!(r.ax_acted(&r2, true), None);
        assert_eq!(r.ax_acted(&r3, true), None, "another ref");
        assert_eq!(r.ax_acted(&r3, true), None);
        assert_eq!(r.ax_acted(&r3, true), Some(Hint::AxLoop));
        assert_eq!(r.ax_acted(&r3, false), None, "it changed something");
        assert_eq!(r.ax_acted(&r3, true), None);
    }

    #[test]
    fn settling() {
        let mut s = Settling::new(Settle::default());
        assert_eq!(s.feed(A), Settled::Wait(Duration::from_millis(100)));
        assert!(matches!(s.feed(B), Settled::Wait(_)));
        assert!(matches!(s.feed(B), Settled::Wait(_)));
        assert_eq!(s.feed(B), Settled::Yes);

        let mut s = Settling::new(Settle::default());
        let mut n = 0u64;
        let end = loop {
            n += 1;
            match s.feed(DHash(if n.is_multiple_of(2) { 0 } else { u64::MAX })) {
                Settled::Wait(_) => {}
                other => break other,
            }
        };
        assert_eq!(end, Settled::TimedOut);
        assert_eq!(n, 21);
    }
}
