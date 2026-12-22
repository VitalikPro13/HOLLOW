# Regression gate

The gate answers one question: did basic media get WORSE? Each journey drives
real app builds on the fleet (fresh throwaway identities, the official relay),
reads the numbers the apps already log, and the verdict judges them against an
absolute floor and the newest release baseline. Plan:
`reports/planned/REGRESSION_GATE_AND_BETA.md` Part 1. Wiki: `fleet_probe`
"Regression gate".

| ID | Journey | Peers | Numbers |
|---|---|---|---|
| G1 | `g1_share_vc.ps1`: voice room share, Screen 1 at 1080p 60 fps, watched 300 s through the relay forwarder | win a shares, win b watches | viewer fps median and p10, freezes per minute, dropped frames %, sender capture and encode fps |
| G2 | `g2_share_rejoin.ps1`: the G1 share; c joins the room and watches after 120 s, then b stops watching and watches again | win a, b, c | seconds from each watch request to the first decoded frame, fps after |
| G3 | `g3_share_dm.ps1`: DM call share between friends, 1080p 60 fps, watched 180 s | win a, b | as G1 |
| G4 | `g4_voice_stereo.ps1`: DM call, a synthetic speech clip as a's mic, b's far end recorded, per Call quality x noise suppression | win d, e | L/R correlation, lag, difference and balance, identical samples %, level, correlation with the reference |

G4 (about 10 min, peers d,e): `gate_audio.exe` (`scripts/gate/voice`, built on the PC into
`D:\dev\gate\voice`) plays a synthetic speech clip (`make_clip.py`, seeded, made each run, no
recording in the repo) into CABLE Input, which is a's mic, and records the loopback of MOTIV Mix
Virtual Input, where b (muted) plays the call. One call per Call quality (Music first, then Voice)
x noise suppression (off = WebRTC NS, rnnoise, dpdfnet), set BETWEEN calls: a mid-call switch
re-captures the mic, and the far end then came out identical in both ears even on 0.15.1.
`analyze_voice.py` (numpy; the journey makes `build/gate/venv` if python3 lacks it) reports
`lr_corr`, `lr_lag_ms`, `lr_diff_db`, `lr_balance_db` (#205 = one ear unprocessed),
`identical_pct` (100 in Music = the stereo path was not exercised), `level_dbfs`, `ref_corr`,
`active_s` and `engine_ok` (capture status shows the asked engine at 48 kHz).

## Run it

From the Mac mini, in the tree under test, with the PC reachable over ssh:

```bash
# Whole gate, building the tree on the PC first (pc_sync + fleet -Build):
bash scripts/lease.sh run pc-build --who gate --slots all -- bash scripts/lease.sh run pc-fleet --who gate -- pwsh -NoProfile -File scripts/gate/run_gate.ps1
# Some journeys, on the build already staged on the PC:
bash scripts/lease.sh run pc-build --who gate --slots all -- bash scripts/lease.sh run pc-fleet --who gate -- pwsh -NoProfile -File scripts/gate/run_gate.ps1 -Only G1,G3 -SkipBuild
# A release candidate that passed: store its numbers as the next baseline.
bash scripts/lease.sh run pc-build --who gate --slots all -- bash scripts/lease.sh run pc-fleet --who gate -- pwsh -NoProfile -File scripts/gate/run_gate.ps1 -WriteBaseline 0.15.2
# Another build staged in another PC folder (e.g. an old release for a catch proof):
FLEET_PC_TREE='D:\dev\wt\lg-v0151' bash scripts/lease.sh run pc-build --who gate --slots all -- \
  bash scripts/lease.sh run pc-fleet --who gate -- \
  pwsh -NoProfile -File scripts/gate/run_gate.ps1 -Only G1,G3 -SkipBuild -Commit 2055c3202 -BuildVersion 0.15.1
```

Measurement runs need the PC to themselves: hold both `pc-build` slots and
`pc-fleet` for the whole run (the share numbers drop when a build or another
fleet runs beside them), and always take `pc-build` FIRST: two jobs taking them
in opposite orders deadlock. The PC's desktop must be unlocked. Environment:
`FLEET_PC_SSH` / `PC_HOST` = the PC's ssh name (default `pc`), `FLEET_PC_TREE`
= the PC folder holding the build (default `D:\dev\wt\<this folder>`),
`GATE_RELAY` (default the official relay). A share journey runs a motion window
(`anim.ps1`, 1280x720, top left of Screen 1) on the PC's desktop so every frame
differs; Screen 1 of the PC is what gets shared. The window counts its frames:
under 600 the journey COULD NOT MEASURE, because a still desktop reads about
30 fps on every build and looks exactly like a share regression.

## Read the result

`build/gate/<UTC stamp>/summary.md`: one table per journey (value, rerun value,
floor, baseline, allowed drop, verdict) and the journey's notes. Exit 0 = PASS.
Per journey, `run1/<ID>/` keeps the instantiated `scenario.json`, the fleet
logs (`onboard.log`, `scenario.log`), each peer's `hollow_debug.log` slice
(`a.log`, `b.log`), its probe answers and shots. A journey that could not
measure (its JSON missing or its exit non-zero) FAILS with the reason. A
failing metric reruns its journey once (`run2/`); it fails only if it fails
both times.

## Contract (SEAM 1 and 2)

**A journey** is `journeys/<id>.ps1` (`g1_share_vc`), with at least `-OutDir
<dir>` and `-SkipBuild`. It runs its scenario(s) and writes `<OutDir>/<ID>.json`;
exit 0 if it produced numbers (pass or fail is not its call), non-zero if it
could not measure.

```json
{"journey":"G4","title":"Stereo voice per audio mode","commit":"<git sha>","build":"<pubspec version>",
 "started_utc":"2026-12-16T18:00:00Z","peers":{"a":"win","b":"win"},
 "metrics":{"music_rnnoise.lr_corr":0.998,"music_rnnoise.lr_lag_ms":0.0},
 "notes":["free text, never ids, names or message text"]}
```

Metric keys are `<variant>.<metric>` or a bare `<metric>`, numbers only.
`lib/gate_lib.ps1` has the shared pieces: `Invoke-GateBuild`,
`Invoke-GateScenario` (fresh onboarding, the scenario, stop, logs fetched and
sliced to this run), `Write-GateResult`. Scenario templates live in
`scripts/probe_scenarios/fleet/gate_g*.json`; `__GATE_DIR__` becomes
`D:\dev\gate\share` on the PC (the helpers are copied there each run, so an old
release's tree works too) and a `{"op":"gate_hold","name":"share","seconds":300}`
step becomes waits of at most 60 s on its peer (fleet.ps1 runs an `all` wait
once per peer, and a step times out at 180 s), so run them through the journey,
not `fleet.ps1 -Scenario`.

**Checks** are `checks/<ID>.json`, one file per journey:

```json
{"recv_fps_p10":{"floor":40,"better":"higher","tol_pct":15},
 "freezes_per_min":{"floor":1.0,"better":"lower","tol_abs":0.3},
 "*.lr_corr":{"floor":0.95,"better":"higher","tol_abs":0.02}}
```

`floor` is the absolute limit. `tol_pct` / `tol_abs` is the allowed drop from
the newest baseline holding that metric (both given: the larger). A key may be
an fnmatch pattern; an exact key wins. A metric with no check is shown as
`info`. A checked metric missing from the results fails.

**Baselines** are `reports/reference/gate_baselines/<version>.json`
(`{"G1": {"recv_fps_p10": 41.0}}`, numbers only), written by `-WriteBaseline`
only when the whole run passed; a run with `-Only` merges its journeys into the
file. The newest version holding a journey is its baseline.

**Verdict** `gate_verdict.py` (python3 -I, stdlib only): `--results <run dir>
[--rerun <run dir>] [--only G1,G3] [--out summary.md] [--write-baseline <v>]`,
`--list-failing` prints the IDs a rerun needs. Exit 0 PASS, 1 FAIL, 2 bad input.

## How the share numbers are read (`parse_share.py`)

- Viewer: the `[HOLLOW-SCREEN] Recv stats:` lines (`share_recv_stats.dart`,
  one per 5 s window: fps = frames decoded in the window, freezes, dropped).
  A leg starts at a line without bracketed totals or after 20 s of silence;
  the longest leg is judged, without its first 10 s and its last (partial)
  window. Percentiles are nearest rank, as `fleet_metrics.ps1`.
- Sender: the `[HOLLOW-SCREEN] Send stats:` lines (every 10 s): capture fps =
  growth of the source's `frames` counter over the judged span, encode fps =
  growth of the top layer's `encoded`; the `_p10` values come from the
  instantaneous rates on each line.
- G2 first frame: from the viewer's last `Send signal screen_watch` before the
  leg to the first window with decoded frames, less those frames at the leg's
  steady rate. Log stamps are whole seconds, so it is good to about 1 s; a leg
  that never decodes counts 999.

## Adding a journey

Write `journeys/gN_<name>.ps1` to the contract, its template in
`scripts/probe_scenarios/fleet/gate_gN_*.json`, and `checks/GN.json` with
floors set from at least 3 healthy runs (say the spread and the margin in the
check's commit). `run_gate.ps1` finds it by its file name.
