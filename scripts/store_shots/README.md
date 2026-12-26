# Store pictures

Makes the F-Droid pictures in `fastlane/metadata/android/en-US/images`. The phone in them is an Android
emulator running the F-Droid release APK, driven over adb. The other four people are throwaway desktop fleet
peers. Names, avatars and the banner are made up and drawn for this repo (`art/`): never a real identity, never
commissioned art.

| File | What it does |
|---|---|
| `world.py` | Stages the server "Night Owls" and takes the raw captures into `build/store_shots/shots` |
| `phone.py` | Reads and taps the phone's screen through uiautomator |
| `compose.py` | Draws the slides (captions, enlarged details), the header and the avatars |
| `render.swift`, `*.html` | The pages behind it, drawn by the system WebKit (macOS) |

`icon.png` comes from `scripts/make_app_icons.py`.

## Retake them

1. Hold the leases `mac-android` and `pc-fleet` (`scripts/lease.sh`). Boot the emulator `hollow-a`.
2. An F-Droid APK for the emulator: a green run of `fdroid.yml` on the test repo, signed with a throwaway key.
   `world.py solo` uninstalls Hollow from that emulator first.
3. A probe build for the peers on the PC (`scripts/pc_sync.sh <name>`, wiki `fleet_probe` "The Mac lead drives
   the Windows PC"), and the avatars there: `compose.py art`, then copy `build/store_shots/art` to the PC's tree.
4. ```
   export STORE_SHOTS_APK=<signed apk> STORE_SHOTS_PEER_REPO=D:/dev/wt/<name>
   python3 -I scripts/store_shots/world.py friends solo talk
   python3 -I scripts/store_shots/compose.py slides build/store_shots/shots
   python3 -I scripts/store_shots/world.py stop
   ```
5. Look at every slide at full size. The crops in `compose.py` (`SLIDES`) are pixels of a 1080x2424 capture and
   move when a screen changes. Then `flutter test test/store_listing_guard_test.dart`.

Peers named `macos:<letter>` work too. Windows peers hold the PC's microphone open for the minute the voice room
lasts; `world.py stop` or the end of `talk` closes it.
