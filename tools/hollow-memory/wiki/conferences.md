# Conferences — Zoom-Style Rooms with MLS-Gated Waiting Room

## Overview

Ad-hoc meetings between people who share no server and no friendship. A host creates a durable **room**, shares a link, and admits knockers through a waiting room. **Admission IS the cryptography**: being let in = the host commits an MLS add; until then a joiner in the relay room holds only ciphertext. Design doc: `reports/shipped/voice-and-media/CONFERENCES_PLAN.md`; memory `project_conferences_design`.

**The virtual-server model:** `conf:{conf_id}` is simultaneously the relay WS room code, the MLS group key, and the `server_id` fed to the untouched voice-channel machinery (channel id always `"main"` = `CONF_CHANNEL`). `server_states` never contains conf ids, so every CRDT-coupled path (sync, member fan-outs, restricted guards) skips naturally. v1 shipped + 2-machine field-tested 2026-07-13.

## The meeting lane (HOL-SEC-072, 2026-09-29)

A meeting link carries a key next to the id: `key=`, 32 random bytes as unpadded URL-safe
base64 (the shape of a server invite's). Minted with the room (`conference::new_link_key`,
`conferences.link_key`, kept once set; a keyless room gets one on its next start, so its
old link stops). The knock, `ConferenceLobbyInfo`, `ConferenceJoinDenied`,
`ConferenceEnded`, `ConferenceKicked` and the meeting `MlsWelcome` are `Lane::Meeting`:
they count only inside `HavenMessage::MeetingSealed`, sealed by `seal_meeting` (AES-256-GCM
under HMAC(link key, "hollow-meeting1" + conf id), AAD = room + sealing device) and opened
by the swarm's relay-frame opener via `open_meeting`, which also requires the inner
message to name the room's meeting. Keys: host = `ConferenceHostState.seal`
(`MeetingSeal { link_key, device }`), joiner = the process-global `MEETING_KEYS` (set by
`handle_conference_request_join`, cleared on leave, end, kick). A link without a key cannot
knock (FFI `OLD_LINK`, Dart toast). The relay reads no name, avatar hash, KeyPackage or host.

Meetings ask the ROSTER like every other attribution (design ID-1, HOL-SEC-123, session 32):
one rule, `mls_authority::refused` (revoked, or a roster we hold does not count the device),
in `verified_host` (deny, lobby info, end, kick), the knock (`seat_of`, then again at
`admit_peer`), meeting chat and cards (`handle_inbound_chat`) and the meeting voice join
(`conference::seated`). A device minted from the identity's master key alone speaks for no
one wherever we hold its roster; in a stranger's meeting the certificate still decides
(AR-15). A device its roster drops mid-meeting loses its seat (session 33): the HOST runs
`unseat_refused`, one commit per meeting taking out every refused or unbound leaf, at the
event loop's head once the resolver moves (`SeatWatch`) and on every MLS batch tick (phase 2
skips `conf:` groups, which have no server state). Device-scoped, so a sibling stays; only
the host commits. Harness `authz_the_host_unseats_a_device_its_roster_drops_mid_meeting`.
Any meeting commit that removes leaves (unseat, kick) also ends their CALL: the host and
each participant merging it run `drop_leafless_from_call` (the `VoiceChannelLeft` a room
departure emits, so Dart closes the peer; an old SFrame key stays in the 16-key ring and
would keep its media playing), and the MLS voice join asks `seated` like the plaintext one,
since a past epoch still decrypts. Harness
`authz_a_device_out_of_the_meeting_group_loses_its_call_for_good`.

## Rust core (`rust/hollow_core/src/node/conference.rs`)

- Helpers: `conf_server_id(id)` → `"conf:{id}"`, `is_conference_sid`, `conf_id_from_sid`, `CONF_CHANNEL = "main"`, `derive_access_hash(conf_id, code)` = sha256("{conf_id}:{code}") hex (admission check, NOT key material).
- **Host state:** `conference_host: HashMap<conf_id, ConferenceHostState>` in the swarm loop (waiting_room flag, access_code_hash, host name/avatar-hash, `pending: HashMap<peer, ConfPendingJoin{key_package_b64}>`).
- **Start** (`handle_conference_start`): mints a FRESH MLS group (drops any previous — past attendees can't decrypt the next meeting), joins the relay room, clears stale conf voice state. **End**: broadcasts `ConferenceEnded`, leaves room, drops group.
- **Knock** (`handle_conference_request_join`): joiner joins the room, broadcasts `ConferenceJoinRequest{display_name, avatar_hash (hash only!), key_package, access_hash}`, and records a `PENDING_KNOCKS` entry (process-global static, blocklist-style; harness caveat: shared across in-process nodes).
- **Re-knock:** `reknock_if_pending` fires from the PeerJoined + RoomMembers(non-empty) arms — re-sends the request with a FRESH KeyPackage (2s throttle, `REKNOCK_GAP`) so knocking on a not-yet-started meeting resolves when the host appears. Cleared on Welcome/denied/ended/leave.
- **Our KeyPackage is spent only by the host's Welcome (C-MLS-05):** every knock shows its KeyPackage to anyone holding the link, and staging a Welcome deletes the KeyPackage it names. So a meeting Welcome is staged only while we knock and from the device its `conf_host` proof binds (`welcome_host`, the same `verified_host` as the host frames), and one that does not install puts the KeyPackage back (`join_from_welcome_judged`). `reknock_after_bad_welcome` (2 s gap) runs only if a KeyPackage really stayed spent. Harness `authz_a_guest_cannot_spend_another_guests_key_package`, `a_welcome_that_spends_nothing_sends_no_new_knock`.
- **Host gate** (`handle_inbound_join_request`): blocklist FIRST → access-hash compare (mismatch → `ConferenceJoinDenied{wrong_code}`) → `ConferenceLobbyInfo` direct (lobby banner) → auto-admit if waiting room off, else stash pending + emit `ConferenceJoinRequestReceived`.
- **Admit** (`admit_peer`): one `commit_membership` that adds the knock's KeyPackage and, when that device still holds a leaf (it left, or never read our Welcome), removes the old one → merge → persist → `MlsWelcome{server_id: conf sid, channel_id: None, conf_host: the host's ConfHost}` DIRECT sealed on the meeting lane → `broadcast_mls_commit` with epoch guard → local `MlsEpochChanged` (SFrame rotation). The MlsWelcome arm in swarm.rs emits `ConferenceAdmitted` for conf sids and clears the pending knock. Harness `a_guest_who_left_a_meeting_is_admitted_again`.
- **Leaving keeps no secret (C-MLS-06):** a participant drops its copy of the group (`forget_meeting_group`: `remove_group` + persist) on leave, on the host's end and on its kick notice; a restart forgets every stored meeting group (`forget_unloaded_groups`). Harness `a_meeting_left_leaves_no_group_secret_on_disk`, `a_restart_keeps_no_meeting_group_and_every_server_group`.
- **Kick** (`handle_conference_kick`): `remove_identity_leaves` → merge/persist → commit broadcast → `ConferenceKicked` courtesy signal direct → `drop_leafless_from_call` (the kicked device's call ends here even if it never leaves the room). Receiver-side Dart validates by_peer_id is the known host before teardown.
- **Chat**: `ConferenceChat{conf_id, body}` = MLS application message of `{text, ts}`; RAM-ONLY both ends (never persisted, never rings). Attribution = the authenticated MLS **leaf credential** from `decrypt` (device id; Dart collapses via identityOf), NOT the WS frame sender. Send stamps ride `chat_clock::next_send_stamp_us` via the FFI.
- **Roster hygiene:** `handle_conf_room_peer_gone` (PeerLeft + RoomMembers-vanished arms) — room presence is a prereq for call presence: drops the peer from `voice_channel_participants["conf:x:main"]` and emits `VoiceChannelLeft` (live tile removal for kicked/crashed/left members whose VoiceChannelLeave raced the host's room-leave). `clear_conf_voice_state` wipes `conf:{id}:*` keys on start/end/leave (restart reuses the same key). Disconnected clears host pending lists.

## A meeting the relay refuses (operator denylist, 0.14)

A relay operator can list a `conf:` meeting id (wiki `relay_uws_server`, denylist). The client takes the refusal for its own meetings only (`node/relay_denial.rs`), and while refused nothing scoped to the meeting leaves through that relay.
- Dart `event_provider.leaveRefusedVoice` leaves the active refused meeting through `conferenceProvider.leaveRefusedMeeting(confId)` at ANY stage (seated, stepped out, waiting, joining); a host ends it. Never a bare `leaveChannel`.
- A start, knock or rejoin of a refused meeting first asks the relay about that meeting's room only (`_relayStillRefuses` -> `_askRelayAgain` -> FFI `retryRelayDenial(room:)`, bounded wait); one ask per meeting (`_relayAsks`), a second tap waits on the first and only the first caller acts. While asking, the screens show it as joining; still refused = toast `kMeetingDeniedText`.
- `handle_conference_end` and `handle_conference_leave` `relay_denial::forget` the meeting, so a left or ended meeting is not put back in its room by Try again or the 6 h retry.
- Tests: `test/meeting_relay_denied_test.dart`; fleet `deny_meeting.json`.

## Conference-aware branches OUTSIDE conference.rs (only these)

1. `voice_handler::join_refusal` (both lanes, and a join that waited) — conf branch: membership = a seat in the group now (`conference::seated`; decrypting is not enough, a past epoch still decrypts for a removed leaf); channel must be `"main"`; PLUS **reply-on-join sync** in `voice_seats::Seats::seat`: if we sit there, a newly seated device gets our own join, carried in Olm to it alone (a freshly-admitted member has no way to learn the pre-existing roster). Never over the meeting's group: from 0.12.0 to 0.15.2 the reply went to everyone, and since each reply is itself a join, the seated devices answered each other until the voice signal limit (100, then 10/s per sender, which SDP offers and ICE share) dropped real offers. It also let one guest make the others spend their limit (HOL-SEC-320).
2. `node/voice_seats.rs` — a meeting join marks nobody as told (`SeatBook::on_announced`), so each seated device also gets an Olm copy, and one that has not merged the admission commit keeps it until it has (`couplings_gotchas` "A seat may reach a device before it can place us").
3. swarm.rs `MlsWelcome` arm — emits `ConferenceAdmitted` + clears pending knock for conf sids. The `MlsCommit` arm runs `conference::drop_leafless_from_call` for conf sids after the merge.
4. `message_ops::handle_envelope_channel_message` + `fetch.rs` — DROP ChannelMessage envelopes with conf sids (a modified client must never persist into a conference; live-only invariant).

## Persistence & FFI

- `conferences` table in `storage/messages.rs` (host-local rooms: conf_id PK, name, waiting_room, access_code_hash, co_hosts JSON (phase-2), broadcast_mode, created_at). CRUD: `upsert/list/get/delete_conference`.
- `api/conference.rs`: `conference_upsert` (None conf_id = new random 16-byte hex id; access_code COALESCE: None=keep/""=clear/set→hash), `conference_list/delete`, `conference_start/end`, `conference_request_join`, `conference_admit/deny/kick`, `conference_leave`, `conference_send_chat` (returns Lamport ms stamp). Room CRUD uses the long-lived `get_store()`; lifecycle rides NodeCommands.
- Events (both NetworkEvent enums + converter): `ConferenceJoinRequestReceived`, `ConferenceJoinDenied`, `ConferenceLobbyInfo`, `ConferenceAdmitted`, `ConferenceChatMessage`, `ConferenceEnded`, `ConferenceKicked`.

## Dart provider (`lib/src/core/providers/conference_provider.dart`)

- `conferenceTabOpenProvider` (Archive tab pattern), `conferenceServerId(id)`, `kConferenceChannelId = 'main'`. It is one of the four exclusive centre tabs: `openTab()` calls `setShellTab(ref.read, ShellTab.conference)` and the FriendsBar button toggles it back off with `setShellTab(ref.read, null)`. NEVER write the boolean directly — the missing clears in both `_selectServer`s are what made the conference dashboard stick over a selected server (issue #28, `shell_tab.dart` + `test/shell_tab_test.dart`).
- `ConferenceState`: rooms list; active meeting (confId, isHost, lobbyStatus none/waiting/admitted/denied/inCall, denyReason, host peer/name/avatar-hash, waiting list). Meeting CHAT does NOT live here — it rides `channelChatProvider['conf:x:main']`.
- `requestJoin`: blocks during 1:1 calls; **SELF-CHECK** — own room's link → `startMeeting` instead of knocking (host handler ignores self-knocks; the lobby would hang forever). Wrong-code retry keeps lobby banner info.
- `startMeeting` → FFI start + `voiceChannelJoin('conf:x','main')`; `onAdmitted` does the same joiner-side. Every way in (start, knock, admission, rejoin) first asks `confirmMeetingVoiceSwitch` (`shell/voice_room_switch.dart`, #175/#192): whenever we sit in another call (an empty voice room too) or hold another meeting, before anything is left; a DM call blocks with "Leave your call first" instead; ending our own meeting always asks (no "Don't ask again"); a room agreed to at the knock is not asked about again at admission (`_leaveAgreed`); that answer dies with its knock or meeting (leave, end, ended, kicked, a refusal other than a wrong code) and at every fresh knock, so a later knock never inherits it; a DM call that starts while the question is open wins (knock, rejoin and admission re-check `_callBlocksMeeting` after it; an admission then stays stepped out). The reverse (a voice room join from a seated meeting call) asks too and leaves the meeting one Rejoin away (`meetingOutOfSeat`), never ends it. Both go through `_takeSeatOrGiveUp` (2026-09-26): host and joiner sit in `admitted` ("Joining the meeting", a delayed spinner and Leave) until the voice room SEATS them, and only then flip to `inCall`. When the seat never comes (20 s) or the join throws, the meeting is ended or left again with a `friendlyError` toast. It stays quiet when the voice side already said why (a 1:1 call). `startMeeting` and `requestJoin` check TURN first (`ensureTurnForCallFromRef`). A seat that lands after Leave is given back.
- Room list: `roomsLoaded` gates the empty state and `roomsError` holds a first-load failure (Try again = `loadRooms`). The waiting room reads `overallConnectionProvider`: offline drops the spinner and says the knock goes again on reconnect (Rust `reknock_if_pending`). `_clearConfChat(confId)` = clears the RAM chat key AND `voiceChannelProvider.clearServerParticipants(sid)` — called on start/requestJoin(fresh)/end/leave/onEnded/onKicked.
- `onEnded`/`onKicked` validate `by_peer_id` against the known host via `sameIdentity` before teardown.
- `onJoinRequest` computes the Friend badge from OUR OWN friend list (identityOf collapse; no graph queries).
- event_provider: 7 dispatch cases; `conf:` guards on VoiceChannelJoined/Left so a conference join never hijacks `selectedChannelProvider`; ConferenceChatMessage feeds `channelChatProvider.receiveMessage` with message id `conf-{sender}-{ts}`.

## Chat (ONE surface)

- Desktop: the conference chat is `ChannelChatPane(isVoice: true, headerTitle: 'Chat', channelName: 'the meeting')` inside the meeting's ONE side panel (see Desktop UI); video states pass `VoiceChannelPane(hideChatOverlay: true)` so there is never a second chat. `VcChatOverlay` remains for other hosts. NEVER a separate meeting-chat implementation.
- `channelChatProvider`: `sendMessage` branches on `conf:` -> `conferenceSendChat` FFI + optimistic insert (id `conf-{self}-{lamportTs}`); `loadHistory` early-returns (RAM-only, no DB, no sync request); `clearServerCache('conf:x')` wipes it.
- `ChannelChatPane` conf-gating (`_isConference`): attach/mic buttons hidden; member-panel + split-view header buttons hidden; onInfo/reactions/pins/edits/replies disabled (MLS authenticates, and the Ed25519 proof dialog would read Unsigned); the header shows an **"Ephemeral"** badge ("Meeting chat isn't stored..." tooltip).

## Desktop UI (`lib/src/ui/shell/conference_dashboard.dart`, redesigned 2026-09-25)

- Entry: the dock's Places group (Conferences), `conferenceProvider.openTab()`.
- Views switch instantly (`KeyedSubtree` keyed by `_viewKey`): rooms <-> lobby <-> denied (wrong_code -> access-code prompt + retry, `HollowEmptyState`) <-> call.
- **Rooms:** `PlaceHeader` "Conferences" + ghost "Join a meeting" (`showJoinConferenceDialog`: link form or bare id) + filled "Create a room". Rows = `HollowListRow`, subtitle = the facts (`conferenceRoomFacts`: "Waiting room · Access code" / "Anyone with the link can join"), trailing copy-link icon, compact OUTLINE "Start meeting", More (Edit room, Delete room with confirm); right-click opens the same menu. No tinted icon box, no ISO date.
- **Create, edit and join stay open on failure** (2026-09-25): `createRoom` / `updateRoom` / `deleteRoom` in `conference_provider.dart` now THROW instead of toasting and returning null, so the room form (`_RoomFormDialog`, `HollowDialogAction`: a Waiting room `SettingsSwitchRow`; editing a room that has a code adds a "Remove access code" switch, and the code field ("New access code (optional)" there, else "Access code (optional)") steps aside while it is on) and "Join a meeting" (`_JoinConferenceDialog`: paste a meeting link or id, a wrong link type says what it is, the relay check runs first, then `requestJoin` inside the dialog, fallback "Couldn't reach the meeting. Try again.") show the error inside, keep what was typed, and disable Cancel while running. The provider's remaining toasts (start, admit, remove) go through `friendlyError`.
- Lobby copy keys on hostName (null = "Waiting for the host to start the meeting"; set = "waiting room for X's meeting"). The host avatar collapses `identityOf(hostPeerId)`: LobbyInfo carries the DEVICE id.
- **Call:** `PlaceHeader` (meeting name, no accent icon) + host ghost "Copy link", `HollowIconButton` toggles **Chat** and **People** (waiting count), host `outline(danger)` "End meeting" behind "End the meeting?", joiner ghost "Leave". Stage = participant tiles (speaking outline) or `VoiceChannelPane(hideControlsPill: true, hideChatOverlay: true)` in video states, + `_ConferenceControls` (`HollowIconButton`s; red ONLY for muted/deafened, camera on / sharing = grey selected). **ONE right side panel** (300, `surface`, hairline, instant): Chat, or People (`ChatHeaderBar` "People", search, "Waiting room" rows with a Friend badge + ghost Decline + outline Admit, "In the meeting" rows with kick + confirm). A knock switches it to People for the host. The old left `_ManageDrawer` (its tab sat in the pointer-dead 8 px window edge) is gone.
- **`shell/conference_actions.dart`:** `inActiveConferenceCall`, `endConferenceMeeting` (confirm; `endMeeting` runs inside it), `leaveConferenceMeeting`, `endOrLeaveConferenceMeeting`, `copyConferenceInviteLink`, `confirmDeleteConferenceRoom` ("Delete <room>?", "Its invite link stops working for good.", "Delete room", run inside the confirm), `showConferenceRoomMenu`. **Leaving the VOICE leg alone strands the meeting**: the dock's Disconnect (`leaveVoiceRoom`) and the phone's "Leave call" (`mobile_voice_channel_route.dart`) route through `endOrLeaveConferenceMeeting` when in the active conference. The Windows tray's Leave (`tray_service.dart`) does too, through `endOrLeaveConferenceMeetingOf(read, showWindow:)`: its label reads Leave Meeting or, for the host, End Meeting…, which brings the window forward and asks the same "End the meeting?" (nothing is asked, and nothing ends, while App Lock covers the window). `test/tray_conference_leave_test.dart`, fleet `tray_meeting_leave` (probe op `tray`).
- **A DM call leaves the meeting through the meeting** (`leaveVoiceForDmCall`, `call_provider.dart`): a guest's start or answer runs `leaveMeeting`, never a bare voice leave. The HOST is asked first by `askMeetingHostBeforeDmCall` (`HostMeetingDialog`, "End the meeting too?": ghost Cancel, outline-danger "End for everyone", filled "Keep it running") at all three entries (`startDmCallFlow`, the desktop incoming card, the phone's ring, which goes `Offstage` while the question sits on the navigator below it); the choice rides `startCall`/`acceptCall(hostMeeting:)`, Cancel changes nothing (an incoming call keeps ringing), the answering question closes itself once the ringing stops, and under App Lock nothing is asked (step out). Keep it running = `ConferenceNotifier.stepOut`: lobby status `steppedOut` (the meeting, its relay room and MLS group stay; the phone stays realtime for knocks). `meetingOutOfSeat` (stepped out, or `inCall` with no seat) shows "You stepped out" + filled **Rejoin** on both screens, during the DM call and after it; nothing rejoins by itself. `rejoin()` (also `startMeeting`/own-link `requestJoin` on that room) refuses during a call and re-seats through `_takeSeatOrGiveUp(keepMeeting: true)`: a seat that never comes leaves it stepped out, never ends the meeting. The ringing card and the start confirm name the meeting, never its room "main" (`dmCallLeavesNote`). `test/dm_call_leaves_meeting_test.dart`, `test/widget/meeting_stepped_out_test.dart`, fleet `host_meeting_dm_call` (+ `_mobile`, three peers: host, caller, guest).

## Mobile (`lib/src/ui/mobile/mobile_conferences_route.dart`)

Entry icon in the Chats-tab header. 44 px grey header icons ("Join a meeting", "Create a room"); touch room rows with the facts + a touch outline "Start meeting" + More (long press: Copy invite link, Edit, Delete); in a meeting: filled "Open call", the host's End meeting as outline danger WITH the confirm (it had none), a joiner's ghost "Leave meeting"; waiting rows Decline + Admit (touch), no peer id. The call pushes `MobileVoiceChannelRoute('conf:x','main', name)`. No chat on mobile yet.

## Links & website

- `hollow://conference/<id>?key=<k>&relay=<r>` + `https://hollow.anonlisten.com/join#conf=<id>&key=<k>` (FRAGMENT — id and key never in server logs); `HollowLink.key` carries it, `webConferenceInviteLink(id, relay:, key:)`, `ConferenceRoom.inviteLink`. `requestJoin(id, linkKey:)`; a retry with an access code reuses `activeLinkKey`. The join dialog takes a link, not a bare id. `HollowLinkType.conference` in `hollow_link_utils.dart`; `webConferenceInviteLink`; cards in both link-card renderers; DeepLinkService asks ONE question (`confirmMeetingLinkJoin`, Vitalik Dec 12): its own "Join conference?" when joining leaves nothing, else one "Join this meeting?" (or danger "End your meeting?" / "End and join", no opt-out) that names what is left, and hands its answer (`MeetingLeaveSnapshot`) to `requestJoin(answered:)`, which skips its own switch question only while we still sit where it was asked → open tab/push mobile → `requestJoin`. The chat link card has no question of its own, so it keeps the knock's. Unit tests in `test/hollow_link_utils_test.dart`.
- Website `/join` page (anonlisten-sites `hollow/src/routes/join/+page.svelte`) parses `#conf=<id>&key=` → bounces to the PATH form `hollow://conference/<id>?key=<k>`, copy "Joining a meeting".

## Testing

Harness guard `conference_waiting_room_admits_denies_and_chats` (test_harness.rs): knock → lobby → admit → SFrame key → authenticated chat → VC join through the envelope guard → **reply-on-join sync assertion** → **kick** → deny → wrong-code rejection. NOT covered: media/pixels, live relay.

## Phase 2+ (deferred)

Co-host ENFORCEMENT at ingest (DB field exists), broadcast mode (gated on the media-forwarding epic; nothing gossip-forwards today, voice forwarding ships off since 0.14), local RTMP ingest (OBS→localhost→ffmpeg→share track; never server-side). (A Flutter-web guest is off the list: Hollow ships five platforms, no web, Vitalik 11-07.)
