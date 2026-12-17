# pdfv — a small, fast PDF viewer for Linux

GTK4 + Poppler, written in Rust. Single ~1 MB binary.

## Features
- **Smooth scrolling**: mouse wheel is animated; touchpads get native kinetic scrolling. Pages are
  rendered on background threads into GPU textures, and only visible pages (±1) are kept.
- **Zoom**: Ctrl+wheel, pinch, Ctrl +/-, Ctrl+0 (fit width), Ctrl+1 (100%). Zoom stays anchored at the pointer.
  While you zoom, existing textures are scaled, then re-rendered sharp once you stop.
- **Page layouts & navigation**:
  - Continuous single column, **two-page book spread** (with optional "cover page alone"), and **single-page**
    mode — selectable from the View & Comfort popover or main menu and remembered;
  - **Rotate pages** 90° clockwise/counterclockwise (`Ctrl+R` / `Ctrl+Shift+R`), remembered per document;
  - **Back / forward jump history** (`Alt+Left` / `Alt+Right` and header buttons) for links, contents,
    bookmarks, highlights, thumbnails, search hits and page jumps (not ordinary scrolling).
- **Sidebar** (F9): table of contents, bookmarks, highlights, and a lazy **page thumbnail strip**.
- **Find** (Ctrl+F): runs on a background thread starting at the current page, with case and whole-word
  options and Enter / Shift+Enter to move between matches.
- **Select text** with the mouse; Ctrl+C copies, **Ctrl+H highlights**, Ctrl+E **searches the web**.
  Right-click for the context menu. Links in the PDF are clickable.
- **Bookmarks** (Ctrl+D). Bookmarks, highlights, last position and zoom are remembered per document
  in `~/.local/share/pdfv/state.json`.
- **Reading comfort**:
  - **Themes** (`Ctrl+I` cycles Light / Sepia / Dark, or choose **Auto (System)** / Light / Sepia / Dark from
    the menu or popover). Dark mode inverts with hue rotation so images and colored links keep their colors;
    Auto follows the system color-scheme preference via the XDG Desktop Portal;
  - **Brightness & contrast** sliders in the View & Comfort popover, applied at draw time via a GPU color
    matrix with no page re-rendering;
  - **Auto-crop blank margins** (`Ctrl+Shift+M`), detected off the UI thread and remembered per document.
- **Read aloud** (F5 = play/pause, Shift+F5 = stop) with Microsoft Edge neural voices:
  - text is cleaned (hyphenation, line breaks) and split at sentence, paragraph and heading boundaries
    (detected from the page layout); the first chunk is short so speech starts quickly;
  - upcoming chunks are synthesized in parallel while the current one plays;
  - **gapless playback**: clips are decoded in-process, Edge's built-in silence padding (~0.2 s before and
    ~0.9 s after every clip) is trimmed, and the clips are queued back-to-back into **one continuously open
    audio stream** with natural pauses (~0.15 s between sentences, ~0.33 s after paragraphs). There's no
    per-sentence player start-up, which matters most on Bluetooth headsets;
  - audio is cached on disk under a **CRC32** key of voice + speed + text, so replaying or going back is instant;
  - the sentence being spoken is highlighted (timing from Edge subtitles); **Follow** (Ctrl+Shift+L)
    turns auto-scroll to the spoken text on or off;
  - voice and speed can be changed from the read-aloud bar (speaker button in the header).
- **Google Drive and other network files**: files on gvfs (GNOME Online Accounts → Google Drive),
  rclone/FUSE, NFS or SMB are streamed into a local cache in 4 MiB sequential reads on a background thread,
  with a progress bar and Cancel. The UI never blocks. Poppler then reads the local copy, so scrolling never
  waits on the network. Reopening an unchanged file is instant (cache key = URI + size + mtime; the cache
  is capped at 2 GiB in `~/.cache/pdfv/docs`).

## Build
```sh
sudo apt install libgtk-4-dev libpoppler-glib-dev libasound2-dev   # Ubuntu/Debian
pip install edge-tts                                # for read-aloud
cargo build --release
./target/release/pdfv file.pdf
```

## Install (optional: "Open with" in Files, including Google Drive)
```sh
install -Dm755 target/release/pdfv ~/.local/bin/pdfv
install -Dm644 pdfv.desktop ~/.local/share/applications/pdfv.desktop
xdg-mime default pdfv.desktop application/pdf   # make it the default PDF app
```

`edge-tts` is looked up in `$PATH`, then `~/anaconda3/bin`, `~/miniconda3/bin` and `~/.local/bin`.
You can override this with `PDFV_EDGE_TTS=/path/to/edge-tts`. The web search engine is set by
`settings.search_url` in the state file.

## Development
```sh
cargo test --release                 # unit tests (text chunking, header/footer detection, layout, store, caches)
cargo clippy --release --all-targets # should report no warnings
scripts/stress.sh file.pdf 25        # X11 only: launch + synthetic scroll/zoom, fails on any crash (needs xdotool)
PDFV_DEBUG=1 pdfv file.pdf           # frame-time, zoom and read-aloud diagnostics on stderr
```

Source layout (`src/`):
- `main.rs` – application entry.
- `window/` – main window: `mod.rs` (widgets, actions), `open.rs` (loading, passwords), `sidebar.rs`
  (contents / bookmarks / highlights, context menu), `thumbs.rs` (lazy page thumbnail strip),
  `comfort.rs` (layout & reading comfort popover), `theme.rs` (XDG portal auto theme), `search.rs` (find).
- `view/` – the document canvas: `layout.rs` (pure page-layout math, tested), `motion.rs` (scroll and zoom
  animation), `draw.rs`, `input.rs` (pointer, touch, keyboard), `color.rs` (theme & brightness/contrast
  matrix, tested), `jumps.rs` (back/forward jump history, tested), `crop.rs` (auto-crop margin detection, tested).
- `tts/` – read-aloud: `mod.rs` (playback engine), `text.rs` (chunking, header/footer detection, tested),
  `edge.rs` (edge-tts CLI, CRC32 audio cache, subtitle timing); `audio.rs` is the gapless audio output.
- `loader.rs` (network → local cache), `cache.rs` (shared LRU pruning), `store.rs` (settings, bookmarks,
  highlights), `pdf.rs` / `render.rs` (poppler helpers and render pool).
