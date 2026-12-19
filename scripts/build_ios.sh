#!/bin/bash
# Hollow iOS release archive on the Mac mini (Vitalik's local flow): pub get, pods,
# `flutter build ipa`, then the archive opens in Xcode's Organizer for the upload to
# App Store Connect. The GitHub flow (no secrets on the build machine) is
# scripts/build_ios_release.sh in .github/workflows/release-apple.yml.
#
#   bash scripts/build_ios.sh
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT_DIR"

VERSION="$(sed -n 's/^version: *//p' pubspec.yaml)"
echo "==> Hollow iOS $VERSION"

# A Dependabot pub bump once moved the lockfile under an Apple release.
flutter pub get --enforce-lockfile
(cd ios && pod install)
flutter build ios --config-only --release
bash scripts/apple_spm_resolve.sh ios

flutter build ipa --release

# Generated.xcconfig is what the archive was stamped with; a stale one once
# shipped the previous version's number.
CONFIG=ios/Flutter/Generated.xcconfig
NAME="$(sed -n 's/^FLUTTER_BUILD_NAME=//p' "$CONFIG")"
NUMBER="$(sed -n 's/^FLUTTER_BUILD_NUMBER=//p' "$CONFIG")"
if [ "$NAME+$NUMBER" != "$VERSION" ]; then
  echo "ERROR: the archive says $NAME ($NUMBER), pubspec.yaml says $VERSION" >&2
  exit 1
fi
echo "==> archive $NAME ($NUMBER)"

open build/ios/archive/Runner.xcarchive
