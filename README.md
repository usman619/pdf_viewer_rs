<div align="center">

<img src="pdfv.svg" width="112" alt="pdfv icon">

# pdfv

**A fast, lightweight PDF viewer for Linux that can also read to you.**

Split view, dark mode, highlights and natural read-aloud voices, in a single 2 MB binary.<br>
Written in Rust with GTK 4 and Poppler.

[![Release](https://img.shields.io/github/v/release/usman619/pdf_viewer_rs?color=5b4fe0)](https://github.com/usman619/pdf_viewer_rs/releases/latest)
[![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-blue)](LICENSE)
![Platform: Linux](https://img.shields.io/badge/platform-Linux-informational)
![Rust 2024](https://img.shields.io/badge/Rust-2024_edition-orange?logo=rust)

[Features](#features) · [Install](#installation) · [Shortcuts](#keyboard-shortcuts) · [Configuration](#configuration) · [Development](#development)

<img src="docs/screenshots/overview.webp" alt="pdfv in dark mode, with three tabs open, the table of contents in the sidebar and highlighted text on the page">

</div>

## Features

### Split view

Read two or three documents side by side, or two pages of the same one. Drag the divider to resize the
panes, and drag a pane's header to move it. The toolbar, sidebar, search and shortcuts follow the pane you
are working in.

<img src="docs/screenshots/split-view.webp" alt="Two PDFs side by side in split view, with their tabs joined in the tab bar">

To start one, do any of these:

- press <kbd>Ctrl</kbd>+<kbd>\\</kbd> to put the current document next to itself;
- pick another tab or file from the split button in the toolbar;
- right-click a tab;
- drag a tab onto the left or right half of the page.

### Read aloud

Press <kbd>F5</kbd> and pdfv reads from where you are, using Microsoft Edge's neural voices. The spoken word is
highlighted inside its sentence and the page follows along. Headers, footers and page numbers are skipped, and
pdfv remembers where you stopped. You can also read only the selected text.

<img src="docs/screenshots/read-aloud.webp" alt="Read-aloud highlighting the spoken word inside the current sentence, with playback controls below the page">

### Highlights, notes and bookmarks

Highlight in five colours and attach notes. Highlights already in a PDF show up too, and
**Save Copy with Highlights** writes yours as standard annotations that Evince, Okular and Acrobat can display.
Your original file is never changed.

<img src="docs/screenshots/highlights.webp" alt="Sidebar listing highlights in five colours with notes, next to the highlighted page">

### Search

Search the whole document with match-case, whole-word and regular-expression options. Every match is listed in the
sidebar with its page number and surrounding text. The window stays responsive even in a 2,000-page document.

<img src="docs/screenshots/search.webp" alt="Searching for a word, with all matches listed in the sidebar and marked on the page">

### Reading comfort

<table>
<tr>
<td width="50%"><img src="docs/screenshots/reading-comfort.webp" alt="Popover with page layout, theme, brightness and contrast settings"></td>
<td width="50%"><img src="docs/screenshots/book-layout.webp" alt="Two-page book layout with page thumbnails in the sidebar"></td>
</tr>
<tr>
<td valign="top"><b>Themes.</b> Light, sepia, dark, or matching your system. Dark mode keeps the hues of pictures and coloured text. Brightness and contrast are adjustable.</td>
<td valign="top"><b>Layouts.</b> Continuous scrolling, two-page book spread or single page, with rotation and automatic cropping of blank margins.</td>
</tr>
</table>

### And also

- **Smooth scrolling and zooming.** Zoom stays anchored at the pointer with the wheel, touchpad or a pinch.
- **Tabs.** Reorder them by dragging, or open the same PDF several times. Each copy has its own page, zoom and
  search, while bookmarks and highlights are shared.
- **Navigation.** Table of contents with the current section marked, page thumbnails, clickable links, and
  back/forward history for jumps.
- **Picks up where you left off.** Page, zoom, rotation, bookmarks and highlights are remembered for each document.
- **Network files.** PDFs on Google Drive (through GNOME Online Accounts), SMB, NFS or rclone are copied to a local
  cache in the background, so a slow connection doesn't freeze the window.
- **Password-protected PDFs** and a list of recent documents.

## Installation

Download a package for 64-bit x86 from the [latest release](https://github.com/usman619/pdf_viewer_rs/releases/latest):

| Package | Works on | How to run it |
|---|---|---|
| `pdfv_<version>_amd64.deb` | Ubuntu 23.10+, Debian 13+ | `sudo apt install ./pdfv_<version>_amd64.deb` |
| `pdfv-<version>-x86_64.AppImage` | most distributions with glibc 2.38+ (GTK 4 and Poppler included) | `chmod +x pdfv-*.AppImage && ./pdfv-*.AppImage` |
| `pdfv-<version>-x86_64.tar.gz` | systems with GTK 4.12+ and Poppler 23.08+ | unpack, then run `./pdfv` |

Installing pdfv does not make it your default PDF app.

### Setting up read-aloud

Read-aloud needs the `edge-tts` command, whichever package you choose:

```sh
pipx install edge-tts        # or: pip install edge-tts
```

> [!NOTE]
> The neural voices are an online service: the text being read is sent to Microsoft to be turned into speech.
> Nothing is sent unless you start read-aloud. If `edge-tts` is not installed, pdfv uses an offline voice instead
> ([Piper](https://github.com/rhasspy/piper) or eSpeak NG, if you have one of them).

### Building from source

You need Rust 1.92 or newer, GTK 4.12+ and Poppler 23.08+.

```sh
sudo apt install libgtk-4-dev libpoppler-glib-dev libasound2-dev   # Ubuntu / Debian
git clone https://github.com/usman619/pdf_viewer_rs.git
cd pdf_viewer_rs
cargo build --release
./target/release/pdfv file.pdf
```

To add it to your applications menu and the "Open With" list:

```sh
install -Dm755 target/release/pdfv ~/.local/bin/pdfv
install -Dm644 pdfv.svg ~/.local/share/icons/hicolor/scalable/apps/pdfv.svg
mkdir -p ~/.local/share/applications
sed "s|^Exec=.*|Exec=$HOME/.local/bin/pdfv %U|" pdfv.desktop > ~/.local/share/applications/pdfv.desktop
```

If you want pdfv to be the default PDF app, also run `xdg-mime default pdfv.desktop application/pdf`.

## Keyboard shortcuts

Press <kbd>Ctrl</kbd>+<kbd>?</kbd> in the app to see this list.

| Reading | |
|---|---|
| `Space`, `Page Up` / `Page Down`, arrows, `J` / `K` | Scroll |
| `Ctrl`+wheel, pinch, `Ctrl`+`+` / `Ctrl`+`-` | Zoom |
| `Ctrl`+`0` / `Ctrl`+`Alt`+`0` | Fit width / actual size |
| `Ctrl`+`L` | Go to page |
| `Alt`+`Left` / `Alt`+`Right` | Back / forward |
| `F9` / `F11` | Sidebar / fullscreen |
| `Ctrl`+`I` | Switch between light, sepia and dark |
| `Ctrl`+`R` / `Ctrl`+`Shift`+`R` | Rotate clockwise / counterclockwise |
| `Ctrl`+`Shift`+`M` | Crop blank margins |

| Tabs and split view | |
|---|---|
| `Ctrl`+`O` | Open a document |
| `Ctrl`+`T` / `Ctrl`+`W` | New tab / close tab |
| `Ctrl`+`Tab` / `Ctrl`+`Shift`+`Tab` | Next / previous tab |
| `Ctrl`+`1` … `Ctrl`+`9` | Go to tab 1–9 |
| `Ctrl`+`Shift`+`K` | Duplicate tab |
| `Ctrl`+`\` | Show the document side by side |
| `F6` / `Shift`+`F6` | Next / previous pane |

| Search, highlights and read-aloud | |
|---|---|
| `Ctrl`+`F` or `/` | Find |
| `Enter` / `Shift`+`Enter`, or `F3` / `Shift`+`F3` | Next / previous match |
| Double-click / triple-click | Select a word / a line |
| `Ctrl`+`C` / `Ctrl`+`H` | Copy / highlight the selection |
| `Ctrl`+`E` | Search the web for the selection |
| `Ctrl`+`D` | Bookmark this spot |
| `Ctrl`+`Shift`+`S` | Save a copy with highlights |
| `F5` / `Shift`+`F5` | Read aloud: play or pause / stop |
| `Ctrl`+`F5` | Read only the selection |
| `Ctrl`+`Shift`+`L` | Turn following the spoken text on or off |

## Configuration

Most settings are changed in the app itself. pdfv keeps its files in two places:

| Location | Contents |
|---|---|
| `~/.local/share/pdfv/state.json` | Settings, bookmarks, highlights and reading positions |
| `~/.cache/pdfv` | Speech audio and local copies of network files (copies are capped at 2 GiB) |

To use another web search engine, change `settings.search_url` in `state.json` while pdfv is closed; `%s` stands for
the search text.

| Environment variable | Purpose |
|---|---|
| `PDFV_EDGE_TTS` | Path to `edge-tts`, if it isn't found automatically |
| `PDFV_PIPER_MODEL` | Piper voice model for offline read-aloud |
| `PDFV_DEBUG=1` | Print frame-time, zoom and read-aloud diagnostics |

## Development

```sh
cargo test                                # unit tests
cargo clippy --all-targets                # should report no warnings
scripts/stress.sh file.pdf 25             # repeated launch, scroll and zoom (X11, needs xdotool)
scripts/package.sh                        # build the .deb, AppImage and tar.gz into dist/
```

<details>
<summary><b>Source layout</b></summary>

| Path in `src/` | Responsibility |
|---|---|
| `main.rs` | Application entry point |
| `window/` | Main window: tabs, split view, sidebar, search, thumbnails, themes and dialogs |
| `view/` | The page canvas: layout, scrolling and zoom, drawing, input, colours, margin cropping |
| `tts/` | Read-aloud: playback, splitting text into sentences, Edge and offline voices |
| `audio.rs` | Gapless audio output |
| `render.rs`, `pdf.rs` | Background page rendering and Poppler helpers |
| `loader.rs`, `cache.rs` | Copying network files to the local cache, and keeping it within its limit |
| `highlights.rs`, `store.rs` | Highlight handling, and saved settings and document state |

</details>

<details>
<summary><b>How it stays fast</b></summary>

- Pages are rendered on background threads. Only those near the visible area are kept, within a fixed memory budget.
- While you zoom, the pages already drawn are scaled, and then drawn again sharply once you stop.
- Themes, brightness and contrast are applied while drawing, so changing them needs no new page rendering.
- Search runs in the background, starting from the current page.
- Tabs in the background release their rendered pages and worker threads.
- Upcoming sentences are synthesized while the current one plays, then joined in one continuous audio stream. Speech
  is cached, so listening again starts at once.

</details>

<details>
<summary><b>Read-aloud diagnostics</b></summary>

```sh
# Print the pieces of text a PDF is split into
PDFV_TRACK_PDF=file.pdf cargo test --release gap_probe -- --ignored --nocapture
# Check word tracking against the real voice service (uses the network)
PDFV_TRACK_PDF=file.pdf cargo test --release track_probe -- --ignored --nocapture
```

</details>

Bug reports and pull requests are welcome on the [issue tracker](https://github.com/usman619/pdf_viewer_rs/issues).

## License

pdfv is free software under the [GNU General Public License v3.0 or later](LICENSE). It builds on
[Poppler](https://poppler.freedesktop.org/), [GTK](https://www.gtk.org/) and
[edge-tts](https://github.com/rany2/edge-tts).
