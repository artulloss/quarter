#!/usr/bin/env bash
# Packages an already built Quarter.app as a disk image with a drag to
# Applications. Builds and signs nothing. Requires uv (brew install uv).
# Usage: scripts/dmg.sh [app] [output]   (default: dist/Quarter.app dist/Quarter.dmg)
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
app="${1:-$root/dist/Quarter.app}"
out="${2:-$root/dist/Quarter.dmg}"

[[ -d "$app" ]] || { echo "dmg: no app at $app; run scripts/bundle.sh first" >&2; exit 1; }

rm -f "$out"
uv run --no-project --quiet --python '>=3.11' --with dmgbuild==2.0.0 dmgbuild \
  -s "$root/scripts/dmg-settings.py" \
  -D app="$app" -D background="$root/assets/dmg-background.tiff" \
  Quarter "$out"
hdiutil verify -quiet "$out"
echo "built $out ($(du -h "$out" | cut -f1))"
