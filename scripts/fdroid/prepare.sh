#!/usr/bin/env bash
# Turns a checkout into the source of the F-Droid build: no Firebase and no
# Google services plugin. Then build with
#   flutter pub get --enforce-lockfile
#   flutter build apk --release --dart-define=HOLLOW_FDROID=true
#
#   scripts/fdroid/prepare.sh [checkout]    (default: the one it stands in)
#
# It EDITS the tree: run it in a copy, never where you work. A second run changes
# nothing. A line it expects and does not find ends it non-zero, so a pubspec or
# Gradle edit can never slip Firebase into F-Droid. Nothing is written before
# every file was found as expected.
#
# Only bash, awk, grep, cmp, ls, dirname, cp, mv and rm: it runs on F-Droid's
# build machine.
set -euo pipefail

ROOT="${1:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)}"
cd "$ROOT"

MARK='hollow.fdroid=true'

# The pubspec dependencies that go.
DROP_DIRECT='firebase_core firebase_messaging'
# What only those pull in. pubspec.lock loses them too, so every other package
# keeps the version and hash Hollow ships (guard: fdroid_variant_guard_test).
DROP_TRANSITIVE='_flutterfire_internals firebase_core_platform_interface firebase_core_web firebase_messaging_platform_interface firebase_messaging_web'

# The one file that imports them, and what takes its place.
LINK='lib/src/core/push/fcm_link.dart'
TWIN='lib/src/core/push/fcm_link_fdroid.dart'

# Tests of the real Firebase link.
DROP_TESTS='test/fcm_link_test.dart test/fcm_background_start_test.dart'

PLAY_GRADLE='android/app/play-services.gradle'

# What Google brings to Android closed, by group or by artifact name (guard:
# fdroid_variant_guard_test reads this same pattern).
GOOGLE='com\.google\.(gms|firebase|mlkit|android\.(gms|play))|billingclient|play-services|google-services|firebase'

die() { echo "fdroid prepare: $*" >&2; exit 1; }

# Files with a new version waiting beside them.
STAGED=''
cleanup() { local f; for f in $STAGED; do rm -f "$f.fdroid-new"; done; }
trap cleanup EXIT

stage() { # file, what, awk program (exits 3 when what it drops is not there)
    local src="$1"
    [ -f "$1.fdroid-new" ] && src="$1.fdroid-new"
    awk "$3" "$src" > "$1.fdroid-tmp" || { rm -f "$1.fdroid-tmp"; die "$1: no $2"; }
    mv "$1.fdroid-tmp" "$1.fdroid-new"
    case " $STAGED " in *" $1 "*) ;; *) STAGED="$STAGED $1" ;; esac
}

# The proof, run after every pass: nothing is left where a build reads it.
check() {
    local hits
    cmp -s "$LINK" "$TWIN" || die "$LINK is not its F-Droid twin"
    hits=$(grep -nE '^[^#]*(firebase|flutterfire)' pubspec.yaml pubspec.lock || true)
    [ -z "$hits" ] || die "still in the packages: $hits"
    hits=$(grep -rnE "^(import|export) .*package:firebase" --include='*.dart' \
        $(ls -d lib integration_test test 2>/dev/null) || true)
    [ -z "$hits" ] || die "still imported: $hits"
    # Only a line that is a comment from its start is passed over, as F-Droid's
    # own scanner does. The one line left names the file that is gone.
    hits=$(grep -rniE "$GOOGLE" --include='*.gradle' --include='*.kts' \
        --include='*.properties' --include='*.toml' \
        $(ls -d android packages/*/android rust_builder/android 2>/dev/null) |
        grep -vE '^[^:]*:[0-9]+: *(//|#)' |
        grep -vE '^android/app/build\.gradle\.kts:[0-9]+: *apply\(from = "play-services\.gradle(\.kts)?"\)$' ||
        true)
    [ -z "$hits" ] || die "still in Gradle: $hits"
    [ ! -e "$PLAY_GRADLE" ] || die "$PLAY_GRADLE is still there"
}

for f in pubspec.yaml pubspec.lock android/settings.gradle.kts android/app/build.gradle.kts \
    android/gradle.properties "$LINK" "$TWIN"; do
    [ -f "$f" ] || die "$f is missing: not a Hollow checkout?"
done

if grep -qxF "$MARK" android/gradle.properties; then
    check
    echo "fdroid prepare: already done"
    exit 0
fi

# The recipe may have deleted it already.
grep -qF 'apply(from = "play-services.gradle")' android/app/build.gradle.kts ||
    die "android/app/build.gradle.kts: does not apply play-services.gradle"

for name in $DROP_DIRECT; do
    # The comment lines right above a dependency are about it and go along.
    stage pubspec.yaml "dependency $name" '
        /^  #/ { held = held $0 "\n"; next }
        /^  '"$name"':/ { held = ""; found = 1; next }
        { printf "%s", held; held = ""; print }
        END { printf "%s", held; if (!found) exit 3 }'
done
for name in $DROP_DIRECT $DROP_TRANSITIVE; do
    stage pubspec.lock "package $name" '
        /^  [^ ]/ || /^[^ ]/ { out = ($0 == "  '"$name"':"); if (out) found = 1 }
        !out { print }
        END { if (!found) exit 3 }'
done
stage android/settings.gradle.kts 'google-services plugin' '
    /^ *id\("com\.google\.gms\.google-services"\)/ { found = 1; next }
    { print }
    END { if (!found) exit 3 }'

# Everything was there, so now it is written. The mark goes last: a run that
# died in between never counts as done.
for f in $STAGED; do mv "$f.fdroid-new" "$f"; done
cp "$TWIN" "$LINK"
rm -f "$PLAY_GRADLE" $DROP_TESTS
printf '\n# Written by scripts/fdroid/prepare.sh: no Google push in this build.\n%s\n' \
    "$MARK" >> android/gradle.properties
check
echo "fdroid prepare: done"
