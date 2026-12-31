#!/usr/bin/env bash
# Pictures for the profile_background scenario (#187), into build/background_fixtures: a still full of
# hard edges, the worst case for text beside it, and a GIF that visibly moves. Needs ffmpeg.
set -eu
OUT="$(cd "$(dirname "$0")/.." && pwd)/build/background_fixtures"
mkdir -p "$OUT"
ff() { ffmpeg -v error -y "$@"; }
ff -f lavfi -i "mandelbrot=s=1600x1000:start_scale=0.02" -frames:v 1 "$OUT/still.png"
ff -f lavfi -i "testsrc2=s=640x400:r=10:d=2" -vf "hue=h=360*t/2,split[a][b];[a]palettegen[p];[b][p]paletteuse" -loop 0 "$OUT/moving.gif"
ls -l "$OUT"
