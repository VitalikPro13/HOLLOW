#!/usr/bin/env bash
# Builds one ABI with F-Droid's own tool, the way the "fdroid build" job of fdroiddata's CI
# does, for comparison with build_apk.sh: it clones the repository by its URL, scans the
# source and checks the version code. Runs as root in a fresh container of their image.
#
#   docker run --rm -v CHECKOUT:/hollow:ro -v OUTDIR:/out IMAGE \
#     bash /hollow/scripts/fdroid/fdroidserver_build.sh REPO_URL COMMIT ABI
set -euxo pipefail
REPO="$1" COMMIT="$2" ABI="$3"
APPID=com.anonlisten.hollow
# shellcheck source=scripts/fdroid/retry.sh
. /hollow/scripts/fdroid/retry.sh
# fdroidserver's master of Dec 16 2026.
FDROIDSERVER=08c94c9e0062da004b841727164a55301127d07b

export ANDROID_HOME=/opt/android-sdk
# shellcheck source=/dev/null
. /etc/profile.d/bsenv.sh
H=/home/vagrant S=/home/vagrant/fdroidserver
retry apt-get update
retry apt-get dist-upgrade -y
retry sdkmanager platform-tools 'build-tools;31.0.0'
rm -rf "$S"
git init -q "$S"
retry git -C "$S" fetch -q --depth 1 https://gitlab.com/fdroid/fdroidserver.git "$FDROIDSERVER"
git -C "$S" checkout -q FETCH_HEAD

cd "$H"
mkdir -p metadata srclibs tmp unsigned logs build
printf 'RepoType: git\nRepo: https://github.com/flutter/flutter.git\n' > srclibs/flutter.yml
# The recipe as committed, for this commit: its version, no published APK to compare with.
# The commit's own version: the checkout at /hollow may be a later one.
V="$(mktemp -d)"
git init -q "$V"
git -C "$V" remote add origin "$REPO"
git -C "$V" config remote.origin.promisor true
git -C "$V" config remote.origin.partialclonefilter blob:none
retry git -C "$V" fetch -q --depth 1 origin "$COMMIT"
retry git -C "$V" checkout -q FETCH_HEAD -- pubspec.yaml
CODE="$(python3 - "$REPO" "$COMMIT" "$ABI" "/hollow/scripts/fdroid/$APPID.yml" "metadata/$APPID.yml" "$V/pubspec.yaml" <<'PY'
import re, sys, yaml
repo, commit, abi, recipe, out, pubspec = sys.argv[1:]
name, code = re.search(r'^version: *([0-9.]+)\+([0-9]+)', open(pubspec).read(), re.M).groups()
app = yaml.safe_load(open(recipe))
block, = [b for b in app['Builds'] if b['output'].endswith(f'/app-{abi}-release.apk')]
del block['binary'], app['AllowedAPKSigningKeys']
block.update(versionName=name, versionCode=10 * int(code) + block['versionCode'] % 10, commit=commit)
app.update(Repo=repo, Builds=[block], CurrentVersion=name, CurrentVersionCode=block['versionCode'])
yaml.safe_dump(app, open(out, 'w'), sort_keys=False)
print(block['versionCode'])
PY
)"
chown -R vagrant "$H"

START=$SECONDS
STATUS=0
as_vagrant() {
  runuser -u vagrant -- env HOME="$H" PATH="$S:$PATH" PYTHONPATH="$S:$S/examples" PYTHONUNBUFFERED=true "$@"
}
# On the server the sources of the srclibs are there before the build starts.
retry as_vagrant fdroid fetchsrclibs --verbose "$APPID:$CODE"
as_vagrant fdroid build --verbose --test --refresh-scanner --scan-binary --on-server --no-tarball "$APPID:$CODE" || STATUS=$?
echo "commit $COMMIT" > "/out/fdroidserver-$ABI.txt"
echo "fdroid build: exit $STATUS after $((SECONDS - START)) s, peak memory $(($(cat /sys/fs/cgroup/memory.peak || echo 0) / 1048576)) MiB with file cache" \
  | tee -a "/out/fdroidserver-$ABI.txt"
[ "$STATUS" = 0 ] || exit "$STATUS"
cp "tmp/${APPID}_$CODE.apk" "/out/fdroidserver-$ABI-unsigned.apk"
sha256sum "/out/fdroidserver-$ABI-unsigned.apk" | tee -a "/out/fdroidserver-$ABI.txt"
chown "$(stat -c %u:%g /out)" /out/fdroidserver-*
