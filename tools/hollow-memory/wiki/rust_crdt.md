# CRDT System — Collaborative Server State

Hollow servers have no central authority. Every member holds a full copy of the server state (name, channels, members, roles, labels, bans, permissions, settings). Mutations are expressed as operation-based CRDTs: each change is a self-contained `CrdtOp` that is commutative (order-independent) and idempotent (safe to apply multiple times). All peers converge to the same state regardless of the order they receive operations.

Source: `rust/hollow_core/src/crdt/` — modules: `operations.rs`, `hlc.rs`, `admin_lww.rs`, `server_state.rs`, `sync.rs`. There is no separate `store.rs`; persistence and compaction are handled inline in `server_state.rs:apply_op()`.

---

## HLC — Hybrid Logical Clock (`hlc.rs`)

Provides globally unique, monotonically increasing timestamps for total ordering of CRDT operations across all peers, even when wall clocks disagree.

### HlcTimestamp Structure

```
HlcTimestamp {
    physical_ms: u64,   // milliseconds since UNIX epoch
    counter: u32,       // logical counter for same-ms disambiguation
    actor: String,      // peer_id of the timestamp creator
}
```

**Total ordering** is `physical_ms` then `counter` then `actor` (lexicographic string comparison on the actor id). The actor is the author's MASTER, so the actor alone does not separate two devices of one identity: their counter lanes do (see Device lanes below).

`hlc.rs:HlcTimestamp::zero()` creates a timestamp with `physical_ms=0, counter=0` for a given actor — used as an initial sentinel.

### Hlc Clock

```
Hlc {
    latest: HlcTimestamp,  // highest timestamp seen or generated
    actor: String,         // this node's peer_id
}
```

**`hlc.rs:Hlc::new()`** — Creates a clock seeded with the current wall clock time and counter 0.

**`hlc.rs:Hlc::from_saved()`** — Restores from persisted state (physical_ms, counter, actor). Used after loading ServerState from SQLCipher.

**`hlc.rs:Hlc::now()`** — Generates a new timestamp guaranteed greater than all previously generated or witnessed timestamps:
- If wall clock > `latest.physical_ms`: reset counter to 0, use wall clock.
- Else: increment `latest.counter` by 1 (logical tick within same physical time).
- Always stamps the local `actor` on the result.

**`hlc.rs:Hlc::witness()`** — Merges a remote timestamp into the local clock so the next `now()` is strictly greater than both clocks. Called inside `server_state.rs:apply_op()` for every incoming remote operation. Algorithm:
1. Compute `max_physical` = max(wall, self.physical_ms, other.physical_ms).
2. If all three physical times are equal: counter = max(self.counter, other.counter) + 1.
3. If self is highest: counter += 1.
4. If other is highest: adopt other's physical_ms, counter = other.counter + 1.
5. If wall is highest: adopt wall, counter = 0.
6. Always stamps local actor.

**SECURITY — Drift rejection (5-minute window):** If `other.physical_ms` is more than 5 minutes ahead of the local wall clock, the witness is silently rejected. This prevents a malicious peer from advancing the local HLC to the far future, which would give their LWW values permanent precedence. Logged via `hollow_log!` with `[HOLLOW-SECURITY]` prefix.

**Persistence accessors:** `hlc.rs:Hlc::physical_ms()`, `hlc.rs:Hlc::counter()`, `hlc.rs:Hlc::actor()` — read-only for serialization to SQLCipher.

### Device lanes (0.13)

All devices of one identity stamp ops with the MASTER as actor (`verify_signed` binds the actor to the author), so before 0.13 two siblings could mint the same (master, stamp): in the same millisecond, after both witnessed a peer running ahead, or after a restart reseeded from the wall clock. Dedup kept whichever copy arrived first and replicas, the user's own included, diverged for good. Since 0.13 a device clock (`Hlc::for_device`) mints only counters in its own lane: `counter = lane (mod 2^24)`, lane = SHA-256(`hollow-hlc-lane1:{device}`) (`lane_of`, `LANES`, never changes). The actor stays the master, so 0.12.2 replicas accept the stamps unchanged. Witnessing only records the newest point seen (minting steps past it into the lane), so a sync batch of old ops cannot stride the counter into the next millisecond. On load the clock witnesses the newest admitted op of its own log, and `create_op` re-mints any stamp already held. Remaining ties break deterministically: chat rows on equal `order_us` by message id; equal-stamp profiles, signed cards and sibling block lists by signature or block-wins. Residual: two siblings whose lanes collide (2^-24 per pair) share a lane again. Units `siblings_in_one_millisecond_mint_distinct_stamps`, `siblings_after_a_peer_ahead_mint_distinct_stamps`, `every_stamp_stays_in_the_lane_and_climbs`, `witnessing_older_stamps_does_not_move_the_clock`; harness `g13h_siblings_after_a_peer_ahead_converge_on_both_writes`.

---

## AdminLwwReg — Role-Priority Last-Write-Wins Register (`admin_lww.rs`)

A conflict-resolution register where **higher-ranked users always win**, regardless of timestamp. This prevents a Member from overriding an Admin's change even if the Member's timestamp is later.

### Structure

```
AdminLwwReg<V: Clone> {
    value: V,           // the stored value (generic: String, MemberRole, u32, u64, bool)
    priority: u8,       // author's role priority at write time
    hlc: HlcTimestamp,  // when the write occurred
}
```

### Conflict Resolution — `admin_lww.rs:AdminLwwReg::merge()`

Two-tier comparison:
1. **Higher priority wins unconditionally.** If `other.priority > self.priority`, adopt other's value, priority, and HLC. A Member (priority 0) can never override an Admin (priority 2), even with a later timestamp.
2. **Equal priority falls back to HLC ordering.** If priorities match and `other.hlc > self.hlc`, adopt other. Standard last-writer-wins within the same authority tier.
3. **Lower priority is silently ignored.** If `other.priority < self.priority`, no change.

### Priority Values (from `operations.rs:MemberRole::priority()`)

| Role      | Priority |
|-----------|----------|
| Owner     | 3        |
| Admin     | 2        |
| Moderator | 1        |
| Member    | 0        |

### API

- `admin_lww.rs:AdminLwwReg::new(value, hlc, priority)` — constructor.
- `admin_lww.rs:AdminLwwReg::update(value, hlc, priority)` — local unconditional write (no conflict check). Used before broadcasting.
- `admin_lww.rs:AdminLwwReg::read()` — returns `&V`.
- `admin_lww.rs:AdminLwwReg::priority()` — returns current priority.
- `admin_lww.rs:AdminLwwReg::hlc()` — returns current timestamp.
- `admin_lww.rs:AdminLwwReg::merge(&other)` — conflict resolution as above.

### Where AdminLwwReg Is Used in ServerState

- `ServerState.name` — `AdminLwwReg<String>` (server name)
- `ServerState.roles` — `HashMap<String, AdminLwwReg<MemberRole>>` (peer_id to role)
- `ServerState.nicknames` — `HashMap<String, AdminLwwReg<String>>` (peer_id to nickname)
- `ServerState.twitch_usernames` — `HashMap<String, AdminLwwReg<String>>`
- `ServerState.storage_pledges` — `HashMap<String, AdminLwwReg<u64>>` (peer_id to bytes pledged)
- `ServerState.settings` — `HashMap<String, AdminLwwReg<String>>` (key-value server settings)
- `ServerState.role_permissions` — `HashMap<String, AdminLwwReg<u32>>` (role name to permission bitmask)
- `ServerState.banned_members` — `HashMap<String, AdminLwwReg<bool>>` (peer_id to banned flag)

---

## CrdtPayload and CrdtOp — Operations (`operations.rs`)

### CrdtOp Wrapper

```
CrdtOp {
    server_id: String,          // which server this op belongs to
    hlc: HlcTimestamp,          // when the op was created
    author: String,             // peer_id (MASTER) of the originator
    payload: CrdtPayload,       // the actual mutation
    auth: Option<Box<CrdtAuth>>, // {sig, pk}, the author's proof
    dev: Option<Box<DevProof>>,  // 0.14: {device, sig}, which device wrote it
}
```

**Device proof (0.14, track C, DEVICE_PROOF_DESIGN rev 3.5).** A stolen or retired device still holds the master key, so the master signature alone no longer decides. `dev` is the device's own signature over `hollow-crdt-dev1:` + the op's master-signed payload; it sits OUTSIDE the master-signed bytes (the content id ignores it) and a proof that fails reads as none. It proves which device wrote the op, never that it may: `crdt/verdict.rs` judges each author's device against the replica's authority view (`crdt/authority.rs`, built by `node/authority_view.rs` from our OWN store: the book, `server_rosters`, every held `cp_roster`; never the process-global resolver). A server whose founding nonce commits to the owner's recovery key has a CUT (`fold::cut_after`): past it, only ops a counted device wrote, or ops that dominate, fold. Equivocation ranks by verdict first, then the lower content hash. Channel posts, edits, deletions, link cards, reactions and file cards carry their own domain-separated device proofs (`node/post_proof.rs`), judged live, in backfill and on the public answer; a 0.13 member's proof-less post past the cut is refused. Limitation: rules 2 and 3 compare a date the author picks, so a stolen device can still place content at an old date through a stale replica. Wiki `security_write_gates` §56, §63, §64.

Self-contained: every op carries its own server, author, timestamp, payload and proof. No external context needed to apply it.

### CRDT op signature (2026-09-03)

`author` used to be a free string with nothing behind it, so any peer who could
put a frame into a server room could write ops as the Owner. It is a claim that
`auth` has to prove now.

- **Payload signed:** `hollow-crdt1:{server_id}:{physical_ms}:{counter}:{actor}:{author}:{payload_json}`.
  The free-form JSON goes LAST, exactly like `hollow-msg2`, because every field
  before it is colon-free. Deterministic: no `CrdtPayload` variant holds a map
  or a set, so serde emits the same bytes every time.
- **Key:** the MASTER keypair. `author` and the `members`/`roles` maps are
  master-keyed, so a device key would never derive the author id. `ServerState`
  holds it in a `#[serde(skip)] signer` installed by `install_op_signer`
  alongside every `set_hlc`. `create_op` signs, and it `expect`s the signer the
  way it expects the HLC, because an unsigned op is one every peer discards.
- **Verify:** `CrdtOp::verify_author` requires that `pk` derives `author`
  (`NativeKeypair::peer_id_from_pubkey_protobuf`) AND that the signature checks
  out. An op with no `auth` is rejected. There is no tolerance branch: an
  `if auth.is_some()` gate would BE the bypass, and a permissive migration
  window on a public repo is a published hole.
- **Where it runs:** `ServerState::admit_remote_op`, the single admission gate
  for a remotely-authored op. Signature, then the clock bound
  (`MAX_DRIFT_MS`), then `op_allowed`. Called at all four remote ingest sites,
  one of which is inside `sync::merge_ops` so every SyncResponse path is
  covered at once. `merge_ops` reports how many ops it refused. Ops we author
  ourselves skip the gate: `create_op` signed them and the send handlers
  already gated them.
- **Not covered:** who may hand an op over. The gate binds an op to its AUTHOR
  and is deliberately indifferent to the sender, because relaying somebody
  else's op is the normal case (join fan-out, gossip re-flood).

### CrdtPayload Variants

**Server-level:**
- `ServerCreated { name: String, owner_peer_id: String }` — genesis operation. Sets server name as AdminLwwReg with Owner priority. Adds owner to members and roles. **Admitted only on a state that has NO Owner yet** (a join skeleton replaying an op log) **and only from the peer it names as owner**. The real owner's own re-send is admitted and applies nothing. A name past the rename bound (1..=100 chars, no control char) seeds an empty name, never a refusal (HOL-SEC-262: older builds never bounded it). It used to be allowed unconditionally, which let any member mint itself Owner of a server it did not create (audit CRDT-1).
- `ServerRenamed { new_name: String }` — changes server name via AdminLwwReg merge. Author priority looked up from their role in the server.
- `ServerSettingChanged { key: String, value: String }` — generic key-value settings (e.g., `min_pledge_mb`). Each key is an AdminLwwReg<String>.
- `ServerDeleted { deleted_at: i64 }` — **server deletion tombstone (Step 9D)**. Owner-authored only (validated at every ingest, not in apply). `apply_op` sets `ServerState.deleted = true` and drains members/roles/channels/etc., but KEEPS `server_id` + `op_log` so the node keeps serving the deletion op to reconnecting peers via grow-only sync (this is what lets an OFFLINE member reconcile a deletion — the old one-shot was missed forever). `deleted` is a monotonic delete-wins latch (no un-delete op). UI hides tombstoned servers via `get_joined_servers`. Replaces the old one-shot `ServerDeleteBroadcast`/MLS `ServerDelete`.

**Channel operations:**
- `ChannelAdded { channel_id: String, name: String, category: Option<String>, channel_type: String }` — adds a channel. `channel_type` is `"text"` or `"voice"` (defaults to text). Uses `or_insert_with` — first writer wins for the same channel_id, subsequent adds are no-ops.
- `ChannelRemoved { channel_id: String }` — removes channel from the HashMap. Straightforward delete.
- `ChannelRenamed { channel_id: String, new_name: String }` — updates channel name in place. No LWW — last applied wins.
- `ChannelVisibilityChanged { channel_id: String, visibility: String }` — sets who can see the channel. Values: `"everyone"`, `"moderator"`, `"admin"`.
- `ChannelPostingChanged { channel_id: String, posting: String }` — sets who can post. Same value set.
- `ChannelVisibilityLabelsChanged { channel_id, labels: Vec<String> }` / `ChannelPostingLabelsChanged { channel_id, labels }` (issue #32) — set/clear the label gate for that dimension. Non-empty REPLACES the tier ladder (holders of ANY listed label, plus Admin+/Owner). The authoring handler pairs a non-empty gate with a `ChannelVisibilityChanged{"admin"}` (resp. posting) stamp FIRST so pre-#32 clients fail closed; a plain tier pick authors an empty-labels clearing op. Gate: `MANAGE_CHANNELS` at author + ingest.
- `ChannelNsfwChanged { channel_id, nsfw: bool }` (#137, 0.15.3): marks a channel NSFW, or lifts the mark. `MANAGE_CHANNELS`, an existing channel. Folds into the register `settings["nsfw:<channel_id>"]` (`limits::nsfw_key`, read by `is_channel_nsfw`), NOT into `ChannelInfo`: a 0.15.2 owner device drops a channel field it does not know from the checkpoint it writes, for everyone, and keeps an unknown setting. No floor decides it (`element_op`, `below_floor_counts`), since an old owner device writes floors over marks it never read. `ChannelRemoved` removes the register. It changes nobody's access. Wiki `security_write_gates` §111.
- `VoiceAfkChanged { channel_id, minutes: u32 }` (#109): the server's AFK voice room and the minutes away before a member's own app goes there; empty and 0 = none. `MANAGE_CHANNELS`, an existing voice channel, 5, 15, 30 or 60. Folds into the ONE register `settings["afk_voice"]` (`limits::AFK_VOICE_KEY`) for the reason the NSFW marks do, and is bounded and floored like them. Read it through `afk_voice()`, never the raw setting: a deleted room, or one made again after the word, reads as none while the register stays. `FOLD_RULES` 5; the release that carries it needs a new version. Wiki `security_write_gates` §119.
- `ChannelGrantSet { channel_id, peer_id, expires_at: u64 }` / `ChannelGrantRevoked { channel_id, peer_id }` (issue #32) — temporary per-member channel access (visibility AND posting; mute unaffected). `expires_at` epoch ms, `u64::MAX` = until revoked. Stored in `ServerState.channel_grants: HashMap<channel_id, HashMap<master, AdminLwwReg<u64>>>` — LWW per entry, LAZY expiry (predicate compares now_ms), pruned ONLY in the Revoked arm (mirrors MemberMuted/Unmuted; NOT pruned on ChannelRemoved — breaks commutativity, dangling rows are inert). Gate: `MANAGE_CHANNELS`.
- `ChannelLayoutUpdated { layout_json: String }` — replaces the entire channel layout ordering. The JSON string is deserialized to `Vec<ChannelLayoutItem>`. Last applied wins (no LWW merge, just overwrite).
- `ChannelPublicChanged { channel_id: String, is_public: bool }`: RETIRED with public channels (0.14.4). `is_public: true` is refused for everyone, the owner included (parked or held, never served). `is_public: false` is admitted from MANAGE_CHANNELS on an existing text channel and applies exactly as 0.14 does (LWW on `public`, clears the flag): it is the close `sync_handler::author_public_closes` writes for each channel an older member may still serve as public (`ServerState::channels_old_clients_serve`: named while the newest held opening, or a flag our fold kept, dates at or after the newest close, folded or left in the `set` stamp; once per opening per identity that may manage channels, no election). `author_checked` witnesses that opening and the `public` stamp first, so the close wins 0.14's LWW. `checkpoint_json` keeps a flag our fold still keeps until our close lands (a cleared flag reads as a close, and the channel would go unclosed) and clears one a re-fold put back from R; a checkpoint closes nothing for a 0.14 replica, only the op does. Both node match blocks keep a `ServerUpdated` arm for it.

**Join key and lock:**
- `JoinKeySet { secret: JoinSecret }`: the server's X25519 join secret (64 hex); members hold it, invite links carry its public half (claim C-24). Owner-only in `op_allowed`. Since 0.14 (2f06e8ed, invite reset) a SECOND key retires the one in force (the newest `JOIN_SECRETS_RETIRED` = 8 kept, carried by checkpoints and legacy join snapshots) and moves the join lock at once, as a kick does. The fold voids an admission on a `JoinAsk` naming a retired key, or naming none once a reset is held, in any order. Only one owner device sets a MISSING key (`sync_handler::sets_missing_join_key`: the lowest owner device in the room, its catch-up there finished, no join or whole-log fetch under way, never while away), since a second first key folds as a reset nobody made.
- `JoinLock { link, door, grants }`: see JoinLock below. Since 92c504bf the maker's verdict is part of the device clause: a lock op whose maker's roster we lack PARKS and folds when the roster lands (a link an uncounted, removed or stolen device made parks and never folds); a parked lock op counts as one a later refusal may rest on.

**Member operations:**
- `MemberAdded { peer_id, display_name, follow, ask: Option<JoinAsk> }`: adds member with default Member role (idempotent). `ask` is the joiner's OWN master-signed ask (`hollow-join-ask2` names the invite key it was made with, in its one text form; `hollow-join-ask1` = no key; `hollow-join-ask3` adds `follows`, the leave or removal a rejoin names plus `made`, its signing wall clock, HOL-SEC-207; signed ONLY when the ask's stamp leads that wall clock, else the exact 0.14.0 ask2/ask1 bytes, because a 0.14.0 `read_op` keeps an ask3 admission unread and never counts the joiner; 0.15 must interoperate with 0.14.x). An admission opens a span only on an ask newer than the member's own last leave (F9); a removal closes the span but sets NO floor, exactly as 0.14.x folds it (0.15 interoperates with 0.14.x; a floor would split a mixed server's membership and MLS group: HOL-SEC-207 residual, the floor waits for the release that drops 0.14.x, its tests ignored); a rejoin's ask names the leave that closed its last span (`node/leave_book.rs` keeps that EARLIEST leave since the opening ask, d0c101a2) and is stamped past our own newest leave, and a leave is stamped past the ask that admitted it, so a spare re-ask never re-admits after a second leave: live by its seal, in the fold (`admission_allowed`) by the signed `follows` (present only on a lead ask), refused when a later leave or removal closed the span before the admission and `made` is not past it; an ask without it is judged by its stamp against the last own leave. A kicked device notes the removal in its leave book at teardown (`LeaveBook::note_removed`, keeping the op for a join to fold in), so its rejoin is stamped past the kick (the sealed request names it; the signed ask names only our own leaves while 0.14.x interop lasts, so it stays the 0.14.0 ask) and a membership from before the kick answers no rejoin. Pinned against v0.14.0-beta's fold by `members::spans_0140` (`a_pre_kick_spare_admission_counts_as_on_a_0140_replica`). The admitter witnesses a rejoiner's ask stamp (moves its clock, put back when the fold refuses; a first-time joiner moves no clock). Residuals: AR-37.
- `MemberRemoved { peer_id, seen: Option<Box<SeenGrants>> }`: removes member from `members`, `roles`, `nicknames`, `twitch_usernames`, `storage_pledges`. A kick or ban (0.14) carries `seen`, the target's grants it had seen; a granting op of the target dated inside the span it closes and named nowhere is void at its own point (`crdt/voids.rs`, AR-11 narrowed). A member's own leave carries none.

**Device proof (track C, never folded as state):**
- `DeviceRetired { device, ops: Vec<OpRef>, posts_until_ms, restore }`: `device` stops counting; the author's ops it names (by clock and content id, at most `MAX_RETIRED_REFS` = 256) stay counted as that device wrote them. `posts_until_ms` is the device's post window (the newest date of what it proved that the remover holds OR a clear of ours took, `channel_cleared_devices`, 7555cddd; and never below the removal time: every retire writes the later of the two, AR-41 resolved in 0.15, `node/retire_window.rs`). `restore` = a member's lost-or-stolen retire's restore checkpoint; it endorses nothing. Carried by checkpoints; a held retire survives a restart.
- `SettleSign { stamp }`: one owner device's signature of a settling (a child of the current base built by `crdt/settle.rs` from a restore point first folded before T); stored with the stamp's parent checkpoint as its mark.
- `FloorMark { cp }`: a member's record of the server as it held it when it heard of a recovery that dropped the only checkpoint writer; the oldest counted mark on one line is the floor (`crdt/hold.rs`: the hold keeps every member's seat and leaf until the recovery ends, grants no authority). Trap: mint our own only via `own_floor_mark` (it fills our view entry; a member that authored nothing here has none, and a bare `create_op` mark counts as Missing); any `refresh_view` inside a fold must fill `judged_authors(fresh)` again (HOL-SEC-291).
  The hold without a base (part A, 0.14.3, HOL-SEC-230/231): when a rebuild stops folding ops the fold held because the view stopped counting their device (Uncounted, not Missing, another identity's), `Recovery.{dropped, kept}` record those devices and exactly those ops and `verdict` keeps counting them until something decides the device (its identity's counted retire, the view counting it again, a settling on the base's line for the owner's devices, the owner's newer base for another identity's ops). Kept ops include the dropped device's `JoinLock`: `lock_maker_counts` accepts a link from an uncounted device only for that exact kept op, so members keep proving the door the relay's lock names (no newer link of that device counts) until the settling moves the lock. A base step-back holds seats but leaves the fold stepped back, so it is SILENT for the members it no longer lists (their posts are refused until the settling); a part A hold keeps the fold, so nobody goes silent. Its snapshot, row serialization and extra rebuilds run on an 8 MiB thread (`fold::on_big_stack`): a node task's 2 MiB Windows debug stack overflows otherwise. A restart that refolds judges both triggers against the saved rows (HOL-SEC-232). Records (part B, `crdt/record.rs`): a witness that folded no checkpoint before T names a RECORD, the owner ops of the hold's dropped devices it first stored before T (`record_scope` is the ONE scope for the build, the asker's receipt check, the trial fold and `SettleOn::Record`; no founding op, checkpoint, mark, pin, join lock or key; at most 4,096 ops and 8 MiB); only the sorted ids ride the witness, the ops ride the digest sync. A witness whose fold still folds an owner op the rosters it holds dropped (`fold_lags`) waits for its rebuild before it names anything. `join_key_dropped(view)` says the key in force was set by a device the view no longer counts and no retire endorses: entries name no such key and members admit nobody new with it.
- Owner re-fold of a lost device's lane (`crdt/refold.rs`): only that device's own HLC lane is reverted; AUTO for what the member could write again, REVIEW (the owner's Lost devices page) for the rest. The UNPUBLISH class went with public channels in 0.14.4, and so did `ElementKey::ChannelPublic`: no public-flag write is listed, reverted or put back (an Undo once wrote the flag back into the owner's checkpoint). `Refolded.unpublished` and `RefoldAnswer.put_back` stay as serde fields inside signed entries, always written empty.
- `MemberBanned { peer_id: String }` — sets `banned_members[peer_id] = true` via AdminLwwReg merge, then removes the peer from all member maps (same cleanup as MemberRemoved). Ban = kick + prevent rejoin.
- `MemberUnbanned { peer_id: String }` — sets `banned_members[peer_id] = false` via AdminLwwReg merge. Does NOT re-add the member; they must rejoin.

**Role operations:**
- `RoleChanged { peer_id: String, role: MemberRole, priority: u8 }` — changes a member's power role. The `priority` field is the **author's** role priority (not the target role's priority). This ensures higher-ranked authors can demote lower-ranked members. Applied via AdminLwwReg merge.
- `RolePermissionsChanged { role: String, permissions: u32 }` — overrides the default permission bitmask for a role. Stored in `role_permissions` as AdminLwwReg<u32>.

**Nickname / identity:**
- `NicknameChanged { peer_id: String, nickname: String }` — sets a member's server nickname. AdminLwwReg merge with author's priority. Members can set their own; admins can change others'.
- `TwitchUsernameChanged { peer_id: String, twitch_username: String }` — stores Twitch username verified via OAuth. Same AdminLwwReg pattern.

**Pin operations:**
- `MessagePinned { channel_id: String, message_id: String }` — pins in pin-clock order and records the op's author as the pinner (`pinned_by`; the newest pin op in HLC order names it, `pin_author`). `op_allowed`: MANAGE_CHANNELS, the channel exists at the op's point, an id of `is_signed_id_shape`, and a new pin needs room under `MAX_PINS_PER_CHANNEL` (50) there; a pin past the cap is refused, never evicting one (HOL-SEC-258).
- `MessageUnpinned { channel_id: String, message_id: String }` — removes from the pin list and its pinner. Same channel and id rules, and the message must be pinned there at its point (no stamp without a pin). A tail unpin rebuilds only when `held` has a pin of its channel (`frees_a_held_pin`), so a pin held at the cap is judged again. Cleans up the channel entry if the list becomes empty.
- `PinnedPostAuthor { channel_id, message_id, pin: HlcTimestamp, author }` (T5b F1) — the pinner's companion of ONE pin: binds the pinned post's author (the master its signature verifies against in the pinner's own copy) beside that pin (`pinned_post_author`, read via `pin_post_author`). `op_allowed` (`post_author_fits`): the pin stands at the op's point with exactly that stamp, its pinner is the op's author, nothing is bound yet, `author` has peer-id shape, the pinner holds `MANAGE_CHANNELS` at the companion's point, and never on `Anchor::Legacy`. Any later pin or unpin of the message clears it; removal, deletion and whole-state trims drop it; a pin at the tail frees a held or Unfit companion of its channel. 0.14 keeps it unread (`crdt_resync`), so a member's REFUSED companion (and a refused `ChannelNsfwChanged`, which 0.15.2 keeps unread) is kept here as a served `RowKind::Unfit` row (compared and served, never applied, judged again each rebuild, `cap_unfit` at 128 / 512 KiB per server for each of the two kinds, heaviest author's oldest first, one sort plus a share heap) and the digests agree. Trap: a kept row starts a rebuild only when a tail op that can let others in folds BEFORE it (`unfit_after`); a plain "any Unfit row" check turned every later admission or pin into a whole-log refold, forever. Readers: `history_peek::{pin_vouched, stored_pin_vouched}` (a bound pin shows only that author's row). In since `FOLD_RULES` 2 (4 today). Never in an F5 record (`record::out_of_record`, exhaustive); a 0.14.3 replica saved mid part A hold refolds once and keeps the hold.
- A pin is moot for a channel gone or made again after its clock; `ChannelRemoved` takes the channel's pins, stamps and pinners, so a re-made id starts empty. Whole states (checkpoint, legacy snapshot) are trimmed to what the fold keeps by `retain_well_formed_channels`; a member's snapshot names no pinner.

**Storage (Phase 4 vault):**
- `StoragePledgeChanged { peer_id: String, pledge_bytes: u64 }` — sets how much disk space a member pledges for vault shards. AdminLwwReg merge.

**Labels (Phase 6.75; access flag issue #32):**
- `LabelCreated { label_id, name, color, access: bool (#[serde(default)]) }` — creates a label. `access: true` = access-bearing (can gate channels, never self-assignable). Uses `or_insert_with` — first creator wins.
- `LabelDeleted { label_id: String }` — removes the label from `labels` and strips it from all members' `label_assignments`. A deleted label still referenced by a channel gate = FAIL-CLOSED lockout (nobody below Admin passes; the dangling id stays in the gate list).
- `LabelUpdated { label_id, name, color, access: Option<bool> (#[serde(default)]) }` — updates an existing label. `access: None` = PRESERVE the stored flag (a client that predates the field must never silently demote an access label back to self-service). No LWW — last applied wins.
- `LabelAssigned { label_id: String, peer_id: String }` — adds label to a member's assignment list if not already present.
- `LabelUnassigned { label_id: String, peer_id: String }` — removes label from a member's assignment list. Cleans up empty entries.
- **Self-toggle lockdown:** `op_allowed` and `handle_label_op` share `ServerState::can_self_toggle_label(actor, target, label_id)` — self-assign/unassign allowed ONLY for an EXISTING label with `access == false`; access labels and UNKNOWN ids (fail-closed) require `MANAGE_ROLES`.

**Custom emotes (2026-07-10):**
- `EmojiAdded { name: String, hash: String, animated: bool }` — adds/replaces a server emote (metadata ONLY — `hash` is SHA-256 hex of the WebP blob; bytes replicate via EmoteRequest/EmoteAssets, never the CRDT). Replace-on-same-name; NEW names refused past `MAX_SERVER_EMOTES = 50` so replicas converge. Ingest validates `crdt::valid_emote_name` (2-24 `[a-z0-9_]`) + `valid_emote_hash` (64 lowercase hex) + `Permission::MANAGE_EMOTES`.
- `EmojiRemoved { name: String }` — removes from `emotes`.
- `StickerAdded { hash, name, pack, animated, w, h }` — adds/replaces a server sticker (asset-rail Phase 5). Keyed by HASH, not name: a sticker is picked visually and never typed, so its name is a label two stickers may share and `pack` is what groups them. Same metadata-only rule as emotes (bytes ride the asset rail at `AssetKind::Sticker`). Replace-on-same-hash; NEW hashes refused past `MAX_SERVER_STICKERS = 50` so replicas converge. Ingest validates `valid_emote_hash`, `valid_sticker_label` on BOTH name and pack (≤32 chars, no control characters), `1..=4096` dims (a row we could not build an `[a:s:hash:w:h]` token for has no business replicating) + `Permission::MANAGE_EMOTES` — no new permission bit.
- `StickerRemoved { hash: String }` — removes from `stickers`.

**Tolerant batch parsing:** `operations.rs:parse_ops_tolerant(json) -> TolerantParse` — sync-batch ops are read INDIVIDUALLY by `read_op` (per-item raw JSON), so a batch containing a NEWER client's unknown payload variant skips just that op. An op whose payload parses but re-serializes to other bytes (a newer build's defaulted field) whose author signed the bytes it came with is skipped the same way, never handed to the fold as a forgery. The skipped ops their author signed (`unread`, raw JSON included) are KEPT per server (bounded, fair per author) and read again by the next build at start; what was not kept marks the server for a whole-log resync (`node/crdt_resync.rs`, B1, wiki `security_write_gates` §40). Single live ops use `crdt_resync::read_live_op`. Before this, one unknown variant failed the whole `Vec<CrdtOp>` parse and permanently wedged older clients' server sync.

**Op log order:** `op_log` is kept in FOLD order (`fold_order`: clock, a checkpoint at what it covers). `restore_op_log` sorts what the store hands back (clock order, a checkpoint at its own clock); the fold's tail check, `log_admitted`'s binary search and the resync pages all assume it.

### MemberRole Enum

```
Owner     — priority 3
Admin     — priority 2
Moderator — priority 1
Member    — priority 0
```

**`operations.rs:MemberRole::priority()`** — returns the `u8` priority value.
**`operations.rs:MemberRole::as_str()`** — returns `"owner"`, `"admin"`, `"moderator"`, `"member"`.
**`operations.rs:MemberRole::from_str()`** — parses string to role; defaults to Member for unrecognized input.
**`operations.rs:MemberRole::default_permissions()`** — returns the default bitmask for this role.
**`operations.rs:MemberRole::outranks()`** — returns `self.priority() > other.priority()`.

### Permission Bitmask Constants

```
Permission::MANAGE_SERVER   = 1 << 0  (bit 0)
Permission::MANAGE_CHANNELS = 1 << 1  (bit 1)
Permission::MANAGE_ROLES    = 1 << 2  (bit 2)
// bit 3 is unused (MANAGE_INVITES was removed)
Permission::KICK_MEMBERS    = 1 << 4  (bit 4)
Permission::SEND_MESSAGES   = 1 << 5  (bit 5)
Permission::READ_MESSAGES   = 1 << 6  (bit 6)
Permission::MANAGE_EMOTES   = 1 << 7  (bit 7)
Permission::ALL = all of the above OR'd together
```

Mirrored in Dart at `lib/src/core/providers/server_provider.dart:Permission` and the roles-tab permission entries/defaults (`roles_tab.dart`).

**Default permissions by role:**
- Owner: ALL
- Admin: MANAGE_CHANNELS | MANAGE_ROLES | KICK_MEMBERS | SEND_MESSAGES | READ_MESSAGES | MANAGE_EMOTES
- Moderator: KICK_MEMBERS | SEND_MESSAGES | READ_MESSAGES
- Member: SEND_MESSAGES | READ_MESSAGES

---

### JoinLock (2026-09-28)

`CrdtPayload::JoinLock { link, door: Option<JoinSecret>, grants }`: a join lock the relay took (`node/join_lock.rs`): its link, the door's secret for every member, the change key sealed per owner/admin/mod master. Applied into `ServerState.join_lock` (`crdt/lock_state.rs`: links from the newest owner-signed one, doors for the newest 8 numbers, grants), carried by checkpoints. `MemberRemoved`/`MemberBanned` of a member and a demotion from mod+ call `note_removal`; `rotation_due()` = a removal later than the newest door. `JoinKeySet` stays as the static invite key (`key=`).

## ServerState — Full CRDT State (`server_state.rs`)

The complete replicated state of a Hollow server. Every field is either an add-wins set (HashMap with `or_insert_with`), an AdminLwwReg, or a simple overwrite.

### All Fields

| Field | Type | CRDT Strategy | Serde |
|-------|------|---------------|-------|
| `server_id` | `String` | Immutable identifier | Required |
| `name` | `AdminLwwReg<String>` | LWW with role priority | Required |
| `channels` | `HashMap<String, ChannelInfo>` | Add-wins (first insert sticks), remove deletes | Required |
| `members` | `HashMap<String, MemberInfo>` | Add-wins, remove deletes | Required |
| `roles` | `HashMap<String, AdminLwwReg<MemberRole>>` | LWW per member | Required |
| `nicknames` | `HashMap<String, AdminLwwReg<String>>` | LWW per member | `#[serde(default)]` |
| `twitch_usernames` | `HashMap<String, AdminLwwReg<String>>` | LWW per member | `#[serde(default)]` |
| `pinned_messages` | `HashMap<String, Vec<String>>` | Add/remove set per channel, at most 50 | `#[serde(default)]` |
| `pinned_by` | `HashMap<String, HashMap<String, String>>` | channel -> message -> pinner master (newest pin op) | `#[serde(default)]` |
| `pinned_post_author` | `HashMap<String, HashMap<String, PostAuthor>>` | channel -> message -> the pinned post's author bound by the pinner's companion, with the companion's clock (T5b F1) | `#[serde(default)]` |
| `channel_layout` | `Vec<ChannelLayoutItem>` | Last-write overwrite | `#[serde(default)]` |
| `storage_pledges` | `HashMap<String, AdminLwwReg<u64>>` | LWW per member | `#[serde(default)]` |
| `settings` | `HashMap<String, AdminLwwReg<String>>` | LWW per key | Required |
| `role_permissions` | `HashMap<String, AdminLwwReg<u32>>` | LWW per role name | `#[serde(default)]` |
| `banned_members` | `HashMap<String, AdminLwwReg<bool>>` | LWW per peer_id | `#[serde(default)]` |
| `labels` | `HashMap<String, LabelInfo>` | Add-wins, remove deletes | `#[serde(default)]` |
| `label_assignments` | `HashMap<String, Vec<String>>` | Add/remove set per peer | `#[serde(default)]` |
| `emotes` | `HashMap<String, EmoteInfo>` | Keyed by NAME; replace-on-add, remove deletes; cap 50 at apply | `#[serde(default)]` |
| `stickers` | `HashMap<String, StickerInfo>` | Keyed by content HASH (a sticker is picked, never typed, so its name is not an identity); replace-on-add, remove deletes; cap `MAX_SERVER_STICKERS = 50` at apply | `#[serde(default)]` |
| `deleted` | `bool` | Tombstone latch (set by `ServerDeleted`, Step 9D); UI hides it; shell retained to serve the op | `#[serde(default)]` |
| `op_log` | `Vec<CrdtOp>` | Append-only (compacted at 1000) | Required |
| `hlc` | `Option<Hlc>` | Transient (not serialized) | `#[serde(skip)]` |

### Data Structures

**`ChannelType`** — enum: `Text` (default), `Voice`. Serde-renamed to lowercase strings.

**`ChannelLayoutItem`** — tagged enum for channel sidebar ordering:
- `Category { name: String }` — section header
- `Channel { channel_id: String }` — reference to a channel
- `Separator` — visual divider

**`ChannelVisibility`** — enum: `Everyone` (default), `ModeratorPlus`, `AdminPlus`. Controls who can see a channel.

**`ChannelPosting`** — enum: `Everyone` (default), `ModeratorPlus`, `AdminPlus`. Controls who can post.

**`ChannelInfo`** — per-channel metadata:
- `channel_id: String`, `name: String`, `category: Option<String>`
- `channel_type: ChannelType` (`#[serde(default)]`)
- `visibility: ChannelVisibility` (`#[serde(default)]`)
- `posting: ChannelPosting` (`#[serde(default)]`)
- `is_public: bool` (`#[serde(default)]`): inert since public channels were removed in 0.14.4. It stays so stored states load; no transport, access or serving decision reads it (every channel is MLS).
- `slow_mode: u32`, `media_only: bool` (`#[serde(default)]`)
- `visibility_labels: Vec<String>`, `posting_labels: Vec<String>` (`#[serde(default)]`, issue #32) — label gates; non-empty REPLACES the tier ladder for that dimension

**`MemberInfo`** — `{ peer_id: String, display_name: String }`.

**`LabelInfo`** — `{ label_id, name, color, access: bool (#[serde(default)]) }`. Either kind can sit on a channel's gate (`visibility_labels` / `posting_labels`; `holds_any_label` asks no kind). `access: true` = staff-assigned only; a cosmetic one is self-toggled, so a gate with one on it is an opt-in channel (#137). Turning `access` off on a gating label opens its channels to anyone who picks it: Rust allows it, the label editor asks first.

### Construction

**`server_state.rs:ServerState::new(server_id, name, creator_peer_id)`** — creates a server with:
- A `#general` channel (ID = first 8 chars of server_id + `-general`).
- Creator as sole member.
- Creator role set to Owner.
- HLC initialized with creator's peer_id.
- All other maps empty, op_log empty.

**`server_state.rs:ServerState::set_hlc()`** — restores the HLC after deserialization (HLC is `#[serde(skip)]`). Must be called after loading from SQLCipher before creating new ops.

### Operation Creation

**`server_state.rs:ServerState::create_op(payload)`** — generates a CrdtOp with:
- `server_id` from self.
- `hlc` from `self.hlc.now()` (advances the clock).
- `author` from `self.hlc.actor()`.
- The provided payload.

Does NOT apply the op — caller must call `apply_op()` separately after broadcasting. This ensures the op is sent to peers before local application, maintaining causal ordering.

### Operation Application — `server_state.rs:ServerState::apply_op()`

The core convergence function. Every mutation to ServerState goes through this single entry point.

**Prechecks:**
1. Validates `op.server_id` matches `self.server_id`. Returns `Err` on mismatch.
2. Duplicate detection: scans `op_log` for any existing op with same `author` AND same `hlc`. If found, returns `Ok(())` silently (idempotent).
3. Calls `hlc.witness(&op.hlc)` to advance local clock past the remote timestamp.

**Payload dispatch** — match on `op.payload` and apply the mutation (see CrdtPayload Variants above for each variant's behavior).

**Op log management** (after every successful apply):
- Binary-search insert into `op_log` by HLC for deterministic ordering.
- **Compaction:** if `op_log.len() > 1000`, drain oldest ops (`op_log.drain(..excess)`). This bounds memory. Older ops are already materialized into the state fields and don't need to be retained. The 1000-op window is sufficient for the sync protocol's delta computation.

### Author Priority Lookup

**`server_state.rs:ServerState::author_priority()`** — looks up the author's current role in `self.roles` and returns its priority (0-3). Returns 0 (Member) if unknown. Used by AdminLwwReg-based fields (nicknames, settings, storage pledges, role_permissions, banned_members, twitch_usernames) to determine the priority for the merge.

### Permission System

**`server_state.rs:ServerState::get_permissions(peer_id)`** — returns the effective u32 bitmask:
1. If role is Owner: return `Permission::ALL` unconditionally.
2. Check `role_permissions` for a custom override for this role string.
3. Fall back to `MemberRole::default_permissions()`.

**`server_state.rs:ServerState::get_role_permissions(role_str)`** — same logic but takes a role string instead of peer_id. Used for the permission editor UI.

**`server_state.rs:ServerState::has_permission(peer_id, permission)`** — bitwise AND check on `get_permissions()`.

### Role Change Authorization

**`server_state.rs:ServerState::can_change_role(actor, target, new_role)`** — enforces hierarchy:
1. Owner can do anything.
2. Actor must have `MANAGE_ROLES` permission.
3. Actor must outrank the target's current role.
4. Actor must outrank the new_role being assigned.
5. Cannot set anyone to Owner via role change (ownership transfer not supported this way).

### Kick / Ban Authorization

**`server_state.rs:ServerState::can_kick(actor, target)`** — Owner can kick anyone. Otherwise requires `KICK_MEMBERS` permission AND actor must outrank target.

**`server_state.rs:ServerState::can_ban(actor, target)`** — delegates to `can_kick()` (same hierarchy rules).

**`server_state.rs:ServerState::is_banned(peer_id)`** — reads the AdminLwwReg<bool> for the peer. Returns false if not in the map.

**`server_state.rs:ServerState::banned_list()`** — collects all peer_ids where `banned_members[pid]` reads `true`.

### Channel Access Control

**`server_state.rs:ServerState::can_see_channel(peer_id, channel_id)`** — delegates to `can_see_channel_at(peer, cid, now_ms)` (tests control time). Evaluation order (issue #32):
1. Owner → always true.
2. Unexpired temporary grant (`has_channel_grant`, master-collapsed) → true.
3. `visibility_labels` non-empty → role priority >= Admin (implicit) OR member holds ANY listed label (`label_assignments`, master-keyed raw lookup — the predicate resolves device→master itself; `get_member_labels` does NOT and must not be reused here).
4. Else the tier ladder: `Everyone` always / `ModeratorPlus` >= 1 / `AdminPlus` >= 2.

**`server_state.rs:ServerState::can_post_in_channel(peer_id, channel_id)`** — same shape via `can_post_in_channel_at` with `posting_labels`/`ChannelPosting`; the `Everyone` tier additionally requires the `SEND_MESSAGES` bit; a grant confers posting too. Mute is a SEPARATE check at send/ingest sites, never folded in.

**Cryptographic enforcement:** `channel_uses_subgroup(cid)` = `ChannelInfo::restricted()` = `visibility != Everyone || !visibility_labels.is_empty()` (the old `!is_public` term went with public channels). Such channels are encrypted under their own MLS subgroup (`"{server}#{channel}"`) whose membership `reconcile_subgroups_for_server` keeps equal to the set of members passing `can_see_channel` — so tier, label and grant gating are all key-enforced, not UI-only.

### Query Helpers

- `server_state.rs:ServerState::channels_list()` — returns `Vec<&ChannelInfo>` sorted by name.
- `server_state.rs:ServerState::members_list()` — returns `Vec<&MemberInfo>` sorted by display_name.
- `server_state.rs:ServerState::get_role(peer_id)` — returns `MemberRole` (defaults to Member).
- `server_state.rs:ServerState::name()` — returns `&str` from the AdminLwwReg.
- `server_state.rs:ServerState::get_nickname(peer_id)` — returns String (empty if no nickname).
- `server_state.rs:ServerState::get_twitch_username(peer_id)` — returns String (empty if not set).
- `server_state.rs:ServerState::get_pinned_messages(channel_id)` — returns `Vec<String>` of message IDs.
- `server_state.rs:ServerState::pin_author(channel_id, mid)` — the pinner master, None when not pinned or no pinner was recorded (pre-0.15 state, legacy snapshot).
- `server_state.rs:ServerState::get_storage_pledge(peer_id)` — returns u64 bytes (0 if not set).
- `server_state.rs:ServerState::total_pledged_bytes()` — sum of all storage pledges.
- `server_state.rs:ServerState::min_pledge_mb()` — reads `settings["min_pledge_mb"]`, defaults to 512.
- `server_state.rs:ServerState::labels_list()` — returns `Vec<&LabelInfo>` sorted by name (stable ordering for UI).
- `server_state.rs:ServerState::get_member_labels(peer_id)` — resolves label_ids to LabelInfo references (raw lookup, NO device→master collapse).
- `server_state.rs:ServerState::channel_grants_list(channel_id, now_ms)` — active (unexpired) grants as `(master, expires_at)`; expired rows linger until revoke, mirroring `muted_list`.
- `server_state.rs:ServerState::can_self_toggle_label(actor, target, label_id)` — the shared self-assign rule (see Labels above).
- Our OWN membership as the app shows it is `node/sync_handler.rs:own_listing` (Member / Restoring / HeldOut / Hidden), never `is_member` alone: a member a recovery's settling dropped keeps a state its fold does not count it in, and its own 8.8 hold may stay open forever (the settling reaches only the settled state's members), so during the hold a member the settling will keep and one it will drop look the same: both list RESTORING until an owner device's `SettledOut` notice (HOL-SEC-286, `node/settled_out.rs`, R-CR-35) moves a dropped one to HeldOut. `ServerState::counts_on_own` (crdt/hold.rs) = counted WITHOUT the hold's kept ops; `settled_out::in_question` = hold open and not counted on our own: the only state a notice marks, an ask runs in and a Leave is kept in. HeldOut needs a membership we HELD (`held_membership`); a state that never admitted us (a declined join's batch) is Hidden, and the given-up join drops it (`discard_drops_state`). With no hold open nothing is sent for it (R-CR-19); wiki `rust_ffi_crdt_storage` get_joined_servers, `security_write_gates` section 80 rows.

### Utility

**`server_state.rs:short_name(peer_id)`** — truncates peer_id to 12 chars + `...` for display_name on member creation.

---

## Range Digest Sync (`digest.rs`, `node/op_sync.rs`, 0.13)

Catch-up sync (0.13 on; since 0.14 the ONLY form for a self-certifying id) compares SETS, not per-author tips. The asker sends
about log2(ops) ranges of its retained ops plus the unread ops `crdt_resync` keeps (by fold
MILLISECOND, filtered by its own checkpoint `base`), each as (count, wrapping sum of one
AES-128 block per op id under a salt the asker picks per peer), and "everything at or after
`from`" (its newest ms + 1). The answerer sends its ops in a differing range when it holds at
most 32 there, else splits it (budget 256 sub-ranges per answer) and the asker compares
again for the same ask id; round 6 always sends. Non-members are never fingerprinted (the
removal notice only). 0.14 (track A) deleted the per-device form (`dg` mark, vector re-asks,
the old-build test mode): every device compares digests, and a silent ask closes after its
copies. The per-author vector LOSES ops (an author's op older than its newest one we hold is
never sent: sibling clocks, expired held ops; tests `sibling_op_older_than_the_vector_tip_still_syncs`,
`held_op_expired_after_a_later_op_still_syncs`), so it is read ONLY for a legacy
(non-self-certifying) id (`op_sync::reads_vector`): a replica still on the legacy anchor asks
with it and an answerer on that anchor replies `vector: true`; for a 40-hex id a vector ask is
answered with nothing and a `vector: true` reply is malformed.

## State Vector Sync Protocol (`sync.rs`)

Since 0.14 only a legacy (non-self-certifying) id syncs this way (Range Digest Sync above).

Efficient delta-based synchronization between peers. Instead of exchanging full state, peers exchange compact state vectors and then only send the operations the other side is missing.

### StateVector

```
StateVector {
    server_id: String,
    entries: HashMap<String, HlcTimestamp>,  // actor → latest HLC seen from that actor
}
```

**`sync.rs:StateVector::from_op_log(server_id, ops)`** — scans an op slice and records the highest HLC per author. O(n) in op_log size.

**`sync.rs:StateVector::from_server_state(state)`** — convenience wrapper that calls `from_op_log()` with the state's op_log.

### Sync Flow

The protocol is symmetric — either peer can initiate:

1. **Peer B sends its StateVector to Peer A.**
2. **Peer A calls `sync.rs:compute_delta(our_ops, their_vector)`** — returns `Vec<&CrdtOp>` (zero-copy references) of ops that B is missing. An op is "missing" if:
   - The op's author doesn't appear in B's state vector at all, OR
   - The op's HLC is strictly greater than B's latest for that author.
3. **Peer A serializes the delta refs directly** (serde handles `&CrdtOp` identically to `CrdtOp`) and sends to Peer B.
4. **Peer B calls `sync.rs:merge_ops(state, incoming_ops)`** — applies each op via `state.apply_op()`. Duplicates are automatically skipped (idempotent). Returns the count of newly applied ops.
5. **Repeat in reverse direction** (B sends delta to A) for full bidirectional sync.

### merge_ops Details

**`sync.rs:merge_ops(state, incoming_ops: &[CrdtOp])`** — iterates through incoming ops, calls `apply_op()` for each, and counts how many actually increased the op_log length (i.e., were new, not duplicates). Takes a slice so callers can persist the same ops afterwards. An op that fails `apply_op` (e.g., wrong `server_id`) is SKIPPED rather than aborting the merge. Returns `Result<usize, String>`.

### Op Log Size and Sync Window

Only a `Legacy`-anchored server keeps the 1000-op cap (`LEGACY_OP_LOG_CAP`); anchored logs are never count-capped (see Retention below), and their catch-up is the range digest. Because op logs can't be trusted for full reconstruction (compaction + pre-persistence history loss), the server-join flow sends a full state snapshot: `HavenMessage::ServerStateSnapshot { server_id, state_json }`, sent by the `ServerJoinRequest` responder BEFORE the op-log `SyncResponse`. The joiner adopts it only while its join is pending.

---

## Op Log Persistence and Compaction

There is no separate `store.rs` module. Op persistence and compaction are handled inline within `server_state.rs:apply_op()`:

**Storage:** The `op_log: Vec<CrdtOp>` field is `#[serde(default, skip_serializing)]` — it is NOT in the persisted state JSON. Ops persist ONLY via the `crdt_ops` SQLCipher table (`insert_crdt_op`, INSERT OR IGNORE keyed by server_id+hlc+author) and are restored at startup via `restore_op_log()`. CRITICAL: every code path that applies RECEIVED ops must also insert them (all three sync-merge sites do); saving the state JSON alone silently loses history on restart. The HLC field is `#[serde(skip)]` and must be restored via `set_hlc()` after deserialization.

**The fold (design E, 2026-09-27; `crdt/fold.rs`).** Remote ops enter ONLY through `ServerState::ingest_remote`: signature, clock bound, dedup, then the state is a pure function of the retained ops folded in HLC order, each judged by `op_allowed` at its own point. Newer than the tail = tail apply; older = `fold_in` rebuilds from the anchor (`reset_materialized` + every retained and held op). `apply_op` is now only the tail-apply primitive for our own ops (`author_checked` judges them first) and the legacy path; `apply_payload` is the pure state change the fold replays. Anchors (`Anchor`): `Genesis` (40-hex self-certifying id, `crdt/anchor.rs`, founding op carries the `nonce`), `Checkpoint` (rebased on the owner's `ServerCheckpoint`, `checkpoint_hlc`), `Legacy` (32-hex id not yet checkpointed: arrival-order apply, capped). `owner_pin` is the anchor owner; `member_record` the membership spans (E4).

**Early checkpoints (part C, 0.14.3):** on a cut server the owner checkpoints after the first change past the founding op, then once the base is an hour old and an authority change (`cadence_op`: not pins, marks, lock moves) is newer; never while `settle_owed` (an undecided device of ours proved a held op of ours; a retired one stays decided by what this device remembers and by the word of the base's writer, `cp_decided`, never by the unsigned windows and endorsements; a device the master key made up owes nothing, `crdt/owner_mark.rs`), while our witness restore runs, or when the fold lists only us. The 2000-op clause stays. One is also due, an hour after the last, when only this device still remembers that a removed device was decided (`word_due`). Tests switch it off per owner with `early_off` (w3c1 fixtures model an owner that has not checkpointed).

**Byte bounds at the door (0.14):** `fold::MAX_OP_BYTES` = 1 MiB per op, `MAX_CHECKPOINT_BYTES` = 16 MiB per checkpoint; the owner measures a checkpoint before signing it and backs off when it cannot be kept.

**Leaves that land (0.14, 24224155, b68d97cf):** the leaving device keeps its signed leave, the room and the door (`node/leave_book.rs`: 32 leaves, 30 days, saved) until the owner's own answer shows the membership closed, re-handing it whenever an owner device comes online. A sibling that hears its identity's own signed leave records it and ends a join it was ANNOUNCED (never one the person asked for). Late leaves (a member's own leave behind a checkpoint already counting it) are derived from the fold, never stored or sent; the checkpoint coverage fold below now decides them.

**Retention and compaction (0.14, checkpoint coverage, `security_write_gates` §59):** the fold is founding op, then the BASE (the greatest owner checkpoint by generation, op clock, content hash whose named parent is held), then every op the base does not dominate, in HLC order, each judged by `op_allowed` on top (today's authority). `crdt/dominance.rs` holds the one exhaustive match: stamps (`Stamps`: channel fields incl. `is_public`, pins, labels, assignments, emotes, stickers, layout; LWW registers date themselves; unban/unmute/grant-revoke keep tombstones) and member EVENTS (`crdt/members.rs`, `member_events`; `member_record` spans are derived, ask-once and F9 inside). A 0.13 checkpoint (no `cp_stamped`) decides everything at or below its `covers`. Rows: folded (`op_log`), the parent (`RowKind::Parent`), DORMANT (decided by the base but not by its parent, plus rival checkpoints between them), PARKED (once admitted, refused now by authority or quota, 30 days, `crdt_ops.parked_until`), UNFIT (a member's refused `PinnedPostAuthor`, served like 0.14's unread copy, `parked_until` = 0). `Ingested` carries `rows` + `dropped`; the store applies them in one savepoint (`persist_op_delta`). Restart picks the base from the rows and skips the refold when `retained_print` matches; the print carries `fold::FOLD_RULES`, so BUMP it with any change to `op_allowed`, the apply rules or the whole-state trims and every anchored server folds once under the new rules at the next start (HOL-SEC-258; a legacy state is trimmed on load instead). Equivocation keeps the lower content hash everywhere (digest id included). Quota: 128 MiB per server, max-min over charge groups (member roots), only when the undecided bytes pass it. Option A's late leaves and `refold_for_standing` are gone. Writer rule and the silent re-ask: §59. Units in `crdt::fold::tests` (`t14-cover` block), `crdt::members::tests`, `digest::tests::digest_entries_agree_across_bases_and_include_the_dormant_set`. Only `Anchor::Legacy` keeps `LEGACY_OP_LOG_CAP = 1000` in RAM and the 30-minute `prune_legacy_ops`.

**Fold bounds and floors (0.15, HOL-SEC-260..266, `security_write_gates` §96):** every table members can grow has a bound in `crdt/limits.rs` (the declared standard), judged in `op_allowed` at the op's point and again on whole states (`retain_bounded`). The owner's CADENCE checkpoint alone sets the element floor `cp_elem_floor` (its clock minus 90 days) and runs `compact_removed` (count floors for removed pins, emotes, stickers, deciding late ADDS only); a settling carries its parent's floors. `dominance::element_op` is EXHAUSTIVE: a new payload must say whether the floor may decide it (membership, access tightening that a close machinery must still see, and anything authority reads are NOT element ops). Floors are one value per base (`Floors::over`), and dominance has no 0.14 switch.

**Adding a setting key (HOL-SEC-262):** a key not on `limits::SETTINGS` is refused on older replicas and held in memory there (the fold's `hold`, `HELD_TTL`), never stored: it lands only after they update, once a catch-up hands the op over again. Whoever adds one: list it with its byte bound in the same diff, give it a default that is safe while older replicas lack it, never let authority depend on it (an older member judges without it), and bump `FOLD_RULES`. The source guard `every_setting_the_app_writes_is_on_the_list` scans lib/ for `updateServerSetting` keys.

**Transaction batching:** The CrdtStore actor wraps each drain cycle (all process_cmd calls + pending state/blob flushes) in a single SQLite transaction (`BEGIN IMMEDIATE`/`COMMIT`), coalescing N fsyncs into 1.

**Reads are answered OUTSIDE the transaction.** The drain loop now collects the whole batch first, splits reads from writes, answers the reads, and only then opens the transaction — a batch that is all reads never opens one at all. `begin_transaction()` is `BEGIN IMMEDIATE`, i.e. a RESERVED write lock, and on iOS the DB lives in the App Group container where being suspended holding a lock is what RunningBoard kills the process for (`EXC_CRASH 0xdead10cc`).

**`CrdtStoreCmd::ChannelWatermarks { server_id, channel_ids, reply: oneshot }`** — the actor's ONE read command, exposed as `pub async fn channel_watermarks()`. Returns the newest stored message timestamp (ms) per channel; channels with no messages are simply absent. It exists because `sync_handler::catchup_watermark_age_secs` used to run a TRANSIENT `MessageStore::open()` **per channel, inline on the swarm event loop**, at every WS connect and channel open. A fresh connection has no schema cache, so its first PRAGMA re-reads and re-parses the entire schema (`sqlite3ReadSchema` → `sqlite3RunParser`) while holding a file lock — the TestFlight 0.9.5(50) iOS crash. The replacement, `sync_handler::catchup_watermark_ages()`, batches the whole server into one awaited round trip on the actor's warm connection and returns pairs in input order so the emitted `TopicCatchup` requests stay deterministic. Covered by `crdt_store::tests::channel_watermarks_answers_from_the_actor_connection` plus the existing `channel_relay_catchup_*` harness tests.

**Insertion order:** Ops are binary-search inserted by HLC into the op_log, maintaining deterministic sorted order. This is critical for `StateVector::from_op_log()` which scans for the latest HLC per author, and for `compute_delta()` which filters by HLC comparison.

**Duplicate detection:** `op_log_dedup` (author + HLC, rebuilt from the log on first use) plus the held pool. Same author + same HLC = same op. With retention, a replay of any op since the anchor is a duplicate; one older than a checkpoint folds before it and is overwritten.

---

## Convergence Guarantees

The CRDT system guarantees eventual consistency through these properties:

1. **Commutativity:** Operations can be applied in any order and produce the same final state. Tested in `server_state.rs::tests::concurrent_ops_converge` — two peers applying the same ops in opposite order reach identical state.

2. **Idempotency:** Applying the same operation multiple times has no additional effect. The duplicate detection in `apply_op()` ensures op_log doesn't grow, and `or_insert_with` semantics prevent overwriting existing entries.

3. **Convergence of LWW fields:** AdminLwwReg's two-tier merge (priority then HLC) is commutative — `a.merge(b)` and `b.merge(a)` produce the same winner. Tested in `admin_lww.rs::tests`.

4. **Add-wins semantics for sets:** Channels, members, and labels use `or_insert_with` — concurrent adds of the same ID don't conflict. Removes are explicit deletes. The add-wins property means a concurrent add and remove might resurrect the entry, which is acceptable for the use case (the member/channel can be removed again).

5. **Total ordering via HLC:** Every operation has a globally unique, totally ordered timestamp. No two operations can have the same HLC (the actor field breaks ties). This makes the op_log deterministically ordered across all peers.

---

## Integration Points

**Dart side:** `server_state_provider.dart` holds `ServerState` objects per server. CRDT ops are created via FFI calls to `create_op()`, broadcast to peers via the MLS-encrypted channel, and applied locally. Incoming ops from peers go through `apply_op()` via `sync_handler.rs:handle_envelope_crdt_op()`.

**Sync trigger:** When a peer joins a WS room, `sync_handler.rs` sends its catch-up ask (range digest; a state vector only where `op_sync::reads_vector` allows, i.e. a legacy id) and folds the answer. This is the primary convergence mechanism.

**Event emission:** New CrdtPayload variants that affect permissions, channels, labels, or bans MUST emit `NetworkEvent::ServerUpdated` in both `handle_envelope_crdt_op()` (sync_handler.rs) and `handle_incoming_request()` (swarm.rs). Falling into the `_ =>` wildcard emits `SyncCompleted` instead, which does NOT trigger provider invalidation on the Dart side. `ChannelPublicChanged` is listed in both `ServerUpdated` emit blocks and in the `MANAGE_CHANNELS` permission check block.

**Backward compatibility:** All newer HashMap fields on ServerState use `#[serde(default)]` so that old serialized data (which lacks these fields) deserializes without error. Omitting `#[serde(default)]` on a new field will cause deserialization failure and data loss (servers vanish from the UI).
