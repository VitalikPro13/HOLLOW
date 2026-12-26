#!/bin/bash
# Hollow: Android release build on a Mac, the twin of build_release.ps1 step 6.
#
#   bash scripts/build_android_release.sh             build, then sign (asks for the password)
#   bash scripts/build_android_release.sh --unsigned  build only
#
# Leaves installer/Output/hollow-<ver>-android.apk, or -android-unsigned.apk with
# --unsigned. The release keystore's password is typed into android_sign_release.ps1 and
# nowhere else, so an agent runs this with --unsigned and Vitalik signs in his own
# terminal. scripts/release.local.env names the key files: ANDROID_RELEASE_KEYSTORE,
# ANDROID_RELEASE_KEY_ALIAS, ANDROID_LINEAGE.
set -euo pipefail

# Gradle and its plugins never see a password somebody left in the environment.
unset HOLLOW_ANDROID_RELEASE_KS_PASS
cd "$(dirname "$0")/.."
ROOT="$PWD"

SIGN=1
case "${1:-}" in
  '') ;;
  --unsigned) SIGN=0 ;;
  *) echo "usage: $0 [--unsigned]" >&2; exit 2 ;;
esac
# Before the build: a run that cannot ask for the password stops here, not after Gradle.
if [ "$SIGN" = 1 ] && [ ! -t 0 ]; then
  echo "ERROR: signing asks for the keystore password: run this in your own terminal, or pass --unsigned" >&2; exit 1
fi
command -v pwsh > /dev/null || { echo "ERROR: PowerShell (pwsh) is missing: brew install powershell" >&2; exit 1; }

VERSION="$(sed -nE 's/^version:[[:space:]]*([0-9]+\.[0-9]+\.[0-9]+).*/\1/p' pubspec.yaml | head -n 1)"
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "ERROR: no X.Y.Z version in pubspec.yaml" >&2; exit 1; }
OUT="$ROOT/installer/Output"
UNSIGNED="$OUT/hollow-$VERSION-android-unsigned.apk"
BUILT="$ROOT/build/app/outputs/flutter-apk/app-release.apk"
LOG="$ROOT/build/build_apk.log"
mkdir -p "$OUT" "$ROOT/build"

# A failed run never leaves an earlier APK under this release's name, and an edited pin
# file stops the run before the build.
ROOT="$ROOT" OUT="$OUT" VERSION="$VERSION" pwsh -NoProfile -Command '
  $ErrorActionPreference = "Stop"
  . (Join-Path $env:ROOT "scripts/android_signing.ps1")
  $null = Remove-AndroidReleaseOutputs $env:OUT $env:VERSION
  if (-not (Read-CommittedAndroidPins $env:ROOT).New) { throw "no release key is pinned in android/signing_pins.txt" }
'
rm -f "$BUILT"

flutter pub get --enforce-lockfile
flutter build apk --release 2>&1 | tee "$LOG"
# Gradle packages the previous libhollow_core.so when the Rust build fails and still says Built.
if grep -E '^SEVERE:|error occurred in cc-rs|warning: build failed' "$LOG" | head -n 3 | grep .; then
  echo "ERROR: the Rust build failed; the APK may carry a stale core. Log: $LOG" >&2; exit 1
fi
[ -f "$BUILT" ] || { echo "ERROR: no APK at $BUILT" >&2; exit 1; }
pwsh -NoProfile -File scripts/android_compile_sdk_check.ps1 -Repo "$ROOT"
pwsh -NoProfile -File scripts/android_openssl_check.ps1 -Repo "$ROOT" -Apk "$BUILT"

cp "$BUILT" "$UNSIGNED"
if [ "$SIGN" = 0 ]; then
  echo "APK built UNSIGNED: $UNSIGNED"
  echo "Sign it in your own terminal: pwsh scripts/android_sign_release.ps1 $UNSIGNED"
  exit 0
fi
pwsh -NoProfile -File scripts/android_sign_release.ps1 "$UNSIGNED"
