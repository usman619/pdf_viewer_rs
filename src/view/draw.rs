//! Snapshot drawing of pages and overlays.

use super::*;

impl PdfView {

    pub(super) fn draw(&self, sn: &gtk::Snapshot) {
        let _t = Timer::new("draw");
        let (sx, sy) = self.scroll_pos();
        let st = self.st();
        if st.sizes.is_empty() {
            return;
        }
        let z = st.zoom;
        let (first, last) = st.visible_range(sy, st.alloc.1 as f64);
        let grect = |x: f64, y: f64, w: f64, h: f64| graphene::Rect::new(x as f32, y as f32, w as f32, h as f32);

        if st.dark {
            // Soft "invert + hue rotate 180°": keeps image hues, dark grey paper.
            const H: [[f32; 3]; 3] = [[-0.574, 1.43, 0.144], [0.426, 0.43, 0.144], [0.426, 1.43, -0.856]];
            let mut m = [0f32; 16];
            for i in 0..3 {
                for j in 0..3 {
                    m[i * 4 + j] = -0.80 * H[j][i];
                }
            }
            m[15] = 1.0;
            sn.push_color_matrix(&graphene::Matrix::from_float(m), &graphene::Vec4::new(0.92, 0.92, 0.92, 0.0));
        }
        for i in first..=last {
            let (x, y, w, h) = st.page_rect(i);
            let r = grect(x - sx, y - sy, w, h);
            if !st.dark {
                sn.append_outset_shadow(
                    &gsk::RoundedRect::from_rect(r, 0.0),
                    &gdk::RGBA::new(0.0, 0.0, 0.0, 0.18),
                    0.0,
                    1.0,
                    1.0,
                    3.0,
                );
            }
            sn.append_color(&gdk::RGBA::WHITE, &r);
            if let Some((_, tex)) = st.cache.get(&i) {
                sn.append_texture(tex, &r);
            }
        }
        if st.dark {
            sn.pop();
        }

        let fill = |page: i32, rr: &RectF, c: &gdk::RGBA| {
            if page < first || page > last {
                return;
            }
            let (px, py, _, _) = st.page_rect(page);
            sn.append_color(
                c,
                &grect(px - sx + rr.x1 * z, py - sy + rr.y1 * z, (rr.x2 - rr.x1) * z, (rr.y2 - rr.y1) * z),
            );
        };
        for h in &st.highlights {
            if !h.draw_overlay {
                continue;
            }
            let (r, g, b, a) = h.color.rgba(st.dark);
            let c = gdk::RGBA::new(r, g, b, a);
            for rect in &h.rects {
                fill(h.page, rect, &c);
            }
        }
        let hit = gdk::RGBA::new(1.0, 0.55, 0.0, 0.30);
        let cur = gdk::RGBA::new(1.0, 0.3, 0.0, 0.55);
        // Hits are sorted by page; only scan the visible slice.
        let lo = st.hits.partition_point(|h| h.0 < first);
        for (k, (p, r)) in st.hits.iter().enumerate().skip(lo) {
            if *p > last {
                break;
            }
            fill(*p, r, if Some(k) == st.cur_hit { &cur } else { &hit });
        }
        let tts = gdk::RGBA::new(0.15, 0.75, 0.4, 0.28);
        for (p, r) in &st.tts {
            fill(*p, r, &tts);
        }
        if let Some(sel) = &st.selection {
            let c = gdk::RGBA::new(0.2, 0.45, 0.95, 0.35);
            for r in &sel.rects {
                fill(sel.page, r, &c);
            }
        }
    }
}
