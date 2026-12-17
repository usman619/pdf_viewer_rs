//! Cheap per-page content bounding box detection for auto-crop margins.
//! Renders each page at a tiny resolution (~72px wide) off the UI thread and
//! scans for non-white ink so text, figures, vectors and scans are all captured.

use crate::pdf::RectF;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Target width in pixels for the low-res margin probe (~1 ms/page).
const PROBE_W: f64 = 72.0;
/// Padding (in PDF points) kept around detected content so text isn't clipped.
const PAD_PT: f64 = 10.0;
/// Pixels darker than this (0..255) count as content.
const INK_THRESHOLD: u8 = 246;
/// Minimum cropped dimension as a fraction of the full page (avoids absurd crops on sparse pages).
const MIN_FRAC: f64 = 0.25;

/// Find the content bounding box in PDF points from an ARgb32 (BGRA on little-endian) bitmap.
pub fn content_bbox_from_argb(data: &[u8], w: i32, h: i32, stride: usize, page_w: f64, page_h: f64) -> RectF {
    let full = RectF::new(0.0, 0.0, page_w, page_h);
    if w <= 0 || h <= 0 || page_w <= 0.0 || page_h <= 0.0 {
        return full;
    }
    let (wu, hu) = (w as usize, h as usize);
    let mut min_x = wu;
    let mut min_y = hu;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    let mut found = false;

    for y in 0..hu {
        let row = &data[y * stride..y * stride + wu * 4];
        for x in 0..wu {
            let px = &row[x * 4..x * 4 + 4];
            // Cairo ARgb32 on little-endian is [B, G, R, A] (premultiplied on white background).
            if px[0] < INK_THRESHOLD || px[1] < INK_THRESHOLD || px[2] < INK_THRESHOLD {
                found = true;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }

    if !found {
        return full;
    }

    let sx = page_w / w as f64;
    let sy = page_h / h as f64;
    let mut x1 = (min_x as f64 * sx - PAD_PT).max(0.0);
    let mut y1 = (min_y as f64 * sy - PAD_PT).max(0.0);
    let mut x2 = ((max_x + 1) as f64 * sx + PAD_PT).min(page_w);
    let mut y2 = ((max_y + 1) as f64 * sy + PAD_PT).min(page_h);

    // Ensure a reasonable minimum size centered on the detected content.
    let min_w = page_w * MIN_FRAC;
    if x2 - x1 < min_w {
        let cx = (x1 + x2) * 0.5;
        x1 = (cx - min_w * 0.5).max(0.0);
        x2 = (x1 + min_w).min(page_w);
    }
    let min_h = page_h * MIN_FRAC;
    if y2 - y1 < min_h {
        let cy = (y1 + y2) * 0.5;
        y1 = (cy - min_h * 0.5).max(0.0);
        y2 = (y1 + min_h).min(page_h);
    }

    RectF::new(x1, y1, x2, y2)
}

fn probe_page(page: &poppler::Page) -> Option<RectF> {
    let (pw, ph) = page.size();
    if pw <= 0.0 || ph <= 0.0 {
        return None;
    }
    let scale = (PROBE_W / pw).clamp(0.04, 0.5);
    let w = (pw * scale).ceil().max(1.0) as i32;
    let h = (ph * scale).ceil().max(1.0) as i32;
    let mut surf = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).ok()?;
    {
        let cr = cairo::Context::new(&surf).ok()?;
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.paint().ok()?;
        cr.scale(w as f64 / pw, h as f64 / ph);
        page.render(&cr);
    }
    surf.flush();
    let stride = surf.stride() as usize;
    let data = surf.data().ok()?;
    Some(content_bbox_from_argb(&data, w, h, stride, pw, ph))
}

/// Spawn a cancellable background thread that computes crop boxes for every page,
/// starting from `start_page` so visible pages crop almost immediately.
pub fn start_crop_scan(
    uri: String,
    password: Option<String>,
    start_page: i32,
) -> (Arc<AtomicBool>, async_channel::Receiver<Vec<(i32, RectF)>>) {
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel2 = cancel.clone();
    let (tx, rx) = async_channel::unbounded();
    std::thread::Builder::new()
        .name("crop-scan".into())
        .spawn(move || {
            let Ok(doc) = crate::render::open_doc(&uri, password.as_deref()) else {
                return;
            };
            let n = doc.n_pages();
            if n <= 0 {
                return;
            }
            let start = start_page.clamp(0, n - 1);
            // Visit start_page outward so the current viewport settles first.
            let mut order = Vec::with_capacity(n as usize);
            order.push(start);
            for d in 1..n {
                if start + d < n {
                    order.push(start + d);
                }
                if start - d >= 0 {
                    order.push(start - d);
                }
            }
            let mut batch = Vec::with_capacity(16);
            for (idx, p) in order.into_iter().enumerate() {
                if cancel2.load(Ordering::Relaxed) {
                    return;
                }
                if let Some(page) = doc.page(p)
                    && let Some(rect) = probe_page(&page)
                {
                    batch.push((p, rect));
                }
                // Flush the first few pages right away, then in chunks of 16.
                let flush_now = idx == 3 || batch.len() >= 16;
                if flush_now
                    && !batch.is_empty()
                    && tx.send_blocking(std::mem::take(&mut batch)).is_err()
                {
                    return;
                }
            }
            if !batch.is_empty() {
                let _ = tx.send_blocking(batch);
            }
        })
        .ok();
    (cancel, rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn white_buf(w: usize, h: usize) -> Vec<u8> {
        vec![255u8; w * h * 4]
    }

    fn set_black(buf: &mut [u8], w: usize, x: usize, y: usize) {
        let i = (y * w + x) * 4;
        buf[i] = 0;
        buf[i + 1] = 0;
        buf[i + 2] = 0;
        buf[i + 3] = 255;
    }

    #[test]
    fn blank_page_returns_full_page() {
        let buf = white_buf(60, 80);
        let r = content_bbox_from_argb(&buf, 60, 80, 60 * 4, 600.0, 800.0);
        assert_eq!(r, RectF::new(0.0, 0.0, 600.0, 800.0));
    }

    #[test]
    fn detects_margins_and_adds_padding() {
        let mut buf = white_buf(60, 80);
        for y in 15..65 {
            for x in 10..50 {
                set_black(&mut buf, 60, x, y);
            }
        }
        // 1 px = 10 pt. Ink is x: 100..500, y: 150..650. With PAD_PT=10: 90..510, 140..660.
        let r = content_bbox_from_argb(&buf, 60, 80, 60 * 4, 600.0, 800.0);
        assert!((r.x1 - 90.0).abs() < 1e-6);
        assert!((r.x2 - 510.0).abs() < 1e-6);
        assert!((r.y1 - 140.0).abs() < 1e-6);
        assert!((r.y2 - 660.0).abs() < 1e-6);
    }

    #[test]
    fn sparse_dot_enforces_minimum_fraction() {
        let mut buf = white_buf(60, 80);
        set_black(&mut buf, 60, 30, 40);
        let r = content_bbox_from_argb(&buf, 60, 80, 60 * 4, 600.0, 800.0);
        assert!(r.x2 - r.x1 >= 600.0 * MIN_FRAC - 1e-6);
        assert!(r.y2 - r.y1 >= 800.0 * MIN_FRAC - 1e-6);
    }
}
