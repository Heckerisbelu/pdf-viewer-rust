#!/bin/bash
# Downloads the pinned PDFium build into vendor/pdfium/<platform>.
# Usage: fetch-pdfium.sh [mac-arm64|mac-x64|win-x64]...   (default: this Mac)
set -euo pipefail

if [ $# -eq 0 ]; then
    case "$(uname -m)" in
        arm64) set -- mac-arm64 ;;
        x86_64) set -- mac-x64 ;;
        *) echo "Unsupported machine: $(uname -m)" >&2; exit 1 ;;
    esac
fi

root="$(cd "$(dirname "$0")/.." && pwd)"
base="https://github.com/bblanchon/pdfium-binaries/releases/download/chromium%2F8244"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

sha256_of() {
    if command -v shasum >/dev/null 2>&1; then shasum -a 256 "$1"; else sha256sum "$1"; fi | awk '{print $1}' | tr -d '\\'
}

for platform in "$@"; do
    case "$platform" in
        mac-arm64) sha=507d694c4da611fd9209459644ec85742db0f134baed0fd547f349fa55b334e7; lib=lib/libpdfium.dylib ;;
        mac-x64) sha=82611dfa1f07fb0115910d42c44c6a160736a05fdfa335dff521f50d2844c071; lib=lib/libpdfium.dylib ;;
        win-x64) sha=10b05c6add7e0cdc5d675321b794215356c3ec48bff410c673d62a83538b798b; lib=bin/pdfium.dll ;;
        *) echo "Unknown platform: $platform" >&2; exit 1 ;;
    esac
    dest="$root/vendor/pdfium/$platform"
    if [ -f "$dest/$lib" ] && grep -q '^BUILD=8244' "$dest/VERSION" 2>/dev/null; then
        echo "PDFium 8244 for $platform is already present."
        continue
    fi
    echo "Downloading PDFium 8244 for $platform"
    curl -fsSL --retry 3 -o "$tmp/$platform.tgz" "$base/pdfium-$platform.tgz"
    actual="$(sha256_of "$tmp/$platform.tgz")"
    if [ "$actual" != "$sha" ]; then
        echo "PDFium checksum mismatch for $platform: expected $sha, got $actual" >&2
        exit 1
    fi
    mkdir -p "$dest"
    tar -xzf "$tmp/$platform.tgz" -C "$dest"
done
