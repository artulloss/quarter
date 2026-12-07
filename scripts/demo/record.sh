#!/usr/bin/env bash
# Records Quarter's demo reel (scripts/demo/reel.txt) from the current source
# and writes the README's GIF and the website's video:
#
#   assets/demo.gif                  README (GitHub shows GIFs inline)
#   website/src/media/demo.av1.mp4   website: AV1, about half the size of H.264
#   website/src/media/demo.h264.mp4  website: fallback for browsers without AV1
#   website/src/media/demo.webp      website: poster (the first frame)
#
#   scripts/demo/record.sh [script]
#
# The app plays the script against its real windows and renders them
# offscreen (crates/desktop/src/reel.rs): no screen recording or accessibility
# permission is needed. Its windows do show on screen while it plays; leave
# them be (the Task Picker closes when it loses focus). Needs ffmpeg with
# libaom, libx264 and libwebp (Homebrew's has them).
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
script="${1:-$root/scripts/demo/reel.txt}"
gif_out="$root/assets"
web_out="$root/website/src/media"
gif_width="${QUARTER_GIF_WIDTH:-1000}"
gif_fps="${QUARTER_GIF_FPS:-20}"

command -v ffmpeg >/dev/null || { echo "record.sh: needs ffmpeg (brew install ffmpeg)" >&2; exit 1; }

work="$(mktemp -d -t quarter-reel)"
trap 'rm -rf "$work"' EXIT

echo "› building Quarter with the reel feature"
cargo build --quiet --release -p quarter --features reel --manifest-path "$root/Cargo.toml"

echo "› playing $(basename "$script")"
# A fresh demo database, separate from your own data.
QUARTER_DEMO=1 \
QUARTER_HISTORY_WIDTH=820 \
QUARTER_DATA_DIR="$work/data" \
QUARTER_REEL="$work/frames" \
QUARTER_REEL_SCRIPT="$script" \
  "$root/target/release/quarter" >/dev/null

mkdir -p "$gif_out" "$web_out"
cd "$work/frames"

# Full resolution (2x) so text stays sharp on Retina screens; UI frames are
# mostly flat color, so both codecs compress them well.
even="fps=30,scale=trunc(iw/2)*2:trunc(ih/2)*2"

echo "› encoding demo.av1.mp4"
ffmpeg -loglevel error -y -f concat -safe 0 -i frames.txt -vf "$even" \
  -c:v libaom-av1 -cpu-used 4 -row-mt 1 -crf 36 -b:v 0 -aq-mode 0 -tune-content screen \
  -pix_fmt yuv420p -movflags +faststart "$web_out/demo.av1.mp4"

echo "› encoding demo.h264.mp4"
ffmpeg -loglevel error -y -f concat -safe 0 -i frames.txt -vf "$even" \
  -c:v libx264 -preset veryslow -crf 26 -pix_fmt yuv420p -movflags +faststart \
  "$web_out/demo.h264.mp4"

echo "› encoding demo.webp (poster)"
ffmpeg -loglevel error -y -f concat -safe 0 -i frames.txt -frames:v 1 \
  -c:v libwebp -quality 80 "$web_out/demo.webp"

echo "› encoding demo.gif"
ffmpeg -loglevel error -y -f concat -safe 0 -i frames.txt \
  -vf "fps=$gif_fps,scale=$gif_width:-1:flags=lanczos,split[a][b];[a]palettegen=max_colors=256:stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle" \
  -loop 0 "$gif_out/demo.gif"

ls -lh "$gif_out/demo.gif" "$web_out"/demo.*
