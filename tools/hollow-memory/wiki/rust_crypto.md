# Cryptography — Signing, Olm, MLS, Key Management

This document covers every cryptographic module in `rust/hollow_core/src/`. Hollow uses three layers of encryption: Ed25519 message signing for authenticity, vodozemac Olm (Double Ratchet) for DM encryption, and OpenMLS for server-wide group encryption. SFrame keys for voice/video are derived from MLS epoch secrets.

## Module Organization

File: `rust/hollow_core/src/crypto/mod.rs`

Re-exports three types from submodules:
- `MlsManager` from `mls_manager.rs` — OpenMLS group encryption
- `OlmManager` from `olm_manager.rs` — vodozemac Olm Double Ratchet
- `CryptoStore` from `store.rs` — SQLCipher persistence actor

All three are `pub(crate)` — internal to the Rust crate, not exposed via FFI.

Identity authority and device linking (design ID-1, 0.12, committed in session 22) live
outside `crypto/`:
- `identity/recovery.rs`: the recovery key R = Ed25519 from HKDF-SHA256 of the whole 64-byte
  BIP-39 seed (salt `hollow-recovery`, info `hollow-recovery-key1`, KAT pinned); never stored.
- `identity/roster.rs` + `node/roster_book.rs`: the roster, self-verifying statements under
  `hollow-id1-*` tags, folded by every observer (rules: `security_write_gates.md` section 21).
  Two delivery rules the phones found (session 23): every device of an identity joins
  `roster_book::own_room` (= `dm_room_code(master, master)`, nameable only with the master
  key) on connect, because the relay hides an unproven socket in `inbox:{master}` and an
  identity with no friends or servers otherwise shares NO room with a restored backup, so
  Approve/Refuse never reached it (harness `a_restored_device_with_no_contacts_hears_its_answer`).
  And the relay keeps the highest inbox-proof version any device showed (mock relay now
  models it too), so a device whose roster was behind at connect owned nothing in its own
  inbox until reconnect: `swarm::reprove_own_inbox` re-sends `JoinInbox` whenever ingest
  changes our own roster (`a_device_behind_on_its_roster_proves_its_inbox_once_it_catches_up`).
  0.14: the vouch cap judges each vouch by its signer's validity under the removal walk
  (HOL-SEC-189): only tier-0 signers' removals void a vouch (a master-key pending join never
  demotes one); each valid device keeps its vouch from its nearest valid voucher, then the
  walk's support paths, then the plain rank tree, so compacting twice changes nothing;
  standing is ranked over the best `MAX_CONSENTS` consents first. Server authority reads
  `Roster::authority()` (the removal walk with reserved slots). `roster.rs` and the relay's
  `roster.h` stay twins; `roster_vectors.json` pins the flood, pending-join and
  consent-overflow cases. Every device re-shows its roster to the relay every 30 minutes.
- `node/link_pake.rs`: the link channel. SPAKE2 (RustCrypto `spake2` 0.4, Ed25519 group,
  identities `hollow-link1:{rendezvous}:joiner|presenter`) on the code's 4-char secret part;
  HKDF-SHA256 with the rendezvous as salt gives a key per direction plus a confirm key; the
  presenter's HMAC over both messages is checked with `verify_slice` (constant time); sealed
  messages are AES-256-GCM, nonce first, AAD `hollow-link1:{rendezvous}:{to-presenter|to-joiner}`.
  Each binding is tested alone, since under mutation one layer hides another's absence.

---

## crypto_handler.rs — Signing, Encryption Dispatch, MLS Coordinator

File: `rust/hollow_core/src/node/crypto_handler.rs`

This module provides helper functions called from `swarm.rs` and other node modules. It does NOT own crypto state; it borrows `OlmManager`, `MlsManager`, `CryptoStore`, and `NativeKeypair` from the swarm's state variables.

### Message Signing Payload — Canonical Format (VERSIONED since 0.8.3)

Current: `crypto_handler:message_signing_payload_v2(msg_type, context, sender, ts, &SignedExtras, text)` (name kept) emits v2 without an album, v3 with one:

```
hollow-msg2:{type}:{context}:{sender}:{ts}:{mid}:{reply_to}:{file_id}:{order_us}:{lp_digest}:{text}
hollow-msg3:{type}:{context}:{sender}:{ts}:{mid}:{reply_to}:{file_id}:{order_us}:{lp_digest}:{album}:{text}
hollow-msg4:{type}:{context}:{sender}:{ts}:{mid}:{extras_digest}:{text}
```

**v4 (0.15, storage nodes W1, receive side; no 0.15 path creates one).** `signature_version(&SignedExtras)` is THE selector (signer, verifier, FFI proof): 4 iff `blob_pin` or a non-empty `ext`, else 3 iff album, else 2; v2/v3 bytes unchanged. `extras_digest` = lowercase hex SHA-256 over every PRESENT pair `u64_le(len name)||name||u64_le(len value)||value`, sorted by name bytes: typed `album, blob, file_id, lp, order_us, reply_to` (strings present iff non-empty, integers decimal, `lp` = `link_preview_digest`, `blob` = the pin) plus every ext entry. `blob_pin` = `blob_pin(salt, id, size)` = SHA-256(`"hollow-blob-pin1"`||salt(16)||u64_le(len id)||id||u64_le(8)||u64_le(size)), a SALTED hiding commitment: the salt rides only in the key-carrying BlobRef (0.16), so a blob id learned elsewhere cannot be tested against a public post or an archive. `ext` = `node/signed_ext.rs::SignedExt`, kept EXACTLY as parsed (order, duplicates, overflow), never re-sorted; `canonical()` (<= 16 entries, names `[a-z0-9_]{1,32}` strictly increasing, values 1..=1024 bytes, none of `album, blob, file_id, lp, mid, order_us, reply_to`) is checked by `well_formed` on BOTH sides before any digest; a map with bad names, order or counts still parses (one item cannot wedge a batch) and is refused by the judge; values must be JSON strings, so a non-string value fails the frame like any malformed typed field (later builds must keep string values). A pin requires a non-empty mid and a committed (64 lc hex) file id. Body rule for v4: text + ext names/values <= 64 KiB. Wire fields `blob_pin` / `msg_ext` (boxed) on DM, channel, FileHeader (the sentinel row is built from it), both sync items and `ArchiveMessage`; rows keep them (`messages`/`channel_messages` `blob_pin`, `signed_ext`), every insert takes `RowV4` positionally, row signers (edit, delete, card, pending rewrites) sign with the row's. Device proofs of a v4 post/edit sign `hollow-msg-dev2` / `hollow-edit-dev2` over `dev_extras_digest` (the digest WITHOUT `lp`), so a proof never crosses v2/v3 <-> v4. New sends get their fields only from `signed_ext::new_send_v4` (always none in a build; tests attach via `test_sign`, source-guarded). TRAP: a copy of a held message binding another pin or map is ANOTHER version; every path that moves a copy's signature, edit, card or proof onto a held row compares first (`RowV4::held_by`: channel sync `item_matches_row`, DM sync + sibling arms `copy_names_held_dm_row`, push caption promotion) and refuses, never rewrites the row. Inserts build `RowV4::of(&extras)` / `RowV4::new` so an empty pin or map is stored as none.

**Message ids name their author (HOL-SEC-300, 0.15, `node/mid_commit.rs`).** A new post's id is `m1` + hex(12-byte nonce) + hex(first 16 bytes of SHA-256(`hollow-mid1`, then author MASTER, signed context and nonce, each as u64_le(len) + bytes)), 58 chars; context = exactly what the signature binds (`{sid}:{cid}`, or the DM recipient's master). The shape alone selects the rule (anything else is legacy, judged as before), and the nonce rides in the id, so no payload version, wire field or column changed and 0.14 verifies m1 posts as v2/v3. `crypto_handler::mid_names_another` runs right after `well_formed` in BOTH `sign_message_versioned` and `verify_message_signature_v2` (so `check_backfill_signature` too), for `ch`/`dm` only: posts, edits, late link cards and file sentinels; `ch-delete`/`dm-delete` are exempt (a moderator signs those; the row gate judges the deleter). KAT shared with Dart: `test/mid1_vectors.json` (`mid1_vectors_are_pinned`). Traps: never mint outside `mid_commit::mint` (the FFIs `mint_dm_message_id` / `mint_channel_message_id` wrap it); a DM's context is the RECIPIENT, so an id minted for one direction never certifies the other; `well_formed` stays shape-only (it knows no author).

`SignedExtras { mid, reply_to, file_id, order_us, lp_digest, album }` — absent `Option` ≡ empty string (an empty album is no album, so non-album bytes stay identical to 0.8.5); the distinct prefixes make stripping, adding or moving an album fail verification, and a present album that fails `is_album_id_shape` (hyphenated UUID) is rejected even when signed (a colon there would make the layout ambiguous); `lp_digest` = `link_preview_digest()` (length-prefixed SHA-256 hex over the preview's fields + thumb). Legacy v1 (`hollow-msg:...`) is NO LONGER ACCEPTED anywhere (0.8.5); `message_signing_payload()` is `#[cfg(test)]`-only so tests can prove v1 is rejected. Signers: `sign_message_versioned()` (always v2). Verifiers: `verify_message_signature_v2()` (live) and `check_backfill_signature(... &SignedExtras ...)` → gate on `BackfillSig::is_acceptable()`, which under `REQUIRE_SIGNED_BACKFILL` refuses ABSENT as well as forged.

Two message types:
- **Channel messages:** `msg_type = "ch"`, `context = "{server_id}:{channel_id}"`
- **DM messages:** `msg_type = "dm"`, `context = "{recipient_peer_id}"`
- Deletes use `"ch-delete"` / `"dm-delete"`; edit/delete signatures bind the row's FULL extras at the edit/delete timestamp.

Critical rules: Dart timestamps MUST be hydrated from Rust's signed value, not `DateTime.now()`. The payload string must be identical on both signing and verification sides — which now includes persisting the SENDER's `order_us` on every row-creating path (never the local ts*1000 default) and carrying `lp_digest` in sync items.

**A sync item's `lp_digest` comes from `crypto_handler::backfill_lp_digest(lp, lp_digest)`, never straight off the wire.** Sync items carry the full card now, and when one is present the digest is RECOMPUTED from it — the wire's `lp_digest` is ignored. That ordering is the security property: backfill delivers thumbnail bytes a peer will render, so trusting the sender's digest while storing a different card would let a hostile responder swap in a phishing card under a valid signature. Recomputing means any swap yields a digest the author never signed and `check_backfill_signature` returns `Forged`. An item with `lp_digest` but no `lp` is legitimate (older responder, or a row that arrived digest-only) and verifies as before, storing card-less.

### Ed25519 Signing

`crypto_handler:sign_message(keypair, pub_key_b64, payload) -> (Option<String>, Option<String>)`

Signs the payload bytes with the local `NativeKeypair`. Returns `(signature_base64, public_key_base64)`. Both are `Some` on success. The keypair is the Ed25519 identity key from `native_identity.rs`.

### Ed25519 Verification

`crypto_handler:verify_message_signature(sender_peer_str, sig_b64, pk_b64, payload) -> bool`

Three-step verification:
1. **Decode public key** from base64. Returns `false` if decode fails.
2. **Derive PeerId from public key** and compare to `sender_peer_str`. The public key must be in protobuf encoding (first bytes `0x08 0x01`, length >= 36). PeerId is derived by wrapping the protobuf pubkey in an identity multihash (`0x00` code + length byte + pubkey bytes), then base58-encoding with the Bitcoin alphabet. Returns `false` if the derived PeerId does not match the claimed sender.
3. **Verify the Ed25519 signature** via `NativeKeypair::verify_peer_signature(&pk_bytes, &sig_bytes, payload_bytes)`.

This prevents spoofing: the signature proves the sender controls the private key corresponding to their PeerId.

### Olm Encrypted Message Send

`crypto_handler:send_encrypted_message(olm, crypto_store, peer_id_str, text, event_tx, ws_cmd_tx, ws_room_peers) -> bool`

Async function for sending Olm-encrypted DM messages. Flow:
1. Call `olm.encrypt(peer_id, text_bytes)` — returns `(msg_type, ciphertext)`.
2. Persist both account and session state via `persist_crypto_state()`.
3. If `msg_type == 0` (PreKey message), attach the sender's `identity_key` to the `HavenMessage::Encrypted` envelope so the receiver can create an inbound session.
4. Find a WS room containing the target peer via `ws_room_for_peer()`.
5. Send via `WsCommand::SendDirect { room_code, target_peer, data }`.
6. Returns `true` on success. On encryption failure, emits `NetworkEvent::MessageSendFailed` and returns `false`. If peer is unreachable (not in any WS room), logs but returns `false` silently.

The `HavenMessage::Encrypted` envelope contains:
- `message_type`: 0 (PreKey) or 1 (Normal)
- `body`: base64-encoded ciphertext
- `identity_key`: `Some(base64)` only for PreKey messages, `None` for Normal

### Crypto State Persistence

`crypto_handler:persist_crypto_state(olm, crypto_store, peer_id)`

Fire-and-forget persistence of both account state and the specific peer session. Calls:
- `olm.account_pickle_json()` -> `crypto_store.save_account(json)`
- `olm.session_pickle_json(peer_id)` -> `crypto_store.save_session(peer_id, json)`

Called after every encrypt/decrypt operation to ensure the ratchet state survives crashes.

**Olm pickles in RAM (HOL-SEC-200, 0.14):** pickles are `olm_manager::Pickle` (`Zeroizing<String>`) end to end: serialization, the CryptoStore channel, the SQL bind and every read back. Build them only via `pickle_json` (measures the JSON first and writes into a buffer of exactly that size; a write past it fails instead of growing); never put an account pickle through `serde_json::Value` (the account row is written straight from the pickle and read back as two typed views). Every process entry (app init, node start, push fetch, the iOS NSE, the forwarder) calls `crash_dumps::keep_secrets_out` (RLIMIT_CORE 0 on Unix, heap out of Windows Error Reporting dumps). Never `PR_SET_DUMPABLE=0` on Linux: xdg-desktop-portal and PipeWire identify a flatpak client through /proc/PID/root and the flatpak loses them.

### MLS State Persistence

`crypto_handler:persist_mls_state(mls, crypto_store)`

Sends the CryptoStore actor an `MlsSave`: the signer, the credential and ONLY the store rows that changed since the last save (0.13, G1 scale fix 5; it used to write the whole store, every group, per sent message: 5 MB at a 1k server). `crypto/mls_storage.rs` `TrackedStorage` wraps `openmls_memory_storage` and notes the row key every write touches. It does NOT delegate every write (HOL-SEC-201, 0.14): rows of the key-material labels (message and epoch secrets, resumption PSK, group state, HPKE, signature and epoch key pairs, KeyPackages, PSKs) are written and deleted by `TrackedStorage::put`/`remove` themselves, in one pass into a buffer that wipes what it outgrows (`wiped::json_wiped`), wiping the row each write replaces or deletes; only public rows and the read-modify-write lists go through `track` to the memory store. A NEW key-material write goes through `put`/`remove` too. In tests every `put`/`remove` is held to the memory store's own key and bytes (`verify::same_write_as_theirs`, `same_delete_as_theirs`), so a drifting key shape fails every MLS test, and `track` still checks that no other row changed. A failed save raises `CryptoStore::take_mls_resync`, and the next save is a whole one. `persist_mls_state_awaited` returns the save's `MlsSaved`: the watch plus its TAKE number (`MlsManager::taken`, counted per take, failed builds included). A landed save at take N means the state of every frame encrypted before take N is on disk: an incremental save lands only while no earlier one failed (the actor refuses changes while broken), a whole one holds everything.

**Key material in RAM (HOL-SEC-201, 0.14):** save rows, the signer, a pre-0.13 blob and every row read back are `wiped::SecretBytes` from the take through the CryptoStore channel to the SQL bind and back; rows from disk MOVE into the store (`load_rows`), never copied; a store let go wipes every row. The signer is written by `MlsManager::signer_bytes` (`sized_json`, exact size) and read by `signer_from_row`, which deserializes the row into its own `SignerRow { private, public, signature_scheme }` (private through `wiped::secret_bytes`) and rebuilds it with `SignatureKeyPair::from_raw`. Those field names are the ones OpenMLS's `SignatureKeyPair` serializes: an OpenMLS bump that renames or adds a required field breaks signer load (test `the_signer_reads_back_as_the_crate_reads_it`). Helpers in `crypto/wiped.rs`: `sized_json` (exact), `json_wiped`/`WipingWriter` (one pass, wipes what it outgrows), `read_to_end_wiped`, `secret_bytes` (serde reader). Cost: about 20-25 us per 46 KB message-secrets write at 1k members (the wipe of the replaced row). Not wiped: OpenMLS's own serde_json parse of a row it reads, the public rows the memory store writes, the past-epoch compressor's window, SQLite's copies and page cache (`cipher_memory_security` stays off: 8-22x slower reads on the Mac, stack overflow on Windows), stack copies.

**CRITICAL:** Must be called after every MLS encrypt AND decrypt. The MLS secret tree advances on encrypt — if not persisted, app restart reuses the old generation, causing `SecretReuseError` on the receiving peer. `send_mls_broadcast_in`, `send_mls_broadcast_topic` and the meeting chat (`conference::send_group_line`) send their frame as `WsCommand::AfterMlsSave`: the sealing stage releases it only once the save is on disk (synced since 0.16, so a power cut cannot bring back an older group state; `rust_storage_db`); when it FAILS the sealer asks the node for a whole save (`WsCommand::MlsSaveAgain { after }`, answered by `crypto_handler::mls_save_again`: a whole save queued after `after` that has not failed is reused, else a new one) and gives the frame up only after 3 such asks failed (an ask answered later than 10 s counts as one); a save still PENDING is waited on, never replaced, up to `MLS_SAVE_PATIENCE` (60 s) per frame. `olm_lane::MlsReleases` keeps the newest landed take: any frame whose take is at or below it goes at once without asking (g13 s2f: a burst of N frames behind one failure costs ONE whole save, one more per further failure), and copies of a given-up frame (same take) follow it. The offline 0x09 copies of a post carry the same `MlsSaved`. The MLS twin of AR-30. In the CryptoStore each save is one SAVEPOINT, and after a failed one every later save taken as a change is refused until a whole save lands; a lost save raises the resync flag only when no whole save taken after it is queued (`MlsShared::lost`), so refusals behind a queued whole save never cost a second one.

### MLS Broadcast Encryption

`crypto_handler:send_mls_broadcast(mls, ws_cmd_tx, server_id, envelope, crypto_store) -> Result<(), String>`

Encrypts a `MessageEnvelope` for all server members and broadcasts it. Calls `persist_mls_state()` after encrypt. Flow:
1. Serialize the `MessageEnvelope` to JSON.
2. `mls.encrypt(server_id, json_bytes)` — returns MLS ciphertext.
3. Base64-encode the ciphertext.
4. Persist MLS state.
5. Wrap in `HavenMessage::MlsChannelMessage { server_id, body }`.
6. Send via `WsCommand::SendToRoom { room_code: server_id, data }`.

The relay fans out the message to all room members. Each member decrypts with their own MLS group state, advancing the ratchet.

### Targeted Peer Sends (Olm + SendDirect)

All targeted peer-to-peer messages (shard requests, sync batches, file headers, voice signaling) use **Olm encryption + `SendDirect`** (relay frame 0x04) instead of MLS group broadcast. This sends only to the target peer — O(1) delivery instead of O(n).

The primary function is `send_encrypted_message(olm, crypto_store, peer_id, text, event_tx, ws_cmd_tx, ws_room_peers)` which Olm-encrypts the payload and sends via `WsCommand::SendDirect`. If Olm encryption fails (no session), the message is not delivered and `false` is returned.

Previously, `send_mls_to_peer()` was used for targeted sends — it MLS-encrypted and broadcast to ALL room members (O(n)), with every member decrypting to keep ratchets in sync. This was replaced in Phase 6.75 Tier 11 because the O(n) overhead was unnecessary for targeted messages. The function is retained with `#[allow(dead_code)]` for backward compatibility.

### Peer Reachability

`crypto_handler:peer_is_reachable(ws_room_peers, peer_str) -> bool`

Checks if any WS room contains the given peer. Iterates all values of the `ws_room_peers: HashMap<String, HashSet<String>>` map.

`crypto_handler:ws_room_for_peer(ws_room_peers, peer_str) -> Option<String>`

Returns the room code containing the peer, or `None`. Used by `send_encrypted_message` and `send_message_to_peer` to route messages.

### Plaintext Message Send

`crypto_handler:send_message_to_peer(ws_cmd_tx, ws_room_peers, peer_str, msg)`

Sends an unencrypted `HavenMessage` to a specific peer via WS relay direct send. Serializes the message to JSON internally. Silently drops if peer is unreachable. Used for single-peer sends (sync requests, shard coordination, voice channel state changes).

`crypto_handler:send_raw_to_peer(ws_cmd_tx, ws_room_peers, peer_str, data)`

Sends pre-serialized bytes to a specific peer via WS relay direct send. Used in broadcast loops to serialize once and send the same bytes to each peer, avoiding O(N) deep clones and re-serializations. All broadcast patterns (ProfileUpdate, TypingIndicator, StatusUpdate, PeerExchange, MlsCommit, MlsWelcome, CrdtOpBroadcast, VoiceChannel) use this function.

### MLS Coordinator Election

`crypto_handler:elect_coordinator(mls_members, local_peer, ws_room_peers) -> Option<&str>`

Deterministic coordinator election algorithm:
1. Filter `mls_members` to only those that are **online** (present in any WS room, OR are the local peer — local peer is always considered online).
2. Sort the online members lexicographically.
3. Return the **lowest peer_id** — this is the coordinator.
4. Returns `None` if no members are online (empty members list).

Security property: only MLS group members participate — non-members cannot become coordinator even if they are in the WS room.

`crypto_handler:is_mls_coordinator(mls, server_id, local_peer, ws_room_peers) -> bool`

Convenience wrapper: checks if a group exists for `server_id`, gets the member list via `mls.group_members(server_id)`, then calls `elect_coordinator` and compares the result to `local_peer`.

The coordinator is responsible for processing MLS membership changes (adding/removing members via commits).

**0.14: lowest-id is the LEGACY rule only.** `standing::rule(mls, state, group_key)` decides per group: an anchored server (any non-Legacy anchor) leads every group by STANDING (`Rule::Standing`: the first online leaf holder by role tier, fold position, id; `standing::first_by_standing`); a Legacy-anchored server keeps the lowest-id election above (`Rule::Old`) until a checkpoint anchors it, or abstains when its tree already declares the tally. Every bound leaf of an online device stands, whatever it declares ("online" = a presence list or this device itself; since 0.15, `Rule::admits`), so the order alone decides and one fresh joiner never captures or freezes leadership. The ratchet (`ratchet_on`) refuses any commit writing a tally-less leaf in an anchored server, the owner's included, and groups founded from 0.14 put the tally in their context (meetings excepted). A responder is unfit only at its cap (`mls_rate::Duty::Answer`); in a Legacy server also while none of its leaves declares the tally (`Duty::AnswerLegacy`). Wiki `security_write_gates` §51.

**KeyPackages ride Olm (c0410f9d, closes standing residual R6).** `MlsKeyPackage`, its forward and its ack go ONLY through `crypto_handler::carry_key_package` (Lane::Carried; a source scan test fails on any other send in swarm.rs), and `send_key_package_to_identity_of` fans that to every online device of the identity. The relay never reads a package, so it cannot hand one to a colluding member. A package that reached us inside a forward gets no ack in that dispatch. Every send passes `roster_check::gate` first (5103eeed, below). 0.13 and 0.14 no longer exchange KeyPackages.

**The leafless walk (`walk_leaf_ask`, `standing::walk_order`).** A leafless asker walks the leaf holders by standing; a target that neither acks nor seats it within `WALK_STEP` (6 s) is passed; a pass that asked everyone restarts with a fresh package only after `pass_gap` (6 s doubling to `PASS_EVERY`, 60 s), so two leafless joiners answering each other Cannot settle at one package a minute (c643e872). Before its Welcome a joiner holds co-members' rosters only in the server's authority view, never in the resolver, so the walk ALSO places a device in the server's room through `standing::view_master` (exactly one counted roster lists it, none we hold places it; never a revoked device, one any view entry removed, one two rosters count, or an id named as a master). Only the walk reads the view; every other leader search and the stale-leaf repair keep the resolver, and the repair checks its target is reachable before minting. A walk serves one membership; an owner device that asks its siblings ends its walk. An owner device whose own recovery still owes the server its settling (`leaf_ask_waits_for_settling`) walks to nobody until it settles: members keep under their hold the seats its view drops, so their Welcome would be held, lapse after 60 s and come back as a remove + re-add a minute (fleet F5, Nov 24). A joiner's Welcome is judged by the view for a leaf no held roster places: removed = refused, not counted yet = waits. Legacy servers keep the 0.12.2 rule.

**Relay roster check (5103eeed, `node/roster_check.rs`).** Co-member rosters a joiner holds may predate a removal, so a member asks the relay (`roster_check`) for the statements its fold holds about the identity behind a device seen in a server room, verifies them and merges them under the recovery key its OWN rosters chose (the copy never picks one for a roster held without it). No KeyPackage reaches a foreign device the merge does not count (Legacy re-bootstrap included); a package for a device not judged yet is held, fair per server and package owner, and dropped only when the merge removes the device. Every server Welcome waits for its sender to be confirmed and is refused when the merge removes one of its leaves. A first-sight roster from a server room is held until the relay's copy merges in (only when it counts its own deliverer); a null answer judges only the device it named. The relay answers only a full socket in a server-shaped room (the newest door where locked) about a device it lists there and its fold places. A relay without the check keeps the old rule. Every device re-shows its roster to the relay every 30 minutes; a restarted node loop starts with an empty check book. Open: the target of a pending outgoing friend request can read the requester's current roster from the pair's DM room.

**ONE device per identity FOUNDS a group (2026-10-08, 0.12.1).** A device holding no copy of a
server group or subgroup never creates one while another device of its identity is online:
`mls_authority::may_found_group` lets the lowest online device of ours found, and only once every
other online device of ours asked it for a leaf there within 70 s (`MlsManager::sibling_asks`).
Gated at the `MlsKeyPackage` arm (`founds_on_key_package`), the parked-admission lazy creation and
`reconcile_subgroups_for_server`. Ask first (a16, Vitalii Nov 26): the device that would found
(lone, or the one `may_found_group` names once its siblings asked) founds nothing until THIS relay
session listed the server room (`LeadBook::list_room` on `RoomMembers` unless a door room hides us,
`forget_listings` on `SessionLost`, unlisted on `LeftRoom`; an empty view after launch or a lost
session counted as "nobody to ask" and forked groups). It then asks the online members who could seat
it with its KeyPackage (`walk_subgroup_ask`: one package to every target frozen at the pass's start,
32 a tick; the server group's `walk_leaf_ask`, one target at a time, which `request_server_leaf` now
runs for that device too) and founds only after a pass nobody took it in
(`crypto_handler::founding_waits_on_members`, `LeadBook::nobody_seats`). Answers count per device: a
target is answered by any device's seat claim or once every device said Cannot. A silent target holds
one more pass; claims that came to nothing twice (no Welcome in 120 s) count as silence, and claims
hold a founding at most three passes in all (`CLAIM_TRIES`, `HOLD_PASSES`). A member leaves the order
only when every online device of it asked US for a leaf (`note_seatless` per device, `unseatless`);
its MLS frame, commit or seat claim puts it back (`LeadBook::heard`). A holder refusing a member's
package acks `KpOutcome::Holds`, never Cannot (`refusal_outcome`); a build before it drops that ack
as no answer. KeyPackages that reach the device while it asks first are answered Cannot
but HELD (`LeadBook::hold_package`, bounded, one pass) and queued, judged again, the moment it founds
(`mls_authority::found_group`, `found_on_held_packages` on the batch tick, the reconcile founding):
dropped, the asker re-asked only after 60 s (a sibling's `request_subgroup_bootstrap`), past every
window. A member holding no copy founds nothing on a subgroup KeyPackage whose sender stands first in
the founding election (the sender is a candidate now): that sender is the would-be founder asking
first. Trap it closes: a device of the OWNING identity with no copy
of a subgroup elects itself coordinator (with no copy every qualifier stands, the owner first), so a
reconcile on it or a member's subgroup KeyPackage founded a second copy beside the members' one
(harness `a_leafless_owner_device_founds_no_second_subgroup_copy_members_hold`). A channel our own
command just restricted founds at once (`note_fresh_restriction`); Legacy servers keep the old rule.
The subgroup's committer also pulls such a device in (`pull_unseated_qualifiers`: every subgroup we
hold and commit for asks each online qualifier it does not seat for a KeyPackage, once per 60 s each). The pull counts masters with a bound leaf, so a device that lost its MLS state but kept its device id (its old leaf still in the tree) is never pulled: such a member asks itself (`ask_for_lost_subgroups`, batch tick after `tend_own_subgroups`, t7-subleaf Nov 27). A member holding its server group (active) but no copy (`Seat::Missing`, no Welcome grace) of a subgroup it may read (`channel_readable_by`) waits `LOST_COPY_GRACE` (10 s, `LeadBook::lost_copies_at`, a seat under way lands within it) and then sends a fresh package to the subgroup's coordinator via `request_subgroup_bootstrap`, stamped in `mls_bootstrap_requested` (once per 60 s; skipped while a package it handed a committer's pull is under 60 s old). The coordinator's `MlsKeyPackage` arm queues that device's stale leaf for removal beside the add (one commit). Not off the MLS turn (`MlsTurn::live`), not for a device our roster refuses, not where our own identity coordinates (`tend_own_subgroups`' sibling path). A post, edit, deletion or reaction into the channel asks through `request_subgroup_bootstrap_once`, sharing that 60 s stamp (a second package would make the coordinator evict the leaf the first just seated and re-add it), and while the stamp is fresh the `MlsKeyPackageRequest` arm answers a coordinator's pull for that subgroup with nothing new (`own_subgroup_ask_in_flight`). An owner device whose own phrase recovery still owes the server its settling founds neither the server group nor a restricted channel's subgroup at the `MlsKeyPackage` arm or on a held package, even a lone one or on a sibling's package (`leaf_ask_waits_for_settling` in both `judge_founding` branches, F5 3.3): the members hold the group, and a member that lost its subgroup copy asks the owner once a minute with no post needed. Presence-based by decision: a
backgrounded sibling holding the group is invisible, so a rare fork remains for the heal below. An
owner device asks its OWN siblings for its leaf first (`send_join_leaf_ask`; the Welcome-grace re-ask
is `request_server_leaf`), and `MemberAdded` also goes to our own devices.

**ONE device per identity commits (2026-10-05, s37).** The elections above pick an IDENTITY, and
every device of an identity hears what is sent to it, so two online owner devices both committed a
joiner's KeyPackage at one epoch (a fork), and two upgrading 0.11 devices both rebound in place.
`crypto_handler::we_commit_for_our_identity(mls, group_key, master, device, rooms, skip)`: true when
no LOWER-id online device of ours holds a leaf in this group as we see it (roster member, not
revoked; `skip` = devices being re-added). It gates the batch commit (Phase 2), the repair ask of an
unbound own leaf (`repair_unbound_leaves`; 0.14 has no in-place rebind and keeps no pre-0.12 signer:
a device that deferred to a sibling and is still unbound asks its catch-up responder) and the
sibling re-add. Leaf-aware on purpose: a presence-only choice deferred to a
sibling with no copy of the group, which never acts. Every KeyPackage goes to every online device
of the target's identity (`send_key_package_to_identity_of`), so the committing one holds it.
Not always (x2-hs286): a sibling re-added moments ago got the joiner's KeyPackage while it held no
copy of the group yet and dropped it ("not founding"), while the higher device took it, acked
"Commit" to the joiner, and on its next batch tick found the lower sibling seated and online and
deferred to it, dropping its queue: the joiner waited on an answer nobody honoured (pr_f5 setup,
3 of 10 runs on the Linux VM). Now the batch tick that defers hands every add it took to that sibling
as an `MlsKeyPackageForward` (`crypto_handler::lower_committing_sibling`, carried like any package);
the sibling unwraps it as the joiner's own KeyPackage and commits it. A leaf bound to another master never stands in, whatever the resolver says (R-RB-08; `lower_sibling` unit, harness `x2hs_a_deferring_owner_device_hands_the_joiners_key_package_to_its_sibling`, which holds the joiner's frames to the lower sibling so only the hand-over can seat it).
Fork heal: `epoch_catchup_responder` falls back to the lowest online master OTHER than the one
behind; `MlsManager::epoch_auth_digest_at` keeps the digest of recent epochs (as deep as the commit
cache), so a probe from an epoch we passed with a different digest is a fork, not a catch-up; of
two forks the one held by the authority's lowest online device (`acting_device`, presence only, so
both forks agree) stays, and a responder facing that device asks it for a repair instead of
repairing it; a digest-less hint (`SyncRequest.mls_epoch`) has its own cooldown key so it never
silences the digest probe. Tests `two_devices_of_the_owner_add_a_joiner_once`,
`a_fork_between_the_owners_devices_heals_without_a_restart`.

**Forks heal through the election: no leader rule reads which leaves declare (#135; 0.15
track a15-leader).** Under standing `Rule::admits` stands every bound leaf of an online device and a
responder is unfit only at its cap (`mls_rate::Duty::Answer`). Which leaves DECLARE the tally is
what a missed commit leaves stale: members on 0.12.2 leaves that upgraded while the others were
away each refresh their own side's leaves, so each copy of the resulting fork shows only its own
side declaring. 0.14 admitted only declaring leaves (while any was online) and counted a master
none of whose leaves declares unfit to answer, so each side's election kept the far side out: with
one member per side every election named nobody (#135; 0.14.1 added a "heal order" stand-in), and
with two per side each pair named its partner and no probe ever crossed (the dead end accepted
Nov 18). Now both copies rank the same masters from the CRDT and presence, name the same authority
and catch-up responder, probe across, and the fork rule keeps the authority's copy
(`is_authoritys_acting_device`, presence only). That needs 0.15 on every member of the side that does
not hold the authority's copy: a 0.14 member there still keeps undeclared leaves out, so that side
names only its own members, stays split as in 0.14 and heals once it updates (harness
`a15_leader_mixed_staggered_split_waits_for_the_far_side_to_update`; the other mixed shapes heal,
`a15_leader_mixed_*`, test knob `Knob::Rule014`). The 0.14.1 heal order (`heal_order`, `heal_target`,
`heal_leader`, the 0.14.1 `may_repair_held_leaf` heal clause, `LeadBook` heal asks) is deleted: it stood in only for an
empty election, which is now empty only where nobody else holds a leaf online, and its one
remaining case (an owner online only through a leafless device) has no group to answer with. A
member whose leaf predates the tally leads like any other: its first commit refreshes its own leaf
(`mls_turns`, off the cadence; `commit_membership` rides a declaring path), which the ratchet
takes. Traps: a responder may repair a leaf we hold only within 120 s after this device invited it (a
probe, a sync epoch hint, a fork-stay deferral or a repair ask; `may_repair_held_leaf`, the name now
of the HOL-SEC-209 gate), and when its `MlsKeyPackageRequest` states its copy (`view`, sent by every
0.15 requester through `key_package_request`) only if that copy is ahead of ours or the fork-rule
winner against our digest at ITS epoch (`stated_copy_needs_our_repair`, `epoch_auth_digest_at`:
the copy that stays can be behind ours, never refuse a stated epoch for being earlier). `view` is
optional, so it binds honest responders only; a modified client gets the window rule. A paced ask
skips the carry stage, so its hint is noted from the pacer's (device, server) pair, and again when a
pending queue releases it. So a new path that needs a responder's repair
must start with one of those invitations and build its request with `key_package_request`; a PRE-0.14 device (auth v2 dates from 0.12.0, so
0.12.2 and 0.13 log in to a 0.14 relay) that ranks first is elected too and, hearing no carried
KeyPackage, leads nothing while online, so joins and repairs wait for it to leave or update. The
0.15 relay refuses pre-0.14 clients (a room join without `pv:2`, track a15-relay), so this is left
only on a relay not yet updated (wiki `security_write_gates` §51). Legacy (old rule) servers are untouched. Harness
`t16_a_staggered_split_of_upgrades_with_the_owner_away_settles_when_everyone_returns` (the former
dead end), `t16_a_silent_fork_from_two_upgrades_heals_at_vc_join`,
`t16_a_silent_fork_between_members_heals_without_the_owner_and_holds_when_it_returns`,
`t16_a_member_fork_only_the_leader_notices_still_heals_onto_its_side`,
`a15_leader_an_admin_back_with_a_leaf_from_before_the_tally_leads`, `a15_leader_the_6ae8032a_fork_heals`
(the field case: owner online, one member online, two gone, a same-epoch fork),
`a15_leader_a_fork_heals_with_the_owner_away_for_good`; convergence checks
`t16_a_fork_among_three_members_heals_to_the_first_by_fold_position`,
`t16_a_staggered_split_with_the_owner_away_settles_when_everyone_returns`; units
`both_copies_of_a_fork_elect_one_leader_whatever_their_trees_declare`,
`trees_that_differ_only_in_who_declares_admit_the_same_masters`, `the_rule_matrix`,
`an_epoch_probe_asks_the_owner_whose_leaf_predates_the_tally`,
`unfit_masters_follow_each_masters_own_history`.

**A lone join's commit comes early (b15-joinfix, 0.15, `node/mls_batch_pace.rs`).** A KeyPackage
into a queue the last tick left EMPTY pulls the next tick in (`EarlyTick::due` before the loop's
`select!`, `Interval::reset_after`): `BATCH_WINDOW` (250 ms) after it, never sooner than `MIN_SPACING`
(500 ms) after the last tick, only at the quiet 2 s interval, and at most ONE early tick per regular
period (`spent`), so a stream of KeyPackages (identities are free; the anchored owner's commits are
rate-exempt) at most doubles the cadence. The tick itself is untouched, so every rule below (turns,
one committer per identity, standing, budgets, holds) judges the early tick as any other; KeyPackages
within the window still share one commit, and a queue the tick left non-empty (held ones) never pulls
a tick in. Measured in the
harness: queue to commit 250-560 ms instead of 0-2 s (`joinfix_a_lone_join_is_welcomed_without_waiting_for_the_batch_tick`).

**No MLS turn while away or down (2026-10-07, plan decision 6).** The relay hides a phone the app
left (`ws_client::backgrounded()`, the `relay_set_background` flag) from everyone, its own siblings
included, while the phone's own view of presence stays frozen, so the phone could still count itself
the committer beside the device the others now count. The elections are left as they are (the work
they queue is kept); the gate sits where an election turns into a commit: `crypto_handler::MlsTurn`,
asked once per batch tick, says no while the app is away or the socket is down (`Suspended`,
`SessionLost`), and after either says no until the session has been live for `MLS_TURN_SETTLE`
(2 s) so the commits replayed on resume are merged first. Off the turn, Phase 1 (repair asks) and
Phase 2 (both queues) wait untouched. Group creation (KeyPackage handler, parked admission,
subgroup reconcile) is skipped while away: nobody else would see the group. The vault coordinator
is never an away device (`is_vault_coordinator`; `elect_vault_coordinator` counts our identity only
through a sibling the others see; the event-driven rebalance waits). Tests
`a_backgrounded_phone_leaves_the_commit_to_its_desktop`,
`a_backgrounded_phone_commits_its_deferred_work_once_back`,
`a_phone_back_before_its_session_waits_for_the_replay`.

**Committer vs catch-up authority — these are DIFFERENT elections and must stay that way (2026-08-27).**
`elect_server_coordinator` prefers the OWNER for the server group, because a single authoritative
committer keeps epochs linear. An owner our direct probe found silent (`LeadBook::skipped`, carried in
`Holders.silent`, read by `Rule::silent`) is passed over there and left out of the fallback too, and
so in `elect_subgroup_coordinator`: an owner holding a copy echoes every probing DEVICE (the echo gap
is keyed by device, not master: two siblings probing within 5 s left one silent, two committers) and
every prober holding a bound leaf in its copy, so silence means its leaf in our tree has no copy
behind it (a Welcome its device holds, or never got); deferring to it stalled the stand-in's sweep
until the owner asked again (up to 60 s, a16 a-ownseat). Any MLS frame or commit from its leaf ends
the silence (`MlsManager::decrypt_fresh`, `process_commit_judged_then`). While we pass over it,
`probe_silent_owners` (batch tick) probes it straight, subgroups too, so its first echo after it
installs a copy gives it the lead back; its skip has its own slot and ends only by contact. Contact can come after both sides committed at one epoch (a late catch-up we skip): an owner commit into our epoch other than ours ("ours" = the commit-cache entry at that epoch, keyed by the epoch our MERGE produced, never the frame's label, HOL-SEC-281), skipped as a broadcast or a catch-up entry and sent by a leaf our copy certifies as the owner's (`note_fork_on_skip`), keeps `probe_silent_owners` probing that owner while our epoch stays there, else the subgroup stayed forked until the owner's next VC join. The join
answerer reads `standing::join_rule` (no silence): the owner answers joins from the CRDT. Residual:
an owner that installs a held Welcome just as the stand-in commits is one epoch behind and can commit
there before the catch-up lands (a fork the heal resolves). `group_authority` mirrors that for "who speaks for this group".
But `epoch_catchup_responder(state, channel_id, local, ws, behind)` — who answers a commit
catch-up — runs the same election with the peer that is BEHIND excluded, because **the authority
cannot serve itself.** An owner that went offline across an epoch it did not author comes back
stale, `group_authority` names it again the moment it is reachable, so its own `send_epoch_probe`
bailed ("our epoch defines the group") and the member actually holding the newer epoch refused
("not the authority"). Both deferred to the owner, and the owner was the stale one. `send_epoch_probe`
passes ITSELF as `behind`; `handle_epoch_hint`'s serve branch passes the requester, so both sides
elect the same single responder and there is still no room-wide echo.

`handle_epoch_hint` also takes `direct_probe: bool`. An `MlsEpochProbe` is ADDRESSED to us, so we
answer it and skip the election — re-electing there reopens the deadlock from the other side, since
the asker picks its target from ITS membership view and a returning owner's CRDT is a delta behind
by definition. Only the `SyncRequest`-rider call site elects. A hint from a peer we do not yet know
as a member gets no epoch SERVICE, but if it reports a HIGHER epoch we still self-probe: that is the
reconnect race, where a member admitted while we were away hints us before our CRDT delta lands, and
returning there used to discard the only heal trigger with nothing to re-send it.

**`MlsKeyPackageRequest` answers even when we already hold the group.** Holding it is not a reason to
refuse: the requester is the authority on whether our leaf needs replacing, and it only asks on a real
signal (the PeerJoined coordinator when we hold no leaf; `handle_epoch_hint`'s repair arm when our
epoch is stale and the commit cache cannot bridge it, having already queued our removal). Refusing
deadlocked that repair. Re-adding an existing leaf is safe — the batch processor's "sender already a
leaf" branch drops the stale one sharing our credential in the SAME commit.

**KeyPackage handler exception:** When processing an incoming KeyPackage, the sender is excluded from coordinator election (they sent it because they lost their group). The handler builds a custom candidate list filtering out `peer_str` instead of using `is_mls_coordinator()`. Without this, the lowest-peer-ID member losing their group creates a permanent recovery deadlock.

**A new device's leaf (session 24, fleet `device_link` G7).** The sender is ALSO excluded by the master certified in its KeyPackage (`sender_leaf.master`): a just-linked device's KeyPackage rode the Relay lane then (it rides Olm since 0.14) and outran its roster, so the receiver's resolver could not yet tie it to the owner, kept the owner (the sender's own identity) as the preferred committer and skipped the KeyPackage; the owner never saw it. Nothing asked again without channel traffic, so the new device stayed leafless: friends' posts reached it only as hints and its own posts took the Olm fallback, which skipped its own siblings. Three fixes: batch-tick phase 0b re-asks for any server group a CRDT member does not hold once `MLS_BOOTSTRAP_TIMEOUT` lapses (`request_server_leaf`: the owner, our own siblings when the owner is our identity, they re-add a sibling, else the lowest online member); the receiver exclusion above; `olm_fanout_channel_envelope` no longer skips our own identity (our device is never in `ws_room_peers`). Harness `a_new_device_whose_first_leaf_ask_is_lost_asks_again`, `a_leafless_devices_post_reaches_its_sibling`, `the_owners_new_device_gets_its_leaf_and_every_post`.

### Unit Tests

Four tests verify coordinator election:
- `coordinator_election_lowest_wins` — with all 3 peers online, lowest wins regardless of caller
- `coordinator_election_single_member` — single member is always coordinator (even with empty room map, since local peer is always "online")
- `coordinator_election_offline_skipped` — offline peer skipped; but if offline peer IS the local caller, they consider themselves online
- `coordinator_election_empty_members` — empty list returns `None`

---

## olm_manager.rs — Olm Double Ratchet DM Encryption

File: `rust/hollow_core/src/crypto/olm_manager.rs`

### OlmManager Structure

```rust
pub(crate) struct OlmManager {
    account: Account,                    // vodozemac Olm Account (Curve25519 + Ed25519 keys)
    sessions: HashMap<String, Session>,  // peer_id -> Olm Session
    outbound_only: HashSet<String>,      // peers with outbound-only sessions (produce PreKey type 0)
}
```

The `account` holds the local Curve25519 identity key and one-time key generation. Each `Session` is a Double Ratchet session with a specific peer. The `outbound_only` set tracks peers whose session was created via `create_outbound_session` — these sessions produce PreKey (type 0) messages for ALL encryptions until replaced by an inbound session.

### Lifecycle

#### New Account

`OlmManager:new() -> Self`

Creates a fresh vodozemac `Account` with new Curve25519 + Ed25519 keys. Empty session map and outbound_only set.

#### Restore from Persistence

`OlmManager:from_pickles(account_json, sessions: Vec<(String, String)>) -> Result<Self, String>`

Restores from JSON pickles stored in SQLCipher. Steps:
1. Deserialize account pickle from JSON, restore via `Account::from_pickle()`.
2. For each `(peer_id, session_json)` pair, deserialize and restore via `Session::from_pickle()`.
3. `outbound_only` is initialized empty — conservatively assumes restored sessions might be outbound, but on first PreKey received from a peer the session gets replaced anyway.

### Key Management

`OlmManager:identity_key_base64() -> String`

Returns the local Curve25519 identity key as unpadded base64. Used in key exchange and included in PreKey messages.

`OlmManager:generate_one_time_key() -> String`

Generates exactly 1 one-time key, marks it as published, returns it as unpadded base64. One-time keys are consumed during outbound session creation — each is used exactly once, then discarded.

### Session Creation

#### Outbound Session (Initiator)

`OlmManager:create_outbound_session(peer_id, their_identity_key_b64, their_otk_b64) -> Result<(), String>`

Creates an outbound session using:
- The peer's Curve25519 identity key
- The peer's one-time key (consumed)

Uses `SessionConfig::version_2()` (vodozemac 0.11.2 with the `experimental-session-config` feature; outbound setup is fallible). Refuses a small-order identity key or one-time key first (`small_order`). Inserts the session into the `sessions` map and marks the peer in `outbound_only`.

**Outbound-only behavior:** All messages encrypted on this session produce PreKey (type 0) messages. This continues until the session is replaced by an inbound session (when the peer responds). This is vodozemac's behavior — the ratchet needs a response to advance past the PreKey stage.

#### Inbound Session (Responder)

`OlmManager:create_inbound_session(peer_id, their_identity_key_b64, pre_key_message_bytes) -> Result<Vec<u8>, String>`

Creates an inbound session from a received PreKey message. Steps:
1. Decode the peer's identity key from base64.
2. Parse `pre_key_message_bytes` as `OlmMessage::PreKey` (type 0). Errors if it's a Normal message.
3. Call `account.create_inbound_session(SessionConfig::version_2(), their_identity_key, &pre_key_msg)` (HOL-SEC-161: `open_prekey` first refuses a PreKey whose wire version is not v2's, a small-order key, and since 0.14 a small-order INNER ratchet key, which vodozemac would only refuse at our first send, leaving a session that never answers): returns the new session plus the decrypted plaintext.
4. Insert the session (replaces any existing session for this peer).
5. Remove peer from `outbound_only` — inbound-derived sessions produce Normal (type 1) messages.

Returns the decrypted plaintext bytes.

### Encrypt / Decrypt

`OlmManager:encrypt(peer_id, plaintext) -> Result<(usize, Vec<u8>), String>`

Encrypts plaintext for a peer. Returns `(message_type, ciphertext_bytes)`:
- `message_type = 0` — PreKey message (contains session establishment data)
- `message_type = 1` — Normal message (Double Ratchet)

Fails with error if no session exists for the peer. Since vodozemac 0.11 encrypt is fallible: a session whose encrypt fails is RETIRED at once (`retire_session`, counted as a send), so the next send re-keys and no stored copy of it comes back (test `a_session_that_cannot_encrypt_is_retired_so_the_next_send_re_keys`).

`OlmManager:decrypt(peer_id, message_type, ciphertext_bytes) -> Result<Vec<u8>, String>`

Decrypts a message from a peer. Reconstructs the `OlmMessage` from type + bytes, then decrypts via the session. Returns plaintext bytes.

### PreKey Race Handling

`OlmManager:try_decrypt_prekey_with_existing(peer_id, ciphertext_bytes) -> Result<Vec<u8>, String>`

Handles the case where two PreKey messages arrive from the same outbound session. After the first PreKey creates an inbound session, a second PreKey from the same batch can be decrypted using the existing session. This avoids the need to create a new inbound session for every PreKey.

The race scenario: Alice sends multiple messages before Bob responds. All are PreKey (type 0) because vodozemac's outbound session always produces PreKey until the ratchet advances. Bob processes the first PreKey with `create_inbound_session`, then subsequent PreKeys from the same session use `try_decrypt_prekey_with_existing`.

### Dual-PreKey Race (Glare Prevention)

When both peers simultaneously send `KeyRequest` and respond with `KeyBundle`, both create outbound sessions → incompatible ratchets → MAC tag mismatch on first decrypt. The test `test_dual_prekey_creates_incompatible_sessions` verifies this.

`OlmManager::open_prekey` settles this alone: when both sides built outbound sessions, the LOWER device keeps its session, the higher one switches to it, and the replaced session retires (decrypt-only, capped by `RETIRED_KEPT`). The KeyBundle arm never defers. The old `key_bundle_sent_to` deferral was removed in s43 (2026-10-09): its record went stale whenever a bundle was dropped, never read, or used long ago, and wedged the higher device until the 30 s sweep. Tests: `olm_true_glare_converges_on_the_lower_devices_session`, `olm_an_answered_bundle_is_no_glare_later`, `olm_a_bundle_the_peer_never_read_is_no_glare`, `olm_a_key_bundle_that_never_left_is_no_glare`.

### Session Management

`OlmManager:has_session(peer_id) -> bool` — checks session existence.

`OlmManager:remove_session(peer_id)` — removes session and clears `outbound_only` flag. Used before replacing with a new inbound session during dual-PreKey resolution.

`OlmManager:mark_session_bidirectional(peer_id)` — removes from `outbound_only` set. Called when a `SessionAck` is received from the peer, confirming they created an inbound session and the ratchet has advanced. After this, the outbound session produces Normal (type 1) messages.

### Serialization for Persistence

`OlmManager:account_pickle_json() -> Result<Pickle, String>`: serializes the account via `pickle_json` (sized, wiped on drop).

`OlmManager:session_pickle_json(peer_id) -> Result<Option<Pickle>, String>`: serializes a specific session. Returns `None` if no session exists.

### Base64 Utilities

`OlmManager:encode_base64(data) -> String` — standard base64 encoding.

`OlmManager:decode_base64(data) -> Result<Vec<u8>, String>` — standard base64 decoding.

### Session Lifecycle Summary

The complete DM handshake:
1. **Key exchange:** Alice obtains Bob's identity key + one-time key (via `KeyBundle` message). **The bundle is DEVICE-SIGNED and verified before use — see "Authenticated key exchange" below.**
2. **Outbound session:** Alice calls `create_outbound_session("bob", bob_identity, bob_otk)`.
3. **First message:** Alice encrypts — produces PreKey (type 0) with embedded session establishment data. Identity key is attached to the `HavenMessage::Encrypted` envelope.
4. **Inbound session:** Bob receives PreKey, calls `create_inbound_session("alice", alice_identity, prekey_bytes)` — decrypts and establishes session.
5. **Reply:** Bob encrypts — produces Normal (type 1) because inbound-derived sessions always produce Normal.
6. **Ratchet advance:** Alice decrypts Bob's Normal reply — her ratchet advances. All subsequent Alice encrypts produce Normal (type 1).

If multiple PreKeys arrive before step 4, Bob uses `try_decrypt_prekey_with_existing` for the extras.

### Authenticated key exchange (root of trust) — 0.8.2

`KeyBundle` and `KeyRequest` carry `to` / `ts` / `sig` / `pk`, signed with the sender's **DEVICE** Ed25519 key. Verified in the swarm handlers (`verify_key_exchange` + `key_exchange_device_unauthorized`, crypto_handler.rs) BEFORE any session is created.

**Why.** Until 0.8.2 the bundle carried the Curve25519 keys with nothing binding them to an Ed25519 identity. The relay carries those keys, so a hostile relay could substitute its own, decrypt, re-encrypt to the real recipient and forward — an invisible MITM on every DM. An unsigned `KeyRequest` additionally forced a session teardown on demand. Reported externally; see `project_security_disclosure_2026_07`.

**Canonical payloads** (crypto_handler.rs):
```
hollow-keybundle:{sender_device}:{recipient_device}:{identity_key}:{one_time_key}:{ts}
hollow-keyrequest:{sender_device}:{recipient_device}:{ts}
```
`sender` binds the signature to the claimed peer_id, `recipient` blocks reflection at a third party, both keys block re-pairing a valid signature with substituted keys, `ts` blocks replay after rotation (`KEY_EXCHANGE_SKEW_SECS` = 300).

**DEVICE key, not master.** `verify_message_signature` re-derives the peer_id from `pk`, so a device signature is self-verifying against the peer_id the transport reports — no resolver lookup, no cold-start hole. The master→device link is enforced separately by `verify_device_list`, and the two compose:

```
identity (known out of band) → master-signed device list → device key → signed bundle → Olm keys
```

**A signature alone is insufficient.** `key_exchange_device_unauthorized()` also requires a device that maps to a KNOWN master to appear in that master's signed list — otherwise a relay could mint a keypair, sign with it, report the frame as coming from that new device, and speak in the victim's name. An unknown device resolves to itself (single-device / first contact), where `sender_device == master` makes the signature check complete on its own.

**`REQUIRE_SIGNED_KEY_EXCHANGE`** (crypto_handler.rs) is `true`. Unsigned key exchange is refused outright. Consequence: a pre-0.8.2 client cannot complete NEW key exchange with 0.8.2 in either direction. **Existing sessions are unaffected** — a live session never requests a bundle — so impact is new contacts and re-keys with stale peers, self-healing on update. The full multi-node harness passes with enforcement ON; that is the end-to-end proof every node both produces and verifies signed frames. Re-run `cargo test --lib test_harness` if this is ever touched.

**Not covered:** this authenticates the exchange against a peer_id. A peer_id substituted BEFORE first contact (tampered invite link) still yields a valid chain to the wrong person. Key-change warnings and out-of-band verification (safety numbers) remain unimplemented — spec in repo `tmp2.txt`, see `project_signed_key_exchange_root_of_trust`.

### Unit Tests

- `test_alice_bob_session` — full handshake: outbound -> PreKey -> inbound -> reply -> Normal
- `test_pickle_round_trip` — serialize/restore account + session, verify identity key preserved and encryption works
- `test_multiple_prekeys_from_same_session` — two PreKeys from same outbound session, second decrypted with existing
- `test_dual_prekey_creates_incompatible_sessions` — simultaneous outbound sessions produce incompatible sessions (expected, handled by re-keying)
- `test_inbound_session_produces_normal_messages` — 100 encrypts after inbound session, all type 1
- `test_outbound_session_upgrades_after_receiving_reply` — after receiving Normal reply, outbound session produces Normal (100 encrypts, all type 1)

---

## mls_manager.rs — MLS Group Encryption

File: `rust/hollow_core/src/crypto/mls_manager.rs`

### MlsManager Structure

```rust
pub(crate) struct MlsManager {
    provider: OpenMlsRustCrypto,                   // OpenMLS crypto provider
    signer: SignatureKeyPair,                       // Ed25519 signing keypair for MLS
    credential_with_key: CredentialWithKey,         // BasicCredential (peer_id bytes) + signature public key
    groups: HashMap<String, MlsGroup>,              // OPAQUE group key -> MLS group
}
```

**Ciphersuite:** `MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519`
- Key exchange: X25519 Diffie-Hellman
- Encryption: AES-128-GCM
- Hash: SHA-256
- Signatures: Ed25519

The `groups` map is keyed by an OPAQUE group-key string, not strictly a server_id. Normally a server's group key IS the bare `server_id`, but per-channel MLS subgroups (Option B, 2026-06-22) add a SECOND kind of key: `crate::crypto::subgroup_id(server, channel)` = `"{server}#{channel}"` for a RESTRICTED text channel (visibility != Everyone, non-public), encrypted under its own group so non-qualifying members can't decrypt. `split_group_key(key) -> (server, Option<channel>)` is the inverse used by the batch timer + bootstrap handlers. All `MlsManager` methods (`create_group`/`add_members_batch`/`encrypt`/`decrypt`/`process_commit`/`export_secret`/`epoch`/`remove_group`/`group_members`) take this opaque key. `from_persisted` must be given EVERY key to restore (server ids + restricted-channel subgroup ids) or the subgroup data in the storage blob isn't instantiated. DMs use Olm, not MLS. The credential identity is the raw device `peer_id` bytes (multi-device: one leaf per device), so `group_members()` returns device ids. See `project_per_channel_mls_subgroups` memory.

### Lifecycle

#### New MLS Identity

`MlsManager:new(identity_id) -> Result<Self, String>`

Creates a fresh MLS identity:
1. Create `OpenMlsRustCrypto` provider (default).
2. Generate Ed25519 `SignatureKeyPair` for the MLS ciphersuite (FRESH each call → distinct devices get distinct signature keys).
3. Store the signer in the provider's storage (OpenMLS requires this).
4. Create `BasicCredential` with `identity_id.as_bytes()` as identity.
5. Combine into `CredentialWithKey` (credential + public signature key).

**Multi-device (Step 6):** the caller seeds with the **`device_peer_id`** (NOT the master), so each of a person's devices holds its own distinct leaf credential and can be a separate MLS group member. `MlsManager::credential_identity()` reads the id baked into the leaf credential — used at startup to detect a credential inherited from ANOTHER device (a linked sibling that imported the source device's DB) which must be regenerated (else `DuplicateSignatureKey` on add / `CannotDecryptOwnMessage` on receive). See `feedback_mls_sibling_identity_collision`.

#### Remove leaves by identity (multi-device)

`MlsManager:remove_identity_leaves(server_id, credential_ids: &[&str]) -> Result<Vec<u8>, String>` — removes EVERY leaf whose credential is in `credential_ids`, in a single commit. The canonical multi-device removal: the caller passes `{master} ∪ devices_for(master)` so all of a kicked/banned human's leaves drop at once. `remove_member`/`remove_members_batch` delegate to it. Skips ids with no matching leaf (idempotent).

#### Restore from Persistence

`MlsManager:from_persisted(signer_bytes, credential_bytes, storage_blob, server_ids) -> Result<Self, String>`

Restores from SQLCipher-persisted state:
1. Create fresh `OpenMlsRustCrypto` provider.
2. If `storage_blob` is provided, deserialize the MemoryStorage HashMap into the provider. Format: `u64 count`, then for each entry: `u64 key_len, u64 value_len, key_bytes, value_bytes` (all big-endian).
3. Deserialize `signer` and `credential_with_key` from serde JSON.
4. Store the signer in the provider.
5. For each `server_id`, attempt to load the MLS group from the provider's storage via `MlsGroup::load()`. Groups that exist are inserted into the `groups` map; missing groups are silently skipped (pre-MLS servers).

### Serialization for Persistence

`MlsManager:signer_bytes() -> Result<Vec<u8>, String>` — serde JSON of the `SignatureKeyPair`.

`MlsManager:credential_bytes() -> Result<Vec<u8>, String>` — serde JSON of the `CredentialWithKey`.

`MlsManager:take_save() / take_whole_save() -> Result<MlsSave, String>` — the changed rows (or every row, replacing what is stored for this manager's scopes). `serialize_storage()` (test-only) still writes the pre-0.13 blob: `u64 entry_count` followed by `(u64 key_len, u64 value_len, key_bytes, value_bytes)`, big-endian.

### KeyPackage Generation

`MlsManager:generate_key_package() -> Result<Vec<u8>, String>`

Generates a KeyPackage for distribution to the server coordinator. The KeyPackage contains the member's public key material and credential. It is TLS-serialized for transmission. KeyPackages are single-use — each must be consumed by exactly one `add_member` call.

### Group Lifecycle

#### Create Group (Server Owner)

`MlsManager:create_group(server_id) -> Result<(), String>`

Creates a new MLS group with:
- `GroupId` = `server_id.as_bytes()`
- Ratchet tree extension enabled (`use_ratchet_tree_extension(true)`)
- The creating member's credential

Only the server owner/coordinator calls this. The group starts with 1 member (the creator).

#### Add Single Member

`MlsManager:add_member(server_id, key_package_bytes) -> Result<(Vec<u8>, Vec<u8>), String>`

Adds one member to the MLS group. Steps:
1. Deserialize and validate the `KeyPackageIn` against the ciphersuite.
2. Call `group.add_members()` — returns `(commit, welcome, group_info)`.
3. TLS-serialize the commit and welcome.
4. Return `(commit_bytes, welcome_bytes)`.

**Critical:** The caller MUST call `merge_pending_commit()` after broadcasting the commit. The commit is pending until merged — the group epoch does not advance until merge.

#### Batch Add Members

`MlsManager:add_members_batch(server_id, key_packages: &[(String, Vec<u8>)]) -> Result<(Vec<u8>, Vec<u8>, Vec<String>), String>`

Adds multiple members in a single commit (single epoch advance). Steps:
1. Get current member list to check for duplicates.
2. For each `(peer_id, kp_bytes)`, skip if already a member, otherwise deserialize and validate.
3. If no valid new members remain, return error.
4. Call `group.add_members()` with all validated KeyPackages at once.
5. Return `(commit_bytes, welcome_bytes, added_peer_ids)`.

All added members join from the same Welcome message. Single epoch advance is more efficient than adding one-by-one (which would require N epoch advances and N commit broadcasts).

#### Remove Member

`MlsManager:remove_member(server_id, peer_id) -> Result<Vec<u8>, String>`

Removes a member from the MLS group. Steps:
1. Find the member's leaf index by matching `credential.serialized_content()` against `peer_id.as_bytes()`.
2. Call `group.remove_members()` with the leaf index.
3. TLS-serialize and return the commit.

Caller must call `merge_pending_commit()` after broadcasting. After removal, the epoch advances and the removed member's key material is excluded from future encryptions (forward secrecy).

`MlsManager:remove_members_batch(server_id, peer_ids: &[&str]) -> Result<Vec<u8>, String>`

Removes multiple members in a single commit (single epoch advance). Collects all leaf indices, calls `group.remove_members()` with the full slice. Skips peers not found in the group. Used by the batch timer for recovery removals and stale member cleanup.

#### Join from Welcome

`MlsManager:join_from_welcome(server_id, welcome_bytes) -> Result<(), String>`

Called by a new member to join a group from a received Welcome message. Steps:
1. TLS-deserialize the `MlsMessageIn` and extract the `Welcome` body.
2. Create a `StagedWelcome` from the Welcome (with ratchet tree extension enabled, no separate ratchet tree).
3. Convert the staged welcome into a full `MlsGroup`.
4. Insert into the `groups` map.

### Epoch Management

#### Merge Pending Commit (Committer)

`MlsManager:merge_pending_commit(server_id) -> Result<(), String>`

Called by the committer (coordinator) after broadcasting an add/remove commit. Advances the local group state to the new epoch. Must be called before any further group operations.

#### Process Commit (Other Members)

`MlsManager:process_commit(server_id, commit_bytes) -> Result<(), String>`

Called by non-committer members when they receive a commit message. Steps:
1. TLS-deserialize the `MlsMessageIn`.
2. Convert to protocol message.
3. `group.process_message()` — returns processed content.
4. Verify it's a `StagedCommitMessage`, then `group.merge_staged_commit()`.
5. Epoch advances to match the committer's epoch.

### Encrypt / Decrypt

`MlsManager:encrypt(server_id, plaintext) -> Result<Vec<u8>, String>`

Creates an MLS application message. Uses `group.create_message()` with the signer. Returns TLS-serialized ciphertext. All group members can decrypt this message.

`MlsManager:decrypt(server_id, ciphertext) -> Result<(Vec<u8>, String), String>`

Decrypts an MLS application message. Steps:
1. TLS-deserialize the `MlsMessageIn`.
2. Convert to protocol message.
3. `group.process_message()` — returns processed content with sender credential.
4. Extract sender's peer_id from `credential.serialized_content()` (the `BasicCredential` identity bytes).
5. Verify it's an `ApplicationMessage`, extract plaintext bytes.
6. Returns `(plaintext, sender_peer_id)`.

Errors on `ProposalMessage` or `StagedCommitMessage` — those are handled by `process_commit`.

### SFrame Key Derivation

`MlsManager:export_secret(server_id, label, context, key_length) -> Result<Vec<u8>, String>`

Exports an epoch secret for SFrame key derivation (voice/video encryption). Parameters:
- `label`: `"sframe"` for media encryption keys
- `context`: typically empty (`b""`)
- `key_length`: typically 32 bytes (AES-128-GCM key)

All group members at the same epoch derive the **same secret** — this is how SFrame keys are synchronized without explicit key exchange. When the epoch changes (membership add/remove), the exported secret changes, providing forward secrecy for media streams.

### Group Query Functions

`MlsManager:has_group(server_id) -> bool` — checks if a group exists.

`MlsManager:member_count(server_id) -> usize` — number of members in the group. Returns 0 if no group.

`MlsManager:epoch(server_id) -> Result<u64, String>` — current epoch number. Monotonically increasing.

`MlsManager:group_members(server_id) -> Vec<String>` — list of peer IDs extracted from member credentials.

`MlsManager:remove_group(server_id)` — removes the group from both the in-memory map and the OpenMLS provider storage. The provider storage deletion is important: without it, `join_from_welcome` would hit a `GroupAlreadyExists` error when re-joining a server.

### Helper Functions

`read_u64(cursor) -> Result<u64, String>` — reads big-endian u64 from a byte cursor. Used by `from_persisted` for storage deserialization.

`read_bytes(cursor, len) -> Result<Vec<u8>, String>` — reads `len` bytes from a cursor.

### Unit Tests

- `test_create_group_and_has_group` — create group, verify existence and member count (1)
- `test_two_members_encrypt_decrypt` — full cycle: create group, add member, join from welcome, bidirectional encrypt/decrypt with sender identity verification
- `test_remove_member_forward_secrecy` — three members, remove one, verify removed member cannot decrypt post-removal messages (forward secrecy)
- `test_storage_serialization_roundtrip` — serialize/restore MLS state, verify group survives and encryption works after restore
- `test_credential_maps_to_peer_id` — verify `group_members()` returns the correct peer_id from credential
- `test_generate_key_package` — verify KeyPackage generation and re-deserialization
- `test_batch_add_six_members` — batch add 6 members, verify all 7 can communicate, single epoch advance
- `test_batch_add_skips_duplicates` — existing member in batch is skipped, new member added
- `test_batch_add_empty_returns_error` — empty batch returns error
- `test_batch_add_single_member` — batch of 1 works identically to single add
- `test_six_members_all_communicate` — every member sends a message, every other member decrypts it (N x N communication)
- `test_export_sframe_secret` — both members derive the same 32-byte SFrame key, epochs match
- `test_sframe_key_rotates_on_membership_change` — SFrame key changes when membership changes (epoch advance), all members agree on new key

---

## store.rs — CryptoStore (Olm Persistence Actor)

File: `rust/hollow_core/src/crypto/store.rs`

### Architecture

The `CryptoStore` is a fire-and-forget persistence actor that runs on a `spawn_blocking` thread. It owns a `rusqlite::Connection` (which is `!Send`) and receives save commands via an unbounded mpsc channel. The in-memory `OlmManager` is the authoritative source of truth; the DB is only for restart persistence.

### CryptoStoreCmd Enum

```rust
pub(crate) enum CryptoStoreCmd {
    SaveAccount(Pickle),                         // account pickle (Zeroizing)
    SaveSession { peer_id, pickle: Pickle, version: SessionVersion, saved: Option<watch::Sender<Saved>> },  // max-wins (AR-30)
    // ... MLS saves and the rest: see crypto/store.rs
}
```

### CryptoStore Structure

```rust
pub(crate) struct CryptoStore {
    cmd_tx: mpsc::UnboundedSender<CryptoStoreCmd>,
}
```

Only holds the send half of the channel. The receive half lives in the blocking task.

### open()

`CryptoStore:open(db_path, passphrase) -> Result<Self, String>`

Spawns the persistence actor:
1. Create an unbounded mpsc channel.
2. `tokio::task::spawn_blocking` — this OS thread owns the `MessageStore` connection.
3. Inside the blocking thread: open `MessageStore` (SQLCipher DB), then loop with `cmd_rx.blocking_recv()`.
4. On `SaveAccount(pickle)` — calls `store.save_olm_account(&pickle)`.
5. On `SaveSession { peer_id, pickle }` — calls `store.save_olm_session(&peer_id, &pickle)`.
6. Loop exits when the channel is closed (all senders dropped).

### save_account() / save_session()

`CryptoStore:save_account(pickle_json)` — sends `SaveAccount` command. Fire-and-forget (unbounded send, error ignored).

`CryptoStore:save_session(peer_id, pickle_json)` — sends `SaveSession` command. Fire-and-forget.

Both are called from `crypto_handler:persist_crypto_state()` after every Olm encrypt/decrypt operation.

---

## MLS Persistence (via MessageStore)

MLS state is persisted via the CryptoStore actor from `crypto_handler:persist_mls_state()`: the signer and credential blobs in `mls_identity`, the store by row in `mls_storage` (scope `''` = the live store, `past:{epoch}:{group}` = a kept past epoch). A 0.12 database still holds the whole store in `mls_identity.storage_data`; it loads, and the first save writes every row and sets the blob NULL.

On startup, `MlsManager::load_from(store, group_keys)` restores the rows (laid over a leftover blob) and loads the named groups; a push fetch reads only its server's past epochs (`load_mls_rows_in`), the others stay on disk untouched.

**Past epochs (0.13, G1 scale fix 4):** OpenMLS's own `max_past_epochs` window kept each past epoch's member list inside the message secrets it rewrites on EVERY message (63 ms per message at 1k members, 0.6 s at 10k). The groups now run `max_past_epochs(0)`, and every merge (`merge_pending_commit`, an accepted or held commit) first copies the group's rows into a store of their own (`crypto/mls_past.rs`, 3 per group); a frame from an older epoch opens there (`decrypt_fresh`), against that epoch's tree. The copy never holds epoch key pairs, its group state is stored as `Operational` (mid-merge it is our staged commit, which holds the NEXT epoch's secrets and path keys), its init, exporter, external and resumption secrets are zeroed, and its message secrets live beside the packed row, so a late frame's consumed keys leave the disk. An unpacked copy leaves RAM after 10 idle minutes. Any NEW merge path must go through `PastEpochs::capture` + `keep`, else frames from the epoch before it stop opening. At the upgrade from 0.12.2 the past epochs OpenMLS kept are dropped once (channel sync serves those frames). A blob in `mls_identity.storage_data` always wins over rows (a 0.12 build ran after a downgrade); the first save replaces the rows.

**Multi-device regeneration (Step 6, swarm.rs MLS load block):** after restoring, the node checks `mgr.credential_identity()`. If the credential isn't ours — `cred != device_peer_id && (cred != master_peer_str || has_sibling)` where `has_sibling = devices_for(master).any(!= our device)` — it `clear_mls_identity()`s and mints a FRESH one (a linked sibling inherited the source device's identity). A LEGACY SOLE single-device install (no siblings, cred == master) is kept untouched — re-keying its leaf would orphan servers it owns. `import_pending_link` (api/storage.rs) ALSO clears the inherited MLS identity right after a link import (deterministic, primary path). `MessageStore::clear_mls_identity()` deletes the singleton row. See `feedback_mls_sibling_identity_collision`.

---

## Encryption Layer Summary

| Layer | Scope | Algorithm | Key Exchange | Library |
|-------|-------|-----------|--------------|---------|
| Message signing | All messages | Ed25519 | N/A (identity keys) | ed25519-dalek (via NativeKeypair) |
| DM encryption | 1:1 DMs | Olm Double Ratchet (Curve25519) | PreKey bundle (identity + OTK) | vodozemac |
| Server encryption | Server channels | MLS (X25519 + AES-128-GCM) | KeyPackage + Welcome | OpenMLS 0.9 |
| Voice/video encryption | Media streams | SFrame (AES-128-GCM) | Derived from MLS epoch secret | Custom (export_secret) |
| Storage-node blobs (0.16) | Files on storage nodes | AES-256-GCM, 1 MiB chunks, key-committed index | Fresh key per file, carried in the MLS/Olm FileHeader | aes-gcm (`node/blob.rs`) |

### Key Security Properties

- **Forward secrecy (DMs):** Olm Double Ratchet — compromising current keys does not reveal past messages.
- **Forward secrecy (servers):** MLS epoch advances on membership changes — removed members cannot decrypt future messages.
- **Post-compromise security (MLS):** New epochs generate fresh key material, recovering security after a key compromise.
- **Message authenticity:** Ed25519 signatures with PeerId derivation verification prevent sender spoofing.
- **SFrame key rotation:** SFrame keys rotate automatically on every MLS epoch change (membership add/remove), ensuring removed voice participants lose decryption ability.
- **MLS epoch staleness after reconnection:** Sync requests, shard coordination, and voice channel state changes use plaintext `HavenMessage` (not MLS `MessageEnvelope`) because MLS epochs may be stale after reconnection.

### Critical Implementation Notes

- `outbound_only` tracking in OlmManager: outbound sessions produce PreKey (type 0) for ALL messages until replaced by inbound session or marked bidirectional via `SessionAck`.
- `merge_pending_commit` MUST be called by the committer after broadcasting any add/remove commit. Without it, the committer's group state is inconsistent.
- `remove_group` MUST delete from OpenMLS provider storage (not just the HashMap) to avoid `GroupAlreadyExists` on re-join.
- All MLS encrypted messages in a server room are broadcast to ALL members — targeted messages still encrypt for the whole group to keep ratchets in sync, with a `target` field for selective processing.
- **Storage-node blobs (`node/blob.rs`, hollow-blob1, track S1):** AES-GCM is not key-committing, so the `.idx` object starts with `SHA-256("hollow-blob-commit1" || key || prefix || stored_len)` and the blob id hashes the whole index: the signed pin then fixes the one key that opens the blob (a two-key ciphertext vector in `tests/blob_vectors.json` proves the hole and the refusal). Readers check index shape, id, size, commitment in that order (the node's faults before the BlobRef's, `BlobError::fault()`), then each chunk's hash BEFORE GCM. Senders pad with Padme (`padded_len`, zero bytes, checked); readers take only the padded or the exact length. The only production way to seal under an existing key is `BlobOpener::reseal`, which checks each chunk against the pinned index before the sink sees it. Vectors come from an independent Python script and are shared with hollow-blobd; regenerate both sides together.
- The `zeroize` features of aes-gcm, aes, ghash and polyval are on (Cargo.toml), so every AES-GCM cipher in the crate wipes its round keys on drop; polyval's aarch64 PMULL backend still keeps H (upstream TODO).
- CryptoStore persistence is fire-and-forget — if the blocking thread crashes, crypto state is lost on restart but the in-memory OlmManager continues functioning.

---

## Safety Numbers — Out-of-Band Contact Verification (`crypto/safety_number.rs`)

Answers "is the peer_id itself right?" — the gap the signed key exchange leaves open. Authenticating a key exchange against a peer_id proves nothing if the peer_id came from a tampered invite link in the first place.

### Derivation

Per identity, from the raw 32-byte Ed25519 public key:

```
h = SHA-512( VERSION(2B) || "hollow-safety-number" || pubkey )
repeat 5200x:  h = SHA-512( h || pubkey )
digits = 6 chunks of 5 bytes from h[..30], each big-endian % 100000 → "%05d"
```

The 5200 iterations are a deliberate cost parameter (matches Signal): brute-forcing a key whose displayed digits collide with a target costs 5200 hashes per attempt.

`safety_number(a, b)` sorts the two 30-digit halves and concatenates → **60 digits, symmetric**. Both ends display the identical string; there is no yours/theirs.

### `pubkey_from_peer_id()`

A Hollow `peer_id` is a libp2p **identity multihash with the protobuf pubkey inlined verbatim**:

```
base58btc( [0x00, 0x24] || [0x08, 0x01, 0x12, 0x20] || pubkey[32] )
            id mh, len=36   protobuf: Ed25519, 32-byte field
```

So extracting the key is a decode — no network, no DB, no trust assumption. Returns `None` for anything malformed (truncated, non-Ed25519, SHA-256 multihash).

It checks `crdt::peer_id_shape` (40 to 64 characters) before it decodes. Base58 decoding is quadratic and the id often comes from a peer (a post's device proof, a roster, an op): without the check one post with an id of 1 MB could hold a node for minutes (HOL-SEC-344). Decode peer ids nowhere else.

### Why MASTER peer_ids only

Derived from the two **master** identities, never Olm keys or device ids:

- Stable across reinstalls AND across the contact adding/removing devices.
- Changes only when the master identity changes — i.e. it is a different person.
- Strictly better than Signal, whose number churns on reinstall and trains users to click through the warning.
- Therefore verification is **not** reset by a reinstall; `security_alerts` covers what actually changed.

`api/verification.rs` resolves device → master (via `identity_for_persisted`, so it works when the resolver is cold) for EVERY entry point — safety numbers, the verified flag, and alert acknowledgement alike.

### Pinned known-answer test

`safety_number_known_answer` pins two fixture peer_ids and the exact 60 digits. **If it fails, the construction changed** and every previously-verified contact silently re-derives to a different number — users would be told their contacts changed identity when nothing happened. Change it only together with a `VERSION` bump and a migration plan.

`safety_numbers_match()` normalizes both sides to digits before a constant-time compare, so display spacing / a pasted newline never produces a false mismatch.

---

## Security Alerts — Key & Device Change Warnings (`node/security_alerts.rs`)

| kind | means | weight |
|------|-------|--------|
| `new_device` | a device joined the contact's master-signed device list | WARNING |
| `identity_key_changed` | one device presented a new Olm identity key | notice |

**Why the warning is about DEVICES, not keys.** Before the signed key exchange, a changed Olm key was ambiguous — a relay could substitute one. Now it must have been signed by that device's real Ed25519 key, so it means the contact reinstalled. The signal that still carries information is *a new device appeared*, which is the real-world attack shape and is detectable precisely because the device list is master-signed and already verified at ingest.

**Deliberately NOT alerted:** first contact (a baseline, not a change — alerting there fires for every new friend), our own siblings (the user is the actor; linked-devices covers it), and device REMOVAL (revocation is a safe act).

**Detection sites**
- `crypto_handler::ingest_device_list` → `note_new_devices(prev_devices, stored.devices)`. The sibling/self path returns before it, and the helper double-guards on the local master.
- `swarm.rs` KeyBundle arm (after full auth) and BOTH `create_inbound_session` success sites → `note_olm_identity_key`. Pinning only after the session is built is what makes the pin trustworthy: a forged identity key fails session creation, so it can never fabricate a "they re-keyed" notice.

**Dedup** is a deterministic `alert_id` (`{kind}:{peer}:{detail}`) with `INSERT OR IGNORE`. Device lists re-ingest on every reconnect, so the store write is the dedup authority and the `NetworkEvent::SecurityAlert` is emitted only when the row is genuinely new — a dismissed warning stays dismissed.

Tables: `security_alerts` (alert_id PK, peer_id MASTER, kind, detail, created_at, acknowledged_at) and `olm_key_pins` (device_peer_id PK — per-DEVICE, since each device of one identity legitimately has its own Olm key).

Harness coverage: `friend_is_warned_when_a_new_device_joins_their_contact` (test_harness.rs) proves the alert rides a device list that genuinely propagated, that first contact is silent, and that a re-ingest does not re-warn.

**Since ID-1 the detection site is `roster_book::ingest_inner`** (members before vs after a contact's roster fold). A 0.11 identity's devices each upgrade on their own, so a friend's first 0.12 roster carries one consent and the sibling's later consent read as a new device (s36 finding). A device the upgrade's phrase admitted (`Roster::upgrade_admitted`: phrase admits at `UPGRADE_RECOVERY_AT_MS + 1`, only while the upgrade's base is current) and already in the friend's SAVED roster is not news when its consent arrives; any other device still alerts. Tests `an_upgraded_identitys_own_devices_are_no_news_to_its_friends`, `only_the_upgrades_own_base_counts_its_admissions`.

## Fuzzing the Rust wire parsers (cargo-fuzz, 0.14)

`rust/hollow_core/fuzz/` is a cargo-fuzz crate (libFuzzer, ASan, debug assertions on) whose
targets each call one entry of `hollow_core::fuzz_entry` (`src/fuzz_entry.rs`, built only
under cargo-fuzz's `--cfg fuzzing` and in tests). An entry takes the bytes a peer, the relay,
a push or someone else's file controls and runs them through the code that reads them
before anything is trusted; hooks for private parsers sit in a `fuzz_hooks` module at the end
of their own file (`ws_client`, `link_preview`, `push_seal`, `profile_card`, `archive::loader`,
`api::storage::fuzz_check_snapshot`). Targets: `relay_frames` (relay text and binary frames
through the socket's own intake, then `frame_auth::open`, kill blobs, lock chains),
`frame_seal` (what `seal` writes `open` takes; no changed seal opens to other contents),
`haven_message`, `message_envelope` (parse, `lane`/`live_only`, write and parse again),
`crdt_ops` (`parse_ops_tolerant`, `read_op`), `crdt_fold` (ops from five fixed identities,
signed by the target, into `ingest_remote`: any order plus one catch-up round folds to the
same state, which saves and loads), `crdt_digest`, `roster` and `kill_order` (cases shaped
like `roster_vectors.json`/`kill_vectors.json`), `join_lock`, `file_names` (`safe_file_name`
keeps only inert names, `parse_id`, file commitments), `message_sig` (two different messages
never sign the same bytes), `link_preview` (cards and our own fetch's page and
FxEmbed readers), `hollowpack`, `snapshot_zip`, `archive_zip`, `push_wake` (the sidecar
fixture's keys), `profile_card` (a sealed card's plaintext), `mls_message` (KeyPackages,
frames, commits, Welcomes into a one-member group), `peer_images` (thumbs, card thumbs,
stickers, overlays), `peer_ids`, and the older standalone `image_check`.

Run (Mac, nightly toolchain): `rust/hollow_core/fuzz/run.sh build`, `run.sh seeds` (seed
corpora from the test vectors, frames this build makes and the unit tests' JSON literals,
written by the ignored test `fuzz_entry::seeds::write_fuzz_seeds`; dictionaries from
`make_dicts.py`), `run.sh run [--secs N] [--par P] [--targets "a b"]`. State lives in
`$FUZZ_RUST_ROOT` (default `~/dev/fuzz-rust`): `corpus/` (merged each run), `crashes/<stamp>/`,
`logs/<stamp>/`, `summary.txt`. A crash ends one libFuzzer run, so a target runs again until
its time is spent. Replay one input: `<target dir>/<triple>/release/<target> <file>`. An input
worth keeping goes to `fuzz/regressions/<target>/` with its fix; the unit test
`fuzz_entry::tests::fuzz_regressions_stay_fixed` replays every one on each suite.
**Node-level replay**: the ignored harness test `fuzz_corpus_never_kills_a_node`
(`HOLLOW_FUZZ_CORPUS=<root>/corpus`) sends every `haven_message` input as a sealed frame and
every `message_envelope` input inside Olm and MLS into live nodes, as found and with their ids
aimed at the real server, channel and sender, and fails if a node stops answering.
**Nightly**: `relay-uws/fuzz/nightly.sh` runs the Rust stage after the relay targets
(`FUZZ_NIGHTLY_RUST_SECS` per target, default 120, 0 skips; own snapshot, target dir and
corpus under `~/dev/fuzz-nightly/rust`, lines and crashes as `rust_<target>`). Never in
public CI, as for the relay.
