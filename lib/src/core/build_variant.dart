/// The F-Droid build: no Google service in it. `scripts/fdroid/prepare.sh`
/// makes the tree for it; the flag only tells Dart which one it runs in.
const bool kFdroidBuild = bool.fromEnvironment('HOLLOW_FDROID');
