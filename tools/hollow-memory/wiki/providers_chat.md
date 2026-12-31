# Chat Providers — DM and Channel Message State

This document covers every chat-related Dart provider, model, and utility: DM chat state, channel chat state, typing indicators, pinned messages, message text parsing, and the underlying data models.

---

## ChatMessage Model

**File:** `lib/src/core/models/chat_message.dart`
**Class:** `ChatMessage` (plain Dart class, not immutable/freezed)

### Fields

| Field | Type | Default | Description |
|---|---|---|---|
| `text` | `String` | required | Message body text |
| `isMe` | `bool` | required | Whether the local user sent this message |
| `timestamp` | `DateTime` | `DateTime.now()` | Message creation time; initially Dart-side, later hydrated to Rust's signed value |
| `signature` | `String?` | null | Ed25519 signature over canonical signing payload |
| `publicKey` | `String?` | null | Sender's public key for signature verification |
| `messageId` | `String?` | null | Message id: 58-char m1 id minted by Rust for new posts (HOL-SEC-300); 32-hex legacy ids on older rows |
| `editedAt` | `DateTime?` | null | Timestamp of last edit, null if never edited |
| `hiddenAt` | `DateTime?` | null | Timestamp of soft-deletion |
| `replyToMid` | `String?` | null | Message ID this is a reply to |
| `reactions` | `Map<String, List<String>>` | `const {}` | Emoji string to list of reactor peer IDs |
| `fileAttachment` | `FileAttachment?` | null | Attached file metadata, null for text-only |
| `linkPreview` | `network_api.LinkPreviewRef?` | null | OG link preview data for the first URL |

### Constructor

`ChatMessage({required text, required isMe, timestamp?, signature?, publicKey?, messageId?, editedAt?, hiddenAt?, replyToMid?, reactions?, fileAttachment?, linkPreview?})`

- `timestamp` defaults to `DateTime.now()` if not provided.
- `reactions` defaults to `const {}` if null.

### copyWith()

Returns a new `ChatMessage` with specified fields overridden. Preserves `isMe`, `messageId`, and `replyToMid` from the original (not overridable via copyWith). All other fields are nullable-overridable.

---

## ChannelChatMessage Model

**File:** `lib/src/core/models/channel_chat_message.dart`
**Class:** `ChannelChatMessage` (plain Dart class)

Identical to `ChatMessage` with one addition:

| Field | Type | Description |
|---|---|---|
| `senderId` | `String` | Peer ID of the message sender (required) |

All other fields, constructor pattern, defaults, and `copyWith()` behavior are identical to `ChatMessage`. The `senderId` is preserved in `copyWith()` (not overridable).

The key difference: DM messages use `isMe` alone to determine authorship (the other party is always the peer). Channel messages need `senderId` because multiple peers participate.

---

## FileAttachment Model

**File:** `lib/src/core/models/file_attachment.dart`
**Class:** `FileAttachment` (plain Dart class with `const` constructor)

### Fields

| Field | Type | Default | Description |
|---|---|---|---|
| `fileId` | `String` | required | Unique file identifier (same as messageId for sender-side) |
| `fileName` | `String` | required | Original filename |
| `fileExt` | `String` | required | File extension |
| `mimeType` | `String` | required | MIME type string |
| `sizeBytes` | `int` | required | Total file size in bytes |
| `isImage` | `bool` | required | Whether the file is an image (for inline rendering) |
| `width` | `int?` | null | Image width in pixels |
| `height` | `int?` | null | Image height in pixels |
| `totalChunks` | `int` | required | Total expected chunks for transfer |
| `chunksReceived` | `int` | 0 | Chunks received so far |
| `isComplete` | `bool` | false | Whether transfer is complete |
| `diskPath` | `String?` | null | Local filesystem path to the downloaded file |
| `videoThumb` | `network_api.VideoThumbRef?` | null | Video thumbnail back-reference; when non-null, the attachment is a thumbnail image for a vault-stored video identified by `videoThumb.cid` |
| `expiredAt` | `int?` | null | Timestamp when file expired (shard retention) |

### Computed Properties

- `isExpired` (getter) — returns `true` if `expiredAt != null`
- `progress` (getter) — returns `chunksReceived / totalChunks` (0.0 if totalChunks is 0)
- `formattedSize` (getter) — returns human-readable size string: B, KB, or MB

### copyWith()

Only allows overriding: `chunksReceived`, `isComplete`, `diskPath`, `videoThumb`, `expiredAt`. All identity fields (`fileId`, `fileName`, `fileExt`, `mimeType`, `sizeBytes`, `isImage`, `width`, `height`, `totalChunks`) are preserved from the original.

---

## chatProvider — DM Message State

**File:** `lib/src/core/providers/chat_provider.dart`
**Provider:** `chatProvider` — `NotifierProvider<ChatNotifier, Map<String, List<ChatMessage>>>`
**State shape:** `Map<String, List<ChatMessage>>` where key is the peer ID and value is a chronologically sorted list of messages for that DM conversation.

### Constants

- `_maxMessages = 200` — maximum messages kept in memory per conversation. Oldest are trimmed when exceeded.

### Message ID Generation

Ids are minted in Rust (HOL-SEC-300): `NetworkService.mintDmMessageId(peerId)` / `mintChannelMessageId(serverId, channelId)` wrap the sync FFIs `mint_dm_message_id` / `mint_channel_message_id`, which read a cached master and never wait on the node (Err while it is down). The id names our master and the context, so Rust refuses a new post under any other id. Dart never computes one (`generateMessageId` is gone); every send site, staged attachments included (`mintId`), mints right before the send and the optimistic row carries the same id.

### _addMessage(peerId, message)

Private helper. Plain append in ARRIVAL order (never sorted by the sender's clock; `loadHistory` puts rows in order), but for a late DM whose place is not at the reader's bottom (`inPlace`, below). Past `_maxMessages` (200; `hardCap` once a scroll-up read rows) the OLDEST rows by time go, not the first ones in the list (`withoutOldest`, `trimOlder` and the channel's trims too): a late arrival would outlive its neighbours and become the row scrolling up reads from.

**CRITICAL: the rows in memory are one unbroken range of what is stored, as of the last read (DMs and channels).** Scrolling up reads on from the oldest post in memory, so a stored row that lies between two rows in memory and is not among them is skipped for good. Rows land anywhere in the database: a post a day late (a large file, a text queued offline), a gap fill, a catch-up of more than 2,000 rows, which lands the newest hundred first and then what is missing from there down (`dm_history.rs`, `turn_to_newest`; each landing is told by `DmSyncCompleted`, a fill's in batches of 3 s, 5 s on a phone). Between a landing and the reload it brings, memory can lack the rows; after the reload it never does. "The oldest row held is still there" proves nothing about what landed in between, so:
- **Every reload takes the newest page and lets the rows above it go** (`_readHistory`). Only for a reader among those rows does it read the stretch again, down to the oldest row held or to `hardCap` (`_reachesHeld`, `_readAbove`, pages of 500; rows in memory stand for themselves, only what landed is hydrated). A reader = an open pane whose newest row is off screen (`DmPager` registers itself: `paneOpened`/`paneClosed`); with no pane, a chat that was paged. It is asked again when the rows are put in place (`_rowsToLetGo`): a chat closed during the read keeps the newest page only. Channels do the same by range in `mergeFromDb`.
- **One reload at a time** (`_loads`): a call during one makes it read once more, and is answered by the first read begun after it, never by the last one of a burst (the pane's own jump to the bottom and read mark wait for its answer: files landing faster than one read threw the reader back down). So a caller may go on while a later read still runs. A page read (`_loadingOlder`) during which rows may have landed is read again. Two reads side by side would join rows of different moments.
- **A late post above everything loaded is refused** while the database holds rows between: a DM's `receiveMessage` answers `Arrival.outOfSight`, a channel's false (`_isAbove`; DM `_toOldest[peer]` = whether the last read reached the first row there is, absent = never read; channel `_moreAbove`, set by `loadHistory`, `jumpTo`, a trim and each merge). Scrolling up finds it in its place. A channel read that may reach above the rows in memory is made again after a refusal (`_changedSince`); a merge ends at the top row, so a refusal only sets `_moreAbove` there (it used to void the merge, which gives up after three).
- **A card of a file of ours without a post is never the row to read on from**, nor the edge of a range: no store holds it, and its time may lie far above the rows around it. ONE test says so for a ROW, `hasNoPost` (`unsent_files_provider.dart`), and it covers three kinds: a file that was not sent (`unsentFilesProvider`), one still on its way, and a large send through our storage node that Rust holds, waiting, being prepared or failed. The last two are named by their message (`isOnItsWay`: `fileAttachment.fileId == messageId`, and not among the unsent). `_oldestPost` / `_newestPost` skip all three, the peek's joint too (`oldestPostOf`); with nothing but cards in memory a page up reads the newest rows (`_topOf` null). A reload, a merge and a trim of the oldest rows KEEP a card on its way: only memory knows an ordinary one until its post is stored, and Rust's list brings a large one back at a reload alone. A card not sent comes back with the page its time belongs to. `refreshFile` leaves a card above the range as it is (with the file's own id it would count as a post there); the page that reads its post replaces it.
- **`notSentIdsProvider` is another question, about an ID**: may a read marker, a menu or the chat list use it? Not one of a file that was not sent, waits for its turn (`queueSend`) or is a large send; no other device knows those. An ordinary file the node took counts as sent there until it is refused (`unmarkUnposted` then moves the marker back), though its card has no post yet. Never judge a row's place in the range by it.
A new path that puts rows into `state` keeps this. Tests: `test/late_dm_test.dart`.

**A late DM is judged by the screen, not by what is loaded (`Arrival`, 0.16).** A large file's post goes out once the file is ready, minutes after it was written, and keeps the place of its time, so in a chat of under 200 rows it lands above the screen with its neighbours in memory. `receiveMessage` asks the open panes (`DmPager._shows`, registered with `paneOpened(shows:)`): is the place right above the first newer row on screen, with a tenth of the screen free there? `atEnd` = nothing newer shown, or its place is on screen at the bottom: handled as any arrival (appended; the reload its header brings puts it in place). `inSight` = on screen for a reader further up: put in place, neither counted nor alerted, and nothing else is marked read (what lies below was never on screen; it used to clear their badge). `outOfSight` = put in place at once (or refused, above) and told. No open pane, or a post under 10 s old (two people writing at once) = `atEnd`. Only the panes know the screen: never decide it from the row count. Channels still go by `_moreAbove` alone.

**An out of sight post is still news.** The event arm treats the chat as not viewed, so it counts and alerts though the conversation is on screen, and it never becomes `dmLatestId` or the read marker (`onDmMessage(above: true, at:)`). The read marker goes by time, so `UnreadNotifier._lateDms` keeps its id and time apart (a recount adds only those Rust's own count takes for read: `ChatNotifier.countsAsRead`, against how far the store says the chat is read, `loadSetting('seen_ts:dm:{peer}')`) until the person opens the chat, comes back to its bottom by scrolling or marks it read; a message that comes or goes at the bottom, our answer, the app or window coming back in front with the chat at its bottom, and the self-heal in `loadHistory`, move the marker and leave it (`markDmSeen(late: false)`), but for one whose place is on screen after all while the person is there (`inFront: true`, `ChatNotifier.isShown`): a post that landed near the bottom behind another window is read on the way back. Deleting it takes its count along (`lateDmGone`). RAM only: a restart forgets it. The same holds for a late post that comes while the chat is closed or the window is behind another one: every counted arrival goes into `_lateDms`, and the store's answer (`_placeArrival`) keeps it there only if it was written before what was read last. Our own late post from another device marks nothing read. The marker never moves back to an older post: `markDmSeen` compares the two in memory (`isOlder`), and where memory does not hold both (a chat not opened since the start) the STORE keeps the newer one (`save_app_setting`) and Dart takes that back (`_tookBack`). A late post used to take the marker, and every newer text read below it came back as unread at the next recount or start. `dmLatestId` goes by time as well: a post no newer than the one it names never takes it, and with none named yet only a live one does, else "Mark as read" asks the store. On the phone its alert shows in its own open chat too (`NotificationMessage.outOfSight`; `MobileInChatBanner` drops every other card of the chat it stands in). The unread pill leads down, so it counts only what lies below the rows on screen (`unreadBelow`).

**A card outside the newest 200 rows** is not refreshed by `loadHistory`: `_reloadChatForFile` calls `refreshFile` for it after every file event.

**An album's order while it is sent:** cards without a post carry Dart's time, a post the node's later one. `_cardsInPlace` moves the time of every card below it along, also of an ordinary file on its way (`hydrateSignature`, `loadHistory`), or the sent photo sorts behind the files still on their way.

**CRITICAL — message_id dedup:** Before appending, `_addMessage` skips when a non-null `message_id` already exists in the list. Messages without a message_id (system / send-failure notices) always append. Without this, a message persisted to SQLCipher by the FCM background push-fetch node (then loaded by `loadHistory`) is shown TWICE when the full node re-delivers it as a live `DirectMessage` event. The DB layer is already dedup-correct (`dm_message_exists`); this guards the in-memory list. See memory `feedback_ui_dedup_by_message_id.md`.

### sendMessage(peerId, text, {replyToMid?, linkPreview?})

**Optimistic send flow:**
1. Reads `networkServiceProvider` from ref.
2. Mints the message id via `networkService.mintDmMessageId(peerId)`.
3. Calls `networkService.sendMessage(peerId, text, messageId, replyToMid?, linkPreview?)` — FFI call to Rust. Rust persists to SQLCipher with its own timestamp and signs the message.
4. Creates a `ChatMessage` with `isMe: true`, `timestamp: DateTime.now()` (optimistic, will be hydrated later), and the generated `messageId`.
5. Calls `_addMessage()` to add to in-memory state immediately.

**Critical timing note:** The Dart-side `DateTime.now()` timestamp is a placeholder. The real signed timestamp comes back via the `MessageSent` event and is applied by `hydrateSignature()`. This two-step flow ensures instant UI feedback while maintaining signature correctness.

### receiveMessage(fromPeer, text, timestamp, messageId, replyToMid, {linkPreview?, signature?, publicKey?, isOwn=false})

Called from the event stream handler when a `MessageReceived` network event arrives.
1. Converts `timestamp` (int, milliseconds since epoch) to `DateTime`.
2. Creates a `ChatMessage` with `isMe: isOwn`. **Multi-device:** `isOwn` (from the event's `is_own` field) is true when this DM is a sibling echo of a message WE sent from another device — `fromPeer` is then the conversation's OTHER party (the recipient) and it must render OUTGOING, not incoming. Without it a sibling shows our own sent message as if the friend sent it. False for a normal friend DM. Empty strings for `messageId`/`replyToMid` → null.
3. Dedup guard: if a message with this `message_id` already exists in memory (loaded from DB / written by the push-fetch node), returns early — the loaded copy is authoritative (reflects any edit already in the DB).
4. Otherwise calls `_addMessage()`. No DB save here — Rust already persisted before emitting the event. (The own-echo event path in `event_provider` also skips unread/notification and marks the DM seen.)

### hydrateSignature(peerId, messageId, timestampMs, signature?, publicKey?)

Called from the `MessageSent` event handler after Rust has signed and persisted the message.
1. Finds the message by `messageId` in the peer's list.
2. Overwrites `timestamp` with `DateTime.fromMillisecondsSinceEpoch(timestampMs)` — the exact Rust `SystemTime::now()` value that the signature was computed over.
3. Sets `signature` and `publicKey`.

**Why this matters:** Without timestamp hydration, the Dart verifier reconstructs the canonical signing payload with a slightly different millisecond value (coarse OS timer resolution on VMs), which breaks Ed25519 signature verification.

### editMessage(peerId, messageId, newText)

1. Calls `network_api.editDmMessage(peerId, messageId, newText)` — direct FFI, no service wrapper.
2. Does NOT update in-memory state. The UI update happens when the `DmMessageEdited` event arrives and calls `applyEdit()`.

### applyEdit(peerId, messageId, newText, editedAtMs, {signature?, publicKey?})

Called from the `DmMessageEdited` event handler.
1. Finds message by `messageId` in the peer's list.
2. Uses `copyWith()` to update `text`, `editedAt`, `signature`, and `publicKey`.
3. Signature and publicKey are updated so that the Message Proof dialog verifies against the edit's signature, not the original message's.

### deleteMessage(peerId, messageId)

1. Calls `network_api.deleteDmMessage(peerId, messageId)` — direct FFI.
2. UI update happens via the `DmMessageDeleted` event calling `applyDelete()`.

### applyDelete(peerId, messageId, deletedAtMs)

Called from the `DmMessageDeleted` event handler.
1. Filters out the message with matching `messageId` from the peer's list.
2. If no message was found (lengths match), returns early without state update.
3. Note: this is a hard removal from in-memory state, not a soft-hide.

### addReaction(peerId, messageId, emoji)

1. (No client-side limit since 0.15: the three latest win in the core.)
2. Calls `network_api.addDmReaction(peerId, messageId, emoji)`, direct FFI. No cap here: a person keeps their three LATEST reactions per message (the Rust store), so a fourth replaces their oldest and the core emits the removal (channels alike).
3. In-memory state update happens via event handler calling `applyAddReaction()`.

### removeReaction(peerId, messageId, emoji)

Calls `network_api.removeDmReaction(peerId, messageId, emoji)` — direct FFI. State update via event.

### applyAddReaction(peerId, messageId, emoji, reactorPeerId)

Called from the `DmReactionAdded` event handler.
1. Deep-copies the reactions map for the target message.
2. If `reactorPeerId` is already in the list for this `emoji`, returns (no duplicate).
3. Appends `reactorPeerId` to the emoji's reactor list.
4. Creates a new message via `copyWith(reactions: ...)`.

### applyRemoveReaction(peerId, messageId, emoji, reactorPeerId)

Called from the `DmReactionRemoved` event handler.
1. Deep-copies the reactions map.
2. Removes `reactorPeerId` from the emoji's reactor list.
3. If the list becomes empty, removes the emoji key entirely from the map.

### addSendFailure(toPeer, error)

Creates a local-only system message with text `[Failed to send: $error]` and `isMe: true`. No messageId, no signature, no persistence. Displayed inline in the chat as a failure indicator.

### loadHistory(peerId)

**Full history load from SQLCipher with reaction and file attachment hydration.**

1. Calls `storageService.loadMessages(peerId, limit: 200)` — FFI to load stored messages.
2. Collects all non-null `messageId` values and calls `storage_api.loadReactions(messageIds)` to bulk-load reactions. Builds a `reactionsMap: Map<String, Map<String, List<String>>>` (messageId -> emoji -> [peerIds]).
3. Collects unique `fileId` values and calls `storage_api.getFileMetadata(fileId)` for each to build a `fileMap: Map<String, FileAttachment>`.
4. Maps stored records to `ChatMessage` objects, attaching reactions and file attachments by ID lookup.
5. **Merge with in-memory state:** the range rule above decides which older rows stay. In-memory messages from the oldest row read on that are NOT in the DB snapshot stay too: (a) a message that arrived mid-load, and (b) optimistic in-flight sends that haven't round-tripped through Rust yet. One deleted meanwhile does not come back.
6. Sorts merged list by timestamp (ascending — oldest first).
7. On failure, prints debug message but does not throw.

### loadLastMessagePreviews(peerIds)

Used by the home dashboard to show DM conversation previews.
1. Iterates `peerIds`, skipping any peer already in state (already has messages loaded).
2. For each, calls `storageService.loadMessages(peerId, limit: 1)` to load just the last message.
3. Creates a single-element list with a minimal `ChatMessage` (text, isMe, timestamp, messageId only — no reactions, no file attachments).
4. Updates state once at the end, only for peers still absent: a chat opened during the reads keeps its rows.

### clearPeerCache(peerId)

Removes the peer's message list from state. Forces a full `loadHistory()` reload on next view.

### addFileMessage(peerId, messageId, fileName, sizeBytes, ext, isImage, localPath, {text, albumId})

`albumId` stamps the optimistic row so the pane groups an album before any send returns; `ChatMessage.albumId` is also hydrated from `StoredMessage.album_id` on history load and from `MessageReceived.albumId` live.

**Optimistic file message (sender side).**
1. Creates a `ChatMessage` with `isMe: true`, the given `messageId`, and a `FileAttachment` with:
   - `fileId` = `messageId`
   - `isComplete: true` (sender already has the file)
   - `diskPath` = `localPath`
   - `totalChunks: 0` (not tracked for sender)
   - `mimeType: 'application/octet-stream'` (generic)
2. Calls `_addMessage()` for instant UI feedback.

### updateFileAttachment(peerId, fileId, attachment)

Updates the `FileAttachment` on an existing message in-memory. Matches by `fileAttachment?.fileId == fileId` (not by messageId). Used when a file transfer completes or progress updates, e.g., when `FileCompleted` event arrives with final disk path and dimensions.

---

## channelChatProvider — Channel (Server) Message State

**File:** `lib/src/core/providers/channel_chat_provider.dart`
**Provider:** `channelChatProvider` — `NotifierProvider<ChannelChatNotifier, Map<String, List<ChannelChatMessage>>>`
**State shape:** `Map<String, List<ChannelChatMessage>>` where key is `"serverId:channelId"` and value is a chronologically sorted list of messages.

### Constants (scroll-up paging, 0.15 T3)

- `firstLoad = 200`: rows a pane holds when it opens (`loadHistory`, `mergeFromDb` floor).
- `pageSize = 100`: rows one scroll-up (or scroll-back-down) page reads from THIS device.
- `softCap = 1000`: rows a pane keeps around what is on screen once scrolling stops.
- `hardCap = 2000`: nothing grows past it (`loadOlder`/`loadNewer` refuse, `_addMessage`/`mergeFromDb` trim). It holds only for a channel a pane shows: live arrivals into any other channel keep the old 200-row bound (`firstLoad`), or 50 busy channels would hold 100k rows.
- `heldCap = 200`: arrivals held while the window is detached.

### Window (`channelWindowProvider`, `ChannelWindow`)

Per key, where the rows in memory sit within what this device holds: `olderDone` (the oldest
local row is in memory; `onLocalHistoryTop` ran), `detached` (the newest rows were let go
while reading far back, so the list's bottom is NOT the newest message), loading flags,
`resetSeq` (moves on every reopen, jump back to the newest or pane close; panes jump to the
bottom on it; a page or merge in flight for an older generation lands nowhere). It comes from
ONE notifier-wide counter that only rises for the life of the process, so a window dropped by
`clearServerCache` and started again never reuses an old number. `topReached` (how often
scrolling reached the local top). While detached, `liveEndId` (the newest row let go, for
mark-as-read) and `ownPastEndMs` (when the newest own post let go began, for slow mode). Kept in its own
provider so panes listen without rebuilding per row.

### Reading "the newest" while detached

The bottom of a detached list is a row far back. Anything that means "the newest message"
asks the notifier, never `list.last`: `latestIdOf(sid, cid)` (every mark-as-read: the channel
and server menus, the phone channel actions, channel selection, both panes; the newest held
arrival, else `liveEndId`) and `newestOwnAt(sid, cid)` (both panes' slow-mode countdown; an
album is one post there, counted from its first file by `newestPostStart`, as Rust judges it).
Up-to-edit (#103) on desktop first resets to the newest rows, then picks the post. A source
scan in `channel_scroll_up_paging_test` checks every `markChannelSeen` in `lib/src/ui`.

### Scroll-up paging (local only; nothing on the wire)

- `loadOlder(sid, cid)`: FFI `load_channel_messages_before(sid, cid, ts, mid, 100)` from the
  oldest post in memory, never a card without one (keyset on the first load's ORDER, `storage/messages.rs`
  `load_channel_messages_page`), deduped by message id (an id-less row by sender, time and
  text), put on top. A short page (or one adding nothing) sets `olderDone` and calls
  `onLocalHistoryTop` ONCE.
- `onLocalHistoryTop(sid, cid, {oldestTs, oldestMid})`: THE hook for history beyond this
  device (HISTORY_SYNC_PLAN §4): T2's hole fill and T5's peek start here. Re-armed by a
  reset, a trim of the oldest rows, or a sync merge.
- **The peek (T5, `channel_peek_provider.dart`):** on a windowed device (`historyWindowProvider`
  not All) the pager, once the saved window has `olderDone` (or holds nothing), asks
  `channelPeekProvider.loadOlder`; rows another member holds arrive as `ChannelOlderPage`
  (routed by `event_provider` to `onPage` ONLY: never unread, mentions, notifications,
  previews, search) and sit in RAM above the saved rows (`withPeekedRows`, a pure filter:
  blocked senders hidden, saved rows win, the freeze cut and albums stay the saved rows').
  One open ask per channel (request ids, 90 s belt), a belt inside the asked stretch.
  THE SLIDE: `ChannelPager._trimPeek` keeps about 1,000 rows / 8 MiB around the screen after
  scrolling stops (hard 2,000 / 16 MiB, 5,000 / 40 MiB in all); letting the newest peeked
  rows go sets `detached` (the list then shows only the peeked rows and a gap line), and
  scrolling back down asks Newer pages until one ends Joined. A peek change runs
  `holdPlace` before the frame. Dropped on the last `paneClosed`, `resetToNewest`, a window
  change, a clear (`StorageActions.clearServerMessages`), `ChannelRemoved`, `ServerDeleted`,
  and access loss (`channelListProvider` `meCanSee` false). Peeked rows are read-only (copy
  text only), never unread, and carry no `FileAttachment` (a name line at most).
- `trim(sid, cid, start, end)`: the pane's idle trim; letting the newest rows go sets
  `detached`, letting the oldest go clears `olderDone`. The pager picks the range in DISPLAY
  terms (`ChannelPager.trimRange`): every row on screen, and more than `nearRows` SHOWN rows
  on each side it cuts. A blocked sender's run counts as nothing there; cutting by raw rows
  put the screen back within reach of the top and paging re-read the same run forever.
- `loadNewer(sid, cid)`: only while detached; `load_channel_messages_after` from the newest
  row in memory BY TIME (a late arrival from a clock behind can sit after it in arrival
  order). A short page is the live end: `detached` clears, and only own posts the node has
  not stored yet come over from the held list (stored arrivals ride the forward pages, a
  deleted one does not come back). Then the window is merged once by range (`mergeFromDb`):
  a late arrival from a sender whose clock is behind sits inside the window, below the
  forward cursor, where no forward page reaches it.
- Pages check, after their await, that the window generation AND the row they started from
  are unchanged (a merge or trim moving the top or bottom drops the page; the next scroll
  re-asks).
- `resetToNewest(sid, cid)`: `loadHistory(reopen: true, sync: false)`; the pill, the rail's
  jump and an own send while detached use it.
- `paneOpened`/`paneClosed`/`openChannelsOf`: panes register (with a `reader` naming the row
  on screen, for merges); the last close lets the paged rows go and moves the generation
  (microtask, safe from `dispose`).

### _key(serverId, channelId)

Returns `'$serverId:$channelId'` — the composite key for state lookup.

### _addMessage(serverId, channelId, message, {persisted})

ARRIVAL order (never sorted by the sender's clock), but for a late post of a sender whose
later posts are here already (below); deduped by message id first (`receiveMessage` refuses
a late post above the rows an open pane read, `_isAbove` and `_moreAbove`, as the DM does;
it counts and alerts all the same), trimmed past `hardCap` (open pane) or `firstLoad` (no
pane), oldest by time first. While the window is `detached` nothing is appended (it would
sit after a gap): the row is held (`_hold`, `heldCap`; rows the node already stored,
`persisted`, are dropped first; an own unsent post never), and an own post (`persisted:
false`) resets the window to the newest so the sender sees it. `applyDelete` removes a held
row too. An arrival from a sender whose clock is behind sits at the bottom in arrival order
but older in the DB: if a trim lets it go, no forward page reads it again (it is below the
cursor); the range merge at the live end does.

**A late post takes its place among its sender's own (`_placeOf`, 0.16).** Over about 50 posts
at once wait in the node and come in at 10 a second (`frame_hold.rs`), and a catch-up in those
seconds brings the newest 30 first, so the rest was appended below them until the channel was
opened again. A received post now goes above its SENDER's later posts, and among other people's
posts directly above those by time, which is where a reload puts it. Only one sender's stamps
decide whether it is late (two people's clocks may differ; one person's devices follow each
other's stamps, `chat_clock.rs`). Equal milliseconds keep the order of arrival. More than
`lateWithin` (2 minutes) behind a later post of its sender it stays at the end as before: a file
that took long would land above the screen with nobody told, since channels have no `Arrival`.
Our own sends always go to the end. So the last row is NOT always the newest arrival: an event
handler that needs the row read last asks `latestIdOf`, never the id that just came (the channel
arm of `event_provider`: a late post never becomes the read marker or `channelLatestId`, and our
own late post from another device marks nothing read). Still in order of arrival until the next
merge or reopening: a late post with no later one of its sender in memory (two people's bursts at
once, a page full of other people's posts), and the one post at the seam that shares its
millisecond with the page's first. Tests `test/channel_late_post_test.dart`,
`channel_scroll_up_paging_test` "a late post among later ones moves nothing on screen".

### sendMessage(serverId, channelId, text, {replyToMid?, linkPreview?})

**Optimistic send flow (parallel to DM):**
1. Reads `networkServiceProvider` and `identityProvider` (for local peerId).
2. Mints the message id via `networkService.mintChannelMessageId(serverId, channelId)`.
3. Calls `networkService.sendChannelMessage(serverId, channelId, text, messageId, replyToMid?, linkPreview?)` — FFI. Rust generates the timestamp and persists.
4. Creates a `ChannelChatMessage` with `senderId: localPeerId`, `isMe: true`, `timestamp: DateTime.now()` (optimistic).
5. Calls `_addMessage()`.

### receiveMessage(serverId, channelId, fromPeer, text, timestampMs, messageId, replyToMid, {linkPreview?, signature?, publicKey?})

Called from the `ChannelMessage` event handler.
1. Converts `timestampMs` to DateTime.
2. **Deduplication by message id only** (HOL-SEC-300 Q3): a row whose `messageId` is already in the list is skipped; content (sender, text, time) never dedups, so two posts with the same words in one millisecond both show.
3. Empty strings for `messageId`/`replyToMid` are converted to null.
4. Calls `_addMessage(persisted: true)`, which finds its place. No DB save — Rust already persisted.

### hydrateSignature(serverId, channelId, messageId, timestampMs, signature?, publicKey?)

Identical pattern to DM's `hydrateSignature`. Called from the `ChannelMessageSent` event. Overwrites optimistic Dart timestamp with Rust's signed timestamp, sets signature and publicKey.

### editMessage(serverId, channelId, messageId, newText)

Calls `network_api.editChannelMessage(serverId, channelId, messageId, newText)` — direct FFI. UI update via event.

### applyEdit(serverId, channelId, messageId, newText, editedAtMs, {signature?, publicKey?})

Called from `ChannelMessageEdited` event. Same pattern as DM: updates text, editedAt, signature, publicKey via `copyWith()`.

### deleteMessage(serverId, channelId, messageId)

Calls `network_api.deleteChannelMessage(serverId, channelId, messageId)` — direct FFI. UI update via event.

### applyDelete(serverId, channelId, messageId, deletedAtMs)

Called from `ChannelMessageDeleted` event. Same hard-removal pattern as DM.

### addReaction(serverId, channelId, messageId, emoji)

Same client-side 3-emoji-per-user limit check as DM. Calls `network_api.addChannelReaction(serverId, channelId, messageId, emoji)`.

### removeReaction(serverId, channelId, messageId, emoji)

Calls `network_api.removeChannelReaction(serverId, channelId, messageId, emoji)`.

### applyAddReaction(serverId, channelId, messageId, emoji, reactorPeerId)

Same deep-copy-and-append pattern as DM. Deduplicates by checking if `reactorPeerId` already in list.

### applyRemoveReaction(serverId, channelId, messageId, emoji, reactorPeerId)

Same remove-and-cleanup pattern as DM.

### loadHistory(serverId, channelId)

**Full history load with sync request.**

1. **Fires sync request first:** Calls `network_api.requestChannelSync(serverId, channelId)` (non-awaited, fire-and-forget). This asks connected peers to send any messages the local node is missing. New messages arrive later via `MessageSyncCompleted` -> cache clear -> reload cycle.
2. Loads from DB via `storageService.loadChannelMessages(serverId, channelId, limit: 200)`. `reopen: true` (a pane opening) drops carried rows OLDER than a full page and starts a new window generation, so every open starts at 200 rows; without it (a file landed) a detached window is left alone.
3. Bulk-loads reactions via `storage_api.loadReactions(messageIds)`.
4. Loads file attachments via `storage_api.getFileMetadata(fileId)` for each unique fileId.
5. Maps to `ChannelChatMessage` objects with reactions and file attachments.
6. **Merge:** Same carry-over logic as DM — preserves in-memory messages not in DB snapshot, sorts by timestamp.

**Difference from DM loadHistory:** Channel version fires a sync request at the start.

### reloadReactions(serverId, channelId)

Reloads ONLY reactions from DB for current in-memory messages.
1. Collects all messageIds from current in-memory state.
2. Calls `storage_api.loadReactions(messageIds)`.
3. Rebuilds reactions map and applies to all messages via `copyWith(reactions: ...)`.
4. Does NOT trigger a sync request — safe to call from sync completion handlers without creating infinite loops.

### mergeFromDb(serverId, channelId)

**Non-destructive merge of DB contents with live in-memory messages.**

Unlike `loadHistory()`, this method preserves live-delivered messages that arrived between sync completion and the reload. Used after `MessageSyncCompleted` to incorporate synced messages without losing real-time ones.

Merges by RANGE, never by count (T2's hole fills land INSIDE a reader's window, page after page, so this is the hot path):
1. From the row a pane has on screen (`reader`; else the bottom), reads up to the window's oldest row (pages of 500, at most `hardCap / 2`) and down to its bottom (the live end, or a detached window's bottom row), at most `hardCap` in all.
2. Only rows not already in memory are hydrated (files, reply targets); one batched reactions read covers the range; rows in memory take the DB's text, edit, signature, link card and reactions, and stay the same object when nothing moved.
3. Live-only rows (in memory, not in the read, not deleted) stay. Past `hardCap` the far ends are let go: the top re-arms scrolling up, the bottom detaches the window (own posts let go are held for the live end).
4. Stable sort by timestamp. Rows a sync landed above the window's top are not read: `olderDone` clears (but see 6), so scrolling up finds them. One row above the top is asked for, only to know whether there are any (`_moreAbove`).
5. Written against the window as it is AFTER the reads: a reset drops the merge, a trim, a page on top or a detach reads again (bounded), so `resetSeq` never goes back and a trim is never undone.
6. More landed below than the window holds (over 1,000 to 1,800 posts at once): the live end was not reached, so what arrives next must not be appended after the gap. Someone at the newest row is taken to the newest there is (`loadHistory(reopen: true)`); someone further up keeps their place in a detached window. The newest row = no pane, or a reader on the newest post or the last row of the list. A row on screen that memory does not hold is a peeked one: its reader stands above the top, so the merge reads from the top row down, and `olderDone` stays set while nothing landed above (the peeked rows show only then), with `onLocalHistoryTop` called for the re-arm.
With no post in memory it reads the newest `firstLoad` rows. The panes keep the top row on screen in place across it (`ChannelPager.holdPlace`).

**When to use `mergeFromDb()` vs `loadHistory()`:**
- `loadHistory()` — initial channel open. Fires sync request.
- `mergeFromDb()` — after sync completion. Does NOT fire sync request. Preserves live messages.

### clearServerCache(serverId)

Removes ALL channel message lists for the given server. Uses `removeWhere` with prefix match `'$serverId:'`. `keepOpen: true` (the `MessageSyncCompleted` handler) keeps channels a pane shows, which it merges instead (`mergeFromDb` per open channel), so a person reading far back keeps their place while a history fill lands page after page. A Clear messages (storage_provider) keeps the default: everything goes.

### addFileMessage(serverId, channelId, messageId, fileName, sizeBytes, ext, isImage, localPath, {text, albumId})

Same pattern as DM's `addFileMessage` but reads `identityProvider` to set `senderId` on the `ChannelChatMessage`. `ChannelChatMessage.albumId` likewise comes from load, live receive and this optimistic insert.

---

## typingProvider — Typing Indicators

**File:** `lib/src/core/providers/typing_provider.dart`
**Provider:** `typingProvider` — `NotifierProvider<TypingNotifier, Map<String, Set<String>>>`
**State shape:** `Map<String, Set<String>>` where key is the context key and value is the set of peer IDs currently typing in that context.

### Key Format

- **DMs:** key = the other peer's **MASTER** identity id (the friend), and the stored typist is also the master id.
- **Channels:** key = `"serverId:channelId"` (the stored typist is the master id).

**Multi-device (Phase 6):** the `NetworkEvent::TypingStarted` event carries the sender's raw **DEVICE** peer_id, but the chat view (`chat_pane.dart`) looks up `typingProvider[widget.peerId]` where `widget.peerId` is the friend's **MASTER** id — so they would never match and a multi-device friend's "typing…" would never show. Fixed in `event_provider._dispatch`: the `TypingStarted` handler resolves the peerId via `deviceLinkProvider.identityOf(peerId)` BEFORE `setTyping` (so both the DM key and the stored typist collapse to master). `clearTyping` on `MessageReceived` already uses `fromPeer` = master (the Rust DM receive attributes via `convo_peer`). Single-device resolves to itself → no-op. **General rule:** any presence/typing UI comparing a relay-reported DEVICE id against a friend's MASTER id must route through `deviceLinkProvider`, or it silently never matches.

### Internal Timer Map

`_timers: Map<String, Map<String, Timer>>` — nested map of context key -> peer ID -> expiry Timer. Not part of Riverpod state; managed internally for auto-expiry.

### setTyping(key, peerId)

Marks a peer as typing in the given context.
1. Cancels any existing timer for this peer in this context (prevents stale expiry from firing).
2. Adds `peerId` to the Set for `key` in state.
3. Sets a 5-second expiry `Timer`. When it fires, calls `clearTyping(key, peerId)`.

Each typing indicator event from the network resets the 5-second window. If no new event arrives within 5 seconds, the indicator auto-clears.

### clearTyping(key, peerId)

Removes a single peer's typing indicator.
1. Cancels and removes the timer for this peer.
2. Removes `peerId` from the set for `key`.
3. If the set becomes empty, removes the key entirely from state.

### clearContext(key)

Clears ALL typing indicators for a context (e.g., when switching channels).
1. Cancels all timers for the context key.
2. Removes the key from the timer map and from state.

### Ephemeral Nature

Typing state is purely ephemeral — no DB persistence, no sync. It's driven entirely by incoming typing indicator network events. The 5-second auto-expiry ensures stale indicators don't linger even if a "stopped typing" event is lost.

---

## pinnedProvider — Pinned Messages

**File:** `lib/src/core/providers/pinned_provider.dart`
**Provider:** `pinnedProvider` — `NotifierProvider<PinnedNotifier, Map<String, List<String>>>`
**State shape:** `Map<String, List<String>>` where key is `"serverId:channelId"` and value is an ordered list of pinned message IDs.

### loadPins(serverId, channelId)

1. Calls `crdt_api.getPinnedMessages(serverId, channelId)` — FFI into the CRDT layer to read pinned message IDs from server state.
2. Replaces the list for this channel in state.
3. On failure, prints debug message.

### applyPin(serverId, channelId, messageId)

Called from a pin event handler.
1. Checks if `messageId` is already in the list (deduplication).
2. If not, appends it to the list.

### applyUnpin(serverId, channelId, messageId)

Called from an unpin event handler.
1. Filters out the `messageId` from the list.
2. If the list becomes empty, removes the key from state entirely.

### Data Source

Pinned messages are stored in the CRDT-managed `ServerState`, not in the message DB. The `crdt_api.getPinnedMessages()` call reads from the CRDT layer, which is synchronized across all server members via the CRDT sync protocol. Pin/unpin operations are CRDT operations that propagate to all members.

---

## MessageText — Message Text Parser and Renderer

**File:** `lib/src/ui/chat/message_text_parser.dart`
**Widget:** `MessageText` (StatelessWidget)
**Helper:** `buildMessageText()` (top-level function, convenience wrapper)

### Purpose

Parses message text containing lightweight markup into styled Flutter `InlineSpan` trees for rendering. Used by both DM and channel message bubbles.

### Supported Markup

| Syntax | Rendering |
|---|---|
| `**bold**` or `__bold__` | Bold (FontWeight.w700) |
| `*italic*` or `_italic_` | Italic (FontStyle.italic) |
| `~~strikethrough~~` | Strikethrough (TextDecoration.lineThrough) |
| `` `inline code` `` | Mono font, 13px, background pill with border |
| ` ```code blocks``` ` | Full-width container, mono font, background + border, multi-line |
| `\|\|spoiler\|\|` | Hidden text (tap to reveal/hide) |
| `http(s)://` or `hollow://` URLs | Clickable, accent-colored, underlined |
| `@everyone` | Highlighted mention pill (accent background + bold) |
| `@displayName` | Highlighted mention pill, longest-match against `memberNames` set |

### MessageText Widget

**Constructor props:**
- `text` (String, required) — raw message text
- `baseStyle` (TextStyle?) — override base text style; defaults to `HollowTypography.body` with `hollow.textPrimary` color
- `suffixSpans` (List<InlineSpan>?) — additional spans appended after parsed content (used for edited indicators, etc.)
- `memberNames` (Set<String>?) — set of display names for @mention matching

**Build logic (two-phase tokenize + render with LRU cache):**
1. Checks if text contains triple-backtick code blocks via `_codeBlockPattern` (static final `RegExp`).
2. Tokenizes the text into a `List<_Token>` via `_cachedTokenize()`. Tokens are a pure-data intermediate representation (no widgets, no closures) keyed by `(text.hashCode ^ memberNames hash)` in a 200-entry LRU cache (`_tokenCache`). Cache hits skip all regex/parsing work.
3. Converts tokens to `InlineSpan` widgets via `_tokensToSpans()` — a cheap loop that applies theme colors, gesture callbacks, and styles. This runs on every build but does no parsing.
4. Code blocks are handled as `_TokenKind.codeBlock` tokens, rendered as `Container` widgets with mono font.

### buildMessageText(text, context, {baseStyle?, suffixSpans?, memberNames?})

Top-level convenience function that creates and returns a `MessageText` widget.

### _tokenize(text, {depth, memberNames})

Core recursive tokenizer. Returns `List<_Token>` (pure data, safely cacheable).

**Recursion depth limit:** 10 levels. Beyond that, returns plain `TextSpan`.

**Parsing order (priority):**

1. **URL detection** — checked FIRST, before any markup. Uses `_looksLikeUrlStart()` for fast prefix check, then matches against `_inlineUrlRegex`. URLs are rendered as `WidgetSpan` containing a `GestureDetector` + `MouseRegion` with click cursor. Tapping opens the URL via `url_launcher` in external application mode. This ordering prevents URLs containing underscores/asterisks (e.g., Wikipedia links) from being mis-parsed as italic/bold.

2. **@mentions** — checks for `@` character. Matches `@everyone` literally, or longest-match against `memberNames` set. Rendered as a `WidgetSpan` with a pill background (`accent` at 15% alpha, 3px border radius) and bold accent-colored text.

3. **Bold** (`**...**`) — finds opening `**`, searches for closing `**`. Content between is recursively parsed with `FontWeight.w700` added to style.

4. **Strikethrough** (`~~...~~`) — same pattern, applies `TextDecoration.lineThrough`.

5. **Spoiler** (`||...||`) — rendered as a `WidgetSpan` containing `_SpoilerText` stateful widget (see below).

6. **Inline code** (`` `...` ``) — rendered as a `WidgetSpan` with background container, border, mono font at 13px.

7. **Italic** (`*...*` or `_..._`) — single asterisk checks that next char is not also `*` (to avoid consuming bold). Single underscore additionally requires word boundary: must be preceded by space (or start of string) and followed by space (or end of string), preventing mid-word underscores in URLs/identifiers from triggering italic.

8. **Plain text** — any character not matching the above is buffered and flushed as a `TextSpan`.

### _looksLikeUrlStart(text, start)

Fast check: first character is `h`/`H`, and lowercase substring starting at `start` begins with `http://`, `https://`, or `hollow://`. Avoids running the full regex on every character.

### _inlineUrlRegex

`RegExp(r'(?:https?|hollow)://[^\s<>"' "'" r')\]}]+')` — matches URLs starting with `http://`, `https://`, or `hollow://`, continuing until whitespace or certain delimiter characters.

### _findClosing(text, marker, from)

Finds the next occurrence of a single-character `marker` starting from `from`. Returns -1 if the closing marker is immediately at `from` (prevents empty matches like `**`).

### _flushBuffer(buffer, spans, style)

If the StringBuffer has content, creates a `TextSpan` with the buffered text and the current style, adds it to the spans list, and clears the buffer.

### _openUrl(url)

Parses the URL string, launches via `url_launcher` with `LaunchMode.externalApplication`. Silently catches errors.

### _SpoilerText Widget

**File:** `lib/src/ui/chat/message_text_parser.dart` (private class)
**Type:** `StatefulWidget`

Renders spoiler text that is hidden by default and toggles on tap.

**Props:** `text`, `style`, `hollow`

**State:** `_revealed` (bool, default false)

**Rendering:**
- **Hidden:** Background color = `hollow.textSecondary` (solid opaque), text color = `Colors.transparent`. The text is present but invisible; the container's background covers it.
- **Revealed:** Background color = `hollow.elevated`, text color = `hollow.textPrimary`.
- Tap toggles `_revealed`. Uses `AnimatedContainer` with 200ms duration for smooth color transition.
- Container has 4px horizontal and 1px vertical padding with 3px border radius.

### _buildWithCodeBlocks(text, pattern, style, hollow, suffixSpans)

Handles messages containing triple-backtick code blocks.
1. Iterates all regex matches for ` ```(\w*)\n?([\s\S]*?)``` `.
2. Text before each code block is parsed inline and added as a `Text.rich` widget.
3. Each code block is rendered as a full-width `Container` with `hollow.background` fill, `hollow.border` border, 6px border radius, 8px padding, mono font at 13px. Trailing newline is stripped from code content.
4. Text after the last code block is parsed inline, with `suffixSpans` appended to the final segment.
5. If the result is a single widget, returns it directly. Otherwise wraps in a `Column` with `CrossAxisAlignment.start`.
6. The first capture group `(\w*)` captures the optional language identifier after the opening backticks, but it is currently unused (no syntax highlighting).

---

## Event Flow Summary

### DM Message Send/Receive Cycle

1. **User sends:** `chatProvider.sendMessage()` -> FFI `sendMessage()` -> optimistic `ChatMessage` added with Dart timestamp.
2. **Rust processes:** Signs message, persists to SQLCipher, sends over network, emits `MessageSent` event.
3. **Event handler:** Calls `chatProvider.hydrateSignature()` -> overwrites Dart timestamp with Rust's signed timestamp, sets signature + publicKey.
4. **Remote receives:** Rust receives, verifies signature, persists, emits `DirectMessage` event.
5. **Event handler:** Calls `chatProvider.receiveMessage()` -> adds to in-memory state.

### Channel Message Send/Receive Cycle

1. **User sends:** `channelChatProvider.sendMessage()` -> FFI `sendChannelMessage()` -> optimistic `ChannelChatMessage` added.
2. **Rust processes:** Signs, persists, broadcasts via MLS, emits `ChannelMessageSent` event.
3. **Event handler:** Calls `channelChatProvider.hydrateSignature()`.
4. **Remote receives:** Rust receives via MLS, verifies, persists, emits `ChannelMessage` event.
5. **Event handler:** Calls `channelChatProvider.receiveMessage()`.

### Edit/Delete Cycle (both DM and Channel)

1. **User edits/deletes:** `editMessage()`/`deleteMessage()` -> direct FFI call.
2. **Rust processes:** Persists change, broadcasts, emits event.
3. **Event handler:** Calls `applyEdit()`/`applyDelete()` -> modifies/removes from in-memory state.
4. No optimistic update — UI waits for the event round-trip.

### Reaction Cycle (both DM and Channel)

1. **User reacts:** `addReaction()`/`removeReaction()` -> client-side limit check (3 distinct emoji per user per message) -> FFI call.
2. **Rust processes:** Persists, broadcasts, emits event.
3. **Event handler:** Calls `applyAddReaction()`/`applyRemoveReaction()`.
4. No optimistic update — UI waits for the event round-trip.

### History Load Cycle

1. **Channel opened:** `channelChatProvider.loadHistory()` fires `requestChannelSync()` (non-blocking), then loads from DB.
2. **Sync completes:** `MessageSyncCompleted` event -> `channelChatProvider.mergeFromDb()` (preserves live messages).
3. **DM opened:** `chatProvider.loadHistory()` loads from DB only (no sync request for DMs).

### State Mutation Pattern

All state mutations follow the same immutable-update pattern:
1. Copy the outer map: `Map.of(state)`
2. Copy the inner list: `List<T>.from(current)`
3. Modify the copy (add/remove/replace element)
4. Assign to `state` to trigger Riverpod rebuild

This ensures reference equality checks detect changes and widgets rebuild correctly.
