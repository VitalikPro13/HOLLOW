# History sync for big servers: newest-first join and a per-device history window (0.15)

Status: shipped in 0.15.0 (T0-T6, T8 and A2; A2 results in §9). T7 waits for STORAGE_NODES phase 2b. Area: relay-and-sync. Related: `STORAGE_NODES_PLAN.md` §17 and phase 2b (referenced, not edited), wiki `security_write_gates` §55 and §65, memories `project_local_history_storage`, `project_storage_node_server_answer`, `project_issue90_dm_gap_digest`, `project_restricted_channel_backfill_gate`, finding HOL-SEC-185.

## 0. Summary

- **Confirmed, with three corrections.** A joiner pages every channel's whole history oldest-first, 200 rows a page, no cap, so the newest rows arrive last. Corrections: (a) a returning member asks only from its watermarks, so it is not oldest-first over the whole history; (b) the chat pane never shows more than the newest 200 rows held locally, so "scroll up" is new UI work even for rows already on disk; (c) the server `retention_messages` prune is a dormant bug (it compares seconds with milliseconds), and if it ever ran it would make a device claim history it no longer holds.
- **A (newest-first join):** new fields on the existing sync messages. 0.15 is already the next deliberate clean break (tmp3 "THE PLAN", Vitalik Nov 16), so the ascending join path is deleted in 0.15 itself: every 0.15 responder serves the newest page of the stretch an ask names, and no 0.14 fallback is kept. The joiner lands its newest page per channel first; older history becomes a hole (`channel_sync_holes`, already persisted) that a throttled scheduler fills top-down. A restart resumes from the database.
- **B (history window):** a per-device "Keep server messages" setting, default All. A window is not a clear: it writes a *window mark* that feeds `channel_held_from`, so a windowed device is a partial holder by the existing AR-39 rule and never vouches for rows it lacks. Rows below the window are refused at the one insert and pruned in batches. Widening turns the mark back into a hole and refetches. Scrolling up below the window fetches pages into RAM only.
- **C:** the Archive manifest, the export dialog and the viewer say where this device's history starts, and why.
- **D:** storage nodes (phase 2b) are the holder of last resort for old pages; this plan needs a "newest first, before cursor" read on the node.
- **E:** DMs were out of scope for 0.15.0; 0.15.1 takes them newest first (§7).
- **F:** every new path goes through the one responder (`sync_partner`, then `channel_held_from`), the same receive gates and bounded state. Nothing new reaches the relay.

## 1. Today, read from the code

**Joiner.**
- On the Welcome the joiner asks the member who sent it for every channel it can see, in one loop: `swarm.rs:9112-9131` (`channel_asks.start_with`, `sync_handler::channel_sync_request` `sync_handler.rs:739`).
- An empty store produces `since = 0`, no sender watermarks, no gap (`messages.rs:4472` `channel_ask_since`).
- The responder `build_channel_sync_batch` (`sync_handler.rs:976`) serves `get_channel_messages_since(.., 0, 200)` `ORDER BY timestamp ASC` (`messages.rs:4586-4612`); later pages come from `get_channel_messages_since_per_sender` (`messages.rs:4966`, also ascending).
- Each next page continues from the page's own end: `ChannelPageEnd` (`sync_handler.rs:795`), `channel_next_page_request` (`:822`). Receive arm `swarm.rs:10676-10737`, landing through `land_channel_page` (`sync_handler.rs:4318`).
- One holder per channel (`channel_asks.rs`): 20 s of silence hands the ask on, a holder keeps it at most 10 min (`MAX_TENURE`), a page counts as progress only if it ends past the last one (`hear`, `channel_asks.rs:392`).
- The chat pane loads the newest 200 rows from the database (`channel_chat_provider.dart:337-341, 490-494`; `messages.rs:4217`). While a join pages, the pane shows the newest rows *received so far*, which are the channel's oldest. Live posts after the Welcome arrive over MLS. Relay ring frames (200 frames / 1 MB per channel, `relay-uws/src/state.h:95-96`) sealed before the joiner's epoch cannot be read by it.
- Measured (HOL-SEC-185, 0.13 fix): 100k messages = about 55 MB relay traffic and about 51 s, about 1.7 KB per row on disk.

**Returning member.** Per-sender watermarks minus a 30-minute lookback (`get_per_sender_timestamps`, `messages.rs:4910`) plus a per-day `GapDigest` over 30 days (`channel_gap_anchor`, `messages.rs:3213`); dispatch via `SyncCoordinator` (`types.rs:5754`) and `ask_peers_to_fill` (`sync_handler.rs:1476`); topic ring replay from the watermark (`catchup_watermark_ages` / `request_channel_catchups`, `sync_handler.rs:1216, 1257`). Only the missed span is paged, ascending, so a long absence also gets its newest rows last.

**Partial holders (AR-39).** `channel_held_from` (`messages.rs:4266`) = the oldest row at or after MAX(floor mark, hole top). The responder serves only from that row and puts `held_from` on the page. A device that held nothing opens a hole (`note_top_page`), filled ascending (`raise_channel_hole`) through `Kind::Hole` asks with `until` (`channel_hole_request`, `sync_handler.rs:761`). Holes persist in `channel_sync_holes` (`messages.rs:1644`).

**Clear messages.** `clear_history_in` (`messages.rs:4056`) writes permanent floors and remembered cleared ids; `floor_refuses_sql` (`:490`) refuses those rows on every insert; asks count what the clear took (`channel_cleared_*`). UI `storage_section.dart:349-375`, FFI `api/storage.rs:1280`, empty-state copy `chat_pane_shared.dart:1286-1295`.

**Server retention.** `swarm.rs:7186-7251` computes `now_ts` in seconds against millisecond rows, so it never deletes anything. `prune_channel_messages_in_range` (`messages.rs:4721`) deletes rows with no floor, hole or mark: fixed as it stands, it would make a device answer as a full holder while missing rows.

**Gates.** Responder `sync_partner` (member, can see, not revoked; `crypto_handler.rs:1729`) at `swarm.rs:13132`. Receiver `page_sender_allowed` (since T2: a sync partner, never a revoked key or bare master id, HOL-SEC-243) plus `backfill_filter` (`swarm.rs:10678-10682`). `holders_among` filters holders by `sync_partner` per channel.

**Archive.** `export_channel_archive` / `export_server_archive` (`api/archive.rs:174, 210`) export every held row. `ArchiveManifest` (`archive/types.rs:72-97`) has no coverage field; the manifest is inside the signed content hash (`archive/exporter.rs:93-142`).

**Precedent.** Guest pages are already newest-first (`PublicChannelSyncRequest`, `get_visible_channel_messages_before`, `messages.rs:4617`).

## 2. Goals and non-goals

Goals: the newest page of the channel on screen arrives one round trip after the Welcome, whatever the history length; the whole history still reaches an "All" device, as one copy, in the background; an opt-in window keeps less on this device without lying to peers or in the Archive.

Non-goals: changing the default ("All" stays: full history on every member is deliberate, for evidence and a complete Archive); DMs; node history itself (§17); changing a clear's semantics.

## 3. A. Newest-first join

### 3.1 Wire (additive; 0.14 answers by construction)

`HavenMessage::ChannelSyncRequest` (`types.rs:2137`) gains:
- `newest_first: bool` (`serde(default)`, skipped when false): serve the newest rows of the stretch `[since+1, until)`; no `until` = the channel's newest.
- `limit: Option<u16>`: clamped to 20..=200; the tail ask uses 100.
- `from_row: Option<i64>`: on catch-up asks, serve no row below this to any sender, named or not. Always a row the asker holds (its X), never the window bound or a floor. Removes the page of "unnamed sender served in full" every catch-up from a later-starting device costs today.
- `until_mid: Option<String>` (T1 fix round, Nov 20): with `until`, the cursor of a newest-first page: the message id of the row it ended on, so the next page is the rows strictly below (`until`, `until_mid`) in (timestamp, message id) order. Both are signed and the id is unique, so every holder walks the same order and a page ends at any row: no tie-close, no tie cap, no `Stuck`. The asker takes it from the page's FIRST item. A cursor id of the wrong shape gets no page.

`MessageEnvelope::ChannelSyncBatch` (`types.rs:3810`) gains `newest_first: bool` as an echo. On an echoed page: `has_more: Some(true)` = more rows below the page's bottom within the stretch; `None` with `held_from: None` = nothing held below the bottom (the channel's start within the stretch); `held_from: Some(X)` keeps its AR-39 meaning, but rides only the page that reached X (no rows left between X and the bottom), never a page with `has_more`, so the three answers never meet on one page and `note_top_page` never lowers a hole past unserved rows (T1, lead Nov 19).

**Compatibility: a fallback for 0.14 holders, for about a week (session A's rule of Nov 20: 0.15 works beside 0.14.x clients on shared servers).** The ascending join and the bottom-up hole fill are deleted; 0.14 apps READ everything 0.15 writes (the new fields are `serde(default)`, skipped when unset, and neither struct denies unknown fields), and 0.15 responders keep serving ascending asks. A 0.14 holder echoes no ask nonce and answers every ask ascending, so the asker keeps one small fallback, RAM only, in one file (`node/legacy_014.rs`, call sites tagged `0.14-interop`): L1, a page without a nonce answers at most the oldest open ascending catch-up we sent that device for that channel (an old app answers in order), trimmed to that ask, and lands as a catch-up page that never moves a hole or claims a start; its next page is asked as 0.14 asked it (every sender we hold from the cursor's millisecond on, inclusive), since an old app reads no cursor id and serves strictly after `since`; L2, its device is noted as an old app for the session and is asked no descending page; L3, a channel whose only online holders are old apps is walked the old way from its start, and the end of that walk leaves a CLAIMED hole that a 0.15 member's word confirms later. A 0.15 peer that strips its nonce gets exactly this treatment and nothing better. The fallback ends, and the file is deleted, with the first release after 0.15 has been out about a week.

### 3.2 Responder (one place: `build_channel_sync_batch`, `sync_handler.rs:976`, called only from `swarm.rs:13151`)

- Branch after the `sync_partner` gate and after `channel_held_from`: `WHERE server_id, channel_id AND message_id IS NOT NULL AND timestamp >= max(since+1, X) AND (timestamp, message_id) < (until, until_mid) ORDER BY timestamp DESC, message_id DESC LIMIT limit+1`, seeking `idx_channel_msgs (server_id, channel_id, timestamp, message_id)` (the `message_id` key added in the startup window), streamed and stopped at the page's byte budget too.
- No tie-close: the composite cursor lets a page end inside a millisecond, and the next page takes the rest of it (T1 fix round; HOL-SEC-185's tie-break residual is closed for newest-first pages).
- Rows ascending inside the page; hidden rows included (evidence, HOL-SEC-194).
- Preview budget: `channel_sync_items` (`sync_handler.rs:643`) cuts at the newest end; a descending page must cut at the oldest end so it stays a contiguous top slice. Every page (channel both ways, DM, guest) is then cut to `SYNC_PAGE_WIRE_BYTES` (24 MiB of JSON) counted item by item, reactions included (HOL-SEC-240).
- De-dup key: `channel_sync_ask_key` (`sync_handler.rs:857`) hashes the effective shape (`newest_first`, the clamped `limit`, the asked-from row, the cursor), else a descending and an ascending ask with the same watermarks de-dup against each other (`swarm.rs:13139-13144`).
- `from_row` on ascending asks: `get_channel_messages_since_per_sender` serves unnamed senders from `from_row`.

### 3.3 Asker

- **Tail first.** At the Welcome (`swarm.rs:9121`), on channel open (`handle_request_channel_sync`, `sync_handler.rs:4239`) and at start for every channel with no row, no floor and no hole: first ask `newest_first, limit 100, since 0`. Order: the channel on screen first, then visible channels in CRDT order, at most 4 tail asks in flight per server.
- **Hole from a tail page.** `land_channel_page` calls a new `MessageStore::note_top_page` in the same transaction: a device that held no rows opens a hole with `below` = the oldest landed row and `all_from` = 0 (or the window bound, §4) unless the page reached the start; a page answering the hole's descending ask (`until == hole.below`) lowers `below` to its oldest landed row, to X when the page said `held_from: X`, and closes the hole when it reached the start. Only landed rows move the hole (AR-39 forged-row rule).
- **`ChannelAsks`** (`channel_asks.rs`): new `Kind::Tail`; descending chains progress downward (`hear` `:392` takes `bottom < last` for them); a `PageBottom` twin of `ChannelPageEnd` gives the next cursor; "every ask catches up first" stays.
- **A start claim: the creator's word, or two identities (Vitalik, Nov 20, "creator counts").** A claim whose claimant is the channel's CREATOR (the author of the `ChannelAdded` op our state folded, the owner for the #general a founding seeds; never a field from a page; not once that identity has left, been kicked, banned or removed) is confirmed alone. Anyone else's claim is confirmed by one empty descending page from a second identity (mirrors the CRDT resync rule "a non-partial responder or two identities"). A confirmed device has no hole, records `channel_history_known` (`source` `creator` or `start2`) and answers as a full holder, so it can confirm others. With nobody else online a claim stays a CLAIMED hole that keeps saying where the device vouches from and is asked again next session. One function holds the rule (`channel_asks::confirms`). Residual: a creator can hide its own channel's early posts.
- **Scheduler, new `node/history_fill.rs`** (pure state, unit-tested like `channel_asks`). Priorities: (1) the open channel's tail, (2) its scroll-up page, (3) other channels' tails, (4) catch-ups (existing, never throttled), (5) background hole fill, top-down, round-robin. Background fill: one page in flight per server, at most 2 servers at once, a minimum gap between pages (desktop/mobile constants from T0), paused while backgrounded on mobile, resumable (state lives in `channel_sync_holes`); `MAX_TENURE` expiring mid-fill moves the ask on.
- **Dart.** `MessageSyncProgress` totals stop meaning "remaining"; during a fill the progress line reads "Loading older messages, N so far" (N = rows this device took in during that fill, counted locally) with a short bar for how far back in time the fill has come between our clock and the lowest point it can reach (the hole's floor, the keep window, the channel's birth), a spinner when none is known (e15-fillbar, Dec 6). The line lasts until the node says the fill ended or stalled, not until the next batched completion. `channelHistoryBeginsLaterProvider` already refreshes on completion (`event_provider.dart:931`).

### 3.4 A2: returning member after a long absence (built, track e15-a2, Dec 5)

The blocking build of a first catch-up counts the rows that ask names which the device already holds, as the responder counts `total` (`held_in_ask`). When that ask's first page has more to come and `total` less those rows exceeds 2,000 (`RETURN_TAIL_MISSING`, from the T8 data), the channel turns newest first: a hole opens from where that first page ended (the cursor the next ascending page would have taken: below it every sender's rows came on the page) up to our clock (`open_return_hole`, marked `returned`), the catch-up slot ends, and the holder that answered is asked for the newest 100 rows at once; `history_fill` fills the rest top-down and the hole closes at its floor. The floor stays within the ask's own marks: never above its newest watermark (our newest row less the 30-minute lookback), and a page ending below its lowest watermark never turns (rows between that end and any floor would be asked by nothing), so the page picks only whether, and where inside our own range. Below the threshold the ascending catch-up stays and the device stays a whole holder. Choices against the first sketch: the floor is the page's end, not the oldest watermark (a sender quiet for a year would drag the hole over the year) and not the newest alone (fix round R-A2-1: one fresh row, a live post or our own "back", lifted it above the whole missed stretch, and every other sender's rows past the first page were asked by nothing); the hole opens at the turn with our clock as its top instead of after the tail lands, so it lives in the store and survives a restart or a silent holder; a cleared channel never turns (its asks count what the clear took). While the hole holds no row at or above its top, a catch-up asks from the top (`catch_up_from_row`, R-A2-2), never the channel from its start. The first page's compares (gap rows, missed edits and deletions) cannot continue while nothing below the top is vouched for, so when the fill closes a return's hole one catch-up compares afresh (`catch_after_tail`). The turn shows the first page's progress line and its rows complete with the fill's first pages. Cost (decision 4): while the hole is open, `channel_held_from` vouches only from its top. Residuals in wiki `security_write_gates` §95.

## 4. B. Per-device history window

**Setting.** Settings > Files & storage gets a "Message history" card: "Keep server messages on this device": Last week / Last month / Last 3 months / Last year / All (default). Stored in `app_settings` through a typed FFI `set_history_window(days)` that runs the bookkeeping below in one transaction (never a bare `saveSetting`); notifier follows `settings_provider.dart:786`. One setting per device for all servers, never synced to siblings; `scrub_device_secrets` (`messages.rs:5256`) drops it, so a copy starts at All.

**Not kept below the window bound W = now - window:** channel posts, their edits, deletions, reactions, file headers and downloaded bytes. CRDT server state, pins as state, MLS and DMs are untouched.

**The window mark (honesty invariant).** New table `channel_window_marks(server_id, channel_id, kept_from)`: below `kept_from` this device keeps nothing by its own choice and may fetch it again. `channel_held_from` (`messages.rs:4270`) gains a third UNION arm: MAX(floor mark, hole top, window mark), so a windowed device serves from X (its oldest row at or after `kept_from`) and says so; peers treat it like a late joiner or a cleared device. A young channel never gets a mark. `channel_gap_anchor` (`messages.rs:3227-3233`) already clips the digest at X for a holder that does not count cleared rows; `channel_ask_spans` (`:4452`) already names only senders held from X; `from_row = X` stops 0.15 responders serving pruned senders in full; a 0.14 responder wastes at most one page per channel per catch-up.

**Writers of the mark.**
- **Prune.** `MessageStore::prune_below_window(now)` deletes in batches (the clear's loop shape, `finish_cleared_history`, `messages.rs:4103`): rows and what hangs off them, file unlinks through the pending-unlink queue, FTS optimize, `release_free_pages`. Writes NO floors, cleared ids or cleared counts; raises `kept_from` to the newest pruned row + 1. Runs from the hourly maintenance tick (next to `swarm.rs:7231`) and right after the setting narrows; holds the iOS storage background task like the clear.
- **Insert gate.** `insert_channel_message[_judged]` (`messages.rs:3807, 3832`) refuses `timestamp < W` beside `floor_refuses_sql`, on every path (live, sync, push, public lane); a refusal raises `kept_from` the same way.
- **Window and holes.** Raising the window lifts a hole's `all_from`; if it meets `below`, the hole is absorbed: in one transaction `kept_from = hole.below` and the hole row is deleted. Never through `drop_filled_hole` (`messages.rs:4424`), which would erase the mark and claim full history.

**Narrow** (All to a month): a confirm dialog, then the prune. **Widen** (a month to All): every mark becomes a hole (`below` = X, `all_from` = new W or 0), the mark is deleted, the hole fills top-down. A window never reaches below a clear's floor: floors stay permanent, cleared history never returns.

**Scroll-up.** New local paging FFI `load_channel_messages_before(sid, cid, before_ts, before_mid, limit)` (keyset on the `messages.rs:4229` ORDER BY). The pane keeps at most about 1,000 rows in memory, trimming the far end. At the top of local rows:
- **All device with a hole open:** ask the hole's descending page now (priority 2); rows stored, hole lowered.
- **Windowed device below its mark: a peek.** Same descending ask on the wire (the responder cannot tell it from a fill), recorded locally in a bounded asked-set (1 per open channel, 4 in all; unasked pages hard-dropped, as in `file_asks`). Rows pass `page_sender_allowed`, `backfill_filter`, `verify_sync_item_sig` (`sync_handler.rs:4897`) and `floor_refuses`, are NOT inserted, and go to Dart in a new `NetworkEvent::ChannelOlderPage`. Dart keeps them in a RAM cache (2,000 rows per channel, 5,000 in all, dropped on pane close), deduped by `message_id`; link-card thumbs through the card's FFI conversion (`peer_thumb_for_display`: a pure-Rust decode and our own re-encode, else dropped), not `image_gate::shown`; v1 offers no file downloads from peeked rows (the app never learns a peeked file's id) and peeked rows are read-only. The peek SLIDES (Vitalik, Nov 22): once scrolling stops, peeked rows far from the screen are let go (about 1,000 kept), and when the ones next to the saved rows go, scrolling back down asks the ascending keyset page after the newest peeked row until it meets the saved rows again, so a reader can go back without limit inside the RAM caps. Built in track e15-t5 (gates: wiki `security_write_gates` §93, R-CH-22/23).

**Server retention.** T4 fixes the units at `swarm.rs:7186` and routes `retention_messages` through `prune_below_window` with the same marks, or deletes the arm. Never `prune_channel_messages_in_range` as it stands.

## 5. C. Archive and evidence honesty

- **Manifest.** `ArchiveManifest` and `ArchiveChannelInfo` (`archive/types.rs:35-39, 72-97`) gain `#[serde(default)] history_from: Option<i64>` (this device's X) and `history_reason: Option<String>` ("window" | "cleared" | "joined_later"; absent = whole), inside the signed hash. Old loaders ignore them.
- **Export dialog** (`ui/dialogs/export_archive_dialog.dart`): a notice before export when any exported channel has `history_from`.
- **Viewers.** The imported viewer and the in-app Archive (`archive_provider.dart:291`) show a banner; the in-app Archive reads a new FFI `channel_history_coverage(sid, cid)` built on `channel_held_from` and the existing `channel_history_cleared` / `channel_history_begins_later` (`api/storage.rs:315, 326`).
- **Empty state** (`chat_pane_shared.dart:1290-1295`) gains a window branch; peeked rows sit under a divider saying they are not saved here.
- The statement covers only where history BEGINS on this device; gaps in the middle are not knowable and not claimed.

## 6. D. Storage nodes

Ladder for an old page: (1) local rows; (2) online members (one holder at a time, partial holders hand on via `held_from`); (3) the server's node pool (§17, phase 2b; decision 23 already puts the node first for catch-up).

Needed from 2b (for Vitalik to fold into §17): a "newest first, before cursor, limit" batch read beside §17.5's "after cursor X"; the node reporting where its own index starts (a seeded node, decision 31) so its answers carry `held_from` with the same meaning; node items judged as sync items (§17.5). Node pages may fill holes on an All device or serve peeks on a windowed one. Restricted channels: only per-channel history-key holders can open items (§17.3); members skip items tagged with channels they cannot see. Until 2b ships: when no online member vouches below X, the hole stays open and the UI says older messages are with members who are offline. Windowed phones plus a node is the intended pairing; "All" stays the default either way.

## 7. E. DMs: newest first since 0.15.1

Out of scope for 0.15.0. 0.15.1 takes DMs newest first with the same shape (tail, composite cursor, `held_from`, a persisted hole filled top-down, A2), adapted to a conversation of two people and our own siblings: `reports/planned/relay-and-sync/DM_HISTORY_PLAN.md`. The window still never applies to DMs, and a linked device still gets the database whole at link time.

## 8. F. Security

1. **One serving path.** Descending pages and peeks are `ChannelSyncRequest` variants answered only in `build_channel_sync_batch` behind `sync_partner` (members only, `can_see_channel`, not revoked, HOL-SEC-194). Guests keep `PublicChannelSyncRequest` (no hidden rows). `holders_among` picks only entitled holders; restricted-channel asks never go to a non-qualifier, and a non-qualifier's ask is refused before any DB read.
2. **One receive path.** `page_sender_allowed` (HOL-SEC-243), the asked-set by ask nonce (a page lands only as the answer to an ask we recorded, inside it), `backfill_filter`, signature verification, then the window gate and `floor_refuses` at the one insert (peeks: the same checks, no insert). Cleared history never returns, RAM included.
3. **Bounded state.** Asked-sets, peeks and the RAM cache capped; `history_fill` state derived from the database (at most one hole and one mark per held channel); pages bounded by their serialized size (24 MiB, HOL-SEC-240); responder de-dup map already pruned (`swarm.rs:6939`); pacing stays `frame_budget`; nothing a stranger sends creates a row (holes and marks move only from our own asks' landed rows or our own setting).
4. **No new relay metadata.** Same Carried Olm frames, same room; the window value never leaves the device; asks name only held rows (X). An asked member can infer roughly where our history starts: the existing AR-39 residual, more frequent with windows (document in §65).
5. **Residuals.** A holder omitting rows while answering whole (B1 L2), reduced for start claims by the two-identity check, except that the channel's creator's word stands alone (it can hide its own channel's early posts); an ascending or DM page whose one millisecond outweighs a page still stalls, and guest pages page by timestamp alone (HOL-SEC-185 class); newest-first pages walk any millisecond by their cursor.

## 9. G. Measurements, tests, tracks

**Measure first (T0, on today's main; again after T2/T4).** Harness benchmark, `#[ignore]` behind `HOLLOW_MEASURE=1`: seed 1k / 10k / 100k signed rows (`plant_signed_channel_row`, as `test_harness.rs:56651`) from 100 authors, 17% link cards, 1% deleted, in 1 and in 10 channels. Record: join command to Welcome; TTFM (Welcome until the newest 50 rows of the opened channel are in the DB); total time; relay bytes (`MockRelay` meter); page count; joiner DB size; responder ms per page at depth. Fleet on the staging relay (two desktops, Android emulator, iOS simulator) for 10k and 100k: TTFM and total from `[HOLLOW-SYNC]` stamps plus relay counters. Also: the prune of 100k rows to one week on a phone (wall time, file shrink), and how often a return's first catch-up `total` exceeds 2,000 (for A2). Acceptance set after T0: TTFM flat across 1k/10k/100k; total bytes within a few percent of baseline (one copy).

**Harness tests:** `hs_a_joiner_lands_the_newest_page_first`, `hs_background_fill_takes_one_copy_and_closes_the_hole`, `hs_fill_resumes_after_a_restart_without_refetching`, `hs_a_start_claim_waits_for_a_second_identity`, `hs_a_windowed_member_vouches_only_from_its_window`, `hs_a_windowed_member_never_stores_rows_below_its_window` (sync, live, push, unnamed senders), `hs_widening_the_window_fetches_the_rest`, `hs_a_window_absorbing_a_hole_keeps_its_mark`, `hs_peeked_rows_reach_dart_and_never_the_db`, `hs_an_unasked_peek_page_is_dropped`, `hs_a_cleared_floor_beats_the_window_and_the_peek`, `hs_restricted_pages_never_reach_a_non_qualifier` (extend `restricted_channel_history_and_files_never_reach_a_non_qualifier` with descending asks, peeks and a stranger socket).

**Unit tests:** `desc_page_walks_one_crowded_millisecond_by_its_cursor`, `desc_page_costs_the_same_at_any_depth`, `ask_key_hashes_the_effective_shape`, `preview_budget_cuts_a_desc_page_at_its_bottom`, `window_mark_feeds_channel_held_from`, `young_channel_gets_no_window_mark`, `from_row_bounds_unnamed_senders`, `history_fill` priority and pacing, archive `manifest_states_where_history_begins`; widget tests for the export notice, empty state and settings card.

**Tracks (dependencies only):**

| Track | Scope | Agent | Depends on |
|---|---|---|---|
| T0 | Baseline measurements | runner | none |
| T1 | Wire fields, descending responder, composite cursor, `from_row`, ask key, page wire budget; delete the ascending join path (0.15 clean break) | builder-secure | none (T0 for numbers) |
| T2 | Tail-first asker, `note_top_page`, `ChannelAsks` descending chains, start-claim check, `history_fill` | builder-secure | T1 |
| T3 | Local scroll-up paging (FFI + pane) | builder | none; remote half needs T2 |
| T4 | Window: setting FFI, marks, insert gate, prune, absorb and widen, retention fix | builder-secure | T1; widen fill needs T2 |
| T5 | Peek: asked-set, verify-only landing, event, Dart RAM cache | builder-secure | T1, T3, T4 |
| T6 | Archive honesty: manifest, dialog, viewers, empty state | builder | none for cleared/joined-later; window reason after T4 |
| T7 | Node read ladder | builder-secure | STORAGE_NODES phase 2b |
| T8 | Re-measure and fleet; wiki §65 and `rust_sync_handler` update | runner + lead | T2, T4, T5 |

**T8 results (Dec 5 2026).** Same rig as T0 (`t8_remeasure_history_sync`, block `// e15-t8`; Mac mini M4, debug harness, MockRelay, 100 authors, 17% link cards, 1% deleted). Raw lines in the T8 report.

| rows | ch | Welcome | newest 50 (from join) | TTFM (Welcome to newest 50) | all, harness | all, desktop pace | all, phone pace | relay bytes (T0) | pages |
|---|---|---|---|---|---|---|---|---|---|
| 1k | 1 | 1.6 s | 1.7 s (T0 1.2 s) | 0.10 s (T0 -0.4 s) | 2.7 s | 3.1 s | 5.5 s | 1.07 MB (1.29) | 6 |
| 1k | 10 | 1.5 s | 1.8 s (T0 0.8 s) | 0.30 s (T0 -0.3 s) | 2.1 s | 2.9 s | 6.9 s | 1.09 MB (1.96) | 10 |
| 10k | 1 | 1.0 s | 1.1 s (T0 5.7 s) | 0.10 s (T0 4.9 s) | 6.3 s | 10.4 s | 31 s | 8.98 MB (9.63) | 51 |
| 10k | 10 | 0.8 s | 1.4 s (T0 5.5 s) | 0.59 s (T0 4.4 s) | 6.8 s | 11.6 s | 36 s | 9.01 MB (10.81) | 60 |
| 100k | 1 | 2.2 s | 2.3 s (T0 51.3 s) | 0.10 s (T0 50.4 s) | 52.8 s | 93 s | 4.9 min | 88.4 MB (93.3) | 501 |
| 100k | 10 | 1.8 s | 2.1 s (T0 49.2 s) | 0.31 s (T0 47.8 s) | 53.2 s | 94 s | 5.0 min | 88.4 MB (89.2) | 510 |

"Desktop pace" and "phone pace" add what the product's fill gap adds per page (100 ms and 500 ms against the harness's 20 ms). Acceptance met: TTFM is flat across 1k/10k/100k, and the whole history crosses once (bytes 1-17% below T0, never above). Two costs: at 1k rows the newest rows land about 0.5-1 s LATER than in T0, which carried a small history whole over Olm before the Welcome while a tail now waits for it; and the joiner's database is 7-17% larger for the same rows (12.9 MB against 12.0 at 10k, 130 MB against 111 at 100k; not traced, likely index pages filled out of order by descending landing).

Responder ms per page (median of 5, any depth): newest-first tail (100 rows) 2.7-2.8, a 200-row fill page at the middle or the bottom 5.4-5.5, at 1k, 10k and 100k rows; an ascending page at the bottom of 100k rows still costs 19.0 (T0 19.4), the top 6.0.

Prune to "1 week" of 60 days of history (debug). On a database a device has started once (`auto_vacuum = INCREMENTAL`, build VM, which seeds about 3x slower than the Mac): 10,000 rows, 8,785 pruned, 11.7 MB to 2.3 MB in 0.34 s; 100,000 rows, 87,845 pruned, 111 MB to 14.7 MB in 10.7 s, most of it the one `incremental_vacuum` that hands every freed page back at the end. On a fresh store without it (Mac) the same prunes take 91 ms and 1.2 s and the file does not shrink. The idle hourly prune after it costs 0.3-4.5 ms. A phone was not timed: the fleet's posts are all from today, so "1 week" prunes nothing there (the fleet proves the setting, its confirm and that nothing held is lost). Follow-up: `finish_prune` frees every page in one statement, holding the write lock for seconds on a large prune; freeing in bounded steps, as the startup hygiene does (100 pages), would keep other writers from waiting on it.

Returns (catch-ups are still ascending; A2 not built). "Quiet" = 100 rows held, "busy" = 1,000 held, all inside the 30-minute lookback, so a return re-serves them:

| held | new | first page `total` | newest 50 | all | relay bytes | pages |
|---|---|---|---|---|---|---|
| 100 | 500 | 600 | 1.1 s | 1.6 s | 0.65 MB | 4 |
| 100 | 2,000 | 2,100 | 1.8 s | 2.1 s | 1.96 MB | 11 |
| 100 | 10,000 | 10,100 | 5.8 s | 5.8 s | 8.99 MB | 51 |
| 1,000 | 500 | 1,500 | 1.5 s (T0 1.7) | 1.5 s | 2.24 MB (2.34) | 8 |
| 1,000 | 2,000 | 3,000 | 2.3 s (T0 2.5) | 2.7 s | 3.55 MB (3.73) | 16 |
| 1,000 | 10,000 | 11,000 | 6.4 s (T0 6.1) | 6.8 s | 10.59 MB (11.15) | 56 |

**A2 recommendation: build it, with the threshold at 2,000 rows the asker does not already hold.** A return's newest rows still arrive last, about one page (200 rows) per round trip: 10,000 missed rows cost 5.8-6.4 s in the harness and about 50 relay round trips in the product, while a join shows its newest rows one round trip after the Welcome. Up to a `total` of about 2,000 (10 pages) the ascending catch-up shows the newest rows within about 2 s in the harness, so a tail gains little there and the device stays a whole holder. Count the threshold on `total` MINUS the rows the asker holds inside its own lookback (a local count), not on `total`: the busy runs show the lookback re-serving the asker's own recent rows (1,000 here, 1.6 MB at 10k new), and a channel above about 67 rows a minute would otherwise switch to a tail with nothing new. The cost Vitalik accepted in decision 4 stands: while the return's hole is open the device vouches only from the hole's top.

Fleet proof (Dec 5, test relay hollowsrv on relay 0.14.0, throwaway peers, T8b build): `t8_history_fleet` passed. A Windows owner seeded 10,000 posts; a Windows, an Android (emulator) and an iPhone (Simulator) joiner each had the server listed 0 to 3.6 s after asking, the newest post on screen as soon as the channel opened (under 10 ms after the open), and all 10,000 rows stored 7.1 s (Windows), 18.1 s (Android) and 16.2 s (iPhone) after it. The relay sent about 11, 9 and 18 MB during the three joins (hollowsrv tx_bytes, split by the join order, so approximate). The phones then narrowed to 1 week and kept all 10,000 rows, every post being from that day. `t8_peek_fixture` passed every step of the T5 fixture's README on Windows: the divider with the 160 posts peeked from the holder, "No older messages." at the top, back down past the slide, the old pin peeked by id and opened in the channel, the export notice, and "none of them is online" once the holder went away, while the database held only that day's posts. The drive found one bug, fixed in T8b: after narrowing the window, a channel already loaded kept showing the pruned posts from memory (also after reopening it) and never reached its peek; the keep step now names the channels it pruned (`ChannelHistoryPruned`) and Dart drops those rows. One pacing finding, not changed here: a server's posts sent before the node's first room-size tick (30 s) are priced as the biggest server's, so 10,000 posted in a burst held the owner's later frames, join answers included, for minutes; the scenario waits 35 s after creating the server. 100k rows stay a harness number: seeding them through a test relay on one small VM is not worth its load.

**A2 results (Dec 5 2026, track e15-a2, built as §3.4 says).** Same T8 rig, run on the PC (debug harness, MockRelay) for both columns: "before" = the same tree with the turn disabled and the page release in one statement. The return clock starts when the member resumes, so about 1 s of every row is the reconnect and the catch-up's first round trip.

| held | new | turned | newest 50, before | newest 50, after | all, before | all, after | relay MB before / after | asks before / after (newest first) |
|---|---|---|---|---|---|---|---|---|
| 100 | 500 | no | 1.0 s | 1.2 s | 1.1 s | 1.6 s | 0.65 / 0.66 | 4 / 5 (0) |
| 100 | 2,000 | no | 1.8 s | 2.2 s | 2.1 s | 2.6 s | 1.96 / 1.96 | 11 / 11 (0) |
| 100 | 10,000 | yes | 5.9 s | 0.9 s | 6.1 s | 7.4 s | 8.99 / 9.17 | 51 / 52 (51) |
| 1,000 | 500 | no | 1.5 s | 1.5 s | 1.6 s | 1.5 s | 2.24 / 2.24 | 8 / 8 (0) |
| 1,000 | 2,000 | no | 2.5 s | 2.4 s | 2.6 s | 2.6 s | 3.94 / 3.55 | 16 / 16 (0) |
| 1,000 | 10,000 | yes | 6.4 s | 1.1 s | 6.4 s | 9.0 s | 10.87 / 10.42 | 57 / 57 (56) |

At 10,000 missed rows the newest rows land with the first descending page, about one round trip after the catch-up's first page, instead of last; the whole stretch takes 1.3-2.6 s longer, as the fill is paced (20 ms between pages in the harness, 100 ms on a desktop, 500 ms on a phone) and the hole's floor sits at our newest row's lookback, so the rows held inside it come again (the same rows the ascending lookback served again). Below 2,000 rows we do not hold nothing changes (differences are run-to-run noise), and the busy channel's 3,000-row first page stays ascending. Page release in bounded steps (T8 follow-up): the "1 week" prune of 100,000 rows took 4.8 s with one release statement and 5.8 s in steps (10,000 rows: 0.18 s and 1.3 s, mostly the 110 ms pauses); a write from another connection now lands between steps instead of waiting for the whole release (`e15_release_steps_tests`).

**A2 fix round (Dec 5, review R-A2-1).** The floor moved from our newest watermark to the first page's end. Re-run on the OVH VM (debug harness, loaded by other jobs, so absolute times sit above the PC's): "before" = this tree with the floor put back to the newest watermark, `HOLLOW_T8_RETURN_FRESH=0,1` adding each return with one fresh row of R's own whose lookback lies above the whole missed stretch.

| held | new | fresh row | newest 50, before | newest 50, after | all, before | all, after | landed before / after |
|---|---|---|---|---|---|---|---|
| 100 | 10,000 | no | 1.0 s | 0.9 s | 6.8 s | 6.5 s | all / all |
| 1,000 | 10,000 | no | 3.7 s | 4.1 s | 14.6 s | 10.3 s | all / all |
| 100 | 10,000 | yes | never | 1.0 s | never | 6.8 s | 101 / all |
| 1,000 | 10,000 | yes | never | 3.4 s | never | 11.9 s | 1 / all |

With one fresh row the build under review took the first page and then nothing of the missed stretch (the 90 s wait ran out); the fix takes all of it, newest first. Without one the newest rows still land with the first descending page (quiet channel about one round trip after the first page, as on the PC; the busy channel's 3-4 s is the loaded VM, before and after alike). Below 2,000 missed rows nothing turns in either build. Raw lines in the track's `.team/fix/bench/`.

The fleet proof above ran the T8b build, before A2: a return taken newest first is proven in the harness only (`a2_*`, `e15_a2_tests`, `e15_release_steps_tests`).

## 10. Decisions for Vitalik

All decided by Vitalik, Nov 19-20 2026:

1. **One window per device**, chosen by the user on each device (a week on desktop, a day on the phone); default **All** on every device. The window is what a device KEEPS, never what it pulls first: pulling is always newest-first, and an All device fills the rest in the background.
2. **Pinned posts below the window: on demand.** Pins are CRDT state, so the pins panel knows the ids; opening it peeks a small descending page at each pinned post's timestamp from any member holding it (same ask, gates and RAM cache as scroll-up, §4). No exempt rows, no new wire. Amended Nov 23 (T5b): a pin carries no timestamp, so the ask names the pinned ids instead (one optional `mids` field on the channel sync ask, Vitalik's choice); a pinned post shows only as its pinner vouches for it.
3. **Peeked rows: shown from RAM, no file downloads in v1.**
4. **A2 tail-first for returning members: yes**, threshold set from the T0 data.
5. **Fix server `retention_messages` through window marks** (T4), never delete the arm.
6. The ascending join path is deleted in 0.15, as part of its clean break.

## 11. Proposed copy (goes through Sepia before shipping; no em dashes)

**Settings card.** Title "Message history". Row "Keep server messages on this device". Options: Last week, Last month, Last 3 months, Last year, All. Help: "Every member keeps the full history of their servers, so your Archive is complete and you can show what was said. Keeping less saves space on this device. Other members still have the older messages, and you can scroll back to read them while one of them is online."

**Narrow confirm.** Title "Keep only the last month?" Body: "Server messages older than a month will be removed from this device, with their downloaded files. Other members keep theirs. Archives you export from this device will start a month back, so export any you want complete first." Button "Keep last month".

**Empty states and dividers.** Window empty state: "This device keeps the last month. Scroll up to load older messages from other members." Peek divider: "Messages above this line aren't saved on this device." Nobody online: "Older messages are on other devices, and none of them is online right now."

**Archive.** Export notice: "This device keeps server messages from 19 October 2026 on, so this archive starts there." Variants: "is still downloading older messages" and "older messages were cleared from this device". Viewer banner: "Exported from a device holding messages from 19 October 2026 on. Earlier messages are not in this archive."
