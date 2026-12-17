//! Back/forward jump navigation history (links, outline, bookmarks, search hits, page entry).
//! Ordinary scrolling is never recorded here.

const MAX_HISTORY: usize = 100;
/// Minimum vertical distance (in PDF points on the same page) to count as a distinct jump spot.
const MIN_DELTA_PT: f64 = 40.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JumpPos {
    pub page: i32,
    pub y: f64,
}

impl JumpPos {
    fn near(&self, other: &Self) -> bool {
        self.page == other.page && (self.y - other.y).abs() < MIN_DELTA_PT
    }
}

#[derive(Default, Debug)]
pub struct JumpHistory {
    back: Vec<JumpPos>,
    forward: Vec<JumpPos>,
}

impl JumpHistory {
    pub fn clear(&mut self) {
        self.back.clear();
        self.forward.clear();
    }

    /// Record the current position right before jumping elsewhere.
    pub fn record(&mut self, from: JumpPos) {
        if self.back.last().is_some_and(|last| last.near(&from)) {
            return;
        }
        if self.back.len() >= MAX_HISTORY {
            self.back.remove(0);
        }
        self.back.push(from);
        self.forward.clear();
    }

    /// Navigate backward from `current`. Returns the destination if available.
    pub fn back(&mut self, current: JumpPos) -> Option<JumpPos> {
        let dest = self.back.pop()?;
        if !self.forward.last().is_some_and(|last| last.near(&current)) {
            if self.forward.len() >= MAX_HISTORY {
                self.forward.remove(0);
            }
            self.forward.push(current);
        }
        Some(dest)
    }

    /// Navigate forward from `current`. Returns the destination if available.
    pub fn forward(&mut self, current: JumpPos) -> Option<JumpPos> {
        let dest = self.forward.pop()?;
        if !self.back.last().is_some_and(|last| last.near(&current)) {
            if self.back.len() >= MAX_HISTORY {
                self.back.remove(0);
            }
            self.back.push(current);
        }
        Some(dest)
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn back_and_forward_roundtrip() {
        let mut h = JumpHistory::default();
        assert!(!h.can_go_back() && !h.can_go_forward());

        h.record(JumpPos { page: 0, y: 10.0 });
        h.record(JumpPos { page: 5, y: 100.0 });
        assert!(h.can_go_back() && !h.can_go_forward());

        let d1 = h.back(JumpPos { page: 12, y: 0.0 }).unwrap();
        assert_eq!(d1, JumpPos { page: 5, y: 100.0 });
        assert!(h.can_go_back() && h.can_go_forward());

        let d2 = h.back(d1).unwrap();
        assert_eq!(d2, JumpPos { page: 0, y: 10.0 });
        assert!(!h.can_go_back() && h.can_go_forward());

        let f1 = h.forward(d2).unwrap();
        assert_eq!(f1, JumpPos { page: 5, y: 100.0 });
        let f2 = h.forward(f1).unwrap();
        assert_eq!(f2, JumpPos { page: 12, y: 0.0 });
        assert!(h.can_go_back() && !h.can_go_forward());
    }

    #[test]
    fn new_jump_clears_forward_and_deduplicates_nearby() {
        let mut h = JumpHistory::default();
        h.record(JumpPos { page: 1, y: 50.0 });
        h.record(JumpPos { page: 1, y: 60.0 }); // too close → deduplicated
        let d = h.back(JumpPos { page: 9, y: 0.0 }).unwrap();
        assert_eq!(d, JumpPos { page: 1, y: 50.0 });
        assert!(!h.can_go_back() && h.can_go_forward());

        h.record(JumpPos { page: 3, y: 0.0 });
        assert!(!h.can_go_forward());
    }

    #[test]
    fn history_is_bounded() {
        let mut h = JumpHistory::default();
        for p in 0..200 {
            h.record(JumpPos { page: p, y: 0.0 });
        }
        let mut count = 0;
        let mut cur = JumpPos { page: 999, y: 0.0 };
        while let Some(prev) = h.back(cur) {
            cur = prev;
            count += 1;
        }
        assert_eq!(count, MAX_HISTORY);
    }
}
