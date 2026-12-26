#!/bin/bash
# Resolves the Apple app's Swift packages from the committed lock only.
#
#   bash scripts/apple_spm_resolve.sh ios|macos
#
# Run after `flutter build <platform> --config-only` (which writes the plugin
# package Xcode resolves) and before the build. A plugin's Package.swift names
# version RANGES and branches (firebase-ios-sdk `from:`, file_picker's DK*
# packages at a branch), so without this a fresh machine builds whatever those
# point at today. A lock that no longer fits the manifests fails here instead
# of re-resolving; release-apple.yml then diffs the file ("Locks unchanged").
set -euo pipefail

PLATFORM="${1:-}"
case "$PLATFORM" in
  ios|macos) ;;
  *) echo "usage: $0 ios|macos" >&2; exit 2 ;;
esac

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
LOCK="$ROOT_DIR/$PLATFORM/Runner.xcworkspace/xcshareddata/swiftpm/Package.resolved"
[ -f "$LOCK" ] || { echo "ERROR: ${LOCK#"$ROOT_DIR"/} missing: the Swift package lock is committed" >&2; exit 1; }

echo "==> Swift packages from ${LOCK#"$ROOT_DIR"/}"
xcodebuild -resolvePackageDependencies \
  -workspace "$ROOT_DIR/$PLATFORM/Runner.xcworkspace" -scheme Runner \
  -onlyUsePackageVersionsFromResolvedFile
