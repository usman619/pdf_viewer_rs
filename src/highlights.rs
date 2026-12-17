//! Highlight colors, coordinate math, deduplication, and export naming.

use crate::pdf::{PdfHighlight, RectF};
use crate::store::Highlight;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum HighlightColor {
    #[default]
    Yellow,
    Green,
    Blue,
    Pink,
    Orange,
}

impl HighlightColor {
    pub const ALL: [Self; 5] = [Self::Yellow, Self::Green, Self::Blue, Self::Pink, Self::Orange];

    pub fn id(self) -> &'static str {
        match self {
            Self::Yellow => "yellow",
            Self::Green => "green",
            Self::Blue => "blue",
            Self::Pink => "pink",
            Self::Orange => "orange",
        }
    }

    pub fn from_id(s: &str) -> Option<Self> {
        match s {
            "yellow" => Some(Self::Yellow),
            "green" => Some(Self::Green),
            "blue" => Some(Self::Blue),
            "pink" => Some(Self::Pink),
            "orange" => Some(Self::Orange),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Yellow => "Yellow",
            Self::Green => "Green",
            Self::Blue => "Blue",
            Self::Pink => "Pink",
            Self::Orange => "Orange",
        }
    }

    pub fn css_class(self) -> &'static str {
        match self {
            Self::Yellow => "hl-yellow",
            Self::Green => "hl-green",
            Self::Blue => "hl-blue",
            Self::Pink => "hl-pink",
            Self::Orange => "hl-orange",
        }
    }

    /// Overlay RGBA for `PdfView` drawing, tuned for both light and dark modes.
    pub fn rgba(self, dark: bool) -> (f32, f32, f32, f32) {
        if dark {
            match self {
                Self::Yellow => (1.0, 0.85, 0.15, 0.28),
                Self::Green => (0.30, 0.88, 0.45, 0.28),
                Self::Blue => (0.35, 0.70, 1.0, 0.30),
                Self::Pink => (1.0, 0.45, 0.75, 0.30),
                Self::Orange => (1.0, 0.60, 0.20, 0.30),
            }
        } else {
            match self {
                Self::Yellow => (1.0, 0.85, 0.0, 0.40),
                Self::Green => (0.35, 0.88, 0.40, 0.35),
                Self::Blue => (0.30, 0.68, 1.0, 0.35),
                Self::Pink => (1.0, 0.42, 0.72, 0.35),
                Self::Orange => (1.0, 0.58, 0.15, 0.38),
            }
        }
    }

    /// 16-bit RGB channels for `PopplerColor` (used in PDF highlight annotations).
    pub fn to_rgb16(self) -> (u16, u16, u16) {
        let (r, g, b) = self.pdf_rgb_f64();
        (
            (r * 65535.0).round() as u16,
            (g * 65535.0).round() as u16,
            (b * 65535.0).round() as u16,
        )
    }

    fn pdf_rgb_f64(self) -> (f64, f64, f64) {
        match self {
            Self::Yellow => (1.0, 0.90, 0.20),
            Self::Green => (0.45, 0.92, 0.48),
            Self::Blue => (0.45, 0.76, 1.0),
            Self::Pink => (1.0, 0.55, 0.78),
            Self::Orange => (1.0, 0.66, 0.25),
        }
    }

    /// Map an arbitrary 16-bit RGB color from a PDF annotation to the closest palette color.
    pub fn from_rgb16(r: u16, g: u16, b: u16) -> Self {
        let (rf, gf, bf) = (r as f64 / 65535.0, g as f64 / 65535.0, b as f64 / 65535.0);
        Self::ALL
            .into_iter()
            .min_by(|a, b_col| {
                let (ar, ag, ab) = a.pdf_rgb_f64();
                let (br, bg, bb) = b_col.pdf_rgb_f64();
                let da = (rf - ar).powi(2) + (gf - ag).powi(2) + (bf - ab).powi(2);
                let db = (rf - br).powi(2) + (gf - bg).powi(2) + (bf - bb).powi(2);
                da.total_cmp(&db)
            })
            .unwrap_or(Self::Yellow)
    }
}

/// Highlight item passed to `PdfView` for rendering and hit-testing.
#[derive(Clone, Debug)]
pub struct ViewHighlight {
    pub page: i32,
    pub rects: Vec<RectF>,
    pub color: HighlightColor,
    /// False when the highlight is already embedded in the PDF (Poppler paints it).
    pub draw_overlay: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HighlightSource {
    Store(usize),
    Embedded,
}

/// Unified highlight entry shown in the sidebar and indexed by `PdfView::highlight_at`.
#[derive(Clone, Debug)]
pub struct HighlightEntry {
    pub source: HighlightSource,
    pub page: i32,
    pub rects: Vec<RectF>,
    pub text: String,
    pub color: HighlightColor,
    pub note: String,
}

impl HighlightEntry {
    pub fn to_view(&self) -> ViewHighlight {
        ViewHighlight {
            page: self.page,
            rects: self.rects.clone(),
            color: self.color,
            draw_overlay: matches!(self.source, HighlightSource::Store(_)),
        }
    }
}

/// Convert a top-left `RectF` into PDF bottom-left `(x1, y1, x2, y2)` coordinates.
pub fn rect_to_pdf_bottom_left(r: RectF, page_h: f64) -> (f64, f64, f64, f64) {
    (r.x1, page_h - r.y2, r.x2, page_h - r.y1)
}

/// Convert a top-left `RectF` into 4 PDF bottom-left quadrilateral vertices
/// ordered `(top-left, top-right, bottom-left, bottom-right)` as expected by Poppler/PDF QuadPoints.
pub fn rect_to_quad_points(r: RectF, page_h: f64) -> [(f64, f64); 4] {
    let (x1, y_bot, x2, y_top) = rect_to_pdf_bottom_left(r, page_h);
    [(x1, y_top), (x2, y_top), (x1, y_bot), (x2, y_bot)]
}

/// Convert 4 PDF bottom-left quadrilateral vertices into a top-left `RectF`.
pub fn quad_to_rect_top_left(pts: [(f64, f64); 4], page_h: f64) -> RectF {
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for (x, y) in pts {
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    RectF::new(min_x, page_h - max_y, max_x, page_h - min_y)
}

/// Bounding box of a slice of `[x1, y1, x2, y2]` rectangles.
fn bounds(rects: &[[f64; 4]]) -> Option<[f64; 4]> {
    let mut iter = rects.iter();
    let mut b = *iter.next()?;
    for r in iter {
        b[0] = b[0].min(r[0]);
        b[1] = b[1].min(r[1]);
        b[2] = b[2].max(r[2]);
        b[3] = b[3].max(r[3]);
    }
    Some(b)
}

/// True when two highlight rect lists represent the same highlight on a page.
pub fn rects_match(a: &[[f64; 4]], b: &[[f64; 4]]) -> bool {
    let (Some(ba), Some(bb)) = (bounds(a), bounds(b)) else {
        return false;
    };
    const TOL: f64 = 3.0;
    (ba[0] - bb[0]).abs() <= TOL
        && (ba[1] - bb[1]).abs() <= TOL
        && (ba[2] - bb[2]).abs() <= TOL
        && (ba[3] - bb[3]).abs() <= TOL
}

/// True when `(page, rects)` matches any existing highlight in `existing`.
pub fn is_duplicate_highlight(page: i32, rects: &[[f64; 4]], existing: &[(i32, Vec<[f64; 4]>)]) -> bool {
    existing.iter().any(|(p, rs)| *p == page && rects_match(rects, rs))
}

/// Merge `store` highlights with embedded PDF highlights without duplicating overlapping ones.
/// Embedded highlights that match a `store` highlight are omitted so the user's editable entry wins.
pub fn merge_highlights(store_hls: &[Highlight], pdf_hls: &[PdfHighlight]) -> Vec<HighlightEntry> {
    let mut entries = Vec::with_capacity(store_hls.len() + pdf_hls.len());
    let mut store_rects: Vec<(i32, Vec<[f64; 4]>)> = Vec::with_capacity(store_hls.len());

    for (i, h) in store_hls.iter().enumerate() {
        store_rects.push((h.page, h.rects.clone()));
        entries.push(HighlightEntry {
            source: HighlightSource::Store(i),
            page: h.page,
            rects: h.rects.iter().map(|r| RectF::new(r[0], r[1], r[2], r[3])).collect(),
            text: h.text.clone(),
            color: h.color,
            note: h.note.clone(),
        });
    }

    for ph in pdf_hls {
        let raw: Vec<[f64; 4]> = ph.rects.iter().map(|r| [r.x1, r.y1, r.x2, r.y2]).collect();
        if !is_duplicate_highlight(ph.page, &raw, &store_rects) {
            entries.push(HighlightEntry {
                source: HighlightSource::Embedded,
                page: ph.page,
                rects: ph.rects.clone(),
                text: ph.text.clone(),
                color: ph.color,
                note: ph.note.clone(),
            });
        }
    }

    entries.sort_by(|a, b| {
        let ya = a.rects.first().map(|r| r.y1).unwrap_or(0.0);
        let yb = b.rects.first().map(|r| r.y1).unwrap_or(0.0);
        (a.page, ya).partial_cmp(&(b.page, yb)).unwrap_or(std::cmp::Ordering::Equal)
    });
    entries
}

/// Default filename for "Save Copy with Highlights…": `<name>-highlighted.pdf`.
pub fn suggested_export_name(display_name: &str) -> String {
    let trimmed = display_name.trim();
    let stem = trimmed
        .strip_suffix(".pdf")
        .or_else(|| trimmed.strip_suffix(".PDF"))
        .unwrap_or(trimmed);
    let stem = if stem.is_empty() { "document" } else { stem };
    format!("{stem}-highlighted.pdf")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_roundtrips_rgb16() {
        for c in HighlightColor::ALL {
            let (r, g, b) = c.to_rgb16();
            assert_eq!(HighlightColor::from_rgb16(r, g, b), c);
        }
        // Standard bright yellow from other viewers (e.g. #FFFF00) maps to Yellow.
        assert_eq!(HighlightColor::from_rgb16(65535, 65535, 0), HighlightColor::Yellow);
        // Pure green maps to Green.
        assert_eq!(HighlightColor::from_rgb16(0, 65535, 0), HighlightColor::Green);
        // Sky blue maps to Blue.
        assert_eq!(HighlightColor::from_rgb16(10000, 40000, 65535), HighlightColor::Blue);
    }

    #[test]
    fn quad_conversion_roundtrips() {
        let page_h = 792.0;
        let orig = RectF::new(72.0, 100.0, 300.0, 114.0);
        let quads = rect_to_quad_points(orig, page_h);
        // Top-left vertex should have y = page_h - 100.0 = 692.0, bottom-left y = 678.0.
        assert_eq!(quads[0], (72.0, 692.0));
        assert_eq!(quads[1], (300.0, 692.0));
        assert_eq!(quads[2], (72.0, 678.0));
        assert_eq!(quads[3], (300.0, 678.0));
        let back = quad_to_rect_top_left(quads, page_h);
        assert!((back.x1 - orig.x1).abs() < 1e-9);
        assert!((back.y1 - orig.y1).abs() < 1e-9);
        assert!((back.x2 - orig.x2).abs() < 1e-9);
        assert!((back.y2 - orig.y2).abs() < 1e-9);
    }

    #[test]
    fn deduplicates_overlapping_highlights() {
        let store = vec![Highlight {
            page: 0,
            rects: vec![[72.0, 100.0, 300.0, 114.0]],
            text: "Hello".into(),
            color: HighlightColor::Green,
            note: "my note".into(),
        }];
        let pdf = vec![
            PdfHighlight {
                page: 0,
                rects: vec![RectF::new(72.5, 100.2, 299.8, 114.1)],
                text: "Hello".into(),
                color: HighlightColor::Green,
                note: "my note".into(),
            },
            PdfHighlight {
                page: 0,
                rects: vec![RectF::new(72.0, 200.0, 250.0, 214.0)],
                text: "Other".into(),
                color: HighlightColor::Pink,
                note: String::new(),
            },
        ];
        let merged = merge_highlights(&store, &pdf);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].source, HighlightSource::Store(0));
        assert_eq!(merged[0].color, HighlightColor::Green);
        assert_eq!(merged[1].source, HighlightSource::Embedded);
        assert_eq!(merged[1].color, HighlightColor::Pink);
    }

    #[test]
    fn suggested_export_name_strips_extension() {
        assert_eq!(suggested_export_name("paper.pdf"), "paper-highlighted.pdf");
        assert_eq!(suggested_export_name("PAPER.PDF"), "PAPER-highlighted.pdf");
        assert_eq!(suggested_export_name("My Article"), "My Article-highlighted.pdf");
        assert_eq!(suggested_export_name(""), "document-highlighted.pdf");
    }
}
