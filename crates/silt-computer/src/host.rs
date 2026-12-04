//! The person's own desktop (ADR 0161): the rules that keep an agent to the
//! apps the person granted. A point is a granted app's only where that app's
//! window is the topmost one there, captures show nothing else, and Escape
//! held on a real keyboard stops it all.

use crate::computer::{Capture, OsRect};
use crate::frame::OsPoint;

/// A top-level window on the person's desktop, in stacking order.
#[derive(Debug, Clone, PartialEq)]
pub struct Stacked {
    /// The app it belongs to, by its window class.
    pub app: String,
    pub bounds: OsRect,
}

impl Stacked {
    fn contains(&self, at: OsPoint) -> bool {
        let OsRect { x, y, width, height } = self.bounds;
        at.x >= x && at.y >= y && at.x < x + width && at.y < y + height
    }
}

/// The window a person would reach at `at`: the topmost one there. `stack`
/// is bottom first, as X11 and the other window systems list it.
pub fn window_at(stack: &[Stacked], at: OsPoint) -> Option<&Stacked> {
    stack.iter().rev().find(|window| window.contains(at))
}

/// Whether input at `at` lands in a granted app's window.
pub fn admits(stack: &[Stacked], granted: impl Fn(&str) -> bool, at: OsPoint) -> bool {
    window_at(stack, at).is_some_and(|window| granted(&window.app))
}

/// Blacks out every pixel whose topmost window isn't a granted app's: other
/// windows, those covering a granted one, and the desktop behind them all.
/// The capture's pixels are the display's own, its origin at (0, 0).
pub fn black_out(capture: &mut Capture, stack: &[Stacked], granted: impl Fn(&str) -> bool) {
    let (width, height) = (capture.size.width as usize, capture.size.height as usize);
    let mut shown = vec![false; width * height];
    for window in stack {
        let open = granted(&window.app);
        let OsRect { x, y, width: w, height: h } = window.bounds;
        let span = |from: f64, length: f64, most: usize| {
            let clamp = |value: f64| {
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to the capture first")]
                let pixel = value.round().clamp(0.0, most as f64) as usize;
                pixel
            };
            clamp(from)..clamp(from + length)
        };
        let columns = span(x, w, width);
        for row in span(y, h, height) {
            shown[row * width + columns.start..row * width + columns.end].fill(open);
        }
    }
    for (pixel, shown) in capture.rgba.as_chunks_mut::<4>().0.iter_mut().zip(shown) {
        if !shown {
            pixel.copy_from_slice(&[0, 0, 0, u8::MAX]);
        }
    }
}

/// How long Escape must be held to stop: long enough that a person's tap
/// meant for an app doesn't stop the agent.
pub const HOLD_MS: u64 = 1000;

/// Escape held on a real keyboard, as the kill switch counts it. Silt's own
/// input never reaches it: the backend leaves out the device it injects
/// through, so the agent can neither trigger it nor hold it off.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Hold {
    since: Option<u64>,
}

impl Hold {
    /// Escape went down or up at `now_ms`.
    pub fn key(&mut self, down: bool, now_ms: u64) {
        self.since = match (down, self.since) {
            (true, Some(since)) => Some(since),
            (true, None) => Some(now_ms),
            (false, _) => None,
        };
    }

    /// Whether it has been held long enough to stop, at `now_ms`.
    pub fn stops(&self, now_ms: u64) -> bool {
        self.since.is_some_and(|since| now_ms.saturating_sub(since) >= HOLD_MS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::Size;

    fn window(app: &str, x: f64, y: f64, width: f64, height: f64) -> Stacked {
        Stacked { app: app.into(), bounds: OsRect { x, y, width, height } }
    }

    fn at(x: f64, y: f64) -> OsPoint {
        OsPoint { x, y }
    }

    #[test]
    fn a_point_belongs_to_the_topmost_window_there() {
        let stack = [window("ledger", 0.0, 0.0, 100.0, 100.0), window("mail", 50.0, 50.0, 100.0, 100.0)];
        let granted = |app: &str| app == "ledger";
        assert!(admits(&stack, granted, at(10.0, 10.0)));
        assert!(!admits(&stack, granted, at(60.0, 60.0)), "mail covers the ledger there");
        assert!(!admits(&stack, granted, at(140.0, 140.0)));
        assert!(!admits(&stack, granted, at(300.0, 300.0)), "the desktop behind is no app's");
        assert!(!admits(&stack, granted, at(100.0, 10.0)), "the right edge is outside");
        assert_eq!(window_at(&stack, at(60.0, 60.0)).map(|window| window.app.as_str()), Some("mail"));
    }

    #[test]
    fn captures_show_only_granted_windows_where_they_are_on_top() {
        let size = Size::new(4, 2);
        let mut capture = Capture { size, rgba: [200, 100, 50, 255].repeat(8) };
        let stack = [
            window("ledger", 0.0, 0.0, 3.0, 2.0),
            window("mail", 2.0, 0.0, 1.0, 1.0),
            // Off the screen's edge, which is clipped, not wrapped.
            window("ledger", 3.0, 1.0, 50.0, 50.0),
        ];
        black_out(&mut capture, &stack, |app| app == "ledger");
        let shown: Vec<bool> = capture.rgba.as_chunks::<4>().0.iter().map(|pixel| pixel[0] == 200).collect();
        assert_eq!(shown, [true, true, false, false, true, true, true, true]);
        assert!(capture.rgba.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255));
    }

    #[test]
    fn nothing_granted_shows_nothing() {
        let mut capture = Capture { size: Size::new(2, 1), rgba: [9, 9, 9, 255].repeat(2) };
        black_out(&mut capture, &[window("mail", 0.0, 0.0, 2.0, 1.0)], |_| false);
        assert_eq!(capture.rgba, [0, 0, 0, 255].repeat(2));
    }

    #[test]
    fn escape_stops_once_held_for_a_second() {
        let mut hold = Hold::default();
        assert!(!hold.stops(5000));
        hold.key(true, 1000);
        assert!(!hold.stops(1999));
        // Auto-repeat presses don't restart the count.
        hold.key(true, 1500);
        assert!(hold.stops(2000));
        hold.key(false, 2100);
        assert!(!hold.stops(9000), "a tap, or a release, resets it");
        hold.key(true, 9000);
        hold.key(false, 9400);
        assert!(!hold.stops(10_500));
    }
}
