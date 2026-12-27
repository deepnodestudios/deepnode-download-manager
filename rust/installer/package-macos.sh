#!/usr/bin/env bash
# Builds an unsigned (ad-hoc signed) macOS .dmg into dist_rust/.
# Usage: bash ./rust/installer/package-macos.sh [arm64|x64]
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

ARCH="${1:-}"
if [[ -z "$ARCH" ]]; then
  if [[ "$(uname -m)" == "arm64" ]]; then
    ARCH="arm64"
  else
    ARCH="x64"
  fi
fi

for tool in yt-dlp ffmpeg; do
  if [[ ! -f "$ROOT/bin/$tool" ]]; then
    echo "Missing required helper binary: bin/$tool" >&2
    exit 1
  fi
  chmod 0755 "$ROOT/bin/$tool"
done

cargo build --release --locked -p ddm --manifest-path "$RUST/Cargo.toml"

mkdir -p "$OUT"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

APP_NAME="DeepNode Download Manager"
APP_DIR="$STAGE/${APP_NAME}.app"
CONTENTS="$APP_DIR/Contents"
mkdir -p "$CONTENTS/MacOS" "$CONTENTS/Resources/bin"

cp "$RUST/target/release/ddm" "$CONTENTS/MacOS/ddm"
chmod 0755 "$CONTENTS/MacOS/ddm"
cp "$ROOT/bin/yt-dlp" "$ROOT/bin/ffmpeg" "$CONTENTS/Resources/bin/"
chmod 0755 "$CONTENTS/Resources/bin/"*

# Bundle browser extension files tracked by git
while IFS= read -r file; do
  mkdir -p "$CONTENTS/Resources/$(dirname "$file")"
  cp "$ROOT/$file" "$CONTENTS/Resources/$file"
done < <(git -C "$ROOT" ls-files browser-extension)

# Build .icns from assets/icon.png using built-in macOS tools
ICONSET="$STAGE/icon.iconset"
mkdir -p "$ICONSET"
SRC_ICON="$RUST/app/assets/icon.png"
for size in 16 32 128 256 512; do
  sips -z "$size" "$size" "$SRC_ICON" --out "$ICONSET/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z "$double" "$double" "$SRC_ICON" --out "$ICONSET/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$CONTENTS/Resources/icon.icns"

cat > "$CONTENTS/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>${APP_NAME}</string>
    <key>CFBundleDisplayName</key>
    <string>${APP_NAME}</string>
    <key>CFBundleIdentifier</key>
    <string>com.deepnode.app</string>
    <key>CFBundleVersion</key>
    <string>${VERSION}</string>
    <key>CFBundleShortVersionString</key>
    <string>${VERSION}</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleExecutable</key>
    <string>ddm</string>
    <key>CFBundleIconFile</key>
    <string>icon</string>
    <key>LSMinimumSystemVersion</key>
    <string>11.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>CFBundleURLTypes</key>
    <array>
        <dict>
            <key>CFBundleURLName</key>
            <string>DeepNode Download Link</string>
            <key>CFBundleURLSchemes</key>
            <array>
                <string>deepnode</string>
            </array>
        </dict>
    </array>
</dict>
</plist>
EOF

# Ad-hoc signature (required on Apple Silicon Macs)
codesign --force --deep --sign - "$APP_DIR"

DMG_STAGE="$STAGE/dmg"
mkdir -p "$DMG_STAGE"
cp -R "$APP_DIR" "$DMG_STAGE/"
ln -s /Applications "$DMG_STAGE/Applications"

cat > "$DMG_STAGE/First Launch.txt" <<'EOF'
DeepNode Download Manager for macOS (unsigned build)
====================================================

Because this open-source build is not notarized with a paid Apple Developer
certificate, macOS may show a warning the first time you open it.

To open the app:
1. Drag "DeepNode Download Manager" into Applications.
2. Open it once, then click Done/OK on the macOS warning.
3. Open System Settings -> Privacy & Security, scroll down, and click "Open Anyway".
   (Or run in Terminal: xattr -dr com.apple.quarantine "/Applications/DeepNode Download Manager.app")

---

İlk Açılış Notu (Türkçe)
========================

Bu açık kaynaklı sürüm ücretli Apple Geliştirici sertifikasıyla
imzalanmadığı için macOS ilk açılışta güvenlik uyarısı gösterebilir.

Açmak için:
1. "DeepNode Download Manager" simgesini Applications klasörüne sürükleyin.
2. Uygulamayı bir kez açıp uyarıyı kapatın.
3. Sistem Ayarları -> Gizlilik ve Güvenlik bölümüne gidip "Yine de Aç" düğmesine tıklayın.
   (Veya Terminal'de: xattr -dr com.apple.quarantine "/Applications/DeepNode Download Manager.app")
EOF

DMG_NAME="DeepNode-Download-Manager-${VERSION}-macos-${ARCH}.dmg"
DMG_OUT="$OUT/$DMG_NAME"
rm -f "$DMG_OUT"
hdiutil create -volname "$APP_NAME" -srcfolder "$DMG_STAGE" -ov -format UDZO "$DMG_OUT"

(
  cd "$OUT"
  shasum -a 256 "$DMG_NAME" > "SHA256SUMS-macos-${ARCH}.txt"
)
ls -lh "$DMG_OUT" "$OUT/SHA256SUMS-macos-${ARCH}.txt"
