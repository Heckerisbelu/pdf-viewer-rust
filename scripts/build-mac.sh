#!/bin/bash
# Builds dist/mac/PDFViewer.app and a zip of it. Run on a Mac with the Xcode
# Command Line Tools (xcode-select --install) and Rust (https://rustup.rs).
#
#   bash scripts/build-mac.sh              app for this Mac's processor
#   bash scripts/build-mac.sh --universal  one app for Apple Silicon and Intel
#
# The app is signed "ad hoc", which is enough to run it on the Mac that built it.
# macOS blocks ad-hoc apps downloaded from elsewhere. To hand the app to other
# people without that warning you need a paid Apple Developer ID: sign with
#   CODESIGN_IDENTITY="Developer ID Application: ..." bash scripts/build-mac.sh
# then send the zip to Apple with `xcrun notarytool submit` and staple the ticket.
#
# Kept compatible with bash 3.2, the version macOS ships.
set -euo pipefail

if [ "$(uname -s)" != "Darwin" ]; then
    echo "This script has to run on macOS." >&2
    exit 1
fi

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

case "$(uname -m)" in
    arm64) archs="arm64" ;;
    x86_64) archs="x64" ;;
    *) echo "Unsupported Mac: $(uname -m)" >&2; exit 1 ;;
esac
label="$archs"
case "${1:-}" in
    "") ;;
    --universal) archs="arm64 x64"; label="universal" ;;
    *) echo "Unknown option: $1" >&2; exit 1 ;;
esac

export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-13.0}" # the oldest PDFium supports
# Error messages name source files. Keep the folders and user name of this Mac out of them.
sep="$(printf '\037')"
export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=cargo$sep--remap-path-prefix=$root=PDFViewer"
identity="${CODESIGN_IDENTITY:--}"
target_dir="${CARGO_TARGET_DIR:-$root/target}"
dist="$root/dist/mac"
app="$dist/PDFViewer.app"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Frameworks" "$app/Contents/Resources/licenses/pdfium"

i=0
for arch in $archs; do
    case "$arch" in
        arm64) triple=aarch64-apple-darwin ;;
        x64) triple=x86_64-apple-darwin ;;
    esac
    bash scripts/fetch-pdfium.sh "mac-$arch"
    if command -v rustup >/dev/null 2>&1; then rustup target add "$triple"; fi
    cargo build --release --locked --package pdf-viewer-rust --target "$triple"
    bins[$i]="$target_dir/$triple/release/PDFViewer"
    libs[$i]="$root/vendor/pdfium/mac-$arch/lib/libpdfium.dylib"
    pdfium="$root/vendor/pdfium/mac-$arch"
    i=$((i + 1))
done
lipo -create "${bins[@]}" -output "$app/Contents/MacOS/PDFViewer"
lipo -create "${libs[@]}" -output "$app/Contents/Frameworks/libpdfium.dylib"
chmod 755 "$app/Contents/MacOS/PDFViewer" "$app/Contents/Frameworks/libpdfium.dylib"
cp "$pdfium/LICENSE" "$app/Contents/Resources/licenses/pdfium-binaries.txt"
cp assets/rust-libraries.txt "$app/Contents/Resources/licenses/"
cp "$pdfium"/licenses/* "$app/Contents/Resources/licenses/pdfium/"

iconset="$work/AppIcon.iconset"
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
    double=$((size * 2))
    sips -z $size $size assets/icon.png --out "$iconset/icon_${size}x${size}.png" >/dev/null
    sips -z $double $double assets/icon.png --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/AppIcon.icns"

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>PDFViewer</string>
    <key>CFBundleDisplayName</key><string>PDFViewer</string>
    <key>CFBundleIdentifier</key><string>local.PDFViewer</string>
    <key>CFBundleExecutable</key><string>PDFViewer</string>
    <key>CFBundleIconFile</key><string>AppIcon</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>LSMinimumSystemVersion</key><string>$MACOSX_DEPLOYMENT_TARGET</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.productivity</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>CFBundleDocumentTypes</key>
    <array>
        <dict>
            <key>CFBundleTypeName</key><string>PDF document</string>
            <key>CFBundleTypeRole</key><string>Editor</string>
            <key>LSHandlerRank</key><string>Alternate</string>
            <key>LSItemContentTypes</key>
            <array><string>com.adobe.pdf</string></array>
        </dict>
    </array>
</dict>
</plist>
PLIST
plutil -lint "$app/Contents/Info.plist"

# Sign the library first, then the app around it.
if [ "$identity" = "-" ]; then
    codesign --force --sign - "$app/Contents/Frameworks/libpdfium.dylib"
    codesign --force --sign - "$app"
else
    # Notarisation requires the hardened runtime and a secure timestamp.
    codesign --force --options runtime --timestamp --sign "$identity" "$app/Contents/Frameworks/libpdfium.dylib"
    codesign --force --options runtime --timestamp --sign "$identity" "$app"
fi
codesign --verify --strict --deep "$app"

zip="$dist/PDFViewer-mac-$label.zip"
rm -f "$zip"
ditto -c -k --keepParent "$app" "$zip"
echo "Built $app"
echo "Built $zip"
