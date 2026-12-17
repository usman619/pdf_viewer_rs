//! Short memory of touchpad scrolling, so a scroll that was really the start
//! of a pinch can be taken back.
//!
//! On X11 a pinch is recognised by `touchegg` only after the two fingers have
//! already moved; until then the same motion reaches us as ordinary two-finger
//! scroll events. When the first pinch key press finally arrives we undo the
//! scrolling that happened just before it, so the page doesn't jump away.

use std::collections::VecDeque;

/// Only scrolling this recent (µs) is considered part of the pinch.
pub const WINDOW_US: i64 = 350_000;

#[derive(Default)]
pub struct ScrollHistory(VecDeque<(i64, f64, f64)>);

impl ScrollHistory {
    /// Record a scroll that moved the view by (dx, dy) at time `now` (µs).
    pub fn push(&mut self, now: i64, dx: f64, dy: f64) {
        self.forget_before(now - WINDOW_US);
        if dx != 0.0 || dy != 0.0 {
            self.0.push_back((now, dx, dy));
        }
    }

    /// Net movement within the window ending at `now`; empties the history.
    pub fn take_recent(&mut self, now: i64) -> (f64, f64) {
        self.forget_before(now - WINDOW_US);
        let sum = self.0.iter().fold((0.0, 0.0), |a, e| (a.0 + e.1, a.1 + e.2));
        self.0.clear();
        sum
    }

    fn forget_before(&mut self, t: i64) {
        while self.0.front().is_some_and(|e| e.0 < t) {
            self.0.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_recent_scrolls_and_empties() {
        let mut h = ScrollHistory::default();
        h.push(1_000_000, 1.0, -10.0);
        h.push(1_100_000, 2.0, -20.0);
        assert_eq!(h.take_recent(1_200_000), (3.0, -30.0));
        assert_eq!(h.take_recent(1_200_000), (0.0, 0.0));
    }

    #[test]
    fn ignores_old_scrolling() {
        let mut h = ScrollHistory::default();
        h.push(0, 0.0, -500.0); // ordinary scrolling long before the pinch
        h.push(2_000_000, 0.0, -8.0);
        assert_eq!(h.take_recent(2_100_000), (0.0, -8.0));
        h.push(5_000_000, 0.0, 4.0);
        assert_eq!(h.take_recent(6_000_000), (0.0, 0.0));
    }
}
