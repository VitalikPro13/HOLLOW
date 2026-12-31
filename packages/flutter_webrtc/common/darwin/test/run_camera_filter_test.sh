#!/usr/bin/env bash
# The camera's blur gate on Apple (camera_filter_test.m) against the real macOS plugin, under
# AddressSanitizer: no camera, no permission question, no sound. Runs three programs: every
# check, a library of another ABI, no library.
#   WEBRTC_FW    WebRTC's macOS slice (else the one a macOS build of the app fetched)
#   CLASSES_DIR  another copy of macos/flutter_webrtc/Sources/flutter_webrtc
#   HOLLOW_CORE_LIB  a real library with the hollow_blur_* symbols (a macOS libhollow_core.dylib):
#                it blurs a picture through the same plugin
#   OBJ_DIR      kept objects: only sources newer than theirs are compiled again
#   OPTS         optimizer levels, "-O1 -Os" by default: a release build is -Os, where ARC lets
#                go of an object at its last use
set -euo pipefail
[ "$(uname -s)" = Darwin ] || { echo "SKIP: not macOS"; exit 77; }
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
plugin="$(cd "$here/../../.." && pwd)"
fw="${WEBRTC_FW:-$(find "$plugin/../../build/macos" "$plugin/../../macos/Pods" -maxdepth 8 -type d -path '*WebRTC.xcframework/macos*' -prune 2>/dev/null | head -1)}"
[ -n "$fw" ] || { echo "SKIP: no WebRTC framework (build the macOS app once, or set WEBRTC_FW)"; exit 77; }
flutter_fw="$(ls -d "$(dirname "$(readlink -f "$(command -v flutter)")")"/cache/artifacts/engine/darwin-x64/FlutterMacOS.xcframework/macos* | head -1)"
classes="${CLASSES_DIR:-$plugin/macos/flutter_webrtc/Sources/flutter_webrtc}"
top="${OBJ_DIR:-$(mktemp -d)}"
[ -n "${OBJ_DIR:-}" ] || trap 'rm -rf "$top"' EXIT
compile() { # source object flags...
  local source="$1" object="$2"
  shift 2
  if [ "$object" -nt "$source" ] && [ -z "$(find -L "$classes/include" -name '*.h' -newer "$object" | head -1)" ]; then
    return
  fi
  clang -c -g "$opt" -w -fobjc-arc -fmodules -fmodules-cache-path="$dir/modules" -fsanitize=address \
    -F"$fw" -F"$flutter_fw" -I"$classes/include/flutter_webrtc" "$@" "$source" -o "$object"
}
rc=0
for opt in ${OPTS:--O1 -Os}; do
  echo "== $opt"
  dir="$top/$opt"
  mkdir -p "$dir"
  for file in "$classes"/*.m; do
    compile "$file" "$dir/$(basename "$file" .m).o"
  done
  compile "$here/camera_filter_test.m" "$dir/test_full.main"
  compile "$here/camera_filter_test.m" "$dir/test_none.main" -DNO_BLUR
  for kind in full none; do
    cp "$dir/test_$kind.main" "$dir/main_$kind.obj"
    clang -fobjc-arc -fmodules -fsanitize=address -F"$fw" -F"$flutter_fw" -framework WebRTC \
      -framework FlutterMacOS -Wl,-export_dynamic -Wl,-rpath,"$fw" -Wl,-rpath,"$flutter_fw" \
      "$dir"/*.o "$dir/main_$kind.obj" -o "$dir/camera_filter_$kind"
  done
  "$dir/camera_filter_full" 2>"$dir/full.err" || rc=1
  "$dir/camera_filter_full" refused 2>"$dir/abi.err" || rc=1
  "$dir/camera_filter_none" refused 2>"$dir/none.err" || rc=1
  if [ -n "${HOLLOW_CORE_LIB:-}" ]; then
    DYLD_INSERT_LIBRARIES="$HOLLOW_CORE_LIB" "$dir/camera_filter_none" real 2>"$dir/real.err" || rc=1
  fi
  if grep -h -A25 "AddressSanitizer" "$dir"/*.err; then rc=1; fi
done
exit $rc
