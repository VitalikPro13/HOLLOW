# Server and Channel Providers — Server State Management

All server/channel state lives in Riverpod providers declared across four files. This document covers every provider, its type, data flow, invalidation triggers, and relationships to other providers.

Source files:
- `lib/src/core/providers/server_provider.dart`
- `lib/src/core/providers/channel_provider.dart`
- `lib/src/core/providers/server_strip_layout_provider.dart`
- `lib/src/core/providers/unread_provider.dart`
- `lib/src/core/providers/sync_progress_provider.dart`
- `lib/src/core/providers/server_avatar_provider.dart`
- `lib/src/core/models/server_info.dart`
- `lib/src/core/models/channel_info.dart`
- `lib/src/core/models/strip_item.dart`

---

## ServerInfo Model

File: `lib/src/core/models/server_info.dart`

Immutable Dart class with `copyWith`. Fields:

| Field | Type | Default | Description |
|---|---|---|---|
| `serverId` | `String` | required | Unique server identifier |
| `name` | `String` | required | Display name |
| `memberCount` | `int` | `0` | Total member count from CRDT state |
| `channelCount` | `int` | `0` | Total channel count from CRDT state |

No `toJson`/`fromJson` — this model is only used in-memory. Rust FFI returns `ServerFfi` from `crdt_api.getJoinedServers()` and the Dart layer maps fields manually.

---

## ChannelInfo Model

File: `lib/src/core/models/channel_info.dart`

Immutable Dart class with `copyWith`. Fields:

| Field | Type | Default | Description |
|---|---|---|---|
| `channelId` | `String` | required | Unique channel identifier |
| `name` | `String` | required | Display name (e.g. "general") |
| `category` | `String?` | `null` | Category grouping name (optional) |
| `channelType` | `ChannelType` | `ChannelType.text` | Enum: `text` or `voice` |
| `visibility` | `String` | `'everyone'` | Who can see the channel: `"everyone"`, `"moderator"`, `"admin"` |
| `posting` | `String` | `'everyone'` | Who can post in the channel: `"everyone"`, `"moderator"`, `"admin"` |

The `ChannelType` enum has two values: `text` and `voice`. The Rust FFI returns `channelType` as a raw string (`"voice"` or anything else defaults to text).

---

## StripItem Model (Sealed Class)

File: `lib/src/core/models/strip_item.dart`

Sealed class with three concrete subtypes for the server strip layout:

### ServerStripItem
- Single field: `serverId: String`
- JSON: `{"type": "server", "id": "<serverId>"}`
- Represents a standalone server icon in the strip

### PendingStripItem (pending joins rung 1, 2026-08-29)
- Single field: `serverId: String`
- JSON: `{"type": "pending", "id": "<serverId>"}`
- A parked join tile: we asked to join a server whose members were all offline, and Rust is holding the
  request until one of them comes back. Carries the server id and nothing else: an invite link is only
  an id, so until a member answers there is no name and no icon for it. Not a real `ServerStripItem`
  because there is no server behind it yet: it is dimmed, not selectable, and swapped IN PLACE for a
  `ServerStripItem` once the join completes (`ServerStripLayoutNotifier.onServerCreated`).

### FolderStripItem
- Fields: `id: String`, `name: String`, `serverIds: List<String>`
- JSON: `{"type": "folder", "id": "<hex-timestamp>", "name": "<name>", "servers": [...]}`
- `copyWith` supports `name` and `serverIds`
- Folder `id` is generated as `DateTime.now().millisecondsSinceEpoch.toRadixString(16)` at creation time
- Default folder name is `"Folder"`

Deserialization: `StripItem.fromJson()` returns `StripItem?` (NULLABLE since `PendingStripItem` landed):
`"folder"` produces `FolderStripItem`, `"pending"` produces `PendingStripItem`, `"server"` or an absent
`type` (pre-existing layouts written before the key existed) produces `ServerStripItem`, and anything
else returns `null`. The `null` case matters: the layout JSON is written by whichever build wrote it
last, so a NEWER client's kind (exactly what `"pending"` was, from an older client's point of view) must
read as "skip this row", never as a mis-typed server whose id then gets pruned as a deleted server.

---

## serverListProvider

```
NotifierProvider<ServerListNotifier, Map<String, ServerInfo>>
```

File: `lib/src/core/providers/server_provider.dart`

The canonical source of truth for which servers the local user has joined. State is `Map<String, ServerInfo>` keyed by `serverId`.

### Initialization
- `build()` returns empty `{}`.
- `ServerListNotifier.loadFromDb()` calls `crdt_api.getJoinedServers()` (Rust FFI), iterates the returned list, maps each to `ServerInfo(serverId, name, memberCount, channelCount, isNsfw, heldOut, restoring)`, and replaces the entire state map.
- `heldOut` (R-CR-19 residual) is Rust's verdict (`ServerFfi.held_out`, `sync_handler::own_listing`): our own fold no longer counts us there, typically after a recovery's settling dropped us. Such a server STAYS listed under its name; read `serverHeldOutProvider(serverId)` (never re-derive it). It opens to `HeldOutServerPane` ("You may no longer be a member of X" + Leave through `confirmLeaveServer`) on the desktop centre (`heldOutPaneForOpenServer`) and the phone's server page, a `held-out-banner` strip in `ServerRecoveryNotices`, and `kHeldOutComposer` in place of the composer (`recoveryComposerBlock`). Nothing is sent to anyone; the Leave drops it locally (`leaves_without_op`), and `confirmLeaveServer` says so (`kHeldOutLeaveMessage`, toast `heldOutLeftToast`). Nothing else of the server shows: the channel sidebar lists no channel or voice room and offers no invite (`ServerInfo.heldOut`), the member panel slot stays closed (both layouts), the phone drops Invite people from its bar and sheet and the chat route's members button and drag; every invite entry hides because an invite would hand out a key the recovery may have retired. The copy names no cause (the app cannot know one). A server with no name reads through `serverNameShown` ("Unnamed server" as a label, "this server" in a sentence). `onServerUpdated` coalesces: one `getJoinedServers` read per burst. Tests `test/widget/held_out_server_test.dart`, `held_out_shell_test.dart` (the real HollowShell, Classic and Dock), `mobile_server_page_test` "a server that no longer counts us", "a channel already open of a held-out server offers no members".
- `restoring` (HOL-SEC-286, R-CR-35) is Rust's verdict (`ServerFfi.restoring`): a recovery hold keeps our seat while our own fold does not count us, and no owner device has told us the restore dropped us. Read `serverRestoringProvider`; everything that hides channels, members and invites for a held-out server reads `serverChannelsWithheldProvider` / `ServerInfo.channelsWithheld` (held out OR restoring), never `heldOut` alone. The same `HeldOutServerPane` shows the restoring copy (`restoringTitle`, `kRestoringDescription`: we WAIT TO LEARN, never "the owner is restoring", since a 0.14.x owner never answers), a `restoring-banner` strip, `kRestoringComposer`, and the leave confirm says the leave waits (`kRestoringLeaveMessage`): Rust keeps it (`leave_pending`), hides the server at once, sends nothing until the outcome. The move to held out or back to member arrives as `ServerUpdated`. Tests `test/widget/restoring_server_test.dart`, `mobile_server_page_test` "a server a restore holds us in opens to the wait, not channels".

### Mutation Methods

**`onServerCreated(serverId, name)`** — called on `ServerCreated` AND `ServerJoined` events. UNCONDITIONALLY inserts the server into the map (keeps real counts if the entry already existed, else optimistic `memberCount: 1`/`channelCount: 1` so the icon appears instantly), then a background `_refreshCountsFromDb()` patches the real member/channel counts via `getJoinedServers()`. This is the RELIABLE list-refresh path — multi-device sibling re-syncs route through `ServerJoined` (not `ServerUpdated`) precisely because this insert never depends on a DB read landing (the `onServerUpdated` DB-read path proved unreliable at surfacing a newly-onboarded server). See `feedback_sibling_server_reannounce_and_device_list_ui` memory.

**`onServerUpdated(serverId)`** — called on `ServerUpdated` network events. Performs a full DB reload via `crdt_api.getJoinedServers()`, finds the matching server by ID. If found, updates the entry. If NOT found (user was kicked or server deleted while offline), removes the entry from state. This is the only mutation path that handles implicit server removal.

**`onServerDeleted(serverId)`** — called on `ServerDeleted` network events. Removes the entry directly.

### Consumer Relationship
- Read by `serverStripLayoutProvider` during reconciliation (`_syncWithServers()` reads `ref.read(serverListProvider)`). Reconciliation runs at `loadLayout` only, so a server that leaves the list mid-session (left elsewhere, a re-asked join) keeps its layout entry until the next launch: the Classic strip and the dock draw NOTHING for a `ServerStripItem` the list does not hold (once a nameless, empty "ghost" tile), and a listed server with an empty name says "Unnamed server".
- Read by `channelListProvider` event handlers to check `selectedServerProvider`
- UI widgets (server strip, server settings, dashboard) watch this provider

---

## selectedServerProvider

```
StateProvider<String?>
```

File: `lib/src/core/providers/server_provider.dart`

Holds the currently selected server ID, or `null` when no server is selected (e.g. user is on the home dashboard or in DMs).

### Critical Batching Requirement
Server switching MUST batch four provider writes atomically in a single synchronous block:
1. `channelListProvider` — set new channels
2. `channelLayoutProvider` — set new layout
3. `selectedServerProvider` — set new server ID
4. `selectedChannelProvider` — set new channel ID

The canonical pattern is in `server_strip.dart:_selectServer`. If these are written across multiple frames, intermediate rebuilds see inconsistent state (e.g. old channels with new server ID).

### Downstream Watchers
- `channelListProvider` event handlers check `ref.read(selectedServerProvider)` to decide whether to apply channel mutations
- `visibleChannelsProvider` watches this
- `canPostInChannelProvider` uses the server ID argument (not this provider directly)

---

## serverSettingsOpenProvider

```
StateProvider<bool>
```

File: `lib/src/core/providers/server_provider.dart`

Boolean toggle for whether the server settings panel is open. When `true`, the settings panel replaces the chat pane in the shell layout. Defaults to `false`.

---

## syncStatusProvider / serverSyncStatusProvider

```
NotifierProvider<SyncStatusNotifier, Map<String, ServerSyncStatus>>
Provider.family<ServerSyncStatus, String>  (convenience)
```

File: `lib/src/core/providers/server_provider.dart`

### ServerSyncStatus Enum
Six states: `idle`, `connecting`, `syncing`, `synced`, `retrying`, `failed`.

### SyncStatusNotifier
State is `Map<String, ServerSyncStatus>` keyed by server ID. Single method:

**`setStatus(serverId, status)`** — immutable copy-and-update. Called by the event handler when Rust emits sync lifecycle events.

### serverSyncStatusProvider (Family)
Convenience `Provider.family<ServerSyncStatus, String>` that watches `syncStatusProvider` and returns the status for a single server, defaulting to `ServerSyncStatus.idle` if no entry exists.

### Transition Flow
Typical lifecycle: `idle` -> `connecting` -> `syncing` -> `synced`. On failure: `syncing` -> `retrying` -> `syncing` (retry succeeds) or `retrying` -> `failed`. The transitions are driven entirely by Rust network events processed in the Dart event handler.

---

## serverMembersProvider

```
FutureProvider.family<List<crdt_api.MemberFfi>, String>
```

File: `lib/src/core/providers/server_provider.dart`

Family provider keyed by server ID. Each invocation calls `crdt_api.getServerMembers(serverId:)` which returns `List<MemberFfi>` from the Rust CRDT store. `MemberFfi` contains fields like `peerId`, `nickname`, role data, and labels.

### Invalidation
This is a `FutureProvider.family` — it caches the result until explicitly invalidated. Invalidation triggers:
- `ServerUpdated` events (the Dart event handler calls `ref.invalidate(serverMembersProvider(serverId))`)
- `RoleChanged` events
- Any CRDT operation that modifies member data

### Downstream Dependents
- `onlineMembersProvider` watches this
- `serverNicknamesProvider` watches this
- `myRoleProvider` and `myPermissionsProvider` are separate FFI calls but are invalidated alongside this provider
- Member panel UI watches this for the member list display

---

## onlineMembersProvider

```
Provider.family<Set<String>, String>
```

File: `lib/src/core/providers/server_provider.dart`

Computes the set of online member peer IDs for a given server. Watches three sources:
1. `peersProvider` — the global map of connected peers
2. `invisiblePeersProvider` — set of peers with invisible status
3. `serverMembersProvider(serverId)` — the member list

Logic: filters members to those whose `peerId` exists in `connectedPeers` AND is NOT in `invisiblePeers`. Returns the resulting `Set<String>`. On `loading` or `error` from the members async, returns empty set `{}`. It never contains US (our own devices never appear in presence), which the file-holder pick in `channel_chat_provider` relies on.

**`onlineMemberCountProvider(serverId)`** (2026-10-06) is the number the "N online · M members" lines show (server settings Overview and the phone's server settings header): the others online plus us, counted the way the member list does (`!invisibleMode`). Before it those lines said "3 online" with all four members online.

---

## myRoleProvider

```
FutureProvider.family<String, String>
```

File: `lib/src/core/providers/server_provider.dart`

Returns the local user's role string for a server (e.g. `"owner"`, `"admin"`, `"moderator"`, `"member"`). Calls `crdt_api.getMyRole(serverId:)` which reads the CRDT store in Rust.

### Invalidation
Invalidated by the Dart event handler on:
- `ServerUpdated` events (the handler invalidates `myRoleProvider(serverId)`)
- `RoleChanged` events that affect the local user

### Downstream Dependents
- Server settings UI reads this to determine what settings tabs/actions to show
- (Since issue #32, `visibleChannelsProvider`/`canPostInChannelProvider` no longer watch this — they read the Rust-computed `meCanSee`/`meCanPost` on ChannelInfo)

---

## myPermissionsProvider

```
FutureProvider.family<int, String>
```

File: `lib/src/core/providers/server_provider.dart`

Returns the local user's permissions bitmask for a server. Calls `crdt_api.getMyPermissions(serverId:)`.

### Permission Bitmask Constants
Defined in the `Permission` class (same file):

| Constant | Bit | Value |
|---|---|---|
| `manageServer` | `1 << 0` | 1 |
| `manageChannels` | `1 << 1` | 2 |
| `manageRoles` | `1 << 2` | 4 |
| (unused, was `manageInvites`) | `1 << 3` | 8 |
| `kickMembers` | `1 << 4` | 16 |
| `sendMessages` | `1 << 5` | 32 |
| `readMessages` | `1 << 6` | 64 |
| `all` | OR of all above | 119 (excludes bit 3) |

Note: bit 3 (`MANAGE_INVITES`) was removed but the bit position is skipped, not reused.

### Invalidation
Same as `myRoleProvider` — invalidated on `ServerUpdated` and `RoleChanged` events.

### Usage Pattern
Consumers do bitwise AND checks: `perms & Permission.sendMessages == 0` means no send permission.

---

## serverNicknamesProvider

```
Provider.family<Map<String, String>, String>
```

File: `lib/src/core/providers/server_provider.dart`

Extracts nicknames from server members. Watches `serverMembersProvider(serverId)`. Returns `Map<String, String>` mapping `peerId -> nickname` for members with non-empty nicknames only. On `loading`/`error`, returns empty map.

Reactivity: auto-updates whenever `serverMembersProvider` is invalidated/refetched since it uses `ref.watch`.

---

## channelListProvider

```
NotifierProvider<ChannelListNotifier, Map<String, ChannelInfo>>
```

File: `lib/src/core/providers/channel_provider.dart`

Holds the channel map for the currently selected server. State is `Map<String, ChannelInfo>` keyed by `channelId`.

### Loading

**`loadForServer(serverId)`** — calls the static `fetchChannels(serverId)` and replaces state. Used during normal server selection. A read that ends after another server was asked for is dropped.

**`serverId`** — whose channels the state is, null until some are loaded. NOT the selected server: a load can be on its way or have failed. `ChannelLayoutNotifier` keeps the same for the layout.

**`failed(serverId)`** — tells those two apart: the last read asked for ended in an error and no list of that server is held. It turning true or false publishes the same channels again, so a watcher rebuilds. `retry(serverId)` clears it and reads again. A list already held outlives a failed re-read.

**`fetchChannels(serverId)`** — static method, callable without a notifier instance. Calls `crdt_api.getServerChannels(serverId:)`, maps each `ChannelFfi` to `ChannelInfo`. Channel type is determined by string comparison: `"voice"` -> `ChannelType.voice`, anything else -> `ChannelType.text`. Returns the map without updating state. This enables batched provider updates (caller can fetch channels and set them atomically with other provider writes).

**`setChannels(channels, serverId:)`** — direct state setter for batched updates. Used by the server-switching code to avoid async gaps between provider writes.

### Event Handlers

**`onChannelAdded(serverId, channelId, name, {channelType})`** — guards with `ref.read(selectedServerProvider)` check — only applies if the event's server matches the currently selected server. Creates a new `ChannelInfo` and adds to state.

**`onChannelRemoved(serverId, channelId)`** — same server guard. Removes the channel from state.

**`onChannelRenamed(serverId, channelId, newName)`** — same server guard. Preserves `category` from the existing entry, creates a new `ChannelInfo` with the updated name.

**`clear()`** — resets state to `{}`. Called when switching away from a server.

### Server Guard Pattern
All three event handlers (`onChannelAdded`, `onChannelRemoved`, `onChannelRenamed`) read `selectedServerProvider` and early-return if the event's server ID does not match. This means channel events for non-selected servers are silently dropped at the provider level. The channel data is still persisted in Rust's CRDT store — it will be loaded when the user switches to that server.

---

## channelLayoutProvider

```
NotifierProvider<ChannelLayoutNotifier, String>
```

File: `lib/src/core/providers/channel_provider.dart`

Holds the channel layout JSON string for the currently selected server. The layout defines the visual ordering and grouping (categories) of channels in the sidebar.

### State Format
A JSON array string. Each element has a `"type"` field. Known types include `"channel"` (with `"channel_id"` field). Default: `"[]"`.

### Methods

**`mutate(serverId, mutator)`** — **the ONLY way to change a layout** (issue #61). It edits the layout and channel list it finds loaded, so it first checks that BOTH are `serverId`'s (`requireLoaded`) and else throws a `FriendlyException` (`kChannelsNotLoaded`, or `kChannelListGone` when the list was closed under the dialog, where trying again can't help) and writes nothing: a layout write reaches every member, and from 0.10.1 to 0.15.2 the split view's right pane wrote the LEFT server's layout into the right server (`ui_channel_sidebar`, "Whose layout an edit writes"). Call it where a dialog shows the failure. A dialog that names a category finds it again with `categoryIndexOf(layout, index, name)`: the list can move under the dialog, and the bare index would hit another category. Everything that edits the layout goes through it: the sidebar's category context menu and the Channels settings editor both call it. It owns three things that must happen together, each of which was a live bug when it was left to call sites:

1. **Normalisation.** `mutator` receives an EFFECTIVE layout (`effectiveLayoutFrom`): the stored layout plus every channel not yet in it, appended in the order the sidebar renders unplaced channels (alphabetical by name), with references to deleted channels dropped. A server that never had an explicit layout has `"[]"`, so without this, appending a category wrote "one category and no channels" — the sidebar drew an empty category while the settings editor, which normalises on read, drew every channel nested under it.
2. **Optimistic publish, before the FFI.** `updateChannelLayout` only QUEUES a CRDT op, so a read-back returns the previous value.
3. **A pending-write guard** (`_pendingServerId` + generation). See below.

**`loadForServer(serverId)`** — calls `fetchLayout(serverId)` and sets state. On error it shows `"[]"`, which counts as NOT loaded (no edit may build on it), or keeps the layout already held for the same server. **Held back while that server has a pending local write**, because server events fire this constantly and the DB still holds the pre-write layout; the guard's end makes it up.

**`fetchLayout(serverId)`** — static method. Calls `crdt_api.getChannelLayout(serverId:)`. Returns the raw JSON string.

**`setLayout(json, serverId:)`** — direct state setter for batched updates, with the server it was read for. Every caller is a "navigate to server X" flow that just read the DB, so a read for the server mid-write is stale by construction and is held back; a read for any other server applies and ends the guard (we are leaving). Leaving `serverId` out is what once made a category created in the sidebar jump back to the top and re-swallow every channel after a server switch.

**`clear()`** — resets to `"[]"`.

### The pending-write guard
A local write holds the guard for ~1.5s (`_endGuard`). Two cases when it ends:
- **No read was held back:** no re-read. The published state IS what was written, so the DB can only be equal to it or behind it.
- **A read was held back:** it is made up now, because it may carry another manager's edit. Until 0.15.2 it was dropped: their edit stayed hidden, and our next edit wrote the old layout over theirs for everyone. A read that answers a layout our guarded writes already replaced (`_replaced`) means the op is still queued in the node; that, a failed read and one that never answers keep ours for another window, five in all (`_guardWindows`), then the DB is believed (someone may have put that layout back). A slow read that started before a write is read again, never applied (`_writeGen`). A read that came in during that last read runs once more. Nothing is read for a server no longer wanted, nor after `clear()`, a rebuild or a dispose.

**Still open:** a second edit of ours INSIDE the guard is built on what we hold, so an edit of theirs from that time is written over; each edit restarts the 1.5s, so someone editing without a pause does not see theirs until they stop. A layout is one last-writer-wins value, so two edits made at the same moment always end as the later one.

Contract tests: `test/channel_layout_mutation_test.dart` (NO FFI, so the write throws and the reload fails — the hostile case the guards exist for) and `test/channel_layout_held_back_test.dart` (what the guard's end reads, app-wide and scoped).

### Batching
Like `channelListProvider`, this provider has a static `fetchLayout` and a `setLayout` to support the atomic server-switching pattern. The server-switching code prefetches both channels and layout, then writes all four providers in one synchronous block.

---

## firstTextChannelInLayout()

```
String? firstTextChannelInLayout(Map<String, ChannelInfo> channels, String layoutJson)
```

File: `lib/src/core/providers/channel_provider.dart`

Standalone function (not a provider) that determines the first text channel in sidebar visual order. Used when auto-selecting a channel on server switch.

### Algorithm
1. Parse `layoutJson` as `List<dynamic>`.
2. Walk items in order. For each item with `type == "channel"`, check if the channel exists in `channels` map and is `ChannelType.text`. If yes, return its ID. Collect all placed IDs in a set.
3. Walk unplaced channels (those in `channels` but not in `placedIds`), sorted alphabetically by name. Return the first text channel found.
4. If no text channel exists at all, return `null`.

This mirrors the sidebar rendering logic: placed channels appear in layout order, then unplaced channels appear alphabetically.

---

## selectedChannelProvider

```
StateProvider<String?>
```

File: `lib/src/core/providers/channel_provider.dart`

Holds the currently selected channel ID, or `null`. Part of the atomic batch during server switching.

---

## lastChannelPerServerProvider

```
StateProvider<Map<String, String>>
```

File: `lib/src/core/providers/channel_provider.dart`

Remembers the last selected channel for each server so switching back restores the user's position. State is `Map<String, String>` mapping `serverId -> channelId`.

### Usage Pattern
When the user selects a channel, the server-switching code writes `lastChannelPerServerProvider[serverId] = channelId`. When switching back to a server, the code checks this map first. If a last-channel exists and is still valid (present in the channel list), it is selected. Otherwise, `firstTextChannelInLayout()` is used as the fallback.

This provider is in-memory only — not persisted to disk. It resets on app restart.

---

## visibleChannelsProvider

```
Provider<Map<String, ChannelInfo>>
```

File: `lib/src/core/providers/channel_provider.dart`

The channels of the selected server this device LISTS: `shownChannels` over `AgeGateState.showsChannel`, THE one list rule (#137) = access (`ChannelInfo.hasAccess`, Rust's whole predicate) and not hidden as NSFW, plus the voice room this device sits in (`ownVoiceRoomProvider`), which stays listed until the person leaves it. `shownServerChannelsProvider(id)` is the same for any server: a surface that names a channel by its id reads that, never `serverChannelsProvider` (guard and allow list in `test/nsfw_channels_test.dart`). `hiddenChannelCount` is the number under a list, `channelToOpen` the one way to pick the channel a server opens on.

Id-only surfaces (counts, levels, notifications, storage rows) ask `AgeGateState.hidesChannel(server, channel)`, the set `AgeGateNotifier.loadChannels` reads from Rust: whole in `load()` (before the unread counts at start), one server on `ServerUpdated`, `SyncCompleted` and `ServerJoined`; a read that a newer one overtook lands nothing. An error is never "nothing hidden": a failed read keeps the last set, and before any read landed (or for a server just joined) every MARKED channel is hidden from the channel lists' own `nsfw`; with those unreadable too, `marksUnread` counts every channel as hidden by id. It is read again every 3 s until it answers, and the counts are taken then. `hiddenChannelsEffectsProvider` (kept alive by the event stream) acts on every move: drops counts and previews, withdraws banners, reloads the lists, recounts from the last read when channels show again, and leaves the room on a phone whose gate closed. `sayChannelHidden` is the one toast of a page that leaves.

`effectiveChannelLevel` / `effectiveUnreadLevel` answer nothing for a hidden channel and NEVER write it into the stored levels: `pushPrefsForRelay` is built from those, and would tell the relay which channel is NSFW.

**Access**: `ChannelInfo.meCanSee` is a Rust-computed field on `ChannelFfi` evaluated with the FULL access predicate (tier ladder + label gates + unexpired temporary grants). Issue #32 DELETED the old Dart role-priority ladder here (and its fail-open on unknown visibility values): **Dart must never re-implement the access ladder** — every consumer reads `meCanSee`/`meCanPost`.

### Dependencies (watched)
1. `channelListProvider` — the full channel map (meCanSee mapped in `fetchChannels`, the only mapping site)
2. `selectedServerProvider` — current server ID

If `selectedServer` is `null`, returns nothing.

Other `meCanSee` consumers: mobile Chats-tab `_buildDisplayItems`, `archiveChannelListProvider`, voice eviction in event_provider, split-view right-pane sidebar, bottom_bar split-pane channel pick, both notification-override lists (restricted channel names must not leak). Grant expiry emits NO event — `myChannelGrantProvider` (watched by both composers) runs a self-invalidating Timer that reloads channels when MY grant lapses.

### Important Note (UPDATED 2026-06-22 — Option B Phase 1 live)
For RESTRICTED text channels (visibility != everyone, non-public) this UI filter is now backed by a real cryptographic boundary: those channels are MLS-encrypted under a per-channel subgroup (`subgroup_id(server, channel)`), so a non-qualifying member never receives a decryptable copy. This provider is still the UI layer (defense-in-depth + what the sidebar shows); the cryptographic enforcement is the subgroup. `Everyone` channels remain on the server-wide group. See `project_per_channel_mls_subgroups` memory.

### Real-time reactivity
`channelListProvider` is reloaded reliably on `ServerUpdated` via `event_provider.dart:_refreshServerState` → `_reloadChannelsWithRetry` (ramp 0/120/400/1000ms, defeats the fire-and-forget CrdtStore DB-write race). `hollow_shell` watches this provider and EVICTS the user (selects the next visible text channel, else home) when the open channel leaves the visible map. NOTE: this provider only tracks the SELECTED server — mobile's Chats tab uses `serverChannelsProvider` (per-server, now invalidated on `ServerUpdated`) + its own role filter instead.

---

## canPostInChannelProvider

```
Provider.family<bool, ({String serverId, String channelId})>
```

File: `lib/src/core/providers/channel_provider.dart`

Determines whether the local user can post in a specific channel. Takes a named record argument with `serverId` and `channelId`. Since issue #32 it simply reads `ChannelInfo.meCanPost` (Rust folds in the posting tier/labels/grants AND the SEND_MESSAGES bit); unknown channel → `true` (historical fail-open; the Rust send gate re-checks). Mute stays a separate signal (`myMuteStatusProvider`) checked at the composers.

### Dependencies (watched)
1. `channelListProvider` — to look up the channel's `meCanPost`

### Logic (ordered)
1. Look up channel in `channelListProvider`. If not found, return `true` (permissive).
2. Check `Permission.sendMessages` bit in permissions. If bit is NOT set, return `false` immediately (role-level block overrides channel mode).
3. Apply channel `posting` mode with same role priority as visibility:
   - `"everyone"` -> `true`
   - `"moderator"` -> priority >= 1
   - `"admin"` -> priority >= 2
   - Default -> `true`

### Usage
The chat input widget watches this provider to disable/enable the message input field and show a "you can't post here" message.

---

## serverStripLayoutProvider

```
NotifierProvider<ServerStripLayoutNotifier, List<StripItem>>
```

File: `lib/src/core/providers/server_strip_layout_provider.dart`

Manages the ordered list of servers and folders displayed in the server strip (the leftmost column in Classic mode, or the top bar in Dock mode).

### Persistence
Uses `storage_api.saveSetting(key: 'server_strip_layout', value: jsonString)` and `storage_api.loadSetting(key: 'server_strip_layout')`. The JSON is an array of `StripItem.toJson()` objects stored in the SQLCipher `app_settings` table.

### Initialization Flow

**`loadLayout()`**:
1. Loads the JSON string from `app_settings` via `storage_api.loadSetting`.
2. If non-null and non-empty, deserializes via `StripItem.fromJson()` and sets state.
3. Always calls `_syncWithServers()` after loading.

### Reconciliation: `_syncWithServers()`

Reads `serverListProvider` to get the set of valid server IDs, then:

1. **Collect layout IDs** — walks all items, collects server IDs from both `ServerStripItem` and `FolderStripItem`.
2. **Remove deleted servers from top-level** — any `ServerStripItem` whose `serverId` is not in `validIds` is removed.
3. **Remove deleted servers from folders** — for each `FolderStripItem`, filters `serverIds` to valid ones. If the folder becomes empty, remove it. If it has exactly one server, dissolve it into a `ServerStripItem`. Otherwise update with filtered list.
4. **Append new servers** — any server ID in `validIds` that is NOT in the layout is appended as a new `ServerStripItem` at the end.
5. **First launch fallback** — if state is empty but servers exist, creates a flat list of `ServerStripItem` for all servers.
6. Saves if any changes were made.

### Mutation Methods

**`reorder(oldIndex, newIndex)`** — standard list reorder with the `if (newIndex > oldIndex) newIndex--` adjustment. Bounds-checked. Saves after.

**`createFolder(serverId1, serverId2)`** — finds both servers as top-level `ServerStripItem`s, removes them, inserts a new `FolderStripItem` at the lower index. Folder ID is hex timestamp. Default name is `"Folder"`. Saves after.

**`addToFolder(folderId, serverId)`** — removes the server from any top-level position or other folders (dissolving folders that drop to 0-1 members), then appends the server ID to the target folder's `serverIds`. Saves after.

**`removeFromFolder(folderId, serverId, insertIndex)`** — removes the server from the folder (dissolving if needed), then inserts a new `ServerStripItem` at the clamped target index. Saves after.

**`renameFolder(folderId, name)`** — finds the folder by ID, calls `copyWith(name:)`. Saves after.

**`reorderInsideFolder(folderId, oldIndex, newIndex)`** — reorders `serverIds` within a folder. Same `newIndex > oldIndex` adjustment. Saves after.

**`onServerCreated(serverId)`** — checks if server already exists anywhere in layout (top-level or inside folders); if so, returns (idempotent). **Pending joins rung 1:** otherwise checks whether a `PendingStripItem` for this `serverId` is already sitting in the layout and, if so, replaces it IN PLACE with a `ServerStripItem` at the same index: the tile the user has been looking at for days turns into the server rather than vanishing and reappearing at the end of the strip. Only when neither exists does it append a fresh `ServerStripItem` at the end. Saves after.

**`onServerDeleted(serverId)`** — removes from top-level, then removes from all folders (with dissolution logic). Saves after.

**`setPendingJoins(Set<String> pendingIds)`** (pending joins rung 1): reconciles the `PendingStripItem` tiles against `pendingIds`: appends a tile for any id not already shown, removes any shown tile whose id is no longer in the set. An id already shown keeps its slot (no reorder on every call). This is the ONE mutation path for pending tiles: `PendingJoinsNotifier` owns the underlying id set (`pendingJoinsProvider`, below) and pushes it here after every change, so the strip can never disagree with the rows Rust holds. Saves after.

### Utility

**`allServerIds()`** — returns `Set<String>` of all server IDs across top-level items and folder contents. Used for reconciliation checks. Deliberately does NOT count `PendingStripItem`s: a pending join is not a server we are in, and counting it here would let it be pruned by `_syncWithServers()` as a "deleted server that isn't in `serverListProvider`".

### Folder Dissolution Rule
Folders are automatically dissolved (converted back to standalone `ServerStripItem`) whenever their member count drops to 1 or 0. This happens in `_syncWithServers()`, `addToFolder()`, `removeFromFolder()`, and `onServerDeleted()`.

---

## pendingJoinsProvider / awaitingSetupProvider (pending joins rung 1, 2026-08-29)

```
NotifierProvider<PendingJoinsNotifier, Map<String, PendingJoinInfo>>
NotifierProvider<AwaitingSetupNotifier, Set<String>>
```

Files: `lib/src/core/providers/pending_join_provider.dart`, `lib/src/core/models/pending_join_info.dart`

A join into a server whose members were all offline no longer fails after 15s: Rust PARKS it instead,
the request is persisted and answered whenever a member finally comes back, which can be days.

### PendingJoinInfo (model)
Mirrors Rust's `PendingJoinFfi` row. `serverId` (the only identity a parked join has, no name, no icon
until a member answers), `requestedAt` (Unix ms, doubles as the wire nonce), `state` (`'pending'` /
`'rejected'`, kept as Rust's raw string so the two sides can never drift over an enum name), `reason`
(empty while pending; rendered through `pendingJoinReasonText()`). `isRejected` convenience getter.

**Joining (b15-joinfix, 0.15).** A third, Dart-only state `'joining'` (`isJoining`, never persisted,
never from Rust): every invite join (the chat card, a `hollow://` link, the paste dialog) goes through
`joinServerFromInvite(read, ...)`, which adds the row at the tap (`PendingJoinsNotifier.joining`; a row
Rust already holds stays), moves a phone to its Servers tab, and calls `join_server`; a throw ends it
(`endJoining`, which spares a parked or declined row). The strip, the Dock and the phone row draw it with
a spinner and "Joining server..." / "Waiting for a member to let you in". Rust's answer replaces it:
`ServerJoined` (in place on the strip), `ServerJoinParked` (`park`), a refusal (`markRejected`),
`ServerJoinFailed`/`TwitchJoinRejected` (`endJoining`). On a phone whose gate is closed `applyServerJoined`
keeps the row until Rust lists the server (`_openOnceListed`, which also opens it), or 30 s. A 30 s cap
(`joiningCap`) clears a row nothing answered; every row change cancels it. Tests
`test/pending_join_test.dart` "a Join tap shows a joining tile at once", `test/widget/pending_join_tile_test.dart`
group "joining", `test/age_gate_test.dart` "our join on a closed phone keeps its joining row".


### PendingJoinsNotifier
State: `Map<String, PendingJoinInfo>` keyed by server id. **Synchronous `Notifier`, loaded via `load()`
from `HollowShell._bootstrap` AFTER `startNode`**, never an `AsyncNotifier`-in-`build()` (issue #58: the
strip watches this on the first frame, and a build-time store read races the store open). A failed
`load()` leaves whatever tiles the saved strip layout already restored: the rows live in Rust, and a
transient read error is not a reason to tell the user their join request is gone.

- `load()`: `listPendingJoins()` FFI, replaces the whole map, calls `_syncStrip()`.
- `park(serverId)`: Rust parked a join we just made (`ServerJoinParked` event). Inserts/updates the
  entry (preserves `requestedAt` if one already exists).
- `markRejected(serverId, reason)`: a member answered no (`PendingJoinUpdated{rejected}`).
- `markRequestedAgain(serverId)`: "Request again", a fresh entry with a NEW `requestedAt`, no stale
  reason.
- `remove(serverId)`: the join completed, was discarded, or the row went away
  (`PendingJoinUpdated{admitted|discarded}`).
- `_syncStrip()`: the strip is a VIEW of this map, pushes `state.keys.toSet()` into
  `serverStripLayoutProvider.notifier.setPendingJoins()` after every mutation. ONE mutation path.

### AwaitingSetupNotifier
State: `Set<String>` of server ids we were admitted to whose MLS group has not formed yet. Between
`admitted` and `ready` the server is real, joinable and listed, but a member still has to be online with
us once to add our leaf: the badge is the honest description of holding a server whose traffic we
cannot decrypt yet. RAM only: a restart in that window just drops the flair (the next co-presence
completes the setup either way).

### Event wiring (`event_provider.dart`)
- **`ServerJoinParked { serverId }`** → `onServerJoinParked()`: `pendingJoinsProvider.notifier.park()` +
  an info toast ("Nobody from this server is online. You will be added when a member returns").
- **`PendingJoinUpdated { serverId, state, reason }`** → `onPendingJoinUpdated()`, dispatched on `state`:
  `rejected` → `markRejected` + an error toast; `admitted` → `pendingJoinsProvider.notifier.remove()` THEN
  `awaitingSetupProvider.notifier.add()` (fires just before `ServerJoined`, so the row is gone and the
  flair takes over before the server itself appears); `ready` → `awaitingSetupProvider.notifier.remove()`;
  `discarded` → `pendingJoinsProvider.notifier.remove()`.

### Consumers
`ServerStripLayoutNotifier.setPendingJoins()` (the tile), `ui_server_strip.md` §Pending Join Tile (the
widget + context menu), `ui_mobile.md` §Pending Join Row (the mobile pinned row + sheet).

---

## unreadProvider

```
NotifierProvider<UnreadNotifier, UnreadState>
```

File: `lib/src/core/providers/unread_provider.dart`

Tracks unread message counts for both server channels and DMs. Uses a "last seen message ID" approach stored in SQLCipher `app_settings`.

### UnreadState (Immutable)

Seven maps:

| Field | Key Format | Description |
|---|---|---|
| `channelLastSeen` | `"serverId:channelId"` | Last seen message ID per channel |
| `dmLastSeen` | `"peerId"` | Last seen message ID per DM |
| `channelUnreadCounts` | `"serverId:channelId"` | Current unread count per channel |
| `dmUnreadCounts` | `"peerId"` | Current unread count per DM |
| `channelLatestId` | `"serverId:channelId"` | Latest message ID per channel (for live tracking) |
| `dmLatestId` | `"peerId"` | Latest message ID per DM (for live tracking) |
| `channelMentionCounts` | `"serverId:channelId"` | @mention count per channel (separate from unread) |

All default to empty `const {}`. The `copyWith` method supports all seven fields.

**Instance convenience methods** (for use with `ref.watch(unreadProvider.select(...))`):
- `isChannelUnread(serverId, channelId)` -- `channelUnreadCounts > 0`.
- `channelUnreadCount(serverId, channelId)` -- Raw count.
- `channelMentions(serverId, channelId)` -- Mention count.
- `isDmUnread(peerId)` -- `dmUnreadCounts > 0`.
- `dmUnreadCount(peerId)` -- Raw count.
- `serverUnreadCount(serverId)` -- Sum of all channel counts for a server.
- `serverMentionCount(serverId)` -- Sum of all channel mention counts for a server.

### Notification-Aware Unread Counting

`loadAll()` and `recomputeServerUnread()` respect notification levels via ONE `countUnreadChannelsWithMentions()` Rust FFI call per server. For "Mentions Only" channels, only posts that mention us count as unread, by the one rule of `node/mentions.rs` (wiki `push_notifications`): "@Alex Smith" is not Alex, and a reply counts only when it answers OUR post. For "Nothing" channels, unread is always 0. `recomputeServerUnread()` takes `max(dbCount, existingInMemoryCount)` to preserve hint-based increments. `loadAll()` fills both the unread and the mention counts, so the "@" badge and Home's Mentions survive a restart (until 0.15.2 it dropped the mention counts); the row in Home then says "Mentioned you", since the words themselves (`mentionPreviewProvider`) live in memory only.

`onChannelMessage()` accepts `{bool isMention = false}` to track mentions separately. `markChannelSeen()` clears both unread and mention counts.

### Read state across devices (issue #80, 2026-09-11)

The Rust count is floored by THREE marks, `MAX(seen row ts, app_settings['seen_ts:<key>'], newest own is_mine=1 ts)`, so being last to speak reads the conversation on every device even without sync, and a sibling's mark applies before the rows it covers are backfilled.

- `markDmSeen`/`markChannelSeen` → `_pushReadMarker` (400 ms per-key debounce) → `network_api.syncReadMarker(key, messageId)` → Rust fans one `ReadMarkers` frame to our own ONLINE siblings. Offline siblings get the full snapshot from `on_verified_sibling` (both directions) and from the manual "Sync from this device" responder.
- `NetworkEvent_ReadMarkersReceived` → `event_provider._applyRemoteReadMarkers` → `applyRemoteReadMarkers(markers)`: FFI `storage_api.applyRemoteReadMarkers` applies each through `MessageStore::apply_remote_read_marker` (monotonic by timestamp), then the notifier rewrites `dmLastSeen`/`channelLastSeen` for the ones that moved (an EMPTY `messageId` means only the timestamp mark moved; the pointer stays), drops their in-memory counts and RECOUNTS from the DB (`recomputeDmUnread`, `recomputeServerUnread`). event_provider then retires the in-app card and the mobile OS notification for those conversations.
- Never route a remote marker through `markDmSeen`/`markChannelSeen`: that pushes it back to the sibling that sent it.
- `ChannelMessageReceived` now carries `isOwn`; an own post marks the channel seen and never counts, notifies, or feeds the hint dedup. The hint path compares the sender through `deviceLinkProvider.sameIdentity` (Rust drops own-identity hints too).

Helper methods: `channelMentionCount()`, `serverMentionCount()`, `isChannelMentioned()`.

### Persistence Format
`app_settings` keys:
- `seen:ch:{serverId}:{channelId}` -> last seen message ID for a channel
- `seen:dm:{peerId}` -> last seen message ID for a DM

Only the "last seen" IDs are persisted. Unread counts are computed from DB queries on load and tracked incrementally during runtime.

### Initialization: `loadAll(serverChannels, dmPeerIds)`

Takes a map of `serverId -> List<channelId>` and a list of DM peer IDs. For each:

1. Loads the persisted `seen:ch:` or `seen:dm:` value.
2. If a last-seen ID exists, calls `storage_api.countUnreadChannel(serverId, channelId, lastSeenMessageId)` to count messages after that ID.
3. If NO last-seen ID exists (channel/DM never opened), calls `storage_api.countAllUnreadChannel(serverId, channelId)` or `countAllUnreadDm(peerId)` to count all messages from others.
4. Stores counts > 0 in the state maps.

### Recomputation Methods

**`recomputeServerUnread(serverId, channelIds)`** — re-queries the DB for all channels of a server. Called after message sync completes to catch messages that arrived while offline. Does not modify `channelLastSeen`. **Judged as it lands (#137):** the DB answers later, so levels, the hidden server and the read place are asked again then, and the results go into the state as it is then: a channel hidden meanwhile gets nothing back (its leftover count goes), one read meanwhile stays read, a post that came in is kept. Pass every channel of the server, never a filtered list, or a count that slipped in for a hidden one has nothing to clear it; `notCounted` holds those the fresh list marks before the hidden set heard. `loadAll()` puts the read places into the state FIRST and then runs the same method per server.

**`recomputeDmUnread(peerId)`** — same pattern for a single DM peer. Called after DM sync completes.

### Live Message Handlers

**`onChannelMessage(serverId, channelId, messageId, isCurrentlyViewing)`**:
- If `isCurrentlyViewing` is `true`, immediately calls `markChannelSeen()` (user is looking at this channel).
- Otherwise, increments `channelUnreadCounts[key]` by 1 and updates `channelLatestId[key]` (not for a late post that took its place above the newest row, `above: true`). While viewing, the event arm passes the newest row's id, not the late one's.

**`onDmMessage(peerId, messageId, isCurrentlyViewing)`**:
- Same pattern: auto-mark-seen if viewing, otherwise increment count. `at:` = when it was written: `dmLatestId` takes only a newer one, and a late one is kept apart (`_lateDms`, wiki `providers_chat`).

### Mark-Seen Methods

**`markChannelSeen(serverId, channelId, latestMessageId)`**:
1. Returns early if `latestMessageId` is `null`.
2. Updates `channelLastSeen[key]` with the new ID.
3. Removes the key from `channelUnreadCounts` (clearing unread).
4. Persists via `storage_api.saveSetting(key: 'seen:ch:serverId:channelId', value: latestMessageId)`.

**`markDmSeen(peerId, latestMessageId)`**:
- Same pattern: update `dmLastSeen`, clear `dmUnreadCounts`, persist.
- `late: false` (a send, an arrival or a sync at the bottom, the app or window coming back in front, the self-heal, a file that failed) moves the marker and leaves the count of late posts, which stand above the rows on screen (wiki `providers_chat`). An id older than the marker's own row leaves the marker where it is, and with `late: false` the counts too; when memory does not hold both rows the store decides (`save_app_setting` keeps the newer row, read back by `_tookBack`, which then recounts).
- **A null `latestMessageId` is a NO-OP**, exactly as in `markChannelSeen`. That is why
  `openDmConversation`'s trailing `markDmSeen(peerId, null)` has never actually cleared anything, and why
  anything that only knows a PEER has to resolve a watermark first (below).
- **Called on SEND, not just on view:** `chatProvider.sendMessage` calls `markDmSeen(peerId, messageId)` after adding the sent message. Without this, the `seen:dm:{peer}` pointer never advanced when the local user was the last to speak, so after a restart `recomputeDmUnread` could re-light the unread pill on a conversation where the user's OWN message is the newest (the "self-message unread pill" bug). The Rust counts already filter `is_mine = 0`, so the only missing piece was advancing the seen-pointer on send. `chatProvider.loadHistory` additionally self-heals stale pointers from older builds: if the newest loaded message `isMe`, it calls `markDmSeen` on open. NOT a read-receipt feature.

**`markChannelSeenLatest(serverId, channelId, shownId)`**: the channel twin of `markDmSeenLatest`, behind every "Mark as read" row. `shownId` is `latestIdOf`; null (a channel never opened this session, any channel of a server that is not open) takes the newest stored post, and with no post at all drops the count. A channel with neither a post in memory nor a count is skipped, because each mark is sent to the person's other devices. `markServerRead` skips a channel hidden here as NSFW, judged by the list it just read (`AgeGateState.showsChannel`), so what the person never saw still counts on the day it shows.

**`markDmSeenLatest(peerId)` / `markAllDmsSeen()`** (issue #61 phase 4):
- For surfaces that know only the peer: a DM tile's context menu, and the Home button's "Mark all DMs as read".
- Resolves the newest message id from `dmLatestId` first (live, set by `onDmMessage`), then from the DB via
  `storage_api.loadMessages(peerId, limit: 1)` — a conversation never opened this session has no live entry,
  and one where only late posts came has none either.
- **If neither yields an id, the COUNT is dropped without moving the watermark.** A badge with no message behind
  it is a number the user can never clear by any other means, which is the whole reason the Home row exists.
- `markAllDmsSeen()` loops `dmUnreadCounts.keys` through `markDmSeenLatest` and returns how many conversations it
  touched, so the caller can say so in a toast.

### Query Methods (synchronous, read current state)

| Method | Returns | Description |
|---|---|---|
| `channelUnreadCount(serverId, channelId)` | `int` | Unread count for a specific channel |
| `serverUnreadCount(serverId)` | `int` | Sum of all channel unread counts for a server (iterates keys starting with `serverId:`) |
| `isChannelUnread(serverId, channelId)` | `bool` | Whether count > 0 |
| `isServerUnread(serverId)` | `bool` | Whether any channel in server has unread |
| `dmUnreadCount(peerId)` | `int` | Unread count for a DM |
| `isDmUnread(peerId)` | `bool` | Whether DM has unread |
| `hasAnyDmUnread()` | `bool` | Whether ANY DM has unread (used for badge on Friends tab) |

### Server Unread Aggregation
`serverUnreadCount(serverId)` iterates ALL entries in `channelUnreadCounts` and sums those whose key starts with `"$serverId:"`. This is O(n) over total channels across all servers, but the number is always small.

---

## syncingPeersProvider

```
NotifierProvider<SyncingPeersNotifier, Map<String, Set<String>>>
```

File: `lib/src/core/providers/sync_progress_provider.dart`

Tracks which peer IDs are currently syncing, grouped by server. State is `Map<String, Set<String>>` keyed by server ID, value is set of syncing peer IDs.

### Methods

**`addPeer(serverId, peerId)`** — adds the peer to the server's syncing set. Creates the set if it does not exist.

**`clearServer(serverId)`** — removes the entire server entry (all peers done syncing for that server).

---

## isPeerSyncingProvider

```
Provider.family<bool, String>
```

File: `lib/src/core/providers/sync_progress_provider.dart`

Convenience provider that checks if a specific peer ID is currently syncing in ANY server. Watches `syncingPeersProvider` and returns `true` if any server's peer set contains the given peer ID. Used by the member panel to show sync indicators next to peer names.

---

## syncProgressProvider

```
NotifierProvider<SyncProgressNotifier, Map<String, SyncProgress>>
```

File: `lib/src/core/providers/sync_progress_provider.dart`

Accumulates sync progress per server. State is `Map<String, SyncProgress>`.

### SyncProgress Class
```
receivedCount: int (default 0)
totalCount: int (default 0)
older: Map<String, OlderProgress>  // channel -> {loaded, reached (0..1 or null), at}
```

### Methods

**`updateProgress(serverId, received, total, {olderChannel, reached, done})`** — without `olderChannel` it ACCUMULATES the catch-up's counts (batches from different peers add up per server). With `olderChannel` it REPLACES that channel's fill line (the node sends rows so far, never a delta, and keeps `reached` from going back); `done` removes it.

**`completed(serverId)`** — `MessageSyncCompleted`: the catch-up counts start over, older lines stay (descending pages complete in batches mid-fill; clearing them blinked the line every batch).

**`clearServer(serverId)`** — removes the server entry (`MessageSyncFailed`).

**Older-line ageing.** Any older event of a server refreshes the age of EVERY line of that server: the node fills a server's channels in turn and keeps each line while any page of the server lands, so a channel waiting its turn is not stale. A line untouched for 30 s (`staleOlder`) goes at the next event AND on a one-shot timer armed for the oldest line (a restarted node never sends its `done`; nothing else may arrive). The clock is `SyncProgressNotifier.now` (tests move it). Tests `test/sync_progress_provider_test.dart`.

### Usage
The UI reads `syncProgressProvider[serverId]` to display a progress indicator (e.g. "Syncing 142/500 messages..."). The accumulation pattern means each batch notification adds to the running total rather than replacing it.

---

## serverAvatarProvider

```
NotifierProvider<ServerAvatarNotifier, Map<String, Uint8List>>
```

File: `lib/src/core/providers/server_avatar_provider.dart`

In-memory cache of server avatar bytes. State is `Map<String, Uint8List>` keyed by server ID.

### Methods

**`loadAvatar(serverId)`** — calls `crdt_api.getServerAvatar(serverId:)`. If bytes are non-null and non-empty, caches them in state. If null/empty (no avatar set), removes any existing cached entry for that server (handles avatar removal). **NO-OP while a local write is pending for that server** (see `applyLocalWrite`).

**`loadAll(serverIds)`** — iterates the list and calls `loadAvatar` for each server sequentially. Called on startup after server list is loaded.

**`applyLocalWrite(serverId, bytes?)`** — the ONLY correct refresh after a local `setServerAvatar`/`clearServerAvatar` FFI call (2026-07-17). Those FFIs only QUEUE a `NodeCommand`; the CRDT apply + CrdtStore persist land later, so an immediate `loadAvatar` reads the PREVIOUS avatar (the "second upload applies the first icon" bug). `applyLocalWrite` seeds the cache with the bytes just sent (null = clear), marks the server write-pending so event-driven `loadAvatar` calls can't resurrect stale bytes, and reconciles from the DB after 1.2 s (per-server generation counter — a newer write supersedes an older timer). Never throws; callers fire-and-forget. See memory `feedback_crdt_read_after_write_race`.

### Caching Behavior
- Purely in-memory. No disk cache beyond the CRDT store itself.
- The avatar bytes come from the Rust CRDT store via FFI.
- Invalidation: `ServerUpdated` events call `loadAvatar(serverId)` (event_provider.dart). The CRDT store is the source of truth — except during a pending local write, when the optimistic seed wins.

---

## 0.14 server-scoped providers

- **Relay refusal** (`relay_denial_provider.dart`, 5e2c62ab/874767c6): `relayDeniedServersProvider` (RAM set of server ids and `conf:` ids the relay operator refuses; a new launch asks again), `serverRelayDeniedProvider(serverId)`, `relayLoginDenialProvider` (`account_denied` / `network_denied`, else null). A refused server stays read-only: the composer becomes a notice (reason, Try again = `retry_relay_denial(room)`, Terms of use, Clear messages, Leave server), members show offline, a voice room or meeting in it is left; nothing is deleted. `overallConnectionProvider` gains `refused` ("Refused by this relay", tap opens the dialog, which waits for the App Lock). A refusal counts only for our own servers, pending joins, guest rooms and meetings, never inbox/DM/own-device/forwarder/link/share rooms.
- **Age gate** (`lib/src/core/age_gate.dart`, bef48c7d/5965e6b9): `ageGateProvider` (`AgeGateNotifier`: mode + the hidden set Rust last gave), `serverAgeHiddenProvider(serverId)`: read it at EVERY surface that opens, names, counts or notifies for a server outside the server list (unread counts, badges, mention previews, banners, push taps, Storage, voice rooms). Rust's own filter keeps a hidden server off `serverListProvider` before the first load. A push isolate or a pre-app tap router uses the Rust verdict (`server_age_hidden`, fails closed on a phone). Flagged servers stay off a phone's list until the relay confirms it delivered what it held. Server names carry one NSFW badge.
- **Device proof** (`device_proof_provider.dart`, dcce6b29): `serverRecoveryProvider(serverId)` (the header strip; a failed read shows no banner), `refoldReviewsProvider(serverId)` (owner's Lost devices page; a failed read is an error so the page never looks answered), `restoreChoicesProvider` (polled every 2 s while the chooser is open), `restoreChooserAskProvider` (the shell offers the chooser only once the roster counts the device and the App Lock cover is down, never reopening one the person closed in the same run). All refresh on `ServerUpdated` and app resume.

## Provider Dependency Graph

```
serverListProvider
  |
  +-> serverStripLayoutProvider (_syncWithServers reads serverListProvider)
  +-> serverMembersProvider (family, per server)
  |     +-> onlineMembersProvider (watches members + peersProvider + invisiblePeersProvider)
  |     +-> serverNicknamesProvider (extracts nicknames from members)
  +-> myRoleProvider (family, per server, separate FFI call)
  |     +-> visibleChannelsProvider (watches role + channelListProvider + selectedServerProvider)
  |     +-> canPostInChannelProvider (watches role + permissions + channelListProvider)
  +-> myPermissionsProvider (family, per server, separate FFI call)
  |     +-> canPostInChannelProvider
  +-> serverAvatarProvider (separate, loaded alongside)

selectedServerProvider
  +-> channelListProvider (event handlers guard on selected server)
  +-> visibleChannelsProvider (watches selectedServerProvider)

channelListProvider
  +-> visibleChannelsProvider
  +-> canPostInChannelProvider

channelLayoutProvider (parallel to channelListProvider, both set during server switch)

selectedChannelProvider (set during server switch, used by chat pane)

lastChannelPerServerProvider (in-memory, read during server switch for restore)

unreadProvider (standalone, reads storage_api)

syncStatusProvider -> serverSyncStatusProvider (family convenience)
syncingPeersProvider -> isPeerSyncingProvider (family convenience)
syncProgressProvider (standalone accumulator)
```

---

## Event-Driven Invalidation Summary

The Dart event handler (in `event_provider.dart`) dispatches Rust `NetworkEvent` variants to these providers:

| Network Event | Provider Actions |
|---|---|
| `ServerCreated` | `serverListProvider.onServerCreated()`, `serverStripLayoutProvider.onServerCreated()` |
| `ServerUpdated` | `serverListProvider.onServerUpdated()`, invalidate `serverMembersProvider(id)`, `myRoleProvider(id)`, `myPermissionsProvider(id)`, `serverIsNsfwProvider(id)`, `serverAvatarProvider.loadAvatar()`; ramp-reload `channelListProvider`/`channelLayoutProvider` (selected server) + ramp-invalidate `serverChannelsProvider(id)` (any server, for mobile Chats-tab list) via `_reloadChannelsWithRetry` |
| `ServerDeleted` | `serverListProvider.onServerDeleted()`, `serverStripLayoutProvider.onServerDeleted()` |
| `ChannelAdded` | `channelListProvider.onChannelAdded()` (selected server), invalidate `serverChannelsProvider(id)` (any server) |
| `ChannelRemoved` | `channelListProvider.onChannelRemoved()` (selected server), invalidate `serverChannelsProvider(id)` (any server) |
| `ChannelRenamed` | `channelListProvider.onChannelRenamed()` (selected server), invalidate `serverChannelsProvider(id)` (any server) |
| `SyncStatus` changes | `syncStatusProvider.setStatus()` |
| `SyncProgress` | `syncProgressProvider.updateProgress()`, `syncingPeersProvider.addPeer()` |
| `SyncCompleted` | `syncProgressProvider.clearServer()`, `syncingPeersProvider.clearServer()`, `unreadProvider.recomputeServerUnread()` |
| `MessageReceived` (channel) | `unreadProvider.onChannelMessage()` |
| `MessageReceived` (DM) | `unreadProvider.onDmMessage()` |
| `RoleChanged` | invalidate `myRoleProvider(id)`, `myPermissionsProvider(id)` |
| `ServerJoinParked` (pending joins rung 1) | `pendingJoinsProvider.notifier.park()`, toast |
| `PendingJoinUpdated` (pending joins rung 1) | dispatch on `state`: see `pendingJoinsProvider` §Event wiring above |

---

## Atomic Server Switch Pattern

The canonical server-switching sequence (implemented in `server_strip.dart:_selectServer`):

1. **Prefetch** (async): `ChannelListNotifier.fetchChannels(serverId)` and `ChannelLayoutNotifier.fetchLayout(serverId)` — both are static methods that return data without touching provider state.
2. **Batch write** (synchronous, single frame):
   - `ref.read(channelListProvider.notifier).setChannels(channels, serverId: serverId)`
   - `ref.read(channelLayoutProvider.notifier).setLayout(layout, serverId: serverId)`
   - `ref.read(selectedServerProvider.notifier).state = serverId`
   - `ref.read(selectedChannelProvider.notifier).state = channelId`
3. **Channel selection**: check `lastChannelPerServerProvider` for a remembered channel. If valid, use it. Otherwise call `firstTextChannelInLayout(channels, layout)`.

This pattern prevents intermediate rebuilds where downstream widgets see mismatched state (e.g. old channels with new server ID).
