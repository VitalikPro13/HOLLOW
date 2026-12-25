# ChannelChatPane -- Server Channel Chat View

Primary chat view for server text channels. Located at `lib/src/ui/chat/channel_chat_pane.dart` (~3100 lines). Handles message display, input, file attachments, voice messages, @mention autocomplete, in-channel search, pinned messages, link previews, reply threading, reactions, permission-gated posting, sync/connection status, vault file downloads, and unread tracking.

**Decomposed structure (2026-07-14 Sonar refactor, behavior unchanged):** `build()` is a slim skeleton; each Column section is a private builder on the State: `_buildHeader` (+ `_buildPinnedHeaderButton`/`_buildSearchToggleButton`/`_buildSplitToggleButton`), `_buildSearchBar` (+ `_buildSearchResultTile`/`_jumpToSearchResult`), `_buildMessageArea` → `_buildMessageListLayer` → `_buildMessageList` → per-row `_buildMessageRow` → `_buildBubble`, `_buildUnreadPillOverlay`, `_buildTypingBar`, `_buildReplyPreviewBar`, `_buildStagedFilePreview`, `_buildInputBar` → `_buildComposerRow` (+ `_buildSlowModePill`). The four `ref.listen` blocks live in `_registerBuildListeners()` — invoked from `build()` every frame (Riverpod requires build-time registration) — with bodies in `_onMessageListGrowth`/`_onWindowFocusChanged`/`_onSearchOpenChanged`. Row action callbacks are nullable factory methods (`_editStartFor`, `_deleteFor`, `_replyFor`, `_pinFor`, `_downloadFor`, `_copyFor`, `_copyImageFor`, `_infoFor`) — null hides the affordance; gate order preserved (`_pinFor` short-circuits on conference/messageId BEFORE the `myPermissionsProvider` watch). Shared small helpers: `_toggleReaction` (wrapper onReaction + bubble onToggleReaction), `_messagePreviewText`, `_hhmm`. `chat_pane.dart` and `mobile_chat_route.dart` were decomposed with this same shape (both done 2026-07-15).

**Shared-module adoption (2026-07-15, wiki ui_chat_pane_shared):** the twin pieces now come from `chat_pane_shared.dart` — `_buildMessageList` calls `reversedChatList()`, `_buildMessageRow` returns through `dateSeparatedChatRow()`, `_buildReplyPreviewBar`/`_buildStagedFilePreview` are thin wrappers over `ChatReplyPreviewBar`/`StagedAttachmentStrip` (with `_cancelReply` and the strip's remove/reorder callbacks), the staged link block is `StagedLinkArea` (+ `_dismissStagedHollowLink`/`_dismissStagedPreview`), `_buildInputBar` uses `chatInputBarShell`, `_buildComposerRow` uses `chatComposerField` + `composerEmojiButton`, the unread pill is the shared `UnreadJumpPill`, and `_gifAwareImage` became the shared `gifAwareImage()`. Keep the wrapper-vs-inline call-shape asymmetry vs chat_pane.dart (CPD divergence).

## Widget Class Hierarchy

- `ChannelChatPane` -- `ConsumerStatefulWidget`, the top-level widget. Constructor params: `serverId`, `channelId`, `channelName`, `splitPaneIndex` (nullable int for split view: null=not split, 0=left, 1=right).
- `_ChannelChatPaneState` -- main state class (slim `build()` + per-section `_build*` methods, see Decomposed structure above).
- `_ChannelConnectionStatus` -- `ConsumerWidget`, inline connection/encryption status in the header bar.
- `_SyncIndicator` -- `ConsumerStatefulWidget`, sync progress display (Syncing/Synced/Failed/Retrying).
- `_SpinningRefreshIcon` -- `StatefulWidget`, continuously rotating `LucideIcons.refreshCw` for sync-in-progress.
- `_VaultHealthIndicator` -- `ConsumerWidget`, vault upload/download activity icon (only for 6+ member servers).
- `_UnreadPill` -- `StatelessWidget`, floating "N new messages" pill at bottom when scrolled up.
- `_MentionCandidate` -- data class holding `peerId`, `displayName` (shown), `sentName` (written, `publicNameForPeer`), `subtitle` for autocomplete entries.

## How ChannelChatPane Differs from ChatPane (DM)

ChatPane (`lib/src/ui/chat/chat_pane.dart`) handles 1:1 DMs with Olm encryption. ChannelChatPane handles server channels with MLS group encryption. Key differences:

- **Server context**: ChannelChatPane takes `serverId` + `channelId` + `channelName`; ChatPane takes `peerId` + `peerDisplayName`.
- **Provider**: ChannelChatPane uses `channelChatProvider` (keyed by `serverId:channelId`); ChatPane uses `chatProvider` (keyed by peer ID).
- **Nicknames**: ChannelChatPane resolves display names via `serverNicknamesProvider(serverId)` + `serverDisplayNameFor()` which prefers server nicknames over profile display names. ChatPane uses `displayNameFor()` directly.
- **@mention autocomplete**: Only in ChannelChatPane. Scans server members, supports `@everyone`, shows overlay with avatars and names.
- **@mention highlighting**: ChannelChatPane passes Rust's verdict (`postMentionsProvider`) as `isMentioned` to `ChannelMessageBubble` for highlight styling. The phone's chat route does the same for its channel rows; ChatPane (DMs) has no mention highlighting.
- **Permission gating**: ChannelChatPane checks `canPostInChannelProvider` and `myPermissionsProvider` to hide input or show "no permission" message. ChatPane has no permission checks.
- **Pinned messages**: ChannelChatPane has a pin icon in the header showing count, opening a pinned messages dialog. ChatPane has no pins.
- **In-channel search**: ChannelChatPane has a search bar (Ctrl+K toggle) that queries `storage_api.searchChannelMessages()`, or for a meeting (never stored) `searchLoadedChannelMessages` over the messages in memory. ChatPane has its own DM search (`searchDmMessages`).
- **Sync status**: ChannelChatPane shows `_ChannelConnectionStatus` + `_SyncIndicator` + `_VaultHealthIndicator` in the header. ChatPane shows simpler connection status.
- **Split view**: ChannelChatPane supports `splitPaneIndex` for dock-mode split view; ChatPane does not.
- **Message bubble**: Uses `ChannelMessageBubble` (server-oriented, with mention highlight) vs `MessageBubble` (DM-oriented).
- **Member panel toggle**: ChannelChatPane header has users icon toggling `memberPanelProvider`. ChatPane has no member panel.

## State Variables in _ChannelChatPaneState

- `_controller` -- `TextEditingController` for the message input field.
- `_itemScrollController` -- `ItemScrollController` for `ScrollablePositionedList` programmatic scrolling.
- `_itemPositionsListener` -- `ItemPositionsListener` tracking which items are visible.
- `_scrollOffsetController` -- `ScrollOffsetController` for animated scroll offset changes.
- `_focusNode` -- `FocusNode` for the input text field.
- `_historyLoaded` -- bool, true after initial DB history load completes.
- `_loadingHistory` -- bool, prevents concurrent history loads.
- `_isPicking` -- bool, prevents concurrent file picker dialogs.
- `_editingMessageId` -- nullable String, ID of message currently being edited inline.
- `_replyToMessageId` -- nullable String, ID of message being replied to.
- `_replyToText` -- nullable String, preview text of the reply target.
- `_replyToSenderName` -- nullable String, display name of reply target sender.
- `_replyToImagePath` -- nullable String, image disk path for reply preview thumbnail.
- `_lastTypingSent` -- nullable DateTime, throttles typing indicators to 3-second intervals.
- `_highlightIndex` -- nullable int, index of message currently highlighted (search jump or reply tap).
- `_searchController` -- `TextEditingController` for the search bar input.
- `_searchResults` -- `List<dynamic>`, results from `searchChannelMessages()`.
- `_searchFocusNode` -- `FocusNode` for the search bar.
- `_showScrollPill` -- bool, true when user is scrolled away from bottom.
- `_staged` -- `List<StagedAttachment>`, files picked/dropped/pasted but not yet sent (cap `kMaxAlbumItems` = 10; two or more send as one album).
- `_albums` -- `AlbumCollapse<ChannelChatMessage>`, album grouping of the list last displayed (`_displayMessages` rebuilds it via `collapseChannelAlbums(visible, identityOf: deviceLinkProvider.identityOf)`, AFTER the blocked-sender filter), read by the row builders.
- `_isRecordingVoice` -- bool, true while voice message recording is active (swaps input row for `VoiceRecorderBar`).
- `_stagedPreviewUrl` -- nullable String, URL detected in input for link preview.
- `_stagedPreview` -- nullable `network_api.LinkPreviewRef`, fetched OG metadata for staged URL.
- `_stagedPreviewLoading` -- bool, true while link preview is being fetched.
- `_stagedHollowLink` -- nullable `HollowLink`, parsed `hollow://` protocol link from input.
- `_urlDebounce` -- nullable `Timer`, 600ms debounce for URL detection in input text.
- `_urlRegex` -- static `RegExp` matching `https?://` and `hollow://` URLs.
- `_mentionOverlay` -- nullable `OverlayEntry`, the @mention autocomplete popup.
- `_mentionLayerLink` -- `LayerLink` connecting the text field to the overlay position.
- `_mentionCandidates` -- `List<_MentionCandidate>`, filtered member list for current @mention query.
- `_mentionSelectedIndex` -- int, currently highlighted candidate in the overlay.
- `_mentionAtPosition` -- int, cursor position of the `@` character triggering autocomplete.
- `_stateKey` -- computed getter returning `'$serverId:$channelId'` used as map key for providers.

## Lifecycle: initState, dispose, didUpdateWidget

**initState**: (1) Posts a frame callback to close the search bar (`chatSearchOpenProvider = false`) on entering a new channel. (2) Calls `_loadHistory()` to load messages from SQLCipher DB. (3) Registers `_onScrollPositionChanged` listener on `_itemPositionsListener`.

**dispose**: (1) Dismisses @mention overlay. (2) Cancels URL debounce timer. (3) Removes scroll position listener. (4) Disposes all controllers and focus nodes.

Note: Riverpod `ref` usage is forbidden in `dispose()`, which is why search bar close is done in `initState` via post-frame callback.

## History Loading and Cache Invalidation

`_loadHistory()`: Guarded by `_loadingHistory` and `_historyLoaded` flags. Always loads from DB on first open because the in-memory cache may contain only late-arriving network messages. Calls `channelChatProvider.notifier.loadHistory(serverId, channelId)` which merges DB results with in-memory messages. Then loads pinned messages via `pinnedProvider.notifier.loadPins()`. After load, jumps scroll to bottom and marks channel as read via `unreadProvider.notifier.markChannelSeen()`.

**Scroll-up paging (0.15 T3, `ui/chat/channel_paging.dart`, shared with the phone route)**: `ChannelPager` reads older rows from this device when the top 30 display rows come into view (`loadOlder`), newer ones near the bottom of a `detached` window (`loadNewer`), and once scrolling stops (`ScrollEndNotification` + 250 ms, never mid-fling) trims memory to 1,000 rows around the viewport. Rows put on top only add higher reversed indices, so nothing moves; a trim or a forward page shifts the indices, so the pager puts the lowest visible row back at its leading edge with `jumpTo` in the same event-loop turn, before a frame. A page the display hides (a blocked sender's run, an album) is followed by a post-frame re-check, bounded by `hardCap` and `olderDone`; the idle trim counts SHOWN rows (`trimRange`), so a run longer than the soft cap never sends it round again. A first page the display hides entirely (no list, no positions) is walked by `revealPastHidden` before the pane says it loaded, and again when a block lands. A list change under a reader (a sync fill or a delete below the screen) puts the top row on screen back with `holdPlace`. Those jumps run before the rebuild, so the vendored list's `jumpTo` must not clamp to the old item count (patched, `ui_chat_dm`). The freeze (`_frozenLen`) re-anchors on every list change through `frozenLenAfter` (it keeps ending at the same newest shown row, so a prepend never cuts the newest rows off). While `detached`, `_isNearBottom` is false (the pill stays), nothing freezes, and every jump to the newest goes through `resetToNewest`, landing on `resetSeq`. Conference chat has no pager (RAM-only).

**Pruned rows leave memory (0.15 T8b)**: `ChannelHistoryPruned` (the history window or a server's retention deleted rows) calls `ChannelChatNotifier.dropPruned` per channel. A channel no pane shows loses its cached list and reads the database when next shown. A shown one keeps the reader where they are: a `whole` span drops from memory at once; a span the prune left rows in (`whole` false) is checked by id against the database and only the rows gone leave; only a list left empty starts again at the newest. A prune reaching at or below the oldest saved row in memory lets the channel's peek go (`ChannelPeekNotifier.savedTopPruned`; it is asked again below the rows kept, an ask in flight lands nowhere), or detaches it when the reader is among the peeked rows, so scrolling down fills the stretch: never a peek joined across the pruned rows. A read begun before a prune of its channel (`loadHistory`, `loadOlder`/`loadNewer`, `jumpTo`/`jumpToOldest`, the range merge, `reloadReactions`) reads again when it lands (`_prunedSince`), so a pre-commit snapshot never puts pruned rows back, however late the event comes. Without it `loadHistory` carried the pruned rows back in as "in-memory rows not yet in the snapshot", so even reopening the channel showed them. Desktop and phone share it.

**Cache-cleared reload**: In `build()`, if `messages.isEmpty && _historyLoaded && !_loadingHistory`, the state resets `_historyLoaded = false` and schedules `_loadHistory()` in a post-frame callback. This handles the case where sync cleared the server cache (`clearServerCache`) while the channel was not being viewed.

## Scroll Management

Reversed-list model (2026-07-03 overhaul — see the "Reversed message list" section at the bottom and ui_chat_dm.md for the full mechanics): `reverse: true`, newest message = builder index 0 pinned to the bottom, no sentinel row.

- `_isNearBottom` -- getter: any visible position has `index <= 0` (length-independent, burst-immune). Used for the unread pill and freeze transitions.
- `_frozenLen` -- non-null while the user is scrolled up; `_displayMessages()` caps the display list there so arrivals never shift the reading position.
- `_jumpToBottom()` / `_scrollToBottom()` -- release the freeze + post-frame instant `jumpTo(index: 0, alignment: 0)`. NEVER animated.
- `_scrollToMessage(index)` -- takes a CHRONOLOGICAL index, converts to reversed at the boundary, animated `scrollTo` (300ms, `HollowCurves.enter`, alignment 0.6 = measured from the bottom edge; a `jumpTo` to the same spot under Reduce motion), highlights for 1500ms.
- `_onScrollPositionChanged()` -- updates `_showScrollPill`, sets `chatAtBottomProvider`; edge-triggered: on bottom re-entry releases the freeze + marks seen, on leaving the bottom freezes at the current raw length. Debounce-calls `_requestViewportFiles()`.

**New-message growth** (`_onMessageListGrowth`, registered via `_registerBuildListeners()`): raw-list growth while at bottom → instant `_jumpToBottom()`; while scrolled up (or already frozen) → freeze at the pre-growth length so the pill takes over.

**Focus-return mark-seen (2026-07-10)**: `_onWindowFocusChanged` (windowFocusedProvider listener) — on the unfocused→focused edge, if at bottom and not frozen, `markChannelSeen` with the newest message. Same ghost-unread fix as ChatPane (see ui_chat_dm.md §Focus-return mark-seen).

## Channel Header Bar

48px height, surface background, bottom border. Contains left-to-right:

1. **Hash icon** -- `LucideIcons.hash`, 20px, textSecondary color.
2. **Channel name** -- `widget.channelName` in `HollowTypography.subheading`, bold.
3. **NSFW badge** -- `_NsfwBadge` (small red "NSFW" pill), only when `serverIsNsfwProvider(serverId)` is true.
4. **Connection status** -- `_ChannelConnectionStatus` widget (see below). Hidden when the header is under 280px wide.
5. **Spacer**.
5. **Pinned messages button** -- only shown when `pinnedIds.isNotEmpty`. Shows pin icon + count. Tooltip shows count. Taps open `_showPinnedMessages()`, which calls the shared `showPinnedMessages` (below).
6. **Search button** -- toggles `chatSearchOpenProvider`. Icon tints accent when search is open.
7. **Split view toggle** -- only shown in dock layout mode (`layoutModeProvider`) AND when the header is at least 200px wide (and never in a conference). Shows columns icon. When split is active, closes this pane; when not split, opens split.
8. **Member panel toggle** (LAST, next to the panel it opens; hidden in a conference) -- `LucideIcons.users`, "Show members" / "Hide members", toggles `memberPanelProvider`.

**Rebuilt 2026-09-24 on the shared `ChatHeaderBar`** (see wiki ui_chat_pane_shared): the channel glyph (`hash`, `volume2` for a voice channel's chat via `ChannelChatPane(isVoice: true)`, `video` for a meeting) in `textTertiary`, the name in `subheading`, Ephemeral/NSFW as `HollowBadge`s, then `HollowIconButton`s 4 apart: pins (with a mono count, grey), search, split, members (last). A toggle that is on is a grey fill, never the accent. The status shows below 480 px of header no longer.

**Narrow-header shed order (2026-07-27).** `_buildHeader` wraps its `Row` in a `LayoutBuilder` and drops content as the chat narrows — status pill below 280px, split toggle below 200px. Opening the member panel in a small window (or at a high interface scale) can leave this header a couple hundred pixels, and the BUTTONS are the only way back out: an overflow that hid the members toggle would strand the panel open. Information goes first, controls go last.

## Connection and Sync Status Display

`_ChannelConnectionStatus`: Watches `onlineIdentitiesProvider` (NOT raw `peersProvider`), `serverMembersProvider(serverId)`, `identityProvider`, `relayDomainProvider`, and `overallConnectionProvider`. Stage order (`stageFor`), first match wins:

1. **we** are not connected to the relay -> `ConnectionStage.offline`
2. any other member's MASTER identity is online -> `ConnectionStage.encrypted` (MLS group = always encrypted)
3. custom (non-default) relay -> `ConnectionStage.customNetwork`
4. otherwise -> `ConnectionStage.alone`

**Status by exception (2026-09-24):** an ENCRYPTED room shows no `ConnectionProgress` at all, only sync or vault work in progress; offline, alone and custom network still render. The mobile `_MobileChannelStatus` hides the encrypted stage too. The `loading` branch of `membersAsync` reports `stageFor(false)` rather than a flat "Offline" — our own link is already known.

**"Offline" is about US, never about an empty room (2026-07-27, GitHub issue #23).** The header used to fall through to `offline` whenever nobody else was online, so a connected, synced user sitting in a voice channel read "Offline". `ConnectionStage.alone` ("Only you", `LucideIcons.users`) now covers that case and `offline` means the relay link is down. `ConnectionProgress` (`ui/components/connection_progress.dart`) carries a per-stage `HollowTooltip` plus an optional `tooltip:` override — the DM header passes one, because there the same stage describes the PERSON, not our relay. Pinned by `test/widget/connection_progress_test.dart`.

**Multi-device fix (2026-06-21):** members are MASTER-keyed (`ServerState.members`) but presence is DEVICE-keyed, so a raw `connectedPeers.containsKey(m.peerId)` NEVER matched a multi-device member → the header was stuck "Offline". Now uses `onlineIdentitiesProvider` (collapses device→master, also excludes invisible). Same fix applied to `onlineMembersProvider` in `server_provider.dart`.

Mobile has its own equivalent: `_MobileChannelStatus` in `mobile_chat_route.dart` (the mobile channel header gained Encrypted/Offline status + the NSFW badge `_MobileNsfwBadge` on the left, 2026-06-21). It carries the same four-stage order, including `alone`.

`_SyncIndicator`: Watches `serverSyncStatusProvider(serverId)` and `syncProgressProvider[serverId]`. While this channel's older history fills (`SyncProgress.older[channelId]`, unless failed or retrying) it shows that line instead: "Loading older messages, N so far" (N = rows the node took in during this fill; no count while 0) with `OlderHistoryMark` beside it, a `HollowProgressBar` at `HollowProgressBar.inlineWidth` for how far back in time the fill reached, or the spinner when the node knows no lowest point (`OlderHistoryLine` in `ui/chat/older_history_line.dart`, the same widget on the phone's `_buildSyncIndicator`; e15-fillbar). The bar paints `textSecondary` like the spinner it replaces, sits `sm` from its words, and tells a screen reader "How far back older messages have loaded" (time reached, never a share of rows). Numbers use tabular figures and are not grouped (nothing in the app groups digits yet). The label ellipsizes: `ChatHeaderBar` gives the status only what the title leaves after 120 px (`_kTitleKeeps`), and drops it under 96 px (`_kStatusLeast`), so a 480-800 px pane never overflows (`channel_scroll_up_paging_test` "desktop header at pane width"). Otherwise four states:
- **syncing** -- `HollowSpinner` + "Syncing N of M" (or "Syncing") in `textSecondary`.
- **synced** -- NOTHING (healthy is silent, 2026-09-24).
- **retrying** -- warning spinner + "Retrying sync".
- **failed** -- error dot + "Sync failed" + a ghost compact Retry that calls `network_api.requestChannelSync()` (throttled to 3s between taps).

`_VaultHealthIndicator`: Only renders for servers with 6+ members (erasure coding threshold). Watches `vaultStatusProvider[serverId]`. Only shows when there are active uploads or downloads (not complete/failed). Shows a grey `LucideIcons.database` icon with a tooltip describing the activity count.

## Pinned Messages (`chat/pinned_messages.dart`, 2026-09-25)

`showPinnedMessages(context, serverId:, channelId:, pinnedIds:, messages:, preview:, onJump:, touch:)` is the ONE pinned list: a `HollowDialog` "Pinned messages" (420, close X) on desktop, a sheet with `HollowSheetTitle('Pinned messages')` on a phone (`touch: true`, from `mobile_chat_route.dart`). `resolvePinnedMessages` keeps the pins loaded in memory, newest first; pins further back read as `pinnedMissingLine` ("1 more pinned message is further back in this channel."); none at all: "Nothing is pinned here". Each `PinnedMessageRow` shows the sender (device collapsed to master), the time, the `preview` text (an album reads as the whole album) and an image thumbnail; tapping the row closes the list and jumps to the message (`onJump`). Whoever may pin (`canPinIn`: MANAGE_CHANNELS, never in a conference) gets a grey Unpin on each row, on hover or keyboard focus on desktop, always on a phone: the row leaves at once (`pinnedProvider.applyUnpin`), comes back with a `friendlyError` toast on failure, and **unpinning the last pin closes the list** (the header button has already gone, so an empty list would be a dead end).

## In-Channel Search

Activated by tapping the search icon in the header bar or via Ctrl+K shortcut (handled in `hollow_shell.dart` which toggles `chatSearchOpenProvider`).

**Provider listening**: `_onSearchOpenChanged` (chatSearchOpenProvider listener via `_registerBuildListeners()`): when opened, focuses `_searchFocusNode` in post-frame callback. When closed, clears search controller and results.

**Search bar UI**: Conditionally rendered below the header when `chatSearchOpenProvider` is true. Contains a `HollowTextField` with search icon prefix, hint "Search in #channelName...", autofocus, dense mode. `onChanged` calls `_onSearch()`.

**`_onSearch(query)`**: If query is empty, clears results. Otherwise calls `storage_api.searchChannelMessages(serverId, channelId, query, limit: 20)`. Results stored in `_searchResults`. Each result rendered as a pressable row showing sender name (via `serverNicknamesProvider`), timestamp, and text snippet (max 2 lines). Tapping a result: finds the message index in the current message list, closes search, scrolls to that message via `_scrollToMessage(idx)`.

## @Mention Autocomplete System

Triggered by typing `@` preceded by a space, newline, or at position 0 in the input text.

**`_updateMentionAutocomplete(text)`**: Called from `_onTextChanged()`. `_mentionTriggerIndex()` scans backward from cursor for an `@` preceded by start/space/newline. `_mentionCandidatesFor(query)` reads `serverMembersProvider(serverId)`, `profileProvider`, `serverNicknamesProvider(serverId)` and per member (`_mentionCandidateFor`) checks if display name, server nickname, or profile name starts with the query (case-insensitive); adds `@everyone` candidate (inserted at index 0) with subtitle "Notify all members". Limits to first 6 candidates. Calls `_showMentionOverlay()`.

**`_showMentionOverlay()`**: Removes any existing overlay, creates new `OverlayEntry` with `_buildMentionOverlay()`, inserts into `Overlay.of(context)`.

**Overlay UI (`_buildMentionOverlay()`)**: Uses `CompositedTransformFollower` linked to `_mentionLayerLink` (target anchored to the text field). Positioned above the input (followerAnchor: bottomLeft, targetAnchor: topLeft, offset (0, -4)). Width 260px, max height 220px. Elevated background with border and shadow. Contains a `ListView.builder` with candidates. Each candidate row: `HollowPressable` with avatar (or `@` icon for `@everyone`), display name in bold, optional subtitle. Selected candidate has accent background tint.

**Keyboard navigation**: The `Focus` widget's `onKeyEvent` routes to `_handleComposerKey` → `_handleMentionOverlayKey` (returns null when the overlay is closed or the key isn't a mention key — falls through to the emote autocomplete then `handleChatInputKey`). While `_mentionOverlay != null`:
- ArrowDown: increments `_mentionSelectedIndex` (`_moveMentionSelection(1)`), rebuilds overlay.
- ArrowUp: decrements `_mentionSelectedIndex` (`_moveMentionSelection(-1)`), rebuilds overlay.
- Enter/Tab: accepts the selected candidate via `_acceptMention()`.
- Escape: dismisses overlay via `_dismissMentionOverlay()`.
- Other keys: fall through to `handleChatInputKey()`.

**`_acceptMention(candidate)`**: Replaces text from `_mentionAtPosition` to current cursor with `@sentName ` (with trailing space), never the local nickname the row may show. Updates `TextEditingValue` with correct selection offset. Dismisses overlay.

**`_dismissMentionOverlay()`**: Removes overlay entry, clears candidates list, resets selected index and at-position.

## Permission-Based Input Gating

Two permission checks gate what the user sees:

1. **Read permission**: `myPermissionsProvider(serverId)` bitwise AND with `Permission.readMessages`. If zero, the entire message list area is replaced with an `LucideIcons.eyeOff` icon and "You don't have permission to read messages in this channel" text.

2. **Post permission**: `canPostInChannelProvider((serverId, channelId))` combines `Permission.sendMessages` check with channel posting mode (`everyone`/`moderator`/`admin`) cross-referenced with the user's role priority. If false, the input bar is replaced with "You don't have permission to send messages in this channel" text.

These are UI-only restrictions. All members still receive all messages via the server-wide MLS group. Per-channel MLS subgroups (Option B) are needed for true enforcement.

3. **Relay refusal (0.14, 5e2c62ab):** while `serverRelayDeniedProvider(serverId)` is true (the relay operator's denylist refuses this server or `conf:` meeting; RAM only, a new launch asks again), `RelayDeniedNotice` (`chat/relay_denied_notice.dart`) replaces the composer: "This server is not available on this relay because it broke the relay's Terms of use." (meeting variant), the relay, "Your messages and files stay on this device.", then Try again (`retryRelayDenials`, busy for a moment; the notice goes when the relay carries the server again), Terms of use, Clear messages and Leave server; actions go under the words when narrow, and the notice scrolls past a share of the screen's height. On a relay Hollow does not run, the Terms open under `ForeignRelayTermsNotice` (the relay's domain in mono, then that its operator sets its own rules). History, search and files stay readable; members show offline; the voice room says "Voice is off while this relay refuses the server." Copy lives in `relay_denial_provider.dart`. Nothing is deleted.
4. **Device-proof recovery (0.14, dcce6b29):** `ServerRecoveryNotices` (`chat/server_recovery_notices.dart`) sits unconditionally under the header (desktop and phone) and shows a strip for a server whose owner is restoring it, for a member removed meanwhile (a cautionary Leave that goes full width when the strip stacks; its composer is replaced by the reason, the way a mute closes it), and for the owner while members' lost devices wait for review (opens Server settings > Lost devices). Owners are counted by member id, never by display name; members read as server nickname, then our name for them. State from `serverRecoveryProvider` / `refoldReviewsProvider` (`device_proof_provider.dart`), refreshed on `ServerUpdated`; a failed read shows no strip. Copy in `core/device_proof_copy.dart`.

## Message List Rendering

Wrapped in `ChatDropZone` (for drag-and-drop file attach). Main structure is a `Column` of: header, optional search bar, message list (Expanded), then ONE `TypingIndicatorHost` whose child is a `Column` of reply preview, staged attachments strip, staged link preview and input bar.

**Empty state** (`_ChannelConversationStart` in `chat_pane_shared.dart`, 0.14): a `HollowEmptyState` "Welcome to #channelName" whose line claims where the channel starts only once both reads answer: `channelHistoryClearedProvider` true = "Older messages were cleared from this device." (f0805308, `channel_history_cleared`), else `channelHistoryBeginsLaterProvider` true = "Older messages aren't on this device yet." (e45c0bec, AR-39, `channel_history_begins_later`: other members hold more), else "This is the beginning of the channel."; an unread or failed read shows no line. If not loaded yet, shows nothing.

**Message list**: `SelectionArea` wrapping `ScrollablePositionedList.builder`. Context menu disabled (returns `SizedBox.shrink()`). Scrollbars disabled. Initial scroll index is `messages.length` with alignment 1.0 (pinned to bottom).

Each message item: checks `shouldGroup()` for grouping consecutive messages from same sender within time window. If not grouped, `showHeader = true`. Wraps each message in a `MessageHoverWrapper` which provides the action bar (edit, delete, reply, react, pin, download, copy, copy image, info).

**Multi-device device→master collapse:** every per-sender DISPLAY site in the pane resolves the sender device→master via `ref.watch(deviceLinkProvider)` / `links.identityOf(senderId)` (cold/single-device → no-op) so a multi-device sender shows as one person, not a raw device id: the grouping key (`curSender = links.identityOf(msg.senderId)`), the reply-preview author (`replySender`), the pinned-messages dialog name, the search-results name, and the `onInfo` message-proof `senderPeerId`. The proof MUST use the master because the signature is computed over the master-id payload (`hollow-msg2:ch:…:{master}:…`); a device id reads as "unverified". The one site deliberately left RAW is the file-request peer (`startManualAttachmentDownload`, from the file row's own sender) — the Rust `handle_request_file` resolves master→one online device internally, so it needs the master (or any id that resolves to it), not a render-collapsed value. This mirrors `ChannelMessageBubble`'s own collapse and the member panel. The mobile twin (`mobile_chat_route.dart`) collapses the same set of sites.

**`MessageHoverWrapper` callbacks**:
- `onEditStart`: only for own messages without file attachment. Captures the item's current `itemLeadingEdge` from `_itemPositionsListener`, sets `_editingMessageId`, then in a post-frame callback uses `_itemScrollController.jumpTo()` at the same alignment to preserve scroll position (prevents the edit view's height change from shifting the message behind the input bar).
- `onEditSubmit(newText)`: clears `_editingMessageId`, calls `channelChatProvider.notifier.editMessage()`.
- `onEditCancel`: clears `_editingMessageId`.
- `onDelete`: only for own messages. Calls `channelChatProvider.notifier.deleteMessage()`; an album row asks `confirmDeleteAlbum` first and deletes every item.
- Album rows (`_albums.itemsFor(msg.messageId) != null`) pass null for `onDownload`, `fileAttachment` and `onCopyImage` (they would act on the first item only); the bubble gets `album: channelAlbumItems(...)`. Reply and jump targets plus the unread marker map album items to the anchor row (`_albums.anchorIdByItemId`, `_albumRowId`), and a reply preview reads the exact item.
- `onReply`: sets `_replyToMessageId`, `_replyToText`, `_replyToSenderName`, `_replyToImagePath`. Focuses input.
- `onReaction(emoji)`: toggles reaction. Checks if user already reacted via `msg.reactions[emoji]?.contains(localPeerId)`. Calls `addReaction()` or `removeReaction()` on notifier.
- `onPin`: only if user has `Permission.manageChannels`. Toggles pin via `crdt_api.pinMessage()` / `crdt_api.unpinMessage()`.
- `onDownload`: complex logic depending on file state (see File Download section).
- `onCopy`: copies message text to clipboard via `Clipboard.setData()`.
- `onCopyImage`: calls `copyImageToClipboard()` for image attachments.
- `onInfo`: opens `showMessageProofDialog()` with sender info, signature, public key, timestamp.

**Message bubble**: Renders `ChannelMessageBubble` with `msg`, `serverId`, `showHeader`, reply info, highlight state, mention highlight, `onReplyTap` (scrolls to reply target), `onToggleReaction`.

**Date separators**: `shouldShowDateSeparator()` compares message date with previous message date. Inserts `DateSeparator` widget above the message when dates differ.

**Message grouping spacing**: Grouped messages (no header) have no extra top padding. Ungrouped messages (with header) get `top: HollowSpacing.sm + 2` padding.

## Mention Highlighting in Messages

`postMentionsProvider(serverId)` (`post_mentions_provider.dart`) holds Rust's verdict per post, judged by the rule the notifications follow (`posts_mention_me`, wiki `push_notifications`), and `isMentioned` hands it to `ChannelMessageBubble`, which applies a highlight background. The pane and the phone's `_buildChannelMessages` call `judge(messages)` on every list build; it asks Rust in one batch and only about posts not asked about yet, so a rebuild makes no store call. The key is the post's text and what it answers, so an edit is judged again. A changed nickname or profile name judges everything again, the old marks staying up until the answer. Our own posts are never highlighted, a reply to one of ours is. A post shows for a frame or two before its highlight. The coloured "@name" tag INSIDE the text is drawn by Dart (`mention_names.dart`, wiki `ui_message_bubbles`), by the same rule but for every member's name, not only ours.

## Typing Indicator

Watches `typingProvider[stateKey]` which returns a `Set<String>` of peer IDs currently typing. `_typingNames` collapses/self-filters them via the shared `typingMastersFor()` (chat_pane_shared.dart, the Step 9C/C1 robust self-filter, also used by the phone's chat route), maps each master to a display name via `serverNicknamesProvider` + `serverDisplayNameFor()`, and hands the list to `TypingIndicatorHost`, which floats the compact label on the seam above the composer cluster and reserves no space (see wiki ui_chat_pane_shared).

## Reply Preview Bar

Shown when `_replyToMessageId != null`. Left accent border (3px) + surface background. Contains: reply icon, "Replying to {senderName}" in accent color, reply text preview (1 line, ellipsis), optional image thumbnail (32x32, supports GIF via `GifFileImage`), close button (X icon).

## Staged Attachments

Shown when `_staged` is non-empty: the shared `StagedAttachmentStrip` (`staged_attachments.dart`), one row for a single file, a reorderable thumbnail strip for an album (remove by index, reorder via `reorderStaged`).

## Link Preview (Phase 6.75)

Two types of staged preview shown above the input bar:

1. **Hollow link**: `StagedHollowLinkCard` shown when `_stagedHollowLink != null`. For `hollow://` protocol links.
2. **Web link**: `StagedLinkPreviewCard` shown when `_stagedPreviewUrl != null` (and no hollow link). Shows fetched OG metadata or loading state.

**URL detection (`_detectUrl()`)**: Called after 600ms debounce from `_onTextChanged()`. Uses `_urlRegex` to find first URL in input. If URL matches `hollow://`, parses via `extractHollowLinks()` and stages as `_stagedHollowLink`. Otherwise, sets `_stagedPreviewLoading = true` and calls `_fetchPreview(url)`.

**`_fetchPreview(url)`**: Calls `network_api.fetchLinkPreview(url: url)`. On success, stores `_stagedPreview`. On failure, clears all staged preview state. Checks `mounted` and that `_stagedPreviewUrl` hasn't changed (stale-response guard).

## Unread Pill

The shared `UnreadJumpFade(count: _showScrollPill ? unreadCount : 0)` (always mounted, bottom-centre) fades the `UnreadJumpPill` in when there are unread messages and the user has scrolled away from the bottom, and out again. Tapping scrolls to bottom and marks the channel as read.

The unread count comes from `unreadProvider.channelUnreadCounts['serverId:channelId']`.

## Input Bar

Hidden entirely when `canPostInChannelProvider` returns false (replaced with "no permission" message).

When visible, surface background with top border (border suppressed when reply/staged file/link preview is showing above). Contains a `Row`:

1. **File attachment button** -- paperclip icon. Taps `_pickAndStageFile()` which opens `FilePicker.platform.pickFiles()`.
2. **Voice record button** -- mic icon. Disabled (dimmed) when a file is staged. Taps set `_isRecordingVoice = true`, which replaces the entire input row with `VoiceRecorderBar`.
3. **Text input** -- `CompositedTransformTarget` (for @mention overlay positioning) wrapping `Focus` (for keyboard interception) wrapping `HollowTextField`. Hint: "Message #channelName". Autofocus, max 5 lines, min 1 line, max 4000 characters, no counter. Border radius `hollow.radiusLg`. `onChanged` calls `_onTextChanged()`.
4. **Send button** -- accent background, send icon. Taps `_handleSend()`.

**Voice recording mode**: When `_isRecordingVoice` is true, the row is replaced with `VoiceRecorderBar(onFinished: _stageVoiceMessage, onCancelled: ...)`. The cancel callback sets `_isRecordingVoice = false`.

## Keyboard Input Handling

The `Focus` widget wrapping the text field has an `onKeyEvent` handler with two phases:

1. **@mention overlay active**: Intercepts ArrowDown/ArrowUp/Enter/Tab/Escape for mention navigation (see @Mention section). Otherwise a bare Up in an empty composer edits the newest own message (`onEditLast`, wiki `ui_chat_dm` ChatInputShortcuts).
2. **Default**: Falls through to `handleChatInputKey()` (from `chat_input_shortcuts.dart`) which handles Enter-to-send, Shift+Enter for newline, and Ctrl+V image paste (calls `_stageClipboardImage`).

## Sending Messages

**`_handleSend()`**: (1) Dismisses @mention overlay. (2) If `_staged` is non-empty, clears the staged link preview, takes and clears `_staged`, calls `_sendFiles(items)` and returns. (3) Trims text; if empty, returns. (4) Clears controller, resets typing state, requests focus. (5) Captures reply ID and staged preview. (6) Clears all staged state. (7) Calls `channelChatProvider.notifier.sendMessage(serverId, channelId, text, replyToMid, linkPreview)`. (8) Scrolls to bottom.

**`_sendFiles(items)`**: Caption = composer `expandedText()`, controller cleared, then the shared `sendStagedAttachments()`: album id when 2+ items, every optimistic `channelChatProvider.notifier.addFileMessage(..., albumId:)` first, then `fileTransferProvider.notifier.sendFile(serverId, channelId, ..., memberCount, album:)` one at a time (send order = strip order), caption on item 0, a failure toast counts the items that failed. Voice notes and "Share pack to this chat" send through it as a one-item list.

## Typing Indicators

`_onTextChanged(text)`: (1) Starts 600ms URL detection debounce. (2) Calls `_updateMentionAutocomplete(text)`. (3) If text empty, returns. (4) If invisible mode is on (`invisibleModeProvider`), skips typing indicator. (5) Throttles to 3-second intervals via `_lastTypingSent`. (6) Calls `network_api.sendTypingIndicator(serverId, channelId)`.

## File Download Logic

The `onDownload` callback in `MessageHoverWrapper` (and the phone's message sheet) is `saveOrDownloadAttachment`:

1. **On disk, or a vaulted video** (`videoThumb != null`, its preview picture here or not): `saveAttachment`.
2. **File not on disk**: `startManualAttachmentDownload(..., fromVault: true)`: the vault when the file has a content id, else its sender (wiki `ui_message_bubbles`, Manual Download). The content id decides, never the member count: a restricted channel's file on a big server is in no vault.
   A DM row that only claims a vaulted video, its picture not here, ends up here too (`saveAttachment` returns false: nothing to save).

`ui/chat/attachment_actions.dart` holds the two shared halves:

**`saveAttachment(context, ref, attachment, {sourcePath, serverId})`**: for a vaulted video's poster row it first fetches the video (`videoThumb.cid`, under `videoThumb.name`) from `serverId` or the server the stored row names; a DM has no vault, so there the row's own file is saved. Then the Save dialog (the phone's save sheet on Android and iOS, `saveFromPhone`), a WebP picture converted when the chosen name asks for another format, the Downloads list entry, and the toast. One dialog at a time. It outlives the row it was pressed on. Overtaken by the app lock it ends without a word; what it fetched stays cached, so the next press is instant.

**`fetchVaultFile(context, ref, serverId:, contentId:, fileId:)`** (the vault video flow too): the cached path at once, else polls `fileTransferProvider` every 500ms for up to 60 seconds for `VaultDownloadComplete`. A new `VaultDownloadFailed` (`vaultStatusProvider`, an earlier try's failure does not count) ends the wait at once; it and the timeout show one toast. Without a `fileId` there is no card to show the request, so a toast says the video is on its way.

## File Dropping and Clipboard Paste

**ChatDropZone**: Wraps the entire pane. `onFilesDropped: _stageFiles` receives every dropped file. `_stageFiles` runs `admitStagedAttachments(context, current: _staged, incoming:, mediaOnly: _channelMediaOnly)` (media-only channel filter with a toast, the 34 MB send limit with one notice for what it leaves out, 10-item cap) then `appendStaged`. The picker (`_pickAndStageFile`) uses `allowMultiple: true`, restricted to media extensions in a media-only channel.

**Clipboard image paste**: `_stageClipboardImage(path, name)` called from `handleChatInputKey()` when Ctrl+V contains an image. Stages it via `_stageFiles` and focuses input.

## Voice Messages

`_stageVoiceMessage(VoiceRecordingResult)`: Called by `VoiceRecorderBar.onFinished`. Validates the file exists; over the 34 MB send limit it deletes the file and shows `kVoiceMessageTooLargeNotice`. Then sends it at once via `_sendFiles([...])` as "Voice message.ogg".

## Providers Read by This Widget

| Provider | Usage |
|---|---|
| `channelChatProvider` | Message list keyed by `serverId:channelId` |
| `chatSearchOpenProvider` | Whether the search bar is visible (StateProvider<bool>). Renamed from `chatSearchOpenProvider` on 2026-08-21: ONE flag for the channel pane and the DM pane, because the global quick-search shortcut used to flip a channel-only flag and did nothing at all in a DM. Both panes reset it on mount. |
| `profileProvider` | Profile map for display names and avatars |
| `serverNicknamesProvider(serverId)` | Server nickname map for display name resolution |
| `serverMembersProvider(serverId)` | Async member list (for @mention candidates, member count) |
| `identityProvider` | Local peer ID |
| `typingProvider` | Typing peer set keyed by `serverId:channelId` |
| `pinnedProvider` | Pinned message IDs keyed by `serverId:channelId` |
| `unreadProvider` | Unread counts per channel |
| `myPermissionsProvider(serverId)` | Local user's permission bitfield |
| `myRoleProvider(serverId)` | Local user's role string (owner/admin/moderator/member) |
| `canPostInChannelProvider((serverId, channelId))` | Combined post permission check |
| `peersProvider` | Connected peers map (for connection status) |
| `fileTransferProvider` | Active file transfer states |
| `downloadManagerStateProvider` | Download/save tracking |
| `splitViewProvider` | Split view state (for toggle button) |
| `layoutModeProvider` | Layout mode (dock vs classic, for split button visibility) |
| `memberPanelProvider` | Member panel visibility toggle |
| `serverSyncStatusProvider(serverId)` | Sync status enum |
| `syncProgressProvider` | Sync progress (received/total counts) |
| `vaultStatusProvider` | Vault upload/download activity |
| `chatAtBottomProvider` | Whether chat is scrolled to bottom (written by this widget) |
| `invisibleModeProvider` | Whether user is in invisible mode (suppresses typing indicators) |
| `channelListProvider` | Channel definitions (for posting mode) |

## Rust FFI Calls

- `network_api.sendTypingIndicator(serverId, channelId)` -- sends typing indicator to channel.
- `network_api.requestChannelSync(serverId, channelId)` -- requests sync retry for a channel.
- `network_api.fetchLinkPreview(url)` -- fetches OG metadata for link preview.
- `network_api.convertImageFormat(sourcePath, targetFormat)` -- converts WebP to other formats for save.
- `network_api.requestFileFromPeer(fileId, peerId, chunks)` -- P2P file request.
- `storage_api.searchChannelMessages(serverId, channelId, query, limit)` -- full-text search in SQLCipher.
- `storage_api.getContentIdForFile(fileId)` -- looks up vault content ID for a file.
- `crdt_api.vaultDownloadFile(serverId, contentId)` -- triggers vault shard reconstruction.
- `crdt_api.pinMessage(serverId, channelId, messageId)` -- pins a message via CRDT op.
- `crdt_api.unpinMessage(serverId, channelId, messageId)` -- unpins a message via CRDT op.

## External Widget Dependencies

- `ChannelMessageBubble` -- `lib/src/ui/chat/channel_message_bubble.dart`
- `ChatDropZone` -- `lib/src/ui/chat/chat_drop_zone.dart`
- `MessageHoverWrapper`, `MessageActionBarScope` -- `lib/src/ui/chat/message_action_bar.dart`
- `handleChatInputKey` -- `lib/src/ui/chat/chat_input_shortcuts.dart`
- `VoiceRecorderBar` -- `lib/src/ui/chat/voice_recorder_bar.dart`
- `StagedLinkPreviewCard` -- `lib/src/ui/chat/staged_link_preview_card.dart`
- `StagedHollowLinkCard` -- `lib/src/ui/chat/staged_hollow_link_card.dart`
- `extractHollowLinks`, `HollowLink` -- `lib/src/ui/chat/hollow_link_utils.dart`
- `ConnectionProgress`, `ConnectionStage` -- `lib/src/ui/components/connection_progress.dart`
- `GifFileImage` -- `lib/src/ui/components/animated_gif_image.dart`
- `showMessageProofDialog`, `MessageProofData` -- `lib/src/ui/dialogs/message_proof_dialog.dart`
- `DateSeparator`, `shouldShowDateSeparator`, `shouldGroup`, `displayNameFor`, `serverDisplayNameFor`, `copyImageToClipboard` -- `lib/src/ui/chat/chat_pane.dart`
- `TypingIndicatorHost`, `UnreadJumpFade`, `typingMastersFor` -- `lib/src/ui/chat/chat_pane_shared.dart` (imported directly)
- `NetworkService.mintDmMessageId` / `mintChannelMessageId` (message ids are minted in Rust, HOL-SEC-300) -- `lib/src/core/services/network_service.dart`
- `Permission` -- `lib/src/core/providers/server_provider.dart`

## Reversed message list (2026-07-03 overhaul)

Same reversed-list model as ui_chat_dm (reverse:true, newest = index 0, `_frozenLen` freeze-while-reading, instant jumpTo-only maintenance, at-bottom = index 0 visible) — see that page for the mechanics. Channel-specific deltas:

- `ViewportFileSweep` (`ui/chat/viewport_file_sweep.dart`, shared with the phone route) maps the visible REVERSED index range back to chronological before `requestVisibleFiles`, and hands it the albums folded into those rows. When it runs and what it takes: `rules_files_assets`, "The viewport sweep".
- Search-result taps index against `_displayMessages(...)` (the possibly-frozen list) and `_scrollToMessage(chrono)` converts to the reversed index.
- The unread pill marks seen against `allMessages.last` (true newest, not the frozen view).
- Element reuse: passes `findChildIndexCallback` (messageId via `replyIndexById` → reversed index) to the VENDORED `scrollable_positioned_list` so rows move instead of remounting on every arrival — see ui_chat_dm "Element reuse".

## Scrollbar rail (issue #54, 2026-08-21)

The list is built by `reversedChatList`, which since 2026-08-21 hangs `ChatScrollRail` in a column beside it on desktop (a scrollbar sized from measured row heights, #158, + a jump cap at each end). The pane's only job is to pass `onJumpToNewest: _scrollToBottom` — "jump to present" MUST go through the pane, because the display list is frozen while reading (`_frozenLen`) and index 0 is not the newest message until that freeze is released. Mechanics and the traps (reversed index maths, the window-edge dead strip, why it is a column and not an overlay) live in `wiki/ui_chat_pane_shared.md`.

## The unread line (issue #54, 2026-08-21)

The pane reads `unreadMarkerProvider[channelMarkerKey(serverId, channelId)]` (an `UnreadVisit`) once per build, feeds `unreadDividerIndex` the display list with `entrySeenId: visit.from` and `isLiveAt` over `visit.live` (messages that arrived while looking never take the line), and hands the chronological index to `dateSeparatedChatRow(unreadDivider:)` and its REVERSED twin to `reversedChatList(unreadRevIndex:)`. One computation per build, so the index the rail marks and the index the row draws cannot disagree. Placement, rendering and the rail mark live in `wiki/ui_chat_pane_shared.md`; the pointer in `wiki/providers_event_settings.md`.
