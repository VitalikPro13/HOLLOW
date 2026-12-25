#!/bin/bash
# Every binary in an iOS archive is built for the iPhone (platform 2) by Apple's linker
# (LC_ENCRYPTION_INFO): App Store Connect refuses anything else, after the upload.
#
#   bash scripts/check_ios_archive.sh build/ios/archive/Runner.xcarchive
set -euo pipefail

APPS="${1:?usage: $0 <Runner.xcarchive>}/Products/Applications"
[ -d "$APPS" ] || { echo "ERROR: no app in $1" >&2; exit 1; }
count=0; bad=0
while IFS= read -r bin; do
  file -b "$bin" | grep -q '^Mach-O' || continue
  count=$((count + 1))
  load="$(otool -l "$bin")"
  # A library with an old minimum (mdk) names its platform the older way.
  platform="$(awk '/LC_VERSION_MIN_IPHONEOS/{print 2} /LC_BUILD_VERSION/{f=1} f && $1=="platform"{print $2; f=0}' <<<"$load" | sort -u | tr '\n' ' ')"
  if [ "$platform" != "2 " ] || ! grep -q LC_ENCRYPTION_INFO <<<"$load"; then
    echo "ERROR: ${bin#"$APPS/"} is not an iPhone binary (platform ${platform:-none})" >&2
    bad=1
  fi
done < <(find "$APPS" -type f \( -perm -100 -o -path '*.framework/*' \) ! -name '*.plist')
[ "$count" -gt 0 ] || { echo "ERROR: no binaries in $APPS" >&2; exit 1; }
[ "$bad" = 0 ] || exit 1
echo "==> $count binaries, all built for the iPhone"
