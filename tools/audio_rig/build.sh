#!/bin/bash
# Builds the darwin chain rig against the real CaptureGainProcessor, the
# WebRTC pod and a built hollow_core framework (for the denoiser).
set -euo pipefail
repo="$(cd "$(dirname "$0")/../.." && pwd)"
classes="$repo/packages/flutter_webrtc/common/darwin/Classes"
fw="$(ls -d "$repo"/macos/Pods/WebRTC-SDK/WebRTC.xcframework/macos* | head -1)"
core="${HOLLOW_CORE_FW_DIR:-$repo/build/macos/Build/Products/Release/hollow_core}"
out="${1:-$repo/build/audio_rig}"
mkdir -p "$out"
clang -fobjc-arc -O2 -g -F"$fw" -F"$core" -I"$classes" \
  -framework WebRTC -framework Foundation -framework AudioToolbox -framework hollow_core \
  -Wl,-rpath,"$fw" -Wl,-rpath,"$core" \
  "$repo/tools/audio_rig/chain_rig_darwin.m" "$classes/CaptureGainProcessor.m" \
  -o "$out/chain_rig"
echo "$out/chain_rig"
