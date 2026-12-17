//! Scrolling and zoom animation: wheel, touchpad, momentum, pinch.

use super::*;

impl PdfView {
    /// Scroll distance for one mouse-wheel notch (same curve GTK uses).
    pub(super) fn wheel_step(&self) -> f64 {
        let vh = (self.st().alloc.1 as f64).max(200.0);
        vh.powf(2.0 / 3.0) * 1.3
    }

    /// Animated scroll by a delta (mouse wheel, keys). Consecutive notches in
    /// the same direction accumulate; a direction change starts from the
    /// current position so the view never keeps moving the old way.
    pub fn scroll_by_smooth(&self, dx: f64, dy: f64) {
        let cur = self.scroll_pos();
        let (vw, vh) = {
            let st = self.st();
            (st.alloc.0 as f64, st.alloc.1 as f64)
        };
        let t = self.st().target.unwrap_or(cur);
        let base = |t: f64, c: f64, d: f64, lim: f64| {
            if d == 0.0 {
                t
            } else if (t - c) * d > 0.0 {
                // same direction: accumulate, but never run too far ahead
                c + (t - c).clamp(-lim, lim)
            } else {
                c
            }
        };
        let bx = base(t.0, cur.0, dx, vw * 1.5);
        let by = base(t.1, cur.1, dy, vh * 1.5);
        self.st_mut().velocity = (0.0, 0.0);
        self.animate_to(bx + dx, by + dy);
    }

    /// Immediate scroll (touchpads, high-resolution wheels): follows the fingers 1:1.
    pub(super) fn scroll_direct(&self, dx: f64, dy: f64) {
        {
            let mut st = self.st_mut();
            st.target = None;
            st.velocity = (0.0, 0.0);
        }
        let (x, y) = self.scroll_pos();
        self.set_scroll(x + dx, y + dy);
        let (nx, ny) = self.scroll_pos();
        self.st_mut().scroll_history.push(glib::monotonic_time(), nx - x, ny - y);
    }

    /// A pinch has just been recognised: take back the scrolling its first
    /// finger movements caused (see `history`).
    fn undo_pinch_scroll(&self) {
        let (dx, dy) = {
            let mut st = self.st_mut();
            st.target = None;
            st.velocity = (0.0, 0.0);
            st.scroll_history.take_recent(glib::monotonic_time())
        };
        if dx != 0.0 || dy != 0.0 {
            if debug() {
                eprintln!("[pdfv {:7.3}] pinch: undoing preceding scroll ({dx:.0},{dy:.0})", dbg_t());
            }
            let (x, y) = self.scroll_pos();
            self.set_scroll(x - dx, y - dy);
        }
    }

    pub(super) fn start_momentum(&self, vx: f64, vy: f64) {
        {
            let mut st = self.st_mut();
            st.target = None;
            st.velocity = (vx.clamp(-8000.0, 8000.0), vy.clamp(-8000.0, 8000.0));
        }
        self.ensure_ticking();
    }

    pub(super) fn animate_to(&self, x: f64, y: f64) {
        let (mx, my) = self.max_scroll();
        self.st_mut().target = Some((x.clamp(0.0, mx), y.clamp(0.0, my)));
        self.ensure_ticking();
    }

    pub(super) fn ensure_ticking(&self) {
        let start = {
            let mut st = self.st_mut();
            if st.ticking {
                false
            } else {
                st.ticking = true;
                st.last_frame = 0;
                true
            }
        };
        if start {
            self.add_tick_callback(|v, clock| v.on_tick(clock.frame_time()));
        }
    }

    /// One animation frame: zoom, scroll target and momentum.
    pub(super) fn on_tick(&self, now: i64) -> glib::ControlFlow {
        let (target, velocity, zoom_target, last) = {
            let mut st = self.st_mut();
            let l = st.last_frame;
            st.last_frame = now;
            (st.target, st.velocity, st.zoom_target, l)
        };
        let dt = if last == 0 { 1.0 / 60.0 } else { ((now - last) as f64 / 1e6).clamp(0.001, 0.05) };
        if last != 0 && now - last > 25_000 && debug() {
            eprintln!("[pdfv] slow frame: {:.1} ms", (now - last) as f64 / 1000.0);
        }
        let mut active = false;

        if let Some((zt, anchor, fit)) = zoom_target {
            let z = self.zoom();
            let k = 1.0 - (-dt / 0.055).exp();
            let nz = (z.ln() + (zt.ln() - z.ln()) * k).exp();
            if (nz / zt - 1.0).abs() < 0.003 {
                self.st_mut().zoom_target = None;
                self.set_zoom_impl(zt, Some(anchor), fit);
            } else {
                self.set_zoom_impl(nz, Some(anchor), false);
                active = true;
            }
        }

        if let Some((tx, ty)) = target {
            let k = 1.0 - (-dt / 0.06).exp();
            let (cx, cy) = self.scroll_pos();
            let (nx, ny) = (cx + (tx - cx) * k, cy + (ty - cy) * k);
            if (tx - nx).abs() < 0.5 && (ty - ny).abs() < 0.5 {
                self.set_scroll(tx, ty);
                self.st_mut().target = None;
            } else {
                self.set_scroll(nx, ny);
                let (ax, ay) = self.scroll_pos();
                if (ax - cx).abs() < 0.01 && (ay - cy).abs() < 0.01 {
                    self.st_mut().target = None; // hit an edge
                } else {
                    active = true;
                }
            }
        } else if velocity != (0.0, 0.0) {
            let (cx, cy) = self.scroll_pos();
            self.set_scroll(cx + velocity.0 * dt, cy + velocity.1 * dt);
            let (ax, ay) = self.scroll_pos();
            let decay = (-dt / 0.32).exp();
            let v = (velocity.0 * decay, velocity.1 * decay);
            let blocked = (ax - cx).abs() < 0.01 && (ay - cy).abs() < 0.01;
            if blocked || v.0.hypot(v.1) < 12.0 {
                self.st_mut().velocity = (0.0, 0.0);
            } else {
                self.st_mut().velocity = v;
                active = true;
            }
        }

        if !active {
            self.st_mut().ticking = false;
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    }

    pub(super) fn cancel_anim(&self) {
        let mut st = self.st_mut();
        st.target = None;
        st.velocity = (0.0, 0.0);
    }

    // ---------------------------------------------------------------- zoom

    pub fn zoom(&self) -> f64 {
        self.st().zoom
    }
    pub fn is_fit_width(&self) -> bool {
        self.st().fit_width
    }

    /// The zoom label is updated at most every ~100 ms: changing a header
    /// label re-lays out the whole window, which must not happen every frame.
    pub(super) fn emit_zoom(&self) {
        if self.st().zoom_label_timer.is_some() {
            return;
        }
        let weak = self.downgrade();
        let id = glib::timeout_add_local_once(std::time::Duration::from_millis(100), move || {
            let Some(v) = weak.upgrade() else { return };
            v.st_mut().zoom_label_timer = None;
            let z = v.st().zoom;
            let cb = v.imp().cb.borrow().zoom_changed.clone();
            if let Some(cb) = cb {
                cb(z);
            }
        });
        self.st_mut().zoom_label_timer = Some(id);
    }

    /// Immediate zoom (pinch, touchpad). Anchored at `anchor` (widget coords).
    pub fn set_zoom(&self, z: f64, anchor: Option<(f64, f64)>) {
        self.st_mut().zoom_target = None;
        self.set_zoom_impl(z, anchor, false);
    }

    /// Smoothly animate to a zoom level.
    pub fn zoom_to(&self, z: f64, anchor: Option<(f64, f64)>, fit: bool) {
        let anchor = {
            let st = self.st();
            if st.sizes.is_empty() {
                return;
            }
            anchor.unwrap_or((st.alloc.0 as f64 / 2.0, st.alloc.1 as f64 / 2.0))
        };
        {
            let mut st = self.st_mut();
            st.zoom_target = Some((z.clamp(MIN_ZOOM, MAX_ZOOM), anchor, fit));
            st.target = None;
            st.velocity = (0.0, 0.0);
        }
        self.ensure_ticking();
    }

    /// Multiply the (target) zoom, animated — used for Ctrl+wheel notches.
    pub(super) fn zoom_by_animated(&self, factor: f64, anchor: (f64, f64)) {
        let base = self.st().zoom_target.map(|t| t.0).unwrap_or_else(|| self.zoom());
        self.zoom_to(base * factor, Some(anchor), false);
    }

    /// One tick of a touchpad pinch. touchegg turns a pinch into a stream of
    /// Ctrl+KP_Add / Ctrl+KP_Subtract key presses (and flips direction when the
    /// fingers jitter), so each tick is a small multiplicative step about the
    /// pointer, the target may only run a little ahead of what is on screen,
    /// and an immediate reversal is treated as jitter and ignored.
    pub fn zoom_fine(&self, zoom_in: bool) {
        if self.native_pinch_recent() {
            return;
        }
        let now = glib::monotonic_time();
        let dir: i8 = if zoom_in { 1 } else { -1 };
        if !self.pinching() {
            self.undo_pinch_scroll();
        }
        {
            let mut st = self.st_mut();
            if st.pinch_dir != 0 && st.pinch_dir != dir && now - st.pinch_at < 90_000 {
                if debug() {
                    eprintln!("[pdfv {:7.3}] pinch: ignored jitter reversal", dbg_t());
                }
                return;
            }
            st.pinch_dir = dir;
            st.pinch_at = now;
        }
        let actual = self.zoom();
        let cur = self.st().zoom_target.map(|t| t.0).unwrap_or(actual);
        let f = if zoom_in { 1.05 } else { 1.0 / 1.05 };
        let next = (cur * f).clamp(actual / 1.1, actual * 1.1);
        let anchor = {
            let st = self.st();
            st.pointer_in.then_some(st.pointer)
        };
        if debug() {
            let (sx, sy) = self.scroll_pos();
            eprintln!(
                "[pdfv {:7.3}] pinch {} actual {:.3} target {:.3} -> {:.3} anchor {:?} pos ({sx:.0},{sy:.0})",
                dbg_t(), if zoom_in { "+" } else { "-" }, actual, cur, next, anchor
            );
        }
        self.zoom_to(next, anchor, false);
    }

    /// True while a keyboard/touchegg pinch is in progress or has only just ended.
    pub(super) fn pinching(&self) -> bool {
        let at = self.st().pinch_at;
        at != 0 && glib::monotonic_time() - at < 400_000
    }

    /// True while a native `GestureZoom` pinch is active.
    pub(super) fn native_pinch_active(&self) -> bool {
        self.st().native_pinch
    }

    /// True while a native `GestureZoom` pinch is active or ended very recently
    /// (used to filter synthetic `Ctrl+wheel` and trailing `decelerate` events).
    pub(super) fn native_pinch_recent(&self) -> bool {
        let st = self.st();
        st.native_pinch || (st.native_pinch_end != 0 && glib::monotonic_time() - st.native_pinch_end < 150_000)
    }

    pub fn set_fit_width(&self) {
        let z = {
            let st = self.st();
            if st.sizes.is_empty() {
                drop(st);
                self.st_mut().fit_width = true;
                return;
            }
            st.fit_zoom(st.alloc.0 as f64)
        };
        self.zoom_to(z, None, true);
    }

    pub fn zoom_step(&self, zoom_in: bool) {
        // Snap to pleasant percentages.
        const STEPS: [f64; 17] =
            [0.25, 0.33, 0.5, 0.67, 0.75, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 5.0, 6.0];
        let cur = self.st().zoom_target.map(|t| t.0).unwrap_or_else(|| self.zoom());
        let pct = cur / DPI_SCALE;
        let next = if zoom_in {
            STEPS.iter().copied().find(|&s| s > pct + 0.01).unwrap_or(pct * 1.2)
        } else {
            STEPS.iter().rev().copied().find(|&s| s < pct - 0.01).unwrap_or(pct / 1.2)
        } * DPI_SCALE;
        // Keyboard / pinch (touchegg sends Ctrl+KP_Add/Subtract) zoom keeps the
        // content under the mouse pointer fixed; with the pointer outside the
        // view (toolbar buttons) it zooms about the viewport centre.
        let anchor = {
            let st = self.st();
            st.pointer_in.then_some(st.pointer)
        };
        if debug() {
            let (sx, sy) = self.scroll_pos();
            eprintln!(
                "[pdfv {:7.3}] zoom_step {} {:.3} -> {:.3} anchor {:?} pos ({sx:.0},{sy:.0})",
                dbg_t(), if zoom_in { "+" } else { "-" }, cur, next, anchor
            );
        }
        self.zoom_to(next, anchor, false);
    }

    pub(super) fn set_zoom_impl(&self, z: f64, anchor: Option<(f64, f64)>, fit: bool) {
        let z = z.clamp(MIN_ZOOM, MAX_ZOOM);
        let (sx, sy) = self.scroll_pos();
        let (a, ax, ay) = {
            let st = self.st();
            if st.sizes.is_empty() {
                return;
            }
            let (ax, ay) = anchor.unwrap_or((st.alloc.0 as f64 / 2.0, st.alloc.1 as f64 / 2.0));
            (st.doc_point(sx + ax, sy + ay), ax, ay)
        };
        {
            let mut st = self.st_mut();
            st.fit_width = fit;
            if (st.zoom - z).abs() < 1e-6 {
                return;
            }
            st.zoom = z;
            let w = st.alloc.0 as f64;
            st.relayout(w);
        }
        self.configure_adjustments();
        let before = self.scroll_pos();
        self.apply_anchor(a, ax, ay);
        if debug() {
            eprintln!(
                "[pdfv {:7.3}] zoom {:.3} anchor page {} ({:.0},{:.0}) at ({:.0},{:.0}) scroll {:.0},{:.0} -> {:?}",
                dbg_t(), z, a.0, a.1, a.2, ax, ay, sx, sy, (before, self.scroll_pos())
            );
        }
        self.queue_draw();
        self.schedule_renders_debounced();
        self.emit_zoom();
    }
}
