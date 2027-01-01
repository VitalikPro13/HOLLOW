#!/bin/bash
# Checks that every commit in a range has a Conventional Commits header in the
# form comrules asks for: `type(scope)!: Capitalized imperative subject`, the
# whole line 72 characters or less, no trailing period.
#
#   bash scripts/check_commit_headers.sh <rev-range>     e.g. origin/main..HEAD
#   bash scripts/check_commit_headers.sh --line "<subject>"   (one header, for tests)
#
# Merge commits are skipped (git writes their subjects). So is any commit whose
# tree does not hold this script: it was made before the convention existed, and
# a branch started before it can still merge without rewriting signed history.
set -euo pipefail

TYPES='feat|fix|perf|refactor|test|docs|ci|build|chore|revert'
# Keep in step with the scope list in the comrules skill.
SCOPES='relay|forwarder|push|turn|auth|identity|roster|devices|crypto|mls|olm|crdt|sync|storage|vault|servers|channels|messages|chat|split|dm|friends|calls|voice|share|media|files|assets|profiles|notifications|ui|settings|mobile|windows|linux|macos|android|ios|updater|release|fleet|harness|fuzz|deps|legal|website'
SELF=scripts/check_commit_headers.sh

# Prints why <subject> is refused, or nothing.
judge() {
  local s=$1
  if [ "${#s}" -gt 72 ]; then
    echo "longer than 72 characters (${#s})"
    return
  fi
  if ! [[ $s =~ ^($TYPES)(\(([a-z-]+)\))?(!)?:\ (.+)$ ]]; then
    echo "not '<type>(<scope>)!: <subject>' with a type from: ${TYPES//|/ }"
    return
  fi
  local scope=${BASH_REMATCH[3]} subject=${BASH_REMATCH[5]}
  if [ -n "$scope" ] && ! [[ $scope =~ ^($SCOPES)$ ]]; then
    echo "unknown scope '$scope' (add it to comrules and this script together)"
    return
  fi
  if [[ $subject =~ ^[a-z] ]]; then
    echo "subject starts in lowercase"
    return
  fi
  if [[ $subject =~ \.$ ]]; then
    echo "subject ends with a period"
    return
  fi
}

if [ "${1:-}" = "--line" ]; then
  why=$(judge "${2:-}")
  [ -z "$why" ] && exit 0
  echo "$why"
  exit 1
fi

range=${1:?usage: check_commit_headers.sh <rev-range> | --line <subject>}
bad=0
checked=0
while read -r sha; do
  [ -n "$sha" ] || continue
  git cat-file -e "$sha:$SELF" 2>/dev/null || continue
  subject=$(git log -1 --format=%s "$sha")
  checked=$((checked + 1))
  why=$(judge "$subject")
  if [ -n "$why" ]; then
    echo "::error::${sha:0:9} \"$subject\": $why"
    bad=$((bad + 1))
  fi
done < <(git rev-list --no-merges "$range")

echo "checked $checked commit header(s), $bad refused"
[ "$bad" -eq 0 ]
