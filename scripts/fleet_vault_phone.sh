#!/bin/bash
# The phone half of vault_download_mixed.json: Save from the file card, from the message's
# own actions and a cancelled Save, through the system's sheet, which only adb can tap.
# Run from the repo root while the scenario's fleet is still up (-Keep).
#
#   bash scripts/fleet_vault_phone.sh <out dir> [adb serial]
set -u
OUT=${1:?out dir}
SERIAL=${2:-emulator-5556}
ADB="${ANDROID_HOME:-$HOME/Library/Android/sdk}/platform-tools/adb -s $SERIAL"
FIX=build/vault_fixtures
mkdir -p "$OUT"
fails=0

ok() { echo "PASS $1"; }
bad() { echo "FAIL $1"; fails=$((fails + 1)); }
send() {
  FLEET_BACKEND=android pwsh -NoProfile -File scripts/fleet_send.ps1 -Command "$1" \
    >> "$OUT/send.log" 2>&1
}
ui() { $ADB shell uiautomator dump /sdcard/ui.xml > /dev/null 2>&1 && $ADB exec-out cat /sdcard/ui.xml; }
shot() { $ADB exec-out screencap -p > "$OUT/$1.png"; }
heap() { $ADB shell dumpsys meminfo com.anonlisten.hollow | grep -E "Java Heap:|TOTAL PSS:" | tr -s ' ' | tr '\n' ' '; }

# Waits for the sheet to offer a file named $1; false after 90 s.
sheet() {
  for _ in $(seq 1 30); do
    local x
    x=$(ui)
    if grep -q 'com.google.android.documentsui' <<< "$x" && grep -q "text=\"$1\"" <<< "$x"; then
      return 0
    fi
    sleep 3
  done
  return 1
}

# Taps Save on the open sheet and fetches what it wrote as $2.
press_save() {
  local at
  at=$(ui | grep -o '<node[^>]*resource-id="android:id/button1"[^>]*>' |
    sed -E 's/.*bounds="\[([0-9]+),([0-9]+)\]\[([0-9]+),([0-9]+)\]".*/\1 \2 \3 \4/')
  read -r l t r b <<< "$at"
  $ADB shell input tap $(((l + r) / 2)) $(((t + b) / 2))
  for _ in $(seq 1 20); do
    sleep 1
    local f
    f=$($ADB shell "find /sdcard/ -name '$1' 2>/dev/null" | head -1 | tr -d '\r')
    [ -n "$f" ] && sleep 3 && $ADB pull "$f" "$2" > /dev/null 2>&1 && return 0
  done
  return 1
}

save() { # what, name, fixture
  if ! sheet "$2"; then shot "$1-no-sheet"; bad "$1: no sheet named $2"; return; fi
  shot "$1-sheet"
  echo "     heap with the sheet open: $(heap)"
  if press_save "$2" "$OUT/$1-$2"; then
    sleep 1
    shot "$1-after"
    echo "     heap after: $(heap)"
    echo "     sha $(shasum -a 256 "$OUT/$1-$2" | cut -c1-16), fixture $(shasum -a 256 "$3" | cut -c1-16)," \
      "bytes $(stat -f %z "$OUT/$1-$2") / $(stat -f %z "$3")"
    [ "$(stat -f %z "$OUT/$1-$2")" = "$(stat -f %z "$3")" ] && ok "$1" || bad "$1: not the same size"
  else
    shot "$1-not-written"; bad "$1: nothing written"
  fi
  $ADB shell "find /sdcard/ -name '${2%.*}*' -delete" 2> /dev/null
}

$ADB shell "find /sdcard/ -name 'vault-*' -delete" 2> /dev/null
echo "heap before: $(heap)"

send '[{"peer":"b","op":"tap","target":"semantics:Download vault-report.pdf","index":0}]'
save card-pdf vault-report.pdf $FIX/vault-report.pdf

SAVE_VIDEO='[{"peer":"b","op":"long_press","target":"contains:video ","index":0},
 {"peer":"b","op":"wait_for","target":"text:Save file","timeout_ms":8000},
 {"peer":"b","op":"tap","target":"text:Save file","index":0}]'
send "$SAVE_VIDEO"
save menu-video vault-clip.mp4 $FIX/vault-clip.mp4

send "$SAVE_VIDEO"
if sheet vault-clip.mp4; then
  $ADB shell input keyevent KEYCODE_BACK
  sleep 1
  # With the keyboard up the first Back only closes that.
  ui | grep -q 'com.google.android.documentsui' && $ADB shell input keyevent KEYCODE_BACK
  sleep 3
  shot cancelled
  left=$($ADB shell "run-as com.anonlisten.hollow ls -a cache" | grep -c '\.save_')
  [ "$left" = 0 ] && ok "a cancelled sheet leaves no plain copy" || bad "$left plain copies left"
else
  shot cancel-no-sheet; bad "cancel: no sheet"
fi

echo "fails: $fails"
exit $fails
