//! Pure page-layout math (no GTK): page positions, zoom fit, hit mapping.

use super::*;

impl State {
    pub(super) fn n(&self) -> i32 {
        self.sizes.len() as i32
    }
    pub(super) fn page_rect(&self, i: i32) -> (f64, f64, f64, f64) {
        let (w, h) = self.sizes[i as usize];
        let pw = w * self.zoom;
        ((self.content_w - pw) / 2.0, self.ys[i as usize], pw, h * self.zoom)
    }
    pub(super) fn relayout(&mut self, viewport_w: f64) {
        let z = self.zoom;
        self.ys.clear();
        let mut y = MARGIN;
        for &(_, h) in &self.sizes {
            self.ys.push(y);
            y += h * z + GAP;
        }
        self.content_h = y - GAP + MARGIN;
        self.content_w = viewport_w.max(self.max_w * z + 2.0 * MARGIN);
    }
    pub(super) fn fit_zoom(&self, viewport_w: f64) -> f64 {
        ((viewport_w - 2.0 * MARGIN) / self.max_w).clamp(MIN_ZOOM, MAX_ZOOM)
    }
    /// Page index containing layout y (clamped).
    pub(super) fn page_at_y(&self, y: f64) -> i32 {
        if self.ys.is_empty() {
            return 0;
        }
        (self.ys.partition_point(|&py| py <= y) as i32 - 1).clamp(0, self.n() - 1)
    }
    pub(super) fn visible_range(&self, sy: f64, vh: f64) -> (i32, i32) {
        if self.ys.is_empty() || self.ys.len() != self.sizes.len() {
            return (0, -1);
        }
        let mut first = self.page_at_y(sy);
        let (_, y, _, h) = self.page_rect(first);
        if y + h < sy && first < self.n() - 1 {
            first += 1;
        }
        let last = self.page_at_y(sy + vh);
        (first, last)
    }
    /// Layout point → (page, x pt, y pt) (unclamped within the page).
    pub(super) fn doc_point(&self, lx: f64, ly: f64) -> (i32, f64, f64) {
        let i = self.page_at_y(ly);
        let (px, py, _, _) = self.page_rect(i);
        (i, (lx - px) / self.zoom, (ly - py) / self.zoom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three pages: 600x800, 600x800, 400x500 (points), zoom 1.0, viewport 1000 wide.
    fn state() -> State {
        let mut st = State { sizes: vec![(600.0, 800.0), (600.0, 800.0), (400.0, 500.0)], max_w: 600.0, ..State::default() };
        st.relayout(1000.0);
        st
    }

    #[test]
    fn pages_stack_with_gaps_and_margins() {
        let st = state();
        assert_eq!(st.ys, vec![MARGIN, MARGIN + 800.0 + GAP, MARGIN + 2.0 * (800.0 + GAP)]);
        assert_eq!(st.content_h, MARGIN + 2.0 * (800.0 + GAP) + 500.0 + MARGIN);
    }

    #[test]
    fn narrow_content_is_centred_and_wide_content_scrolls() {
        let mut st = state();
        let (x, _, w, _) = st.page_rect(0);
        assert_eq!((x, w), (200.0, 600.0)); // centred in 1000
        st.zoom = 3.0;
        st.relayout(1000.0);
        assert_eq!(st.content_w, 600.0 * 3.0 + 2.0 * MARGIN);
        assert_eq!(st.page_rect(0).0, MARGIN); // widest page touches the margin
    }

    #[test]
    fn fit_zoom_fills_width_within_limits() {
        let st = state();
        assert!((st.fit_zoom(632.0) - 1.0).abs() < 1e-9);
        assert_eq!(st.fit_zoom(10.0), MIN_ZOOM);
        assert_eq!(st.fit_zoom(1e6), MAX_ZOOM);
    }

    #[test]
    fn page_at_y_finds_the_page_under_a_point() {
        let st = state();
        assert_eq!(st.page_at_y(-50.0), 0);
        assert_eq!(st.page_at_y(MARGIN + 100.0), 0);
        assert_eq!(st.page_at_y(st.ys[1] + 1.0), 1);
        assert_eq!(st.page_at_y(1e9), 2);
    }

    #[test]
    fn visible_range_covers_the_viewport() {
        let st = state();
        assert_eq!(st.visible_range(0.0, 600.0), (0, 0));
        assert_eq!(st.visible_range(700.0, 600.0), (0, 1));
        // Scrolled past the end of page 0 into the gap → starts at page 1.
        assert_eq!(st.visible_range(st.ys[0] + 800.0 + 1.0, 10.0).0, 1);
        assert_eq!(State::default().visible_range(0.0, 100.0), (0, -1));
    }

    #[test]
    fn doc_point_maps_layout_to_page_points() {
        let mut st = state();
        st.zoom = 2.0;
        st.relayout(1500.0);
        let (px, py, _, _) = st.page_rect(1);
        let (p, x, y) = st.doc_point(px + 100.0, py + 50.0);
        assert_eq!(p, 1);
        assert!((x - 50.0).abs() < 1e-9 && (y - 25.0).abs() < 1e-9);
    }
}
