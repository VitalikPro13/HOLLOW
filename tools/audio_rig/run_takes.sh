#!/bin/bash
# Runs every WAV in <takes dir> through the chain configs below with the
# darwin chain rig; outputs land in <takes dir>/rig/<config>/.
set -euo pipefail
takes="$1"
rig="${CHAIN_RIG:-$(cd "$(dirname "$0")/../.." && pwd)/build/audio_rig/chain_rig}"
declare -a configs=(
  "raw|--ns 0 --enhance 0"
  "ns_rnnoise|--ns 1 --enhance 0"
  "ns_dfn3|--ns 1 --engine 1 --enhance 0"
  "chain_static|--ns 0 --enhance 1 --dynamic 0"
  "chain_dynamic|--ns 0 --enhance 1 --dynamic 1"
  "app_default|--ns 1 --enhance 1 --dynamic 1"
)
for c in "${configs[@]}"; do
  name="${c%%|*}"; args="${c#*|}"
  mkdir -p "$takes/rig/$name"
  for w in "$takes"/[0-9][0-9]_*.wav; do
    b="$(basename "$w" .wav)"
    # shellcheck disable=SC2086
    "$rig" "$w" "$takes/rig/$name/$b.wav" $args --csv "$takes/rig/$name/$b.csv" 2>&1 \
      | sed -n 's/^\(ok: [0-9]* frames, [^ ]* [^ ]* [^ ]* [^ ]*\).*/\1/p;/^denoiser\|^cannot/p' \
      | sed "s|^|$name/$b: |"
  done
done
