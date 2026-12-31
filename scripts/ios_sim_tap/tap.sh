#!/bin/bash
# Taps what lives outside Hollow's window on a fleet simulator: system alerts, the
# photo picker, the Files sheet. The probe draws only Flutter's tree and cannot
# reach them, and nothing is injected on the Mac itself: a UI test runs inside the
# simulator, against the app that is already running there.
#
#   bash scripts/ios_sim_tap/tap.sh <udid> "alert Allow|wait 1|tree"
#
# The steps are listed in Tap.swift. Builds itself once per out folder (about 20 s
# and 40 MB, SIM_TAP_OUT, default build/ios_sim_tap).
set -euo pipefail
udid=${1:?usage: tap.sh <udid> "<steps>"}
steps=${2:?usage: tap.sh <udid> "<steps>"}
here=$(cd "$(dirname "$0")" && pwd)
out=${SIM_TAP_OUT:-$here/../../build/ios_sim_tap}
mkdir -p "$out"; out=$(cd "$out" && pwd)
if ! ls "$out"/dd/Build/Products/*.xctestrun >/dev/null 2>&1 || [ "$here/Tap.swift" -nt "$out/Tap.swift" ]; then
    cp "$here/Tap.swift" "$here/gen.rb" "$out/"
    ruby=/opt/homebrew/opt/ruby/bin/ruby
    [ -x "$ruby" ] || ruby=$(command -v ruby)
    # The xcodeproj gem comes with Homebrew's CocoaPods.
    pods=$(ls -d /opt/homebrew/Cellar/cocoapods/*/libexec | tail -1)
    (cd "$out" && GEM_PATH="$pods:$("$ruby" -e 'puts Gem.path.join(":")')" "$ruby" gen.rb)
    xcodebuild build-for-testing -project "$out/UITap.xcodeproj" -scheme UITap \
        -destination "id=$udid" -derivedDataPath "$out/dd" > "$out/build.log" 2>&1 ||
        { grep -E 'error:' "$out/build.log"; exit 1; }
fi
code=0
TEST_RUNNER_TAP_STEPS="$steps" xcodebuild test-without-building \
    -xctestrun "$(ls "$out"/dd/Build/Products/*.xctestrun | head -1)" \
    -destination "id=$udid" -derivedDataPath "$out/dd" > "$out/run.log" 2>&1 || code=$?
grep -E 'TAP |error:' "$out/run.log" || true
echo "tap: exit $code, log and element tree in $out/run.log"
exit $code
