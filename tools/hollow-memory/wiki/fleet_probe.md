# Fleet probe (driving N real Hollow instances against each other)

Source: `scripts/fleet.ps1` (scenarios), `scripts/fleet_send.ps1` (interactive),
`scripts/fleet_lib.ps1` (shared talk-to-an-instance code), `scripts/probe_scenarios/fleet/*.json`
Shares the runner with the single-peer probe: `integration_test/ui_probe_test.dart`,
`integration_test/probe/{probe_runner,probe_targets,probe_dump}.dart`
Design it came from: `tmp3.md` (2026-08-21). Built the same day.

## What it is

**Several real Hollow instances on this machine, each with its own identity and data directory,
all driven from one peer-tagged scenario.** Peer-to-peer behaviour is tested by watching it happen
instead of by Vitalik reproducing it and describing it.

```
powershell -File scripts/fleet.ps1 -Build                  # build + stage the copies
powershell -File scripts/fleet.ps1 -Onboard                # stamp the fixture identities
powershell -File scripts/fleet.ps1 -Live                   # boot and leave them up
powershell -File scripts/fleet.ps1 -Scenario friend_dm -Attach
powershell -File scripts/fleet.ps1 -Stop
powershell -File scripts/fleet_send.ps1 -Command '[{"peer":"a","op":"look"}]'
```

`scripts/ui_nav_map.ps1` regenerates `reports/reference/UI_NAVIGATION_MAP.md` through this fleet
(`fleet/nav_map.json` on peer `a`, its own server deleted in cleanup), never through the
single-peer probe, whose default mirrors Vitalik's real identity.

On Windows the fleet runs under Windows PowerShell 5.1 (`powershell -File`); every script is
5.1-compatible. pwsh 7 on the PC (since 2026-10-17) is only its ssh login shell.

## The fast loop, and what each part of it costs

Measured, not estimated:

| step | cost |
|---|---|
| first build (cargokit + cmake + every plugin) | minutes, once |
| incremental build after a Dart change | 18s |
| restage both copies (robocopy, only what changed) | under 1s |
| boot to live-ready | 13s |
| one interactive command | ~1s |
| `friend_dm` / `server_invite_message` / `unread_line` | 29s / 33s / 2min |

So: **`-Live` ONCE, then `-Attach` for scenario runs and `fleet_send.ps1` for everything
else.** Booting restores the fixtures, which throws away whatever state you were looking at;
attaching costs nothing and keeps it. `-Attach` never stops the fleet, and neither does a FAILED
run - a failure is exactly when the screen is worth looking at, and attaching picks up from there
instead of replaying the twenty steps that already worked.

**A batch can mix peers, and should.** A round trip through the script is a second; a round trip
through whoever is reading the output is far more. "A sends, B waits for it, B shows me what it
has" belongs in ONE call:

```
powershell -File scripts/fleet_send.ps1 -Command '[
 {"peer":"a","op":"enter_text","target":"field","value":"hi"},
 {"peer":"a","op":"key","value":"enter"},
 {"peer":"b","op":"wait_for","target":"text:hi","timeout_ms":30000},
 {"peer":"b","op":"look"}]'
```

`key` takes modifiers (`"shift+enter"`, `"ctrl+enter"`, also `alt`, `meta`; `numpadEnter`
has no Windows code in the key simulator) and reports `(handled)` or `(unhandled)`;
`"value":"submit"` sends the field's action (`"action":"send"`, default `done`). `ime` plays
the input method on the focused field: `{"op":"ime","value":"にほんご","composing":true}` is
marked text, `false` committed text.

Steps run strictly in order, each waiting for its answer before the next is sent. Ten steps across
two instances, including a `capture`, measured at 14s.

## The gap it fills

The Rust multi-node harness (`node/test_harness.rs`) proves the OPS converge. The single-peer UI
probe proves one instance's widgets. Neither can answer "does the kicked member disappear from the
member panel", "does the receiver's chat show it without a refresh", "does the optimistic write
reconcile with the one that arrives". Every issue #61 bug lived in exactly that seam, and so did the
profile light-announce leak and the self-message unread pill.

**What it must not become:** a second multi-node harness. Two real apps plus the real relay is
half a minute per journey and inherently timing-sensitive. Convergence, MLS epochs, revocation and
anything needing five or more nodes stay in Rust, where a run is seconds and deterministic. If a
scenario starts looking like a protocol test, it belongs in the other harness.

## How N instances coexist (the thing that was thought impossible)

Session 2 recorded "two instances of the same exe cannot coexist". Half true, and the other half is
what makes this work.

1. **`SendAppLinkToInstance()` matches on the EXE PATH** (app_links 7.2.1,
   `windows/app_links_plugin_c_api.cpp`: `QueryFullProcessImageNameW` + `_wcsicmp` against our own).
   Two copies of `hollow.exe` in different folders do not match each other, so the second boots
   normally. Same-folder relaunches still forward, so deep links keep working exactly as they do.
2. **The Dart PID lock never runs.** `flutter build windows -t integration_test/ui_probe_test.dart`
   makes an exe whose entrypoint is the probe body, not `main()` — so `_acquireSingleInstanceLock()`
   is never called. (That matters: without portable/pinned mode the lock lives at
   `%APPDATA%\Hollow\hollow.lock`, which every instance would share.)
3. **Building once and COPYING** sidesteps the real obstacle, which was never the app: two
   concurrent `flutter drive` runs race on `build/windows` and one loses.

Copying also kills probe trap 2 (the stale cargo DLL): FRB resolves `ioDirectory` relative to the
CWD, and only `flutter drive` has a CWD at the repo root. A copy launched from its own folder loads
its own bundled DLL, like an install does.

## Layout

| what | where |
|---|---|
| staged exe per instance | `build/fleet/<peer>/` (~365 MB each, `-Build` re-stages) |
| artifacts per instance | `build/fleet_out/<peer>/` (results.jsonl, map-*.md, *.png, stdout.log, errors.log) |
| fixture identities | `%TEMP%\hollow_fleet\fixtures\<peer>` |
| the run's data dir | `%TEMP%\hollow_fleet\run\<peer>` (restored from the fixture each run) |

Fixtures hold real Ed25519 keys, so they live outside the repo where no `git add -A` reaches them.

## Fixture identities

Fresh identities have to walk the welcome flow, which doubles every run and puts the flakiest UI in
the app in front of every test. `-Onboard` walks it ONCE per peer and stamps the data directory:
create identity, dismiss the recovery phrase, wait for the node to actually connect, then set the
display name to `probe-<peer>`.

**The display name is not cosmetic.** Without one, every friend row, member panel entry and DM tab
reads `12D3KooW...` and nothing in a scenario can address any of them. With it, `text:probe-b` is a
real assertion.

`-Onboard` always starts from an EMPTY data directory (a restored fixture would leave the app in the
shell, and every onboarding step would fail looking for a screen already behind it), and it only
stamps a fixture if onboarding finished: a half-onboarded directory looks like a fixture and fails
every later run.

### Long-lived fixtures (the one exception to delete-in-cleanup)

Some journeys need history older than a fleet run can make: a history window peek needs posts
more than 7 days old, and a post dated before its author joined is refused on every receive path
(`backfill_author_allowed`, by design), so a backdating seed op cannot stand in. The lead approves
each such fixture by name; it lives OUTSIDE every fleet and cleanup path with a README naming what
it is, when it was made, the earliest drive date and the steps. Only these are kept:

- **`t5-peek-fixture`** (Nov 23 2026, track e15-t5, for T8): identities `n` (holder) and `o`
  (later windowed) on the test relay hollowtest.duckdns.org, 160 posts in #general.
  Data roots `D:\dev\fixtures\t5-peek\{n,o}` on the PC + `README.txt` there (restore with
  `robocopy`, boot with `-Live -ReuseData`). Drive on Dec 1 2026 or later; delete after T8.

### When a stable identity is the bug (`-Fresh` / `-KeepIdentities`)

Stable identities are what makes a scenario cheap, and they are exactly wrong for the friend
journeys. The relay buffers a friend request against `inbox:{master}` and replays it, TTL-only, for
three days, so `fleet_friend_offline.ps1` and `fleet_friend_decline.ps1` run against a peer whose
mailbox still holds their own earlier runs: a `wait_for` passes on yesterday's request, and
"Incoming must be EMPTY" fails against a request nobody sent today.

* **`fleet.ps1 -Onboard -Fresh -Peers a,b`** deletes `%TEMP%\hollow_fleet\fixtures\<peer>` before
  onboarding, so the welcome flow mints a new mnemonic and a new master id, and the new identity's
  mailbox is empty. `-Onboard` alone already starts from an empty data dir and so already mints new
  keys; `-Fresh` throws the old fixture away first and makes the intent greppable. It is an error
  without `-Onboard`.
* **Terms (0.12.2, Apple 1.2):** Welcome shows only "Agree and continue" until it is tapped; every
  onboarding list and Welcome-driving script taps it first. A fixture stamped before 0.12.2 never
  agreed, so the one-time "Our Terms of Use" dialog covers it after every restore: re-onboard such
  fixtures once (`-Onboard -Fresh`).
* **Both friend journeys default to fresh identities.** They call `Start-FreshFleet` in
  `fleet_lib.ps1` (stop, `-Onboard -Fresh`, `-Live`, then print each peer's new peer id), so they
  need no fleet up first and cost about a minute more. `-KeepIdentities` drives whatever fleet is
  already live instead, for iterating on the journey rather than the behaviour.

## Scenario format

A JSON object with `peers`, `steps` and `cleanup`; every step carries the `peer` that runs it
(`"all"` fans out sequentially). Ops and targets are the single-peer probe's, unchanged.

```json
{ "peer": "a", "op": "capture", "target": "type:HollowCopyField", "as": "INVITE" }
{ "peer": "b", "op": "enter_text", "target": "hint:Invite link or server ID", "value": "${INVITE}" }
{ "peer": "b", "op": "wait_for", "target": "server:fleet-probe", "timeout_ms": 90000 }
```

**The invite link is a `HollowCopyField`** (since the session 24 dialogs pass): wait for and
capture `type:HollowCopyField`. Every scenario and PowerShell journey read `type:SelectableText`
until 2026-09-26 and failed at that first step; all 14 scenarios and 9 journeys are fixed.

The orchestrator is a sequential loop: expand `${VAR}`, write the step to that peer's
`inbox.jsonl`, wait for the matching id in its `outbox.jsonl`, merge anything it captured, move on.
Steps for different peers could run concurrently later; do NOT start there, sequential is
debuggable.

**`cleanup` runs whatever happened**, and never stops on its own failures. Leaving a fleet server
alive is worse than a noisy log.
A cleanup tap for something a passing run already closed (leave the call or room) carries
`"ifPresent": true` with `"soft": true`: nothing to tap is then a pass, not a FAIL line in a green run. Cleanup only: fleet.ps1 refuses a scenario whose `steps` use it, and the probe refuses it without `soft`.

## Three ops the fleet needed

* **`wait_for`** — `target` (appears), `gone` (disappears), `count`, `timeout_ms` (default 15000).
  Polls every ~200ms and passes the moment it holds. A fixed `wait` is fine when one app talks to
  itself; put a relay round trip in the middle and it is a coin flip. **This op is the difference
  between a suite that gets trusted and one that gets ignored**, which is why it was built before
  the first scenario rather than after the fifth. `gone` means BECAME absent, so it proves a
  disappearance, not a permanent absence: for "never shows up", `wait` then `expect_no_text`.
* **`look`** — what is on screen, IN the answer: the open dialog, the menu rows, every addressable
  control and the visible text. `filter` narrows it, `max` caps it. `dump` is still the tool for a
  real diagnosis (it has the provider state and the layout outline) but most of the time the only
  question is "what do I click next", and answering that by writing a file and then reading and
  grepping it costs a whole extra round trip. Batch it after whatever changed the screen.
* **`hit`** (2026-09-26) — every widget a tap at `target`'s centre passes through, deepest first.
  For a tap that lands and does nothing: an identical path before and after means the recognizer,
  not a cover, is the problem.
* **`capture`** — `as` plus one of `target` (the widget's text), `from: "provider"` + `key` (the
  dump's provider snapshot, e.g. `peerId`), or `from: "clipboard"`. Optional `regex` narrows it.
  The value comes back in the answer, and the orchestrator substitutes it into later steps on OTHER
  instances. That is how an invite link crosses from the app that generated it to the app that has
  to paste it.

Every string in a step is `${VAR}`-substituted before it runs — captured values first, then the
environment (so `${PEER}` resolves via `UI_PROBE_PEER`). `Expand-FleetVars` also expands every string
inside an array value. `fleet.ps1` seeds `${RUN}` and `${REPO}` (the repo root with forward slashes,
for fixture paths in scenarios).

A fourth op joined them for issue #54: **`view`** — `width`/`height` (or `reset: true`) resizes the
FRAMEWORK viewport, which is what "the user maximized the window" looks like to every widget, and
is how the profile card's re-anchoring was reproduced. Deliberately NOT `window_manager`: driving
that against a window the probe never took through `main()`'s `setAsFrameless` dance kills the
process with no Dart error. Caveat learned the hard way: a resize can auto-collapse panels, so a
target's coordinates before and after are not comparable — re-resolve, do not cache.

Window and focus ops (2026-09-14, true fullscreen): **`window_state`** (`name` stores a snapshot,
`expect` checks `fullscreen`/`thickFrame`/`zoomed`/`matchesMonitor`) reads the runner's
`hollow/window` `queryWindow` (rect, monitor rect, style bits, native focus, foreground) next to
`fullscreenProvider`; **`expect_window_same`** fails unless rect, style and zoom match a snapshot,
which is the check the "squished on restore" bug fails and a screenshot cannot show;
**`focus_state`** prints the primary focus node, the route that owns it and `routeIsCurrent`, the
field that decides whether Escape reaches a dialog. Key `f11` joined the key map. The probe window
is NOT frameless (see `view` above), so it keeps a real caption and ~20px side margins in
fullscreen; the frameless restore is checked by hand. `media_fullscreen.json` needs
`UI_PROBE_FIXTURES` = a folder with a plaintext `probe_video.mp4` and `probe_image.png`: the probe
data's own files are at-rest ciphertext, and `build/ui_probe` is wiped per run.

Display op (Dec 20, m1-fps): **`display`** (`w`, `h`) makes this peer's screen watches report that
display (`debugLargestDisplay` in `viewer_display.dart`) instead of its monitor. Every fleet monitor
is 1920x1080, so a viewer the sharer serves the forwarder's low layer (display at most half the
branch's cap) exists only this way; `.team`-side example: m1-fps `qon_template.json` (c = 800x450).

Deep link op (Dec 12, a18-confvoice): **`deep_link`** (`value` = a link, a `${CAPTURED}` meeting link
too) feeds it to `DeepLinkService.handleUrl` as if the OS had delivered it, after attaching the
probe's container (the probe never ran `main()`); its confirm dialogs then show as in the app.

Tray op (2026-10-31): **`tray`** (`value` = a menu key, e.g. `leave`) runs the tray's own
`onTrayMenuItemClick`, since the native menu is out of input injection's reach. It attaches the
probe's container through `TrayService.debugAttach` with a no-op window step (the probe never ran
`main()`, see `view` above). The dump's `meeting` (`none` / `host inCall` / `host steppedOut` / `guest ...`),
`voiceRoom` and `meetingSeats` (people per `conf:` room) read the meeting by state.

Media viewer ops (2026-09-14): **`wheel`** (`target`, `dx`/`dy`, `frames`) sends a
`PointerScrollEvent` of `kind: mouse` at the target's centre, a pointer SIGNAL, not a drag, which
is what zooms an `InteractiveViewer` (a trackpad pan is a different event and would not exercise the
same code path). The key map grew nine entries for the viewer's own shortcuts: `i`, `r`, `m`, `l`,
`s`, `0`, `1`, `equal`/`plus` (both map to `LogicalKeyboardKey.equal`), `minus`. **`video_state`**
now reads the controller off the `VideoPlayer` widget itself (by `index`, matched across every
`VideoPlayer` on screen) rather than off `InlineVideoPlayer`: the media viewer's video page draws
the texture directly and owns its OWN transport outside `InlineVideoPlayer`, so `VideoPlayer` is the
one widget common to the bubble and the viewer. `media_viewer.json` sends a video then an image into
an open DM, taps the image bubble to open the viewer (asserting `HollowDialog` count is 0, since it
is a route, not a dialog), opens and closes details, wheels to zoom, `1`/`0` to actual size and back
to fit, walks back to the video with `arrowLeft`, hovers the transport and the volume popover, enters
fullscreen from inside the viewer and proves Escape leaves the fullscreen FIRST and stays in the
viewer (a second Escape closes it), and asserts `expect_window_same` against a snapshot taken before
any of it, the same window-identity check `media_fullscreen.json` uses for Part A.

**Albums (Part C, 2026-09-17).** `attach_file` takes `path` or `paths` (a list) and stages every
file on the open composer as a multi-file drop does. `album_dm.json` needs fixtures from
`python scripts/make_album_fixtures.py` (Pillow; three stills plus a 9.5 MB noisy animated GIF in
`build/album_fixtures`, referenced as `${REPO}/build/album_fixtures/...`): friends a and b, then a
sends two captioned albums with the slow GIF between stills and both sides must render them in
strip order with the caption visible. It is the journey that found items reordering by conversion
time (the send stamp was minted after the image encode).
`slow_album.json` (Dec 2026, same fixtures, desktop) sends such an album as a plain member of a
channel with a minute of slow mode: one album on the other side, a text inside the minute held back,
one after it through.

**`hold`** (#159, 2026-11-22): `target`, `ms` (default 900), `shot` (a name: shot taken while
still pressed), `mouse` (true = the left mouse button, else a finger), `frames`. Presses, waits,
shoots, then lets go: for what shows only while held (the picker's hold-to-preview), which
`long_press` cannot catch because it releases before the next step. `ui158_desktop.json` and
`ui158_mobile.json` use it.

**`drag_shots`** (#158 review, 2026-11-22): a start point (`of` + `align` + `dx`/`dy`, or `x`/`y`),
`move_dx`/`move_dy`, `steps` (default 10), `shot` (name prefix: `<shot>-NN` after each move),
`frames`. One MOUSE drag in steps with a shot after every move, then let go: a scrollbar thumb drag
frame by frame. `drag_at` cannot do it: its `dx`/`dy` are both the start offset and the delta, and it
shoots only at the end.

**`frame_shots`** (#170, Dec 3): `action` (`tap`, `click`, `double_click` on `target`, or `escape`),
then `count` frames (default 20) `step_ms` apart (default 8), each painted to `<shot>-NN.png`
(`ratio` scales them). Every frame is painted first and encoded after the loop, so encoding does not
widen the gaps; `<shot>.frames.txt` lists each frame's view size, `fullscreenProvider` and the
fullscreen stage route's animation value (`stage=none`, `1.00`, or a fade in between). For the frames
a transition draws, which a shot after `settle` never sees. Painted inside the app like every shot,
so it shows Flutter's frames (a route fade, a step at the wrong size), not the OS window; a video
texture may paint empty. `fleet/fs170_fullscreen.json` uses it.

**`shot` crops** (#159 proof, 2026-11-22): `ratio` (pixel ratio, default 1) and `crops`, a map of
region name to a list of targets (or `{targets, pad}`, pad default 12). Each region is the union of
every on-stage match of its targets, padded and clamped, written in LOGICAL px of the shot to
`<name>.crops.json` beside the PNG (null when nothing matched); `hold` and `drag_shots` pass both
through to their own shots. A before|after sheet then cuts the part that matters from each frame
(`type:NameColorEditor`, `type:ExpressionPanel` plus `type:_PreviewCard`, the rail's semantics)
instead of shrinking whole windows to thumbnails. Copy the json files off with the PNGs.

**`name_color`** (#140 review): `field` (`1:rrggbb[,rrggbb...]`) set on the profile draft as if
picked; Settings > Profile's `text:Save` then saves it. The editor offers only its swatches and hue
bar, so a reported colour such as #C92222 is reachable only this way.

**`seed_sticker`** (`seed`) and **`seed_emote`** (`server`, `name`, a server we own) save a
generated picture as Upload in the sticker tab and Server settings' Add emote do
(`probe_link_seed.dart`), so a picker has a sticker and a server emote to hold without a file
picker.

**`drag_at`** (2026-09-24): `x`, `y`, `dx`, `dy`, `duration_ms` (default 400), `frames`. A timed drag
(`tester.timedDragFrom`) from a fixed POINT rather than a target's centre, for gestures that care
where they start: the iOS back swipe must begin in the 20 px strip on the screen's left edge. Also
the way to scroll a phone list by finger. Two scenarios use it or came with it:

- `fleet/mobile_swipe_back.json` (iOS Simulator, one peer, no server): opens Saved messages, a
  70 px drag from `x: 6` settles back, a 300 px one pops to Chats. STALE since 2026-10-07: its
  expression-panel steps (the chat's `PopScope` blocking the swipe, "Show keyboard") describe the
  keyboard-slot panel, which is now a modal sheet (wiki `ui_mobile`); rewrite them before the next run.
- `fleet/vc_join_during_call.json` (desktop, a, b and c, 3 strangers): c joins the server while a and b
  sit in its voice room; c's sidebar must name both BEFORE it enters, then every sidebar shows three
  muted rows and every bar says Relayed (ONE connected leg is enough for that badge: read `ICE route
  to` in each log for a leg to each). Then the reverse: c is kicked, joins again and sits first, a and
  b enter after it. Who dials follows the random ids, so run it twice or more.
- `fleet/chat_panel_fixes.json` (desktop, a and b, creates and deletes `chat-probe`): the DM profile
  panel at its default width, dragged narrow and to the minimum (avatar shrinks with the banner,
  icon strip moves under the name, Verify stacks under its text) and to the maximum through
  `scroll` on `semantics:Resize the profile panel`; the header order (split view, then the panel
  toggle last); the hover bar centred on a one-line row; and a channel with nobody typing (no strip
  above the composer).

`chat_mobile.json` shoots the expression picker on each tab. Since 2026-10-07 it is a tall modal sheet
with a scrim, so a tap on the chat above it closes it (the scenario's tap on a message lands on the
scrim, which also works).

## Rules that are not optional

- **The fleet talks only to servers the fleet creates.** These are real identities on the real
  relay writing real CRDT ops. A fleet peer joining one of Vitalik's servers pollutes his data and
  replicates it to his phone. Create it in `steps`, delete it in `cleanup` (the only exceptions
  are the lead-approved "Long-lived fixtures" above).
- **Put `${RUN}` in every message you send.** It is unique per run. The relay's availability cache
  holds undelivered traffic for three days and the fixture identities are STABLE across runs, so a
  `wait_for` on a fixed string can be satisfied by an EARLIER run's message — passing before the
  send it was waiting for.
- **Never widen an instance's window below 960 logical pixels.** Under 600 the app switches to the
  mobile shell, and a desktop scenario driving the mobile shell fails for a reason that looks like a
  bug. `Set-FleetWindows` tiles with that floor.
- **`Stop-Fleet` only kills processes under `build/fleet`.** Vitalik's real Hollow may well be open
  during a run; it has a different exe path and data directory and does not conflict with anything.
- **The probe never takes the foreground (`_pinViewFocus()`, `integration_test/ui_probe_test.dart`,
  2026-09-25).** Before it, every tapped field asked Windows to focus its window: when Windows
  agreed, the fleet window stole the foreground and Vitalik's keystrokes in other apps landed in
  the probe ("links", "low", a server named "low"); when Windows refused, focus parked at the root
  and Escape and Enter reached nothing. The `nh` / `dw` / `ow` fragments this page once blamed on
  CPU load were almost certainly this. The probe now tells the framework its view is focused and
  drops the engine's focus events; keep it. Enter in a single-line field is the `key: submit` op
  (a synthetic Enter key never fires `onSubmitted`).

## Traps, each of which cost a run

- **A second `enter_text` into the same field typed into nothing (fixed Nov 26, A16).** The
  test binding asks for the keyboard only when `focusedEditable` changes, and on a live app no
  mock text input clears it when the field loses focus (a button press), so typing into the field
  it focused last went nowhere: F5 setup run 1's second friend request from an open Friends
  manager "never left the node" (the field was empty and Send request returns silently on an empty
  field). `enter_text` now resets `focusedEditable` first, so the field is focused again as a
  click would. Also: with a dialog open, `semantics:Add friend` index 0 is the rail button under
  the barrier (not hittable); tap the dialog's own tab instead.
- **An in-app restart (`relaunchApp`, e.g. "Restart now" under Always relay calls) replays
  the peer's inbox** (t18, #146). The waiter relaunches the same probe exe with the same env,
  and the new probe re-runs `inbox.jsonl` from line 1: on 11-19 it re-toggled the setting and
  restarted again in a loop. Before such a tap, start a guard on the peer's machine that
  waits for the old pid to exit and then keeps `build\fleet_out\<x>\inbox.jsonl` empty for
  30 s, then stop the relaunched process by PID: it never answers the agent. `-Attach` does not see `windows:` peers from the Mac; use `fleet_send.ps1`.
  **Never tap a restart on a macOS peer:** the relaunch goes through LaunchServices (`open`),
  which drops `HOLLOW_DATA_DIR`/`HOME`, so the new process could boot on the real profile.

0. **The probe binding used to swallow the Navigator's pointer cancel** (fixed 2026-09-26).
   A route pushed mid-gesture (a long press opening a sheet) cancels the active pointers, and
   `LiveTestWidgetsFlutterBinding` counted that cancel as a DEVICE event and dropped it, so the
   row's recognizers stayed stuck and every later tap and long press on it did nothing. A real
   phone never had it. `ui_probe_test.dart`'s `_ForwardCancels` passes PointerCancelEvents on;
   keep it. Memory `feedback_probe_binding_drops_pointer_cancel`.

1. **An instance that dies takes its reason with it.** An unhandled app exception ends the test
   body, the body IS the app, so the process exits — and in a fleet that looks like one instance
   that silently stops answering. Three things now catch it: the probe mirrors `debugPrint` into
   `<out>/stdout.log`, `FlutterError.onError` appends to `errors.log`, and both scripts check
   `HasExited` on every poll and print the log tails instead of timing out.
2. **NEVER launch an instance with `-RedirectStandardOutput`/`-RedirectStandardError`.** It looks
   like the obvious way to capture a dead instance's last words, and it flips `Start-Process` into
   inherit-handles mode: every instance then holds a duplicate of the launcher's stdout pipe, so
   `fleet.ps1 -Live | anything` never returns even though the script finished. Measured: 1s
   launching plain, 45s (the timeout) with redirection. That trap cost ten minutes a time, twice,
   before it was understood. The probe writes its own logs from inside instead — same information,
   no handle. (`nul.txt` is also not a usable filename: Windows reserves the NUL device, extension
   and all.)
3. **Annotation mode kills a probe instance dead.** The pencil in the title bar drives
   `windowManager.maximize/setBackgroundColor/setAlwaysOnTop` against a window that never went
   through `main()`'s `waitUntilReadyToShow` + `setAsFrameless`. No Dart exception, nothing in any
   log, process gone. It works in the real app. `windowManager.ensureInitialized()` is now called in
   `setUpAll` and does NOT fix it. Do not aim a scenario at it.
4. **Tapping a Text that is not a control silently does nothing and PASSES.** The delete-server
   confirmation has the words "Delete server" as its TITLE and as its button; index 0 is the title.
   `_requireHittable` cannot catch this one, because the title genuinely is hit-testable. When a
   confirm step appears to do nothing, count the matches first.
5. **`Get-Content` on a one-line file returns a bare string, and indexing a string gives a Char**
   (`[System.Char] does not contain a method named 'Trim'`). Every read of an outbox is wrapped in
   `@()`.
6. **The Accept button only exists on the INCOMING tab.** Waiting for it from the Friends tab is a
   30-second timeout that reads exactly like a delivery failure, while the provider dump says
   `pending (incoming)` the whole time. Read the dump before believing the timeout.
9. **Two `hover` steps in one journey killed the instance (fixed 2026-09-06).** `_hover` cached
   its mouse gesture but called `addPointer` on EVERY hover, so the second hover added the same
   pointer twice and `MouseTracker` asserted (`(event is PointerAddedEvent) == (lastEvent is
   PointerRemovedEvent)`), which ends the process with nothing in the app logs. The pointer is now
   added once and only moved afterwards. Related: the hover bar is an `OverlayEntry` that hides
   60 ms after the row loses the mouse, so park the pointer somewhere harmless (the composer hint)
   before tapping a control the bar could sit over.
10. **A peer's typing notice cannot be screenshotted (2026-09-24).** Typing sends are throttled to
   one per 3 s, and a second `enter_text` into the composer is cleared before the next frame, so
   the receiving peer never holds the label long enough for a `shot`. The label's placement is
   shot by `test/screenshots/typing_label_screenshot_test.dart` instead; a fleet scenario can only
   prove the idle case (nothing above the composer).
11. **`open_channel` on a voice room only JOINS it (2026-11-22).** The sidebar's voice row joins on
   the first tap and opens the room's stage (and its chat panel) only on a tap while joined, so the
   main pane stays on the text channel and every wait for the room's chat times out. Open it twice
   (`wait_for semantics:Leave the room` between, `type:CallStage` after), and again after Settings
   closes: the shell goes back to the text channel it showed before.

## What the dump adds for a fleet

`map-*.md` now carries, alongside the widget list: `identity` (this instance's peer id and whether
it loaded), `connection` (the overall connection provider, not node status), `friends` with status
and direction, and `dms` / `channelMessages` as per-conversation counts plus the last three bodies.
**One instance can never disagree with itself about these; two can, and that disagreement is the
whole bug class.** Counts rather than bodies on purpose: forty message bodies bury the one line that
matters.

## The ladder (from the design, section 6)

1. **Two peers, text.** ✅ `friend_dm` (request, accept, DM both ways, ~29s),
   `server_invite_message` (create, invite, join, channel message both ways, delete, ~33s),
   `unread_line` (the "new messages" line and its rail mark, ~2min).
2. **Two peers, moderation.** Kick and watch them vanish from the member panel AND lose the server;
   ban and watch a rejoin fail; mute and watch the composer refuse. Not built.
3. **Three or more, roles and visibility.** Restricted channels, access labels granted and revoked
   live, role badges. Per-channel MLS subgroups have a real UI surface here. Not built.
4. **Files and vault sharding.** The auto-download gate on the receiving side, the Files & storage
   page's numbers, shards distributed across N real peers and a restore. Not built.
5. **Media.** Joining a VC, participant rows, mute/deafen propagation: fine. **Screenshots cannot
   prove video** — platform views do not appear in them, so a WebRTC surface is black whether it
   works or not. The right signal is stats (`RTCVideoRenderer.videoValue` dimensions, `getStats`
   `framesDecoded` climbing), which needs a new `expect_stats` op. Start every instance MUTED: four
   live captures on one machine is a feedback loop. Not built.

## Trap 7 and 8, and when a journey is a SCRIPT (2026-08-27)

7. **A double-quoted PowerShell string eats `${RUN}` before `Expand-FleetVars` sees it.** It expands
   as a (nonexistent) PS variable, so the app is sent `"from a "` and the `wait_for` waits for a
   string nobody will ever send. Message literals in a hand-written driver must be SINGLE quoted;
   scenario JSON is immune.
8. **`enter_text` reports success into a composer that stays EMPTY.** Twice, both times on the send
   immediately after a peer RECONNECTED, where the burst (PeerJoined, key exchange, sync, profile
   updates) rebuilds the chat pane and the text lands on a controller about to be replaced. Neither
   `field` nor `hint:Message #general` helped. **TAP the composer first**, the way a user does. And
   make every send `wait_for` its OWN optimistic row before another peer waits on it, or a send that
   never happened is indistinguishable from a delivery failure and you debug the wrong app. The `ok`
   lied and `look` lied; the SCREENSHOT settled it in one glance.

**A journey where a peer has to LEAVE and COME BACK is a script, not a scenario JSON.**
`scripts/fleet_owner_offline.ps1` (owner-offline join, ~3 min, rung 2 of the ladder): `quit` has no
relaunch, so the owner could never return to delete its own server, which the cleanup rule requires.
Dot-source `fleet_lib.ps1`, set `$script:FleetVars` before it, and relaunch one peer by replicating
`Start-Peer` WITHOUT `Reset-PeerData` — a fixture restore would throw away the very server the
journey is about. Reset `$script:FleetConsumed[$peer]` when you wipe its outbox.

## fleet_pending_join.ps1 (pending server joins, 2026-08-29)

A pending server join that outlives BOTH sessions, across two REAL instances, proving the `~join` ring
path the Rust harness cannot: `node/test_harness.rs` proves the ops converge in one process; this
proves the app does it, in the widgets, over the real relay, with ZERO OVERLAP. a and b are never
online together until the last step, so every hop has to survive in the relay's availability rings and
be replayed on a room join. Another script rather than a scenario JSON, for the same reason as
`fleet_owner_offline.ps1`: `quit` has no relaunch, and this journey needs peers to leave and come back.

**Standard journey, 8 gates:** G1 a creates the server, `#general` is there, invite captured. G2 b sees
the "Joining server" toast (soft). G3 b shows the PENDING tile with nobody online. G4 b holds NO real
server yet (dump). G5 a returns ALONE and admits b from the ring (member panel grows to two, the gate
that proves the ring path works). G6 b returns ALONE, a long gone, to a REAL server with a channel list
(the buffered admission, snapshot, welcome, op log, has to reach it the same way; this is the return
leg). G7 a message each way once both are finally up (proves the MLS group actually formed rather than
the CRDT half landing on its own). G8 cleanup: a deletes the server it created.

**`-DeleteBeforeMessage` replaces G7 with a 9th-gate journey (G7d/G8d + cleanup = 9 gates)**, the case
that caught `feedback_mls_first_fallback_dead_targets`: a peer admitted through the ring holds the CRDT
half of the server and NO MLS leaf, since the leaf only forms on first co-presence, when its bootstrap
KeyPackage finally reaches somebody who can answer it. With the switch, a comes back and deletes the
server IMMEDIATELY, before any message can pull b's leaf into existence, and b has to lose the server
anyway, which only works if the plaintext `CrdtOpBroadcast` twin is sent unconditionally. Run 1 caught
the bug live: b logged `Received MlsChannelMessage for unknown group` and kept the server for good.

**Five relaunches total** across the two journeys (`Restart-Peer`, the same helper `fleet_owner_offline.ps1`
uses, relaunches ONE peer on its EXISTING data dir, no `Reset-PeerData`, since a fixture restore would
throw away the very server the journey is about) and `Stop-Peer` (kills the process, waits ~1.5s for the
SQLCipher WAL lock to release before the data dir is touched again).

**`Wait-ForConnected` helper:** "this peer is up and on the network" without depending on which screen
it booted into. Waits for EITHER `tooltip:Online` (the user bar's `connectionVisual()` label, which in
Dock mode lives only in the status dot's tooltip) OR `text:Connected` (the relay card's state word on the redesigned Home, since 2026-09-23; before that the old Network card's),
never `text:Online` alone, because the member panel prints that word as a section divider and would
false-match for a peer that is actually offline. A peer that lands straight in a server view (which is
what a freshly-arrived server does, it self-selects) never shows either literal word on its OWN, and
waiting for the wrong one cost a whole run before this helper existed.

**The `$args` guard, and the trap it closes.** `powershell -File` does NOT reject an unknown or
not-yet-declared `-Switch`, it silently drops it into the script's `$args` array and binds the rest of
the parameters normally. Before `-DeleteBeforeMessage` was a declared `[switch]`, a mistyped or
not-yet-implemented flag ran the STANDARD 8-gate journey and reported a clean PASS for a journey nobody
actually asked to run, the kind of green that means nothing. The fix generalizes: `if ($args.Count -gt
0) { throw "unrecognised argument(s): ..." }` right after `param(...)`, before anything boots. Any fleet
script taking a new switch should add it to `param()` FIRST and let this guard catch the interim state,
rather than trust that PowerShell will reject a bad flag on its own: it will not.

`-Fresh` (via `Start-FreshFleet` in `fleet_lib.ps1`, `-Onboard -Fresh -Peers a,b`) deletes the fixture
identities before onboarding, same as the friend journeys: the relay's availability rings hold this
server's traffic for three days under a STABLE identity, so a reused fixture can be served an EARLIER
run's parked join or resolution.

## fleet_file_card_states.ps1 (honest file card states, 2026-09-05/06)

Two peers, fresh identities, non-image 600 KB `.bin` files (no inline-bytes path, no thumbnail).
G1 friends + DM both ways; G2 b returns alone to a DM file, taps Download, the card names the
offline sender, a returns and the bytes land with NO tap (the queued ask self-heals); G2b hover the
row, `Stop waiting for this file` in the bar, the card is back to Download, ask again, re-queued;
G3 a's own copy of file two is deleted from disk while a is closed, a returns, b's card reads
`probe-a no longer has this file` (the chat-open sweep asks on its own with auto-download
on, the default, so the caption can appear BEFORE any tap: every download step waits for
the control OR the caption); G4 the same round trip in #general with the channel wording; C the
owner deletes the server. Files land on disk as `{file_id}.{ext}`, so copies are matched by
size + SHA-256, never by name (the sender's `.stream_send_*.tmp` ciphertext has the right size and
the wrong bytes). "Nothing to delete" throws, because a holder that never held is not the case
under test. State 4 (retention) is not fleet-drivable (30-minute sweep, day-scale windows);
the harness and the widget test cover it. Memory `project_file_card_honest_states`.

## fleet_friend_readd.ps1 (remove then re-add needs fresh consent, 2026-09-06)

Two peers, fresh identities, both ONLINE throughout, six gates, about 3 min per run. G1 a requests and b accepts on the Incoming tab, both dumps read accepted. G2 a removes b and BOTH friends lists are empty in the dump, not just the empty-state widget: a tombstone row would leak into every consumer. G3 a re-adds, b gets a NEW incoming request, and after a 25 s settle nobody is a friend anywhere (a pending outgoing with a cancellable row, b pending incoming, both Friends tabs "No friends yet"). That is the bug's surface, CI's `readd_while_online_requires_fresh_consent`: a's fresh request used to be flipped to accepted by a parked copy of the FIRST accept. G4 b accepts for real and both converge. G5 a message each way, which is the DM room the accept now routes through. G6 reads both `hollow_debug.log`s from a line mark taken at boot and fails on any `Ignoring stale FriendAccept` in a journey where every accept was legitimate; it WARNs when no accept line is found at all, because a gate that passes on a missing file never ran. Runs 2026-09-06: 3 of 3 on G1 to G4 and G6; G5 failed once on a composer swallow (`enter_text` reported success, the field held `dw` and lost focus, Enter reached nothing), so `Send-Dm` retries three times and screenshots each swallow. The same two-character fragment hit `fleet.ps1`'s own onboarding once (display name saved as `ow`, step 15 timed out) while a Rust suite saturated the CPU and did not recur idle, the third sighting after `nh` and `dw`; load is the amplifier, and the fresh onboarding has no retry yet. Final run on the finished tree 2026-09-06 19:32: six of six gates, 2:51. Traps closed here: `-like "*[HOLLOW-FRIENDS]*"` reads the brackets as a character class and matches every line, so log filtering is `.Contains` and the read is `-Encoding UTF8` (`fleet_file_card_states.ps1`'s `Write-Evidence` still has the `-like` form and filters nothing); the Friends manager is a barriered dialog, so every phase opens and closes it explicitly and tabs are addressed as `type:_TabButton>text:X` (since the 2026-09-25 dialogs pass: `type:HollowChip>text:Friends` / `Requests` / `Add friend`, one Requests tab where Incoming and Outgoing were; its empty line is "No requests waiting", the decline is `semantics:Decline friend request`).

## The five dialog redesigns (2026-09-26)

- `fleet/redesigns_after.json` (Windows, a and b): a creates a server, b joins; the compact card
  and a `hover` on its "View full profile", the full profile and its More menu, your own profile
  into the showcase editor (Add block, a Text block, Escape asks to discard), Files & storage as
  the owner (then `reveal` "How long things are kept" and open the Files menu) and as the member.
  Welcome needs no journey: `-Onboard -Fresh` drives the new first run ("Create an identity").
- `fleet/redesigns_after_mobile.json` (Mac mini simulator, peer a): Server settings list, Files &
  storage top and scrolled, the retention sheet, your own profile sheet from Members, the phone
  editor with its Add block sheet and discard ask. A profile sheet COVERS the Back button: close
  it with a `tap_at` on the scrim first.
- The MAIN Mac mini is always on: use it for every phone check without asking. Commits happen on
  Windows only; ship uncommitted files to the mini with `tar` over ssh, and never reset its tree
  afterwards (Vitalik just `git pull`s there).

## Design ID-1 and the selector drift (2026-10-01)

**Onboarding answers the phrase check.** A new identity shows its phrase once and asks for
three words back. `capture from:"phrase"` reads the words off `RecoveryPhraseGrid` (never
the clipboard, never the deduped text of the grid), `answer_phrase value:"${PHRASE}"` fills
the "Check your copy" fields, then `tap dialog > text:Check`. `fleet.ps1 -Onboard` keeps the
throwaway phrase beside the fixture as `fixtures\<peer>.phrase`; read it with
`Get-FixturePhrase` (fleet_lib) for any journey that recovers or joins with the phrase.

**`arm_file_pick path`** answers the NEXT file picker pick or save with that path (the
plugin's platform is swapped for one call): Welcome's "Restore from a backup" and Settings'
backup export. A restored backup on a fresh peer is how a waiting (pending) device is made.

**The link code** renders as `A B C D E F - G H J K`; the field takes it with or without
the dash, in any case. The presenter's prompt is "Add this device?" naming the joiner's
host name and platform; its button is "Add device".

**More peers than the scripts stage.** Robocopy `build\fleet\a` to `build\fleet\d` and
launch it with its own `HOLLOW_DATA_DIR`, `UI_PROBE_OUT` and `UI_PROBE_PEER` (the same
env `Start-PeerProcess` sets); `fleet_send` then drives it like any peer. A relaunch the app
does itself (link import, Erase now) replays the inbox from line 0: truncate `inbox.jsonl`
and delete `live-ready` before the new process starts.

**Selectors that drifted with the 09-26 design pass (all fixed session 23).** Address
widgets, not copy, wherever one exists:
- composer: `type:ChatComposerRow > type:EditableText` (hints read `Message <name>` /
  `Message #<channel>` / `Note to self`); join field `hint:Invite link`.
- Friends manager tabs: `type:_FriendsManager > type:_TabBar > semantics:<tab>`. The ROUTE
  itself is labelled `Friends`, so an unscoped `semantics:Friends` taps the whole dialog.
- Settings `type:SettingsPlace` (close `semantics:Close settings`), server settings
  `type:ServerSettingsPlace` (close `semantics:Close server settings`); member rows
  `type:_MemberRow` keyed `member:<master>`; device rows `type:_DeviceRow`.
- link: 10-char code regex `([A-Z2-9](?: [A-Z2-9]){5} - [A-Z2-9](?: [A-Z2-9]){3})`, prompt
  `Add this device?` / `Add device`; destroy-everywhere also types the fixture phrase.
- GIFs: `semantics:Emoji, GIFs and stickers` then `semantics:GIFs`; `reveal` a `type:_GifCell` index before its tap (the masonry fills column by column and the trending feed changes daily, so a tall first GIF puts index 1 under the panel's fold).
- An edited message is ONE text `body (edited)`: wait with `contains:`, and a reply's quote
  repeats the original, so `contains:` on it hits the quote first.

## A waiting device and the backup-wait toggle (session 26)

**Making a waiting device on Windows:** a: Settings > Security > `text:Export` with
`arm_file_pick` at a path, the dialog's two `dialog > type:EditableText` (index 0 and 1)
get the passphrase, `dialog > text:Export`, wait `contains:Backup exported`. Then an
emptied peer (`win_relaunch.ps1 -Peer d -Wipe`): `arm_file_pick` the same path, tap
`text:Restore from a backup`, type the passphrase into `type:EditableText`, `text:Restore`,
wait `text:Waiting to join your identity`. a is asked (`text:A device wants to join`,
`dialog > text:Later`) and Devices shows a `text:Waiting` row. The toggle sits under
Security > `semantics:Show advanced settings` (collapsed again every time the page is
left), `semantics:Let restored backups join on their own`, phrase into
`dialog > hint:Your 24 words, in order`, `dialog > text:Turn off` / `Turn on`. The
relay keeps every recovery shown, so a later run on the same fixture starts from that
state: `-Onboard -Fresh` the peer first. Driver and the phone batches: `build/fleet_out/kept/session26/helpers` (gitignored).

**Other selectors:** a linked device's row menu is `semantics:More options for <name>`
(e.g. `Phone`), then `text:Remove device` and `dialog > text:Remove device`; the removed
phone waits on `text:This device was removed`.

## fleet_all.ps1 (session 23)

`powershell -File scripts\fleet_all.ps1 [-SkipBuild] [-Only a,b] [-From x] [-KeepFixtures]`
builds once, onboards fresh a,b,c (a stable fixture drags an earlier run's mailbox and
roster along), runs every scenario and journey with its own log in
`build\fleet_out\all\<name>.log`, and writes `summary.md` (one row per item, failed gates
under it). After each item it collects every peer log line matching
`[HOLLOW-SECURITY]|REJECTED|Dropped|Refused|Ignored` stamped after the item began into
`<name>-refusals.txt`: the honest-traffic check. Windows writes `hollow_debug.log` beside
the staged exe (`build\fleet\<peer>`), not in the data dir, and `-Build`'s robocopy /MIR
copies the build dir's own stale `runner\Debug\hollow_debug.log` into every peer, so a fresh
peer's log starts with thousands of lines that are not its own: take a line mark before
reading one (session 31). Opt-in only (`-Only`):
`fleet_relay_restart` (restarts the TEST relay box: `FLEET_RELAY_SSH` + `FLEET_RELAY`, both
refused when official), `fleet_relay_switch` (needs a second test relay, `-HomeRelay`), `fleet_at_rest` (seeds from an older build). Items take `args` (`-Keep`, `-Attach`)
and `keepUp` so `calls_after_vc` attaches to `calls_after`'s fleet. About 75 minutes for all.
Since session 24 each item also writes `all\<item>-<peer>.log` (that peer's app lines stamped
after the item began; the app never rotates to `.log.1`, it trims `hollow_debug.log` to its
last 2 MB at launch once it passes 10 MB), `-Build` stages a,b,c,d (fleet_destroy's d), and
an item with `fresh = $true` gets `-Onboard -Fresh` of its own peers first: the relay replays
an earlier item's friend requests to a restored fixture for three days, so a journey that
needs "no contacts yet" cannot share fixtures with friend_dm. `Stop-Fleet` waits up to 30 s
for killed instances to exit (a still-locked `messages.db` broke the next reset once).

**The regression scenarios (session 24, `fleet/regress_*.json`).** `regress_channels` (a,b,c:
rename and delete reaching members, edit/react/reply/delete in a channel, pin, @mention marker),
`regress_social` (fresh: profile audience while a request is pending, nickname
claim + lookup, block/unblock), `regress_media` (fresh, `-StepTimeoutSeconds 300`: video,
the auto-download switch turned off holding back a 6 MiB file until b taps Download, a 40 MiB
file over the 34 MiB send limit that a's attach refuses with the "is too big to send" notice
and that never reaches b, a `Voice message.ogg` attachment that goes out as a voice note and
arrives with the switch still off), `regress_voice3` (three in a voice channel, one leaves, screen-share
watch opt-in). Fixtures: `python scripts/make_regress_fixtures.py` (needs an ffmpeg with
libx264 and libopus; `C:/ffmpeg/bin` has both). `regress_app_lock` is NOT in fleet_all and
must not run on Vitalik's Windows account: the app lock's unlock secret lives in
`%APPDATA%\com.anonlisten\hollow\flutter_secure_storage.dat`, ONE file shared by every Hollow
exe on the account (fleet copies and his installed app), and turning the lock off deletes it.
Run it on the Win10 VM, or copy that file aside and back.

Selectors that moved again (session 24): removing a friend is `semantics:More for <name>` >
`menu > text:Remove friend` > `dialog > text:Remove friend` (the confirm's title is
`Remove <name>?`); the voice channel's leave control is `semantics:Leave the room`; "Stop
waiting for this file" lives in the hover bar's `More message actions` menu; a friend chip
with unread messages reads `<name>, 1 unread`, so open a DM by
`type:_FriendChip > semantics:<name>`, never a bare `semantics:<name>` (it hit the member
panel row and opened a profile card); on a phone, a tab that is not showing is Offstage and
its widgets no longer count for `wait_for`, so open the tab first (mobile_friend_dm waited for
b's DM on the Friends tab); a settings row below the fold is not built at all, so `reveal`
cannot find it: `scroll type:Scrollable` then `wait_for`. Files on disk are HFE1 ciphertext:
match a copy by the plaintext length in the HFE1 header or SHA-256 via `export_attachment`.
`fleet_owner_offline.ps1` is Windows-only (`$env:TEMP`).

**Trap: never link a fleet FIXTURE identity to another device.** Linking Windows `a` to a
phone left the phone with a newer roster; every later scenario restored the older fixture,
whose inbox proof the relay then refused (version mark), so friend requests deposited for
that identity never reached the Windows copy (`friend_dm` "No requests waiting"). Since
ID-1R (2026-10-02) the relay folds rosters instead, so an older roster no longer loses the
inbox, but the relay keeps what the linked device showed (a removal sticks there too). Use
throwaway copies for cross-platform links, or onboard fresh afterwards.

`fleet/moderation.json` (a, b, c): #staff for moderators and up, promote c, a's post reaches
c and never b, kick b, rejoin, ban b, refused rejoin, delete. It found the co-member roster
bug (wiki rust_social).

## Honest scope

The fleet proves the app DOES the thing. It does not prove the thing FEELS right, and it does not
replace Vitalik using Hollow. What it replaces is the part where he has to be the test harness.

## What `unread_line` is actually for (2026-08-21)

Worth reading before writing the next scenario, because it is the clearest example of the
kind of thing ONLY this harness can answer.

The unread line's index maths and its read pointer both have widget tests, and both hand the
pointer in BY HAND. What no widget test can reach is the **moment** the pointer is captured:
`markDmSeen` runs from five places (the sidebar's selection callback before the pane exists,
the pane on load, the scroll handler, a context menu, a notification tap), any one of them can
clobber the entry pointer, and every one of them is only real when a message actually arrives
over the relay. So the journey is: a reads, a walks away, b sends, a returns — the line is
there and STAYS there three seconds later; a quiet return draws none.

Two things the scenario teaches about writing these:

- **`expect_count` on a semantics label only sees BUILT widgets.** After twenty more messages
  the line is far above the viewport, and a `ScrollablePositionedList` does not build an
  off-screen row, so asserting the line at the bottom of a long conversation fails for a
  correct app. That is not a bug in the test; it is the reason the rail carries the jump.
  Assert the rail mark, tap it, THEN assert the line.
- **A `HollowPressable` with a `semanticLabel` matches `semantics:X` TWICE.** Use
  `index: 0` to tap it and a unique `tooltip:` target to count it.

## The iOS Simulator backend: the same fleet on the Mac mini (2026-09-05)

The fleet runs on two iOS Simulators on Vitalik's Mac mini with the SAME three scripts, the same
op vocabulary, the same scenario format and the same send script. `fleet_lib.ps1` picks the
backend from `$IsMacOS` (absent under Windows PowerShell 5.1, so nothing changes there). pwsh 7
lives at `~/powershell/7/pwsh`, linked into `/opt/homebrew/bin`; every command below is run
over LAN SSH from Windows (`ssh jabun@192.168.18.2`, memory `reference_mac_ssh_build`).

```
pwsh scripts/fleet.ps1 -Build -Peers a,b                 # flutter build ios --simulator -t integration_test/ui_probe_test.dart, install into each
pwsh scripts/fleet.ps1 -Onboard -Fresh -Peers a,b        # the MOBILE welcome flow, stamps ~/hollow_fleet/fixtures/<peer>
pwsh scripts/fleet.ps1 -Live -Peers a,b                  # 15 s from fixtures
pwsh scripts/fleet.ps1 -Scenario mobile_friend_dm         # 38 s, 33 steps, both directions
pwsh scripts/fleet_send.ps1 -Command "$(cat /tmp/cmd.json)"   # peer-tagged batch, exactly as on Windows
pwsh scripts/fleet.ps1 -Stop
```

**What differs, and only this:**

- **A simulator keeps whatever app was installed last, from ANY tree.** A BEFORE run on Nov 22
  drove the AFTER build that way (two trees, one `hollow-r`). `Test-PeerStaged` now compares the
  installed app's `kernel_blob.bin` and `hollow_core` with this tree's build
  (`$SimStampFiles`) and reinstalls a stale one, as the macOS backend restages a stale copy.
- **One simulator per peer**, named `hollow-<peer>`, created on first use from the newest iOS
  runtime (`FLEET_SIM_DEVICE` picks the type, default iPhone 17 Pro). `Stop-Fleet` terminates
  the app in every `hollow-*` device and nothing else.
- **Everything the app writes lives in its own container.** An iOS app can write nowhere else,
  so the data directory is `<container>/Documents/hollow` and the probe output is
  `<container>/Documents/probe_out`; `build/fleet_out/<peer>` is a SYMLINK there, refreshed on
  every launch (the container UUID changes with every `simctl install`), so every reader of an
  out directory keeps its usual path. Fixtures are mirrored with rsync, not robocopy.
  So the NEXT run's launch wipes the previous run's shots: copy them off (`tar` over SSH)
  between two scenarios, never after a chain of them.
- **Configuration is a file, not the environment.** `Platform.environment` is EMPTY on iOS
  (zero variables, measured, while `ps eww` on the same process showed every `SIMCTL_CHILD_`
  value present). `Start-Peer` writes `<container>/Documents/probe.env` (KEY=VALUE lines) and
  the probe reads it in `setUpAll` through path_provider (`probe_env.dart`). The probe also
  calls `setDataDir` + `overrideHollowDataDir` itself for a file-sourced data dir, because the
  real app does that in `main()` and the probe never runs `main()`.
- **The device must be SHOWN** (`Start-SimDevice` does it). Since Xcode 27 there is no Simulator.app: DeviceHub shows a device through `open "devices://device/open?id=<udid>"`, and a device shown once keeps rendering after DeviceHub moves to the next (memory `feedback_xcode27_no_simulator_app`). A headless boot
  renders one frame and then produces none, and the probe's first `tester.pump` waits forever
  with an empty stack. That cost an hour to find; the VM service's `pause`+`getStack` on the
  isolate is what showed the idle loop.
- **The mobile onboarding walk** (`$onboardStepsMobile`): no `Connected` text anywhere, so the
  node coming up is `wait_for` on the `connection` PROVIDER; the Settings profile row is
  addressed by its subtitle (`text:Name, status, avatar & banner`); typing the name raises the
  software keyboard, which pushes `Save profile` off screen, so `scroll` first; `semantics:Back`
  instead of Escape.
- **Firebase.** The probe initialises Firebase on mobile the way `main()` does. Before that the
  push service's synchronous throw (`No Firebase App '[DEFAULT]'`) escaped `catchError` and
  marked a running, relay-connected node as `NodeStatus.error`; `node_provider.dart` now guards
  the push init with a try/catch too, because push is optional and the node is not.

**Runner improvements the mobile shell forced, all platform-neutral:**

- `wait_for` takes `provider` + `equals`/`matches` (polls the dump's provider snapshot).
- The dump reads `overallConnectionProvider` directly once the node and the relay-status
  notifier exist; it is derived, so nothing but a watching widget ever created it, and the
  mobile shell watches it only inside a chat.
- A target with no `index` and several matches picks the first one a finger can REACH. The
  mobile shell keeps every tab mounted (under `Offstage` now), so a friend's name can exist once
  per tab, and tree order says nothing about which one shows. An
  explicit `index` stays literal.
- The tap guard accepts a hit on a box ABOVE the target when that box is on the target's own
  ancestor chain (a row whose label is not itself hit-testable). The failure text now also
  names the target's chain, so "a sibling under a common parent" and "an overlapping surface"
  read differently.
- `semantics:X` also matches a label that starts with `X,`: a badge turns the tab into
  `Friends, 1 friend request` and must not make it unaddressable.
- `UI_PROBE_TRACE=1` narrates the three boot awaits.

**Driving the phones by hand (session 23).** Batches go through `fleet_send.ps1` on the
mini with the JSON shipped as a file (`tr -d '\r' < f | ssh ... "cat > /tmp/x.json"`, then
`pwsh scripts/fleet_send.ps1 -Command "$(cat /tmp/x.json)"`). A peer relaunched on its
EXISTING data (link import, after a reinstall) is `xcrun simctl launch` after recreating
`<container>/Documents/probe_out` and the `build/fleet_out/<peer>` symlink (probe.env
persists); a new build reinstalls with `simctl install` and keeps the data container, but
`probe.env` names the old container path, so rewrite its two paths. `simctl privacy <udid>
grant microphone|camera|photos com.anonlisten.hollow` KILLS the running app. The phone chat
has no `ChatDropZone`, so `attach_file` cannot stage there: `arm_file_pick` then tap
`semantics:Attach a file` and `text:File`; send is `semantics:Send message`. Never tap a
picker without arming it first: the native picker opens and only a relaunch clears it.
Call screen: answer `semantics:Accept`, hang up `semantics:Leave the call` (the captions
"Accept"/"End" sit outside the buttons). `xcrun simctl io <udid> screenshot` shows what the
app's own shot cannot (the software keyboard).

**iOS trap: the notification prompt (t18-archive, 2026-11-19).** A throwaway sim never answers
the system "Hollow Would Like to Send You Notifications" alert, and `simctl privacy` has no
notifications service, so the alert stays up for the whole run. It keeps the app `inactive`:
`appLifecycleProvider.isBackground` is true, so a channel post takes the OS-notification path,
in-app banners (`MobileInChatBanner`) never show, and the on-screen gate counts NO channel on
screen (pushed files stay cards). The probe draws the Flutter tree, never the screen, so its
shots never show the alert; only `xcrun simctl io <udid> screenshot` does. Any foreground
notification, banner or on-screen check on an iOS sim is therefore blind: prove it on an Android
emulator (`fleet.ps1` installs with `adb install -g`, which pre-grants POST_NOTIFICATIONS) or by
hand. Since Dec 22 `scripts/ios_sim_tap/tap.sh <udid> "alert Allow"` answers it (see "Storage node
journeys"): a UI test inside the simulator, nothing injected on the host.
It bit again on Nov 21: `archive_unopened_mobile` Phase 3 ("a mention in #second shows the
banner over #general") failed on an iPhone peer and read like a product bug. A-MENTION (Nov 26)
logged the gate on both platforms: the iPhone took the mention (`mention=true`, not muted, not
viewing) and routed it to the OS because `bg=true`, and `xcrun simctl io <udid> screenshot`
showed the alert over the app; the Android emulator showed the banner over #general.
`mention_banner_mobile.json` is that proof on its own (plain post: no banner, mention: banner,
muted channel: silent), receiver `a` on Android (`FLEET_ANDROID_PEERS`).

**File fixtures are read where the PEER runs (t18-archive, 2026-11-19).** `attach_file` and
`arm_file_pick` open the path inside the app's process: an Android emulator cannot see a Mac
path (`PathNotFoundException`, then `'inTest': is not true` on the next tap), so push the fixture
first (`adb -s <serial> push <file> /data/local/tmp/<name>` + `chmod 644`) and name the device
path in the scenario (`onscreen_dm_over_channel_mobile.json`). `${REPO}` expands on the machine
that runs `fleet.ps1`: Windows peers driven from the Mac get the Mac's path, so a Windows
scenario with fixtures runs `fleet.ps1` ON the PC from its copy.

**Mobile scenario notes (`mobile_friend_dm.json`):** `Send Friend Request` (not `Send Request`),
`hint:Type a message...` + `semantics:Send` (Enter does not send), tap the composer before typing,
and the Chats list grows a row for a friend only once a message exists, so the receiver opens
the DM from Chats only after the sender has written. Everything else is the desktop journey.

**Desktop trap found while re-running `friend_dm` on Windows (2026-09-05):** `key escape` after
Send Request and the waits that follow reached nothing (focus had left the dialog), the Friends
dialog stayed open, and its barrier covered the DM tab at step 21. Escape from a focused field
works in isolation; a scenario cannot know where focus is by then. Dialogs are now closed by
their control, `tap type:_FriendsManager > semantics:Close` + `wait_for gone type:_FriendsManager`
(the Friends manager is a Material dialog, not a `HollowDialog`, so the `dialog` target does not see
it), and the scope is not optional: a bare `semantics:Close` matches the window title bar's close
button first in tree order, and that tap ends the process (it did). Predates the simulator work.

## The Android emulator backend: the same fleet on the Mac mini (2026-10-06)

`FLEET_BACKEND=android` (pwsh on macOS or Linux) swaps the simulators for Android emulators;
every script that loads `fleet_lib.ps1` follows it, `fleet_send.ps1` included. Same scenario
files, same op vocabulary. `mobile_friend_dm` passed first try once launching was fixed: 34
steps in 38 s, 56 s with boot.

```
FLEET_BACKEND=android pwsh scripts/fleet.ps1 -Build -Peers a,b          # APK for the host ABI only, adb install -r -t -g into each
FLEET_BACKEND=android pwsh scripts/fleet.ps1 -Onboard -Fresh -Peers a,b # ~2 min incl. a cold emulator boot
FLEET_BACKEND=android pwsh scripts/fleet.ps1 -Scenario mobile_friend_dm
FLEET_BACKEND=android pwsh scripts/fleet_send.ps1 -Command "$(cat /tmp/cmd.json)"
```

**What differs, and only this:**

- **One emulator per peer**, AVD `hollow-<peer>`, created on first use from the newest installed
  Google system image for the host CPU (`FLEET_ANDROID_IMAGE`, `FLEET_ANDROID_DEVICE` override;
  default `pixel_9`). Peers are single letters; the console port is fixed by the letter (a =
  `emulator-5554`, b = 5556), so the adb serial is the peer. Emulators stay up after `-Stop`
  (cold boot is the slow part); `adb -s emulator-5554 emu kill` ends one.
- **The app's files live inside the emulator.** Nothing is a host path: `probe.env`, the data
  directory (`app_flutter/hollow`) and the probe output (`app_flutter/probe_out`) are written and
  read through `adb exec-out|exec-in 'run-as com.anonlisten.hollow ...'` (debug APKs only).
  `build/fleet_out/<peer>` is a COPY, refreshed by `Sync-PeerOut` at the end of every run and
  every `fleet_send` batch. Fixtures move as tar streams and live in
  `~/hollow_fleet/fixtures-android`, apart from the simulator peers of the same letters.
- **Mobile onboarding steps**, as on the simulator.

**Traps, each found on screen:**

- `am start` 120 ms after `am force-stop` came back "delivered to top" (result code 3) of the
  activity still being torn down, and no process started: Start-Peer uses `am start -S -W
  --activity-clear-task`, waits for a pid and retries once.
- adb joins its arguments WITHOUT quoting: a `run-as` command goes over as one pre-quoted string,
  or a `>>` redirect runs as the shell user outside the sandbox (`Invoke-AppShell`).
- Started from SSH the emulator picks software rendering (lavapipe); `-gpu host` gives the M4
  through Metal. avdmanager's defaults differ from Studio's: a `<temp>` data partition (the app
  and its data vanish every boot), GPU off; `New-AndroidAvd` rewrites `config.ini`.
- The machine setup the build needs (JDK 21, SDK CMake for webcrypto's ninja, the Android
  OpenSSL paths) is in memory `reference_mac_ssh_build`.
- **Android cuts a backgrounded app's network within seconds.** `adb shell input keyevent
  KEYCODE_HOME` and three seconds later the log shows `Software caused connection abort`, then
  DNS failures: the relay sees the phone go, its nickname with it. That was the real behaviour
  for anyone who did not grant the battery exemption. Since wave 2 of resumable sessions the
  app closes the socket itself 10 s after HOME (`relay_suspend`) and the relay holds the session.
- **An FCM wake to a killed app can wait minutes.** The emulator's network drops Play
  services' idle push connection without telling it, so a wake sits at Google until the
  next GCM heartbeat (2 min 19 s measured, the interval is 10+ min). The app, token,
  relay, sidecar and sealed wake were all fine: the wake landed with the heartbeat and
  the fetch stored the DM. Send the host op `{"peer":"v","op":"gcm_heartbeat"}` (an
  `MCS_HEARTBEAT` broadcast; the app need not run) right after the act a push should
  follow; `fleet_link_matrix` roster_push does, and repeats it every 20 s while it waits.
  A system_server dead from `FinalizerWatchdogDaemon ... timed out` / `DeadSystemException`
  is the mini overloaded (load near 50), not the app: boot emulators when load is low.
- **Checked again 2026-10-31 (track b14-flakes): the emulator DOES get FCM wakes.** API 37
  `google_apis_playstore` image, debug APK from a worktree: HOME, `kill`, the friend's DM, then
  `gcm_heartbeat`; the killed app's push fetch stored the DM 4 s after it was sent
  (`[HOLLOW-FETCH] insert DM ...` in its hollow_debug.log). A worktree needs the gitignored
  `android/app/google-services.json` (and `ios/GoogleService-Info.plist`,
  `ios/Flutter/LocalSigning.xcconfig` for the simulator's arm64-only build) copied from
  `~/src/HOLLOW` before its first build. Never send a probe step to an away peer: Android
  freezes a HOME'd app about 70 s later and the step waits out 180 s (wait on the other peer).
  The phone back control is `semantics:Back` on Android as on iOS; at the top of the stack
  (Chats) there is none, so a soft Back there finds nothing by design.
- **Hollow's own battery-exemption prompt** (`RequestIgnoreBatteryOptimizations`) sat on top of
  the app after launch and came back in front on every return, wedging the probe until
  `KEYCODE_BACK`. Wave 2 removed the prompt and its permission; `fleet_lifecycle.ps1` still
  dismisses one if an older build shows it. Check with `dumpsys activity activities | grep
  topResumedActivity`.

## A mixed phone fleet: iPhone and Android in one run (2026-10-06)

`FLEET_ANDROID_PEERS=a,b` (pwsh on macOS) puts the named peers on Android emulators and every
other peer in an iOS Simulator, so one scenario or `fleet_send` batch drives an iPhone talking
to an Android phone. `Test-SimBackend $peer` / `Test-AndroidBackend $peer` answer per peer
(without a peer they answer for the machine); `-Build` builds the app and the APK only for the
backends its peers use; fixtures stay apart (`fixtures` vs `fixtures-android`). Peer letters
are unique across both, since `build/fleet_out/<peer>` is shared: the existing AVDs made a,b
Android and c,d the simulators.

```
FLEET_ANDROID_PEERS=a,b pwsh scripts/fleet.ps1 -Build -Peers a,b,c,d          # ~6 min, both apps
FLEET_ANDROID_PEERS=a,b pwsh scripts/fleet.ps1 -Onboard -Fresh -Peers a,b,c,d # ~3 min
FLEET_ANDROID_PEERS=a,b pwsh scripts/fleet.ps1 -Live -Peers a,b,c,d
FLEET_ANDROID_PEERS=a,b pwsh scripts/fleet_send.ps1 -Command "$(cat /tmp/x.json)"
```

**Lifecycle by hand, between batches:** an iPhone goes to the background with `xcrun simctl
launch <udid> com.apple.Preferences` and comes back with `xcrun simctl launch <udid>
com.anonlisten.hollow` (same pid: a resume, not a restart; the simulator keeps its socket, so
frames wait in TCP rather than being lost); Android with `KEYCODE_HOME` and `am start` as above.
Never send a probe step to a peer that is in the background: it waits for frames that never
come. The provider snapshot carries `online` (identities this peer shows online; it never lists
itself) and `nickname` (`claimed vitc1447`, `off`, ...) for exactly these journeys.

**What the first runs found (2026-10-06):** a server rename read one change late on a phone
(fixed: events wait for the CRDT actor's commit); a nickname died after ten minutes while the
app still showed it, and with the socket when Android backgrounded the app (fixed: the node
holds and re-claims it); a phone's accept lost to a dead socket never came again (fixed: a
replayed request is answered again). Nickname add, accept and Online both ways passed with
both phones in the foreground before any fix.

**Both roles, every phone scenario (session 44, 2026-10-10, main at 069a5baf = the 0.12.1 tree).**
Split the letters so EVERY scenario is cross-platform: `FLEET_ANDROID_PEERS=a,d` (a,d Android, b,c
iPhone) makes the two-peer scenarios Android-to-iPhone, the three-peer ones an Android owner with
two iPhones, and `mobile_mixed_social`'s pairs a-c and b-d still cross; then `FLEET_ANDROID_PEERS=b,c`
swaps every role. Each pass: fresh onboarding of a,b,c,d, `mobile_mixed_social`,
`mobile_voice_kick`, then fresh a,b for each of `mobile_friend_dm`, `mobile_call`,
`mobile_reply_deleted`, then `fleet_time_to_healthy.ps1 -Trip background` both ways. Pass 1
13/13 in 22 min, pass 2 15/15 in 24 min, each item run by a plain zsh loop on the mini with its
own log (shots copied off with `cp -RL` after every item: a simulator's out dir is a symlink).
`mobile_call` was the first call between an emulator and a simulator: "Voice connected" on both,
both directions. Time to healthy (targets 1.5 s / 3 s): a 5 s trip never suspends (the suspend
waits 10 s), connected p50 0.4-0.65 s, round trip 0.68-0.84 s; a 20 s trip
(`-AwaySeconds 20`) goes `reconnecting>connected` every time, iPhone p50 0.94 s / 1.19 s, Android
p50 1.04 s / 1.35 s. Build: cold both apps 19:36 (three Android Rust builds, since fixed in
cargokit: wiki `rules_platforms`), the role swap rebuild with new AVD and simulator 4:16.

## The Linux backend: the same fleet on Vitalik's laptop (2026-09-09)

`fleet_lib.ps1` picks `linux` from `$IsLinux`; the machine is the real Ubuntu laptop
(`ssh yrov@192.168.18.38`, GNOME on X11, memory `reference_linux_laptop_ssh`), pwsh 7.6.6 lives
in `~/powershell` with a symlink in `~/.local/bin`, and every command runs over SSH with the
graphical session exported: `DISPLAY=:1 XAUTHORITY=/run/user/1000/gdm/Xauthority
XDG_RUNTIME_DIR=/run/user/1000`.

```
pwsh -NoProfile -File scripts/fleet.ps1 -Build -Peers a,b          # flutter build linux --debug -t integration_test/ui_probe_test.dart, rsync-stage
pwsh -NoProfile -File scripts/fleet.ps1 -Onboard -Fresh -Peers a,b
pwsh -NoProfile -File scripts/fleet.ps1 -Scenario friend_dm -Keep -Peers a,b     # 39 s
pwsh -NoProfile -File scripts/fleet.ps1 -Scenario voice_channel -Attach          # 1:31, creates and deletes fleet-vc
pwsh -NoProfile -File scripts/fleet_send.ps1 -Command "$(cat /tmp/steps.json)"
```
Redirect every fleet run to a FILE (`> /tmp/x.log 2>&1`); a pipe from SSH is held open by the
instances' bus daemon until the fleet stops.

**What differs, and only this:**

- **Bundle copies** under `build/fleet/<peer>` from `build/linux/x64/debug/bundle`, mirrored with
  rsync; fixtures and run directories under `~/hollow_fleet/{fixtures,run}/<peer>` (tmp is
  emptied on reboot). The app's own log is `~/hollow_fleet/run/<peer>/hollow_debug.log`.
- **One session bus per instance.** The runner registers a fixed GApplication id for hollow://
  links, so on the shared bus the second copy would hand its command line to the first and exit
  before drawing a frame. `Start-Peer` writes `build/fleet_out/<peer>/launch.sh` = `exec
  dbus-run-session -- hollow >native-stdout.log 2>native-stderr.log </dev/null` and starts THAT.
  The launcher is the outer process on purpose: an earlier shape redirected only the app, and
  the bus daemon inherited the launching pwsh's stdout pipe, which held every later caller.
- **stdio to files, never a pipe.** `-RedirectStandardError` on Start-Process gave each instance
  a pipe owned by the launching pwsh; when it exited, every Rust log line panicked on EPIPE and
  the node died while the window stayed up (memory `feedback_linux_stderr_epipe_panic`, fixed in
  `hollow_log!` too). libwebrtc's own warnings (`[WEBRTC-NATIVE]`, `HOLLOW_WEBRTC_LOG=info`
  widens them) land in `hollow_debug.log` as in the real app: the probe starts the Dart
  forwarder (`WebRtcNativeLog.start()`) itself since Dec 19, 2026, and libwebrtc keeps ONE sink,
  so `native-stderr.log` holds only what came before it (before, the probe never ran `main()`
  and those lines were only on stderr, and on Windows nowhere).
- **No window tiling**; screenshots are painted inside the app as everywhere else.
- **Yama `ptrace_scope=1`**: `gdb -p` on an instance is refused without sudo. Thread names in
  `/proc/<pid>/task/*/comm` and `pw-dump` did the job instead.

**Call evidence on Linux** (no journey script yet, `call_exp.sh` in the session scratchpad was
the shape): mute the laptop's mic and speaker at the PipeWire level first (`wpctl set-mute
@DEFAULT_AUDIO_SOURCE@ 1`, same for `@DEFAULT_AUDIO_SINK@`, both instances share them), then
`tap semantics:Start voice call`, `wait_for text:Accept`, `tap text:Accept`, `wait_for
semantics:End call` on both, `wait 12000`, `tap semantics:Mute`, `tap semantics:End call`.
Truth: `[HOLLOW-STATS] OUTBOUND-AUDIO packetsSent` per peer (about 250 per 5 s is healthy),
`pw-dump` nodes of `media.class Stream/*` with `application.name WEBRTC VoiceEngine` keyed by
`application.process.id` (one Input and one Output per instance in a call), and
`cat /proc/<pid>/task/*/comm | grep -c webrtc_audio_mo` (two once the audio module initialised).
This is how the #72 root cause was found (memory `project_linux_call_audio_adm_init`).

**voice_channel.json** (rung 3): a creates `fleet-vc`, adds a voice channel `vc-test` through
`semantics:Create channel` + `dialog > text:Voice` (a new server has only `#general`), invites b,
both `open_channel vc-test` and wait for `semantics:Disconnect`, 15 s together, leave, delete.
The connection gate is `wait_for provider:connection equals:connected`, not `text:Connected`,
because an attached run may be sitting in a chat where that text is not on screen.

## Headless Linux on the build VM (`FLEET_LINUX_HEADLESS=1`, session 44, 2026-10-10)

The Linux backend no longer needs the laptop or a logged-in desktop. On the VirtualBox VM
(`ssh hollowvm`, nobody at the screen, gdm greeter only) every instance gets its OWN headless
GNOME Shell (`gnome-shell --headless --wayland --virtual-monitor 1280x800`) inside its own
`dbus-run-session`, and the app runs on that shell's Xwayland with `WAYLAND_DISPLAY` set too:
exactly what a GNOME Wayland desktop gives it (the runner forces `GDK_BACKEND=x11` itself,
`linux/runner/main.cc`, so on a real Ubuntu desktop Hollow is an Xwayland client as well).

```
export PATH=$HOME/.local/bin:$HOME/Documents/flutter/bin:$HOME/.cargo/bin:$PATH FLEET_LINUX_HEADLESS=1
cd ~/Documents/HOLLOW
pwsh -NoProfile -File scripts/fleet.ps1 -Build -Peers a,b,c          # 7:56 cold
pwsh -NoProfile -File scripts/fleet.ps1 -Onboard -Fresh -Peers a,b,c # 108 s
pwsh -NoProfile -File scripts/fleet.ps1 -Scenario friend_dm         # 55 s
```
Redirect to a file as on the laptop. Session 44 ran onboard, friend_dm, server_invite_message,
unread_line, moderation, regress_channels, voice_channel, regress_social: 9/9 in 21 min, the
refusal lines the same kinds the Windows fleet shows for those items. About 1 GB RAM per peer
(app 630 MB, shell 270 MB, Xwayland 90 MB); the VM's 8 GB holds three.

Each of these cost a run (the launcher, `build/fleet_out/<peer>/launch-inner.sh`, carries all):
- **One shell per peer, never one shared shell**: windows sharing an output cover each other, and
  a compositor may stop frame callbacks to a covered surface, which freezes the probe's pump.
- **The bus has NO activatable services** (`session-bus.conf` = the standard one minus
  `<standard_session_servicedirs/>`). With them, each shell starts a desktop's worth
  (evolution, goa, gvfs monitors, portals, calendar server) and they outlived the peer.
  Consequence: no Secret Service, portal or a11y bus; text, voice and moderation scenarios need
  none (data dir overridden); `regress_app_lock` and anything needing the keyring do.
- **Each shell has its own XDG config/data/cache homes** (`compositor-home/`): shells starting
  together on the user's shared ones hung at startup.
- **The app waits for an ANSWERING Xwayland** (`xdpyinfo`, 40 tries) and the shell is restarted
  up to three times otherwise: one launch in a few left Xwayland half started (66 MB RSS against
  90) and the app blocked before its first frame for good, with nothing in any log.
- **A SIGTERM'd headless shell can hang on its way out**: it is SIGKILLed after 5 s with its
  Xwayland, or `dbus-run-session` keeps the bus and the next launch of that peer dies on
  "unable to lock lockfile .../hollow-fleet-<peer>.lock". The `/tmp/.X<n>-lock` files those kills
  leave are harmless (mutter takes the next free display).
- **Three peers in one room with a share need this VM's cores divided** (Dec 24). A wake-up across
  cores is dear under VirtualBox: 60 % system time, load 18, single native calls of seconds. Pin each
  app to two cores and the sound servers to the rest (`taskset -acp`), and keep the app windows out
  of the shared screen, or each one films itself. The room then runs, at load 14 to 18.
- **`wait` counts drawn frames** (50 ms each, seconds under load) and dies on the driver's 180 s
  limit. A wait on the clock is a soft `wait_for` for a text that never comes.
- Cleaning up by hand: never `pkill -f <pattern>` inside an `ssh host '...'` command line, the
  pattern matches that command's own shell and kills the SSH session; put the kills in a script.

## The macOS desktop backend: a second desktop fleet on the Mac mini (2026-10-09)

`FLEET_BACKEND=macos` (pwsh on macOS) drives N copies of the desktop app on the M4 mini the way
the Windows backend drives exe copies: same scenario files, same op vocabulary, same desktop
onboarding, `fleet_send.ps1` and every script that loads `fleet_lib.ps1` follow it. It is a
SECOND desktop fleet, not a replacement (see "What only Windows shows" below). Ship your tree
with `bash scripts/mini_sync.sh <name> <worktree>` and run from `~/wt/<name>`:

```
FLEET_BACKEND=macos pwsh scripts/fleet.ps1 -Build -Peers a,b           # flutter build macos --debug -t integration_test/ui_probe_test.dart, clone per peer
FLEET_BACKEND=macos pwsh scripts/fleet.ps1 -Onboard -Fresh -Peers a,b  # desktop welcome flow, fixtures -> ~/hollow_fleet/fixtures-macos
FLEET_BACKEND=macos pwsh scripts/fleet.ps1 -Scenario friend_dm -Peers a,b
FLEET_BACKEND=macos pwsh scripts/fleet.ps1 -Live -Peers a,b
FLEET_BACKEND=macos pwsh scripts/fleet_send.ps1 -Command "$(cat /tmp/cmd.json)"
FLEET_BACKEND=macos pwsh scripts/fleet.ps1 -Stop -Peers a,b
```
Redirect every run to a file (`> .team/x.log 2>&1`), as on Linux.

**What differs, and only this:**

- **One APFS clone of `Hollow.app` per peer** under `build/fleet/<peer>/Hollow.app` (`cp -cR`):
  the clones share the build's blocks, so N peers cost no disk and a restage is under a second.
  A run without `-Build` compares the staged `kernel_blob.bin` and `hollow_core` with the build
  and restages a stale copy by itself (the session 42 "stale staged build" trap cannot happen
  here).
- **The binary is run directly**, `Hollow.app/Contents/MacOS/Hollow`, from a per-peer
  `build/fleet_out/<peer>/launch.sh` that exports HOME, `HOLLOW_*`, `UI_PROBE_*` and `RUST_*` and
  sends stdout/stderr to `native-stdout.log` / `native-stderr.log` (never a pipe this process
  holds). NEVER `open`: LaunchServices drops the environment, hands a second launch of the bundle
  to the first, and makes the copy its own privacy client, so the microphone ask a WebRTC
  connection makes (`AVAUVoiceIO` as the first friend's data channel opens) became a system
  dialog in front of everything (measured 2026-10-17 with `open -g`). Each copy is its own app
  (own ASN, `lsappinfo list`) and boots on its own data dir; the probe never runs `main()`, so
  the Dart single-instance lock never runs either.
- **Never the person's foreground (2026-10-17, the Mac is the lead's desk now).** Three parts:
  1. Each clone is an AGENT app: Stage-Peer sets `LSUIElement` in the clone's Info.plist and
     signs the clone again (ad hoc, entitlements kept). A regular app asks to be the front one as
     it finishes launching (`SetFrontProcessWithWindowIDAndCPSOptions` right after
     `SignalReady` in `log show`), and macOS granted it when the front app was the terminal that
     started it, an alert or AnyDesk; an agent app checks in with `foreground=0` and never asks.
     It has no Dock icon or menu bar, which the probe never uses.
  2. The probe sizes the window 1280x800 (the nib's own is 800x600), orders it behind every other
     window (`windowManager.blur()` = `orderBack`) and lets clicks through
     (`setIgnoreMouseEvents(true)`); it keeps drawing there like a covered peer. Measured: never
     above the front window, at the back within 0.3 s of launch.
  3. Peers start from an ssh session to the Mac itself (`FLEET_MAC_SELF_SSH`, default
     `localhost`) unless fleet.ps1 already runs in one (`SSH_CONNECTION`, every agent the PC
     drives). Started under the person's terminal, a peer is THAT terminal's privacy client (tccd
     `responsible=com.mitchellh.ghostty`) and its microphone ask can raise a dialog for the
     terminal; from ssh tccd attributes it to `sshd-keygen-wrapper`, a platform binary it never
     prompts for ("Platform binary prompting is 'Deny'"), and nothing is shown. The mini lets
     itself in for this (its own key in `~/.ssh/authorized_keys` with `from="127.0.0.1,::1"`,
     2026-10-17). Without a working `ssh localhost` fleet.ps1 refuses and says how to enable it;
     `FLEET_MAC_DIRECT=1` starts peers directly instead.
  **What a macOS peer cannot cover, then:** the microphone (and so camera and screen capture)
  is denied without a prompt (2026-10-17, two macOS peers). A voice CHANNEL still works
  without audio: `voice_channel` passed, both joined, the VC peer connection reached Connected,
  and the log says `[HOLLOW-VC] Failed to capture audio: Unable to getUserMedia: NotAllowedError`
  and `no audio reports`. A 1:1 CALL does not: the caller logs `[HOLLOW-VOICE] createOffer
  failed, tearing down: Unable to getUserMedia: NotAllowedError` and the call ends as "Cancelled
  call". `dm_call_seam` still reported passed (its steps never assert a connected call; only its
  cleanup's "Leave the call" failed). So on a macOS peer: VC UI and signalling yes, DM calls,
  audio, camera and screen share no (`calls_after`, `calls_record`, `regress_voice3`,
  `regress_media`, `dm_call_seam` for real): run those on Windows peers (`windows:<letter>` from
  the Mac) or the phones.
  **Nor a relay on the LAN directly (2026-11-12):** a peer launched over ssh gets "No route to
  host" to hollowsrv (192.168.18.36 since 11-13) while the mini's own shell reaches it: macOS Local Network
  privacy refuses the app, and the same ssh attribution means no prompt ever grants it. Route
  macOS peers through the fleet proxy (`-NetProxy` with `FLEET_RELAY_CONNECT=192.168.18.36:443`;
  without it the proxy's upstream defaults to the PRODUCTION relay) or use Windows peers.
  The proxy is shared and routes only the peers it started with (2026-11-13): `-Stop -Peers m`
  stops it too (restart the others with `-Live -ReuseData -KeepOthers -NetProxy`), and a peer
  started later with `-KeepOthers` gets no route and stays offline (stop all, start them together).
  `-Build` boots the peers WITHOUT `-ReuseData`: their data goes back to the fixtures.
  Checked with `lsappinfo front` every 0.25 s and the on-screen window order
  (`CGWindowListCopyWindowInfo`, layer 0, no Screen Recording grant needed) every 0.2 s, plus
  `log show` for `SETFRONT` and tccd `AUTHREQ_ATTRIBUTION`.
- **Per-peer paths:** data `~/hollow_fleet/run-macos/<peer>` (the app log
  `hollow_debug.log` is inside it), HOME `~/hollow_fleet/home-macos/<peer>`, fixtures
  `~/hollow_fleet/fixtures-macos/<peer>`, apart from the iOS (`fixtures`) and Android
  (`fixtures-android`) peers of the same letters. HOME is sandboxed because Dart reads it for
  `profiles.json`, the recordings folder and Save as; the real
  `~/Library/Application Support/hollow` is never touched (check its mtime after a run).
- **Shared with the real app on the Mac, like on Windows:** the bundle id's NSUserDefaults
  (`com.anonlisten.hollow`), its notification permission and its keychain items. `HOLLOW_DATA_DIR`
  keeps identity protection off the keychain; no system prompt blocked a text scenario.
- **`-Stop` kills by pid only this tree's instances** (binary path under its own `build/fleet`),
  and with `-Peers` only those: several agents' trees share the mini.
- **Liveness, crash tails, shots and the binding are the Windows ones:** files under
  `build/fleet_out/<peer>`, screenshots painted inside the app (no Screen Recording grant
  needed, `screencapture` over SSH fails), `Get-CrashTail` adds `hollow_debug.log`,
  `native-stderr.log` and a fresh `~/Library/Logs/DiagnosticReports/Hollow*` report.
- **Lifecycle ops:** `pause` / `resume` (`kill -STOP` / `-CONT`) and the proxy route, as on
  Linux; `background` / `foreground` refuse.
- **One tree, one backend per letter at a time:** `build/fleet_out/<peer>` is shared by every
  backend of a tree, so a simulator `a` and a macOS `a` in the same `~/wt/<name>` cannot run
  together; give them different letters.

**Frames when nobody looks (checked first, each one bit a similar backend):** the window
appears at 1280x800 (content 1280x768, the same desktop shell width as the Windows probe's
1280x720), all peers on the same spot. A peer fully covered by another, and every peer while
the mini's screen is LOCKED (`lsappinfo front` = loginwindow), kept producing frames: taps,
looks and shots answered normally. Each instance is launched with `-NSAppSleepDisabled YES`
(NSUserDefaults' argument domain, this process only) so App Nap never throttles an unseen
peer's timers. A GUI session must still be logged in at the console (`stat -f %Su /dev/console`
= jabun); after a reboot nobody is (untested here, treat it like the simulators: ask Vitalik to
log in).
**Contradicted 2026-11-25 (deck screenshots):** after ~20 min with no input the mini locked
(`IOConsoleLocked` true) and all three macOS peers stopped answering steps (even `wait`), CPU ~1%,
main thread idle; Android emulators kept going and `caffeinate -u` after the lock did not revive
them. Start `caffeinate -dimsu` (kill by PID after) BEFORE a long macOS run.
**Shots:** the probe window is not frameless, so the desktop top bar keeps the inset the real app
reserves for the traffic lights (friend icon and tabs start ~136 px in at ratio 2). For
presentation shots, shift that left group to mirror the right margin and fill the bar colour
(`#0B0C10`, flat).

**Measured on the M4 mini (2026-10-09, session 43):**

| step | time |
|---|---|
| cold `flutter build macos --debug -t integration_test/ui_probe_test.dart` (fresh tree, pods included) | 5:16 |
| warm `-Build -Peers a,b` (no change, incl. staging, boot and stop) | 40-57 s |
| `-Onboard -Fresh -Peers a,b,c` | 91 s |
| `-Live -Peers a,b` | 13 s |
| `friend_dm` | 46 s wall, steps 0:32 |
| `server_invite_message` | 56 s wall, steps 0:31 |
| `moderation` (a, b, c) | 2:35 wall, steps 2:11 |

A debug build tree is ~14 GB (`build/`); the peers' clones add nothing. An idle peer is ~520 MB
RSS and ~15% of one core; three peers left the machine 86% memory-free and 67% CPU-idle, so six
to eight peers fit.

**What only the Windows fleet shows:** Windows-only bugs (the merged platform/UI thread behind
s42's voice-leave freeze, the link import's file locking, Win32 window and focus code), Skia
rendering (macOS runs Impeller), and the hand-written journeys that still launch `hollow.exe`
themselves (`fleet_multidevice_dm_gap.ps1`, `fleet_friend_offline.ps1`, `fleet_pending_join.ps1`,
`fleet_owner_offline.ps1`, ...): on this backend use the scenario JSONs and the scripts built
on `Start-FreshFleet` / `fleet_send.ps1`. Media: see "What a macOS peer cannot cover" above
(no prompt, no captured audio); the screen-share audio helper is not built by `-Build`
(`scripts/build_screen_audio.sh`). A launch while someone USES the mini: "Never the person's
foreground" above (2026-10-17; every earlier proof ran with the screen locked).

**A LAN relay (hollowsrv) from macOS peers (2026-11-07).** macOS Local Network privacy blocks
the ad hoc signed peer app from a LAN address ("No route to host (os error 65)") while a shell
reaches it. Run the lane with `-NetProxy` and `FLEET_RELAY_CONNECT=<hollowsrv LAN IP>:443`: the
app dials the loopback proxy, TLS and the auth domain stay `hollowtest.duckdns.org`. The IP
follows hollowsrv's DHCP lease.

## The device-link journey (`fleet_device_link.ps1`, 2026-09-10)

A populated master (a) hands its identity, friends, DMs and servers to an empty device (b) while a friend (c) supplies traffic. Gates: G1 friends, DMs and #general traffic; G2 a shows the code (Settings > Devices > Link a device); G3 b enters it and reaches "Linking this device"; G4 "Data sent" and "Device linked"; G5 the stash (`pending_link.hollow` + `pending_link.code`) and the relaunch; G6 b's identity equals a's master, server and history present, friend and DM rows present, two device rows on both; G7 live fan-out in all four directions; G9 (2026-09-11, issue #80) read state: a's own posts sent from b never badge a, a opening the DM or #general clears b's badge (polled from `dmUnreadCounts` / `channelUnreadCounts` in the dump, never from pixels), and b stopped while a reads comes back with the message backfilled AND already read. `-EdgeGates` runs the two refusals instead: offline (the welcome dialog's Advanced relay field typed with `relay.invalid`, override with `-DeadRelay`) and the 60 s unanswered timeout. Green on Windows 2026-09-10 (14 of 14, then 2 of 2); evidence under `build/fleet_out/kept/device_link_evidence/`.

What is not obvious:

- `DeviceLinkMode.enterCode` is reachable ONLY from the welcome flow, so the empty peer is launched on an empty data dir, never from an onboarded fixture.
- On Windows the app's own relaunch (Rust waiter) lands inside fleet tracking because env and cwd are inherited, but the probe replays `inbox.jsonl` from line 0 on boot and would re-run the journey: `Reset-PeerMailbox` empties the inbox and drops `live-ready` in the window before the new process reads them. Never call it on a running instance (its read cursor ends past EOF and the peer is wedged).
- iOS has no self-relaunch: the app stashes and exits, the harness relaunches, the import runs before the node starts.
- `wait_for` sees built widgets only: run the channel half with everyone in #general, then move everyone to the DM surface for the DM half, or a delivered DM reads as a failed wait.
- The cross-platform pairs (Windows master to iOS sub-device and the reverse) were driven by hand with one `fleet_send` session per fleet, the code captured on one side and typed on the other. The script carries sim and linux branches, but no iOS to iOS run has exercised them end to end yet.

## One call per identity (`calls_multidevice.json`, 2026-10-01)

Attach it to the fleet `fleet_device_link.ps1 -KeepUp` leaves up (a and b one identity, c their
friend): c rings probe-a, BOTH a and b ring, b accepts, a stops ringing, a's DM with c shows the
locked "In a call on another device" strip and no call controls in its dock, a's call button
answers with the reason toast, b hangs up and a's strip goes. 29 steps, 54 s, green 2026-10-01.

- **Assert a call by STATE, not by widgets.** A dismissed incoming card stays built for its exit
  animation, so `wait_for gone text:Accept` fails on a device that really stopped ringing. The
  provider snapshot carries `callStatus` (idle / ringing / connecting / active) and
  `callElsewhere` (what a sibling is in: call / voice / meeting, or empty): wait on those.
  `callSpeakerOn` (bool, #154) says whether the DM call is hands-free (speaker, or a headset
  that beat it); `fleet/c154_speaker_default_mobile.json` (iOS peers j,k) waits on it.
- **A Data sent dialog left open covers the incoming card**: tap `text:Done` after a link before
  anything rings, or the Accept tap reports "clipped, covered, or not hit-testable".
- **Mixed desktop + phone identity** (driven by hand the same day, green): Windows a shows a code
  (`type:SettingsPlace > text:Link a device`, capture with the link-code regex), the Simulator peer
  wiped with `relaunch_sim.sh a wipe` walks Welcome > `text:Link a device` > `hint:ABC123` > `text:Link`,
  a's prompt reads "A phone typed your code", the phone stashes and exits and `relaunch_sim.sh a`
  imports it. Then all three devices ring, a answers, the phone's DM shows `MobileCallElsewhereBar`
  with its call buttons hidden, and both come back when a hangs up.
- `mobile_reply_deleted.json` (phones): a reply's quote line also contains the original's text and
  sits first in tree order, so long-press the original with `index: 1`.

## Two relays (`-Relay`, `fleet_relay_switch.ps1`, 2026-09-10)

Self-hosting means an invite is only half an address: the server id says WHAT, the relay says WHERE.
A fleet that only ever talks to `relay.anonlisten.com` cannot see any of that, so peers can now be
onboarded onto a relay of their own and a journey drives an invite across the boundary.

**`fleet.ps1 -Relay <host>`** types the host into the welcome dialog's own Advanced field before the
identity is created, for every peer of that run. That is the only moment there is: a relay is chosen
in the welcome flow, and the choice is stamped into the fixture along with the keys, so a peer's
relay is fixed for as long as its fixture is. Peers that need DIFFERENT relays therefore take one
`-Onboard` call each, and the shared step builder lives in `fleet_lib.ps1`
(`Get-RelayWelcomeSteps`) so the journey scripts fill the same field the same way:

```
powershell -File scripts\fleet.ps1 -Onboard -Fresh -Peers a -Relay my.duckdns.org
powershell -File scripts\fleet.ps1 -Onboard -Fresh -Peers b,c
powershell -File scripts\fleet.ps1 -Live -Peers a,b,c
```

`-Relay` without `-Onboard` never moves a peer (the welcome dialog only exists while there is no
identity): it names the relay the run EXPECTS, which the production relay guard holds every peer
to, the proxy routes to and remote machines are told (`FLEET_RELAY` stands in for it; section
"Keeping fleets off the production relay"). `fleet_device_link.ps1 -EdgeGates` already used this
field by hand for its offline refusal; both now go through one builder.

**What the journey proves** (`scripts\fleet_relay_switch.ps1 -RelayHost <host>`, peers a on the
self-hosted relay, b and c on the official one): G1 the invite a creates carries `relay=` and the
URL-encoded host, so the link is self-describing. G2 b pastes it, is warned by name, cancels, and
NOTHING about b changed - same relay, same pid, no server in the dump ten seconds later (the one
fixed wait in the script, because a server that must not arrive cannot be polled for). G3 c accepts,
switches, comes back on the new relay, is asked to confirm the invite it saved, joins, and talks to
a both ways. G4 the mirror image: an invite made on the official relay warns c, which now lives on
the other one. G5 (only with `-NoTurnRelay`, since it is a claim about the relay under test) the
`No TURN server` chip and the refusal to start a call with "Always relay calls" on. `-TurnGateOnly`
runs G5 by itself against the data directories a full run left behind, for the second pass after
the relay is restarted without TURN: it never restores a fixture, because that would put c back on
the official relay, and it treats an existing a/c friendship as done rather than re-requesting it.
Gates it does not own report `n/a`, not `SKIP`, so a failure is never blamed on a gate nobody ran.

**The warning dialog's body is one `Text.rich`**, so the host inside it is not a `text:` target: the
assertion is `expect_text`, which falls back to `textContaining(findRichText: true)` and does see
rich text. Evidence (`dump`, `shot`) is taken BEFORE that assertion, so a failing one still leaves a
picture of what was on screen.

**The relaunch is the same shape as the device link's G5.** Accepting the switch saves the invite,
writes the relay and calls `relaunchApp()`, so the tap is the LAST thing that copy of c is told:
the live loop replays the INBOX from line 0 on boot, so `Reset-PeerMailbox` has to hand the mailbox
over before the replacement starts, and it must never be called on an instance that will keep
running. The script then polls up to 120 s for a NEW pid plus `live-ready`, falls back to
`Stop-Peer` + `Restart-Peer`, and the report line says which path ran. The tap itself is wrapped:
an instance that exits before answering is a normal outcome here, not a failure.

**Two dialogs can be stacked** (the "+" join dialog and the relay warning over it) and both may
carry the same word, so `Invoke-TopDialogTap` reads the match count first and taps the LAST one -
routes are pushed in tree order. `capture` grew `from: "count"` for exactly this: how many widgets
a target matches, as a value a script can branch on. The provider snapshot grew `relayDomain`, so
`wait_for provider:relayDomain` and `capture from:provider key:relayDomain` both answer "which relay
is this instance actually on", which the screen only shows in one settings row. `ageGateHeld` /
`ageGateAllowed` say whether a phone is holding its 18+ servers until the relay has delivered (only
once the shell built the gate; absent otherwise).

**How the second relay was addressed for this proof.** The DuckDNS name was pointed BY HAND at a LAN
address, the machine that forwards 443 into the VM, so the fleet on the Windows box resolves it
directly with no hairpin. The compose stack's own duckdns updater has to be stopped while that
holds, or it rewrites the record to the public egress address every five minutes and the run dies
mid-journey looking like a relay outage. Reproducing this anywhere else means pointing the name at
whatever host forwards 443 into the relay, and checking from the machine that will drive the fleet
that the name resolves there AND that a TLS handshake on 443 validates: a relay that is up on the VM
but unreachable from the driving machine fails the first gate as "a never reached Connected", which
reads like an app bug and is not one.

The script pre-flights the relay itself before booting anything: it resolves the name from the
driving machine and completes a TLS handshake on 443 with default validation, printing the
certificate's subject, issuer and expiry.

**Green on Windows 2026-09-10, six of six in 3:58** against a self-hosted relay 0.11.1 on the Linux
VM (`hollowtest.duckdns.org`, TURN on, so G5 reported `n/a`): that whole time includes minting the
three identities on their two relays, so a rerun with `-KeepIdentities` against a live fleet is
shorter. The invite that crossed was
`https://hollow.anonlisten.com/join#server=<id>&relay=hollowtest.duckdns.org`, and c took the
self-relaunch path (Rust waiter, pid 3972 to 3368) rather than the fallback. One thing the run
taught: the `Switch and restart` tap does NOT answer, because the process is gone before the probe
can write to its outbox, which is why the tap sits in a try/catch with `Reset-PeerMailbox` in the
`finally` rather than being treated as a failed step.

**G5 green the same day on the second pass**, the relay restarted with TURN off, and it cost two runs
to learn why: **`/relay-status` is fetched exactly ONCE per launch** (`hollow_shell` `_bootstrap`),
so a peer that was already running when the relay changed mode still holds the answer it got at its
own startup, and the chip is correctly hidden for a stale `turn:true`. The first `-TurnGateOnly` run
drove the live peers and failed G5a for that reason and no other: the dump showed the active row
built and on screen (`hollowtest.duckdns.org` with `Currently active` under it) and the peer's own
log showed it HAD learned the truth on the WS path (`TURN credentials unavailable: TURN not
configured`), which is a different channel from the one the chip reads. `-TurnGateOnly` now
relaunches its peers on their existing data directories, and any future gate that reads relay status
has to do the same.

**A cleanup that cannot tell whether it worked will leak.** The friendship G5 has to create was being
removed by a right-click and a menu item that do not exist: the control is an icon button on the
friend row (`semantics:Remove friend`, no confirmation, and the sidebar's friends bar carries one
too, so index 0 and a wait on `text:No friends yet`). Both steps were soft, so cleanup reported PASS
while a and c stayed friends. The removal is now a helper that returns whether the friendship is
actually gone, the cleanup gate fails when it is not, and the gate is named for everything the run
creates rather than only its servers.

## The final 0.12 pass (session 36, 2026-10-05)

Report: `reports/shipped/security/REGRESSION_PASS_0.12.md`, section "Final pass before
release". New journeys and scenarios, and what each needs:

- `scripts/fleet_profile_wipe.ps1` (peers e, f, g staged from `build\fleet\a`): two
  profiles with APPDATA and USERPROFILE pointed into `D:\dev\tmp\s36-profiles`, so
  `profiles.json` and `Videos\Hollow Recordings` are scratch copies (Dart reads both from
  the environment, Rust accepts a recording by its folder's name). Never point a wipe at
  the real `%APPDATA%\hollow`.
  Since s37 it also points HOME there: Dart reads HOME BEFORE USERPROFILE, and Git Bash
  exports HOME, so a run launched from the Bash tool put a test recording into the real
  `Videos\Hollow Recordings`. Any sandboxing script sets HOME too. The script now taps
  hang-up WHILE the "Recording saved" toast shows (shot `pw-01b-saved-toast`).
- `regress_request_thumb` (fresh a, c), `regress_locked_toast` (fresh a, b; it writes the
  shared `flutter_secure_storage.dat`, so copy it aside and back), `regress_voice_kick`,
  `regress_busy_join` (a, b, c), `regress_two_device_file` (attach to
  `fleet_device_link.ps1 -KeepUp`), and on the phones `mobile_call`, `mobile_voice_kick`.
- The forwarder lane: `HOLLOW_FORCE_RELAY_ROUTE=1` in the environment of
  `fleet.ps1 -Scenario regress_voice3` makes the viewer report `route=relay`. `windows:` peers get it
  through the PC agent (`fleet_remote.ps1` sets it on the attach line, `fleet_agent_attach.ps1` puts it
  in `env.txt`). Never drive a SHARE fleet by running fleet.ps1 inside an ssh session on the PC: its
  peers land outside the desktop session and the picker shows "No screens found" (#202, Dec 14).
- A 0.11.1 fleet: `git worktree add --detach D:/dev/wt/s36-legacy v0.11.1-beta`, then run
  that tree's own `fleet.ps1 -Build` and `fleet_device_link.ps1 -KeepUp` with `TEMP` and
  `TMP` set to a scratch folder: fixtures and run dirs follow `$env:TEMP` and Stop-Fleet
  only kills processes under that tree's `build\fleet`, so it never touches the main
  fleet. Copy its run dirs to new peers of the main fleet to start them on 0.12.

Traps, each of which cost a rerun:
- The avatar crop dialog's `Apply` is not under the `dialog` target: use `text:Apply`.
- A DM call shows a compact row in the chat; `semantics:Open the call` opens the stage,
  where `semantics:Call controls > semantics:More` holds "Record the call".
- The "Recording saved" toast covers the stage's hang-up while it shows: wait for it to
  go before `semantics:Leave the call`.
- On a phone, a new server's row starts collapsed: tap the server's name before its
  room, or the room's text matches offstage and the tap does nothing. In a phone voice
  room, the tiles carry `semantics:<name>`; "a, b and c" is only on the Chats card.
- `wait_for` sees built rows only: the oldest messages of a long channel are read with
  `channel_rows` (the database), not text.
- Scenario cleanup runs even with `-Keep`, and `fleet_device_link`'s cleanup deletes its
  server even with `-KeepUp`. To inspect a failing state, run a copy through
  `-ScenarioFile` with an empty cleanup.
- `Reset-PeerMailbox` only AFTER the last command a dying peer is sent; resetting before
  the Destroy tap hid the tap from the peer.
- `powershell -File x.ps1 -Only a,b` passes "a,b" as one string: split it in the script.
- Mini with Xcode 27 (Dec 11): `axe` taps and hardware buttons report success but land
  nowhere (not even Settings rows), so a system sheet ("Open in “Hollow”?" that every
  `simctl openurl hollow://...` raises, the notification permission ask) cannot be
  answered with them (`axe touch -x .. -y .. --down --up --delay 0.15` does land: Dec 17, it
  closed the notification ask and pressed Save on the Files sheet; `axe swipe` too), and `simctl privacy grant notifications` fails (TCC). XCUITest still drives
  SpringBoard: a scratch project made with `xcodegen` (a dummy host app plus a UI-test
  target, ad-hoc `CODE_SIGN_IDENTITY=-`, `xcodebuild test-without-building`) answers
  "Allow", presses home and taps banners via `XCUIApplication(bundleIdentifier:
  "com.apple.springboard")` (a17-uiscene `.team/taptest`, Dec 11). Flutter widgets are not in
  its tree, so the probe drives the app and XCUITest only the system. A stacked
  notification in the centre does not open on tap; tap the live banner instead. `xcodebuild -downloadPlatform iOS
  -buildVersion 27.2` installed an iOS 27.2 runtime that runs ONLY the "iPhone Duo" device
  type (two displays: `simctl io ... screenshot --display=1`).
- `simctl push` delivers an alert without running the notification extension, so the
  NSE cannot be proven on a Simulator. The app switcher snapshot can: SplashBoard keeps it
  as KTX under the app's data container, and `sips -s format png` decodes it.
- The harness shares one resolver across nodes, so a sibling that never heard its
  sibling's consent still looks fine there; the two-device 0.11 upgrade split showed up
  only in the fleet.

## Several agents on the Mac mini at once (2026-10-06)

The mini runs phone checks for parallel agents. Each agent gets its own folder and its own
peer letters; nobody touches `~/src/HOLLOW` (the lead's tree: since 2026-10-17 the mini is
the source of truth and the main workstation, the Windows PC the second worker).

- `bash scripts/mini_sync.sh <name> [worktree]` ships a worktree to `~/wt/<name>` as git
  would store it (LF, uncommitted changes included), copies the gitignored Firebase and iOS
  signing files from `~/src/HOLLOW` once, and checks every shipped file against its git hash.
  The first run ships the whole tree (about a minute), later runs only the changes. It finds
  the mini by trying the addresses its lease has had, with the mini's own host key.
- Run the fleet from that folder: `ssh <mini> 'cd ~/wt/<name> && FLEET_BACKEND=android pwsh
  scripts/fleet.ps1 -Build -Peers c,d'`. Simulators, emulators and fixtures are per LETTER and
  shared by every folder, so letters are owned (the list in `RESUMABLE_SESSIONS_PLAN.md`
  section 10). `-Stop` and every run's opening stop touch only the `-Peers` given; without
  `-Peers` they stop every `hollow-*` device, so always pass it.
- The relay's submodules arrive as empty folders: relay C++ builds on the Linux VM, never here.

## Lifecycle ops, time to healthy, the soak (resumable sessions, 2026-10-06)

`scripts/fleet_lifecycle.ps1` (dot-sourced by `fleet_lib.ps1`) adds six ops any scenario or
`fleet_send` batch can use: `background`, `foreground`, `pause`, `resume`, `net_off`, `net_on`
(`"mode":"thaw"` or `"drop"`). They run on the HOST, never in the probe: an app that is away
cannot answer a step. Never send a probe step to a peer that is away; `health` is the one meant
to follow a `foreground` / `resume` / `net_on`. Nothing ever cuts a host's network or sleeps a
host (other agents and SSH ride them).

| op | Windows exe | iOS Simulator | Android emulator |
|---|---|---|---|
| background | minimize without activating + probe `lifecycle inactive` | `simctl launch <udid> com.apple.Preferences` | `KEYCODE_HOME` |
| foreground | restore without activating, bottom of the z-order + probe `lifecycle resumed` | `simctl launch <udid> com.anonlisten.hollow` (same pid, else it fails) | `am start -n .../.MainActivity`, BACK once if the battery prompt is on top |
| pause / resume | `NtSuspendProcess` / `NtResumeProcess` on the peer's pid | `kill -STOP` / `-CONT` (sim pids are host pids) | `run-as ... kill -STOP` / `-CONT` |
| net_off / net_on | zombie proxy route (needs the client's connect override) | zombie proxy route (same) | `svc wifi` + `svc data` disable / enable |
| kill | refuses | refuses | `am kill` (background first): the OS dropping an app; FCM still wakes it, `am force-stop` would block every push. Back with `fleet.ps1 -Live -ReuseData` |

Linux and the macOS desktop: pause/resume (`kill`) and the proxy route only; background/foreground refuse.

- **Windows fleet windows are never shown.** The probe never runs `main()`, so the runner's
  window stays hidden (`IsWindowVisible` false) and `Process.MainWindowHandle` is 0; this is
  also why tiling's `MoveWindow` met an empty handle. The ops find the window by class
  (`FLUTTER_RUNNER_WIN32_WINDOW`, `EnumWindows`). A minimized probe keeps drawing and stays
  `resumed` (no focus change, no engine lifecycle edge), so the probe delivers the edge a
  person's focus would make.
- **A WINDOW share never starts on the Windows fleet; screens do (2026-11-29).** libwebrtc's
  window capturer starts only after `FocusOnSelectedSource()` (`BringWindowToTop` +
  `SetForegroundWindow` on the picked window, `RTCDesktopCapturerImpl::Start`), and a hidden,
  task-launched peer driven by synthetic input may never set the foreground, so getDisplayMedia
  fails with `desktop capture failed to start!` (a's log: `[HOLLOW-VC] Share capture did not
  open`), Share audio on or off. A person's click on Share makes Hollow the foreground process, so
  the app is unaffected. Fleet scenarios share `Screen 1` (a source switch = a new capture of
  Screen 1); a test window is never worth it (a raise would also take the PC owner's foreground).
  On Dec 24, 2026 a hidden peer did share a topmost window of another process, 14 of 14 times,
  0.15.2 as the sharer too, so try it before you plan around this. To measure what a viewer SEES
  there, a program of your own must `ShowWindow` its window by class.
- **A step's `peer` field is the routing key and never reaches the app** (`Send-FleetStep`
  strips it): the session ops name the other identity `contact`.
- **The iOS Simulator and the desktops share their host's network stack**, so `net_off` there
  freezes that peer's route on the zombie proxy (`tools/zombie_proxy`, `fleet.ps1 -NetProxy`,
  port 18500 + letter index, control 18549). The app reaches the proxy through `relay_connect`
  (one `host:port` line in the data dir, debug builds; the fleet writes it). The proxy's
  upstream is the relay the proxied peers carry (`-Relay`, `FLEET_RELAY` or their fixtures'
  stamp; none known = refused), unless `FLEET_RELAY_CONNECT=host:port` names another listener
  of the same relay (a LAN address): the app keeps the relay's TLS name and auth domain either
  way. A canary on the production box (`141.227.186.209:8443`) is the official relay to the
  guard and needs `-AllowProduction`. On thaw the proxy dials upstream only for held
  connections whose client is still there, so abandoned attempts never spend the relay's
  10-new-sockets-a-minute budget.

Probe ops for this (`integration_test/probe/probe_session_ops.dart`): `lifecycle` (`resumed`
or `inactive` only, the others stop the frames the probe answers with), `clock`, `friend`
(`request`/`accept` through the provider), `autoreply` (answers `ping:` DMs with `pong:`),
`health` (time to `connected`, then a DM round trip through an autoreplying friend, with
device epochs), `stream_start` / `stream_stop` / `stream_stats` (a counted `soak:<tag>:<n>`
DM stream; received = the DATABASE, where every delivery path ends), `call_rebuild` (the
live DM call rebuilds its media session the way a link lost past its hold does, since no run
may cut a real network; `t7_dm_call_direct`).

- `scripts/fleet_time_to_healthy.ps1 -Peers e,f -Trip background|net|pause -Repeats N
  [-Befriend]`: the first peer is sent away and back N times, p50/p95 of back-to-connected and
  back-to-round-trip against 1.5 s / 3 s, report in `build/fleet_out/metrics/`. A sample whose
  first look already read `connected` may be stale; the round trip cannot lie. Emulator clocks
  get an offset from the `clock` op; simulators and desktops share the host clock.
- `scripts/fleet_soak.ps1 -Peers e,f -Minutes 60 [-CanaryRelay host -RelayRestart '<cmd>']`:
  counted DM streams both ways, random trips one peer at a time, a canary relay restart every
  `-RestartEveryMinutes` (refused for relay.anonlisten.com and for peers not on the canary),
  then a settle; exit 1 on any loss. `scripts/fleet_metrics_selftest.ps1` checks its loss
  counter. Trips are host-side ops the probe never sees, so the soak sends both peers a
  `capture` step every 10 min: without it the probes stop listening at `fleet.ps1`'s 40 min
  idle timeout and the closing `stream_stats` never land (session 3, 2026-10-07). A canary
  on relay.anonlisten.com:8443 (the `relay_connect` dial override) cannot pass `-CanaryRelay`
  (it names the production domain): restart it from the lead side instead, with
  `systemctl restart` so the fd store hands sessions over.
- `scripts/resume_e2e.sh` (Linux VM): the real relay, the zombie proxy and the real ws_client
  (`node/resume_e2e.rs`, ignored test) with B's path frozen for each `--windows` entry, then
  thawed or dropped; per-window report and `summary.md`, counted per kind (`--kinds
  direct,broadcast,topic,chunk`) and per phase. A window up to `--grace` (120, also the relay's
  `--session-grace-secs`) must keep B's session and lose nothing; a longer one is judged by the
  outcome (B's own frames and the newest DMs `offline_buffer` keeps, `--optin` for 500).
  `--restart-at s` restarts the relay mid-window through a `systemd-run --user` fd store, so the
  snapshot really moves between processes.

## Team wave lessons (session 42, 2026-10-08/09)

- `fleet.ps1` WITHOUT `-Build` reuses the copies already staged in `build\fleet\<letter>`: after any
  rebuild, restage and prove the staged `hollow_core.dll` / `kernel_blob.bin` are the new build (a
  builder's "the fix does not work" verdict came from a stale staged build).
- `fleet.ps1 -Build` builds through `scripts\flutter_win.ps1` (plain `flutter build` picks Strawberry's
  cmake in a fresh worktree and the webcrypto hook fails).
- `fleet.ps1 -Build` does not ship a Mac worktree to the PC, so run `scripts/pc_sync.sh <name> <worktree>` first.
- A freshly linked device shows the AR-34 "Set a lock on this device" offer; `Close-LockOffer` in
  `fleet_lib.ps1` waits for it (bounded) and taps "Not now"; every linking script calls it.
- `scripts\fleet_t1_sibling_server.ps1` (g,h,i): server created while the sibling device is away,
  back with device 1 online and OFFLINE, plus gate F (no "Joined" toast on a return).
- A worktree fleet build is ~25 GB (`build\windows\x64\plugins` = a cold hollow_core build): two at
  once at most on D:. Speed plan: memory project_fleet_speed_plan / tmp7.txt.
- `<name>-refusals.txt` baseline lines: KeyBundle glare deferring to their PreKey, a held MLS commit
  overtaken, and after a link a `new_device` alert. Anything else is a failure.

## Parallel fleet_all: lanes (session 43, 2026-10-09)

`fleet_all.ps1 -MaxParallel 2..9` runs independent items at once; `-DryRun` prints the schedule
(lanes, which items run alone, expected minutes from the session 43 serial run, the `min` column)
and runs nothing. The default is 3 lanes (`-MaxParallel 1` = serial), never more lanes than units
that can run side by side, so a short `-Only` stays on lane 0. Session 43 numbers, same build:
serial 91.2 min, 3 lanes 43.8 and 46.1 min, 5 lanes 38.1 min (each including onboarding; the build
is 1.2 min more from the shared Rust cache). CPU averaged 14 to 28 % and never passed 85 %; free RAM
never dropped below 13 GB of 32.

- **A lane is a namespace, not a set of letters.** `FLEET_LANE=<n>` (read by `fleet_lib.ps1`, so
  every script and every child `fleet.ps1` follows it) moves the stage root to
  `build\lanes\<n>\fleet`, the out root to `build\lanes\<n>\fleet_out`, and TEMP/TMP to
  `%TEMP%\hollow_fleet_lanes\<n>`, which carries the fixtures, run dirs and the apps' own temp files.
  Items keep their peer letters and display names (`probe-a`), so no scenario or journey changes to
  run in a lane. Lane 0 (unset) is the usual layout. Windows only.
- **Staging:** lanes 1-2 are robocopied from lane 0's staged peers (a-d) and hash-checked
  (`hollow_core.dll`, `kernel_blob.bin`), so whatever lane 0's staging did runs in every lane. A
  lane costs 1.35 GB on D: (4 x 0.34 GB) plus about 0.01 GB of temp on C:, and staging all lanes
  takes about 6 s. Fixtures: every lane onboards fresh a,b,c at the start.
- **Stops are per lane:** `fleet.ps1 -Stop` stops only its lane's stage root (the prefix check now
  ends in a separator), and on Windows `-Stop -Peers a,b` stops only those letters.
- **Alone items** (`alone = $true` in fleet_all's table: voice_channel, calls_after +
  calls_after_vc, regress_media, regress_voice3, and the opt-in relay journeys) run on lane 0 after
  the parallel part, with nothing else up. A `keepUp` item and the one that attaches to it are one
  unit on one lane. The rest start longest first.
- **Guard:** every item after the first starts only while CPU (three samples) is under `-CpuLimit`
  (80) and `-MinFreeGB` (4) is free; an item over `-ItemTimeoutMinutes` (60) is killed by PID tree.
- **The relay's 10 new sockets per sliding minute per address** is shared by every fleet lane, the
  Mac mini and every device of Vitalik's behind the same address. `Wait-FleetLaunchSlot`
  (fleet_lib) books each instance launch in `%TEMP%\hollow_fleet_launches.txt` under a named mutex
  and waits while 8 bookings (`FLEET_LAUNCH_BUDGET`) fall in the last 75 s
  (`FLEET_LAUNCH_WINDOW_S`), longer than the relay's minute because a socket opens seconds after
  its launch is booked. An app that relaunches ITSELF (link import, destroy) is booked with
  `-NoWait` the moment the journey sees its new pid (device_link, dm_gap, destroy), so the next
  launches wait for it. Both gaps cost session 43's first 3-lane run 8 `rate_limit` refusals in
  device_link. The summary's `relay refused` column counts `refused by the relay` lines per item;
  it must stay 0. The ledger, not CPU, is what caps lanes: 5 lanes waited 76 times (26 lane-min)
  at a CPU average of 19%.
- **Global state a lane does NOT isolate:** the clipboard (no fleet_all item captures from it), the
  app-lock secret file (`regress_app_lock` stays out), audio devices (why voice and calls run
  alone).
- Each item runs from a generated `build\fleet_out\all\run\<item>.cmd` (hidden, the lane in its
  environment, output to the item's log as before); the summary adds lane, relay refusals and the
  CPU at start, a first line with wall time against the sum of item minutes, a `total` line (build
  + lane staging + onboarding + items) and how often the CPU/RAM guard held a lane back.
- A fresh worktree has no generated fixtures: fleet_all runs `make_regress_fixtures.py` and
  `make_album_fixtures.py` for the items that need them (album_dm failed on that in session 43).
- Start a long fleet_all from the PowerShell tool's own background mode (`cmd /c "cd /d <tree> &&
  powershell -File scripts\fleet_all.ps1 ... > log 2>&1 & echo done > exit.txt"`): Git Bash
  mangles that quoting, a detached `Start-Process` was refused by the permission classifier, and
  `%ERRORLEVEL%` in that line expands before the run, so read the result from `summary.md`.

**Waits (item F).** A fixed `wait` that stands for a STATE is a `wait_for` on that state; a kept
wait carries a `why` key in the scenario JSON (the probe ignores it) or a comment in a journey.
Kept on purpose: absence proofs, stability windows, media settles before an evidence shot, the
auto-download advert, idle timers. Presence after `Stop-Peer`: `Wait-SeesOffline` in the file
journeys polls the observer's `online` provider for neither the master nor the device id.

## The linking matrix across machines (wave md, 2026-10-10/11)

`scriptsleet_link_gate.ps1` runs device-link cells (`<presenter>><receiver>` pairs x conditions:
clean, background, relay_resume, relay_lost, transfer_drop, held_db, cancel_retry, third_device)
through `fleet_link_matrix.ps1`, one summary, non-zero exit on any FAIL; `-Quick` = clean +
background over the four phone pairs (~45 min), `-Pairs 'a>b,c>d'` (one string: `powershell -File`
splits arrays). `-Build` rebuilds the Windows fleet, ships the tree to the mini and builds the
Android, iOS and macOS apps there; the Linux copy on the VM is shipped (`scripts/vm_sync.sh`) and
built there by hand. `fleet_link_matrix.ps1 -KeepUp` leaves a cell's peers up; a FAIL always does.

- **Remote agents.** A peer named `<platform>:<letter>` (android, ios, macos, linux) is driven by an
  AGENT, `fleet_remote_agent.ps1 -Serve`, one detached server per machine and backend running the
  same fleet_lib code there, reached through one ssh connection (`fleet_agent_attach.sh`). The
  server outlives the connection: a dropped ssh is re-opened with backoff and the request in
  flight re-sent under the same key, answered from the server's record if it already ran, so a
  tap or a send never repeats; the verdict counts reconnects. Captured values (a link code read
  on a phone) expand into later steps on any machine. One command vocabulary for local and remote
  peers: `Invoke-FleetPeerCommand` (step, fleet, mailbox, status, data_file, evidence, proxy...).
  Hosts: `FLEET_MINI_SSH` (Tailscale `jabun@100.80.56.79` when the LAN address moves, always
  `-o HostKeyAlias=192.168.18.39`), `FLEET_VM_SSH` (`hollowvm`).
- **Proxy stdout trap.** Off Windows the zombie proxy (`-NetProxy`) is started with its OWN stdout
  and stderr files (`_proxy.stdout`); inheriting the caller's stdout made a `fleet.ps1` read
  through a pipe (every remote agent's) wait on the proxy until it quit.
- **macOS relaunch copy.** A macOS app that relaunches itself after a link import goes through
  LaunchServices, whose copy never runs the probe's live loop; the matrix takes the new pid as
  proof of the relaunch, stops it and starts the peer directly on its data (`-Live -ReuseData`).
  Known macOS-fleet limit (wave md): the matrix rarely sees that copy (it never goes live), so it
  restarts the peer itself after 120 s; in `transfer_drop` (with `-NetProxy`) that direct copy
  twice hung in the probe's boot settle (Dart isolate idle with an empty stack, main thread idle in
  its run loop, `live-ready` never written) while its node ran normally: import, sync and both
  images had landed before the restart. relay_resume passes the same path. Evidence
  `D:\dev\wt\md-link\.team\matrix\mac3\`; untried: `UI_PROBE_TRACE=1` on that restart.
- **Linux headless compositor grace.** `FLEET_LINUX_HEADLESS=1` runs each copy under its own
  headless compositor, which must outlive the app by 15 s: `relaunchApp`'s waiter starts the new
  copy just after the old one exits, and that copy needs the same compositor.
- **Refusal baseline additions** (each classified on every instance in wave md):
  `REJECTED file metadata write ... the card belongs to <author>` from a holder WE asked;
  `REJECTED FileRequest from <our new device> ... not entitled (channel file)` before its roster
  reached the presenter (the sweep asks again later); `Own device X added by Y` in third_device
  cells; `Ignoring ServerJoinResolved from non-member <owner device> for <server>` seconds after
  that server was DELETED (the join ring replays the old resolution; a live server counts its
  owner's devices, harness `a_join_resolved_from_an_owners_second_device_counts`).

## The Mac lead drives the Windows PC (`windows:` peers, 2026-10-17)

Since 2026-10-17 the mini is the lead's machine and the source of truth; the PC is the second
worker. A Mac driver names a Windows peer `windows:<letter>` and fleet.ps1 runs the PC's half
through an agent there, at the same time as its own half:

```
bash scripts/pc_sync.sh fleet-port                                      # this tree -> D:\dev\wt\fleet-port
FLEET_BACKEND=macos pwsh -NoProfile -File scripts/fleet.ps1 -Build -Peers e,windows:f
FLEET_BACKEND=macos pwsh -NoProfile -File scripts/fleet.ps1 -Onboard -Fresh -Peers e,windows:f
FLEET_BACKEND=macos pwsh -NoProfile -File scripts/fleet.ps1 -Scenario friend_dm -Peers a=e,b=windows:f
FLEET_BACKEND=macos pwsh -NoProfile -File scripts/fleet.ps1 -Stop -Peers e,windows:f
```

- **`pc_sync.sh <name> [worktree]`** ships the tree as git would store it (LF, uncommitted and
  untracked files included, `tmp*.txt` and `.team` left out) to `D:\dev\wt\<name>`, later runs
  only the change (marker `.pc_sync_tree`), deletions too. Regular files only (Windows tar cannot
  make the iOS plugin's symlinks without admin). Every shipped file is hashed on the PC with
  `git hash-object --no-filters` (the PC's git converts line endings) against the tree. The first
  run copies the gitignored build inputs from the PC's main checkout, read only: the cargo config,
  google-services.json, `vendor\ffmpeg`, the screen audio capturer. The main checkout
  (`C:\Users\Jabun\Documents\Coding\HOLLOW`) is never written. First sync 17 s (2639 files), a
  few changed files about 5 s. Host `PC_HOST`, default `pc` then `pc-ts`.
- **`-Peers`** takes `<platform>:<letter>` for another machine's peer and `role=peer` to hand a
  scenario's peer to another letter: the steps' `peer` and every `probe-<role>` in them follow
  (a display name is `probe-<letter>`), so any scenario runs on your own letters. A platform this
  machine runs is local (`windows:f` on a Windows driver, `macos:e` under
  `FLEET_BACKEND=macos`); on the mini a `macos:`/`ios:`/`android:` peer of a driver with another
  backend goes to a mini agent started without ssh.
- **What runs where.** `-Build`, `-Onboard [-Fresh]`, the boot (`-Live`, with `-ReuseData`,
  `-Empty`, `-KeepOthers`, `-NetProxy` passed on) and `-Stop` run as fleet.ps1 on the PC, sent
  before this machine starts its own half and collected after it, so the two builds and the two
  onboardings overlap. Steps go over the agent. The Windows peers' shots, dumps and logs stay on
  the PC (`D:\dev\wt\<name>\build\fleet_out\<letter>`, scp them off); the agent's log is
  `.team\agent-pc-win.log` there.
- **The PC agent.** The ssh login shell there is PowerShell 7 (since 2026-10-17), so the attach
  side is `scripts/fleet_agent_attach.ps1`, run in-process by that shell (same protocol and
  req/run/ans files as `fleet_agent_attach.sh`). OpenSSH for Windows kills every process of a
  session when it ends (measured: a `Start-Process`'d sleeper died with its ssh), and the ssh
  token cannot use WMI. So the server (`fleet_remote_agent.ps1 -Serve -WritePid -EnvFile`, under
  Windows PowerShell 5.1 like the whole Windows fleet) starts through a one-shot scheduled task
  (`schtasks /create /it /sc once`, run, deleted at once) that runs `wscript` on a `start.vbs`
  with window style 0: it lands in Vitalik's desktop session 1, hidden, exactly where a fleet the
  PC started itself runs, and its `FLEET_*` variables come from `env.txt`. The server runs under
  `cmd /c` with its output in the agent log, and each Windows peer `AttachConsole`s to that hidden
  console (`windows/runner/main.cpp`), so a debug peer's stderr lines go there.
- **The agent runs at Normal priority (Dec 3, rt-stall).** A schtasks task runs at priority 7
  (BelowNormal CPU class, Low I/O, memory priority 2), and every peer and build the server started
  inherited it. The PC's CPU is hybrid (i7-13620H: 6 performance + 4 efficiency cores), and Windows
  throttled the BelowNormal peers (a flat ceiling near 3.6 cores, the efficiency cores' count; which
  cores ran them was not measured): a peer sharing Screen 1 used 3.6 cores instead of 0.9, with 10
  to 15 threads Ready on a host 24% busy, and its tokio runtime and Dart
  stalled 2 to 76 s (`[SENTINEL] runtime starvation`), failing i15 share steps. Peers set to Normal,
  or opted out of power throttling, ran the same 6-minute share with no stall, and so did a run
  with the agent fix and the sharer minimized for 4 of those minutes (share audio's worst arrival
  gap at the watcher 6.8 s before, 32 ms after). So
  `fleet_remote_agent.ps1` raises itself to Normal at start and logs it (`serving ... priority
  Normal`); I/O and memory priority stay low (no effect seen). A stall on a Windows peer: read that
  agent log line first, then thread states (`Get-Process` `.Threads`, `ThreadState` Ready = waiting
  for a core) rather than a debugger: `cdb -pvr` on a peer takes 5 to 140 s and its load stretches
  the stalls it is meant to catch.
- **Never the foreground on the PC either.** A sampler in session 1 logged
  `GetForegroundWindow` every 150 ms through two full proofs (build, onboarding, friend_dm) and
  a `-Live`/`look`/`-Stop`: it never named a Hollow or fleet process (VS Code, then no foreground
  window, then Explorer, all Vitalik's). The fleet windows stay hidden as before (the probe never
  runs `main()`).
- **A PC-side driver** (the PC lead, scripts run in its desktop session) still drives the mini:
  `FLEET_MINI_SSH` now defaults to the mini's Tailscale address (the LAN lease moved to .8), and
  `mini_sync.sh` tries it first. A driver started INSIDE an ssh session to the PC hung waiting
  for the mini agent's hello (Windows ssh.exe under sshd); from the desktop session it works.
- **A run with only remote peers stops nothing here (2026-11-07).** `-Peers windows:g,windows:h`
  leaves this machine's `$Peers` empty, and an empty list means EVERY `hollow-*` simulator and
  emulator (or every instance of the tree) to `Stop-Fleet`: the end of a Windows-only scenario run
  from the mini under the default sim backend terminated other agents' simulators. `Stop-Fleet` now
  returns at once when peers were given and none run on this machine. A tree from before this fix
  runs Windows-only scenarios with `FLEET_BACKEND=macos`.
- **The attach side never drops an answer (2026-11-07).** `fleet_agent_attach.ps1` reads
  `hello.json`, the session file and each `ans/<key>.json` with FileShare ReadWrite|Delete and
  retries an IOException 50 times 100 ms apart (the server writes each by tmp file + move, and a
  scanner or the move can hold it for a moment); a read that still fails sends a failure for that
  key, so the driver never waits out its timeout for an answer the server already wrote.
- **Not covered yet:** `fleet_link_gate.ps1` and `fleet_sibling_gate.ps1` `-Build` still assume
  a PC driver (they call `mini_sync.sh` and build Windows locally); the hand-written Windows
  journeys run on the PC only. The relay's 10 new sockets per minute per address is shared by
  both machines (same house address) while each keeps its own launch ledger
  (`FLEET_LAUNCH_BUDGET=0` on the mini, set in `~/.zshenv`, is passed to the PC agent).

**Measured 2026-10-17** (M4 mini + the PC, tree `fleet-port`, peers e on macOS and f on Windows):

| step | time |
|---|---|
| first `pc_sync` (2639 files) | 17 s |
| cold macOS probe build (fresh tree, pods) | 6:05 |
| first Windows probe build in a fresh `D:\dev\wt` tree (shared Rust cache) | 6:22 |
| `-Build -Peers e,windows:f` after a Dart change, both at once, incl. boot checks | 1:55 wall (Mac build 0:37, Windows build 1:17 in parallel) |
| the same with nothing changed | 0:58 wall (Mac 0:28, the PC 0:13 later) |
| `-Onboard -Fresh -Peers e,windows:f`, both at once | 0:42 / 0:43 |
| `friend_dm -Peers a=e,b=windows:f` | 0:51 wall, steps 0:32 / 0:33 (twice) |

## A removal reaching a phone woken by push (`roster_push`, AR-29, 2026-10-18)

`fleet_link_matrix.ps1 -Condition roster_push -Presenter windows:t -Receiver android:s -Friend
android:r [-FriendDmOffline] [-DeadSeconds 150]` proves the phone half of AR-29 after a normal
link: the friend (Android only) goes HOME, is `kill`ed and stays dead past the relay's 120 s
session grace; the presenter removes the receiver in Settings > Devices and DMs the friend,
whose push fetch stores it (P2 checks every logcat `FCM data fields` line is only
`{sealed: N}`); the friend reopens (`-Live -ReuseData`) and DMs the identity at once. PASS =
the presenter gets it and the removed receiver neither shows it nor appears in the friend's
`[HOLLOW-DM] Held DM fan-out to` / `Sent encrypted DM to offline` lines after the reopen
(`F-sends-to-removed.txt`). `-FriendDmOffline` reopens with `net_off`, writes the DM before
any relay session exists and turns the network back after 5 s: the earliest a person can send.
`F-roster-path.txt` stamps the connect, the DM and the moment the open app learned the removal.

- **The removed receiver's app hides what it gets.** Its honest app may never show a DM it
  could decrypt, so a gate on its screen alone proves nothing: the sender's own log is the
  gate (why `[HOLLOW-DM] Held DM fan-out to` exists: logged only when a DM a stale roster
  held goes out, so an online receiver's copy shows; a DM never held reached nobody the
  friend knew to be removed).
- **Emulator clocks drift.** hollow-s ran 57 s behind the mini (2026-10-18); its log stamps and
  logcat are in its own time. Compare by `adb shell date` before reading two devices' logs side by side.
- **Run it with the presenter on the PC**: a `windows:` peer through the agent. The agent server
  is Windows PowerShell 5.1, whose `ConvertTo-Json -Depth 24` walks the PSProvider note
  properties `Get-Content` puts on each line and never finishes: `log_grep` must return plain
  strings (`Get-PeerLogMatches` casts them). The hung server keeps `agent-pc-win.err` open, so
  every reconnect after it fails on that lock: kill the server by the pid in
  `.team\agent-pc-win\pid`.
- Measured: about 11 min a cell (dead 150 s, fetch wait, 45 s absence window).

## The relay denylist on a test relay (`relay_deny`, t14-deny, 2026-11-11)

`deny_server.json`, `deny_identity.json`, `deny_network.json` and `deny_meeting.json` prove the
operator's denylist (`relay-uws/src/deny_list.h`) on real peers. They need a THROWAWAY relay
(hollowsrv, memory `reference_test_relay_vm_hollowsrv`) and identities onboarded FRESH onto it.

- **`relay_deny` op** (`fleet_lifecycle.ps1` `Invoke-FleetRelayDeny`, dispatched first in
  `Send-FleetStep`, runs on the driver whatever peer the step names):
  `{"peer":"a","op":"relay_deny","value":"add server ${SID}"}`. Values: `check` or
  `add|remove server|identity|network <entry>`; anything else refuses. It runs
  `sudo hollow-relay-setup --plain --deny <value>` over ssh on `FLEET_RELAY_SSH` (user@host or an
  ssh config name, e.g. `hollowsrv`). It can never reach production (`Resolve-FleetRelayDenyTarget`):
  `FLEET_RELAY_SSH_OPTS` may hold only `-o Port=`, `-o ConnectTimeout=`, `-o HostKeyAlias=`
  (ignored); `ssh -G` resolves the endpoint, which must have no ProxyJump/ProxyCommand, name no
  `anonlisten` host, resolve to private addresses only and none of relay.anonlisten.com's or
  141.227.186.209; the connection pins the test relay's ed25519 host key (a temp known_hosts,
  `StrictHostKeyChecking=yes`; `FLEET_TEST_RELAY_HOSTKEY` replaces it for another test VM, e.g.
  after a reinstall). Proof: `.team/m3_probe.ps1` in t14-denyproof (16 cases). `${NAME}` takes captures, then the
  driver's environment. `allowMiss` passes a remove of an entry not listed (cleanups). The relay
  rereads the file within about 2 s: time the effect with a `wait_for` right after.
- **Identity entries are MASTER ids**: the probe's `peerId` provider is the master; the relay
  refuses the devices its fold of that identity's rosters counts.
- **The relay journal is the evidence that nothing passed** (`[deny] loaded: N servers` at add
  and lift, nothing else). hollowsrv's journald keeps 1 h in RAM: tail it during the run
  (`journalctl -u hollow-relay -f -n 0 -o short-iso` into a local file).
- **macOS peers reach a LAN relay through the proxy only**: `FLEET_RELAY_CONNECT=192.168.18.37:443`
  with `-NetProxy`; the iPhone simulator and Windows peers dial the relay's name directly.
- **A running proxy routes only the peers it started with.** `Start-FleetProxy` now returns the
  peers it routes; `fleet.ps1` writes `relay_connect` only for those and clears it for the rest
  (`Clear-PeerRelayConnect`), so `-Live -KeepOthers -NetProxy -Peers ios:p` beside a running
  macOS proxy dials directly ("the running proxy has no route for p") instead of never connecting.
- **Stagger server joins**: each joiner seated (a message from it reached the owner) before the
  next asks. Two leafless joiners at once (an iPhone and an Android, run 74) could miss the
  Welcome, an MLS fix of its own, not a denylist failure.
- **A bare `text:Try again` behind a dialog taps the modal barrier**, which closes the dialog
  and asks nothing (run 76): name the dialog's button `dialog > text:Try again`.
- **A toast lasts 3 s**: judge it with a `wait_for` right after the tap, then shoot; a fixed
  wait, a shot and an `expect_count` (each a round trip through a phone agent) ran past it (run 75).
- **Shots off the phones**: Android `adb exec-out run-as com.anonlisten.hollow cat
  app_flutter/probe_out/<name>.png`; iPhone `xcrun simctl get_app_container <udid>
  com.anonlisten.hollow data`/Documents/probe_out; Windows from the PC copy's `build/fleet_out/<letter>`.
- **The installer's `--deny` asks nothing** (`UI_MODE=plain`), so it runs from ssh and cron; before
  that fix it died with "there is no terminal to ask questions on" (`--plain` in the op covers
  an older setup copy).
- **`-Attach` sees only this machine's peers** (`Get-LivePeers` lists local folders): a fleet of
  remote peers only (`windows:p,windows:q` from the mini) fails with "-Attach found no running
  instances". Run it without `-Attach`, with `-ReuseData` to keep the onboarded identities
  (`deny_lift`, 2026-11-12). A lift scenario waits 40 s before the lift: a sync ask still resending
  (5 s, then 10 s) would otherwise fetch the change and hide a missing catch-up.

## Keeping fleets off the production relay (the production relay guard, 2026-11-14)

**Dec 14 2026, Vitalik: fleets now run on the OFFICIAL relay by default** (`-AllowProduction`,
throwaway identities only, no floods or stress loops), because that is what users feel; a local
test relay behaves more perfectly than production. Use a test relay (hollowsrv) ONLY when the
change needs a relay build that is not deployed yet. The guard below stays: it makes reaching
production a stated choice, never an accident.

Fleet and probe peers live on a TEST relay (hollowsrv, `hollowtest.duckdns.org`, memory
`reference_test_relay_vm_hollowsrv`). Twice on 11-12 throwaway identities reached production
(rostercheck try 3 onboarded r, s, u without `-Relay`; another try's proxy defaulted its upstream
to `relay.anonlisten.com:443`), and on 11-14 a mixed `-Peers a=d,b=linux:q` run from the mini sent
`-NetProxy` to the VM agent, whose proxy then routed the VM peer to production (only the TLS name
check stopped it). A 0.14 client on the 0.13 production relay also hammers it (2,985 join locks in
2 min on 11-05). The guard makes every one of those paths refuse, fail closed, unless the run says
**`-AllowProduction`** (or `UI_PROBE_ALLOW_PRODUCTION=1` in the env when a script STARTS: the
opt-in is read once at load, so an env var some earlier script left in the same shell lifts
nothing; fleet.ps1 restores the env it hands its launches however they end, and `ui_probe.ps1`
sets it for `flutter drive` alone), which prints a red banner on every judgement. Opted in, a
probe whose data dir names no relay boots on the official relay, as the real app does. "Production" = a name under `anonlisten.com`, or an address of the official relay
(pinned `141.227.186.209`, `2001:41d0:ab01::4:0:d`, plus what `relay.anonlisten.com` and
`anonlisten.com` resolve to now).

**Name the relay once:** `-Relay <test relay>` on any fleet.ps1 run, or `FLEET_RELAY=<test relay>`
in the shell (journeys that call `fleet.ps1 -Onboard` themselves, `Start-FreshFleet`, inherit it).
`-Onboard` with neither is refused. `-Relay` without `-Onboard` is the relay the run expects.
A journey that MOVES a peer between test relays names the others in `FLEET_RELAY_ALSO`
(comma list, or fleet.ps1 `-RelayAlso`, forwarded to remote machines): each is judged like
`-Relay`, a fixture stamped with one of them boots, and the probe's `UI_PROBE_EXPECT_RELAY`
becomes the set (boot relay first). A relay change the probe lets through rewrites the data
dir's `fleet_relay` stamp, so a `-ReuseData` run after a move is judged by where the peer is.
`fleet.ps1 ... -GuardOnly` runs only the checks below and exits, before anything is built,
stopped, reset or launched.

The layers (each refuses on its own; shared code in `scripts/fleet_relay_guard.ps1`):

- **The fixture's relay.** `-Onboard` writes `fleet_relay` (one line) into the data dir, so it rides
  every fixture copy (`Save-Fixture`, Android `Pull-AppDir`). Before a launch fleet.ps1 reads the
  stamp the peer WILL boot with (fixture, or the run dir with `-ReuseData`), so `-Live` resetting a
  peer to a production fixture is refused before anything stops. A stamp other than `-Relay` is
  refused too. A fixture made before the guard has no stamp: it boots and the probe judges it
  (fleet.ps1 says so in yellow); re-onboard it with `-Relay` to stamp it.
- **The proxy's upstream.** `Start-FleetProxy` takes the proxied peers' relay, never a default, and
  refuses no relay, a production relay, a production `FLEET_RELAY_CONNECT`, and a route whose TLS
  certificate (read only, SNI = the relay) names anything under anonlisten.com. A running proxy
  from before the guard (no `upstream` in `_proxy.json`) or routing elsewhere is not reused.
  `zombie_proxy.py` refuses a production route by itself (exit 3) and judges every dial's
  resolved address again; `--allow-production` lifts it, `--production-addr` adds an address.
- **Remote agents.** Every remote fleet.ps1 run (`Start-RemoteFleet`, `Invoke-PeerFleet`, the
  `proxy` agent command) gets this run's `-Relay` and opt-in in its arguments, so a remote machine
  judges with the driver's relay and never falls back to its own defaults; `-NetProxy` reaching a
  machine that knows no relay is refused there.
- **Direct routes.** Each relay a non-proxied peer dials gets the same certificate check (a route
  that does not answer passes with a note: nothing can reach it).
- **Inside the app** (`integration_test/probe/probe_relay_guard.dart`, probe builds only, wired in
  `ui_probe_test.dart`): the probe's relay setting defaults to `no-relay-stamped.invalid`, never
  the official relay (opted in: the official relay); a loaded or newly chosen relay is judged before it is saved or used; node
  start is judged again (relay, where it resolves, the `relay_connect` override); and every Dart
  HTTP request to the official relay (`/relay-status` and the like, through
  `HttpOverrides.findProxyFromEnvironment`) is refused. A refusal writes
  `build/fleet_out/<peer>/relay_guard.json` (`verdict: refused`, `where`, `reason`) and ends the
  process with exit code 86 before the dial. `UI_PROBE_EXPECT_RELAY` (from fleet.ps1, a comma
  set) refuses any other relay.
- **Journey launches.** Every journey script launches through ONE helper,
  `Start-FleetJourneyPeer` (fleet_lib.ps1): the stamp its data carries against `FLEET_RELAY`
  (an EMPTY data dir onboards, so it needs a relay and gets stamped), the guard env for the
  probe, the node's dial marker, and after boot the probe's marker, its refusal and the log's
  connect lines; before its verdict each journey judges every peer it launched again
  (`Add-FleetJourneyRelayVoid`, a void run fails). Every welcome walk types the relay through
  `Get-RelayWelcomeSteps` (empty = `FLEET_RELAY`, none = refused). The self-test's source scans
  hold every script to all three.
- **Inside the node** (debug builds only, `node/fleet_relay_guard.rs`): with the `relay_guard`
  marker the fleet writes into each peer's data dir (fleet.ps1 `Start-Peer`, Android included,
  and the journey helper; an opted-in run removes it), `ws_client` dials only the addresses it
  resolved and judged (none may be the official relay's), and a push fetch (`run_fetch`, the
  Android background isolate the probe never sees) refuses an official relay outright. A release
  build compiles none of it.
- **After boot** (`Wait-Ready`): a refusal marker fails the run at once with its reason; a peer
  without the marker runs a build from before the guard and is stopped ("rebuild with -Build"); the
  app log's `[HOLLOW-WS] Connecting to` lines written by THIS launch (offset taken at launch) and
  the provider's `relayDomain` must not name production. At the end every peer's new log lines are
  judged again: a production dial prints `RUN VOID` and exits 1.

Traps:
- A mixed Mac + VM run (`-Peers a=d,b=linux:q`) is guarded by the remote-arguments layer (the VM
  gets `-Relay`, its proxy routes there or refuses); not yet proven live (hollowsrv was down on
  11-14), so check the VM peer's first connect in the digest.
- `fleet_relay_switch.ps1 -RelayHost <test relay A> -HomeRelay <test relay B>` runs on two test
  relays (b and c start on B, c moves to A; `FLEET_RELAY_ALSO` = both). Without `-HomeRelay`
  b and c start on the official relay, which is refused unless `UI_PROBE_ALLOW_PRODUCTION=1`.
- `fleet_relay_restart.ps1` takes the box from `FLEET_RELAY_SSH` (or `-RelayHost`), vetted like
  `relay_deny` (pinned test-relay host key, private address, never the official relay's), and
  the name from `FLEET_RELAY` (or `-RelayDomain`); either one missing or official is refused
  before any build, ssh or node call unless `-AllowProduction`.
- `FLEET_RELAY_CA` + `FLEET_RELAY_CONNECT` put a test relay behind ANOTHER relay's name; when
  that name is the official relay's, the peer's relay is production to every layer and the run
  needs `-AllowProduction` (a fallback route would sign in to the official relay).
- The zombie proxy dials the addresses it judged, never the name again.
- `ui_probe.ps1` mirrors a REAL identity (on production), so it now refuses unless
  `-AllowProduction`; use a fleet peer instead (memory `feedback_probe_throwaway_identities_only`).
- The status feed (`anonlisten.com/hollow/releases`, Rust) and the website, shop and GIF hosts are
  not the relay and stay reachable.
- Self-test: `pwsh scripts/fleet_relay_guard_selftest.ps1` (no relay, no build, no device;
  fleet.ps1 runs from a temp copy with its own HOME/TEMP), `flutter test
  test/probe_relay_guard_test.dart`, `python tools/zombie_proxy/test_zombie_proxy.py ProductionGuard`.
- **Prove it in every digest** still: each peer's first connect names the test relay, and
  `relay.anonlisten.com` appears 0 times in every peer log. A runner that finds it reports the run
  void.
- **Production cleanup** after a leak (a server or identity left there) is the lead's call; never
  run `fleet_relay_restart -AllowProduction` against it as a fix.

## Strangers are relayed by default (HOL-SEC-237, t7-ip, 2026-11-27)

Since HOL-SEC-237 a leg between two people who are not friends is relay-only on both ends
unless each turned on Settings > Security > "Direct connections with non-friends". Fresh
fleet peers are strangers, so a room or meeting of fresh peers says **Relayed**, never
Direct, and no stranger serves as a forwarder for another (friends do, with no toggle). A
scenario that needs direct legs between strangers turns the toggle on for every peer first,
outside a call, so no restart dialog appears (`t14_route_badge_vc`, `t14_route_badge_mobile` do);
friends (`t14_route_badge_dm`) need nothing. `t7_nonfriend_relay_vc` is the proof: three
strangers in a room all say Relayed, then a and b befriend, rejoin and say Partly relayed
while c still says Relayed. It needs the test relay's TURN (`hollowtest.duckdns.org`); a
relay without TURN leaves strangers with no leg at all.

## Leak soaks: `mem` and `voice_pref` (#176, 2026-11-28)

- **`mem`** answers `mem {json}`: `rssMb`/`maxRssMb` (ProcessInfo), the Dart heap of every
  isolate from the probe's OWN VM service after a GC (`heapUsedMb`, `heapCapMb`, `externalMb`;
  `gc: false` skips the collection), `classes: N` = the top N Dart classes by retained bytes
  (`name:instances:bytes`, the diff that names a Dart-side leak), and in a voice room `voice.legs`
  = per leg `{transceivers, audioSenders, inAudioBytes}` (`VoiceChannelService.debugMediaCensus`;
  `inAudioBytes` = inbound audio bytes so far, rising = the peer's voice still arrives). Native growth
  = RSS minus the Dart heap.
- **`voice_pref`** sets a voice setting through the same notifier the Settings page writes:
  `key` = `noise_ai` | `noise_engine` (`auto`/`dpdfnet`/`rnnoise`) | `ns_strength` (0..1) |
  `enhance` | `enhance_dynamic` (automatic level) | `gain_db` | `preset`
  (`default`/`natural`/`broadcast`) | `chain` (the whole chain v2 settings JSON) |
  `input_threshold` | `input_threshold_db`. `enhance_strength` and `mic_gain` went with chain v2
  and fail the step.
- Several fleets in ONE worktree share its peer registry: letters registered as `windows:a..c`
  route a bare `a` to the PC even under `FLEET_BACKEND=macos`. Give each concurrent fleet its own
  letters, or run them one after another.


## Vaulted files in a real server of six (`vault_download_mixed.json`, w2-files, Dec 17)

Six peers (five desktops, one Android phone) are the fewest that put a file in the vault alone.
`python3 scripts/make_vault_fixtures.py` writes the PDF and the 25 MB video. The scenario covers
the desktop; `scripts/fleet_vault_phone.sh <out dir>` goes on from a `-Keep` run and taps the
phone's system save sheet through adb, then compares what it wrote.

- A composer that lost the probe's focus ignores `key enter` and the next `wait_for text:` still
  passes, because the typed text sits in the field: the scenario sends with the Send button.
- `adb shell find /sdcard -name ...` finds nothing: `/sdcard` is a link, write `/sdcard/`.
- A release-version APK left on an emulator refuses a debug one (`INSTALL_FAILED_VERSION_DOWNGRADE`):
  uninstall it first. A Mac at load 300 kills the emulator's system server mid-run; look at `uptime`
  before blaming the app.
- A vault download asks exactly as many holders as it needs, so one that went silent costs the
  whole 60 s wait; the next press asks another.

## Regression gate (`scripts/gate/`, LG wave, Dec 16)

The fleet journeys above prove the app does the thing; the gate judges HOW WELL basic media
works and fails a build whose numbers got worse (plan `reports/planned/REGRESSION_GATE_AND_BETA.md`
Part 1, how to run and read it: `scripts/gate/README.md`). From the mini:
`bash scripts/lease.sh run pc-build --who gate --slots all -- bash scripts/lease.sh run pc-fleet --who gate -- pwsh -NoProfile -File scripts/gate/run_gate.ps1`
(`-Only G1,G3`, `-SkipBuild`, `-WriteBaseline <version>`). Journeys `journeys/gN_*.ps1` write
`<ID>.json` (numbers only); `gate_verdict.py` judges them against `checks/<ID>.json` floors and the
newest `reports/reference/gate_baselines/<version>.json`, a failing metric reruns its journey once.

- **Share journeys (G1-G3) read only lines the app already logs**: the viewer's 5 s
  `[HOLLOW-SCREEN] Recv stats:` windows, the sharer's 10 s `Send stats:` and the Rust
  `Send signal screen_watch` (the anchor for G2's time to first frame); `parse_share.py`.
- **The PC's desktop must be UNLOCKED.** A share of a locked console films the lock screen: the
  plumbing run at 19:05 read 30 fps at 30 kbps on the FIXED build, i.e. a 0.15.1-looking number
  from a still picture. `Invoke-GateScenario` checks for `LogonUI` before and after the run and
  refuses (journey exit 3, the verdict says COULD NOT MEASURE); `recv_kbps_median` has a floor for
  the same reason (a still screen sends almost nothing).
- **A motion window** (`scripts/gate/anim.ps1`, 1280x720 top left, topmost, 64 Hz) is spawned on
  the sharer so every captured frame differs; it closes with the app that spawned it. It is copied
  to `D:\dev\gate\share` each run: the first 0.15.1 catch-proof runs looked for it inside the old
  release's tree, filmed a STILL desktop and read 28.7 fps, which looked like #201 but is what a
  still screen gives on any build. The window now counts its frames; under 600 the run is void
  (rc 91, COULD NOT MEASURE).
- **Measurement runs need the PC alone**: hold `pc-fleet` AND both `pc-build` slots for each run.
  Take `pc-build` first, `pc-fleet` second (the opposite order deadlocked two tracks).
  A build or nextest on the PC during a share run cut the sharer's capture rate and made the first
  watch through the infra forwarder time out (the viewer's 20 s `watchNoShow`; see residuals in the
  LG report).
- **Non-friends in a voice room ride the relay forwarder**: fresh fixtures joined by invite send
  `route=relay`, the sharer logs `assigned to infra forwarder` and sends simulcast VP8 f+q; G3's DM
  call (friends) is direct VP9.
- **G4 (stereo voice per audio mode, lg-audio)**: a DM call, `gate_audio.exe` plays a seeded
  synthetic speech clip into CABLE Input (a's mic) and records b's far end from the loopback of
  MOTIV Mix Virtual Input; one call per Call quality (Music, then Voice) x noise suppression (off,
  rnnoise, dpdfnet), switched BETWEEN calls (a mid-call switch re-captures the mic and came out
  identical in both ears even on 0.15.1). `analyze_voice.py` (numpy) gives L/R correlation, lag,
  difference and balance (#205 = one ear unprocessed), `identical_pct` (100 in Music = the stereo
  path never ran), level, correlation with the reference and `engine_ok`.
- Peer letters: G1/G3 use a,b, G2 a,b,c and G4 d,e. From a Mac driver the PC run dirs
  (`%TEMP%\hollow_fleet\run\<letter>`) are shared by every PC tree in lane 0: concurrent fleets keep
  to their own letters.

## Storage node journeys (S9, 0.16, Dec 22)

Peers: `windows:s` (the owner), `windows:t` and a phone (linked to s), `windows:u` (a friend). A node
on hollowsrv (LAN address) serves the owner's devices only; a friend journey needs a public address.

- **Nothing to switch on.** The relay states its client floor at login, so a build from the tree puts
  files on a node as soon as one is connected. A relay older than 0.15.2 states none: every file
  over 34 MB is then refused.
- **Ops:** `app_quit` runs the desktop quit as `main.dart` wires it (the guard dialog, then exit), so
  "Quit anyway" ends the process and `-Live -ReuseData -KeepOthers` starts it on the same data.
  `setenv` sets a `HOLLOW_TEST_*` variable in the running app.
- **Watching an upload:** the node allocates the whole file at once, so size on disk (`du -s -B1` of
  `tmp/`), never file length, shows progress. Growth right from the old value after a restart is the
  proof of a resume.
- **A debug build prepares a large file at about 4 MB/s** (1 GB in 4.5 minutes, 3 GB in 13), and
  nothing on the card moves meanwhile. Saving one out decrypts at the same speed: wait minutes, not
  seconds, for "Saved to Photos".
- **`-Build` launches the peers once on their FIXTURES**, which wipes a linked device and every file.
  Copy `%TEMP%\hollow_fleet\run` aside first and move it back before `-Live -ReuseData`.
- `tap semantics:Settings` toggles: close Settings first (`tap semantics:Close settings`, soft).
- **A moved node:** stop it, copy its data folder (`node.key`, `index.sqlite*`, `blobs`), start it at the
  new address, then Change in Settings. The same fingerprint and no setup token; friends get a new offer.
- **A public node for an hour:** the rented build VM with `<ip-with-dashes>.sslip.io`, a certbot
  standalone certificate, ports 80 and 8443, installed by SELF_HOSTING.md. Remove the service,
  data, certificate, account and firewall rules right after, then release the lease.
- **`scripts/ios_sim_tap/tap.sh <udid> "<steps>"`** drives what is outside Flutter on a simulator: the
  notification prompt, the real photo picker (`begins Video, two minutes|tap Done`), the Files sheet
  (`tap Save`). `tree` prints every element. `xcrun simctl privacy <udid> grant photos-add` first (it
  kills the app), `xcrun simctl addmedia` puts a video in the library; Photos keeps a saved file's
  bytes, so its SHA-256 under `Media/DCIM` proves the Save.
- A simulator does not freeze a backgrounded app the way an iPhone does: an upload went on there, slower.

## NSFW channels (`nsfw_channels_*.json`, #137, Dec 23)

- `nsfw_channels_desktop` (macOS a=u, b=v): a mark while b reads the channel, the line, the setting, split view with the
  marked server on the right, a room marked while b sits in it. `nsfw_channels_android` (one sideloaded emulator, its own
  permission; not yet run to its end, Dec 23). `nsfw_channels_iphone1` + `2` (an empty simulator linked by a computer: locked, unlocked, locked again):
  b `-Live`, the phone `-Live -Empty -KeepOthers`, part 1 with `-Attach`, the phone again with `-Live -ReuseData
  -KeepOthers`, part 2 with `-Attach`. All need FRESH identities.
- `wait_for` with `provider: showsNsfw | ageGateAllowed` reads the switch and the phone's 18+ gate by state.
- `expect_no_text` reads `value` only. With a `target` it looks for the word "null" and always passes: a target that must
  be absent is `expect_count` with `value: 0`.
- The phone's Settings list is lazy and Network sits below the fold: `reveal` finds nothing there. Drag to the top, then
  a slow `drag_at` (1500 ms, no fling).

## Camera and blur on the emulator, no real camera (Dec 26, 0.16 batch)

- Boot the emulator by hand with a FILM as its camera, before fleet.ps1 finds it running:
  `emulator -avd hollow-a -port 5554 -gpu host -no-snapshot-save -no-snapshot-load -camera-front "videofile:<a.mp4>"
  -camera-back emulated`. A person who moves a little (ffmpeg crop with a sine over a photo) makes the blur filter work;
  the back pattern has nobody in it, so everything blurs. Never `webcamN`: that is the desk camera. The AVD's own
  `hw.camera.front=none` is overridden by the flag.
- **`call_video`** (`ms`, `grab`): the DM call's pictures over `ms`, per direction size and pictures a second, plus the blur
  filter's reading (`msAverage`, `level`, `sent`, `held`), "Check your camera" included. `grab` writes the newest RECEIVED
  picture to a PNG, unrotated. A desktop `shot` does show a remote video tile; a phone's shot does not, use
  `adb exec-out screencap -p`. Rooms are not covered (DM calls only).
- Who holds a camera NOW: `adb shell dumpsys media.camera`, the list under "Active Camera Clients". The "is open" lines
  further down also come from the last closed one.
- Only `-Build` installs over an app that is there: `-Onboard` and `-Live` run whatever another session left on the
  emulator. After placing an APK by hand, `adb install -r -t -g` it and compare `sha1sum` of `pm path` with yours
  (Dec 26, 2026: a whole run looked at the wrong build).
- `adb shell input tap` never reaches the app (the live test binding drops device pointers): two quick presses =
  `frame_shots` with `double_click` and `count: 2`.
- `system_back` on a root page sends Android's app to the background, and the next step then waits 180 s.
- `quit` ends the probe loop, not the app: the peer stays connected. For "its owner is offline" the peer kills its own
  process (`spawn` a PowerShell that stops its parent), as `profile_background.json` does.
- Fixture paths: `${REPO}` is the DRIVER's tree, so a Windows peer driven from the Mac needs a copy of the scenario with
  the PC's path, and the fixtures copied there.
- Voice without the desk microphone: `audio_device` input `CABLE Output`, output `MOTIV Mix Virtual Input`, and
  `D:/dev/gate/voice/gate_audio_*.exe play "CABLE Input" <clip>` through `spawn`; `mem` before and after shows who is
  heard (`inAudioEnergy` per leg).

## Store pictures (`scripts/store_shots/`, 2026-12-26)

The F-Droid slides show the F-Droid RELEASE APK, which has no probe in it. `world.py` drives that phone by
what uiautomator reads (`phone.py`, Flutter's semantics labels, so a label is what a screen reader says)
and the other four people as desktop fleet peers through `fleet_send.ps1`. Its README has the steps.

- `seed_join`, `seed_channel` and `seed_dm` send through the app's own providers without touching its screen:
  a whole conversation takes seconds and works on a desktop and a phone peer alike.
- The crop dialog is no `dialog >` target: tap plain `text:Apply`.
- The gear is a toggle: `semantics:Settings` closes an open Settings.
- `sysui_demo` commands give the phone a calm status bar (full signal and battery, no icons) that still shows
  the real minute, so it never contradicts the message times.
- Four freshly made iOS simulators cost about 7 GB and a load of 300 on the mini: use the PC.
