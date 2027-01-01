#!/usr/bin/env bash
# Prints the commit a run of fdroid.yml builds: the one it runs on, or a release tag's, which
# this fetches. F-Droid keeps the recipe apart from the tag, so a recipe fixed after the
# release still has to build the release's own source.
#
#   scripts/fdroid/source_commit.sh [tag]
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
TAG="${1:-}"
[ -n "$TAG" ] || exec git rev-parse HEAD
[[ "$TAG" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-beta)?$ ]] || { echo "source_commit: '$TAG' is not a release tag" >&2; exit 1; }
git fetch -q --depth 1 origin "refs/tags/$TAG:refs/tags/$TAG"
git rev-parse "refs/tags/$TAG^{commit}"
