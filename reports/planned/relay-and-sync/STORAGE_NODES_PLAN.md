# Storage nodes: volunteer and self-hosted storage for servers and people

**Status:** phase 1 (the personal node, self-hosted only) is BUILT and ships in 0.16, planned for 2027-01-01. The other phases are planned, in the order of section 13. People read "storage box" in the app and the documents since 2026-12-25; this plan and the code keep "node". Design drafted 2026-09-17 (Vitalik + Fable session) from three research passes (Cloudflare docs, self-hosted storage, the vault and fetch code as it stood then). Vitalik's decisions on the open points folded in the same day (section 15). Extended 2026-11-18 after issue #136: nodes are THE answer to server availability and also hold server message history (section 17, which overrides earlier sections where they differ).
**Owner:** Vitalik (architect).
**Companion memory:** `project_r2_decision` (Hollow never hosts; the 2026-09-06 bring-your-own-bucket decision this supersedes in shape but not in principle), `project_federation_decision` (hosting is not trusting), `project_relay_availability_cache` (what the relay rings hold, and the parked per-server storage idea), `project_file_card_honest_states` (the card states a node joins), `project_autodownload_gate`, `project_at_rest_file_encryption_plan`, `feedback_share_backed_files`.
**Plan checklist:** HOLLOW_PLAN.md, the "Volunteer full-file storage pool" item (this document is its design).
**Related plan:** `reports/planned/relay-and-sync/MULTI_RELAY_CLIENT_PLAN.md` (a self-hosted relay and its storage node are configured side by side; nothing here depends on multi-relay).

---

## 0. TL;DR

Hollow has no CDN and never will host anyone's files. Today a file is available only while someone who holds it is online, and large media (video above all) depends on home upload speeds. The vault helps durability on 6+ member servers, but it cannot give availability: its holders are the same home connections.

The answer is **storage nodes**: always-on holders of encrypted blobs that members bring. One protocol, two backends:

1. **Volunteer Cloudflare node.** A member connects their own Cloudflare account. Hollow deploys a small Worker in front of an R2 bucket in that account. Only the Worker can touch the bucket; members never see an R2 credential. The Worker enforces the quota the volunteer chose, evicts the oldest blobs when full, accepts writes only with a valid server pass, and keeps every billable counter inside the free tier, so the volunteer's bill stays at zero even under abuse.
2. **Self-hosted node.** `hollow-blobd`, a small Rust service that stores blobs as files on disk with a SQLite index. It ships as an optional service in the self-hosted relay compose and as a container for a NAS. Same protocol, same passes, same quota and eviction.

Nodes serve two scopes:

- **Server pool:** any member can add a node to a server, the way anyone can boost a Discord server. Each blob lives on one node by default (full capacity); the owner can keep up to five extra copies, and the storage page shows what that costs in capacity. Ten volunteers at 9.5 GB each is about 95 GB, online around the clock even while the ten people are asleep, with free egress. A volunteer who retreats hands their files to the other nodes first.
- **Personal node:** your own node for your outgoing media. It carries DM attachments to offline friends, fills a newly linked device's history, and lifts the 34 MB direct-send limit.

Nodes are dumb and untrusted. The client encrypts, chooses placement, and verifies every byte it reads. A node sees opaque ciphertext under a random-looking name and never a key, a member name, a server name or a message.

Decision summary:

- **Hollow still hosts nothing.** Every node belongs to a member. The relay keeps zero storage.
- **One protocol (HBP, Hollow Blob Protocol)** for both backends, modeled on Blossom's shape (GET by hash, range reads) with Hollow's own authorization.
- **Blobs are chunked ciphertext** with a stable id, so any node can serve any range and any client can verify it. This is a new at-rest-independent format; the FileHeader gains a `blob` reference.
- **Reads need no signature.** Knowing a 256-bit blob id is the capability. **Writes need a pass**, which every member's client gets automatically from the owner or an admin.
- **Budgets live in the Worker, not in Cloudflare:** Cloudflare has no spend cap for R2 and budget alerts only send email. The Worker plus the free Workers plan's hard daily request limit are what make zero billing true.
- **Whole blobs, no erasure coding** on nodes (range reads and simple repair). The vault stays for servers without nodes. **Nodes carry DM and Saved files past 34 MB**, up to each node's size limit, set by its operator (500 MB by default, never below 34 MB, no upper bound; decision 32).
- **Allowed by default, asked once per conversation:** before the first fetch from a node in a DM or server, a dialog explains what the node's provider sees and offers to keep nodes off for that conversation.

---

## 1. Today, precisely

Facts from the code on 2026-09-17 that this design depends on.

### 1.1 Where files live

- **DMs:** the sender's disk, the recipient's devices, our own siblings (`node/file_asks.rs:112-133`). No vault. An offline recipient gets a small image inlined into the header and buffered by the relay (`file_handler.rs:1381`), or a metadata-only header for anything else, pulled later from the sender.
- **Servers under 6 members:** full streaming to online members (`file_handler.rs:1875`). No vault.
- **Servers of 6+ members:** Dart starts a vault upload for every file (`file_transfer_provider.dart:231,310`); Rust Reed-Solomon codes it (`vault/adaptive.rs:20-29`, 3+2 at 6 to 8 members up to 20+10) and places shards by XOR distance weighted by pledges (`vault/placement.rs:20-51`). Non-image files on 6+ member servers are vault-only: the sender keeps no full copy (`file_handler.rs:1609`).
- **Files over 34 MB:** refused since 0.14.4 (Hollow Share removed Nov 27 2026, HOL-SEC-270).
- **The relay rings** hold headers and small inline DM images only, in RAM, with a 512 MB global budget (`relay-uws/src/state.h`).

### 1.2 What the vault cannot do

These are the gaps a node pool closes; they are recorded here, not fixed by this plan.

- A holder offline at upload is skipped and never retried (`vault_ops.rs:386`).
- The manifest (key, nonce, content id) goes out as a room broadcast to members online at upload; there is no manifest sync (`vault_ops.rs:427-465`), so a member offline then never learns it.
- Repair computes new targets but never re-encodes or re-places (`vault/rebalancer.rs:117`, `new_targets` unused).
- Pledges weight placement but are never enforced as a quota, and held shards are never evicted.
- Reconstruction needs k holders online at the same time.

### 1.3 The wire has no stable content hash

`FileHeaderPayload` (`node/types.rs:2835-2896`) carries the AES key and nonce but no hash. Every holder that re-serves a file re-encrypts it with a fresh key (`swarm.rs:13716`), so ciphertext is not stable across holders. Integrity today is the GCM tag against the header in hand. A node needs a stable ciphertext and a hash to verify against, so the blob format below is new.

### 1.4 Server secrets

CRDT server settings are never secret: every setting change also goes out as a plaintext `CrdtOpBroadcast` twin (`sync_handler.rs:137-159`). Secrets ride MLS (plus Olm to members without a leaf), the way the vault manifest does, or are derived from the MLS export secret, the way SFrame keys are (`crypto/mls_manager.rs:630`).

### 1.5 Limits in force

34 MiB direct send (`node/file_transfer.rs:6`), server `max_file_size_mb` default 34 enforced at the sender and both receivers (`file_handler.rs:303,2900`, `swarm.rs:8264`), relay payload 64 MiB. Local caches: server media up to the per-device media budget (section 20; 25 GB on computers, 10 GB on phones), assets 512 MB. Since 0.16 nothing evicts DMs, Saved messages or our own posts.

---

## 2. Research findings that shape the design

### 2.1 Cloudflare (checked against official docs 2026-09-17)

| Fact | Consequence |
|---|---|
| R2 API tokens scope to buckets and a permission level only; no size or write limit on a token. Temporary credentials add prefixes and a TTL but must be minted with the owner's API access. | No member can be given a limited R2 credential. Only a Worker can enforce limits. |
| R2 bucket storage is unlimited; no per-bucket quota. Lifecycle rules delete by age, prefix or date, run "within 24 hours", never by size. | Quota and eviction are the Worker's job. |
| No spend cap for R2. Budget alerts (added 2026-04-13) are "informational only. They do not pause or cap usage." Enabling R2 is a pay-as-you-go subscription; a card is required in practice. | Zero billing must be engineered: storage under 10 GB-month, Class A under 1M a month, Class B under 10M a month. |
| R2 free tier: 10 GB-month storage, 1M Class A, 10M Class B per month, egress free (including through the Workers API). Delete and abort are free. Every `put`, `uploadPart` and `list` is Class A; `get` and `head` are Class B. | Eviction costs nothing. `list` never runs on a hot path. |
| Workers Free plan: 100,000 requests a day, then Error 1027; a Free account is never billed for Workers. 10 ms CPU per request, 50 subrequests, request body up to 100 MB on Free. No egress charge. | The daily request ceiling is the backstop that bounds everything. Uploads over 100 MB use multipart. The Worker never hashes a large body (CPU). |
| SQLite-backed Durable Objects are available on Free (100,000 requests, 100,000 rows written a day, 5 GB), failing with errors when exceeded, never billing. A Durable Object processes calls one at a time. | One Durable Object per node is the race-free quota and budget authority. |
| R2 `put` needs a stream of known length. `get` accepts a range and conditional headers; a Worker can return 206 with a streaming body. Multipart parts are at least 5 MiB, uniform except the last, up to 10,000 parts. Unfinished uploads expire after 7 days by default. | Uploads require Content-Length. Range reads are native. In-flight multipart bytes count against the quota. |
| A script can be deployed by API (`PUT /accounts/{id}/workers/scripts/{name}`, multipart metadata with `r2_bucket`, `secret_text` and Durable Object bindings), the bucket created by API, the workers.dev subdomain enabled by API. A pre-filled token link is documented (`permissionGroupKeys`), with `workers_scripts` and `workers_r2` edit. | One-click setup inside Hollow is possible: open a link, approve, paste the token and account id. |
| Ed25519 verification is native in Workers Web Crypto; `timingSafeEqual` exists. | Pass and request signatures verify inside the 10 ms budget. |
| Developer Platform terms: "can be used to host content"; the CDN video restriction targets the plain CDN, not Workers and R2. Cloudflare may limit or suspend for illegal content or undue load; the account holder is responsible. Cloudflare may change workers.dev subdomains "for any or no reason". | Allowed. The volunteer carries account risk and must be told. Node endpoints are data, never identity. |
| workers.dev is throttled or polluted in some countries (Russia throttles Cloudflare traffic to 16 KB per connection since June 2025; mainland China DNS reports). | Nodes are never the only source. Peers and the vault stay in the ladder. |

Unconfirmed (verify during phase 2): the rate limiting binding on the Free plan, whether unfinished multipart parts bill as storage (assume yes), the exact Class A or B mapping of each binding method (strongly implied), and the freshness of R2 storage metrics (not used).

### 2.2 Self-hosted storage

- **MinIO is out:** the community repository is archived, source only, no longer maintained; the free successor is proprietary and single node.
- **A plain filesystem store is the right single-node default.** No S3 server evicts by size (Garage quotas reject writes; lifecycle rules are age based), so the gatekeeper needs its own size index in every design, and an S3 layer would only add a daemon, credentials and a second auth scheme.
- **Garage** (AGPL-3.0, v2.4.1, active) is the one mature choice for pooling several small machines across locations: 1 GB RAM, mixed hardware, replication factor 3 recommended, 3 nodes minimum. It is an optional backend, not the default.
- **versitygw** (Apache-2.0) is the choice for a NAS owner who wants S3 over existing storage. **RustFS** reached 1.0 on 2026-09-16 and is too new. **rclone serve s3** is experimental.
- **Reaching a NAS:** IPv6 or a port forward with a DuckDNS name and a Let's Encrypt certificate (as the relay guide already does), Tailscale Funnel as the no-port-forward fallback (beta, unpublished bandwidth limits), Cloudflare Tunnel only with a warning (its video terms apply to tunnel traffic on free plans, and uploads cap at 100 MB per request). Residential upload speed is the real ceiling for video; a NAS is a holder, never the only source.
- **Prior art:** Blossom (nostr) stores blobs by sha256 with `GET /<sha256>`, range support and signed expiring authorization, and mirrors blobs across a user's server list. HBP borrows its shape. Tahoe-LAFS and Storj confirm the model: the client encrypts and places, servers are untrusted, pools need explicit uptime expectations and automatic repair.

---

## 3. Non-goals

- **No Hollow-operated storage**, on the official relay or anywhere else. The `project_r2_decision` principle stands.
- **No pooled R2 credentials.** Nobody ever holds a credential to anyone else's bucket.
- **No erasure coding across nodes** in this plan. Whole blobs keep range reads and repair simple; erasure coding stays the vault's.
- ~~No message storage on nodes.~~ Reversed 2026-11-18: server nodes also hold sealed message history (section 17). Personal nodes stay file-only until a later decision. Reversed 2026-11-19: personal nodes also hold the owner's personal backup (section 18, phase 1b).
- **No relay proxying of node traffic.** Clients talk to nodes directly.
- **No streaming protocol of our own.** HTTP range requests are the streaming protocol.
- **No federation.** A node is a holder for a server or a person, not an independent server.

---

## 4. The blob

### 4.1 Format

A blob is one file's ciphertext in fixed chunks, so any byte range can be fetched and decrypted without the rest.

- **Blob key:** a fresh random 32-byte key per file, generated by the sender. It rides the FileHeader inside MLS or Olm, exactly as `aes_key` does today.
- **Padding:** the sender zero-pads the plaintext to its Padme length (`node/blob.rs::padded_len`: `E = floor(log2 L)`, `S = floor(log2 E) + 1`, the low `E - S` bits rounded up; at most 12% more bytes), so a node learns a size class, never the exact size. Readers accept exactly two stored lengths for a pinned size, the Padme length or the exact size, and refuse any non-zero pad byte (Vitalik, Nov 21).
- **Chunks:** the stored plaintext split into 1 MiB chunks (a 0-byte file is one empty chunk); each sealed with AES-256-GCM under the blob key with a nonce derived from the chunk index (`nonce = file_nonce_prefix(8) || index_be(4)`) and associated data `"hollow-blob1" || index_be(4) || last(1) || true_size_be(8)`, so truncation, reordering and a lie about the size fail at the first chunk read. Ciphertext chunk = 1 MiB + 16-byte tag, so chunk `i` starts at byte `i * (1 MiB + 16)`. At most 2^20 chunks (1 TiB).
- **Index object:** `commit || SHA-256(ct_0) || ... || SHA-256(ct_{n-1})`, stored on the node as `<blob id>.idx` (32 bytes per chunk plus 32: 2,048 chunks for a 2 GB video is 64 KB). `commit = SHA-256("hollow-blob-commit1" || key || nonce prefix || stored_len_be(8))`: AES-GCM alone lets one ciphertext open under two chosen keys, and the key rides outside the signature, so without it one signed post could show two devices two files. A reader fetches the index once, checks it hashes to the blob id and was committed to its key, then verifies each chunk against the index before decrypting it.
- **Blob id:** SHA-256 over the whole index object. Hex, 64 characters. Because the key is random per file, two uploads of the same plaintext have unrelated ids: the id identifies ciphertext, never content. Vectors: `rust/hollow_core/tests/blob_vectors.json` (built by an independent Python implementation, shared with blobd).

Why chunks of 1 MiB: a seek costs at most one extra chunk, a Worker range read stays small, and the index stays tiny.

### 4.2 On the wire

`FileHeaderPayload` gains `#[serde(default, skip_serializing_if = "Option::is_none")] pub blob: Option<Box<BlobRef>>` (boxed from day one: `feedback_type_growth_blows_tokio_stack`), and the same on `SyncFileMetaItem` and the public file metadata.

```
BlobRef {
  id:     String,        // 64 hex, the blob id
  key:    String,        // 64 hex, the blob key (only ever inside MLS/Olm)
  nonce:  String,        // 16 hex, the nonce prefix
  salt:   String,        // 32 hex, the pin salt (the message signs blob_pin(salt, id, size))
  size:   u64,           // plaintext bytes
  scope:  "server" | "personal",
  nodes:  Vec<String>,   // node ids the sender placed it on (a hint, not authority)
}
```

The existing fields stay. A receiver that knows `blob` can fetch from nodes; one that does not falls back to today's paths. The `blob` field is inside the MLS or Olm payload, so the relay never sees it.

**Signing (decided: extend; frozen in 0.15 by W1, receive side).** No holder can later point a message at different bytes, and later fields need no new version:

```
hollow-msg4:{type}:{context}:{sender}:{ts}:{mid}:{extras_digest}:{text}
extras_digest = lowercase hex SHA-256 over every PRESENT (name, value) pair, sorted by
                name bytes, each written u64_le(len) || bytes: album, blob, file_id, lp,
                order_us, reply_to, plus every entry of the extension map `ext`
blob          = blob_pin(salt, id, size) = SHA-256("hollow-blob-pin1" || salt(16) ||
                u64_le(len id) || id || u64_le(8) || u64_le(size)), 64 lowercase hex
```

- **The message signs a salted commitment, never the blob id.** Messages, sync items, rows and archives carry only `blob_pin` (wire name; `blob` stays free for the BlobRef). The 16-byte salt rides ONLY inside the key-carrying `BlobRef` (add `salt: String`, 32 hex, next to `key`/`nonce`), never on a public frame, so someone who learns a blob id elsewhere cannot test a public post or an archive for it. Phase 1 recomputes `blob_pin(salt, id, size)` from the BlobRef and uses the blob only on an exact match with the signed row.
- **Extension map `ext`** (wire `msg_ext`): at most 16 entries, names `[a-z0-9_]{1,32}` strictly increasing (sorted, no duplicates) as they arrived, values 1 to 1,024 bytes, none of `album, blob, file_id, lp, mid, order_us, reply_to`; text plus map within 64 KiB. Signer and verifier refuse a non-canonical map and never re-sort it. A future field joins as an `ext` entry with no version bump; 0.15 verifies and keeps it.
- **Selection:** v4 iff a pin or a non-empty map is present, else v3 iff album, else v2; v2/v3 bytes unchanged. A pin requires a non-empty mid and a committed file id.
- **Device proofs:** a v4 post or edit proves under `hollow-msg-dev2` / `hollow-edit-dev2` over the extras digest without `lp`; v2/v3 keep dev1, and no proof crosses between them.
- **Header-built rows:** `FileHeaderPayload` carries `blob_pin` and `msg_ext` too, since the captionless and offline image paths build and verify the message row from the header.
- **Phase 1 rules, one file per post (S1 design review F1, F7, N2, N3):** the signature binds the file id (which names one plaintext through its SHA-256) and the pin (which names one blob, which the commitment ties to one plaintext), and nothing else makes the two agree. So: a BlobRef binds only if `BlobRef.size` equals the committed file size; the sender builds the file id from `SealedBlob::plain_sha256` (the same read that sealed it), never from a second read; a blob completes only through the file id's hash (`content_refused`, fed by `BlobOpener::read_all`'s hash); a mismatch strips the BlobRef everywhere, deletes the partial at-rest file and never re-serves the post with that BlobRef; a client holding a BlobRef keeps member-served bytes only if `BlobOpener::reseal_matches` passes; range playback stays provisional until the background full read verifies, which starts at first play. The index is fetched only for a bound BlobRef, under the receiver's own download limit, reading at most `Geometry::index_len() + 1` bytes. A `BlobError::fault()` of `Ref` strips the BlobRef with no fall-over, no node health mark and no repair; `Source` tries the next source. `scope` comes from the carrier (DM or sibling = personal) and a node id resolves only through the accepted-offer registry, never to a URL the BlobRef carries; `BlobRef.key` deserializes straight into a zeroizing type.
- **Phase 1 rules (from the W1 review, not built in 0.15):** the row that binds a BlobRef is the one whose mid is the file's committed mid and whose author is the id's author, never any row naming the file id; a malformed, unknown or unbound BlobRef is STRIPPED, never refusing the header or item that carries it; no `BlobRef` on any Relay-lane type (`PublicChannelMessage`, `PublicChannelSyncResponse`; make it unwritable by type, with a `c24_*` wiretap test) and none on `PublicFileHeader` (guests stay on member-served bytes); `header_size_refused` must let a node-only large file's card land; reads recompute the pin at every serve, `set_file_blob` is one conditional statement, `blob_json` dies with a hidden, expired or cleared file.

### 4.3 Local storage

Decrypted chunks are written through `at_rest::Writer` as the download progresses, so a partially watched video is a partial at-rest file, completed in the background or evicted like any download (`project_at_rest_file_encryption_plan`).

---

## 5. HBP, the Hollow Blob Protocol

HTTPS only. JSON errors. Every response carries `Cache-Control: private, no-store`, blob and index bodies included: a cache in front of the node would go on serving a blob that was erased.

| Method | Path | Auth | What |
|---|---|---|---|
| `GET` / `HEAD` | `/b/<id>` | none | Blob bytes. `Range: bytes=a-b` gives 206 with `Content-Range`; single range only. `Accept-Ranges: bytes`. 404 if absent or evicted. |
| `GET` | `/b/<id>.idx` | none | The chunk hash list. |
| `PUT` | `/b/<id>` | pass + request signature | Upload up to 95 MiB in one request. `Content-Length` required. Body = ciphertext. Header `Hbp-Index` carries the index object (base64) for small blobs. |
| `POST` | `/m/<id>` | pass + signature | Start a multipart upload for larger blobs. Declares the total size, reserves quota, returns an upload id and part size (16 MiB). |
| `PUT` | `/m/<id>/<upload>/<n>` | pass + signature | Upload part `n`. |
| `POST` | `/m/<id>/<upload>/done` | pass + signature | Complete with the index object. |
| `DELETE` | `/b/<id>` | pass + signature | Delete. Allowed for the pass that uploaded the blob, or an admin pass. |
| `GET` | `/status` | none | Signed by the node key: `{version, scope, plan: free\|paid, quota_bytes, used_bytes, reserved_bytes, accepting, evicted_count, oldest_retained_upload, class_a_month, class_b_month_approx, writes_left_today}`. Clients cache it for 10 minutes. |
| `POST` | `/admin/config` | authority signature | Replace the authority key set, pass revocations, quota (within the volunteer's ceiling), eviction mode. |

### 5.1 Why reads are open

A blob id is 256 bits of hash over random-keyed ciphertext; guessing one is infeasible, and a leaked id reveals only ciphertext. Requiring signatures on reads would not protect the node anyway: an invalid signature still costs a Worker request, so it spends the same daily budget as a valid read. What reads cost is bounded separately (section 7.2).

### 5.2 Passes

A **pass** authorizes writes. Every member gets one; nobody applies for it.

```
StoragePass {
  v: 1,
  scope: "server:<server_id_hash>" | "personal:<master_id_hash>",
  device: <device Ed25519 public key>,
  issued_at, expires_at,          // 30 days
  class: "member" | "admin" | "handoff",
  issuer: <authority public key>,
  sig: Ed25519(authority, canonical bytes)
}
```

- `server_id_hash = SHA-256("hollow-hbp-scope" || server_id)`, so the node never learns the server id. Same for the master id on personal nodes.
- **Authorities (server scope):** the owner's master key and the admins' master keys. Whoever adds a node writes the current set into it; when roles change, any admin device online pushes the new set through `/admin/config`, which a node accepts when signed by a current authority or by the node's operator.
- **Issuing:** any online owner or admin device grants passes automatically to members who ask (new `MessageEnvelope::StoragePassRequest` / `StoragePassGrant` over MLS, owner handler in a new `node/storage_nodes.rs`). A client asks when it has no pass or under 7 days left. The grant checks membership and `op_allowed` for posting files, nothing else: there is no human approval.
- **Authorities (personal scope):** your master key; passes for your own devices only.
- **Each request** carries `Hbp-Pass` (base64 pass) and `Hbp-Sig` = Ed25519 by the device over `method || path || content_length || unix_minute || nonce`, with `Hbp-Time` and `Hbp-Nonce`. The node rejects a time more than 5 minutes off, and replays within the window (the node authority keeps recent nonces for write paths).
- **Revocation:** when a member is removed or banned, the next admin device online pushes the pass device key into the node's revocation list (kept until the pass would have expired). Until then a removed member is bounded by the per-pass limits in 7.3.

### 5.3 Why not SigV4 or Blossom auth

SigV4 would tie the protocol to S3 and needs a shared secret on every member device. Blossom's kind-24242 nostr events would pull nostr identity and event encoding into Hollow. Ed25519 passes reuse the identity keys Hollow already has and verify natively in both backends.

---

## 6. The server pool

### 6.1 Registry

A server's nodes are a replicated, signed list that every active member converges on, the way CRDT state converges, but carried only inside encrypted envelopes. It is deliberately not a server setting: settings also travel as a plaintext twin and sync to public-channel guests (section 1.4), and a node's endpoint is exactly what someone flooding it with requests would want.

```
StorageNodeRecord {
  node_id: SHA-256(endpoint_origin || node_public_key)[..16],
  endpoint: "https://<name>.workers.dev" | "https://storage.example.org",
  node_public_key,           // the node signs /status, so a swapped endpoint is detected
  backend: "cloudflare" | "blobd" | "blobd-s3",
  operator: <member master id>,
  quota_bytes,
  accepts_handoff: bool,     // takes files from a retreating node (6.6)
  state: "active" | "draining" | "retired",
  version, updated_at,
  sig: Ed25519(operator master key)
}
```

- **Who adds:** any member, like a Discord boost. No approval. The operator signs their own record; last writer wins per `node_id` by `(version, updated_at)`, and only the operator (or the owner, to remove an abusive node) can change it.
- **Distribution:** MLS broadcast plus Olm to members without a leaf, the vault manifest path, **with sync**: the registry is part of the join bootstrap and any member answers `StorageRegistryRequest`, so an offline member catches up (the vault manifest's missing sync is not repeated).
- **The storage dashboard** (server settings > Storage, visible to every member; since 2026-11-18 the operator's name shows only if they opt in, section 17.1): each node's operator, backend, plan, quota, used, free, uptime, health and flags from the pool checks (6.7), placement priority, this month's storage and operation counts with the estimated cost (7.4), state, and the pool's totals: capacity at the current copy setting, used, and estimated monthly cost. Good faith is the model; the dashboard is what makes it loud when a node misbehaves.

### 6.2 Placement

- **Extra copies:** a server setting from 0 to 5, default 0 (every node's space counts once, full capacity). The Storage page shows the resulting capacity live ("95 GB of files at 0 extra copies, 47 GB at 1"). This setting is not secret and may be a CRDT setting. With 0 extra copies, a node that vanishes takes its files out of the pool; peers, the vault and readers repair (6.4) are what remains, and retreating nodes hand off first (6.6).
- **Choice:** weighted rendezvous hashing over `(blob id, node id)`, skipping nodes that are draining, not accepting, or have under 2x the blob size free. Deterministic, so every member computes the same order without coordination, and adding a node moves only the blobs that now prefer it.
- **Priority is proportional to what a volunteer gives.** A node's weight is its donated quota, so a 1 TB node receives about a hundred times the new files a 9.5 GB node does, and space fills evenly in proportion rather than node by node. The weight is then multiplied by:
  - **health** from the pool checks (6.7): 1 when clean, 0.5 during a new node's first 24 hours, 0.01 while flagged (lowest priority, still readable);
  - **free-tier headroom** for nodes on the free plan only: 1 until 80 percent of the month's free Class A operations are used, then falling linearly to 0.1 at 100 percent, so a volunteer who chose to stay free is never pushed into paying. Nodes the volunteer already pays for (quota above 10 GB or a paid plan) are not scaled by it.
- **The black-hole node.** Because anyone can add a node, a member could add one that accepts uploads and discards them, or empties itself later. The pool checks (6.7) catch that within 30 minutes and push the node to the bottom of the order; its first-day half weight limits what a brand-new bad node can swallow before the first check.
- **Who uploads:** the sender, in the background after the message is sent (the vault upload's slot in `file_transfer_provider.dart`). The header goes out immediately with `blob` and the planned `nodes`; receivers fetch from peers until a node has it.
- **Ordering:** nodes before the vault. When a server has at least one healthy node with room, new files skip the vault upload; the sender keeps its full local copy (the vault-only path in `file_handler.rs:1609` is not taken).

### 6.3 Fetch ladder

For a file with a `blob` reference:

1. **Local disk.**
2. **Storage nodes**, unless nodes are off for this conversation (section 11): parallel `HEAD` to the hinted nodes and the top two by rendezvous order, then `GET` from the first that answers, falling over per chunk.
3. **Online peers** through `file_asks.rs`, unchanged.
4. **The vault**, for files that were vault-uploaded (old files, or servers without enough nodes).

Nodes come before peers when enabled because they are the fast, always-on path and cost no member's upload bandwidth. The auto-download gate applies unchanged: a node is just a faster holder.

**Card states:** `file_card_status.dart` gains one caption, shown only when every source failed and at least one node was tried: "Not stored for this server any more" when nodes answered 404, "Storage for this server is unreachable" when they could not be reached. Both keep the retry control.

### 6.4 Repair and rebalance

- **Readers repair:** when a client holds a whole file and finds it missing on the node rendezvous order says should hold it, it re-uploads in the background, one blob a minute per client at most. Content stays alive while anyone still watches it.
- **Eviction is honest:** a node that evicted a blob returns 404; the card states handle it. A pool is a cache for availability, never the authority.

### 6.5 File policy

- **Size limit for node-backed files** (revised 2026-11-18, decision 32): each node's operator sets it, 500 MB by default, never below 34 MB, with no upper bound ("no limit" allowed). Placement only uses nodes whose limit fits the file. A file that fits no node is not sent. Personal nodes work the same, set by their owner.
- **File types:** all kinds by default (images, video, audio, PDFs, archives, anything). Owners and admins can block categories (video, audio, archives, executables, documents) or extensions in the Storage page; blocked files are never placed on nodes and fall back to peers. Enforced by the uploading client, since a node only ever sees ciphertext: the same trust level as every other posting rule a modified client could ignore.
- Both settings are CRDT server settings (not secret).

### 6.6 Retreating and hand-off

A volunteer stops donating from the Storage page:

1. **Choose:** "Hand my files to the other nodes" (default) or "Just stop". The dialog shows how much the nodes with `accepts_handoff` can take right now.
2. **Draining:** the operator's client republishes the record with `state: draining`. Clients stop placing on it immediately; it keeps serving reads.
3. **Hand-off:** the node itself copies its blobs to accepting nodes in rendezvous order, oldest last so the newest media survives a shortfall. On Cloudflare a Durable Object alarm moves a batch per run within the Worker's subrequest and budget limits (a stream from R2 to the target's `PUT`, no CPU-bound work); on blobd a background task does it. The node writes with a **hand-off pass**: class `handoff`, bound to the retreating node's own key, requested by the operator's client through the normal pass request and granted by any online owner or admin device, valid 14 days. Receiving nodes apply their quota and replay rules but not the member's daily byte limit, so a full 9.5 GB node empties in a day or two rather than ten. Receivers need no action: `accepts_handoff` is their consent, on by default and switchable by their operator.
4. **Done:** when the node holds nothing, or the hand-off stops making progress for a day, the operator's client republishes `state: retired`, deletes the Worker and the bucket (delete is free) with the stored token, and the record stays in the registry as retired so the dashboard keeps the history.

"Just stop" skips step 3. Files that no other holder has are then gone from the pool, and their cards say so.

### 6.7 Pool health checks

- **When:** on the existing 30-minute vault timer (`node/swarm.rs:1184`), for every server with registered nodes.
- **Who:** one checker per server, not every member: the same election the vault coordinator uses (`crypto_handler.rs:2174`, lowest online peer id). A thousand members each checking ten nodes every half hour would be 480,000 requests a day and exhaust every free node; one checker is about 430 requests a day per node.
- **What, per node:**
  1. `GET /status` and verify its node signature.
  2. **Spot checks:** `HEAD` on 8 blob ids placed on that node, drawn from the checker's own record of placements it has seen in message headers (weighted toward the last 7 days, where deletion hurts most).
- **Eviction or deletion.** A full node is allowed to drop its oldest blobs; that is the quota working, not misbehaviour. `/status` reports `evicted_count` and `oldest_retained_upload`, so the checker can tell the two apart: a missing blob uploaded **before** `oldest_retained_upload` was evicted and is fine; a missing blob uploaded **after** it was deleted or never stored.
- **Verdicts:**
  - **Clean:** status verified and no unexplained misses.
  - **Unreachable:** status failed. Three in a row (90 minutes) marks the node offline in the dashboard and removes it from placement until it answers again. Reads still try it last.
  - **Flagged:** any unexplained miss in two checks in a row. The dashboard shows it in red at the top of the Storage page with the evidence ("6 of 8 recent files missing that this node should still have, 14:30 and 15:00") next to the operator's name, every member sees it, and its placement weight drops to 0.01 until four clean checks in a row (two hours) clear the flag.
  - A signature mismatch on `/status` flags immediately: the endpoint no longer belongs to the registered node.
- **Sharing:** the checker publishes a signed `StorageHealthReport { node_id, verdict, evidence, checked_at }` over MLS to the server group. Every member applies the latest report per node to its placement weights and dashboard, so all clients agree. A report from a checker that is not the current elected checker, or older than an applied one, is ignored.
- **Readers add evidence:** a client that gets a 404 for a blob uploaded after the node's last `oldest_retained_upload` counts it locally and includes the count when it becomes the checker, so a node deleting files between checks does not hide behind sampling.
- **Cost:** about 48 status reads and 384 heads a day per node, all Class B, free on every node.

## 7. Quota, eviction and billing guards

### 7.1 Quota and eviction (both backends)

- **Accounting:** a single authority per node (the Durable Object on Cloudflare, SQLite on blobd) holds `blobs(id, size, uploaded_at, uploader, last_read_day)` and `reservations(upload, bytes, expires_at)`. blobd keeps their sums as running totals, changed with the rows in one transaction, so an upload costs the same on a node of a million files.
- **Reserve before write:** a write reserves its full size first. If `used + reserved + size > quota`, the node evicts oldest first until it fits, then reserves; if it still cannot fit (the blob is larger than the quota), 413. blobd evicts at most 64 blobs at a time and answers waiting requests in between.
- **Eviction order:** oldest `uploaded_at` first (what Vitalik asked for: new media replaces old). `last_read_day` is recorded at most once per day per blob and breaks ties, so a video watched today outlives an unwatched one uploaded the same day. On Cloudflare the day-bucket write is skipped when the Durable Object's write budget is under 20 percent.
- **Multipart:** the declared total is reserved at start; a Durable Object alarm aborts uploads idle for 6 hours and releases their reservation (abort is free on R2).
- **Reconciliation:** once a week the node lists its storage (R2 `list` pages, capped at 20 pages a run) and repairs the index, the running totals included.

### 7.2 Cloudflare billing guards (the zero-bill guarantee)

The volunteer's quota defaults to **9.5 GB**, and every reserved byte (index objects, in-flight multipart parts) counts inside it, so the free tier's 10 GB-month is never reached. They can change it:

- **Below 9.5 GB:** no question.
- **9.5 to 10 GB:** "Are you sure? This is close to the free limit, and a busy month could cost a few cents." The Worker then keeps a 50 MB reserve for in-flight work below the chosen number.
- **Above 10 GB:** a cost estimate before saving: "About $X a month at full use", from R2's Standard storage price. The app ships the documented price ($0.015 per GB-month as of 2026-09-17) and links Cloudflare's pricing page. Whether an API returns list prices, or the account's current usage, is checked in phase 3 (the billable usage dashboard is new since 2026-04-13); if one exists, the estimate uses it.

| Counter | Where | Limit | Why it holds |
|---|---|---|---|
| Stored + reserved bytes | Durable Object | the quota, 9.5 GB by default | Reserve before write; eviction is free. |
| Class A operations (put, uploadPart, create, complete, list) | Durable Object, per UTC day | 30,000 a day | 31 x 30,000 = 930,000, under 1M a month. A write request that would exceed it gets 429 `writes_exhausted` before touching R2. |
| Class B operations (get, head) | implicit | at most 100,000 a day | The Workers Free daily limit caps requests; 31 x 100,000 = 3.1M, under 10M. |
| Worker requests | Cloudflare | 100,000 a day, then Error 1027 | Free plan; never billed. |
| Durable Object requests and row writes | Cloudflare | 100,000 a day each | Only write paths and the once-a-day read stamp touch the Durable Object; reads do not. |

- **Fail closed:** the Worker is deployed with the fail-closed setting, so exceeding the daily limit returns 1027 instead of bypassing the Worker.
- **Paid plan detection:** if the volunteer's account is on Workers Paid, the 100,000 ceiling disappears. Setup detects the plan through the API and, on Paid, deploys the Worker with its own request budget in the Durable Object for reads too (every read then costs a Durable Object request, still within Paid allowances), and shows the volunteer that reads are now capped by the Worker instead of by Cloudflare.
- **What an attacker can do:** spend the node's daily requests (downloads fail until midnight UTC, free), spend its daily writes (uploads fail until midnight UTC, free), fill its quota with junk if they hold a valid pass (bounded by 7.3, oldest media evicted, free). They cannot cause a charge.
- **What can still bill:** the volunteer raising the quota past 10 GB after the estimate, or editing the Worker's budgets by hand. Budget alerts should still be left on as a second line.

### 7.3 Per-pass limits (abuse by members)

Kept by the node authority per pass device key, per UTC day:

- **Bytes written:** 1 GiB a day for `member`, unlimited for `admin` (still under the quota).
- **Write requests:** 500 a day for `member`.
- **Deletes:** own blobs only for `member`.

A removed member with an unexpired pass can therefore push out at most 1 GiB of old media a day per node until revocation lands. The rate limiting binding, if it proves available on the Free plan, is added as a cheap first filter in front of the Durable Object for write paths.

---

### 7.4 Cost accounting

Counted on every node and shown on the dashboard, per node and for the pool, so nobody is surprised even though a free node realistically never gets near the operation limits.

- **Prices used** (R2 Standard, as of 2026-09-17, shipped in the app and updated with releases): storage $0.015 per GB-month beyond 10 GB-month free; Class A (writes: put, multipart create, part upload, complete, list) $4.50 per million beyond 1 million free a month; Class B (reads: get, head) $0.36 per million beyond 10 million free a month; egress free.
- **Counters:** `used_bytes` averaged over the month so far; `class_a_month` exact (every write passes the node authority); `class_b_month_approx` from reads batched into the authority every 100 reads or 60 seconds, which is approximate by design so reads never cost a Durable Object request each.
- **Estimate:** `max(0, avg_GB - 10) x 0.015 + max(0, class_a - 1M) x 4.50/1M + max(0, class_b - 10M) x 0.36/1M`, projected to month end from the pace so far. Shown per node, summed for the pool.
- **The above-10-GB dialog** (7.2) uses the same prices for the storage part and adds the operation part at the pool's current per-GB pace.
- **In placement:** the free-tier headroom factor (6.2) reads `class_a_month`, so writes shift to other nodes before a free node would start paying.
- **blobd nodes** report sizes and request counts but no price: the operator's hosting cost is theirs to judge.

## 8. The Cloudflare backend

### 8.1 What gets deployed

One Worker script (ES module, a few hundred lines) and one SQLite-backed Durable Object class, bundled inside the app as a versioned asset so setup needs no download and the code a volunteer runs is the code in the Hollow repository (`storage-worker/` at the repo root, built to a single file checked into `assets/storage_worker/`).

- **Bindings:** `BLOBS` (R2 bucket), `LEDGER` (Durable Object namespace, `new_sqlite_classes` migration), `AUTHORITY` (secret: the authority key set and scope hash), `NODE_KEY` (secret: the node's Ed25519 private key for signing `/status`), `QUOTA_BYTES`, `CLASS_A_DAILY`.
- **Bucket:** Standard storage class (the free tier does not cover Infrequent Access), with a lifecycle rule aborting incomplete multipart uploads after 1 day and nothing else.
- **Reads:** straight from R2 with `get(key, { range, onlyIf })`, 206 with a computed `Content-Range`. No Durable Object call on the read path except the daily read stamp.
- **Writes:** verify pass and signature (Web Crypto Ed25519), ask the Durable Object to reserve, wrap the body in a `FixedLengthStream` of the declared length, `put`, then commit (or release on failure). The Worker never hashes the body: the id is the client's claim and every reader verifies chunks against the index, so a lying uploader only wastes its own pass budget.

### 8.2 Setup inside Hollow

A "Donate storage" flow in the server settings Storage page (and in Settings > Storage for a personal node):

1. **Explain first:** what a node is, that the volunteer needs a Cloudflare account and must add a card to enable R2 even to stay free, that Cloudflare will see their account holding encrypted files and the IP addresses of members who download them, and that they are the account holder in Cloudflare's terms. Sepia-reviewed copy.
2. **Open the pre-filled token link** (`permissionGroupKeys` = `workers_scripts` edit, `workers_r2` edit, `account_settings` read). The volunteer approves and pastes the token. Hollow reads the account id with it.
3. **Hollow checks R2 is enabled** (bucket list call). If not, it shows the one dashboard step and waits.
4. **Hollow creates** the bucket (random name), uploads the Worker with its secrets, enables the workers.dev route, sets fail closed, reads `/status` back and verifies the node signature.
5. **Registers** the node record (6.1) for the server or as the personal node.
6. **The token is the volunteer's own key to their Cloudflare account, never the pool's.** Members never see it and never need it: they reach the node through the Worker with passes, and the node runs around the clock without it. Hollow keeps it only on the volunteer's own device, encrypted in the CryptoStore, because updating the Worker and retreating (6.6) need it. The Storage page shows it with a "Revoke" action and says plainly that whoever holds it controls the bucket, quota included.

Updates: a new Worker version in a Hollow release shows "Storage node update available" to the operator, one tap with the stored or re-pasted token.

Removal: "Stop donating" marks the record removed, deletes the Worker and empties and deletes the bucket (delete is free).

### 8.3 Endpoint stability

workers.dev names can change at Cloudflare's discretion. The node record carries the node's public key, and `/status` is signed with it, so an operator can move the endpoint (a new workers.dev name or a custom domain) and re-publish the record without losing the node's identity or its blobs.

---

## 9. The self-hosted backend: `hollow-blobd`

### 9.1 Shape

- **Rust, one binary, one container.** axum with `tower-http` file serving for range reads, `ed25519-dalek` for passes, `rusqlite` for the index, TLS through the existing certificate path when run beside the relay or behind a reverse proxy otherwise.
- **Layout:** `blobs/ab/cd/<id>` and `<id>.idx`, written to a temporary name and renamed into place. Plain files, so backups are `rsync`.
- **Config:** one `.env` block: `BLOBD_QUOTA_GB`, `BLOBD_AUTHORITY` (set by the admin flow over `/admin/config`), `BLOBD_PUBLIC_URL`, `BLOBD_DATA`.
- **Same limits as the Worker** minus the Cloudflare counters: quota, eviction, per-pass limits, replay window. No daily request cap by default; `BLOBD_READS_PER_MINUTE_PER_IP` optional.
- **Backends:** `fs` (default) and `s3` (Garage, versitygw, any S3), behind one trait, so a group pooling machines can run Garage and point one blobd at it.

### 9.2 Next to a self-hosted relay

An optional compose profile, `COMPOSE_PROFILES=storage` (the way `turn` enables coturn), with the certificate the relay already obtains and a `storage.` path or port on the same host. `relay-uws/SELF_HOSTING.md` gains a "Storage node" section. The relay binary itself does not change and never touches blobs.

### 9.3 On a NAS

The same image on Synology, TrueNAS or Unraid, pointed at a dataset. The guide recommends, in order: IPv6 or a port forward with DuckDNS and Let's Encrypt; Tailscale Funnel when no port can be opened; Cloudflare Tunnel only with the warning from 2.2. It states plainly that the member's home upload speed is every downloader's speed from that node, which is why a server wants more than one node and why owners can keep extra copies.

---

## 10. Personal nodes

The same protocol with `scope = personal`. One node per identity (a Cloudflare node or blobd), passes issued by the master key to the identity's own devices.

- **Outgoing media:** when a personal node is configured, every file you send is also placed there (on the Hollow-operated paid backend, DM files only, decision 34). For DMs this is the difference: the header reaches an offline friend through the relay, and they fetch the file from your node when they come online, with no need for you to be online. The inline-image and metadata-only offline paths (`file_handler.rs:1381`) become the fallback.
- **Multi-device history:** a newly linked device fetches old attachments from your node instead of waiting for a sibling to be online.
- **After losing every device (Vitalik, Dec 22):** a device restored from the recovery phrase holds no blob refs, so its own large posts could not be opened though the node still held them. The friend a post went to hands its ref back with the conversation, to the author's counted devices only (R-SN-27); the author's app takes it as a claim that only the bytes prove, and only from its own node (R-SN-34). A device of ours that lacks a ref asks for it in its next DM sync (R-SN-35). The restored device does not know the node yet, so the person connects it in Settings as before: the address, the fingerprint compare, no setup token and no `release-owner`. The node learns this device from the phrase statements shown to it on that press (R-SN-33). Choosing which friends may use the node is not restored.
- **Large files:** a blob-backed send goes past the 34 MB direct limit up to the personal node's size limit (500 MB by default, set by its owner, never below 34 MB, no upper bound; section 6.5). A file that fits no node is not sent.
- **Channels:** personal nodes also serve your channel posts, as an extra holder alongside the server pool; readers learn it from the `nodes` hint. Never on the paid backend (decision 34).
- **Privacy:** friends who fetch from your node reveal their IP to your node's provider, the same trade as a server node, under the same per-conversation choice.

---

## 11. Privacy

What each party learns:

| Party | Learns | Does not learn |
|---|---|---|
| Hollow, the relay | Nothing new: the `blob` field rides inside MLS or Olm, and clients reach nodes directly. | Endpoints, blob ids, sizes, whether a server uses nodes at all. |
| The node operator (a member) | Blob ids, padded sizes (a Padme size class, at most 12% over the real size), chunk counts, upload and fetch times, fetching IPs, pass device keys (pseudonymous) and the scope hash. | Content, keys, exact sizes, names, which server, which messages. |
| The operator's provider (Cloudflare, a VPS host) | The operator's billing identity, padded blob sizes and ids, fetching IPs and times. | Content, keys, exact sizes, anything about the server. |
| Other members | The node registry: endpoints and operators' member ids. | Nothing about other members' reads. |

Consequences and rules:

- **Allowed by default, asked once per conversation.** The first time a DM or server would read from or write to a node, a dialog explains it before the connection is made: "This server keeps its files on storage run by its members. When you download or upload, the company hosting that storage sees your IP address. Nobody can see the files themselves." Choices: "Allow" (default) and "Don't use storage nodes here". The answer is remembered per conversation and changeable in that conversation's settings. Off means the client never contacts a node for that conversation; files then come from peers, the vault or Share, and the cards say so.
- **A global default in Settings > Privacy** ("Ask" by default, "Always allow", "Never") for people who want to decide once. All dialog copy goes through the Sepia pass.
- **Blob ids never reach anyone outside members:** they live only in encrypted headers, never in CRDT state, push payloads, logs or crash reports (a CI source scan like the existing guards forbids logging a blob id or endpoint URL in Rust `hollow_log!` lines).
- **Cloudflare sees a link it would not otherwise have:** this IP downloaded from this volunteer's account at this time, across every volunteer account it hosts. Cloudflare already sees much of the internet's traffic, so the added exposure is modest for most people; it is still why the dialog exists and self-hosted nodes are first-class.
- **VPN use is the user's business**, as with link previews.

---

## 12. Threat model

| Actor | Can | Cannot | Mitigation |
|---|---|---|---|
| Outsider with no pass | Spend a Cloudflare node's daily requests (downloads fail until midnight UTC); read a blob whose id leaked (ciphertext) | Write, delete, bill, decrypt | Free-plan ceiling, fail closed; ids never leave encrypted headers; replicas on other nodes |
| Member with a valid pass | Fill a node with junk and evict old media, up to 1 GiB a day per node; spend writes for the day | Delete others' blobs, bill, read anything they could not already | Per-pass limits, revocation, extra copies, readers repair |
| Removed member | The above until revocation lands or the pass expires (30 days) | Get a new pass | Admin devices push revocations on removal |
| Malicious operator | Delete or withhold everything on their node, accept uploads and discard them, log IPs and times, serve wrong bytes, link a blob to a post by its size class and upload time | Read content, forge a valid chunk | Pool health checks every 30 minutes and the loud dashboard flag at lowest priority (6.7), owner removal, extra copies if the owner sets them, per-chunk verification, readers repair, the per-conversation choice |
| Malicious author | Pin a blob that holds another file than the one the post's file id names, so node readers and peer readers would see two files | Make the pinned blob open to two files (the key commitment), make it complete as the file id's file | Completion only through the file id's hash, member bytes kept only if they re-seal to the pin, the BlobRef stripped everywhere on a mismatch (4.2). Residual: a range read shows the node's bytes before the full read completes; playback is provisional until it does, and the full read starts at first play |
| Operator's provider | See identity of the operator, fetch metadata; suspend the account | Read content | Self-hosted alternative, extra copies, peers and vault in the ladder |
| Relay operator | Nothing new | See node traffic | Clients go direct |
| Network censor | Block workers.dev or throttle Cloudflare | Block peers and the vault path | Ladder falls back; self-hosted nodes on other networks |

---

## 13. Phasing

**Order (Vitalik, 2026-12-22 to 12-26; it replaces the order of the table):**

1. **Phase 1, in 0.16.** The personal box for direct messages and Saved messages, with offers to friends. Only the self-hosted `hollow-blobd`; no Cloudflare or Hollow-operated backend. Channel posts are not placed on a box yet, and the container image, the compose profile and the NAS guide move to the next step. The media budget (section 20) ships with it.
2. **Server boxes, planned for 0.17.** Files first (phase 2, starting with one box per server), then the server's messages (phase 2b). Staff removal of other people's posts, planned for 0.17 too, comes before the part that erases on boxes (decision 19).
3. **Personal backup** (phase 1b), after the first version of server boxes. That version holds personal data only: identity, profile, friends, direct messages, settings and the list of servers, without server messages, photos or files. The paid service follows it.
4. **Later:** the Cloudflare backend (phase 3). DM history on the node (phase 1c) and phase 4 have no place in the order yet.

| Phase | Scope | Ships alone |
|---|---|---|
| 1 | Blob format, `BlobRef`, v4 signing, client chunked uploader and range fetcher with verification, the video loopback reading blobs by range, `hollow-blobd` with fs backend, passes for personal scope, the personal node end to end on desktop and mobile (DM offline delivery, sibling history, large files) | Yes. Smallest trust surface: one person, their own node. |
| 1b | Personal backup on the personal node (section 18): write-only phrase-wrapped blobs, pseudonymous writer set, allowlist-built paid database, snapshot plus journals with tombstones, signed head slot with history, restore with phrase admission through the existing import path, erase orders and the duress token | Yes, on top of 1. |
| 1c | DM history on the personal node (section 19): conversation stores per friend with device-proofed items, per-friend grants under a store admin key, node mode per target device with a persisted outbox and per-item nudges, relay fallback, own siblings catching up from the node | Yes, on top of 1. |
| 2 | Server pool: registry with sync and join bootstrap, server passes and reissue, placement with rendezvous hashing, the ladder change, card states, readers repair, the public storage dashboard (nodes, operators, capacity at the copy setting, health, priority, cost, add, remove), pool health checks on the 30-minute timer with shared reports, capacity-weighted priority, extra copies, file size and type policy, retreat with hand-off, the per-conversation dialog and global default, compose profile and NAS guide | Yes. Self-hosted pools work. |
| 2b | Server history on nodes (section 17): the history key and its rotation, send-time uploads of every item with batch reads, the node as a catch-up source in the sync ladder, deletion handling, one node serving several servers with per-server allocations and the operator's rules, the opt-in operator name and member leaderboard, the live bandwidth panel | Yes, on top of 2. |
| 3 | Cloudflare backend: the Worker and Durable Object, billing guards, one-click setup and update, paid-plan detection, endpoint moves | Yes. |
| 4 | Vault integration: skip vault uploads when a pool has enough nodes; measure what the vault still does; decide whether to keep it as the zero-setup tier or retire it. `s3` backend for blobd (Garage). | Each item alone. |

Mobile parity within each phase (`feedback_mobile_parity_always`), except setup of a self-hosted node, which is a desktop and server task.

---

## 14. Verification

- **Harness (Rust):** an in-process blobd on a loopback port per test. Personal node: DM to an offline friend delivered from the node after the sender goes offline; a linked sibling fills history from the node. Server pool: an album placed on one node, the node evicts, a reader holding the files repairs; a black-hole node that discards uploads is flagged and dropped from placement; a retreating node hands its blobs to an accepting node and retires; a removed member's pass is refused after revocation; a tampered chunk fails verification and the next node is tried.
- **Worker (JavaScript):** unit tests under the Workers test pool (Miniflare) for pass verification, replay window, reservation races (concurrent puts against one Durable Object), eviction order, multipart abort and release, every budget counter at its limit, fail-closed behaviour. These live in `storage-worker/` and run in CI.
- **blobd:** property tests for the quota under concurrent reserves, range responses against RFC 7233 cases, eviction ties.
- **Fleet:** a two-instance journey with a local blobd (video posted, sender quits, receiver seeks through it), and the same with a real Cloudflare node on Vitalik's test account.
- **Health checks:** a harness blobd that deletes recent blobs is flagged after two checks and cleared after four clean ones; a full blobd evicting its oldest blobs is never flagged; a forged `/status` signature flags at once.
- **Billing check:** a scripted abuse run against a test Cloudflare node (request flood, write flood, junk fill), then the account's billable usage page read back showing zero.
- **Feature matrix:** rows for personal node, server pool, Cloudflare node, blobd, retreat and hand-off, the per-conversation dialog.

---

## 15. Decisions (Vitalik, 2026-09-17)

1. **Using nodes:** allowed by default, with a dialog before the first connection in each DM or server offering to turn nodes off there (section 11).
2. **Extra copies:** 0 to 5, default 0 for full capacity; the Storage page shows the capacity cost (6.2).
3. **Cloudflare quota:** 9.5 GB default; "are you sure" between 9.5 and 10 GB; a cost estimate above 10 GB (7.2).
4. **Adding a node:** any member, no approval, like a boost; a public dashboard keeps it honest, with pool health checks against deleting or black-hole nodes (6.1, 6.7).
5. **Signing:** extended. v4 binds the blob through a digest of all optional fields, ending per-field versions (4.2).
6. **Share:** (Share was removed in 0.14.4.) Nodes carry files up to a size limit; a file that fits no node is not sent (6.5). The limit itself was revised by decision 32.
7. **File types:** all kinds, with owner and admin block lists (6.5).
8. **The token** stays on the volunteer's device for updates and retreat, revocable; the pool never sees it. Retreat hands files to accepting nodes (6.6, 8.2).

Still open, to settle during the build:

- **Rate limiting binding on the Free plan.** Cloudflare's per-key request counter for Workers is not documented for the Free plan. Not needed (the Durable Object counts per pass); the first real deploy on Vitalik's account shows whether it deploys, and if it does it becomes a cheap first filter for writes.

Decided in the follow-up the same day:

9. **Pool health** runs on the existing 30-minute timer by one elected checker per server, telling eviction from deletion by each node's oldest retained upload, and flags deleting nodes loudly at the top of the dashboard at the lowest priority until they are clean again (6.7).
10. **Priority** is proportional to donated space, times health, times free-tier headroom for nodes that stay free (6.2).
11. **Costs** use the documented R2 prices (no price API), counted per node and for the pool on the dashboard, storage and both operation classes (7.4).
12. **New nodes** take half weight for 24 hours; two failed checks flag, four clean checks clear (6.2, 6.7).

## 16. File touch list

**New**
- `storage-worker/` (Worker source, Durable Object, tests, build script), `assets/storage_worker/worker.js` (built, versioned).
- `rust/hollow_blobd/` (the service), `relay-uws/docker-compose.yml` profile `storage`, `relay-uws/SELF_HOSTING.md` section, a NAS guide in the help center.
- `rust/hollow_core/src/node/storage_nodes.rs` (registry, passes, placement, repair), `rust/hollow_core/src/node/blob.rs` (format, chunk crypto, index, verification), `rust/hollow_core/src/node/hbp_client.rs` (HTTP client, range fetch, uploads, multipart), `rust/hollow_core/src/node/cloudflare_setup.rs` (API calls for setup, update, removal), `rust/hollow_core/src/api/storage_nodes.rs` (FFI).
- `lib/src/ui/settings/storage_nodes_page.dart`, `lib/src/ui/dialogs/donate_storage_flow.dart`, mobile twins.

**Changed**
- `node/types.rs`: `BlobRef` (boxed) on `FileHeaderPayload`, `SyncFileMetaItem`, public file metadata; new envelopes `StoragePassRequest`, `StoragePassGrant`, `StorageRegistryAnnounce`, `StorageRegistryRequest`, `StorageRegistryResponse`.
- `node/file_handler.rs`: blob upload after send, skip vault-only when the pool is healthy, header carries `blob`.
- `node/file_asks.rs`: nodes as a source ahead of peers when enabled; unavailability states.
- `node/at_rest.rs` and the video loopback (`atRestMediaUrl`): range reads backed by blob chunks.
- `storage/messages.rs`: `files.blob_json`, a `storage_nodes` table, a `storage_passes` table.
- `lib/src/ui/chat/file_card_status.dart`: the two node captions.
- `lib/src/core/providers/file_transfer_provider.dart`: background placement instead of the vault upload when the pool is healthy.
- Settings > Privacy: the global node default; per-conversation settings: the node choice; the first-connection dialog.
- `node/crypto_handler.rs`: `hollow-msg4` with the extras digest; `SignedExtras` gains `blob_pin` and `ext` (built in 0.15 by W1, receive side; see 4.2).
- Server settings: extra copies (0 to 5), blocked file types. Node settings (operator): file size limit (34 MB minimum, 500 MB default, no maximum).
- Wiki `security_write_gates.md`: rows for registry ingest, pass grants, blob ingest.
- `WHITEPAPER.md`: a storage nodes section (format, passes, what nodes learn).
- `HOLLOW_PLAN.md`: rewrite the volunteer storage pool bullet to point here.

---

## 17. Server history on nodes (Vitalik, 2026-11-18, issue #136)

Issue #136 asked for a self-hosted box that holds and serves a whole server's data. The answer is the storage node: **members host their own server's files and history.** Hollow still hosts nothing. Paid storage (Hollow Heart) stays personal backup only, as `reports/planned/business/SUBSCRIPTION_ECONOMICS_2026_11.md` decides, and is never spent on a server.

### 17.1 Decisions

13. **Nodes are the availability answer for servers.** A server with a healthy pool serves its files and its history while every member is offline. The vault and the relay rings stay for servers without nodes and for short-term offline delivery.
14. **Server nodes hold message history**, not only file bytes (this reverses the section 3 non-goal for server scope). History is sealed under a history key (17.3), so a node still sees only ciphertext.
15. **A node is never an MLS member and never admits anyone.** A join still waits for a member to come online (join lock answer, MLS Welcome) exactly as today. What the node fixes is everything after admission: a member admitted while the others are away, or one coming back, catches up from the node with nobody else online.
16. **One node, several servers.** The operator links a node to their identity and gives each server its own allocation, plus their own rules for how it is used (accepted kinds, size limits, per-member fairness). This replaces the single scope per node in sections 5 and 8.
17. *(Replaced 2026-12-25, with decision 22: the name of a box's owner is always shown, because a member who allows a box says yes to that person. Apps use friends' boxes at once and anyone else's only after that yes, with a switch to allow every box in a server. This also replaces the question per conversation of section 11 for servers.)* **The operator's name is opt-in.** Without it the dashboard still shows every node's numbers (capacity, used, health, bandwidth, uptime) with no name and no peer id. A contributor leaderboard exists only inside the server, for its members, and lists only operators who opted in. The display hides the operator; the registry write itself still has to come from a member, so "anonymous" means hidden from other members' view, not hidden from their clients. See 17.6 item 2.
18. **Live bandwidth panel** on the dashboard, like the relay's. When the node runs on the same box as a relay, it reads the relay's counters instead of measuring twice.
19. **Deleted content stays on the node by default and belongs to the box owner.** A deletion (by the author, or a moderator removing a banned member's media) marks the rows and files as deleted on the node, as members mark them; it does not erase them. The dashboard's usage bar shows deleted content as its own segment, so everyone sees what it takes. Only the node's operator decides to purge deleted content, because it is their storage. In the node's rules they may delegate that right to server roles (Owner, Admins, Moderators), the same way relay operators set their rules. A purge removes the bytes from that node only; members' local copies are untouched.
    **Changed 2026-12-25 for staff removals:** when staff removes someone else's post, its file is erased on every node as well as on every member's device, and the operator has no say in it. The text stays in the Archive as evidence, next to a signed record of who removed it and why. If the post is put back later, the file stays gone. A node that was off hears of the removal from the first member's app that uses it. What an author deletes keeps the rule above: the node keeps the bytes and serves them to nobody, they go first when it needs space, and the operator may purge them. Personal nodes differ since phase 1: a post its author deletes for everyone is deleted from their own node too.

### 17.2 What members keep today (read from the code 2026-11-18, channels; not yet proven by a test)

- **Deleted posts:** every member keeps the text and the file as evidence, next to the signed deletion proof. Chat hides them; the Archive shows them with "Deleted at". The member channel sync page carries deleted rows with their text to current members who may see the channel (HOL-SEC-194), so a new member receives them too, and `FileRequest` still serves a deleted post's file to members (non-members get silence).
- **Edits:** earlier versions (`message_edits`) exist only on members who were present for the edit. Sync gives a newcomer only the current text and `edited_at` (`sync_handler.rs`, `upsert_synced_channel_message`), so their Archive shows no earlier versions.
- To verify before 2b starts: the same for DMs, and a harness test pinning both behaviours, since history on nodes will copy whichever is chosen.

### 17.3 The history key

- A per-server history key, and one per restricted channel (matching the per-channel MLS subgroups), that only members hold. Nobody outside the server, and no member who may not see a restricted channel, can read an item.
- Handed over at admission by the admitting member, along with every earlier history key covering what the joiner may read.
- Rotated on kick, ban, device removal, restriction change and invite reset, the same moments that move the join lock. A removed member keeps what they already had, as with members' local copies today, but cannot open anything written after the rotation.
- Keys travel only inside MLS or Olm, never in CRDT state, push payloads or logs, and are wiped like other key material.

### 17.4 Settled in the follow-up (2026-11-18)

20. **Edits replace.** The node keeps only the latest version of an edited message, which matches what sync gives a newcomer.
21. **The node behaves like an always-on member for availability.** A member's local clear, or a member deleting old media on their own device, never touches the node.
22. **No operator names**, except on the in-server leaderboard for operators who opt in (decision 17). Nothing beyond display hiding for the first build.
23. **Catch-up reads the node first**, because it is always on; an online member's normal sync then fills any gap.
24. **Members only.** No public channels and no guests on node history.
25. **Eviction order when full:** deleted files first, then the oldest files. History goes last, since text is small and history is why the node exists.
26. **An operator who stops being a member** (kicked, banned, left): their node leaves the registry at once and the history key rotates. They keep only what they already had. Their files are rebuilt onto the other nodes from members who hold them, because the normal hand-off (6.6) assumes a cooperating operator.
27. **Retention:** keep everything by default; the operator's rules may set "keep history for N days", and the dashboard shows that limit.

28. **The author uploads at send time.** Every author's client uploads what it sends to the node at that moment, sealed under the history key, and retries later if the node was unreachable. The node never collects anything itself and holds no key; it acts as a member that is always online without being one. Any member who was offline fetches and decrypts on their own device. No elected uploader.
29. **No compression and no compaction.** Encrypted data does not compress, text is tiny next to media, and media is already compressed, so it would buy almost nothing. Storage is managed by deletion purges, eviction and per-server allocations instead.
30. **Fair uploads.** Uploads are fair-queued per member (per pass, not only per IP, since members can share a home router), so one member's flood cannot starve the others. Text is never capped; files fall under the fair share and the operator's quota.
31. **Seeding.** When a node is added, its operator's client uploads the history it already holds, so the node starts with the server's past.
32. **File size limit belongs to the node's operator:** 500 MB by default, never below the 34 MB direct-send limit, and no upper bound, so a big self-hosted box may allow files of many gigabytes or no limit at all. It replaces the 100 to 500 MB server setting of decision 6. A file that fits no node's limit is not sent (Share was removed in 0.14.4).

### 17.5 Also settled (Vitalik, 2026-11-18)

- **Batch reads instead of blocks.** With one item per message, a returning member could need thousands of requests. The node keeps small items in its own index database (`hollow-blobd`'s SQLite) and answers "everything for this server after cursor X" in one response, paged. Files stay separate blobs with range reads. The Cloudflare backend's equivalent is settled in phase 3.
- **The stream carries everything a member online would have received**, not only posts: edits, deletions, reactions and server state changes (CRDT ops). Otherwise a returning member gets the messages but misses, for example, a new channel or a role change. Every item is judged on arrival exactly as live or sync traffic is (signatures, `ingest_remote`, `change_may_touch_row`).
- **Who may change an item on the node.** The node cannot read roles, so a pass carries a role tier signed by the server's authority keys. The pass that uploaded an item may replace it (an edit) or mark it deleted; a Moderator-tier pass or above may mark anyone's item deleted; purging deleted content follows the operator's rules (decision 19), which name the tiers allowed. Restricted-channel items carry an opaque channel tag so members who cannot see that channel skip them without downloading.

### 17.6 Open

1. **DM check.** Confirm 17.2 for DMs and pin both behaviours with a harness test before 2b starts.
2. **Operator anonymity beyond display** (a registry record members cannot link to a member), only if display hiding proves not to be enough.

---

## 18. Personal backup on the personal node (phase 1b; Vitalik, 2026-11-19)

The personal node also holds the owner's **personal backup**: everything needed to bring an identity back on a new device after every device is lost, kept current in the background. It is the free, self-hosted form of the planned paid backup (`reports/planned/business/SUBSCRIPTION_ECONOMICS_2026_11.md`, "The backup design"): the same client code later talks to the Hollow-operated backend, which speaks HBP too.

Status: design, revised after a hostile review (2026-11-19, review kept in the session B notes: the first draft let the paid backend link an account to an identity, let server content in through a denylisted database copy, let a stolen device author the restored state, and erased on the wrong orders). Not built. Its only peer-wire addition is one Carried message between own devices (18.4), added with phase 1b; nothing here rides the 0.15 clean break.

### 18.1 Decisions

33. **The personal node holds a personal backup**, not only outgoing files (this reverses the file-only line in section 3).
34. **What goes in depends on whose storage it is.** On the owner's own node (self-hosted `hollow-blobd`, or later the owner's own Cloudflare node) the backup may hold everything the device holds, server history and server media included: it is the owner's storage, not Hollow's. On the **Hollow-operated paid backend**, the backup holds personal data only: identity state, profile, friends, blocks, settings, the LIST of servers the identity is in, DM history and DM media, and the owner's own outgoing DM media. **Never server history, server media or any other server content**, so Hollow never hosts community content (the legal reason in the economics report). DMs are private and one-to-one, so they are personal data. The same rule holds for phase 1 placement: on the paid backend only DM files are placed, never channel posts (section 10).
35. **The recovery phrase is never stored or exported**, by the backup or anything else (CLAUDE.md, HOL-SEC-076). The backup is opened only with the phrase.

### 18.2 Content classes

Every record in a backup carries one class. The class decides what a backend may hold; the backend cannot check, since it sees only ciphertext, so the client enforces it (a modified client could upload anything as ciphertext, as with every posting rule).

| Class | What | Own node | Paid backend |
|---|---|---|---|
| `roster` | the held roster statements (each verifies alone) | yes | yes |
| `profile` | own profile fields and asset blobs (avatar, banner, frames) | yes | yes |
| `social` | friends and their profiles, pending requests, blocks, verified flags, nicknames | yes | yes |
| `settings` | the listed non-security settings (18.6 item 5) | yes | yes |
| `server_list` | the servers the identity is in: server id, name, owner pin, and the invite `key=` only if a rejoin cannot work without it. No icon, no CRDT, no door or MLS material | yes | yes |
| `dm` | DM rows, edits, reactions, deletions, file cards, and DM files' bytes | yes | yes |
| `server_content` | channel rows, server CRDT state, server file cards and bytes, server emotes, stickers and co-member profiles | yes | **never** |

There is no `identity` class: the master key comes from the phrase at restore (18.6), never from a backup.

### 18.3 Format

- **The paid-backend database is BUILT, never filtered.** A new empty database with the current schema is filled by `INSERT ... SELECT` from an allowlist of (table, row predicate) pairs: DM context only for every mixed table (`files`, `message_edits`, `message_reactions`, `message_deletions`, `reaction_removals`, `call_records`), own and friends' profiles only, `app_settings` by key-prefix allowlist. No FTS table rides (rebuilt at restore); no `file_keys` row rides (restored bytes are re-written through `at_rest` under fresh keys); vault shards never ride. A ratchet test enumerates `sqlite_master` and fails on any table without a class, so a table a later migration adds stays out until someone classifies it. The own-node backup uses the existing scrubbed snapshot (`.hollow` pipeline: no phrase, Olm or MLS state, HOL-SEC-076) with the master key file removed.
- **Base:** one full database as above, streamed into 1 MiB section-4 chunks (never built whole in memory), written when the backup is turned on and again when the journals outgrow half the base or every 30 days. **One device per identity writes bases**: by default the computer holding the oldest history, changeable in Settings. Other devices write journals of their own records only, so a phone with three months of history never replaces a desktop's five years.
- **Journals:** changed records as small sealed blobs (batched, at most one upload a minute while the app is open, a cap per manifest after which the base is rewritten). Journals carry tombstones for every removal kind: row deleted, conversation cleared with its floor, friend removed with its `at`, block and unblock, profile asset dropped. Cleared history never returns by restore (wiki §55, §65).
- **Media:** DM file bytes and own outgoing DM media already placed by phase 1 are referenced by blob id, never uploaded twice; on the paid backend only DM-context blobs are referenced.
- **Manifest:** binds format version, slot, scope mode (`own` | `paid`), seq, the previous manifest's id (a hash chain), the writer device's signed date, the base blob id and size, the ordered journal ids, sizes and seqs, the media references, and the writer's device signature with the roster subset that counted that device (all inside the sealed part). Its index (blob ids, sizes, seqs) is readable by devices so they can append.
- **Head slot:** the only mutable object on a node, `GET`/`PUT /h/<slot>`. The head is `{slot, seq, manifest_id, writer_sig}` (at most 256 bytes). A `PUT` signs (slot, old seq, new seq, old manifest id, new manifest id, time, nonce) with a writer key (18.5), inside section 5.2's 5-minute window and nonce cache, and is a compare and swap on (seq, manifest id). The node keeps every head of the last 30 days and at least the last 64 (head history) and never deletes a blob a kept head references. Every device keeps the highest seq it has seen and refuses a lower head (a node rollback shows as an error while any device survives). On the paid backend, OVH's pre-signed PUTs give no compare and swap, so the access service serializes head writes.
- **Eviction:** blobs referenced by any kept head are pinned; section 7.1 eviction never takes them. The backup has its own reserved share of the quota, shown on the Storage page; a write that does not fit fails loudly on the writing device.
- **Slot:** `<slot>` = HKDF-SHA256 over the 64-byte seed, info `hollow-backup-slot1`: a secret locator, handed to own siblings only inside Carried (Olm), never in a roster, notice, push or log.

### 18.4 Keys: write-only for devices

- **Phrase wrap key:** an X25519 pair from the BIP-39 seed, HKDF-SHA256 over all 64 bytes (salt `hollow-backup`, info `hollow-backup-wrap1`), the way the recovery key is derived (`identity/recovery.rs`). The master key is `seed[0..32]`, so holding it (every device does) yields neither the wrap key nor the slot.
- **Every blob is sealed to the wrap PUBLIC key alone**, with a fresh ephemeral X25519 key per blob: HPKE (RFC 9180) base mode, or the `node/sealed_box.rs` construction (X25519, HKDF-SHA256 with salt = ephemeral pub || wrap pub, domain `hollow-backup-blob1`, AES-256-GCM, AAD = slot || epoch || blob role || manifest seq). The build picks one and pins it with a KAT.
- **Devices hold no key that opens the backup.** A device learns the wrap public key and the slot when the phrase is typed on it (creation check, recovery, phrase admission) or from a sibling that has them (the one new peer message: a Carried, `live_only` sibling hand-over, with its lane class and the clean-break check of its release). A stolen phone can add to the backup but cannot read it.
- **A device refuses to start a backup while it still holds a stored 0.11 phrase** (`recovery_mnemonic`, HOL-SEC-076): it asks for the phrase check first.
- **Residual, stated in the help text:** whoever holds the phrase reads the backup. The node counts head reads made with the account key, and devices show "Your backup was opened with the recovery phrase on <date>".

### 18.5 Who may write: a pseudonymous writer set

A node never sees a roster, a master id, a device id or a `DestroyIdentity`.
- **Account key:** an Ed25519 key from the seed (HKDF-SHA256 over all 64 bytes, salt `hollow-backup`, info `hollow-backup-account1`), used for nothing else. On the paid backend it roots the scope: the storage account a blind-signed credential creates. On blobd it is not used (amended 2026-11-21, decision D2): a blobd scope has one authority, the owner's roster, which the node holds from its owner's devices (S3 design). There the writers are the devices that roster counts, signing with their device keys, a removal revokes a writer at once, and the phrase takes the node back through the recovery key the node pinned at setup.
- **Writer keys (paid backend only; on blobd the roster's counted devices write):** each device makes a random backup writer key (not its device key). The account key signs it into the node's writer set when the phrase is typed on that device or on a sibling during the same phrase entry. The account key also removes writer keys; a Recovery (always typed with the phrase) replaces the writer set with the devices it keeps. A device removed without the phrase keeps its writer key until the next phrase entry; whatever it writes is refused at restore (18.6 item 2).
- **WHO wrote is judged by the restoring client**, not the node.
- Test: the plaintext of every request the client sends to a paid-mode node contains no master id, device id, recovery public key or wrap public key.

### 18.6 Restore

1. The user chooses "Restore from my storage node", types the phrase, and enters the node's address (own node; the paid backend's address is built in and its account found from the account key). The fresh install's first-run identity is marked as a throwaway like a link's (`mark_link_throwaway`), so an abandoned restore leaves nothing.
2. The device derives the slot, the wrap key and the recovery key, derives the recovery public key, fetches the identity's roster from the relay and merges the backup's. It lists the backup points in the head history with their signed date and the writing device's name, and offers only manifests whose writer that merged roster counts, newest first, so a person who knows when a device was stolen can pick an earlier point. Every blob is checked against its id and the manifest chain before anything lands; a declared size bounds every download.
3. **The identity comes from the phrase, never from the backup:** the restore writes `identity.key` from `seed[0..32]`.
4. **Admission is signed before the restart, never the seven-day path.** While the phrase is typed, the restore mints the new device key and signs a `PhraseAdmit` (`admit_by_phrase`) or a `Recovery`, passes the key as `land_snapshot`'s `device` argument and the statements through `write_bootstrap`, exactly as a link does. "Remove my old devices" (a Recovery keeping only this device) is offered ON by default, listing the devices the relay's roster counts. A Recovery carries the current base's `no_wait` setting. Test: the restored device is counted at its first start. The seven-day restored-backup path (`ensure_own`'s master-signed `Pending`) stays only for a `.hollow` restored without the phrase.
5. The snapshot lands through the EXISTING import path: stashed, landed at the next start before the node starts, through `land_snapshot` and `refuse_while_not_ready`, journals and tombstones applied to the STAGED database before landing, never in place. The stash is zeroed when dropped, as `drop_pending_link` does. Settings that decide security (relay domain, Always-relay calls, auto-download, lock and keychain choices, verification baselines, the age gate) are never taken from a backup; they start at defaults. Most settings live in Dart preferences, which the `.hollow` pipeline does not carry; the build lists which ride.
6. The restored device merges the relay's roster before any sibling fan-out, friend share or profile send. It lands unprotected and gets the protection offer (`PROTECTION_OFFER_DUE`); keychain protection is eligible because the full phrase was typed (OS data root on Windows and macOS only; a password elsewhere).
7. Servers come back as rejoin asks from `server_list`. A join still waits for a member online (join lock, MLS Welcome), as in section 17.1 decision 15. On an own node with `server_content`, history lands from the backup first and member sync fills the rest; on the paid backend, history comes from members and the server's node pool.

### 18.7 Destroy, duress and deletion

- **The node erases a scope only on** (a) an erase order signed by the account key, which the client issues for a phrase-signed or delegated `DestroyIdentity` with EMPTY targets after `judge_own_order` accepts it on the device, or (b) the duress erase token below. A targeted order (a remote wipe of one lost phone) never touches the backup. The node keeps the newest erase's stamp and refuses any order not newer than it.
- **Identity-scope duress and a phrase destroy erase the backup** (destroy everywhere means everywhere). Device-scope duress erases it only with the setting "Erase my storage node backup on a duress wipe" on.
- **The erase token:** with the setting on, a random 32-byte erase token and the node endpoint live INSIDE the duress slot (`identity.duress`); the node holds only SHA-256(token). The slot stays fixed size and the dummy slot carries random bytes in the same place, so a configured slot and a dummy still look identical (`PLAINTEXT_LEN` grows for both). `run_duress` reads it before `destroy_local` and sends `DELETE /h/<slot>` with the token after the wipe returns, bounded like the wipe's other signals and never awaited by it. Nothing logs it. Residual in the duress help text: if the node cannot be reached then, the sealed copy stays until an erase order.
- **Turning the backup off** deletes the head history, the manifests and the bases, and keeps media blobs phase 1 still references.
- Friend grants (economics report) never cover backup blobs.

### 18.8 Rows and tests

- `security_write_gates.md` rows: backup journal apply (a new write into the message store at restore), head-slot ingest. `audit/requirements.md`: "the paid backend holds no server content" (the allowlist builder, the test below), "a backup opens only with the phrase", and R-ID-01 and R-ID-05 updated with the restore and duress clauses, in the same change.
- Harness with an in-process `hollow-blobd`: back up, lose every device, restore from the phrase: identity, friends, DMs and the server list are back, the device is counted at first start, no Olm or MLS secret carried; a paid backup built from a database seeded with one row in every table for a server context carries no server id, channel id, server file id or server blob id anywhere in the uploaded plaintext, free pages included; the `sqlite_master` ratchet; a stolen (not yet removed) device's manifest is refused at restore once the relay's roster removes it, and an earlier point restores; a lower head is refused; two devices racing the head keep the newer manifest; tombstones keep cleared history out; a targeted destroy leaves the backup, an untargeted one erases it, a replayed older order is refused; device-scope duress with the setting on deletes the head, without it nothing leaves the device, and the configured and dummy duress slots are the same size; a tampered blob stops the restore with an honest error.

### 18.9 Open

- Whether the per-blob seal is HPKE or the `sealed_box.rs` construction (pinned by a KAT either way).
- The exact `settings` allowlist (18.6 item 5).

---

## 19. DM history on the personal node (phase 1c; Vitalik, 2026-11-19)

The personal node holds the owner's DM conversations, messages and files both, for the friends the owner picks, so two friends can talk while one of them is offline without Hollow's relay holding the messages. It is the self-hosted form of the paid backup's friend grants (economics report, "The backup design": owner-signed access, per-friend grant keys, nothing public); the same client code later talks to the paid backend. Section 17 does the same for servers; this section does it for DMs.

Status: design, revised after a hostile review (2026-11-19; the first draft had no device proof on node items, needed the phrase for every grant, let a removed device keep reading, decided node mode per conversation instead of per device, and could lose the end of a burst). Not built. Peer wire: new Carried messages between friends and between own devices, added with phase 1c (additive; an older client keeps using the relay). Its builder's design gets its own hostile review.

### 19.1 Decisions

36. **The personal node holds DM conversations for chosen friends**: every message, edit, deletion, reaction and file of a granted conversation, readable only by the two identities in it.
37. **Access is picked per friend, never automatic.** Turning the node on grants nobody; the owner picks friends, with "All friends" one tap away. A person with a thousand friends must not hand every one of them access to their storage by default.
38. **A working node replaces the relay's offline delivery, per conversation, for both sides.** While the node is connected, healthy and accepting, messages for a friend's (or our own) offline device that is ready for it (19.4) go to the node, and the relay carries only a content-free nudge. Never global: other DMs keep the relay. When the node fails, the message falls back to the relay as today.

### 19.2 The conversation store

- **Conversation key** `K_c`: a random 32-byte key per (node, conversation, epoch), made by the node's owner and handed to the friend inside Olm. Items are sealed under it (AES-256-GCM, AAD = conversation tag || epoch || author device || device seq). Key material is wiped like other keys, never in CRDT state, push payloads or logs, and scrubbed from `.hollow` snapshots (or carried only in the section 18 backup, below).
- **Conversation tag:** a random 32-byte id per epoch; the node indexes items by it and learns nothing about who talks.
- **Items:** an allowlist of DM kinds only: messages, edits, deletions, reactions, file headers (with the 0.16 `BlobRef`, so file bytes come from the same node), and missed-call records. Never `FriendAccept`, `FriendRemove`, roster messages, key requests, call signals, typing or presence: those ride the relay as today.
- **Device proof on every item.** A DM payload is signed by the master key, which every device holds, and today's receive paths take the author device from the transport (a sealed frame, the device that answered a sync). A node item has no transport, so each item also carries the author DEVICE's signature over (tag, epoch, author device, device seq, the payload's signed bytes). A removed device or a bare master key cannot write an item a reader accepts (R-ID-03, R-ID-04).
- **Sequence per author device**, inside the sealed part, so a reader sees a missing item at once and two devices of one author never collide.
- **One node per author:** an author writes to its own node when it has one serving the conversation, otherwise to the friend's node with an upload grant. Readers read every node serving the conversation and de-duplicate by message id.
- **Pinned from eviction:** section 7.1 never evicts DM items or blobs a live item references; DM stores have their own reserved share of the quota, shown per friend on the Storage page.
- **Reads need a signature:** item and blob reads for DM stores carry a grant or writer signature (unlike section 5.1's open blob reads), and `/status` does not report grant counts.
- **Own devices** read the same stores, so an offline or new sibling catches up on DMs from the node (section 10, "multi-device history").

### 19.3 Keys and grants

- **On blobd (amended 2026-11-21, decision D2):** grants, revocations and new epochs are signed by a device the node's roster counts, through the same authority as every other write; there is no store admin key. The admin key below exists only on a backend that must not see rosters.
- **Store admin key (paid backend only):** an Ed25519 key scoped to DM stores, registered on the node by the account key (section 18.5) during a phrase entry. Owner devices hold it and pass it to siblings in Carried; it signs grants, revocations and new epochs, so none of them needs the phrase. When the owner's roster removes a device, the remaining devices rotate the admin key on the node (the old one signs its successor, the removed device left out); the account key overrides at the next phrase entry, which is also how a lost admin key is recovered.
- **A grant per friend and epoch:** a random grant key pair that is neither person's Hollow identity. The admin key registers its public half with its scope (one conversation tag), caps (stored bytes, requests a day, download and upload bytes a month), and two switches: messages from the friend allowed, and file uploads from the friend (off by default). The private half and `K_c` go to the friend in a Carried `DmStoreGrant`; the friend's own devices share it through their sibling sync. The node learns that a scope has grants, never who holds them.
- **Uploads by a friend** count against the owner's quota within the grant's caps and stay scoped to the grant: revoking it freezes or removes only its items (economics report, "Backup-side enforcement").
- **Epochs record their devices.** Each epoch lists the devices of both sides it was handed to. A new epoch (new `K_c`, new tag, new grant key) starts on unfriending, blocking, removing the friend from the node's list, and any device removal on either side (`DeviceRemoved`, a Recovery). A writer whose roster no longer counts a device of the current epoch stops writing in that epoch at once and uses the relay for that conversation until the owner's devices start the next one; the friend keeps what it already fetched, as with any copy it received.

### 19.4 Node mode, per target device (decision 38)

- **A device is in node mode** for a sender when: its identity accepted the grant and allows storage nodes for this conversation (section 11's per-conversation choice, asked of the friend before its first fetch); THAT device acknowledged the current epoch (`DmStoreAck`); and the node's signed `/status` is fresh (at most 10 minutes) and accepting. Every other device of the conversation (an older client, a device that missed the grant or the epoch, a sibling that missed the hand-over) gets today's relay deposit.
- **The outbox:** the sender keeps every item for a node-mode device in a PERSISTED outbox (not the in-memory pending list) until that device acknowledges it. A phone suspended mid-upload resumes from the outbox.
- **One nudge per item:** a small Carried frame with the author device's seq and the message id, sent to `dm_room_code` (a carry with no room parks in memory and never reaches an offline device), in a durable `live_only()` class (stale live-only frames are dropped). The relay buffers it and pushes for it exactly as for a DM deposit today (`try_push_notify` after `buffer_offline_msg`), under the same debounce, hourly cap and per-sender mute. The push fetch handles the nudge (today it drops every Carried kind but `RosterSync`) and reads the node. Since a nudge names the seq, the reader sees a missing item, including the last of a burst.
- **Padding:** DM Carried frames are padded to size buckets, and a nudge lands in the smallest, the same bucket as a short DM, so the relay cannot tell node mode from a stream of short messages.
- **Fallback and repair:** if the upload does not succeed within 10 seconds, or the node turns unhealthy, the item goes to the relay as today and the device leaves node mode until the next good write. When a node-mode device comes online with items still unacknowledged, the sender delivers them directly; when a reader reports an item the node does not have, the sender redeposits it on the relay. The relay keeps holding a nudge, never content.

### 19.5 Receiving

- **One new ingest, `ingest_node_item`**, used by the app and the push fetch: open under `K_c`, check the device proof (the author device is counted by the held roster, not revoked, not a bare master, G1), check the conversation context (the item belongs to this pair), check the kind is on the allowlist, then the DM gates in their usual order: the message signature under the live rule (v2, v3 or v4), the block list before any store, roster reach (`hold_for_stale_roster`), de-duplication by message id with the `duplicate` flag, `file_header_refused` for headers, at-rest writes for bytes. Nothing a node serves is trusted for being on the node.
- **Withholding and reordering:** readers keep the highest seq seen per author device; a gap (from the stream or a nudge) asks the author's devices directly through `DmSyncRequest` and the gap digest when they are online, and through the outbox repair above. Deletions and edits are judged by their own stamps, so a node holding back a deletion or reordering changes delays them but cannot undo them (tests below).
- On reconnect a device reads its node-mode conversations from their nodes before the relay buffer replays, so the newest state lands first.

### 19.6 Privacy

- The node's operator and its host see the friend's network address and fetch times, and can link the friend's and the owner's addresses to one conversation tag. Section 11's per-conversation dialog says so before the friend's first fetch; "Don't use storage nodes here" keeps that conversation on the relay.
- On the paid backend, the time between a relay wake and the fetch that follows could tie a grant to an identity for someone who sees both; fetches after a wake wait a random 0 to 30 seconds, and the residual is stated in the privacy policy.
- Hollow's relay holds no DM content for node-mode devices, only nudges padded like short DMs (it still buffers live frames when presence is stale, as today). The node never learns names, master ids, device ids or which grant belongs to whom.
- When the owner's node is full or a cap is hit, the friend's side falls back quietly to the relay or to sync; the owner sees usage per friend.

### 19.7 Wire and rows

- New Carried messages (lane `Carried`, each with its `live_only()` class): `DmStoreGrant` (endpoint, node public key, tag, epoch, `K_c`, grant private key, caps, switches, the epoch's device list), `DmStoreRevoke`, `DmStoreChoice` (the friend's accept or decline), `DmStoreAck` (epoch and item acknowledgements), `DmNudge`, and the own-sibling hand-over of the admin key, writer keys and grants.
- HBP additions: the batched item read after a cursor, item writes signed by a writer or grant key, signed reads, grant registration, revocation and admin-key rotation.
- `security_write_gates.md` rows: node item ingest, grant ingest, choice ingest, admin-key hand-over, acknowledgement ingest. `audit/requirements.md` in the same change: R-ID-03, R-ID-04, R-ID-09, R-PU-01, R-PU-02, R-RS-01, plus "a DM conversation on a node opens only for its two identities", "a revoked friend or removed device cannot read the next epoch", "node mode never drops a message: unacknowledged items stay in the outbox and fall back to the relay".
- The section 18 backup keeps its own DM copy (stores are revocable and purgeable per grant) and carries the `K_c` history so a restored identity can still read its stores.

### 19.8 Tests

Harness with an in-process `hollow-blobd`: A grants B; A sends while B is offline, A goes offline, B comes online and reads the messages and the file from A's node with only nudges in the relay buffer; B replies into A's node with a grant allowing messages and A reads it on return; a friend A did not pick gets nothing; an item signed by the bare master or a removed device is refused; an item from another conversation or of a refused kind is refused; unfriend, block and a device removal on either side start a new epoch the old keys cannot open, and B's side stops writing at once; an older-client device of B gets relay deposits while B's other device is in node mode; a node that evicts or withholds an item, including the last of a burst, is caught by the nudge seq and repaired; a phone suspended mid-upload resumes from the persisted outbox; a held-back deletion still applies; a failed upload falls back to the relay; B choosing "no storage nodes" keeps the conversation on the relay; a blocked sender's items never reach the store; an own sibling fills its DM history from the node; a nudge and a short DM are the same size on the wire.

### 19.9 Open

- The padding buckets for DM Carried frames (19.4), measured against relay cost.
- Default caps per grant.

---

## 20. Media budget on each device (track S10; Vitalik, 2026-11-22)

A device keeps the server media it has, up to a limit its owner sets. Text history is not part of this: the "Message history" window (HISTORY_SYNC_PLAN section 4) stays its own setting, default All.

### 20.1 Decisions

39. **Limit per device, default by kind.** 25 GB on computers, 10 GB on phones, choices 2, 5, 10, 25, 50, 100 GB and No limit (Settings > Files & storage > Downloads, "Server media limit"). Never synced to siblings; a linked or restored copy starts at its own default. An older "Keep downloads up to" value below the default is kept, rounded up to the nearest choice; the old vault cache cap is gone.
40. **What counts.** Completed files in server channels that someone else posted, by their bytes on disk, plus vault reconstructions no message points at. Never DMs, Saved messages or our own posts from any of our devices (a device our roster ever named counts as ours, removed ones included), never old Keep & Seed copies or old Share downloads (only `files/{id}.{ext}` and `vault_cache/{content id}.{ext}` names count; decision 4, Dec 4), or files saved to a folder outside Hollow's data, never emotes, stickers, GIFs or profile media (they keep their own cap).
41. **What goes first.** The files this person has not opened for the longest time: a stamp is taken when the app shows, plays or saves a file, never when a peer asks for it; a file never opened counts from when it landed. A file opened in the last 10 minutes, held by a player or viewer, or being streamed, sent, downloaded or seeded is never taken. A pass brings use down to 90% of the limit, at most 64 files and 4 GiB at a time, off the event loop.
42. **Bytes only.** The message and its card stay. The card says "Removed from this device to save space", and only a tap downloads it again, through the ordinary file ask (peers today; the server's node pool once phase 2 places channel files). No sweep, push or guest view brings an evicted file back. The row keeps its blob ref, so phase 2 needs nothing from S10.
43. **One evictor.** The budget pass is the only thing that removes server media; the old mtime caps over files/ and vault_cache/ are deleted. Clear downloads and the per-conversation clears stay as they are and reset the evicted mark.
44. **Storage Manager.** Two lines under the usage bar: what server media uses against the limit, and what DMs and our own posts use (never removed automatically).

### 20.2 Interactions

- The history window and server retention delete rows below their bound; the budget removes only bytes of rows that stay, and a row pruned mid-pass is skipped.
- `retention_files` expiry beats eviction on the card.
- Node-backed DM files (phase 1) are DMs and are never counted.
- A holder that evicted a file answers `file_unavail gone` (behind the usual entitlement gate) and the asker moves to the next holder. The author never evicts their own post.

### 20.3 Residuals

- DMs and own posts never shrink by themselves; per-conversation Clear is the tool. The budget does not watch free disk space.
- A file every member but its author evicted depends on the author being online until phase 2 nodes hold channel files.
- Orphan bytes no row points at (an unlink a crash missed) and old Keep & Seed copies or Share downloads (any name but `{id}.{ext}`) are not counted; Storage Manager Clean up or Clear removes them.
