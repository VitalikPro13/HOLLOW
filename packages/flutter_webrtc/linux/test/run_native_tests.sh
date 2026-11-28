#!/usr/bin/env bash
# Builds and runs texture_registrar_race_test.cc under ThreadSanitizer (race,
# events, order, winrenderer, runner) and AddressSanitizer (lifetime, renderer,
# firstframe, vector, string). Needs clang++ and GLib (Linux: pkg-config glib-2.0
# gio-2.0; macOS: Homebrew glib). Exit 0 = every mode passed. Extra compiler
# flags (e.g. -DHOLLOW_OLD_CALLER) ride CXXFLAGS_EXTRA; WRAPPER_DIR,
# COMMON_DIR, LINUX_DIR and LIBWEBRTC_INCLUDE point at another copy of the
# sources under test; MODES picks modes. ASan runs LeakSanitizer on Linux with
# no suppressions: a leak fails its mode.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
plugin="$(cd "$here/../.." && pwd)"
wrapper="${WRAPPER_DIR:-$plugin/linux/flutter}"
common="${COMMON_DIR:-$plugin/common/cpp}"
linux="${LINUX_DIR:-$plugin/linux}"
libwebrtc="${LIBWEBRTC_INCLUDE:-$plugin/third_party/libwebrtc/include}"
out="${OUT_DIR:-$(mktemp -d)}"
cxx="${CXX:-clang++}"

if command -v pkg-config >/dev/null 2>&1 && pkg-config --exists glib-2.0 gio-2.0; then
  glib_cflags="$(pkg-config --cflags glib-2.0 gobject-2.0 gio-2.0)"
  glib_libs="$(pkg-config --libs glib-2.0 gobject-2.0 gio-2.0)"
else
  brew_prefix="${BREW_PREFIX:-/opt/homebrew}"
  glib_cflags="-I$brew_prefix/include/glib-2.0 -I$brew_prefix/lib/glib-2.0/include -I$brew_prefix/include"
  glib_libs="-L$brew_prefix/lib -lglib-2.0 -lgobject-2.0 -lgio-2.0 -Wl,-rpath,$brew_prefix/lib"
fi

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

build thread "$out/registrar_tsan"
build address "$out/registrar_asan"

status=0
all_modes="race lifetime events order renderer firstframe winrenderer runner vector string"
for mode in ${MODES:-$all_modes}; do
  case "$mode" in
    lifetime|renderer|firstframe|vector|string) binary=registrar_asan ;;
    *) binary=registrar_tsan ;;
  esac
  set -- "$binary" "$mode"
  echo "== $2"
  if ! TSAN_OPTIONS="halt_on_error=1 second_deadlock_stack=1" \
       ASAN_OPTIONS="halt_on_error=1 alloc_dealloc_mismatch=1" \
       "$out/$1" "$2"; then
    echo "FAILED: $2"
    status=1
  fi
done
exit $status
