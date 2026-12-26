#!/usr/bin/env bash
# Compares the four builds of one ABI that fdroid.yml made: a against b, c and the one of
# F-Droid's own tool. Exits 1 on any difference or missing build; the report says where.
#
#   scripts/fdroid/compare_builds.sh <artifacts dir> <abi> <report dir>
set -euo pipefail
IN="$1" ABI="$2" OUT="$3"
HERE="$(dirname "${BASH_SOURCE[0]}")"
mkdir -p "$OUT"
status=0
for pair in "a b" "a c" "a fdroidserver"; do
  # shellcheck disable=SC2086 # two words on purpose
  set -- $pair
  x="$(ls "$IN/apk-$ABI-$1"/*.apk 2>/dev/null || true)" y="$(ls "$IN/apk-$ABI-$2"/*.apk 2>/dev/null || true)"
  report="$OUT/$ABI-$1-vs-$2"
  if [ -z "$x" ] || [ -z "$y" ]; then
    echo "$ABI, $1 against $2: a build is MISSING" | tee "$report.txt"
    status=1
    continue
  fi
  echo "== $ABI, $1 against $2"
  python3 -I "$HERE/compare_apks.py" "$x" "$y" > "$report.txt" && same=1 || same=0
  head -60 "$report.txt"
  [ "$same" = 1 ] && continue
  status=1
  command -v diffoscope > /dev/null || { sudo apt-get update -qq && sudo apt-get install -y -qq --no-install-recommends diffoscope-minimal binutils-multiarch > /dev/null; }
  diffoscope --timeout 1200 --max-report-size 20000000 --max-diff-block-lines 200 \
    --text "$report.diffoscope.txt" --html "$report.diffoscope.html" "$x" "$y" || true
done
cat "$IN/apk-$ABI"-*/*.txt | tee "$OUT/$ABI-builds.txt"
exit "$status"
