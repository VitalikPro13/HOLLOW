#!/usr/bin/env bash
# Runs a tree's full suites on GitHub's runners through the two test repos (Vitalik, Dec 25 2026).
#
#   bash scripts/ci_remote.sh public|private <worktree> <run name> [--rust N] [--dart N] [--may-be-seen] [--dry-run]
#   bash scripts/ci_remote.sh public <worktree> <run name> --fdroid [--may-be-seen] [--dry-run]
#
# Pushes ONE commit without history: the files of the worktree's HEAD, plus ci_remote/suite.yml, the one workflow that listens to run/<name>.
# N = runners per suite (default 20 and 12; private 8 and 4; 0 skips it).
# --fdroid builds and compares the F-Droid APKs instead of running the suites: the branch is
# fdroid-run/<name>, which only the tree's own .github/workflows/fdroid.yml listens to.
#
# public (hollow-testing, free): a push there is PUBLISHED for good, a force-push erases nothing.
# It is refused when the tree names a HOL-SEC number that HOLLOW's own main on GitHub does not, and
# when it holds ANY commit public main lacks, until a session's lead has read that list and
# says --may-be-seen: a fix can be secret without a number, and the storage epic is under embargo.
# private (hollow-testing-private): only when Vitalik asks; a run takes over $1 of Pro's $18 a month.
# Security fixes and embargoed work are normally tested on the Mac and the PC.
set -euo pipefail
die() { echo "ci_remote: $*" >&2; exit 2; }

kind=${1:-}; tree=${2:-}; name=${3:-}; [ -n "$name" ] || die "usage: ci_remote.sh public|private <worktree> <run name>"
shift 3
rust=20 dart=12 dry=0 seen=0 set_r=0 set_d=0 fdroid=0
while [ $# -gt 0 ]; do
  case $1 in
    --rust) rust=$2 set_r=1; shift 2 ;; --dart) dart=$2 set_d=1; shift 2 ;; --dry-run) dry=1; shift ;; --may-be-seen) seen=1; shift ;; --fdroid) fdroid=1; shift ;; *) die "unknown option $1" ;;
  esac
done
[[ $name =~ ^[a-z0-9._-]+$ ]] || die "run name: a-z 0-9 . _ -"
[ $((rust + dart)) -gt 0 ] && [ $((rust + dart)) -le 35 ] || die "1 to 35 runners (GitHub Pro allows 40 jobs at once)"
case $kind in
  public) repo=hollow-testing ;; private) repo=hollow-testing-private; [ "$set_r" = 1 ] || rust=8; [ "$set_d" = 1 ] || dart=4 ;; *) die "public or private" ;;
esac
branch=run/$name
if [ "$fdroid" = 1 ]; then
  [ "$kind" = public ] || die "--fdroid is public only: twelve builds would cost several dollars in the private repo"
  branch=fdroid-run/$name
fi
here=$(cd "$(dirname "$0")" && pwd)
owner=VitalikPro13

ids() { grep -hoE 'HOL-SEC-[0-9]+' | sort -u; }
index=$(mktemp -d)/index
trap 'rm -rf "$(dirname "$index")"' EXIT
g() { GIT_INDEX_FILE=$index git -C "$tree" "$@"; }
# HEAD alone travels. A loose file would be published with the rest, or left out of a run that
# claims to have tested it, so a tree that has one is refused in both repos.
loose=$(git -C "$tree" status --short -- . ':(exclude).team')
[ -z "$loose" ] || { echo "$loose" | head -20 >&2; die "NOT pushed: uncommitted or untracked files. Commit them, or use: git worktree add --detach <dir> <commit>"; }
g read-tree HEAD
# Guard tests read HOLLOW's own workflows, so they stay: none of them listens to run/**, and
# schedules and Dependabot follow the default branch, which holds nothing but a note.
blob() { git -C "$tree" hash-object -w --stdin; }
if [ "$fdroid" = 0 ]; then
  g update-index --add --cacheinfo "100644,$(blob <"$here/ci_remote/suite.yml"),.github/workflows/suite.yml"
  g update-index --add --cacheinfo "100644,$(printf '{"rust":%d,"dart":%d}\n' "$rust" "$dart" | blob),.ci_remote.json"
fi
made=$(g write-tree)

if [ "$kind" = public ]; then
  git -C "$tree" fetch -q "https://github.com/$owner/HOLLOW.git" main
  known=$(git -C "$tree" grep -hoIE 'HOL-SEC-[0-9]+' FETCH_HEAD -- . | ids)
  new=$(comm -13 <(echo "$known") <(git -C "$tree" grep -hoIE 'HOL-SEC-[0-9]+' "$made" -- . | ids))
  [ -z "$new" ] || die "NOT pushed: unpublished security numbers in this tree: $(echo $new). Use private."
  ahead=$(git -C "$tree" log --oneline FETCH_HEAD..HEAD)
  if [ -n "$ahead" ]; then
    echo "ci_remote: commits public main does not have:"; echo "$ahead" | sed 's/^/  /'
    [ "$seen" = 1 ] || die "NOT pushed: read that list. Secret fix, embargoed work or a private name in it = use private. Else repeat with --may-be-seen"
  fi
fi

commit=$(git -C "$tree" commit-tree "$made" -m "test: Run $name")
what="$rust Rust and $dart Dart runners"
[ "$fdroid" = 0 ] || what="F-Droid builds"
echo "ci_remote: $repo $branch, $what, tree ${made:0:12}"
[ "$dry" = 1 ] && exit 0
git -C "$tree" push -q --force "https://github.com/$owner/$repo.git" "$commit:refs/heads/$branch"
echo "ci_remote: https://github.com/$owner/$repo/actions"
