# pdfv — a small, fast PDF viewer for Linux

GTK4 + Poppler, written in Rust. Single ~2 MB binary.

## Features
- **Smooth scrolling**: mouse wheel is animated; touchpads get native kinetic scrolling. Pages are
  rendered on background threads into GPU textures, and only pages near the visible ones are kept, within a fixed memory budget.
- **Zoom**: Ctrl+wheel, pinch, Ctrl +/-, Ctrl+0 (fit width), Ctrl+Alt+0 (100%). Zoom stays anchored at the pointer.
  While you zoom, existing textures are scaled, then re-rendered sharp once you stop.
- **Tabs & recent files**: open several PDFs in one window (`Ctrl+T` new tab, `Ctrl+O` open in new tab,
  `Ctrl+W` close tab, `Ctrl+Tab` / `Ctrl+Shift+Tab` switch, `Ctrl+1..9` jump, middle-click closes).
  **Duplicate Tab** (`Ctrl+Shift+K`), or opening the same file again, shows one PDF in several tabs: each copy
  has its own page, zoom, selection and search, while bookmarks and highlights are shared.
  Tabs can be reordered by dragging. Background tabs release their render caches and worker threads to keep memory low. Recent documents
  (up to 20, with Clear) appear on the empty-window screen and in the menu.
- **Split view**: read two or three tabs side by side. `Ctrl+\` puts the same document next to itself; the split
  button in the header adds another open tab or a file; or drag a tab onto the left or right half of the page
  (the tab on screen then shares the window with the tab used before it, or with a copy of itself).
  - Drag the dividers to resize (double-click for equal widths); drag a pane header to rearrange.
  - Split tabs are joined in the tab bar. Click a pane or press `F6` / `Shift+F6` to focus it: the toolbar,
    sidebar, find bar and shortcuts act on the focused pane, the wheel on the one under the pointer.
    A selection in an unfocused pane turns grey.
  - Read-aloud keeps going while you work in another pane.
- **Page layouts & navigation**:
  - Continuous single column, **two-page book spread** (with optional "cover page alone"), and **single-page**
    mode — selectable from the View & Comfort popover or main menu and remembered;
  - **Rotate pages** 90° clockwise/counterclockwise (`Ctrl+R` / `Ctrl+Shift+R`), remembered per document;
  - **Back / forward jump history** (`Alt+Left` / `Alt+Right` and header buttons) for links, contents,
    bookmarks, highlights, thumbnails, search hits and page jumps (not ordinary scrolling).
- **Sidebar** (F9): table of contents (with the section you are reading marked), bookmarks, highlights, lazy **page thumbnail strip**, and clickable
  **Search Results**.
- **Find** (Ctrl+F): runs on a background thread starting at the current page, with case, whole-word,
  and **regular expression** (`.*`) options, Enter / Shift+Enter to move between matches, and a clickable
  Search Results list in the sidebar with page numbers and context snippets.
- **Select text** with the mouse (double-click for a word, triple-click for a line); Ctrl+C copies, **Ctrl+H highlights** (in Yellow, Green, Blue, Pink, or Orange —
  pick the color from the sidebar or context menu, change colors and attach notes to existing highlights),
  Ctrl+E **searches the web**, Ctrl+F5 **reads the selection aloud**. Right-click for the context menu.
  Links in the PDF are clickable and show where they lead when you point at them.
- **Standard PDF highlight annotations**: existing highlight annotations (with their colors and notes) are read
  from opened PDFs into the sidebar without duplicating ones `pdfv` created, and **Save Copy with Highlights…**
  (Ctrl+Shift+S) writes a copy containing your highlights as standard PDF annotations visible in other viewers
  (Evince, Okular, Acrobat) without overwriting the original file.
- **Bookmarks** (Ctrl+D). Bookmarks, highlights, last position, rotation, crop and zoom are remembered per
  document in `~/.local/share/pdfv/state.json`, along with the window size and sidebar width.
- **Reading comfort**:
  - **Themes** (`Ctrl+I` cycles Light / Sepia / Dark, or choose **Auto (System)** / Light / Sepia / Dark from
    the menu or popover). Dark mode inverts with hue rotation so images and colored links keep their colors;
    Auto follows the system color-scheme preference via the XDG Desktop Portal;
  - **Brightness & contrast** sliders in the View & Comfort popover, applied at draw time via a GPU color
    matrix with no page re-rendering;
  - **Auto-crop blank margins** (`Ctrl+Shift+M`), detected off the UI thread and remembered per document.
- **Read aloud** (F5 = play/pause, Shift+F5 = stop, Ctrl+F5 = read selection only) with Microsoft Edge neural voices. A failed Edge request is retried (5 attempts); if Edge stays unreachable, reading pauses at that sentence and play retries it — the voice never changes behind your back. An offline voice (`piper` if a model is found under `~/.local/share/piper` or `PDFV_PIPER_MODEL`, else `espeak-ng` / `espeak`) is used only when `edge-tts` is not installed at all:
  - text is cleaned (hyphenation, line breaks) and split at sentence, paragraph and heading boundaries
    (detected from the page layout); the first chunk is short so speech starts quickly;
  - upcoming chunks are synthesized in parallel while the current one plays;
  - **gapless playback**: clips are decoded in-process (MP3 and WAV), Edge's built-in silence padding (~0.2 s before and
    ~0.9 s after every clip) is trimmed, and the clips are queued back-to-back into **one continuously open
    audio stream** with natural pauses (~0.15 s between sentences, ~0.33 s after paragraphs). There's no
    per-sentence player start-up, which matters most on Bluetooth headsets;
  - audio is cached on disk under a **CRC32** key of engine + voice + speed + text, so replaying or going back is instant;
  - the word being spoken is highlighted inside a lightly shaded sentence (word timing from Edge via a small Python helper using the installed `edge_tts` package; falls back to sentence timing with an old edge-tts, or timing synthesized from sentence length offline); **Follow** (Ctrl+Shift+L)
    turns auto-scroll to the spoken text on or off;
  - the last spoken position is remembered per document and offered via **Resume** in the read-aloud bar;
  - voice and speed can be changed from the read-aloud bar (speaker button in the header).
- **Google Drive and other network files**: files on gvfs (GNOME Online Accounts → Google Drive),
  rclone/FUSE, NFS or SMB are streamed into a local cache in 4 MiB sequential reads on a background thread,
  with a progress bar and Cancel. The UI never blocks. Poppler then reads the local copy, so scrolling never
  waits on the network. Reopening an unchanged file is instant (cache key = URI + size + mtime; the cache
  is capped at 2 GiB in `~/.cache/pdfv/docs`).

## Download
Prebuilt packages for x86_64 Linux are on the [Releases](https://github.com/usman619/pdf_viewer_rs/releases) page:

| Package | For | Install |
|---|---|---|
| `pdfv_<version>_amd64.deb` | Ubuntu 23.10+ / Debian 13+ (needs GTK ≥ 4.12) | `sudo apt install ./pdfv_<version>_amd64.deb` |
| `pdfv-<version>-x86_64.AppImage` | most distros with glibc ≥ 2.38 (bundles GTK 4 and Poppler) | `chmod +x pdfv-*.AppImage && ./pdfv-*.AppImage` |
| `pdfv-<version>-x86_64.tar.gz` | plain binary, desktop file and icon | unpack and run `./pdfv` |

Read-aloud needs Microsoft's Edge TTS client on the system in every case: `pipx install edge-tts`
(or `pip install edge-tts`). Installing a package does not make pdfv the default PDF app.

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
PDFV_TRACK_PDF=file.pdf cargo test --release track_probe -- --ignored --nocapture  # read-aloud tracking probe (network)
PDFV_TRACK_PDF=file.pdf cargo test --release gap_probe -- --ignored --nocapture    # print the speakable chunks of a PDF
cargo clippy --release --all-targets # should report no warnings
scripts/stress.sh file.pdf 25        # X11 only: launch + synthetic scroll/zoom, fails on any crash (needs xdotool)
PDFV_DEBUG=1 pdfv file.pdf           # frame-time, zoom and read-aloud diagnostics on stderr
```

Source layout (`src/`):
- `main.rs` – application entry.
- `window/` – main window: `mod.rs` (widgets, actions), `tabs.rs` (multi-tab state & bar), `split.rs` (which tabs share the
  window, tested), `splitview.rs` (pane container), `panes.rs` (split commands, tab dragging and menus), `recent.rs`
  (recent documents list & menu), `open.rs` (loading, passwords), `sidebar.rs` (contents / bookmarks /
  highlights, context menu), `highlights.rs` (color pickers, notes, save-copy), `thumbs.rs` (lazy page
  thumbnail strip), `comfort.rs` (layout & reading comfort popover), `theme.rs` (XDG portal auto theme),
  `search.rs` (find), `results.rs` (regex matching & virtualised sidebar results list).
- `view/` – the document canvas: `layout.rs` (pure page-layout math, tested), `motion.rs` (scroll and zoom
  animation), `draw.rs`, `input.rs` (pointer, touch, keyboard), `color.rs` (theme & brightness/contrast
  matrix, tested), `jumps.rs` (back/forward jump history, tested), `crop.rs` (auto-crop margin detection, tested).
- `tts/` – read-aloud: `mod.rs` (playback engine), `text.rs` (chunking, header/footer detection, tested),
  `edge.rs` (edge-tts CLI, CRC32 audio cache, subtitle timing), `offline.rs` (piper / espeak-ng fallback
  & approximate cue synthesis); `audio.rs` is the gapless audio output (MP3 + WAV decoding).
- `loader.rs` (network → local cache), `cache.rs` (shared LRU pruning), `highlights.rs` (highlight colors,
  coordinate math, deduplication), `store.rs` (settings, bookmarks, highlights), `pdf.rs` / `render.rs`
  (poppler helpers and the render pool shared by pages and thumbnails), `debug.rs` (`PDFV_DEBUG` logging).

Release packages (`.deb`, `.AppImage`, `.tar.gz` and checksums in `dist/`) are built with
`scripts/package.sh`; it downloads `linuxdeploy` and its GTK plugin on first use.

## License
pdfv is free software, licensed under the [GNU General Public License v3.0 or later](LICENSE)
(GPL-3.0-or-later). It links against Poppler, which is GPL-licensed as well.
