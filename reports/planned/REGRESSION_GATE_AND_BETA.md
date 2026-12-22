# Regression gate and opt-in testing channel

Status: Part 1 IN PROGRESS as a LEAN gate (G1-G4, Win to Win) for 0.15.2; **Part 2 DROPPED**
(Vitalik, Dec 16 2026: "Drop the opt-in channel thing entirely"). Quick patches ship from main as
`X.Y.Z+N` builds of the same version instead. G5-G10 and the nightly driver come later, one journey
per basic-function bug report.

Why: issues #201, #203 and #205 were 0.15.1 regressions in basic media, and #202 had been there since
0.12. The fleet already has about 28 default journeys (`scripts/fleet_all.ps1`), but they prove the
app "does the thing" (waits, expects, screenshots; wiki `fleet_probe` "Honest scope"). None of them
judges how well it works (fps, freezes, audio channels) or keeps going for minutes, and nothing runs
them on a schedule. Each of the new issues would have passed.

## Part 1: the regression gate

### What it checks

Each journey runs on fresh throwaway identities on the official relay (`-AllowProduction`) and
writes a small JSON of numbers. A journey fails on an absolute floor OR on a drop against the
previous release's baseline.

| # | Journey | Platforms | Numbers judged | Would have caught |
|---|---|---|---|---|
| G1 | Voice channel screen share, 1080p60, 5 min, through the forwarder | Win to Win | receiver fps (p10, median), freezes per minute, framesDropped share, sender capture and encode fps | #201 |
| G2 | Same share, a second viewer joins at minute 4 and one viewer unwatches and rewatches | Win to Win | time to first decoded frame for the late and returning viewer, decoded frames after rejoin | #202 |
| G3 | DM call share, 1080p60, 3 min | Win to Win, Win to mac | as G1 | #201 |
| G4 | Voice per audio mode (each noise suppression x Default and Music/Hi-Fi) with a reference clip injected as the mic | Win to Win, Win to Linux | far-end L/R correlation (must be about 1.0), delay between channels (0), level, correlation with the reference clip | #205 |
| G5 | 1:1 call and voice channel basics (join, mute, leave, rejoin) | Win, mac, Android | time to audio, participant counts | |
| G6 | File send and receive, DM and channel, small and 50 MB | Win to Linux, Win to Android, Linux to Android, mac to iOS, both directions | completion, bytes hash, time | #206 |
| G7 | DM text both ways after a fresh friend add | all five platforms in pairs | delivery, order | |
| G8 | Server join by invite, post both ways after the join | Win, Linux, Android | delivery both directions after a FRESH join | |
| G9 | Settings audio page: record a take, drag sliders | Win, mac | layout drift of the panel and slider during the drag (must be 0 px) | #203 |
| G10 | Mic test Play processed on every desktop | Win, Linux, mac | the processed take renders | the mac bug found Dec 14 |

The list starts from today's misses and grows: every bug a user reports in basic functionality gets
a journey or a numbered check in one, in the same fix.

### What exists to build on

- `lib/src/core/services/share_recv_stats.dart` already logs fps and freezes per 5 s window; the
  gate parses these lines instead of adding a new stats path.
- `scripts/fleet_metrics.ps1` has `Get-Percentile` and `Get-StreamLoss`.
- `integration_test/probe/probe_audio_ops.dart` `capture_record` writes a wav; a new analyser script
  (Python, numpy) reads it: per-channel correlation, inter-channel delay, level, and correlation
  with the reference clip.
- The `share_frames` probe op checks decoding advances; it stays as the stall check.

New pieces: a mic-injection path for fleet peers (a fixed wav as the capture source), a layout-drift
probe op (a widget's rect sampled during a drag), the late-joiner and long-share scenarios, and the
file matrix across backends.

### Baselines and verdicts

- Each passing release-candidate run stores `reports/reference/gate_baselines/<version>.json` (numbers
  only, no ids or logs). The next run compares against the newest one.
- A metric fails when it is worse than its floor, or worse than the baseline by more than its
  tolerance (start at 15% for fps and freezes, 0.02 for L/R correlation, tuned after a week of
  nightly runs so a noisy metric cannot fail by chance).
- A failed metric reruns once; failing twice is a real failure.

### Where and when it runs

- **Nightly on `main`:** the mini drives it (a launchd agent, like the relay fuzz nightly), using
  the PC's Windows lanes over ssh, the mini's simulators, emulators and macOS, and the Linux VM. The
  report lands in a dated folder and a one-screen summary; a red night is the first thing the next
  session reads.
- **Release gate:** a new release-skill step before the builds: the full gate on the release commit
  must be green.
- **CI:** a new job builds and tests `hollow_core` with `--features forwarder` (today CI never
  compiles the forwarder, so its tests only run by hand).

## Part 2: the opt-in testing channel (DROPPED Dec 16, kept for the record)

### Naming

Release tags stay `vX.Y.Z-beta` until an external audit passes (decision Nov 15), so "beta" is
taken. The channel is called **Testing** in the app ("Get test builds") and pre-releases are GitHub
pre-releases.

### How it works

- A second signed manifest, `releases/manifest-testing.json` (+ `.sig`), next to the stable one.
- It is signed with the same key but a **different signing domain** (like status and news feeds,
  `fetch_signed_feed`), so a stable client never accepts it, even if someone serves it at the
  stable URL. Only a client that opted in reads it.
- Versions stay three-part forever (older clients refuse anything else). Pre-releases use the same
  `+N` numbering as our quick patches (the `build` field, `APP_BUILD`): 0.15.3+1, 0.15.3+2, and so on
  (Vitalik, Dec 14), so a fix headed for stable 0.15.3 can go back to testers as the next `+N`.
- Stable PROMOTES the last tested build unchanged: the same version, `+N` and bytes move into the
  stable manifest, so stable users get exactly what testers ran, and testers already have it (no
  update to an older-looking build). A later quick patch on stable continues the same `+N` count.
- An opted-in client checks both manifests and takes the newest of the two, so it is never behind
  stable.
- **Leaving the channel never downgrades.** The app stays on its test build until a stable release
  is at least as new. This avoids opening a newer database with an older app. (Our backward-compatible
  schema rule still holds; this just does not depend on it.)
- The relay stays stable only: test builds use the production relay as it is, and relay changes keep
  deploying before clients.

### Per platform

- **Windows:** the existing updater (download, sha256, apply) works unchanged with the second
  manifest.
- **Linux tarball:** the same, through `update.sh`.
- **Linux flatpak:** a `testing` branch of our own OSTree repo (signed like `master`), same app id so
  the tester keeps their identity and data. Switching branches is a user command (`flatpak install`
  the other branch, `flatpak make-current`); the app shows the exact command with a copy button.
- **Android:** today there is NO in-app update (the updater has no Android branch; `url_android` is
  only a download link). First step: the app tells an opted-in Android user a test build is out and
  opens its download page. A real in-app APK install comes later and needs its own security review.
- **macOS and iOS:** not in the first round (App Store and TestFlight have their own rules).
- **GitHub:** each test build is a pre-release with the same assets and provenance; the stable
  release follows a few days later.

### Release flow

1. Patch tracks merge to `main`; the nightly gate runs on it.
2. A test build is cut: gate green, build, sign, publish to the testing manifest and the flatpak
   `testing` branch, GitHub pre-release.
3. Testers report; fixes go out as the next build number.
4. After a few quiet days, the same version ships stable, gate green again.

## Tracks

1. CI jobs for code CI never tests today: the forwarder feature (added on the p152-fwd202 branch) and
   the `hollow_voice` crate's tests (CI only runs `cargo deny` on it).
2. Gate runner: journey JSON output, baseline store, verdict, nightly launchd driver, summary.
3. Gate journeys G1 to G3 (share), including the late joiner and the long share.
4. Gate journey G4 (audio) with mic injection and the wav analyser.
5. Gate journeys G5 to G8 (calls, files matrix, DMs, server join) across backends.
6. Gate journeys G9 and G10 (layout drift op, processed take).
7. Release skill: the gate step, the testing-manifest publish, GitHub pre-release.
8. Testing channel in the app and in Rust: opt-in switch, second manifest with its own signing
   domain, newest-of-both choice, no downgrade on leaving, Android notice. Security review.
9. Flatpak `testing` branch and its publish step.

## Decisions (Vitalik, Dec 14)

- Flatpak: the app SHOWS the branch-switch command. A separate testing flatpak (second app id) would
  be a separate sandbox with its own data, so a tester would lose their identity there: rejected.
- The switch is offered to everyone in Settings; no invite codes.
- No gate waivers for now: a real drop is a blocker; a check that fails without the app being worse is a broken check, fixed before the release, never skipped.

## Decisions (Vitalik, Dec 16)

- The opt-in testing channel is dropped entirely (tracks 7 and 8 testing parts, track 9).
- The lean gate ships first: G1-G3 (share), G4 (stereo voice), the `hollow_voice` CI job (the
  forwarder CI job already landed with the 0.15.2 patch), and the clippy warnings the patch added.
