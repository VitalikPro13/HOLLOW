#!/usr/bin/env bash
# The two halves of the F-Droid build, as com.anonlisten.hollow.yml calls them on F-Droid's
# build machine. They live here and not in the recipe because F-Droid copies the last build
# block for every new tag: a changed step then travels with the tag that needs it.
#
#   scripts/fdroid/build.sh fetch <flutter checkout>        before F-Droid scans the source
#   scripts/fdroid/build.sh apk <flutter checkout> <abi>    after it
#
# It EDITS the tree (prepare.sh): for a copy, never where you work. To build an APK
# yourself, use build_apk.sh, which runs this in F-Droid's image.
set -euo pipefail

die() { echo "fdroid build: $*" >&2; exit 1; }

cd "$(dirname "${BASH_SOURCE[0]}")/../.."
# shellcheck source=scripts/toolchain_pins.env
. scripts/toolchain_pins.env
# shellcheck source=scripts/fdroid/retry.sh
. scripts/fdroid/retry.sh
STEP="${1:-}" FLUTTER="${2:-}/bin/flutter"
[ -x "$FLUTTER" ] || die "usage: build.sh fetch|apk <flutter checkout> [abi]"

# In the tree, so that the scanner reads every package that goes into the APK.
export PUB_CACHE="$PWD/.pub-cache"
export FLUTTER_SUPPRESS_ANALYTICS=true
# webcrypto's build looks for cmake and ninja here and nowhere else in this SDK.
export PATH="$ANDROID_HOME/cmake/$CMAKE_VERSION/bin:$PATH"

case "$STEP" in
  fetch)
    git -C "$2" checkout -q -f "$FLUTTER_VERSION"
    [ "$(git -C "$2" rev-parse HEAD)" = "$FLUTTER_COMMIT" ] || die "Flutter $FLUTTER_VERSION is not $FLUTTER_COMMIT"
    bash scripts/fdroid/prepare.sh
    # Without it a missing rustup makes cargokit download ready-made libraries.
    echo 'use_precompiled_binaries: false' > cargokit_options.yaml
    # These two copies know only a channel; ours reads HOLLOW_RUST_TOOLCHAIN.
    for p in super_native_extensions irondash_engine_context; do
      f="packages/$p/cargokit/build_tool/lib/src/builder.dart"
      sed -i "s/?? 'stable'/?? '$RUST_VERSION'/" "$f"
      grep -qF "?? '$RUST_VERSION'" "$f" || die "$f does not name its Rust toolchain where it did"
    done
    # Gradle keeps its heap while rustc compiles hollow_core: with 8 GB of it a build held up to
    # 12.5 GB, close to all that a GitHub runner has. The size changes nothing in the APK.
    sed -i 's/^org\.gradle\.jvmargs=.*/org.gradle.jvmargs=-Xmx3G -XX:MaxMetaspaceSize=1G/' android/gradle.properties
    grep -q '^org\.gradle\.jvmargs=-Xmx3G ' android/gradle.properties || die "gradle.properties sets no Gradle heap"
    echo 'kotlin.daemon.jvmargs=-Xmx2G' >> android/gradle.properties
    retry sdkmanager "cmake;$CMAKE_VERSION"
    retry "$FLUTTER" pub get --enforce-lockfile
    ;;
  apk)
    case "${3:-}" in
      armeabi-v7a) platform=android-arm target=armv7-linux-androideabi ;;
      arm64-v8a) platform=android-arm64 target=aarch64-linux-android ;;
      x86_64) platform=android-x64 target=x86_64-linux-android ;;
      *) die "abi: armeabi-v7a, arm64-v8a or x86_64" ;;
    esac
    # OpenSSL writes its build time into the library. Not fdroidserver's value: it reads the
    # commit before the source is there, and then takes the recipe's own date or none.
    SOURCE_DATE_EPOCH="$(git log -n1 --pretty=%ct)"
    export SOURCE_DATE_EPOCH
    export HOLLOW_RUST_TOOLCHAIN="$RUST_VERSION"
    retry rustup toolchain install "$RUST_VERSION" --profile minimal --target "$target"
    # rustup holds every part to the hashes in the release's manifest, and the manifest to
    # nothing we know. It keeps the first 20 digits of the manifest's own hash.
    got="$(cat "${RUSTUP_HOME:-$HOME/.rustup}/update-hashes/$RUST_VERSION"-*)"
    [ "$got" = "${RUST_MANIFEST_SHA256:0:20}" ] || die "the manifest of Rust $RUST_VERSION hashes to $got, not to RUST_MANIFEST_SHA256"
    rustup default "$RUST_VERSION"
    "$FLUTTER" build apk --release --split-per-abi --target-platform "$platform" \
      --dart-define=HOLLOW_FDROID=true
    git diff --diff-filter=M --exit-code -- '*Cargo.lock' || die "cargo changed a lock file: the build did not use it as committed"
    ;;
  *) die "usage: build.sh fetch|apk <flutter checkout> [abi]" ;;
esac
