#!/bin/bash
# Every binary in an iOS archive is built for the iPhone (platform 2) by Apple's linker
# (LC_ENCRYPTION_INFO): App Store Connect refuses anything else, after the upload. And none
# of them is the closed MDK video library or fvp, its plugin: an iPhone plays video itself.
#
#   bash scripts/check_ios_archive.sh build/ios/archive/Runner.xcarchive
set -euo pipefail

APPS="${1:?usage: $0 <Runner.xcarchive>}/Products/Applications"
[ -d "$APPS" ] || { echo "ERROR: no app in $1" >&2; exit 1; }
mdk="$(find "$APPS" -iname '*mdk*' -o -iname '*fvp*' | sort)"
[ -z "$mdk" ] || { echo "ERROR: MDK in the iPhone app:" >&2; echo "$mdk" >&2; exit 1; }
count=0; bad=0
while IFS= read -r bin; do
  file -b "$bin" | grep -q '^Mach-O' || continue
  count=$((count + 1))
  # Linked, or built in: the plugin's class keeps its name in a stripped binary.
  links="$(otool -L "$bin" | tail -n +2)"
  if grep -qiE 'mdk|fvp' <<<"$links" || grep -aq FvpPlugin "$bin"; then
    echo "ERROR: ${bin#"$APPS/"} brings MDK to the iPhone app" >&2
    bad=1
  fi
  load="$(otool -l "$bin")"
  # A library with an old minimum names its platform the older way.
  platform="$(awk '/LC_VERSION_MIN_IPHONEOS/{print 2} /LC_BUILD_VERSION/{f=1} f && $1=="platform"{print $2; f=0}' <<<"$load" | sort -u | tr '\n' ' ')"
  if [ "$platform" != "2 " ] || ! grep -q LC_ENCRYPTION_INFO <<<"$load"; then
    echo "ERROR: ${bin#"$APPS/"} is not an iPhone binary (platform ${platform:-none})" >&2
    bad=1
  fi
done < <(find "$APPS" -type f \( -perm -100 -o -path '*.framework/*' \) ! -name '*.plist')
[ "$count" -gt 0 ] || { echo "ERROR: no binaries in $APPS" >&2; exit 1; }
[ "$bad" = 0 ] || exit 1
echo "==> $count binaries, all built for the iPhone, none of them MDK"
