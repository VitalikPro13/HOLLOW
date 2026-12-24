#!/usr/bin/env bash
# Pictures, a clip and a voice note for the corner_shapes scenarios (#186), into
# build/corner_fixtures. Needs ffmpeg.
set -eu
OUT="$(cd "$(dirname "$0")/.." && pwd)/build/corner_fixtures"
mkdir -p "$OUT"
ff() { ffmpeg -v error -y "$@"; }
picture() { # name size first-colour second-colour
  ff -f lavfi -i "gradients=s=$2:c0=$3:c1=$4:x0=0:y0=0:x1=${2%x*}:y1=${2#*x}:nb_colors=2" -frames:v 1 "$OUT/$1"
}
picture sunset.png 1200x800 0xf7b27a 0x24435c
picture harbour.png 900x900 0x8ec5d6 0x2f6f8f
picture dunes.png 800x1000 0xf6c177 0xeb6f92
picture strip.png 1600x180 0x7d5fff 0xf6a5b8
ff -f lavfi -i "gradients=s=640x360:c0=0x2f855a:c1=0xf6c177:d=3" -pix_fmt yuv420p "$OUT/ferry.mp4"
ff -f lavfi -i "sine=frequency=220:duration=3" -c:a libopus "$OUT/Voice message.ogg" ||
  ff -f lavfi -i "sine=frequency=220:duration=3" -c:a vorbis -strict -2 -ac 2 "$OUT/Voice message.ogg"
head -c 40000 /dev/zero > "$OUT/timetable.pdf"
ls "$OUT"
