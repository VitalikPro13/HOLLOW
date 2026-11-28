#!/usr/bin/env bash
# Native unit tests for the desktop flutter_webrtc fork, built without
# libwebrtc or Flutter. Needs a C++17 compiler with AddressSanitizer.
#
#   packages/flutter_webrtc/linux/test/run_native_tests.sh [mode]
#
# Modes:
#   ice-servers  HOL-SEC-273: FlutterWebRTCBase::CreateIceServers never writes
#                past libwebrtc's kMaxIceServerSize array (the relay supplies
#                the TURN URIs), and the Rust cap in ws_client.rs fits it.
#   all          every mode (default).
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
fork="$(cd "$here/../.." && pwd)"
repo="$(cd "$fork/../.." && pwd)"
cxx="${CXX:-c++}"
mode="${1:-all}"

ice_servers() {
  local out
  out="$(mktemp -d)"
  trap 'rm -rf "$out"' RETURN
  local src="$fork/common/cpp/src/flutter_webrtc_base.cc"
  # The member exactly as shipped, as a free function: from its signature to
  # the first closing brace at column 0.
  awk '/^bool FlutterWebRTCBase::CreateIceServers\(/ {on=1}
       on {print}
       on && /^}$/ {exit}' "$src" |
    sed 's/FlutterWebRTCBase:://' >"$out/ice_servers_body.inc"
  if ! grep -q '^}$' "$out/ice_servers_body.inc"; then
    echo "FAIL: CreateIceServers not found in $src" >&2
    return 1
  fi
  awk '/^template <typename T>$/ {on=1}
       /^inline EncodableValue findEncodableValue/ {exit}
       on {print}' "$fork/common/cpp/include/flutter_common.h" \
    >"$out/value_helpers.inc"
  if ! grep -q 'GetValue' "$out/value_helpers.inc"; then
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
    -I"$out" -I"$fork/common/cpp/include" -I"$fork/linux/flutter/include" \
    -I"$fork/third_party/libwebrtc/include" \
    "$here/ice_servers_test.cc" "$here/portable_stub.cc" -o "$out/ice_servers_test"
  local leaks=1
  [ "$(uname -s)" = Darwin ] && leaks=0 # LeakSanitizer is Linux-only here
  ASAN_OPTIONS="${ASAN_OPTIONS:-halt_on_error=1:detect_leaks=$leaks}" \
    UBSAN_OPTIONS="${UBSAN_OPTIONS:-halt_on_error=1:print_stacktrace=1}" \
    "$out/ice_servers_test"
}

case "$mode" in
  ice-servers) ice_servers ;;
  all) ice_servers ;;
  *) echo "unknown mode: $mode" >&2; exit 2 ;;
esac
