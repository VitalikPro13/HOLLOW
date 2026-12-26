#!/bin/bash
# Deletes native-asset hook builds (webcrypto's CMake trees) made against an Apple SDK
# that is gone. CMake keeps the old SDK path after an Xcode update, and ios.toolchain.cmake
# then falls back to the Mac SDK without an error: the 0.15.3 archive carried a Mac
# Catalyst webcrypto, which only App Store Connect refused.
#
#   bash scripts/drop_stale_apple_hook_caches.sh
set -euo pipefail
cd "$(dirname "$0")/.."

[ -d .dart_tool/hooks_runner ] || exit 0
find .dart_tool/hooks_runner -name CMakeCache.txt | while IFS= read -r cache; do
  sdk="$(sed -n 's/^CMAKE_OSX_SYSROOT:INTERNAL=//p' "$cache")"
  if [ -n "$sdk" ] && [ ! -d "$sdk" ]; then
    echo "==> dropping a hook build for a missing SDK: $(basename "$sdk") ($(dirname "$cache"))"
    # shared/<package>/build/<hash> holds the build, <package>/<hash> its "up to date" record.
    build="$(dirname "$cache")"
    package="$(basename "$(dirname "$(dirname "$build")")")"
    rm -rf "$build" ".dart_tool/hooks_runner/$package/$(basename "$build")"
  fi
done
