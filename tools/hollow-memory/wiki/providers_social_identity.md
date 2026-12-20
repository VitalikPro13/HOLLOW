# Social, Identity, and Connection Providers

Covers friends, peers, profiles, identity, per-peer connection status, invisible presence, favourite friends, local nicknames, and ICE configuration. All are Riverpod `Notifier`-based providers living in `lib/src/core/providers/`.

---

## FriendsProvider

**File:** `lib/src/core/providers/friends_provider.dart`
**Provider:** `friendsProvider` — `NotifierProvider<FriendsNotifier, Map<String, FriendInfo>>`

### State Shape

`Map<String, FriendInfo>` keyed by peer ID. Each `FriendInfo` has:

- `peerId` — the friend's peer ID
- `status` — `'pending'` or `'accepted'`
- `direction` — `'outgoing'`, `'incoming'`, or `''` (empty for accepted friends)
- `requestedAt` — epoch timestamp of original request
- `updatedAt` — epoch timestamp of last state change

Initial state is an empty map `{}`.

### Loading from DB

`FriendsNotifier.loadAll()` calls `storage_api.loadFriends()` (Rust FFI — `api/storage.rs:load_friends`, no status filter). The Rust side reads the `friends` table from SQLCipher and returns `Vec<FriendFfi>`. Dart maps each `FriendFfi` into a `FriendInfo` and replaces `state` with the full map.

Called during bootstrap in `hollow_shell.dart:_bootstrap()` after profiles and local nicknames are loaded. Also called after every friend event — the provider does a full reload rather than incremental updates.

After a successful load it also reads `storage_api.waitingFriendRequests()` into `waitingFriendRequestsProvider` (`StateProvider<int>`): how many requests Rust turned away because the pending incoming requests were at their limit (64, or 32 from people we share no server with). Above 0, the Requests list on both surfaces (desktop Friends manager Requests tab, phone Friends tab Received section) shows `kFriendRequestsWaitingNote` ("More requests are waiting. Accept or decline some to make room for them.") under the received rows, via the shared `FriendRequestsWaitingNote`; on desktop it replaces "No requests waiting" when no rows are left, on the phone it keeps the Received header up on its own. The count is Rust RAM only and clears once the share drains, so an answer's own `loadAll()` takes the line away.

### Request Handling

All four operations follow the same pattern: call Rust FFI network command, then `loadAll()` to refresh local state from DB.

- **`sendRequest(peerId)`** — calls `network_api.sendFriendRequest(peerId:)`. Rust saves a `pending/outgoing` row in SQLCipher and sends the request to the peer over the encrypted channel.
- **`acceptRequest(peerId)`** — calls `network_api.acceptFriendRequest(peerId:)`. Rust updates the row to `accepted`, notifies the requesting peer.
- **`rejectRequest(peerId)`** — calls `network_api.rejectFriendRequest(peerId:)`. Rust removes the pending row and notifies the peer.
- **`removeFriend(peerId)`** — calls `network_api.removeFriend(peerId:)`. Rust deletes the friend row and notifies the peer.

All four mutation methods catch, log, and **RETHROW** (2026-07-16 UX sweep) so call sites can toast the failure — a swallow here made every "Friend request sent/accepted" toast lie on a dead node. Every call site awaits inside try/catch; a NEW bare fire-and-forget call would escape to the zone crash handler. `loadAll()` still swallows (hydration, not a user action).

### Friend Events (event_provider.dart dispatch)

Five `NetworkEvent` variants trigger friend state updates. All five call `friendsProvider.notifier.loadAll()`:

- `NetworkEvent_FriendRequestReceived` — incoming request from a peer
- `NetworkEvent_FriendRequestAccepted` — peer accepted our outgoing request
- `NetworkEvent_FriendRequestRejected` — peer rejected our outgoing request
- `NetworkEvent_FriendRemoved` — peer removed the friendship
- `NetworkEvent_FriendRequestsWaitingChanged` — a request was turned away for room after none were waiting, or a fresh relay session forgot the count

On `FriendRemoved`, the event handler also clears the `selectedPeerProvider` if the removed friend was the active chat, and closes the split pane if it was showing the removed friend.

---

## TemporaryNicknameProvider

**File:** `lib/src/core/providers/temporary_nickname_provider.dart`
**Provider:** `temporaryNicknameProvider` — `NotifierProvider<TemporaryNicknameNotifier, TemporaryNicknameState>`

### State Shape

`TemporaryNicknameState` with three fields:
- `status` — `NicknameStatus` enum: `off`, `claiming`, `claimed`, `failed`
- `nickname` — the claimed nickname string (null when off)
- `error` — error string from relay (null on success). Values: `'taken'`, `'invalid'`, `'not_found'`

Initial state: `off`, no nickname, no error. **No persistence** — resets every session.

### Methods

- **`claim(nickname)`** — sets status to `claiming`, calls `network_api.claimNickname()`. Actual state transition happens when `NicknameClaimed`/`NicknameClaimFailed` event arrives.
- **`release()`** — sets status to `off` immediately, calls `network_api.releaseNickname()`.
- **`onClaimed(nickname)`** — event handler, sets `claimed` with nickname.
- **`onReleased()`** — event handler, resets to `off`.
- **`onClaimFailed(error)`** — event handler, sets `failed` with error string.

### Event Wiring (event_provider.dart)

Five new events handled:
- `NetworkEvent_NicknameClaimed` → `onClaimed()`
- `NetworkEvent_NicknameReleased` → `onReleased()`
- `NetworkEvent_NicknameClaimFailed` → `onClaimFailed()`
- `NetworkEvent_NicknameResolveFailed` → debug log only (toast handled by caller)
- `NetworkEvent_RelayDisconnected` (the relay session is gone, not merely suspended) → sibling calls cleared, `deviceLinkSyncProvider.onDisconnected()`, `connectionStatusProvider.onRelayEvent(event)`. A claimed nickname stays claimed (2026-10-06): the node holds it and claims it again on reconnect and every 8 minutes (`nick_claim::NickHold`, wiki `rust_social`); a re-claim someone else took arrives as `NicknameClaimFailed('taken')`.

---

### Favourite Friends Ordering

**File:** `lib/src/core/providers/favourite_friends_provider.dart`
**Provider:** `favouriteFriendsProvider` — `NotifierProvider<FavouriteFriendsNotifier, List<String>>`

State is an ordered `List<String>` of MASTER ids (since 2026-09-25). When non-empty, the FriendsBar displays only these friends in this exact order. When empty, the FriendsBar falls back to showing all accepted friends.

- **Persistence:** JSON-encoded list stored in `app_settings` table under key `'favourite_friends'`. Loaded via `storage_api.loadSetting(key:)` during bootstrap (`_bootstrap` calls `favouriteFriendsProvider.notifier.load()` after friends load).
- **Master-keyed:** every method takes a device OR a master id and resolves it through `deviceLinkProvider.identityOf`. A stored device id beside its master gave the reorderable Friends list two rows with one key and crashed the Friends Manager, so `load()` and every `deviceLinkProvider` change run `_heal()`: `collapseFavourites` collapses device ids to masters, first place kept, and persists if anything changed. Tests: `test/favourite_friends_provider_test.dart`, `test/widget/favourites_device_id_test.dart` (`readStored` / `writeStored` are `@protected` seams for them).
- **Mutations:** `add(peerId)` appends the master to the end, `remove(peerId)` drops it under ANY id it was stored as, `toggle(peerId)` flips membership. All call `_persist()` which writes the JSON array back to `app_settings`.
- **Reorder:** `reorder(oldIndex, newIndex)` does in-place list reorder with standard remove/insert logic (adjusts `newIndex` when moving downward). Persists immediately.
- **Query:** `isFavourite(peerId)` compares masters, so a device id of a starred friend reads true.

### Derived Providers (Performance)

**File:** `lib/src/core/providers/friends_provider.dart`

- **`sortedFriendsProvider`** — `Provider<List<FriendInfo>>`. Watches `friendsProvider`, `peersProvider`, `invisiblePeersProvider`, `profileProvider`, `favouriteFriendsProvider`. Filters accepted friends, sorts by online status (online first) then alphabetical display name. Applies favourites override when favourites are non-empty. Computed once when any dependency changes, shared across all consumers.
- **`pendingFriendCountProvider`** — `Provider<int>`. Watches `friendsProvider`, returns count of incoming pending requests.

These replace inline sorting/filtering that was previously in `FriendsBar.build()`.

---

## PeersProvider

**File:** `lib/src/core/providers/peers_provider.dart`
**Provider:** `peersProvider` — `NotifierProvider<PeersNotifier, Map<String, PeerInfo>>`

### State Shape

`Map<String, PeerInfo>` keyed by peer ID. Each `PeerInfo` (from `lib/src/core/models/peer_info.dart`) has:

- `peerId` — the peer's Ed25519-derived peer ID
- `addresses` — `List<String>` of known relay/network addresses (merged across discoveries)
- `isEncrypted` — `bool`, `true` once an Olm/MLS session is established

Initial state is an empty map `{}`.

### PeerInfo Model

**File:** `lib/src/core/models/peer_info.dart`

Simple immutable data class with `copyWith` support. Fields: `peerId`, `addresses` (default `[]`), `isEncrypted` (default `false`).

### Peer Discovery

`PeersNotifier.addPeer(peerId, addresses)` is called from `event_provider.dart` on `NetworkEvent_PeerDiscovered`. Logic:

1. If the peer already exists, merges the new addresses with existing (using `Set` union to deduplicate, then converts back to `List`).
2. Preserves existing `isEncrypted` flag if the peer was already known.
3. Creates a new `PeerInfo` with merged addresses and replaces the map entry.

This means peers accumulate addresses across multiple discovery events without losing encryption status.

### Peer Expiry / Disconnection

Two removal paths:

- **`NetworkEvent_PeerExpired`** — peer went offline (gossip/keepalive timeout). Calls `peersProvider.notifier.removePeer(peerId)` + `invisiblePeersProvider.notifier.removePeer(peerId)` + disconnects WebRTC. Does NOT clear `selectedPeerProvider` (friends stay visible offline).
- **`NetworkEvent_PeerDisconnected`** — clean disconnect from WS room. Calls `peersProvider.notifier.removePeer(peerId)` + `invisiblePeersProvider.notifier.removePeer(peerId)` + `connectionStatusProvider.notifier.onPeerDisconnected(peerId)` + disconnects WebRTC, call, and voice channel state.

`removePeer(peerId)` creates a copy of the map, removes the entry, and replaces `state`.

`clearAll()` sets `state = {}`. Called on `NetworkEvent_RoomCleared`.

### Encryption Marking

`markEncrypted(peerId)` is called from `event_provider.dart` on `NetworkEvent_SessionEstablished`. Looks up the existing `PeerInfo`, calls `copyWith(isEncrypted: true)`, replaces the map entry.

### Online/Offline Determination

A peer is online if it exists in the `peersProvider` map (was discovered and not yet expired/disconnected). A peer is considered offline if it is NOT in the map. Friends remain visible in the UI when offline — the `selectedPeerProvider` is never cleared on peer removal.

---

## InvisiblePeersProvider

**File:** `lib/src/core/providers/peers_provider.dart` (same file as PeersProvider)
**Provider:** `invisiblePeersProvider` — `NotifierProvider<InvisiblePeersNotifier, Set<String>>`

### State Shape

`Set<String>` of peer IDs that are currently set to invisible status.

### Tracking

- **`setInvisible(peerId)`** — adds the peer ID to the set. Called from `event_provider.dart` on `NetworkEvent_PeerStatusChanged` when `status == 'invisible'`.
- **`setOnline(peerId)`** — removes the peer ID from the set. Called when `status != 'invisible'` (i.e., the peer switched back to online).
- **`removePeer(peerId)`** — removes from set. Called on `PeerExpired` and `PeerDisconnected` events (cleanup — peer is gone entirely, no longer relevant to track their visibility).

### Relationship to InvisibleModeProvider

`invisiblePeersProvider` tracks OTHER peers that are invisible. The user's OWN invisible mode is managed by `invisibleModeProvider` (in `settings_provider.dart`), which is a `Notifier<bool>` loaded during bootstrap and toggled via `network_api.setInvisible(invisible:)`.

---

## ProfileProvider

**File:** `lib/src/core/providers/profile_provider.dart`
**Provider:** `profileProvider` — `NotifierProvider<ProfileNotifier, Map<String, UserProfile>>`

### State Shape

`Map<String, UserProfile>` keyed by peer ID. Each `UserProfile` (Rust FFI struct from `api/storage.rs`) has:

- `peerId` — peer ID string
- `displayName` — user-chosen display name (can be empty)
- `status` — short status text (e.g., "Available")
- `aboutMe` — bio/about section text
- `updatedAt` — epoch timestamp of last profile update
- `avatarBytes` — **always null** (light load, blobs managed by `avatarProvider`)
- `bannerBytes` — **always null** (light load, blobs managed by `bannerProvider`)
- `twitchUsername` — linked Twitch handle

### Loading and Caching

`ProfileNotifier.loadAll()` calls `storage_api.getAllProfilesLight()` (Rust FFI — `api/storage.rs:get_all_profiles_light`). Reads all rows from the `user_profiles` table in SQLCipher **without avatar/banner BLOB columns** and returns `Vec<UserProfile>` with `avatarBytes: None, bannerBytes: None`. Dart maps them into a `Map<String, UserProfile>` keyed by `peerId` and replaces `state`.

Called during bootstrap in `hollow_shell.dart:_bootstrap()` after node start, before friends list load. This means profiles are available in memory before the FriendsBar renders.

### Single Profile Reload

`ProfileNotifier.reloadProfile(peerId)` calls `storage_api.getProfileLight(peerId:)` which queries SQLCipher for a single peer's metadata (no blobs). If found, merges it into the existing state map with spread + override: `state = {...state, peerId: profile}`. Called from `event_provider.dart` on `NetworkEvent_ProfileUpdated`. The event handler also invalidates `avatarProvider` and `bannerProvider` caches for the affected peerId.

## AvatarProvider

**File:** `lib/src/core/providers/avatar_provider.dart`
**Provider:** `avatarProvider` — `NotifierProvider<AvatarNotifier, Map<String, Uint8List>>`

Lazy avatar cache. Same pattern as `ServerAvatarNotifier`. Avatars are loaded on-demand when `HollowAvatar` mounts — calls `storage_api.getAvatar(peerId:)` which fetches only the avatar BLOB column from SQLCipher.

**Deduplication:** `_loading` Set prevents duplicate in-flight FFI calls for the same peerId.

**`invalidate(peerId)`** — removes cached entry and clears loading flag. Called from event handler on `ProfileUpdated`.

**Byte IDENTITY is preserved across reloads** (2026-08-22). `loadAvatar` returns the fresh bytes through `reuseIfUnchanged(_lastAvatar, peerId, bytes)` (defined in `banner_provider.dart`), which hands back the PREVIOUS `Uint8List` instance when the content is unchanged. `invalidate` deliberately does NOT clear that cache — recognising unchanged bytes is the entire point. Reason: `AnimatedGifImage` re-decodes on `!identical(old.bytes, widget.bytes)` (it cannot compare megabytes per rebuild), and `ProfileUpdated` invalidates these caches on EVERY profile save whether or not the media changed. See memory `feedback_reload_unchanged_bytes_identity`.

## BannerProvider

**File:** `lib/src/core/providers/banner_provider.dart`
**Provider:** `bannerProvider` — `FutureProvider.family<Uint8List?, String>`

Lazy banner loading per peer. Calls `storage_api.getBanner(peerId:)`. Used by profile card popup, DM profile header, and user settings dialog. Invalidated via `ref.invalidate(bannerProvider(peerId))` on `ProfileUpdated`.

Returns through `reuseIfUnchanged` (defined here, shared with `avatarProvider`) so an unchanged banner keeps its instance. Without it, saving a profile made a 1.1 MB animated GIF banner re-decode from scratch and the settings preview sat on its gradient placeholder for seconds — which read as "the save wiped my banner". Nothing was ever lost. See memory `feedback_reload_unchanged_bytes_identity`.

## AvatarFrameProvider (issue #54)

**File:** `lib/src/core/providers/avatar_frame_provider.dart`
**Provider:** `avatarFrameProvider` — `NotifierProvider<AvatarFrameNotifier, Map<String, Uint8List>>`

Avatar-frame ART, keyed by FRAME ID (not peer). The profile carries only the ID; built-in `b:<hue>` frames are procedural and never reach this cache.

- `ensure(id, peerHint:)` — safe to call from `build` (defers the FFI). Reads `getEmoteBytes`, and on a miss calls `requestAssetOnce(id, kind: 'frame', peerHint:)` with the owner's MASTER.
- **Negative cache `_awaiting`** — a hash we asked for and have not got. Without it every rebuild of every avatar wearing an unpulled frame fires a fresh SQLCipher query across the FFI (the same hole `avatarProvider` closed with `_missing`).
- `onAssetsReceived(hashes)` — from `EmoteAssetsReceived`, re-reads anything ours.
- `onProfileUpdated(peerId)` — the rail asks ONCE per session, so a frame whose owner was offline would stay blank forever; a fresh profile announce is the reconnect signal to clear the request marker and retry.
- `seed(id, bytes)` — puts freshly authored art straight in, so the picker and settings preview paint without a round trip through the blob store.

### Profile Update Propagation

`ProfileNotifier.updateMyProfile(displayName, status, aboutMe, avatarBytes, bannerBytes, showcaseBoard, showcaseAssets, avatarFrame)` calls `network_api.updateProfile(...)`. `avatarFrame` carries the same three-state semantics as `showcaseBoard`: null = unchanged, `''` = clear, else the frame ID. The Rust side:
1. Saves the profile to SQLCipher locally.
2. Broadcasts the profile to all connected peers.
3. Emits `NetworkEvent_ProfileUpdated` for our own peer ID, which triggers `reloadProfile` to update the Dart cache.

`avatarBytes`/`bannerBytes` semantics: `null` = no change, empty `Uint8List` = clear the image, non-empty = set new image.

### Display Name Resolution

Five helper functions (NOT in the notifier, exported as free functions):

**`displayNameFor(profiles, peerId)`** — Takes the full profiles map. Resolution order: local nickname → profile displayName → truncated peer ID. Delegates to `displayNameForPeer`.

**`displayNameForPeer(profile, peerId)`** — Takes a single `UserProfile?` instead of the full map. Preferred with `ref.watch(profileProvider.select((p) => p[peerId]))` to avoid rebuilding when unrelated profiles change. Same resolution order as above.

**`serverDisplayNameFor(profiles, peerId, {nickname})`** — Server context variant: server nickname → falls through to `displayNameFor`.

**`serverDisplayNameForPeer(profile, peerId, {nickname})`** — Single-profile variant for server context.

**`publicNameForPeer(profile, peerId, {nickname})`** — The name everyone knows: server nickname → profile displayName → short peer ID, never the local nickname. **Any text or frame that leaves the device uses this** (what a mention picker and the user menu's Mention write into the composer, the stream overlay's names, our name in a meeting's handshakes). The four above are for our own screen only: the pickers used to write the local nickname, which posted it to the whole server (fixed in lg-push35; `private_nickname_mention_test.dart`).

### Performance: .select() Pattern

Most widgets should use the single-profile variants with `.select()`:
```dart
final profile = ref.watch(profileProvider.select((p) => p[peerId]));
final name = displayNameForPeer(profile, peerId);
```
Only use the full-map variants (`displayNameFor`) in list builders that iterate multiple peerIds.

### Local Nicknames Integration

**File:** `lib/src/core/providers/local_nickname_provider.dart`
**Provider:** `localNicknameProvider` — `NotifierProvider<LocalNicknameNotifier, Map<String, String>>`

Purely local, never synced. Maps peer_id to a user-chosen nickname. Stored in `app_settings` table under key `'local_nicknames'` as JSON. Loaded during bootstrap via `localNicknameProvider.notifier.loadAll()`.

A static reference `_localNicknames` in `profile_provider.dart` is kept in sync via `setLocalNicknamesRef()`. This avoids passing `localNicknameProvider` state through every `displayNameFor()` call site. It is synced from three places:
1. Inside `LocalNicknameNotifier.loadAll`/`setNickname`/`clearNickname` themselves (the source of truth) — so the static is fresh on EVERY platform the moment a nickname changes, regardless of which shell is mounted. (Previously the sync was ONLY in `hollow_shell.dart`'s listener, so on MobileShell a nickname edit went stale until a tab switch.)
2. During bootstrap after `loadAll()` completes.
3. In the desktop shell via `ref.listenManual(localNicknameProvider)`.

**Live rebuild caveat:** a fresh static is necessary but NOT sufficient for an instant UI rebuild — a widget calling `displayNameFor` must also be WATCHING something that changes. A nickname edit doesn't touch `profileProvider`, so widgets that must update live (e.g. the mobile chat header title) add `ref.watch(localNicknameProvider)`.

**Profile card "real name" subtitle:** a card showing "local nickname on top + the friend's real name below" must compute the subtitle from RAW `profile.displayName` (fallback short peer ID), NOT `displayNameFor()` — the latter prefers the local nickname and would duplicate the top line.

---

## IdentityProvider

**File:** `lib/src/core/providers/identity_provider.dart`
**Provider:** `identityProvider` — `NotifierProvider<IdentityNotifier, IdentityState>`

### State Shape

`IdentityState` is an immutable class with `copyWith`:

- `peerId` — `String?`, the Ed25519-derived peer ID (format: `12D3KooW...` base58-encoded multihash)
- `mnemonic` — `String?`, the 24-word BIP-39 phrase. Only present on FIRST creation. `null` on subsequent loads.
- `isLoaded` — `bool`, `true` once identity load succeeds
- `error` — `String?`, error message if load/restore failed

Initial state: all `null`, `isLoaded = false`.

### Startup Flow

`IdentityNotifier.load()` is called early in `hollow_shell.dart:_bootstrap()`:

1. **Check existing identity:** Before `load()`, bootstrap calls `storage_api.hasIdentity()` to check if `identity.key` exists on disk.
2. **First launch:** If no identity exists, shows the welcome dialog. User can create new or restore from mnemonic/backup.
3. **Load or create:** `load()` reads `identityServiceProvider` (thin wrapper around Rust FFI) and calls `identityService.loadOrCreateIdentity()`.
4. **Rust side (`identity/keys.rs:load_or_create_identity`):**
   - If `identity.key` file exists at `~/.hollow/identity.key` (or `%APPDATA%/hollow/identity.key`): reads protobuf-encoded keypair, returns `IdentityData` with `mnemonic: None`.
   - If no file: generates 256-bit entropy via `getrandom`, creates BIP-39 mnemonic (24 words), derives Ed25519 keypair via `NativeKeypair::from_mnemonic()` (first 32 bytes of BIP-39 seed), saves keypair to disk, returns `IdentityData` with `mnemonic: Some(phrase)`.
5. **Open message store:** After identity loads, `storageService.openMessageStore()` opens the SQLCipher database (keyed from the identity).
6. **State update:** Sets `peerId`, `mnemonic` (if new), `isLoaded = true`.
7. **Mnemonic dialog:** If `mnemonic` is non-null (first creation), bootstrap shows `MnemonicDialog`: the phrase once, then three random words typed back, then `identityProvider.forgetMnemonic()`. It is never written anywhere (design ID-1, HOL-SEC-076).

### Mnemonic Availability

- **First-time:** `mnemonic` is non-null. Displayed once in `MnemonicDialog`, checked by three words, then forgotten. Settings can only CHECK a typed phrase (`roster_api.checkRecoveryPhrase`), never show it. An identity from before 0.12 still holds the phrase it stored as `recovery_mnemonic`: `storedPhraseForUpgrade()` feeds `showPhraseUpgradeDialog` once, and confirming it signs the first recovery and erases it.
- **Restored from mnemonic:** `restoreFromMnemonic(phrase)` calls `identityService.restoreIdentityFromMnemonic(phrase:)`. Rust parses the mnemonic, derives the keypair, saves to disk, returns with `mnemonic: Some(phrase)`.
- **Subsequent loads:** `mnemonic` is `null`. The keypair file on disk does NOT contain the mnemonic — it's a one-time backup responsibility.

### Peer ID Derivation (Rust)

**Files:** `rust/hollow_core/src/identity/native_identity.rs`, `rust/hollow_core/src/identity/keys.rs`

1. BIP-39 mnemonic (24 words, 256-bit entropy) is generated or parsed.
2. `Mnemonic::to_seed("")` produces 64-byte seed (empty passphrase).
3. First 32 bytes become the Ed25519 `SigningKey` (via `ed25519-dalek`).
4. Peer ID is derived from the public key via:
   - 36-byte protobuf public key encoding: `[0x08, 0x01, 0x12, 0x20, ...32_byte_pubkey]`
   - Identity multihash wrapping: `[0x00, 0x24, ...36_byte_protobuf]` (code 0x00 = identity, length 36 = 0x24)
   - Base58 encoding with Bitcoin alphabet: produces `12D3KooW...` string

This is backward-compatible with libp2p's PeerId format. The keypair is stored on disk in protobuf encoding: `[0x08, 0x01, 0x12, 0x40, secret(32), public(32)]` (68 bytes).

---

## ConnectionStatusProvider

**File:** `lib/src/core/providers/connection_status_provider.dart`
**Provider:** `connectionStatusProvider` — `NotifierProvider<ConnectionStatusNotifier, ConnectionStatusState>`

### State Shape

`ConnectionStatusState` is immutable, contains:

- `peers` — `Map<String, PeerConnectionStatus>` keyed by peer ID
- `relayStatus` — `RelayConnectionStatus` enum

### PeerConnectionStatus

Per-peer status object with:

- `peerId` — peer identifier
- `stage` — `PeerConnectionStage` enum: `dialing`, `connected`, `keyExchange`, `encrypted`, `failed`
- `method` — `String?`, connection method descriptor (preserved across stage transitions)
- `detail` — `String?`, sub-stage detail (e.g., `'fetching_prekey'`, `'key_request_sent'`, `'session_created'`)
- `failReason` — `String?`, why connection failed
- `lastUpdated` — `DateTime`, when this status was last changed

The `label` getter returns a human-readable string per stage:
- `dialing` -> `'Connecting...'`
- `connected` -> `'Connected'`
- `keyExchange` -> depends on `detail`: `'key_request_sent'` -> `'Requesting keys...'`, `'session_created'` -> `'Session created'`, default -> `'Encrypting...'`
- `encrypted` -> `'Encrypted'`
- `failed` -> `'Connection failed'`

### RelayConnectionStatus

Enum: `disconnected`, `connecting`, `connected`, `reconnecting`. Default is `connecting` (so the UI reads "Connecting…" before the first WS connect resolves — never a false "Disconnected" or "Connected"). Updated via `onRelayEvent(NetworkEvent)` (resumable sessions, 2026-10-06): `RelaySuspended` reads `reconnecting` (the relay holds the session, nothing is lost), `RelayConnected` reads `connected`, `RelayDisconnected` reads `disconnected` only after `offlineGrace` (3 s, so a refused resume followed at once by a fresh session never flashes Offline), and a held session that outlasts `outageOffline` (120 s from the FIRST suspension, the relay's grace) reads `disconnected` too. A connect attempt never moves the indicator off Reconnecting or Offline (no flicker). Tests: `test/connection_status_session_test.dart`. The `relayLabel` getter produces human-readable text for the dashboard.

Fed by REAL relay-WebSocket events from Rust (the relay WS connection is the ground truth for "am I actually online" — a live WSS link proves working internet, so no `connectivity_plus` package is used):
- `NetworkEvent_RelayConnected` → `connected` (after `Resumed`, or a fresh session once its inbox join is answered)
- `NetworkEvent_RelaySuspended` → `reconnecting` (socket gone, session held)
- `NetworkEvent_RelayConnecting` → only `connected` drops to `reconnecting`; otherwise unchanged
- `NetworkEvent_RelayDisconnected` → `disconnected` after the 3 s grace

These are emitted from `swarm.rs` on `WsEvent::{Connected, Resumed, Suspended, SessionLost, Connecting}` (wiki `rust_swarm_event_loop`). Before this, the visible "Connected" came from `nodeProvider` (set the instant the LOCAL node starts, unrelated to the relay) so it showed "Connected" even with no internet.

### overallConnectionProvider

**File:** `lib/src/core/providers/connection_status_provider.dart`
**Provider:** `overallConnectionProvider` — `Provider<OverallConnection>`

Single source of truth for the TOP-LEVEL connection indicators (user bar, Home network card, the Home profile "Online/Offline" dot). Combines the LOCAL node lifecycle (`nodeProvider`) with the REAL `relayStatus`: node `error`/`loading`/`starting` wins (→ Error/Connecting…); once the node is up, the relay state decides. Enum `OverallConnection { loading, error, connecting, reconnecting, connected, offline, refused, keyFull }` with `.label` (human text) and `.isOnline` (true only when `connected` — the only state that renders green). `disconnected` relay maps to `offline` ("No connection"). While the relay is not connected, `relayLoginDenialProvider` set = `refused` ("Refused by this relay"), else `relayKeyFullProvider` true = `keyFull` ("Access key full", #153): the relay answers `license_key_in_use` (every device seat of our access key taken), the node keeps retrying, and `event_provider` sets the flag on that `LicenseError` and clears it on any other `LicenseError` reason, on `RelayConnected` or a new key (`LicenseKeyNotifier.setKey`). The node sends `license_key_not_full` (`kLicenseKeyNotFull`, ws_client `LICENSE_KEY_NOT_FULL`) once when a login after a busy answer fails for any other reason (network, refusal, cooldown, denial); it is no refusal, so it never reaches `licenseErrorProvider` (no prompt, no toast). `linkDownProvider` maps `keyFull` to `LinkDown.keyFull`, so the "you're offline" family of lines (`linkDownNote`) says "Your access key is full" instead. Copy lives in `license_key_provider.dart` (`kAccessKeyFull*`). Use this — NOT `nodeProvider.status` — for any "are we connected" indicator.

### Connection Stage Transitions (event mapping)

**Guard:** All `onPeer*` and `onKeyExchange*` methods check if the peer is already at `PeerConnectionStage.encrypted` and skip the update if so. This prevents downgrading a fully-encrypted peer's status.

1. **`NetworkEvent_PeerDiscovered`** -> `onPeerConnected(peerId)`:
   Sets stage to `connected`. Preserves existing `method` if the peer was already tracked.

2. **`NetworkEvent_KeyExchangeStarted`** -> `onKeyExchangeStarted(peerId)`:
   Sets stage to `keyExchange`, detail to `'fetching_prekey'`. Creates a new `PeerConnectionStatus` if the peer wasn't tracked yet.

3. **`NetworkEvent_KeyExchangeProgress`** -> `onKeyExchangeProgress(peerId, stage)`:
   Updates stage to `keyExchange`, detail to the `stage` string from Rust (e.g., `'key_request_sent'`, `'session_created'`). Creates status if not yet tracked.

4. **`NetworkEvent_SessionEstablished`** -> `onSessionEstablished(peerId)`:
   Sets stage to `encrypted`. Preserves existing `method`. This is the terminal happy-path state.

5. **`NetworkEvent_PeerDisconnected`** -> `onPeerDisconnected(peerId)`:
   Removes the peer entirely from the `peers` map.

### Automatic Cleanup

A `Timer`-based cleanup mechanism runs every 5 seconds (scheduled by `_scheduleCleanup()`):

- **Failed entries** expire after 10 seconds (`_failedExpiry`)
- **Dialing entries** expire after 30 seconds (`_dialingExpiry`)

`_runCleanup()` iterates all peers, removes stale entries, then reschedules itself if there are still `activePeers` (peers in `connected` or `keyExchange` stage). The cleanup timer is cancelled on provider dispose.

### Active Peers Filtering

`ConnectionStatusState.activePeers` returns only peers in `connected` or `keyExchange` stages — excludes `dialing` (routine rebootstrap noise) and `failed` (auto-expires). Used by UI to show meaningful connection activity.

### State Mutation Helpers

- `copyWithPeer(peerId, status)` — returns new state with one peer added/updated
- `removePeer(peerId)` — returns new state with one peer removed
- `copyWithRelay(status)` — returns new state with updated relay status

---

## IceConfigProvider

**File:** `lib/src/core/providers/ice_config_provider.dart`
**Provider:** `iceConfigProvider` — `NotifierProvider<IceConfigNotifier, Map<String, dynamic>>`

### State Shape

`Map<String, dynamic>` representing a WebRTC ICE configuration, with key `'iceServers'` containing a list of server entries. Each entry has `'urls'` (and optionally `'username'`, `'credential'` for TURN).

### Initial State (STUN-only fallback)

On `build()`, state is composed from the (empty) credential cache and the privacy toggle, which with the toggle off yields a STUN-only config. The ONLY STUN server is the relay's own coturn (HOL-SEC-237 dropped Google and Cloudflare: a third-party STUN server learns the address of every device that opens a direct leg); a relay without TURN runs no coturn, so its clients have no STUN at all:
```
{
  'iceServers': [
    {'urls': 'stun:relay.anonlisten.com:3478'},
  ]
}
```

`state` is the config for a TRUSTED peer (a friend or one of our devices). No lane builds a connection from it: every lane builds from `forPeer(peerId)` (next section), and `state` only feeds the service fallbacks and the VC listener that notices a credential refresh.

### Per-peer policy: relay-only for non-friends (HOL-SEC-237, Nov 2026, embargoed)

`IceConfigNotifier.forPeer(peerId)` composes the config for ONE leg from `relayOnlyWith(peerId)` = Dart's Always relay OR Rust's verdict (`peerLegRelayOnlyProvider` -> sync FFI `peer_leg_relay_only` -> `node/ice_privacy.rs::relay_only_in`; an FFI error = relay-only). Dart NEVER decides on its own (the reviewer's MEDIUM: a blocked friend at boot, a sibling's fresh block or a bare master id made Dart and Rust disagree, and a PC built `all` leaks through its checks whatever the Rust signal scrub drops). Rust: relay-only when Always relay is on, or the peer is blocked, or the peer is neither a friend nor one of our devices (a bare master id and a revoked device never are) and "Direct connections with non-friends" (key `direct_with_non_friends`, default OFF) is off. Trust is judged on the MASTER (`resolver::resolve`), so a friend's other device is a friend, and a device nobody places yet is a stranger (fails toward the relay).

- **Every lane, offer AND answer side:** `WebRtcService.iceConfigFor` (data channels: `_dial` and `_answerOffer`), `VoiceService.iceConfigFor` (DM call, read in `_initPeerConnection`), `VoiceChannelService.iceConfigFor` (each VC/meeting leg in `_createPeerConnection`, so a mixed room picks per leg), and the DM/VC screen-share legs pass `forPeer(peer)` to `ScreenShareService`. A stranger's offer is answered relay-only, so it cannot pull our candidates.
- **What leaves a relay-only leg:** `ice_privacy.candidateForLeg` drops every non-relay trickled candidate and zeroes a relay candidate's `raddr`/`rport`; `scrubSdpForRelayOnly` drops non-relay `a=candidate` lines and zeroes `c=`/`a=rtcp:` addresses in every SDP we send (offer, answer, renegotiation). The leg remembers it was built relay-only (`_PeerConn.relayOnly`, `_relayOnlyLegs`, `VoiceService._relayOnly`, `isRelayOnlyConfig(iceServers)`), and ICE repair never runs on such a leg.
- **Incoming candidates are NOT filtered:** using a remote host candidate from our TURN allocation never reveals our address, and coturn's peer lock refuses it anyway (`rules_media_calls`, SetupFailureGrace).
- **Rust signal scrub (a belt, not the gate):** `node/ice_privacy.rs::outgoing` strips the same lines from every outgoing general data-channel, DM call and VC signal (`handle_webrtc_send_signal`, `handle_call_send_signal`, `handle_voice_channel_send_signal`) with the same `relay_only_in`, reading the node's own store per signal (fails closed). Share (`share_*`) is not covered.
- **Peer forwarders, each leg judged by both ends** (`voice_channel_provider.dart`): friends forward for each other with NO toggle. The watch carries `fwd_capable` only toward a sharer we may connect directly; `relay_private` = Always relay only. It NEVER carries the members our verdict relays (Option A, Vitalik Dec 20: such a list shows every sharer our blocks and non-friends, against WHITEPAPER §12.14; the 0.14.4 to 0.15.2 Dart sent one as `relay_with` and no node ever carried it). The viewer refuses a `screen_assign` naming a peer forwarder it relays (the relay's own forwarder is always fine) at once with ONE watch naming only that forwarder (`_refuseAssignment`: `route` "direct_failed" so an older sharer walks its ladder, `refused` = the forwarder; at most `maxAssignRefusals` 8 per watched share, then the failure ladder; the node carries `refused` only peer-id-shaped). The sharer's `_takeAssignRefusal` keeps it per viewer (only a watcher or peer branch it could have named; costs no failure rung) and re-picks at once only when the viewer still rides that branch; `_peerForwarderAllowed(f, viewer:)` = its own verdict on f AND the viewer did not refuse f (both picks, the spread, the rebalance and its migration, `_assignViewerToForwarder`); the forwarder's NODE refuses a `FwdStreamRegister`/`FwdAttach` from a peer it relays (`fwd_serve_refusal`, `FwdError{not_authorized, relay_only}` -> the sharer reverts that branch / the viewer walks the ladder).
- **Fan-out:** past `maxDirectShareCopies` a direct viewer goes to a promotable friend's branch, else the relay's forwarder, whose branch is STARTED if none serves yet (so the sharer uploads at most 2 copies). No relay forwarder + strangers = one TURN copy per relayed viewer (unavoidable, documented).
- **Legs to the relay's forwarder** strip non-public candidates (`ice_privacy.sdpForForwarder`; Rust `fwd_envelope_for` for any forwarder that names no person, `strip_fwd_envelope` on a feed): str0m learns the client as peer-reflexive, proven by `forwarder::leg::tests::a_forwarder_leg_forms_without_any_lan_candidate_of_the_client`. Peer-forwarder legs keep LAN hosts (friends on one LAN).
- **A toggle reaches the next leg at once** (read when the leg is built); open legs keep theirs, so a toggle flipped DURING a call offers a restart (no dialog otherwise). A block or an unfriend likewise reaches the next leg (Rust's blocklist is updated before Dart hears of a sibling's block).
- Tests: `test/nonfriend_relay_only_test.dart`, `test/vc_forwarder_share_audio_test.dart` ("fan-out under the per-peer policy", stranger never promoted, stranger refused as forwarder, a refusal moves the viewer on at once, the watch names no relayed member, `fwd_capable`), Rust `node::ice_privacy::tests`, harness `t7ip_*`, `rwa_a_screen_watch_carries_one_refused_forwarder_and_no_relay_list`.

### "Always relay calls" — the force-TURN chokepoint (2026-07-27)

`IceConfigNotifier` is the single place the `alwaysRelayCallsProvider` privacy setting is applied, so no consumer can forget it (since HOL-SEC-237 through `forPeer`, which treats Always relay as "every leg relay-only"). For a relay-only leg, `_compose(relayOnly: true)` returns TURN entries only plus `'iceTransportPolicy': 'relay'`; the STUN entries are dropped because under that policy they cannot produce a usable candidate. The result: only relay candidates are gathered, so a co-participant never sees this device's address.

- **The credentials are cached in private fields** (`_turnUsername`, `_turnPassword`, `_turnUris`) so a toggle flip can recompose the map without waiting for the next 50-minute refresh.
- **`build()` uses `ref.listen(alwaysRelayCallsProvider)`, never `ref.watch`.** Watching re-runs `build()`, which resets those fields and silently drops every later connection to STUN-only. This is the non-obvious trap in the file.
- **Fails closed:** toggle on with no credentials yet yields an empty server list, so the connection does not form rather than quietly taking a direct path. Unreachable in practice — TURN credentials ride the same authenticated relay WS as the signalling needed to place a call.
- The flag is loaded in the **local-first** bootstrap block of `hollow_shell.dart`, before `nodeProvider.start()`, so no peer connection can be built with the wrong policy.
- Applies to **new** connections only; toggling mid-call takes effect on the next call. `VoiceChannelNotifier.build()` carries a `ref.listen(iceConfigProvider)` that pushes updates into `VoiceChannelService.iceServers` (a join-time snapshot nothing else reassigns), so peers who join a channel *after* a flip do get the new policy. The toggle's "Restart now" mid-call hangs the call up first (`runBeforeAppExit` in `relaunchApp`, #146): before that the restart cut the connection, and the other side held a dead call open and turned the restarted person's next call away as busy.

See memory `project_always_relay_calls`.

### TURN Credentials over the Relay WS (2026-07 — replaced the HTTP fetch)

The provider no longer fetches anything itself. TURN credentials arrive over the AUTHENTICATED relay WebSocket: Rust sends `WsCommand::GetTurnCredentials` on every `WsEvent::Connected` plus a 50-minute `turn_refresh_timer` (credentials last 1h, HMAC-SHA1 time-limited); the relay's `get_turn_credentials` text-message handler answers (guest sockets rejected); the result flows `WsEvent::TurnCredentials` → `NetworkEvent::TurnCredentials` → the event dispatcher → `iceConfigProvider.setTurnCredentials(username, password, uris)`.

- **Why:** the old Dart HTTP fetch's retry chain dead-ended on a single non-200 (only success re-armed the 50-min timer, only *exceptions* armed the 30s retry) — one 503 during a relay restart silently degraded calls to STUN-only until app restart. WS delivery inherits the reconnect machinery for free, and the credentials sit behind relay auth instead of an open endpoint.
- `setTurnCredentials()` rebuilds state as STUN servers + TURN entries. **Critical (unchanged):** each TURN URI becomes a SEPARATE `iceServer` entry — `flutter_webrtc`'s native `CreateIceServers` has a single `uri` field per struct.
- Logs `[HOLLOW-ICE] TURN credentials OK (WS)` to `hollow_debug.log`.
- The relay keeps HTTP `/turn-credentials` for pre-2026-07 clients.

### Consumption by WebRTC Services

Every `RTCPeerConnection` outside Share and the forwarder legs is built from `ref.read(iceConfigProvider.notifier).forPeer(peerId)`, handed to the services as their `iceConfigFor` callback (DM calls, voice channels and meetings, data channels) or passed per leg (screen shares). Never build a leg from the global `state`: it is the trusted-peer config, and `test/nonfriend_relay_only_test.dart` (wiring group) counts the global reads.

### No STUN-only config any more

Hollow Share and its STUN-only `shareIceConfigProvider` / `streamIceConfigProvider` were removed (Nov 2026, tmp7 item 13): every Dart peer connection reads `iceConfigProvider`, so "Always relay calls" covers every file transfer data channel too. `webrtc_service.dart` holds ONE connection per peer (the `hollow-data` channel); the old second Share lane (`_Lane.share`, `share_offer`/`share_answer`/`share_ice`, frame type `0x02`) is gone, and a `0x02` frame on the data channel matches no handler and drops.
