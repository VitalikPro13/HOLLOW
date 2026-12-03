#!/usr/bin/env bash
# Native unit tests for the desktop flutter_webrtc fork, built without
# libwebrtc or Flutter. Needs clang++ (or CXX) with ThreadSanitizer and
# AddressSanitizer, and GLib for the registrar modes (Linux: pkg-config
# glib-2.0 gio-2.0; macOS: Homebrew glib). Exit 0 = every mode passed.
#
#   packages/flutter_webrtc/linux/test/run_native_tests.sh [mode...]
#
# Modes:
#   race events order winrenderer runner (TSan) and lifetime renderer
#   firstframe vector string (ASan): texture_registrar_race_test.cc (HOL-SEC-239).
#   ice-servers  HOL-SEC-273: FlutterWebRTCBase::CreateIceServers never writes
#                past libwebrtc's kMaxIceServerSize array (the relay supplies
#                the TURN URIs), and the Rust cap in ws_client.rs fits it.
#   dfn-swap     #176: an AI noise suppression engine swap frees the old
#                engine once the audio thread left it (TSan + ASan, the real
#                capture processor, a fake engine ABI).
#   dfn-swap-darwin  the same for the darwin port (macOS only, needs the
#                WebRTC pod in macos/Pods; skipped elsewhere).
#   rec-audio-darwin  #171: a macOS call recording's sound: the other apps'
#                filter is the system-wide tap, and the call's playout, a
#                received share (Opus), the mic and the system sound mix into
#                ONE audible AAC track (macOS only, ASan, no permission needed).
#   rec-call-tap-darwin  #171: a 1 kHz tone a remote peer sends over a real
#                peer connection reaches the recording's call lane through the
#                plugin's render adapter (AudioManager's processing module):
#                level and pitch with an offline receiver, level with the app's
#                CoreAudio receiver (the tone at -60 dBFS, inaudible); and a
#                tone we send reaches the mic lane from the capture adapter. The
#                sender renders offline: no microphone, no permission. macOS
#                only, needs the WebRTC pod.
# No argument runs MODES, or every mode. Extra compiler flags (e.g.
# -DHOLLOW_OLD_CALLER) ride CXXFLAGS_EXTRA; WRAPPER_DIR, COMMON_DIR, LINUX_DIR
# and LIBWEBRTC_INCLUDE point at another copy of the sources under test. ASan
# runs LeakSanitizer on Linux with no suppressions: a leak fails its mode.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
plugin="$(cd "$here/../.." && pwd)"
repo="$(cd "$plugin/../.." && pwd)"
wrapper="${WRAPPER_DIR:-$plugin/linux/flutter}"
common="${COMMON_DIR:-$plugin/common/cpp}"
linux="${LINUX_DIR:-$plugin/linux}"
libwebrtc="${LIBWEBRTC_INCLUDE:-$plugin/third_party/libwebrtc/include}"
out="${OUT_DIR:-$(mktemp -d)}"
cxx="${CXX:-clang++}"

all_modes="race lifetime events order renderer firstframe winrenderer runner vector string ice-servers dfn-swap dfn-swap-darwin rec-audio-darwin rec-call-tap-darwin"
if [ "$#" -gt 0 ]; then
  modes="$*"
else
  modes="${MODES:-$all_modes}"
fi

glib_flags() {
  if command -v pkg-config >/dev/null 2>&1 && pkg-config --exists glib-2.0 gio-2.0; then
    glib_cflags="$(pkg-config --cflags glib-2.0 gobject-2.0 gio-2.0)"
    glib_libs="$(pkg-config --libs glib-2.0 gobject-2.0 gio-2.0)"
  else
    brew_prefix="${BREW_PREFIX:-/opt/homebrew}"
    glib_cflags="-I$brew_prefix/include/glib-2.0 -I$brew_prefix/lib/glib-2.0/include -I$brew_prefix/include"
    glib_libs="-L$brew_prefix/lib -lglib-2.0 -lgobject-2.0 -lgio-2.0 -Wl,-rpath,$brew_prefix/lib"
  fi
}

sources=(
  "$here/texture_registrar_race_test.cc"
  "$wrapper/core_implementations.cc"
  "$wrapper/standard_codec.cc"
  "$common/src/flutter_common.cc"
  "$common/src/flutter_video_renderer.cc"
  "$linux/task_runner_linux.cc"
)

build() {
  local sanitizer="$1" binary="$2"
  # shellcheck disable=SC2086
  "$cxx" -std=c++17 -g -O1 -fno-omit-frame-pointer "-fsanitize=$sanitizer" \
    -I "$here/fake_flutter_linux" -I "$wrapper/include" -I "$wrapper" \
    -I "$wrapper/include/flutter" -I "$common/include" -I "$linux" \
    -I "$libwebrtc" \
    $glib_cflags ${CXXFLAGS_EXTRA:-} "${sources[@]}" $glib_libs -o "$binary"
}

ice_servers() {
  local dir
  dir="$(mktemp -d)"
  trap 'rm -rf "$dir"' RETURN
  local src="$common/src/flutter_webrtc_base.cc"
  # The member exactly as shipped, as a free function: from its signature to
  # the first closing brace at column 0.
  awk '/^bool FlutterWebRTCBase::CreateIceServers\(/ {on=1}
       on {print}
       on && /^}$/ {exit}' "$src" |
    sed 's/FlutterWebRTCBase:://' >"$dir/ice_servers_body.inc"
  if ! grep -q '^}$' "$dir/ice_servers_body.inc"; then
    echo "FAIL: CreateIceServers not found in $src" >&2
    return 1
  fi
  awk '/^template <typename T>$/ {on=1}
       /^inline EncodableValue findEncodableValue/ {exit}
       on {print}' "$common/include/flutter_common.h" \
    >"$dir/value_helpers.inc"
  if ! grep -q 'GetValue' "$dir/value_helpers.inc"; then
    echo "FAIL: TypeIs/GetValue not found in flutter_common.h" >&2
    return 1
  fi
  local cap
  cap="$(sed -n 's/^pub(crate) const MAX_TURN_URIS: usize = \([0-9][0-9]*\);$/\1/p' \
    "$repo/rust/hollow_core/src/node/ws_client.rs")"
  if [ -z "$cap" ]; then
    echo "FAIL: MAX_TURN_URIS not found in ws_client.rs" >&2
    return 1
  fi
  "$cxx" -std=c++17 -g -O1 -fno-omit-frame-pointer -fsanitize=address,undefined \
    -DRUST_MAX_TURN_URIS="$cap" \
    -I"$dir" -I"$common/include" -I"$wrapper/include" -I"$libwebrtc" \
    "$here/ice_servers_test.cc" "$here/portable_stub.cc" -o "$dir/ice_servers_test"
  local leaks=1
  [ "$(uname -s)" = Darwin ] && leaks=0 # LeakSanitizer is Linux-only here
  ASAN_OPTIONS="${ASAN_OPTIONS:-halt_on_error=1:detect_leaks=$leaks}" \
    UBSAN_OPTIONS="${UBSAN_OPTIONS:-halt_on_error=1:print_stacktrace=1}" \
    "$dir/ice_servers_test"
}

dfn_swap() {
  local dir san
  dir="$(mktemp -d)"
  trap 'rm -rf "$dir"' RETURN
  for san in thread address; do
    # shellcheck disable=SC2086
    "$cxx" -std=c++17 -g -O1 -fno-omit-frame-pointer "-fsanitize=$san" \
      -I"$common/include" -I"$libwebrtc" ${CXXFLAGS_EXTRA:-} \
      "$here/dfn_swap_test.cc" "$common/src/flutter_capture_gain_processor.cc" \
      -o "$dir/dfn_swap_$san" -lpthread
    local leaks=1
    [ "$(uname -s)" = Darwin ] && leaks=0
    TSAN_OPTIONS="halt_on_error=1" \
      ASAN_OPTIONS="${ASAN_OPTIONS:-halt_on_error=1:detect_leaks=$leaks}" \
      "$dir/dfn_swap_$san" || return 1
  done
}

dfn_swap_darwin() {
  if [ "$(uname -s)" != Darwin ]; then echo "skipped: not macOS"; return 0; fi
  local fw classes dir
  fw="$(ls -d "$repo"/macos/Pods/WebRTC-SDK/WebRTC.xcframework/macos* 2>/dev/null | head -1)"
  if [ -z "$fw" ]; then echo "skipped: no WebRTC pod (pod install in macos/)"; return 0; fi
  classes="$plugin/common/darwin/Classes"
  dir="$(mktemp -d)"
  trap 'rm -rf "$dir"' RETURN
  clang -fobjc-arc -g -fsanitize=address -F"$fw" -I"$classes" -framework WebRTC -framework Foundation \
    -Wl,-rpath,"$fw" -Wl,-export_dynamic \
    "$plugin/common/darwin/test/dfn_swap_test.m" "$classes/CaptureGainProcessor.m" \
    -o "$dir/dfn_swap_darwin" && "$dir/dfn_swap_darwin"
}

rec_audio_darwin() {
  if [ "$(uname -s)" != Darwin ]; then echo "skipped: not macOS"; return 0; fi
  local classes dir
  classes="$plugin/macos/Classes"
  dir="$(mktemp -d)"
  trap 'rm -rf "$dir"' RETURN
  clang -fobjc-arc -g -fsanitize=address -I"$classes" \
    -framework Foundation -framework AVFoundation -framework CoreMedia \
    -framework AudioToolbox -framework ScreenCaptureKit -framework CoreGraphics \
    "$plugin/macos/test/rec_audio_test.m" "$classes/MacRecordingAudio.m" \
    -o "$dir/rec_audio_darwin" && "$dir/rec_audio_darwin" "$dir"
}

rec_call_tap_darwin() {
  if [ "$(uname -s)" != Darwin ]; then echo "skipped: not macOS"; return 0; fi
  local fw classes dir
  fw="$(ls -d "$repo"/macos/Pods/WebRTC-SDK/WebRTC.xcframework/macos* 2>/dev/null | head -1)"
  if [ -z "$fw" ]; then echo "skipped: no WebRTC pod (pod install in macos/)"; return 0; fi
  classes="$plugin/common/darwin/Classes"
  dir="$(mktemp -d)"
  trap 'rm -rf "$dir"' RETURN
  clang -fobjc-arc -g -F"$fw" -I"$classes" -I"$plugin/macos/Classes" -framework WebRTC \
    -framework Foundation -framework AVFoundation -framework CoreMedia -framework AudioToolbox \
    -framework ScreenCaptureKit -Wl,-rpath,"$fw" \
    "$plugin/macos/test/rec_call_tap_test.m" "$classes/AudioManager.m" \
    "$classes/AudioProcessingAdapter.m" "$plugin/macos/Classes/MacRecordingAudio.m" \
    -o "$dir/rec_call_tap_darwin" && "$dir/rec_call_tap_darwin" &&
    "$dir/rec_call_tap_darwin" coreaudio && "$dir/rec_call_tap_darwin" mic
}

built=0
status=0
for mode in $modes; do
  echo "== $mode"
  case "$mode" in
    ice-servers)
      if ! ice_servers; then echo "FAILED: $mode"; status=1; fi
      continue
      ;;
    dfn-swap)
      if ! dfn_swap; then echo "FAILED: $mode"; status=1; fi
      continue
      ;;
    dfn-swap-darwin)
      if ! dfn_swap_darwin; then echo "FAILED: $mode"; status=1; fi
      continue
      ;;
    rec-audio-darwin)
      if ! rec_audio_darwin; then echo "FAILED: $mode"; status=1; fi
      continue
      ;;
    rec-call-tap-darwin)
      if ! rec_call_tap_darwin; then echo "FAILED: $mode"; status=1; fi
      continue
      ;;
    lifetime|renderer|firstframe|vector|string) binary=registrar_asan ;;
    race|events|order|winrenderer|runner) binary=registrar_tsan ;;
    *) echo "unknown mode: $mode" >&2; exit 2 ;;
  esac
  if [ "$built" = 0 ]; then
    glib_flags
    build thread "$out/registrar_tsan"
    build address "$out/registrar_asan"
    built=1
  fi
  if ! TSAN_OPTIONS="halt_on_error=1 second_deadlock_stack=1" \
       ASAN_OPTIONS="halt_on_error=1 alloc_dealloc_mismatch=1" \
       "$out/$binary" "$mode"; then
    echo "FAILED: $mode"
    status=1
  fi
done
exit $status
