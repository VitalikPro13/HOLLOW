#!/usr/bin/env bash
# What only a release APK build would notice, without Rust: the lint pass Gradle runs before
# it packages a release (lintVital). Debug builds, analyze and the tests never run it, and a
# Kotlin script applied to the app crashes it. A minute on the Mac, six on a cold CI runner.
# Then that Gradle refuses an F-Droid build without its Dart flag, and takes one with it.
#
#   bash scripts/android_release_checks.sh     CI job "Android release checks", or by hand
#
# Needs Flutter, the Android SDK and a JDK 17 or newer (JAVA_HOME, else Android Studio's).
set -euo pipefail
cd "$(dirname "$0")/.."

# The google-services plugin only wants the file to be there; nothing here talks to Firebase.
json="$PWD/android/app/google-services.json"
if [ ! -f "$json" ]; then
  trap 'rm -f "$json"' EXIT
  cat > "$json" <<'JSON'
{"project_info":{"project_number":"1","project_id":"none"},"client":[{"client_info":{"mobilesdk_app_id":"1:1:android:1","android_client_info":{"package_name":"com.anonlisten.hollow"}},"api_key":[{"current_key":"none"}],"services":{}}],"configuration_version":"1"}
JSON
fi

studio='/Applications/Android Studio.app/Contents/jbr/Contents/Home'
if [ -z "${JAVA_HOME:-}" ] && [ -d "$studio" ]; then export JAVA_HOME="$studio"; fi

flutter build apk --release --config-only
cd android
./gradlew --no-daemon :app:lintVitalRelease

fdroid() { ./gradlew --no-daemon -q -Phollow.fdroid=true "$@" :app:help 2>&1; }
if out="$(fdroid)" || ! grep -qF -- '--dart-define=HOLLOW_FDROID=true' <<<"$out"; then
  echo "$out"
  echo "Gradle took an F-Droid build without its Dart flag" >&2
  exit 1
fi
flag="$(printf %s 'HOLLOW_FDROID=true' | base64)"
fdroid "-Pdart-defines=$flag" > /dev/null || { echo "Gradle refuses the F-Droid build" >&2; exit 1; }
echo "Android release checks passed"
