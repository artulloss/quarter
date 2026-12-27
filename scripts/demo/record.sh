#!/usr/bin/env bash
# Records Quarter's demo reel (scripts/demo/reel.txt) from the current source
# and writes the README's GIF and the website's video:
#
#   assets/demo.gif                  README (GitHub shows GIFs inline)
#   website/src/media/demo.av1.mp4   website: AV1, about half the size of H.264
#   website/src/media/demo.h264.mp4  website: fallback for browsers without AV1
#   website/src/media/demo.webp      website: poster (the Task Picker, 2.6 s in)
#
#   scripts/demo/record.sh [script]
#
# It builds Quarter for the web and plays the script in the website's own demo,
# in headless Chrome (record.mjs), so the recording looks like the demo. Nothing
# shows on screen. The files are replaced only once all four are encoded.
#
# Needs what website/build.mjs needs, Chrome (CHROME names another binary),
# Node 22 or later, and ffmpeg with libaom, libx264 and libwebp (Homebrew's has
# them). QUARTER_GIF_WIDTH and QUARTER_GIF_FPS change the GIF.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
script="${1:-$root/scripts/demo/reel.txt}"
gif_out="$root/assets"
web_out="$root/website/src/media"
gif_width="${QUARTER_GIF_WIDTH:-1000}"
gif_fps="${QUARTER_GIF_FPS:-20}"

command -v ffmpeg >/dev/null || { echo "record.sh: needs ffmpeg (brew install ffmpeg)" >&2; exit 1; }

work="$(mktemp -d -t quarter-reel)"
trap 'kill $(jobs -p) 2>/dev/null || true; rm -rf "$work"' EXIT

echo "› building Quarter for the web"
node "$root/website/build.mjs" app

echo "› playing $(basename "$script")"
node "$root/scripts/demo/record.mjs" "$script" "$work/frames"

mkdir -p "$work/out" "$gif_out" "$web_out"
cd "$work/frames"

# Full resolution (2x) so text stays sharp on Retina screens. Little moves, so
# both codecs compress it well. H.264 with veryslow's 16 reference frames would
# need level 6.0 at this size, which older devices can't decode: 15 is 5.1.
# The GIF's palette counts whole frames, or small colors such as the window
# buttons go gray.
echo "› encoding"
encoders=()
even="fps=30,scale=trunc(iw/2)*2:trunc(ih/2)*2"

ffmpeg -loglevel error -y -f concat -safe 0 -i frames.txt -vf "$even" \
  -c:v libaom-av1 -cpu-used 4 -row-mt 1 -crf 36 -b:v 0 -aq-mode 0 -tune-content screen \
  -pix_fmt yuv420p -movflags +faststart "$work/out/demo.av1.mp4" & encoders+=($!)

ffmpeg -loglevel error -y -f concat -safe 0 -i frames.txt -vf "$even" \
  -c:v libx264 -preset veryslow -refs 15 -crf 26 -pix_fmt yuv420p -movflags +faststart \
  "$work/out/demo.h264.mp4" & encoders+=($!)

# There is a frame only for each change: at a steady rate, 2.6 s is what shows
# then and not the next change.
ffmpeg -loglevel error -y -f concat -safe 0 -i frames.txt -vf fps=30 -ss 2.6 -frames:v 1 \
  -c:v libwebp -quality 80 "$work/out/demo.webp" & encoders+=($!)

ffmpeg -loglevel error -y -f concat -safe 0 -i frames.txt \
  -vf "fps=$gif_fps,scale=$gif_width:-1:flags=lanczos,split[a][b];[a]palettegen=max_colors=256:stats_mode=full[p];[b][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle" \
  -loop 0 "$work/out/demo.gif" & encoders+=($!)

# One at a time, so that any failure stops the script.
for encoder in "${encoders[@]}"; do wait "$encoder"; done

mv "$work/out/demo.gif" "$gif_out/"
mv "$work/out"/demo.* "$web_out/"
ls -lh "$gif_out/demo.gif" "$web_out"/demo.*
