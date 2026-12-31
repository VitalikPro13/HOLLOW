# Reports

Design documents, audits and plans, one folder per status and one subfolder per area of the app.

- `planned/` is work that is designed but not built. When it ships, `git mv` it to `shipped/` and fix the references (`grep -r "reports/planned/<name>"` across the repo, `tools/hollow-memory/wiki`, the memory directory and `~/.claude/skills`).
- `shipped/` is work that is built. The document stays as the record of the design and the decisions; the status line at its top says what remains, if anything.
- `reference/` is living material that is regenerated or kept current rather than finished: the feature matrix, the UI navigation map, the harness coverage map, the audio stack parameter extract.

Areas: `multi-device`, `relay-and-sync`, `security`, `performance`, `voice-and-media`, `profile-and-assets`, `shop`, `ui-and-accessibility`, `testing-and-tooling`. Add an area only when two or more documents need it.

## Planned

| Document | Area | What it is |
|---|---|---|
| `planned/CALL_AUDIO_CHAIN_V2.md` | voice-and-media | Call audio chain v2: DPDFNet-2 noise suppression (own Rust port), new dynamics without pause lift, full voice-processing settings with presets, call delay meter. Drafted and approved 2026-12-12; build next. |
| `planned/PACK_MANAGEMENT_AND_OWN_GIFS.md` | profile-and-assets | Sticker, GIF and emote management moved out of the expression picker into a Settings page, a pack strip in the picker, and your own GIFs on the asset rail (no wire change). Designed 2026-12-12 (#192), awaiting Vitalik. |
| `planned/relay-and-sync/MULTI_RELAY_CLIENT_PLAN.md` | relay-and-sync | One client holding sockets to several relays, servers and friendships bound to the relay they live on, no relay-to-relay protocol. Designed 2026-09-12. |
| `planned/relay-and-sync/MEDIA_NODE_SWARM_PLAN.md` | relay-and-sync | The OVH box keeps the control plane while coturn and the forwarder move to a swarm of small unmetered boxes: the relay picks the node per call and share, the peer lock spans the swarm, one secret per node, hardened nodes from a template. Planned 2026-10-21. |
| `planned/relay-and-sync/STORAGE_NODES_PLAN.md` | relay-and-sync | Always-on storage nodes that members bring: a Worker in front of a volunteer's own R2 bucket with an enforced quota and zero-bill guards, or a self-hosted blob service beside a relay or on a NAS; server pools and personal nodes, one protocol. Designed 2026-09-17; phase 1 (the personal node, "storage box" in the app) is built for 0.16. |
| `planned/security/POST_QUANTUM_PLAN.md` | security | Hybrid X25519 + ML-KEM migration: relay TLS, then the MLS hybrid suite, then Olm; signatures designed later; community mode built PQ-ready. Written 2026-12-03, not scheduled. |

## Shipped

| Document | Area | What it is |
|---|---|---|
| `shipped/multi-device/MULTI_DEVICE_SYNC_PLAN.md` | multi-device | The original epic design (2026-06-09): one master identity, many devices. |
| `shipped/multi-device/MULTI_DEVICE_STEP4_LINK_DESIGN.md` | multi-device | Device linking and snapshot sync design (2026-06-15). |
| `shipped/multi-device/MULTI_DEVICE_IMPLEMENTATION_TRACKER.md` | multi-device | Execution tracker for every step; epic complete 2026-06-20. |
| `shipped/relay-and-sync/LARGE_SERVER_SCALING_2026.md` | relay-and-sync | Why a 50k-member server keeps MLS; tiers 1 to 3 built, tier 4 (relay sharding) is the infra plan. |
| `shipped/relay-and-sync/UNIFIEDPUSH_PLAN.md` | relay-and-sync | UnifiedPush (ntfy and other distributors) beside Firebase on Android, Web Push sent by the sidecar, self-hosted relays sending pushes with no Google credentials. Issue #75, built and verified on a phone 2026-09-17. |
| `shipped/voice-and-media/MEDIA_VIEWER_ALBUMS_SUBTITLES_PLAN.md` | voice-and-media | True fullscreen on every platform, one media viewer for images and video, Telegram-style albums with a signed album id, and subtitles with a cue editor. Designed 2026-09-14, A to C shipped. |
| `shipped/relay-and-sync/PENDING_JOINS_ASYNC_FRIENDING.md` | relay-and-sync | Requests that outlive both sessions: async friending and parked server joins (2026-08-27 to 29). |
| `shipped/relay-and-sync/ANTI_CENSORSHIP_TRANSPORT_2026.md` | relay-and-sync | VLESS + REALITY transport decision; desktop shipped 2026-07-05, REMOVED from the app and the relay 2026-09-30 (it never worked in the field test). |
| `shipped/relay-and-sync/RESUMABLE_SESSIONS_PLAN.md` | relay-and-sync | Sessions that outlive the socket: counted and acked frames both ways, a relay grace window with a bounded ring, resume instead of rejoin, a heartbeat with a deadline, probes on foreground, network change and wake, and phones that close on background and let push wake them (no battery prompt). Root cause and research for the fragile connection. Designed 2026-10-06, built in three sessions; relay 0.12.1 deployed 2026-10-07, the client ships in 0.12.1. |
| `shipped/relay-and-sync/SCALE_PROBE_2026_10.md` | relay-and-sync | How large a server can get: real node logic, MLS alone and the relay alone measured to 100 members, 100k leaves and 50k sockets, the quadratic culprits with file:line, and the MLS member cap. Baseline 2026-10-17, rerun after 0.12.2, on the 0.13 tree (section 8) and on the 0.14 tree on 2026-11-08 (section 9). |
| `shipped/relay-and-sync/HISTORY_SYNC_PLAN.md` | relay-and-sync | History for big servers: a joiner gets each channel's newest messages first and older ones fill in behind them, plus a per-device message history window, honest archives and in-memory scroll past the window. Shipped in 0.15.0; T7 waits for storage nodes phase 2b. |
| `shipped/security/DEPENDENCY_SECURITY_AUDIT_2026-06.md` | security | Crate and package audit against advisories, June 2026. |
| `shipped/security/SECURITY_AUDIT_2026_09.md` | security | Internal white-box audit of the app, relay and shop backend at commit e0be717. |
| `shipped/security/REGRESSION_PASS_0.12.md` | security | The fleet and harness regression pass after the security audit, before 0.12: the checklist, the bugs it found (all fixed with tests), the refusal lines explained, and what it did not cover. 2026-10-01. |
| `shipped/security/SECURITY_AUDIT_PLAN.md` | security | How professional audits of encrypted messengers are run, the method Hollow adopts (claims, threat model, authorisation matrix, hostile harness, variant analysis), the program, and the identity authority design. Its working files live in `shipped/security/audit/`. Started 2026-09-26. |
| `shipped/security/INTERNAL_SECURITY_REVIEW.md` (+ `.pdf`) | security | The internal security review, revised for 0.15.0 and on 2026-12-12 to list advisories only: method, every advisory (270 of HOL-SEC-001 to 310) with severity, fix and test, accepted risks and open items. Checked by `scripts/audit_report/check_report.py` before every PDF build. The 0.13 edition stays with the 0.13.0 release. |
| `shipped/security/reviews/` | security | Per-release review records: flaws the reviews caught before a release carried them, ids `R-<version>-NN` (`scripts/hol_sec.sh review`). Not advisories. The 26 older catches keep their HOL-SEC numbers there. |
| `shipped/security/DEVICE_PROOF_DESIGN.md` | security | Track C: every server op, post and change names and proves the device that wrote it; removal as retired or lost, settlings, the recovery floor, the join lock bound to devices. Built in 0.14. |
| `shipped/security/CHECKPOINT_COVERAGE_DESIGN.md` | security | A checkpoint becomes a base: ops its owner did not fold land on top, judged by today's authority, with byte bounds. Built in 0.14 (56587ca2). |
| `shipped/security/HOL_SEC_187_KEYCHAIN_DESIGN.md` (+ `_REVIEW.md`) | security | Where Apple keychain secrets live after HOL-SEC-187 (keys app group, crash-safe move, re-key off the old login item, bundle self-check), with its hostile review. Built in 0.14; the signed proof by hand passed on 2026-11-15. |
| `shipped/security/audit/requirements.md` | security | The security requirements Hollow holds itself to in 0.14, each with where the code enforces it and the test that proves it; written for external reviewers. A changed rule updates its row in the same change. |
| `shipped/security/audit/` (other files) | security | The audit's working record: `claims.md`, `threat_model.md`, `authz_matrix.md`, `accepted_risks.md`, `coverage.md`, the design records (`design_*.md`), `findings/HOL-SEC-*.md`, `mutation_passes/`, and `phase_ef/` (STRIDE slices per area, incl. `crdt.md`, `public_channels.md`, `backfill.md` added for 0.14). |
| `shipped/performance/QA_REPORT.md` | performance | May 2026 five-domain quality audit and the tiered fix list. |
| `shipped/performance/PERFORMANCE_REPORT.md` | performance | Windows GPU and CPU optimisation pass, May 2026. |
| `shipped/performance/backend_report.md` | performance | Rust backend hot-path audit, May 2026 (the `MessageStore::open` finding). |
| `shipped/performance/PERFORMANCE_AUDIT_2026_07.md` | performance | July 2026 audit and the same-day fix pass, with the deviations recorded. |
| `shipped/voice-and-media/STREAM_OVERLAY_PLAN.md` | voice-and-media | Issue #97: a reactive voice-room overlay for OBS served on 127.0.0.1, per-state looks set by each person, shared only on request to friends and people in the same voice room. Designed 2026-10-10, built 2026-10-15. |
| `shipped/voice-and-media/MEDIA_FORWARDING_PLAN.md` | voice-and-media | Resolution capping, originator attribution, SFrame packet forwarders; phase 3 built 2026-08-08. |
| `shipped/voice-and-media/FLUTTER_WEBRTC_152_REBASE_SPEC.md` | voice-and-media | The fork rebase from 1.4.1 to 1.5.2 and the three adopt-upstream decisions. |
| `shipped/voice-and-media/CONFERENCES_PLAN.md` | voice-and-media | Zoom-style rooms with a waiting room; admission is the MLS add. |
| `shipped/voice-and-media/linux_reporter_fixes.md` | voice-and-media | Linux call fixes from a reporter's logs, 2026-09-08. |
| `shipped/profile-and-assets/ASSET_RAIL_PLAN.md` | profile-and-assets | Server banners, GIF picker, stickers; all phases done 2026-07-30. |
| `shipped/profile-and-assets/PROFILE_SHOWCASE_BOARD.md` | profile-and-assets | The self-curated showcase board and why there is no rich presence. |
| `shipped/profile-and-assets/GAME_CARD_DIALOG_PLAN.md` | profile-and-assets | The game card, landed minimal after two same-day redesigns. |
| `shipped/shop/ARTIST_SHOP_DESIGN.md` | shop | The whole shop in one document: the artist shop, support credentials and the Ko-fi rail that replaced Stripe and Creem. Living record, every locked decision. |
| `shipped/shop/REDEEM_PHASE2.md` | shop | Support credentials redeem flow, built 2026-09-02 (the Creem rail it reads through is gone since 2026-09-16). |
| `shipped/ui-and-accessibility/ACCESSIBILITY_IMPLEMENTATION_PLAN.md` | ui-and-accessibility | Reduce motion, contrast, semantics, keyboard focus, larger text; all code phases done. |
| `shipped/ui-and-accessibility/PUSH_NOTIFICATION_UX_PLAN.md` | ui-and-accessibility | Making the push notification fast and correct on first appearance. |
| `shipped/ui-and-accessibility/HOLLOW_DESIGN_LANGUAGE_PLAN.md` | ui-and-accessibility | The research digest and the screen-by-screen redesign of every surface on desktop and phone, sessions 1 to 28 (2026-09-14 to 26). The rules it produced live on as `reference/HOLLOW_DESIGN_LANGUAGE.md`. |
| `shipped/ui-and-accessibility/DIALOG_REDESIGNS_BEFORE.md` | ui-and-accessibility | The "before" brief for the five dialog redesigns: the old renders, what broke the design language and the audit findings folded in. The redesigns replaced these screens in 0.12.0. |
| `shipped/testing-and-tooling/MULTINODE_TEST_HARNESS_HANDOFF.md` | testing-and-tooling | The in-process multi-node harness, rungs 1 to 3 and the ring-2 control plane. |
| `shipped/testing-and-tooling/SONAR_CLEANUP_EPIC.md` | testing-and-tooling | SonarQube Cloud go-live and the backlog close-out, closed 2026-07-15. |

## Reference

| Document | What it is |
|---|---|
| `reference/HOLLOW_DESIGN_LANGUAGE.md` | The design language: tokens, type roles, the gap ramp, the two label components, the button-variant rule, motion, states and the forbidden list. Enforced by the `hollow-ui` skill and `test/design_language_guard_test.dart`. |
| `reference/FEATURE_MATRIX.md` | Every feature, desktop against mobile, the matrix the fleet and UI probes verify against. |
| `reference/UI_NAVIGATION_MAP.md` | Generated by `scripts/ui_nav_map.ps1`; the probe target for every screen. Never hand-edit. |
| `reference/HARNESS_COVERAGE_MAP.md` | What the multi-node harness can and cannot verify, by ring. |
| `reference/HELP_RESOURCES_2026_11.json` | The sourced record behind Settings > Get help: emergency numbers, illegal-content hotlines and child helplines for 63 countries plus 6 worldwide entries, each with its source URL. The app ships a trimmed copy, `assets/help/help_resources.json` (no sources; http links upgraded or dropped). |
| `reference/audio_stack_properties.txt` | Every parameter of the voice chain, extracted from source for a sound engineer. |
| `reference/APPLE_RELEASE_CI.md` | The macOS and iOS release workflow on GitHub Actions: why no job holding a key runs third-party code, the DMG and iOS signing checks, pinned inputs, the two environments and where each secret comes from, the embargo choice, rotation after the Apple team move, and the manual App Store step. |
