# audioswitch (vendored source)

`src/main/java/com/twilio/audioswitch/` is the `audioswitch/src/main/java` tree of
https://github.com/davidliu/audioswitch at commit
`89582c47c9a04c62f90aa5e57251af4800a62c9a` (a fork of Twilio's AudioSwitch 1.2.0),
Apache License 2.0 (`LICENSE.txt`, Copyright 2020 Twilio, inc.). It was the
JitPack artifact `com.github.davidliu:audioswitch:89582c47...` until Nov 2026; it is
built from source so the build needs no JitPack and the tree carries no binary.

Changes from upstream:
- `AbstractAudioSwitch.VERSION` is the literal `"1.2.0"` (upstream reads its own
  `BuildConfig`, which this module does not generate).
- `BluetoothScoJob.kt` names `VisibleForTesting.PRIVATE` instead of importing it: the
  androidx.annotation the app resolves (Kotlin since 1.7) keeps it in a companion.
- Its manifest permissions (`BLUETOOTH` up to API 30, `MODIFY_AUDIO_SETTINGS`) and
  consumer ProGuard rules are merged into this module's own.

To update: replace the tree from the new commit, keep the changes above, and update
the commit here and in `assets/extra_licenses.txt`.
