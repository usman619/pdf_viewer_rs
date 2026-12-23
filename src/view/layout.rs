//! Pure page-layout math (no GTK): page positions, layout modes
//! (continuous, two-page spread, single-page), rotation, auto-crop, zoom fit, hit mapping.

use super::*;

#[derive(Clone, Copy, Debug)]
pub(super) struct LayoutRow {
    pub y: f64,
    pub h: f64,
    pub first: i32,
    pub last: i32,
}

impl State {
    pub(super) fn n(&self) -> i32 {
        self.sizes.len() as i32
    }

    /// Visible region of page `i` in raw PDF points (top-left origin).
    pub(super) fn page_crop(&self, i: i32) -> RectF {
        let (w, h) = self.sizes[i as usize];
        if self.crop_margins
            && let Some(Some(r)) = self.crops.get(i as usize)
        {
            return *r;
        }
        RectF::new(0.0, 0.0, w, h)
    }

    /// Displayed page size in PDF points after applying crop and rotation.
    pub(super) fn display_size(&self, i: i32) -> (f64, f64) {
        let c = self.page_crop(i);
        let cw = (c.x2 - c.x1).max(1.0);
        let ch = (c.y2 - c.y1).max(1.0);
        match self.rotation % 360 {
            90 | 270 => (ch, cw),
            _ => (cw, ch),
        }
    }

    /// Raw PDF point (top-left origin) → displayed page point (cropped + rotated, top-left origin).
    pub(super) fn pdf_to_display(&self, i: i32, x: f64, y: f64) -> (f64, f64) {
        let c = self.page_crop(i);
        let cw = (c.x2 - c.x1).max(1.0);
        let ch = (c.y2 - c.y1).max(1.0);
        let ux = x - c.x1;
        let uy = y - c.y1;
        match self.rotation % 360 {
            90 => (ch - uy, ux),
            180 => (cw - ux, ch - uy),
            270 => (uy, cw - ux),
            _ => (ux, uy),
        }
    }

    /// Displayed page point (cropped + rotated, top-left origin) → raw PDF point (top-left origin).
    pub(super) fn display_to_pdf(&self, i: i32, dx: f64, dy: f64) -> (f64, f64) {
        let c = self.page_crop(i);
        let cw = (c.x2 - c.x1).max(1.0);
        let ch = (c.y2 - c.y1).max(1.0);
        let (ux, uy) = match self.rotation % 360 {
            90 => (dy, ch - dx),
            180 => (cw - dx, ch - dy),
            270 => (cw - dy, dx),
            _ => (dx, dy),
        };
        (ux + c.x1, uy + c.y1)
    }

    /// Raw PDF rectangle → displayed page rectangle (cropped + rotated).
    pub(super) fn pdf_rect_to_display(&self, i: i32, r: RectF) -> RectF {
        let (x1, y1) = self.pdf_to_display(i, r.x1, r.y1);
        let (x2, y2) = self.pdf_to_display(i, r.x2, r.y2);
        RectF::new(x1, y1, x2, y2)
    }

    pub(super) fn page_rect(&self, i: i32) -> (f64, f64, f64, f64) {
        let (w, h) = self.display_size(i);
        let idx = i as usize;
        let x = self.xs.get(idx).copied().unwrap_or(0.0);
        let y = self.ys.get(idx).copied().unwrap_or(0.0);
        (x, y, w * self.zoom, h * self.zoom)
    }

    fn spread_groups(&self) -> Vec<(i32, i32)> {
        let n = self.n();
        let mut groups = Vec::new();
        if n <= 0 {
            return groups;
        }
        let mut i = 0;
        if self.cover_page {
            groups.push((0, 0));
            i = 1;
        }
        while i < n {
            let last = (i + 1).min(n - 1);
            groups.push((i, last));
            i += 2;
        }
        groups
    }

    /// Bitmap size of page `i` at `scale` device pixels per point.
    pub(super) fn page_pixels(&self, i: i32, scale: f64) -> f64 {
        let (w, h) = self.sizes[i as usize];
        (w * h * scale * scale).min(MAX_PIXELS)
    }

    /// Lay out again for the current viewport, re-fitting the width if enabled.
    pub(super) fn refit(&mut self) {
        let w = self.alloc.0 as f64;
        if self.fit_width && w > 0.0 && !self.sizes.is_empty() {
            self.zoom = self.fit_zoom(w);
        }
        self.relayout(w);
    }

    /// Single-page mode: show page `p`. Returns whether the shown page changed.
    pub(super) fn show_single_page(&mut self, p: i32) -> bool {
        if self.layout_mode != LayoutMode::SinglePage || self.single_page == p {
            return false;
        }
        self.single_page = p;
        self.refit();
        true
    }

    pub(super) fn relayout(&mut self, viewport_w: f64) {
        let z = self.zoom;
        let n = self.n();
        let vh = self.alloc.1 as f64;
        self.xs.clear();
        self.ys.clear();
        self.rows.clear();
        if n == 0 {
            self.content_w = viewport_w;
            self.content_h = 0.0;
            return;
        }

        match self.layout_mode {
            LayoutMode::Continuous => {
                let max_w = (0..n).map(|i| self.display_size(i).0).fold(1.0, f64::max);
                self.content_w = viewport_w.max(max_w * z + 2.0 * MARGIN);
                let mut y = MARGIN;
                for i in 0..n {
                    let (w, h) = self.display_size(i);
                    let (pw, ph) = (w * z, h * z);
                    self.xs.push((self.content_w - pw) / 2.0);
                    self.ys.push(y);
                    self.rows.push(LayoutRow { y, h: ph, first: i, last: i });
                    y += ph + GAP;
                }
                self.content_h = y - GAP + MARGIN;
            }
            LayoutMode::TwoPage => {
                let groups = self.spread_groups();
                let mut max_row_w = 1.0f64;
                for &(a, b) in &groups {
                    let rw = if a == b {
                        self.display_size(a).0 * z
                    } else {
                        (self.display_size(a).0 + self.display_size(b).0) * z + GAP
                    };
                    max_row_w = max_row_w.max(rw);
                }
                self.content_w = viewport_w.max(max_row_w + 2.0 * MARGIN);
                let mut y = MARGIN;
                for (a, b) in groups {
                    if a == b {
                        let (w, h) = self.display_size(a);
                        let (pw, ph) = (w * z, h * z);
                        self.xs.push((self.content_w - pw) / 2.0);
                        self.ys.push(y);
                        self.rows.push(LayoutRow { y, h: ph, first: a, last: a });
                        y += ph + GAP;
                    } else {
                        let (wa, ha) = self.display_size(a);
                        let (wb, hb) = self.display_size(b);
                        let (pwa, pha) = (wa * z, ha * z);
                        let (pwb, phb) = (wb * z, hb * z);
                        let row_w = pwa + GAP + pwb;
                        let row_h = pha.max(phb);
                        let rx = (self.content_w - row_w) / 2.0;
                        self.xs.push(rx);
                        self.ys.push(y + (row_h - pha) / 2.0);
                        self.xs.push(rx + pwa + GAP);
                        self.ys.push(y + (row_h - phb) / 2.0);
                        self.rows.push(LayoutRow { y, h: row_h, first: a, last: b });
                        y += row_h + GAP;
                    }
                }
                self.content_h = y - GAP + MARGIN;
            }
            LayoutMode::SinglePage => {
                let cur = self.single_page.clamp(0, n - 1);
                self.single_page = cur;
                let (w, h) = self.display_size(cur);
                let (pw, ph) = (w * z, h * z);
                self.content_w = viewport_w.max(pw + 2.0 * MARGIN);
                self.content_h = vh.max(ph + 2.0 * MARGIN);
                let px = (self.content_w - pw) / 2.0;
                let py = if ph + 2.0 * MARGIN < vh { (vh - ph) / 2.0 } else { MARGIN };
                self.xs.resize(n as usize, px);
                self.ys.resize(n as usize, py);
                self.rows.push(LayoutRow { y: py, h: ph, first: cur, last: cur });
            }
        }
    }

    pub(super) fn fit_zoom(&self, viewport_w: f64) -> f64 {
        let n = self.n();
        if n == 0 {
            return 1.0;
        }
        let avail = (viewport_w - 2.0 * MARGIN).max(1.0);
        let z = match self.layout_mode {
            LayoutMode::Continuous => {
                let max_w = (0..n).map(|i| self.display_size(i).0).fold(1.0, f64::max);
                avail / max_w
            }
            LayoutMode::SinglePage => {
                let cur = self.single_page.clamp(0, n - 1);
                avail / self.display_size(cur).0.max(1.0)
            }
            LayoutMode::TwoPage => {
                let mut best = MAX_ZOOM;
                for (a, b) in self.spread_groups() {
                    let rz = if a == b {
                        avail / self.display_size(a).0.max(1.0)
                    } else {
                        (avail - GAP).max(1.0) / (self.display_size(a).0 + self.display_size(b).0).max(1.0)
                    };
                    best = best.min(rz);
                }
                best
            }
        };
        z.clamp(MIN_ZOOM, MAX_ZOOM)
    }

    /// Page index containing layout y (clamped).
    pub(super) fn page_at_y(&self, y: f64) -> i32 {
        if self.rows.is_empty() {
            return 0;
        }
        if self.layout_mode == LayoutMode::SinglePage {
            return self.single_page.clamp(0, self.n() - 1);
        }
        let idx = (self.rows.partition_point(|r| r.y <= y) as isize - 1)
            .clamp(0, self.rows.len() as isize - 1) as usize;
        self.rows[idx].first
    }

    pub(super) fn visible_range(&self, sy: f64, vh: f64) -> (i32, i32) {
        if self.rows.is_empty() || self.ys.len() != self.sizes.len() {
            return (0, -1);
        }
        if self.layout_mode == LayoutMode::SinglePage {
            let p = self.single_page.clamp(0, self.n() - 1);
            return (p, p);
        }
        let mut r0 = (self.rows.partition_point(|r| r.y <= sy) as isize - 1)
            .clamp(0, self.rows.len() as isize - 1) as usize;
        if self.rows[r0].y + self.rows[r0].h < sy && r0 + 1 < self.rows.len() {
            r0 += 1;
        }
        let r1 = (self.rows.partition_point(|r| r.y <= sy + vh) as isize - 1)
            .clamp(0, self.rows.len() as isize - 1) as usize;
        (self.rows[r0].first, self.rows[r1].last)
    }

    /// Layout point → (page, raw x pt, raw y pt) (unclamped within the page).
    pub(super) fn doc_point(&self, lx: f64, ly: f64) -> (i32, f64, f64) {
        if self.rows.is_empty() {
            return (0, 0.0, 0.0);
        }
        let row = if self.layout_mode == LayoutMode::SinglePage {
            self.rows[0]
        } else {
            let idx = (self.rows.partition_point(|r| r.y <= ly) as isize - 1)
                .clamp(0, self.rows.len() as isize - 1) as usize;
            self.rows[idx]
        };
        let i = if row.first == row.last {
            row.first
        } else {
            let (lx0, _, lw0, _) = self.page_rect(row.first);
            let mid = lx0 + lw0 + GAP * 0.5;
            if lx < mid { row.first } else { row.last }
        };
        let (px, py, _, _) = self.page_rect(i);
        let dx = (lx - px) / self.zoom;
        let dy = (ly - py) / self.zoom;
        let (rx, ry) = self.display_to_pdf(i, dx, dy);
        (i, rx, ry)
    }

    pub(super) fn step_page_from(&self, cur_page: i32, delta: i32) -> i32 {
        let n = self.n();
        if n == 0 {
            return 0;
        }
        match self.layout_mode {
            LayoutMode::SinglePage => (self.single_page + delta).clamp(0, n - 1),
            LayoutMode::TwoPage => {
                if self.rows.is_empty() {
                    return 0;
                }
                let cur_row = self
                    .rows
                    .iter()
                    .position(|r| r.first <= cur_page && cur_page <= r.last)
                    .unwrap_or(0) as isize;
                let next_row = (cur_row + delta as isize).clamp(0, self.rows.len() as isize - 1) as usize;
                self.rows[next_row].first
            }
            LayoutMode::Continuous => (cur_page + delta).clamp(0, n - 1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three pages: 600x800, 600x800, 400x500 (points), zoom 1.0, viewport 1000 wide.
    fn state() -> State {
        let mut st = State { sizes: vec![(600.0, 800.0), (600.0, 800.0), (400.0, 500.0)], ..State::default() };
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

    #[test]
    fn two_page_spread_with_cover_alone() {
        let mut st = State {
            sizes: vec![(600.0, 800.0); 4],
            layout_mode: LayoutMode::TwoPage,
            cover_page: true,
            ..State::default()
        };
        st.relayout(1500.0);
        // Row 0: [0], Row 1: [1, 2], Row 2: [3]
        assert_eq!(st.rows.len(), 3);
        assert_eq!((st.rows[0].first, st.rows[0].last), (0, 0));
        assert_eq!((st.rows[1].first, st.rows[1].last), (1, 2));
        assert_eq!((st.rows[2].first, st.rows[2].last), (3, 3));

        let (x1, y1, w1, _) = st.page_rect(1);
        let (x2, y2, w2, _) = st.page_rect(2);
        assert_eq!(y1, y2);
        assert!((x2 - (x1 + w1 + GAP)).abs() < 1e-9);
        assert_eq!(w1, 600.0);
        assert_eq!(w2, 600.0);

        // Hit testing distinguishes left vs right page in the spread.
        assert_eq!(st.doc_point(x1 + 50.0, y1 + 50.0).0, 1);
        assert_eq!(st.doc_point(x2 + 50.0, y2 + 50.0).0, 2);

        // Visible range in row 1 includes both pages 1 and 2.
        assert_eq!(st.visible_range(y1 + 10.0, 200.0), (1, 2));

        // Fit zoom fits two 600pt pages + GAP + 2*MARGIN.
        let vw = 1200.0 + GAP + 2.0 * MARGIN;
        assert!((st.fit_zoom(vw) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn two_page_spread_without_cover_pairs_from_page_zero() {
        let mut st = State {
            sizes: vec![(600.0, 800.0); 3],
            layout_mode: LayoutMode::TwoPage,
            cover_page: false,
            ..State::default()
        };
        st.relayout(1500.0);
        assert_eq!(st.rows.len(), 2);
        assert_eq!((st.rows[0].first, st.rows[0].last), (0, 1));
        assert_eq!((st.rows[1].first, st.rows[1].last), (2, 2));
    }

    #[test]
    fn single_page_mode_shows_only_active_page_centred() {
        let mut st = State {
            sizes: vec![(600.0, 800.0), (400.0, 500.0)],
            layout_mode: LayoutMode::SinglePage,
            single_page: 1,
            alloc: (1000, 900),
            ..State::default()
        };
        st.relayout(1000.0);
        assert_eq!(st.visible_range(0.0, 900.0), (1, 1));
        assert_eq!(st.page_at_y(0.0), 1);
        let (x, y, w, h) = st.page_rect(1);
        assert_eq!((x, y, w, h), (300.0, 200.0, 400.0, 500.0));
        assert_eq!(st.doc_point(350.0, 250.0), (1, 50.0, 50.0));
    }

    #[test]
    fn rotation_and_crop_roundtrip_coordinates() {
        let mut st = State {
            sizes: vec![(600.0, 800.0)],
            crops: vec![Some(RectF::new(50.0, 100.0, 550.0, 700.0))],
            crop_margins: true,
            ..State::default()
        };
        for rot in [0u16, 90, 180, 270] {
            st.rotation = rot;
            st.relayout(1000.0);
            let (dw, dh) = st.display_size(0);
            if rot == 0 || rot == 180 {
                assert_eq!((dw, dh), (500.0, 600.0));
            } else {
                assert_eq!((dw, dh), (600.0, 500.0));
            }
            let (px, py) = (123.0, 245.0);
            let (dx, dy) = st.pdf_to_display(0, px, py);
            let (rx, ry) = st.display_to_pdf(0, dx, dy);
            assert!((rx - px).abs() < 1e-9 && (ry - py).abs() < 1e-9, "rot={rot}");

            // doc_point roundtrips back to raw PDF coords
            let (ox, oy, _, _) = st.page_rect(0);
            let (p, gx, gy) = st.doc_point(ox + dx * st.zoom, oy + dy * st.zoom);
            assert_eq!(p, 0);
            assert!((gx - px).abs() < 1e-9 && (gy - py).abs() < 1e-9, "rot={rot}");
        }
    }

    #[test]
    fn step_page_from_respects_layout_modes() {
        let mut st = State { sizes: vec![(600.0, 800.0); 5], ..State::default() };
        st.relayout(1000.0);
        assert_eq!(st.step_page_from(0, -1), 0);
        assert_eq!(st.step_page_from(2, 1), 3);
        assert_eq!(st.step_page_from(4, 1), 4);

        st.layout_mode = LayoutMode::SinglePage;
        st.single_page = 2;
        st.relayout(1000.0);
        assert_eq!(st.step_page_from(0, 1), 3);
        assert_eq!(st.step_page_from(0, -1), 1);

        st.layout_mode = LayoutMode::TwoPage;
        st.cover_page = true;
        st.relayout(1500.0);
        // Rows: [0], [1,2], [3,4]
        assert_eq!(st.step_page_from(0, 1), 1);
        assert_eq!(st.step_page_from(1, 1), 3);
        assert_eq!(st.step_page_from(2, 1), 3);
        assert_eq!(st.step_page_from(4, -1), 1);
        assert_eq!(st.step_page_from(1, -1), 0);

        st.cover_page = false;
        st.relayout(1500.0);
        // Rows: [0,1], [2,3], [4]
        assert_eq!(st.step_page_from(0, 1), 2);
        assert_eq!(st.step_page_from(1, 1), 2);
        assert_eq!(st.step_page_from(2, 1), 4);
        assert_eq!(st.step_page_from(4, -1), 2);
        assert_eq!(st.step_page_from(3, -1), 0);
    }
}
