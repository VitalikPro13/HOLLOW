#!/usr/bin/env bash
# Room on a GitHub runner for F-Droid's image and one release build: about 30 GB.
set -euo pipefail
[ "${GITHUB_ACTIONS:-}" = true ] || { echo "free_disk: only on a GitHub runner" >&2; exit 1; }
sudo rm -rf /usr/local/lib/android /usr/share/dotnet /opt/ghc /usr/local/.ghcup /opt/hostedtoolcache/CodeQL /usr/share/swift
df -h /
