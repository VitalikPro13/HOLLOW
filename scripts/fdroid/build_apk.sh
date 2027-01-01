#!/usr/bin/env bash
# Builds the unsigned F-Droid APKs, one per ABI, byte for byte as F-Droid builds them: in the
# image of their build server, under its paths, by the steps of com.anonlisten.hollow.yml.
# F-Droid publishes the APK we sign only when its own build is identical, so nothing here may
# depend on this machine. Needs an x86_64 Linux with docker and about 30 GB of disk.
#
#   scripts/fdroid/build_apk.sh OUTDIR [abi ...]     default: armeabi-v7a arm64-v8a x86_64
#
# Builds the COMMIT the checkout stands on, or the one of HOLLOW_FDROID_TAG, a tag the checkout
# holds; recipe and image are this checkout's either way, as F-Droid's are not the tag's.
# HOLLOW_FDROID_DOCKER_ARGS goes to `docker run`.
set -euo pipefail

die() { echo "build_apk: $*" >&2; exit 1; }
APPID=com.anonlisten.hollow
# The image of F-Droid's own CI, pinned: what it installs ends up in what Vitalii signs.
# The fdroidserver job of fdroid.yml takes the moving tag and shows when the two part.
IMAGE="registry.gitlab.com/fdroid/fdroidserver:buildserver-trixie@sha256:dee12d536b891127ee984a699ce6542486f652b740f9f8ed56a9fa5b9c8a2bf2"

if [ "${1:-}" != --inside ]; then
  OUT="${1:-}"; [ -n "$OUT" ] || die "usage: build_apk.sh OUTDIR [abi ...]"
  shift
  [ $# -gt 0 ] || set -- armeabi-v7a arm64-v8a x86_64
  ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
  [ -z "$(git -C "$ROOT" status --porcelain)" ] || die "uncommitted changes: they would not be in the APK"
  mkdir -p "$OUT" && OUT="$(cd "$OUT" && pwd)"
  # One commit with a real .git directory: a worktree's is a pointer the container cannot follow.
  SRC="$(mktemp -d)"
  trap 'rm -rf "$SRC"' EXIT
  git clone -q --depth 1 ${HOLLOW_FDROID_TAG:+--branch "$HOLLOW_FDROID_TAG"} "file://$ROOT" "$SRC/hollow"
  for abi in "$@"; do
    # A fresh container per ABI: F-Droid builds each version code in a fresh machine.
    # shellcheck disable=SC2086 # several arguments on purpose
    docker run --rm ${HOLLOW_FDROID_DOCKER_ARGS:-} -v "$SRC/hollow:/hollow:ro" -v "$ROOT/scripts/fdroid:/recipe:ro" -v "$OUT:/out" "$IMAGE" \
      bash /recipe/build_apk.sh --inside "$abi"
  done
  (cd "$OUT" && sha256sum ./*.apk)
  exit 0
fi

# ---- In the container, as root.
ABI="$2"
export ANDROID_HOME=/opt/android-sdk # as the image's provisioning sets it for a login
HOME_V=/home/vagrant # BUILD_HOME in fdroidserver
APP="$HOME_V/build/$APPID"
FLUTTER="$HOME_V/build/srclib/flutter"
START=$SECONDS

git config --system --add safe.directory '*'
# What this ABI's build block says, one file per field, joined as fdroidserver joins them.
STEPS="$(mktemp -d)"
python3 - "/recipe/$APPID.yml" "$ABI" "$FLUTTER" "$STEPS" <<'PY'
import sys, yaml
recipe, abi, flutter, out = sys.argv[1:]
want = f'app-{abi}-release.apk'
block, = [b for b in yaml.safe_load(open(recipe))['Builds'] if b['output'].endswith('/' + want)]
known = {'versionName', 'versionCode', 'commit', 'binary', 'srclibs', 'scanignore', 'scandelete',
         'sudo', 'output', 'rm', 'prebuild', 'build', 'ndk'}
if set(block) - known:
    sys.exit(f'build_apk: the recipe has fields this script does not run: {set(block) - known}')
for field, sep in (('sudo', '; '), ('prebuild', '; '), ('build', '; '), ('rm', '\n'), ('output', ''), ('ndk', '')):
    value = block[field]
    text = value if isinstance(value, str) else sep.join(value)
    text = text.replace('$$flutter$$', flutter)
    if '$$' in text:
        sys.exit(f'build_apk: unknown variable in {field}: {text}')
    open(f'{out}/{field}', 'w').write(text + '\n')
PY
step() { cat "$STEPS/$1"; }
# shellcheck source=scripts/fdroid/retry.sh
. /recipe/retry.sh

DEBIAN_FRONTEND=noninteractive retry bash -euxo pipefail -c "$(step sudo)"

mkdir -p "$HOME_V/build/srclib"
git clone -q /hollow "$APP"
# Only the pinned tag of the repository F-Droid's `flutter` srclib names.
# shellcheck source=/dev/null
. "$APP/scripts/toolchain_pins.env"
git init -q "$FLUTTER"
git -C "$FLUTTER" remote add origin https://github.com/flutter/flutter.git
retry git -C "$FLUTTER" fetch -q --depth 1 origin "refs/tags/$FLUTTER_VERSION:refs/tags/$FLUTTER_VERSION"
git -C "$FLUTTER" checkout -q "$FLUTTER_VERSION"
# F-Droid's tool stops at a path that is not there.
while read -r path; do [ -e "$APP/$path" ] || die "the recipe's rm names $path, which is not in the tree"; done < "$STEPS/rm"
(cd "$APP" && xargs -a "$STEPS/rm" rm -rf --)
chown -R vagrant "$HOME_V/build"

# The environment of fdroidserver's set_FDroidPopen_env, and no variable besides.
NDK="$ANDROID_HOME/ndk/$NDK_VERSION"
as_vagrant() {
  runuser -u vagrant -- env -i -C "$APP" HOME="$HOME_V" USER=vagrant LC_ALL=C.UTF-8 TERM=dumb \
    ANDROID_HOME="$ANDROID_HOME" ANDROID_SDK="$ANDROID_HOME" ANDROID_SDK_ROOT="$ANDROID_HOME" \
    ANDROID_NDK="$NDK" NDK="$NDK" ANDROID_NDK_HOME="$NDK" \
    PATH="$NDK:/usr/local/bin:/usr/bin:/bin:/usr/local/games:/usr/games:$ANDROID_HOME/tools:$ANDROID_HOME/platform-tools" \
    bash -euxo pipefail -c "$1"
}
retry as_vagrant "sdkmanager 'ndk;$(step ndk)'"
[ -d "$NDK" ] || die "NDK $(step ndk) of the recipe is not NDK_VERSION $NDK_VERSION"
as_vagrant "$(step prebuild)"
PREPARED=$SECONDS
# What the build itself holds in memory, and who holds it at the peak; the kernel's own peak
# counts the file cache too.
(
  max=0
  while sleep 5; do
    now="$(awk '$1 == "anon" { print int($2 / 1048576) }' /sys/fs/cgroup/memory.stat)"
    [ "$now" -gt "$max" ] || continue
    max="$now"
    echo "$max MiB, file cache not counted:" \
      "$(cat /proc/[0-9]*/status 2>/dev/null | awk '$1 == "Name:" { n = $2 } $1 == "RssAnon:" && $2 > 204800 { printf "%s %d, ", n, $2 / 1024 }')" > /tmp/peak-memory
  done
) &
SAMPLER=$!
as_vagrant "$(step build)"
kill "$SAMPLER" 2>/dev/null || true # Only a measurement: it may have died before us.

VERSION="$(sed -nE 's/^version: *([0-9.]+)\+.*/\1/p' "$APP/pubspec.yaml")"
# android_sign_release.ps1 takes this name and drops "-unsigned"; the recipe's `binary:` is the rest.
NAME="hollow-$VERSION-fdroid-$ABI-android-unsigned"
cp "$APP/$(step output)" "/out/$NAME.apk"
{
  echo "commit $(git -C "$APP" rev-parse HEAD)"
  echo "built $(date -u +%FT%TZ)"
  echo "commit time $(git -C "$APP" log -n1 --pretty=%ct)"
  echo "sha256 $(sha256sum "/out/$NAME.apk" | cut -d' ' -f1)"
  echo "bytes $(stat -c %s "/out/$NAME.apk")"
  echo "seconds before the scan $((PREPARED - START)), build $((SECONDS - PREPARED)), $(nproc) CPUs"
  echo "peak memory of the build $(cat /tmp/peak-memory 2>/dev/null || echo 'not measured')"
  echo "java $(java -version 2>&1 | head -1)"
  echo "$(gcc --version | head -1); $(make --version | head -1); perl $(perl -e 'print $^V')"
  grep -h Pkg.Revision "$ANDROID_HOME"/{build-tools,platforms,ndk,cmake}/*/source.properties --with-filename
} > "/out/$NAME.txt"
# The host user owns what it asked for.
chown "$(stat -c %u:%g /out)" "/out/$NAME".*
cat "/out/$NAME.txt"
