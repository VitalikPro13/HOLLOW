#!/bin/bash
# Builds libhollow_core.a for the `hollow_core` framework target in
# ios/Runner.xcodeproj and macos/Runner.xcodeproj (no CocoaPods, no Swift
# package: SwiftPM cannot run cargo). Xcode's own variables pick the slices
# (PLATFORM_NAME, ARCHS) and debug or release (CONFIGURATION, flavors included).
# Any failure fails the Xcode build; the previous library is deleted first, so
# a build that produced nothing can never link an old one.
set -euo pipefail

BASEDIR=$(cd "$(dirname "$0")" ; pwd -P)

# Xcode's toolchain on PATH breaks compiling the Dart build tool.
NEW_PATH=$(echo "$PATH" | tr ":" "\n" | grep -v "Contents/Developer/" | tr "\n" ":")
export PATH=${NEW_PATH%?}

OUT="$BUILT_PRODUCTS_DIR/libhollow_core.a"
rm -f "$OUT"

export CARGOKIT_DARWIN_PLATFORM_NAME=$PLATFORM_NAME
export CARGOKIT_DARWIN_ARCHS=$ARCHS
export CARGOKIT_CONFIGURATION=$CONFIGURATION
export CARGOKIT_MANIFEST_DIR="$BASEDIR/../../rust/hollow_core"
export CARGOKIT_TARGET_TEMP_DIR=$TARGET_TEMP_DIR
export CARGOKIT_OUTPUT_DIR=$BUILT_PRODUCTS_DIR
export CARGOKIT_TOOL_TEMP_DIR=$TARGET_TEMP_DIR/build_tool
export CARGOKIT_ROOT_PROJECT_DIR=$SRCROOT

for env_file in "$SRCROOT/Flutter/ephemeral/flutter_export_environment.sh" \
                "$SRCROOT/Flutter/flutter_export_environment.sh"; do
  if [[ -f "$env_file" ]]; then
    # shellcheck disable=SC1090
    source "$env_file"
  fi
done

bash "$BASEDIR/run_build_tool.sh" build-pod

if [[ ! -s "$OUT" ]]; then
  echo "error: cargokit finished without producing $OUT" >&2
  exit 1
fi
