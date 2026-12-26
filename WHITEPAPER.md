# Hollow Protocol Whitepaper

**Version 0.15.3**\
**Author: Vitalii Rovinskyi**\
*This document was generated with the assistance of Claude (AI). All technical content reflects the author's architecture and design decisions. Some sections may not match the version number shown above until the next release.*

---

## Abstract

Hollow is a fully distributed, end-to-end encrypted communication platform. There are no central servers that store messages, files, or metadata. Members of a server collectively host it. The relay is a zero-knowledge signaling pipe that routes encrypted blobs between peers. It cannot read or alter them, and the ciphertext it holds for offline members lives only in its memory.

Hollow provides real-time text messaging, voice and video calls, screen sharing, file sharing, and distributed storage, all with end-to-end encryption. A single human identity can run on multiple devices (multi-device sync), and mobile clients receive push notifications without ever exposing message content to Apple or Google. The protocol is designed so that even a fully compromised relay operator learns only routing metadata: which device IDs are connected, which rooms they share, and when and how much they send (§12.7).

This document describes the Hollow protocol as implemented in the Beta release. It covers the cryptographic architecture, networking model, synchronization protocol, multi-device identity model, push-notification privacy design, and security properties. It describes the system at the protocol level rather than as an implementation guide, so that its security properties can be evaluated independently of the source code.

The client is a native application for Windows, macOS, Linux, Android, and iOS (a single Rust core shared across all platforms, with a Flutter UI). All cryptographic operations are identical across platforms.

---

## Table of Contents

1. [Introduction](#1-introduction)
2. [Identity](#2-identity)
3. [Multi-Device Identity and Synchronization](#3-multi-device-identity-and-synchronization)
4. [Direct Message Encryption (Olm / Double Ratchet)](#4-direct-message-encryption-olm--double-ratchet)
5. [Server Encryption (MLS)](#5-server-encryption-mls)
6. [Voice, Video, and Screen Share Encryption (SFrame)](#6-voice-video-and-screen-share-encryption-sframe)
7. [File Transfer Encryption](#7-file-transfer-encryption)
8. [Large Files](#8-large-files)
9. [Vault (Distributed Encrypted Storage)](#9-vault-distributed-encrypted-storage)
10. [CRDT Synchronization](#10-crdt-synchronization)
11. [Authorization and Permission Model](#11-authorization-and-permission-model)
12. [Relay Architecture](#12-relay-architecture)
13. [Push Notifications (Mobile)](#13-push-notifications-mobile)
14. [WebRTC Transport Layer](#14-webrtc-transport-layer)
15. [Message Signing and Verification](#15-message-signing-and-verification)
16. [The Rat Files (Cryptographic Evidence)](#16-the-rat-files-cryptographic-evidence)
17. [Gossip Overlay Network](#17-gossip-overlay-network)
18. [Censorship Resistance](#18-censorship-resistance)
19. [Twitch Community Verification](#19-twitch-community-verification-optional)
20. [Support Credentials for Purchased Art](#20-support-credentials-for-purchased-art)
21. [Verification and Correctness Assurance](#21-verification-and-correctness-assurance)
22. [Summary of Cryptographic Primitives](#22-summary-of-cryptographic-primitives)
23. [Threat Model](#23-threat-model)
24. [Limitations and Future Work](#24-limitations-and-future-work)

---

## 1. Introduction

### 1.1 Design Goals

- **Zero-knowledge relay:** the relay sees routing metadata (peer IDs, room membership, timing and size). It cannot read message contents, encryption keys, file data, or any application-layer semantics.
- **No accounts:** identity is a cryptographic keypair derived from a BIP-39 mnemonic. There is no email, phone number, or username registration.
- **Forward secrecy:** DM sessions use the Double Ratchet algorithm. Server sessions use MLS epoch rotation. Compromising a long-term key does not reveal past messages.
- **Decentralized state:** server metadata (channels, members, roles, settings) is synchronized via CRDTs with no authoritative source. Any online member can act as a sync peer.
- **Verifiable authorship:** every message carries an Ed25519 signature over a canonical payload. Recipients verify that the claimed sender authored the message. Exported messages are cryptographically unforgeable; screenshots are not.
- **Distributed storage:** server files are distributed across members using adaptive erasure coding. No single member's departure causes data loss.
- **Multi-device without accounts:** one identity can run on several devices, kept in sync, without any account server. The relay can tell which device IDs belong to one person (§3.1), but it reads nothing they send.
- **Metadata-minimizing push:** mobile push notifications carry only an opaque wake-up signal; message content is fetched over the existing E2EE channels and decrypted on-device, never exposed to Apple or Google.
- **Near-zero VPS bandwidth for media:** voice, video, screen sharing, and file transfers flow over peer-to-peer WebRTC connections; the relay carries signaling, plus an encrypted TURN fallback for the minority of NAT situations where no direct path exists (§6).

### 1.2 Architecture Overview

Hollow consists of three components:

1. **The client application:** a native binary (not Electron) that handles UI, state management, and all cryptographic operations. The backend is written in Rust, the UI in Flutter (Dart), connected via FFI. The same Rust core runs on Windows, macOS, Linux, Android, and iOS, so cryptographic behavior is identical across platforms. A single person can run the client on several devices at once (§3).

2. **The relay server:** a lightweight WebSocket router that forwards encrypted messages between room members. It is a dumb pipe with no knowledge of application semantics. The relay is open-source.

3. **The WebRTC mesh:** direct peer-to-peer connections between clients for heavy data transfer (files, voice, video, screen share). Established via signaling through the relay.

```
Client A ──WSS──► ┌─────────────────┐ ◄──WSS── Client B
                  │   WS Relay      │
                  │  (zero-knowledge│
                  │   message router)│
Client C ──WSS──► │                 │ ◄──WSS── Client D
                  └─────────────────┘
                         ▲
                     Signaling only
                         │
          Client A ◄── WebRTC P2P ──► Client B
                    (voice, video,
                     files, shards)
```

**Data flow for a server channel message:**
1. Message is signed with Ed25519 and wrapped in a `MessageEnvelope`.
2. Envelope is MLS-encrypted (one encrypt operation for the entire server group).
3. Encrypted ciphertext is sent via WebSocket to the relay.
4. Relay broadcasts to all room members (it cannot read the content).
5. Each member decrypts via MLS, verifies the Ed25519 signature, stores in the local encrypted database.

**Data flow for a DM:**
1. Message is signed and wrapped in a `MessageEnvelope`.
2. Envelope is Olm-encrypted (Double Ratchet, per-session keys).
3. Sent to the peer via the relay (direct message, not broadcast).
4. Peer decrypts via Olm, verifies the signature, stores locally.

---

## 2. Identity

### 2.1 Key Generation

Each Hollow identity is an **Ed25519 keypair** (256-bit secret, 256-bit public).

The keypair is derived from a **BIP-39 mnemonic** (24 words, 256 bits of entropy):

1. Generate 32 bytes of cryptographically secure randomness.
2. Encode as a BIP-39 mnemonic (24 words from the English wordlist).
3. Derive a 64-byte seed via PBKDF2-HMAC-SHA512 (2048 rounds, empty passphrase).
4. Use the first 32 bytes as the Ed25519 secret key.
5. Derive the public key from the secret key.

The mnemonic is shown to the user once at account creation, checked by asking for three of its words back, and never stored or transmitted. It is the sole identity recovery mechanism and, since 0.12, the final word on which devices belong to the identity (§3.2).

### 2.2 Peer ID

The peer ID is a **base58-encoded identity multihash** of the public key:

```
PeerId = Base58( [0x00, length, public_key_protobuf] )
```

Public key protobuf encoding: `[0x08, 0x01, 0x12, 0x20, <32-byte Ed25519 public key>]` (36 bytes).

Peer IDs are deterministic: the same mnemonic always produces the same peer ID. This format begins with `12D3KooW...` and is used as the universal identifier throughout the protocol.

### 2.3 Identity At-Rest Protection

The identity keypair is stored in a file (`identity.key`) encrypted with the **HKEYV1 format**:

```
[magic: 6 bytes "HKEYV1"][flags: 1 byte][salt: 16 bytes][nonce: 12 bytes][ciphertext: 84 bytes]
```

Total: 119 bytes. The ciphertext contains the AES-256-GCM encrypted keypair (68-byte protobuf) plus a 16-byte authentication tag.

**Three encryption modes.** On Windows and macOS, device protection (below) is the default for an identity stored in the operating system's own data directory; everywhere else, and for the password modes, protection is chosen in Settings > Security:

- **Password with launch lock** (flags = `0x01`): The user's password is processed through **Argon2id** (64 MiB of memory, 3 iterations, 1 lane, 32-byte output) with a random 16-byte salt to derive the AES-256-GCM key. Password is required on every application launch. A full-screen, non-dismissible unlock dialog blocks all interaction until unlocked.

- **Password with silent unlock** (flags = `0x03`): Same password-derived encryption as above, but the wrapping key is also cached in the OS credential store for silent unlock. The identity file is encrypted (protecting against file copying), but the app opens normally on the same device. A toggle in Settings ("Ask for password on launch") controls this behavior. If the OS credential store becomes unavailable, the app falls back to requesting the password.

- **Device protection only** (flags = `0x02`): A random 32-byte wrapping key is stored in the OS credential store: **Windows Credential Manager** (`CredWriteW`/`CredReadW`) as primary with a **DPAPI blob** (`identity.dpapi`) as fallback on Windows, the **data-protection Keychain** on macOS (below). On mobile, the equivalent silent-unlock layer is provided by the App Lock subsystem (§2.6), which gates a copy of the wrapping secret behind the OS secure enclave (Android Keystore / iOS Keychain) and biometric authentication. Silent unlock on the same machine. The identity file is useless if copied to another device.

**Per-profile slots and verified retrieval:** Because one machine can host multiple identity profiles (each with its own data directory), the credential store is keyed per profile: the slot name carries a digest of the profile's data-directory path, alongside a legacy machine-global slot from earlier releases that is now only ever read, never written (on Windows, a DPAPI-encrypted blob inside the profile's own data directory is a third, storage-failure fallback). Retrieval never trusts any single slot: unlock collects every stored candidate and accepts only one that actually decrypts the identity file at hand, then writes the verified key into the profile's own slot if it was missing there. Destroying a profile deletes the legacy slot only when the key it holds opens that profile's identity, so wiping one profile never costs another its key. This closes a lockout class where a second profile's key overwrote the first's in a shared slot and the unverified key was trusted, forcing the user into mnemonic recovery, which rotates the device key and discards its group memberships. The self-healing rewrite belongs to unlocking the profile the application is running as, and only to that. Where the application merely needs to ask whether a stored credential can open some *other* profile's identity file - to require proof of ownership before destroying it, for instance - the probe is strictly read-only: it reports whether a candidate decrypts and writes nothing back. Healing on a foreign file would reintroduce the very cross-profile overwrite the verified retrieval exists to prevent.

**Default protection and its safeguards:** Plaintext identity files (68 bytes, protobuf header `0x08 0x01`) are auto-detected, and no identity is ever encrypted silently. Because a credential store can be lost (an administrator password reset on Windows, a login keychain reset on macOS, an operating-system reinstall, a data directory moved to another machine), device protection is applied only where the recovery phrase is known to be held: a new identity is protected after the user has typed words of its phrase back during setup, and an identity created before this default receives a one-time offer that requires the full phrase, checked against the identity's master key and the recovery key its roster pins. It is never applied to a data directory chosen by override, to portable installations, or on Linux, where credential-store availability varies too widely. Switching is verified before it takes effect: the key is stored, read back through a fresh retrieval, and must open test envelopes before the identity files are replaced (each through a staged write and atomic rename, with a rollback on any failure).

**macOS: who may read the key.** Up to 0.13 the macOS key sat in the login keychain under a rule every signed Hollow build met, and those builds could load libraries from folders outside the app, so a library another program planted there, running as the same user, could reach the key. Since 0.14 the app has no load path that leaves its own bundle, and its signature no longer waives library validation. The key lives in the data-protection keychain, in an access group that only builds carrying our Developer ID profile can open. The first 0.14 start copies the old item there. macOS lets only the app that made a login keychain item delete it, so the old item can stay behind. That start also moves the identity onto a new key kept only in the protected keychain, and the key in the old item opens nothing any more. The copy of the identity files that a recovery-phrase restore keeps aside moves with it. When a password protects the identity and the keychain only caches its key, that key comes from the password, so only the password can change it. The first time the person types it, Hollow derives a new key under a fresh salt. On the first 0.14 start such a Mac asks for the password once to do it, and asks again on a later start if the person picks Not now. The start reads the login keychain without ever showing a keychain prompt. At every step a stored key still opens the files on disk, so a start cut short loses nothing. A profile not yet opened in 0.14 keeps its old key until its first 0.14 start. Before any keychain call the app checks itself. The list of code it ships is bound to its own signature, and every image it loaded from inside the bundle must match that list. A mismatch shows "Hollow is damaged" and exits before the interface starts. A library linked at launch still runs its start-up code before the check, but it never reaches the keychain or the person. On iOS every keychain item names the same group, so App Lock secrets and Secure Enclave keys survive a change of the developer team.

**When the key is missing:** if a protected identity's key cannot be retrieved, the application explains this and offers to try again, to restore from the recovery phrase, or to restore from a backup; nothing is deleted, so the same files open again if the key returns. A phrase restore is accepted only when the phrase opens this profile's message database, keeps the locked files aside (removed by any later wipe), and then offers protection again rather than applying it.

**Session wrapping key:** After `unlock_identity()`, the 32-byte wrapping key is held in a Rust `OnceLock<Mutex<Option<[u8; 32]>>>` for the session lifetime. All identity operations use this in-memory key. Calling `lock_identity()` zeroes and clears the key, re-requiring authentication.

**Recovery:** The 24-word BIP-39 mnemonic bypasses identity encryption entirely: it deterministically regenerates the keypair from scratch, removing any existing HKEYV1 encryption.

**Duress code.** A password-protected identity that prompts at launch may carry a second secret, typed at the same prompt, that never unlocks and always destroys. It lives in a sibling slot with the same HKEYV1 layout and its own salt; the slot exists whenever password protection does, holding random bytes under a random key when no duress code is set, and its plaintext has a fixed size, so neither the disk nor the timing of an unlock attempt reveals whether a code is configured. Every typed secret is processed against both slots before any decision is made. The duress code must differ from the password, and a password change that would collide with it is refused. The person typing it sees no error and no confirmation: the data is destroyed and the application returns to its first-launch screen.

**Destruction.** One local routine erases an installation in a fixed order: a resume marker, then the identity key files and the OS keystore slot, then the database that holds every per-file key (§2.4), then the content directories and the call and screen recordings this profile made, which live outside the data folder (each profile keeps a list of its own, so recordings from other profiles in the same folder stay). On a desktop with several profiles a wipe touches only its own: the profile list forgets it, and Hollow restarts into another profile or first-time setup. It never waits on the network; an unreachable device still erases itself, and the marker finishes anything the platform refused to unlink at the next launch. Every key file is overwritten before it is unlinked, and one another program holds keeps the wipe open until a later pass takes it; data kept aside by a repair or a relink is erased with the identity. Three scopes build on it. The device alone. The device plus its own removal: it signs a removal of itself into the person's roster (§3.2), so the person's other devices and friends stop routing to it, and a removal stays final within the roster's base even against a modified client that still holds the shared master key. And the whole identity: a destruction order (master, issue time, optional target devices, friend flag) signed with the recovery key, which only the recovery phrase produces, reaches online devices over the sibling lanes and offline devices through the relay, which parks the opaque signed order under each target device id and hands it over as the first frame after that device next authenticates, with no retention limit. The relay is a courier only: it cannot read, forge or retarget an order, and a receiving device verifies the recovery-key signature itself against the key it pinned for the identity, refuses an order issued before it was linked (so a device linked after a destruction is never wiped by a replay) or older than one it has already applied, and acknowledges both a completed wipe and a permanent rejection so the relay stops re-sending. An identity from before 0.12 gets its recovery key at the first 0.12 start of any device that kept the phrase 0.11 stored (§3.2); one with no such device has no recovery key until the phrase is typed, and keeps the earlier master-signed order until then. Friends may be told: the conversation is marked destroyed, the contact's verified status is dropped, and a later roster from the same master (the phrase recreating the identity, which nothing can prevent) raises a warning that the identity has come back and must be verified again. A duress code entered at a cold launch destroys the local device only, because with the wrong password nothing can be signed. A duress code set from a running node can destroy every device instead: the phrase, typed once when the code is set, signs a permission for that one device to issue the order, and the duress slot keeps the permission, never the phrase or the recovery key. Removing the device voids it.

### 2.4 Local Storage Encryption

All local data is stored in **SQLCipher** (AES-256-CBC encrypted SQLite). The database encryption key is derived from the first 32 bytes of the **master** keypair's protobuf encoding, hex-encoded as a passphrase. The database is inaccessible without the keypair. Because the passphrase is a deterministic function of the master identity, an encrypted database transferred to another of the same person's devices (device linking, §3.4) opens transparently under the transferred master key.

**Content files at rest.** Attachments, voice notes, videos, thumbnails and the vault cache are stored under the data root as ciphertext, never as the files a peer sent. Each file is encrypted under its own random 256-bit key with AES-256-GCM in independent chunks (1 MiB, or the transport's chunk size for out-of-order downloads); the nonce is a per-file random prefix concatenated with the chunk index, and the additional authenticated data binds the file's random identifier, the chunk index and a last-chunk flag, so a chunk cannot be moved, swapped between files or truncated away without failing authentication. The per-file keys live in a table of the SQLCipher database, so they inherit exactly the identity protection the person chose (§2.3) and deleting a file's row is a cryptographic erase: message deletion, cache limits and retention all remove the key with the bytes. File names are unchanged and a per-boot sweep converts what an older version left in plaintext. Every write seals into a temporary file of its own, and each change to a file's bytes retires the replaced file's key under one lock, so two writers of one file never leave bytes no key opens, and a reader that meets a replacement mid-read reads the newer file instead of reporting the file gone. Media players that take only a URL read through a loopback HTTP server bound to 127.0.0.1 with a random port and a per-launch token that decrypts on the way out and serves only those content folders and a phone's ringtone, never the identity, database, logs or an imported archive beside them. Taking a file out of the application is an explicit decrypt-to-destination. On a computer that is Save as, and the interface says the copy is unprotected. On a phone it is the system's Files sheet, or the photo library on an iPhone, which receives a picture only as the application's own re-encode. When a person picks a file on a phone, the system's picker makes a plaintext copy. The application deletes it once it has been read, sent or removed from the message. When a send is refused before that and can be tried again, it encrypts the copy into the data root and deletes the plaintext. A voice recording that was not sent is kept the same way. The encrypted copy stays until the file is sent or its card is deleted. A file over 34 MB that goes through the person's own storage box (§8) is not encrypted this way, because a second copy of that size could fill the phone. Its plaintext copy stays in the picker's folder while the file is prepared or waits to be sent. If the send fails, the copy goes when the person deletes the card or closes that chat, or at a launch after seven days if they never open it. Every wipe empties the folders the plaintext copies live in. Every launch does too, but it leaves the copies that such a large send still names. A ringtone or an imported archive, which the application opens again later, is encrypted into the data root like any other content file, and the plaintext copy is deleted. It stays there until the person replaces or removes it, and it leaves with the identity, so every wipe deletes it, including a remote wipe that a phone carries out in the background. A ringtone or imported archive picked before version 0.15.3 is moved there the first time the updated application opens its database. If one of them cannot be moved, the application empties none of the folders they lie in and tries again at the next start. If it still fails after three starts, it removes that ringtone or archive from its settings, tells the person, and deletes the plaintext copy. While a person views an imported archive, its attachments sit encrypted in a temporary folder in the data root, and the loopback server serves its videos from that folder only while the viewer is open. The folder is deleted when the viewer closes, and the next start of the application empties it. A file the application writes for the phone's Save sheet, such as an exported archive, sits in a private staging folder only while the sheet is open, and the next launch deletes any that a closed application left. The guarantee is bounded: it protects the disk after the application is closed, uninstalled, stolen or browsed, and against a remote reader while the identity is locked. A running, unlocked session holds the keys in memory, and with no identity protection mode enabled the identity file itself is plaintext, so every key below it is derivable from the folder.

**iOS shared-database constraint.** On iOS, the SQLCipher database is migrated into a shared **App Group container** (`group.com.anonlisten.hollow`) so the push Notification Service Extension can open the same encrypted database to decrypt incoming messages on-device (§13.5). Because two processes (the app and the extension) may open the database, it uses **rollback-journal mode (`journal_mode=TRUNCATE`) on iOS rather than WAL**. WAL keeps a persistent shared-memory lock; an app suspended while holding a file lock in a shared container is killed by iOS (`EXC_CRASH 0xdead10cc`). Rollback-journal mode locks only during a transaction, and a 4-second busy timeout lets the two processes wait on each other. All other platforms use WAL.

Removing the *persistent* lock is necessary but not sufficient: **opening** the database also takes one. A newly opened connection holds no schema cache, so its first statement reads and parses the entire schema under a shared lock before any query runs, and a suspension landing inside that window is indistinguishable to the platform from holding a lock indefinitely. The constraint this imposes is architectural rather than incidental: on a shared-container platform, database access on a latency-sensitive path must go through a long-lived connection owned by a dedicated worker, never through a fresh connection opened per item on the event loop. Reads served that way answer from a warm connection outside any transaction, so the lock-holding window shrinks to the query itself.

### 2.5 Account Recovery

Two recovery methods are implemented:

**Phrase recovery:** The 24-word BIP-39 phrase regenerates the identity keypair and the recovery key (§3.2). On a new install, Welcome asks whether someone else could have the old device. If not, the phrase admits the new install and every other device keeps counting. If so, or if the person is not sure, the phrase starts the identity over with only the new install, and every other device is treated as lost or stolen since the time the person names (§3.6). On an install that held no roster, a backup restored later then joins only when a device approves it. Either statement is dated after every statement the install already holds, never by the relay's clock. If a statement made elsewhere still outdates it, the install says so and asks for the phrase again. Typed on an existing device, the phrase can start the identity over with only the devices the person picks. A device the phrase adds raises a warning on the person's other devices. Friends accept a re-added device at once, and server memberships and message history re-sync from peers. A restore beside this identity's own database keeps that database's device only when its key still opens there, the identity counts it and its MLS credential, if it has one, names it. Otherwise it starts a new device after dropping the old one's Olm and MLS state, so two devices never share one session. A restore that fails partway puts the files back as they were, so the app never starts as the old device beside the restored key. If earlier data kept on the device does not open with the phrase, Hollow warns before anything changes, and an identity a mistyped phrase made can be set aside at the next start, never erased, while no friend has accepted it and no server holds it. If that start cannot set it aside, nothing moves and the app says so.

**Encrypted backup:** Full account state (identity key + encrypted database + optional vault shards, left out past 512 MB, or past 256 MB in a device link) is exported as a passphrase-protected `.hollow` file. The passphrase, at least 12 characters, is processed through Argon2id (64 MB memory cost, ~500ms per attempt) to derive an AES-256-GCM encryption key. A backup holds no recovery phrase and no device secrets (no Olm account or sessions, no MLS signing identity), and a device restored from one joins the identity only once another device approves it, the phrase is typed on it, or seven days pass with nobody refusing it, unless the person used the phrase to turn that wait off (§3.6).

### 2.6 App Lock (Mobile)

Mobile clients add an **App Lock** that gates application launch behind a PIN, password, or biometric authentication:

- **PIN / password lock:** a numeric PIN or a password is processed through the **same Argon2id + AES-256-GCM identity-at-rest pipeline** described in §2.3. A PIN is cryptographically identical to a password (it is simply numeric input), so there is no separate, weaker code path. A new PIN has at least six digits. On a phone with secure hardware the wrap is also tied to that phone, and the app paces guesses (both below).
- **Biometric layer:** biometric unlock is a *layer on top of* a PIN/password, not an independent lock type. A copy of the PIN/password secret is stored in the OS secure enclave (Android Keystore / iOS Keychain) and released only after a successful `local_auth` biometric check. The underlying identity encryption is always the Argon2id path; biometrics gate retrieval of the secret.
- **Pre-unlock marker:** the lock-type marker and any biometric secret are stored in OS-backed secure storage (Keystore/Keychain), *not* in SQLCipher, because they must be readable *before* the encrypted database is unlocked at launch. Each entry is kept under its profile's own random id, so on a computer with several profiles one profile's entries never open or overwrite another's. An entry moved to a new keychain class is copied under a staging name and read back before the old one goes, so an app stopped mid-move keeps its secret, and turning the lock off or wiping takes the staged copy too.
- **Self-heal:** a stored biometric secret that fails to unlock the identity is deleted to avoid a failing-biometric loop. Mnemonic recovery resets the identity to plaintext.

**Tied to the phone.** On an Android phone whose keystore holds keys in secure hardware (StrongBox where the phone has it, the trusted execution environment otherwise) and on an iPhone with a Secure Enclave, each profile gets an HMAC-SHA256 key (Android) or a P-256 key (iOS) that never leaves that hardware. Argon2id stretches the typed secret as before, the phone runs one operation with the hardware key over the result, and the wrapping key is HKDF-SHA256 over both. On iOS that operation is an elliptic-curve Diffie-Hellman agreement against the RFC 9380 hash of the stretched secret onto P-256, so its answer changes with every secret and cannot be computed from the enclave's public key. A byte copy of the data folder holds no hardware key and cannot test even one guess away from the phone. The key asks for neither the screen lock nor a biometric, and a new fingerprint or face does not invalidate it. Both duress slots (§2.3) go through the hardware on every attempt, and a duress code costs exactly what a wrong PIN costs. A lock set before 0.12.2 moves onto the hardware wrap at its next unlock without asking; a duress code set before then keeps its Argon2id-only wrap until it is set again, since re-wrapping it would need the code, and Settings suggests doing so once. If the hardware key is gone (a reset keystore, the data restored onto another phone), nothing is deleted and the recovery phrase gets the person back in. If the hardware only fails to answer once, the app says so, counts nothing and offers the same try again. Desktops, and phones without such hardware (an Android emulator, for one), keep the Argon2id wrap alone.

**Pacing.** Neither Android nor iOS gives an app a hardware attempt counter for its own PIN, so the app paces the guesses made on the phone itself. The first four misses cost nothing. The fifth makes the next try wait 30 seconds, the sixth 1 minute, the seventh 5 minutes, the eighth 15 minutes, and every miss after that an hour. The count belongs to the profile, lives on disk and survives a restart. Each try is counted before the PIN is checked and given back only when the hardware did not answer; a try the app cannot write down is not checked at all. Waits are timed on the phone's boot clock, which counts sleep and cannot be set, so moving the clock forward never ends a wait, and restarting the phone starts it over. Only a typed success or a passed biometric clears the count, never the silent start that uses the keystore's launch secret, and a new lock or a recovery starts a fresh one. It never wipes anything. Someone who can run their own code on the unlocked phone can still call the hardware key as fast as it answers, and can reset the count, which is why a password stays the stronger choice.

**Where the PIN itself is kept.** In the default setup, where the application starts on its own, and whenever biometric unlock is on, a copy of the PIN or password sits in the OS secure storage (Android Keystore, iOS Keychain; on a computer, Credential Manager or the Keychain), so the application can read it at launch or after a biometric check. Code running as the application on that device can read it there as well. A byte copy of the data folder cannot, since those items never leave the device. Requiring the PIN before the application starts, with biometric unlock off, keeps it out of that storage.

As with desktop at-rest protection, the database remains sealed until the Argon2id key derivation completes (typically 1.5–3 seconds), and protection is never silently enabled. The 24-word mnemonic is the sole universal recovery path.

Both platforms lock the same way over a running node: at launch, after a chosen idle span, after a short time in the background on a phone, or on demand, an opaque cover replaces the interface while presence, messages and calls continue underneath, and the same password prompt opens it again. Nothing navigates above the cover while it is up: a notification tapped then is held until the lock lifts, a link opened from outside waits for the unlock too, and a call answered from the lock screen runs without showing its screen or its conversation. While locked, notifications read only "New message", with no name, avatar, text or reply action, and toasts shown before the lock are withdrawn. The phone's call screen follows the same rule (§6.10). The prompt offers only to end a running call. By default the unlock secret is held by the operating system's keystore so the application starts without a prompt and the lock is the only prompt; a duress code (§2.3) typed there runs with the keys in memory, so its identity-wide scopes fire. The person may instead require the password before the application starts, which keeps the key unreachable without it; a duress code typed at that prompt destroys that device only.

---

## 3. Multi-Device Identity and Synchronization

A single Hollow *person* (one master identity) can run on several physical devices simultaneously, with messages, friends, servers, and history kept in sync. This is achieved without any account server. The relay can tell which connections belong to one person (§3.1), but it reads nothing they send.

### 3.1 Two-Tier Key Hierarchy

Each person is one **master identity**: the Ed25519 keypair derived from the BIP-39 mnemonic (§2). The master key governs everything durable and cross-device: profile, friendships, DM-room derivation, **message-content signatures**, server/MLS membership, and the SQLCipher database passphrase.

Each physical device *additionally* holds its own **independent, randomly generated Ed25519 device key** (not derived from the mnemonic). The device peer ID is produced by the same multihash encoding used for master IDs, so to the relay, to rooms, and to Olm it is byte-for-byte indistinguishable from any other peer ID.

The device key drives identity at the **transport layer**: relay authentication (a distinct relay socket per device), the signature on every relay frame, and signaling. Since 0.12 it also signs what only that device can speak for: its Olm key exchanges, its MLS leaf (§5.2.1) and its own roster statements (§3.2). Message content, server operations and profiles stay master-keyed. The rooms a device joins are all *master-derived* (`inbox:{master}`, the DM room code, the server ID), so a device authenticates as itself yet occupies its identity's rooms.

**What the relay can tell.** Each device presents its own random peer ID, but every device of a person joins that person's rooms, among them the inbox room that only the person's devices can prove they own, and the relay holds each identity's roster in memory to decide who may read that inbox (§3.2, §12.7). The relay can therefore tell which device IDs belong to one person. It reads nothing those devices send. Showing several devices as one person is done by the client of whoever is looking.

The device key shares the same at-rest protection as the master key (§2.3): both files are wrapped by the same session key, and a protection change rewrites both.

### 3.2 The Roster

A person's devices are not a list the master key signs. Since 0.12 they are a **roster**: a set of statements, each signed and each verifiable on its own, which every observer folds into the same answer. Holding the master key proves nothing about which devices are the person's.

| Statement | Signed by | Says |
|---|---|---|
| Consent | the device itself | this device agrees to belong to this master |
| Vouch | a current device | this device is one of ours |
| Pending join | the master | a device restored from a backup asks to join |
| Removal | a current device | this device is no longer ours, and which of the devices it added stay |
| Recovery | the recovery key and the master | start over: exactly these devices are ours |
| Phrase admission | the recovery key and the master | this device joins now |

Every signature covers an ASCII payload with its own `hollow-id1-*` tag and the master ID, so no statement passes as another type.

**The recovery key.** The recovery phrase (§2.1) also derives a second key: R, an Ed25519 key from HKDF-SHA256 over the whole 64-byte BIP-39 seed. The master key is the first half of that seed and does not determine R. No device stores R or the phrase; R exists only while the phrase is typed. The master signs R once to bind it to the identity, and every observer keeps the first R it sees for that identity.

**The fold.** The newest recovery starts a base. Its keep set, plus every phrase admission dated after it, are the roots. The members are the roots, every device a member vouched for in this base, and every pending join this observer first saw at least seven days ago, minus every device a rooted signer removed. Every member must have signed its own consent, so no roster can claim a device that never agreed. Removals are a plain union, so the fold needs no clock and no order. A removed device's vouches keep counting only for the devices that every removal of it keeps, so a device it adds afterwards cannot keep itself in. A vouch or removal counts only from a device with an admission path in the base, and when a roster is full the statements of devices nearer the phrase stay, so nobody can push a removal out by flooding a roster. Since 0.14 those limits judge a vouch by whether its signer still stands once removals are walked from the phrase outward, so a removed device that floods vouches cannot push out the one valid vouch an honest device holds either.

**Server authority.** Which devices may write a person's share of a server's history (§10.6) and move a server's join lock (§12.16) is decided by that same walk: signers in order of their distance from the phrase, each removal counting only if its signer still stands when its turn comes. When two devices remove each other, the one closer to the phrase stays and the other writes nothing.

**Replay.** An older roster cannot bring back a removed device: removals are never withdrawn inside a base, and only the phrase starts a new one.

The roster travels with profile updates, friend requests and server join requests, encrypted like them. A receiver keeps one only for an identity it already has a reason to hold: its own, one whose roster it already holds, a friend or pending friend, or someone a server it holds names. A roster riding a profile from anyone else is dropped with the profile, so a stranger cannot fill the roster store by minting identities. A device whose sessions its contacts still refuse (one waiting to join, or one the phrase just brought back) sends its roster in the clear to its own inbox, its friends' DM rooms and its servers' rooms.

Identities from before 0.12 run on a legacy base, where the master key still admits a device, until their owner confirms the phrase once; the app asks at the first 0.12 start.

### 3.3 Device-to-Master Resolver

Clients maintain a resolver mapping each known device peer ID to its master. Its core invariant is that an **unknown peer ID resolves to itself**. A stranger, a single-device user, or a friend whose device list has not yet arrived is treated as their own identity. Note that this invariant, not an absence of indirection, is what makes single-device use safe: every install mints a distinct device key, so a device peer ID never equals its master even for a sole device, and the device→master path is therefore *always* exercised. Correctness rests entirely on the resolver's self-mapping fallback (and on per-person attribution collapsing to the master), not on any device==master special case. Multi-device behavior beyond that fallback activates only once a roster is ingested.

Two rules govern every cross-device interaction:

1. **Outbound targeted sends resolve master → device.** The relay reports device peer IDs, and only a device authenticates as a socket. Anything addressed to the bare master is in no room and is silently dropped, so a targeted send must expand the master to a concrete *online* device. **Content sends fan out** to all of a recipient's online devices (plus the sender's own siblings); **negotiated, key-paired connections** (a call, a WebRTC channel, a file stream) target exactly one device to avoid competing connections and answer glare.
2. **Inbound per-person attribution collapses device → master.** A message arriving from a device ID is filed and displayed under the person. Message-content signatures are made with the master key, so a message verifies across all of a person's devices regardless of which device sent it.

### 3.4 Device Linking and Snapshot Sync

A new, empty device pulls the full identity and database from an online existing device.

- **The code.** The existing device shows a ten-character code over an unambiguous alphabet. The relay sees the first six, which bring the two devices together (a RAM-only, one-shot rendezvous with a five-minute lifetime), and never sees the last four.
- **The channel.** The two devices run SPAKE2, a password-authenticated key exchange, on the four secret characters, bound to the six. A relay that pretends to be one side gets a single guess per code: a wrong guess ends the attempt and burns the code. Everything afterwards is AES-256-GCM under keys derived from the exchange, one per direction.
- **The approval.** The new device sends the device ID it will run as, with its name and platform. The existing device asks "Add this device?", and approving signs a vouch for exactly that device ID (§3.2). Nothing leaves the existing device before that.
- **Transfer reuses the encrypted-backup pipeline.** The existing device exports the bytes of a `.hollow` backup under a fresh random key, which travels inside the channel, and streams it through the relay. The relay carries ciphertext whose key it never sees. A receiver acknowledgement confirms receipt before the source reports success.
- **Stash-and-reboot import:** the receiver writes the blob, the key and its new device key to disk and restarts. On next launch, *before* the identity is loaded, it imports the backup, the identical path as a manual "restore from backup", and installs the device key the vouch names. In-place import while the node runs was deliberately rejected: it fought the live SQLCipher connection and a protection-mismatched throwaway identity, producing an unrecoverable load state. The rule is general: never swap identity or database in place while the node runs. Stash, restart, and import in the pre-boot window. The import swaps the identity and its database as one set: the new set is staged, the old one moved aside, the swap committed under a mark, and any failure puts the old pair back; a crash part-way is finished or undone at the next launch. A file another program holds (a scanner, a backup tool) refuses the swap instead of leaving a new identity beside an old database, and the stash waits for a later launch. Until a link lands, a fresh device runs on a throwaway identity that is marked the moment it exists; if the link never finishes, the next launch wipes it, so an abandoned link never opens as if it were the account.

The backup carries no Olm account, no Olm sessions and no MLS signing identity, and the import clears them too, so a linked device starts with its own (§5). Reusing the source's MLS signature key would violate MLS's one-leaf-per-signature-key rule.

Before a staged copy may land, the receiver cleans it: the device secrets are scrubbed and every stored path that does not name the receiver's own content folders is forgotten, so a crafted backup cannot point the new device at files elsewhere on its disk; such a file is fetched again through the normal gated pull. If either step fails, nothing lands and the old identity stays. After its first start the new device quietly fetches the files of its last seven days of direct messages, inside the person's auto-download settings and never from a blocked contact, so those chats show their files without each being opened. Files in server channels are not fetched this way; they come when the person opens the channel. A phone showing a link code keeps its connection while the person switches to another app, through a short operating-system service that ends with the dialog.

### 3.5 Sibling Synchronization and Backfill

A snapshot is a point-in-time copy; ongoing changes are reconciled continuously:

- **DM backfill:** a device that sends a DM while a sibling is offline leaves that sibling a copy in the relay's offline buffer, like any other recipient device; the sibling's phone registers its own siblings on the relay's no-wake list, so its owner's own message never raises a push. Anything the buffer did not deliver, the sibling pulls per-conversation on reconnect (gated on same-identity, so a friend can never trigger a whole-database pull). A subtler case is also handled: a friend can re-serve *your own* sends that are stranded on the friend's device because the originating sibling went offline before the receiving sibling came online.
- **Direction re-orientation:** a message-direction field received from a *friend* is sender-relative and is inverted at the receiver (used for both database insertion and signature-context reconstruction); a field received from a *sibling* (same identity) is not inverted. Signatures never involve device IDs, so they verify intact across devices provided the direction context is correct.
- **Server announcements:** server lifecycle changes converge a person's own siblings as well as offline members. Creating or joining a server announces it to every device on the identity's roster, an absent one through the relay's per-device offline buffer, so a phone that comes back while the desktop is closed still gets it; the receiver runs a same-identity join fast path, and a join started this way never signs a join request of its own, so a late announce cannot re-admit an identity that left. A node re-announces all of its non-deleted servers whenever a sibling returns (not only on a fresh socket), and a server the sibling already holds just refreshes its list quietly, and a manual per-device sync control re-drives the same onboarding primitives on demand.
- **Personal emote set:** a person's own custom emotes (the "Mine" set, not tied to any server) converge between their devices as a per-name last-writer-wins set. Each row carries a version stamp; a removal is a tombstone that is never collected, so a device that was away still learns of it. A device shares a one-row delta after every add or removal and its whole set whenever a sibling is verified or a manual sync is requested, and the receiver applies rows only from a sender proven to be the same identity. The message carries names and hashes only: image bytes are pulled through the asset rail (§10.7) from the person's own online devices, which are the only holders it asks.
- **Read state:** where a person's reading stands converges between their devices as a set of per-conversation read markers (a message ID plus its timestamp), shared one marker at a time as a pointer moves and as a whole set whenever a sibling is verified or a manual sync is requested. A receiver applies a marker only from a sender proven to be the same identity and only if it is later than its own; it never moves a pointer backwards, and it keeps the reported timestamp so a marker that arrives before the messages it covers still counts. Independently of any sync, a device treats its own newest message in a conversation as read up to that point, since being the last to speak is itself evidence of having read what came before; that rule alone keeps one device's posts from surfacing as unread on another.
- **Blocks and friends' devices:** a block or unblock converges between a person's own devices, the newest choice per contact winning, and a local choice is always stamped past the stored one so a device with a fast clock cannot undo it. The sibling's friend list also carries each friend's device roster, which the receiver verifies on its own (§3.2) and never takes on the sibling's word, so a device that lost its data can again tell which devices speak for each friend. A friend removed on one device stays removed even if a sibling's older list still names the friendship.
- **Profile freshness:** an older copy of a profile never replaces a newer one, an edit made here is stamped past the stored copy, and a copy stamped beyond the frame that carried it is refused, so a returning device cannot undo an edit made while it was away.
- **Removals reach hidden devices:** leaving a server, a kick or a ban is carried to every device on the person's roster through their own inbox, not only to devices the relay shows as present, so a phone hidden in the background drops the server within seconds.
- **A device that lost its data:** when a sibling notices that one of its own devices asks for fresh keys, it runs the whole sibling convergence again once the new session is up, so a device restored without its database gets its friends, conversations and servers back from its siblings.
- **Gap-resistant watermarks:** all catch-up sync (friend DMs, sibling backfill, channel history) is watermark-based: requests carry per-conversation or per-sender high-water timestamps. A plain high-watermark can permanently skip a message that was missed while a newer one arrived (for example, a delivery lost inside a reconnect window advances the watermark past the hole). Every request therefore asks from a fixed lookback window *below* its watermark, and receivers deduplicate the overlap by message ID, making redelivery idempotent. A channel post without an ID would have nothing to deduplicate it by, so every receiving path refuses it and no member serves it. A direct message without an ID is still accepted and deduplicated by its sender, time and text. The lookback alone is not enough: a hole can sit far below the watermark, for instance when a sibling is away for hours and a friend's reply reaches it before the catch-up for its own earlier send does. So every request also carries a digest of what the requester already holds in a bounded window behind its watermark, one entry per day (the row count and an order-independent XOR of the message ID hashes). The responder recomputes the same digest over its own rows and re-serves every day that differs. The digest names no content, the window is capped so a peer cannot make a responder scan a whole history, and older clients ignore the field. A history larger than one batch arrives in pages, and each next page continues after the exact message the previous page ended on (its time and ID), never from the requester's newest row: a message that arrives during the catch-up would otherwise move the request past rows not yet served.
- **Changes catch up too:** the row digest only says which messages a device holds, not what happened to them since. A deletion, an edit, a link or file card, or a reaction added or taken back that a device missed live would otherwise never reach it once the message fell behind the lookback. So each held channel message that has changed gets a change key: a hash of everything the change rules let it carry (its edited text, whether it was deleted, its cards, its reactions), the same on every copy that holds the same state, in whatever order the changes arrived. A catch-up request carries one more digest, per day of each message's latest change over the past 30 days, and the responder serves the messages of every day that differs, page by page, each with the signatures and device proofs it needs. They are judged exactly as live changes are, so a peer cannot forge or replay one. Every change is refused if its date lies further ahead than its frame or the receiver's clock allows, so nobody can push another person's change out of the window by dating their own into the future. Keys are computed in the background, never while answering a request, and a device whose keys are not ready yet sends and answers no change digest rather than one that could look equal. When the answer brought nothing new, the device remembers that the two copies agree on those days and stops asking that member about them until either copy changes. Once a whole comparison comes back equal and nothing arrives, the device notes the date; the archive viewer shows it as "Checked against one member's copy on DATE" and nothing else reads it. Direct messages catch up the same way. Each changed message gets a key over what the two people in the conversation did to it, and a catch-up request to the other person, or to one of your own devices, carries the digest of those keys. A reaction the other person added to your message, or a deletion older than your newest message, then reaches the device that missed it. Only the two people's reactions count, and a direct message never takes the id of a channel post. A device accepts a page of direct messages only when the page answers a request it sent, so nobody can keep it busy checking pages it never asked for. It asks one person for at most 24 more pages a minute across all of that person's devices, and a longer history continues the next minute.
- **Cleared history stays cleared:** a person can clear one server's messages, or every server's, from a device. What it cleared does not come back on that device through a relay replay, a push, a sync or a backfill page, and its file cards and reactions are not stored again. A device whose history of a channel starts later, because it cleared it or joined late, still answers a catch-up request: it serves what it holds from one row onward and says where that starts, and the asker takes those rows and asks another member for the rest.
- **Keeping less history:** a person can tell a device to keep only the last week, 30 days, 90 days or year of server messages. The device deletes older messages with their downloaded files, refuses older ones that arrive later, and answers catch-up requests only from the oldest message it still keeps, so it never vouches for messages it dropped. That point is aligned to the start of a UTC day, so members whose clocks differ by a few minutes agree on it. Unlike a clear, nothing is remembered about what was dropped: a longer window chosen later fetches the older messages again from members who still have them. The setting stays on that device and is never synced, and a copy made for a backup or a new device does not carry it. Neither the window nor a server's retention (§9.6) prunes while the device's clock runs more than a day ahead of the newest message another member sent it, so a clock that jumps forward deletes nothing. Scrolling back past the window shows older messages from another device that holds them. They are checked like synced messages and kept only in memory while the channel is open.
- **Newest history first:** a member who joins a server, or comes to see a channel it could not read before, takes each channel from its newest page and reads older pages in the background, a few channels and two servers at a time, slower on a phone and paused while the phone app is in the background. Scrolling up to the oldest message the device holds asks for the next older page at once. A page counts only as the answer to a request this device sent, which names it by a random number, and only from a current member's device that may read the channel. What the device still lacks is kept as one marker per channel that only moves down, to a message that arrived. The device knows it holds a channel from its start once the person who created the channel and has stayed a member since, or two different people, say where it starts; until then it keeps saying where its history begins when it answers others. A member back after a long absence does the same once the first page of its catch-up shows it missed more than 2,000 messages. It asks for the newest page next and fills in what it missed in the background. Until then it answers other members only from the newest messages it holds, though it keeps everything it had before. Direct messages work the same way. A device that holds none of a conversation, such as an install restored from the recovery phrase or a person's new device, asks for its newest page first, from one of the person's other devices or from the friend, and fills in older messages in the background. Only the friend's device can say where the conversation starts; in Saved messages, another device of the same person can. The person's other devices may hold just part of a conversation, so their word only sends the device on to the friend, who confirms it, and a device that holds none of it never claims a start. A conversation a device already held before version 0.15.1 is checked once against the friend's copy. Until the older messages arrive, the device answers others only from the messages it holds above the gap and says where those start. A device back after a long absence takes a busy conversation the same way.
- **Deterministic delivery room:** a direct message is always routed into the recipient's *master-derived* DM room, not whichever room the sender happens to observe the recipient's device in at that instant. Two people can be co-present in several rooms at once during connection churn; picking an arbitrary one risks addressing a room the recipient has already left, which the relay would then buffer indefinitely against a room the recipient never re-enters: a silent, one-directional delivery hole. Because every device of the recipient is, by construction, a member of the single master-derived DM room, routing there makes online delivery deterministic while the relay's offline buffer still covers a recipient who is away.
- **A DM room only its two parties can name:** the room name is a keyed hash of the two master identities, keyed by an X25519 agreement between the two master keys. Every device of either person can compute it; nobody else can, including someone who knows both public identities, so no outsider can find the room, read its roster or watch its members come and go. A small-order key, which would agree on a publicly known value, names no room at all.

### 3.6 Removing a Device

Any current device can remove another; there is no primary device. A removal is a statement signed by the remover's own device key (§3.2), never by the master key.

- **Contacts stop at once:** every observer that folds the removal drops and erases its Olm sessions to the removed device, and the MLS coordinator removes its leaf (advancing the epoch). The person's master stays a member; only that device is cut off.
- **Retired, or lost or stolen:** removing a device asks which it is, and the screen says what each choice does. A retired device keeps its past. The remover signs again the statements it made, and in every server records what it wrote there (§10.6). For a lost or stolen device the person also says when they last had it. Only what the device did before that moment keeps counting. The devices it linked afterwards go with it, the older ones it linked are offered for removal, and in each server its writes after that moment stop counting. A phrase recovery asks the same question about the devices it leaves out. A device that first held a server after that moment has no record of what came before it, so it settles nothing there from its own records. A server the person owns is restored from what its members held before that moment (§10.6). If the person is not sure when they last had it, each server is rebuilt from the operation that founded it, and everything that device did there is undone, including the members it let in. What the person's other devices and the other members did stays, and so do the founding operation and the relay the server lives on, even when the lost device wrote them.
- **Contacts that missed it catch up:** a contact that was offline when the removal went out, or whose relay withheld it, learns it from the next direct message in either direction. Every direct message carries, inside its Olm encryption, short digests of the sender's roster and of the sender's copy of the recipient's roster; a digest that differs makes the two sides trade their views over Olm, after a random delay so the relay cannot tie the trade to the message. Each contact also tracks, per device of a person, when that device last confirmed the roster; a device unconfirmed for 35 days is asked again, and the next message to that person waits up to ten seconds for the answer, so a removal that lands in that time keeps the message from the removed device. A phone woken by a push applies roster answers it receives and notes the asks it could not send for the app's next start. Two contacts holding different rosters for one person are not compared with each other, and a relay can still drop every frame between them blind.
- **The removed device locks:** on learning its removal it shows a full-screen lock with the time it will erase itself, three days later, unless the recovery phrase is typed on it. A device that was away when it was removed, or that a phrase recovery left out, learns it once the app is open on it while one of the person's devices that holds the change is online. The online device hands it the roster in a room only holders of the master key can name. Typing the phrase there starts a new base keeping the devices the person picks, which is also how a person takes the identity back from a stolen device: everything the thief holds or vouched for stops counting.
- **A restored backup waits:** a `.hollow` backup restored onto a new machine is not a member. It asks to join, the person's devices ask "A device wants to join" (Approve vouches, Refuse removes), and with no answer it joins at each observer seven days after that observer first saw the request. Typing the phrase on it lets it in at once. The phrase can also turn the seven-day path off for the identity, so that a restored backup joins only when a device approves it or the phrase is typed on it: the choice is part of the phrase's signed statement, so every contact and the relay honour it and nobody without the phrase can turn it back on. A device a phrase recovery left out still holds the master key, so it may ask to join the same way. The person's devices never call it a restored backup and never offer to approve it in a pop-up. The master key can also ask for a brand-new device, so after a recovery that cut devices off, every device that asks is treated this way. Its row under Devices says when the recovery cut it off, and approving it there or typing the phrase on it are the only ways back. Where the seven-day path is on, a warning offers to refuse it, since silence would let it in.
- **Remote destroy:** needs the recovery phrase, or the permission the phrase signed for one device (§2.3).
- **Liveness, not just session state:** a person's roster accumulates dead "ghost" device IDs across re-link cycles (each re-link mints a fresh device key). Targeted fan-out therefore uses **room presence**, not session existence, as the liveness test: a message is fanned only to devices *currently in a room*. A ghost is in no room and is skipped, preventing phantom deliveries and stuck notification counts. Live devices that are merely offline still receive their copy via reconnect backfill (§3.5).

---

### 3.7 A Device Whose Data Will Not Open

When the identity unlocks but its database does not open with it (another identity's file, damage, a half-finished import), the device offers two ways back and never deletes anything. *Repair* keeps the identity and the device key, first tries any copy set aside earlier that opens with the current key, and otherwise moves the unreadable data into a dated folder beside it and starts a fresh database; the sibling convergence (§3.5) and the server members then bring friends, conversations and servers back, and the device keeps its place on the roster. A device with no siblings keeps its identity and loses the rest. *Link this device again* moves the whole data set into a separate kept folder (a profile on desktops) and starts at first-time setup ready for a link code. Kept data holds the same identity keys, so destroying the identity erases it too, and a kept folder another running instance uses is never touched. A diagnostics copy lists file names and sizes and the end of the log with every identifier, path, host and address replaced, and shows nothing while a wipe is pending.

## 4. Direct Message Encryption (Olm / Double Ratchet)

DMs between two peers use the **Olm protocol** (Double Ratchet with Curve25519 key exchange) via the `vodozemac` library, the same cryptographic implementation used by Matrix/Element.

### 4.1 Session Establishment

1. **Key request:** peer A sends a `KeyRequest` to Peer B via the relay.
2. **Key bundle:** B generates a one-time Curve25519 key and responds with a `KeyBundle` containing its identity key and one-time key.
3. **Outbound session:** A creates an outbound Olm session using B's keys. The first message is a PreKey message (type 0).
4. **Inbound session:** B creates an inbound session from the PreKey message.
5. **Session acknowledgement:** a `SessionAck` handshake upgrades both sides to Normal (type 1) ratchet mode.

Sessions use Olm's second protocol version (vodozemac 0.11). A pre-key message in any other version, or one whose ratchet key has small order, is refused before a session is made, and a session that fails to encrypt is retired so the next send starts a fresh one.

### 4.2 Double Ratchet Properties

- Every message uses a unique encryption key derived via the ratchet.
- Forward secrecy: compromising current keys does not reveal past messages.
- Post-compromise security: a new DH exchange heals the session after compromise.
- Message keys are deleted after use.

### 4.3 State Persistence

Olm session state is serialized ("pickled") to JSON and stored in SQLCipher. Sessions survive application restarts. Stale sessions (unused for 7+ days) are automatically pruned to limit storage growth.

**A message key is never used twice.** A ratchet step that encrypts a message must reach the disk before that message leaves the device: each outgoing Olm frame is released to the network only after the transaction that stores the session state which produced it has committed, and a frame whose save fails is withheld and its content queued for a later resend. Without this ordering, a process killed between sending and saving would restart on an older sending chain and encrypt its next message under a key already used. Stored session copies also carry a version (how many sends and how many receives advanced them), and a copy is stored only if it is newer than the one already on disk; an older copy written by another process, such as the iOS notification extension that decrypts while the application is suspended, can therefore never roll a session back. The application takes up a newer stored copy when it returns to the foreground.

**Session copies are wiped from memory.** Every save serializes the session into a buffer of exactly the size it needs, and that buffer, the copy handed to the database writer and every copy read back are overwritten once used, so the heap does not keep old chain keys for a memory read, a core dump or a swapped page to return. Every Hollow process turns core dumps off on Linux, macOS, Android and iOS and keeps its heap out of Windows error reports. SQLite's own copies of a written row and its page cache are not wiped.

### 4.4 Key Exchange via Relay

Key bundles travel as signed JSON messages through the relay. The relay sees base64-encoded key material but cannot derive session keys without the private Curve25519 keys, which never leave the device.

A device starts a key exchange on its own only with someone it has a reason to talk to: another device of the same person, a friend or someone it asked to be one, or a member of a server or meeting it belongs to. Sharing a relay room with a device is not by itself a reason, so a stranger who enters a room does not get a signed key request from every device in it. When such a reason begins while the other device is already online, as when a meeting host admits someone or a server admits a new member, the exchange starts at once rather than at the next periodic sweep. A call signal to a device with no session yet is held until the session exists.

### 4.5 Self-Healing over an Unreliable Relay

The relay is a dumb pipe and **never acknowledges a direct message**: a successful TCP write is the only feedback the sender gets. A single dropped handshake frame (key request, key bundle, session acknowledgement, or pre-key message) must therefore not strand session establishment. Hollow makes Olm setup eventually self-healing:

- **Timestamped in-flight tracking:** outstanding key requests carry a timestamp and expire after a short timeout, so a lost request is retried rather than blocking forever.
- **Periodic reconciliation sweep:** a background sweep (every 30 seconds) re-initiates key exchange with online peers of that kind that lack a *confirmed* session and whose prior request has gone stale.
- **Confirmation is event-driven, never optimistic.** A session is reported "established" only on confirmation (a received session acknowledgement, or a successfully decrypted reply), never merely because an outbound session was created. This eliminates the class of failure where one side believes a session exists while the other never received it.

### 4.6 Glare Resolution (Multi-Device Aware)

When two peers send each other a key bundle simultaneously ("glare"), both may build an outbound session. A deterministic tiebreaker settles it when the first pre-key message arrives: the lower device keeps its session, the higher one switches to it, and the replaced session is retired (it still decrypts, but never encrypts). Neither side ever waits for the other, so a bundle that was dropped or never read cannot leave a pair without a session. The comparison is made between two peer IDs **of the same kind** (each side's own **device** ID against the remote **device** ID), because Olm sessions live on transport sockets, which are device-keyed. Comparing a resolved master ID against a device ID would not be antisymmetric; the device-versus-device comparison is consistent and always resolves.

---

## 5. Server Encryption (MLS)

Servers (group chats) use **Messaging Layer Security (MLS)**, RFC 9420.

### 5.1 Ciphersuite

```
MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519
```

- Key encapsulation: X25519 (Curve25519 DH)
- AEAD: AES-128-GCM
- Hash: SHA-256
- Signature: Ed25519

### 5.2 Group Lifecycle

**One MLS group per server, plus a subgroup per restricted channel.** By default all channels within a server share a single server-wide MLS group, with channel routing handled at the application layer. A channel with *restricted* visibility (a Moderator-and-above or Admin-and-above tier, or a non-empty access-label gate per §11.4, and not a public plaintext channel) is instead encrypted under its OWN dedicated MLS subgroup, whose membership is exactly the set of members passing the channel's visibility predicate (tier, label gate, or unexpired temporary grant). Because a non-qualifying member is never a member of that subgroup, it never holds the decryption key and never receives a decryptable copy of those messages. Channel visibility for restricted text channels is therefore a cryptographic boundary, not merely an application-layer filter. Subgroup membership is reconciled automatically on the events that change who qualifies (role change, visibility or label-gate change, label assignment/removal, grant issuance/revocation/expiry, join, kick, ban, leave): a deterministically elected subgroup coordinator (the owner while it is online, otherwise an online member who still qualifies, chosen as in §5.3) issues the add/remove commits, advancing the subgroup epoch for forward secrecy. The coordinator also asks every online member that qualifies but has no leaf in the subgroup for a KeyPackage, at most once a minute each, so a device that arrives after its member came to qualify (a restored or newly linked device) is seated too. A device that holds the server group but has lost its copy of a subgroup it may read asks the coordinator for a leaf itself, ten seconds after it notices and then at most once a minute. This covers a device that lost its group state but kept its identifier. The coordinator still counts that device's old leaf as seated and would never ask, and in a quiet channel no message would reveal the gap. It replaces that old leaf in the same commit that adds the new one. Before a device that holds no copy of a subgroup creates one, it waits until the relay has listed who is in the server room on its current connection, because an empty list right after a reconnect says nothing about who is online. It then offers the same KeyPackage to every online member who could hold the subgroup in a single round, and it creates the subgroup only after a full round in which none of them seated it. A member with several devices counts as answered once one device takes the KeyPackage or every device declines. A member that does not answer, or whose promises to seat the device came to nothing twice, is given one more round before the device goes ahead, and such promises delay the subgroup by three rounds at most. If a member did hold a copy after all, the fork detection of §5.3.2 keeps one of the two. A member that holds the subgroup but cannot seat the device right away says so instead of declining. A member whose every online device has itself asked for a leaf holds no copy, so the device does not wait for its answer. KeyPackages that arrive during the rounds are kept, and their devices are seated as soon as the subgroup exists. The one exception is a channel the device has just restricted itself, whose subgroup nobody can hold yet. A member removed from a subgroup retains only the messages it already legitimately received.

**Creating a server:**
1. Creator generates an MLS KeyPackage and creates a new MlsGroup.
2. The group's ratchet tree is initialized with the creator as the sole member.

**Adding members:**
1. The MLS coordinator generates a Commit + Welcome message via `group.add_members()`.
2. The Welcome is sent to the joining peer, containing the group secrets.
3. The joiner initializes their group state from the Welcome.
4. Batch processing: a 2-second timer collects concurrent join requests, deduplicating by peer ID.

**Removing members:**
1. Any authorized member generates a Commit via `group.remove_members()`.
2. The commit is broadcast to all remaining members.
3. The epoch advances, rotating all group keys. The removed member cannot derive the new group secret.
4. Batch removal: when multiple members are removed simultaneously (e.g., recovery after prolonged offline), removals are batched into a single Commit (2 epoch advances total instead of 2 per member).

**Commit distribution (large-server scaling):**
A Commit is byte-identical for every recipient, so it is distributed as a *single* room broadcast through the relay rather than one targeted send per member device. The coordinator's network work per membership change is constant, independent of server size. Welcomes remain targeted (each carries the group secrets for one joiner). Because a room broadcast also reaches members who do not need the commit (a fresh joiner whose Welcome already placed it at the post-commit epoch, or a duplicate delivery), every Commit carries its post-merge epoch number, and a receiver already at or past that epoch skips it silently instead of misclassifying its own state as stale. A receiver that does not hold the group at all ignores the commit. Recipients that do fall behind recover through commit catch-up (§5.3.2), falling back to the re-bootstrap path when the gap cannot be bridged, and a removed member attempting to re-bootstrap is refused by the membership check on incoming KeyPackages.

**Rejoining after removal (ban/unban cycle):**
A peer who was removed and later re-invited must drop its stale MLS group state and bootstrap from scratch. The rejoining peer sends a fresh KeyPackage to the coordinator. Without this, the rejoining peer's stale epoch causes one-way decryption failure.

### 5.2.1 Multi-Device Membership (Per-Device Leaves)

A person who is a server member with multiple devices holds **one MLS leaf per device**. Since 0.12 each leaf is signed with its device's own key, and its credential names the device and its master together with the master's signature over the pair, so the leaves are cryptographically independent and every member can check which identity a leaf speaks for. A leaf without that binding is ignored, and membership, ban and subgroup decisions use the master its credential certifies.

The CRDT membership map (§10), by contrast, keys each member by their **master** identity: one human is one member entry, regardless of how many devices they run. This produces the system's central multi-device invariant:

> **Membership state is master-keyed; the MLS ratchet tree is device-keyed.** Every comparison that bridges the two (is this sender a member? what is their role?) collapses the device ID to its master through the resolver (§3.3). Membership and permission checks operate on the master; MLS encryption and decryption operate on per-device leaves.

Because the bare master is in no transport room, every targeted member send is fanned out master → online devices. Adding or removing a single device adjusts exactly that device's leaf (one epoch advance); the person's other devices and their membership entry are unaffected.

**Linked-sibling keys.** A device linked via snapshot import (§3.4) receives no MLS signing material: the backup carries none and the import clears any it finds, so the new device joins every group with a leaf of its own under its own device key. Two leaves sharing one signature key would violate MLS and would prevent the sibling from adding to or decrypting in any group. A leaf from before 0.12, signed by a key of its own, never encrypts or commits. Its device no longer rebinds it in place; a bound member repairs it by replacing the leaf.

### 5.3 Distributed Coordinator Model

MLS operations (add/remove) require a single member to generate the Commit. Hollow uses **deterministic coordinator election**: the owner acts as coordinator while it is online and holds a leaf in the group. An owner that leaves a member's epoch probes unanswered for 15 seconds is passed over, in the server group and in a restricted channel's subgroup alike. An owner device that holds a copy of the group answers every probing device that is a member or holds a leaf in that copy, so silence usually means the owner's leaf has no copy behind it (a Welcome its device has not taken yet). Each member judges silence for itself, and a lost answer can briefly give two members different coordinators that both commit at the same epoch. The member keeps probing, and the owner's first answer, message or commit in the group gives it the lead back. If both of them committed in the meantime, they now hold different copies of the same epoch, so the member keeps probing until the owner has repaired the member's copy. Answering join requests stays with the owner either way, since that needs no copy of the group. Otherwise the online member first by standing acts: highest role first, then the member whose current membership sits earliest in the signed operation log (nobody ranks before whoever admitted them), then the peer ID, so an identity generated to sort low buys nothing. Since 0.14 this holds in every server with an anchor (§10.6), whatever its leaves run. Every member with an online device holding a leaf can be chosen, whether or not that leaf already carries the commit tally (§5.4). Copies of a group that drifted apart can disagree about which leaves carry the tally, so a rule that looked at it would let each copy pick a different coordinator. A leaf older than the tally is refreshed when its device first commits and is otherwise repaired. A client older than 0.14 follows none of these rules, so if it ranked first it would be chosen and lead nothing. Since 0.15 the relay refuses such clients, so this can happen only on a relay that has not been updated yet. A server without an anchor keeps the lowest online peer ID until a checkpoint anchors it. This avoids conflicts without requiring consensus, and ensures any member can onboard new joiners, not just the server owner.

**One device per identity acts.** Coordinator election chooses an identity, and every device of that identity receives what is sent to it, so the identity itself designates a single device: the lowest-id online device of the identity that holds a leaf in the group commits for it, and every KeyPackage is sent to every online device of the target identity so that device has it. Creating a group follows the same principle. A device holding no copy of a group never creates a fresh one while another device of its identity is online and may hold it; only the lowest-id online device of the identity founds a group, and only once its online siblings have shown they hold none. Even then it first offers its KeyPackage to the online members who could hold the group, as above, and founds only when none of them seats it. A device that joins a server its own identity owns asks its sibling devices for its leaf first. A sibling that is offline or hidden is invisible to this rule, so two copies of a group can still arise in rare cases; the fork detection of §5.3.2 then keeps one.

**Sender exclusion:** When a peer sends a KeyPackage (indicating it lost its MLS group state), that peer is excluded from the coordinator election for processing that KeyPackage. Without this, the lowest-ID peer losing its group would create a permanent deadlock: it would be elected coordinator for its own recovery but cannot process its own KeyPackage.

### 5.3.1 MLS Auto-Recovery

Three recovery paths ensure MLS group membership self-heals after disruptions:

1. **Unknown group on message receipt:** when a peer receives an `MlsChannelMessage` for a group it doesn't have, it sends a KeyPackage to the coordinator (elected as in §5.3, excluding itself). The coordinator adds it back to the group via a Welcome message.

2. **Peer join detection:** when a `PeerJoined` event fires for a shared server, each peer checks if it has the MLS group. If not, it sends a KeyPackage to the coordinator. If the local peer *is* the coordinator, it requests the joining peer's KeyPackage instead.

3. **Startup member enumeration:** when `RoomMembers` arrives (listing all connected peers on startup), each peer checks for missing MLS groups for all shared servers and sends KeyPackages as needed.

Since 0.14 every KeyPackage, every forward of one and every acknowledgement travel inside the pairwise Olm channel, so the relay never reads a KeyPackage and cannot pass one to a member working with it. 0.13 and 0.14 clients therefore no longer exchange KeyPackages.

### 5.3.2 Stale-Epoch Detection and Commit Catch-Up

The recovery paths above key on a *missing* group. A group that is present but **stale**, where the member missed one or more commit broadcasts (a broadcast is fire-and-forget: a socket not in the room at that instant, or a dropped frame, loses it permanently), is a distinct failure mode: the member believes it is healthy, exports a stale media key (§6), and in a voice-only channel no MLS ciphertext ever arrives to fail a decrypt and trigger resync.

Two mechanisms close this gap:

- **Epoch hints:** a member advertises its current epoch for a group alongside the first-contact synchronization exchange, at voice-channel join, and from the media heal ladder. A hint is advisory and deliberately powerless: a member that learns it may itself be behind sends a throttled probe to the group authority; a hint can never cause a group to be dropped (that would hand any peer a remote group-reset primitive).
- **Commit catch-up:** every member retains a short ring of recently broadcast commit messages per group. A member keeps only the commits it merged itself, each under the epoch it produced on that member's copy of the group. The epoch number a sender writes on a commit plays no part, so a mislabelled commit cannot stand in for the one that produced a later epoch. When a member learns from a hint that another is behind, exactly one of them answers, and *which* one is elected with the member that is behind excluded from the candidate set. The authority cannot serve itself: the server-wide group prefers the owner as its committer (§5.3), so an owner that missed an epoch it did not author would otherwise be nominated as its own rescuer while the member actually holding the newer epoch stood down as non-authoritative, and neither would act. Excluding the lagging peer makes the asker and the answerer compute the same single responder. A probe addressed to a specific member is answered by that member directly, without a second election, because the asker chose it from a view of the membership the answerer may not share. The elected responder replays the missed commits, in order, directly to the member that is behind. The member applies them through the same validated path as live commits: each is accepted only if it advances the group by exactly one epoch, so a forged or gapped replay is refused before it can trigger any destructive recovery. Catch-up replays material that was already broadcast to the whole room, so it discloses nothing new; the requester must be a current member.

Catch-up converges a stale member in one round trip **without generating new commits**. This matters because the fallback repair, removing and re-adding the member's leaves, advances the epoch for everyone and re-keys all media, so under churn repair-by-re-add can cascade. Re-add remains the fallback when the cache cannot bridge the gap.

Two copies of a group can also end up holding different commits at the same epoch. Every member picks whom to ask from the server's own records and from who is online, which all copies share, and never from what its own copy says about other members' leaves. Both sides of such a split therefore ask the same member, see that their copies differ, and keep the copy held by the member first in standing; the other side is repaired onto it, even while the owner is away. Before 0.15 the choice also weighed which leaves already carried the commit tally. Each side of a split saw that differently, so when two members on each side had upgraded at different times, each pair asked only its partner and the split never healed. The heal needs 0.15 on every member of the side that does not hold the copy that stays. While that side still runs 0.14, its members keep asking only each other, and the split heals once they update.

A member hands out the key material that replaces its own place in the group only to the owner, to the coordinator of a restricted channel, or to the member it turned to for catch-up, and to that member only for two minutes after asking it. Since 0.15 that member's request also states which copy of the group it holds. The answer comes only when that copy is ahead of the member's own, or is the copy that stays, which can be behind when the other side moved on after the split. A request that states the member's own copy, or an earlier state of it, gets nothing, however recently the member asked. The statement is optional, so a modified client can leave it out, and then only the two minutes and the rule that just one chosen member may ask still apply. The statement keeps honest members from acting in the two minutes that routine checks open in a healthy group. Requests from 0.14 state no copy and are judged by the two minutes alone. What a request states cannot be checked, so a member willing to lie about its copy still gets an answer inside that time, just as a member that really holds a newer copy or the copy that stays must.

Preserving that distinction requires the cheap path to be given the chance to run. A member that reconnects receives the relay's buffered traffic for the interval it was away as a single burst, and every frame of it is undecryptable at the member's stale epoch. Counting those as independent evidence of a broken group would trip the destructive repair within milliseconds of reconnecting, before any hint had been exchanged, discarding the catch-up already in flight. Sustained decryption failure is therefore measured over a minimum interval rather than by a bare count, and a group is never discarded while a probe it issued is still outstanding. A burst is one event.

### 5.3.3 Devices the Roster Has Not Placed Yet

Right after a link, a co-member may hear the new device's roster first and commit its add before the person's own devices place it. Such a commit, and a Welcome naming such a device, is held and judged again as rosters arrive (for at most a minute) instead of being refused: processing a commit spends its key, so a refusal would leave that member an epoch behind for good. A leaf for a removed or revoked device, a bare master identity, or any leaf in a meeting is still refused at once. A catch-up commit that fails because its key was already spent proves the member processed it without merging, and earns one repair from the member's own catch-up responder, throttled per group; the repair's Welcome is judged like any other.

**The relay's fold as a second source.** A joiner meets the other members' devices only through rosters other members hold, and such a copy can predate a removal. So a member also asks the relay, which folds every roster an identity's devices show it (§12.13), for the statements it holds about the identity behind a device seen in a server room. The member verifies them itself and merges them under the recovery key its own rosters chose; the relay's copy never picks that key. A KeyPackage goes to a foreign device only once the merge counts it, and one for a device not judged yet waits. Every server Welcome waits until its sender is confirmed, and is refused when the merge removes one of its leaves. The relay answers only a full connection in that server's room, behind the newest door where the server is locked, and only about a device it lists there. A relay without the check leaves the earlier rule in place. Every device shows its roster to the relay again every 30 minutes.

**Two joiners at once.** Before its Welcome a joiner knows the other members' devices only through the server's own authority view, so two members joining at the same moment could ask each other for a seat without end. A joiner looking for a member to seat it now also places a device through that view, when exactly one counted roster lists it and no roster it holds places it otherwise, and a round that asked everyone waits longer each time, from 6 up to 60 seconds, before it starts over.

### 5.4 Epoch and Key Rotation

Every membership change advances the MLS **epoch**, and each epoch derives fresh encryption keys. Forward secrecy has a margin: so that late messages still decrypt, a member keeps the secrets of the three previous epochs and up to 512 skipped message keys per sender before deleting them.

Recovery after a compromise comes from self-updates, since 0.13. The device that commits for a group (§5.3) gives each leaf a turn in which that leaf's device replaces its own leaf keys and path with a commit that changes nothing else; the committer checks that commit and broadcasts it. A leaf is refreshed at most once a day, and a whole group takes at most 48 such commits a day (fewer above 512 devices), so in a large server each device's turn comes round less often than daily. Only a device that is online with the app on screen takes its turn. Someone who copies a device's MLS state therefore keeps reading that server's traffic until that device next refreshes or its leaf is replaced by a repair, a rejoin or a removal. Taking that copy needs the device's unlocked database or malware on it, which could read the same traffic live anyway. Meetings take no turns; each meeting session is a fresh group (§5.7).

Every receiver also limits how fast any one member can force the group to a new epoch. Since 0.13, each leaf carries a small tally of its member's recent commits, a commit must state exactly the tally the receiver works out for itself, and a member gets at most 3 counted commits in any 12 epochs; a commit past that is refused. The count applies in every server with an anchor (§10.6); the server's owner and meetings are exempt from it. There, a commit that writes a leaf without a tally is refused, the owner's included, and every group founded since 0.14 requires the tally, except a meeting's.

### 5.4.1 State Persistence Invariants

The MLS group state persisted to SQLCipher comprises the signature keypair, the credential, and the serialized group (ratchet tree, secret tree, and epoch). Three invariants keep group membership self-consistent across restarts and reconnections:

- **Persist on encrypt:** encrypting a message advances the sender's secret-tree generation. The group state is persisted immediately after every encrypt, so a restart cannot reuse a stale generation (which the receiver would reject as secret reuse).
- **Sync requests ride Olm.** After a reconnection a peer's MLS epoch may be stale, so synchronization requests and other coordination probes travel in the pairwise Olm channel rather than under MLS (§5.6). Every server-state change also goes to the members' devices under Olm next to its MLS broadcast, so a member at a skewed epoch still receives it.
- **Decryption failure triggers resync.** A peer that cannot decrypt a message it should be able to read treats this as evidence of a missed epoch and immediately synchronizes from the sender.
- **Saved secrets are wiped from memory.** Every encrypt and decrypt moves a group's message secrets, and each move is saved. The rows that hold key material (epoch and message secrets, HPKE keys, the device's MLS signing key) are written in one pass into buffers that wipe what they outgrow, the row a write replaces is wiped, and every copy on its way to the database and back is overwritten once used. OpenMLS's own parse of a row it reads, SQLite's copies and page cache, and short-lived stack copies are not wiped.

### 5.5 Targeted Peer-to-Peer Encryption

Server-context operations that target a specific peer (shard requests/responses, sync payloads, file transfers, voice SDP/ICE signaling) use **Olm + direct send** instead of MLS broadcast. This is O(1) per operation instead of O(n) broadcast, and avoids churning the MLS group ratchet for peer-to-peer work. MLS broadcast is reserved for channel messages that all members need to see.

### 5.6 Reconnection Caveat

After a WebSocket reconnection, a peer's MLS epoch may be stale. Messages that must work right after a reconnection (sync requests, shard coordination, voice channel state changes) therefore travel in the pairwise Olm channel to each device instead of under MLS.

None of them crosses the relay in the clear. Since 0.12 every relay frame is signed by the sending device and bound to its room and route, and every message type has a fixed lane: the relay may read routing data only, while content and state changes ride Olm, MLS, or, for meeting lobbies, a key carried in the link.

### 5.7 Conferences (Ad-Hoc MLS Groups)

Conferences are meetings between peers who may share no server and no prior relationship. A conference is a *virtual server*: a single identifier (`conf:` followed by 40 hex characters of a hash over the host's master ID and a random nonce, so the identifier itself names its host; carried only in URL fragments, never in server-visible paths) is the relay room code, the MLS group key, and the voice-channel context. Because conferences have no CRDT state, none of the server synchronization machinery applies to them.

**Admission is the cryptography.** The host of a meeting creates a fresh MLS group per session, so attendees of a past meeting cannot decrypt a future one. A prospective joiner enters the relay room and broadcasts a join request, sealed under the key the meeting link carries, with a fresh KeyPackage, a display name, an avatar *hash* (never image bytes), and optionally a salted hash of an access code. Until the host commits an MLS `add` for that KeyPackage, the joiner observes only ciphertext: the waiting room is a key-distribution boundary, not a UI convention. Removal from a meeting is an MLS `remove` commit, and the SFrame media key rotates away from the removed member before any user-interface teardown occurs.

Membership checks for conference voice signaling substitute the missing CRDT membership test with an MLS one: a voice-channel announcement is accepted only if its sender's device identifier appears in the conference group's leaf credential set, which only an admitted member can achieve. If an announcement arrives before the receiver has merged the sender's admission, the receiver holds it for at most a minute and seats the sender only once the same test passes.

**Conference chat is ephemeral by construction.** Chat lines are MLS application messages attributed by the authenticated leaf credential (not the transport sender, which is unauthenticated framing). They are never written to the local database, never enter relay availability buffers, and receiving nodes drop any attempt to route persistent channel-message envelopes under a conference identifier. When the meeting ends, the group is discarded and no record of the conversation exists anywhere.

---

## 6. Voice, Video, and Screen Share Encryption (SFrame)

Real-time media streams are encrypted with **SFrame** (Secure Frames) using keys derived from the MLS epoch.

### 6.1 Key Derivation

**Server voice channels:** The SFrame key is derived from the MLS group's epoch:

```
SFrame key = MLS group.export_secret("sframe", context=[], key_length=32)
```

Each MLS epoch produces a unique 32-byte SFrame key. When the epoch advances (member join/leave), the SFrame key rotates automatically.

**Restricted voice channels** (visibility above the base tier, non-public) derive their SFrame key from the channel's *own* per-channel MLS subgroup rather than the server-wide group: the same Option B subgroup that encrypts the channel's text (see §5, Per-Channel Subgroups). Because only members passing the channel's visibility predicate (tier, label gate, or unexpired grant, per §11.4) hold the subgroup, a non-qualifying member cannot derive the channel's SFrame key and therefore cannot decode its audio/video/screen-share frames. Voice-channel access for a restricted channel is thus a cryptographic boundary, not merely a server-side authorization check: the key is the gate. A member who is demoted, removed, or loses access mid-call triggers a subgroup epoch advance (remove-commit), which re-keys the remaining participants for forward secrecy and the now-unauthorized member is dropped from the call.

**1:1 DM calls:** A random 32-byte key is generated per call and transmitted inside the Olm-encrypted `CallInvite` message.

The key is bound to the *call*, not to the transport carrying it. A call whose
media path is interrupted may have its peer connection rebuilt in place while
the call continues, and the same key is re-applied to the new connection: network
recovery is not a re-keying event and requires no further key exchange. This is
deliberate. Re-keying on every network interruption would mean a key exchange at
precisely the moment the network is least able to carry one, and it would buy
nothing: the participants are unchanged, so there is no membership change to
give forward secrecy against. Key rotation remains tied to the events that
change who can listen, which for a DM call is the call itself ending.

### 6.2 Encryption

- **Algorithm:** AES-128-GCM
- **Key:** Derived per the SFrame specification from the exported secret
- **Per-frame encryption:** Each audio and video frame is independently encrypted

### 6.3 Scope

SFrame E2EE is applied to:

- **Voice** (1:1 DM calls and server voice channels)
- **Camera video** (1:1 DM calls, since 0.14, and server voice channels)
- **Screen sharing video** (1:1 DM screen share and server voice channel screen share)
- **Screen sharing audio** (platform-dependent transport; see §6.8)

Every audio and video track now carries SFrame. A voice that arrives without it, or that the app cannot decrypt, is not played. A re-offer narrows each video transceiver to VP8 on its own, so an answerer never meets a codec its decryptor cannot handle. Voice forwarding along the gossip tree of a large voice channel, which carried no SFrame layer before 0.14, is switched off (§6.5). Screen share audio carries SFrame where it travels as a media track. Where it still rides a data channel, it is the one stream outside SFrame (§6.8).

In a voice channel, closing a share connection drops only the cryptors of its own direction, because both directions between two people use one name. Every share description a member sends carries the session name `hollow-share-sframe1`, so a member can tell when a 0.15.0 build has left a connection without a cryptor and rebuild it.

In a 1:1 call, each screen-share connection gets its own cryptor, made when the connection opens and dropped when it closes, so watching again, stopping and restarting a share, or offering it again at a new resolution never leaves a connection without SFrame. These cryptors live apart from the voice session, so a media rebuild leaves a live share encrypted. The exception is a peer known to run 0.15.0, which loses its share cryptors with its voice session. Ours are then dropped too, and once the call reconnects the share is offered or watched again and encrypted afresh. A share whose first answer has not arrived yet stays encrypted through a rebuild. Every share offer names in its session name which tracks it encrypts, and the viewer decrypts exactly those. Every answer names the offer it answers, so a late answer never lands on a newer connection. Up to 0.15.0, only the first share connection of a call was encrypted, and none after a media rebuild. With a peer still on 0.15.0, each connection is encrypted at both ends or at neither, as that version does it.

Every SFrame-protected track in a session or epoch uses the same key.

Voice and video calls are available on all platforms, including mobile (Android and iOS), with the same SFrame encryption. Screen-share sending and system-audio capture are likewise available on every platform: Windows, macOS, Linux, Android (MediaProjection + AudioPlaybackCapture), and iOS (a ReplayKit Broadcast Upload Extension). The platform-specific capture paths are described in §6.8.

### 6.4 Transport

Voice, video, and screen share video travel over **WebRTC peer-to-peer connections** (DTLS-SRTP as the base transport, SFrame as the application-layer encryption). Between friends the relay is not in the media path at all by default; it carries only WebRTC signaling (SDP offers/answers, ICE candidates). Two other paths carry media, ciphertext only, for every connection the user's address policy keeps relayed (by default, everyone who is not a friend; see address visibility below) and for peers that cannot establish a direct path: the TURN relay and the packet-forwarder role described below.

Current desktop and phone apps offer DTLS 1.3 with a hybrid post-quantum key exchange (X25519 combined with ML-KEM-768) as their first choice, so a connection between two of them uses it. With an older app, or with the media forwarder, the handshake falls back to what both ends support. This hardens the transport hop only. SFrame keys still come from the group's MLS epoch, so the end-to-end protection of media does not change.

**Screen shares are consent-based per viewer.** A sharer announces the share's existence with a lightweight state signal, but never negotiates a media connection to a participant until that participant explicitly requests it (a targeted watch signal; the request is revocable, and revocation tears the per-viewer connection down). Receivers symmetrically discard share offers they did not request. This is both a bandwidth property and a consent property. In a per-viewer mesh the sharer uploads one copy per *watching* peer, so participants who joined only to talk cost the sharer nothing; and no participant's client decodes another's screen content without an explicit local action. A share belongs to the room or call it started in: a share whose room, call or membership ends while the screen picker is still open never starts, and joining another room drops any share left over, so a capture never carries into a room it was not started for. A sharer can switch the share to another window or a whole screen without ending it. The same per-viewer connections carry the new picture under the same keys, and nobody is asked to watch again, because each viewer chose to watch the person's share rather than one window.

**Streams are sized to their audience.** The watch request also carries the viewer's display resolution, and the sharer, which encodes independently per viewer, sends each watcher a stream no larger than that viewer can display. A 4K share watched from 1080p screens costs each viewer-connection 1080p, not 4K, cutting both the sharer's upload and encoding cost roughly in proportion to the pixel difference. The bound is the viewer's own display, so the sizing is automatic and carries no per-viewer override: a viewer already receives every pixel it can render. Where a single encoded stream is shared by several viewers (the forwarder role described below), it is sized to the largest display among them, a consequence of sharing one encode rather than a policy choice. Clients that predate the field simply receive the share at its chosen quality.

A **TURN server** relays the encrypted media on every connection the address policy keeps relayed, and for peers behind symmetric NATs (~10-15% of users). The TURN server sees only ciphertext (SFrame inside DTLS-SRTP).

**Packet forwarding: a role, not a server.** TURN is a blind per-connection pipe with no concept of a *stream*, so it cannot share bytes between two viewers of the same screen share, and a sharer with k restricted-NAT viewers pays k separate encoded copies while the relay carries `2·B·k` (ingress plus egress per viewer). Hollow therefore defines a **forwarder role**: a participant that receives SFrame-encrypted RTP for one stream and fans the packets to downstream viewers. One ingest, k egresses: `B + B·k` at the relay, and exactly one encoded copy from the sharer regardless of audience size. Quality adaptation preserves the same boundary: the sharer may encode the stream as a small set of simulcast layers, each independently encrypted under the same sender key, and a forwarder serves each viewer the layer the sharer designated by *selecting which packets to forward*, never by transcoding, which would require keys it does not hold. A source that carries no layers passes through with its payload untouched. The forwarder does renumber packets per viewer, since each viewer's SRTP context expects its count to start fresh. A viewer who joins after the share's 16-bit sequence number has wrapped, or stays on while the ingest restarts, still accepts every packet.

The role's security properties follow from where the encryption boundary sits. The outer transport encryption (DTLS-SRTP) is hop-by-hop and terminates at each connection, but SFrame is bound to the **originator**: frames are encrypted once, by the sharer, under a key derived from the group's MLS epoch. A forwarder reads only RTP headers (stream identity and sequence) to route; it cannot read payloads, and it cannot alter them undetectably because the authentication tag would fail. It holds no group keys, is not a group member, and by construction cannot satisfy the membership predicates that gate group traffic; its control plane is a separate message namespace in its own relay room. This is the relay philosophy applied to live media: **availability helper, never authority.** If a forwarder refuses a stream, exhausts its bandwidth budget, or disappears mid-session, the affected viewers fall back to the direct or TURN path and the share survives.

Two invariants make forwarding safe rather than merely efficient. First, **attribution binds to the originator, not the deliverer**: a forwarded stream carries the originating peer, stream kind, and a per-session stream identifier, and receivers key display attribution, viewer consent, deduplication, and their decryption context on the *originator*, while transport state stays keyed on whichever neighbour delivered the packets. Because the group's media key is shared, an unchecked origin claim would let any member attribute their own pixels to a victim, so an inbound origin is accepted only when it names the authenticated sender, and any other combination causes the whole signal to be discarded. Second, **consent survives the extra hop**: a forwarder serves a viewer only if the sharer authorized that specific viewer for that specific stream, and the sharer authorizes only viewers who explicitly requested the share (§6.4, consent-based screen shares). Adding a hop therefore changes who *carries* the bytes, never who is permitted to decode them.

The role is deliberately specified independently of who plays it. An operator-run forwarder is the reliability floor and the answer for restricted-NAT viewers; a well-connected participant with spare upload can play the identical role, in which case the operator's infrastructure carries no media at all. Neither variant is a media server in the conventional sense: it is a blind, keyless, replaceable member of a forwarding mesh, and when every participant in a session can reach every other directly, the role simply never wakes up.

**Address visibility and who may learn it.** A successful direct path means the two endpoints have exchanged and probed each other's candidate addresses, so each learns the other's IP addresses. Encryption protects content, not network addresses. Hollow therefore decides for each connection, from the relationship between the two people, whether a direct path may be offered at all.

- **Friends and the user's own devices** connect directly by default, for data channels and every kind of call.
- **Everyone else** (server co-members, meeting participants, someone who arrived through an open invite) reaches the user only through the TURN relay. The user's side of that connection gathers relay candidates only and sends no host or server-reflexive address, in its session description or trickled, on the offering side and the answering side alike, so an offer that carries direct candidates cannot pull the user's own. In a voice room or meeting that mixes friends and non-friends, each connection decides for itself. Someone the user blocked is always relayed.

Two settings move the line. **Always relay calls** relays friends too, so no one the user talks to learns their address. **Direct connections with non-friends**, off by default, lets connections with everyone else go direct when they can. The decision is keyed on the other person's master identity: a device the client cannot yet place, a revoked device and a bare master key that the identity's roster does not count all count as non-friends. The node makes it in one place, from its own store (both settings, the friend list, the block list and the device roster), and the client asks the node each time it builds a connection. That build is the gate. If the decision changes while a connection is open, the client closes it and builds it again under the new decision. Data connections are rebuilt whichever way the decision moves; call, voice and screen-share connections only when it becomes stricter, for example when Always relay calls is turned on. A one-to-one call ends when the other person is blocked or stops being a friend, because the call's signals no longer reach them. A relayed connection is created with a relay-only transport policy, so it never gathers a host or server-reflexive address; a connection allowed to gather them would send connectivity checks from those sockets, and the other side would see where they came from whatever the signals said. On top of that, the node scrubs every outgoing signal on a connection the policy keeps relayed and drops any candidate that is not a relay candidate. It **fails closed**: without relay credentials a relayed connection is not established, rather than falling back to a direct path.

| Setting | Who can learn the user's IP address |
|---|---|
| Default | The relay operator, whose media forwarder can also see a public IPv6 address of the device. Friends and the user's own devices, over a direct connection. |
| Always relay calls on | The relay operator, as above. |
| Direct connections with non-friends on | As the default, plus any server co-member or meeting participant the user connects to, whatever that person's own setting is. |

The only STUN server a client asks is its relay's own, so no outside STUN service learns a client's address.

The same rule binds the forwarder role, because a member-operated forwarder's connections carry no ICE servers and each one hands an address to the member at its other end. Every such connection is judged by both of its ends with the same per-person rule, so friends carry screen shares for one another without any setting, and a stranger never carries a share for, or is carried by, someone whose policy keeps them relayed. No device tells anyone which room members its policy keeps relayed, since that list would show who it has blocked. Each end refuses on its own instead: the viewer declines an assignment to a forwarder its policy keeps relayed and says so to the sharer at once, naming only that forwarder and no reason, so the sharer picks another route; the forwarder's node refuses a stream or a viewer it would keep relayed; and the sharer feeds only a forwarder it may connect to directly, so a buggy or malicious counterparty cannot re-route anyone. Under Always relay calls a viewer is routed only through operator-run infrastructure or TURN, the trust domain the relay already holds, and never forwards.

Connections to the relay operator's own forwarder also carry no ICE servers. Their session descriptions name no private, shared (CGNAT), unique-local, link-local or loopback address of the device, so the operator's box never learns a home network's layout. It sees the address the connection arrives from, as the relay does, and any public IPv6 address the device has, which may differ from the one its relay connection uses. When a sharer has no friend to forward through, viewers past the first direct copy ride the operator's forwarder, so the sharer uploads at most two copies. On a relay with no forwarder, each viewer the sharer must keep relayed gets its own copy over TURN, since no member may carry it.

**Seeing the route.** Calls, voice rooms, meetings and watched screen shares show a small badge saying how the media actually reaches the person: Direct, Relayed, or Forwarded for a share another member's app or the relay's forwarder passes along. It is read from the candidate pair the WebRTC stack selected, not guessed, follows ICE restarts and network changes, and costs no extra round trip because it rides a statistics sample the link watchdog already takes. A room whose connections differ says Partly relayed and names who is reached which way. With "Always relay calls" on, the next call says Relayed, so the setting can be checked rather than trusted.

**A received voice is named by its connection.** A remote track's id is whatever the sending peer wrote in its session description, so a participant could give its voice the id of the listener's own microphone or of another member's voice. Deafen, the member volume sliders, the call volume and the Windows screen-share redirect (§6.8) name a voice by the local connection and the receiver it arrived on, and the native code looks only among that connection's receivers, never at local tracks or other connections. A peer can only ever change how its own voice plays.

### 6.5 Call Topologies

- **1:1 calls:** Direct peer-to-peer WebRTC. Lowest latency, no intermediary.
- **Voice channels up to 16 participants:** Full mesh: every participant sends to every other participant.
- **Larger voice channels (17+ participants):** Each participant connects to a subset of its overlay neighbours. The design forwards received audio along that gossip tree, covering large groups in 2-3 hops with no central media server and zero operator bandwidth. Forwarding ships switched off in 0.14, because feeding a received track into a sending stream races the microphone inside libwebrtc and crashed the forwarding app on Windows. Until the media forwarder carries voice, a participant in a channel above 16 hears only the neighbours it has a leg to. Video was never meant for the tree, since re-attaching decoded tracks at each hop means a decode and re-encode per hop for video; it is forwarded at the *packet* level by the forwarder role described in §6.4.
- **Transition:** Automatic, mesh up to 16 participants and gossip from 17.

Even with forwarding on, a forwarded voice would count only from the leg we asked for that member, for a member we hear on no leg of our own, and only once its SFrame cryptor is bound, so a peer cannot pass its own microphone off as a forward.

### 6.6 Key Index Synchronization

SFrame cryptors must be initialized with the correct key index corresponding to the current MLS epoch (`epoch % 16`). New keys are applied via key rotation (not replacement) to update all existing cryptor indices atomically. The key index is explicitly set per peer after every cryptor creation. Without this, cryptors default to key index 0 and silently fail to decrypt frames encrypted under a non-zero epoch index.

Cryptors are bound to individual RTP senders and receivers. Every time a media sender is replaced mid-call (a camera turned off and on again, a live input-device switch, a track sent again after a lost section), the sender's cryptor moves onto the new sender before the renegotiation that carries it, and the receiver's moves onto the receiver that carries the new track when it arrives, so the new track is encrypted under the same session key with no window in which media falls back to transport-only encryption. Each endpoint marks the session descriptions it sends to show that it does this. Older clients bind a voice channel camera's decryptor once, to the first video receiver of a connection, so toward a peer whose descriptions lack the mark the connection is rebuilt instead. The camera stays dark until the fresh connection carries it, and is never sent or shown without SFrame. A cryptor is tied to the sender object it was attached to rather than to an identifier, because a track added again can get a new sender that reuses the old one's identifier. If no cryptor can be attached to a new camera sender, the camera is removed from that connection before any renegotiation carries it, and the camera turns off.

**Failure recovery.** Because SFrame keys derive from MLS group state, two participants whose group states diverge (a missed commit, a delivery race, or an eviction) would otherwise decrypt nothing from each other for the remainder of the call. The media layer therefore treats sustained decryption failure as a signal, not a terminal state: the affected endpoint first re-applies its current key material and re-binds the failing cryptors, then re-derives and re-applies the key from its MLS group, and finally, if failures persist, converges the group itself: a non-authoritative member discards its group state and re-bootstraps from the group authority (the server owner, or the subgroup coordinator for a restricted channel), while the authority removes and re-adds the failing member's leaves, re-keying every participant in the process. Escalation to group surgery is rate-limited and bounded per peer, so a peer that can never converge cannot force unbounded epoch churn on the group. A member whose own leaf is removed by a commit detects the resulting inactive group state and, if it is still a legitimate member, re-bootstraps rather than retaining an unusable group. The ladder is complemented by a keyless watchdog: an endpoint that holds no key material at all (a fresh or recovered device whose group admission has not yet completed) periodically re-requests admission from the group authority until its first key arrives, since with no cryptors instantiated there are no decryption failures to trigger the ladder. Together these mean a key-material disagreement degrades to a few seconds of silence followed by convergence, never to indefinitely garbled or lost media.

### 6.7 SFrame Key Memory Handling

SFrame keys are zeroed in memory after use. Key bytes are cleared via `fillRange(0, length, 0)` in `finally` blocks at every site where keys are set or consumed.

### 6.8 Screen Share Audio Transport

A share's sound is never captured by WebRTC itself. libwebrtc's AudioDeviceModule (ADM) is a singleton, so a system-audio capture inside it disturbs the call's own microphone and speakers, and the voice pipeline's gain control and echo cancelling audibly damage music. On desktop a separate helper process captures it. On mobile, where a child process is unavailable, the platform's system-audio APIs do.

From there it reaches a viewer in one of two ways, and never in both at once.

- **As a media track**, on Windows and Linux at both ends when the viewer watches over a direct connection. The helper hands raw samples to a WebRTC audio source that skips the voice processing, and the track joins the connection that already carries the share's picture. The two name the same media stream, so the receiver keeps them in step, and a lost packet costs a moment of sound instead of delaying everything after it. The track is stereo Opus at 128 kbps with silence suppression off. Its loudness header, which a TURN server could read, is removed. While the person switches to another source, or a helper is being restarted, the track carries silence, because WebRTC tells the age of a sound by counting its samples and a gap would put sound and picture apart.
- **Over the WebRTC data channel** (type `0x03` prefix), as framed 48 kHz stereo Opus packets. This serves every other platform, every viewer behind a media forwarder, and every build that does not know the track.

A viewer says in its request to watch whether it can play the track. The sharer treats that as a hint and offers an audio section only on a connection it can seal. The viewer's answer decides. If it accepts the section, the sound comes on the track. If it leaves the section off, the sharer sends that viewer data-channel packets, so one share can serve viewers of both kinds. If the helper behind the track quits and does not come back, the sharer offers those viewers the share again without an audio section, and they hear it over the data channel. A viewer that cannot decrypt the track asks for the share again without it.

**Capture path (sender):**

- **Windows:** the `screen_audio_capturer` helper captures system audio via WASAPI loopback (`--mode pipe`). A window share on Windows 10 2004+ captures only the shared application's audio, through process loopback INCLUDE mode. The helper finds the processes that play sound for that window's application (a browser plays from a separate audio process) and captures each process family once. It looks again every second while the share runs, so an application that starts playing after the share began, or restarts its audio process, is heard. Hollow itself, any process Hollow runs under, and Hollow's own audio helpers are never captured, because they carry the call's voices. Nor is a system process such as the desktop shell, whose process tree takes in most running apps. Hollow's own windows are not offered for sharing. A window whose application plays nothing contributes silence, never the full system mix. For a whole-screen share, the capture excludes the application's own audio output so the remote participants' voices are not re-broadcast into the share (the equivalent of the macOS self-exclusion). Because Windows can only filter loopback at the process-tree boundary, and the application's call-voice playback and its own legitimately-played media (e.g. a video opened in a chat) would otherwise share one process, the received call-voice audio is rendered in a separate child process during such a share, so that the call voices can be excluded from the capture while the application's own media is still captured for the viewers. The sound track of a share the person is watching meanwhile moves to that child too. The child plays each voice at the volume the person chose for it, named by connection and receiver as everywhere else (§6.4); a voice that arrives while the redirect is still starting waits for it, and each voice gets its own volume back when the share stops.
- **macOS 13.0+:** an audio-only **ScreenCaptureKit** stream captures system audio; the application excludes its own process output from the capture so the remote participants' voices are not re-broadcast into the share. The captured PCM is piped to the helper in `--mode encode`. macOS versions **below 13.0** expose no public system-audio capture API, so the audio toggle is locked off in the screen-share dialog with an explanatory notice.
- **Linux:** the helper captures per-application audio streams from the PulseAudio/PipeWire sound server (`--mode pipe`), one monitor stream per playback stream, mixed to a single feed. For a whole-screen share it captures every application's audio *except* the application's own (so remote participants' voices are not re-broadcast: the Windows/macOS self-exclusion equivalent, at the cost of the application's own played media). For a window share on an X11 session it captures *only* the shared application's streams, resolved from the shared window to its owning process tree; a window that cannot be resolved, or an application playing nothing, contributes silence; the capture never silently widens to the full system mix. Hollow itself, any process Hollow runs under, its own audio helpers and any other copy of Hollow never count as the shared application, because they carry the call's voices. Nor does a desktop host such as the session manager, the shell, the window manager or a file manager, whose process tree takes in most running apps. Sharing a window of either kind sends silence, and Hollow's own windows are not offered for sharing. This matters for privacy: sharing one application's window never leaks audio from other applications (a notification sound, a private call in another app). On a **Wayland** session this per-window resolution is not possible: the compositor's screen-sharing portal never reveals *which* window it granted, so there is no window-to-process mapping to resolve. Wayland shares therefore always use the whole-screen audio behavior (every application except Hollow's own), and the client discloses this in the share dialog before capture begins, so the capture still never *silently* widens beyond what the user was told.
- **Android (10+):** the client captures other applications' playback via **AudioPlaybackCapture** attached to the same MediaProjection session that captures the screen video, and Opus-encodes it in the Rust core. The microphone path is fully independent: the user talks over the shared audio. The application declares its own playback non-capturable (`allowAudioPlaybackCapture=false`), so remote participants' voices can never be re-captured into the share (and third-party apps cannot record Hollow's call audio via the same API). Applications that opt out of playback capture (some DRM media apps) contribute silence.
- **iOS:** a **ReplayKit Broadcast Upload Extension**, the system-sanctioned path that captures the whole screen and the foreground application's audio even while Hollow is backgrounded, runs in a separate process and streams video frames and app-audio PCM to the client over two unix sockets in the shared App Group container (video and audio deliberately use separate sockets with independent framing). The client Opus-encodes the audio in the Rust core. The microphone buffer type is ignored: the voice call carries the mic.

**Render path (receiver):** a sound track plays through WebRTC's own output, on the audio device chosen in Hollow. For the data channel on desktop, a separate renderer process reads Opus packets from stdin, decodes, and outputs to platform audio (waveOut on Windows, AudioQueue on macOS, PulseAudio on Linux). On mobile (Android/iOS), the client decodes the Opus packets in-process and plays them through the platform's *media* output path, outside the voice call's audio session, so voice-call echo cancellation and gain control never process the shared audio. Playback level control (a loudness calibration relative to the voice target, a per-user volume, and automatic ducking while call participants speak) is applied by each receiver locally after decode; the transmitted stream itself is never re-leveled or re-encoded, so every receiver gets the full-fidelity source.

Because the reliable, ordered data channel force-closes if its SCTP send buffer reaches the 16 MB cap under sustained audio load (most likely over a TURN relay), the sender applies backpressure: it drops screen-audio packets while the buffered amount is backed up, trading a momentary gap for a live channel.

**Encryption:** a sound track is sealed with SFrame under the same key as the share's picture, and the sharer's offer names both. A viewer opens an audio section only for a share it asked to watch, only when the offer says the section is sealed and the viewer holds the key, and only one section per connection. Every other audio section is refused. The accepted one starts silent, plays only while the app's own decryptor sits on it, and falls silent before that decryptor or the connection goes away. The sharer never receives sound on a share connection. Sound over the data channel is encrypted at the transport layer (DTLS) and does not use SFrame. That gives it confidentiality equivalent to DTLS-SRTP.

### 6.9 Stream Overlay

A streamer can show the people in their voice room in broadcasting software, each drawn as an image that changes when they talk, are muted or are deafened. Everything that page knows already exists on the streamer's own machine: who is seated with them, who is speaking, and each person's mute state. So the page is served by the streamer's own client on the loopback interface and nowhere else. No relay frame, web host or public link carries it, because the relay never hears audio and publishing who speaks when would hand strangers exactly the metadata the system works to hide.

**Consent is a signed field.** Each identity publishes one field, `off`, `show` or `share` with a stamp, on its profile and on its signed card. It carries its own master signature over the identity, the field's timestamp and its value, separate from the profile and card signatures, so adding it broke no existing signature. An unsigned or forged field counts as absent, and a field never replaces a newer one, so a replayed `share` cannot undo an `off`. A person whose field is `off` is never drawn by any client. Their stored look and every image a streamer picked for them are deleted when the `off` arrives.

**Images move only on request, to entitled peers.** A streamer's client asks a person for their look only after the streamer chose to show that person and only while their field says `share`. The ask and the answer ride the pairwise Olm channel, so the relay reads neither. The answering client stays silent unless the asker is a device its roster counts that belongs to its own identity, to an accepted friend, or to someone seated in the same voice room right now. A refusal gets no reply that could be probed. An answer is accepted only from a device that was asked, only while the person's field still says `share`, and only for images the look names that pass a hash check and fixed size, canvas and decoded-frame limits. Overlay images live in a store of their own, apart from emotes and stickers. A client never serves another person's look onward, the general asset exchange never serves an overlay image, and whether a client asks again reveals nothing about what else it holds. A blocked identity is never asked, and its answers are dropped before anything is stored.

**The loopback server.** The page binds 127.0.0.1 only, behind a random port and a 32-byte token compared in constant time. A request whose Host header is not the loopback address and port fails, which defeats DNS rebinding. A request from a foreign origin fails too, and no cross-origin header is ever sent. Every refusal is a bare 404 that closes the connection, connection and stream counts are capped, and request heads have a total deadline. The page shows only a projection the server computes: no identity ids, names reduced to plain text, colours and numbers validated. An image is served only while the current projection names it, and only after its bytes are checked against its hash. The server starts locked, serves nothing while the application lock is engaged, and is stopped by the duress and destroy wipe.

### 6.10 The Phone's Call Screen

Once a direct call is answered, Hollow tells the phone's operating system about it (through CallKit on iOS and the Telecom service on Android), and the system shows the call on the lock screen and in the status bar, and on a paired headset, watch or car. Voice channels and meetings stay inside Hollow, since the system has no call screen for a room. On Android they still show Hollow's own call notification with hang-up, speaker and mute buttons, since Android keeps a background app's microphone on only while it shows one. Mute, hold and hang-up work from the system through the same paths as the buttons in the app. When the system puts the call on hold for a carrier call, Hollow deafens and the others see it. Only the system takes the call off hold. Unmute or Undeafen in the app asks it to; opening the call only shows it.

The system learns no more than a notification may show (§2.6). The call's only name is its title, which names the person only while the phone's notifications may show content, and reads "Hollow" otherwise. The title is set when the call starts and after that can only lose the name: if notifications stop showing content mid-call, it reads "Hollow" until the call ends. On Android the call notification follows this rule too. It also shows the friend's picture, or a voice channel's server picture, but only beside the name. When the title reads "Hollow", the picture is gone too, and it stays gone for the rest of the call. A voice channel on an NSFW server the phone hides never shows the server's name or picture, and a meeting shows no picture. A headset, watch or car keeps the name the call started with, because Android cannot rename a call once it is placed. The system's id for the call is random, never a Hollow ID, and the call stays out of the phone's call history. The contact iOS records for a call, which can surface later in suggestions such as Journal's, is always "Hollow", and the title is only the label the call displays. Hollow also opts its calls out of the speech data that research apps can collect through SensorKit. Hollow reports a call only once it is answered. Until then it rings inside Hollow alone, in both directions, so the system never rings for one, and no VoIP push is used. While a call placed from an Android phone rings, only Hollow's own notification shows, so the microphone still works if the other side answers after Hollow has gone to the background. Android 14 and later let a person swipe that notification away, so Hollow puts it back at once while the call rings.

---

## 7. File Transfer Encryption

### 7.1 Direct File Transfer (P2P)

Files are encrypted before transmission:

- **Algorithm:** AES-256-GCM
- **Key:** 32 bytes, randomly generated per file
- **Nonce:** 12 bytes, randomly generated per file
- **Auth tag:** 16 bytes (implicit in GCM)

The entire file is encrypted as a single unit. The AES key and nonce are transmitted inside the `FileHeader` message, which is encrypted via Olm (DMs) or MLS (servers). File bytes are streamed separately over WebRTC data channels (peer-to-peer) with a fallback to WebSocket relay streaming.

### 7.2 Transport Priority

1. **WebRTC data channel** (direct P2P): preferred. ~9 MB/s throughput (depends on the Internet connection speed).
2. **WebSocket relay streaming:** fallback when WebRTC is unavailable. Relay forwards the encrypted bytes without reading them.

File metadata (name, size, AES key, nonce, and, for images and videos, a small preview thumbnail) always travels through the encrypted channel (Olm/MLS via relay). Only the encrypted file bytes use the WebRTC data channel. This separation ensures that even if the P2P connection is compromised, the encryption key is not exposed.

### 7.3 Image Processing

All images are auto-converted to Balanced WebP on send (~95% smaller than PNG/JPEG; similar quality). Configurable quality tiers: Lossless (100%), Balanced (50%), Small (30%).

**Location and camera metadata.** Photos and videos lose their location, camera and capture-time metadata before they leave the device, on every send path including vault uploads. The stripping works in place on the container (MP4, MOV and 3GP, WebM and MKV, AVI, HEIF and AVIF, JPEG, PNG, WebP, TIFF and DNG, JPEG XL, Photoshop documents including large ones) without decoding the media, so a video keeps its exact streams and a TIFF or DNG keeps its exact pixels. The short video inside a HEIC motion photo is cleaned the same way as any other video, and a JPEG motion photo is sent as a still picture without its video. A file of one of these types that cannot be parsed is refused with a message rather than sent as it is. A JPEG keeps only the parts a viewer needs to draw it, and one holding any other kind of part, such as a damaged Exif block, is refused. So are a Photoshop file whose layers hold another file and a HEIF image that still holds an Exif block or an XMP packet where the cleaning does not reach. A video over 34 MB, which can only go through the sender's own storage box, is cleaned in one pass that reads a small part of it at a time, and the cleaned copy is checked again. If anything is left to remove, the send is refused. A photo between 34 MB and 256 MB is cleaned in memory. A larger one is not sent, and the app says so when the file is picked. Music and recordings over 34 MB in an MP4-family container (M4A, M4B, 3GPP audio) are cleaned in the same pass as a video, at any size. The type is read from the file's bytes, so a photo or video sent under another name, or with none, is cleaned the same way. A file counts as one of these formats only if it matches that format past its first few bytes, so a note that happens to begin with a format's signature is sent as written. Music and recordings in an MP4-family container keep their iTunes tags, such as title, artist, album, year and cover art. They lose the location, the recording dates in the headers and user data, the XMP packet an editor may have added, and the make and model in a QuickTime key list. QuickTime and 3GPP files keep a song's year in the same field as a recording date, so there the year goes too. If an app writes a recording's date into the iTunes year tag, that date stays, because songs keep their release date there. A damaged recording is refused. One that was only cut off partway through its audio is cleaned and sent if it holds no location and no key list. A Motion JPEG keeps every frame, each cleaned. If a later frame is cut off or damaged, the file is sent only up to the last part that could be cleaned, or refused. Insta360 videos are refused, because they keep GPS in a trailer the cleaning cannot read. An MKV keeps the fonts its subtitles use and its chapters, and loses any other attached file. A camera raw file from Nikon, Canon (CR2 and CR3), Sony (including the pixel-shift ARQ), Pentax, Samsung or Olympus loses its location, capture time and owner data like any other photo: its GPS data, the free text that can name a place, the place and altitude readings in Nikon and Olympus maker data, and the tags that say who took it and when (times and time zone, artist, copyright and owner names, serial numbers, image id). Its make and model stay, because raw software develops each camera's files by them. The maker data a raw is developed from stays as written, and with it what that data records about the camera: its serial numbers, an owner name some cameras store there, the shutter count, and the world clock city some cameras keep (on a Canon the city of its current time zone, on a Pentax a home and a destination city). Other raw formats are refused. These still leave with their metadata: subtitle tracks, the GPS log some dashcams write inside the video data, MKV chapter titles (a person may have named one after a place), camcorder AVCHD and other MPEG-TS videos, WMV and FLV videos, JPEG 2000 images and a photo placed inside an SVG. MP3, FLAC, Ogg, WAV and AIFF files and raw AAC streams are sent with all their tags. That is deliberate, since in music the tags are the point.

Image sends additionally embed a tiny (≤32 px) placeholder thumbnail inside the encrypted `FileHeader`; video sends embed a size-bounded poster frame the same way. Receivers enforce an independent size cap on this field before storing or displaying it. Because the thumbnail rides the same encrypted envelope as the rest of the file metadata, it reveals nothing to the relay.

**Image check before display.** Since 0.13, every image from someone else that the app would show without a tap (attachments, emotes, stickers, avatar frames, banners and the like) is first decoded in full by a pure-Rust decoder, inside size, pixel, frame and time limits, before the platform's native image code sees it; an image that fails is never shown. The bytes themselves are not changed, so content-addressed assets keep their ids. Only PNG, APNG, JPEG, GIF and WebP are shown as images. HEIC and AVIF photos are not converted on send yet: they travel as ordinary file cards and are never drawn as images. A sender checks its own outgoing photos the same way, so it never sends one that receivers would refuse. A picture in a notification is never the sender's own file either. Hollow hands the operating system a small image it drew itself from the checked picture.

### 7.4 Receiver Download Consent

Automatic downloading is a receiver-side policy (on or off, with per-conversation overrides). Enforcement is local: a receiver whose policy rejects a transfer keeps the encrypted metadata (so the message still renders, with the embedded thumbnail as its preview) but never stores the file bytes; an explicit manual request always overrides the policy for exactly the requested file.

In a server, a pushed file's bytes are kept without a tap only while its channel is on screen on the receiving device. Every member device hears every channel's messages as they are sent, so without this rule an image posted in a channel the person never opened would land on their disk unseen. The app tells its node which server channels it shows, and it shows none while the window is hidden or minimized, while Settings or another full-screen view covers the chat (on a phone, another page opened on top of it), or while the app is in the background or locked. A file pushed into any other channel keeps its card and its embedded thumbnail, and its bytes are discarded on arrival. When the person opens the channel, the files in view are fetched within the same size limit. Voice messages are exempt only in the channel on screen. A phone woken by a push never stores the bytes of a channel file.

Each device also keeps server media within a limit the person sets: 25 GB on a computer and 10 GB on a phone unless they choose another, or no limit. Past the limit, the device removes the bytes of the server files it has gone longest without showing, playing or saving, files never opened first. It stops once it is back under 90% of the limit. The message and its card stay and say the file was removed to save space. Only the person's tap fetches it again; neither a sweep nor a member sending the file again brings it back. Files in direct messages, Saved messages and the person's own posts are never removed or counted. When a file was last opened is recorded only on that device and never leaves it.

As an optimization, a device may advertise its effective threshold for a conversation to its DM peers so that a compliant sender skips transmitting bytes the receiver would discard. This advertisement is a single size value carried in a plaintext control message (comparable to a typing indicator); it contains no content and is advisory only: enforcement never depends on it, and a sender that ignores it merely wastes its own bandwidth against the receiver's local policy. Voice messages, being small and conversational, are exempt from the policy on both sides.

### 7.5 Re-requests and the Negative Answer

A message can arrive long before its bytes: the metadata travels through the encrypted channel and is buffered for offline members, while the bytes are only ever pulled from a device that holds them. A receiver that lacks the bytes asks one holder at a time (every holder re-encrypts its copy under a fresh per-transfer key, so parallel answers could not be decrypted against one another), and keeps the request queued across reconnects: a holder that was unreachable when the request was made is asked the moment it appears.

A holder that is entitled to answer but cannot serve the bytes (it evicted them under its storage cap, cleared its downloads, or its retention policy removed them) says so explicitly instead of staying silent, so the requester can move to the next holder or report the true state. This negative answer is sent only after the same entitlement check the bytes themselves require, and only for a file the responder knows: a blocked, unknown or non-entitled requester receives silence either way, because answering "unknown" would let an outsider distinguish a device that holds a reference to a file from one that does not.

A holder encrypts each requested file to a temporary copy on its disk and keeps that copy until the transfer ends. One person, counting all their devices, can therefore have at most 64 files and 408 MB on their way from a holder. A request beyond that waits on the holder until an earlier file has finished, and the holder checks the requester's access again before sending. All copies waiting for data channels, for every requester together, stay under 1,088 MB; once they reach that, further files go through the relay.

On the requesting side a negative answer is accepted only from a device this request was actually sent to; an unsolicited one changes nothing. A claim that the file expired under retention is verified against the requester's own copy of the server's retention setting and the file's own age before the requester marks its own record; otherwise it is treated as an ordinary miss. A member therefore cannot expire another member's file by asserting it. The user-facing result is a card that states which case applies (a request in flight, no reachable holder, a holder that no longer has the file, or a retention removal) rather than a download control that silently does nothing.

---

## 8. Large Files

Hollow sends files up to 34 MB. Every send path refuses a larger file before reading it, and a receiver refuses a file card that names a larger size, whoever sent it. A server's own file limit can only lower this one. Over the relay, a transfer may carry no more bytes than its card names, and no more than 34 MB before its card arrives, even from a device the receiver asked for the file. A direct connection does not see the card, so it caps a transfer at 34 MB; either way the receiver keeps the bytes only if they decrypt and match the file the card names. A vault record for a file over 34 MB is refused, and so is one whose shard count no upload makes, so neither a download nor a repair starts from one. Over either connection, a download takes a shard no larger than its file makes of it, even when the record pins that shard's hash. A device asked for a file over 34 MB that it still holds answers as if it did not have it.

From version 0.16 one kind of file goes past 34 MB: a direct message or Saved messages file that the sender's own storage box takes, a computer they run with `hollow-blobd` on it. The app asks before anything is sent where each large file would go, and only a file whose friend gets files from that box (or, in Saved messages, only the sender's own devices) is sent. Every other large file is not sent, and the app says why: the box is down, full or has a lower limit, this device lacks free space, the file is a photo over 256 MB (too large to clean of its location and camera details), or the friend declined the box, was never offered it, or cannot reach it from outside the sender's network. The same check runs again when the send starts and right before it is signed. A box counts as down once it leaves two status questions in a row unanswered, even if it answered minutes earlier. A large file picked then is refused at once, and the next answer from the box ends that. Such a file reaches other devices as a card without its key or bytes, its bytes come only from the storage box, and a device asked for it answers as if it did not have it, the sender's own devices included. Server channels keep the 34 MB limit.

**Connecting a storage box.** A storage box's key is trusted on first use, and only by the person. Settings asks the box at the address the person typed for its key, has that key sign a status over a fresh random challenge, and shows the key's fingerprint, which `hollow-blobd setup-token` also prints when it is run on the box. The app connects only the key whose fingerprint the person confirmed. That key must have been read within the last ten minutes, and it must sign a fresh status again at that moment. A new box is claimed with its one-time setup token, which never leaves the device. The claim carries only a signature by a key derived from the token, over the box's key, the claiming device and the identity. The box keeps only that key's public half, so whatever terminates TLS for the address learns nothing it could claim the box with. An already claimed box is connected only when the roster it holds counts this device, so another person's box is never taken over. A device restored from the recovery phrase is new to its own box. When the person connects it and the box answers that it does not know the device, the app shows the box the signed statements that admit it, once, and the box checks them against the recovery key it pinned when it was claimed. No setup token is needed. A box that belongs to someone else refuses the request before it is shown any of this. When an address later answers with another key, the app stops using it, shows both fingerprints, and moves to the new key only when the person confirms. The app trusts the key, not the address. A proxy at another address that relays to the person's box passes the same check, and while files stay end-to-end encrypted, that proxy's operator sees metadata and the IP addresses of people who download through it. Friends use someone's box only through an offer they accept, which appears as a note from Hollow in the conversation. A decline is signed so the owner sees it. Whether the link between two people works is read from real downloads and from what each app reports. A friend's app connects to a box only at public addresses, so when the box's name leads into the owner's home network the friend's file card says so instead of promising to try again, and the friend's app tells the owner, whose view of that friend then reads that they cannot reach it. The owner's Settings warns when the owner's own device finds the box at a home network address, without blocking anything, since the same name may lead to a public address from outside. No app checks a friend's box in the background, so its operator sees a downloader's IP address only when that person actually downloads.

**Copying a file to the box.** While a box is connected, the app copies every file its owner sends in direct messages and Saved messages to it, small ones too. A file up to 34 MB can also still come from any device that has it. Only the device that sent a post uploads its file. It keeps no second, sealed copy for that. It encrypts its own stored file again with the key from the post, and every chunk has to match the index the signed post commits to. The queue is kept in the local database, and the file goes up in 16 MiB parts, so an upload that was cut off or closed with the app continues from the parts the box already holds. A copy that cannot go on is tried again after 30 seconds, then less and less often (at most every 30 minutes, longer when the box is full or refuses), and given up after 30 days. Deleting a message for everyone also deletes its file from the owner's box.

A file over 34 MB exists only on the sending device until its copy is done. Quitting Hollow on a computer, or restarting it for an update, therefore asks first while such a file is still being prepared, waiting for the connection or being copied. On Android the copy goes on in the background under a notification with its progress, which the person can stop. The message itself can be signed only once the file is prepared. Until then the card says that the file is being prepared, and a phone in the background also keeps its relay connection. It stays hidden from everyone's presence meanwhile, and the connection closes ten seconds after the message is out, or at once if the send fails. On an iPhone the copy goes on only while Hollow is open. A large file sent there and left before it is prepared goes out when Hollow is opened again. Phones use the box, but connecting, changing or removing one is done on a computer.

The app writes such a send into its encrypted database before anything opens the file, so closing Hollow or a crash doesn't lose the message. The next start prepares the file again from the beginning, and the message keeps its place in the conversation, its caption and its album. This happens at most twice, within 24 hours, and only if the file hasn't changed. After that the card says why the file wasn't sent and offers to try again. A lost connection isn't a failure. If the connection drops while the file is being prepared, the message still takes its place in the chat, like any message written offline, and reaches the friend when the app is connected again. The card's "On your storage box" speaks of the copy only. It doesn't say that the friend has the message. If the app hasn't reached the relay since it started, or the box is down once the file is ready, the message isn't written yet. The card says that it is waiting, and the file goes out when they answer. Deleting the card, or removing or blocking the friend, ends the send. The database entry never leaves the device, so a linked device or a restored backup can't send the file a second time.

**Uploads during a call.** A call never stops an upload to the box, it slows it down. The app takes the speed it measured before the call, subtracts what the call is sending and a reserve (a fifth of that speed, at least 256 kbit/s), and gives the upload the rest. When nothing was measured yet, it starts from a cautious guess. When the call loses more than 2% of its packets, its delay rises sharply or its estimated bandwidth falls by a quarter, the upload's share is halved, and it recovers in small steps once the call does. What got through at that moment also replaces the speed the app had assumed, and is raised again only slowly, so a slow line is not overrun again and again. It is never held under 128 kbit/s on average. All of this is decided on the device from its own call statistics. Nothing about the call is sent to the box or the relay.

**Downloading from a box.** A device downloads a file from the box in ranges of up to 16 MiB and checks each 1 MiB chunk before it decrypts it. What has arrived is stored encrypted under the device's own key. A video can play while the rest of it downloads. An interrupted download continues from the chunks it has, and one nobody resumes is deleted after 14 days. A device never takes a file above its auto-download limit from a box unless the person asks for it.

**The relay has to keep old apps out.** A post whose file is on a box is signed as version 4 (§15.1), which an app older than 0.15 drops whole. An app therefore puts files on a box only while its relay says that it turns such apps away (§12.2). On any other relay the limit stays at 34 MB, box or not.

Hollow Share, the peer-to-peer distribution system that used to carry larger files (chunked, resumable, multi-source, over a STUN-only connection of its own), has been removed. It needed the two peers to reach each other directly, so it failed behind strict NATs, and every peer in a swarm saw the others' addresses. Since 0.16 the sender's own storage box carries larger direct message files instead (above).

An older client may still send share control messages, share connection offers or a file card that names a share. A current client cannot parse the share messages and drops them unread; it judges such a file card by its size like any other, so a card over 34 MB is refused. On the first start after the update, the client erases what Share kept in its data folder (its downloads, cleaned copies of sent media and unfinished chunks), each file together with its at-rest key, and deletes the share records, each share's link key included, from its database. A share download saved to a folder the user picked is decrypted in place, so it stays readable once its key is gone; an unfinished one there is erased.

---

## 9. Vault (Distributed Encrypted Storage)

The Vault provides persistent distributed storage for server files (doesn't include images) using adaptive erasure coding. Every member donates storage. Files are encrypted before erasure coding, so shard-holding members see only encrypted noise.

### 9.1 File Encryption

Files are encrypted **before** erasure coding:

- **Algorithm:** AES-256-GCM
- **Key/nonce:** Random per file, stored in the manifest (encrypted via MLS for the server)

Because the manifest reaches every member of the server, a file posted in a restricted channel (one with its own MLS subgroup) never enters the Vault; it is delivered only to the members who can read that channel. A manifest is accepted only from the member it names as its creator, and never replaces another creator's manifest. If another creator's manifest already describes the same file, the new one is kept only for its own creator's card, until a download shows which of the two is right (below). The restriction is checked again when the upload is ready to leave: if the channel became restricted in the meantime, neither the key nor a shard is sent, and the sender is told to send the file again.

The manifest is sealed to the server's group and waits beside the file's card in the channel's relay cache (§12.13), so a member who was away when the file was posted usually gets both. The cache can still miss it: the owner may have turned the cache off, the cached copy may have expired or been evicted, the group may have moved to a new epoch while the member was away, or a push may already have fetched a post sent more than half an hour after the file. Peer synchronization covers those cases. A member answering a catch-up request sends each file card together with the manifest its creator sent, as long as the asker may read the channel and the channel is not restricted.

A member who joins later pages through the channel's history, so it gets the keys of files posted before it joined along with those posts. Nobody signs a manifest, so a member keeps one received this way only as a candidate for the card it came with, and only if it fits the card the author signed: same author, same post, same channel, a card not yet tied to a file, and for a video the content the card commits to. A card keeps a few candidates, at most one from each member, so a member who sends a wrong one cannot remove or replace another member's. The file's name and type are taken from the card, never from the manifest. A candidate does not tie the card to a file, so the card's download works as it did before until a candidate is proven.

When the person taps Download on such a card, the member downloads it with one of its candidates, the author's own first. If the card has none yet, the member asks another member for the post and downloads as soon as the answer brings a manifest, so one tap is enough. A candidate is used for that card's download and nothing else. The member never passes it on and never judges a stored shard by it. It is proven when it rebuilds a file that card accepts. Only then does the member keep the manifest as its own and tie it to that card, in place of any manifest another creator sent first for the same file. A candidate is dropped when the rebuilt content is right but the key, the size or the file is wrong, or when no member holds any part of the file it names; the next candidate is tried on the next tap. A bad shard only means the shards are requested again, and a failed rebuild deletes only the shards that download fetched. Candidates are deleted with their post or server, when the server's file retention runs out, or once the creator's own manifest arrives. A member that holds a file's card but has no manifest for it asks one member for that post each time the person taps Download: the author first, then a different member each time, ordered by standing. It asks only in a server large enough to use the Vault, and never for a voice message.

A card that names a file it does not commit to cannot block that file for anyone else. When a download meets such a card, the member unties the card from the file, and that one download stops so the person can tap again. A downloaded file is cached by its content ID, so each later download of it is checked again against the cards that name it.

### 9.2 Adaptive Storage Modes

**Small servers (<6 members): Full Replication**
Every file is synced to every member. Simple, reliable. Storage overhead: N× (where N = member count).

**Larger servers (6+ members): Reed-Solomon Erasure Coding**
Files are split into `k` data shards + `m` parity shards. Any `k` of `k+m` shards can reconstruct the original ciphertext. The sender also keeps the whole file on its own device, videos included. That copy is an ordinary stored file, encrypted at rest. The limit on server media (§7.4) never removes it; clearing files or history does.

A shard meant for a member who is offline during the upload never reaches that member, so on a server where half the members are away the shards that did arrive may be fewer than `k`. A download then asks the sender for the shards nobody else could give. The sender makes them again from its copy: the same key and nonce over the same bytes give the same ciphertext, and splitting it again gives the same shards. Before any of them leaves, the sender checks that the new ciphertext hashes to the content ID (§9.3). If its copy has changed, nothing is sent, because that key and nonce must never encrypt a second plaintext.

The sender answers only a member who can read a channel the file was posted in and whom it has not blocked, and only while the post still exists. It checks this when the request arrives and again when the shards leave. One member can have at most 16 shards on their way from one device, whether they travel through the relay or over a data channel, and at most 272 MB of them. The person downloading is told when the sender is offline or no longer has the file. If the sender uses several devices, each one online is asked in turn, once per tap.

A file whose shards or manifest never left still opens the way a file in a small server does, by asking the sender for all of it. The same is true of a file, other than a video, posted while fewer than `k+m` members are online. Its message then names no Vault content, because the copies made for the members online could not be found by someone who was away. Versions before 0.15.3 kept no copy, so files posted by them open only from their shards.

| Members | k | m | Total shards | Tolerance | Overhead |
|---------|---|---|-------------|-----------|----------|
| < 6 | n/a | n/a | Full replication | All but 1 | N× |
| 6-8 | 3 | 2 | 5 | 2 offline | 1.67× |
| 9-15 | 5 | 3 | 8 | 3 offline | 1.60× |
| 16-30 | 8 | 4 | 12 | 4 offline | 1.50× |
| 31-60 | 10 | 5 | 15 | 5 offline | 1.50× |
| 61-150 | 12 | 6 | 18 | 6 offline | 1.50× |
| 151-500 | 16 | 8 | 24 | 8 offline | 1.50× |
| 500+ | 20 | 10 | 30 | 10 offline | 1.50× |

Parameters scale with `log(member_count)`, overhead converges to 1.5×. Computed automatically; no admin configuration needed.

### 9.3 Content-Addressed Storage

Every piece of data is addressed by its SHA-256 hash:

```
content_id = SHA-256(encrypted_data)
```

This provides deduplication, integrity verification, and location-independent addressing. Every member holds a Vault file's key, so authenticated decryption alone cannot tell the real file from bytes a member encrypted under the same key: the ciphertext rebuilt from shards must hash to the content ID before it is decrypted. A shard slot, once filled, is never overwritten by another sender.

A manifest also lists the hash of each shard, so a holder can tell a planted shard from the real one. Those hashes, like the rest of the manifest, are only the word of whoever sent it. A member therefore never deletes a stored shard because a manifest disagrees with it. It sets that copy aside and asks a holder for the shard instead. Once a rebuilt file proves the manifest, the member replaces each stored copy that is not part of that file with the right shard.

A download asks one member at a time for each shard it lacks. A member that says nothing for eight seconds, answers that it does not have the shard, or whose shard has stopped arriving for two minutes, is skipped, and the next holder is asked. The file's sender is asked last (§9.2) and has thirty seconds to answer, since it may have to split the file first. A late answer from the skipped member is refused. A shard whose bytes are on their way is asked of nobody else until they arrive or are refused, so two copies of one shard never race; a refused shard is asked of the next holder at once. Members skipped this way are asked again the next time the person taps Download.

### 9.4 Deterministic Shard Placement (XOR Distance)

Shard placement is deterministic, so all peers compute the same placements independently:

1. `content_id = SHA-256(encrypted_data)`
2. For each shard `i`: `shard_key = SHA-256(content_id || i_as_u16_be)`
3. For each peer: `distance = XOR(shard_key, SHA-256(peer_id))`
4. Sort peers by distance (ascending), assign shard to closest peer with available capacity.
5. Weighted by storage pledge: peers with larger pledges get proportionally more shards.

Any peer can independently recompute placements using the content ID + member list + pledges (all available via CRDT). No central directory needed.

### 9.5 Shard Format

```
[header_length: u32 LE][header JSON][shard data]
```

Header:
```json
{
  "shard_index": 0,
  "content_id": "<SHA-256 hex>",
  "k": 4,
  "m": 2,
  "shard_size": 65536,
  "total_data_size": 250000
}
```

### 9.6 Storage Tiers and Retention

| Data Type | Tier | Default Retention |
|-----------|------|-------------------|
| All files | Standard (1.0× parity) | 365 days |
| Channel messages | Configurable via CRDT | Permanent (default); a server may set a window |

Message retention is forward-only. It removes only messages dated after the policy was set, and on each device only messages that reached it after it first saw the server on version 0.15, so an upgrade never deletes what a member already held. Those kept messages still take deletions, edits and reactions, live or by catch-up. Each member's device prunes on its own, refuses messages inside the retention span that arrive later, and answers catch-up requests only from where the span ends, so members who join later receive only the last N days. If the Owner later lengthens the span or turns retention off, each device fetches the messages its retention removed from members who still hold them. File retention applies to every file older than the window. Both are per-server CRDT settings that only the server Owner may change, and only to the values the app offers (30, 90, 180 or 365 days, or permanent); every member treats any other value as "keep everything", because each member's own sweep deletes by it.

### 9.7 Self-Healing and Rebalancing

Missing shards are not regenerated today. The code for it exists: a coordinator, the second online member by standing so that the work does not fall on the MLS coordinator (§5.3), compares confirmed placements with the members online and plans which shards to rebuild. The plan never starts, because a holder does not confirm a shard that arrives as a stream, and every upload streams its shards.

When membership changes, the coordinator does move shards, but only those of files it uploaded itself, and only the ones it holds. A new placement is computed over the current members, and each shard that now belongs to someone else is sent to that member if they are online.

A download works out the holders from today's member list, so after a server has grown it can ask members who were never given the file. What keeps such a file available is its sender's copy (§9.2) while the sender is online. A file whose sender is away, or has removed it, opens once the reader has `k` of its shards. If the holders online cannot supply that many, the download fails but still takes what they have. The next attempt starts from there, so holders who are never online together can still be enough.

Shards that a download fetched only to open a file are deleted once the file is rebuilt, unless a placement assigns them to this member. If the file has not opened, they are deleted 30 days after the last of them arrived. In each server such shards may take up to 256 MB, or half of the member's storage pledge if that is less. Above that limit, the files that have gone longest without a new shard lose theirs first, and only the most recent file is exempt.

Fetched shards count toward the pledge for as long as they are stored. A full pledge does not stop a download that can gather all `k` shards. It does stop one that could only collect some of them for later.

### 9.8 Recovery Pool Protocol

When a server is dissolved or members are ejected, ex-members can cooperatively reconstruct files using the shards they still hold locally:

1. **Pool formation:** the initiator creates a relay room keyed by a random pool ID and broadcasts a `RecoveryHello` message containing their local shard inventory (manifest IDs + shard indices). Pool messages count only when they arrive in that room, and a transfer plan only from the elected coordinator and only towards pool members.

2. **Inventory exchange:** each joining member sends their own `RecoveryHello` with their local inventory. The pool coordinator (lowest online peer ID) aggregates all inventories.

3. **Transfer planning:** the coordinator computes a transfer plan: for each file, the first member holding sufficient shards becomes the source. Missing shards are assigned as transfers to members who need them.

4. **Reconstruction:** once a member collects `k` shards for a file, Reed-Solomon decoding reconstructs the encrypted ciphertext. Members who were in the server hold the MLS epoch keys needed to decrypt.

5. **Status tracking:** the pool tracks per-file status: fully reconstructable, partially available, or no shards found. Progress is reported as a percentage across all files.

Shard inventories can also be exported/imported as `.hollow-shards` bundles for out-of-band exchange. A bundle carries no proof of who made it, so an import is judged against what the device already holds. For a server the person is still a member of, it adds a file's description only where none is held, only when the description names a current member who sent that file in a channel that may be vaulted, and keeps a shard only when it is the exact piece that description names. For a server the person has left, which is the case bundles exist for, it adds no descriptions and keeps only the shards that descriptions the device already holds for that server name. A bundle that would unpack far past its own size is refused whole.

### 9.9 Storage Layout

- Shards: `~/.hollow/vault/{server_id}/{shard_key}.shard`
- Decrypted cache: `~/.hollow/vault_cache/{content_id}.{ext}` (counted in the device's server media limit, §7.4)
- Full-replication files: `~/.hollow/files/{file_id}.{ext}`

---

## 10. CRDT Synchronization

Server state (channels, members, roles, settings) is replicated across all members using **Conflict-free Replicated Data Types (CRDTs)**.

### 10.1 Hybrid Logical Clock (HLC)

All CRDT operations are timestamped with a **Hybrid Logical Clock**:

```
HlcTimestamp {
    physical_ms: u64,   // wall clock (milliseconds since epoch)
    counter: u32,       // logical counter for same-millisecond ordering
    actor: String,      // master peer ID of the author (tiebreaker for simultaneous events)
}
```

Properties:
- Monotonically increasing per device. The devices of one identity share its master ID as actor, so since 0.13 each device mints its counters in a lane of its own, fixed by a hash of its device ID, and two of them never mint the same timestamp.
- Causally consistent: if event A happened before event B, A's HLC < B's HLC.
- **Clock drift protection:** Updates more than 5 minutes ahead of local time are rejected.
- Deterministic total order via `(physical_ms, counter, actor)` tuple.

### 10.2 Operation Format

```
CrdtOp {
    server_id: String,
    hlc: HlcTimestamp,
    author: String,         // master peer ID of the originator
    payload: CrdtPayload,   // the actual mutation
    auth: CrdtAuth,         // Ed25519 signature + public key binding the op to its author
    dev: Option<DevProof>,  // since 0.14: the writing device and its signature
}
```

Every operation carries an Ed25519 signature over its canonical form (`server_id`, the HLC, `author`, and `payload`) together with the signer's public key. The `author` is bound to that key, not to whoever relays the operation, so a member can legitimately forward another member's signed operation and the receiver still attributes it correctly. Since 0.14 an operation also names the device that wrote it, with that device's own signature over `hollow-crdt-dev1:` and the same canonical form, and its HLC counter must sit in that device's lane (§10.1). The master signature says which person wrote it; the device proof lets every replica check that the device was still one of that person's (§10.6). A proof that fails to verify counts as absent.

### 10.3 Payload Types

| Category | Operations |
|----------|-----------|
| Server | ServerCreated, ServerRenamed, ServerSettingChanged (includes retention settings), ServerDeleted |
| Authority | ServerCheckpoint (the owner's signed base, §10.6), JoinKeySet (the invite key, §12.16), JoinLock (§12.16), DeviceRetired, SettleSign and FloorMark (removing a device, §10.6) |
| Channels | ChannelAdded, ChannelRemoved, ChannelRenamed, ChannelVisibilityChanged, ChannelPostingChanged, ChannelPublicChanged, ChannelVisibilityLabelsChanged, ChannelPostingLabelsChanged, ChannelGrantSet, ChannelGrantRevoked, ChannelSlowModeChanged, ChannelMediaOnlyChanged, ChannelVoiceChatChanged, ChannelLayoutUpdated |
| Members | MemberAdded, MemberRemoved, MemberBanned, MemberUnbanned, MemberMuted, MemberUnmuted, NicknameChanged, TwitchUsernameChanged |
| Roles | RoleChanged (owner/admin/moderator/member), RolePermissionsChanged |
| Labels | LabelCreated, LabelDeleted, LabelUpdated, LabelAssigned, LabelUnassigned (cosmetic vs access labels, §11.1) |
| Emotes and stickers | EmojiAdded, EmojiRemoved, StickerAdded, StickerRemoved (metadata only; see Custom Emotes below) |
| Messages | MessagePinned, MessageUnpinned, PinnedPostAuthor (sent with a pin, it names who wrote the pinned post, so another member's message under the same id is not shown as the pin) |
| Storage | StoragePledgeChanged |

### 10.4 Conflict Resolution

**Last-Write-Wins (LWW)** per key, ordered by HLC timestamp. The HLC ordering (physical time, logical counter, author id) is total, so any two distinct writes have a deterministic winner and every replica converges regardless of apply order.

Authorization and conflict resolution are deliberately separated: **whether** a write is accepted is decided by the permission gates that validate the operation's *author* at every ingesting node (Section 11); **which** accepted write survives a conflict is decided purely by the HLC. Author role does not influence the merge; the latest authorized write wins. (Earlier versions resolved register conflicts by author-role priority, which made any value written by a higher role permanently immutable to lower (but still authorized) roles, and made convergence depend on each replica's possibly-stale view of the role map. Role rank is still carried on the wire for compatibility, but is not a merge input.)

### 10.5 Synchronization Protocol

When two peers connect:
1. Each sends a **range digest** of the operations it holds: for each of a few time ranges of its log (about log2 of the number of operations), a count and a fingerprint keyed by a salt the asker picks, so no author can mint operations whose fingerprints cancel.
2. A range that differs is sent whole when the answerer holds few operations in it, or split into smaller ranges that are compared again, for at most six rounds. Since 0.14 this is the only form. The older per-author **state vector** (the latest HLC timestamp seen from each author), which can lose operations, is read only for a server with an older 32-character id whose replicas hold no owner checkpoint yet, and even there it serves the operation log only to members.
3. Deltas are transmitted as batches of `CrdtOp` values.
4. Both peers converge to the same state.

This is idempotent: applying the same operation twice has no effect. Peers can sync with any other online member; there is no single source of truth.

**Forward compatibility.** Synchronization batches are parsed tolerantly: each operation in a batch deserializes independently, and an operation whose payload type is unknown to the receiving client (introduced by a newer client version) is skipped rather than failing the batch. Without this, a single unrecognized operation would prevent an older client from ever converging with a server whose members use newer features. Skipping alone would lose such an operation for good once the client upgrades, because deltas are cut per author by newest timestamp and a later operation from the same author hides the gap. So an operation the client cannot read whole (an unknown type, or a known type carrying a newer field it would drop, which then fails its signature when re-serialized) is kept: a member-signed one is stored raw, bounded per server and fair per author, and the next build re-reads it locally at start and folds it in. What could not be kept, and every server once per release that adds this mechanism, is marked for a whole-log fetch from one member at a time, in paged and rate-limited answers that count only from the asked device under that ask's nonce. A responder that is itself marked says so, and the mark then clears only after two distinct identities have answered. The operation log is restored in fold order after a restart, so a restarted replica judges a late operation at its own point exactly like one that never restarted.

**Operation-log persistence.** Every merged operation is persisted to the local encrypted database, not held only in memory. A member that joined purely by synchronizing must be able to serve the full operation history to future joiners after a restart.

**State snapshot on join.** Because operation logs are compacted past a threshold and cannot be trusted as a complete reconstruction source, a join is preceded by a **server-state snapshot** sent ahead of the operation-log delta (the WebSocket transport is FIFO). A joiner adopts the snapshot only while its own join is still pending, and clamps any future-dated timestamps inside it to the local clock-skew window so a poisoned register cannot outrank later honest writes; an established member never lets a peer overwrite its state. The operation deltas that follow are each signature-verified and merged on top. The snapshot is a convenience for the joiner alone, trusted only during that peer's own pending join; other members validate the joiner's later operations against their own state. It carries no authority beyond the owner's role: roles, bans, mutes, grants and public flags come only from the signed operations that follow it.

**Replicable deletion.** Server deletion is a replicable `ServerDeleted` tombstone operation rather than a one-shot command. The deleting node retains the server shell and operation log so it can serve the tombstone to members who were offline at deletion time; those members reconcile on reconnect through the same grow-only synchronization path. The tombstone is honored only if authored by the server owner, checked against the receiver's own role map.

### 10.6 Security

CRDT operations are validated on receipt, in order, before any state change:
- **Signature.** The operation carries an Ed25519 signature over its canonical form and the signer's public key. The receiver rejects it unless that key derives the claimed `author` and the signature verifies. Authorship is thus bound to the key, not to the transport sender, so forwarding another member's signed operation is legitimate while forging one is not. An unsigned operation is refused; there is no tolerance path.
- **Clock bound.** An operation whose timestamp is beyond the clock-skew window ahead of the receiver's own clock is refused, so a far-future timestamp cannot lock a last-write-wins register against every later honest write.
- Permission checks ensure the author has the required role for the operation type (e.g., only admins+ can change roles); creating a server is accepted only for a server that has no owner yet.
- A member's *own* voluntary departure (`MemberRemoved` where the removed peer equals the author) is always allowed, bypassing the kick-permission check.
- Unauthorized operations are rejected and logged.

**The fold and its anchor.** A server's state is not a set of registers each peer edits in place. It is every operation the replica holds, folded in HLC order, each judged by the checks above against the state just before it, so two replicas holding the same operations reach the same state whatever order they arrived in. The fold starts from an anchor that names the owner, who never changes. The anchor is either a 40-character server id that is a hash over the founder's identity or, for an older server, the owner's signed checkpoint, which the invite link pins.

**Checkpoints.** The owner now and then compacts the log into a signed `ServerCheckpoint` of the state it holds. Up to 0.13 a checkpoint replaced everything at or below its clock, so an operation the owner had not seen yet, such as a leave from a phone that was offline or a member admitted by another member, was lost on every replica that moved to it. Since 0.14 a checkpoint is a base, not a replacement. Every element of the state carries the clock of its newest write, an operation the base already decides drops at the door, and every other operation folds on top of the base in HLC order, judged by today's rules. Rival checkpoints from two owner devices converge on one base, two different operations at one author and clock keep the lower hash on every replica, and what the base does not decide sits under a byte budget shared fairly between the members who wrote it. An operation may be at most 1 MiB, a checkpoint 16 MiB. Since 0.14.3 the owner also checkpoints a server soon after its first change, then at most hourly while its members, roles, channels or settings change, so members hold a recent base when a recovery begins. It never checkpoints while one of its own recoveries is still settling.

**Limits on server state.** Every list that members can grow has a limit, so a server's state, and every checkpoint the owner writes of it, stays under the 16 MiB a checkpoint may hold. A server holds at most 500 channels and 100 labels. It remembers at most 1,000 channel ids and 200 label ids, deleted ones included, and until a later release learns to forget deleted ones, a server that reaches either number makes no new ids of that kind. It keeps at most 50 emotes, 50 stickers, 50 pins in a channel, 1,000 pins in all and 2,048 channel grants. A member holds at most 16 labels at a time and 20 over the life of their membership. Only 12 of those 20 can be labels the member picked for themselves, so staff keep room to give them an access label. A server, channel, category or label name has at most 100 characters, a nickname 64 and a Twitch name 25 bytes. The channel list has at most 700 entries. The app counts characters the way the server does, so an emoji built from several characters counts as several. A setting must be one this version knows, with a value no longer than that setting allows, so a setting a newer version adds is refused until the member's app updates. A removal must name something that is there, an unban a ban in force and an unmute a mute in force. A kick, ban or mute must name a well-formed identity, and a kick or mute one the server has a record of. Each moderator or admin may hold at most 64 bans of identities that never joined, and all of them together 2,048; the owner has no such limit. For each stay, a member's record names at most 4 members who let them in and one leave or kick that ended it. Past a limit the operation is refused at its place in the fold, so every replica refuses the same one, and nothing older is pushed out to make room. If a checkpoint ever stops fitting, the owner's devices are told once a day.

**What a checkpoint forgets.** Each regular checkpoint the owner writes carries a floor 90 days behind its own clock. A change to a channel, the channel list, a pin, a label or its assignment, an emote, a sticker or a channel grant dated at or below that floor is decided by the checkpoint and never folds on top of it, so a copy that arrives that late cannot bring back what the checkpoint holds as removed. A change that reaches a replica more than 90 days late is lost for the same reason, a restriction included, which the project accepts. The checkpoint also forgets all but the newest 5 removed pins of each channel and the newest 100 removed emotes and 100 removed stickers, and a late addition older than the newest one it forgot is decided the same way. These counts never decide a removal, so an admin who adds and removes things on purpose can cost someone at most a late emote, sticker or pin. A checkpoint written while a recovery settles moves no floor, and a 0.15 checkpoint forgets no channel, label or grant history.

**Device proof and the cut.** Every device of a person holds the master key, so a master signature alone cannot tell a current device from a removed or stolen one. Each operation is therefore also judged by its device proof (§10.2) against the author's roster. It counts when the device that wrote it is one the roster counts, by the same walk the relay uses (§3.2). This applies once a server has passed its cut, which is in force on a replica as soon as it holds a 0.14 owner checkpoint or a founding operation that commits to the owner's recovery key. After the cut, an operation from a device that is not counted folds only where the base already decides it, whatever date it carries. An operation refused only because its author's roster has not arrived is parked and judged again when the roster lands, and the member asks someone of another identity for it. Rosters travel member to member during sync, inside Olm, so a member holds the rosters it needs to judge.

**Removing a device from server history.** Retiring a device (§3.6) writes a `DeviceRetired` record into each server, naming the window of what the remover folded from it, so its past stays valid after the cut. The window for the device's channel posts ends at the moment of removal, or at its newest post the remover holds if that is later. A remover cannot prove it holds every post of a server, so a window that ended earlier could shut out real posts it never saw. For a lost or stolen device the person gives the time they last had it, and only what came before keeps counting. If it was an owner's device, an owner device that holds the server settles the server from its own records; a person whose only device was stolen recovers each server from what members witnessed before that time. The new device finds the servers it owns through its friends. A friend never names an invite key a lost device set, so the new device fetches such a server from that friend directly. A member whose view of the server has not yet caught up with the recovery waits to answer until it has. If no member that answers remembers how the server looked, the server waits for one that does instead of starting over empty. Until the restore lands, members let nobody new in with an invite key the lost device set. A key set before the recovery, or before the lost device was removed, admits nobody new either, since the lost device knew it. Members and the owner's own devices both hold to this, and it does not end when the wait does. Only a key the owner sets afterwards admits again. A request made with an older key waits for an answer, so invite links shared before the loss stay paused until the owner resets the link or the restore does. The owner's devices say so in the server's access settings and in the invite dialog, next to a button that resets the link. Other members are told the links are paused and are shown no link to hand out, since only the owner can reset it. The restore itself sets a new invite key and join lock, and it drops anyone let in after the recovery began with a key from before it. While the restore waits, members hand the invite key, a join lock's door and a checkpoint only to members let in by a device that still counts, so a member the lost device let in gets none of them until the restore lands. Nor does anyone let in after the recovery with an older key, and the owner's devices hold these back from such a member too. The server stays open to newcomers those members invite. The restore replaces any key set while it waited and sends the new key only to the members it keeps. The key, the door and checkpoints travel in the server's MLS group only when every device in it belongs to a member that may have them; otherwise each such member gets them over its own Olm session, never over the members' direct WebRTC mesh. If it was a member's device, the member's devices limit the retirement to that time, and an owner device reverts what the lost device wrote. It does that on its own only for what the member could still write and for channels the device made public after that time, and for the rest only after the owner confirms on the server's Lost devices page. While a recovery is under way, members keep the server as they held it when they heard of the recovery and evict no member and no MLS leaf, and a strip in the server's chat tells owners, members and the person recovering what is pending. This holds on a server with no checkpoint too. During that hold a member the restore will drop looks, on its own device, exactly like one it will keep, so the app does not guess. It shows the server as waiting to learn whether the person is still a member, with no posting. An owner device tells each member the restore left out, in a message it signs, and answers a member that asks. The member accepts it only from an owner device, for this recovery and naming the lost device, and then shows that it may no longer be a member. The message never removes a member its own copy still counts. A Leave while waiting sends nothing until the answer comes. If the restore keeps the member, the leave goes then, and if not, the server just drops. An owner on an older version never answers, so such a member keeps waiting until it leaves. When a recovery or a removal stops a device from counting, each replica keeps counting exactly what it already held from that device until the recovery settles it or a retirement names it, and nothing the device writes afterwards counts. A replica that was closed when the change arrived does the same when it starts.

**A leave that lands.** The leaving device keeps its signed leave, the server's room and its door until the owner's answer shows the membership closed, and hands the leave over again whenever an owner device comes online (at most 32 leaves, each for at most 30 days, across restarts). A sibling that hears its own identity's leave ends any join it was only told about, never one the person asked for. A rejoin is stamped past the member's last leave or kick and names the one that ended its last membership, so a clock running ahead, whether the member's or the kicker's, neither blocks the rejoin nor lets an earlier leave end it. If the stamp runs ahead of the member's own clock, the signed ask also names the member's own leave and when the ask was made, so an ask made before a later leave by the same member brings nobody back, whoever writes the admission. A device that hears it was kicked keeps the kick, so a member that missed it cannot answer that device's rejoin with the membership the kick ended.

**New members each day.** A server lets in at most 500 brand-new identities a day by default, counted on the server's own clock from 0.15 on, and the owner can set any number from 1 to 5,000. Returning members and a person's other devices never count. A member answering a request over the day's limit sends nothing back and keeps nothing of it. The person asking still sees the request as waiting, and their app asks again later on its own. The first wait is random, up to 15 minutes, and each later one may be up to twice as long, at most 6 hours. Meanwhile the request stays in the relay's join buffer for members who come back online. The owner's devices are told, at most once a day, that people are waiting, so the owner can raise the limit or reset the invite link. Someone who has already been a member 32 times is let in only by a moderator, an admin or the owner. A member who gets such a request leaves it to staff while one is online, and otherwise tells the person asking that a moderator or the owner can still let them in. In 0.15 the members answering join requests apply both limits. The shared state applies them only once no 0.14 app can connect, because a 0.14 member lets people in past them and refusing that in the fold would split the server's MLS group. Until then a modified app can ignore them too.

**Multi-device note.** Membership entries are keyed by **master** identity (§3), while MLS leaves and transport peer IDs are device-keyed. All role and membership checks resolve a device ID to its master before comparing, so one person is one member regardless of device count, and an authorization check against a device ID never silently fails to match.

### 10.7 Custom Emotes and the Asset Rail (Content-Addressed Asset Replication)

Custom emotes are small images usable inline in messages and as reactions. Their design extends the CRDT model with a content-addressed asset layer, the *asset rail*, that also carries the other media kinds built on it (server banners, animated server icons, stickers, GIFs, avatar frames, and animated profile media), which differ only in their size bounds:

- **Metadata and bytes are separated.** The replicated CRDT entry (`EmojiAdded`) carries only a name and the SHA-256 hash of the processed image. The image bytes never ride CRDT operations, message envelopes, or relay buffers.
- **Bytes replicate on demand, peer-to-peer.** A client that must render an unknown hash requests it from a single source: the message sender's devices (direct messages) or one online server member (channels). Any member holding the bytes can serve them: content addressing makes every copy equally trustworthy, because the receiver recomputes the hash (and enforces format and size bounds) before caching. A tampered or substituted image simply fails verification and is discarded.
- **Only requested bytes are accepted, at the requester's own bounds.** A receiver records, at request time, which hashes it asked for and what kind of asset each was requested *as*; an arriving bundle is accepted only for those hashes, with the size ceiling taken from the locally recorded kind. A peer can neither push unsolicited blobs into another client's store nor smuggle a large blob past a small kind's bound; the sender has no say in which limit applies. Reply bundles are additionally bounded in total size on the serving side. A missing asset remains a standing request until its bytes arrive: the requester re-asks reachable holders as they appear, one at a time under a per-connection bound, and a holder that lacks the bytes says so, so a token that arrived while its holder was away renders once any holder is online again. A negative answer, or refused bytes, moves the request to the next holder only when it comes from the holder that was asked.
- **Wire form degrades gracefully.** An emote appears in message text as a compact token containing its name and hash; a client that predates the feature renders the token as text, and reaction strings accept either a short Unicode emoji or a well-formed token, and nothing else.
- **Third-party catalogs are authoring-time only.** Assets may be imported from an external catalog (FrankerFaceZ for emotes, KLIPY for GIFs and stickers), but each catalog is browsed exclusively through a Hollow-operated caching proxy, and only by the person actively choosing an asset. Search text travels in the request body (never a URL, so it cannot appear in standard access logs), carries no Hollow identity, and is cached anonymously server-side; the proxy's requests to the catalog provider carry a random single-use identifier, so the provider observes an unlinkable query stream originating from the proxy, never a user's network address or search history. The proxy source is published in the public repository, making these properties auditable. At import the image is re-encoded and content-addressed; from then on it replicates purely peer-to-peer. **A message recipient never makes an HTTP request to render an emote or GIF.** The external service learns nothing about who views which assets, or that a conversation exists at all, and cannot alter an asset after import (the hash pins the bytes). The residual exposure sits at the proxy's own hosting layer rather than at the catalog provider: cached media is addressed by asset identifier in the request path, so a server-level access log can associate a network address with which assets it previewed or imported. Search text is not exposed this way, being carried in the request body. A user who considers that residue unacceptable can point the client at a proxy of their own: the endpoint is a single configurable base URL, and the proxy source is published. A second, distinct opt-in exists for GIF search: a user may supply their own catalog credential, after which the client queries the provider directly and the proxy is bypassed entirely. This is an exchange rather than an improvement, and the interface says so plainly: the provider then observes that user's own network address and every query they make under one durable credential, which is precisely the correlation the shared proxy prevents. It is off by default, and the invariant above is unaffected in either configuration: the catalog is still reached only at authoring time, by the person choosing the asset, and a message recipient still makes no HTTP request to render one. Media the client will fetch in this mode is constrained to an explicit, user-visible list of permitted hosts, so a compromised or altered catalog response cannot redirect the client to an arbitrary origin. The client holds browsed previews in memory for the session only and never writes them to disk, so a device retains no record of what was searched or previewed beyond the assets actually imported.

Server emote sets are capped and gated by a dedicated permission bit (§11.2); names and hashes are grammar-validated at every ingest path so the emote registry cannot be used to smuggle markup or oversized data into clients. Server sticker sets ride the same permission bit, the same caps-at-both-ends rule, and the same validation, including their pixel dimensions, since a sticker whose dimensions fall outside the token grammar could not be rendered by any client and therefore has no reason to replicate. A sticker's registry key is its content hash rather than a name: unlike an emote, which is typed as `:name:` and so requires a unique name, a sticker is only ever chosen visually, so its name is a non-unique label and its identity is its bytes.

**Server banners** follow the same separation: the replicated server state carries only the banner's hash (a `MANAGE_SERVER`-gated setting), and members pull the bytes over the rail like any other asset. The one place a banner is shown to non-members, the pre-join public-server browse, receives a small, still, size-bounded thumbnail generated from the banner, never the full asset, and the receiving client independently enforces that bound before display.

**Animated server icons** apply the split retroactively to a field that predates the rail: the small still icon remains inline in replicated server state (older clients and pre-join surfaces keep working unchanged), while an animated upload additionally publishes only the hash of a size-bounded animated variant, whose bytes ride the rail under the same requested-only, receiver-verified rules. Animation never rides state snapshots, sync frames, or pre-join wire paths.

**Avatar frames** extend the same separation to a *personal* profile, where the pressure runs the other way. A profile update is pushed to everyone who synchronises with its owner, so any decoration carried inline is paid for by every recipient whether or not they ever look at it. The profile therefore carries only a short identifier: either a procedurally drawn built-in, which costs nothing on the wire, or the hash of an uploaded image whose bytes travel the rail on demand and are the first thing evicted under a client's own cache bound. The identifier is validated on ingest against exactly three permitted shapes, and an unrecognised value is treated as absent rather than as a clear, so a malformed field from a future client cannot erase what a recipient already holds. That validation is not cosmetic: the field is whatever the sender put there, and it is used to key a network request, so an unconstrained string would let a sender direct a recipient's fetches.

**Animated avatars and banners follow the frame's reasoning to its conclusion.** They were the
last profile media whose bytes travelled inline, and they are the costliest case of the pressure
described above: an animation is an order of magnitude larger than the still it replaces, and it
was pushed in full to every peer on every reconnection, whether or not that peer ever rendered
it. The profile now carries a *still* image and, separately, the hash of an animated variant. The
still is what a recipient sees by default and what a client predating the split still receives, so
nothing degrades to a blank; the animation travels the rail on demand and is evictable like any
other asset, so a recipient who never opens a profile card never pays for its animation, and one
who evicts it loses motion rather than a face. The hash is validated on ingest exactly as the
frame identifier is, for the same reason: the sender chooses it and it keys a network request.
Since 0.12 the frame and both animation hashes sit inside the profile signature with every other
field, so nobody but the profile's owner can swap one decoration for another.

A consequence worth stating plainly: because the still and the animation are separate objects
with separate lifetimes, a recipient's view of someone's avatar can be *behind* in motion while
being current in identity. That is the intended trade. Identity is what the signature covers and
what arrives with the push; motion is decoration, and decoration is what a bandwidth or storage
bound should be allowed to shed first.

**Name colours.** Since 0.14.1 a person can choose the colour of their own name, either one colour or a gradient of two or three. It travels in the profile as a short versioned string. The field sits outside the profile signature, because adding it there would break that signature for every client released before it. It carries its own signature instead, made with the identity's master key over the field and the exact profile it travels with, so a colour can never be moved onto another version of the profile. A receiver applies the field only under that signature, so whoever carries a profile cannot change someone's colour or quietly remove it, and that includes a member who passes on the profile of someone who is offline. An unsigned or altered field leaves what the receiver already holds. A colour that comes with an older profile than the one held is never applied. A signed value this build cannot draw, such as a later format, shows as the default colour rather than leaving the old one in place, and a member who passes the profile on forwards that value unchanged if it is 256 bytes or less. A longer one is not passed on, so someone who hears the profile only that way keeps the old colour until the person's own update reaches them. Two devices that receive the same profile with two different colours keep the same one. On screen the chosen colour keeps its hue and saturation. Its lightness moves only when the pick would be hard to read on the viewer's theme, and only as far as that takes. The viewer's own accent colour plays no part, so everyone sees the same colour. Each person can turn chosen colours off for their own screen.

**Sticker packs are distributed as files, and there is no directory.** A personal collection of stickers can be exported as a single signed archive and shared the way any other file is shared: sent into a conversation over the ordinary encrypted transfer path. There is deliberately no pack link, no catalog, and no discovery surface, and the reason is structural rather than stylistic: the network has nowhere to host bytes. A server invitation works because the link carries only an identifier and the join happens over the relay into a room the inviter already occupies; a pack has no such room behind it, so any URL form would require either serving arbitrary strangers from the author's own node (a discovery and reachability surface the design refuses) or a central content host, which the architecture does not have. Distributing a file is also the more private primitive of the two: a live subscription to someone's collection would tell its author who had adopted it and let them push new bytes to those people later, whereas a file is a one-time copy that establishes no ongoing relationship in either direction.

The archive is treated as wholly untrusted on import. Each image is keyed by the hash the importer computes rather than the one the manifest claims, and an entry whose bytes disagree is rejected; the displayed dimensions are re-derived from the decoded image rather than read from the manifest, since those values feed the message token that later lays the image out; and format, pixel and byte bounds are re-checked before any decode. Before any of those checks, the archive is bounded by what it unpacks to: the file, its manifest and each image have a ceiling, and the collection as a whole has one budget, counted in the bytes the archive yields rather than the sizes it declares, and its index may list no more entries than a full collection holds, so a small file can no longer make the device unpack or index far more than its own size. The card that names a received collection in a conversation reads one collection at a time, each once, and says that it cannot be opened when it fails. Nothing is re-encoded: a sticker's identity is the hash of its bytes, so a transcode would mint a different identity and orphan every message already sent against the original. The author's signature covers the collection's name and every entry's hash and dimensions in order, but it is **attribution only**: it never gates the import, and its absence or failure withholds the byline rather than rejecting the pack. There is no authority that could say who may author a collection, and the format does not pretend otherwise.

---

## 11. Authorization and Permission Model

### 11.1 Role Hierarchy

Hollow implements a **two-layer role system**:

**Power roles** (4 functional tiers with immutable hierarchy):

| Role | Priority | Default Permissions |
|------|----------|-------------------|
| Owner | 3 | All permissions |
| Admin | 2 | Manage channels, manage roles, kick members, send messages, read messages |
| Moderator | 1 | Kick members, send messages, read messages |
| Member | 0 | Send messages, read messages |

**Labels** (unlimited) come in two kinds, distinguished by a per-label `access` flag:

- **Cosmetic labels**: tags with a name and color that any member may add to or remove from themselves. They grant nothing on their own. A channel's label gate (§11.4) may name one, and the channel is then opt-in: every member can pick the label and join, or drop it and leave.
- **Access labels**: labels staff hand out, for channels that stay closed until staff let someone in. They are never self-assignable: assignment requires the `MANAGE_ROLES` permission, and this is enforced identically at the authoring node and at every ingesting node through one shared predicate, so the two gates cannot diverge. A label-update operation carries its access flag as an optional field where *absent means preserve*: a client predating the flag can recolor or rename a label but can never silently demote an access label back to self-service.

### 11.2 Permission Bits

Seven permission bits control access:

| Bit | Permission | Effect |
|-----|-----------|--------|
| 0 | `MANAGE_SERVER` | Server-level administration |
| 1 | `MANAGE_CHANNELS` | Create, rename, delete channels |
| 2 | `MANAGE_ROLES` | Edit role permissions, assign roles |
| 3 | (unused) | Reserved (formerly `MANAGE_INVITES`, removed) |
| 4 | `KICK_MEMBERS` | Kick and ban members |
| 5 | `SEND_MESSAGES` | Post messages in channels |
| 6 | `READ_MESSAGES` | View channel content |
| 7 | `MANAGE_EMOTES` | Add and remove custom server emotes |

Default permissions per role can be overridden via `RolePermissionsChanged` CRDT operations. Custom permission sets are stored as LWW registers; authorship of the override is validated by the permission gates at every ingesting node (`MANAGE_ROLES`), and conflicting overrides resolve by HLC timestamp (Section 10.4).

### 11.3 Tier-Gated Permission Editing

Permission editing follows strict hierarchy enforcement:

- A member can only modify permissions for roles **below** their own rank.
- A member cannot assign a role **equal to or above** their own rank.
- The Owner role's permissions are immutable.
- Kick/ban operations follow the same hierarchy: a member can only kick/ban members of lower rank.

### 11.4 Channel Access Control

Each channel has two independent access control settings, stored as CRDT values:

**Visibility** (who can see the channel):
- `Everyone`: all server members
- `ModeratorPlus`: Moderator rank and above
- `AdminPlus`: Admin rank and above
- **Label gate**: a set of label identifiers, of either kind (§11.1); when non-empty it replaces the tier ladder: the channel is visible to holders of *any* listed label, plus Admins and the Owner implicitly. Only a label that still exists counts. A deleted label's identifier stays in the gate until an admin changes it, and it admits nobody, so a gate left with no labels admits Admins and the Owner only. The identifier cannot be assigned again unless a label is created under it anew, and that label brings back none of the old assignments

**Posting** (who can post in the channel):
- `Everyone`: anyone with `SEND_MESSAGES` permission
- `ModeratorPlus`: Moderator rank and above
- `AdminPlus`: Admin rank and above
- **Label gate**: same semantics as the visibility label gate

For interoperability with clients that predate label gates, turning a gate on also stamps the corresponding legacy tier to `AdminPlus` in the same authoring sequence (the two operations share one node's hybrid logical clock, so every replica converges on the same combined state regardless of arrival order). An older client drops the unknown gate operation but honors the stamp, so a gated channel *fails closed* (hidden from non-admins) rather than open.

**Temporary access grants.** A holder of `MANAGE_CHANNELS` may grant an individual member time-boxed access to one channel (visibility and posting; server-wide mutes still apply). Each grant is a last-writer-wins register keyed by (channel, member) carrying an expiry timestamp, with a sentinel value meaning *until revoked*, the same replication shape as timed mutes. Expiry is evaluated lazily by the access predicate, so access ends the moment the deadline passes with no revocation message required; a periodic sweep then performs the cryptographic consequence, removing the member's leaf from the channel's MLS subgroup and re-keying the remaining members. Grants were chosen to be time-based rather than presence-based deliberately: in a distributed system presence is per-relay and transient, and keying access to it would churn group membership on every reconnect.

The full visibility predicate is therefore evaluated in order: Owner always; an unexpired grant; the label gate (Admin-and-above implicit, or any listed label held); otherwise the tier ladder. All evaluation collapses a device identifier to its master identity first.

### 11.5 Enforcement Model

**Cryptographically enforced** (Rust backend):
- Channel visibility (restricted text channels): a text channel with a restricted tier *or* a label gate is encrypted under its own MLS subgroup (see §5.2). Only members passing the full visibility predicate (tier, label gate, or unexpired grant) are subgroup members and hold the key; everyone else never receives a decryptable copy. This is a confidentiality boundary, not a UI filter. Subgroup membership is re-reconciled on every event that changes who qualifies, including label assignment/removal/deletion, grant issuance/revocation, and grant expiry. The same predicate gates every path that serves stored channel content or replicates its files (history sync and sync probes, file requests, small-server full replication): a peer asks the channel ladder, membership first, before answering, because the subgroup covers live frames and backfill is a separate path that used to answer any member of the server.
- Message sending: `can_post_in_channel()` checked before broadcast. Unauthorized messages are rejected with an error.
- Role changes: hierarchy validation prevents privilege escalation.
- Kick/ban: rank check prevents members from kicking peers of equal or higher rank.
- CRDT author verification: the `author` field must match the key that signed the operation (§10.6), never whoever relayed it.

**UI-filtered / authorization-only** (not a confidentiality boundary):
- Channel posting restrictions: enforced server-side (`can_post_in_channel`) as an authorization gate and reflected by disabling the input bar, but posting is not a confidentiality property: a posting-locked member can still read a channel it can see.
- Sidebar filtering of `Everyone` channels: cosmetic ordering/grouping only; those channels carry no confidentiality restriction.

**Scope:** restricted *voice* channels derive their SFrame media key from the channel subgroup's `export_secret`, so non-qualifying members cannot decrypt restricted-channel media; joining a restricted voice channel is additionally rejected when the member's role fails `can_see_channel`.

### 11.6 Public Channels (Removed)

Public channels were removed in 0.14.4. They were the one part of a server that people outside it could read. Their posts crossed the relay as signed plaintext, anyone in the server's room could read them, and the project's website showed them to anyone holding the server's identifier. A channel that was public is now an ordinary channel. Its members and history stay, and new posts, edits, reactions and files go through the server's MLS group like any other channel. A community that wants to stay open shares an open invite link, and everything inside stays end-to-end encrypted.

A client older than 0.14.4 may still send public posts, edits, reactions and deletions, and the old guest requests. A current client drops each of them before any handler reads it, so nothing in them is stored or shown. Posts an older client sends to a formerly public channel therefore reach only other older clients until those update.

Older clients can also still leak. A 0.14 client that holds a channel as public keeps answering guests' requests for it in the clear through the relay, and that includes the posts and files current clients sent over MLS. So current clients close each such channel with the same `ChannelPublicChanged` operation a 0.14 client wrote when an admin turned the switch off. A 0.14 client keeps whichever of an opening and a close is newer, so the close is dated after the newest opening the current client knows of. Each member who may manage channels writes it from one caught-up, on-screen device, once per opening, so a member still on 0.14 cannot hold it up. Older clients apply the close and stop serving the channel. Turning the flag off is the only form of that operation a current client accepts, and an owner's checkpoint carries the flag forward only until the owner's client has applied the close. A 0.14 client serves the channel until the close reaches it. If a 0.14 admin turns the switch back on, current clients refuse that operation and never pass it on. They close the channel again once an admin's current client sees the reopening. The flag still parses in stored server state, and no access, sending or serving rule reads it.

### 11.7 Moderation Primitives

Hollow provides three moderation controls, all carried as signed CRDT operations subject to the same author verification and rank checks as role changes (§11.3):

- **Member mute (timed or permanent):** a server-wide read-only state, keyed by the target's master identity so it covers all of their linked devices. The mute record stores an absolute expiry timestamp (a sentinel value denotes permanent); expiry is evaluated lazily at enforcement time, requiring no timers or follow-up operations. Issuing a mute requires kick permission and strictly higher rank than the target. A mute suppresses every content-authoring action: new messages, file posts, message edits, and reaction additions. Removing one's own content (deleting a message, retracting a reaction) is never blocked, so a mute cannot trap a member's content in place.
- **Per-channel slow mode:** a minimum interval between posts per member, evaluated against the sender's own signed message timestamps. An album counts as one post: up to ten files that one author signs under the same album identifier, all sent within 15 minutes, in whatever order they arrive. The interval runs from the first of them. A text message is never part of an album. Moderator-rank and above are exempt. Message edits are not rate-limited.
- **Media-only channels:** a per-channel flag restricting posts to image, GIF, and video attachments (optionally captioned); standalone text and other file types are rejected.

**Enforcement model:** because no server mediates message flow, these are authorization gates enforced twice: at the sender (cooperative clients fail fast with a local error) and independently by **every receiver**, which refuses to store live messages, edits, reactions, or file announcements that violate the rules in force per its replicated server state. A modified client can transmit, but compliant peers discard the traffic, which is the strongest guarantee available in a serverless topology (and equivalent in effect to a central server dropping it). Receive-side enforcement deliberately applies only to live traffic, not to historical sync: history may legitimately predate a rule change, and dropping it during backfill would permanently diverge replicas. These are authorization properties, not confidentiality boundaries.

### 11.8 NSFW Servers and Channels

An owner can mark a server as NSFW, for people who are 18 or older. Apple's rule for apps that carry other people's content asks that adult servers stay off an iPhone unless the person opted in somewhere other than the iPhone, and store-installed Android builds follow the iPhone. On those phones an NSFW server is therefore hidden until one of the identity's computers turns on "Allow NSFW on my phones". The choice reaches the identity's other devices in an `AgeGateSync` message inside Olm, which the relay cannot read, and is also left in the identity's own inbox so a phone that is away still learns it. A phone linked later inherits it. An Android build installed outside a store hides them as well, but has the setting in its own Settings.

While a server is hidden it is out of the server list, unread counts, badges, mention previews, banners and notification taps, the iOS notification extension included. Its files are neither fetched nor listed under storage, a voice room or meeting in it is left, and its pushes are muted (§13.3). Hiding never leaves the server, and direct messages are never gated. A server a phone has just joined stays hidden until the phone knows it is not marked. The owner can say so in its answer to the join, but only from a device the server's rosters place under the owner, and only while the join is live (an answer sealed in the last 15 seconds, never one to a parked join). Otherwise the first full catch-up from a member settles it. An answer from anyone else, or one that leaves the flag out, proves nothing, because an answer to a join may carry only the newest part of the server's history. For the same reason an owner says nothing while one of the server's channels is marked NSFW (below), and the phone waits for the catch-up. GIFs and stickers rated R stay hidden on the iPhone everywhere, direct messages included.

Joining an NSFW server from a computer asks for consent first, and the consent belongs to the device that joins.

A single channel can be marked as well. Anyone who may manage a server's channels can mark a channel NSFW, and from then on every member's devices hide it, computers included, until the person turns on "Show NSFW channels" on that device. The switch starts off, stays on the device it was set on, and exists on a phone only while that phone may show NSFW servers. When a phone may no longer show them the switch goes back to off, so allowing them again does not bring the channels back by itself. A hidden channel leaves the channel list, whatever was open from it closes, and its messages and mentions cause no count, preview or notification. People who manage channels still see its name in Server settings, so that the mark can be taken back, except on a phone that may not show NSFW. A push for it still wakes a phone. Asking the relay to skip the channel would tell the relay which channel is marked, so the phone fetches the message, stores it, and shows nothing. Someone sitting in a voice room when it is marked stays until they leave, except on a phone that may not show NSFW, which leaves at once. The mark itself is a signed change to the server's state like any other and crosses the relay encrypted.

The mark decides what a screen shows. It does not change who may read the channel or who holds its keys, and since members host the server for each other, a device that hides the channel still stores its messages and hands them to members who may read them. Anyone can turn the switch on. Versions before 0.15.3 cannot read the mark and go on showing the channel. An owner who wants to keep people out limits who can see the channel instead (§11.4).

---

## 12. Relay Architecture

### 12.1 Design Principle

The relay is a **zero-knowledge message router**. It routes encrypted blobs between peers based on room membership. It has no knowledge of message semantics or encryption keys, and the only application state it holds is what §12.7 lists (rosters, join locks, push registrations and the like). The relay source code is open-source.

**Implementation:** uWebSockets C++ with native OpenSSL TLS termination (no reverse proxy). Memory footprint: ~13.4 KB per connection (~572k connections on 8 GB VPS, verified with 44.6k simultaneous connections). TLS session resumption is enabled for fast reconnects.

**Privacy hardening (defense in depth):** The relay emits no metadata logging *in the source itself*: no log statement prints a peer ID, room code, push target or sender, channel, server, or push token. The only diagnostic output is aggregate counts (e.g. number of license keys loaded), configuration-file paths in parse errors, and the startup/shutdown banner, none of which can identify who is communicating with whom. This is enforced at the code level, not merely by deployment configuration, so that even a misconfigured or differently-deployed relay cannot record the social graph. On top of that, the deployment disables persistent logging entirely: the system journal uses volatile (RAM-only) storage with 1-hour maximum retention, the TURN server (coturn) is configured with `log-file=/dev/null` and `no-stdout-log`, and rsyslog filters discard any relay or TURN messages from on-disk log files. The result: the relay does not write connection events, peer IDs, IP addresses, or timestamps to disk, and the routing metadata it necessarily holds in memory (room membership) is never recorded.

### 12.2 Authentication

Peers authenticate to the relay with their device's Ed25519 key in a challenge exchange. The client sends `auth_hello`, and the relay answers with a random one-use nonce and its own time. The client then signs:

```
Signed payload: "hollow-ws-auth2\n{relay_domain}\n{nonce}\n{peer_id}\n{timestamp}\n{mode}\n{access_key_digest}"
```

where `mode` is a full, fetch or guest connection and the last field is the SHA-256 of the access key, or empty (§12.8). A login that asks for a resumable session signs `hollow-ws-auth3` with the same fields plus the session and how many frames it received (§12.15). The relay derives the peer ID from the public key itself and verifies the signature over its own domain and the nonce it just issued, so a captured login replays neither to another relay nor to this one, and every flag the relay acts on is signed. The nonce is the replay protection; the relay does not judge the timestamp. The relay's time in the challenge is what the client uses for the few stamps only the relay checks, and to warn its user when the device clock is off. The pre-0.12 login, which signed only the peer ID and a timestamp, is refused.

Since 0.15 the relay also turns away apps older than 0.14, though a login before 0.15.1 does not say which version an app is. Every app since 0.12.1 asks for a resumable session when it logs in a full connection, so a full login without one is refused, except from the media forwarder the relay is configured with. Every 0.14 app asks for presence in batches when it joins a room, so a join without that ask closes the connection, and the relay tells the old app to wait a day before it tries again. A phone's push connection shows neither, so the relay turns it away only after turning away the same device's full connection, and lets it in again once that device joins with the ask. A session carried across a relay restart resumes only if its connection had asked for batches; any other must log in again and is judged at its next join. Guest connections, which only the public channel web viewer opens, are not judged. An operator may let old apps in with one setting.

Since 0.15.1 an app names its version in every login, and the relay holds it against its client floor, the oldest version it admits: 0.15 unless its operator sets another. A login that names none counts as 0.14, because 0.14 and 0.15.0 look the same on the wire, so with the default floor 0.15.0 is turned away as well. The version is not signed. Only the app itself writes its login, so a false version only lets that app in where it cannot read some of what it receives. The relay tells every app its floor when it logs in or resumes a session, and the app sends a direct message file through its storage box only while that floor is 0.15 or newer (§8), since a 0.14 app would drop such a message whole. A relay that tells no floor counts as one that admits every app. One setting decides both the refusals and what the relay tells, so the two cannot disagree. An app below the floor that named a version is told the floor, and asks its person to update instead of trying again every few seconds. A device that a destroy order signed with the recovery phrase is waiting for is let in below the floor, so the order still reaches it (§2.3).

### 12.3 Room Model

- Peers join named rooms (alphanumeric + `:-_.`, max 128 characters).
- Each server has a room (room ID = server ID).
- Each DM pair has a room (room ID = a keyed hash of both master identities that only the two parties can compute, §3.5).
- Messages can be broadcast to all room members or sent directly to a specific peer.
- Max 10,000 rooms per peer.
- Max 64 MB per WebSocket binary message; 1 MB per text message (silently dropped if exceeded).

**Connection supersession.** When a client reconnects (a mobile resume, a network change, or a TLS re-handshake) it opens a new socket while the old half-open socket may not yet have closed. The relay supersedes: a newer authenticated socket for an existing peer ID evicts and closes the older one, and room teardown is socket-aware: a stale duplicate's delayed close can only tear down state that still points at *that* socket, never the live successor's. Messages directed at a peer that is connected but has not yet rejoined its target room are briefly buffered, so a fresh device's first handshake message is not lost in the gap between authentication and room join.

### 12.4 Binary Protocol

Binary frame types for efficient transport. Input types (client → relay) are transformed into output types (relay → client):

**Input frames (client sends):**
- **0x01 (Broadcast):** `[0x01][room_hash: 32 bytes][payload]`, forwarded to all room members as-is. Used for WebRTC signaling.
- **0x02 (Direct):** `[0x02][room\0][target_peer\0][payload]`, forwarded to a specific peer. Used for file streaming, shard transfers.
- **0x03 (Msg Broadcast):** `[0x03][room\0][payload]`, universal broadcast for non-channel messages (CRDT sync, key exchange, coordination). Forwarded as **0x05**.
- **0x04 (Direct Msg):** `[0x04][room\0][target\0][payload]`, direct message to a specific peer. Forwarded as **0x06**.
- **0x07 (Topic Broadcast):** `[0x07][room\0][topic\0][payload]`, topic-aware broadcast for channel messages. Only forwarded to peers subscribed to the topic (or wildcard subscribers). Forwarded as **0x08**.
- **0x09 (Channel Direct):** `[0x09][room\0][target\0][channel\0][flags:1][payload]`, a channel message addressed to a single *offline* member for push delivery (§13.3). The payload is the same group ciphertext the room broadcast carried; the sender (never the relay) selects offline targets from its own membership state.

**Output frames (relay sends):**
- **0x05 (Msg Broadcast, forwarded):** `[0x05][room\0][sender\0][payload]`. The relay prepends the sender's peer ID.
- **0x06 (Direct Msg, forwarded):** `[0x06][room\0][sender\0][payload]`. The relay replaces target with sender.
- **0x08 (Topic Broadcast, forwarded):** `[0x08][room\0][topic\0][sender\0][payload]`. The relay prepends sender, preserves topic.

A further direct frame type carries an Olm-encrypted file header with inlined, encrypted image bytes to a specific peer; it is used to deliver an image DM to an offline recipient who is in no room (§13.2).

**Topic subscription:** Clients send a `subscribe` JSON command to set per-room topic filters. Peers with no subscription entry for a room receive all messages (wildcard, backwards compatible). Peers with a subscription set receive only messages matching a subscribed topic. Channel messages use 0x07 with `channel_id` as the topic; non-channel messages (CRDT, sync, keys) use 0x03 universal broadcast. Since 0.14.1 Hollow clients send an empty set, which lifts the filter. Every member keeps the full history of each channel it may read, so a channel's messages reach all of that member's devices as they are sent, and the relay no longer learns from a subscription filter which channel a person has open. Opening a channel can still ask the relay to replay that channel's recent messages, which names it. File bytes have their own rule (§7.4): a device keeps them without a tap only for a channel it has on screen.

### 12.5 Resource Protection

- **No application-level rate limiting:** soft backpressure and per-peer rate limits were removed because they silently dropped CRDT sync payloads and broke reconnection flows. Since 0.13 the relay prices the work each socket's frames cause (deliveries, signature checks and the like, never bytes) in a circuit breaker whose budgets live on the device's session. Since 0.14 it enforces by default. An over-budget socket is closed with a hint to return after a pause, and the device's session resumes and sends the frame again, so nothing is dropped. An operator can set it back to counting only.
- **Presence in batches:** since 0.14 the relay tells a room's members about joins and leaves in batches rather than one frame per peer for every join, so a mass join no longer costs the square of the room's size. A client whose short member list does not match what it was told joins that room again for the full list.
- **No byte quotas.** An earlier design metered a fixed daily volume per IP address and disconnected on exhaustion. It was removed: volume alone cannot distinguish a long screen share from abuse, a fixed cap punishes exactly the people who use the service most, and a shared address (a household, a campus) exhausted it collectively. What the relay protects against instead is contention, and it does so below the application: the host shapes its egress with a per-destination-host fair queue (CAKE, `dual-dsthost`, DSCP ignored). An idle line is free to whoever needs it; a saturated line is shared equally per client host, with the heaviest flows yielding first. No connection is ever closed for the amount of data it moves, and no volume is counted or recorded.
- **Fair-share offline-buffer eviction:** the store-and-forward buffer (§13) is capped per recipient, which bounds memory but not *who* consumes it: absent further structure, one peer could fill a stranger's buffer with junk until every genuine message waiting there had been evicted. When a cap is reached the relay therefore discards the oldest frame belonging to whichever sender's address share currently occupies the most slots, rather than the globally oldest, so a flooder can only ever displace frames from its own share of addresses. This is deliberately a *reprioritisation* rather than a limit: a per-sender quota or a per-minute cap would silently discard legitimate traffic (a reconnection burst addresses every offline contact at once, and one channel post legitimately emits one frame per offline member), which is the same failure mode that caused application-level rate limiting to be removed.
- **Hard backpressure:** a connection may hold at most one maximum-size frame (64 MB) unsent. Since 0.13 the bytes all connections hold at once also stay within a memory budget, a quarter of the machine's memory by default, charged to the address share of the socket that is not reading, never to its sender. Past the budget the share holding the most gives way first, and a socket that has not drained for two minutes is closed; its session resumes on reconnect. This bounds memory held at a moment, not volume over time.
- **Text frame cap:** 1 MB. Oversized text frames are silently dropped.
- **Binary frame cap:** 64 MB (uWebSockets `maxPayloadLength`). Connections exceeding this are closed.
- **DoS protection:** Ed25519 authentication (plus key revocation on a relay that enables access keys, §12.8). Only authenticated peers can send messages. Per-IP connection caps (simultaneous + new-per-minute) use the same /64-aggregated IPv6 keying. Every connection limit is an operator setting (per IPv4 address, per IPv6 /64, new connections per minute, logins in progress per address block and in all, and connections in all), and every limit refusal closes with the same code. The login window counts a connection as making progress only when it reaches a new login stage, and sheds stalled logins first, then the heaviest address share. An operator can exempt listed addresses (for example its own test machines) from the new-per-minute cap only, through a root-only setting; the simultaneous cap still applies, and the relay never logs the list.
- **Room membership enforcement:** every routing handler verifies that the *sender* belongs to the room it addresses before forwarding, and rewrites the routing header to carry the authenticated peer ID, so a room code cannot be used as a capability to inject into or read from a room one has not joined. Non-members' frames are silently dropped. Peer discovery is likewise restricted to rooms the requester is in, and since 0.14 it answers only with a digest of the room's presence, never a list of IDs; otherwise a room code alone would yield a membership roster, which matters because DM room codes are a deterministic function of the two participants' identities.

### 12.6 TURN Credential Management

For relayed connections (by default every connection with someone who is not a friend, §6.4) and for peers behind symmetric NATs, the relay provides time-limited TURN credentials:

- HMAC-SHA1 credentials with 1-hour TTL.
- Delivered **only** over the client's authenticated relay WebSocket (a `get_turn_credentials` request on the live connection). Unauthenticated and guest connections are refused, so relay bandwidth cannot be farmed anonymously. The former unauthenticated HTTP endpoint has been removed outright rather than deprecated: an HTTP request carries no caller identity to bind a credential to, so any such endpoint is farmable by construction.
- The TURN server (coturn) validates credentials against the same shared secret.
- **Peer lock:** the TURN server may only exchange packets with the relay host's own addresses, i.e. with another authenticated client's allocation on the same server. A TURN allocation is otherwise a general-purpose UDP (and, per RFC 6062, TCP) proxy to any host on the internet; with the lock, `CreatePermission` and `ChannelBind` toward any other address fail with 403 and TCP relaying is disabled outright. Calls lose nothing: when one side needs TURN, ICE settles on the relay-to-relay candidate pair, which carries exactly the bytes a relay-to-reflexive pair would have. With the port lock below, the only traffic the TURN server can carry is Hollow client to Hollow client, or to the relay's own media forwarder.
- **Port lock:** the TURN server's peer list names addresses, never ports, so the peer lock alone would let an allocation reach any UDP service listening on the relay host's own address. Since 0.13 a firewall rule on the TURN server's own account keeps it to its relay ports and the media forwarder's ports there. The official relay runs it and the setup wizard installs it (§12.11).
- **A new public address:** both locks name the relay host's public address. A self-hosted relay on a dynamic address keeps its name current through dynamic DNS, and the setup wizard's address follower moves the TURN server and the media forwarder to a new address once it proves to be the same host: the address is one of the host's own, or a TLS connection there for the relay's name completes with the relay's own certificate key and the TURN server there answers with the relay's TURN secret. A DNS answer alone never moves them, so a forged answer cannot aim the peer lock at someone else's machine. The follower asks the host's own DNS servers, never a public resolver, and ignores an answer that names a private address. When the new address cannot be proven from inside the network, the old one leaves the peer list only after half an hour in which every lookup agrees that it is gone, with evidence from outside DNS. For a DuckDNS name, DuckDNS reports that the host's updates now come from the new address. For a domain, a connection that used to reach the relay at the old address no longer does, so behind a router that cannot reach its own public address a domain keeps the old peer until the operator confirms the new one.
- Clients request fresh credentials on every relay (re)connection and refresh every 50 minutes, so retries inherit the connection's own reconnect machinery.

### 12.7 What the Relay Sees

| Data | Visible to Relay |
|------|-----------------|
| Peer IDs (in memory) | Yes (not logged to disk) |
| Room membership (in memory) | Yes (not logged to disk). Room codes are opaque, but the relay sees which device IDs share a room, so it can group a person's devices and see which devices share a conversation |
| Topic subscriptions (in memory) | Only if a client sets a filter, and Hollow clients have set none since 0.14.1. A filter tells the relay which channel topics a peer wants within a room (not logged to disk) |
| Rosters (in memory) | Yes: each identity's roster of signed device statements, which decides who may read its inbox (§3.2) and which devices may move a join lock (§12.16). A member in a server room may ask for the statements about a device it sees there (§5.3.3) |
| Join locks (in memory) | Yes, for a server that has one: the chain of public join keys, the signatures that moved it and the device that made each link, which decides which sockets may see that server's room and read its rings (§12.16) |
| Nickname claims (in memory) | Yes, while claimed: the nickname and the master identity that signed it (§12.12) |
| Push registrations and preferences (in memory) | Yes, for phones: the push token, one default level for servers never set, the notification settings the person chose (server and channel levels, the device IDs of muted DM senders), and the NSFW servers whose wakes an identity's phones skip, §13.3 |
| Denylist (in memory) | Yes, on a relay whose operator lists entries: the refused server IDs, identities with the devices learned for them, and network addresses (§12.17). Nothing about a refusal is logged |
| Parked frames (in memory) | Ciphertext only: offline buffers and channel rings (§12.13), destruction orders waiting for a device (§2.3), join requests sealed to a server's join key |
| Session state (in memory) | Yes, per connected or recently dropped device: a random session identifier, two frame counters, the device's rooms and subscriptions, whether its app is on screen, and for up to 120 s after a drop the frames it has not acknowledged (ciphertext only, frames the relay forwards anyway), §12.15 |
| Connection timestamps | **No** (relay logging is disabled; volatile journal with 1h retention) |
| Message contents | **No** (encrypted) |
| Encryption keys | **No** |
| File contents | **No** (encrypted) |
| Message signatures | **No** (inside encrypted envelope) |
| User profiles | **No** (encrypted) |
| Voice/video media | **No**: direct between friends by default and through TURN with everyone else; when TURN or the forwarder carries it, only ciphertext (§6.4) |
| File transfer bytes | Ciphertext only, when a transfer falls back to the relay stream (§7.2) |
| IP addresses | In memory only, for connection limits; never logged (TURN logging disabled) |
| User reports | Partially: per-target abuse-category **counts** are persisted (§12.14); the reporter's identity is never written in readable form, only inside a keyed fingerprint |

Everything the relay holds in memory is carried across a relay software update in memory and is gone after a reboot of the machine (§12.13).

### 12.8 Access Keys (Optional, for Self-Hosted Relays)

The relay supports optional access keys for an operator who wants to restrict who may connect to their own relay. The official public relay runs with them disabled and is open to everyone.

- Keys are stored in a `keys.json` file loaded at startup. The system can be enabled or disabled via a toggle. A file that exists but can't be read at startup keeps the relay closed to everyone until it can, rather than open.
- Keys are validated during WebSocket authentication. An unknown key is rejected; one key admits up to five devices at once, so a person's linked devices can share it. A seat belongs to the connection that took it and is given back when that connection closes, however it closes, so a login refused after its key was checked holds nothing.
- The key file is hot-reloaded every 30 seconds, allowing key revocation without relay restart.
- Active connections using a revoked key, notification fetches included, are terminated on the next reload cycle, and sessions waiting for a device that used it end too. Turning the toggle on terminates every connection that came in without a key; turning it off terminates none.
- License keys are cached client-side in the encrypted SQLCipher database.

### 12.9 Server Statistics Endpoint

The relay exposes a `/server-stats` endpoint returning real-time operational metrics:

- Memory usage (total/used from `/proc/meminfo`)
- Network throughput (Mbps, computed from `/proc/net/dev` deltas)
- How many people are online, counting each identity with a device on screen once (guests and the relay's media forwarder are not counted)
- Bandwidth cap
- Delivery, send-budget and circuit-breaker counters (§12.5)

Statistics are cached for 5 seconds to avoid excessive filesystem reads. This endpoint is used by the client's home dashboard to display relay health. A self-hosted relay can set `PUBLIC_STATS=off`, since on a small relay the online count and the activity figures change when one known person connects; the endpoint then shows only total memory, memory in use in whole percent and the bandwidth cap, and the client shows no online count. How many denylist entries of each kind a relay holds appears only when its operator sets `PUBLIC_DENY_COUNTS=on`, which is off by default.

### 12.10 Additional HTTP Endpoints

- **`/relay-status`**: returns `{"license_required": bool, "version": "..."}`. Clients query this on startup to determine whether a license key is required before attempting WebSocket authentication.
- **`/health`**: returns `{"status": "ok", "service": "hollow-signaling"}`. Used for uptime monitoring.
- The HTTP peer-discovery endpoints of earlier versions (`/register`, `/unregister`, `/bootstrap/{room_code}`) are removed, since an HTTP request carries no caller identity the relay could check. Peer discovery runs only over the authenticated WebSocket, inside rooms the requester is in (§12.5).

### 12.11 Self-Hosted Relay Configuration

The relay domain is fully configurable, enabling self-hosted, relay-independent operation:

- **Default relay:** `relay.anonlisten.com` (operated by AnonListen).
- **Custom relay:** Clients can select an alternative relay address at first launch or in settings. The address is a host name, a bare IP address, or either with a port; the WebSocket and STUN URLs are derived from it, and the TURN URIs are handed out by the relay itself, built from the address the relay was started with, so a self-hosted relay always points its clients at its own TURN server.
- **Persistence:** The selected relay address is stored in the local encrypted database. A saved relay list allows switching between known relays.
- **Capability advertisement:** A relay answers an unauthenticated `/relay-status` query with what it offers: whether an access key is required, its version, whether it can issue TURN credentials, and whether a media forwarder is configured. A client reads it before connecting and adapts: it labels a relay without TURN, refuses to start a relayed-only call on it, and names the cause when a call fails for lack of a relayed path. A relay too old to answer the newer fields is treated as unknown, never as absent.
- **Setup wizard:** `relay-uws/install.sh` sets up a relay on Ubuntu 22.04 or newer and Debian 12 or newer, and on systems built on them that name their base release (Linux Mint, Pop!_OS and the like), x86_64 or ARM64. It first judges whether the machine can host one (system, memory, public address, NAT, ports, clock), then asks one question per option and changes nothing until the operator accepts the whole plan. The recommended full setup runs each part as a systemd service under its own account and sandbox, with the same units the official relay uses, so offline buffers survive a restart. It installs prebuilt relay and forwarder programs from a release list signed with the key that signs the client update manifest under its own domain-separated name, checks each download's hash, and carries the setup's own scripts in the same signed archive, so an update refreshes programs, services and setup together and rolls all of them back if the new relay does not start. It hardens the host the way the official relay box is hardened (firewall, swap and core dumps off, an in-memory journal, a synchronised clock, fail2ban, automatic security updates), and it turns SSH password logins off only after a key login the operator confirmed. With TURN, it adds a firewall rule that keeps TURN to coturn's own relay ports and the forwarder's on the relay machine. Run again, it shows the relay's status and offers updates, setting changes and removal; run on a machine with a relay set up by hand, it can take that relay over and keep its address, certificate, member keys and forwarder identity. A take-over opens each old file once and judges it through that open handle before copying a byte, and a rollback writes only through handles, so the old relay's account cannot swap a file for a link while the setup reads it; removing the relay names the take-over backup, which holds the old relay's secrets, and deletes it when the operator says yes. The setup also shapes the host's egress with CAKE fair queuing (§12.5), and the certificate tool it installs for IP addresses is built only from hash-pinned packages and renews inside a sandbox.
- **Docker deployment:** The relay can also be self-hosted via Docker with automated TLS (Let's Encrypt, including certificates for bare IP addresses and DNS-validated certificates for free dynamic-DNS names) and an optional coturn TURN server. The relay reloads a renewed certificate in place; renewal never restarts it. A relay requires a publicly trusted certificate: clients reject self-signed ones.

Each relay is an island. Two clients on different relays cannot reach each other, and relays never talk to each other. An invite therefore names its relay alongside the server, room or conference it points to, stamped by the inviter's client from the relay it is connected to. A client that receives an invite for a different relay asks the user whether to switch, states which relay it would move to, and never switches silently: a link that could move someone onto a stranger's relay unasked would be a phishing shape, since that relay observes IP addresses, timing and room membership even though it can read nothing. Older links carry no relay and are opened on the client's current one.

**A server lives on its owner's relay.** Since 0.14.2 every server names the relay it lives on, in a setting only its owner can sign: the owner's relay when the server is created, and for an older server the relay its owner is on the first time the owner runs 0.14.2. Only a value the owner's own signed change wrote counts. An invite to the server names that relay, wherever the member who made it is connected. A member whose device is on another relay sends nothing for the server there. It does not put the server's join lock on that relay, answers no request to join, takes no part in the server's key agreement, serves none of its files, and shows that the server lives elsewhere, offering the same relay switch an invite offers. Without this, a member who switched relays could put the lock on the new relay and admit people the owner never sees, and a removal the owner made on the server's own relay would never reach them. A server's relay does not change once named. When its owner switches relays, the server stays where it lives, and the owner is told so before switching. Moving a server safely needs a client that can listen on the old relay as well as the new one. A member running a modified client or a version older than 0.14.2 can still admit people on another relay and keep the home relay from them. Those admissions reach the owner's copy when that member returns, and they are judged like any other member's admission. The owner can then remove them.

Since the relay is a zero-knowledge pipe, switching relays is transparent to the protocol: the same identity, encryption, and CRDT synchronization work identically regardless of which relay is used. A censorious or unavailable relay can be replaced without any protocol changes. What a self-hosted relay does not provide is documented rather than emulated: wake-ups through Firebase and APNs, which require platform push credentials held only by the official deployment. Android clients on a self-hosted relay are woken through UnifiedPush instead (§13.7); iOS clients receive messages only while the app is open. A self-hosted relay can run its own media forwarder, and under the full setup it carries its buffers across a restart as the official relay does; a Docker deployment loses them on every container restart.

### 12.12 Temporary Nicknames

To allow users to send friend requests without sharing a 64-character peer ID, the relay supports **ephemeral, relay-scoped nicknames**:

- A nickname (lowercase `a-z`, `0-9`, `_`; 3–20 characters) is claimed via a relay text command and held in a RAM-only `nickname → peer_id` map. Multi-device identities authenticate to the relay as a per-device id while friend requests must reach the master's inbox, so the claim carries the claimer's **master identity** together with the master key's signature over the nickname, the claiming device, the master and a timestamp. The relay binds the nickname only when that signature verifies and the timestamp is within five minutes of its clock, and hands the signed claim back on resolve.
- The resolving client verifies the signature again and refuses a claim older than eleven minutes. It never feeds the result into its device-to-master mappings, and it shows the person the identity the nickname names before any request is sent, since a nickname changes hands.
- Nicknames are **never persisted**. The relay releases one when the claiming socket closes and ten minutes after the claim. The claiming client holds the nickname for the rest of its session and claims it again, freshly signed, on every reconnect and before the ten minutes end, until its user releases it, so a dropped connection does not silently take the handle away.
- A friend request resolves a nickname to the master identity in one step, then proceeds via the normal friend-request flow.

Because the mapping lives only in relay memory for the duration of a connection, the relay holds no long-term directory of human-readable handles. The underlying identity remains the Ed25519 peer ID; the nickname is a transient convenience layer.

### 12.13 Message-Availability Cache (Offline Delivery)

A fully peer-served history model has a structural gap: if Alice sends a message and disconnects before Bob comes online, no online party holds the message, and Bob waits until Alice (or another member) returns. To close this gap the relay may **retain, for a bounded time, the same end-to-end-encrypted frames it already routes**, and replay them to a returning recipient.

The design invariant is **availability, not authority**. The relay buffers only ciphertext bytes it would have forwarded anyway; the recipient verifies every Ed25519 signature, deduplicates by message ID, and merges through the same CRDT/sync logic as peer-served data. A replayed MLS frame the recipient already decrypted before reconnecting is refused by its own secret tree as a consumed generation and discarded silently; such a replay is never evidence of a broken group and triggers no recovery. The relay therefore cannot forge (signatures), cannot read (Olm/MLS encryption), and cannot become a source of truth. If it withholds or loses data, peer-to-peer synchronization remains the correctness floor. All buffers are RAM-only by design: a reboot or power-off leaves no recoverable artifact, and nothing about the cache is logged.

**Survival across a relay software update.** A restart of the relay *service* does not empty the buffers. On shutdown the relay serialises the offline queues, the channel rings with their retention state, the recipients' retention registrations, and the push tokens and preferences of §13 into an anonymous memory file, and hands the descriptor to the service manager, which holds it in its own memory across the restart and passes it back to the replacement process. The replacement rebuilds the buffers, releases the descriptor, expires whatever aged out during the gap, and only then accepts connections. No file system is involved at any point; a full stop of the service, a reboot, or a power loss discards everything. Two host properties keep "never on disk" literal rather than nominal: the relay host runs without swap, so buffer memory can never be paged out, and the relay process is forbidden from writing a core dump, so a crash cannot spill its heap. Registrations that only a *connected* client re-sends (nickname claims, link codes, room membership) are deliberately not carried; they belong to sockets that no longer exist.

**Containment on the relay host.** The relay runs under an account of its own that cannot become root, inside a systemd sandbox. It sees the file system read-only apart from its report counter, cannot see home directories or other processes, holds only the capability to listen on port 443, and is refused the system calls a network server never makes; `systemd-analyze security` rates its exposure 1.4 on a scale of 0 to 10, where lower is safer. Its secrets reach it from files only root can read, never through the service manager's environment settings, which every local account can query. The push sender, the media forwarder and the TURN server run the same way, each under its own account, so a memory-safety bug in one of them yields that one service's view of the host, never root and never another service's credentials. The memory-file handoff above works unchanged inside the sandbox. All four services log only to the in-memory journal, and neither the host's system logger nor its firewall writes a line of theirs to disk.

Two tiers exist:

- **Direct messages:** a per-device queue (enabled by default; the recipient controls an on/off toggle and a retention window of 1–7 days, registered per connection). Buffered entries are text and file *metadata* only, never file bytes, plus a small bounded set of inlined image previews. Delivered entries are deleted on replay.
- **Server channels:** one ciphertext ring per channel (bounded per-channel message and byte caps), populated from the channel's topic-routed frames and replayed on request to any member of the room. Deletion is by retention expiry, never by delivery, because "all members received it" is unknowable to a relay that refuses to learn server membership. Enabled per server via a CRDT-replicated setting (default on; the server owner can disable it).

A global byte budget bounds total buffer memory; past it, the address share holding the most loses its oldest frame first (§12.5). Because MLS enforces forward secrecy, replayed channel ciphertext is decryptable only within a bounded window: Hollow configures its MLS groups with an enlarged out-of-order tolerance and a small number of retained past-epoch secrets, deliberately trading a bounded amount of forward secrecy for offline deliverability. Frames outside that window are recovered through ordinary peer synchronization instead.

A third use of the same buffer closes the friend-request gap. A friend request to a stranger is addressed to a master identity, not a device, and no socket authenticates as a master; the relay therefore holds such a request in the recipient master's inbox buffer and replays it only to a device that **proves ownership of that identity**. The proof is the device's own roster (§3), presented when it joins its `inbox:{master}` room. The relay keeps one roster per identity, folds every roster shown for it into that one with the same rules every client uses, and lets a device own the inbox only while it is a member of the result. A removal or a newer recovery, once any device has shown it, therefore stays, the first recovery key the relay holds is pinned, and a change that drops a member closes the inbox to it at once. Holding the master key, from a backup or a stolen device, opens nothing once the phrase is the identity's root. Only for a member does the relay replay the buffered requests, and, unlike the delete-on-replay direct-message tier, it retains them until expiry so every device of the identity collects the request independently; the recipient deduplicates on its local friend record. The request itself carries the sender's single-use Olm prekey and master-signed profile as end-to-end material the relay cannot use, so a first friendship and its first messages can complete even when the two parties are never online at the same moment. Identities are free, so what a stranger's request leaves behind is bounded before anything is written: a device keeps at most 64 pending incoming requests, at most 32 of them from strangers it shares no server with, and refuses a newcomer past that, which the inbox buffer hands back later. An accept or decline keeps the roster it carries only when it meets a request or friendship of ours, and a member stores a server join request's roster and card only once the server would admit the asker. As everywhere else the property is availability, not authority: the buffered request is signed and verified end to end, and its absence degrades only to the pre-existing behaviour of requiring both parties online at once.

While a request is pending, each side sees the other's name, signed by its master, and a small copy of its avatar (96 pixels, at most 8 KiB): the request carries the requester's, and the target leaves its own in the requester's inbox. Both are sealed under a key only the two identities can derive. The receiver re-encodes the thumbnail before showing it and keeps it only on the row of that request; the full profile follows once the request is accepted.

The answer travels the same road. A decline is deposited into the requester's own inbox buffer under the same ownership-proof replay, so the requester learns of it on its next boot with no overlap and stops re-presenting the request. Because that answer can arrive late, out of order, or replayed for the whole retention window, it is bound to the request it answers: it carries the request's timestamp and the decliner's master-signed device list, the requester verifies the list and attributes the answer to the master it names (never to a bare device id, which a peer that has never met the decliner cannot resolve), and it acts only on the still-pending request that timestamp identifies. A replayed answer can therefore never remove a friendship formed afterwards, nor a request made after the decline; and a decliner that sees the same request re-presented answers it again, so the outcome converges even when the relay's copy of the answer has expired.

An acceptance is bound the same way. It carries the timestamp of the request it answers, and the requester refuses an acceptance that names an older request than the one it currently holds, so a copy the relay parked for a room the requester had already left, or replayed from its inbox buffer, cannot turn a later request into a friendship nobody consented to. A removal leaves a local tombstone, and an acceptance that answers no open request is refused whether or not it carries a timestamp, which closes the window between two legitimate copies of the same acceptance and a removal that lands between them. Acceptances travel through the pair's deterministic direct-message room rather than whichever shared room the device was last seen in, so a copy for a device that is absent parks under that room alone. An acceptance without a timestamp comes from an older client and is honoured while a request is open. An acceptance can still be lost on the way, for instance into a connection that had already died while the relay still listed it. The request itself stays in the accepter's inbox buffer, and when that buffer is replayed to the accepter after a reconnect, the accepter answers it again through the direct-message room, where the relay parks the fresh acceptance until the requester returns; the two never have to be online at the same moment for the friendship to complete. Each parked acceptance wakes the requester's phone, so the accepter answers each copy of a request only once. A requester that is still waiting sends its request again, newly sealed, each time it starts a fresh session with the relay, and the accepter answers that copy.

A fourth use of the same buffer closes the empty-server join gap. Joining a server is a request that needs an answer, and a server whose members are all offline has no answerer; previously the request timed out and the user had to guess when to retry. Now the joiner's client parks the request instead: it persists the pending join locally, deposits the request into a dedicated topic ring on the server's own room (the same per-room ring mechanism that buffers channel ciphertext, so no new relay state or semantics exist), and keeps a "pending" tile until a member returns. The first member back reads the ring in its normal catch-up and serves the request through the identical admission path a live request takes, applying the server's rules as they stand at that moment (ban list, privacy, member cap, consent gates), never a verdict stored at request time. Its answer, the state snapshot and operation log for an admission or the reason for a refusal, is a targeted frame into the server room addressed to the joiner's device; the relay buffers it under that device, and the joiner collects it on its next boot because the persisted pending join rejoins the room. Every verdict is also written back into the join ring, bound to a per-request nonce, so a member who returns later reads the request together with its resolution and neither re-admits nor re-refuses it, and a late member converges on the new membership from the resolution itself.

A leave made while a live request of the person's is still out does not drop that join on the spot. The tile goes at once. The device keeps the join's reply key and stays in the server's room until an answer admits the person or 14 days pass, the longest the relay can hold the request and its answer. It asks again at most once, and only when an answer shows a member may count the person. Once an answer admits the person, the device leaves as a member, so the server stops counting them.

A parked request the person gives up, by leaving or by discarding the pending join, is withdrawn rather than left to age out. The device signs a withdrawal with the person's master key. It names the server, the request and the invite used, and goes, sealed like the request, into the same join ring and to any member online. A member keeps a withdrawal in memory and writes nothing yet, so withdrawals signed by throwaway identities cost the server nothing. When the request itself reaches that member and would otherwise be admitted, the member refuses it, provided the withdrawal came from a device that nobody has removed and that the request's own device list counts. A request sent without a list counts only a withdrawal from the device that sent the request. A member who may kick the person also records the withdrawal in the server's signed history, and from that point no member admits that request or any older one of the same person; a later request is unaffected. Only a record by a member with kick rights counts, because whoever writes it picks where it sits in the history. Placed before an admission, it undoes that admission, as a kick placed there would. Members on an older version cannot read a withdrawal. They still honour the refusal a newer member writes into the ring, but an older member that comes back before any newer one has read the withdrawal may still admit the old request.

Two properties bound what this changes. First, admission here is the CRDT membership; the MLS leaf that lets the new member read channel ciphertext still forms on first co-presence through the ordinary KeyPackage exchange, and the client states that plainly ("waiting for a member to finish setup") rather than pretending otherwise. Second, every copy in the ring is sealed, like a live join request (the join lock, §12.16): each is sealed to the server's current join key and the invite's key together, so only an invite holder can write one and only a member holding the current join key can read it, and a refusal is also sealed to a reply key the joiner chose. Inside, a request carries the joiner's master-signed device list, which is how a member that never met the joiner attributes it cryptographically rather than by presence, and a resolution carries no more than the admission snapshot already reveals. The relay and anyone holding only the invite see sealed boxes and which device deposited them; the member list itself never enters the ring. A Twitch follow credential may ride a parked request, since it names the channel and a follow step, never the joiner's Twitch identity (§20.4).

### 12.14 User Blocking and Reporting

Abuse handling follows Hollow's self-protection model: users defend themselves locally, and the network learns as little as possible in the process.

**Blocking is a purely local, receiver-side decision.** A block is keyed on the offender's *master* identity (so switching devices does not evade it) and enforced at message ingest, before anything is stored, displayed, or notified: friend requests, direct messages (live, sync backfill, and offline-cache replay), file transfers, call invitations, and data-channel offers from a blocked identity are dropped. The blocked party receives no signal that they are blocked, and no other party, including the relay, learns that a block exists, with one narrow exception in screen sharing. In a voice room, a sharer can propose a member to pass its share on to a viewer, and the viewer at once refuses any proposed member it keeps on relayed connections. When the viewer allows direct connections with non-friends, the members it keeps relayed are exactly the ones it blocked, so a sharer who proposes a particular member learns from the refusal whether the viewer blocked them. Server channel messages from a blocked member remain in the local store but are hidden from display, so unblocking restores history losslessly.

**Reporting is the single deliberate exception to the relay's persist-nothing rule.** A client may file a report against a peer under a fixed category set (spam, harassment, illegal content, impersonation, blocked) over its authenticated relay connection. Reporting a message files the same report against its author's master identity and carries nothing of the message. Blocking someone files one `blocked` report against them, so the operator can see that an identity is widely blocked while the relay still holds no one's block list. The relay persists exactly two things: per-target **counts** per category, and a keyed one-way fingerprint of (reporter, target, category) used solely to enforce one report per reporter per target per category. The fingerprint is BLAKE2b keyed with a 32-byte secret that exists only in the relay's memory: since 0.13 it is never written to disk, a software update hands it to the next process in memory (§12.13), and a reboot starts a new one, so report deduplication starts over. Neither the reports file nor a copy of the disk can therefore confirm a guessed "A reported B" (an unkeyed hash of public peer IDs could); only the running relay can test such a guess. The relay necessarily sees a report arrive on the reporter's authenticated connection, but the reporter's identity never appears on disk in readable form or in logs, no message content is attached (the relay could not read it anyway), and the resulting file supports exactly one operator action: identifying identities with abnormal report volumes for possible relay-access restriction. The relay writes the file within seconds of a new report, waiting longer between writes as the file grows so that a flood of reports cannot keep its disk busy, and keeps the previous save beside it. A file that no longer parses is kept aside under another name, and the previous save is written back in its place before the relay serves anyone. An operator who deletes the file resets the counts, and the relay then deletes the previous save as well. The app calls a report sent only once the relay confirms it, and tells the person when no confirmation comes. Reports carry no in-protocol authority: they cannot delete content, remove members, or affect any server's CRDT state. What the operator can do with them is refuse an identity or a server on its own relay (§12.17).

**Getting help.** Hollow cannot read anyone's messages, so it cannot step in for a person in danger, in crisis or facing someone who threatens to share their photos. A Get help page in Settings lists the emergency numbers for the person's country and what each one reaches, then crisis lines, sextortion help, child helplines, police online forms and hotlines for child abuse material, for 63 countries plus services that work anywhere. The list ships inside the app and the page sends nothing; each row has an official source, countries rated Not Free by Freedom House get no police row, and links open only over https.

### 12.15 Resumable Sessions

A WebSocket connection to the relay is fragile on real networks: a phone's operating system closes it shortly after the app leaves the screen, a laptop sleeps, a train enters a tunnel, Wi-Fi hands over to cellular. When the connection was the session, every such moment lost the frames written into the dying socket in either direction and made the device rejoin every room from scratch. Hollow separates the two, following the pattern of Discord's gateway resume and XMPP stream management (XEP-0198): **a session outlives its socket.**

**What a session is.** On login a device may ask for a session. The relay then mints a random 128-bit session identifier and keeps, beside the device's rooms and topic subscriptions, two counters: the stream frames it has sent to the device and those it has received from it. Each side acknowledges the other's count in batches, and the relay keeps every frame it sent until the device acknowledges it. When the socket dies, the session enters a **grace period of 120 seconds** (30 to 600 on a self-hosted relay): frames addressed to the device keep arriving in its session and are kept there. A device that reconnects within the window resumes: it signs in again and names its session and how many frames it received, the relay replays exactly what the device did not get, in order, and the device resends what the relay did not acknowledge. Nothing is rejoined and nothing is resubscribed. A receiver that already holds a resent frame drops it by its nonce or message identifier, so a replay is never a duplicate. When resume is impossible (the window passed, or the relay restarted without its state), the relay hands the session's undelivered direct messages to the message-availability cache (§12.13) and the device runs its ordinary catch-up synchronization; the device itself re-asks any frame its own per-sender rate limit had to drop.

**What the relay learns.** Nothing it did not hold already: which device is connected and which rooms it is in. The frames kept for a session are the same sealed frames the relay forwards, readable by nobody but their recipients. The session identifier, the counters and the kept frames live only in memory, ride a relay software update the same way as the buffers of §12.13 (in which case every device resumes rather than reconnects, after a short spread-out hint to come back), and nothing about sessions is ever logged.

**Why a stolen session identifier is useless.** A resume always repeats the full login: the device signs, with its own device key, the relay's domain, a fresh challenge, every login option, the session identifier and its count. A relay answers an unknown identifier and another device's identifier identically, so the reply reveals nothing about which sessions exist. What may have changed while a device was away is checked again on resume rather than carried over: a destruction order waiting for the device is delivered first, a server room whose admission proof changed meanwhile (after a kick, ban or demotion) is dropped until the device proves itself again, and an inbox the relay's roster fold no longer lets the device own is refused.

**Bounded and fair.** Each session keeps at most 8 MiB and 4,096 frames; all sessions share a fixed pool apart from the offline buffers. When a session's store is full, the frames of the sender holding the most are dropped first and replaced by a counted gap marker, so a flood of one sender cannot push out anyone else's frames, and the device repairs a gap by synchronization. A session in grace keeps its connection slot under the per-address limits; when that address is full, a newcomer from it may take the slot only once the session is past half its grace, and at most three times a minute per address. The session table is capped with the same heaviest-share eviction as every other table a stranger can fill (§12.5).

**Liveness and recovery.** Each client sends a heartbeat every 15 seconds and treats a connection as dead after 10 seconds with no traffic, rather than the minute or two a silent TCP connection can otherwise linger. Returning to the app, a network change and waking from sleep all probe the connection at once; a probe that goes unanswered within a second opens a new socket beside the old one and resumes on whichever answers first. When a better network appears while the old one still works, the session moves to a socket on the new network before the old path breaks.

**Phones.** A phone closes its connection about ten seconds after the app leaves the screen and lets push notifications (§13) wake it; returning to the app resumes the session in about one round trip. **Presence follows the screen, delivery follows the session:** a phone that leaves the screen tells the relay so, and the relay shows it offline to everyone at once, while every frame still reaches its session and a push still wakes it. A phone in a call, a voice channel or a meeting stays visible until that ends. The phone itself makes no MLS commit while it is away or disconnected (§5), because the other devices already count it offline and choose another committer.

### 12.16 The Join Lock

A server's room on the relay is guarded by its **join lock**, a chain of public join keys, each link signed by the owner or a moderator or above, which the relay holds in memory. The newest link is the server's current *door*. A member proves it holds the door's private key when it joins the room, with a keyed hash bound to the relay's own key and the login's one-use nonce, so the proof replays nowhere. Only a socket that proves the newest door sees the room's member list, presence, broadcasts and channel rings; direct frames still reach a member that has not proved it yet. A join request is sealed both to the newest door and to the key the invite link carries, so only someone holding the invite can write one and only a current member can read it, and a joiner seals only to a chain it verified from the owner itself. A kick, ban or demotion moves the lock at once, and a leave moves it when a moderator or above is next online. A member that missed a move asks a member who holds the new door. A hidden member reads the relay's chain again every 20 seconds and asks again whenever the lock has moved past the door it holds.

**Bound to devices.** Up to 0.13 the lock answered to the master key. A base signed by it alone could restart the chain, a reset could freeze the chain at its highest number, and change keys were sealed to masters, so a stolen device holding the master key could keep the door and hide the room from its members. Since 0.14 every link carries a device proof, and the relay takes an owner base, or any new link, only from a device it counts under the removal walk over that identity's roster (§3.2). Since 0.15 that holds on a chain the relay kept from 0.13 as well: its old links are still read, but none without a proof is added. A link made by a device the roster no longer counts is dead. Only the owner, or the dead link's own identity, may extend an older lock past it, so a stolen device's sibling gets the lock back while an ex-moderator's older key moves nothing. A reset may jump at most 2^20 past the newest lock, and a frozen lock gives way to a counted owner device. Removing a device of any member moves the lock, the change key is sealed to each device the roster counts (at most 8 per identity), and a recovery that drops a device moves the lock in every server of that identity. The relay prices each lock write by the signature checks it causes.

**What a hidden sender reaches.** A device that does not prove the door still has a few things to say into the room, such as a door request, a join request or its roster. Such a frame reaches at most three provers, picked per frame with members on screen first, and writes no ring except the join ring. Members answer a door request or a hidden joiner only when the relay picked them, and a device that is away leaves both to members on screen.

**Resetting an invite link.** A leaked invite link used to work for good. Since 0.14 the owner can reset it in Server settings, Access. The reset writes a new join key into the server's history, where only the owner's counts, and moves the join lock at once, as a kick does. Every invite made before it stops working; people already in the server stay. A join request names the invite key it was made with and is refused at once when that key was reset, and the fold voids an admission made on a retired key in whichever order the two arrive. The newest 8 keys are kept.

**Rings.** Ring control is signed by the join lock's change key, and since 0.14 it must name the relay's own domain; the older form without it is no longer accepted.

### 12.17 Operator Denylist

A relay operator can refuse three things and nothing finer: a server or a meeting by its ID, an identity with its devices, and a network address (an IPv4 address or an IPv6 /64). The official relay acts only on evidenced notices; a self-hosted relay follows its own operator's rules. The list is a file on the relay host, outside any clone of the source, read again within about two seconds of a change. A file that does not read, or is missing, leaves the list in force rather than lifting it. The relay logs no refusal and no entry, and carries the list across a restart in memory like its other state.

- **A refused server or meeting:** its rooms are emptied, and every join, ring, lock and direct frame for it is refused. Members are told the server is not available on this relay. Nothing is deleted on any device.
- **A refused identity:** refused at login, together with every device the relay's own roster fold counts for it. Its offline buffers, inbox and push tokens are dropped, and a resumed session cannot put its frames back. Servers it founded are not refused with it.
- **A refused network:** refused at the login challenge, every identity behind it alike.

**What members see.** A client takes a refusal only for its own servers, pending joins, guest rooms and meetings, never for an inbox, direct-message, own-device, forwarder or link room, so a relay cannot use a refusal to cut a conversation. While a server is refused, nothing scoped to it leaves through that relay by any room, and its MLS groups take no commit or KeyPackage and keep their queued changes. History stays readable. In place of the message box a notice gives the reason, with Try again, the relay's Terms of use, Clear messages and Leave server; members show offline, and a voice room or meeting in it is left. On a relay Hollow does not run, the Terms open with a note that its operator sets its own rules. Changes made meanwhile wait behind a saved mark and reach the members once the relay carries the server again. A refused login stops dialling until a retry about every six hours or the person's own Try again, never switches relays, and shows "Refused by this relay".

A block does not touch what members already hold, what is already connected directly between devices (calls in progress, transfers under way), or members moving the server to another relay. Since 0.14.2 a server stays on the relay its owner named (§12.11). A server founded again under a new ID, or a new identity, starts unrefused.

---

## 13. Push Notifications (Mobile)

Mobile operating systems terminate background processes, so a Hollow client cannot hold a persistent WebSocket while the app is closed. Something the operating system keeps alive must therefore carry a wake signal: Firebase Cloud Messaging on Android, the Apple Push Notification service on iOS, or, on Android, a UnifiedPush distributor the user installed and chose (§13.7). Each of these is a party Hollow does not trust. The entire push design exists to route a wake through them **without ever exposing message content to those parties.**

### 13.1 The Core Privacy Guarantee

**The push payload carries zero message content.** The wake block is `{type: "wake", sender: <peer_id>}` for a DM, or `{type: "channel_wake", sender, server, channel, mention}` for a channel message. Message ciphertext never rides the push: the message is fetched from Hollow's relay after the wake.

**The wake block is sealed to the device.** Each phone makes its own Web Push key set once per profile, a P-256 key pair and a 16-byte authentication secret. The set lives in the data folder next to the identity, outside the identity's unlock, so a locked install can still open a wake and show its neutral banner. The phone registers the public half with the relay together with its Firebase or APNs token, as one opaque string. The sidecar encrypts the whole block to that key with RFC 8291 (`aes128gcm`, the scheme UnifiedPush uses, §13.7), pads it to one fixed size and sends it as a single data field. On iOS the visible alert stays a generic "Hollow / New message" until the notification extension opens the field on the phone. The block is opened once, in Rust, for both the Android background handler and the iOS extension. A phone that registered its keys acts only on a block sealed to them. A plain or altered wake, whether it comes from Google, Apple or anyone who learns the token, is dropped, and on iOS it shows nothing (§13.5). A phone that cannot read its own key, as happens after a restart until the first unlock, cannot tell a real wake from a false one, so iOS shows the generic alert then. The sidecar also seals its own clock into the block. The phone drops a block whose seal time is more than 24 hours and 10 minutes away from its own clock, in either direction; on iOS such a block is still genuine, so the generic alert shows. A day is how long the relay's offline buffer keeps the messages a wake points at, and some phone clocks run behind. The phone also acts on each block only once. The app and the iOS extension each keep a small record of the blocks they opened, in the data folder, so a copy delivered again is dropped, even after a restart.

Consequently:

- **What Apple/Google learn:** that a wake arrived for a device token, and when. They do not see the sender, the server, the channel or the mention bit, and every sealed block has the same length, so they cannot tell a DM wake from a channel wake. A sealed wake carries no collapse identifier or grouping hint either. The phone opens the block, groups banners by conversation and replaces the older ones itself, so Apple cannot tell which wakes belong to one conversation. Push timing is coarsened by debouncing (§13.3). A phone still running 0.12.1 registers a bare token and gets the older plain block until it updates.
- **How E2EE is preserved:** the message *content* travels exclusively over Hollow's own existing E2EE channels (Olm for DMs, MLS for channels) between the client and Hollow's own relay, and is decrypted **on-device**. Apple and Google are pure wake-up couriers, categorically outside the content path.

A small push-relay sidecar service holds the Firebase/APNs credentials and emits only this sealed wake; the relay itself never contacts a push service with content.

### 13.2 Direct Message Push Flow

The relay is normally stateless. Push delivery requires one concession: when a DM's recipient is **offline**, the relay briefly buffers the **ciphertext** in RAM (a per-peer cap of 100 text messages and 1 image, 24-hour TTL, swept periodically) so the woken client can fetch the *triggering* message: the relay is a dumb pipe, and without buffering the message would already be gone by the time the client wakes seconds later. This buffer is latency glue, not durability; the distributed sync layer (§3.5, §10) owns durability. The buffered bytes are ciphertext only. The same mechanism, with larger user-controlled caps and retention, backs the message-availability cache (§12.13). A client may send a direct frame as live-only (frame type 0x0B), and only to a relay that announces at login that it accepts this type. The relay delivers such a frame to a device that is connected, but never buffers it for a device that is offline and never wakes a phone for it. Hollow uses this for messages the receiver would drop unread if they came late, such as the question a member asks an owner device after a server restore. An older relay gets an ordinary direct instead.

When the woken client later joins the DM room, the relay replays all buffered frames. The client runs a minimal **fetch node** that connects in a special fetch mode (excluded from member lists, emits no presence; *waking via push does not show the user as online*), pulls the replayed ciphertext, decrypts it with the existing Olm session, persists it, and posts a populated notification. The fetch connection dials the relay this install uses and does not run when it cannot read that choice, so a woken phone never reaches a relay its person did not pick. After a switch to another relay it keeps using the old one, where the phone's push registration and waiting messages are, until the app has opened on the new one. A phone that left the screen only moments ago may still hold a resumable session (§12.15); its direct messages then wait in that session rather than in the buffer, so the fetch connection is handed the ones for the room it joins, once per connection, and they stay in the session for the resume. Each frame is the same sealed ciphertext either way. The relay lets go of what it hands the fetch connection. Anything the fetch node reads there but does not show (a deletion, a reaction, a sync page) waits in the encrypted local database until the app next joins that room and reads it through its usual receive path, with every check a frame from the relay gets. Only frames from the devices of people in that room are kept, and none from a removed device. Each friend's room and each server's room gets one share of the space, and direct-message rooms have a budget of their own that server rooms cannot touch. A kept frame is deleted once the app has read it, after 30 days, or when the friendship ends, the server is left or its history is cleared. A message the fetch node already decrypted is kept as plaintext there and never decrypted twice.

**Offline images.** An image DM is normally two messages plus a separate byte stream, and the byte stream is never sent to an offline peer. For offline delivery, the sender inlines the AES-encrypted image bytes into the (Olm-encrypted) file header and sends it as a dedicated direct-image frame to the DM room; the fetch node decrypts the bytes, writes the file, and inserts the message row. A caption is sent exactly once as a separate encrypted text frame, never via the normal send path (which would advance and persist the Olm ratchet for a message the offline peer never receives, creating a permanent decryption gap).

### 13.3 Channel Message Push Flow

The same privacy invariants extend to server channels. After the normal room broadcast, the **sender**, the only party holding the plaintext and the membership list, selects the offline members from its own CRDT state and sends each one a `0x09` channel-direct frame whose payload is **the same MLS ciphertext the room broadcast carried**. The relay never learns server membership; it only buffers and forwards. The sender also sets a mention bit for a member when the post has an `@everyone`, that member's profile name or server nickname after an `@`, or a reply to one of their posts, so mentions can be prioritized. The woken device applies the same rule to the decrypted post itself and ignores the bit.

The relay buffers offline channel messages under a separate per-peer cap and applies two filters before contacting the push sidecar:

- **Push preferences:** a RAM-only per-peer registry, re-sent by the client on every reconnect and carried across relay software updates in memory like the offline buffers (§12.13), lets the relay suppress unwanted pushes. The client sends one default for every server it never set (since 0.14.1, mentions only, under a reserved entry that names no server) and otherwise only what the person chose: a server set to every message, mentions only or muted, a channel with a level of its own, and the device identifiers of muted direct-message senders. A relay older than that default treats a server it holds no entry for as set to every message. Filtering must happen relay-side because an iOS alert push cannot be suppressed after delivery. In exchange, Hollow's own relay (never Apple or Google) learns which servers and channels a phone has muted and whose DMs it silenced. When a person's phones hide NSFW servers, a computer of the same identity also tells the relay to skip the channel wakes of those servers on the identity's other devices. A phone that was asleep when the choice changed, or when a server was flagged, is then not woken by one. Only a device the relay counts as part of the identity can set this, and a computer removed from the identity loses what it set. Because only these servers are named this way, the relay can work out which of an identity's servers are NSFW and, by comparing identities, which servers are.
- **Pacing:** the relay slows a busy server's pushes down but never stops them. A server pushes a phone at most once every two minutes for its first three pushes, then once every ten minutes. The count starts over when the app opens and joins its server rooms. A mention may push every ten seconds and does not count toward the three. Two pushes to the same phone are at least five seconds apart. A message that arrives inside one of these pauses is not dropped. The relay keeps the latest one and pushes it when the pause ends, so the last message of a busy stretch always notifies, and since a channel wake fetches everything waiting in that server, one push covers every message held behind it. If the phone already fetched those messages on an earlier push, and confirms that it read them, the relay drops the push it was holding. A message that arrives while a fetch is still running goes to that fetch, and the relay keeps a copy until the phone confirms that it read this one too, or until a later fetch or the app opens that conversation and takes the copy. Without that confirmation the phone gets a push for it, unless the app has been opened in the meantime. When several servers are waiting to push the same phone, the network addresses behind them take turns and a mention goes up to thirty seconds early, so a flood from one address can delay somebody else's push by less than a minute. The relay keeps only so much of this; when it is full, the network address holding the most loses its entries first, so one sender filling it cannot crowd out anyone else.

A channel wake causes the fetch node to join the **server** room and decrypt the buffered messages via the persisted MLS group state: the server's group, and the group of each restricted channel the person may see, as many as fit in the memory a phone gives its notification process. A post in a channel that did not fit gets the notification that only says there are new messages. One wake can bring in posts from several channels. Android then shows one notification per channel. The iPhone can show only one per push, so a mention leads it, whichever channel it is in, and the other channels with new posts are named. For a post the phone could not read, or one in a channel its stored state does not let the person see, the notification says only that there are new messages. It saves that state only for the posts it stores, so anything else it reads there keeps its key until the app reads its own copy. If the device's MLS epoch is stale (it missed a commit while offline), decryption fails gracefully to a content-free banner, and the app self-heals via normal channel sync on next open.

### 13.4 Signature Integrity Through the Push Path

Push-fetched messages remain Ed25519-verifiable end to end. The message-row signature is persisted alongside the text it covers, so verification reconstructs the same canonical payload (§15). For offline images, the file header itself carries the signature and public key (for a captionless image it is the sole signature carrier, signed over the file sentinel). Authorization checks validate the cryptographic author, never the transport or fetch path, so a relay or fetch node cannot forge attribution.

### 13.5 iOS On-Device Decryption (Notification Service Extension)

On iOS every push is handled by the **Notification Service Extension (NSE)**, a separate, short-lived process that iOS runs for each `mutable-content` push whether or not the app is running. Pushes do not ask iOS to wake or launch the app. If iOS launches it behind the screen anyway, the app opens no database and no relay session until the person brings it to the screen, and an app woken from suspension does nothing with the push. Content resolution on iOS therefore happens entirely in the NSE:

1. **Instant tier:** the NSE reads a shared App Group cache of sender names and avatars (written by the main app) to show the sender immediately.
2. **Fetch-and-decrypt tier:** if the live app is not on screen (checked via a heartbeat file in the App Group that the app rewrites every few seconds while it is shown), the NSE calls a dedicated Rust C-ABI entry point that runs the same fetch-node logic: connect to Hollow's relay in fetch mode, pull the buffered ciphertext, and decrypt it on-device with vodozemac (DMs) or OpenMLS (channels). The decrypted text is shown in the banner; **no plaintext or ciphertext ever passes through Apple.**

When the app is on screen and already has the message, or the fetch reads the relay's whole queue and finds only messages the phone already holds, the wake has nothing new behind it. The same holds for a wake from a stranger or a blocked sender, a wake not sealed to this phone, a wake whose only new posts are in a channel the phone hides (§11.8), and a wake for a server the phone hides. Since 0.15.2 the extension holds Apple's notification filtering entitlement and shows nothing for any of these. A build without it (Hollow's own development build) files a neutral entry in the notification list instead, without lighting the screen or playing a sound, one per conversation at most, never in place of an unread banner. The extension shows nothing only when it knows the wake is empty. A fetch that is cut short or meets a message it cannot open counts as new and alerts as before. So does a wake the extension cannot judge. After a restart and until the first unlock the phone cannot read its own files, so every wake alerts with the generic banner, and a wake for a server whose NSFW mark the phone cannot read gets the neutral one. While App Lock is on and the app is not on screen, every wake alerts with the generic banner, a stranger's too, since the extension does not look inside then. With the app on screen, a wake shows nothing whether App Lock is on or not. On Android, where nothing has to be shown, a background fetch that finds nothing new shows nothing. The relay paces direct-message wakes but never stops them. A phone's first 30 wakes in an hour come at least ten seconds apart, later ones at least two minutes apart. A wake that falls inside one of these pauses is not dropped. Each fetch reads one conversation, so the relay keeps a waiting wake for each person who wrote, and when the pause ends it sends one for each of them, three at most, with the rest following at the next pause. A relay that is shutting down spends up to five seconds sending what still waits, direct messages first, and anything it cannot send by then gets no notification. The messages themselves stay queued. If the push service reports that a phone's token no longer exists, the relay deletes the token and stops pushing to it. The number of waiting wakes is bounded too, and the busiest network address gives up its own first, so a crowd of new accounts from one place cannot push out a friend's wake.

The NSE opens the same shared SQLCipher database as the app (§2.4), which is why that database uses rollback-journal mode on iOS. The NSE's measured memory footprint (~3 MB) sits comfortably within Apple's 24 MB extension limit even with the full networking and cryptography stack linked in. To keep the NSE outside the protocol's source of truth, its decryption is designed so that a buggy extension can at worst show a wrong or missing banner, never corrupt the canonical message ratchet. On every phone a banner never names a server the phone hides (§11.8), and a wake for an NSFW server that the phone could not open shows no banner at all.

The same logging discipline applied to the relay (§12) applies to the extension: its diagnostic log records only timings, memory footprint, and payload *lengths*; decrypted content is rendered into the notification banner and nowhere else. Client-side diagnostic logs across platforms follow the same rule for message bodies and secrets (device-link pairing codes are logged by length only).

### 13.6 Push Under Multi-Device

The push path is the most cross-cutting place where the device/master split (§3) surfaces, because every layer it touches is keyed differently: the relay's push token and offline buffer are keyed by the **device** peer ID a socket authenticated with, while a person's display identity, conversation key, and database rows are keyed by the **master**.

- **Waking the right device:** a push token is registered under the device that registered it, and the relay buffers a message under the **specific device** the sender addressed. So the sender's offline targeting must reach each *real* offline device, not only devices currently in a room. Targeting expands a recipient's master to its **known, real, offline devices** (those in the signed device list with which the sender holds a session), distinct from the live-presence fan-out used for online delivery; a never-contacted ghost ID (§3.4) is excluded so it can never trigger a phantom push. For channels, the same expansion turns each offline **master** member into its real devices before the per-target `0x09` frame is emitted.

- **The fetch node authenticates as its device.** A woken device runs the fetch node under **its own device key**, because the relay will replay a buffered frame only to a socket presenting the exact device ID the message was buffered under, and will only push to that device's registered token. The fetch node still derives the master-paired DM room and stores rows under the **master** (resolving its own device→master and the sender's device→master from the locally-persisted device links), so a message woken on one device lands in the single shared conversation rather than a per-device thread. The database passphrase remains master-derived; only the transport identity is the device key.

- **Per-person notification grouping:** a multi-device *sender* may send from any of its device IDs, so the receiving client collapses the push `sender` device→master before resolving the display name/avatar and choosing the notification's grouping key. One person yields one notification card regardless of which of their devices sent.

A fresh single-device install is unaffected throughout: every device→master resolution is the identity map, so the push path behaves byte-for-byte as it did before multi-device.

### 13.7 Provider Independence (UnifiedPush)

Depending on Google to wake an Android phone is a dependency Hollow does not otherwise have, and it is one a self-hosted relay cannot satisfy at all: Firebase and APNs accept a push only from whoever holds the application's credentials, which is the official deployment. Android therefore supports **UnifiedPush**, in which the wake is carried by a distributor application the user installed and a push server the user (or their relay operator) chose.

The registration a device gives the relay is an opaque string either way. For UnifiedPush it is the device's push **endpoint URL** together with a Web Push public key set (`p256dh`, `auth`) that the distributor's connector generated **on the device**. The relay keeps exactly one registration per device, so choosing a distributor replaces the Firebase registration and the two can never both be live for one device.

The wake itself is encrypted **to the device** under RFC 8291 (`aes128gcm`) before it leaves the sidecar. The Firebase and APNs paths seal the same block the same way (§13.1), so here too the push server and the distributor see only ciphertext of fixed shape, and learn nothing beyond the fact and timing of a wake for one endpoint. The receiving connector decrypts on-device, and a message that does not decrypt is discarded, so an endpoint address leaked to a third party buys the ability to make a phone check its relay, nothing more.

Two consequences follow for the deployment. A self-hosted relay can send its own wake-ups with no Google or Apple account, because the sidecar needs no credentials for this path, only the ability to make an HTTPS request. And because the endpoint is a URL chosen by the client, the sender treats it as untrusted input: it must be `https`, and its host must resolve to a public address, checked at the moment of connection rather than earlier, so that no client can aim the sidecar at a service inside the relay's own network.

**The user's choice holds.** When the chosen distributor stops working (it is uninstalled, turned off, or refuses registration), the choice is kept and the application retries on its own: at start, on return to the foreground, when the network changes, and on a slow timer, so it resumes as soon as the distributor works again. Whether Firebase may wake the phone in the meantime is a separate setting, on by default; with it off, the relay holds no Firebase registration for the device and the phone receives no wake-ups until the distributor recovers, and the outage is shown on the home screen.

iOS has no equivalent. Apple wakes a terminated application only through APNs, under the application's own credentials, so the iOS path is unchanged.

---

## 14. WebRTC Transport Layer

### 14.1 Architecture

The WebSocket relay handles signaling (SDP offers/answers, ICE candidates). WebRTC data channels and media tracks handle the heavy payload: file bytes, vault shard bytes, voice, video, and screen share. This separation means ~85-90% of data transfer bandwidth is direct peer-to-peer with zero relay involvement.

### 14.2 ICE Configuration

- **STUN server:** the relay's own coturn (`stun:<relay>:3478`) and no other, for server-reflexive candidate discovery; no public STUN service sees a client's address. A self-hosted relay without TURN runs no coturn, so its clients have no STUN either.
- **TURN server:** Self-hosted coturn on the VPS for peers behind symmetric NATs.
- **Dual-stack (IPv4 + IPv6):** The relay, STUN, and TURN infrastructure all listen on both address families, and clients gather IPv6 ICE candidates wherever the OS provides them. The app dials a relay's IPv6 and IPv4 addresses side by side (Happy Eyeballs, RFC 8305), so a relay whose IPv6 address never answers still connects over IPv4 within a second. When both peers have IPv6 there is no NAT in the path, so connections that would fail IPv4 hole-punching (symmetric NAT, carrier-grade NAT, common on mobile networks) complete directly instead of falling back to TURN. This benefits exactly the peer pairs most likely to need relayed media otherwise.
- **Optional relay-only mode:** an off-by-default per-account setting restricts candidate gathering to relay candidates for real-time connections, hiding the user's address from co-participants at the cost of latency and quality (§6.4).

### 14.3 Signaling Flow

1. Peer A creates an `RTCPeerConnection` and generates ICE candidates.
2. A sends the SDP offer + ICE candidates to B via the relay (small signaling messages).
3. B creates its own `RTCPeerConnection`, sends the SDP answer + ICE candidates back.
4. ICE negotiation completes (~200ms). Direct P2P connection established (or TURN fallback).
5. Data/media flows over the WebRTC connection, with zero relay bandwidth.

### 14.4 Connection Types

| Service | Connection Type | Encryption |
|---------|----------------|------------|
| File transfer | RTCDataChannel | DTLS + AES-256-GCM file encryption |
| Vault shard transfer | RTCDataChannel | DTLS + AES-256-GCM shard encryption |
| Voice calls | RTCPeerConnection audio tracks | DTLS-SRTP + SFrame |
| Video calls | RTCPeerConnection video tracks | DTLS-SRTP + SFrame |
| Screen share video | Separate RTCPeerConnection | DTLS-SRTP + SFrame |
| Screen share audio (Windows and Linux, direct) | Audio track on the share's RTCPeerConnection | DTLS-SRTP + SFrame |
| Screen share audio (all others) | RTCDataChannel (type 0x03) | DTLS (Opus, outside the voice pipeline) |

### 14.5 Glare Resolution

When two peers simultaneously attempt to establish a connection, the **polite-peer protocol** resolves the conflict: the peer with the lexicographically smaller peer ID drops its own offer and accepts the remote one. ICE candidates arriving before the connection is ready are queued.

### 14.6 Backpressure

`getBufferedAmount()` monitoring prevents WebRTC data channel SCTP buffer overflow. The sender pauses when the buffer exceeds the threshold and resumes when it drains.

---

## 15. Message Signing and Verification

### 15.1 Canonical Signing Payload

Every message carries an Ed25519 signature over a canonical string. Since 0.8.3 the signature covers the whole message structure (payload v2):

```
hollow-msg2:{type}:{context}:{sender}:{timestamp_ms}:{message_id}:{reply_to}:{file_id}:{order_us}:{lp_digest}:{text}
```

| Field | Value |
|-------|-------|
| type | `"ch"` (channel) or `"dm"` (direct message); edits reuse the base type, deletions use `"ch-delete"` / `"dm-delete"` |
| context | `"{server_id}:{channel_id}"` for channels; `"{recipient_peer_id}"` for DMs |
| sender | Sender's peer ID |
| timestamp_ms | Milliseconds since Unix epoch (i64) |
| message_id | The message's identifier and dedup key. From 0.15 it names its author and context (§15.2); older messages keep the random identifier they were sent with |
| reply_to | message_id of the replied-to message, or empty |
| file_id | Attachment id, or empty |
| order_us | Microsecond Lamport send stamp (same-millisecond ordering), or empty |
| lp_digest | SHA-256 (hex) of the link preview's length-prefixed fields (url, title, description, domain, site name, thumbnail bytes, and, where present, the card kind, author line and video target), or empty |
| text | Message body: the only field that may contain `:`, so it is last |

Absent optional fields serialize as empty strings. Binding these fields closes the v1 gaps: an attacker who could replay an otherwise-valid signed message can no longer re-target its reply, swap or add an attachment, rewrite its link preview into a phishing card, reorder it within a millisecond burst, or manipulate its dedup key.

**Albums (payload v3).** Several attachments sent together remain separate messages, each with its own identifier, file, ordering stamp and signature; what groups them is a shared album identifier, and that identifier is signed so that no party re-serving the messages later (a sync responder, a backfill peer, a relay on the plaintext public-channel path) can regroup or split a sender's items. A message that carries an album is signed over a distinct payload with one extra slot:

```
hollow-msg3:{type}:{context}:{sender}:{timestamp_ms}:{message_id}:{reply_to}:{file_id}:{order_us}:{lp_digest}:{album}:{text}
```

The version is selected by the presence of the album field in the received message, never by a separate version marker. Because the two payloads carry different prefixes, no byte string is valid under both: stripping the album from a v3-signed message makes the verifier rebuild a v2 payload the sender never signed, and adding one to a v2-signed message does the reverse, so both fail. The album identifier must be a hyphenated UUID; anything else, in particular a value containing a colon, is rejected before verification, since it would let the album slot and the text boundary shift. Messages without an album are signed exactly as before, so ordinary traffic is unchanged. Grouping trusts the signed identifier only together with the verified sender: items carrying the same album from different senders never merge.

**Fields added later (payload v4).** Each new signed field used to need a new payload version, and a client that did not know the version dropped the message whole. Version 4 ends that. It binds every optional field through one digest:

```
hollow-msg4:{type}:{context}:{sender}:{timestamp_ms}:{message_id}:{extras_digest}:{text}
```

`extras_digest` is the SHA-256, in lowercase hex, over each non-empty field the message carries, as a name and a value sorted by name. Each name and value is written as its UTF-8 length (a little-endian 64-bit integer) followed by its bytes, so no two different field lists produce the same bytes. The fields are the album, the reply target, the attachment, the ordering stamp, the link preview digest, a storage-box blob commitment, and each entry of an extension map of named values that later versions may add. A message is signed as version 4 only when it carries a blob commitment or a non-empty extension map, so every other message keeps its version 2 or 3 bytes. The prefixes differ, so a signature never verifies under another version, and removing or adding any field breaks it. The extension map is judged exactly as it arrived. It must already be sorted by name with no repeats and hold at most 16 entries, with names of 1 to 32 lowercase letters, digits or underscores and values of 1 to 1,024 bytes; a receiver never re-sorts it. No name may repeat one of the payload's own fields, because an album moved into the map would leave the digest unchanged while receivers stopped treating it as an album. Its bytes count toward the 64 KiB message limit.

The blob commitment is not a storage address. It is the SHA-256, in lowercase hex, of the tag `hollow-blob-pin1`, a random 16-byte salt, the blob identifier and the blob's size. The identifier is written as its UTF-8 length followed by its bytes, and the size as its own length (8) followed by its value, all three numbers as little-endian 64-bit integers. The salt will travel only with the blob's key, inside the encrypted file header. Someone who learns a blob identifier elsewhere cannot test a public post or an exported archive for it. A message carrying one must name a committed attachment. Version 0.15 verifies and keeps such messages but creates none; the sending side arrives with storage boxs. A channel post's device proof follows the same split: a version 4 post or edit is proven under its own domain tags, over the same digest less the link preview (a card attached later carries its own proof), so a proof made for one version never stands for the other.

From version 0.16 a direct message file over the send limit can also live on a storage box. Version 0.15 shows such a file as an ordinary card, and only when the author's own post, already verified, names that file under the commitment the file header carries. The file still downloads from the author like any other, and the bytes must match the hash its identifier commits to. When no one who holds the file is online, the card asks the reader to update. The blob reference inside the encrypted header carries the file's key. Version 0.15 keeps it unread for a later version to check, accepts it only from a device the author's or the reader's own roster counts, and erases it when the post is deleted or the file expires. Channel files never take this path. Version 0.16 checks each kept reference once, by the same rules as a newly received one, and deletes any that fails.

In 0.16 the author's app gives this reference to the author's other devices and to the friend the file was sent to, if that friend gets files from the box, and in both cases only to devices the person's roster counts. It can also come back. Someone who loses their only computer and restores from the recovery phrase holds none of these references, so the friend's app returns them along with the old conversation, each one only to the author of the post. The files open once the person has connected the box again. Large files in Saved messages do not come back this way, because no friend was ever given their references, and neither do those in a conversation the friend has cleared. The friend cannot vouch for what it returns, because the signature covers the blob's identifier and size but not the key. The author's app therefore treats a returned reference as a claim. It takes one only for a post of its own in that conversation that has none, or whose untested earlier reference from that friend does not name the author's box while the new one does. It looks for the file only on the box its own settings name, and keeps the file only if the bytes match the hash in the file's identifier. Until then it hands the reference to no other device. A false one costs one failed download, and that friend is not heard again for the file. A reference from one of the author's own devices replaces an untested one from a friend, and a device that lacks a reference for a large file asks for it the next time it syncs.

**How a blob is built (storage boxes, 0.16).** A file placed on a storage box is encrypted in 1 MiB chunks with AES-256-GCM, under a new random key for that file. Before sealing, the sender pads the file with zeros to its Padmé length, so a box sees which size class a file falls in (at most 12% above the real size) but not its exact size. Each chunk's nonce and associated data name the chunk's position, whether it is the last one, and the file's real size, so a box that truncates, reorders or resizes a file is caught at the first chunk a reader opens. Next to the chunks the box keeps an index, which holds a commitment to the file's key followed by the SHA-256 of each encrypted chunk. The blob identifier is the SHA-256 of that index, and it is what the blob commitment above names. AES-GCM on its own lets one ciphertext open under two different keys, and the signature does not cover the key, so without the key commitment a sender could show two devices two different files under one signed message. With it, a signed identifier opens with one key only. A reader checks the index against the identifier and the key before it decrypts anything, and checks each chunk against the index before decrypting that chunk.

**Re-signing a preview without editing the message.** A link preview is fetched by the sender while they type, and a fast sender can dispatch the message before that fetch returns. The card is therefore allowed to arrive afterwards, as a separate signed operation naming the original message. Because `lp_digest` is inside the signed payload, such an operation cannot simply amend the stored row: it carries a fresh signature over the *unchanged* text, timestamp, reply target, attachment and ordering stamp, with only the digest differing. Receivers reconstruct that payload from the row they already hold and reject the operation unless it verifies against the row's author, so a relay cannot use it to paste a card of its choosing onto a plaintext public-channel message. The row's edit stamp is deliberately untouched: a preview landing late is not an authorship event, and presenting it as one would train users to ignore the edited marker. The same operation with an empty preview clears a card, which is what an edit that removes the URL performs.

**Backfilled history carries what its signature covers.** Catch-up sync is how an absent peer obtains history, and a signed field is only as replicable as the data behind it. A batch carrying `lp_digest` without the preview it hashes would hand the receiver a row it can verify but cannot reproduce: the next peer syncing *from* that receiver would derive a different digest and reject the message as forged, so a message would survive exactly one hop past the peer that missed it. Backfill therefore ships the preview alongside its digest, and a receiver **recomputes** the digest from the shipped card rather than trusting the one on the wire. That ordering is what keeps the card inside the signature end to end: a responder, or on the plaintext public-channel path a relay, that substitutes a card produces a digest the author never signed, and the item is dropped rather than rendered. A digest arriving alone remains valid for a responder that holds no copy of the card; such an item verifies and is stored without one. The general property: whenever a signature binds a hash, the hashed object must travel every path the signature does, or replication silently terminates at the first peer that lacks it. The reverse holds for a message the receiver already has. A copy of it counts only when it names the same reply target, attachment, ordering stamp, album, blob commitment and extension map as the stored message, and the same post date for a channel post. A copy that names any other is a different version of the message, and the receiver drops it whole. A copy that passes may still bring an edit, because an edit's signature covers its new text and its own date. Anything that lands without new words, such as a preview, an edited mark or a late caption, must carry a signature over the date the stored message is checked under, which is the date of its last edit, or its post date if it was never edited. Any other signature would leave the message verifying under none of its own fields. Previews that arrive live or by push are checked the same way, against the stored message's date and never the date on the frame. A direct message's post date is not compared, because a message edited while it still waited to be sent leaves with the edit's date, so its sender and its receiver can hold different post dates under one signature.

**A backfilled item speaks only for its own row.** Each item's signature proves who wrote that item; it says nothing about the stored message its identifier points at. A receiver therefore lets an item change an existing message (its text, attribution, card, deletion state or file card) only when that message sits in the channel or conversation the item names and its author is the item's signer, judged from the stored row: the author's identity with devices collapsed to the master, or the key the stored signature names. A file card must describe exactly the file the item signed, and its ownership is judged against the item's verified author rather than a name the card carries. Channel history is accepted only from a current member entitled to read that channel, the same predicate that governs serving it.

**Device proof on channel posts.** A channel post is signed by its author's master key, which every device of that person holds, so a removed or stolen device could still post as the person through a replica that never heard of the removal. So a channel post and every edit also carry a proof by the device that wrote them, over the version they hold, text included, and deletions, link cards, reactions and file cards carry proofs of their own under separate tags. Live and in backfill, each needs a device the author's roster counts, a retirement window that covers it (§10.6), or a date before the server's cut. A server whose founding operation commits to the owner's recovery key is cut at its founding. No post on such a server predates its cut, so only the roster or a retirement window can admit one, whatever checkpoints follow. A backfilled edit is judged at the date of the post it changes. A post refused only because no roster of its author is held makes the member ask a member of another identity for that roster and catch the channel up once it lands, so a quiet member's posts are not lost.

The legacy v1 payload (`hollow-msg:{type}:{context}:{sender}:{timestamp_ms}:{text}`) covered the message text only, leaving the reply target, attachment, ordering stamp and link preview outside the signature. It was accepted alongside v2 during the 0.8.3–0.8.4 transition and removed in 0.8.5: a verifier that accepts a weaker payload lets the attacker, not the sender, choose which fields are covered. Signatures produced before 0.8.3 no longer verify; those messages display as unverified and are not replicated through sync.

### 15.2 Verification

1. Decode the sender's Ed25519 public key from the protobuf-encoded bytes.
2. Derive the peer ID from the public key (identity multihash → base58).
3. Verify that the derived peer ID matches the claimed sender.
4. Verify the Ed25519 signature over the canonical payload using strict verification (`verify_strict`), which rejects non-canonical signatures (small-order group elements, malleable S values).

If any step fails, the message is rejected. This prevents impersonation: even if an attacker can inject messages into the encrypted channel, they cannot forge a valid signature without the sender's private key.

**The message identifier names its author.** Until 0.15 a message identifier was 32 random hexadecimal characters chosen by the sender and bound to no one. Every store keeps the first message it sees under an identifier, so a member who copied an identifier and posted under it before a device held the real message left that device holding the copy. Replies, reactions, edits, deletions, pins and file cards that named the identifier then landed on the copy. From 0.15 a new message's identifier is `m1`, then a random 12-byte nonce, then the first 16 bytes of a SHA-256 hash, both in hexadecimal. The hash covers the tag `hollow-mid1`, the author's master peer ID, the context the signature binds (`{server_id}:{channel_id}`, or the recipient's master peer ID for a DM) and the nonce, each written as its length in bytes (a little-endian 64-bit integer) followed by its bytes. The nonce travels inside the identifier, which every signature already covers, so the payload, the wire format and the stored records are unchanged, and a 0.14 client verifies such a message like any other. The identifier's shape alone selects the rule, so no sender or relay can make a verifier skip the check.

Signer and verifier both refuse a message, edit, late link preview or file sentinel (types `ch` and `dm`) whose `m1` identifier was made for another author or context. Deletions are exempt, because a moderator may sign one, and the stored-message check judges who deletes. Every store refuses such a message as well, and refuses a file card under an `m1` identifier unless the identifier names the card's author. A copy of a message a device already holds reaches the screen only when it comes from the same author in the same channel or conversation. On upgrade each device removes, once, every stored `m1` message whose identifier does not name its author. File cards under that identifier go with it, except those from the author it names. The device then asks for each removed identifier again, once a session for up to seven days, until the real message is back. It asks in the channel or conversation the identifier names, which may differ from where the copy sat, and asks nobody when that is a channel the device may not read. In a channel it asks a member for those identifiers by name, which only clients from 0.15 on understand, and the real message's author made its identifier with such a client. In a direct message it asks the friend for the whole conversation.

Messages from before 0.15, and every message a 0.14 client still sends, carry identifiers that name no author, and for them the old weakness remains. A device that lacked the real message when another member's copy under the same identifier arrived keeps that copy. Synchronization can still bring such a copy to a device that lacks the message, for as long as old history is synchronized, so this gap never closes on its own. Nothing records which of two validly signed copies came first. Only pinned messages are repaired, because a pin records whose message it pins. Apart from those, a device never replaces a message it already holds, and never shows another author's copy of it. Once 0.14 clients are no longer supported, a live message under an old-style identifier will no longer be stored directly and will arrive through synchronization instead.

Because the signed sender is the author's *master* identity (§3.3), verification doubles as an **attribution-convergence** mechanism. When a node holds a stored message whose locally-recorded sender disagrees with an incoming, signature-verified copy of the same message (delivered via channel synchronization from any member that holds the authentic copy), the node repairs the stored attribution to the verified sender. This is unforgeable by construction: the repair is gated on the same full verification above, so it can only ever replace an attribution with one that the master's key has signed, never introduce a forged one. The mechanism exists so that a record stored before per-person attribution was applied (for example, one keyed under a specific device rather than its master) self-corrects on the next sync rather than remaining permanently misattributed.

### 15.3 Timestamp Integrity and Causal Ordering

The timestamp in the signature payload is authoritative. The UI hydrates its display timestamp from the Rust-signed value, not from the local clock. This prevents timestamp manipulation on the receiver side.

**Causal ordering (Lamport stamping).** In a serverless system, message order is determined by sender-issued timestamps, and wall clocks on different machines are never perfectly synchronized. Naively stamping from the local clock lets a reply sort *before* the message it answers whenever the replier's clock runs behind. Each device therefore maintains a Lamport clock over chat messages: every message it stores (received live, via synchronization, or its own) advances the clock to at least that message's stamp, and every message it sends is stamped strictly greater than everything it has seen (`max(local clock, highest seen + 1)`). Since a reply can only be composed after its antecedent was received, replies always order after their antecedents, on every device, regardless of clock skew. The signed timestamp and the microsecond ordering key derive from the same stamp, so no two ordering keys can disagree. A clamp bounds how far a peer's future-dated stamp can advance the clock, so a device with a wildly wrong clock (or a malicious stamp) cannot drag other members' subsequent messages into the future. Concurrent messages (neither sender having seen the other's) have no canonical order by construction; devices converge on the deterministic stamp order.

### 15.4 Edit and Delete Signing

Message edits and deletions carry their own signatures over canonical payloads. An edit signs the edit timestamp and the new text; a deletion signs the deletion timestamp and the text at deletion time (evidence of what was removed). Under payload v2 both also bind the row's structural fields, message_id included, so an edit or delete signature cannot be replayed onto a different message, and a sync responder cannot graft forged attachments onto an edited row. The edit chain is preserved: each edit records the previous signature, public key, and timestamp, creating a verifiable history. Deletion operations are signed events, not tombstones.

Live ingest requires a valid signature on edits, deletions, and reactions on every surface (MLS channels and DMs).

---

## 16. The Rat Files (Cryptographic Evidence)

Hollow's architecture ensures that **nobody can remotely destroy evidence**. Messages are digitally signed, locally stored, and distributed; no central authority can issue a "delete from all devices" command.

### 16.1 Evidence Properties

- **Non-repudiation:** Every message carries an Ed25519 signature. The sender cannot deny authorship.
- **Integrity:** Any modification to a message invalidates its signature.
- **Unforgeable:** Unlike screenshots, Hollow message proofs are cryptographically verifiable by any third party with standard Ed25519 tools.
- **Survivable:** Even if the server owner kicks everyone and dissolves the server, evidence persists on ex-members' devices.

### 16.2 Message Proof Export

Any message can be exported as a JSON proof containing:
- Message text, timestamp, and context (server/channel or DM)
- Sender's Ed25519 public key
- The canonical signing payload
- The Ed25519 signature
- Verification instructions

Anyone can verify the proof independently using standard Ed25519 libraries, with no Hollow installation required.

### 16.3 Archive Format (.hollow-archive)

A portable, cryptographically verified export format for conversation history:

- **Per-message signatures** preserved from the live database.
- **Edit history** with per-edit signatures (old text, new text, timestamps, each independently verifiable).
- **Deletion records** with per-delete signatures (the deleted text is preserved, the delete operation itself is signed).
- **Reaction removal evidence** (who removed which reaction, when, signed).
- **File embedding** with SHA-256 integrity hashes (three modes: full, images-only, placeholder). A file over 34 MB, sent through a storage box, is listed without its bytes.
- **Archive-level signature:** The exporter's Ed25519 key signs a deterministic hash of the entire archive contents. This catches selective omission: it attests that the archive is the exporter's complete record. From format 2 the signature covers the hash under a `hollow-archive1` domain tag, like every other signed payload; format 1 archives, which signed the bare hash, still verify, and the format number is itself inside the hash. Hollow opens both formats and, since 0.14, writes format 2.
- **When it was last checked.** A channel archive may also carry the date the exporting device last compared that channel with another member's copy and found every message and change equal (§3.5), and the date that comparison started from. The viewer shows it as "Checked against one member's copy on DATE", adding "for messages from DATE2 on" when the comparison started after the oldest message in the archive. It is one member's word, bound to the device that made the comparison and covered by the signed hash; a copy of the database on another device does not carry it.
- **Where the history begins.** A device that knows it lacks a channel's start, because it cleared older messages or is still filling them in after joining, says so in the manifest. It records the date of the oldest message it holds the channel from, and why. The statement is read from the same state of the database as the messages, so it never claims messages the archive does not carry, and it sits inside the signed hash, so it cannot be dropped or moved without breaking the archive signature. It covers only where the history begins on that device and never claims a gap in the middle. An archive with no statement means only that the device knew of no gap at the start, never that it held the channel whole, since archives from older versions state nothing either. The export dialog shows the statement before the export, and a viewer opening someone else's archive presents it as that archive's claim; a statement the viewer cannot read opens as a gap of unknown cause rather than locking the archive. A channel with no known gap is written exactly as before, so older versions open both kinds.

### 16.4 Evidence Recovery (Cooperative Shard Gathering)

When a server is dissolved, ex-members can cooperatively reconstruct files they no longer have locally:

1. Ex-members who held vault shards still have them on their devices.
2. Shards can be exchanged via a relay-coordinated recovery pool or exported/imported as `.hollow-shards` bundles.
3. Once `k` shards are gathered for a file, Reed-Solomon decoding reconstructs the encrypted ciphertext.
4. Members who were in the server hold the MLS epoch keys to decrypt.
5. All original signatures remain intact and verifiable.

---

## 17. Gossip Overlay Network

### 17.1 Connection Subset Management

For large servers, maintaining a full mesh of WebRTC connections is impractical. Hollow limits persistent connections to 6-12 peers per server (50 total across all servers).

### 17.2 Peer Scoring

Peers are scored on five metrics:
- **Uptime ratio:** Connection duration relative to total time.
- **Average latency:** Round-trip time measured via data channel pings.
- **Bandwidth score:** Observed throughput on data transfers.
- **Shard overlap:** Number of shared vault shards (high overlap = high value for shard retrieval).
- **Reachability:** Whether the established connection runs peer-to-peer (host, server-reflexive, or LAN ICE route) or through a TURN relay. Directly-reachable peers score higher, because a mesh that leans on TURN still consumes relay-class bandwidth; neighbor rotation therefore drifts toward peers that offload the infrastructure.

Neighbor rotation runs every 300 seconds (5 minutes). The lowest-scoring peer is dropped and the highest-scoring unconnected peer is added. Max 1 rotation per cycle for stability. Separately, peer list exchange runs at adaptive intervals (120s/180s/240s, scaled by server member count) to share known peers with neighbors.

### 17.3 Gossip Broadcast

When a peer receives data tagged as broadcast (files, images), it re-forwards to its connected WebRTC subset (minus the source). This creates a gossip tree that covers 1000+ members in ~3 hops (~600ms), with zero relay bandwidth. Voice and video media flow over WebRTC media tracks (DTLS-SRTP, peer-to-peer) and are not gossip-relayed.

- **Broadcast deduplication:** Each broadcast carries a unique ID. Peers track recent IDs and drop duplicates.
- **TTL / hop limit:** 4 hops maximum to prevent infinite propagation. Default TTL is included in the broadcast metadata.
- **Fallback:** Fewer than 6 reachable peers → connect to all available.

**Server-state operation flooding.** Server-state (CRDT) operations also flood the overlay instead of transiting the relay. Because these operations are idempotent (an operation log deduplicates re-application) and self-validating (every receiver re-checks the *author's* permission before applying, regardless of who forwarded it), they are safe to flood by construction. A node re-forwards an operation to its neighbors only when that operation was *new* to its own log, so each node forwards a given operation at most once, propagation is bounded without global coordination, and only operations that passed validation spread. This removes both the relay's per-operation fan-out and the plaintext visibility the relay previously had into these operations; the relay path remains as an automatic fallback whenever a node's mesh links are not yet established, and offline members converge through normal state synchronization.

### 17.4 Peer Exchange

Connected peers share known peer lists for each server via `PeerExchange` messages sent directly to each neighbor (not broadcast). This enables peer discovery beyond the directly connected subset. Peer exchange is capped at 50 entries and only accepted from current gossip neighbors.

---

## 18. Censorship Resistance

Hollow reaches its relay over a WebSocket inside TLS on port 443, the same port and handshake as ordinary HTTPS. It ships no special transport for censored networks.

### 18.1 What Was Tried

Testing in 2026 against Russia's TSPU deep packet inspection covered three approaches:

- **Shadowsocks-2022** (`2022-blake3-aes-256-gcm`) worked on many ISPs, but TSPU recognised its traffic pattern on some and cut connections after about 20 seconds. It was removed.
- **Plain VPN protocols** (WireGuard, OpenVPN, IKEv2) were blocked outright.
- **A VLESS + REALITY (XTLS-Vision) tunnel**, which presents the relay connection as an HTTPS session to a well-known website, was built for the desktop client with a matching endpoint on the relay server. On the tester's network TSPU dropped every handshake that borrowed a well-known site's name.

The same field test showed that the direct connection to the relay was never blocked. The relay's own TLS on port 443 and the STUN and TURN ports all passed. The tester could not connect because of client bugs in how two people first become friends and open their direct-message room. Once those were fixed, Hollow worked over its standard transport with no tunnel at all.

The REALITY tunnel was removed from the client and from the official relay in version 0.12. A disguise the censor spots more easily than the plain connection it hides only adds code and attack surface.

### 18.2 Limits

The official relay is one known address, and a censor can block an address outright whatever the traffic looks like. Because the relay is a zero-knowledge pipe, anyone can run one at another address and members can move to it without any protocol change (§12.11). If a measured block of the standard transport appears, the candidates are CDN fronting and rotating relay addresses, chosen against that block rather than in advance.

---

## 19. Twitch Community Verification (Optional)

Server owners can optionally gate membership behind Twitch follow or subscription verification. This provides community identity verification without requiring any personal information.

### 19.1 OAuth Flow

Verification uses the **Device Code Grant** flow (OAuth 2.0 RFC 8628):

1. The client requests a device code from Twitch via the Twitch API.
2. The user visits a Twitch URL in their browser and enters the code.
3. The client polls for completion. On success, it receives an OAuth access token.
4. The token is used once to verify follow/subscription status, then discarded.

The verification flow runs entirely client-side. The relay never sees or stores the user's OAuth token; only the Ed25519-signed verification proof is broadcast to the server.

### 19.2 Verification Proof

After verification, a cryptographic proof is generated and broadcast to the server:

- The proof contains the peer ID, Twitch username, verification type (follow/subscriber), and timestamp.
- The proof is signed with the peer's Ed25519 key.
- Server members verify the signature and store the proof locally.
- The proof is re-verified on each server join if the owner requires "owner must be online" verification mode.

### 19.3 Privacy Properties

- No Twitch data is stored on the relay or any server infrastructure.
- The OAuth token is ephemeral: used once and discarded.
- Verification status is stored only in each peer's local encrypted database.
- The server owner's Twitch channel name and its public numeric ID are the only Twitch-related data shared among members. The owner's client resolves the ID from the name directly against Twitch with the owner's own token; no Hollow infrastructure is involved.

---

## 20. Support Credentials for Purchased Art

Hollow's artist shop sells profile art (frames, avatars, banners and bundles of them) through each artist's own storefront (Ko-fi today), entirely outside the protocol: the artist's store takes the payment and delivers the files, its webhook tells the shop an order was paid, and the shop mints the one-time code and mails it to the buyer. What the protocol adds is a **support credential**: a proof, carried on the buyer's profile, that this identity bought a given piece, verifiable offline by any viewer and unlinkable by the shop to any purchase. The art itself is not protected (there is no DRM; the files are content-addressed and travel peer to peer like every other asset), so the credential is the only thing a purchase produces that cannot be copied.

In the app, Buy opens the artist's Ko-fi item in the browser. In the EU the right to cancel a digital item ends only when the buyer agreed, before paying, to receive it at once and to lose that right, so Buy stays disabled until the buyer ticks a box saying so, for each piece. Builds installed from an app store show no price and no way to buy.

### 20.1 Blind Issuance

Each listing has its own **RSA-3072 issuing key**. A purchase yields a one-time code. To redeem it the client builds a message binding its own **master identity** to the listing:

```
"hollow-support-cred/v1" || type:u8 || len(master_peer_id):u16 || master_peer_id || item:32 || period:u32
```

where `item` is the SHA-256 over the listing's file hashes sorted ascending (so a bundle is one credential naming every file it carries, and a single piece is the same construction over one file), and `period` is reserved for the monthly supporter credential (zero for items). The client blinds the message under the listing's key (RSABSSA-SHA384-PSS-Deterministic, RFC 9474) and sends the code with the blinded value, without authentication, cookies or identity. The shop checks that the code is unspent and unrefunded, signs the blinded value with the listing's key, burns the code, and returns the blind signature. The client unblinds it and holds a signature it can verify locally.

The shop therefore learns that a code was redeemed and when, and nothing else: not which identity, not what the signature it produced looks like once unblinded. Because signatures are fully blind, the key is scoped per listing, so a code for one piece can only ever produce a credential for that piece.

### 20.2 The Trust Chain

A viewer must verify a credential with nothing but the client. Three tiers make that possible while keeping the root key offline:

- The **root** Ed25519 key, kept offline, whose public half is pinned in the client. It signs exactly one thing: the shop's issuer key.
- The **issuer** Ed25519 key, held by the shop, which signs each listing's RSA public key together with the listing's `item` hash under a domain-separated message.
- The **issuing** RSA key of the listing, which signs the blinded credential.

Every credential entry carries the whole chain (the issuing public key, the issuer's signature over it, the issuer public key, the root's signature over that, and the credential signature), so verification needs no fetch. Rotating the issuer never touches the client; only a root rotation would.

### 20.3 What Rides the Profile

Credentials ride the profile as a JSON array field, about 1.4 KB per entry, capped at three item credentials and one supporter credential inline (the light announce is the budget). The field follows the rules every other profile field follows (absent on the wire preserves, empty clears) and is **not** part of the profile signature: the credential already binds the master identity, and a viewer verifies it independently. On ingest, every receiver runs one validator: the root-to-issuer signature, the issuer-to-key signature, the key's size and shape, the recomputation of `item` from the listed parts, and the RSA signature over the message rebuilt from *that* profile's master identity. An entry that fails any link is dropped silently; one that verifies is stored exactly as it verified, re-serialized, so nothing a sender appended reaches the row. Entries are deduplicated by `item`, which is what keeps a second redemption of the same piece from meaning anything (PSS salts each signature, so the bytes differ; the claim does not).

A credential is bound to a master identity, so it replicates to that person's linked devices with their profile and survives reinstalls through the identity backup. Copying one onto another identity produces a signature over the wrong message and fails everywhere. Editing one into a local database has the same result on every other machine: before every announce the announcing client rebuilds the field from its own verified redemption records together with the entries its master identity already publishes, keeps only what verifies for that identity, and drops what the holder has removed, so a forged entry never leaves the machine it was typed on and a linked device that redeemed nothing still announces what its identity holds.

The holder controls the field. Hiding the marks publishes the same explicit clear that an identity with no credentials publishes, so a holder who hides is indistinguishable from one who never bought; the records stay on the device and unhiding republishes them. Removing a credential is final, because the code that produced it is spent and the shop signs no second credential for the same purchase.

The signature on each entry prevents forgery, not deletion, so the field itself carries a second signature by the holder's master key over the identity, the profile's timestamp and the field's bytes. A receiver that has once seen a valid field signature from an identity requires it from then on: a copy of that identity's profile whose field arrives unsigned or with a bad signature leaves the stored field untouched rather than clearing it, and so does a genuine but older announce replayed later. Before the first signed announce a receiver applies the field the old way, which is the one window a party able to rewrite an unencrypted announce in flight can use to make marks disappear, and only until the holder's next announce.

### 20.4 Twitch Identity as a Credential

The same construction vouches for a Twitch account. A Twitch handle on a profile used to be a claim signed by its own author, so a modified client could wear any streamer's name. Now a **Twitch owner credential** carries the account's numeric id and login as its parts, hashed under a domain of its own into `item`, and a `period` that for this type means time: a 90-day window, checked by every verifier against the clock with one window of grace, so a renamed or lost account stops being vouched for without any revocation traffic. The verifier is the shop host. It receives the user's own Twitch access token, asks Twitch who the token belongs to, and blind-signs under a key made for that login and window and chained to the same offline root. It learns that a login verified in a window and never which Hollow identity asked, because the message is blinded. The client verifies the key chain against the pinned root before it blinds anything, and the finished credential as any viewer would before storing it. The purple Twitch chip renders only from such a credential; an unverified handle renders nothing.

Server admission gated on a Twitch follow uses a second type that never rides a profile. A **follow credential** names the channel's id, a follow-age step from a fixed ladder of ten (any, 1, 3, 7, 14, 30, 60, 90, 180 and 365 days) and a subscription tier, each combination signed under its own key, so the only way to hold a credential for a step is for Twitch to have told the verifier that the follow is at least that old. The server owner's gate verifies the chain, the channel, the window and the joiner's master identity offline, then compares the step and the tier to the server's settings. A join that must wait for the owner to come online can carry the credential on the shared join ring, because it names the channel and a step, never the joiner's Twitch identity. Owners on this version refuse the previous self-reported proof outright.

### 20.5 Privacy Properties

- The shop never sees the buyer's identity at redemption and cannot recognise the unblinded signature later; a credential cannot be mapped back to an order.
- Redemption carries no authentication and the shop stores only the hash of the spent code and the moment it burned.
- Viewers verify offline against the pinned root; rendering a mark requires no network request and reveals nothing to the shop.
- The mark is a badge, shown whether or not the art is currently worn; it says the piece was bought by this identity, and the parts it names say exactly which bytes.

---

## 21. Verification and Correctness Assurance

Distributed, multi-device cryptographic logic is difficult to verify by manual testing alone, because many failure modes appear only with specific timing across several devices. Hollow's correctness rests on a **multi-node integration harness** that exercises the real protocol code deterministically.

### 21.1 Multi-Node Harness

The harness spins up *N* real node event loops in a single test process, each with its own Ed25519 keypairs and its own temporary SQLCipher database, wired together through an **in-process mock relay** rather than real sockets or TLS. The same Rust core that ships in the client runs in the harness, so the encryption, ratcheting, CRDT merge, and synchronization logic under test is the production logic, not a model of it. The mock relay reproduces the load-bearing, protocol-visible behaviors of the real relay (authentication, room join/leave, broadcast and direct routing, topic frames, offline buffering and replay, and disconnect events) so that reconnection and offline/online transitions are exercised faithfully.

### 21.2 Two-Layer Inspection

Multi-device bugs hide in the gap between the *master-collapsed* view that the UI presents and the *device-keyed* truth underneath. The harness exposes both layers: a UI-layer inspector that reads through the same resolver and CRDT accessors the application uses, and a raw-layer inspector that exposes per-device state (per-device MLS leaf membership, per-device Olm session status, raw device-keyed CRDT keys). A test can therefore assert precisely where the master-keyed and device-keyed layers should and should not diverge, the central invariant of the multi-device design (§3, §5).

### 21.3 Coverage and Scope

The harness self-verifies the **distributed-logic core**: DM messaging and sync/backfill (direction, signatures, deduplication, edits/deletes/reactions), friends and profiles, presence and typing, CRDT servers/channels/roles/permissions/bans, MLS group formation across per-device leaves at a shared epoch with cross-device channel decryption, device revocation (tombstone propagation, Olm/MLS cutoff, and the ghost-device liveness guard), and Olm key exchange and glare. It also covers the **control and signaling plane** for calls, voice channels, recovery pools, and file transfer (including the actual bytes over the relay fallback path). The harness runs in continuous integration as a required check, gating merges.

It deliberately does **not** cover the WebRTC media plane (audio/video pixels, SFrame on live tracks, ICE/TURN/DTLS), the Flutter UI, the FFI bridge, native push delivery (FCM/APNs and the iOS extension), identity at-rest unlock, or the real relay's C++ implementation. The application layer is addressed separately (§21.4); the remainder stays the subject of manual platform testing. The honest claim when the harness is green is therefore precise: *the distributed-logic core and the control/signaling plane behave correctly across many devices*, not that the entire application is verified.

### 21.4 Application-Layer Probes

A second harness closes part of the gap the first one leaves. An instrumented build of the real client, running the production interface code, foreign-function bridge, encrypted local database and node against the real relay, is driven through its own widget tree by a scripted command stream. It can address any control, read the application's own state, and assert on what is actually rendered rather than on what the protocol layer believes.

Several such instances run side by side on one machine, each with a separate identity and data directory, so a journey that spans peers (a friend request accepted, an invitation joined, a message delivered, a member removed) is asserted from both sides at once. This answers a class of question the multi-node harness cannot: not whether an operation converged, but whether the interface agrees with it once it has.

The layer stops short of the media plane. Video surfaces are composited outside the widget tree, so no capture of a rendered frame can demonstrate that video is flowing; only decoder and renderer statistics can, and that remains future work.

### 21.5 Fuzzing

The relay's parsers have libFuzzer targets of their own, ten of them, run every night. The Rust core has 23 cargo-fuzz targets as well, which feed the code that reads bytes from a peer, the relay, a push or another person's file before it trusts them: relay frames and seals, message envelopes, CRDT operation batches and the signed fold (any arrival order plus a catch-up round must agree), sync digests, rosters, destruction orders, join locks, file names and IDs, message signatures, shares, link previews, sticker packs, snapshot and archive zips, push wakes, sealed cards, MLS input, peer images and peer IDs. The same nightly job runs them after the relay's. About 30 million executions found no memory error and no panic. The file-name target found that a long name could still come out as a reserved Windows device name, which is fixed.

---

## 22. Summary of Cryptographic Primitives

| Component | Algorithm | Key Size | Purpose |
|-----------|-----------|----------|---------|
| Identity | Ed25519 | 256-bit | Keypair generation, peer ID derivation |
| Mnemonic | BIP-39 | 256-bit entropy (24 words) | Deterministic key recovery |
| DM encryption | Olm (Double Ratchet / Curve25519) | 256-bit | 1:1 message encryption with forward secrecy |
| Server encryption | MLS (X25519 + AES-128-GCM + SHA-256 + Ed25519) | 128-bit AEAD | Group message encryption with O(log n) member changes |
| Voice/video/screen share | SFrame (AES-128-GCM, MLS-derived keys) | 128-bit | Per-frame real-time media encryption |
| File encryption | AES-256-GCM | 256-bit key, 96-bit nonce | Per-file encryption before transfer/storage |
| Vault shards | AES-256-GCM (pre-erasure-coding) | 256-bit key, 96-bit nonce | File encryption before shard distribution |
| Erasure coding | Reed-Solomon | Adaptive k/m | Fault-tolerant distributed storage |
| Message signing | Ed25519 | 256-bit | Non-repudiable authorship proof |
| Relay auth | Ed25519 over the relay's domain and a one-use nonce | 256-bit | WebSocket authentication |
| TURN credentials | HMAC-SHA1 (1-hour TTL) | Shared secret | Time-limited TURN server access |
| CRDT ordering | Hybrid Logical Clock | 64-bit physical + 32-bit counter | Causal event ordering |
| Identity wrapping (password) | Argon2id + AES-256-GCM | 256-bit key, 128-bit salt | Identity keypair encryption at rest (password-protected) |
| Identity wrapping (OS keychain) | DPAPI / Keychain + AES-256-GCM | 256-bit key | Identity keypair encryption at rest (OS-bound) |
| Local storage | SQLCipher (AES-256-CBC) | 256-bit | Database encryption at rest |
| Content files | AES-256-GCM, chunked, per-file random key held in SQLCipher | 256-bit key, 96-bit nonce (64-bit file prefix + chunk index) | Attachment, media and cache encryption at rest; row deletion is the erase |
| Backup encryption | Argon2id + AES-256-GCM | 256-bit (64 MB memory cost) | Brute-force resistant account backup |
| Roster | Ed25519 statements by devices; recoveries signed by the recovery key and the master | 256-bit | Which devices belong to a person; the recovery phrase is the root (§3.2) |
| Duress slot | Argon2id + AES-256-GCM (own salt, fixed-size plaintext) | 256-bit key, 128-bit salt | A second secret that destroys instead of unlocking; indistinguishable on disk and in timing |
| Destruction order | Ed25519, signed by the recovery key (or by a device holding the phrase's permission), issue-time bound | 256-bit | Identity-wide wipe delivered by siblings or parked on the relay for offline devices |
| Per-device transport key | Ed25519 (random per device) | 256-bit | Per-device relay authentication; decouples device ID from identity |
| Device proof | Ed25519 by the device key, domain-separated per kind (server operations, channel posts and their changes, join lock links) | 256-bit | Lets every replica and the relay check that the device that wrote something still counts on its person's roster (§10.6, §12.16) |
| Device-link transfer | SPAKE2 on a 10-character code, then AES-256-GCM (`.hollow` backup under a random key) | 256-bit | Identity + DB transfer to a new device; the relay never sees the code's secret part (§3.4) |
| Mobile app lock | Argon2id + AES-256-GCM (+ OS secure enclave for biometric) | 256-bit | PIN/password/biometric launch lock over the identity-at-rest key |
| Twitch verification | Ed25519-signed proof | 256-bit | Verifiable community membership proof |
| Support credential | RSABSSA-SHA384-PSS-Deterministic (RFC 9474) blind signature, Ed25519 chain to a pinned root | RSA-3072 per listing, Ed25519 256-bit | Unlinkable, offline-verifiable proof that an identity bought a piece of art |

---

## 23. Threat Model

### 23.1 What Hollow Protects Against

| Threat | Protection |
|--------|------------|
| Message content interception | E2EE (Olm for DMs, MLS for servers). Only intended recipients hold decryption keys. |
| Relay compromise | The relay reads no content. A fully compromised relay learns routing metadata: peer IDs, which rooms they share, timing and size, each identity's roster, and a phone's push token and non-default notification settings, all held in memory and never logged to disk (§12.7). Every frame it forwards is signed by the sending device, so it cannot forge one in a device's name. |
| Push-provider metadata harvesting | Wake-up pushes carry no content, and the wake block (sender device ID, server and channel IDs, mention bit) is sealed to the device under RFC 8291 on every path (§13.1). Apple/Google see only that a wake arrived and when, with no grouping hint. The phone groups and replaces banners itself, and drops a repeated wake or one whose seal time is more than a day off its clock. All content is fetched from Hollow's relay and decrypted on-device. |
| Link-preview IP harvesting | Previews are fetched once, by the sender, and travel inside the encrypted message. A recipient's device makes no request to the previewed site to render the card, so posting a link into a large room reveals nothing about who read it. Without this, a link in a busy channel would enumerate its readers to whoever controls the URL. Playing an embedded video is the sole exception and requires an explicit tap, on a target the signature already covers. |
| Device-list tampering | A person's devices are a roster of statements, each signed by a device or by the recovery key (§3.2). The master key alone admits no device, every device signs its own consent, and an older roster cannot bring back a removed device. |
| Stolen/lost device | Remove it from any other device: contacts drop its sessions and MLS leaf at once, and it locks and erases itself after three days. In every server its later writes stop counting and the join lock moves away from it, even though it still holds the master key (§10.6, §12.16). A stolen device cannot keep the identity: the recovery phrase, typed on any device, starts over with only the devices you pick. A backup file restored elsewhere waits until one of your devices approves it, or until seven days pass with none of them refusing it, unless you used the recovery phrase to turn that seven-day path off (§3.6). |
| Voice/video eavesdropping | DTLS-SRTP between participants, plus SFrame per-frame E2EE on voice, every camera and screen-share video (§6.3). TURN servers and the forwarder see only ciphertext. |
| File content interception | AES-256-GCM per file. Relay and TURN see only encrypted bytes. |
| Man-in-the-middle on key exchange | Authenticated Olm key exchange + Ed25519 identity binding. |
| Storage shard snooping | Encrypt-then-erasure-code. Shards are encrypted; reconstructing all shards yields only ciphertext. |
| Removed member accessing new content | MLS epoch rotation on removal. New epoch derives fresh keys from randomness the removed member doesn't have. |
| Message forgery | Ed25519 signatures on every message. Invalid signatures are rejected. |
| Harassment by a specific peer | Master-keyed local blocking enforced at ingest (§12.14): DMs, friend requests, calls, and files from a blocked identity are dropped before storage or notification, from any of their devices. |
| Evidence destruction | Decentralized storage + cryptographic signatures. No central authority can delete data from other users' devices. |
| CRDT state manipulation | Author verification, a device proof checked against the author's roster, and role-based permission checks, each judged at the operation's place in the fold (§10.6). Unauthorized operations rejected. |
| Clock manipulation attacks | HLC drift bound (5 minutes). Far-future timestamps rejected to prevent LWW conflict gaming. |
| Resource exhaustion | Ed25519 authentication, access-key revocation where a relay enables it, message size limits (64 MB binary / 1 MB text), a per-connection and whole-relay budget for bytes held unsent, a circuit breaker that prices the work each socket causes, and connection limits (§12.5). |
| Privilege escalation | Permission checks on all state-changing operations. A CRDT operation's author is bound to the key that signed it, never taken from a self-reported field or from whoever relayed it. |
| Identity file theft | HKEYV1 at-rest protection. Identity file encrypted via DPAPI/Keychain (machine-bound) or Argon2id + AES-256-GCM (password). Stolen files are useless without the original machine or password. On macOS only a build carrying our Developer ID profile can read the key, and only after the app has checked its own code (§2.3). |
| Data folder browsed, copied or stolen | Content files are per-file AES-256-GCM ciphertext whose keys live in the SQLCipher database, so a copied folder yields nothing without the identity; uninstalling or wiping leaves only dead ciphertext. Not a defence for a running, unlocked session or for the "no protection" identity mode, where the identity file is plaintext. |
| Coercion at the unlock prompt | A duress code destroys the local data (and, from a running node, the whole identity) while showing nothing; both secrets cost the same to check. A forged or replayed destruction order fails the recovery-key signature, the link-time rule, or the applied-order rule; a malicious relay can only delay delivery. |

### 23.2 What Hollow Does Not Currently Defend Against

- **Traffic analysis:** message timing and size patterns are visible to the relay and network observers. Constant-rate padding is not implemented.
- **Local device compromise:** if an attacker has access to an unlocked device with the decrypted database open, they can read everything. This is true of any E2EE system. Identity at-rest protection (§2.3) mitigates offline attacks: the identity file is encrypted via DPAPI/Keychain (machine-bound) or a user password (Argon2id), so a stolen identity file is useless without the original machine or password. However, a live session with the wrapping key in memory remains vulnerable.
- **Relay availability attacks:** a malicious relay can selectively drop or delay messages. The current single-relay architecture has no failover. Multi-relay support is designed but not yet deployed.
- **Quantum computing:** end-to-end encryption (Olm and MLS) uses Curve25519 key exchanges, and so do the keys for files and media that travel inside it or derive from it. The DTLS connection between two current apps also uses ML-KEM (§6.4), but that covers only the hop. Migration of Olm and MLS to ML-KEM (Kyber) is planned but not prioritized for the beta.
- **Trust-on-first-use (TOFU):** peer identity verification relies on out-of-band fingerprint comparison. There is no certificate authority or web of trust. The recovery key is trusted on first sight too: someone who first meets an identity after a thief with its master key published a forged one keeps the forged one, while everyone who already knew the identity keeps the real one. An identity from before 0.12 publishes its real key at the first 0.12 start of a device that kept the phrase, so a forger has to act before that.
- **Someone who has your recovery phrase** is you to Hollow: they can recover the identity and remove your devices. Hollow never stores the phrase; keep your copy offline.

### 23.3 Relay Operator Trust Assumptions

The design assumes the relay may be **actively malicious**, not merely curious: anyone can run a relay, and the published attacks on federated messengers came from hostile servers. Such a relay learns routing metadata (§12.7) and can drop or delay what it carries. It cannot forge a message, a server change, a roster statement, a friend accept or a destruction order, because each is signed by a device or key the relay does not hold. Withholding is its real power: a relay that keeps a device removal from one contact leaves that contact sending to the removed device until it hears of the removal another way. An operator can also refuse a server, an identity or a network outright (§12.17); a client honours that only for those servers and its own login, never by dropping a conversation or switching relays.

The relay is also assumed to be **unreliable**: it may go offline, and clients auto-reconnect with exponential backoff.

The relay operator is **not trusted** with: message contents, encryption keys, file data, user profiles, message signatures, or any application-layer semantics.

### 23.4 Software Distribution and Update Integrity

The host that serves release archives and the version manifest is assumed to be **untrusted**. A hosting account is not part of the trust model, so the update channel carries its own integrity rather than borrowing the host's:

- **Signed manifest.** The version manifest is published together with a detached Ed25519 signature over its exact bytes. Clients embed the corresponding public key and reject a manifest whose signature does not verify. The host can serve bytes; it cannot produce a signature.
- **Pinned archives.** Each release entry names the SHA-256 digest and the size of every platform's archive. A client stops a download that runs past the signed size, sends nothing for a minute or takes far longer than its size allows, hashes the download as it streams, and keeps the file only when its size and digest match the signed manifest. Right before it extracts or installs anything, it hashes the archive again as it sits on disk. An entry without a digest for the client's platform is not installable through the updater, and one signed before sizes were added is capped at 1 GiB.
- **Rollback.** The desktop updater copies the new build beside the old one and swaps them by rename. It keeps the old build until the new one has stayed up for a few seconds, and puts the old one back if the new one exits sooner or any step fails, so a failed update leaves the previous version in place.
- **No downgrade prompt.** Only an entry strictly newer than the running build, by version and then by patch number, is presented as an update, so a replayed older manifest, still validly signed, cannot walk installs back to a build with known defects.
- **Transport.** Update downloads are accepted over HTTPS only.
- **Pinned native components and a signed build record.** The native code a release takes from outside the source tree is pinned by SHA-256: the ffmpeg build shipped on Windows, the Windows OpenSSL library, the media engine that plays video and the Android WebRTC library. A fetch or build that finds any other file stops. Each release publishes a SLSA provenance file listing the artifacts' digests, the source commit and these pins, signed with the manifest key under a separate signing context, so the signature cannot pass as a manifest signature.

What the manifest does not give is freshness. It carries no expiry and the client keeps no record of the newest version it has seen, so whoever controls the host can keep serving an older, validly signed manifest and hold back a newer release; it can withhold an update, never install one. The desktop updater checks the downloaded archive against the signed digest only, not against the operating system's code signature. On Android, releases from 0.15.1 on are signed with a password-protected release key kept off the repository. A signed key rotation ties it to the certificate earlier releases used, so an installed copy keeps accepting updates. Once the first rotated update is on a phone, the phone accepts updates signed by the release key only. Android 9 and later enforce this; Android 7 to 8.1 cannot read the rotation and stay on 0.15.0 with no further updates.

The two auxiliary feeds served from the same location, news and service status, are signed with the same key. Each signature covers a fixed prefix, the feed's name and the exact bytes, so it cannot pass for the manifest's signature or for the other feed's. A client shows a feed only when its signature verifies and drops it whole otherwise. The status feed carries a signed issue time. A client remembers the highest one it has accepted, capped at an hour past its own clock, and drops any copy issued earlier, so a host cannot bring back a notice that was taken down. Every notice carries an expiry. Feeds are read with a size cap and only displayed; nothing fetched through them is executed or installed, and news posts render no remote images. Outside this mechanism sit the signing key itself, which lives with the release engineer and never in the repository, and the installers distributed through the website, which rely on platform code signing rather than the manifest.

**Linux.** A Linux client is installed either as a portable directory or as a Flatpak, and the manifest carries a separate pinned archive for each, so an install can only ever fetch the artifact its own kind can apply. The portable kind replaces its own directory in place once the running process has exited and restores the previous build if the new one does not stay up. The Flatpak kind cannot modify its own read-only deployment at all: it hands the verified bundle to the host's Flatpak installer through the sandbox's host-command interface, and the restart is likewise performed from the host, since nothing started inside the sandbox outlives the application. The same bundles are also published in a self-hosted repository whose commits and summaries carry a GPG signature under a key embedded in every bundle and repository description, so the system-level update path verifies the publisher independently of the transport; an unsigned bundle is refused over an installation that originates from that repository.

---

## 24. Limitations and Future Work

- **No post-quantum end-to-end encryption:** Olm and MLS use Curve25519 key exchanges. If quantum computers eventually break elliptic curve crypto, intercepted ciphertext could theoretically be decrypted retroactively. The ML-KEM exchange on DTLS connections (§6.4) does not change this for messages, which never travel over them. A migration of Olm and MLS to ML-KEM (Kyber) is planned but not a priority.
- **No traffic analysis protection:** the relay uses native TLS via uWebSockets C++ with OpenSSL (direct TLS termination, no reverse proxy), which protects message *content* from network eavesdroppers. However, message *timing and size patterns* remain visible: an observer can infer who is chatting with whom based on when messages are sent, even without reading them. Defeating this would require constant-rate padding (sending dummy traffic to hide real messages), which is impractical for a chat app.
- **Single relay dependency:** multi-relay support with cross-relay room gossip is designed but not yet deployed. Horizontal scaling to millions of users via a swarm of relay nodes is the planned architecture.
- **No social recovery:** Shamir's Secret Sharing for key recovery via trusted contacts is designed but not implemented.
- **No web client:** Windows, macOS, Linux, Android, and iOS are supported. A Flutter Web build is a future target with no working build today.
- **Mobile media constraints:** voice and video calls (with SFrame E2EE), file transfer, DMs, MLS servers, vault, archive, and screen sharing with system audio (§6.8) all work on mobile. macOS below 13.0 cannot send screen-share audio (no capture API).
- **MLS post-compromise recovery:** since 0.13 devices refresh their own leaf keys in turns (§5.4), but a device that is rarely online with the app open keeps an old leaf longer, and in a large server each device's turn comes less often than daily.
- **Backdated writes from a stolen device:** server authority past the cut (§10.6) still compares a date the author picks, so a stolen device can place content at an old date through a replica that has not heard of its removal.
- **Voice channels above 16 people:** voice forwarding is off in 0.14 (§6.5), so in a larger voice channel a member hears only the people it has a direct leg to, until the media forwarder carries voice.
- **Push timing at Apple and Google:** wakes are sealed to the device (§13.1), but Apple and Google still see when and how often a phone is woken.

---

*This document describes the Hollow protocol as implemented in the Beta release. The protocol is subject to change. Check the GitHub repository for the latest updates. The relay server is open-source under the MIT License. The client application is open-source under the GNU Affero General Public License v3.0 (AGPL-3.0).*
