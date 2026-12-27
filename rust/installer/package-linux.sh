#!/usr/bin/env bash
# Builds Linux release packages (.AppImage and .deb) into dist_rust/.
# Usage: APPIMAGETOOL=/path/to/appimagetool bash ./rust/installer/package-linux.sh
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
RUST="$(cd "$HERE/.." && pwd)"
ROOT="$(cd "$RUST/.." && pwd)"
OUT="$ROOT/dist_rust"
VERSION="$(sed -nE 's/^version = "([0-9.]+)"/\1/p' "$RUST/Cargo.toml" | head -n 1)"

if [[ -z "$VERSION" ]]; then
  echo "Could not determine version from rust/Cargo.toml" >&2
  exit 1
fi

for tool in yt-dlp ffmpeg; do
  if [[ ! -f "$ROOT/bin/$tool" ]]; then
    echo "Missing required helper binary: bin/$tool" >&2
    exit 1
  fi
  chmod 0755 "$ROOT/bin/$tool"
done

APPIMAGETOOL="${APPIMAGETOOL:-appimagetool}"
if ! command -v "$APPIMAGETOOL" >/dev/null 2>&1 && [[ ! -x "$APPIMAGETOOL" ]]; then
  echo "appimagetool not found (set APPIMAGETOOL env var or install it)." >&2
  exit 1
fi

cargo build --release --locked -p ddm --manifest-path "$RUST/Cargo.toml"

mkdir -p "$OUT"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

copy_extension() {
  local dest="$1"
  mkdir -p "$dest"
  while IFS= read -r file; do
    mkdir -p "$dest/$(dirname "$file")"
    cp "$ROOT/$file" "$dest/$file"
  done < <(git -C "$ROOT" ls-files browser-extension)
}

# ---- AppImage ----
APPDIR="$STAGE/DeepNode.AppDir"
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/lib/deepnode-download-manager/bin"
cp "$RUST/target/release/ddm" "$APPDIR/usr/bin/ddm"
chmod 0755 "$APPDIR/usr/bin/ddm"
cp "$ROOT/bin/yt-dlp" "$ROOT/bin/ffmpeg" "$APPDIR/usr/lib/deepnode-download-manager/bin/"
chmod 0755 "$APPDIR/usr/lib/deepnode-download-manager/bin/"*
copy_extension "$APPDIR/usr/lib/deepnode-download-manager"

# The window library opens these at run time, and a plain desktop may lack them. They are found
# through the program's own search path: LD_LIBRARY_PATH would leak into zenity, xdg-open and others.
LIBS="$APPDIR/usr/lib/deepnode-download-manager/lib"
mkdir -p "$LIBS"
for lib in libxkbcommon-x11.so.0 libxkbcommon.so.0 libxcb-xkb.so.1 libXcursor.so.1 libXi.so.6; do
  found="$(ldconfig -p | awk -v name="$lib" '$1 == name && /x86-64/ { print $NF; exit }')"
  if [[ -z "$found" ]]; then
    echo "Missing library to bundle: $lib" >&2
    exit 1
  fi
  cp -L "$found" "$LIBS/$lib"
  patchelf --set-rpath '$ORIGIN' "$LIBS/$lib"
done
patchelf --set-rpath '$ORIGIN/../lib/deepnode-download-manager/lib' "$APPDIR/usr/bin/ddm"

cp "$RUST/app/assets/icon.png" "$APPDIR/deepnode-download-manager.png"
ln -sf deepnode-download-manager.png "$APPDIR/.DirIcon"

cat > "$APPDIR/deepnode-download-manager.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=DeepNode Download Manager
Comment=Fast, smart and organized multi-threaded download manager
Exec=ddm %u
Icon=deepnode-download-manager
Terminal=false
Categories=Network;FileTransfer;
MimeType=x-scheme-handler/deepnode;
StartupWMClass=ddm
EOF

cat > "$APPDIR/AppRun" <<'EOF'
#!/usr/bin/env bash
HERE="$(dirname "$(readlink -f "${0}")")"
exec "$HERE/usr/bin/ddm" "$@"
EOF
chmod 0755 "$APPDIR/AppRun"

APPIMAGE_NAME="DeepNode-Download-Manager-${VERSION}-linux-x86_64.AppImage"
APPIMAGE_OUT="$OUT/$APPIMAGE_NAME"
rm -f "$APPIMAGE_OUT"
ARCH=x86_64 "$APPIMAGETOOL" --appimage-extract-and-run "$APPDIR" "$APPIMAGE_OUT"
chmod 0755 "$APPIMAGE_OUT"

# ---- Debian / Ubuntu .deb ----
DEB_STAGE="$STAGE/deb"
mkdir -p \
  "$DEB_STAGE/DEBIAN" \
  "$DEB_STAGE/usr/bin" \
  "$DEB_STAGE/usr/lib/deepnode-download-manager/bin" \
  "$DEB_STAGE/usr/share/applications" \
  "$DEB_STAGE/usr/share/icons/hicolor/512x512/apps"

cp "$RUST/target/release/ddm" "$DEB_STAGE/usr/bin/ddm"
chmod 0755 "$DEB_STAGE/usr/bin/ddm"
cp "$ROOT/bin/yt-dlp" "$ROOT/bin/ffmpeg" "$DEB_STAGE/usr/lib/deepnode-download-manager/bin/"
chmod 0755 "$DEB_STAGE/usr/lib/deepnode-download-manager/bin/"*
copy_extension "$DEB_STAGE/usr/lib/deepnode-download-manager"

cp "$APPDIR/deepnode-download-manager.desktop" "$DEB_STAGE/usr/share/applications/deepnode-download-manager.desktop"
cp "$RUST/app/assets/icon.png" "$DEB_STAGE/usr/share/icons/hicolor/512x512/apps/deepnode-download-manager.png"

cat > "$DEB_STAGE/DEBIAN/control" <<EOF
Package: deepnode-download-manager
Version: ${VERSION}
Section: net
Priority: optional
Architecture: amd64
Maintainer: DeepNode Studios <deepnodestudios@gmail.com>
Depends: libc6, libfontconfig1, libxkbcommon0, libxkbcommon-x11-0, libx11-6, libx11-xcb1, libxcursor1, libxi6
Recommends: zenity | kdialog, libnotify-bin, xdg-utils
Description: Fast, smart and organized multi-threaded download manager
 DeepNode Download Manager accelerates downloads with parallel segments,
 pause/resume support, browser integration, and video downloading powered
 by yt-dlp and ffmpeg.
EOF

cat > "$DEB_STAGE/DEBIAN/postinst" <<'EOF'
#!/usr/bin/env bash
set -e
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database -q /usr/share/applications || true
fi
EOF
chmod 0755 "$DEB_STAGE/DEBIAN/postinst"

DEB_NAME="deepnode-download-manager_${VERSION}_amd64.deb"
DEB_OUT="$OUT/$DEB_NAME"
rm -f "$DEB_OUT"
dpkg-deb --root-owner-group --build "$DEB_STAGE" "$DEB_OUT"

# ---- SHA-256 sums ----
(
  cd "$OUT"
  sha256sum "$APPIMAGE_NAME" "$DEB_NAME" > SHA256SUMS-linux-x86_64.txt
)
ls -lh "$APPIMAGE_OUT" "$DEB_OUT" "$OUT/SHA256SUMS-linux-x86_64.txt"
