//! Pointer, touch and keyboard input: selection, links, gestures, shortcuts.

use super::*;

impl PdfView {
    pub(super) fn links_for(&self, page: i32) -> Rc<Vec<Link>> {
        if let Some(l) = self.st().links.get(&page) {
            return l.clone();
        }
        let links = {
            let st = self.st();
            let Some(doc) = &st.doc else { return Rc::new(vec![]) };
            Rc::new(doc.page(page).map(|p| pdf::links(doc, &p)).unwrap_or_default())
        };
        self.st_mut().links.insert(page, links.clone());
        links
    }

    pub(super) fn link_at(&self, x: f64, y: f64) -> Option<LinkTarget> {
        let (p, px, py) = self.point_at(x, y)?;
        self.links_for(p).iter().find(|l| l.rect.contains(px, py)).map(|l| l.target.clone())
    }

    /// External address (web / mail link) under the point, if any.
    pub fn uri_at(&self, x: f64, y: f64) -> Option<String> {
        match self.link_at(x, y)? {
            LinkTarget::Uri(u) => Some(u),
            LinkTarget::Dest(_) => None,
        }
    }

    pub(super) fn set_cursor_name(&self, name: &'static str) {
        if self.st().cursor != name {
            self.st_mut().cursor = name;
            self.set_cursor_from_name(Some(name));
        }
    }

    pub(super) fn setup_controllers(&self) {
        // Scroll input. All scrolling is handled here (nothing is passed on to
        // the ScrolledWindow), so there is exactly one source of motion:
        //  * classic wheel notches (integer deltas)  → eased animation
        //  * touchpads / hi-res wheels (fractional)  → direct 1:1 movement
        //  * Wayland touchpad lift-off ("decelerate") → momentum
        //  * Ctrl + any of the above                 → zoom at the pointer
        let sc = gtk::EventControllerScroll::new(
            gtk::EventControllerScrollFlags::BOTH_AXES | gtk::EventControllerScrollFlags::KINETIC,
        );
        let w = self.downgrade();
        sc.connect_scroll(move |c, dx, dy| {
            let Some(v) = w.upgrade() else { return glib::Propagation::Proceed };
            let mods = c.current_event_state();
            let wheel = c.unit() == gdk::ScrollUnit::Wheel;
            let discrete = wheel && dx.fract() == 0.0 && dy.fract() == 0.0;
            v.st_mut().wheel_unit = wheel;
            log("pdfv", || {
                let (sx, sy) = v.scroll_pos();
                format!("scroll dx {dx:.3} dy {dy:.3} unit {} discrete {discrete} ctrl {} pinching {} pos ({sx:.0},{sy:.0})", if wheel { "wheel" } else { "surface" }, mods.contains(gdk::ModifierType::CONTROL_MASK), v.pinching())
            });
            // Drop synthetic Ctrl+wheel events that X11/touchegg emits during a
            // native GestureZoom, and stray scroll events during any pinch.
            if mods.contains(gdk::ModifierType::CONTROL_MASK) && v.native_pinch_recent() {
                log("pdfv", || "scroll: dropped synthetic ctrl+scroll during native pinch".into());
                return glib::Propagation::Stop;
            }
            if v.native_pinch_active() || (!discrete && v.pinching()) {
                return glib::Propagation::Stop;
            }
            // Drop absurd spikes some X11 drivers emit after device switches.
            if wheel && !discrete && (dx.abs() > 12.0 || dy.abs() > 12.0) {
                return glib::Propagation::Stop;
            }
            if mods.contains(gdk::ModifierType::CONTROL_MASK) {
                let p = v.st().pointer;
                if discrete {
                    v.zoom_by_animated(1.15f64.powf(-dy), p);
                } else {
                    let f = if wheel { 1.15f64.powf(-dy) } else { (-dy * 0.006).exp() };
                    let z = v.zoom();
                    v.set_zoom(z * f, Some(p));
                }
                return glib::Propagation::Stop;
            }
            let (dx, dy) = if mods.contains(gdk::ModifierType::SHIFT_MASK) && dx == 0.0 { (dy, 0.0) } else { (dx, dy) };
            if !wheel {
                v.scroll_direct(dx, dy);
            } else if discrete {
                let step = v.wheel_step();
                v.scroll_by_smooth(dx * step, dy * step);
            } else {
                let step = v.wheel_step() / 1.3;
                v.scroll_direct(dx * step, dy * step);
            }
            glib::Propagation::Stop
        });
        let w = self.downgrade();
        sc.connect_decelerate(move |_, vx, vy| {
            let Some(v) = w.upgrade() else { return };
            if v.native_pinch_recent() || v.pinching() {
                log("pdfv", || format!("decelerate ({vx:.1},{vy:.1}): ignored during pinch"));
                return;
            }
            log("pdfv", || format!("decelerate ({vx:.1},{vy:.1})"));
            let k = if v.st().wheel_unit { v.wheel_step() / 1.3 } else { 1.0 };
            v.start_momentum(vx * k, vy * k);
        });
        self.add_controller(sc);

        // Pinch zoom (follows the fingers directly).
        let gz = gtk::GestureZoom::new();
        let w = self.downgrade();
        gz.connect_begin(move |g, _| {
            if let Some(v) = w.upgrade() {
                log("pdfv", || format!("gesture_zoom begin center {:?}", g.bounding_box_center()));
                v.cancel_anim();
                let z = v.zoom();
                let mut st = v.st_mut();
                st.native_pinch = true;
                st.zoom_target = None;
                st.zoom0 = z;
            }
        });
        let w = self.downgrade();
        gz.connect_end(move |_, _| {
            if let Some(v) = w.upgrade() {
                log("pdfv", || "gesture_zoom end".into());
                let mut st = v.st_mut();
                st.native_pinch = false;
                st.native_pinch_end = glib::monotonic_time();
            }
        });
        let w = self.downgrade();
        gz.connect_cancel(move |_, _| {
            if let Some(v) = w.upgrade() {
                let mut st = v.st_mut();
                st.native_pinch = false;
                st.native_pinch_end = glib::monotonic_time();
            }
        });
        let w = self.downgrade();
        gz.connect_scale_changed(move |g, s| {
            if let Some(v) = w.upgrade() {
                let z0 = v.st().zoom0;
                log("pdfv", || format!("gesture_zoom scale {s:.3} center {:?}", g.bounding_box_center()));
                v.set_zoom(z0 * s, g.bounding_box_center());
            }
        });
        self.add_controller(gz);

        // Primary button: select text / follow links.
        let drag = gtk::GestureDrag::new();
        drag.set_button(1);
        let w = self.downgrade();
        drag.connect_drag_begin(move |_, x, y| {
            if let Some(v) = w.upgrade() {
                v.grab_focus();
                v.cancel_anim();
                let start = v.point_at(x, y).or_else(|| v.nearest_point(x, y));
                v.st_mut().drag = Some((x, y, start, false));
            }
        });
        let w = self.downgrade();
        drag.connect_drag_update(move |_, ox, oy| {
            if let Some(v) = w.upgrade() {
                v.drag_update(ox, oy);
            }
        });
        let w = self.downgrade();
        drag.connect_drag_end(move |_, ox, oy| {
            let Some(v) = w.upgrade() else { return };
            let Some((x, y, _, moved)) = v.st_mut().drag.take() else { return };
            if moved {
                return;
            }
            match v.link_at(x + ox, y + oy) {
                Some(LinkTarget::Dest(d)) => v.goto_dest(d),
                Some(LinkTarget::Uri(u)) => {
                    let cb = v.imp().cb.borrow().open_uri.clone();
                    if let Some(cb) = cb {
                        cb(u);
                    }
                }
                None => v.plain_click(x + ox, y + oy),
            }
        });
        self.add_controller(drag);

        // Context menu.
        let rc = gtk::GestureClick::new();
        rc.set_button(3);
        let w = self.downgrade();
        rc.connect_pressed(move |_, _, x, y| {
            if let Some(v) = w.upgrade() {
                let cb = v.imp().cb.borrow().context_menu.clone();
                if let Some(cb) = cb {
                    cb(x, y);
                }
            }
        });
        self.add_controller(rc);

        let motion = gtk::EventControllerMotion::new();
        let w = self.downgrade();
        motion.connect_enter(move |_, x, y| {
            if let Some(v) = w.upgrade() {
                let mut st = v.st_mut();
                st.pointer = (x, y);
                st.pointer_in = true;
            }
        });
        let w = self.downgrade();
        motion.connect_leave(move |_| {
            if let Some(v) = w.upgrade() {
                v.st_mut().pointer_in = false;
            }
        });
        let w = self.downgrade();
        motion.connect_motion(move |_, x, y| {
            let Some(v) = w.upgrade() else { return };
            {
                let mut st = v.st_mut();
                st.pointer = (x, y);
                st.pointer_in = true;
            }
            let dragging = v.st().drag.is_some();
            let link = if dragging { None } else { v.link_at(x, y) };
            // Show where a link leads before it is clicked.
            v.set_tooltip_text(match &link {
                Some(LinkTarget::Uri(u)) => Some(u.clone()),
                Some(LinkTarget::Dest(d)) => Some(format!("Go to page {}", d.page + 1)),
                None => None,
            }.as_deref());
            let name = if dragging {
                "text"
            } else if link.is_some() {
                "pointer"
            } else if v.point_at(x, y).is_some() {
                "text"
            } else {
                "default"
            };
            v.set_cursor_name(name);
        });
        self.add_controller(motion);

        let keys = gtk::EventControllerKey::new();
        let w = self.downgrade();
        keys.connect_key_pressed(move |_, key, _, mods| {
            let Some(v) = w.upgrade() else { return glib::Propagation::Proceed };
            if mods.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK) {
                return glib::Propagation::Proceed;
            }
            let vh = v.st().alloc.1 as f64;
            let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
            let single = v.layout_mode() == LayoutMode::SinglePage;
            let (_, sy) = v.scroll_pos();
            let (_, max_sy) = v.max_scroll();
            use gdk::Key;
            match key {
                Key::Down | Key::j => v.scroll_by_smooth(0.0, KEY_STEP),
                Key::Up | Key::k => v.scroll_by_smooth(0.0, -KEY_STEP),
                Key::Left | Key::h => v.scroll_by_smooth(-KEY_STEP, 0.0),
                Key::Right | Key::l => v.scroll_by_smooth(KEY_STEP, 0.0),
                Key::Page_Down => {
                    if single && sy >= max_sy - 1.0 {
                        v.scroll_to_page(v.current_page() + 1, None, false);
                    } else {
                        v.scroll_by_smooth(0.0, vh * 0.9);
                    }
                }
                Key::Page_Up => {
                    if single && sy <= 1.0 {
                        v.scroll_to_page(v.current_page() - 1, None, false);
                    } else {
                        v.scroll_by_smooth(0.0, -vh * 0.9);
                    }
                }
                Key::space => {
                    if single && !shift && sy >= max_sy - 1.0 {
                        v.scroll_to_page(v.current_page() + 1, None, false);
                    } else if single && shift && sy <= 1.0 {
                        v.scroll_to_page(v.current_page() - 1, None, false);
                    } else {
                        v.scroll_by_smooth(0.0, if shift { -vh * 0.9 } else { vh * 0.9 });
                    }
                }
                Key::Home => {
                    v.record_jump();
                    if single {
                        v.scroll_to_page(0, None, false);
                    } else {
                        let x = v.scroll_pos().0;
                        v.animate_to(x, 0.0);
                    }
                }
                Key::End => {
                    v.record_jump();
                    if single {
                        v.scroll_to_page(v.n_pages() - 1, None, false);
                    } else {
                        let x = v.scroll_pos().0;
                        v.animate_to(x, f64::MAX);
                    }
                }
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        self.add_controller(keys);
    }

    /// Click on plain page content: one click clears the selection, two select
    /// the word and three the line.
    fn plain_click(&self, x: f64, y: f64) {
        let now = glib::monotonic_time();
        let max_gap = self.settings().gtk_double_click_time() as i64 * 1000;
        let count = {
            let mut st = self.st_mut();
            let (t, px, py, n) = st.click;
            let again = n < 3 && now - t < max_gap && (x - px).hypot(y - py) < 5.0;
            let n = if again { n + 1 } else { 1 };
            st.click = (now, x, y, n);
            n
        };
        let style = match count {
            2 => poppler::SelectionStyle::Word,
            3 => poppler::SelectionStyle::Line,
            _ => return self.clear_selection(),
        };
        if let Some((page, px, py)) = self.point_at(x, y) {
            self.select(page, (px, py), (px, py), style);
        }
    }

    fn select(&self, page: i32, a: (f64, f64), b: (f64, f64), style: poppler::SelectionStyle) {
        let Some(pg) = self.document().and_then(|d| d.page(page)) else { return };
        let (rects, text) = pdf::select(&pg, a, b, style);
        self.st_mut().selection = if rects.is_empty() { None } else { Some(Selection { page, rects, text }) };
        self.queue_draw();
        self.emit_selection();
    }

    /// Point on the nearest page even when the pointer is in the gap/margin.
    pub(super) fn nearest_point(&self, x: f64, y: f64) -> Option<(i32, f64, f64)> {
        let (sx, sy) = self.scroll_pos();
        let st = self.st();
        if st.sizes.is_empty() {
            return None;
        }
        let (p, px, py) = st.doc_point(sx + x, sy + y);
        let (w, h) = st.sizes[p as usize];
        Some((p, px.clamp(0.0, w), py.clamp(0.0, h)))
    }

    pub(super) fn drag_update(&self, ox: f64, oy: f64) {
        let (x, y, start, moved) = match self.st().drag {
            Some(d) => d,
            None => return,
        };
        if !moved && ox.hypot(oy) < 4.0 {
            return;
        }
        let Some((page, ax, ay)) = start else { return };
        if let Some(d) = self.st_mut().drag.as_mut() {
            d.3 = true;
        }
        let Some((p2, bx, by)) = self.nearest_point(x + ox, y + oy) else { return };
        let (w, h) = self.st().sizes[page as usize];
        // Single-page selection: clamp the end point to the start page.
        let b = if p2 > page {
            (w, h)
        } else if p2 < page {
            (0.0, 0.0)
        } else {
            (bx, by)
        };
        self.select(page, (ax, ay), b, poppler::SelectionStyle::Glyph);
    }
}
