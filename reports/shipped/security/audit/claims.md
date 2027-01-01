# Hollow's security claims

What Hollow promises its users, one testable sentence each. Every threat,
requirement, matrix row and finding in this audit traces back to a claim. A
finding that traces to no claim means a claim is missing: add it here.

Written 2026-09-26 (audit phase A), from WHITEPAPER.md sections 2-23,
CLAUDE.md's rules and the product's own copy. **Vitalii approves this list**:
these are the promises, so they are his to make or withdraw.
**Approved by Vitalii 2026-09-26**, with every claim still to be verified by
the audit; C-23 withdrawn (AR-03).

Columns:
- **Against**: the attacker profiles (threat_model.md section 1) the claim
  must hold against. "All peers" = P-03 to P-08, each running any client
  they like.
- **Source**: where we already promise it.
- **Status**: `Believed` (no known break, not yet verified by this audit),
  `Broken` (a finding exists), `Overclaimed` (the public wording promises
  more than the design gives), `Undecided` (Vitalii decides whether we
  promise it).

## Identity and devices

| ID | Claim | Against | Source | Status |
|---|---|---|---|---|
| C-01 | Only a current device of mine or my recovery phrase adds or removes my devices; the master key alone admits nothing. No message from any other identity changes which devices count as mine, or which devices count as someone else's. | P-01, all peers, P-08, P-09 | WP 3.2, 23.1 | Fixed on local main (HOL-SEC-001, HOL-SEC-077; reworded with design ID-1, 2026-10-01; HOL-SEC-082: a backup the phrase left out rejoined on its old seven days), retest at release |
| C-02 | Nothing another identity sends can wipe, lock or destroy data on my devices. Only my recovery phrase (or a permission it signed for one device) orders my devices destroyed remotely; my own duress secret typed on a device wipes that device. | P-01, all peers, P-08 | WP 23.1 | Fixed on local main (HOL-SEC-001, HOL-SEC-077; reworded with design ID-1), retest at release |
| C-03 | A removed device stops getting anything at once: everyone who has seen the removal stops sending it DMs, server messages and media keys, and its old sessions are dropped. It locks, and erases itself after three days unless the recovery phrase is typed on it. | P-01, P-08 | WP 3.6 | Fixed on local main (HOL-SEC-077, design ID-1; note 1), retest at release; 0.14: a removed device also writes no server history, posts or edits past a server's cut (HOL-SEC-188, fixed on local security/0.14) |
| C-04 | A replayed older roster never brings back a removed device. | P-01, all peers | WP 3.2 | Fixed on local main (HOL-SEC-079: a flood of anyone's statements pushed removals out; HOL-SEC-080: a removed device's own vouchee kept itself; the relay holds removals too, HOL-SEC-078), retest at release |
| C-05 | Linking a new device hands my identity only to that device, and only after I confirm on a device I already hold. The relay never holds a secret that opens a link transfer; a relay that answers the code gets one guess. | P-01, P-02, all peers | WP 3.4 | Fixed on local main (HOL-SEC-002, reworded 2026-10-01; HOL-SEC-162: the code screens now say the code is only for a device you hold), retest at release |
| C-06 | A copy of my identity file is useless without my machine (keychain mode) or my password (password mode). | P-09 | WP 2.3, 23.1 | Believed; "no protection" mode excluded by design |
| C-07 | Typing the duress secret destroys local data and shows nothing, and checking it costs the same as checking the real secret. | P-09 | WP 23.1 | Fixed on local main (HOL-SEC-156: a wipe left Hollow files, log lines and the push registration behind; HOL-SEC-157: a duress code typed at a Settings prompt left the session running), retest at release |

## Direct messages and friends

| ID | Claim | Against | Source | Status |
|---|---|---|---|---|
| C-08 | Only the two people in a DM (and their own devices) can read it. The relay, the network and everyone else see ciphertext. | P-01, P-02, all peers | WP 4 | Believed |
| C-09 | A message shown as coming from a person was signed by that person's master key, and its text, attachments and album binding are exactly what they signed. | P-01, all peers | WP 15 | Believed |
| C-10 | The relay cannot insert itself into a key exchange, and cannot make me encrypt to a device that is not really my contact's. | P-01 | WP 23.1 (MITM) | Believed (fixed 0.8.2; HOL-SEC-145 and HOL-SEC-161 hardened session setup in 0.12) |
| C-11 | Comparing safety numbers verifies the person, and I am warned when a verified contact gains a new device. | P-01, all peers | contact verification | Believed |
| C-12 | A friend request or accept creates a friendship only with the identity that signed it, and an accept only answers a request I actually sent. | P-01, all peers | friend accept binding | Believed |
| C-13 | A blocked identity's DMs, requests, calls and files are dropped before they are stored or notified, from every one of their devices. | P-04, P-06 | WP 12.14 | Believed |

## Servers and channels

| ID | Claim | Against | Source | Status |
|---|---|---|---|---|
| C-14 | Server content is readable only by current members. A removed or banned member cannot read anything sent after the removal. | P-01, P-05 | WP 5, 23.1 | Believed |
| C-15 | Only holders of the required role can change server state (roles, channels, permissions, bans, kicks, ownership), and an operation claiming a false author is rejected by every client. | P-01, P-05 | WP 11, 23.1 | Believed; 0.14: an op counts past the cut only from a device its author's roster counts (HOL-SEC-188) |
| C-16 | Only the owner can delete a server. | P-01, P-05 | server delete tombstone | Believed |
| C-17 | Nobody can post, edit, delete or react as someone else, and mutes and bans are enforced by every receiving client. | P-01, P-05 | WP 15, moderation | Believed |
| C-18 | A restricted channel's messages, live and historical, reach only the people allowed to see that channel. | P-01, P-05 | #32, backfill gate | Believed |
| C-19 | Neither the relay nor any single member can add someone to a server's encryption group without the admission rules being met. | P-01, P-05 | WP 5 | Believed; see lead L-03 |
| C-20 | Retired in 0.14.4. Public channels were removed, so no current client sends a channel's messages unencrypted. A member on 0.14.3 or older that holds a channel as public keeps serving it to guests until the close (`ChannelPublicChanged` off, written once per channel by one admin device, harness `t7_b_a_channel_old_members_serve_as_public_is_closed_once`) reaches it, or until it updates; an admin on 0.14.3 or older can reopen it for older members only. (Was: a public channel's messages are signed by their authors and cannot be forged, even though they are not encrypted.) | P-01, all peers | WP 11.6 | Retired |

## Calls, voice and screen sharing

| ID | Claim | Against | Source | Status |
|---|---|---|---|---|
| C-21 | Call, voice, video and screen-share media are readable only by the participants. The relay, TURN and a media forwarder see ciphertext only. | P-01, P-02, P-10 | WP 6 | Fixed on local main (HOL-SEC-140: a share could pass the forwarder before it was encrypted); L-01 SFrame nonces checked safe; WP 6.3 corrected (a DM call's camera and gossip-forwarded voice are DTLS-SRTP only, still participants only), retest at release |
| C-22 | My screen share streams only to people who asked to watch it. | all peers | #38 | Believed |
| C-23 | Inside a call, a participant cannot make their media appear to come from another participant. | P-05 | none | Withdrawn: not promised, accepted risk AR-03 |

## The relay and metadata

| ID | Claim | Against | Source | Status |
|---|---|---|---|---|
| C-24 | A fully malicious relay sees routing metadata only: device peer ids, which rooms they are in, and the timing and size of traffic. From that it can tell which devices belong together and who talks to whom. It never reads content, profiles, names, server or channel details, friend lists, read state or any other data. | P-01 | WP 3.1, 23.1 | Reworded 2026-09-28 (Vitalii); held for 0.12 with HOL-SEC-062 (design A-D1) and HOL-SEC-072 (meetings), see note 2; 0.14: a computer's sibling mutes let the relay infer which of its identity's servers are age-restricted (R-RS-16, accepted by Vitalii 2026-11-12), and a self-hosted install's push fetch no longer dials the official relay (HOL-SEC-204) |
| C-25 | A malicious relay can delay or drop traffic, but cannot forge a message, a server change, a device list, a friend accept or a destroy order. | P-01 | WP 23.1 | Believed |
| C-26 | Apple, Google and UnifiedPush distributors never receive message content. A wake's sender device id and, for a channel, server and channel ids and mention flag reach them only encrypted to the device (RFC 8291 on every path). | P-11 | WP 13 | Reworded 2026-10-04 (Vitalii, AR-26): the old wording left out the channel fields (C-RP-05). FCM/APNs wakes sealed 2026-10-18 (0.12.2, track B6, AR-26 closed), with no APNs collapse id and a seal time the phone checks (24 h + 10 min either side of its clock, once per reader); 0.12.1 phones keep the plain block until they update. Test: `push-sidecar/test/fcm_message.test.js`, `push_seal_*` |
| C-27 | Reading a message with a link preview makes no request from my device to the linked site. | P-12 | WP 23.1 | Believed |
| C-28 | An invite link never reveals the server id to the website that serves it. | P-12 | deep linking | Believed |

## Files, assets and credentials

| ID | Claim | Against | Source | Status |
|---|---|---|---|---|
| C-29 | Nothing a peer sends can write a file outside Hollow's own folders or choose where it lands. | all peers | filename sanitisation | Fixed a third time on local main (HOL-SEC-129: link snapshots, backups and archives from someone else could write anywhere), retest at release; a fourth time 2026-10-06 (HOL-SEC-163: an iOS Save let a received file's name replace anything in the app's sandbox), local, ships with the next release |
| C-30 | File contents are end-to-end encrypted in transit, and content files at rest are unreadable without the identity. | P-01, P-02, P-09, P-10 | WP 7, 23.1 | Believed; 0.16: a file on a storage box is encrypted before it leaves the sender, and the box holds no key to it (R-E2-13, R-SN-04) |
| C-31 | An emote, sticker, avatar or banner shown for a hash is exactly the bytes of that hash, and assets nobody asked for are dropped. | P-01, all peers | asset rail | Believed |
| C-32 | A support or Twitch credential on a profile was issued by the shop's pinned root for that identity and cannot be moved to anyone else. | all peers | WP 19, 20 | Believed |

## Updates and distribution

| ID | Claim | Against | Source | Status |
|---|---|---|---|---|
| C-33 | The app installs only updates signed by Hollow's offline release key and never offers a downgrade. | P-10 | WP 23.4 | Holds (HOL-SEC-147 fixed: a manifest version reached file names and update scripts); residuals AR-21 (no freshness: the host can withhold an update) and AR-22 (Android signing key), stated in WP 23.4 |
| C-34 | A Flatpak installed from Hollow's repository accepts only bundles signed by Hollow's key. | P-10 | WP 23.4 | Believed |

## The device in someone else's hands

| ID | Claim | Against | Source | Status |
|---|---|---|---|---|
| C-35 | With App Lock on, no message content, name or notification is visible until unlock, and nothing appears above the lock screen. | P-09 | app lock | Fixed on local main (HOL-SEC-155: notifications showed content and a reply box, a link could open above the lock), retest at release |
| C-36 | Someone who copies my locked phone's app data pays an Argon2id derivation for every App Lock PIN guess, and a new PIN has at least six digits; a passphrase puts guessing out of reach. | P-09 | WP 2.6 | Decided 2026-10-04 (Vitalii): six-digit minimum (HOL-SEC-159), offline guessing without hardware limits accepted as AR-24 |
| C-37 | Logs never contain message content, keys, codes or passphrases. | P-09, support channels | logging rules | Fixed on local main (HOL-SEC-142: call keys reached the debug log; HOL-SEC-160: log lines and the support export held names and the link code), the C++ log filter checked in the regression pass |
| C-38 | A post its author deleted stays only with the server's members, kept as evidence; Hollow never serves it to guests or anyone outside the server. Copies delivered before the deletion cannot be recalled. | P-03, P-04, P-06 (any non-member: guests, ex-members) | channel sync, file requests | Added 2026-11-05 (Vitalii, from HOL-SEC-194); fixed on local security/0.14 c7caff62 |
| C-39 | Clearing a channel's history on my device stays on my device: other members keep their copies, and what my device serves never shows when or whether I cleared it. | P-03, P-05 (any member or guest my device answers) | Settings > Storage, Clear messages | Added 2026-11-05 (Vitalii, from AR-39); holds on local security/0.14 e45c0bec; residuals in AR-39 |

## What we do not promise

Stated so nobody reads a promise into silence (WP 23.2 plus what this audit
adds):

- Traffic analysis: timing and size are visible to the relay and the network.
- A compromised, unlocked, running device: whoever controls it reads what you
  read.
- Relay availability: a relay can drop or delay; there is no failover yet.
- Post-quantum security: key exchanges are Curve25519 today.
- Trust on first use: identities are verified by comparing safety numbers.
- Sender authenticity of media frames inside a group call (see C-23).
- The relay sees which device ids share which rooms, and that is how it routes.
- Quick recovery after a copied MLS state: since 0.13 leaves refresh in turns, at
  most daily and less often in large servers, and a device that is rarely online or
  runs 0.12.x keeps its leaf longer, so a one-time copy reads until then (AR-25).
- The person who runs a friend's storage box sees the IP address of a device that
  downloads from it, roughly how large the file is and when. The app uses such a box
  only after its user accepted the offer (0.16).
- Apple and Google see when a phone is woken and how often (AR-26 residual).
- A profile's name, picture and other fields are signed by the master key alone, so a
  stolen device can change them until the person signs them again (AR-42).

## Notes

1. **C-03 and the master key on every device.** WP 3.6: "all of a person's
   devices hold the master key". Until 0.12 that key was also the authority over
   the device list, so a stolen usable device could un-revoke itself, revoke the
   owner's real devices (they wiped themselves) and issue destroy orders (AR-02).
   Design ID-1 (built 2026-10-01, HOL-SEC-077) takes that authority off the master
   key: a device list is a roster of statements by current devices and by the
   recovery phrase, which no device stores. A stolen device can still remove other
   devices while it is a member; the owner types the phrase and every device the
   thief holds or vouched stops counting. Residuals: AR-15.
2. **C-24 and the relay assumption.** WP 23.3 assumes the relay is
   honest-but-curious. The Matrix attacks of 2022 all came from a malicious
   homeserver, and anyone can run a Hollow relay. This audit assumes an
   actively malicious relay (P-01) everywhere. WP 23.3 rewritten to that
   assumption on 2026-10-04.
   Reworded 2026-09-28: the old text also promised that the relay never learns
   contact lists or which devices belong to one person. Routing alone gives both
   away: every device of a person joins the same rooms (its own `inbox:{master}`
   among them) and is reached at the same instant, and two friends' devices share
   a two-person room. Hiding that takes cover traffic or a mixnet, which would
   cost bandwidth and battery and still fall to timing analysis on a small
   network, so the claim now promises what the design can keep: the relay reads
   no data, only routing. WP 3.1 rewritten to match on 2026-10-04.
   Held for 0.12 (HOL-SEC-062, 2026-09-29). The relay sees routing metadata: which
   devices join an identity's inbox room, so it can group one person's devices;
   room names; sizes and timing; a file transfer's id; a share room's root hash;
   data-channel SDP. It never reads message content, profiles, server state,
   friend lists or join requests. Meeting knocks, lobby frames, the host's other
   frames and the meeting Welcome ride sealed under the key the meeting link
   carries (HOL-SEC-072, 2026-09-29), so it reads no meeting name or host either.
   ID-1R (2026-10-02): the relay keeps each identity's roster in RAM to decide who
   reads its inbox. Rosters already rode in the clear as roster notices, so it
   learns nothing it could not read before.
   Phase E+F (2026-10-04): push preferences now carry only the settings that
   differ from the default (HOL-SEC-160) and the media forwarder keeps no sessions
   on disk; WP 12.7 and 23.1 now list what the relay holds in memory (rosters,
   push registrations and preferences, parked ciphertext).
