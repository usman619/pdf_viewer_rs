//! Which tabs share the window side by side, in what order and how wide.
//! Pure bookkeeping (no widgets), so the rules are easy to test.

/// Most panes one split view can hold.
pub const MAX_PANES: usize = 3;
/// Narrowest pane, in pixels.
pub const MIN_PANE: i32 = 170;
/// Space between two panes; it doubles as the drag handle.
pub const DIVIDER: i32 = 7;

/// Tabs shown together, left to right, with their share of the width (sum 1).
#[derive(Clone, Debug, PartialEq)]
pub struct Split {
    pub ids: Vec<u64>,
    pub widths: Vec<f64>,
}

impl Split {
    fn normalize(&mut self) {
        let sum: f64 = self.widths.iter().sum();
        for w in &mut self.widths {
            *w /= sum;
        }
    }

    fn remove(&mut self, id: u64) -> Option<f64> {
        let i = self.ids.iter().position(|&x| x == id)?;
        self.ids.remove(i);
        let w = self.widths.remove(i);
        self.normalize();
        Some(w)
    }
}

/// All split views of a window. A tab belongs to at most one.
#[derive(Default)]
pub struct Splits(Vec<Split>);

impl Splits {
    pub fn of(&self, id: u64) -> Option<&Split> {
        self.0.iter().find(|s| s.ids.contains(&id))
    }

    fn of_mut(&mut self, id: u64) -> Option<&mut Split> {
        self.0.iter_mut().find(|s| s.ids.contains(&id))
    }

    /// Tabs on screen while `id` is active, with their widths.
    pub fn panes(&self, id: u64) -> (Vec<u64>, Vec<f64>) {
        self.of(id).map_or_else(|| (vec![id], vec![1.0]), |s| (s.ids.clone(), s.widths.clone()))
    }

    pub fn together(&self, a: u64, b: u64) -> bool {
        self.of(a).is_some_and(|s| s.ids.contains(&b))
    }

    /// Whether another tab fits next to `id`.
    pub fn has_room(&self, id: u64) -> bool {
        self.of(id).is_none_or(|s| s.ids.len() < MAX_PANES)
    }

    /// Show `id` directly before or after `target`, leaving any split it was in.
    pub fn join(&mut self, id: u64, target: u64, before: bool) -> bool {
        let moving = self.together(id, target);
        if id == target || (!moving && !self.has_room(target)) {
            return false;
        }
        let kept = if moving {
            self.of_mut(id).and_then(|s| s.remove(id))
        } else {
            self.leave(id);
            None
        };
        if self.of(target).is_none() {
            self.0.push(Split { ids: vec![target], widths: vec![1.0] });
        }
        let Some(s) = self.of_mut(target) else { return false };
        let n = s.ids.len() as f64;
        // A moved pane keeps its width; a new one gets an equal share.
        let share = kept.filter(|k| *k < 1.0).unwrap_or(1.0 / (n + 1.0));
        for w in &mut s.widths {
            *w *= 1.0 - share;
        }
        let at = s.ids.iter().position(|&x| x == target).unwrap_or(0) + usize::from(!before);
        s.ids.insert(at, id);
        s.widths.insert(at, share);
        true
    }

    /// Take `id` out of its split; a split of one tab is no split.
    pub fn leave(&mut self, id: u64) {
        if let Some(s) = self.of_mut(id) {
            s.remove(id);
        }
        self.0.retain(|s| s.ids.len() > 1);
    }

    /// Break up the split `id` is in.
    pub fn separate(&mut self, id: u64) {
        self.0.retain(|s| !s.ids.contains(&id));
    }

    /// Swap `id` with its left (-1) or right (+1) neighbour.
    pub fn shift(&mut self, id: u64, delta: isize) -> bool {
        let Some(s) = self.of_mut(id) else { return false };
        let Some(i) = s.ids.iter().position(|&x| x == id) else { return false };
        let Some(j) = i.checked_add_signed(delta).filter(|&j| j < s.ids.len()) else { return false };
        s.ids.swap(i, j);
        s.widths.swap(i, j);
        true
    }

    pub fn set_widths(&mut self, id: u64, widths: &[f64]) {
        if let Some(s) = self.of_mut(id).filter(|s| s.ids.len() == widths.len()) {
            s.widths = widths.to_vec();
        }
    }

    /// Tab bar order: members of a split sit next to each other in pane order.
    pub fn arrange(&self, tabs: &[u64]) -> Vec<u64> {
        let mut out: Vec<u64> = Vec::with_capacity(tabs.len());
        for &t in tabs {
            if !out.contains(&t) {
                out.extend(self.panes(t).0);
            }
        }
        out
    }

    /// Drop tab `id` in the tab bar before `before` (`None`: at the end) and
    /// return the new order. Inside its own split this moves the pane; dragged
    /// away from the others it leaves the split.
    pub fn drop_tab(&mut self, tabs: &[u64], id: u64, before: Option<u64>) -> Vec<u64> {
        if before == Some(id) {
            return tabs.to_vec();
        }
        let mut order: Vec<u64> = tabs.iter().copied().filter(|&t| t != id).collect();
        let at = before.and_then(|b| order.iter().position(|&t| t == b)).unwrap_or(order.len());
        order.insert(at, id);
        let left = at.checked_sub(1).map(|i| order[i]);
        let right = order.get(at + 1).copied();
        if [left, right].into_iter().flatten().any(|n| self.together(id, n)) {
            if let Some(s) = self.of_mut(id) {
                let mut v: Vec<(u64, f64)> = s.ids.iter().copied().zip(s.widths.iter().copied()).collect();
                v.sort_by_key(|(t, _)| order.iter().position(|o| o == t));
                (s.ids, s.widths) = v.into_iter().unzip();
            }
        } else {
            self.leave(id);
        }
        self.arrange(&order)
    }
}

/// Pixel position and width of each pane in `total` pixels. No pane is
/// narrower than its minimum as long as the minimums fit.
pub fn spans(total: i32, widths: &[f64], mins: &[i32]) -> Vec<(i32, i32)> {
    let n = widths.len();
    if n == 0 {
        return vec![];
    }
    let avail = (total - DIVIDER * (n as i32 - 1)).max(n as i32) as f64;
    let mut size: Vec<f64> = widths.iter().map(|w| w * avail).collect();
    let mut fixed = vec![false; n];
    // Raise panes below their minimum and take the space from the others.
    while let Some(i) = (0..n).find(|&i| !fixed[i] && size[i] < mins[i] as f64) {
        fixed[i] = true;
        size[i] = mins[i] as f64;
        let used: f64 = (0..n).filter(|&k| fixed[k]).map(|k| size[k]).sum();
        let free: f64 = (0..n).filter(|&k| !fixed[k]).map(|k| widths[k]).sum();
        for k in (0..n).filter(|&k| !fixed[k]) {
            size[k] = (avail - used).max(0.0) * widths[k] / free;
        }
    }
    let mut out = Vec::with_capacity(n);
    let (mut edge, mut x) = (0.0, 0);
    for (i, s) in size.iter().enumerate() {
        edge += s;
        let end = if i + 1 == n { total } else { edge.round() as i32 + DIVIDER * i as i32 };
        out.push((x, (end - x).max(1)));
        x = end + DIVIDER;
    }
    out
}

/// Widths after dragging divider `i` by `delta` (share of the total width).
/// Only the two panes next to it change; neither gets narrower than `min`.
pub fn drag_divider(start: &[f64], i: usize, delta: f64, min: f64) -> Vec<f64> {
    let mut w = start.to_vec();
    let both = w[i] + w[i + 1];
    let min = min.min(both / 2.0);
    w[i] = (w[i] + delta).clamp(min, both - min);
    w[i + 1] = both - w[i];
    w
}

#[cfg(test)]
mod tests {
    use super::*;

    fn widths_ok(s: &Split) {
        assert_eq!(s.ids.len(), s.widths.len());
        assert!((s.widths.iter().sum::<f64>() - 1.0).abs() < 1e-9, "{:?}", s.widths);
    }

    #[test]
    fn joining_builds_a_split_of_at_most_three() {
        let mut s = Splits::default();
        assert_eq!(s.panes(1).0, [1]);
        assert!(s.join(2, 1, false));
        assert_eq!(s.panes(1), (vec![1, 2], vec![0.5, 0.5]));
        assert!(s.join(3, 1, true));
        assert_eq!(s.panes(2).0, [3, 1, 2]);
        widths_ok(s.of(1).unwrap());
        assert!(!s.has_room(1));
        assert!(!s.join(4, 1, false), "full");
        assert!(!s.join(1, 1, false), "with itself");
        assert_eq!(s.panes(4).0, [4]);
    }

    #[test]
    fn a_tab_is_only_ever_in_one_split() {
        let mut s = Splits::default();
        s.join(2, 1, false);
        s.join(4, 3, false);
        assert!(s.join(2, 3, false));
        assert_eq!(s.panes(3).0, [3, 2, 4]);
        assert!(s.of(1).is_none(), "the split it left had one tab remaining");
        s.leave(2);
        assert_eq!(s.panes(3), (vec![3, 4], vec![0.5, 0.5]));
        s.separate(4);
        assert!(s.of(3).is_none() && s.of(4).is_none());
    }

    #[test]
    fn panes_can_be_moved_inside_a_full_split() {
        let mut s = Splits::default();
        s.join(2, 1, false);
        s.join(3, 2, false);
        s.set_widths(1, &[0.5, 0.3, 0.2]);
        assert!(s.join(3, 1, true));
        assert_eq!(s.panes(1).0, [3, 1, 2]);
        assert!((s.panes(1).1[0] - 0.2).abs() < 1e-9, "keeps its width");
        widths_ok(s.of(1).unwrap());
        assert!(s.shift(3, 1));
        assert_eq!(s.panes(1).0, [1, 3, 2]);
        assert!(!s.shift(1, -1) && !s.shift(2, 1) && !s.shift(9, 1));
        // The two-pane case, where removing one leaves a lone tab for a moment.
        let mut s = Splits::default();
        s.join(2, 1, false);
        assert!(s.join(2, 1, true));
        assert_eq!(s.panes(1).0, [2, 1]);
        widths_ok(s.of(1).unwrap());
    }

    #[test]
    fn split_members_stay_adjacent_in_the_tab_bar() {
        let mut s = Splits::default();
        s.join(4, 2, false);
        assert_eq!(s.arrange(&[1, 2, 3, 4, 5]), [1, 2, 4, 3, 5]);
        // Dropping another tab in the middle does not tear them apart.
        assert_eq!(s.drop_tab(&[1, 2, 4, 3, 5], 1, Some(4)), [2, 4, 1, 3, 5]);
        assert!(s.together(2, 4));
    }

    #[test]
    fn dragging_in_the_tab_bar_moves_or_separates() {
        let mut s = Splits::default();
        s.join(3, 2, false);
        s.set_widths(2, &[0.7, 0.3]);
        // Within the split: panes swap and keep their widths.
        assert_eq!(s.drop_tab(&[1, 2, 3, 4], 3, Some(2)), [1, 3, 2, 4]);
        assert_eq!(s.panes(2), (vec![3, 2], vec![0.3, 0.7]));
        // To its own place: nothing changes.
        assert_eq!(s.drop_tab(&[1, 3, 2, 4], 3, Some(3)), [1, 3, 2, 4]);
        // Past another tab: it leaves the split.
        assert_eq!(s.drop_tab(&[1, 3, 2, 4], 3, None), [1, 2, 4, 3]);
        assert!(s.of(2).is_none());
        // Plain reordering.
        assert_eq!(s.drop_tab(&[1, 2, 4, 3], 4, Some(1)), [4, 1, 2, 3]);
    }

    #[test]
    fn spans_fill_the_width_and_respect_minimums() {
        let end = |v: &[(i32, i32)]| v.last().map(|(x, w)| x + w).unwrap();
        assert_eq!(spans(900, &[1.0], &[100]), [(0, 900)]);
        let v = spans(1000, &[0.5, 0.5], &[100, 100]);
        assert_eq!(v[1].0, v[0].1 + DIVIDER);
        assert_eq!(end(&v), 1000);
        assert!((v[0].1 - v[1].1).abs() <= 1);
        let v = spans(1000, &[0.05, 0.05, 0.9], &[170, 170, 170]);
        assert_eq!((v[0].1, v[1].1), (170, 170));
        assert_eq!(end(&v), 1000);
        // Too narrow for everyone: still ordered, nothing negative.
        let v = spans(100, &[0.3, 0.3, 0.4], &[170, 170, 170]);
        assert!(v.iter().all(|(_, w)| *w >= 1));
    }

    #[test]
    fn dragging_a_divider_changes_only_its_neighbours() {
        let w = drag_divider(&[0.4, 0.3, 0.3], 1, 0.1, 0.1);
        assert!((w[0] - 0.4).abs() < 1e-9 && (w[1] - 0.4).abs() < 1e-9 && (w[2] - 0.2).abs() < 1e-9);
        let w = drag_divider(&[0.5, 0.5], 0, 0.9, 0.2);
        assert!((w[0] - 0.8).abs() < 1e-9 && (w[1] - 0.2).abs() < 1e-9);
        // Panes narrower than the minimum must not panic.
        let w = drag_divider(&[0.1, 0.1, 0.8], 0, -1.0, 0.2);
        assert!((w[0] - 0.1).abs() < 1e-9);
    }
}
