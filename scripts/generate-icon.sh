#!/usr/bin/env bash
# Regenerate the bundled macOS icon from assets/quarter.svg.
# Requires macOS iconutil and librsvg (brew install librsvg).
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
iconset="$work/Quarter.iconset"
mkdir -p "$iconset"

for size in 16 32 128 256 512; do
  rsvg-convert -w "$size" -h "$size" "$root/assets/quarter.svg" \
    -o "$iconset/icon_${size}x${size}.png"
  rsvg-convert -w "$((size * 2))" -h "$((size * 2))" "$root/assets/quarter.svg" \
    -o "$iconset/icon_${size}x${size}@2x.png"
done

iconutil -c icns "$iconset" -o "$root/assets/Quarter.icns"
