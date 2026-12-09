#!/bin/bash
# Compila MultiWorkIA en modo release y crea target/MultiWorkIA.app (con icono) lista para /Applications.
set -euo pipefail
cd "$(dirname "$0")/.."

cargo build --release

APP="target/MultiWorkIA.app"
ICONSET="target/MultiWorkIA.iconset"
VERSION=$(grep -m1 '^version' Cargo.toml | cut -d '"' -f2)

rm -rf "$APP" "$ICONSET"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$ICONSET"
cp target/release/multiworkia "$APP/Contents/MacOS/multiworkia"

for s in 16 32 128 256 512; do
  sips -z $s $s assets/icon.png --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  sips -z $((s * 2)) $((s * 2)) assets/icon.png --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/MultiWorkIA.icns"
rm -rf "$ICONSET"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>MultiWorkIA</string>
  <key>CFBundleDisplayName</key><string>MultiWorkIA</string>
  <key>CFBundleIdentifier</key><string>es.multiworkia.app</string>
  <key>CFBundleExecutable</key><string>multiworkia</string>
  <key>CFBundleIconFile</key><string>MultiWorkIA</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
</dict>
</plist>
PLIST

echo ""
echo "✅ Listo: $APP"
echo "   Para instalarla:  cp -R $APP /Applications/"
