//! Persistent state: settings, per-document position, bookmarks, highlights.
//! Stored as JSON in ~/.local/share/pdfv/state.json.

use crate::highlights::HighlightColor;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LayoutMode {
    #[default]
    Continuous,
    TwoPage,
    SinglePage,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    Auto,
    Light,
    Dark,
    Sepia,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Settings {
    pub dark: bool,
    pub theme: Option<Theme>,
    pub layout: LayoutMode,
    pub cover_page: bool,
    pub brightness: f64,
    pub contrast: f64,
    pub voice: String,
    pub rate: i32,
    pub follow: bool,
    pub sidebar: bool,
    pub sidebar_width: i32,
    /// Window size when not maximized.
    pub window: (i32, i32),
    pub maximized: bool,
    /// Read-aloud skips running headers, footers and page numbers.
    pub skip_margins: bool,
    /// `%s` is replaced by the URL-encoded selection.
    pub search_url: String,
    pub highlight_color: HighlightColor,
}

impl Settings {
    /// Selected theme, falling back to the legacy `dark` boolean for older state files.
    pub fn theme_choice(&self) -> Theme {
        self.theme.unwrap_or(if self.dark { Theme::Dark } else { Theme::Auto })
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            dark: false,
            theme: None,
            layout: LayoutMode::Continuous,
            cover_page: true,
            brightness: 0.0,
            contrast: 1.0,
            voice: "en-US-AriaNeural".into(),
            rate: 0,
            follow: true,
            sidebar: false,
            sidebar_width: 260,
            window: (1100, 850),
            maximized: false,
            skip_margins: true,
            search_url: "https://www.google.com/search?q=%s".into(),
            highlight_color: HighlightColor::Yellow,
        }
    }
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Bookmark {
    pub page: i32,
    pub y: f64,
    pub label: String,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Highlight {
    pub page: i32,
    /// [x1, y1, x2, y2] in PDF points, top-left origin.
    pub rects: Vec<[f64; 4]>,
    pub text: String,
    #[serde(default)]
    pub color: HighlightColor,
    #[serde(default)]
    pub note: String,
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct DocState {
    pub page: i32,
    pub frac: f64,
    pub zoom: Option<f64>,
    pub rotation: u16,
    pub crop_margins: bool,
    pub bookmarks: Vec<Bookmark>,
    pub highlights: Vec<Highlight>,
    pub last_opened: u64,
    pub name: String,
    /// Last read-aloud position: (page index, character offset on that page).
    pub tts_pos: Option<(i32, usize)>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Store {
    pub settings: Settings,
    pub docs: HashMap<String, DocState>,
}

fn path() -> PathBuf {
    glib::user_data_dir().join("pdfv").join("state.json")
}

impl Store {
    fn load() -> Self {
        std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// Forget positions of old documents but never ones with user data.
    fn prune_docs(&mut self) {
        if self.docs.len() > 500 {
            let mut v: Vec<(u64, String)> = self
                .docs
                .iter()
                .filter(|(_, d)| d.bookmarks.is_empty() && d.highlights.is_empty())
                .map(|(k, d)| (d.last_opened, k.clone()))
                .collect();
            v.sort();
            for (_, k) in v.into_iter().take(self.docs.len() - 400) {
                self.docs.remove(&k);
            }
        }
    }

    fn save(&mut self) {
        self.prune_docs();
        let p = path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_vec(self) {
            let tmp = p.with_extension("json.tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(tmp, p);
            }
        }
    }
}

thread_local! {
    static STORE: RefCell<Store> = RefCell::new(Store::load());
    static SAVE_PENDING: RefCell<Option<glib::SourceId>> = const { RefCell::new(None) };
}

pub fn with<R>(f: impl FnOnce(&mut Store) -> R) -> R {
    STORE.with(|s| f(&mut s.borrow_mut()))
}

pub fn settings() -> Settings {
    with(|s| s.settings.clone())
}

pub fn doc(key: &str) -> DocState {
    with(|s| s.docs.get(key).cloned().unwrap_or_default())
}

pub fn update_doc(key: &str, f: impl FnOnce(&mut DocState)) {
    with(|s| f(s.docs.entry(key.to_string()).or_default()));
    save_soon();
}

pub fn update_settings(f: impl FnOnce(&mut Settings)) {
    with(|s| f(&mut s.settings));
    save_soon();
}

/// Clear the recent-files list without losing bookmarks, highlights, or zoom.
pub fn clear_recent() {
    with(|s| {
        for d in s.docs.values_mut() {
            d.last_opened = 0;
        }
    });
    save_soon();
}

/// Debounced save (coalesces bursts of changes).
pub fn save_soon() {
    SAVE_PENDING.with(|p| {
        if p.borrow().is_some() {
            return;
        }
        let id = glib::timeout_add_local_once(std::time::Duration::from_millis(1500), || {
            SAVE_PENDING.with(|p| p.borrow_mut().take());
            with(|s| s.save());
        });
        *p.borrow_mut() = Some(id);
    });
}

pub fn save_now() {
    SAVE_PENDING.with(|p| {
        if let Some(id) = p.borrow_mut().take() {
            id.remove();
        }
    });
    with(|s| s.save());
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_or_partial_state_files_still_load() {
        let s: Store = serde_json::from_str(
            r#"{"settings":{"dark":true},"docs":{"a":{"page":4,"highlights":[{"page":0,"rects":[[1,2,3,4]],"text":"hi"}]}}}"#,
        )
        .unwrap();
        assert!(s.settings.dark);
        assert_eq!(s.settings.theme_choice(), Theme::Dark);
        assert_eq!(s.settings.layout, LayoutMode::Continuous);
        assert!(s.settings.cover_page);
        assert_eq!(s.settings.brightness, 0.0);
        assert_eq!(s.settings.contrast, 1.0);
        assert_eq!(s.settings.voice, "en-US-AriaNeural"); // default filled in
        assert!(s.settings.skip_margins);
        assert_eq!(s.settings.window, (1100, 850));
        assert_eq!(s.settings.highlight_color, HighlightColor::Yellow);
        assert_eq!(s.docs["a"].page, 4);
        assert_eq!(s.docs["a"].rotation, 0);
        assert!(!s.docs["a"].crop_margins);
        assert!(s.docs["a"].bookmarks.is_empty());
        assert_eq!(s.docs["a"].highlights.len(), 1);
        assert_eq!(s.docs["a"].highlights[0].color, HighlightColor::Yellow);
        assert_eq!(s.docs["a"].highlights[0].note, "");
    }

    #[test]
    fn roundtrips_view_and_comfort_settings() {
        let mut s = Store::default();
        s.settings.theme = Some(Theme::Sepia);
        s.settings.layout = LayoutMode::TwoPage;
        s.settings.cover_page = false;
        s.settings.brightness = -0.15;
        s.settings.contrast = 1.25;
        let d = s.docs.entry("k".into()).or_default();
        d.rotation = 90;
        d.crop_margins = true;
        let back: Store = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert_eq!(back.settings.theme_choice(), Theme::Sepia);
        assert_eq!(back.settings.layout, LayoutMode::TwoPage);
        assert!(!back.settings.cover_page);
        assert!((back.settings.brightness - (-0.15)).abs() < 1e-9);
        assert!((back.settings.contrast - 1.25).abs() < 1e-9);
        assert_eq!(back.docs["k"].rotation, 90);
        assert!(back.docs["k"].crop_margins);
    }

    #[test]
    fn roundtrips_user_data() {
        let mut s = Store::default();
        s.settings.highlight_color = HighlightColor::Pink;
        let d = s.docs.entry("k".into()).or_default();
        d.bookmarks.push(Bookmark { page: 2, y: 10.5, label: "x".into() });
        d.highlights.push(Highlight {
            page: 1,
            rects: vec![[1.0, 2.0, 3.0, 4.0]],
            text: "t".into(),
            color: HighlightColor::Blue,
            note: "important".into(),
        });
        let back: Store = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert_eq!(back.settings.highlight_color, HighlightColor::Pink);
        assert_eq!(back.docs["k"].bookmarks[0].label, "x");
        assert_eq!(back.docs["k"].highlights[0].rects[0], [1.0, 2.0, 3.0, 4.0]);
        assert_eq!(back.docs["k"].highlights[0].color, HighlightColor::Blue);
        assert_eq!(back.docs["k"].highlights[0].note, "important");
    }

    #[test]
    fn pruning_keeps_documents_with_user_data() {
        let mut s = Store::default();
        for i in 0..600u64 {
            s.docs.insert(format!("d{i}"), DocState { last_opened: i, ..Default::default() });
        }
        s.docs.get_mut("d0").unwrap().bookmarks.push(Bookmark { page: 0, y: 0.0, label: String::new() });
        s.prune_docs();
        assert!(s.docs.len() <= 401);
        assert!(s.docs.contains_key("d0"), "bookmarked doc must survive");
        assert!(s.docs.contains_key("d599"), "recent doc must survive");
        assert!(!s.docs.contains_key("d1"), "oldest plain doc is dropped");
    }
}
