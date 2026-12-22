#!/usr/bin/env bash
# Build release packages into dist/:
#   pdfv_<version>_<arch>.deb       (Debian / Ubuntu)
#   pdfv-<version>-<arch>.AppImage  (portable, bundles GTK 4 and Poppler)
#   pdfv-<version>-<arch>.tar.gz    (plain binary + desktop file + icon)
#
# Usage: scripts/package.sh [deb|appimage|tar ...]   (default: all)
# AppImage tools (linuxdeploy + GTK plugin + appimagetool) are downloaded once
# into $PDFV_TOOLS (default: ~/.cache/pdfv-build-tools).
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT=$PWD
VERSION=$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)
ARCH_DEB=$(dpkg --print-architecture 2>/dev/null || echo amd64)
ARCH=$(uname -m)
DIST=$ROOT/dist
WORK=$ROOT/target/package
TOOLS=${PDFV_TOOLS:-$HOME/.cache/pdfv-build-tools}
APP_ID=io.github.pdfv.Viewer
TARGETS=("$@")
[ ${#TARGETS[@]} -eq 0 ] && TARGETS=(deb appimage tar)

echo "==> pdfv $VERSION ($ARCH)"
cargo build --release
BIN=$ROOT/target/release/pdfv
rm -rf "$WORK"
mkdir -p "$DIST" "$WORK"

# Desktop entry for installed copies (the repo's pdfv.desktop is for local installs).
desktop_file() {
    cat <<EOF
[Desktop Entry]
Type=Application
Name=PDF Viewer (pdfv)
GenericName=PDF Viewer
Comment=Fast, lightweight PDF viewer with read-aloud
Exec=pdfv %U
Icon=pdfv
Terminal=false
Categories=Office;Viewer;
MimeType=application/pdf;
Keywords=pdf;viewer;reader;tts;read aloud;
StartupNotify=true
StartupWMClass=$APP_ID
EOF
}

# Install binary, desktop entry and icon under a prefix (usr/ layout).
stage() {
    local root=$1
    install -Dm755 "$BIN" "$root/usr/bin/pdfv"
    desktop_file > "$WORK/pdfv.desktop"
    install -Dm644 "$WORK/pdfv.desktop" "$root/usr/share/applications/pdfv.desktop"
    install -Dm644 pdfv.svg "$root/usr/share/icons/hicolor/scalable/apps/pdfv.svg"
    install -Dm644 README.md "$root/usr/share/doc/pdfv/README.md"
    copyright_file > "$WORK/copyright"
    install -Dm644 "$WORK/copyright" "$root/usr/share/doc/pdfv/copyright"
}

# Debian machine-readable copyright file (GPL text lives in common-licenses).
copyright_file() {
    cat <<EOF
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: pdfv
Source: https://github.com/usman619/pdf_viewer_rs

Files: *
Copyright: 2026 usman619
License: GPL-3.0-or-later
 This program is free software: you can redistribute it and/or modify
 it under the terms of the GNU General Public License as published by
 the Free Software Foundation, either version 3 of the License, or
 (at your option) any later version.
 .
 This program is distributed in the hope that it will be useful,
 but WITHOUT ANY WARRANTY; without even the implied warranty of
 MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 GNU General Public License for more details.
 .
 On Debian systems, the complete text of the GNU General Public License
 version 3 can be found in "/usr/share/common-licenses/GPL-3".
EOF
}

build_deb() {
    echo "==> .deb"
    local root=$WORK/deb
    stage "$root"
    # Shared-library dependencies, worked out by dpkg-shlibdeps.
    local shl=$WORK/shlibs
    mkdir -p "$shl/debian"
    printf 'Source: pdfv\n\nPackage: pdfv\nArchitecture: any\n' > "$shl/debian/control"
    local depends
    depends=$(cd "$shl" && dpkg-shlibdeps -O "$root/usr/bin/pdfv" 2>/dev/null | sed -n 's/^shlibs:Depends=//p')
    local size
    size=$(du -sk "$root/usr" | cut -f1)
    mkdir -p "$root/DEBIAN"
    cat > "$root/DEBIAN/control" <<EOF
Package: pdfv
Version: $VERSION
Section: graphics
Priority: optional
Architecture: $ARCH_DEB
Installed-Size: $size
Depends: $depends
Suggests: espeak-ng
Maintainer: usman619 <usman619@users.noreply.github.com>
Homepage: https://github.com/usman619/pdf_viewer_rs
Description: Fast, lightweight PDF viewer with read-aloud
 GTK 4 / Poppler PDF viewer with smooth scrolling and zoom, outline,
 find (regex), bookmarks, highlights saved into the PDF, tabs, dark and
 sepia themes, and read-aloud with Microsoft Edge neural voices
 (needs the edge-tts Python package: pipx install edge-tts).
EOF
    cat > "$root/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
command -v update-desktop-database >/dev/null && update-desktop-database -q /usr/share/applications || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t /usr/share/icons/hicolor || true
EOF
    cp "$root/DEBIAN/postinst" "$root/DEBIAN/postrm"
    chmod 755 "$root/DEBIAN/postinst" "$root/DEBIAN/postrm"
    local out=$DIST/pdfv_${VERSION}_${ARCH_DEB}.deb
    fakeroot dpkg-deb --build -Zxz "$root" "$out" >/dev/null
    echo "    $out"
}

fetch_tool() {
    local name=$1 url=$2
    mkdir -p "$TOOLS"
    if [ ! -x "$TOOLS/$name" ]; then
        echo "    downloading $name"
        curl -fsSL -o "$TOOLS/$name.part" "$url"
        chmod +x "$TOOLS/$name.part"
        mv "$TOOLS/$name.part" "$TOOLS/$name"
    fi
}

build_appimage() {
    echo "==> AppImage"
    fetch_tool "linuxdeploy-$ARCH.AppImage" \
        "https://github.com/linuxdeploy/linuxdeploy/releases/download/continuous/linuxdeploy-$ARCH.AppImage"
    fetch_tool linuxdeploy-plugin-gtk.sh \
        "https://raw.githubusercontent.com/linuxdeploy/linuxdeploy-plugin-gtk/master/linuxdeploy-plugin-gtk.sh"
    local appdir=$WORK/AppDir
    stage "$appdir"
    local out=$DIST/pdfv-$VERSION-$ARCH.AppImage
    (
        cd "$WORK"
        # System tools only: a conda/venv first in PATH would make the GTK
        # plugin use its gdk-pixbuf-query-loaders / pkg-config, producing a
        # loader list without SVG support (wrong icons in the AppImage).
        unset PKG_CONFIG_PATH PYTHONHOME PYTHONPATH
        export PATH="$TOOLS:/usr/local/bin:/usr/bin:/bin" DEPLOY_GTK_VERSION=4 APPIMAGE_EXTRACT_AND_RUN=1
        export LDAI_OUTPUT="$out" OUTPUT="$out" VERSION
        "$TOOLS/linuxdeploy-$ARCH.AppImage" --appdir "$appdir" \
            --executable "$appdir/usr/bin/pdfv" \
            --desktop-file "$appdir/usr/share/applications/pdfv.desktop" \
            --icon-file "$appdir/usr/share/icons/hicolor/scalable/apps/pdfv.svg" \
            --plugin gtk >"$WORK/linuxdeploy.log" 2>&1 \
            || { tail -30 "$WORK/linuxdeploy.log"; exit 1; }
        # The GTK plugin's start-up hook pins GTK_THEME to Adwaita light/dark as
        # detected at launch, which overrides pdfv's own Light/Sepia/Dark
        # switching; only pin it when the user asks (APPIMAGE_GTK_THEME). Keep
        # its X11 default but let GDK_BACKEND be overridden.
        local hook=$appdir/apprun-hooks/linuxdeploy-plugin-gtk.sh
        sed -i \
            -e 's|^export GTK_THEME="\$APPIMAGE_GTK_THEME".*|[ -n "${APPIMAGE_GTK_THEME:-}" ] \&\& export GTK_THEME="$APPIMAGE_GTK_THEME"|' \
            -e 's|^APPIMAGE_GTK_THEME=.*||' \
            -e 's|^export GDK_BACKEND=x11.*|export GDK_BACKEND="${GDK_BACKEND:-x11}"|' \
            "$hook"
        grep -q 'APPIMAGE_GTK_THEME:-}' "$hook" || { echo "GTK hook patch failed" >&2; exit 1; }
        "$TOOLS/linuxdeploy-$ARCH.AppImage" --appdir "$appdir" --output appimage >>"$WORK/linuxdeploy.log" 2>&1 \
            || { tail -30 "$WORK/linuxdeploy.log"; exit 1; }
    )
    echo "    $out"
}

build_tar() {
    echo "==> tar.gz"
    local name=pdfv-$VERSION-$ARCH
    local d=$WORK/$name
    mkdir -p "$d"
    install -m755 "$BIN" "$d/pdfv"
    desktop_file > "$d/pdfv.desktop"
    install -m644 pdfv.svg README.md LICENSE "$d/"
    tar -C "$WORK" -czf "$DIST/$name.tar.gz" "$name"
    echo "    $DIST/$name.tar.gz"
}

for t in "${TARGETS[@]}"; do
    case $t in
        deb) build_deb ;;
        appimage) build_appimage ;;
        tar) build_tar ;;
        *) echo "unknown target: $t" >&2; exit 2 ;;
    esac
done
(cd "$DIST" && find . -maxdepth 1 -type f -name "*$VERSION*" ! -name "SHA256SUMS*" -printf '%P\n' | sort | xargs sha256sum -- > "SHA256SUMS-$VERSION.txt")
echo "==> done: $DIST"
ls -lh "$DIST"
