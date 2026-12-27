#!/usr/bin/env bash
# Regenerate assets/dmg-background.tiff (1x and 2x) from assets/dmg-background.svg.
# Requires macOS tiffutil and uv (brew install uv).
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

uv run --no-project --quiet --python '>=3.11' --with resvg-py==0.6.0 python -I - \
  "$root/assets/dmg-background.svg" "$work" <<'PY'
import math, pathlib, re, sys
import resvg_py

svg, work = pathlib.Path(sys.argv[1]).read_text(), pathlib.Path(sys.argv[2])

# 14 spiral arms out from the arrow, the Qs growing with distance. They stay
# upright: turned with the spiral, a Q looks like a power button.
qs = []
for arm in range(14):
    for step in range(16):
        r = 95 * 1.115**step
        angle = 2 * math.pi * arm / 14 + step * 0.2
        x, y = 330 + r * math.cos(angle), 190 + r * math.sin(angle)
        scale = r * 0.105 / 64  # the Q is 64 units wide, centered on 50,50
        qs.append(f'<use href="#q" transform="translate({x:.1f} {y:.1f}) scale({scale:.3f}) translate(-50 -50)"/>')
svg, found = re.subn(r'(<g id="spiral"[^>]*)/>', lambda m: m[1] + ">" + "".join(qs) + "</g>", svg)
assert found == 1, "dmg-background.svg needs one empty #spiral group"

for name, zoom in (("1x", 1), ("2x", 2)):
    (work / f"{name}.png").write_bytes(bytes(resvg_py.svg_to_bytes(svg_string=svg, zoom=zoom)))
PY

# Finder picks the Retina image by its density. `tiffutil -cathidpicheck`
# drops the density on macOS 27, so set it here and use plain -cat.
sips -s format tiff "$work/1x.png" --out "$work/1x.tiff" >/dev/null
sips -s format tiff -s dpiWidth 144 -s dpiHeight 144 "$work/2x.png" --out "$work/2x.tiff" >/dev/null
tiffutil -cat "$work/1x.tiff" "$work/2x.tiff" -out "$work/both.tiff"
tiffutil -lzw "$work/both.tiff" -out "$root/assets/dmg-background.tiff"
