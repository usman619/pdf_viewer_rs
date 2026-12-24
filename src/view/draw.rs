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

        // Draw page drop shadows outside the color matrix so brightness/contrast
        // and sepia offsets never wash them out.
        if st.theme != EffectiveTheme::Dark {
            let shadow = gdk::RGBA::new(0.0, 0.0, 0.0, 0.18);
            for i in first..=last {
                let (x, y, w, h) = st.page_rect(i);
                let r = grect(x - sx, y - sy, w, h);
                sn.append_outset_shadow(&gsk::RoundedRect::from_rect(r, 0.0), &shadow, 0.0, 1.0, 1.0, 3.0);
            }
        }

        let cm = color::color_matrix(st.theme, st.brightness, st.contrast);
        if let Some((m, off)) = cm {
            sn.push_color_matrix(
                &graphene::Matrix::from_float(m),
                &graphene::Vec4::new(off[0], off[1], off[2], off[3]),
            );
        }
        let rot = st.rotation % 360;
        for i in first..=last {
            let (x, y, w, h) = st.page_rect(i);
            let r = grect(x - sx, y - sy, w, h);
            sn.append_color(&gdk::RGBA::WHITE, &r);
            if let Some((_, tex)) = st.cache.get(&i) {
                if rot == 0 && !st.crop_margins {
                    sn.append_texture(tex, &r);
                } else {
                    let (raw_w, raw_h) = st.sizes[i as usize];
                    let crop = st.page_crop(i);
                    let cw = (crop.x2 - crop.x1).max(1.0);
                    let ch = (crop.y2 - crop.y1).max(1.0);
                    sn.push_clip(&r);
                    sn.save();
                    sn.translate(&graphene::Point::new((x - sx) as f32, (y - sy) as f32));
                    match rot {
                        90 => {
                            sn.translate(&graphene::Point::new((ch * z) as f32, 0.0));
                            sn.rotate(90.0);
                        }
                        180 => {
                            sn.translate(&graphene::Point::new((cw * z) as f32, (ch * z) as f32));
                            sn.rotate(180.0);
                        }
                        270 => {
                            sn.translate(&graphene::Point::new(0.0, (cw * z) as f32));
                            sn.rotate(270.0);
                        }
                        _ => {}
                    }
                    sn.translate(&graphene::Point::new((-crop.x1 * z) as f32, (-crop.y1 * z) as f32));
                    sn.append_texture(tex, &grect(0.0, 0.0, raw_w * z, raw_h * z));
                    sn.restore();
                    sn.pop();
                }
            }
        }
        if cm.is_some() {
            sn.pop();
        }

        let fill = |page: i32, rr: &RectF, c: &gdk::RGBA| {
            if page < first || page > last {
                return;
            }
            let (px, py, pw, ph) = st.page_rect(page);
            let dr = st.pdf_rect_to_display(page, *rr);
            let rx1 = (dr.x1 * z).clamp(0.0, pw);
            let ry1 = (dr.y1 * z).clamp(0.0, ph);
            let rx2 = (dr.x2 * z).clamp(0.0, pw);
            let ry2 = (dr.y2 * z).clamp(0.0, ph);
            if rx2 > rx1 && ry2 > ry1 {
                sn.append_color(c, &grect(px - sx + rx1, py - sy + ry1, rx2 - rx1, ry2 - ry1));
            }
        };
        for h in &st.highlights {
            if !h.draw_overlay {
                continue;
            }
            let (r, g, b, a) = h.color.rgba(st.theme == EffectiveTheme::Dark);
            let c = gdk::RGBA::new(r, g, b, a);
            for rect in &h.rects {
                fill(h.page, rect, &c);
            }
        }
        let hit = gdk::RGBA::new(1.0, 0.55, 0.0, 0.30);
        let cur = gdk::RGBA::new(1.0, 0.3, 0.0, 0.55);
        // Hits are sorted by page; only scan the visible slice.
        let hits = st.hits.borrow();
        let lo = hits.partition_point(|h| h.0 < first);
        for (k, (p, r)) in hits.iter().enumerate().skip(lo) {
            if *p > last {
                break;
            }
            fill(*p, r, if Some(k) == st.cur_hit { &cur } else { &hit });
        }
        let tts = gdk::RGBA::new(0.15, 0.75, 0.4, 0.18);
        for (p, r) in &st.tts {
            fill(*p, r, &tts);
        }
        let word = gdk::RGBA::new(0.1, 0.7, 0.35, 0.45);
        for (p, r) in &st.tts_word {
            fill(*p, r, &word);
        }
        if let Some(sel) = &st.selection {
            let c = if st.unfocused { gdk::RGBA::new(0.5, 0.5, 0.5, 0.30) } else { gdk::RGBA::new(0.2, 0.45, 0.95, 0.35) };
            for r in &sel.rects {
                fill(sel.page, r, &c);
            }
        }
    }
}
