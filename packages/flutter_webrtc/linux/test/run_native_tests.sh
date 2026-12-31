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
#   data-channels  a peer opens data channels (and adds streams) on WebRTC's
#                signaling thread while Dart sends and closes on the platform
#                thread: the whole real plugin over a fake libwebrtc and engine
#                (TSan + ASan): data_channel_race_test.cc. Case logsink:
#                libwebrtc's warnings reach Dart in the app's call order.
#   share-audio  the share-audio tracks of the same plugin over the same fakes,
#                with a real helper process (share_helper_stub.cc): a source
#                change stops the old helper first, no capture or stream end
#                touches them, a wedged helper is killed, none outlives the
#                plugin, one that quits by itself is told to Dart, and the frames
#                handed on are the time that passed (TSan + ASan); and the pipe alone, helper_pipe_test.cc
#                (Windows: windows/test/helper_pipe_test.cmd). Case sharemute (in data-channels): a
#                share connection's received audio starts at volume 0. Case
#                silence (same mode): silenceReceivers answers once the zero landed.
#   camera-blur  #31: the background blur between the camera and everything else,
#                in the same plugin over the same fakes and a stand-in for
#                hollow_core's blur ABI (blur_abi_stub.c, found by the real
#                runtime binding): with blur on nothing leaves unless the filter
#                said so, whatever fails (TSan + ASan).
#   camera-blur-real  the same filter through the REAL libwebrtc.so and
#                hollow_core's REAL blur: HOLLOW_CORE_LIB=<libhollow_core.so>
#                (Linux x64; Windows: windows/test/camera_filter_real_test.cmd).
#   camera-filter-darwin  the darwin twin of camera-blur, in the REAL macOS plugin
#                and WebRTC over a fake camera and a fake filter library, at the
#                debug and the release optimizer level (ASan). WEBRTC_FW, CLASSES_DIR
#                and HOLLOW_CORE_LIB as in common/darwin/test/run_camera_filter_test.sh.
#   share-pick   #185: which processes a Windows WINDOW share captures
#                (share_audio_pick.cc of screen_audio_capturer.exe): the top
#                process of each family only, never Hollow or anything above
#                it, the browser's audio service by image, any host.
#   share-target-linux  #185: which process tree a Linux WINDOW share
#                captures (share_target_linux.cc of screen_audio_capturer):
#                never Hollow, the capturer, anything above them, another
#                Hollow or a session/shell host; Hollow's streams never ride
#                one. Fake process tables on any host, the live /proc on Linux.
#   voice-swap   #176: a voice chain handle the processor replaces (the
#                capture rate moved) is freed once the audio thread and every
#                settings/stats call left it (TSan + ASan, the real capture
#                processor and its create loop, a fake voice ABI).
#   voice-glue   the glue rules around the handle (ASan + UBSan, a fake voice
#                ABI): a frame Rust never saw is reported, a refused JSON is
#                never kept, a failed create is not retried per poll, teardown
#                never frees the processor under its create thread, a panic
#                latch belongs to its handle, the offline render reports a
#                chain that could not run.
#   voice-glue-darwin  the same rules for the darwin port, read through
#                captureLevel, the offline render too (macOS only, ASan, needs
#                the WebRTC pod).
#   voice-swap-darwin  the same for the darwin port (macOS only, needs the
#                WebRTC pod in macos/Pods; skipped elsewhere).
#   voice-abi-real  the same binding and processor against hollow_core's REAL
#                chain: HOLLOW_CORE_LIB=<path to libhollow_core.so/.dylib>
#                (skipped without it).
#   voice-real-darwin  the darwin processor and the mic test's offline render
#                against the REAL chain, linked in
#                (HOLLOW_CORE_LIB=<libhollow_core.dylib>; macOS only).
#   voice-abi    the real runtime binding against a passthrough stub of
#                hollow_core's voice ABI (built as libhollow_core.so): frames,
#                stats, flags and rc paths reach it; a wrong ABI version or a
#                missing symbol leaves it unbound and frames untouched.
#   input-gate   #160: the manual input threshold in the real capture
#                processor (ASan + UBSan): off leaves the audio bit for bit,
#                under the line is silence, a word passes whole.
#   input-gate-darwin  the same for the darwin port (macOS only, needs the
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
#   adm-rate-darwin  the stock CoreAudio device module keeps converting for an
#                output's old rate after the device changes it (AirPods mic
#                -> HFP 24 kHz: the call at half speed); MacAdmFormatWatch
#                restarts playout. Recording initialized (never started) on a
#                one-channel mic puts the module in the mono state that refuses
#                the change; it plays on the "Odyssey G40B" monitor output, moved
#                48000 -> 32000 -> 48000 Hz and a 32000/44100 burst, and the
#                playout pull per second is measured. The G40B is put back at
#                48000 Hz on every exit (skipped without that monitor). macOS
#                only, WebRTC pod.
#   adm-device-darwin  a picked device (a CoreAudio UID from Dart) maps to the
#                module's own id and moves a running recording or playout
#                (the module refuses a change while initialized). No mic.
#   gum-source-darwin  getUserMedia's sourceId reaches selectAudioInput in the
#                macOS build of FlutterRTCMediaStream.m (preprocessed with the
#                real SDK headers: TARGET_OS_IPHONE is defined, as 0, there).
#   share-windows-darwin  the share picker offers no system UI window and no
#                helper window under 100x50 points (Brave's 66x20 window, listed
#                as a purple "Window"): the MacShareableWindows decision on window
#                entries and live on this Mac, a refusal reaching a warning-level
#                log sink, and the macOS build of FlutterRTCDesktopCapturer.m
#                filtering both the listing and desktopSourceAdded. No permission.
#   broadcast-parser-darwin  the iPhone broadcast video socket parser
#                (ios/flutter_webrtc/Sources/flutter_webrtc/include/
#                flutter_webrtc/HollowBroadcastFrameParser.h) keeps a
#                second frame that shares a read, skips junk, refuses bounds.
#   broadcast-math-darwin  the iPhone broadcast extension's frame pacer (30 fps
#                by presentation time), writer slot, output size, capture
#                time and stats line (ios/BroadcastExtension/
#                BroadcastFrameMath.swift in the app).
#   broadcast-socket-darwin  the extension's socket client reports every
#                connection open (streams opened only once scheduled;
#                SOCKET_SRC points at another copy), and never writes into
#                a full socket (a blocked write froze the write queue).
#   broadcast-log-darwin  the extension's diagnostics file: a refused write
#                (full disk) drops the line, never aborts; no identity or a
#                wipe pending = nothing written (LOG_SRC = another copy).
#   log-sink-severity-darwin  the darwin plugin's native log sink forwards
#                only the severity Dart asked for, and initialize's default
#                "none" never silences it (the real initLoggerCallback,
#                initializeLogSeverity and str2LogSeverity bodies from
#                FlutterWebRTCPlugin.m in a stub; WebRTC pod, macOS).
#   event-race-darwin  the state WebRTC's signaling thread and the main thread
#                share (event sinks, the event queue, the track and channel
#                dictionaries) in the REAL darwin plugin over a fake messenger:
#                events keep their order, a channel closed before or after it
#                opened is never freed inside its own callback, a connection
#                keeps a bounded number of channels, each sink survives a reader
#                on another thread, and 20 s of glare teardowns never empty a
#                pending engine task (the Dec 13 abort). Several processes, since
#                a corrupted heap shows in some runs only (WebRTC, macOS;
#                SOAK_SECONDS, CLASSES_DIR = another copy of
#                macos/flutter_webrtc/Sources/flutter_webrtc,
#                WEBRTC_FW = WebRTC's macOS slice, log-sink-severity-darwin too).
#   audio-guard-ios-sim  the engine facts Hollow's RemoteAudioGuard rests on, on
#                the real iPhone WebRTC slice: volume 0 set before a sender is
#                named silences every sender nobody names, set after it does not
#                (no hardware; boots an iPhone simulator, SIM_UDID = another,
#                WEBRTC_IOS_SIM_FW = the folder holding WebRTC.framework).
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
# The Swift package layout (1.6.0+): each platform's sources, its public
# headers beside them under include/flutter_webrtc.
mac_src="$plugin/macos/flutter_webrtc/Sources/flutter_webrtc"
mac_inc="$mac_src/include/flutter_webrtc"
ios_inc="$plugin/ios/flutter_webrtc/Sources/flutter_webrtc/include/flutter_webrtc"
# The macOS slice of WebRTC.xcframework: WEBRTC_FW, else the Swift package
# artifact a macOS build of the app fetched.
webrtc_fw() {
  if [ -n "${WEBRTC_FW:-}" ]; then echo "$WEBRTC_FW"; return; fi
  local xc
  for xc in $(find "$repo/build/macos" -maxdepth 8 -type d -name WebRTC.xcframework 2>/dev/null); do
    ls -d "$xc"/macos* 2>/dev/null | head -1 && return
  done
}
linux="${LINUX_DIR:-$plugin/linux}"
libwebrtc="${LIBWEBRTC_INCLUDE:-$plugin/third_party/libwebrtc/include}"
out="${OUT_DIR:-$(mktemp -d)}"
cxx="${CXX:-clang++}"

all_modes="race lifetime events order renderer firstframe winrenderer runner vector string ice-servers data-channels share-audio camera-blur camera-blur-real camera-filter-darwin share-pick share-target-linux voice-swap voice-glue voice-glue-darwin voice-swap-darwin voice-abi voice-abi-real voice-real-darwin input-gate input-gate-darwin rec-audio-darwin rec-call-tap-darwin adm-rate-darwin adm-device-darwin gum-source-darwin share-windows-darwin broadcast-parser-darwin broadcast-math-darwin broadcast-socket-darwin broadcast-log-darwin log-sink-severity-darwin event-race-darwin audio-guard-ios-sim"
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

# One case of data_channels, with its locals. CORE_DIRS = where libhollow_core.so is.
data_channel_case() {
  # The path goes in last: macOS strips DYLD_* from its own tools' environment.
  if ! TSAN_OPTIONS="halt_on_error=1" ASAN_OPTIONS="halt_on_error=1:detect_leaks=0" \
       "${run[@]}" env LD_LIBRARY_PATH="${CORE_DIRS:-}" DYLD_LIBRARY_PATH="${CORE_DIRS:-}" \
       "$dir/data_channels_$san" "$1" 2>"$dir/err"; then
    echo "  FAIL $san $1"
    grep -m3 'FAIL:\|FATAL:\|SUMMARY\|ERROR:\|WARNING: Thread' "$dir/err" || true
    return 1
  fi
}

data_channels() {
  local dir san src name core rc=0 pid
  local -a pids run=(env)
  # ThreadSanitizer dies on the wide address randomization of newer kernels.
  [ "$(uname -s)" = Linux ] && run=(setarch "$(uname -m)" -R)
  dir="$(mktemp -d)"
  trap 'rm -rf "$dir"' RETURN
  glib_flags
  for san in thread address; do
    mkdir "$dir/$san"
    pids=()
    for src in "$common"/src/*.cc "$wrapper/standard_codec.cc" \
               "$linux/hollow_helper_pipe_posix.cc" "$here/portable_stub.cc" "$here/data_channel_race_test.cc"; do
      # Windows only.
      case "$src" in */flutter_voice_redirect.cc) continue ;; esac
      # shellcheck disable=SC2086
      "$cxx" -c -std=c++17 -g -O1 -w -fno-omit-frame-pointer "-fsanitize=$san" \
        -DRTC_DESKTOP_DEVICE -I"$here/fake_flutter_linux" -I"$wrapper/include" \
        -I"$wrapper" -I"$wrapper/include/flutter" -I"$common/include" -I"$linux" \
        -I"$libwebrtc" -I"$plugin/third_party/svpng" $glib_cflags ${CXXFLAGS_EXTRA:-} \
        "$src" -o "$dir/$san/$(basename "$src" .cc).o" &
      pids+=($!)
    done
    for pid in "${pids[@]}"; do wait "$pid" || return 1; done
    "$cxx" "-fsanitize=$san" "$dir/$san"/*.o -lpthread -ldl \
      -o "$dir/data_channels_$san" || return 1
    for name in ${DATA_CHANNEL_CASES:-churn handler first refused leftover cap disposed streams track logsink sharemute silence}; do
      data_channel_case "$name" || rc=1
    done
    # The case that needs a hollow_core without the filter, once per way.
    for core in ${MISSING_CORE_DIRS:-}; do
      CORE_DIRS="$core" data_channel_case blurmissing || rc=1
    done
  done
  return $rc
}

share_audio() {
  local tmp rc=0
  tmp="$(mktemp -d)"
  "$cxx" -std=c++17 -O1 "$here/share_helper_stub.cc" -o "$tmp/helper" || return 1
  # A subshell: data_channels leaves its RETURN trap behind.
  (
    export SHARE_HELPER="$tmp/helper"
    export DATA_CHANNEL_CASES="${DATA_CHANNEL_CASES:-shareswitch sharepace shareslot shareinuse sharewedged sharemissing sharegone sharequits}"
    data_channels
  ) || rc=1
  local san
  for san in thread address; do
    "$cxx" -std=c++17 -g -O1 -Wall "-fsanitize=$san" -I"$common/include" \
      -I"$libwebrtc" "$here/helper_pipe_test.cc" \
      "$common/src/hollow_helper_pipe.cc" "$common/src/hollow_share_feed.cc" "$linux/hollow_helper_pipe_posix.cc" \
      -o "$tmp/helper_pipe_$san" -lpthread || { rc=1; continue; }
    local -a run=(env)
    [ "$(uname -s)" = Linux ] && run=(setarch "$(uname -m)" -R)
    TSAN_OPTIONS="halt_on_error=1" ASAN_OPTIONS="halt_on_error=1:detect_leaks=0" \
      "${run[@]}" "$tmp/helper_pipe_$san" "$tmp/helper" || rc=1
  done
  # Once more with no time for a kill to land.
  "$cxx" -std=c++17 -g -O1 -Wall -DHOLLOW_HELPER_KILL_GRACE_MS=0 -I"$common/include" \
    -I"$libwebrtc" "$here/helper_pipe_test.cc" "$common/src/hollow_helper_pipe.cc" \
    "$common/src/hollow_share_feed.cc" "$linux/hollow_helper_pipe_posix.cc" -o "$tmp/helper_pipe_grace" -lpthread &&
    "$tmp/helper_pipe_grace" "$tmp/helper" || rc=1
  rm -rf "$tmp"
  return $rc
}

camera_blur() {
  local tmp rc=0 variant flags
  tmp="$(mktemp -d)"
  for variant in bound abi2 noreset; do
    mkdir "$tmp/$variant"
    case "$variant" in
      bound) flags="" ;;
      abi2) flags="-DSTUB_ABI=2" ;;
      noreset) flags="-DSTUB_NO_RESET" ;;
    esac
    # shellcheck disable=SC2086
    "${CC:-clang}" -shared -fPIC -O1 $flags "$here/blur_abi_stub.c" \
      -o "$tmp/$variant/libhollow_core.so" -lpthread || return 1
  done
  mkdir "$tmp/none"
  # A subshell: data_channels leaves its RETURN trap behind.
  (
    export DATA_CHANNEL_CASES="${DATA_CHANNEL_CASES:-blurabsent bluron bluranswers blurswitch blurhang blurclose blurpause blurshape}"
    export CORE_DIRS="$tmp/bound" MISSING_CORE_DIRS="$tmp/none $tmp/abi2 $tmp/noreset"
    data_channels
  ) || rc=1
  rm -rf "$tmp"
  return $rc
}

camera_blur_real() {
  if [ "$(uname -sm)" != "Linux x86_64" ]; then echo "SKIP: not Linux x64"; return 77; fi
  if [ -z "${HOLLOW_CORE_LIB:-}" ]; then echo "SKIP: HOLLOW_CORE_LIB not set"; return 77; fi
  local dir lib="$plugin/third_party/libwebrtc/lib"
  dir="$(mktemp -d)"
  trap 'rm -rf "$dir"' RETURN
  "$cxx" -std=c++17 -g -O1 -Wall -include cstdint -DRTC_DESKTOP_DEVICE \
    -I"$common/include" -I"$libwebrtc" "$here/camera_filter_real_test.cc" \
    "$common/src/flutter_camera_filter.cc" "$common/src/hollow_blur_binding.cc" \
    "$lib/libwebrtc.so" -o "$dir/camera_blur_real" -lpthread -ldl || return 1
  ln -s "$HOLLOW_CORE_LIB" "$dir/libhollow_core.so"
  LD_LIBRARY_PATH="$dir:$lib" "$dir/camera_blur_real"
}

camera_filter_darwin() {
  if [ "$(uname -s)" != Darwin ]; then echo "SKIP: not macOS"; return 77; fi
  local fw
  fw="$(webrtc_fw)"
  if [ -z "$fw" ]; then echo "SKIP: no WebRTC framework (build the macOS app once, or set WEBRTC_FW)"; return 77; fi
  WEBRTC_FW="$fw" bash "$plugin/common/darwin/test/run_camera_filter_test.sh"
}

share_pick() {
  local dir
  dir="$(mktemp -d)"
  trap 'rm -rf "$dir"' RETURN
  local src="$plugin/test_apps/screen_audio_test"
  "$cxx" -std=c++17 -g -O1 -Wall -Werror -fno-omit-frame-pointer \
    -fsanitize=address,undefined -I"$src" \
    "$here/share_audio_pick_test.cc" "$src/share_audio_pick.cc" \
    -o "$dir/share_audio_pick_test"
  local leaks=1
  [ "$(uname -s)" = Darwin ] && leaks=0
  ASAN_OPTIONS="${ASAN_OPTIONS:-halt_on_error=1:detect_leaks=$leaks}" \
    UBSAN_OPTIONS="${UBSAN_OPTIONS:-halt_on_error=1:print_stacktrace=1}" \
    "$dir/share_audio_pick_test"
}

share_target_linux() {
  local dir
  dir="$(mktemp -d)"
  trap 'rm -rf "$dir"' RETURN
  local src="$plugin/test_apps/screen_audio_test"
  "$cxx" -std=c++17 -g -O1 -Wall -Werror -fno-omit-frame-pointer \
    -fsanitize=address,undefined -I"$src" \
    "$here/share_target_linux_test.cc" "$src/share_target_linux.cc" \
    -o "$dir/share_target_linux_test"
  local leaks=1
  [ "$(uname -s)" = Darwin ] && leaks=0
  ASAN_OPTIONS="${ASAN_OPTIONS:-halt_on_error=1:detect_leaks=$leaks}" \
    UBSAN_OPTIONS="${UBSAN_OPTIONS:-halt_on_error=1:print_stacktrace=1}" \
    "$dir/share_target_linux_test"
}

voice_swap() {
  local dir san
  dir="$(mktemp -d)"
  trap 'rm -rf "$dir"' RETURN
  for san in thread address; do
    # shellcheck disable=SC2086
    "$cxx" -std=c++17 -g -O1 -fno-omit-frame-pointer "-fsanitize=$san" \
      -I"$common/include" -I"$libwebrtc" ${CXXFLAGS_EXTRA:-} \
      "$here/voice_swap_test.cc" "$common/src/flutter_capture_gain_processor.cc" \
      -o "$dir/voice_swap_$san" -lpthread
    local leaks=1
    [ "$(uname -s)" = Darwin ] && leaks=0
    TSAN_OPTIONS="halt_on_error=1" \
      ASAN_OPTIONS="${ASAN_OPTIONS:-halt_on_error=1:detect_leaks=$leaks}" \
      "$dir/voice_swap_$san" || return 1
  done
}

voice_glue() {
  local dir
  dir="$(mktemp -d)"
  trap 'rm -rf "$dir"' RETURN
  # shellcheck disable=SC2086
  "$cxx" -std=c++17 -g -O1 -fno-omit-frame-pointer -fsanitize=address,undefined \
    -I"$common/include" -I"$libwebrtc" ${CXXFLAGS_EXTRA:-} \
    "$here/voice_glue_test.cc" "$common/src/flutter_capture_gain_processor.cc" \
    -o "$dir/voice_glue" -lpthread || return 1
  local leaks=1
  [ "$(uname -s)" = Darwin ] && leaks=0
  ASAN_OPTIONS="${ASAN_OPTIONS:-halt_on_error=1:detect_leaks=$leaks}" \
    UBSAN_OPTIONS="${UBSAN_OPTIONS:-halt_on_error=1:print_stacktrace=1}" \
    "$dir/voice_glue"
}

voice_abi() {
  local dir variant cc
  dir="$(mktemp -d)"
  trap 'rm -rf "$dir"' RETURN
  cc="${CC:-clang}"
  # shellcheck disable=SC2086
  "$cxx" -std=c++17 -g -O1 -fno-omit-frame-pointer -fsanitize=address,undefined \
    -I"$common/include" -I"$libwebrtc" ${CXXFLAGS_EXTRA:-} \
    "$here/voice_abi_test.cc" "$common/src/flutter_capture_gain_processor.cc" \
    "$common/src/hollow_voice_binding.cc" -o "$dir/voice_abi" -lpthread -ldl || return 1
  local leaks=1
  [ "$(uname -s)" = Darwin ] && leaks=0
  for variant in bound abi2 nofree; do
    mkdir -p "$dir/$variant"
    case "$variant" in
      bound) flags="" ;;
      abi2) flags="-DSTUB_ABI=2" ;;
      nofree) flags="-DSTUB_NO_FREE" ;;
    esac
    # shellcheck disable=SC2086
    "$cc" -shared -fPIC -O1 $flags "$here/voice_abi_stub.c" \
      -o "$dir/$variant/libhollow_core.so" || return 1
    local expect=unbound
    [ "$variant" = bound ] && expect=bound
    LD_LIBRARY_PATH="$dir/$variant" DYLD_LIBRARY_PATH="$dir/$variant" \
      ASAN_OPTIONS="${ASAN_OPTIONS:-halt_on_error=1:detect_leaks=$leaks}" \
      UBSAN_OPTIONS="${UBSAN_OPTIONS:-halt_on_error=1:print_stacktrace=1}" \
      "$dir/voice_abi" "$expect" || return 1
  done
}

voice_abi_real() {
  if [ -z "${HOLLOW_CORE_LIB:-}" ]; then echo "SKIP: HOLLOW_CORE_LIB not set"; return 77; fi
  local dir
  dir="$(mktemp -d)"
  trap 'rm -rf "$dir"' RETURN
  # shellcheck disable=SC2086
  "$cxx" -std=c++17 -g -O1 -fno-omit-frame-pointer -fsanitize=address,undefined \
    -I"$common/include" -I"$libwebrtc" ${CXXFLAGS_EXTRA:-} \
    "$here/voice_abi_test.cc" "$common/src/flutter_capture_gain_processor.cc" \
    "$common/src/hollow_voice_binding.cc" -o "$dir/voice_abi" -lpthread -ldl || return 1
  ln -s "$HOLLOW_CORE_LIB" "$dir/libhollow_core.so"
  LD_LIBRARY_PATH="$dir" DYLD_LIBRARY_PATH="$dir" \
    ASAN_OPTIONS="${ASAN_OPTIONS:-halt_on_error=1:detect_leaks=0}" \
    UBSAN_OPTIONS="${UBSAN_OPTIONS:-halt_on_error=1:print_stacktrace=1}" \
    "$dir/voice_abi" real
}

voice_real_darwin() {
  if [ "$(uname -s)" != Darwin ]; then echo "SKIP: not macOS"; return 77; fi
  if [ -z "${HOLLOW_CORE_LIB:-}" ]; then echo "SKIP: HOLLOW_CORE_LIB not set"; return 77; fi
  local fw classes dir
  fw="$(webrtc_fw)"
  if [ -z "$fw" ]; then echo "SKIP: no WebRTC framework (build the macOS app once, or set WEBRTC_FW)"; return 77; fi
  classes="$plugin/common/darwin/Classes"
  dir="$(mktemp -d)"
  trap 'rm -rf "$dir"' RETURN
  clang -fobjc-arc -g -fsanitize=address -F"$fw" -I"$classes" -I"$common/include" -framework WebRTC -framework Foundation \
    -Wl,-rpath,"$fw" -Wl,-rpath,"$(dirname "$HOLLOW_CORE_LIB")" -Wl,-export_dynamic \
    "$plugin/common/darwin/test/voice_real_test.m" "$classes/CaptureGainProcessor.m" \
    "$HOLLOW_CORE_LIB" -o "$dir/voice_real_darwin" && "$dir/voice_real_darwin"
}

input_gate() {
  local dir
  dir="$(mktemp -d)"
  trap 'rm -rf "$dir"' RETURN
  # shellcheck disable=SC2086
  "$cxx" -std=c++17 -g -O1 -fno-omit-frame-pointer -fsanitize=address,undefined \
    -I"$common/include" -I"$libwebrtc" ${CXXFLAGS_EXTRA:-} \
    "$here/input_gate_test.cc" "$common/src/flutter_capture_gain_processor.cc" \
    -o "$dir/input_gate" -lpthread
  local leaks=1
  [ "$(uname -s)" = Darwin ] && leaks=0
  ASAN_OPTIONS="${ASAN_OPTIONS:-halt_on_error=1:detect_leaks=$leaks}" \
    UBSAN_OPTIONS="${UBSAN_OPTIONS:-halt_on_error=1:print_stacktrace=1}" \
    "$dir/input_gate"
}

input_gate_darwin() {
  if [ "$(uname -s)" != Darwin ]; then echo "SKIP: not macOS"; return 77; fi
  local fw classes dir
  fw="$(webrtc_fw)"
  if [ -z "$fw" ]; then echo "SKIP: no WebRTC framework (build the macOS app once, or set WEBRTC_FW)"; return 77; fi
  classes="$plugin/common/darwin/Classes"
  dir="$(mktemp -d)"
  trap 'rm -rf "$dir"' RETURN
  clang -fobjc-arc -g -fsanitize=address -F"$fw" -I"$classes" -I"$common/include" -framework WebRTC -framework Foundation \
    -Wl,-rpath,"$fw" -Wl,-export_dynamic \
    "$plugin/common/darwin/test/input_gate_test.m" "$classes/CaptureGainProcessor.m" \
    -o "$dir/input_gate_darwin" && "$dir/input_gate_darwin"
}

voice_glue_darwin() {
  if [ "$(uname -s)" != Darwin ]; then echo "SKIP: not macOS"; return 77; fi
  local fw classes dir
  fw="$(webrtc_fw)"
  if [ -z "$fw" ]; then echo "SKIP: no WebRTC framework (build the macOS app once, or set WEBRTC_FW)"; return 77; fi
  classes="$plugin/common/darwin/Classes"
  dir="$(mktemp -d)"
  trap 'rm -rf "$dir"' RETURN
  clang -fobjc-arc -g -fsanitize=address -F"$fw" -I"$classes" -I"$common/include" -framework WebRTC -framework Foundation \
    -Wl,-rpath,"$fw" -Wl,-export_dynamic \
    "$plugin/common/darwin/test/voice_glue_test.m" "$classes/CaptureGainProcessor.m" \
    -o "$dir/voice_glue_darwin" && "$dir/voice_glue_darwin" "$@"
}

voice_swap_darwin() {
  if [ "$(uname -s)" != Darwin ]; then echo "SKIP: not macOS"; return 77; fi
  local fw classes dir san
  fw="$(webrtc_fw)"
  if [ -z "$fw" ]; then echo "SKIP: no WebRTC framework (build the macOS app once, or set WEBRTC_FW)"; return 77; fi
  classes="$plugin/common/darwin/Classes"
  dir="$(mktemp -d)"
  trap 'rm -rf "$dir"' RETURN
  for san in thread address; do
    clang -fobjc-arc -g "-fsanitize=$san" -F"$fw" -I"$classes" -I"$common/include" -framework WebRTC -framework Foundation \
      -Wl,-rpath,"$fw" -Wl,-export_dynamic \
      "$plugin/common/darwin/test/voice_swap_test.m" "$classes/CaptureGainProcessor.m" \
      -o "$dir/voice_swap_darwin_$san" && TSAN_OPTIONS="halt_on_error=1" \
      "$dir/voice_swap_darwin_$san" || return 1
  done
}

rec_audio_darwin() {
  if [ "$(uname -s)" != Darwin ]; then echo "SKIP: not macOS"; return 77; fi
  local classes dir
  classes="$mac_src"
  dir="$(mktemp -d)"
  trap 'rm -rf "$dir"' RETURN
  clang -fobjc-arc -g -fsanitize=address -I"$mac_inc" \
    -framework Foundation -framework AVFoundation -framework CoreMedia \
    -framework AudioToolbox -framework ScreenCaptureKit -framework CoreGraphics \
    "$plugin/macos/test/rec_audio_test.m" "$classes/MacRecordingAudio.m" \
    -o "$dir/rec_audio_darwin" && "$dir/rec_audio_darwin" "$dir"
}

rec_call_tap_darwin() {
  if [ "$(uname -s)" != Darwin ]; then echo "SKIP: not macOS"; return 77; fi
  local fw classes dir
  fw="$(webrtc_fw)"
  if [ -z "$fw" ]; then echo "SKIP: no WebRTC framework (build the macOS app once, or set WEBRTC_FW)"; return 77; fi
  classes="$plugin/common/darwin/Classes"
  dir="$(mktemp -d)"
  trap 'rm -rf "$dir"' RETURN
  clang -fobjc-arc -g -F"$fw" -I"$classes" -I"$mac_inc" -framework WebRTC \
    -framework Foundation -framework AVFoundation -framework CoreMedia -framework AudioToolbox \
    -framework ScreenCaptureKit -Wl,-rpath,"$fw" \
    "$plugin/macos/test/rec_call_tap_test.m" "$classes/AudioManager.m" \
    "$classes/AudioProcessingAdapter.m" "$mac_src/MacRecordingAudio.m" \
    -o "$dir/rec_call_tap_darwin" && "$dir/rec_call_tap_darwin" &&
    "$dir/rec_call_tap_darwin" coreaudio && "$dir/rec_call_tap_darwin" mic
}

adm_darwin() {
  if [ "$(uname -s)" != Darwin ]; then echo "SKIP: not macOS"; return 77; fi
  local fw classes dir rc
  fw="$(webrtc_fw)"
  if [ -z "$fw" ]; then echo "SKIP: no WebRTC framework (build the macOS app once, or set WEBRTC_FW)"; return 77; fi
  classes="$plugin/common/darwin/Classes"
  dir="$(mktemp -d)"
  clang -fobjc-arc -g -F"$fw" -I"$classes" -I"$mac_inc" -framework WebRTC \
    -framework Foundation -framework AVFoundation -framework CoreAudio -Wl,-rpath,"$fw" \
    "$plugin/macos/test/adm_device_test.m" "$classes/AudioManager.m" \
    "$classes/AudioProcessingAdapter.m" "$mac_src/MacAdmDevices.m" \
    -o "$dir/adm_device_darwin" || { rm -rf "$dir"; return 1; }
  rc=0
  "$dir/adm_device_darwin" "$1" || rc=$?
  # A killed run cannot put the monitor back itself.
  if [ "$1" = rate ]; then "$dir/adm_device_darwin" restore || rc=1; fi
  rm -rf "$dir"
  return "$rc"
}

gum_source_darwin() {
  if [ "$(uname -s)" != Darwin ]; then echo "SKIP: not macOS"; return 77; fi
  local fw flutter_fw classes body
  fw="$(webrtc_fw)"
  flutter_fw="$(ls -d "$(dirname "$(readlink -f "$(command -v flutter)")")"/cache/artifacts/engine/darwin-x64/FlutterMacOS.xcframework/macos* 2>/dev/null | head -1)"
  if [ -z "$fw" ] || [ -z "$flutter_fw" ]; then echo "SKIP: no WebRTC pod or FlutterMacOS framework"; return 77; fi
  classes="$plugin/common/darwin/Classes"
  body="$(clang -E -fobjc-arc -F"$fw" -F"$flutter_fw" -I"$classes" -I"$mac_inc" \
    "$classes/FlutterRTCMediaStream.m" |
    awk '/^- \(void\)getUserAudio:/{on=1} /^- \(void\)getUserMedia:/{on=0} on')" || return 1
  if [ -z "$body" ]; then echo "getUserAudio not found in the preprocessed source"; return 1; fi
  if ! printf '%s\n' "$body" | grep -q 'selectAudioInput:audioDeviceId'; then
    echo "the macOS build of getUserAudio never applies the sourceId (selectAudioInput compiled out)"
    return 1
  fi
  echo "gum-source-darwin: passed (getUserAudio selects the sourceId on macOS)"
}

log_sink_severity_darwin() {
  if [ "$(uname -s)" != Darwin ]; then echo "SKIP: not macOS"; return 77; fi
  local fw dir
  fw="$(webrtc_fw)"
  if [ -z "$fw" ]; then echo "SKIP: no WebRTC pod"; return 77; fi
  dir="$(mktemp -d)"
  awk '/^-\(void\) initLoggerCallback:/{on=1} on{print} on&&/^}/{exit}' \
    "${PLUGIN_SRC:-$plugin/common/darwin/Classes/FlutterWebRTCPlugin.m}" > "$dir/init_logger_callback.inc"
  awk '/^-\(void\) initializeLogSeverity:/{on=1} on{print} on&&/^}/{exit}' \
    "${PLUGIN_SRC:-$plugin/common/darwin/Classes/FlutterWebRTCPlugin.m}" > "$dir/initialize_log_severity.inc"
  awk '/^-\(RTCLoggingSeverity\)str2LogSeverity:/{on=1} on{print} on&&/^}/{exit}' \
    "${PLUGIN_SRC:-$plugin/common/darwin/Classes/FlutterWebRTCPlugin.m}" > "$dir/str2_log_severity.inc"
  if ! grep -q 'start:' "$dir/init_logger_callback.inc" ||
     ! grep -q 'initLoggerCallback' "$dir/initialize_log_severity.inc" ||
     ! grep -q 'RTCLoggingSeverityNone' "$dir/str2_log_severity.inc"; then
    echo "  FAIL initLoggerCallback, initializeLogSeverity or str2LogSeverity not found in the plugin"; return 1
  fi
  clang -fobjc-arc -g -F"$fw" -I"$dir" -framework WebRTC -framework Foundation -Wl,-rpath,"$fw" \
    "$plugin/macos/test/log_sink_severity_test.m" -o "$dir/log_sink_severity" &&
    "$dir/log_sink_severity"
}

event_race_darwin() {
  if [ "$(uname -s)" != Darwin ]; then echo "SKIP: not macOS"; return 77; fi
  local fw flutter_fw classes dir file i rc=0 pids=()
  fw="$(webrtc_fw)"
  if [ -z "$fw" ]; then echo "SKIP: no WebRTC framework (build the macOS app once, or set WEBRTC_FW)"; return 77; fi
  flutter_fw="$(ls -d "$(dirname "$(readlink -f "$(command -v flutter)")")"/cache/artifacts/engine/darwin-x64/FlutterMacOS.xcframework/macos* 2>/dev/null | head -1)"
  if [ -z "$flutter_fw" ]; then echo "SKIP: no macOS Flutter artifacts"; return 77; fi
  classes="${CLASSES_DIR:-$mac_src}"
  dir="$(mktemp -d)"
  for file in "$classes"/*.m "$plugin/macos/test/event_race_test.m"; do
    clang -c -g -O1 -w -fobjc-arc -fmodules -fmodules-cache-path="$dir/modules" \
      -F"$fw" -F"$flutter_fw" -I"$classes/include/flutter_webrtc" "$file" -o "$dir/$(basename "$file" .m).o" ||
      { rm -rf "$dir"; return 1; }
  done
  clang -fobjc-arc -fmodules -F"$fw" -F"$flutter_fw" -framework WebRTC -framework FlutterMacOS \
    -Wl,-rpath,"$fw" -Wl,-rpath,"$flutter_fw" "$dir"/*.o -o "$dir/event_race" ||
    { rm -rf "$dir"; return 1; }
  "$dir/event_race" 2>/dev/null || { echo "  FAIL the checks exited $?"; rc=1; }
  for i in soak soak soak soak loop; do
    "$dir/event_race" "$i" "${SOAK_SECONDS:-20}" 2>/dev/null &
    pids+=($!)
  done
  for i in "${pids[@]}"; do
    wait "$i" || { echo "  FAIL a soak or the loop exited $?"; rc=1; }
  done
  rm -rf "$dir"
  return $rc
}

audio_guard_ios_sim() {
  if [ "$(uname -s)" != Darwin ]; then echo "SKIP: not macOS"; return 77; fi
  local fw="${WEBRTC_IOS_SIM_FW:-}" xc sdk dir device booted=0 rc=0
  if [ -z "$fw" ]; then
    for xc in $(find "$repo/build/ios" -maxdepth 8 -type d -name WebRTC.xcframework 2>/dev/null); do
      fw="$(ls -d "$xc"/ios-*simulator 2>/dev/null | grep -v maccatalyst | head -1)"
    done
  fi
  if [ -z "$fw" ]; then echo "SKIP: no iOS simulator WebRTC (build the iOS app once, or set WEBRTC_IOS_SIM_FW)"; return 77; fi
  device="${SIM_UDID:-$(xcrun simctl list devices available | sed -n 's/^ *iPhone.*(\([0-9A-F-]\{36\}\)).*/\1/p' | head -1)}"
  if [ -z "$device" ]; then echo "SKIP: no iPhone simulator"; return 77; fi
  sdk="$(xcrun --sdk iphonesimulator --show-sdk-path)"
  dir="$(mktemp -d)"
  clang -fobjc-arc -g -O1 -Wno-everything -target arm64-apple-ios17.0-simulator -isysroot "$sdk" \
    -F"$fw" -framework WebRTC -framework Foundation -framework AudioToolbox -framework AVFoundation \
    -Wl,-rpath,"$fw" "$plugin/ios/test/unnamed_sender_test.m" -o "$dir/unnamed_sender" ||
    { rm -rf "$dir"; return 1; }
  if ! xcrun simctl list devices booted | grep -q "$device"; then
    xcrun simctl boot "$device" && booted=1
    xcrun simctl bootstatus "$device" -b >/dev/null 2>&1
  fi
  xcrun simctl spawn "$device" "$dir/unnamed_sender" 2>/dev/null || rc=1
  [ "$booted" = 1 ] && xcrun simctl shutdown "$device"
  rm -rf "$dir"
  return $rc
}

broadcast_parser_darwin() {
  if [ "$(uname -s)" != Darwin ]; then echo "SKIP: not macOS"; return 77; fi
  local dir
  dir="$(mktemp -d)"
  clang -Wall -Wextra -g -fsanitize=address,undefined -I"$ios_inc" \
    "$plugin/ios/test/broadcast_frame_parser_test.c" -o "$dir/broadcast_parser" &&
    "$dir/broadcast_parser"
}

broadcast_socket_darwin() {
  if [ "$(uname -s)" != Darwin ]; then echo "SKIP: not macOS"; return 77; fi
  local dir
  dir="$(mktemp -d)"
  swiftc "${SOCKET_SRC:-$repo/ios/BroadcastExtension/BroadcastSocketConnection.swift}" \
    "$repo/ios/test/broadcast_socket/main.swift" -o "$dir/broadcast_socket" &&
    "$dir/broadcast_socket" 2>/dev/null
}

broadcast_log_darwin() {
  if [ "$(uname -s)" != Darwin ]; then echo "SKIP: not macOS"; return 77; fi
  local dir
  dir="$(mktemp -d)"
  swiftc "${LOG_SRC:-$repo/ios/BroadcastExtension/BroadcastLog.swift}" \
    "$repo/ios/BroadcastExtension/BroadcastFrameMath.swift" \
    "$repo/ios/test/broadcast_log/main.swift" -o "$dir/broadcast_log" &&
    "$dir/broadcast_log" 2>/dev/null
}

broadcast_math_darwin() {
  if [ "$(uname -s)" != Darwin ]; then echo "SKIP: not macOS"; return 77; fi
  local dir
  dir="$(mktemp -d)"
  swiftc "$repo/ios/BroadcastExtension/BroadcastFrameMath.swift" \
    "$repo/ios/test/broadcast_frame_math/main.swift" -o "$dir/broadcast_math" &&
    "$dir/broadcast_math"
}

share_windows_darwin() {
  if [ "$(uname -s)" != Darwin ]; then echo "SKIP: not macOS"; return 77; fi
  local fw flutter_fw classes dir rc src list added
  fw="$(webrtc_fw)"
  flutter_fw="$(ls -d "$(dirname "$(readlink -f "$(command -v flutter)")")"/cache/artifacts/engine/darwin-x64/FlutterMacOS.xcframework/macos* 2>/dev/null | head -1)"
  if [ -z "$fw" ] || [ -z "$flutter_fw" ]; then echo "SKIP: no WebRTC pod or FlutterMacOS framework"; return 77; fi
  classes="$plugin/common/darwin/Classes"
  src="${DESKTOP_CAPTURER_SRC:-$classes/FlutterRTCDesktopCapturer.m}"
  dir="$(mktemp -d)"
  rc=0
  clang -fobjc-arc -g -F"$fw" -I"$mac_inc" -framework WebRTC -framework AppKit \
    -framework CoreGraphics -Wl,-rpath,"$fw" \
    "$plugin/macos/test/share_windows_test.m" "$mac_src/MacShareableWindows.m" \
    -o "$dir/share_windows_darwin" && "$dir/share_windows_darwin" || rc=1
  # The two paths a window reaches Dart by, as the macOS build compiles them.
  list="$(clang -E -fobjc-arc -F"$fw" -F"$flutter_fw" -I"$classes" -I"$mac_inc" "$src" |
    awk '/^- \(BOOL\)buildDesktopSourcesListWithTypes:/{on=1} /^#pragma mark/{on=0} on')" || rc=1
  added="$(clang -E -fobjc-arc -F"$fw" -F"$flutter_fw" -I"$classes" -I"$mac_inc" "$src" |
    awk '/^- \(void\)didDesktopSourceAdded:/{on=1} /^- \(void\)didDesktopSourceRemoved:/{on=0} on')" || rc=1
  if ! printf '%s\n' "$list" | grep -q 'MacShareableWindows shareableSources:\[_window getSources\]'; then
    echo "  FAIL the window listing is not filtered by MacShareableWindows"; rc=1
  else echo "  ok   the window listing is filtered"; fi
  if ! printf '%s\n' "$added" | grep -q 'if (self.eventSink && \[MacShareableWindows isShareableSource:source'; then
    echo "  FAIL desktopSourceAdded is not filtered by MacShareableWindows"; rc=1
  else echo "  ok   desktopSourceAdded is filtered"; fi
  rm -rf "$dir"
  return "$rc"
}

built=0
status=0
skipped=""
# A mode that could not run here (no pod, no real library, not this OS)
# returns 77: it reads SKIPPED, never as a pass. HOLLOW_NATIVE_REQUIRE_ALL=1
# turns a skip into a failure.
judge() {
  local rc=0
  ( "$@" ) || rc=$?
  if [ "$rc" = 77 ]; then
    echo "SKIPPED: $mode"
    skipped="$skipped $mode"
    if [ "${HOLLOW_NATIVE_REQUIRE_ALL:-0}" = 1 ]; then status=1; fi
  elif [ "$rc" != 0 ]; then
    echo "FAILED: $mode"
    status=1
  fi
}
for mode in $modes; do
  echo "== $mode"
  case "$mode" in
    ice-servers)
      judge ice_servers
      continue
      ;;
    data-channels)
      judge data_channels
      continue
      ;;
    share-audio)
      judge share_audio
      continue
      ;;
    camera-blur)
      judge camera_blur
      continue
      ;;
    camera-blur-real)
      judge camera_blur_real
      continue
      ;;
    camera-filter-darwin)
      judge camera_filter_darwin
      continue
      ;;
    share-pick)
      judge share_pick
      continue
      ;;
    share-target-linux)
      judge share_target_linux
      continue
      ;;
    voice-swap)
      judge voice_swap
      continue
      ;;
    voice-glue)
      judge voice_glue
      continue
      ;;
    voice-abi)
      judge voice_abi
      continue
      ;;
    voice-abi-real)
      judge voice_abi_real
      continue
      ;;
    voice-real-darwin)
      judge voice_real_darwin
      continue
      ;;
    input-gate)
      judge input_gate
      continue
      ;;
    input-gate-darwin)
      judge input_gate_darwin
      continue
      ;;
    voice-glue-darwin)
      judge voice_glue_darwin
      continue
      ;;
    voice-swap-darwin)
      judge voice_swap_darwin
      continue
      ;;
    rec-audio-darwin)
      judge rec_audio_darwin
      continue
      ;;
    rec-call-tap-darwin)
      judge rec_call_tap_darwin
      continue
      ;;
    adm-rate-darwin)
      judge adm_darwin rate
      continue
      ;;
    adm-device-darwin)
      judge adm_darwin devices
      continue
      ;;
    gum-source-darwin)
      judge gum_source_darwin
      continue
      ;;
    share-windows-darwin)
      judge share_windows_darwin
      continue
      ;;
    log-sink-severity-darwin)
      judge log_sink_severity_darwin
      continue
      ;;
    event-race-darwin)
      judge event_race_darwin
      continue
      ;;
    audio-guard-ios-sim)
      judge audio_guard_ios_sim
      continue
      ;;
    broadcast-parser-darwin)
      judge broadcast_parser_darwin
      continue
      ;;
    broadcast-math-darwin)
      judge broadcast_math_darwin
      continue
      ;;
    broadcast-socket-darwin)
      judge broadcast_socket_darwin
      continue
      ;;
    broadcast-log-darwin)
      judge broadcast_log_darwin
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
if [ -n "$skipped" ]; then echo "SKIPPED (did not run):$skipped"; fi
exit $status
