//! The pointer as Quartz events describe it: which event a move is while a
//! button is held, the click count a double click carries, and the wheel's
//! direction. Quartz takes each event as given, so the poster keeps this
//! state itself.

use silt_computer::{Button, OsPoint};

/// The three kinds of Quartz mouse events, by the button they're about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Left,
    Right,
    /// `kCGEventOtherMouse…`, with its `kCGMouseEventButtonNumber`.
    Other(u32),
}

impl Kind {
    pub const fn of(button: Button) -> Self {
        match button {
            Button::Left => Kind::Left,
            Button::Right => Kind::Right,
            Button::Middle => Kind::Other(2),
            Button::Back => Kind::Other(3),
            Button::Forward => Kind::Other(4),
        }
    }

    /// `CGMouseButton`'s number.
    pub const fn number(self) -> u32 {
        match self {
            Kind::Left => 0,
            Kind::Right => 1,
            Kind::Other(number) => number,
        }
    }
}

/// A Quartz mouse event: what it is, and for which kind of button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Down(Kind),
    Up(Kind),
    Moved,
    /// A move with this button held, which is how a drag reaches the app.
    Dragged(Kind),
}

impl Event {
    /// `CGEventType`'s number.
    pub const fn code(self) -> u32 {
        match self {
            Event::Down(Kind::Left) => 1,
            Event::Up(Kind::Left) => 2,
            Event::Down(Kind::Right) => 3,
            Event::Up(Kind::Right) => 4,
            Event::Moved => 5,
            Event::Dragged(Kind::Left) => 6,
            Event::Dragged(Kind::Right) => 7,
            Event::Down(Kind::Other(_)) => 25,
            Event::Up(Kind::Other(_)) => 26,
            Event::Dragged(Kind::Other(_)) => 27,
        }
    }
}

/// How close in time and place presses must be to count as one click of
/// several: about the system's default double-click interval.
pub const CLICK_MS: u64 = 500;
const CLICK_POINTS: f64 = 4.0;

/// What the poster remembers between events.
#[derive(Debug, Clone, Default)]
pub struct Pointer {
    held: Vec<Button>,
    last: Option<Press>,
}

#[derive(Debug, Clone, Copy)]
struct Press {
    button: Button,
    at: OsPoint,
    ms: u64,
    count: i64,
}

impl Pointer {
    /// A press of `button` at `at`: its event, and the click count it
    /// carries in `kCGMouseEventClickState`, which is how an app tells a
    /// double click from two clicks.
    pub fn press(&mut self, button: Button, at: OsPoint, now_ms: u64) -> (Event, i64) {
        let count = match self.last {
            Some(last)
                if last.button == button
                    && now_ms.saturating_sub(last.ms) <= CLICK_MS
                    && (last.at.x - at.x).hypot(last.at.y - at.y) <= CLICK_POINTS =>
            {
                last.count + 1
            }
            _ => 1,
        };
        self.last = Some(Press { button, at, ms: now_ms, count });
        if !self.held.contains(&button) {
            self.held.push(button);
        }
        (Event::Down(Kind::of(button)), count)
    }

    /// A release of `button`, with the count its press carried.
    pub fn release(&mut self, button: Button) -> (Event, i64) {
        self.held.retain(|held| *held != button);
        let count = self.last.filter(|last| last.button == button).map_or(1, |last| last.count);
        (Event::Up(Kind::of(button)), count)
    }

    /// A move: dragged while a button is held, the first one pressed.
    pub fn moved(&self) -> Event {
        self.held.first().map_or(Event::Moved, |button| Event::Dragged(Kind::of(*button)))
    }
}

/// `CGEventCreateScrollWheelEvent2`'s two wheels, in lines, from notches
/// down and right: Quartz counts up and left as positive.
pub const fn wheels(dx: i32, dy: i32) -> (i32, i32) {
    (dy.saturating_neg(), dx.saturating_neg())
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: OsPoint = OsPoint { x: 10.0, y: 10.0 };

    #[test]
    fn presses_close_together_count_up() {
        let mut pointer = Pointer::default();
        assert_eq!(pointer.press(Button::Left, AT, 1000), (Event::Down(Kind::Left), 1));
        assert_eq!(pointer.release(Button::Left), (Event::Up(Kind::Left), 1));
        assert_eq!(pointer.press(Button::Left, OsPoint { x: 11.0, y: 12.0 }, 1200).1, 2);
        assert_eq!(pointer.release(Button::Left).1, 2, "the release carries its press's count");
        assert_eq!(pointer.press(Button::Left, AT, 1400).1, 3);
        pointer.release(Button::Left);
        assert_eq!(pointer.press(Button::Left, AT, 2000).1, 1, "too late");
        pointer.release(Button::Left);
        assert_eq!(pointer.press(Button::Left, OsPoint { x: 40.0, y: 10.0 }, 2100).1, 1, "too far");
        assert_eq!(pointer.press(Button::Right, OsPoint { x: 40.0, y: 10.0 }, 2150).1, 1, "another button");
    }

    #[test]
    fn moves_with_a_button_held_are_drags() {
        let mut pointer = Pointer::default();
        assert_eq!(pointer.moved(), Event::Moved);
        pointer.press(Button::Middle, AT, 0);
        assert_eq!(pointer.moved(), Event::Dragged(Kind::Other(2)));
        assert_eq!(pointer.moved().code(), 27);
        pointer.release(Button::Middle);
        assert_eq!(pointer.moved(), Event::Moved);
        pointer.press(Button::Left, AT, 0);
        assert_eq!(pointer.moved().code(), 6);
    }

    #[test]
    fn event_codes_are_quartz_s() {
        assert_eq!(Event::Down(Kind::Left).code(), 1);
        assert_eq!(Event::Up(Kind::Right).code(), 4);
        assert_eq!(Event::Down(Kind::of(Button::Back)).code(), 25);
        assert_eq!(Kind::of(Button::Forward).number(), 4);
    }

    #[test]
    fn wheels_count_up_and_left_as_positive() {
        assert_eq!(wheels(0, 3), (-3, 0), "three notches down");
        assert_eq!(wheels(-2, 0), (0, 2), "two notches left");
    }
}
