# Hollow Internal Security Review

**Internal security review**\
**Hollow version: 0.16.0**\
**Date: October 30, 2026; revised November 15 (0.14), November 25 (0.14.3), December 5 (0.14.4), December 10 (0.15.0), December 12 (advisories only), December 13 (0.15.1), December 17 (0.15.2), December 25, 2026 (0.15.3) and January 1, 2027 (0.16.0)**\
**Scope: the 0.16.0 release, tag `v0.16.0-beta`**\
**Review period: 2026-09-26 to 2027-01-01**\
**Author: Vitalii Rovinskyi**\
*This report was generated with the assistance of Claude (AI), and the review it describes was carried out with Claude agents directed by the author. Every decision on what Hollow must allow, every severity and every conclusion is the author's. This is not an audit by an independent firm.*

*Revision note: this edition was revised for 0.16.0 on January 1, 2027. It describes Hollow at the 0.16.0 release. The 21 advisories fixed in 0.16.0, the 20 fixed in 0.15.3, the five fixed in 0.15.2, the three fixed in 0.15.1, the 37 published with 0.15.0, the 16 fixed in 0.14.4 and the 39 fixed in 0.14.1 to 0.14.3 sit in their sections, and every total counts them. Since December 12, 2026 this report lists advisories only, the flaws that reached a version someone could install. What the reviews caught before a release is kept in per-release review records (`reports/shipped/security/reviews/`), and the 26 such flaws that were given HOL-SEC numbers keep them there (section 3.10). The findings table lists every number from 001 to 349. A number whose fix has not shipped is marked reserved until the release that carries it; at this edition none is. The 0.15.3 edition of December 25, 2026 stays in the repository's history (commit c52ae8f9), and so do the 0.15.2 edition of December 17, 2026 (commit c36de301), the 0.15.1 edition of December 13, 2026 (commit 2055c320), the 0.15.0 edition of December 10, 2026, revised on December 12 to list advisories only (commit a525eab2), the 0.14.4 edition of December 5, 2026 (commit 87111789) and the 0.14.3 edition of November 25, 2026 (commit 76455bc9). The 0.14 edition of November 15, 2026 stays with the 0.14.0 release, and the 0.13 edition of October 30, 2026 with 0.13.0.*

---

## 1. Executive summary

### What was reviewed

Hollow is a distributed, end-to-end encrypted chat and voice application: Rust core
(`rust/hollow_core`), Flutter app on five platforms (Windows, macOS, Linux, Android, iOS), and a C++ WebSocket relay
(`relay-uws`) that members or Hollow run. This review covered the Rust core, the relay and
its host, the parts of the Flutter app that make security decisions or handle untrusted
input, the push path, the release and update signing, the macOS app bundle and the
self-hosted relay's setup wizard, and since 0.16 the storage box program. It ran from
2026-09-26 to 2027-01-01, across the
releases 0.12.0 (2026-10-05), 0.12.1 (2026-10-16), 0.12.2 (2026-10-20), the 0.13 wave
(2026-10-22 to 2026-10-24, released as 0.13.0 on 2026-10-30), the 0.14 work
(2026-10-31 to 2026-11-15) and the patch releases 0.14.1 (2026-11-19), 0.14.2
(2026-11-21), 0.14.3 (2026-11-24) and 0.14.4 (2026-12-05), and the 0.15 work (2026-11-20 to
2026-12-10), released as 0.15.0 on 2026-12-10, 0.15.1 (2026-12-11 to 2026-12-13),
released on 2026-12-13, 0.15.2 (2026-12-14 to 2026-12-17), 0.15.3 (2026-12-18 to
2026-12-25) and the 0.16 work (2026-11-21 to 2027-01-01), released as 0.16.0 on
2027-01-01.

### Headline numbers

This edition reports 319 advisories, numbered between HOL-SEC-001 and HOL-SEC-349. Each
one was in a version of Hollow that people could install, or in the official relay while
it ran the flawed code. The numbers 166 to 169 were never used, and 26
numbers went to flaws the reviews caught before a release (see section 3.10).
Every advisory reported here is fixed. What a fix did not remove is recorded as a residual
in the finding and, where it is a decision, in the accepted-risk register (section 6).

The reviews also caught 26 flaws in code no release had carried yet, 24 written for 0.12.0
and 0.12.1 and two for 0.15.0. Each was fixed before its release. They are not advisories,
so the tables below leave them out, and the review records in
`reports/shipped/security/reviews/` list them (end of section 1).

| Severity | Advisories |
|---|---|
| Critical | 8 |
| High | 36 |
| Medium | 125 |
| Low | 146 |
| Info | 4 |
| Total | 319 |

Every advisory also has a class, so that the totals do not read as if every bug were a
break of confidentiality:

- **C**: confidentiality, integrity or authenticity, access control included (someone
  reads, forges, changes or decides something they must not).
- **A**: availability and robustness (a crash, a stall, lost or diverging state, an
  exhausted resource).
- **P**: privacy and metadata (who, when, where, presence, addresses, location).
- **S**: scale (a cost that grows too fast under honest load).

| Severity | C | A | P | S | Total |
|---|---|---|---|---|---|
| Critical | 7 | 1 | 0 | 0 | 8 |
| High | 29 | 7 | 0 | 0 | 36 |
| Medium | 64 | 46 | 14 | 1 | 125 |
| Low | 84 | 43 | 18 | 1 | 146 |
| Info | 2 | 0 | 2 | 0 | 4 |
| Total | 186 | 97 | 34 | 2 | 319 |

Where the fixes shipped:

| Fixed in | Advisories | Critical | High | Medium | Low | Info |
|---|---|---|---|---|---|---|
| 0.12.0 (relay fixes deployed ahead of it) | 143 | 8 | 28 | 61 | 44 | 2 |
| 0.12.1 | 1 | 0 | 0 | 1 | 0 | 0 |
| 0.13 (relay deployed 2026-10-23) | 14 | 0 | 2 | 5 | 7 | 0 |
| 0.14 (relay fixes deployed ahead of it) | 20 | 0 | 3 | 8 | 9 | 0 |
| 0.14.1 | 2 | 0 | 0 | 0 | 2 | 0 |
| 0.14.2 (relay setup fixes on `main` ahead of it) | 7 | 0 | 0 | 2 | 5 | 0 |
| 0.14.3 (with relay 0.14.3; one relay setup fix on `main` ahead of it) | 30 | 0 | 0 | 9 | 20 | 1 |
| 0.14.4 | 16 | 0 | 0 | 6 | 10 | 0 |
| 0.15.0 (with relay 0.15.0; HOL-SEC-256 and 257 went with features 0.14.4 removed) | 37 | 0 | 0 | 13 | 23 | 1 |
| 0.15.1 | 3 | 0 | 0 | 0 | 3 | 0 |
| 0.15.2 | 5 | 0 | 0 | 3 | 2 | 0 |
| 0.15.3 | 20 | 0 | 2 | 10 | 8 | 0 |
| 0.16.0 (with relay 0.16.0) | 21 | 0 | 1 | 7 | 13 | 0 |
| Total | 319 | 8 | 36 | 125 | 146 | 4 |

### Verdict

The cryptographic building blocks Hollow uses (vodozemac for Olm, OpenMLS for groups,
Ed25519, X25519, AES-GCM, Argon2id, SPAKE2) were not where the problems were. The problems
were in the application layer around them, and they were serious. Before 0.12.0 a
message's valid signature or MLS authentication was often taken as permission to act.
That let any identity wipe another's device (HOL-SEC-001), let the relay open Olm sessions
in other devices' names (HOL-SEC-003) and seat itself in any server's encryption group
(HOL-SEC-041), and let the relay speak in any member's name on plaintext frames
(HOL-SEC-053). These and the other Criticals were fixed in 0.12.0 by redesigns rather than
patches: every relay frame is sealed by its sending device, MLS leaves are bound to device
keys and certified by their master, server state is a fold of signed operations from a
provable anchor, a person's devices are a roster rooted in a recovery phrase no device
stores, server joins go through a join lock, and locked server rooms hide their members
from outsiders.

The 0.13 wave found no Critical. Of its 14 findings, 9 are availability and robustness
(class A), 2 are scale (class S) and 3 are class C, all three Low. Two are High: a remote
crash of the node through a panic in a third-party image decoder (HOL-SEC-173), and memory
exhaustion of the relay box with large broadcasts (HOL-SEC-183). Both are fixed, and the
relay fix is deployed.

The 0.14 work found no Critical either. Of its 20 findings, 13 are class C, 5 are class A
and 2 are class P. Three are High. The macOS app could load libraries from outside its
bundle, and every signed build could open the identity key without a prompt
(HOL-SEC-187). A device its owner had removed from the roster could still write server
history with the master key (HOL-SEC-188). A received sticker pack was unpacked with no
size limit as soon as its card showed (HOL-SEC-205). All three are fixed in 0.14.

The three 0.14 patch releases fixed 39 more findings, none Critical or High. Eleven are
Medium, 27 Low and one Info; 17 are class C, 16 class A and 6 class P. The largest group,
14, came from building the phrase restore on the Welcome screen and reviewing the recovery
code it reuses. A
recovery could ask the person to approve the very device it had just cut off
(HOL-SEC-229), could leave that device unaware of the cut when it was away (HOL-SEC-227),
and on a server with no checkpoint could drop the members, bans and admissions the lost
device had written (HOL-SEC-216, 221, 230 to 232). In the unreleased Welcome restore as
first built, HOL-SEC-230 was High; it was fixed before that release. A member on another
relay could grow a copy of a server the owner never saw (HOL-SEC-211), and a members-only
relay whose key file did not read at start let everyone in (HOL-SEC-220). The metadata
strip that cleans photos and videos before they are sent could be stalled, crashed or
made to hold several times a file's size by a crafted file (HOL-SEC-267 to 269, 301 to
303), and it left metadata, a GPS trace or a location among it, in a few kinds of file
(HOL-SEC-304 to 309). The
background push fetch lost frames it read but did not show (HOL-SEC-244, 249).

0.14.4 fixed 16 more, none Critical or High. Six are Medium and ten Low; nine are class
C, three class A and four class P. Anyone who joined one of a person's servers could
learn that person's IP address through a direct connection the app answered by itself
(HOL-SEC-237), and a stranger sharing a room with us drew a signed key request from each
of our devices (HOL-SEC-236). A second look at the 0.14.3 recovery found that a member
the owner's settling dropped could keep the join key (HOL-SEC-234), and that a key the
lost device knew kept admitting while the restore waited (HOL-SEC-235). One call offer
could open hundreds of media sections and exhaust a member's memory (HOL-SEC-274), the
desktop video renderer freed a texture the engine still read (HOL-SEC-239), and an asked
holder or a server admin could get past the file size caps (HOL-SEC-270). The metadata
strip had never cleaned TIFF and four other formats, so their location left with them
(HOL-SEC-277), and the same held for camera raw files (HOL-SEC-278).

0.15.0 adds 37 advisories, none Critical or High. Thirteen are Medium, 23 Low and one Info;
15 are class C, 19 class A and three class P. Two of them sat in Keep & Seed and the guest page view, which
0.14.4 removed along with the flaws (HOL-SEC-256, 257). The largest group came from rebuilding history sync. A change to a channel post or a
direct message that a device missed live never reached it (HOL-SEC-245, 247), and a sync
page could stall a member's event loop or grow too big to arrive (HOL-SEC-255, 240). A
message id named no author, so a member could take a post's place on a device that lacked
the post (HOL-SEC-300). A review of server state found that a member could grow it past
the 16 MiB checkpoint cap through channels, pins, names, settings, emotes, bans and
membership records (HOL-SEC-258, 260 to 266). In an owner's restore after a device was
stolen, a flood of witness counts could keep the honest restore point out of the check and
make the thief's line the pick (HOL-SEC-288). The metadata strip sent photos and videos
under a name it did not list with all their metadata (HOL-SEC-283), and kept JPEG blocks
of a kind it did not know, a damaged Exif block among them (HOL-SEC-289).

0.15.1 adds three advisories, all Low; two are class C and one class A. In a DM call,
every screen-share leg after the first ran on DTLS-SRTP alone, without SFrame
(HOL-SEC-290). On macOS the debug log took libwebrtc's INFO lines, each call's ICE
password among them (HOL-SEC-292). During an owner's recovery, a member that had written
nothing in a server stopped counting itself until an unrelated rebuild, which fails
closed (HOL-SEC-291).

0.15.2 adds five advisories, three Medium and two Low; three are class C and two class A.
Our WebRTC plugin let a connected peer corrupt the app's memory, on Mac and iPhone when a
data channel closed at the wrong moment (HOL-SEC-294), and on Windows and Linux by opening
channels or streams while the app used them (HOL-SEC-296). A push notification could show
a post from a restricted channel the person may no longer see (HOL-SEC-295). On a
computer, saving a file from a server's vault could open its dialog over the app lock
(HOL-SEC-297). Picking someone in the @ list posted the private nickname we had given
them, and the stream overlay showed such nicknames to the stream's audience
(HOL-SEC-293).

0.15.3 adds 20 advisories: two High, ten Medium and eight Low; 13 are class C and seven
class A. Both High ones are about the microphone in a direct call. A caller with a modified
app could open it before the person called had answered (HOL-SEC-312), and the other person
in a call could make it disappear from the screen while the microphone stayed open
(HOL-SEC-315). Both were in every release from 0.3.1. They came out of the work on share
sound, when we read every place where the app takes a peer's media. The same reading found
sound that no control reached, on connections for files and shares (HOL-SEC-311) and under
a sender id nobody had named (HOL-SEC-313). Three concern who can see a shared screen:
a restricted voice room could take the server's key (HOL-SEC-316), a share could reach the
relay's forwarder without its own encryption (HOL-SEC-323), and a second connection could
outlive Stop sharing (HOL-SEC-324). A member could stop another member's app through the vault
(HOL-SEC-318, 319) or fill their disk (HOL-SEC-321). A meeting guest could keep others from
connecting (HOL-SEC-320), and the first viewer of a share could leave later ones with a black
picture (HOL-SEC-322). Staff who turned an access label cosmetic opened the channels behind it
to every member, while the app said the label opens none (HOL-SEC-314). In split view, editing
the categories of the server on the right sent its members the category names and channel ids
of the server on the left (HOL-SEC-317).

The other six came from work on phone saves, vault downloads and a newer WebRTC. Files picked
on a phone, and exports saved from an iPhone, stayed behind as plain copies, some of them after
a wipe and in device backups (HOL-SEC-325). An export on a phone could open its save sheet over
the app lock (HOL-SEC-326), which HOL-SEC-297 had left open. The archive viewer left an imported
archive's files in the temporary folder in plain (HOL-SEC-327), and could hand a video in it to
a decoder before the person tapped it (HOL-SEC-330). A member who sent a vault manifest first
could block another member's file (HOL-SEC-328). On Windows and Linux a connected peer could
crash the app through the WebRTC library (HOL-SEC-329).

0.16.0 adds 21 advisories: one High, seven Medium and thirteen Low. Eleven are class C, nine
class A and one class P. The High one is about availability. The app decoded a device id before it
looked at its length, so one post by any member who may post could stop the app of everybody
who received it (HOL-SEC-344).

Seven are about what happens after an owner loses a device. Three of them need no attacker:
after a second lost device (HOL-SEC-338, 339), or a month after an ordinary change of phones
(HOL-SEC-342), members and the owner's own devices could wait for a decision that never came.
Somebody with a stolen master key could cause the same with devices that never existed
(HOL-SEC-340). The other three are about what a stolen or lost device could still do. It could
decide its own loss (HOL-SEC-345), let people in with an invite key it knew (HOL-SEC-346), and
go on posting after its owner had removed it as retired (HOL-SEC-347).

The work on calls brought four, all Low. A camera or a microphone was sent with one of its two
layers of encryption when the inner one could not be set up (HOL-SEC-331, 332), a mute during a
change of microphones missed one of them (HOL-SEC-333), and a second press on Camera could turn
it on again (HOL-SEC-334). Pieces of vault files could still leave for a server the relay
refuses (HOL-SEC-341), also Low.

The storage work brought six, all Low. A lost device still on 0.12.0 was turned away by the
relay before it could hear the destroy order waiting for it (HOL-SEC-298). An M4A, M4B or
3GA recording still carried the time it was made (HOL-SEC-299). When a member removes a
device, the server's join lock has to move, and an app that was closed in between forgot to
do it (HOL-SEC-335). Two devices that removed each other kept the lock moving without end,
until it could not move for a kick or a ban either (HOL-SEC-336). Posts dropped in a rush of
messages were not always asked for again (HOL-SEC-337). And a message left before the note
about its key was safely on the disk, so a power cut at the wrong moment let a device use a
message key twice (HOL-SEC-343).

The last two are in the Windows sound plugin. A friend's call that ended at the first ring could
crash the app (HOL-SEC-348), and so did pressing play on a broken sound file somebody had sent
(HOL-SEC-349, Low).

We believe Hollow 0.16.0 keeps the promises in `audit/claims.md` as far as
tests can show, with the residuals listed per finding and in section 6. This belief rests
on an internal review, and the limits below are real.

### Limits of this review

- **One model family on both sides.** The builders and the hostile reviewers were Claude
  models. Fresh contexts and adversarial briefs help, but blind spots are likely
  correlated. This is the main reason an external audit is planned (section 3.11).
- **No formal model.** None of the protocols (frame sealing, the roster and recovery
  phrase, the join lock, the MLS authority rules) has a Tamarin or ProVerif model.
- **Fuzzing is partial.** The relay's network-facing parsers run under libFuzzer with
  ASan and UBSan daily in ten targets (about 1.36 billion executions in the first run of
  the first nine, no memory-safety report). The Rust wire parsers (sealed frames,
  envelopes, CRDT batches, rosters, archives and file names among them) have run under 23
  cargo-fuzz targets since 0.14, with about 30 million executions in their first run. The
  native media and decoding code is not fuzzed.
- **No penetration test of the deployed relay box** beyond the host checks in
  `relay-uws/deploy/check-host.sh`, and no bug bounty.
- **Native code is covered only at its edges** (section 2).
- **The authorisation matrix is agent-built.** Its citations were checked mechanically
  (1,737 citations, none wrong) and the open rows and a sample of fixed rows were re-read
  by hand; the other rows are agent-verified, and the matrix says so.

### What changed since the 0.15.3 edition

- **Twenty-one new advisories**, HOL-SEC-298, 299 and 331 to 349: one High, seven Medium and
  thirteen Low, all fixed in 0.16.0. They sit in sections 4 and 5, and the totals
  above count them.
- **After a lost device.** A test that failed now and then on fast computers led to
  HOL-SEC-338. Work on its repair and three hostile reviews of the fix found HOL-SEC-339, 340,
  342 and 345 to 347.
- **Calls.** The camera quality setting and its review found HOL-SEC-331 and 332, the fix for
  332 found HOL-SEC-333, and a hostile review of the background blur found HOL-SEC-334.
- **Files and ids.** The review of a change to the files of deleted posts found HOL-SEC-341.
  HOL-SEC-344 came from reading the code.
- **Sounds on Windows.** The media regression gate before the release crashed once, which led to
  HOL-SEC-348. The review of its fix found HOL-SEC-349.
- **The storage work** found six, all Low. The work on the
  relay's client floor found HOL-SEC-298. A run of the 0.16 work on several devices and the
  review that followed found HOL-SEC-299, which also closes a residual of HOL-SEC-283. Reading
  the join lock found HOL-SEC-335 and 336. A check with 225 posts in one go found HOL-SEC-337.
  A test phone that lost its power found HOL-SEC-343, which completes the fix of AR-30.
- **Requirements.** R-AR-23, R-CH-33, R-ME-28, R-ME-29 and R-ME-31 hold rules these fixes added, and
  R-AR-11, R-AR-20, R-CR-13, R-CR-14, R-E2-03, R-ME-13, R-RS-06 and R-RS-24 were tightened. R-E2-13,
  R-RS-29 and R-SN-01 to R-SN-36 are new with the storage boxes.
- **Storage boxes.** 0.16 is the first release in which a program other than the relay keeps
  people's data. A storage box holds encrypted files for the person who runs it. Sections 10b
  and 10c of `audit/requirements.md` hold its rules.

### What changed since the 0.15.2 edition

- **Twenty new advisories**, HOL-SEC-311 to 330, two High, ten Medium and eight Low, all
  fixed in 0.15.3. The work on share sound and its reviews found HOL-SEC-311 to 313, 315 and
  322 to 324. The work on opt-in and NSFW channels found HOL-SEC-314, 316 and 317, the reviews
  of the vault and file changes found HOL-SEC-318, 319, 321 and 328, and the review of a voice
  room fix found HOL-SEC-320. The work on saving files from a phone and its reviews found
  HOL-SEC-325 to 327, the review of a fix for archived videos found HOL-SEC-330, and the move
  to a newer WebRTC found HOL-SEC-329. They sit in sections 4 and 5, and the totals above
  count them.
- **Closed since.** The open ends of HOL-SEC-294, 296 and 297 are fixed in 0.15.3, and AR-20,
  an accepted risk about vault manifests, is closed with HOL-SEC-328.
- **Requirements.** R-CH-29, R-CH-31, R-ME-20, R-ME-21, R-ME-23 and R-AR-18 to R-AR-21 hold
  the rules these fixes added, and R-ME-01, R-ME-04, R-ME-06, R-ME-14, R-ME-17, R-ME-18,
  R-AR-16 and R-AR-17 were tightened.
- **Builds.** Up to 0.15.2 the Mac and iPhone apps took their Swift packages without fixed
  versions, so a build could pick up a newer package than the one we had tested. Since
  0.15.3 both apps build only from committed lock files. We know of no build that got a
  harmful package, and we do not count this as an advisory.

### What changed since the 0.15.1 edition

- **Five new advisories**, HOL-SEC-293 to 297, three Medium and two Low, all fixed in
  0.15.2. A hostile review of the push mention fix found HOL-SEC-293. A Mac crash report
  of December 13 and a hostile review found HOL-SEC-294, and the review of its fix and a
  sweep of the Windows and Linux plugin found HOL-SEC-296. The work on the iPhone channel
  banner found HOL-SEC-295, and a hostile review of the phone video save fix found
  HOL-SEC-297. They sit in sections 4 and 5, and the totals above count them. What the
  reviews of 0.15.2 caught before it shipped is in its review record.
- **Requirements.** R-ME-17, R-ME-18, R-PU-14 and R-AR-17 hold the rules these fixes
  added, and each names its finding. The code-maturity ratings were not judged again
  (section 7).

### What changed since the 0.15.0 edition

- **Three new advisories**, HOL-SEC-290 to 292, all Low and all fixed in 0.15.1. A
  hostile review of the screen-share work found HOL-SEC-290, a multi-node harness test
  HOL-SEC-291, and the iPhone screen-share work HOL-SEC-292. They sit in sections 4 and
  5, and the totals above count them. The 0.15.1 review record lists no catch.
- **Accepted risks.** AR-22 is narrowed: since 0.15.1 Android releases are signed with
  APK signature scheme v3 only, by a password-protected release key that rotates from
  the old certificate. The rest of the register, the claims and the code-maturity
  ratings are as at 0.15.0 (sections 6 and 7).

### What changed since the 0.14.4 edition

- **Advisories only.** Since December 12, 2026 the report lists only flaws that reached a
  version someone could install. The 26 flaws the reviews caught before a release moved to
  the review records in `reports/shipped/security/reviews/`. They keep their numbers, and
  the findings table names each one's record (section 3.10).
- **37 new advisories**, HOL-SEC-209, 210, 240 to 243, 245 to 247, 250 to 266, 279 to 284,
  286, 288, 289, 300 and 310, published with 0.15.0. Every number reserved at the 0.14.4
  edition is among them. They came from the design and code reviews of the 0.15 history
  sync work, a review of how far a member can grow server state, further reviews of the
  owner's restore and the metadata strip, and harness measurements of the client's relay
  pacing. The same reviews caught HOL-SEC-285 and 287 before release; they are in the
  0.15.0 review record. HOL-SEC-256 and 257 are advisories fixed in 0.14.4, because that
  release removed the features they sat in. They sit in sections 4 and 5, and the totals
  above count them.
- **Accepted risks.** AR-41 is resolved: every retire's post window now reaches at least
  the removal time. The relay takes no new join-lock link without a counted device's proof
  (HOL-SEC-210), which closes the part of AR-38 a removed device could use, and the 0.15
  relay refuses apps older than 0.14. The rest of the register, the claims and the
  code-maturity ratings are as at 0.14.4 (sections 6 and 7).

### What changed since the 0.14.3 edition

- **16 new findings**, HOL-SEC-233 to 239 and 270 to 278, all fixed in 0.14.4. They came
  from the hostile reviews of the release's tracks, a check of the claims an outside report
  made about Hollow (HOL-SEC-237, 238), issue reports (#166, #176) and a probe of the file
  types the metadata strip covers (HOL-SEC-277, 278). They sit in sections 4 and 5, and the
  totals above count them.
- **Advisories and catches before release are listed apart.** Every finding now says
  which released versions it affected, or `none (caught before release)`. 233 are
  advisories and 24 were caught before a release (the last two parts of this section).
- **Public channels and Hollow Share are removed.** Every channel is end-to-end encrypted
  for its server's members, the website no longer shows any channel, and claim C-20 is
  retired. Nothing over 34 MB can be sent. The reviews of both removals found HOL-SEC-270
  and 272.
- **Connections with non-friends go through the relay** unless both people allow direct
  connections, and no public STUN server is asked (HOL-SEC-237). The Privacy Policy says
  who can see a person's IP address.
- **Hardening without a finding.** The release provenance is signed with the manifest key
  under its own domain, and ffmpeg, the Windows OpenSSL DLLs and Android's WebRTC library
  are pinned by hash (ac1296bb).
- **Accepted risks.** AR-17 (guests previewing a server) is closed, since public channels
  and guest previews are gone. The rest of the register and the code-maturity ratings are
  as at 0.14 (sections 6 and 7).

### What changed since the 0.14 edition

- **39 new findings**, fixed in 0.14.1 (HOL-SEC-207, 208), 0.14.2 (211 to 214, 244, 248,
  249) and 0.14.3 (215 to 232, 267 to 269, 301 to 309). They came from hostile reviews of
  the patch tracks, the design and code reviews of the phrase restore and of the owner's
  way back into owned servers after a recovery, fleet runs of the real apps, a test that
  failed under load in the nightly suites, and reviews for the next release that reached
  released code. They sit in sections 4 and 5, and the
  totals above count them.
- **The findings table lists every number.** A number whose fix has not shipped is listed
  as reserved, with no detail, until the release that fixes it; numbers not handed out yet
  are marked as not used yet (section 3.10).
- **Hardening without a finding.** OS notifications on Android, macOS and Windows show only
  an avatar Hollow decoded and encoded itself, so no system image decoder parses a peer's
  file (240c634a, 560f04a3). The `url` crate moved to 2.5.9 for RUSTSEC-2026-0592
  (e0715c15).
- **Unchanged.** The accepted-risk register, the claims and the code-maturity ratings are as
  at 0.14 (section 7).

### What changed since the 0.13 edition

- **Twenty new findings**, HOL-SEC-187 to HOL-SEC-206, all fixed in 0.14. They came from a
  review of the installed macOS app, the hostile reviews of the 0.14 designs and code,
  probes written while building 0.14, three new STRIDE slices, a fuzz target and a review
  of the 0.14 dependency upgrades. They sit in sections 4 and 5 with the others, and the
  totals above count them.
- **Assurance.** The Rust wire parsers are fuzzed, and the relay's fuzz set has a tenth
  target, for its denylist. The STRIDE slices the 0.13 pass left out (server state, public
  channels, history sync) are written. A requirements list (`audit/requirements.md`) names,
  for each security rule, where the code enforces it and which test proves it.
- **The relay and older clients.** The circuit breaker enforces by default (4ccb0a10),
  after the official relay's shadow counters over 11 days, the G1 scale run and a probe of
  300 fresh sessions behind one address showed no trip. The paths kept for 0.12.2 and 0.13
  clients are gone: the legacy MLS leaf rebind, the old stand-in rule for anchored servers,
  the dual `revoked_devices` write, the state vector for self-certifying servers, the old
  discovery answer and the ring-control switch (550d6b01).
- **Media and archives.** A 1:1 call's camera carries SFrame like every other media path,
  and archives are written in format 2.
- **Accepted risks.** AR-12 and AR-39 are closed. AR-37, AR-38 and AR-40 to AR-46 are new.
  AR-01, AR-08, AR-11, AR-15, AR-17, AR-27, AR-35 and AR-36 changed (section 6.1).
- **HOL-SEC-161** has no residual left: 0.14 refuses a PreKey's small-order inner ratchet
  key too, and vodozemac 0.11.2 refuses small-order keys itself.
- **0.13 clients** stop seeing servers whose join lock a 0.14 device moved (AR-38), and
  their posts past a server's cut no longer reach 0.14 members. A signed status notice
  tells them to update.
- **Scorecard.** The code-maturity ratings were judged again for 0.14 (section 7).
  Authentication and access controls moved down from Satisfactory to Moderate after
  HOL-SEC-188; the other eleven ratings stay.

### Published advisories

These 319 findings were in a version of Hollow that people could install, or in the official relay while it ran the flawed code. Each one is an advisory, because anyone on an affected version was exposed until they updated. A flaw in the official relay counts as an advisory even when no released client used the feature it sits in, because the relay ran the flawed code. They are listed newest first, by the release that fixed them. The "Affected releases" column gives the released versions that had the flaw, as in the finding's file and its section 5 entry.

| ID | Title | Severity | Affected releases | Fixed in |
|-------------|--------------------------------|--------|----------------------|--------|
| HOL-SEC-349 | On Windows, playing a broken sound file somebody sent closed the app | Low | Windows, 0.12.0 to 0.15.3 | 0.16.0 |
| HOL-SEC-348 | On Windows a call that ended at the first ring could crash the app | Medium | Windows, 0.3.1 to 0.15.3; before 0.9.4 only with a ringtone of one's own | 0.16.0 |
| HOL-SEC-347 | A stolen device removed as retired could go on posting and acting as its owner | Medium | 0.14.0 to 0.15.3 | 0.16.0 |
| HOL-SEC-346 | After a second loss, an invite link the lost device knew kept admitting people | Medium | 0.14.4 to 0.15.3 | 0.16.0 |
| HOL-SEC-345 | A stolen device could settle its own loss | Low | 0.14.3 to 0.15.3 | 0.16.0 |
| HOL-SEC-344 | One message with an overlong device id could stop the app of everyone who received it | High | 0.12.0 to 0.15.3; through channel posts since 0.14.0 | 0.16.0 |
| HOL-SEC-343 | After a power cut, a device could encrypt two messages with the same key | Low | Windows, macOS, Linux and Android, 0.3.1 to 0.15.3; on iPhone at most the newest save was lost | 0.16.0 |
| HOL-SEC-342 | A month after an owner retired a device, their servers got no more checkpoints | Medium | 0.14.3 to 0.15.3 | 0.16.0 |
| HOL-SEC-341 | Pieces of vault files could still leave for a server the relay refuses | Low | 0.14.0 to 0.15.3 | 0.16.0 |
| HOL-SEC-340 | With an owner's master key, made-up devices could keep a server waiting without end | Medium | 0.14.3 to 0.15.3 | 0.16.0 |
| HOL-SEC-339 | Settling a second lost device reopened the first | Medium | 0.14.3 to 0.15.3 | 0.16.0 |
| HOL-SEC-338 | A restore by recovery phrase could leave a second lost device undecided | Medium | 0.14.3 to 0.15.3 | 0.16.0 |
| HOL-SEC-337 | Posts dropped in a rush of messages were not always asked for again | Low | 0.12.1 to 0.15.3; earlier releases never asked again | 0.16.0 |
| HOL-SEC-336 | Two devices that removed each other could keep a server's join lock moving without end | Low | 0.14.0 to 0.15.3 | 0.16.0 |
| HOL-SEC-335 | After a restart, a removed device could keep the key to a server's room | Low | 0.14.0 to 0.15.3 | 0.16.0 |
| HOL-SEC-334 | In a 1:1 call the camera could stay on after a press on Camera that had to wait | Low | 1:1 calls, 0.8.0 to 0.15.3 | 0.16.0 |
| HOL-SEC-333 | A mute during a microphone switch did not reach every microphone | Low | 0.8.0 to 0.15.3 | 0.16.0 |
| HOL-SEC-332 | The microphone kept sending when its SFrame layer could not be set up | Low | 1:1 calls 0.3.1 to 0.15.3; voice rooms and meetings 0.9.0 to 0.15.3 | 0.16.0 |
| HOL-SEC-331 | A 1:1 call kept sending the camera when its SFrame layer could not be set up | Low | 0.14.0 to 0.15.3 | 0.16.0 |
| HOL-SEC-299 | A sound recording left with the time it was made | Low | 0.15.0 to 0.15.3 | 0.16.0 |
| HOL-SEC-298 | The relay turned away a lost device on 0.12.0 before telling it to destroy itself | Low | the official relay and relay builds 0.15.0 to 0.15.3 | 0.16.0 |
| HOL-SEC-330 | Opening an imported archive could decode a video from someone else before a tap | Low | Windows and Linux 0.12.0 to 0.15.2; macOS and iPhone 0.14.1 to 0.15.2 | 0.15.3 |
| HOL-SEC-329 | On Windows and Linux a connected peer could crash the app through the WebRTC library | Medium | Windows and Linux, 0.3.1 to 0.15.2 | 0.15.3 |
| HOL-SEC-328 | A member's vault manifest, sent first, could block another member's file | Low | 0.12.0 to 0.15.2 | 0.15.3 |
| HOL-SEC-327 | The archive viewer left an imported archive's files in plain in the temporary folder | Low | desktop, 0.3.1 to 0.15.2; iPhone 0.8.0 to 0.15.2 | 0.15.3 |
| HOL-SEC-326 | On a phone, an export could open its save sheet over the app lock | Low | phones, 0.12.0 to 0.15.2 | 0.15.3 |
| HOL-SEC-325 | On a phone, picked and exported files stayed behind as plain copies | Medium | Android 0.4.2 to 0.15.2; iPhone 0.8.0 to 0.15.2 | 0.15.3 |
| HOL-SEC-324 | A second connection of a screen share could stay open after Stop sharing | Medium | 0.9.0 to 0.15.2 | 0.15.3 |
| HOL-SEC-323 | A screen share could reach the relay's forwarder without its own encryption | Medium | 0.10.0 to 0.15.2 | 0.15.3 |
| HOL-SEC-322 | The first viewer of a screen share could leave later viewers with a black picture | Low | 0.10.0 to 0.15.2 | 0.15.3 |
| HOL-SEC-321 | A member could fill another member's disk with copies made for sending | Medium | 0.3.1 to 0.15.2 | 0.15.3 |
| HOL-SEC-320 | A meeting guest could keep the other participants from connecting to each other | Low | 0.12.0 to 0.15.2 | 0.15.3 |
| HOL-SEC-319 | A shard's own header decided how much memory a rebuild reserved | Medium | 0.3.1 to 0.15.2 | 0.15.3 |
| HOL-SEC-318 | One member's storage pledge could stop the app of anyone opening a vault file | Medium | 0.3.1 to 0.15.2 | 0.15.3 |
| HOL-SEC-317 | In split view, editing one server's channel list sent it another server's category names | Low | desktop, 0.3.1 to 0.15.2 | 0.15.3 |
| HOL-SEC-316 | A restricted voice room could be sealed with the key of the whole server | Medium | 0.7.0 to 0.15.2 | 0.15.3 |
| HOL-SEC-315 | The other person could end a call on screen while its microphone stayed open | High | 0.3.1 to 0.15.2 | 0.15.3 |
| HOL-SEC-314 | Making an access label cosmetic opened its channels, and the app said it opened none | Low | 0.9.4 to 0.15.2 | 0.15.3 |
| HOL-SEC-313 | A voice sent under an undeclared sender id ignored deafen, volume and encryption | Medium | 0.3.1 to 0.15.2 | 0.15.3 |
| HOL-SEC-312 | A caller could open the microphone of the person called before they answered | High | 0.3.1 to 0.15.2 | 0.15.3 |
| HOL-SEC-311 | A connection for files or a screen share played sound its far end added | Medium | 0.3.1 to 0.15.2 | 0.15.3 |
| HOL-SEC-297 | On a computer, a file saved from a server's vault could open its save dialog over the app lock | Low | desktop, 0.12.0 to 0.15.1 | 0.15.2 |
| HOL-SEC-296 | On Windows and Linux a connected peer could corrupt memory by opening data channels or streams | Medium | Windows and Linux, 0.4.0 to 0.15.1 | 0.15.2 |
| HOL-SEC-295 | A push notification could show a post from a restricted channel the person may not see | Medium | Android 0.6.0 to 0.15.1; iPhone 0.6.0 | 0.15.2 |
| HOL-SEC-294 | On Mac and iPhone, closing a data connection at the wrong moment could corrupt memory | Medium | macOS and iOS, 0.4.0 to 0.15.1 | 0.15.2 |
| HOL-SEC-293 | The @ list, the user menu's Mention and the stream overlay sent the private nickname we gave someone | Low | 0.3.1 to 0.15.1 | 0.15.2 |
| HOL-SEC-292 | The macOS native log sink forwarded libwebrtc INFO lines, ICE passwords among them, into the debug log | Low | macOS, 0.11.1 to 0.15.0 | 0.15.1 |
| HOL-SEC-291 | Our own floor mark read as Missing when we authored nothing in the server, so the member stepped out of its own fold | Low | 0.14.0 to 0.15.0 | 0.15.1 |
| HOL-SEC-290 | In a DM call, every screen-share leg after the first ran without SFrame | Low | every release through 0.15.0 | 0.15.1 |
| HOL-SEC-310 | A HEIF image sequence's item list was freed and its Exif left behind | Info | 0.12.0 through 0.14.4 | 0.15.0 |
| HOL-SEC-300 | A message id named no author, so a member could take a post's place | Medium | every release through 0.14.4 | 0.15.0 |
| HOL-SEC-289 | A JPEG kept any block of a kind it did not know, a damaged Exif block included | Low | 0.12.0 through 0.14.4 | 0.15.0 |
| HOL-SEC-288 | A witness count flood keeps the honest restore point out of the check, and the thief's line becomes the pick | Medium | 0.14.0 to 0.14.4 | 0.15.0 |
| HOL-SEC-286 | A member an owner's restore dropped guessed its own standing, and its Leave could strand its seat | Low | 0.14.4 | 0.15.0 |
| HOL-SEC-284 | A big server's posts were priced below the relay's charge | Low | every release since the relay's circuit breaker was enforced (0.14.0), through 0.14.4 | 0.15.0 |
| HOL-SEC-283 | A photo or video under an unlisted name left with all its metadata | Low | every release since the metadata strip shipped in 0.12.0 (HOL-SEC-150), through 0.14.4 | 0.15.0 |
| HOL-SEC-282 | A new server's posts were priced as the biggest server's until the first tick | Low | every release since the client pacer shipped (0.13), through 0.14.4 | 0.15.0 |
| HOL-SEC-281 | The MLS commit cache took a commit's epoch from the frame's label | Low | every release since the MLS commit catch-up (August 2026), through 0.14.4 | 0.15.0 |
| HOL-SEC-280 | A late retire after a checkpoint ignored the window its base carried | Low | 0.14.0 to 0.14.4 | 0.15.0 |
| HOL-SEC-279 | A first checkpoint let a removed device's posts in after the fact | Medium | 0.14.0 to 0.14.4 | 0.15.0 |
| HOL-SEC-266 | Kick, ban and mute targets took any string | Medium | every release through 0.14.4 | 0.15.0 |
| HOL-SEC-265 | Membership events grew without bound per identity | Medium | every release through 0.14.4 | 0.15.0 |
| HOL-SEC-264 | Unbans needed no ban, pre-bans had no limit, and member records grew with every identity admitted | Medium | every release through 0.14.4 | 0.15.0 |
| HOL-SEC-263 | Emotes, stickers and labels had no stored cap, and removals minted stamps | Medium | every release through 0.14.4 | 0.15.0 |
| HOL-SEC-262 | Server settings took any key with any value | Medium | every release through 0.14.4 | 0.15.0 |
| HOL-SEC-261 | Nicknames, Twitch names and admission names had no length bound | Medium | every release through 0.14.4 | 0.15.0 |
| HOL-SEC-260 | Channels, their tombstones, pins and grants could grow a server past its checkpoint cap | Medium | every release through 0.14.4 | 0.15.0 |
| HOL-SEC-259 | A friend's DM sync pages landed whether we asked for them or not, with no limit | Low | every release with DM catch-up, through 0.14.4 | 0.15.0 |
| HOL-SEC-258 | Pins had no per-channel cap and outlived their channel | Low | every release with pins, through 0.14.4 | 0.15.0 |
| HOL-SEC-255 | A padded channel sync page could stall a member's event loop | Medium | every release with channel sync, through 0.14.4 | 0.15.0 |
| HOL-SEC-254 | The loopback media server served any file under the data root | Low | 0.12.0 through 0.14.4 | 0.15.0 |
| HOL-SEC-253 | A DM with an empty message id was stored and swallowed every later one | Low | every release through 0.14.4 | 0.15.0 |
| HOL-SEC-252 | A DM could take a channel post's message id and reach its reactions | Low | every release through 0.14.4 | 0.15.0 |
| HOL-SEC-251 | A DM sync page carried the file card of any file a row named | Low | every release through 0.14.4 | 0.15.0 |
| HOL-SEC-250 | The live DM reaction removal arm never checked which row it named | Low | every release through 0.14.4 | 0.15.0 |
| HOL-SEC-247 | A change to a direct message a device missed live never came back by catch-up | Low | every release through 0.14.4 | 0.15.0 |
| HOL-SEC-246 | Synced reactions and live removals skipped the emoji check | Low | every release with reaction sync, through 0.14.4 | 0.15.0 |
| HOL-SEC-245 | A change to a channel post that a device missed live never reached it | Medium | every release with server channels, through 0.14.4 | 0.15.0 |
| HOL-SEC-243 | The channel backfill gate let in pages from a key one roster had removed | Low | every release with design ID-1 rosters, through 0.14.4 | 0.15.0 |
| HOL-SEC-242 | A copy of a held message moved its signature onto the row without naming the row's other signed fields | Low | every release with v2 message signatures, through 0.14.4 | 0.15.0 |
| HOL-SEC-241 | A channel post with no message id was stored again each time sync served it | Low | 0.14.0 to 0.14.4 | 0.15.0 |
| HOL-SEC-240 | A history sync page could grow past the relay's frame limit and never arrive | Low | every release through 0.14.4 | 0.15.0 |
| HOL-SEC-210 | The relay let a join-lock chain from before device proofs grow without one | Low | the official relay and every relay build from 0.14.0 through 0.14.4 | Relay 0.15.0 |
| HOL-SEC-209 | A leader's catch-up responder could take the leader's KeyPackage unasked | Low | 0.14.0 to 0.14.4 | 0.15.0 |
| HOL-SEC-278 | A camera raw file other than DNG was sent with its location | Low | every release through 0.14.3 | 0.14.4 |
| HOL-SEC-277 | A TIFF, DNG, JPEG XL, Photoshop or 3GP file was sent with its location | Low | every release through 0.14.3 | 0.14.4 |
| HOL-SEC-276 | A voice channel camera turned off and on again was sent without SFrame | Low | every release whose voice channel cameras carry SFrame, through 0.14.3 | 0.14.4 |
| HOL-SEC-275 | A deleted access label could be assigned again and still opened its channel | Low | every release with access labels (#32), through 0.14.3 | 0.14.4 |
| HOL-SEC-274 | A peer's voice or call offer could open any number of media sections | Medium | every release with voice channels, through 0.14.3 | 0.14.4 |
| HOL-SEC-273 | A relay's TURN URI list could write past the desktop ICE server array | Low | every Windows and Linux release through 0.14.3 | 0.14.4 |
| HOL-SEC-272 | A channel post or change for a server with no local state skipped its live gates | Low | every release through 0.14.3 | 0.14.4 |
| HOL-SEC-271 | A join ask its joiner gave up was still admitted from the join ring | Low | every release with parked joins (0.12.0 on), through 0.14.3 | 0.14.4 |
| HOL-SEC-270 | An asked holder's stream and a raised server limit got past the file size caps | Medium | every release through 0.14.3 | 0.14.4 |
| HOL-SEC-257 | A guest checked every post and reaction of a public page with no bound | Medium | every release with public channels and guest views, through 0.14.3 | 0.14.4 (feature removed) |
| HOL-SEC-256 | Keep & Seed could replace another attachment's file | Low | every release with Keep & Seed, through 0.14.3 | 0.14.4 (feature removed) |
| HOL-SEC-239 | A video texture was freed while the raster thread still read it | Medium | every desktop release with the forked flutter_webrtc, through 0.14.3 (issue #166) | 0.14.4 |
| HOL-SEC-238 | The updater could apply a file another download was still writing, had no size cap and no way back | Low | every desktop release through 0.14.3 | 0.14.4 |
| HOL-SEC-237 | Any co-member could learn a member's IP address with no click | Medium | every release through 0.14.3 | 0.14.4 |
| HOL-SEC-236 | Sharing a room with us was enough to get a key request from each of our devices | Low | every release since the WebSocket transport, through 0.14.3 | 0.14.4 |
| HOL-SEC-235 | An invite key in force before the owner lost a device kept admitting during the recovery hold | Medium | 0.14.3 | 0.14.4 |
| HOL-SEC-234 | A member a recovery settling dropped could keep the server's join key | Medium | 0.14.3 | 0.14.4 |
| HOL-SEC-233 | Two exports at once could ship a database copy with the device's secrets still in it | Low | 0.12.0 through 0.14.3 | 0.14.4 |
| HOL-SEC-309 | Samsung's `sefd` box kept the capture time and country code | Low | every release with the send-side metadata strip, through 0.14.2 | 0.14.3 |
| HOL-SEC-308 | A HEIC motion photo's clip kept its location | Low | every release with the send-side metadata strip, through 0.14.2 | 0.14.3 |
| HOL-SEC-307 | A HEIF-branded file never had its movie walked | Low | every release with the send-side metadata strip, through 0.14.2 | 0.14.3 |
| HOL-SEC-306 | Some places a file keeps a location were never visited by the metadata strip | Low | every release with the send-side metadata strip, through 0.14.2 | 0.14.3 |
| HOL-SEC-305 | A fragmented video sent its GPS track's samples untouched | Medium | every release with the send-side metadata strip, through 0.14.2 | 0.14.3 |
| HOL-SEC-304 | A GIF cut inside its header was sent without its metadata removed | Info | every release with the send-side metadata strip, through 0.14.2 | 0.14.3 |
| HOL-SEC-303 | The metadata strip's box lists held five times the file | Low | every release with the send-side metadata strip, through 0.14.2 | 0.14.3 |
| HOL-SEC-302 | The metadata strip held about 24 bytes for every sample of a GPS track | Low | every release with the send-side metadata strip, through 0.14.2 | 0.14.3 |
| HOL-SEC-301 | A WebP of many EXIF chunks made the metadata strip run for hours | Low | every release with the send-side metadata strip, through 0.14.2 | 0.14.3 |
| HOL-SEC-269 | Crafted MP4 and HEIF tables made the metadata strip run for hours | Low | every release with the send-side metadata strip, through 0.14.2 | 0.14.3 |
| HOL-SEC-268 | The AVI metadata strip recursed without a bound | Medium | every release with the send-side metadata strip, through 0.14.2 | 0.14.3 |
| HOL-SEC-267 | The GIF metadata strip panicked on a kept block cut short | Low | every release with the send-side metadata strip (HOL-SEC-150), through 0.14.2 | 0.14.3 |
| HOL-SEC-232 | A recovery stored while the node was down opened no hold at the next start | Medium | 0.14.0 through 0.14.2 | 0.14.3 |
| HOL-SEC-231 | A recovery that dropped a moderator's device undid its moderation in the owner's fold | Medium | 0.14.0 through 0.14.2 | 0.14.3 |
| HOL-SEC-230 | A recovery on a server with no checkpoint dropped every member its lost device admitted | Medium | the in-app phrase recovery, 0.14.0 through 0.14.2 | 0.14.3 |
| HOL-SEC-229 | A recovery asked the person to approve the device it had just cut off | Medium | the in-app phrase recovery, 0.12.0 through 0.14.2 | 0.14.3 |
| HOL-SEC-228 | A carry to our own devices could miss one that left before delivery | Low | 0.14.0 through 0.14.2 for the age gate; removal and leave ops since 0.12.1 | 0.14.3 |
| HOL-SEC-227 | A device away at an in-app phrase recovery never learned it | Medium | 0.14.0 through 0.14.2 | 0.14.3 |
| HOL-SEC-226 | The relay setup read OpenSSH 10.5's password logins as off | Low | every relay setup on OpenSSH 10.5 or newer (Ubuntu 26.10), through 0.14.2 | Relay setup, Nov 22, 2026, in 0.14.3 |
| HOL-SEC-225 | A floor mark named the op held at its base's key | Low | 0.14.0 through 0.14.2 | 0.14.3 |
| HOL-SEC-224 | A variant at an endorsed op's key read as endorsed | Low | 0.14.0 through 0.14.2 | 0.14.3 |
| HOL-SEC-223 | A "not sure" settling undid the owner's home relay | Low | 0.14.2 | 0.14.3 |
| HOL-SEC-222 | A removed device could found a held server a second time | Low | 0.14.0 through 0.14.2 | 0.14.3 |
| HOL-SEC-221 | A settling dropped the founding op of a server the lost device founded | Low | 0.14.0 through 0.14.2 | 0.14.3 |
| HOL-SEC-220 | A members-only relay whose keys.json did not read at boot ran open | Medium | every relay with access keys, through 0.14.2 | Relay 0.14.3 |
| HOL-SEC-219 | A removed access key left the fetch and guest connections it let in open | Low | every relay with access keys, through 0.14.2 | Relay 0.14.3 |
| HOL-SEC-218 | A phrase admission dated before the identity's current base counted nowhere | Low | 0.12.0 through 0.14.2 | 0.14.3 |
| HOL-SEC-217 | A phrase restore beside its own database kept the old device's Olm account | Low | 0.12.0 through 0.14.2 | 0.14.3 |
| HOL-SEC-216 | A device that first held a server after the moment of loss settled it from its own records | Medium | 0.14.0 through 0.14.2 | 0.14.3 |
| HOL-SEC-215 | A device the recovery phrase added raised no warning on the identity's other devices | Low | 0.12.0 through 0.14.2 | 0.14.3 |
| HOL-SEC-249 | A channel push wake spent the keys of group messages it did not show | Low | every release with channel push wakes, through 0.14.1 | 0.14.2 |
| HOL-SEC-248 | A removed device could end a friendship | Low | every release with device removal, through 0.14.1 | 0.14.2 |
| HOL-SEC-244 | A push fetch spent every frame it does not show | Medium | every release with the background push fetch, through 0.14.1 | 0.14.2 |
| HOL-SEC-214 | A self-hosted relay kept its old public address in TURN after the address changed | Low | every relay set up with a DuckDNS name or its own domain, through 0.14.1 | Relay setup, Nov 21, 2026, in 0.14.2 |
| HOL-SEC-213 | The TURN port check could take a local program for coturn by its name | Low | every relay setup since the stray-listener check | Relay setup, Nov 20, 2026, in 0.14.2 |
| HOL-SEC-212 | The relay host check passed every sudo rule on a host set to another language | Low | every relay setup since the service-account check | Relay setup, Nov 20, 2026, in 0.14.2 |
| HOL-SEC-211 | A member on another relay could grow an island of the server the owner never sees | Medium | every release with the join lock, 0.12.0 through 0.14.1 (issue #151) | 0.14.2 |
| HOL-SEC-208 | Linux desktop toasts handed a peer's words to the notification server as markup | Low | every Linux build with desktop toasts through 0.14.0 | 0.14.1 |
| HOL-SEC-207 | A member could re-admit someone who left, on a spare ask from before their second leave | Low | 0.14.0 | 0.14.1 |
| HOL-SEC-206 | Importing a shards bundle could replace a vault file's key or store shards no manifest names | Medium | every release with the evidence recovery pool through 0.13.0 | 0.14.0 |
| HOL-SEC-205 | A received sticker pack was unpacked with no size limit as soon as its card showed | High | every release with sticker packs, from 0.10.0 through 0.13.0; the shards import in every release through 0.13.0 | 0.14.0 |
| HOL-SEC-204 | A self-hosted install's background push fetch dialled the official relay | Medium | Android installs on a self-hosted relay with UnifiedPush, from 0.12.0 through 0.13.0 | 0.14.0 |
| HOL-SEC-203 | A wrong-typed keys.json ended the relay without its restart snapshot | Low | every relay release through 0.13.0 build 1 | relay 0.14.0 |
| HOL-SEC-202 | A file name cut to length could come out as a Windows device name | Low | every release from 0.10.0 through 0.13.0 | 0.14.0 |
| HOL-SEC-201 | MLS saves left group and signing secrets in freed memory on every message | Low | every release through 0.13.0 | 0.14.0 |
| HOL-SEC-200 | Olm pickles left session and account secrets in freed memory on every save | Low | every release through 0.13.0 | 0.14.0 |
| HOL-SEC-199 | The setup's certbot ran as root from packages nobody pinned | Low | the setup wizard since relay 0.13.0 build 1, in IP address mode on a box without snap | 0.14.0 relay setup |
| HOL-SEC-198 | Removing the relay left the take-over backup with the old relay's secrets | Low | the setup wizard's take over and removal since relay 0.13.0 build 1 | 0.14.0 relay setup |
| HOL-SEC-197 | A take over copied the old relay's state by name while the old services ran | Low | the setup wizard's take over since relay 0.13.0 build 1 | 0.14.0 relay setup |
| HOL-SEC-196 | A take over's backup could hold a link, and its rollback read through it as root | Medium | the setup wizard's take over since it shipped with relay 0.13.0 build 1 | 0.14.0 relay setup |
| HOL-SEC-195 | A leave during the screen share picker left a live share for the next room | Low | every release with voice channel screen share, from 0.9.4 through 0.13.0 | 0.14.0 |
| HOL-SEC-194 | A member served a public channel's deleted posts, and their files, to a non-member | Low | every release with public channels through 0.13.0 | 0.14.0 |
| HOL-SEC-193 | A carried profile card or update keeps a roster for any identity its sender's device signed | Medium | every release from 0.12.0 through 0.13.0 | 0.14.0 |
| HOL-SEC-192 | A stranger's friend requests and join asks were kept without a bound | Medium | every release through 0.13.0 | 0.14.0 |
| HOL-SEC-191 | The Windows screen share's voice redirect found voices by the track id their sender chose | Medium | every Windows release from 0.10.0 through 0.13.0 | 0.14.0 |
| HOL-SEC-190 | A received voice's volume was looked up by the track id its sender chose | Medium | every release with calls or voice channels through 0.13.0 | 0.14.0 |
| HOL-SEC-189 | A removed device's vouch flood could uncount a device another voucher holds | Medium | every release from 0.12.0 through 0.13.0, and every relay since 2026-10-02 | 0.14.0 |
| HOL-SEC-188 | A device its roster removed could still write server history with the master key | High | every release from 0.12.0 through 0.13.0 | 0.14.0 |
| HOL-SEC-187 | The macOS app could load code from directories outside its bundle | High | every macOS release from 0.5.0 through 0.13.0 | 0.14.0 |
| HOL-SEC-185 | Opening a channel asked every member device for its history, and each page cost grew with the history | Low | every release through 0.12.2 | 0.13.0 |
| HOL-SEC-184 | Peer discovery answered every device with full member lists every 30 seconds | Medium | every release and relay build through 0.12.2 | 0.13.0; relay Oct 23, 2026 |
| HOL-SEC-182 | A device removed while it was connecting never learned its removal live | Low | 0.12.0 to 0.12.2 | 0.13.0 |
| HOL-SEC-181 | A removal stamped ahead of a later re-add ended the re-added friendship on some devices | Low | 0.12.0 to 0.12.2 | 0.13.0 |
| HOL-SEC-180 | Two frames sealed in the same millisecond tied, so the second was taken as a replay | Low | 0.12.0 to 0.12.2 | 0.13.0 |
| HOL-SEC-179 | A frame carried to our own sibling device could be lost in a room the sibling had left | Low | every release through 0.12.2 | 0.13.0 |
| HOL-SEC-178 | A busy channel's ring replay starved the owner's direct frames, so a joiner was never seated | Medium | 0.12.1 to 0.12.2 | 0.13.0 |
| HOL-SEC-177 | One identity's roster could lift another identity's removal of a device | Low | 0.12.0 to 0.12.2 | 0.13.0 |
| HOL-SEC-176 | A ground master id led a server's encryption group while the owner was away | Medium | 0.12.0 to 0.12.2 | 0.13.0 |
| HOL-SEC-175 | The CRDT sync state vector could lose a server op for good | Medium | every release through 0.12.2 | 0.13.0 |
| HOL-SEC-174 | Two devices of one identity could mint the same server op id, and replicas diverged for good | Medium | 0.11 to 0.12.2 | 0.13.0 |
| HOL-SEC-173 | A crafted WebP thumbnail in a stranger's friend-request card stopped the receiver's node | High | 0.12.0 to 0.12.2 | 0.13.0 |
| HOL-SEC-163 | Saving a received file on iOS let its sender's name replace any file in the app's sandbox | Medium | every release through 0.12.0 | 0.12.1 |
| HOL-SEC-162 | The device-link screens never said the code is only for a device you hold | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-161 | Olm sessions accepted the truncated MAC of v1 and keys of small order | Info | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-160 | The relay, the forwarder's disk and the shareable logs held more about people than they need | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-159 | A 4-digit App Lock PIN and a backup passphrase of any length fell quickly to an offline search | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-158 | iOS backups carried Hollow's data and keys, and the recovery phrase could be captured on screen and in the clipboard | Medium | every iOS release through 0.11.1 | 0.12.0 |
| HOL-SEC-156 | A wipe left Hollow files, log lines and the push registration behind | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-155 | App Lock showed message content and a reply box in notifications, and a link could open above the lock | Medium | every release with App Lock through 0.11.1 | 0.12.0 |
| HOL-SEC-154 | A destroy order could be dated in the future, judged without our roster, or have its targets re-split | Low | the official relay until Oct 4, 2026; no released client used it | 0.12.0; relay Oct 4, 2026 |
| HOL-SEC-151 | Peer thumbnails reached Flutter's image decoder unchecked | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-150 | Sent videos and some photos carried the sender's location | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-149 | A received video or voice note was decoded by ffmpeg with no tap | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-148 | A link preview made the sender's own machine fetch loopback and LAN addresses | Medium | every release with link previews through 0.11.1 | 0.12.0 |
| HOL-SEC-147 | News posts fetched remote images, and a manifest version reached file names and update scripts | Low | every desktop release through 0.11.1 | 0.12.0 |
| HOL-SEC-146 | Links someone else chose opened with any scheme, and a preview card showed a domain its sender picked | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-145 | One-time keys could be spent by another requester, extreme stamps panicked debug builds, and padded keys made alias ids | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-144 | One friend request let a stranger watch our devices come and go, and blocking did not stop queued DMs | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-143 | Whoever served history could make a signed message read as a shorter text its author never wrote | Medium | every release with v2 message signatures through 0.11.1 | 0.12.0 |
| HOL-SEC-142 | Call keys could reach the debug log, new camera cryptors started on an old key slot, and a sharer could override a viewer's volume | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-141 | Anyone who could reach us in a room learned our IP addresses through the Share lane, even with Always relay on | Medium | every release with the share lane through 0.11.1 | 0.12.0 |
| HOL-SEC-140 | A screen share could pass through the forwarder before it was encrypted | Medium | every release with the media forwarder through 0.11.1 | 0.12.0 |
| HOL-SEC-139 | Any call participant or the forwarder could pin a receiver's CPU with frames that fail to decrypt | Medium | every release with call encryption through 0.11.1 | 0.12.0 |
| HOL-SEC-138 | A kicked or banned member, or a removed device, stayed in the server's voice call | Medium | every release with voice channels through 0.11.1 | 0.12.0 |
| HOL-SEC-137 | A crash or a burst could lose or bloat MLS state | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-136 | A meeting a participant left kept its secrets, SFrame key included, on disk | Low | every release with meetings through 0.11.1 | 0.12.0 |
| HOL-SEC-134 | A meeting guest could keep another guest out for good by spending its KeyPackage | Medium | every release with meetings through 0.11.1 | 0.12.0 |
| HOL-SEC-133 | A member that missed one removal commit kept encrypting server content to the removed member | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-131 | Every Welcome into a server would fail once any member's leaf was 84 days old | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-130 | A restored backup the owner refused gained the power to remove every owner device by waiting seven days | High | the official relay until Oct 4, 2026; no released client used it | 0.12.0; relay Oct 4, 2026 |
| HOL-SEC-129 | A device-link code, a backup file or an archive from someone else could write files anywhere the user can | High | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-124 | A re-sealed MLS commit or Welcome made us send what we hold | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-121 | A member back from away answered a removed joiner's old parked ask | Low | every release with parked joins through 0.11.1 | 0.12.0 |
| HOL-SEC-120 | Leaving a voice channel while watching a share kept our forwarding offer | Low | 0.7.0 to 0.11.1 | 0.12.0 |
| HOL-SEC-119 | A channel delete or a refused reaction reached the screen unchecked | Info | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-118 | Olm channel changes for a server we no longer hold were applied | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-117 | A planted or wrong vault shard blocked a download for good | Medium | every release with the vault through 0.11.1 | 0.12.0 |
| HOL-SEC-116 | The Dart data channel receiver trusted every stream's size and sender | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-115 | A friend removal reached only the device it happened on | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-113 | A sibling that missed a removal brought the friend back | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-112 | A friend request from before a removal came back | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-111 | A key request from anyone minted a fresh one-time key | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-110 | Voice channel SDP and ICE over Olm had no signal rate limit | Low | every release with voice channels through 0.11.1 | 0.12.0 |
| HOL-SEC-108 | Data channel answers paired with our offer by connection id alone | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-107 | The push process had no file header size cap | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-106 | A recovery plan's content id reached a temp path unchecked | Low | every release with the vault through 0.11.1 | 0.12.0 |
| HOL-SEC-105 | An unasked shard answer blocked a vault download for good | Medium | every release with the vault through 0.11.1 | 0.12.0 |
| HOL-SEC-104 | A streamed vault shard bypassed our storage pledge | Low | every release with the vault through 0.11.1 | 0.12.0 |
| HOL-SEC-103 | Completed streams with no header parked without a limit | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-102 | A stream could declare any size and get a temp file for it | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-101 | Reactions skipped channel visibility live and membership in backfill | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-100 | A removed author could still rewrite and re-card its old posts | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-099 | Rust took any string as a server id | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-098 | A channel id could name the join ring or break every ring of a server | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-097 | A kick notice made a member drop a server with no removal behind it | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-096 | Junk from a few addresses could push a lost device's destroy order out | Medium | the official relay until Oct 3, 2026; no released client used it | 0.12.0; relay Oct 3, 2026 |
| HOL-SEC-095 | A guest stored public posts unjudged and showed names any member chose | Low | every release with public channels through 0.11.1 | 0.12.0 |
| HOL-SEC-094 | A channel restricted after it was public stayed public | Medium | every release with public channels through 0.11.1 | 0.12.0 |
| HOL-SEC-092 | Any member could list anyone as a member of a server | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-091 | Anyone holding a server id saw who was in its room and when | Medium | every release and relay build through 0.11.1 | 0.12.0 |
| HOL-SEC-090 | Every server member learned who sat in a restricted voice channel | Low | every release with restricted voice channels through 0.11.1 | 0.12.0 |
| HOL-SEC-089 | A frame that failed to decrypt made us send its sender what we hold | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-087 | A blocked friend could still pull our DM history | Low | every release with blocking through 0.11.1 | 0.12.0 |
| HOL-SEC-086 | A push wake from anyone moved the live Android node into a room with them | Low | every Android release with DM push wakes through 0.11.1 | 0.12.0 |
| HOL-SEC-085 | Any server member could make us forward a file to its gossip neighbours | Medium | every release with the gossip file push through 0.11.1 | 0.12.0 |
| HOL-SEC-083 | The master key alone could act as the bare master id | High | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-082 | A recovery did not restart a restored backup's seven days | High | the official relay until Oct 2, 2026; no released client used it | 0.12.0; relay Oct 2, 2026 |
| HOL-SEC-078 | The relay let a master-key holder read a protected identity's inbox and lock its devices out | Medium | the official relay and every relay build through 0.11.1 | 0.12.0; relay Oct 2, 2026 |
| HOL-SEC-077 | A stolen device or a leaked backup held the identity for good | Critical | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-076 | The recovery phrase and the device's Olm and MLS state rode every backup and link snapshot | High | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-072 | The relay read meeting knocks, lobby frames and the host | Medium | every release with meetings, 0.8.0 to 0.11.1 | 0.12.0 |
| HOL-SEC-071 | A legacy server's catch-up rings went to whoever signed for them first | Low | the official relay until Sep 29, 2026; no released client used it | 0.12.0; relay Sep 29, 2026 |
| HOL-SEC-068 | Future stamps and replays undid read positions, emotes, reactions and link cards | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-067 | The recovery pool's token rode in the room name the relay reads | Medium | every release with the recovery pool through 0.11.1 | 0.12.0 |
| HOL-SEC-066 | The client acted on values the relay chose | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-065 | Anyone in a server's room could stretch, stop or flood its catch-up rings | Medium | the official relay and every relay build through 0.11.1 | 0.12.0 |
| HOL-SEC-064 | A person's inbox room showed strangers their devices and when they were online | Medium | the official relay and every relay build through 0.11.1 | 0.12.0 |
| HOL-SEC-063 | A captured relay login opened an invisible socket in the device's name | Medium | the official relay and every relay build through 0.11.1 | 0.12.0 |
| HOL-SEC-062 | The relay read friend lists, server state, profiles and join requests | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-061 | Anyone in a meeting's room could run its lobby and admit the knocker | High | every release with meetings, 0.8.0 to 0.11.1 | 0.12.0 |
| HOL-SEC-060 | Any holder of a file could answer for it with other bytes | High | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-058 | Screen-share audio played from any open data channel | Medium | every release with screen-share audio through 0.11.1 | 0.12.0 |
| HOL-SEC-057 | A full profile went to anyone who asked | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-056 | A sibling's server announce reopened a server we already held | High | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-055 | Any holder of a server id was served the whole op log | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-054 | Frames the relay held back or replayed were acted on again | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-053 | Every plaintext frame was attributed to the sender the relay stamped | Critical | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-052 | Moderation edges skipped rank, and ownership could be minted or dropped | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-051 | An admin could demote, ban or mute the owner through a device id | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-050 | Strangers, ex-members and device keys could author server ops | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-049 | Any member could admit anyone past a ban, a private server or the Twitch gate | Medium | every release with join gates through 0.11.1 | 0.12.0 |
| HOL-SEC-048 | A member could backfill posts signed by someone who was never in the server | High | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-047 | The relay could replay old server ops and pick each member's outcome by reordering | High | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-046 | A joiner took its whole server state, owner included, from whoever answered | High | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-045 | Encrypted voice signaling was credited to whoever the relay named | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-044 | Any frame that failed to process made a member drop its encryption group | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-043 | A Welcome from anyone replaced a working encryption group | High | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-042 | Any member could evict members from an encryption group or add anyone to it | High | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-041 | An encryption-group seat proved nothing about who held it | Critical | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-040 | Being in a room with us was enough for a data channel, a gossip seat and our voice presence | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-039 | A replayed edit reverted text, and a replayed reaction came back | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-038 | Profile avatars were not checked against their signature, and stale or long profiles misbehaved | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-037 | Call signals were bound by call id alone, and a share could be re-pointed by any participant | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-036 | Anyone could befriend us with an accept, and a block missed half the DM surface | High | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-035 | The push path ignored blocks, key changes, the mention setting and who sent the wake | Medium | every release with push through 0.11.1 | 0.12.0 |
| HOL-SEC-033 | A carried device list was taken as its master even when it did not bind the sender | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-032 | A revoked device came back through the sibling proof and after a restart | High | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-029 | Anyone could cancel or pre-empt the destroy order waiting for a lost device | High | the official relay until Sep 27, 2026; no released client used it | 0.12.0; relay Sep 27, 2026 |
| HOL-SEC-027 | A replayed share manifest stopped a seeder, and an early Have allocated half a gigabyte | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-026 | Any peer we shared a room with could join, steer or stop our recovery pool | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-025 | Members who cannot see a restricted channel received the keys to its files | High | every release with the vault through 0.11.1 | 0.12.0 |
| HOL-SEC-024 | A server member could overwrite, relink and delete vault content, and make a download write outside its folder | High | every release with the vault through 0.11.1 | 0.12.0 |
| HOL-SEC-023 | Any peer in a shared room could write into another sender's file stream, and fill our disk | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-022 | A friend or server member could replace or empty a file someone else sent | High | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-021 | An Admin could make every member delete a server's files and message history | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-020 | A member could sign server ops whose clock names someone else, or a counter that wraps ours | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-019 | An Olm peer could grow a server's op log without bound through a fallback nobody sends | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-018 | A member could pin a post below everything that followed it and post past slow mode | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-017 | A server member or a meeting guest could be seated in the encryption group under someone else's name | High | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-016 | A member who could not see a restricted voice channel could still take a seat in it and be dialed | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-015 | Anyone in a server's room could fake typing and unread or mention badges in any channel | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-014 | A public channel served the text of deleted messages to any guest | Low | every release with public channels through 0.11.1 | 0.12.0 |
| HOL-SEC-013 | A decrypted payload that was not an envelope was shown as a DM with no signature and no block check | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-012 | Anyone in a server's room could make a member reveal who posts in any channel, restricted ones included, and stall its sync | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-011 | A member or friend could make every receiver store a message of any size, and long non-Latin messages were cut and lost their signature | Low | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-010 | A member of any group we shared could post into another server or a restricted channel through MLS | High | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-009 | Anyone who knew a server's id could post into any of its channels, private and admin-only ones included | High | every release with public channels through 0.11.1 | 0.12.0 |
| HOL-SEC-008 | A friend could rewrite or re-caption messages it did not write, our own included, through live and push delivery | Medium | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-007 | Any peer could kill another user's node with one profile announce, and a member could name a file outside the data folder | High | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-006 | A stranger's device list could claim a friend's master id, taking over the friendship and, on the victim's replica, the friend's server role | Critical | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-005 | Any identity could delete another user's identity and messages, or take their identity with one click, through the device-link flow | Critical | every release with device linking through 0.11.1 | 0.12.0 |
| HOL-SEC-004 | A sync responder could rewrite, re-attribute, card or delete any message it knew the id of | High | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-003 | A relay operator can open an Olm session in any device's name and read that device's DMs, history included | Critical | 0.8.2 to 0.11.1 | 0.12.0 |
| HOL-SEC-002 | A relay operator can decrypt every device-link snapshot, master key included | High | every release with device linking through 0.11.1 | 0.12.0 |
| HOL-SEC-001 | Any identity could remotely wipe a device with its own signed device list | Critical | every release through 0.11.1 | 0.12.0 |
| HOL-SEC-186 | The relay read client JSON only up to a raw NUL byte | Low | the official relay and every relay build through 0.12.2 | Relay, Oct 23, 2026 |
| HOL-SEC-183 | A few addresses could exhaust the relay box's memory with large broadcasts | High | the official relay and every relay build through 0.12.2 | Relay, Oct 23, 2026 |
| HOL-SEC-128 | One join frame from any identity crashed the relay and lost every buffer | High | the official relay and every relay build through 0.11.1 | Relay, Oct 4, 2026 |
| HOL-SEC-126 | Anyone could see who used a media forwarder and when | Medium | the official relay and every relay build through 0.11.1 | Relay, Oct 4, 2026 |
| HOL-SEC-075 | Push token prefixes and client addresses were written to the relay's disk | Medium | the official relay box before Sep 30, 2026 | Relay host, Sep 30, 2026 |
| HOL-SEC-074 | Every local account could read the relay's TLS key and secrets | Medium | the official relay box before Sep 30, 2026, and self-hosted relays | Relay host, Sep 30, 2026 |
| HOL-SEC-073 | The relay, push sender and forwarder ran as an account with root | High | the official relay box before Sep 30, 2026 | Relay host, Sep 30, 2026 |
| HOL-SEC-070 | Throwaway identities could push real entries out of the relay's tables | Medium | the official relay and every relay build through 0.11.1 | Relay, Sep 29, 2026 |
| HOL-SEC-069 | One account could fill the relay's memory and crash it for everyone | High | the official relay and every relay build through 0.11.1 | Relay, Sep 29, 2026 |
| HOL-SEC-031 | A revoked device could read its master's mailbox again after every relay restart | Medium | the official relay and every relay build through 0.11.1 | Relay, Sep 27, 2026 |
| HOL-SEC-030 | Anyone who knew a server id could flush its catch-up rings, and guests could post to them | Medium | the official relay and every relay build through 0.11.1 | Relay, Sep 27, 2026 |
| HOL-SEC-028 | One malformed frame from anyone on the internet stopped the relay and emptied its buffers | Critical | the official relay and every relay build through 0.11.1 | Relay, Sep 27, 2026 |

### Caught before release

The reviews also catch flaws in code that no release has carried yet. Each is fixed before
the release that would have carried it, so no released version had it and nobody has
anything to update. That is why these are not advisories and this report
does not list them. Every release has a review record in `reports/shipped/security/reviews/`
with one line per catch, under an id such as `R-0.15.1-03`.

Up to 0.15.0, 26 such catches were given HOL-SEC numbers, 19 in code written for 0.12.0,
five for 0.12.1 and two for 0.15.0. They keep their numbers and finding files, the review
records for those releases list them, and the findings table names each one's record
(section 3.10).

## 2. Scope

### In scope

- `rust/hollow_core`: the node (frame sealing and every receive handler), Olm and MLS
  handling, identity, rosters and recovery, CRDT server state, storage, at-rest file
  encryption, the FFI surface, the push fetch node and the iOS extension's Rust half, the
  embedded and standalone media forwarder.
- `relay-uws`: the C++ relay, its snapshot codec, its tables and fair-share eviction, its
  deploy units, the Docker path, the self-hosted setup wizard, and the production host's
  accounts, sandboxes, secrets and logs.
- The Flutter app where it decides something or handles untrusted input: links and deep
  links, notifications and App Lock, file saves, data-channel file intake, call signals and
  share audio, SFrame key handling, the wipe.
- Distribution: the signed update manifest and feeds, the updater's archive handling, the
  flatpak repository (phase E+F distribution pass), and the macOS bundle's library load
  paths, signature and keychain use (0.14).
- The push sidecar's handling of tokens and logs.
- `rust/hollow_blobd`, the storage box program, and the app's side of it: who may write to a
  box, what a stranger can make it hold, what it logs, and what a friend's box can send the
  app (0.16).

### Out of scope or covered only in part

- **Native media and decoding code.** The forked `flutter_webrtc` and our patched libwebrtc
  build were reviewed only where Hollow configures them (SFrame keys and key slots,
  logging of keys, the frame ratchet, forwarder legs). ffmpeg was moved behind a tap
  rather than reviewed. Skia and its libwebp are now reached only after a pure-Rust image
  check (HOL-SEC-173). The share-audio helper process was reviewed at its pipe protocol.
- **What the multi-node harness cannot see.** It does not run the relay C++ (relay rules
  are tested in the relay's own C++ suites and in a mock relay that mirrors them), it does
  not cover attribution from a device to its master where that depends on the
  process-global resolver, and it does not exercise the media plane.
- **The deployed relay box** was checked with `check-host.sh` and hardened (HOL-SEC-073 to
  075), not penetration-tested from outside.
- **Third-party services** (the FFZ, Klipy and IGDB proxies, the shop and its Ko-fi
  webhook, Google and Apple push) only where Hollow's own code meets them; the shop's
  trust in Ko-fi is AR-23.
- **The websites** (join page, web viewer) only where they carry invite and meeting keys.
- **Traffic analysis, a compromised unlocked running device and post-quantum
  security** are not promised (AR-04).
- **An attacker with many address blocks** can still churn the relay's fair-share tables;
  that lets it read, forge or block nothing (HOL-SEC-070, HOL-SEC-183 residuals).

## 3. Method

### 3.1 Threat model

The threat model (`audit/threat_model.md`) names twelve attacker profiles and ten trust
boundaries. The profiles: P-01 a hostile relay operator (fully active, its own
identities), P-02 a network attacker, P-03 a stranger who knows an id, P-04 a malicious
friend, P-05 a malicious server member, admin or owner, P-06 a formerly trusted peer, P-07
a linked sibling device, P-08 an own device that was removed but is still usable, P-09 a
physical holder of a device, P-10 hostile infrastructure other than the relay (update
host, CDN, TURN, a forwarder), P-11 push providers, P-12 third-party websites. Every peer
and the relay sit across a trust boundary, so every byte they send is attacker-controlled.

The promises being tested are the claims in `audit/claims.md` (C-01 to C-39, 38 since C-23
was withdrawn), approved by the author on 2026-09-26; C-38 and C-39 were added in 0.14. Every finding traces to a claim, an
asset or an attack tree.

### 3.2 Research first, then a written method

The method (`reports/shipped/security/SECURITY_AUDIT_PLAN.md`) came from reading published
messenger audits (Trail of Bits on SimpleX, Cure53 on Briar and Threema, NCC Group on Olm
and Keybase, Least Authority on vodozemac, SRLabs on OpenMLS, Quarkslab on Session,
Radically Open Security on Galene) and the academic attacks on Matrix, Threema, Signal
groups and WhatsApp multi-device. The common lesson is that the serious bugs in
end-to-end encrypted messengers are in the application layer, where a valid signature or
group authentication is mistaken for authority over the object a message names.

### 3.3 Phases

- **A. Claims and threat model** (2026-09-26): claims, attacker profiles, trust boundaries,
  data flows, attack trees, the accepted-risk register.
- **B. Authorisation matrix** (2026-09-26 to 2026-10-03): nine enumeration passes wrote
  about 275 evidence sections and about 200 suspicions, grouped by root cause; a re-check
  pass and a full rebuild followed (`audit/authz_matrix.md`).
- **C. Hostile peers in the harness**: tests named `authz_*` in which a peer signs
  correctly as the wrong principal (a stranger, a non-member, a removed device, another
  identity's master, the relay) and must be refused with no state change.
- **D. Variant analysis**: every confirmed finding was followed by a search for its
  siblings; many later findings name the earlier one they vary.
- **Designs** where a class could not be closed by patches: A (every frame names its
  sender), D (MLS leaf identity and group authority), E (CRDT state as a fold of signed
  ops), ID-1 and ID-1R (the device roster and the recovery phrase, mirrored on the relay),
  D1 (door-proof server rooms), and the join lock. Each design went through a hostile
  design review before it was built.
- **H. Relay host hardening** (2026-09-30).
- **E and F, merged** (2026-10-04): STRIDE and LINDDUN walks and the protocol checklists
  (RFC 9420 and 9750, RFC 9605, Olm) by work package, in eight read-only slices
  (`audit/phase_ef/`); every candidate went to a finding, an accepted risk or a recorded
  non-finding (`audit/phase_ef/dispositions.md`).
- **G. Relay traffic, limits and fuzzing, and close-out** (0.13 wave, 2026-10-22 to
  2026-10-24): measured traffic, a circuit breaker in shadow mode, a send budget, relay
  fuzzing, the scale fixes, the 0.13 edition of this report.
- **The 0.14 work** (2026-10-31 to 2026-11-15): a review of the installed macOS app, a
  design and code review for every 0.14 track, the three STRIDE slices the 0.13 pass left
  out (`audit/phase_ef/crdt.md`, `public_channels.md`, `backfill.md`), cargo-fuzz targets
  for the Rust wire parsers, a review of the dependency upgrades, and the requirements
  list (`audit/requirements.md`).
- **The 0.14 patch releases** (2026-11-16 to 2026-11-24): a hostile review and one fix
  round for every 0.14.1, 0.14.2 and 0.14.3 track, design and code reviews of the phrase
  restore on the Welcome screen and of the owner's way back into owned servers after a
  recovery, a review of the send-side metadata strip, and the reviews of the next
  release's history sync work where they reached released code.
- **0.14.4** (2026-11-25 to 2026-12-04): a hostile review and one fix round for every
  track, a check of the claims an outside report made about Hollow, the reviews of the
  public channel and Hollow Share removals, and a probe of the file types the metadata
  strip covers.
- **0.15.0** (2026-11-20 to 2026-12-10): a design review, a hostile code review and one fix
  round for every track of the history sync work and the rest of the release, a review of
  every part of server state a member can grow, and further reviews of the owner's restore
  and the metadata strip.
- **0.15.1** (2026-12-11 to 2026-12-13): a hostile review and one fix round for every
  track, the full suites, and a Windows fleet run of the DM screen-share fix.
- **0.15.2** (2026-12-14 to 2026-12-17): a hostile review and one fix round for every
  track, the full suites, and a regression gate that measures screen shares and call voice
  on real Windows builds.
- **0.15.3** (2026-12-18 to 2026-12-25): a hostile review and one fix round for every
  track, the full suites, the regression gate, and calls, voice rooms and screen shares
  between real builds on Windows, Linux, Android and iPhone, with 0.15.2 on the other side
  as well.
- **0.16.0** (2026-11-21 to 2027-01-01): a hostile review and one fix round for every track,
  three reviews of the work on lost devices, and the full suites.

### 3.4 Severity

Severity follows NCC Group's Impact x Exploitability scheme (plan section 2.7). Impact
says how bad the worst outcome is; Exploitability says how easily an attacker can reach it
unilaterally. Critical is an immediate, easily reached threat of total compromise, such as
a remote wipe by any identity. CVSS is used only in published advisories. A defect that
needs no attacker is scored on its impact and on how often it happens by itself.

### 3.5 A failing test before every fix

A finding counts only once a test reproduces it. Each finding file names that test instead
of walking through the steps; the test fails on the old code and passes with the fix.
Distributed behaviour is proven in the multi-node harness (`node/test_harness.rs`, 704
harness tests at the 0.13 close), which runs many nodes against a mock relay that can drop,
delay, reorder, replay and inject frames. Relay rules are proven in the relay's C++ suites
(unit tests and live tests against a running relay), plain and under AddressSanitizer and
UndefinedBehaviorSanitizer, run on the VPS before every deploy. Rules mirrored in Rust and
C++ (relay auth, rosters, kill orders, ring control, door proofs, breaker prices) share
pinned vectors that both test suites check.

### 3.6 Mutation passes

After a fix, a script breaks each security check one at a time (an exact source
replacement), runs the tests named for it, expects them to fail, and restores the file
byte for byte. A check whose tests still pass when it is broken is a check nothing guards.
Each finding records its pass (for example 22/22 killed); a survivor was either covered by
a new test or argued equivalent in the finding. A rule enforced in two layers is tested in
each layer alone. The scripts are kept in `audit/mutation_passes/`; they match the source
of their day and do not run against today's tree.

### 3.7 Hostile review with one fix round

Every track of the 0.12.x, 0.13 and 0.14 work went through a hostile reviewer with a fresh
context after the design and again after the code, then one fix round, then a narrow
re-review of the fixes. Low leftovers became follow-ups instead of more rounds. Review
also caught serious defects in new code before it merged or shipped, which are not counted
as findings because no released version had them. Examples from the 0.13 wave: the first
version of the relay send budget let one malformed message end the relay process and let
one IPv4 address hold the whole budget; a first draft of the MLS cost work kept the next
epoch's secrets and path keys in a saved past copy for three commits; the first
range-digest sync let a member freeze the event loop with a crafted range; the first stand-in authority design handed a leafless
member's KeyPackage to a ground id; the first breaker kept an unbounded tracker per paying
share (about 49 GB on one /48) and took 1.6 s per room bound; an ASan run caught a
use-after-free in the send budget's fan-out sizing.

### 3.8 The real apps

Fixes that change behaviour were driven on throwaway identities in the real apps: a
Windows fleet of desktop peers (28 scenarios at the 0.13 merge, all passing), macOS and
Linux peers, the iOS Simulator and Android emulators on the Mac mini, and real phones for
push and lock-screen behaviour. At the 0.13 merge (commit c4e2f7f5) the full Rust suite
passed 2,749 of 2,758 on the Windows PC (the other nine are seven keystore tests that
cannot run over SSH and two load-sensitive tests that pass alone), the Flutter suite
passed 2,767 with none failing, every iOS phone scenario passed, and a mixed Android and
iPhone run passed 10 of 10 in both roles. The 0.13 scope commit, `41080e0d`, added the
self-hosted relay installer on top of c4e2f7f5 and changed no relay C++ or relay test file.
For 0.14 each track ran its targeted tests, the full Rust suite on the PC and, where it
changed behaviour, a fleet run before it merged. On the final 0.14 tree (commit 45b462aa,
tree 3081671b) the full Rust suite passed 3,777 of 3,784 on the Windows PC (the other
seven are keystore tests that need a desktop session, which SSH does not reach), and the
Flutter suite passed 3,652 with none failing. The fleets then ran against a test relay:
iOS 3 of 3, Android 3 of 3, a mixed iOS and Android run 1 of 1, macOS 5 of 5, macOS with
Windows 2 of 2, Linux 4 of 4 and Windows 25 of 28. Two of the Windows failures,
`fleet_channel_file_catchup` and `fleet_file_card_states`, came from one 0.14 regression.
The answer to a channel file request did not carry the author device's proof (`meta_dev`),
so a member back online refused it and never got the file. The third,
`fleet_asset_offline`, failed in the scenario itself, because a tall first GIF pushed the
cell it taps below the fold. Commit 45b462aa fixed the answer and added the scroll step to
the scenario, and all three passed on the final tree. The macOS fix of HOL-SEC-187 was
proven by hand on a notarized build, where the keychain move (check A), the password case
and screen share all passed (section 5). Each 0.14 patch track ran the same way. On the
final 0.14.3 release tree (commit 9911d87a) the full Rust suite passed 4,179 of 4,186 on
the Windows PC (the other seven are the keystore tests), the Flutter suite passed 4,666,
and the relay suites passed on the VPS, plain and sanitized. On the final 0.14.4 tree
(commit 89d76cca) the full Rust suite passed 4,463 of 4,464 on the Windows PC. The one
failure, a recovery test that runs about a minute, passed three of three when run alone, so
it is load-sensitive rather than broken. The Flutter suite passed 5,378 on Linux with none
failing, and the relay suites passed on the Linux VM, plain and sanitized. Earlier on the
same branch the Windows fleet's media and three-person voice scenarios passed.

### 3.9 Fuzzing

The relay's network-facing parsers (auth frames, binary opcode frames, client JSON, ring
control, join-lock links, rosters, kill orders, the restart snapshot, crypto inputs) run
under libFuzzer with ASan and UBSan in nine targets, daily and privately on the Mac mini
so a crash input is never published before its fix is deployed. Every seed and saved
crash input is replayed by the relay test script, plain and sanitized. The Rust image
check has a cargo-fuzz target, which found HOL-SEC-173. 0.14 added a tenth relay target,
for the operator denylist, and brought the Rust side to 23 cargo-fuzz targets for the wire
parsers, ingest folds, zip archives, push payloads and peer images. Their first run took
about 30 million executions and found HOL-SEC-202, and a harness test replays their
corpora into live nodes.

### 3.10 Finding numbers

Findings are numbered as they are filed, and section 4 lists every number from 001 to the
highest one released, 347, in order. HOL-SEC-166 to HOL-SEC-169 were never
used. They fell in a range set aside during the review of the resumable relay sessions on
2026-10-07, which filed HOL-SEC-164, 165 and 170 to 172. That review also drafted 173 and
174 as duplicates of 164 and 165 and withdrew them before any finding file existed, so no
finding was withdrawn from the published set. This report assigns HOL-SEC-173 to 186 to the
findings of the 0.13 wave. No number has two findings, and no finding was deleted.

The findings filed after 0.13.0 are HOL-SEC-187 to 206, in the order they were filed. The
fuzz finding was first given 196, which the setup wizard's review had taken the same day,
and was renumbered 202 before any file was written under either number. The hostile review
of the 0.14 relay code drafted numbers for findings in code that never shipped; those
drafts were void and used no number.

While work for 0.14.x and the next release ran side by side, numbers were handed out in
blocks, so the numbers after 206 were not filed in order. From 2026-11-25 one shared
counter hands out the lowest free number, so new findings fill the free numbers first.
The findings of 0.14.4 took HOL-SEC-233 to 239 and 270 to 278. Those of 0.15.0 took 279 to
289, and 0.15.0 also ships 310 and every number reserved at 0.14.4 (209, 210, 240 to 243,
245 to 247, 250 to 266 and 300). Those of 0.15.1 took 290 to 292, those of
0.15.2 took 293 to 297 and those of 0.15.3 took 311 to 330 and
those of 0.16.0 took 298, 299 and 331 to 347, all flaws in released code. At this
edition no number is reserved. A number taken by a finding
whose fix has not shipped is listed as reserved, with no detail. Its finding is added to
this report, and its file published, with the release that fixes it.

From December 10, 2026 a HOL-SEC number goes only to a flaw in a version someone could
install, or in the official relay while it ran the flawed code. A flaw the reviews catch
before any release carries it takes a review record id instead, such as `R-0.15.1-03` (the
release it would have shipped in, then a count), and a line in that release's record in
`reports/shipped/security/reviews/`. Before that date 26 such flaws took HOL-SEC numbers
(034, 059, 079 to 081, 084, 088, 093, 109, 114, 122, 123, 125, 127, 132, 135, 152, 153,
157, 164, 165, 170 to 172, 285 and 287). They keep them, because commits and finding files
name them. Section 4 lists each as not an advisory with its review record id, and section 5
has no entry for them.

### 3.11 Disclosure and the external audit

Findings, fixes and the threat model stayed on local branches until the release that fixed
them; a pre-push hook kept the security branch off GitHub until each release. Hollow's
first external report (July 2026, three rounds, credited to Folf) produced six GitHub
security advisories; four are published (GHSA-39pq-74wg-66gv, GHSA-pw74-83g2-x56q,
GHSA-rp8v-8rcw-gj6x, GHSA-3jhj-9w4q-rqjw) and two await CVE numbers. The eight Critical
findings of this review are covered by seven draft advisories (HOL-SEC-001 and 006 share
one). 0.13.0 shipped the fixes on 2026-10-30; the advisories publish once their CVE numbers
are assigned. 0.14 ships the fixes for HOL-SEC-187 to 206, and their advisories publish
with it. For the findings fixed in 0.14.1 to 0.16.0, this report and their finding files
serve as the advisories, and the same holds for later patch releases. The `image-webp` panic behind HOL-SEC-173 was
reported upstream independently (image-rs/image-webp#182) and a fix waits in an open pull
request; Hollow keeps decoding inside its panic guard until a fixed release ships. An external audit is planned, and
this folder is written so that outside reviewers can start from it.

## 4. Findings table

The table lists every number from HOL-SEC-001 to HOL-SEC-349 in order. Status is Fixed for
every finding reported here; a number whose fix has not shipped reads Reserved and carries
no detail, and numbers never handed out read Not used (section 3.10). The 26 numbers given to flaws caught before a
release read Not an advisory and name their review record. "Fixed in" names the first release that carries the
fix, or the date a relay-only fix was deployed to the official relay, or for the relay
setup the date its fix reached `main`, from where self-hosters install; where the finding
file names commits, they are given. Each release's commits are on `main` since that
release. Where a 0.12.0 or 0.14 fix also changed the relay, the relay was deployed before
the client release.

| ID | Title | Severity | Class | Status | Fixed in |
|---------|------------------------------|--------|----|------|--------|
| HOL-SEC-001 | Any identity could remotely wipe a device with its own signed device list | Critical | C | Fixed | 0.12.0 (0bb09321) |
| HOL-SEC-002 | A relay operator can decrypt every device-link snapshot, master key included | High | C | Fixed | 0.12.0 |
| HOL-SEC-003 | A relay operator can open an Olm session in any device's name and read that device's DMs, history included | Critical | C | Fixed | 0.12.0 |
| HOL-SEC-004 | A sync responder could rewrite, re-attribute, card or delete any message it knew the id of | High | C | Fixed | 0.12.0 |
| HOL-SEC-005 | Any identity could delete another user's identity and messages, or take their identity with one click, through the device-link flow | Critical | C | Fixed | 0.12.0 |
| HOL-SEC-006 | A stranger's device list could claim a friend's master id, taking over the friendship and, on the victim's replica, the friend's server role | Critical | C | Fixed | 0.12.0 |
| HOL-SEC-007 | Any peer could kill another user's node with one profile announce, and a member could name a file outside the data folder | High | A | Fixed | 0.12.0 |
| HOL-SEC-008 | A friend could rewrite or re-caption messages it did not write, our own included, through live and push delivery | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-009 | Anyone who knew a server's id could post into any of its channels, private and admin-only ones included | High | C | Fixed | 0.12.0 |
| HOL-SEC-010 | A member of any group we shared could post into another server or a restricted channel through MLS | High | C | Fixed | 0.12.0 |
| HOL-SEC-011 | A member or friend could make every receiver store a message of any size, and long non-Latin messages were cut and lost their signature | Low | A | Fixed | 0.12.0 |
| HOL-SEC-012 | Anyone in a server's room could make a member reveal who posts in any channel, restricted ones included, and stall its sync | Medium | P | Fixed | 0.12.0 |
| HOL-SEC-013 | A decrypted payload that was not an envelope was shown as a DM with no signature and no block check | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-014 | A public channel served the text of deleted messages to any guest | Low | P | Fixed | 0.12.0 |
| HOL-SEC-015 | Anyone in a server's room could fake typing and unread or mention badges in any channel | Low | C | Fixed | 0.12.0 |
| HOL-SEC-016 | A member who could not see a restricted voice channel could still take a seat in it and be dialed | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-017 | A server member or a meeting guest could be seated in the encryption group under someone else's name | High | C | Fixed | 0.12.0 |
| HOL-SEC-018 | A member could pin a post below everything that followed it and post past slow mode | Low | C | Fixed | 0.12.0 |
| HOL-SEC-019 | An Olm peer could grow a server's op log without bound through a fallback nobody sends | Low | A | Fixed | 0.12.0 |
| HOL-SEC-020 | A member could sign server ops whose clock names someone else, or a counter that wraps ours | Low | C | Fixed | 0.12.0 |
| HOL-SEC-021 | An Admin could make every member delete a server's files and message history | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-022 | A friend or server member could replace or empty a file someone else sent | High | C | Fixed | 0.12.0 |
| HOL-SEC-023 | Any peer in a shared room could write into another sender's file stream, and fill our disk | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-024 | A server member could overwrite, relink and delete vault content, and make a download write outside its folder | High | C | Fixed | 0.12.0 |
| HOL-SEC-025 | Members who cannot see a restricted channel received the keys to its files | High | C | Fixed | 0.12.0 |
| HOL-SEC-026 | Any peer we shared a room with could join, steer or stop our recovery pool | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-027 | A replayed share manifest stopped a seeder, and an early Have allocated half a gigabyte | Low | A | Fixed | 0.12.0 |
| HOL-SEC-028 | One malformed frame from anyone on the internet stopped the relay and emptied its buffers | Critical | A | Fixed | Relay, 2026-09-27 |
| HOL-SEC-029 | Anyone could cancel or pre-empt the destroy order waiting for a lost device | High | C | Fixed | 0.12.0; relay 2026-09-27 |
| HOL-SEC-030 | Anyone who knew a server id could flush its catch-up rings, and guests could post to them | Medium | A | Fixed | Relay, 2026-09-27 |
| HOL-SEC-031 | A revoked device could read its master's mailbox again after every relay restart | Medium | C | Fixed | Relay, 2026-09-27 |
| HOL-SEC-032 | A revoked device came back through the sibling proof and after a restart | High | C | Fixed | 0.12.0 |
| HOL-SEC-033 | A carried device list was taken as its master even when it did not bind the sender | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-034 | Caught before release (review record R-0.12.0-01) | | | Not an advisory | |
| HOL-SEC-035 | The push path ignored blocks, key changes, the mention setting and who sent the wake | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-036 | Anyone could befriend us with an accept, and a block missed half the DM surface | High | C | Fixed | 0.12.0 |
| HOL-SEC-037 | Call signals were bound by call id alone, and a share could be re-pointed by any participant | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-038 | Profile avatars were not checked against their signature, and stale or long profiles misbehaved | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-039 | A replayed edit reverted text, and a replayed reaction came back | Low | C | Fixed | 0.12.0 |
| HOL-SEC-040 | Being in a room with us was enough for a data channel, a gossip seat and our voice presence | Medium | P | Fixed | 0.12.0 |
| HOL-SEC-041 | An encryption-group seat proved nothing about who held it | Critical | C | Fixed | 0.12.0 |
| HOL-SEC-042 | Any member could evict members from an encryption group or add anyone to it | High | C | Fixed | 0.12.0 |
| HOL-SEC-043 | A Welcome from anyone replaced a working encryption group | High | C | Fixed | 0.12.0 |
| HOL-SEC-044 | Any frame that failed to process made a member drop its encryption group | Medium | A | Fixed | 0.12.0 |
| HOL-SEC-045 | Encrypted voice signaling was credited to whoever the relay named | Low | C | Fixed | 0.12.0 |
| HOL-SEC-046 | A joiner took its whole server state, owner included, from whoever answered | High | C | Fixed | 0.12.0 |
| HOL-SEC-047 | The relay could replay old server ops and pick each member's outcome by reordering | High | C | Fixed | 0.12.0 |
| HOL-SEC-048 | A member could backfill posts signed by someone who was never in the server | High | C | Fixed | 0.12.0 |
| HOL-SEC-049 | Any member could admit anyone past a ban, a private server or the Twitch gate | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-050 | Strangers, ex-members and device keys could author server ops | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-051 | An admin could demote, ban or mute the owner through a device id | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-052 | Moderation edges skipped rank, and ownership could be minted or dropped | Low | C | Fixed | 0.12.0 |
| HOL-SEC-053 | Every plaintext frame was attributed to the sender the relay stamped | Critical | C | Fixed | 0.12.0 |
| HOL-SEC-054 | Frames the relay held back or replayed were acted on again | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-055 | Any holder of a server id was served the whole op log | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-056 | A sibling's server announce reopened a server we already held | High | C | Fixed | 0.12.0 |
| HOL-SEC-057 | A full profile went to anyone who asked | Low | P | Fixed | 0.12.0 |
| HOL-SEC-058 | Screen-share audio played from any open data channel | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-059 | Caught before release (review record R-0.12.0-02) | | | Not an advisory | |
| HOL-SEC-060 | Any holder of a file could answer for it with other bytes | High | C | Fixed | 0.12.0 |
| HOL-SEC-061 | Anyone in a meeting's room could run its lobby and admit the knocker | High | C | Fixed | 0.12.0 |
| HOL-SEC-062 | The relay read friend lists, server state, profiles and join requests | Medium | P | Fixed | 0.12.0 (e39ed7cb, c54bcbe9, 73591cbe, daa9917f, 54aef252, 7b3cb37f) |
| HOL-SEC-063 | A captured relay login opened an invisible socket in the device's name | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-064 | A person's inbox room showed strangers their devices and when they were online | Medium | P | Fixed | 0.12.0 |
| HOL-SEC-065 | Anyone in a server's room could stretch, stop or flood its catch-up rings | Medium | A | Fixed | 0.12.0 |
| HOL-SEC-066 | The client acted on values the relay chose | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-067 | The recovery pool's token rode in the room name the relay reads | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-068 | Future stamps and replays undid read positions, emotes, reactions and link cards | Low | C | Fixed | 0.12.0 |
| HOL-SEC-069 | One account could fill the relay's memory and crash it for everyone | High | A | Fixed | Relay, 2026-09-29 |
| HOL-SEC-070 | Throwaway identities could push real entries out of the relay's tables | Medium | A | Fixed | Relay, 2026-09-29 |
| HOL-SEC-071 | A legacy server's catch-up rings went to whoever signed for them first | Low | A | Fixed | 0.12.0; relay 2026-09-29 |
| HOL-SEC-072 | The relay read meeting knocks, lobby frames and the host | Medium | P | Fixed | 0.12.0 |
| HOL-SEC-073 | The relay, push sender and forwarder ran as an account with root | High | C | Fixed | Relay host, 2026-09-30 |
| HOL-SEC-074 | Every local account could read the relay's TLS key and secrets | Medium | C | Fixed | Relay host, 2026-09-30 |
| HOL-SEC-075 | Push token prefixes and client addresses were written to the relay's disk | Medium | P | Fixed | Relay host, 2026-09-30 |
| HOL-SEC-076 | The recovery phrase and the device's Olm and MLS state rode every backup and link snapshot | High | C | Fixed | 0.12.0 |
| HOL-SEC-077 | A stolen device or a leaked backup held the identity for good | Critical | C | Fixed | 0.12.0 |
| HOL-SEC-078 | The relay let a master-key holder read a protected identity's inbox and lock its devices out | Medium | C | Fixed | 0.12.0; relay 2026-10-02 |
| HOL-SEC-079 | Caught before release (review record R-0.12.0-03) | | | Not an advisory | |
| HOL-SEC-080 | Caught before release (review record R-0.12.0-04) | | | Not an advisory | |
| HOL-SEC-081 | Caught before release (review record R-0.12.0-05) | | | Not an advisory | |
| HOL-SEC-082 | A recovery did not restart a restored backup's seven days | High | C | Fixed | 0.12.0; relay 2026-10-02 |
| HOL-SEC-083 | The master key alone could act as the bare master id | High | C | Fixed | 0.12.0 |
| HOL-SEC-084 | Caught before release (review record R-0.12.0-06) | | | Not an advisory | |
| HOL-SEC-085 | Any server member could make us forward a file to its gossip neighbours | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-086 | A push wake from anyone moved the live Android node into a room with them | Low | P | Fixed | 0.12.0 |
| HOL-SEC-087 | A blocked friend could still pull our DM history | Low | C | Fixed | 0.12.0 |
| HOL-SEC-088 | Caught before release (review record R-0.12.0-07) | | | Not an advisory | |
| HOL-SEC-089 | A frame that failed to decrypt made us send its sender what we hold | Low | P | Fixed | 0.12.0 |
| HOL-SEC-090 | Every server member learned who sat in a restricted voice channel | Low | P | Fixed | 0.12.0 |
| HOL-SEC-091 | Anyone holding a server id saw who was in its room and when | Medium | P | Fixed | 0.12.0 |
| HOL-SEC-092 | Any member could list anyone as a member of a server | Low | C | Fixed | 0.12.0 |
| HOL-SEC-093 | Caught before release (review record R-0.12.0-08) | | | Not an advisory | |
| HOL-SEC-094 | A channel restricted after it was public stayed public | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-095 | A guest stored public posts unjudged and showed names any member chose | Low | C | Fixed | 0.12.0 |
| HOL-SEC-096 | Junk from a few addresses could push a lost device's destroy order out | Medium | C | Fixed | 0.12.0; relay 2026-10-03 |
| HOL-SEC-097 | A kick notice made a member drop a server with no removal behind it | Low | C | Fixed | 0.12.0 |
| HOL-SEC-098 | A channel id could name the join ring or break every ring of a server | Low | A | Fixed | 0.12.0 |
| HOL-SEC-099 | Rust took any string as a server id | Low | C | Fixed | 0.12.0 |
| HOL-SEC-100 | A removed author could still rewrite and re-card its old posts | Low | C | Fixed | 0.12.0 |
| HOL-SEC-101 | Reactions skipped channel visibility live and membership in backfill | Low | C | Fixed | 0.12.0 |
| HOL-SEC-102 | A stream could declare any size and get a temp file for it | Medium | A | Fixed | 0.12.0 |
| HOL-SEC-103 | Completed streams with no header parked without a limit | Medium | A | Fixed | 0.12.0 |
| HOL-SEC-104 | A streamed vault shard bypassed our storage pledge | Low | A | Fixed | 0.12.0 |
| HOL-SEC-105 | An unasked shard answer blocked a vault download for good | Medium | A | Fixed | 0.12.0 |
| HOL-SEC-106 | A recovery plan's content id reached a temp path unchecked | Low | C | Fixed | 0.12.0 |
| HOL-SEC-107 | The push process had no file header size cap | Low | A | Fixed | 0.12.0 |
| HOL-SEC-108 | Data channel answers paired with our offer by connection id alone | Low | C | Fixed | 0.12.0 |
| HOL-SEC-109 | Caught before release (review record R-0.12.0-09) | | | Not an advisory | |
| HOL-SEC-110 | Voice channel SDP and ICE over Olm had no signal rate limit | Low | A | Fixed | 0.12.0 |
| HOL-SEC-111 | A key request from anyone minted a fresh one-time key | Low | A | Fixed | 0.12.0 |
| HOL-SEC-112 | A friend request from before a removal came back | Low | C | Fixed | 0.12.0 |
| HOL-SEC-113 | A sibling that missed a removal brought the friend back | Low | C | Fixed | 0.12.0 |
| HOL-SEC-114 | Caught before release (review record R-0.12.0-10) | | | Not an advisory | |
| HOL-SEC-115 | A friend removal reached only the device it happened on | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-116 | The Dart data channel receiver trusted every stream's size and sender | Medium | A | Fixed | 0.12.0 |
| HOL-SEC-117 | A planted or wrong vault shard blocked a download for good | Medium | A | Fixed | 0.12.0 |
| HOL-SEC-118 | Olm channel changes for a server we no longer hold were applied | Low | C | Fixed | 0.12.0 |
| HOL-SEC-119 | A channel delete or a refused reaction reached the screen unchecked | Info | C | Fixed | 0.12.0 |
| HOL-SEC-120 | Leaving a voice channel while watching a share kept our forwarding offer | Low | C | Fixed | 0.12.0 |
| HOL-SEC-121 | A member back from away answered a removed joiner's old parked ask | Low | C | Fixed | 0.12.0 |
| HOL-SEC-122 | Caught before release (review record R-0.12.0-11) | | | Not an advisory | |
| HOL-SEC-123 | Caught before release (review record R-0.12.0-12) | | | Not an advisory | |
| HOL-SEC-124 | A re-sealed MLS commit or Welcome made us send what we hold | Low | P | Fixed | 0.12.0 |
| HOL-SEC-125 | Caught before release (review record R-0.12.0-13) | | | Not an advisory | |
| HOL-SEC-126 | Anyone could see who used a media forwarder and when | Medium | P | Fixed | Relay, 2026-10-04 |
| HOL-SEC-127 | Caught before release (review record R-0.12.0-14) | | | Not an advisory | |
| HOL-SEC-128 | One join frame from any identity crashed the relay and lost every buffer | High | A | Fixed | Relay, 2026-10-04 |
| HOL-SEC-129 | A device-link code, a backup file or an archive from someone else could write files anywhere the user can | High | C | Fixed | 0.12.0 |
| HOL-SEC-130 | A restored backup the owner refused gained the power to remove every owner device by waiting seven days | High | C | Fixed | 0.12.0; relay 2026-10-04 |
| HOL-SEC-131 | Every Welcome into a server would fail once any member's leaf was 84 days old | Medium | A | Fixed | 0.12.0 |
| HOL-SEC-132 | Caught before release (review record R-0.12.0-15) | | | Not an advisory | |
| HOL-SEC-133 | A member that missed one removal commit kept encrypting server content to the removed member | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-134 | A meeting guest could keep another guest out for good by spending its KeyPackage | Medium | A | Fixed | 0.12.0 |
| HOL-SEC-135 | Caught before release (review record R-0.12.0-16) | | | Not an advisory | |
| HOL-SEC-136 | A meeting a participant left kept its secrets, SFrame key included, on disk | Low | C | Fixed | 0.12.0 |
| HOL-SEC-137 | A crash or a burst could lose or bloat MLS state | Low | A | Fixed | 0.12.0 |
| HOL-SEC-138 | A kicked or banned member, or a removed device, stayed in the server's voice call | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-139 | Any call participant or the forwarder could pin a receiver's CPU with frames that fail to decrypt | Medium | A | Fixed | 0.12.0 |
| HOL-SEC-140 | A screen share could pass through the forwarder before it was encrypted | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-141 | Anyone who could reach us in a room learned our IP addresses through the Share lane, even with Always relay on | Medium | P | Fixed | 0.12.0 |
| HOL-SEC-142 | Call keys could reach the debug log, new camera cryptors started on an old key slot, and a sharer could override a viewer's volume | Low | C | Fixed | 0.12.0 |
| HOL-SEC-143 | Whoever served history could make a signed message read as a shorter text its author never wrote | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-144 | One friend request let a stranger watch our devices come and go, and blocking did not stop queued DMs | Medium | P | Fixed | 0.12.0 |
| HOL-SEC-145 | One-time keys could be spent by another requester, extreme stamps panicked debug builds, and padded keys made alias ids | Low | C | Fixed | 0.12.0 |
| HOL-SEC-146 | Links someone else chose opened with any scheme, and a preview card showed a domain its sender picked | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-147 | News posts fetched remote images, and a manifest version reached file names and update scripts | Low | C | Fixed | 0.12.0 |
| HOL-SEC-148 | A link preview made the sender's own machine fetch loopback and LAN addresses | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-149 | A received video or voice note was decoded by ffmpeg with no tap | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-150 | Sent videos and some photos carried the sender's location | Medium | P | Fixed | 0.12.0 |
| HOL-SEC-151 | Peer thumbnails reached Flutter's image decoder unchecked | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-152 | Caught before release (review record R-0.12.0-17) | | | Not an advisory | |
| HOL-SEC-153 | Caught before release (review record R-0.12.0-18) | | | Not an advisory | |
| HOL-SEC-154 | A destroy order could be dated in the future, judged without our roster, or have its targets re-split | Low | C | Fixed | 0.12.0; relay 2026-10-04 |
| HOL-SEC-155 | App Lock showed message content and a reply box in notifications, and a link could open above the lock | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-156 | A wipe left Hollow files, log lines and the push registration behind | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-157 | Caught before release (review record R-0.12.0-19) | | | Not an advisory | |
| HOL-SEC-158 | iOS backups carried Hollow's data and keys, and the recovery phrase could be captured on screen and in the clipboard | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-159 | A 4-digit App Lock PIN and a backup passphrase of any length fell quickly to an offline search | Medium | C | Fixed | 0.12.0 |
| HOL-SEC-160 | The relay, the forwarder's disk and the shareable logs held more about people than they need | Low | P | Fixed | 0.12.0 |
| HOL-SEC-161 | Olm sessions accepted the truncated MAC of v1 and keys of small order | Info | C | Fixed | 0.12.0 |
| HOL-SEC-162 | The device-link screens never said the code is only for a device you hold | Low | C | Fixed | 0.12.0 |
| HOL-SEC-163 | Saving a received file on iOS let its sender's name replace any file in the app's sandbox | Medium | C | Fixed | 0.12.1 |
| HOL-SEC-164 | Caught before release (review record R-0.12.1-01) | | | Not an advisory | |
| HOL-SEC-165 | Caught before release (review record R-0.12.1-02) | | | Not an advisory | |
| HOL-SEC-166 to 169 | Not used | | | | |
| HOL-SEC-170 | Caught before release (review record R-0.12.1-03) | | | Not an advisory | |
| HOL-SEC-171 | Caught before release (review record R-0.12.1-04) | | | Not an advisory | |
| HOL-SEC-172 | Caught before release (review record R-0.12.1-05) | | | Not an advisory | |
| HOL-SEC-173 | A crafted WebP thumbnail in a stranger's friend-request card stopped the receiver's node | High | A | Fixed | 0.13 (a7263f6b) |
| HOL-SEC-174 | Two devices of one identity could mint the same server op id, and replicas diverged for good | Medium | A | Fixed | 0.13 (6b612cb0) |
| HOL-SEC-175 | The CRDT sync state vector could lose a server op for good | Medium | A | Fixed | 0.13 (98b4d842) |
| HOL-SEC-176 | A ground master id led a server's encryption group while the owner was away | Medium | A | Fixed | 0.13 (eb7ed684) |
| HOL-SEC-177 | One identity's roster could lift another identity's removal of a device | Low | C | Fixed | 0.13 (10dac6d6) |
| HOL-SEC-178 | A busy channel's ring replay starved the owner's direct frames, so a joiner was never seated | Medium | A | Fixed | 0.13 (892f0dcc) |
| HOL-SEC-179 | A frame carried to our own sibling device could be lost in a room the sibling had left | Low | A | Fixed | 0.13 (5d5d9116) |
| HOL-SEC-180 | Two frames sealed in the same millisecond tied, so the second was taken as a replay | Low | A | Fixed | 0.13 (5d5d9116) |
| HOL-SEC-181 | A removal stamped ahead of a later re-add ended the re-added friendship on some devices | Low | A | Fixed | 0.13 (c4e2f7f5) |
| HOL-SEC-182 | A device removed while it was connecting never learned its removal live | Low | C | Fixed | 0.13 (60438a4a) |
| HOL-SEC-183 | A few addresses could exhaust the relay box's memory with large broadcasts | High | A | Fixed | Relay, 2026-10-23 (986a4d75) |
| HOL-SEC-184 | Peer discovery answered every device with full member lists every 30 seconds | Medium | S | Fixed | 0.13; relay 2026-10-23 (70f7f10e) |
| HOL-SEC-185 | Opening a channel asked every member device for its history, and each page cost grew with the history | Low | S | Fixed | 0.13 (e87391e0) |
| HOL-SEC-186 | The relay read client JSON only up to a raw NUL byte | Low | C | Fixed | Relay, 2026-10-23 (22116aa5) |
| HOL-SEC-187 | The macOS app could load code from directories outside its bundle | High | C | Fixed | 0.14 (d957c635, b8b64d15, 5da98071, 6fec99e7, b887e706) |
| HOL-SEC-188 | A device its roster removed could still write server history with the master key | High | C | Fixed | 0.14 (5af8f7b7, 060ca581, 11d2619f, dcce6b29) |
| HOL-SEC-189 | A removed device's vouch flood could uncount a device another voucher holds | Medium | C | Fixed | 0.14 (23891904) |
| HOL-SEC-190 | A received voice's volume was looked up by the track id its sender chose | Medium | C | Fixed | 0.14 (33024bdb) |
| HOL-SEC-191 | The Windows screen share's voice redirect found voices by the track id their sender chose | Medium | C | Fixed | 0.14 (80daf1f8) |
| HOL-SEC-192 | A stranger's friend requests and join asks were kept without a bound | Medium | A | Fixed | 0.14 (d42cad43) |
| HOL-SEC-193 | A carried profile card or update keeps a roster for any identity its sender's device signed | Medium | A | Fixed | 0.14 (a58d7f38) |
| HOL-SEC-194 | A member served a public channel's deleted posts, and their files, to a non-member | Low | P | Fixed | 0.14 (c7caff62) |
| HOL-SEC-195 | A leave during the screen share picker left a live share for the next room | Low | C | Fixed | 0.14 (f0805308) |
| HOL-SEC-196 | A take over's backup could hold a link, and its rollback read through it as root | Medium | C | Fixed | 0.14 relay setup (3d62ce35) |
| HOL-SEC-197 | A take over copied the old relay's state by name while the old services ran | Low | C | Fixed | 0.14 relay setup (3d62ce35) |
| HOL-SEC-198 | Removing the relay left the take-over backup with the old relay's secrets | Low | C | Fixed | 0.14 relay setup (3d62ce35) |
| HOL-SEC-199 | The setup's certbot ran as root from packages nobody pinned | Low | C | Fixed | 0.14 relay setup (3d62ce35) |
| HOL-SEC-200 | Olm pickles left session and account secrets in freed memory on every save | Low | C | Fixed | 0.14 (a6cdf8c4) |
| HOL-SEC-201 | MLS saves left group and signing secrets in freed memory on every message | Low | C | Fixed | 0.14 (bc2c4bdc) |
| HOL-SEC-202 | A file name cut to length could come out as a Windows device name | Low | A | Fixed | 0.14 (82df7694) |
| HOL-SEC-203 | A wrong-typed keys.json ended the relay without its restart snapshot | Low | A | Fixed | Relay 0.14 (883aa238) |
| HOL-SEC-204 | A self-hosted install's background push fetch dialled the official relay | Medium | P | Fixed | 0.14 (5965e6b9) |
| HOL-SEC-205 | A received sticker pack was unpacked with no size limit as soon as its card showed | High | A | Fixed | 0.14 (89d3a85d) |
| HOL-SEC-206 | Importing a shards bundle could replace a vault file's key or store shards no manifest names | Medium | C | Fixed | 0.14 (89d3a85d) |
| HOL-SEC-207 | A member could re-admit someone who left, on a spare ask from before their second leave | Low | C | Fixed | 0.14.1 (82090231) |
| HOL-SEC-208 | Linux desktop toasts handed a peer's words to the notification server as markup | Low | C | Fixed | 0.14.1 (250ae212) |
| HOL-SEC-209 | A leader's catch-up responder could take the leader's KeyPackage unasked | Low | C | Fixed | 0.15.0 (a8d54877) |
| HOL-SEC-210 | The relay let a join-lock chain from before device proofs grow without one | Low | C | Fixed | Relay 0.15.0 (a87dcb39) |
| HOL-SEC-211 | A member on another relay could grow an island of the server the owner never sees | Medium | C | Fixed | 0.14.2 (f0b54bf3) |
| HOL-SEC-212 | The relay host check passed every sudo rule on a host set to another language | Low | C | Fixed | Relay setup, 2026-11-20, in 0.14.2 (5ebafeac) |
| HOL-SEC-213 | The TURN port check could take a local program for coturn by its name | Low | C | Fixed | Relay setup, 2026-11-20, in 0.14.2 (5ebafeac) |
| HOL-SEC-214 | A self-hosted relay kept its old public address in TURN after the address changed | Low | C | Fixed | Relay setup, 2026-11-21, in 0.14.2 (d48ec870, f924f4a5, 5765b584) |
| HOL-SEC-215 | A device the recovery phrase added raised no warning on the identity's other devices | Low | C | Fixed | 0.14.3 (7fa286cc) |
| HOL-SEC-216 | A device that first held a server after the moment of loss settled it from its own records | Medium | A | Fixed | 0.14.3 (edfce376) |
| HOL-SEC-217 | A phrase restore beside its own database kept the old device's Olm account | Low | C | Fixed | 0.14.3 (7fa286cc) |
| HOL-SEC-218 | A phrase admission dated before the identity's current base counted nowhere | Low | A | Fixed | 0.14.3 (7fa286cc) |
| HOL-SEC-219 | A removed access key left the fetch and guest connections it let in open | Low | C | Fixed | Relay 0.14.3 (774d75fc) |
| HOL-SEC-220 | A members-only relay whose keys.json did not read at boot ran open | Medium | C | Fixed | Relay 0.14.3 (5e153b1f) |
| HOL-SEC-221 | A settling dropped the founding op of a server the lost device founded | Low | A | Fixed | 0.14.3 (84a80693) |
| HOL-SEC-222 | A removed device could found a held server a second time | Low | C | Fixed | 0.14.3 (12fbcc06, 3e10e724) |
| HOL-SEC-223 | A "not sure" settling undid the owner's home relay | Low | A | Fixed | 0.14.3 (db4a011d) |
| HOL-SEC-224 | A variant at an endorsed op's key read as endorsed | Low | C | Fixed | 0.14.3 (3ec9eb23) |
| HOL-SEC-225 | A floor mark named the op held at its base's key | Low | A | Fixed | 0.14.3 (0a6e396a) |
| HOL-SEC-226 | The relay setup read OpenSSH 10.5's password logins as off | Low | C | Fixed | Relay setup, 2026-11-22, in 0.14.3 (6694bc35) |
| HOL-SEC-227 | A device away at an in-app phrase recovery never learned it | Medium | C | Fixed | 0.14.3 (556dbcc5, 0d028ac7) |
| HOL-SEC-228 | A carry to our own devices could miss one that left before delivery | Low | A | Fixed | 0.14.3 (81e9e3bf, b8b2595a) |
| HOL-SEC-229 | A recovery asked the person to approve the device it had just cut off | Medium | C | Fixed | 0.14.3 (447cfab4, f75f41bb, 611b3979) |
| HOL-SEC-230 | A recovery on a server with no checkpoint dropped every member its lost device admitted | Medium | A | Fixed | 0.14.3 (854a1d6c, 5c166763, 7be90a60) |
| HOL-SEC-231 | A recovery that dropped a moderator's device undid its moderation in the owner's fold | Medium | C | Fixed | 0.14.3 (5c166763) |
| HOL-SEC-232 | A recovery stored while the node was down opened no hold at the next start | Medium | A | Fixed | 0.14.3 (5c166763) |
| HOL-SEC-233 | Two exports at once could ship a database copy with the device's secrets still in it | Low | C | Fixed | 0.14.4 (09ec7af1) |
| HOL-SEC-234 | A member a recovery settling dropped could keep the server's join key | Medium | C | Fixed | 0.14.4 (0f423e3b) |
| HOL-SEC-235 | An invite key in force before the owner lost a device kept admitting during the recovery hold | Medium | C | Fixed | 0.14.4 (e035ff27, 84f8d5d6, 4ebc5774) |
| HOL-SEC-236 | Sharing a room with us was enough to get a key request from each of our devices | Low | P | Fixed | 0.14.4 (36bb3d5a) |
| HOL-SEC-237 | Any co-member could learn a member's IP address with no click | Medium | P | Fixed | 0.14.4 (f5eb9f9e, 5222fce7) |
| HOL-SEC-238 | The updater could apply a file another download was still writing, had no size cap and no way back | Low | C | Fixed | 0.14.4 (618bc10a) |
| HOL-SEC-239 | A video texture was freed while the raster thread still read it | Medium | A | Fixed | 0.14.4 (b853a321) |
| HOL-SEC-240 | A history sync page could grow past the relay's frame limit and never arrive | Low | A | Fixed | 0.15.0 (194c93aa) |
| HOL-SEC-241 | A channel post with no message id was stored again each time sync served it | Low | A | Fixed | 0.15.0 (8a5fee5a) |
| HOL-SEC-242 | A copy of a held message moved its signature onto the row without naming the row's other signed fields | Low | C | Fixed | 0.15.0 (64115ea8) |
| HOL-SEC-243 | The channel backfill gate let in pages from a key one roster had removed | Low | C | Fixed | 0.15.0 (41c03071) |
| HOL-SEC-244 | A push fetch spent every frame it does not show | Medium | A | Fixed | 0.14.2 (fad4026e, ba51b966) |
| HOL-SEC-245 | A change to a channel post that a device missed live never reached it | Medium | C | Fixed | 0.15.0 (e2fcf4cb) |
| HOL-SEC-246 | Synced reactions and live removals skipped the emoji check | Low | A | Fixed | 0.15.0 (e2fcf4cb) |
| HOL-SEC-247 | A change to a direct message a device missed live never came back by catch-up | Low | C | Fixed | 0.15.0 (fcb2564f, 0518a4b4) |
| HOL-SEC-248 | A removed device could end a friendship | Low | C | Fixed | 0.14.2 (12cea33b) |
| HOL-SEC-249 | A channel push wake spent the keys of group messages it did not show | Low | A | Fixed | 0.14.2 (b2225d7e) |
| HOL-SEC-250 | The live DM reaction removal arm never checked which row it named | Low | C | Fixed | 0.15.0 (fcb2564f) |
| HOL-SEC-251 | A DM sync page carried the file card of any file a row named | Low | C | Fixed | 0.15.0 (fcb2564f) |
| HOL-SEC-252 | A DM could take a channel post's message id and reach its reactions | Low | C | Fixed | 0.15.0 (fcb2564f) |
| HOL-SEC-253 | A DM with an empty message id was stored and swallowed every later one | Low | A | Fixed | 0.15.0 (fcb2564f) |
| HOL-SEC-254 | The loopback media server served any file under the data root | Low | C | Fixed | 0.15.0 (5229c3ec) |
| HOL-SEC-255 | A padded channel sync page could stall a member's event loop | Medium | A | Fixed | 0.15.0 (e2fcf4cb, fcb2564f) |
| HOL-SEC-256 | Keep & Seed could replace another attachment's file | Low | C | Fixed | 0.14.4 (cd1b2c8f, Hollow Share removed) |
| HOL-SEC-257 | A guest checked every post and reaction of a public page with no bound | Medium | A | Fixed | 0.14.4 (39d5d2db, public channels removed) |
| HOL-SEC-258 | Pins had no per-channel cap and outlived their channel | Low | A | Fixed | 0.15.0 (51a42c46, c1548540) |
| HOL-SEC-259 | A friend's DM sync pages landed whether we asked for them or not, with no limit | Low | A | Fixed | 0.15.0 (a96e7c9e, 0dd763a9) |
| HOL-SEC-260 | Channels, their tombstones, pins and grants could grow a server past its checkpoint cap | Medium | A | Fixed | 0.15.0 (3c67df5d, 6401d030, c920757b, 36ca8be4) |
| HOL-SEC-261 | Nicknames, Twitch names and admission names had no length bound | Medium | A | Fixed | 0.15.0 (da0efdda) |
| HOL-SEC-262 | Server settings took any key with any value | Medium | A | Fixed | 0.15.0 (c7cd07fd, 9abc2d69) |
| HOL-SEC-263 | Emotes, stickers and labels had no stored cap, and removals minted stamps | Medium | A | Fixed | 0.15.0 (3c67df5d, 7a886ce1) |
| HOL-SEC-264 | Unbans needed no ban, pre-bans had no limit, and member records grew with every identity admitted | Medium | A | Fixed | 0.15.0 (da0efdda, b2c01039, 3834d985, a9946ac5) |
| HOL-SEC-265 | Membership events grew without bound per identity | Medium | A | Fixed | 0.15.0 (53897788) |
| HOL-SEC-266 | Kick, ban and mute targets took any string | Medium | A | Fixed | 0.15.0 (53897788) |
| HOL-SEC-267 | The GIF metadata strip panicked on a kept block cut short | Low | A | Fixed | 0.14.3 (ef8fd4e6) |
| HOL-SEC-268 | The AVI metadata strip recursed without a bound | Medium | A | Fixed | 0.14.3 (ef8fd4e6) |
| HOL-SEC-269 | Crafted MP4 and HEIF tables made the metadata strip run for hours | Low | A | Fixed | 0.14.3 (ef8fd4e6, 73f9d9e0) |
| HOL-SEC-270 | An asked holder's stream and a raised server limit got past the file size caps | Medium | A | Fixed | 0.14.4 (cd1b2c8f) |
| HOL-SEC-271 | A join ask its joiner gave up was still admitted from the join ring | Low | C | Fixed | 0.14.4 (fc429405) |
| HOL-SEC-272 | A channel post or change for a server with no local state skipped its live gates | Low | C | Fixed | 0.14.4 (39d5d2db) |
| HOL-SEC-273 | A relay's TURN URI list could write past the desktop ICE server array | Low | C | Fixed | 0.14.4 (5222fce7) |
| HOL-SEC-274 | A peer's voice or call offer could open any number of media sections | Medium | A | Fixed | 0.14.4 (1658af7b) |
| HOL-SEC-275 | A deleted access label could be assigned again and still opened its channel | Low | C | Fixed | 0.14.4 (030e5763) |
| HOL-SEC-276 | A voice channel camera turned off and on again was sent without SFrame | Low | C | Fixed | 0.14.4 (86545460) |
| HOL-SEC-277 | A TIFF, DNG, JPEG XL, Photoshop or 3GP file was sent with its location | Low | P | Fixed | 0.14.4 (e81ccd3d, e414182b) |
| HOL-SEC-278 | A camera raw file other than DNG was sent with its location | Low | P | Fixed | 0.14.4 (596eba2e, fab96fe3) |
| HOL-SEC-279 | A first checkpoint let a removed device's posts in after the fact | Medium | C | Fixed | 0.15.0 (7e0e8c4f) |
| HOL-SEC-280 | A late retire after a checkpoint ignored the window its base carried | Low | C | Fixed | 0.15.0 (7e0e8c4f) |
| HOL-SEC-281 | The MLS commit cache took a commit's epoch from the frame's label | Low | A | Fixed | 0.15.0 (396d02b4) |
| HOL-SEC-282 | A new server's posts were priced as the biggest server's until the first tick | Low | A | Fixed | 0.15.0 (ddbd3dc7) |
| HOL-SEC-283 | A photo or video under an unlisted name left with all its metadata | Low | P | Fixed | 0.15.0 (c55908c1) |
| HOL-SEC-284 | A big server's posts were priced below the relay's charge | Low | A | Fixed | 0.15.0 (3db362b0) |
| HOL-SEC-285 | Caught before release (review record R-0.15.0-01) | | | Not an advisory | |
| HOL-SEC-286 | A member an owner's restore dropped guessed its own standing, and its Leave could strand its seat | Low | A | Fixed | 0.15.0 (6662df59) |
| HOL-SEC-287 | Caught before release (review record R-0.15.0-02) | | | Not an advisory | |
| HOL-SEC-288 | A witness count flood keeps the honest restore point out of the check, and the thief's line becomes the pick | Medium | C | Fixed | 0.15.0 (ff8cdda2, c18351a1, 032e5750) |
| HOL-SEC-289 | A JPEG kept any block of a kind it did not know, a damaged Exif block included | Low | P | Fixed | 0.15.0 (e3deace0) |
| HOL-SEC-290 | In a DM call, every screen-share leg after the first ran without SFrame | Low | C | Fixed | 0.15.1 (4e89f078, 1dc2bc97, 75eb49d1) |
| HOL-SEC-291 | Our own floor mark read as Missing when we authored nothing in the server, so the member stepped out of its own fold | Low | A | Fixed | 0.15.1 (5f9efa36) |
| HOL-SEC-292 | The macOS native log sink forwarded libwebrtc INFO lines, ICE passwords among them, into the debug log | Low | C | Fixed | 0.15.1 (8e5dcdf7, 85b32394) |
| HOL-SEC-293 | The @ list, the user menu's Mention and the stream overlay sent the private nickname we gave someone | Low | C | Fixed | 0.15.2 (0990c4d3) |
| HOL-SEC-294 | On Mac and iPhone, closing a data connection at the wrong moment could corrupt memory | Medium | A | Fixed | 0.15.2 (1308e944) |
| HOL-SEC-295 | A push notification could show a post from a restricted channel the person may not see | Medium | C | Fixed | 0.15.2 (5e84f9bd) |
| HOL-SEC-296 | On Windows and Linux a connected peer could corrupt memory by opening data channels or streams | Medium | A | Fixed | 0.15.2 (8d2d7f0f) |
| HOL-SEC-297 | On a computer, a file saved from a server's vault could open its save dialog over the app lock | Low | C | Fixed | 0.15.2 (f904ec3c) |
| HOL-SEC-298 | The relay turned away a lost device on 0.12.0 before telling it to destroy itself | Low | C | Fixed | 0.16.0 (47c416cb) |
| HOL-SEC-299 | A sound recording left with the time it was made | Low | P | Fixed | 0.16.0 (cf79310f, caabfbda) |
| HOL-SEC-300 | A message id named no author, so a member could take a post's place | Medium | C | Fixed | 0.15.0 (8891c359, 2c8dffd6) |
| HOL-SEC-301 | A WebP of many EXIF chunks made the metadata strip run for hours | Low | A | Fixed | 0.14.3 (d2cd7ae4) |
| HOL-SEC-302 | The metadata strip held about 24 bytes for every sample of a GPS track | Low | A | Fixed | 0.14.3 (d2cd7ae4, 73f9d9e0) |
| HOL-SEC-303 | The metadata strip's box lists held five times the file | Low | A | Fixed | 0.14.3 (73f9d9e0) |
| HOL-SEC-304 | A GIF cut inside its header was sent without its metadata removed | Info | P | Fixed | 0.14.3 (73f9d9e0) |
| HOL-SEC-305 | A fragmented video sent its GPS track's samples untouched | Medium | P | Fixed | 0.14.3 (68355747, 539f05d5) |
| HOL-SEC-306 | Some places a file keeps a location were never visited by the metadata strip | Low | P | Fixed | 0.14.3 (68355747, 539f05d5) |
| HOL-SEC-307 | A HEIF-branded file never had its movie walked | Low | P | Fixed | 0.14.3 (68355747) |
| HOL-SEC-308 | A HEIC motion photo's clip kept its location | Low | P | Fixed | 0.14.3 (c8337ce1) |
| HOL-SEC-309 | Samsung's `sefd` box kept the capture time and country code | Low | P | Fixed | 0.14.3 (5126de3e) |
| HOL-SEC-310 | A HEIF image sequence's item list was freed and its Exif left behind | Info | P | Fixed | 0.15.0 (c55908c1) |
| HOL-SEC-311 | A connection for files or a screen share played sound its far end added | Medium | C | Fixed | 0.15.3 (a11af663, cb188d91) |
| HOL-SEC-312 | A caller could open the microphone of the person called before they answered | High | C | Fixed | 0.15.3 (e902ce18, 8cfb74c8) |
| HOL-SEC-313 | A voice sent under an undeclared sender id ignored deafen, volume and encryption | Medium | C | Fixed | 0.15.3 (e2a871f0) |
| HOL-SEC-314 | Making an access label cosmetic opened its channels, and the app said it opened none | Low | C | Fixed | 0.15.3 (34c18fb5) |
| HOL-SEC-315 | The other person could end a call on screen while its microphone stayed open | High | C | Fixed | 0.15.3 (468c5046) |
| HOL-SEC-316 | A restricted voice room could be sealed with the key of the whole server | Medium | C | Fixed | 0.15.3 (96894319) |
| HOL-SEC-317 | In split view, editing one server's channel list sent it another server's category names | Low | C | Fixed | 0.15.3 (347f8fbd) |
| HOL-SEC-318 | One member's storage pledge could stop the app of anyone opening a vault file | Medium | A | Fixed | 0.15.3 (c24ac671) |
| HOL-SEC-319 | A shard's own header decided how much memory a rebuild reserved | Medium | A | Fixed | 0.15.3 (c24ac671) |
| HOL-SEC-320 | A meeting guest could keep the other participants from connecting to each other | Low | A | Fixed | 0.15.3 (c81f0a0c) |
| HOL-SEC-321 | A member could fill another member's disk with copies made for sending | Medium | A | Fixed | 0.15.3 (51a778ed, d29c07bf) |
| HOL-SEC-322 | The first viewer of a screen share could leave later viewers with a black picture | Low | A | Fixed | 0.15.3 (e76b5a80) |
| HOL-SEC-323 | A screen share could reach the relay's forwarder without its own encryption | Medium | C | Fixed | 0.15.3 (ac5853e1, e76b5a80) |
| HOL-SEC-324 | A second connection of a screen share could stay open after Stop sharing | Medium | C | Fixed | 0.15.3 (632e1f7d, ac5853e1) |
| HOL-SEC-325 | On a phone, picked and exported files stayed behind as plain copies | Medium | C | Fixed | 0.15.3 (204cfadd) |
| HOL-SEC-326 | On a phone, an export could open its save sheet over the app lock | Low | C | Fixed | 0.15.3 (204cfadd) |
| HOL-SEC-327 | The archive viewer left an imported archive's files in plain in the temporary folder | Low | C | Fixed | 0.15.3 (204cfadd) |
| HOL-SEC-328 | A member's vault manifest, sent first, could block another member's file | Low | A | Fixed | 0.15.3 (54b52853) |
| HOL-SEC-329 | On Windows and Linux a connected peer could crash the app through the WebRTC library | Medium | A | Fixed | 0.15.3 (b1d33161, 444b90d6) |
| HOL-SEC-330 | Opening an imported archive could decode a video from someone else before a tap | Low | C | Fixed | 0.15.3 (82c9056d) |
| HOL-SEC-331 | A 1:1 call kept sending the camera when its SFrame layer could not be set up | Low | C | Fixed | 0.16.0 (23e49c77) |
| HOL-SEC-332 | The microphone kept sending when its SFrame layer could not be set up | Low | C | Fixed | 0.16.0 (23e49c77) |
| HOL-SEC-333 | A mute during a microphone switch did not reach every microphone | Low | C | Fixed | 0.16.0 (23e49c77) |
| HOL-SEC-334 | In a 1:1 call the camera could stay on after a press on Camera that had to wait | Low | C | Fixed | 0.16.0 (bd0d236d) |
| HOL-SEC-335 | After a restart, a removed device could keep the key to a server's room | Low | C | Fixed | 0.16.0 (b01dcc7f) |
| HOL-SEC-336 | Two devices that removed each other could keep a server's join lock moving without end | Low | A | Fixed | 0.16.0 (b01dcc7f) |
| HOL-SEC-337 | Posts dropped in a rush of messages were not always asked for again | Low | A | Fixed | 0.16.0 (40cdfbe0, 85124786, bac2dd1e) |
| HOL-SEC-338 | A restore by recovery phrase could leave a second lost device undecided | Medium | A | Fixed | 0.16.0 (5a52339e) |
| HOL-SEC-339 | Settling a second lost device reopened the first | Medium | A | Fixed | 0.16.0 (5a52339e) |
| HOL-SEC-340 | With an owner's master key, made-up devices could keep a server waiting without end | Medium | A | Fixed | 0.16.0 (5a52339e) |
| HOL-SEC-341 | Pieces of vault files could still leave for a server the relay refuses | Low | C | Fixed | 0.16.0 (691643b3) |
| HOL-SEC-342 | A month after an owner retired a device, their servers got no more checkpoints | Medium | A | Fixed | 0.16.0 (5a52339e) |
| HOL-SEC-343 | After a power cut, a device could encrypt two messages with the same key | Low | C | Fixed | 0.16.0 (87a8d33e) |
| HOL-SEC-344 | One message with an overlong device id could stop the app of everyone who received it | High | A | Fixed | 0.16.0 (e351830f) |
| HOL-SEC-345 | A stolen device could settle its own loss | Low | C | Fixed | 0.16.0 (5a52339e) |
| HOL-SEC-346 | After a second loss, an invite link the lost device knew kept admitting people | Medium | C | Fixed | 0.16.0 (5a52339e) |
| HOL-SEC-347 | A stolen device removed as retired could go on posting and acting as its owner | Medium | C | Fixed | 0.16.0 (5a52339e) |
| HOL-SEC-348 | On Windows a call that ended at the first ring could crash the app | Medium | A | Fixed | 0.16.0 (bdb61dda) |
| HOL-SEC-349 | On Windows, playing a broken sound file somebody sent closed the app | Low | A | Fixed | 0.16.0 (bdb61dda) |

## 5. Findings

One section per finding, condensed from its file in `reports/shipped/security/audit/findings/`. Each gives the flaw, its impact, the fix, any residual and the tests that prove it. Its first line also names the released versions it affected. The files hold the components, trust boundaries, attacker profiles and the claims each finding traces to. No section walks through an exploit.

### HOL-SEC-001: Any identity could remotely wipe a device with its own signed device list

**Severity:** Critical (Impact H, Exploitability H). **Class:** C. **Fixed in:** 0.12.0 (0bb09321). **Affected:** every release through 0.11.1.

**Impact.** Any identity that could reach a device could wipe it, silence third parties' devices and rebind other identities' device ids.

**Description.** A device list signed by another master was checked for its signature and for its sender being listed in it, then acted on. Our own device id in its revoked set raised the full wipe, its revoked entries silenced third parties' devices, and its device entries rebound other identities' ids to the signer. The signer's authority over the ids it named was never checked.

**Fix.** A foreign list speaks only for ids that are unbound or already bound to its own master, never ours, and the foreign-branch wipe is removed; only our own master revokes us. Design ID-1 later replaced device lists with rosters (HOL-SEC-077).

**Test.** `authz_a_foreign_roster_cannot_claim_or_remove_anyone_elses_devices` (node/roster_book.rs), successor of `a_foreign_device_list_cannot_revoke_or_claim_other_identities_devices`, which failed before the fix.

### HOL-SEC-002: A relay operator can decrypt every device-link snapshot, master key included

**Severity:** High, possibly Critical (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release with device linking through 0.11.1.

**Impact.** Total identity compromise for whoever runs or controls the relay a device link passes through.

**Description.** Device linking sent the full backup snapshot, master key included, through the relay, encrypted under a passphrase the relay already held. That passphrase was the link code, which the relay saw in plaintext, or on the code-less path the public master id.

**Fix.** The code now has six rendezvous characters the relay sees and four secret characters it never sees. The two devices run SPAKE2 keyed by the secret and bound to the rendezvous, with a key confirmation before anything is sealed. The snapshot travels under a fresh random key carried inside that channel. One code answers one handshake. The code-less path is deleted.

**Residual.** A relay that plays one side gets one online guess at 20 bits per link attempt, and each guess costs the person a new code. The relay still learns that a link is happening and between which two connections.

**Test.** `link_the_relay_cannot_open_the_snapshot`, `authz_a_relay_that_answers_the_code_gets_one_guess`, `authz_link_frames_from_a_stranger_are_refused`, `every_layer_binds_on_its_own`, `a_pending_link_installs_the_device_key_it_was_made_for`. Mutation pass 9/9.

### HOL-SEC-003: A relay operator can open an Olm session in any device's name and read that device's DMs, history included

**Severity:** Critical (Impact H, Exploitability H). **Class:** C. **Fixed in:** 0.12.0. **Affected:** 0.8.2 to 0.11.1.

**Impact.** The relay could read a device's new DMs and its history, receive file and call keys, and ring forged calls, silently on first contact.

**Description.** The 0.8.2 signed key exchange covered only the responder's Olm keys. The receiver of a PreKey frame built its inbound session on the frame's Curve25519 identity key, which nothing bound to the device the relay named as sender. The relay could obtain the one-time keys it needed and replace a working session.

**Fix.** Every PreKey frame carries the sending device's signature over its Olm identity key (`hollow-olm-identity`), and every consumer (node, push fetch, forwarder, iOS extension) verifies it against the stamped sender before touching any session. An absent or wrong proof drops the frame and leaves the existing session alone.

**Test.** `authz_olm_prekey_relay_cannot_open_a_session_as_another_device`, which failed before the fix on all three counts (call rang, new DM read, history read).

### HOL-SEC-004: A sync responder could rewrite, re-attribute, card or delete any message it knew the id of

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Any channel or DM message could be rewritten under its real author's name, moved to the attacker's name, given a card or hidden, and then served onward by the victim's own sync.

**Description.** A catch-up sync item's signature proved who wrote the item, never that the existing row it landed on (named by message id) was theirs. File cards riding an item were judged by the blob's own sender field.

**Fix.** One guard, now `message_ops::change_may_touch_row`, runs before any sync item touches an existing row. The row must sit in the channel or conversation the item names, and its author must be the item's signer. Both channel transports share one ingest function, and file cards must describe the file id the item signed.

**Test.** `authz_synced_channel_item_cannot_rewrite_another_authors_row`, `authz_synced_dm_item_touches_only_its_own_conversation_and_direction`.

### HOL-SEC-005: Any identity could delete another user's identity and messages, or take their identity with one click, through the device-link flow

**Severity:** Critical (Impact H, Exploitability H). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release with device linking through 0.11.1.

**Impact.** Any identity that knew a public master id could delete the victim's identity and messages at the next launch, or take the identity with one click.

**Description.** Neither half of device linking checked who it was talking to. A stranger's link frames registered a snapshot that the next launch imported after deleting the identity and database first. A stranger's snapshot request raised the sync prompt, and accepting it sent the full backup encrypted with the public master id.

**Fix.** The empty device takes a snapshot only from a peer it asked, while a code is set. The populated device prompts only for a requester in the room of the code it claimed, or for its own device. The import decrypts and checks the blob before deleting anything. The protocol was then replaced with HOL-SEC-002.

**Test.** `authz_link_frames_from_a_stranger_are_refused`, `pending_link_import_keeps_the_identity_when_the_blob_does_not_open`.

### HOL-SEC-006: A stranger's device list could claim a friend's master id, taking over the friendship and, on the victim's replica, the friend's server role

**Severity:** Critical (Impact H, Exploitability H). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A friendship moved to the attacker, the friend's server role folded into the attacker's key on the victim's replica, and a legacy contact could be silenced.

**Description.** The fix for HOL-SEC-001 let a foreign list speak for ids that resolve to themselves. A master id always resolves to itself, so a stranger's list could name another identity's master id, rebinding it to the attacker or marking it revoked.

**Fix.** A foreign list may not name an id that is another identity's master. Revocation enforcement reaches only devices the list's own master already held. Design ID-1 then made every roster entry carry the device's own consent.

**Test.** `authz_a_foreign_roster_cannot_claim_or_remove_anyone_elses_devices` (successor of `a_foreign_device_list_cannot_claim_a_master_id_or_silence_a_legacy_contact`).

### HOL-SEC-007: Any peer could kill another user's node with one profile announce, and a member could name a file outside the data folder

**Severity:** High (Impact M-H, Exploitability H). **Class:** A. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Any peer sharing a room, the relay included, could end the victim's node task with one profile announce, repeatably; a member could also name a file outside the data folder on Windows.

**Description.** Four places cut a remote string with a byte slice, which panics inside a multi-byte character and ends the event loop task. A member-supplied shard content id also named a temp file.

**Fix.** `crypto_handler::clip_bytes` is the one way to cut a remote string, at a character boundary. The shard temp name keeps only alphanumerics.

**Test.** `authz_a_remote_string_never_panics_the_node`.

### HOL-SEC-008: A friend could rewrite or re-caption messages it did not write, our own included, through live and push delivery

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A friend could rewrite, hide, card or re-caption messages it did not write, our own sent messages included.

**Description.** HOL-SEC-004 bound synced changes to their rows; the live and push paths still decided by message id alone. Signatures were checked against the sender rather than the row's author, the push path had no direction check, reactions attached to any id, and channel changes could name another channel, which also let a muted member edit.

**Fix.** `change_may_touch_row` is the one ownership check for every change, live or synced, on every transport and on push. A channel change must name its row's own channel, and a reaction lands only where it says.

**Test.** `authz_live_dm_change_touches_only_the_senders_own_rows`, `authz_push_dm_change_touches_only_the_senders_own_rows`, `authz_live_channel_change_must_name_the_rows_own_channel`, `authz_dm_reaction_lands_only_in_the_reactors_conversation`.

### HOL-SEC-009: Anyone who knew a server's id could post into any of its channels, private and admin-only ones included

**Severity:** High (Impact M-H, Exploitability H). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release with public channels through 0.11.1.

**Impact.** Anyone holding a server id, which every invite carries, could post under its own name into any channel, private and admin-only ones included.

**Description.** Receivers stored a signed plaintext public-channel post without checking that the channel was public in their own state. No receiver checked that the author may post there, and the Olm and push paths skipped mute, slow mode and media-only.

**Fix.** A plaintext public frame is taken only for a channel public in our own state. One gate, `live_channel_post_refusal`, judges every live transport and push. It admits only a current member who can see and post in the channel and is not muted. A wiring test fails if a receive path stops calling it.

**Test.** `authz_public_frame_only_for_a_channel_public_here`, `authz_live_post_needs_a_member_who_can_see_and_post`, `authz_live_channel_post_is_judged_by_our_state`.

### HOL-SEC-010: A member of any group we shared could post into another server or a restricted channel through MLS

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A member of any MLS group the victim held could post into other servers and restricted channels, and drive server-scoped handlers from an unrelated group, a meeting included.

**Description.** An MLS envelope names its own server and channel, and handlers acted on those names without comparing them with the group that decrypted the envelope.

**Fix.** `crypto_handler::mls_envelope_fits_group` runs on every decrypted envelope, live and push. The envelope must name the decrypting group's server, a subgroup carries only its own channel, restricted content arrives only through its subgroup, and DM-shaped envelopes never ride a group.

**Test.** `authz_mls_envelope_must_fit_the_group_that_decrypted_it`.

### HOL-SEC-011: A member or friend could make every receiver store a message of any size, and long non-Latin messages were cut and lost their signature

**Severity:** Low (Impact L-M, Exploitability M). **Class:** A. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A modified client could make every receiver store and render a message of many megabytes, while honest long non-Latin DMs were cut and then failed their own signature.

**Description.** No size bound existed on live channel, sync, edit or meeting chat paths, while the live DM and push paths clipped text to 4,000 bytes after verifying it.

**Fix.** One protocol limit of 64 KiB in Rust and Dart; signature verification fails a longer body, so every path drops it whole, and nothing clips any more.

**Test.** `message_over_the_size_limit_never_verifies`, `oversized_message_is_dropped_whole_on_every_path`, `push_dm_is_stored_whole_or_dropped_never_clipped`.

### HOL-SEC-012: Anyone in a server's room could make a member reveal who posts in any channel, restricted ones included, and stall its sync

**Severity:** Medium (Impact M, Exploitability H). **Class:** P. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Anyone with a server id, or the relay, learned the author list and latest post times of any channel, restricted ones included, and could stall a member's sync of it.

**Description.** Retired channel probe handlers stayed in the code. The response handler answered anyone, for any channel, with our per-author watermarks in the clear, and stamped the dedup that gates our real sync.

**Fix.** The probe message types and their handlers are deleted; such frames are refused at parse.

**Test.** `restricted_channel_history_and_files_never_reach_a_non_qualifier` (stranger section), `retired_channel_probes_are_refused_at_parse`.

### HOL-SEC-013: A decrypted payload that was not an envelope was shown as a DM with no signature and no block check

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Text of a friend's choosing, a blocked former friend's included, could appear as a DM with no signature.

**Description.** A decrypted Olm payload that did not parse as an envelope was shown as a legacy DM with no signature, block or revocation check.

**Fix.** Such a payload is logged and dropped, as on the push path.

**Test.** `a_dm_reaches_the_ui_only_after_its_signature_verifies`.

### HOL-SEC-014: A public channel served the text of deleted messages to any guest

**Severity:** Low (Impact L, Exploitability H). **Class:** P. **Fixed in:** 0.12.0. **Affected:** every release with public channels through 0.11.1.

**Impact.** Text an author deleted from a public channel stayed readable to any stranger browsing it as a guest.

**Description.** The page served to guests came from the members' history query, which keeps deleted rows as evidence.

**Fix.** The guest page query leaves deleted rows out; members' own sync is unchanged.

**Test.** `guest_pages_leave_deleted_messages_out`.

### HOL-SEC-015: Anyone in a server's room could fake typing and unread or mention badges in any channel

**Severity:** Low (Impact L, Exploitability H). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Anyone with a server id could fake typing indicators, unread counts and mention badges in any channel.

**Description.** The plaintext post hint and typing signals were never checked against the server or the channel's visibility, and typing from a blocked identity was shown.

**Fix.** One gate, `channel_signal_accepted`, requires a sender who passes the post gate for that channel and a channel we can see. The plaintext exposure of the hint was then closed by HOL-SEC-062 (the hint rides MLS).

**Test.** `authz_channel_signals_only_from_a_poster_about_a_channel_we_see`, `channel_ingest_gates_stay_wired`.

### HOL-SEC-016: A member who could not see a restricted voice channel could still take a seat in it and be dialed

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A member who could not see a restricted voice channel could take a seat in it, be dialled by every participant and receive their network addresses; the audio stayed under a key it did not hold.

**Description.** A voice join was checked for membership and channel type only.

**Fix.** Both join paths ask `voice_handler::voice_join_refusal`, which seats only a member who can see the channel.

**Test.** `authz_voice_seat_only_for_a_member_who_can_see_the_channel`, `channel_ingest_gates_stay_wired`.

### HOL-SEC-017: A server member or a meeting guest could be seated in the encryption group under someone else's name

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A member or meeting guest could hold an MLS leaf in the owner's or host's name, so group envelopes were attributed to that identity.

**Description.** The live KeyPackage path and the meeting knock seated whatever credential the package named.

**Fix.** Both refuse a package unless its credential names the sending device. The relay half of this class was closed by design D (HOL-SEC-041).

**Test.** `authz_key_package_must_name_its_sending_device`, `key_package_identity_reads_the_leaf_credential`.

### HOL-SEC-018: A member could pin a post below everything that followed it and post past slow mode

**Severity:** Low (Impact L, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A post could stay pinned below later messages, and slow mode could be bypassed.

**Description.** A message's signed timestamp was unbounded, and slow mode compared posts by those sender-chosen stamps.

**Fix.** A message dated more than ten minutes past our clock fails verification everywhere. Slow mode judges a fresh post by when it reached us.

**Test.** `message_dated_past_our_clock_never_verifies`, `slow_mode_judges_fresh_posts_by_our_clock`.

### HOL-SEC-019: An Olm peer could grow a server's op log without bound through a fallback nobody sends

**Severity:** Low (Impact L, Exploitability M). **Class:** A. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** An Olm peer could grow a server's op log with replayed copies of one signed op and be answered with the op log in plaintext.

**Description.** Three Olm CRDT arms that no client used still ingested ops and answered sync requests. A bug that was not a security flaw was fixed with it. At the 1,000-op cap new remote ops were never persisted.

**Fix.** The Olm CRDT arms are ignored, and `apply_op` reports whether an op was new.

**Test.** `authz_olm_carries_no_crdt_ingest`, `a_full_op_log_still_counts_new_ops`.

### HOL-SEC-020: A member could sign server ops whose clock names someone else, or a counter that wraps ours

**Severity:** Low (Impact L, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A member could sign ops whose clock names another identity, winning ties, and a counter at its ceiling wrapped a release build's clock.

**Description.** Ingest never compared an op's clock actor with its author, and the clock incremented its counter unchecked.

**Fix.** `verify_author` refuses a clock naming anyone but the author, and the clock moves to the next millisecond at the counter's ceiling.

**Test.** `ingest_rejects_a_clock_naming_another_author` (named `admit_remote_rejects_a_clock_naming_another_author` at the fix), `a_counter_at_its_ceiling_moves_the_clock_forward`.

### HOL-SEC-021: An Admin could make every member delete a server's files and message history

**Severity:** Medium (Impact H, Exploitability L). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** An Admin could make every member's retention sweep delete the server's files and message history.

**Description.** `ServerSettingChanged` accepted any key and value from anyone with Manage Server, retention included.

**Fix.** Retention policies and their stamps are Owner-only and take only the values the app offers; a reader treats any other value as keep everything.

**Test.** `authz_retention_is_owner_only_and_takes_only_app_values`, `a_value_the_app_does_not_offer_keeps_everything`.

### HOL-SEC-022: A friend or server member could replace or empty a file someone else sent

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A friend or member could replace the bytes behind someone else's attachment, even after download, or empty it, and the victim then served it onward.

**Description.** The file header's key registration and inline write accepted any sender, and an unused `FileChunk` envelope wrote chunks for any file with no check.

**Fix.** One gate, `file_header_refused`, runs first on every header arm. A header for a card we hold comes only from its owner or from the holder we asked. Finished files are immutable, and `FileChunk` is deleted.

**Test.** `authz_file_header_delivers_only_for_its_owner`, `file_header_gate_stays_wired`, `retired_file_chunk_is_refused_at_parse`.

### HOL-SEC-023: Any peer in a shared room could write into another sender's file stream, and fill our disk

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Any peer in a shared room could corrupt or take over a download in progress and write temp files without bound.

**Description.** Stream state was keyed by stream id alone and frames were written past the declared size, with no cap on open streams.

**Fix.** A stream belongs to the device that opened it, writes past its size drop it, and open streams are capped per peer and in total.

**Test.** `a_stream_belongs_to_the_peer_that_opened_it`.

### HOL-SEC-024: A server member could overwrite, relink and delete vault content, and make a download write outside its folder

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release with the vault through 0.11.1.

**Impact.** A server member could replace vault files with its own bytes for every member, relink others' file cards, wipe placements in another server, and make a download write outside its folder.

**Description.** Vault shard writes, manifests and deletes accepted any member, the rebuilt file was never compared with its content id, and a sender-chosen content id named the cache file.

**Fix.** One gate for shard writes, the rebuilt file must hash to its content id, a manifest lands only from its creator, one delete rule with Manage Server, and cache names keep only alphanumerics.

**Test.** `authz_shard_write_needs_a_member_and_a_shard_we_lack`, `authz_vault_manifest_lands_only_from_its_creator`, `vault_gates_stay_wired`, `a_key_holder_cannot_rebuild_other_content`, `cache_path_stays_inside_the_cache`, `delete_placement_test`.

### HOL-SEC-025: Members who cannot see a restricted channel received the keys to its files

**Severity:** High (Impact H, Exploitability H). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release with the vault through 0.11.1.

**Impact.** Every file posted in a restricted channel of a server with six or more members was readable by every member of the server.

**Description.** Such files also went to the vault, whose manifest (with the file key) went to the whole server group.

**Fix.** A file in a channel that uses a subgroup never enters the vault, and shards are served only to members who can read the file's channel.

**Test.** `authz_restricted_channel_file_never_enters_the_vault`, `vault_gates_stay_wired`.

### HOL-SEC-026: Any peer we shared a room with could join, steer or stop our recovery pool

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A peer sharing any room with us could join, steer or stop our recovery pool and make us stream shards to a peer it named.

**Description.** Recovery-pool frames were taken from any room.

**Fix.** A recovery frame counts only in the pool's own room, a transfer plan only from the elected coordinator, shards stream only to pool members, and an unused manifest-sync message is deleted.

**Test.** `authz_recovery_frames_count_only_from_the_pool_room`.

### HOL-SEC-027: A replayed share manifest stopped a seeder, and an early Have allocated half a gigabyte

**Severity:** Low (Impact L, Exploitability M). **Class:** A. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A replayed share manifest stopped a seeder and reset a download, and an early Have allocated half a gigabyte per forged sender.

**Description.** A share took its manifest again on every copy, and a Have was sized before any manifest existed.

**Fix.** A share takes its manifest once, and a Have is taken only against a known manifest's chunk count.

**Test.** `a_share_takes_its_manifest_once_and_haves_only_against_it`.

### HOL-SEC-028: One malformed frame from anyone on the internet stopped the relay and emptied its buffers

**Severity:** Critical (Impact H, Exploitability H). **Class:** A. **Fixed in:** Relay, 2026-09-27. **Affected:** the official relay and every relay build through 0.11.1.

**Impact.** One malformed frame from anyone on the internet stopped the relay and lost every RAM buffer, repeatably.

**Description.** The pre-auth path read the auth frame with a throwing JSON accessor and did not catch the exception, which unwound into the WebSocket library and ended the process; the restart snapshot runs only on a clean shutdown.

**Fix.** `parse_auth_frame` uses type-checked accessors only and refuses pre-auth frames over 16 KiB; auth and binary dispatch are wrapped so no client input can unwind into the library.

**Test.** Relay unit test `test_auth_frame.cpp` (every wrong-typed field, non-object, non-JSON and oversized frames refused without throwing).

### HOL-SEC-029: Anyone could cancel or pre-empt the destroy order waiting for a lost device

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0; relay 2026-09-27. **Affected:** the official relay until Sep 27, 2026; no released client used it.

**Impact.** The destroy order parked for a lost or stolen device could be replaced by junk or blocked for a year by one far-future deposit.

**Description.** Any account could deposit a kill signal for any device id, and a newer stamp replaced the waiting order whoever made it.

**Fix.** Each issuer holds its own slot per target, far-future stamps are refused, and the device acknowledges a refused signal by its stamp; a bare acknowledgment follows only a wipe.

**Test.** Relay unit test `test_kill_list.cpp` (block I2) and the client destroy tests.

### HOL-SEC-030: Anyone who knew a server id could flush its catch-up rings, and guests could post to them

**Severity:** Medium (Impact M, Exploitability H). **Class:** A. **Fixed in:** Relay, 2026-09-27. **Affected:** the official relay and every relay build through 0.11.1.

**Impact.** Anyone with a server id could flush its catch-up rings, and guest sockets could deposit frames and wake phones.

**Description.** Rings evicted first in, first out, and guest sockets were not limited on topic frames or JSON directs.

**Fix.** A full ring drops the oldest frame of the sender holding the most, and guests may not send topic frames or JSON directs.

**Test.** Relay unit test `test_ring_evict.cpp`.

### HOL-SEC-031: A revoked device could read its master's mailbox again after every relay restart

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** Relay, 2026-09-27. **Affected:** the official relay and every relay build through 0.11.1.

**Impact.** A revoked device could read its master's mailbox again after every relay restart.

**Description.** The relay's device-list version marks lived in RAM only and were not in the restart snapshot.

**Fix.** The marks ride the restart snapshot (codec version 3).

**Test.** Relay unit test `test_snapshot_codec.cpp`.

### HOL-SEC-032: A revoked device came back through the sibling proof and after a restart

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A revoked sibling was bound to our identity again and handed our friend list, servers and DM history, and any revoked device passed key exchange after a restart.

**Description.** The sibling proof bound a device before reading our own tombstones, and revocations lived in memory only.

**Fix.** `sibling_proof_refused` runs first, enforced revocations are persisted and warmed at every start, and key exchange refuses a revoked device.

**Test.** `authz_only_a_roster_member_gets_sibling_state`, `authz_a_removed_device_stays_refused_after_a_restart`.

### HOL-SEC-033: A carried device list was taken as its master even when it did not bind the sender

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A revoked device could join a server, plant a key bundle or decline a request in its former master's name.

**Description.** Three arms attributed a message to the carried list's master whatever the ingest decided, and dropped the revocations it reported.

**Fix.** Attribution comes only from an ingest that really bound the sender, and the arms enforce reported revocations; a source guard keeps the arms wired.

**Test.** `authz_a_carried_roster_attributes_only_a_member`, `carried_roster_arms_stay_wired`.

### HOL-SEC-035: The push path ignored blocks, key changes, the mention setting and who sent the wake

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release with push through 0.11.1.

**Impact.** On the push path a blocked person's DMs were stored and shown, key changes raised no notice, mentions-only channels showed every post, anyone could put banners naming themselves on the phone, and a push could make the phone join any server room.

**Description.** The push fetch process and the iOS extension never loaded the block list, skipped the Olm key pin, trusted the sender's mention flag, and joined the payload's server unchecked.

**Fix.** Every process that judges inbound frames warms blocks and revocations; key changes are recorded; mentions are judged from our own decryption; fallback banners name only known senders; wakes for servers we do not hold join nothing.

**Residual.** iOS shows the provider's alert before the extension runs unless Apple grants the notification filtering entitlement (requested, still pending).

**Test.** `authz_a_fresh_push_process_knows_our_blocks`, `authz_a_key_change_first_seen_by_push_is_recorded`, `authz_an_empty_wake_names_only_a_sender_we_know`, `authz_a_mentions_only_channel_shows_only_mentions_we_read`, `a_channel_wake_for_a_server_we_do_not_hold_joins_nothing`.

### HOL-SEC-036: Anyone could befriend us with an accept, and a block missed half the DM surface

**Severity:** High (Impact M-H, Exploitability H). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A stranger could become an accepted friend without consent, have its own request accepted in our name, and a blocked person could still edit, delete and react in our DMs.

**Description.** A `FriendAccept` was honoured with no friend row, or flipped an incoming request; the block was checked before a new device bound; DM changes had no block check.

**Fix.** An accept lands only on our own pending outgoing request; the block is checked again after binding; DM changes drop blocked senders.

**Test.** `authz_a_friend_accept_lands_only_on_a_request_we_sent`, `authz_a_blocked_friend_changes_nothing_in_our_dms`, `authz_a_blocked_identitys_unknown_device_is_dropped_once_its_roster_binds`.

### HOL-SEC-037: Call signals were bound by call id alone, and a share could be re-pointed by any participant

**Severity:** Medium (Impact M, Exploitability L-M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Anyone with a call id could end, answer or re-point another person's call; any participant could re-point our sibling's screen share; any identity with an Olm session could ring us.

**Description.** Call signals were matched by call id alone, ids came from a non-secure random source, and screen assignment origins were checked loosely.

**Fix.** Signals must come from the live call's peer, ids come from `Random.secure()`, origins are checked per direction, and only friends or our own devices ring us.

**Test.** `test/call_signal_sender_test.dart`, `authz_only_a_friend_or_our_own_device_rings_us`, `authz_a_share_is_assigned_by_its_originator_and_reported_to_its_owner`.

### HOL-SEC-038: Profile avatars were not checked against their signature, and stale or long profiles misbehaved

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** The relay could replace a contact's avatar, a replayed profile renamed a member everywhere, and non-Latin names failed their own signature.

**Description.** Avatar bytes were not compared with the signed hash, a refused stale profile still applied its side effects, and text was clipped in bytes before verification.

**Fix.** Bytes must hash to the signed avatar hash, a refused profile changes nothing, and one byte limit per field is refused whole on every path.

**Test.** `authz_an_incoming_profile_keeps_only_what_its_owner_signed`, `authz_profile_text_is_refused_whole_at_one_limit`.

### HOL-SEC-039: A replayed edit reverted text, and a replayed reaction came back

**Severity:** Low (Impact L, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A replayed edit reverted a message's text and a replayed reaction came back.

**Description.** The store applied any edit with different text and never read reaction removals.

**Fix.** An edit applies only when newer than the row's last edit, and an add no later than a recorded removal is refused.

**Test.** `authz_an_older_edit_never_reverts_a_newer_one`, `authz_a_removed_reaction_stays_removed`.

### HOL-SEC-040: Being in a room with us was enough for a data channel, a gossip seat and our voice presence

**Severity:** Medium (Impact M, Exploitability H). **Class:** P. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Our IP addresses reached anyone who could join a room with us, and non-members joined the gossip overlay and learned our voice channel.

**Description.** A finished key exchange opened a WebRTC data channel to any room peer, and gossip and voice presence followed room presence.

**Fix.** Data channels only with own devices, friends and co-members; gossip only with CRDT members; voice presence only to members who can see the channel.

**Test.** `authz_room_presence_alone_opens_no_channel_to_us`.

### HOL-SEC-041: An encryption-group seat proved nothing about who held it

**Severity:** Critical (Impact H, Exploitability H). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** The relay operator could seat itself in any server group, restricted channels included, and read every group-encrypted message and key; a member could appear as any identity.

**Description.** An MLS leaf was signed by a random per-install key with a self-chosen id, and KeyPackages were seated when the relay-stamped sender matched that id.

**Fix.** A leaf's signing key is the device's Ed25519 key and its credential carries the master's certificate for that device; every receiver judges a leaf from the leaf alone, unbound leaves are ignored, and existing groups rebind in place.

**Test.** `authz_no_one_seats_a_leaf_in_another_devices_name`, `a_leaf_is_bound_only_by_its_device_key_and_its_masters_certificate`, `a_copied_certificate_never_becomes_a_leaf`.

### HOL-SEC-042: Any member could evict members from an encryption group or add anyone to it

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Any member holding a leaf could evict other members, the owner included, or add outsiders to a server group or subgroup.

**Description.** A received commit was processed and merged in one step, with no look at who committed it or whom it changed.

**Fix.** Every commit is staged, judged against membership rules, and only then merged; uncertain cases are held up to 60 s and re-judged.

**Test.** `authz_a_member_cannot_evict_a_member_or_add_an_outsider`, the `commit_verdict` matrix.

### HOL-SEC-043: A Welcome from anyone replaced a working encryption group

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A member could move another member into a group of its own making, and anyone in a meeting room could cut a participant out.

**Description.** The Welcome handler dropped our group before parsing the Welcome and joined whatever it described; KeyPackages were minted for anyone.

**Fix.** Welcomes are staged and judged first, replacing a group only when we asked; KeyPackage requests are answered only to entitled members.

**Test.** `authz_a_welcome_never_replaces_a_group_unasked`, `authz_key_package_requests_need_a_member_who_may_repair`, `a_refused_welcome_replaces_nothing`.

### HOL-SEC-044: Any frame that failed to process made a member drop its encryption group

**Severity:** Medium (Impact M, Exploitability H). **Class:** A. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Anyone able to send into a server room, the relay included, could knock members out of the group repeatedly with garbage frames.

**Description.** Any commit or decrypt failure made the receiver drop its group and ask to be added again.

**Fix.** A group changes only on an authenticated event that passes our rules; failures send throttled epoch probes, and forks are detected by an epoch-authenticator digest and repaired in one commit.

**Test.** `authz_garbage_mls_frames_never_drop_a_group`, `a_same_epoch_fork_heals_through_the_probe`, `the_epoch_digest_tells_forks_apart`.

### HOL-SEC-045: Encrypted voice signaling was credited to whoever the relay named

**Severity:** Low (Impact L, Exploitability H). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** The relay could replay one member's voice signalling as another member's.

**Description.** Voice envelopes from a group were routed by the relay-stamped sender without comparing it with the encrypting leaf.

**Fix.** A voice envelope is dropped unless its leaf is the device the relay named.

**Test.** `authz_voice_frames_over_mls_come_from_their_leaf`.

### HOL-SEC-046: A joiner took its whole server state, owner included, from whoever answered

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A joiner's replica could name the attacker as Owner, refuse the real owner's ops from then on, and serve that view to later joiners.

**Description.** While a join was pending, a state snapshot from any sender was adopted whole.

**Fix.** Servers founded on 0.12 get a self-certifying id hashed from the owner and a nonce, and joiners build state from signed ops alone; older servers move to an owner-signed checkpoint and invite links pin the owner.

**Test.** `authz_a_joiner_takes_its_state_only_from_the_servers_anchor`, `authz_a_self_certifying_server_is_founded_only_by_its_key`, `authz_a_join_snapshot_needs_the_pinned_owner`.

### HOL-SEC-047: The relay could replay old server ops and pick each member's outcome by reordering

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** The relay or a peer keeping old ops could re-admit kicked members, reopen closed channels and choose each member's outcome by reordering.

**Description.** Ops were judged against arrival-time state in arrival order, and dedup covered only the newest 1,000 ops.

**Fix.** Server state is a pure function of the signed ops held, folded in HLC order with each op judged at its point (design E); logs are retained, and owners sign checkpoints.

**Test.** `authz_fold_state_does_not_depend_on_arrival_order`, `authz_a_replayed_old_op_never_undoes_a_later_one`, `a_checkpoint_keeps_what_its_owner_had_not_seen`.

### HOL-SEC-048: A member could backfill posts signed by someone who was never in the server

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A member could backfill posts signed by someone who was never in the server, shown as verified and spread by every receiver's sync.

**Description.** Backfill accepted any correctly signed post, and nothing recorded past membership.

**Fix.** Every state keeps a membership record (spans from admission to removal), and backfill drops posts whose author was not a member at the post's time.

**Test.** `authz_backfill_refuses_a_post_by_someone_never_a_member`, `the_membership_record_spans_admission_to_removal`.

### HOL-SEC-049: Any member could admit anyone past a ban, a private server or the Twitch gate

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release with join gates through 0.11.1.

**Impact.** Any member could admit a banned identity, or anyone into a private, full, owner-verified or Twitch-gated server.

**Description.** The join gates ran only on the honest admitter's path; receivers accepted any member's `MemberAdded`.

**Fix.** Every member re-checks the gates on the op at its point in the fold, including the joiner's Twitch credential copied into the op.

**Test.** `authz_a_member_cannot_admit_past_the_join_gates`, `authz_member_added_rechecks_the_join_gates`.

### HOL-SEC-050: Strangers, ex-members and device keys could author server ops

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Strangers' ops were persisted and re-flooded, and a revoked device kept its master's authority.

**Description.** `op_allowed` defaulted unknown authors to Member and resolved device ids to masters through the resolver.

**Fix.** An op's author acts by its own id and only while it is a current member.

**Test.** `authz_ops_need_a_member_author_acting_by_its_own_id`.

### HOL-SEC-051: An admin could demote, ban or mute the owner through a device id

**Severity:** Medium (Impact H, Exploitability L). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** An admin could demote, ban or mute the owner on replicas that had not yet learned the owner's device list.

**Description.** Role, ban and mute registers under an unresolved device id were later folded onto its master by timestamp.

**Fix.** Anchored servers never fold device-keyed registers; on legacy servers the fold only adopts and never lands on the owner or a moderator.

**Test.** `authz_device_registers_never_demote_ban_or_mute_the_owner_or_a_moderator`.

### HOL-SEC-052: Moderation edges skipped rank, and ownership could be minted or dropped

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Moderators lifted higher-ranked bans and mutes, admins rewrote the owner's nickname or granted bits they lacked, and an owner could leave a server ownerless.

**Description.** Several moderation edges checked no rank, and authoring used different rules from ingest.

**Fix.** Lifting needs the setter's rank, edits of others need to outrank them, permissions grant only held bits, the owner is fixed, and our own authoring passes `op_allowed`.

**Test.** `authz_moderation_edges_respect_rank`, `authz_the_owner_is_fixed`.

### HOL-SEC-053: Every plaintext frame was attributed to the sender the relay stamped

**Severity:** Critical (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** The relay could delete any server through its owner's own device, unfriend anyone, plant friends, kick members and answer data-channel offers with its own fingerprint.

**Description.** Every plaintext handler took the relay-stamped `from` as the sender; nothing bound a frame to its sender, room or recipient.

**Fix.** Every peer payload on the relay is sealed by the sending device over a domain tag, the room, the route, a time, a nonce and the body hash; every receiver opens it against the sender's key before reading. Several senderless legacy messages are deleted.

**Test.** `authz_the_relay_cannot_send_a_frame_in_a_members_name`, `authz_a_sealed_frame_cannot_be_moved_to_another_room_or_device`, `authz_the_relay_cannot_echo_a_devices_own_frame_back_to_it`, the `frame_auth` unit tests.

### HOL-SEC-054: Frames the relay held back or replayed were acted on again

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** The relay could ring a day-old call invite, tear down sessions with a repeated Olm frame, end new friendships with old removals and re-admit people with old join requests.

**Description.** Frames carried no trustworthy send time, and a repeated Olm frame triggered a session teardown.

**Fix.** Every message type is classed live-only or late-deliverable in one exhaustive list; live frames are refused after 300 s or on a repeated nonce, late frames are bounded by seal time, and sessions drop repeats before any teardown.

**Test.** `authz_a_live_frame_is_taken_once_and_only_while_fresh`, `authz_a_call_invite_held_back_by_the_relay_never_rings`, `authz_a_replayed_olm_frame_leaves_the_session_alone`, `authz_a_removal_older_than_the_friendship_is_ignored`, `authz_a_join_request_from_before_a_leave_never_readmits`, `authz_a_kick_from_before_a_rejoin_is_ignored`.

### HOL-SEC-055: Any holder of a server id was served the whole op log

**Severity:** Medium (Impact M, Exploitability H). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Anyone with a server id could read its members, roles, bans, restricted channel names, grants and Twitch credentials.

**Description.** The `SyncRequest` responder served the op log to any requester.

**Fix.** The op log goes only to a current member; a deleted server answers with only the deletion op.

**Test.** `authz_only_a_member_is_served_the_op_log`.

### HOL-SEC-056: A sibling's server announce reopened a server we already held

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Our copy of an older server could be replaced by another member's snapshot, owner included.

**Description.** A sibling's routine server announce ran the join flow for a server we already held, opening a window for an unpinned snapshot.

**Fix.** A held server gets only a list refresh, and a new server's pending join is pinned to the announcing device's anchor owner.

**Test.** `authz_a_sibling_announce_for_a_held_server_starts_no_join`.

### HOL-SEC-057: A full profile went to anyone who asked

**Severity:** Low (Impact M, Exploitability H). **Class:** P. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Strangers received our avatar, banner and showcase bytes and an oracle for whom we know.

**Description.** `ProfileRequest` answered anyone with the full profile, and cached third-party profiles were relayed to anyone.

**Fix.** A full profile goes only to own devices, friends, co-members and pending friends; a relayed profile only to a co-member of its subject.

**Test.** `authz_a_full_profile_goes_only_to_someone_we_know`.

### HOL-SEC-058: Screen-share audio played from any open data channel

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release with screen-share audio through 0.11.1.

**Impact.** A peer with an open data channel could inject audio heard as a sharer's.

**Description.** Share-audio callbacks ignored the sender.

**Fix.** A DM call plays share audio only from its peer while watching; a voice channel only from a sharer we watch.

**Test.** `test/share_audio_gate_test.dart` (mutation pass of four gates, each failed).

### HOL-SEC-060: Any holder of a file could answer for it with other bytes

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A holder of a file could make another person's attachment show content its author never sent.

**Description.** The message signature bound the file id but nothing about the file's content.

**Fix.** A 0.12 file id is SHA-256 over author, message id, size, content hash, name and extension, so the author's signature covers all of it; every header and card is checked against the id and every completion path hashes the bytes.

**Residual.** Files sent before 0.12 keep the old gates (AR-13).

**Test.** `authz_a_holder_cannot_substitute_a_files_bytes`, the `node/file_commit.rs` units, `authz_a_synced_card_cannot_relabel_a_committed_file`. Mutation pass 9/9.

### HOL-SEC-061: Anyone in a meeting's room could run its lobby and admit the knocker

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release with meetings, 0.8.0 to 0.11.1.

**Impact.** Anyone in a meeting's room could become its committer and SFrame source for a knocker, or deny, end and kick for the host.

**Description.** A meeting id named nobody, any bound leaf's Welcome was taken while knocking, host frames came from any sender, and knock proofs were replayable.

**Fix.** A meeting id hashes the host's master and a nonce, host frames and the admitting Welcome prove it, and a knock proves the code with an HMAC bound to the knocking device.

**Test.** `authz_only_the_host_a_meeting_id_names_runs_its_lobby`, `authz_a_knock_proves_its_code_only_for_its_own_device`, and the conference unit tests. Mutation pass 11/11.

### HOL-SEC-062: The relay read friend lists, server state, profiles and join requests

**Severity:** Medium (Impact M, Exploitability M). **Class:** P. **Fixed in:** 0.12.0 (e39ed7cb, c54bcbe9, 73591cbe, daa9917f, 54aef252, 7b3cb37f). **Affected:** every release through 0.11.1.

**Impact.** The relay read friend lists, server state, profiles, read positions, sync watermarks and join requests with their Twitch credentials; a removed member could answer a joiner.

**Description.** All of this rode plaintext frames the relay reads, and DM rooms were a hash of public ids.

**Fix.** The lane rule (`HavenMessage::lane`) decides what may ride a plaintext frame; everything else is carried in Olm or MLS. DM rooms derive from the masters' X25519 agreement, profiles go only to their audience, joins ride sealed boxes behind the join lock.

**Residual.** The relay still sees routing metadata (device ids, rooms, sizes, timing and a few routing fields), as claim C-24 allows.

**Test.** The `c24_*` wiretap tests, the `authz_*` join and profile tests and the `join_lock_*` tests in node/test_harness.rs, with the unit and relay `test_join_lock.cpp` tests. Mutation passes for every phase.

### HOL-SEC-063: A captured relay login opened an invisible socket in the device's name

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** the official relay and every relay build through 0.11.1.

**Impact.** A captured relay login could open an invisible socket in the device's name on another relay, take its room slots, drain its offline buffer and acknowledge its destroy orders.

**Description.** Logins signed a string that named no relay and carried no challenge, and fetch sockets could displace full sockets.

**Fix.** Auth v2 signs the relay's domain, a fresh nonce, the mode and the license key hash; fetch sockets never take a full socket's slot and are never listed.

**Test.** `auth_v2_message_matches_the_relays_pinned_vector`, `auth_domain_is_the_dialled_host_without_port`, `test_auth_message_format`, relay `test_auth_frame.cpp` (auth v2).

### HOL-SEC-064: A person's inbox room showed strangers their devices and when they were online

**Severity:** Medium (Impact M, Exploitability H). **Class:** P. **Fixed in:** 0.12.0. **Affected:** the official relay and every relay build through 0.11.1.

**Impact.** Anyone holding a master id learned a person's devices and when each was online.

**Description.** The relay showed every inbox joiner the room's roster and presence.

**Fix.** Only sockets proving they are the master's devices own the inbox and see each other; deposits reach every owner live.

**Residual.** The relay itself still sees which devices join an inbox.

**Test.** `authz_an_inbox_shows_its_devices_only_to_each_other`.

### HOL-SEC-065: Anyone in a server's room could stretch, stop or flood its catch-up rings

**Severity:** Medium (Impact M, Exploitability H). **Class:** A. **Fixed in:** 0.12.0. **Affected:** the official relay and every relay build through 0.11.1.

**Impact.** Anyone with a server id could stretch its ring retention to a week, stop its rings, or flood them.

**Description.** Ring control was authorised by room membership alone.

**Fix.** Ring control must be signed by the newest join lock's change key, eviction is by bytes, and per-room and per-device caps apply.

**Residual.** A legacy server's rings could be bound by a lock filed in another name (closed by HOL-SEC-071); many addresses can still churn the global cap.

**Test.** `authz_only_the_servers_authority_changes_its_rings`, `ring_control_payload_matches_the_relays_pinned_vector`, relay `test_ring_auth.cpp`.

### HOL-SEC-066: The client acted on values the relay chose

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** The relay could send our friend request to a master it chose, route call media through a TURN host it chose, name a person's device as forwarder, and stop the node with one reply.

**Description.** Nickname resolution, TURN URIs, the forwarder name and license refusals all rested on the relay's word.

**Fix.** Nickname claims are master-signed and a lookup sends nothing before the person confirms; TURN must name the relay's own host; known identities cannot be forwarders; only exact refusal codes count.

**Residual.** The forwarder pin trusts the first advertisement (AR-14).

**Test.** `authz_a_nickname_names_only_a_master_that_signed_for_it`, `authz_the_relay_cannot_name_a_known_person_as_its_forwarder`, `turn_uris_must_name_the_relay`, `only_the_relays_exact_codes_are_license_refusals`.

### HOL-SEC-067: The recovery pool's token rode in the room name the relay reads

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release with the recovery pool through 0.11.1.

**Impact.** The relay could join a deleted server's recovery pool and read or steer its transfers.

**Description.** The pool token rode in the room name, and pool frames were plaintext.

**Fix.** The room is named by a hash of the token, and pool frames are sealed under a token-derived key bound to room and sender.

**Test.** `authz_a_recovery_frame_counts_only_with_the_pool_token`, `c24_a_recovery_pool_shows_the_relay_neither_its_token_nor_its_frames`.

### HOL-SEC-068: Future stamps and replays undid read positions, emotes, reactions and link cards

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Read positions, personal emotes, reactions and link cards could be undone for good by future stamps or replays.

**Description.** Sibling-lane stamps had no ceiling, reaction removals had no ordering, and link cards were not ordered.

**Fix.** One ceiling, `frame_auth::stamp_ceiling` (300 s past the frame time), refuses or clamps stamps; removals delete only reactions added no later; live link cards apply only when newer than the row's last card.

**Residual.** Remote message timestamps and a stranger's `requested_at` stay unbounded; cards through sync backfill are unordered.

**Test.** `authz_a_sibling_lane_stamp_never_runs_ahead_of_its_frame`, `authz_a_replayed_public_unreaction_or_card_never_undoes_a_later_one`, `authz_an_old_unreaction_never_removes_a_later_re_add`, `authz_an_older_card_never_replaces_a_newer_one`. Mutation pass 10/10.

### HOL-SEC-069: One account could fill the relay's memory and crash it for everyone

**Severity:** High (Impact H, Exploitability H). **Class:** A. **Fixed in:** Relay, 2026-09-29. **Affected:** the official relay and every relay build through 0.11.1.

**Impact.** One free identity could fill the relay's memory and crash it, losing every RAM buffer.

**Description.** Join lock chains, topic subscriptions, push registrations and channel-push throttle entries had no bound on what one account could make them hold.

**Fix.** Byte budgets with fair-share eviction for locks and registrations, per-socket caps on subscriptions, validated tokens and platforms, and a cap on throttle entries per target.

**Residual.** The CPU cost of verifying a 256-link lock chain was left to phase G (the circuit breaker of HOL-SEC-183's commit, in shadow mode).

**Test.** Relay `test_join_lock` and the live probe; `test_snapshot_codec` (v6). All 13 relay suites passed on the VPS.

### HOL-SEC-070: Throwaway identities could push real entries out of the relay's tables

**Severity:** Medium (Impact M, Exploitability M). **Class:** A. **Fixed in:** Relay, 2026-09-29. **Affected:** the official relay and every relay build through 0.11.1.

**Impact.** Throwaway identities could push real offline messages, catch-up rings, parked joins and destroy orders out of the relay's tables.

**Description.** Every full relay table evicted by age or by identity, and identities are free.

**Fix.** Every table a stranger can fill charges each entry to the writer's hashed address share and evicts from the heaviest share (`fair_share.h`); nothing refuses and nothing is rate limited.

**Residual.** An attacker holding many address blocks can still churn the caches, without reading, forging or blocking anything.

**Test.** Relay `test_fair_share`, `test_kill_list`, `test_relay_validators`, `test_ring_evict`, `test_join_lock`. An ASan run of these tests caught a use-after-free in the new eviction before deploy.

### HOL-SEC-071: A legacy server's catch-up rings went to whoever signed for them first

**Severity:** Low (Impact L, Exploitability M). **Class:** A. **Fixed in:** 0.12.0; relay 2026-09-29. **Affected:** the official relay until Sep 29, 2026; no released client used it.

**Impact.** A pre-0.12 server's relay catch-up could be stopped or stretched by whoever signed for its rings first.

**Description.** A 32-hex server id names no owner, and the relay kept one ring set per room bound to the first signer.

**Fix.** A legacy server's ring topics carry the owner, and signed control reaches only that owner's topics.

**Residual.** A joiner whose invite has no `owner=` uses plain topics, so its parked join is not seen (AR-10 territory).

**Test.** `authz_a_legacy_servers_rings_follow_its_owner_not_the_first_signer`, `a_legacy_servers_topics_carry_its_owner`, `a_legacy_control_reaches_only_its_owners_topics`, relay `test_ring_auth`.

### HOL-SEC-072: The relay read meeting knocks, lobby frames and the host

**Severity:** Medium (Impact M, Exploitability H). **Class:** P. **Fixed in:** 0.12.0. **Affected:** every release with meetings, 0.8.0 to 0.11.1.

**Impact.** The relay read meeting knockers' names and credentials, the host's name, and enough to identify the host.

**Description.** Knocks, lobby and host frames and the meeting Welcome rode frames the relay reads.

**Fix.** Meeting links carry a key, and every meeting-lane frame rides `MeetingSealed` under a key derived from it, bound to room and sender.

**Residual.** The relay still sees the meeting's room, who sits in it and when.

**Test.** `c24_a_meeting_shows_the_relay_no_name_and_no_host`, `authz_a_meeting_frame_counts_only_under_its_link_key`, `a_meeting_frame_opens_only_under_its_key_in_its_room_for_its_sender`.

### HOL-SEC-073: The relay, push sender and forwarder ran as an account with root

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** Relay host, 2026-09-30. **Affected:** the official relay box before Sep 30, 2026.

**Impact.** One memory-safety bug in the relay or its sibling services would have given root on the relay box, with the TLS key, the TURN secret and the push credential.

**Description.** The relay, push sender and forwarder ran unsandboxed as an account with passwordless sudo, the relay binary was writable by that account, and an abandoned proxy still listened.

**Fix.** Each service runs as its own account from root-owned binaries in a full systemd sandbox (exposure scores 1.1 to 1.4), denied system calls return EPERM, and the proxy is removed.

**Residual.** The admin account keeps sudo behind SSH keys; a kernel bug reachable through the allowed calls would still escape.

**Test.** `relay-uws/deploy/check-host.sh`, which fails on a unit shaped like the old one; a canary run and production restored every buffer.

### HOL-SEC-074: Every local account could read the relay's TLS key and secrets

**Severity:** Medium (Impact H, Exploitability L). **Class:** C. **Fixed in:** Relay host, 2026-09-30. **Affected:** the official relay box before Sep 30, 2026, and self-hosted relays.

**Impact.** Any local account on the relay box could read the TLS private key and the service secrets.

**Description.** A renewal hook made private keys world-readable, secrets sat in `Environment=` lines readable through `systemctl show`, and coturn's secret was on its command line.

**Fix.** Keys are group-readable only by their services, secrets live in root-only environment files or `LoadCredential=`, and coturn reads its secret from a private file.

**Test.** `check-host.sh` (Secrets and Private keys sections).

### HOL-SEC-075: Push token prefixes and client addresses were written to the relay's disk

**Severity:** Medium (Impact M, Exploitability M). **Class:** P. **Fixed in:** Relay host, 2026-09-30. **Affected:** the official relay box before Sep 30, 2026.

**Impact.** Push token prefixes, client addresses and share activity were written to the relay's disk, against the privacy policy.

**Description.** rsyslog copied service journal lines to disk, the firewall logged client addresses, and the forwarder and a proxy kept their own logs.

**Fix.** rsyslog drops every `hollow-*` program, firewall logging is off, the headless forwarder opens no log file, and old lines were scrubbed.

**Residual.** `auth.log` keeps SSH attempts (needed by fail2ban); sysstat keeps whole-box totals only.

**Test.** `check-host.sh` (Disk section), `the_headless_forwarder_opens_no_log_file`.

### HOL-SEC-076: The recovery phrase and the device's Olm and MLS state rode every backup and link snapshot

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Every backup and link snapshot carried the recovery phrase and the device's live Olm and MLS state.

**Description.** The phrase was stored in the database and copied whole into every snapshot, with the Olm account and sessions.

**Fix.** The phrase is never stored (shown once, checked, forgotten); snapshots export a scrubbed database and every import clears device secrets so each device mints its own.

**Residual.** Whoever reads the phrase on paper is the identity (AR-15).

**Test.** `snapshots_leave_device_secrets_behind_both_ways`, `dialogs_batch1_test` (the two-step phrase dialog).

### HOL-SEC-077: A stolen device or a leaked backup held the identity for good

**Severity:** Critical (Impact H, Exploitability H). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A stolen usable device or a leaked backup held the identity for good, able to remove the owner's real devices and order wipes.

**Description.** Every device holds the master key, and the master key was the authority over the device list.

**Fix.** Design ID-1 makes the roster of self-verifying statements the authority, rooted in a recovery phrase no device stores; the master key admits nothing, restored backups wait seven quiet days unless approved, removed devices lock and erase, and remote destroy needs the phrase.

**Residual.** Recorded as AR-15, which covers legacy identities until the phrase is confirmed, first contact after a forged recovery key, and the fact that whoever holds the phrase is the identity.

**Test.** `authz_a_stolen_backup_is_never_a_member_until_approved`, `authz_the_phrase_takes_the_identity_back_from_a_stolen_device`, `authz_a_destroy_order_needs_the_phrase`, `a_restored_device_matures_at_a_contact_after_seven_quiet_days`. Mutation pass 22/22.

### HOL-SEC-078: The relay let a master-key holder read a protected identity's inbox and lock its devices out

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.12.0; relay 2026-10-02. **Affected:** the official relay and every relay build through 0.11.1.

**Impact.** A master-key holder could read a protected identity's inbox and lock its real devices out of their own mailbox.

**Description.** The relay gave inbox ownership to any master-signed device list naming the socket, and kept the highest list version, so a forged huge version locked the owner out.

**Fix.** Design ID-1R makes the relay fold every roster shown for an identity with the apps' own rules (`relay-uws/src/roster.h`, checked against vectors the Rust code writes) and own the inbox only for a member.

**Residual.** After a relay box reboot the first roster shown sets the recovery key there (AR-15).

**Test.** `authz_the_master_key_alone_never_owns_a_protected_inbox`, `authz_a_removed_device_loses_the_inbox_at_once`, `mailbox_requires_a_roster_that_counts_the_device`, relay `test_roster.cpp` (117 vectors).

### HOL-SEC-082: A recovery did not restart a restored backup's seven days

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0; relay 2026-10-02. **Affected:** the official relay until Oct 2, 2026; no released client used it.

**Impact.** A backup the phrase had cut off joined again at once at every contact and the relay.

**Description.** A pending join's first sight was kept per device across bases, so after a recovery the old seven days still counted.

**Fix.** First sight is kept per base in the apps and at the relay; a recovery restarts every waiting device's seven days.

**Test.** `authz_a_backup_left_out_by_a_recovery_waits_again_in_the_new_base`, relay vector `a-recovery-restarts-the-clock`, `a_waiting_backup_asks_again_when_the_wait_is_turned_off`.

### HOL-SEC-083: The master key alone could act as the bare master id

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A master-key holder logged in as the bare master id was treated as one of the identity's devices, served its DM history, friends and servers, and taken as the owner by contacts.

**Description.** The resolver mapped a master id to itself, so every "is this our device" check accepted the bare master id.

**Fix.** A master id is a device only when the roster held for it counts it; frames from a bare master id are dropped everywhere except the roster notice.

**Test.** `authz_the_master_key_alone_never_speaks_as_the_bare_master_id`, `authz_a_master_id_is_a_device_only_while_its_roster_counts_it`, `bare_master_gates_stay_wired`. Mutation pass 24/24.

### HOL-SEC-085: Any server member could make us forward a file to its gossip neighbours

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release with the gossip file push through 0.11.1.

**Impact.** Any member of a larger server could make us forward a file's ciphertext from another conversation to its gossip neighbours.

**Description.** A `BroadcastMeta` envelope bound nothing, and the gossip file relay it armed never worked for honest use.

**Fix.** The gossip file relay is deleted.

**Test.** `a_broadcast_meta_envelope_arms_nothing`.

### HOL-SEC-086: A push wake from anyone moved the live Android node into a room with them

**Severity:** Low (Impact L, Exploitability M). **Class:** P. **Fixed in:** 0.12.0. **Affected:** every Android release with DM push wakes through 0.11.1.

**Impact.** A push wake naming a stranger made an Android phone join a room with that stranger, revealing it online.

**Description.** The DM wake's named sender was never checked before the room join.

**Fix.** One gate, `fetch::dm_wake_room`, joins a room only with ourselves or an unblocked friend.

**Test.** `a_dm_wake_from_a_stranger_joins_nothing`, `a_dm_wake_names_only_ourselves_or_a_friend`.

### HOL-SEC-087: A blocked friend could still pull our DM history

**Severity:** Low (Impact L, Exploitability H). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release with blocking through 0.11.1.

**Impact.** A blocked friend could still pull our whole conversation with it.

**Description.** The DM sync responder did not check the block list.

**Fix.** The responder refuses a blocked identity before reading the store.

**Test.** `authz_a_blocked_friend_pulls_no_dm_history`.

### HOL-SEC-089: A frame that failed to decrypt made us send its sender what we hold

**Severity:** Low (Impact L, Exploitability H). **Class:** P. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Anyone in a server's room could learn which ops and messages we hold.

**Description.** After an undecryptable MLS frame we asked its sender to sync, without checking the sender.

**Fix.** Sync requests go only to a member device, and a channel's only to a member who can read it.

**Test.** `authz_a_frame_that_fails_to_decrypt_asks_only_a_member_to_sync`.

### HOL-SEC-090: Every server member learned who sat in a restricted voice channel

**Severity:** Low (Impact L, Exploitability H). **Class:** P. **Fixed in:** 0.12.0. **Affected:** every release with restricted voice channels through 0.11.1.

**Impact.** Every member learned who sat, muted, shared or recorded in a restricted voice channel.

**Description.** Voice presence and state rode the server-wide group and an Olm copy to every member.

**Fix.** A restricted voice channel's presence and state ride its own subgroup, and the Olm copy goes only to members who can see it.

**Test.** `restricted_voice_presence_reaches_only_its_viewers`.

### HOL-SEC-091: Anyone holding a server id saw who was in its room and when

**Severity:** Medium (Impact M, Exploitability H). **Class:** P. **Fixed in:** 0.12.0. **Affected:** every release and relay build through 0.11.1.

**Impact.** Anyone holding a server id saw every online member device, each join and leave and every broadcast's sender, linkable across servers.

**Description.** Joining a server's relay room took only an authenticated socket.

**Fix.** Where a server's join lock is on the relay, only a socket proving the newest door (an HMAC under X25519 of the door and the relay key, bound to the auth nonce) sees the room; a lock move keeps provers for 60 s and stale members ask for the door.

**Residual.** Recorded as AR-16, which covers open invites, a device id someone already knows, the 60 s grace, and legacy servers and meetings, which are unchanged.

**Test.** `authz_an_outsider_holding_a_server_id_sees_nobody_in_its_room`, `authz_a_removed_member_stops_seeing_the_room_once_the_lock_moves`, `door_proof_matches_the_relays_pinned_vector`, relay `test_door_room`.

### HOL-SEC-092: Any member could list anyone as a member of a server

**Severity:** Low (Impact L, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A member could list any identity as a member of a server on every replica.

**Description.** `MemberAdded` named its target by id alone, with no proof the target asked.

**Fix.** The joiner signs an ask with its master key, the admitting op carries it, and each ask admits once.

**Test.** `authz_member_added_names_only_someone_who_asked`, `authz_a_member_lists_only_someone_who_asked_to_join`.

### HOL-SEC-094: A channel restricted after it was public stayed public

**Severity:** Medium (Impact M, Exploitability H). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release with public channels through 0.11.1.

**Impact.** Posts in a channel the admins had restricted went out unencrypted, readable by the relay and guests.

**Description.** Restricting a public channel left its public flag set.

**Fix.** A restricted channel is never public, restricting clears the flag for good, and an op flagging a restricted channel public is refused.

**Test.** `authz_a_restricted_channel_is_never_public`, `authz_a_hidden_channel_never_shows_to_a_guest`.

### HOL-SEC-095: A guest stored public posts unjudged and showed names any member chose

**Severity:** Low (Impact L, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release with public channels through 0.11.1.

**Impact.** A guest stored public posts unjudged in its database and showed author names any member chose.

**Description.** Guest posts went through the member ingest with no server state, and answering members named authors freely.

**Fix.** Guest posts live only in memory while browsing, and authors show only by their own master-signed card.

**Test.** `a_guest_store_lives_in_memory_only_while_held`, `authz_a_guest_keeps_public_posts_in_memory_only`, `authz_a_guest_shows_an_author_only_by_its_own_card`.

### HOL-SEC-096: Junk from a few addresses could push a lost device's destroy order out

**Severity:** Medium (Impact H, Exploitability L). **Class:** C. **Fixed in:** 0.12.0; relay 2026-10-03. **Affected:** the official relay until Oct 3, 2026; no released client used it.

**Impact.** Junk deposits from a few address blocks could evict the destroy order parked for a stolen device.

**Description.** A target held at most eight issuer slots with fair-share eviction, and an acknowledgment named only a stamp.

**Fix.** The relay reads a parked order and keeps a phrase-proven one in its own slot that opaque deposits never reach; acknowledgments name issuer and stamp.

**Residual.** Recorded as AR-18, which covers identities with no recovery key yet and attackers holding many address blocks.

**Test.** Relay `test_kill_list`, `test_kill_order` (30 shared vectors), `a_kill_signal_keeps_its_issuer_for_the_ack`, `authz_turning_away_junk_that_shares_an_orders_stamp_keeps_the_order`. Mutation pass 23/24 (one equivalent).

### HOL-SEC-097: A kick notice made a member drop a server with no removal behind it

**Severity:** Low (Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A moderator could silently eject a member from a server that every other replica still listed.

**Description.** The kicked member acted on a bare kick notice with no signed removal behind it.

**Fix.** The notice carries the removal or ban op, which enters through the one remote ingest; a ban of us now tears down like a removal.

**Residual.** A member offline during the kick learns it later (HOL-SEC-114).

**Test.** `authz_a_kick_notice_without_its_removal_op_is_ignored`, `authz_a_kick_from_before_a_rejoin_is_ignored`, `a_ban_of_us_heard_as_an_op_leaves_the_server`.

### HOL-SEC-098: A channel id could name the join ring or break every ring of a server

**Severity:** Low (Exploitability M). **Class:** A. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A member with channel rights could break every catch-up ring of a server.

**Description.** `ChannelAdded` took any string, including the join ring's topic and shapes the relay refuses.

**Fix.** A channel id must be 1 to 64 bytes of `[A-Za-z0-9_-]` on authoring, ingest, snapshots and checkpoints.

**Test.** `authz_channel_added_needs_a_channel_id_shape`.

### HOL-SEC-099: Rust took any string as a server id

**Severity:** Low (Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Hardening. Malformed server ids could be read as channel subgroups or start a server join for a meeting id.

**Description.** Only the Dart link parser checked a server id's shape.

**Fix.** Rust accepts only 40 or 32 lowercase hex server ids at every entry, and every inbound MLS frame is shape-checked at dispatch.

**Test.** `a_server_id_is_32_or_40_lowercase_hex`, `an_mls_frame_names_a_group_only_by_real_ids`, `join_with_a_malformed_server_id_starts_nothing`.

### HOL-SEC-100: A removed author could still rewrite and re-card its old posts

**Severity:** Low (Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A kicked or banned author could keep rewriting and re-carding its old posts.

**Description.** Live edits and cards checked only the mute flag.

**Fix.** One ladder, `live_channel_change_refusal` (member, can see, not muted), judges every live edit, card and reaction.

**Test.** `authz_a_removed_author_no_longer_edits_or_recards_live`.

### HOL-SEC-101: Reactions skipped channel visibility live and membership in backfill

**Severity:** Low (Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Members who cannot see a channel, and never-members through sync, could attach reactions to its posts.

**Description.** Live reactions skipped visibility, and sync batches never checked reactors.

**Fix.** Live reactions take the change ladder; batches keep a reaction only if its reactor was a member at its time; DM sync keeps only the two parties' reactions.

**Residual.** A backfilled reaction's time is the reactor's claim (as AR-11).

**Test.** `authz_a_reaction_needs_a_reactor_who_can_see_the_channel`, `authz_a_synced_dm_reaction_comes_only_from_a_party`, `authz_backfill_drops_a_reaction_by_a_never_member`.

### HOL-SEC-102: A stream could declare any size and get a temp file for it

**Severity:** Medium (Exploitability M). **Class:** A. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A room peer could fill the receiver's disk with streams nobody asked for.

**Description.** The stream lane trusted a stream's declared size.

**Fix.** A new stream must fit a ceiling set by what we expect of it before a temp file exists.

**Test.** `a_stream_cannot_declare_past_its_ceiling`, `a_stream_ceiling_follows_the_header_the_ask_or_the_link`.

### HOL-SEC-103: Completed streams with no header parked without a limit

**Severity:** Medium (Exploitability M). **Class:** A. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A room peer could bypass the per-sender stream cap and pile up temp files.

**Description.** Streams completed before their header were parked with no limit.

**Fix.** Early streams are capped per sender and in total, and a flood evicts only its own.

**Test.** `early_streams_cap_each_sender_and_evict_its_own_oldest`.

### HOL-SEC-104: A streamed vault shard bypassed our storage pledge

**Severity:** Low (Exploitability M). **Class:** A. **Fixed in:** 0.12.0. **Affected:** every release with the vault through 0.11.1.

**Impact.** A member could make us store more vault data than we pledged.

**Description.** A streamed shard was judged against the pledge as one byte.

**Fix.** Completion re-judges the real size with `pledge_refused`.

**Test.** `pledge_refused_counts_the_real_size`, `vault_gates_stay_wired`.

### HOL-SEC-105: An unasked shard answer blocked a vault download for good

**Severity:** Medium (Exploitability M). **Class:** A. **Fixed in:** 0.12.0. **Affected:** every release with the vault through 0.11.1.

**Impact.** A member could make vault content impossible for us to rebuild.

**Description.** Any member could answer a shard pull we never made, and a held shard is never replaced.

**Fix.** Every pull records the device asked, and only its answer is taken, once.

**Residual.** Unasked stores remain possible by design; HOL-SEC-117 handles bad copies.

**Test.** `an_unasked_shard_response_is_dropped`, `vault_gates_stay_wired`.

### HOL-SEC-106: A recovery plan's content id reached a temp path unchecked

**Severity:** Low (Exploitability L). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release with the vault through 0.11.1.

**Impact.** A shard temp file was named from a sender-chosen string.

**Description.** The recovery plan built temp names from content ids that shard writes never shape-checked.

**Fix.** Shard writes take only 64-hex content ids, and temp names come from the hashed shard key.

**Test.** `authz_shard_write_needs_a_member_and_a_shard_we_lack` (extended).

### HOL-SEC-107: The push process had no file header size cap

**Severity:** Low (Exploitability L). **Class:** A. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A friend could make the push process write a large file and decode inline bytes before any check.

**Description.** The push fetch process had no copy of the file header size cap.

**Fix.** One gate, `header_size_refused`, serves every header arm and judges inline bytes before decoding.

**Test.** `fetch_refuses_a_dm_header_over_the_send_limit`, `header_size_gate_judges_inline_bytes_before_decoding`.

### HOL-SEC-108: Data channel answers paired with our offer by connection id alone

**Severity:** Low (Exploitability L). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** The relay with an identity of its own could answer our data channel offer; the channel's payloads kept their own end-to-end encryption.

**Description.** Answers and ICE were paired by a non-secure connection id alone.

**Fix.** A signal pairs only with a connection of its sender's identity, early ICE is queued per identity, and ids come from `Random.secure()`.

**Test.** `test/rtc_signal_pairing_test.dart` (three cases, all failed before).

### HOL-SEC-110: Voice channel SDP and ICE over Olm had no signal rate limit

**Severity:** Low (Exploitability M). **Class:** A. **Fixed in:** 0.12.0. **Affected:** every release with voice channels through 0.11.1.

**Impact.** A voice participant could flood targeted signals limited only by the general frame bucket.

**Description.** Only the MLS arm charged the voice signal bucket; targeted signals ride Olm.

**Fix.** One predicate feeds both the MLS and a new Olm guard.

**Test.** `authz_a_vc_signal_flood_over_olm_is_rate_limited`, `is_vc_signal_covers_every_voice_channel_envelope`.

### HOL-SEC-111: A key request from anyone minted a fresh one-time key

**Severity:** Low (Exploitability H). **Class:** A. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Any device id could make us mint one-time keys without limit, pushing out the key a friend request carries.

**Description.** Each signed KeyRequest from an unknown device minted a fresh one-time key.

**Fix.** Each requesting device holds one slot whose key is re-sent until spent; 256 slots, persisted with the account.

**Test.** `a_key_request_flood_never_spends_a_carried_key`, `one_requester_holds_one_key_across_repeats`, `authz_one_device_holds_one_of_our_one_time_keys`. Mutation pass 9/9.

### HOL-SEC-112: A friend request from before a removal came back

**Severity:** Low (Exploitability L). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A removed friend could reappear as a pending request or as a friend.

**Description.** A friend request had no bound against a later end of the friendship.

**Fix.** The arm refuses revoked senders, caps the stamp at the seal, and drops a request made before the friendship last ended.

**Residual.** A friend whose clock runs more than five minutes behind loses a re-request sent right after a removal.

**Test.** `authz_a_friend_request_from_before_a_removal_never_returns`, `a_removal_bounds_only_what_was_made_before_it`.

### HOL-SEC-113: A sibling that missed a removal brought the friend back

**Severity:** Low (Exploitability L). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A sibling that missed a removal brought the friend back as accepted.

**Description.** The removal tombstone was written and never read.

**Fix.** The friend list arm skips an entry whose request predates the friendship's recorded end.

**Test.** `authz_a_stale_siblings_friend_list_never_brings_back_a_removed_friend`.

### HOL-SEC-115: A friend removal reached only the device it happened on

**Severity:** Medium (Exploitability L). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A removed friend kept friend access (full profile, DMs) on our other devices.

**Description.** A removal changed only the device it happened on, and the sibling friend list carried accepted friends only.

**Fix.** Removals ride the sibling friend list in their own field, taken only from a roster-counted, unrevoked device of ours.

**Residual.** A legacy tombstone with no time is never shared.

**Test.** `authz_a_removal_reaches_an_online_sibling_and_never_undoes_a_readd`, `a_removal_reaches_a_sibling_that_was_away`, `authz_only_our_own_device_tells_us_a_friendship_ended`. Mutation pass 11/11.

### HOL-SEC-116: The Dart data channel receiver trusted every stream's size and sender

**Severity:** Medium (Exploitability M). **Class:** A. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A data channel peer could fill the receiver's disk or spoil another peer's transfer.

**Description.** The Dart data channel receiver trusted every stream's declared size and sender.

**Fix.** A first frame is judged against Rust's ceilings, a stream is extended only by its opener, and open streams are capped per connection and in total.

**Residual.** A co-member who knows a file id can open it first and hold it for 10 s.

**Test.** `test/rtc_stream_intake_test.dart` (five cases, all failed before). Mutation pass 15/15.

### HOL-SEC-117: A planted or wrong vault shard blocked a download for good

**Severity:** Medium (Exploitability M). **Class:** A. **Fixed in:** 0.12.0. **Affected:** every release with the vault through 0.11.1.

**Impact.** A member could block a vault download for good by planting a wrong shard.

**Description.** Held shards are never replaced and nothing removed a bad copy after a failed rebuild.

**Fix.** The creator's manifest pins each shard's hash; contradicted copies are refused and deleted, and a holder that answered wrongly is not asked again.

**Residual.** Older manifests carry no hashes; the first manifest for a content id still won (AR-20, closed in 0.15.3 with HOL-SEC-328).

**Test.** `a_planted_vault_shard_is_dropped_and_the_real_one_pulled`, `a_holder_that_answers_with_a_wrong_shard_is_not_asked_again`, `a_shard_must_be_the_one_its_manifest_names`. Mutation passes 19/19 and 14/14.

### HOL-SEC-118: Olm channel changes for a server we no longer hold were applied

**Severity:** Low (Impact L, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Any device holding an Olm session with us could attach reactions to rows of a server we had left.

**Description.** Olm change arms passed a missing server state to handlers that read it as nothing to judge.

**Fix.** Every Olm channel change arm refuses a server we hold no state for.

**Test.** `authz_olm_channel_changes_need_a_server_we_hold`.

### HOL-SEC-119: A channel delete or a refused reaction reached the screen unchecked

**Severity:** Info (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A delete or a refused reaction could show on screen until the next reload; nothing was stored.

**Description.** The delete event was emitted outside the store transaction, and reaction events were emitted whether stored or not.

**Fix.** Events follow only a stored change.

**Test.** `authz_a_channel_change_reaches_dart_only_once_stored`.

### HOL-SEC-120: Leaving a voice channel while watching a share kept our forwarding offer

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.12.0. **Affected:** 0.7.0 to 0.11.1.

**Impact.** A sharer we once watched could keep using our upload after we left the voice channel.

**Description.** Our leave handler cleared watched shares before the teardown read them, and a racing second teardown skipped cleanup.

**Fix.** One call teardown runs at a time, reads watched shares first, and guards each phase.

**Test.** `test/vc_leave_teardown_test.dart` (seven tests). Mutation pass 9/9.

### HOL-SEC-121: A member back from away answered a removed joiner's old parked ask

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release with parked joins through 0.11.1.

**Impact.** A member back from away could briefly re-admit a joiner that had since been kicked or banned.

**Description.** The relay replayed a join ring oldest first with no end mark, so an old parked ask looked fresh to a member that missed its verdict.

**Fix.** A member holds join asks until its ring replay ends (a new relay end mark) and a member's nonce-echoed sync answers, at most 10 s, and answers nothing while the relay hides it.

**Residual.** A member alone in the room judges with what the ring gave it; other members' folds refuse the double admission (HOL-SEC-092).

**Test.** `authz_a_member_back_from_away_gives_a_kicked_joiners_old_ask_nothing`, `authz_a_member_back_from_away_gives_a_banned_joiners_old_ask_nothing`, `authz_a_member_back_hidden_answers_no_direct_ask`, relay `test_catchup_end_mark`. Mutation passes 35/35 and 5/5.

### HOL-SEC-124: A re-sealed MLS commit or Welcome made us send what we hold

**Severity:** Low (Impact L, Exploitability M). **Class:** P. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Whoever re-sealed a genuine commit or Welcome to us learned which ops and messages we hold.

**Description.** The follow-up sync went to the frame's sealer, which nothing tied to the committing leaf.

**Fix.** Syncs go to the committing leaf's own member device, or to a sender `sync_partner` admits.

**Test.** `authz_a_held_commit_asks_only_a_member_to_sync`, `authz_a_welcome_asks_only_a_member_to_sync`.

### HOL-SEC-126: Anyone could see who used a media forwarder and when

**Severity:** Medium (Impact M, Exploitability H). **Class:** P. **Fixed in:** Relay, 2026-10-04. **Affected:** the official relay and every relay build through 0.11.1.

**Impact.** Anyone who knew a forwarder's id saw every sharer and viewer using it, across servers and over time.

**Description.** The relay treated `fwd:{X}` rooms like any other room.

**Fix.** Every member of a forwarder room is paired with the forwarder alone (`fwd_room.h`); no other member sees or reaches another.

**Residual.** The forwarder itself sees everyone using it, by design.

**Test.** Relay `test_relay_live` forwarder section and `test_fwd_room`; harness `authz_a_stranger_in_a_forwarder_room_meets_only_the_forwarder`. Mutation pass 21/21.

### HOL-SEC-128: One join frame from any identity crashed the relay and lost every buffer

**Severity:** High (Impact H, Exploitability H). **Class:** A. **Fixed in:** Relay, 2026-10-04. **Affected:** the official relay and every relay build through 0.11.1.

**Impact.** One join frame from any identity crashed the relay and lost every RAM buffer.

**Description.** The relay re-serialised a client's nested JSON recursively, so a frame nested about 200,000 levels deep overflowed the stack.

**Fix.** Every client JSON enters only through `client_json::parse`, which refuses nesting deeper than 32 before parsing.

**Test.** Relay `test_deep_json`, `test_client_json.cpp`, depth checks in `test_auth_frame.cpp` and `test_kill_order.cpp`. Mutation pass 9/9.

### HOL-SEC-129: A device-link code, a backup file or an archive from someone else could write files anywhere the user can

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A link code, backup file or archive from someone else could write files anywhere the user can, which on a desktop leads to code execution.

**Description.** Snapshot and archive import wrote zip entries to paths built from raw entry names.

**Fix.** Entries are read only through `enclosed_name()` against an allowlist with a size budget, checked before anything is written; the updater refuses non-plain names.

**Test.** `a_snapshot_lands_only_what_a_snapshot_holds`, `a_snapshot_that_unpacks_past_its_size_is_refused`, `an_archive_lands_attachments_only_in_its_own_folder`, `rejects_absolute_entries`. Mutation pass 34/37 (three layered survivors).

### HOL-SEC-130: A restored backup the owner refused gained the power to remove every owner device by waiting seven days

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0; relay 2026-10-04. **Affected:** the official relay until Oct 4, 2026; no released client used it.

**Impact.** A restored backup the owner refused could, after seven days, remove every owner device.

**Description.** A refused pending join still matured and gained removal power.

**Fix.** A pending join removed by a device that belongs without waiting never matures. The relay mirrors the rule.

**Test.** `authz_a_refused_join_never_gains_removals_by_waiting`, vector `a-refused-join-removes-nobody`.

### HOL-SEC-131: Every Welcome into a server would fail once any member's leaf was 84 days old

**Severity:** Medium (Impact M, Exploitability none needed). **Class:** A. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Every Welcome into a server would have failed about three months after 0.12 shipped, for many servers at once.

**Description.** OpenMLS validates the lifetime of untouched leaves in a Welcome, the default KeyPackage lifetime is 84 days, and Hollow leaves never updated themselves.

**Fix.** Welcomes skip leaf lifetime validation; seats are judged by the roster and the CRDT, never by leaf age.

**Test.** `a_welcome_still_installs_after_an_old_members_leaf_lifetime_ends`.

### HOL-SEC-133: A member that missed one removal commit kept encrypting server content to the removed member

**Severity:** Medium (Impact H, Exploitability L/M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A removed member could read posts sent after its removal by a member that missed the removal commit.

**Description.** No MLS send path compared the group's leaves with the CRDT membership.

**Fix.** Every MLS send refuses to encrypt while the group holds a leaf our view no longer seats, falls back to Olm, and the committer removes such leaves.

**Test.** `authz_a_member_that_missed_a_removal_commit_never_encrypts_to_the_removed_leaf`, `a_member_that_leaves_loses_its_leaf_at_once`.

### HOL-SEC-134: A meeting guest could keep another guest out for good by spending its KeyPackage

**Severity:** Medium (Impact M, Exploitability H). **Class:** A. **Fixed in:** 0.12.0. **Affected:** every release with meetings through 0.11.1.

**Impact.** A meeting guest could keep another guest out for good.

**Description.** OpenMLS spends a KeyPackage as soon as a Welcome names it, and Hollow staged any Welcome before judging its sender.

**Fix.** A meeting Welcome is staged only from the certified host while we knock, unspent KeyPackages are put back, and re-knocks follow only a real spend.

**Test.** `authz_a_guest_cannot_spend_another_guests_key_package`, `a_welcome_that_is_not_installed_spends_no_key_package`, `a_guest_who_left_a_meeting_is_admitted_again`. Mutation pass 18/18.

### HOL-SEC-136: A meeting a participant left kept its secrets, SFrame key included, on disk

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release with meetings through 0.11.1.

**Impact.** A left meeting's group secrets, its SFrame key included, stayed on disk for good.

**Description.** Participants never dropped a meeting's group, and every persist rewrote the whole MLS store.

**Fix.** The group is dropped on leave, end and kick, and unloaded groups are erased at start.

**Test.** `a_meeting_left_leaves_no_group_secret_on_disk`, `a_restart_keeps_no_meeting_group_and_every_server_group`.

### HOL-SEC-137: A crash or a burst could lose or bloat MLS state

**Severity:** Low. **Class:** A. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Unused KeyPackage private keys accumulated, a crash could lose a frame for good, and the persistence queue bloated.

**Description.** Unused KeyPackages were never deleted, a frame lost to a rollback was dropped as a replay, and the queue held a full store copy per send.

**Fix.** Stale KeyPackages are dropped, a member's replay triggers a channel sync, and queued snapshots coalesce to the newest.

**Test.** `unused_key_packages_are_dropped_when_stale`, `a_replayed_channel_frame_from_a_member_asks_it_for_the_channel`, `queued_mls_snapshots_coalesce_to_the_newest` (retired in 0.13, when MLS saves became row deltas).

### HOL-SEC-138: A kicked or banned member, or a removed device, stayed in the server's voice call

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release with voice channels through 0.11.1.

**Impact.** A kicked or banned member, or a removed device, kept hearing and seeing a server's voice call.

**Description.** Voice participants were removed only on their own leave or a relay presence change.

**Fix.** Every remote voice seat is re-judged at the loop head and a failing seat leaves the call; old key slots are overwritten after rotation.

**Test.** `authz_a_kicked_member_loses_its_voice_seat_at_every_participant`, `authz_a_device_its_roster_drops_loses_its_voice_seat`, `authz_a_voice_seat_is_judged_again_after_it_was_granted`. Mutation passes Rust 5/5, Dart 16/16.

### HOL-SEC-139: Any call participant or the forwarder could pin a receiver's CPU with frames that fail to decrypt

**Severity:** Medium (Impact M, Exploitability H). **Class:** A. **Fixed in:** 0.12.0. **Affected:** every release with call encryption through 0.11.1.

**Impact.** Any call participant or the forwarder could pin a receiver's CPU with frames that fail to decrypt.

**Description.** The frame cryptor ran its PBKDF2 key ratchet on every failed frame.

**Fix.** The ratchet window is 0, so a failed frame costs one AES-GCM open.

**Test.** Dart "a frame that fails to decrypt is never ratcheted".

### HOL-SEC-140: A screen share could pass through the forwarder before it was encrypted

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release with the media forwarder through 0.11.1.

**Impact.** A screen share could pass through the relay operator's forwarder before it was encrypted.

**Description.** Nothing on the forwarder path checked that the share's cryptor held a key.

**Fix.** Forwarder routing, ingest and egress wait for a keyed cryptor.

**Test.** Dart `forwarder_sframe_gate_test`.

### HOL-SEC-141: Anyone who could reach us in a room learned our IP addresses through the Share lane, even with Always relay on

**Severity:** Medium (Impact M, Exploitability M). **Class:** P. **Fixed in:** 0.12.0. **Affected:** every release with the share lane through 0.11.1.

**Impact.** Anyone who could reach us in a room learned our IP addresses through the Share lane, even with Always relay on.

**Description.** Share-lane offers were checked only against the block list and answered with a STUN-only connection.

**Fix.** A Share-lane offer is answered only for a peer that proved the link key of a share we hold.

**Test.** `authz_only_a_link_holder_gets_a_share_lane_answer`.

### HOL-SEC-142: Call keys could reach the debug log, new camera cryptors started on an old key slot, and a sharer could override a viewer's volume

**Severity:** Low. **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Call keys could reach the debug log, new camera cryptors could start on an old key slot, and a sharer could change a viewer's volume.

**Description.** libwebrtc logged keys at info level, new sender cryptors stayed at slot 0, and the share-audio pipe accepted control frames.

**Fix.** Key lines are dropped in both log sinks, cryptors get the current key index first, and the renderer drops control frames and bad lengths.

**Test.** `webrtc_native_log_test`, Dart "a cryptor made after a rotation starts on the current slot", `screen_audio_renderer_test`.

### HOL-SEC-143: Whoever served history could make a signed message read as a shorter text its author never wrote

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release with v2 message signatures through 0.11.1.

**Impact.** Whoever served history could make a signed message read as a shorter text its author never wrote.

**Description.** The signing payload joins fields with ':' with the text last, and only the album field was shape-checked, so text could move into another field.

**Fix.** Signer and verifier both require every field before the text to have its own colon-free shape.

**Test.** `a_text_chunk_moved_into_another_slot_never_verifies`, `authz_a_synced_item_cannot_move_text_into_another_slot`, `the_signer_refuses_malformed_signed_slots`. Mutation pass 35/35.

### HOL-SEC-144: One friend request let a stranger watch our devices come and go, and blocking did not stop queued DMs

**Severity:** Medium (Impact M, Exploitability H). **Class:** P. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** One friend request let a stranger watch our devices come and go, and a block did not stop queued DMs.

**Description.** The target joined the DM room as soon as any request arrived and on every connect for every friend row.

**Fix.** A DM room is joined only for an accepted, unblocked friend or our own outgoing request, and left on decline, cancel, removal and block; a block drops queued DMs.

**Residual.** Copies the relay parked before a block still replay (AR-31).

**Test.** `authz_a_friend_request_never_shows_the_stranger_our_devices`, `authz_a_block_takes_our_devices_out_of_the_friends_dm_room`, `authz_a_block_drops_dms_still_queued_for_the_blocked_friend`.

### HOL-SEC-145: One-time keys could be spent by another requester, extreme stamps panicked debug builds, and padded keys made alias ids

**Severity:** Low. **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A one-time key could be spent by another requester, extreme stamps panicked debug builds, and padded keys gave one key several ids.

**Description.** Slotted keys were not bound to their requester, stamp arithmetic was unchecked, and key encodings were not length-checked.

**Fix.** A PreKey spending another requester's key is refused, stamp arithmetic saturates, and public keys must be exactly 36 bytes.

**Test.** `a_requesters_key_opens_only_that_requesters_session`, `a_frame_stamped_at_the_i64_extremes_is_judged_without_overflow`, `a_public_key_encoding_with_trailing_bytes_is_refused`.

### HOL-SEC-146: Links someone else chose opened with any scheme, and a preview card showed a domain its sender picked

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Links someone else chose opened with any scheme (on Windows `file:`, UNC paths and protocol handlers), and a preview card could show one domain and open another.

**Description.** Chat, card, banner and news links went to the OS launcher with no scheme check.

**Fix.** One helper, `openUntrustedUrl`, allows https (http where needed) and handles `hollow://` in the app; a card's domain is derived from its URL.

**Test.** `untrusted_link_test.dart`, `link_preview_card_test.dart`, `a_card_url_and_domain_are_judged_on_the_way_to_dart`. Mutation passes Rust 23/23, Dart 13/13.

### HOL-SEC-147: News posts fetched remote images, and a manifest version reached file names and update scripts

**Severity:** Low. **Class:** C. **Fixed in:** 0.12.0. **Affected:** every desktop release through 0.11.1.

**Impact.** News posts fetched remote images on render, and an update manifest's version reached file names and update scripts unchecked.

**Description.** The news body used the default image builder, and the signed version string was never shape-checked.

**Fix.** News renders alt text only; a version must be three numeric parts, and Windows script paths are escaped.

**Test.** "opening a post fetches no image and shows its alt text", `a_manifest_with_a_malformed_version_is_refused`, `bat_paths_keep_percent_literal_and_refuse_quotes`.

### HOL-SEC-148: A link preview made the sender's own machine fetch loopback and LAN addresses

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release with link previews through 0.11.1.

**Impact.** A link preview made the user's own machine fetch loopback and LAN addresses.

**Description.** The preview fetcher checked only the scheme and followed redirects without an address check.

**Fix.** Names resolving to any non-public address are refused, the connector gets only the checked addresses, and every redirect is checked.

**Test.** The `address_guard` tests.

### HOL-SEC-149: A received video or voice note was decoded by ffmpeg with no tap

**Severity:** Medium (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A received video or voice note reached ffmpeg's demuxers and decoders with no tap.

**Description.** The bubbles cut posters and probed voice notes with the bundled ffmpeg on build.

**Fix.** A received video shows the sender's poster until opened, a voice note's duration comes from a Dart Ogg reader, and ffmpeg runs only after a tap.

**Test.** `a_received_video_is_not_decoded_before_a_tap`, `a_voice_note_reaches_no_decoder_before_a_tap`.

### HOL-SEC-150: Sent videos and some photos carried the sender's location

**Severity:** Medium (Impact M, Exploitability none needed). **Class:** P. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Sent videos and some photos carried the sender's location and capture details to every recipient.

**Description.** Videos went out byte for byte, HEIC kept its Exif, and some fallback paths sent original bytes.

**Fix.** `media_strip` removes location, camera and time metadata in place on every send read, and refuses covered media it cannot parse.

**Residual.** Timed GPS tracks in fragmented MP4, subtitle tracks and TIFF or RAW files keep their metadata.

**Test.** `dm_video_send_strips_location_before_it_leaves`, `every_send_read_goes_through_the_strip`. Mutation passes Rust 18/18, Dart 4/4.

### HOL-SEC-151: Peer thumbnails reached Flutter's image decoder unchecked

**Severity:** Medium (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Peer thumbnails reached Flutter's native image decoder unchecked.

**Description.** File-card, video-poster and link-card thumbnails were decoded by Skia when a message painted.

**Fix.** Every peer thumbnail is decoded by pure-Rust `image-webp` and re-encoded, or dropped, before it crosses to Dart.

**Residual.** Asset-rail blobs and auto-downloaded images still reached Skia (AR-28, closed in 0.13 with HOL-SEC-173's fix).

**Test.** `a_peer_thumb_is_reencoded_or_dropped`, `a_card_thumb_reaches_dart_only_reencoded`, `a_header_thumb_must_be_a_placeholder_sized_webp`.

### HOL-SEC-154: A destroy order could be dated in the future, judged without our roster, or have its targets re-split

**Severity:** Low. **Class:** C. **Fixed in:** 0.12.0; relay 2026-10-04. **Affected:** the official relay until Oct 4, 2026; no released client used it.

**Impact.** A destroy order could be dated far ahead, judged without our roster, or have its target list re-split under its signature.

**Description.** Orders had no upper time bound, an unreadable roster read as "no recovery key yet", and targets joined with ',' were not shape-checked.

**Fix.** Future-dated orders are refused, an unreadable roster gives no verdict, and every target must be a peer id, in Rust and in the relay.

**Test.** `a_destroy_order_from_the_future_is_refused`, `a_destroy_order_is_never_judged_without_our_roster`, `a_destroy_orders_targets_cannot_be_re_split_under_its_signature`, relay `test_kill_order`.

### HOL-SEC-155: App Lock showed message content and a reply box in notifications, and a link could open above the lock

**Severity:** Medium (Impact M, Exploitability H). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release with App Lock through 0.11.1.

**Impact.** With App Lock on, notifications showed names and message text with a reply box, and a link could open above the lock.

**Description.** Notification and deep-link paths ignored the lock.

**Fix.** While locked, one neutral notification with no reply; links are buffered until unlock.

**Test.** `notification_lock_test.dart`, `deep_link_lock_test.dart`. Mutation passes Dart 17/17, Rust 5/5.

### HOL-SEC-156: A wipe left Hollow files, log lines and the push registration behind

**Severity:** Medium (Impact H, Exploitability H). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A wipe left Hollow files, log lines and the push registration behind, which tell a coercer the identity existed.

**Description.** The wipe was a name list under the data root, it logged the duress event, and the push token was never deleted.

**Fix.** The wipe sweeps everything Hollow wrote under and beside the root, logs nothing, deletes and unregisters the push token, and temp staging moved under the root.

**Residual.** iOS without the filtering entitlement may still show a neutral banner; Google and Apple can link tokens through their own ids.

**Test.** `a_wipe_leaves_nothing_hollow_wrote_under_the_root`, `no_log_line_tells_of_a_wipe_or_a_duress_code`, `a_wipe_in_the_fetch_node_drops_the_push_token`, Dart `wipe_traces_test.dart`. Mutation passes Rust 22/22, Dart 8/8.

### HOL-SEC-158: iOS backups carried Hollow's data and keys, and the recovery phrase could be captured on screen and in the clipboard

**Severity:** Medium (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every iOS release through 0.11.1.

**Impact.** iOS device backups carried Hollow's data and keys, and the recovery phrase could be captured on screen and in the clipboard.

**Description.** Folders were not excluded from backup, keychain items could migrate, and phrase screens had no capture protection.

**Fix.** Data folders are excluded from backup, keychain items are device-only, phrase screens are protected, and a copied phrase clears after 60 s.

**Residual.** The macOS Rust keychain item keeps its class.

**Test.** `app_lock_keychain_migration_test.dart`, `secret_clipboard_test.dart`.

### HOL-SEC-159: A 4-digit App Lock PIN and a backup passphrase of any length fell quickly to an offline search

**Severity:** Medium (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** A 4-digit App Lock PIN and a backup passphrase of any length fell quickly to an offline search.

**Description.** PIN length and backup passphrase length were unbounded below.

**Fix.** New PINs need six digits and backup export needs twelve characters; older secrets keep working.

**Residual.** A six-digit PIN can still be guessed offline, with no hardware attempt limit (AR-24).

**Test.** `a_new_pin_needs_six_digits`, `a_backup_needs_a_long_passphrase_and_an_old_short_one_still_opens`, `backup_passphrase_test.dart`.

### HOL-SEC-160: The relay, the forwarder's disk and the shareable logs held more about people than they need

**Severity:** Low. **Class:** P. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** The relay, the forwarder's disk and shareable logs held more about people than they need.

**Description.** Phones sent every push setting, the forwarder stored client device ids on disk, and logs carried names and the link code.

**Fix.** Only non-default push settings are sent, forwarder sessions live in RAM, and logs and exports carry no names or codes.

**Test.** `push_prefs_relay_test.dart`, `fwd_keeps_no_client_device_id_on_disk`, `log_lines_name_no_person_place_file_or_link_code`.

### HOL-SEC-161: Olm sessions accepted the truncated MAC of v1 and keys of small order

**Severity:** Info. **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Olm sessions could start on the truncated v1 MAC or on keys of small order; no way to use either was found.

**Description.** A PreKey asking for the 8-byte v1 MAC opened a session, and vodozemac never checks that a key agreement is contributory.

**Fix.** Truncated-MAC PreKeys and small-order keys are refused before any session is built.

**Residual.** None known since 0.14: a PreKey's inner ratchet key of small order is refused too, a session that cannot encrypt is retired so the next send re-keys, and vodozemac 0.11.2 refuses small-order keys in its own 3DH and ratchet steps.

**Test.** `a_prekey_with_a_truncated_mac_never_opens_a_session`, `a_small_order_key_never_starts_a_session`, `a_prekey_with_a_small_order_ratchet_key_never_opens_a_session`, `the_crafted_prekey_with_an_honest_ratchet_key_opens_and_answers`, `a_session_that_cannot_encrypt_is_retired_so_the_next_send_re_keys`, `vodozemac_alone_refuses_a_v1_prekey_under_the_v2_config`, `vodozemac_alone_refuses_an_outbound_session_on_a_small_order_key`.

### HOL-SEC-162: The device-link screens never said the code is only for a device you hold

**Severity:** Low. **Class:** C. **Fixed in:** 0.12.0. **Affected:** every release through 0.11.1.

**Impact.** Someone could talk a person into reading out a device-link code.

**Description.** The code screen never warned against sharing it, and the approval named only a device kind.

**Fix.** Both screens say the code is only for a device you hold and that nobody from Hollow will ask for it.

**Test.** Widget test "the code and the approval both say the code is never shared".

### HOL-SEC-163: Saving a received file on iOS let its sender's name replace any file in the app's sandbox

**Severity:** Medium (Impact M-H, Exploitability M). **Class:** C. **Fixed in:** 0.12.1. **Affected:** every release through 0.12.0.

**Impact.** Saving a received file on iOS let its sender's name replace any file in the app's sandbox, the data folder included.

**Description.** The phone Save action passed the sender's file name to a plugin that removes whatever exists at that path before writing.

**Fix.** Every Save seeded with a remote name scrubs it with the node's `safe_file_name`, and iOS stages the copy in a fresh folder removed afterwards.

**Test.** `test/save_name_guard_test.dart`, the Rust `safe_name_*` units.

### HOL-SEC-173: A crafted WebP thumbnail in a stranger's friend-request card stopped the receiver's node

**Severity:** High (Impact M-H, Exploitability H). **Class:** A. **Fixed in:** 0.13 (a7263f6b). **Affected:** 0.12.0 to 0.12.2.

**Impact.** Any stranger could stop the receiver's node with one friend request; the window stayed open with no network until restart.

**Description.** A crafted WebP thumbnail in a friend-request card made `image-webp` 0.2.4 panic during the re-encode of HOL-SEC-151, and the panic unwound the node's event loop task. Found by fuzzing the new image check.

**Fix.** Every decode of peer bytes turns a decoder panic into a refusal (`without_unwinding`), and a pure-Rust image check with memory and time budgets now gates every peer image before any native decoder (closing AR-28).

**Residual.** The decoder still panics on these inputs, but the panic is contained; the upstream report is held until 0.13 ships.

**Test.** `a_webp_that_panics_the_decoder_is_refused_not_unwound`, `a_decoder_panic_is_a_refusal`, `mutated_corpus_never_panics_or_hangs`, cargo-fuzz target `image_check`. Mutation passes 34/35 and 22/22.

### HOL-SEC-174: Two devices of one identity could mint the same server op id, and replicas diverged for good

**Severity:** Medium (Impact M, Exploitability M). **Class:** A. **Fixed in:** 0.13 (6b612cb0). **Affected:** 0.11 to 0.12.2.

**Impact.** One of two genuine writes by the same person's devices was silently lost on some replicas, for good.

**Description.** Every device of an identity minted op stamps with the master as actor, so siblings writing in one millisecond, or after witnessing a peer ahead, minted the same op id and dedup kept one.

**Fix.** Each device mints in its own counter lane (the actor stays the master, compatible with 0.12.2), witnessing never steps the clock, and a restart witnesses its own log.

**Test.** `siblings_in_one_millisecond_mint_distinct_stamps`, `two_siblings_same_ms_ops_both_survive`, `two_siblings_after_a_peer_ahead_both_survive`, `g13h_siblings_after_a_peer_ahead_converge_on_both_writes`. Mutation passes 15/15 and 20/20.

### HOL-SEC-175: The CRDT sync state vector could lose a server op for good

**Severity:** Medium (Impact M, Exploitability M). **Class:** A. **Fixed in:** 0.13 (98b4d842). **Affected:** every release through 0.12.2.

**Impact.** An op such as a ban or a role change could never reach a replica that missed it.

**Description.** The sync state vector sent only ops newer than the newest one per author the asker held, so an older op of that author was never sent again.

**Fix.** Range fingerprints over fold time replace the vector, so a missing op is found wherever it sits; 0.12.2 peers are still served by the vector.

**Residual.** The vector path for 0.12.2 peers was left for 0.14, which removed it except for a legacy-id server whose replicas still lack an owner checkpoint.

**Test.** `sibling_op_older_than_the_vector_tip_still_syncs`, `held_op_expired_after_a_later_op_still_syncs` (both failed on the vector), `digest_random_sets_converge`. Mutation pass 20/20.

### HOL-SEC-176: A ground master id led a server's encryption group while the owner was away

**Severity:** Medium (Impact M, Exploitability M). **Class:** A. **Fixed in:** 0.13 (eb7ed684). **Affected:** 0.12.0 to 0.12.2.

**Impact.** A member with a ground master id led a server's MLS group while the owner was away (committer, join answerer, repairer); commits stayed judged.

**Description.** Stand-in leadership went to the lowest master id by string sort, and door answers were ranked per device.

**Fix.** Leaders are ranked by standing (role tier, then admission position in the signed fold, then id); door answerers are one slot per identity in a nonce-salted order; the rule is gated per group for 0.12.2 compatibility.

**Residual.** Groups with a pre-0.13 leaf kept the old rule until 0.14, which leads every anchored server by standing, and AR-11 is widened to backdated admission by any former member.

**Test.** `g13w2f_a_ground_low_id_never_becomes_the_stand_in_committer` (red before), `g13w2f_a_ground_id_is_neither_catch_up_responder_nor_repairer`, `rank_masters_orders_by_tier_then_position_then_id`, `g13w2f_door_answerers_are_three_identities_whatever_their_device_ids`. Mutation passes 48/52, 17/19, 12/12.

### HOL-SEC-177: One identity's roster could lift another identity's removal of a device

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.13 (10dac6d6). **Affected:** 0.12.0 to 0.12.2.

**Impact.** A device removed from one identity could count again after consenting into another, or a genuine device be refused, depending on which roster saved last.

**Description.** The resolver kept one revoked flag per device id and lifted it for any roster that counted the device.

**Fix.** Revocations are kept per (master, device), each master lifts only its own, and the old table was dual-written until 0.14, which ended the dual write.

**Test.** `g13c_a_lifting_by_one_master_leaves_anothers_removal`, `g13w3_a_removed_device_joining_another_identity_stays_refused_for_its_old_one`, `g13w3_revoked_devices_survive_the_move_to_per_master_marks`. Mutation passes 9/10 and 8/8.

### HOL-SEC-178: A busy channel's ring replay starved the owner's direct frames, so a joiner was never seated

**Severity:** Medium (Impact M, Exploitability none needed). **Class:** A. **Fixed in:** 0.13 (892f0dcc). **Affected:** 0.12.1 to 0.12.2.

**Impact.** A new member of a busy server never took its MLS seat or saw history.

**Description.** The relay's ring replay emptied the joiner's single per-sender receive bucket, so the owner's direct frames, the roster among them, were dropped.

**Fix.** Each sender has separate buckets for direct frames and for broadcasts, and an unplaced device is asked for its profile once.

**Residual.** Deferring the MLS ring pull until seated is a follow-up.

**Test.** `g13w3_a_joiner_past_a_full_ring_still_gets_its_welcome`, `g13w3_a_repair_asks_an_unplaced_member_device_for_its_profile` (both red before), `a_broadcast_flood_leaves_the_direct_bucket_whole_and_one_repair_waits_for_both`. Mutation passes 6/6 and 8/8.

### HOL-SEC-179: A frame carried to our own sibling device could be lost in a room the sibling had left

**Severity:** Low (Impact M, Exploitability L). **Class:** A. **Fixed in:** 0.13 (5d5d9116). **Affected:** every release through 0.12.2.

**Impact.** A carried message to our own sibling (friend list sync, removal, server announce) could be lost silently.

**Description.** Frames to our own devices took the first room both devices shared, which could be a room the sibling had just left.

**Fix.** Our own devices are reached through our own room, else our inbox.

**Residual.** `send_tombstone_if_revoked` still uses the first-match lookup (redundant, follow-up).

**Test.** `our_own_device_is_reached_through_our_own_room_then_our_inbox`, `g13w3_a_carry_to_a_sibling_never_rides_a_room_it_left`. Mutation pass 7/7.

### HOL-SEC-180: Two frames sealed in the same millisecond tied, so the second was taken as a replay

**Severity:** Low (Impact L, Exploitability M). **Class:** A. **Fixed in:** 0.13 (5d5d9116). **Affected:** 0.12.0 to 0.12.2.

**Impact.** A genuine frame sealed in the same millisecond as the previous one, such as a second link card, was refused as a replay.

**Description.** Seal stamps came from the wall clock in milliseconds, so two frames could carry equal stamps.

**Fix.** Seal and carried stamps rise strictly per process, at most 500 ms ahead of the clock.

**Test.** `frames_sealed_within_one_millisecond_carry_increasing_stamps`, `carried_stamps_strictly_increase_within_a_millisecond`, `g13w3_our_newest_card_lands_on_our_row_over_a_card_stamped_ahead`. Mutation pass 7/7.

### HOL-SEC-181: A removal stamped ahead of a later re-add ended the re-added friendship on some devices

**Severity:** Low (Impact M, Exploitability L). **Class:** A. **Fixed in:** 0.13 (c4e2f7f5). **Affected:** 0.12.0 to 0.12.2.

**Impact.** A friendship re-added after a removal could end again, on some of our devices and not others.

**Description.** A re-add was stamped by the wall clock and compared with the removal's seal time, so a removal sealed ahead (clock skew or a late copy) won, and siblings re-shared its tombstone.

**Fix.** Requests and accepts are stamped from the seal sequence past any held removal, a `FriendRemove` names the friendship it ends, and siblings tell request and accept stamps apart.

**Residual.** A pre-0.13 bare `FriendRemove` keeps the seal rule; a capped re-add can still lose to a tombstone far ahead.

**Test.** `authz_a_removal_reaches_an_online_sibling_and_never_undoes_a_readd`, `a_late_copy_of_the_friends_removal_never_ends_our_readd`, `a_removal_names_the_friendship_it_ends_whatever_the_seal_clock`, `a_readd_outlives_the_tombstone_it_supersedes`. Mutation pass 21/21.

### HOL-SEC-182: A device removed while it was connecting never learned its removal live

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.13 (60438a4a). **Affected:** 0.12.0 to 0.12.2.

**Impact.** A device removed while connecting, such as a stolen phone, showed no lock and did not start its erase until its next connect; contacts already refused it.

**Description.** The removal notice dropped because the device was in no room we saw yet, and the tombstone went to an inbox the relay was taking it out of.

**Fix.** Each time a device our roster removed arrives in a room we see, it is handed that roster there, once per arrival.

**Test.** `g13w3_a_device_removed_while_connecting_learns_it_when_it_appears`, `g13w3_a_removed_device_listed_in_a_room_refresh_learns_it`, `g13w3_the_arrival_notice_alone_skips_a_bare_master`. Mutation pass 5/5.

### HOL-SEC-183: A few addresses could exhaust the relay box's memory with large broadcasts

**Severity:** High (Impact H, Exploitability H). **Class:** A. **Fixed in:** Relay, 2026-10-23 (986a4d75). **Affected:** the official relay and every relay build through 0.12.2.

**Impact.** A few addresses could exhaust the relay box's memory, and the kill would lose every RAM buffer.

**Description.** uWebSockets keeps appending past `maxBackpressure` and keeps inbound frames whole, so non-reading sockets in a room with 64 MB broadcasts held gigabytes (estimated 8.4 GB from two IPv4 addresses on an 8 GB box).

**Fix.** A send budget (a quarter of RAM by default) bounds held bytes per socket and address share; the heaviest share's sockets close first, and a sender that cannot fit is closed with 1013 and resumes. The circuit breaker in the same commit runs in shadow mode only.

**Residual.** An attacker holding many address blocks still spreads its charge across them. The breaker shipped in shadow mode and enforces by default since 0.14.

**Test.** Relay `test_send_budget`, live `oom_honest_fanout_evicts_nonreaders` ("the relay's RSS stays bounded by the budget"), `oom_cotenant_gives_way_before_sender_trips`. Mutation passes 34/35, 18/18 and 2/2 live; 29/32 C++ mutants on the merged relay.

### HOL-SEC-184: Peer discovery answered every device with full member lists every 30 seconds

**Severity:** Medium (Impact H, Exploitability L). **Class:** S. **Fixed in:** 0.13; relay 2026-10-23 (70f7f10e). **Affected:** every release and relay build through 0.12.2.

**Impact.** At 5,000 members one discovery round cost the relay about 30 s of CPU and 4.1 GB, every 30 s.

**Description.** Every device polled the full peer list of every server every 30 s, and the relay answered whole.

**Fix.** Rooms are audited every 300 s with a 64-bit presence digest, old clients get at most 64 ids, and servers admit at most 512 identities.

**Test.** `presence_audits_never_drift_under_churn_and_catch_one_lost_frame`, `tag_matches_the_relays_pinned_vector`, `g13_member_cap_refuses_past_the_cap`, `g13_member_cap_is_not_a_fold_rule`, relay `test_presence_view`. Mutation passes Rust 14/15, relay 9/9.

### HOL-SEC-185: Opening a channel asked every member device for its history, and each page cost grew with the history

**Severity:** Low (Impact M, Exploitability L). **Class:** S. **Fixed in:** 0.13 (e87391e0). **Affected:** every release through 0.12.2.

**Impact.** A joiner pulled 2.3 to 3 copies of a channel's history, and a page of a 100,000-message channel cost a member about 0.86 s.

**Description.** A channel ask went to every member device, and the page query scanned and sorted the whole channel per page.

**Fix.** One entitled holder answers at a time with strict progress rules, and the page query seeks per sender on the index.

**Residual.** Verifying a page before it counts as progress is a follow-up.

**Test.** `g13w3_opening_a_channel_while_joining_takes_one_copy_of_its_history`, `pages_nobody_asked_for_never_keep_an_ask`, `per_sender_pages_serve_exactly_what_the_old_query_served`, `a_channel_page_costs_the_same_however_long_the_history`. Mutation passes 22/24 and 21/21.

### HOL-SEC-186: The relay read client JSON only up to a raw NUL byte

**Severity:** Low (Impact L, Exploitability M). **Class:** C. **Fixed in:** Relay, 2026-10-23 (22116aa5). **Affected:** the official relay and every relay build through 0.12.2.

**Impact.** The relay judged a different value than the client parses; no way to use it was found.

**Description.** nlohmann stops reading at a raw NUL after a complete value, so the relay ignored what followed.

**Fix.** `client_json::parse` refuses any text with a raw NUL.

**Test.** `test_client_json.cpp` and `test_auth_frame.cpp` NUL checks; fuzz seeds and crash inputs replayed by `run_tests.sh`.

### HOL-SEC-187: The macOS app could load code from directories outside its bundle

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.14 (d957c635, b8b64d15, 5da98071, 6fec99e7, b887e706). **Affected:** every macOS release from 0.5.0 through 0.13.0.

**Impact.** Code planted by another program running as the same user could run inside the signed app, with its keychain access, its camera, microphone and screen grants, and the identity in memory.

**Description.** The release carried library search paths that point outside the app (Homebrew's and `/usr/local` folders, an Xcode toolchain path) and was signed with library validation turned off, so the loader took user-writable libraries into the app. Every signed build could also open the identity key's keychain item without a prompt, so an old build carrying a planted library still reached the key after the load fix.

**Fix.** A release gate strips every search path that leaves the bundle, refuses any that remains, and checks after signing that no executable waives library validation; the shipped signature no longer waives it. The identity key moves into a keychain group that only builds with a validated Developer ID profile can read, after a self-check of the bundle's own signature and loaded images. macOS lets only the app that made a login keychain item delete it, so 0.14 cannot delete the item 0.13 made. Instead the first 0.14 start moves the identity onto a fresh key kept only in the protected keychain and re-encrypts its files, the pair a phrase restore set aside included, so the old item stays but opens nothing. A password identity whose key the keychain caches changes key under a fresh salt at the first typed unlock, and a Mac where the password is never typed asks once ("Finish securing your key"). The steps are staged so a stored key opens every file at every point, and the start reads the login keychain without prompts. An App Lock entry moved to its new keychain class is copied under a staging name and read back before the old one goes, so a stop in between loses no secret.

**Residual.** Legacy virtual cameras on macOS 12 and 13 stop working (accepted). Until the old team's certificate is revoked, old builds keep the privacy grants. A cached password key stays readable to old builds until its password is typed once in 0.14, as do a folder kept aside whose identity has a password and a set-aside pair under a password that is not the current one. A backup or Time Machine copy from before the re-key still opens with the old key. macOS 12 and 13 have no signed run.

**Test.** `scripts/macos_load_gate_test.sh` (43 cases) with its source guard `test/macos_load_gate_guard_test.dart`; `a_legacy_key_moves_into_the_protected_keychain_then_leaves`, `a_move_cut_short_keeps_both_and_finishes_at_the_next_start`; the re-key `a_login_item_only_its_maker_may_delete_opens_nothing_after_the_first_start`, `a_rekey_killed_at_any_step_still_opens_and_finishes_at_the_next_start`, `the_pair_a_phrase_restore_set_aside_moves_off_the_login_key_too`, `a_start_reads_the_login_keychain_only_without_prompts`; the re-salt `a_password_cached_key_in_a_login_item_opens_nothing_after_a_typed_unlock`, `a_resalt_killed_at_any_step_still_opens_and_finishes`, `the_password_asked_for_once_finishes_the_move_off_the_login_item`, `test/widget/keychain_rekey_ask_test.dart`; on the real login keychain `a_login_item_another_process_made_opens_nothing_after_the_rekey`; `test/app_lock_keychain_groups_test.dart` for the App Lock move. Signed proof by hand on 2026-11-15 with a notarized build of b887e706 on macOS 26: a keychain-only identity from 0.13 re-keyed at the first 0.14 start and 0.13 then found its key missing; a cached password key moved under a new salt at the typed App Lock password and 0.13 then had to ask for the password; each second 0.14 start was silent; screen share passed on the same build. That hand procedure on a notarized build (`scripts/macos_keychain_check.sh`, the move from 0.13 and back, the password case) is the proof of the keychain behaviour and runs again for any release that changes keychain code. The logic is covered by the Rust tests above, which are mutation-tested; only the real keychain's ownership rules need a signed build.

### HOL-SEC-188: A device its roster removed could still write server history with the master key

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.14 (5af8f7b7, 060ca581, 11d2619f, dcce6b29). **Affected:** every release from 0.12.0 through 0.13.0.

**Impact.** A stolen device its owner had already removed could still change servers in the owner's name. For an owner, that means any server state, a server delete and every moderation act.

**Description.** The roster decides which devices are a person's, but every device holds the master key, and server operations, the relay's join lock and channel posts were checked only against the master signature. A removed device could sign server operations, keep the door to a server's room, and have its posts carried into everyone's history by another member's sync.

**Fix.** One design (`DEVICE_PROOF_DESIGN.md` rev 3.5), built in three tracks. The relay's join lock takes a lock change only from a device the relay's fold of the identity's rosters counts, and moves the lock whenever a member's device is removed (5af8f7b7). The roster gives one verdict on which devices count, and a flood cannot push out the removal that keeps a device out (060ca581). Every server operation, channel post and change to a post now carries a proof from the device that wrote it; past a server's cut (its first owner checkpoint or founding operation that commits to a recovery key) only what a counted device proved takes effect, live, in sync and in backfill (11d2619f). A lost or stolen device is settled back to what it did before the person last had it, and the owner, the members and the person recovering see what happens (dcce6b29).

**Residual.** The post gate compares dates the author picks, so a removed device can still place content at an old date through a replica that has not heard of the removal. A removed device's operations from before the person last had it stay, as that person chose. A retire written by a remover that lacks part of the history set a narrower post window in 0.14 (AR-41, resolved in 0.15: every retire's window reaches at least the removal time), and a recovery key a master-key holder forged and showed first is AR-15. A 0.13 member's posts without a proof are refused past the cut, which the 0.13 status notice says.

**Test.** Relay `test_join_lock.cpp` and `a_pinned_device_chain_verifies_as_the_relay_verifies_it`; `authority_ignores_first_sight_and_maturity`, `a_device_never_floods_out_a_removal_of_itself`; `after_the_cut_only_a_counted_device_writes_and_a_members_op_parks`, `a_post_after_the_cut_needs_a_counted_device_a_window_or_a_pre_cut_date`, `a_backfilled_page_keeps_only_posts_a_counted_device_proves`, and the harness tests `w3c1_a_removed_device_writes_no_server_history_after_the_cut`, `t14c_a_removed_devices_changes_are_refused_after_the_cut` and `w3c1_a_lost_laptop_settles_back_to_what_it_did_before_t`. Each fails with the master signature alone.

### HOL-SEC-189: A removed device's vouch flood could uncount a device another voucher holds

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.14 (23891904). **Affected:** every release from 0.12.0 through 0.13.0, and every relay since 2026-10-02.

**Impact.** An honest linked device could stop counting at every contact, in DMs and at the relay's inbox, until the person's recovery phrase put it back.

**Description.** The roster's cap on vouches ranked them by their signer and ignored removals. A removed device ranked ahead of an honest voucher could flood vouches and push that device's only valid vouch past the cap.

**Fix.** The cap judges each vouch by its signer's standing under the removal walk; only removals that every view counts can void a vouch; each standing device keeps its vouch from the nearest valid voucher, and compacting twice changes nothing. The app and the relay apply the same rules and share pinned vectors.

**Residual.** A device that still counts and floods its own roster can push out vouches ranked after it (as HOL-SEC-079 states); membership, ranks and the walk are kept.

**Test.** `compaction_is_idempotent_under_a_vouch_flood` (300 random flooded identities), `roster_vectors_are_current`, relay `test_roster`, `review189_a_master_key_pending_join_uncounts_a_linked_device`.

### HOL-SEC-190: A received voice's volume was looked up by the track id its sender chose

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.14 (33024bdb). **Affected:** every release with calls or voice channels through 0.13.0.

**Impact.** A participant could keep playing for a listener who had deafened or muted them, or move the listener's volume for another member.

**Description.** Deafen and the volume sliders named a voice by its track id, which the sending peer writes itself. Native code looked the id up among the listener's own tracks first and then across every connection.

**Fix.** Volume is set by the local connection and the receiver, and native code looks only among that connection's receivers. Deafen and the sliders cover every audio receiver of a connection, and a voice that arrives later takes the volume already chosen.

**Residual.** Gossip forwards, which ship turned off, take the forwarder's connection volume under deafen (AR-40).

**Test.** `test/remote_receiver_volume_test.dart`, the "receiver-keyed volume" group of `test/gossip_forward_service_test.dart`; mutation pass 18 of 18.

### HOL-SEC-191: The Windows screen share's voice redirect found voices by the track id their sender chose

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.14 (80daf1f8). **Affected:** every Windows release from 0.10.0 through 0.13.0.

**Impact.** During an entire-screen share with audio, a participant could have our own microphone played back to us and its voice mixed into the shared audio; with no attacker at all, deafen and the sliders did nothing during a share.

**Description.** The redirect that keeps received voices out of the shared audio chose voices by track id through the same global lookup as HOL-SEC-190, and ignored the listener's volume.

**Fix.** The redirect names each voice by connection and receiver, carries the volume it should play at, and hands each voice back at that volume when the share stops; it caps voices per connection so one peer can only silence its own.

**Residual.** For a moment between a share starting and the redirect attaching, a voice can still play in the main process; if the redirect's helper dies mid-share, voices stay silent until the share stops.

**Test.** The "1:1 call" and source-guard groups of `test/remote_receiver_volume_test.dart`, the "share voice redirect" group of `test/gossip_forward_service_test.dart`, `test/vc_leave_teardown_test.dart`; a Windows fleet run on the 0.14 test relay.

### HOL-SEC-192: A stranger's friend requests and join asks were kept without a bound

**Severity:** Medium (Impact M, Exploitability H). **Class:** A. **Fixed in:** 0.14 (d42cad43). **Affected:** every release through 0.13.0.

**Impact.** Anyone who knew a person's id, or held any invite link, could grow that person's stored rosters, cards, settings rows and request list without limit.

**Description.** A friend request stored the requester's roster, key bundle, card and a pending row before any bound; an answer that matched nothing of ours still stored its roster; a join ask stored the asker's roster and card on every member that opened it.

**Fix.** At most 64 pending incoming requests, 32 of them from people who share no server with us, checked before anything is written. An answer keeps a roster only when it meets our own request or a friendship. A join ask keeps the asker's roster and card only when the server would admit it, and only on the member that answers; the others hold them briefly in bounded memory.

**Residual.** A flood of up to 32 junk requests fills the strangers' share until they are declined or blocked; an honest stranger's request waits in the relay's mailbox meanwhile.

**Test.** `review_ab_incoming_friend_requests_from_minted_identities_stay_bounded`, `t14f_review_live_asks_a_member_steps_aside_from_keep_nothing_until_admitted`, `t14f_a_strangers_accept_or_decline_keeps_no_roster`.

### HOL-SEC-193: A carried profile card or update keeps a roster for any identity its sender's device signed

**Severity:** Medium (Impact M, Exploitability M). **Class:** A. **Fixed in:** 0.14 (a58d7f38). **Affected:** every release from 0.12.0 through 0.13.0.

**Impact.** One encrypted session (a co-member, a friend or a meeting peer) could grow our roster book and card store without limit.

**Description.** Profile cards and updates stored the roster they carried before any relationship check, and a device can consent to any identity its owner makes up.

**Fix.** A roster that rides a profile is kept only for our own identity, an identity whose roster we hold, a friend row or a member of a server we hold; a refused roster drops the whole message. A profile update inside a meeting is dropped, and a meeting keeps cards for at most 256 identities while we sit in it.

**Residual.** The roster book and the card store are never pruned, so churn through an open server still adds to them over time.

**Test.** `probe193_a_co_members_cards_fill_the_roster_book_with_minted_identities`, `rev193_a_meeting_hosts_churned_strangers_fill_a_guests_roster_book`, `the_profile_roster_arms_go_through_the_gate`.

### HOL-SEC-194: A member served a public channel's deleted posts, and their files, to a non-member

**Severity:** Low (Impact L, Exploitability M). **Class:** P. **Fixed in:** 0.14 (c7caff62). **Affected:** every release with public channels through 0.13.0.

**Impact.** Text and files their author deleted from a public channel stayed readable to a stranger who never saw them.

**Description.** Members keep a deleted post's text and file as evidence. The member channel sync responder admitted anyone for a public channel, since reading is what public means, and then served the member page with its deleted rows; HOL-SEC-014 had closed the same leak on the guest page only. The file request path served a public channel's file to a non-member without asking whether its post had been deleted.

**Fix.** The member sync responder serves only a current member who may see the channel; anyone else gets silence and reads the guest page, which leaves deleted posts out. A non-member asking for the file of a deleted post gets silence too. Members keep the evidence.

**Residual.** A member whose device the responder cannot place yet (a new device, a phrase-recovered install) gets no page from that responder until its roster arrives, and retries, as for every non-public channel before.

**Test.** `a_non_member_channel_sync_ask_gets_no_deleted_text`, `a_stranger_gets_no_file_of_a_deleted_public_post`, `a_public_channels_sync_page_goes_only_to_a_member`, `a_member_once_refused_gets_its_old_evidence_on_the_retry`.

### HOL-SEC-195: A leave during the screen share picker left a live share for the next room

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.14 (f0805308). **Affected:** every release with voice channel screen share, from 0.9.4 through 0.13.0.

**Impact.** Our screen stayed captured with no room to stop it, and a voice room we joined later was told we share and was served the capture on a Watch, a room the person never chose to show their screen to. The share controls there did say we share, and the system's capture indicator stayed on.

**Description.** A voice channel share waited for the capture picker (the Android consent dialog, the iOS broadcast sheet, the Wayland portal) while the app stayed usable. A leave, a kick or a channel delete in that window found no capture to close, and the start then resumed on a state with no room, so the next room inherited it. A DM call share had the same window.

**Fix.** The start holds its capture and preview until its last wait and checks after each one that its session is still current and we are still in the room; a lost session closes what it opened. A stop during the picker cancels the start, a second start meanwhile is refused, and a join into another room drops any share left over. The DM call share does the same per call.

**Residual.** While the picker is up the person sees no share control, so a share they gave up on is cancelled only by leaving or by the picker returning.

**Test.** The `test/vc_leave_teardown_test.dart` group "a share that starts while the room changes (HOL-SEC-195)" and `test/dm_share_start_test.dart`.

### HOL-SEC-196: A take over's backup could hold a link, and its rollback read through it as root

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** the 0.14 relay setup (3d62ce35). **Affected:** the setup wizard's take over since it shipped with relay 0.13.0 build 1.

**Impact.** Root-only files on the relay box, such as a TLS private key, could land readable by the old relay's service account.

**Description.** A take over backs up every file it may replace, so a failure can put the old relay back. It checked each path by name and then copied it in a separate step, while the old relay's service still ran and its account could write some of those folders. A file swapped for a link in between left a link in the backup, and a rollback read the link's target as root and landed those bytes at the old path, owned by the old account.

**Fix.** The backup opens each file once, checks the open file itself (a regular file with one name at the expected path) and copies from that descriptor; a file that changed in between stops the take over before anything changed. A rollback restores only the backup's own plain copy, descriptor to descriptor, and names any entry it refused.

**Residual.** Between the name check and the open, a swapped-in link can still make root open a FIFO or a device before the descriptor check refuses it; no byte is read or written through it.

**Test.** `t_adopt_backup_refuses_an_entry_that_became_a_link`, `t_adopt_rollback_never_lands_a_link_target`; the box test `adopt_box_test.sh race` on real systemd and accounts.

### HOL-SEC-197: A take over copied the old relay's state by name while the old services ran

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** the 0.14 relay setup (3d62ce35). **Affected:** the setup wizard's take over since relay 0.13.0 build 1.

**Impact.** A root-only file could land as the new relay's report counts or the forwarder's identity, readable by that service.

**Description.** Report counts or forwarder data kept outside the setup's own folders were checked and then copied as root by a command that follows a link, while the old services still ran.

**Fix.** The stage no longer reads the old files. It installs the copy the backup already took through the checked descriptor (HOL-SEC-196), and only a file the backup saw owned by root or by the old service's own account.

**Residual.** None known.

**Test.** `t_adopt_stage_copies_only_the_old_accounts_own_plain_file`; the box test `adopt_box_test.sh stagerace`.

### HOL-SEC-198: Removing the relay left the take-over backup with the old relay's secrets

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** the 0.14 relay setup (3d62ce35). **Affected:** the setup wizard's take over and removal since relay 0.13.0 build 1.

**Impact.** Copies of the TLS private key, the TURN secret, the push token, the DuckDNS token, members-only keys and the forwarder identity stayed on a box the person believed was clean.

**Description.** The removal screen said it removes every service with its accounts, settings and secrets, but neither removal path touched the take-over backup or named it.

**Fix.** When a backup exists, the removal screen names it and asks whether to delete it. Yes zeroes every file and deletes the folder; no keeps it, and the last screen says what it holds and how to delete it.

**Residual.** None known.

**Test.** `t_uninstall_names_or_removes_the_take_over_backup`; the box test `adopt_box_test.sh takeover`.

### HOL-SEC-199: The setup's certbot ran as root from packages nobody pinned

**Severity:** Low (Impact H, Exploitability L). **Class:** C. **Fixed in:** the 0.14 relay setup (3d62ce35). **Affected:** the setup wizard since relay 0.13.0 build 1, in IP address mode on a box without snap.

**Impact.** Code that runs as root twice a day on the relay box, if a dependency release or the package index were hostile at install time.

**Description.** Only certbot itself was pinned. Every dependency resolved to whatever the index served that day, unchecked, the renewal ran as root with no sandbox, and the host check did not look at it.

**Fix.** The setup ships `deploy/certbot-requirements.txt` with every package pinned to one version and its sha256 hash, installs from it alone with hashes required and no source builds, remakes an older unpinned environment, and runs the renewal in a sandbox that `check-host.sh` checks.

**Residual.** None known.

**Test.** `t_certbot_venv_installs_only_hashed_requirements`; the box test `systemd_box_test.sh` (certbot section) on Ubuntu 24.04 and Debian 12.

### HOL-SEC-200: Olm pickles left session and account secrets in freed memory on every save

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.14 (a6cdf8c4). **Affected:** every release through 0.13.0.

**Impact.** Root and chain keys, skipped message keys and the account's identity and one-time secret keys outlived their use in freed memory, where a memory disclosure, a core dump or swap could hand them back.

**Description.** Every Olm session and account save serialized its pickle into plain strings, grown by doubling and, for the account, built from a JSON value tree; the store channel, the database bind and every read back held them the same way, and nothing wiped them. Nothing kept the heap out of crash dumps. vodozemac 0.11.2 wipes only its own copies.

**Fix.** Pickles are wiped on drop from serialization through the store channel to the bind and on every read back, and are written into a buffer sized before the first byte, so no growth leaves a copy behind. Every process entry turns core dumps off on Unix and keeps the heap out of Windows Error Reporting dumps.

**Residual.** SQLite's own copies of a bound value and its page cache are not wiped (AR-44); stack copies during serialization are not wiped; Linux keeps the process dumpable, since the desktop portals and PipeWire identify a Flatpak client through it.

**Test.** `a_saved_pickle_is_wiped_when_dropped_and_never_outgrew_its_buffer`, `a_pickle_that_would_outgrow_its_buffer_is_refused`, `pickles_read_back_from_the_store_are_wiped_on_drop`, `a_process_that_holds_secrets_writes_no_core_dump_with_its_heap`.

### HOL-SEC-201: MLS saves left group and signing secrets in freed memory on every message

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.14 (bc2c4bdc). **Affected:** every release through 0.13.0.

**Impact.** The device's MLS signing key, each group's epoch and message secrets, HPKE private keys, resumption secrets and a staged commit's path secrets outlived their use in freed memory, where a memory disclosure, a core dump or swap could hand them back.

**Description.** OpenMLS's memory store serialized every written row into a buffer grown by doubling, copied it again and freed both the growth copies and the row it replaced unwiped, on every MLS encrypt and decrypt. Each save copied the changed rows and the signing key into plain buffers on their way to the database, every load read them back the same way, and past epochs were scrubbed through a JSON value tree and packed through growing buffers.

**Fix.** Rows that hold key material are written by Hollow's store wrapper in one pass into a buffer that wipes what it outgrows, and the row each write replaces or deletes is wiped; tests hold every such write to the memory store's own bytes. Save rows, the signer and every row read back are wiped on drop all the way to the database and back, rows read from disk move into the store without a copy, and a store let go wipes every row. Past epochs are scrubbed in place and packed at their exact size.

**Residual.** OpenMLS parses a row with serde_json whenever it reads one, which frees partial copies unwiped; rows without key material are still written by the memory store; the past-epoch compressor frees its window unwiped; SQLite's own copies are not wiped (AR-44); stack copies are not wiped.

**Test.** `mls_save_rows_are_wiped_on_drop`, `a_replaced_or_deleted_secret_row_is_wiped`, `rows_laid_over_the_store_wipe_what_they_replace`, `a_store_let_go_wipes_every_row`, `the_signer_reads_back_as_the_crate_reads_it`, `a_past_copy_is_scrubbed_in_place_as_the_value_tree_scrubbed_it`, `a_packed_copy_never_outgrew_its_buffers`.

### HOL-SEC-202: A file name cut to length could come out as a Windows device name

**Severity:** Low (Impact L, Exploitability M). **Class:** A. **Fixed in:** 0.14 (82df7694). **Affected:** every release from 0.10.0 through 0.13.0.

**Impact.** A Share download saved on Windows under a device name such as CON opened the device instead of a file, so that download failed or its bytes went nowhere; nothing left the downloads folder.

**Description.** `safe_file_name` checked a name for Windows device names before it cut the name to 200 bytes and trimmed the spaces and dots the cut exposed, so `CON` followed by about 200 spaces and one more character came out as `CON`. The device list also missed some names Windows reserves (`COM0`, `LPT0`, the superscript digits) and a stem with spaces before its extension. The `file_names` fuzz target found it.

**Fix.** The device-name check runs on the name that is kept, after every change to it, against the full reserved list.

**Residual.** None known.

**Test.** `a_device_name_is_judged_on_the_name_kept`; `fuzz_regressions_stay_fixed` replays the kept fuzz input.

### HOL-SEC-203: A wrong-typed keys.json ended the relay without its restart snapshot

**Severity:** Low (Impact M, Exploitability L). **Class:** A. **Fixed in:** relay 0.14 (883aa238). **Affected:** every relay release through 0.13.0 build 1.

**Impact.** The relay ended without its shutdown path, so every offline buffer, topic ring, parked kill signal, session and push token on the box was lost, and a start with the same file crash-looped. Only the operator's own root-owned file could trigger it.

**Description.** The license reader read the `enabled` field outside its parse's error handling. A `keys.json` whose `enabled` is not a boolean, or whose top level is not an object, threw from the reload timer into the network library, which ends the process. A second edit inside the same second was also never read.

**Fix.** One reader that never throws type-checks the file before any read and keeps the previous keys when it does not read. Both timer callbacks catch everything, and reloads compare the file's time to the nanosecond together with its size, inode and device.

**Residual.** A `keys.json` that does not read at start leaves the license gate off until the file is fixed, as invalid JSON always did.

**Test.** Relay `test_license_pool.cpp` (every wrong shape keeps the previous keys), live `deny_license_wrong_types`, and the `file_stamp.h` cases of `test_deny_list.cpp`.

### HOL-SEC-204: A self-hosted install's background push fetch dialled the official relay

**Severity:** Medium (Impact M, Exploitability M). **Class:** P. **Fixed in:** 0.14 (5965e6b9). **Affected:** Android installs on a self-hosted relay with UnifiedPush, from 0.12.0 through 0.13.0.

**Impact.** The official relay learned that a device uses Hollow, its device id and public key, its IP address, the room it asked for and when it got a push, although its person had chosen another relay to keep that metadata away from us.

**Description.** When a UnifiedPush wake finds the app killed, Android starts a background process that fetches the waiting messages itself. That process never received the relay the person picked, which only the running app knows, and fell back to the official relay. The iOS extension had the same fallback, reached only where a self-hosted relay has push credentials of its own.

**Fix.** The fetch reads the relay this install saved in its own database. A database it cannot read refuses the fetch, and only one that reads and holds no choice means the official relay.

**Residual.** None known.

**Test.** `w4_iospush_a_fetch_with_no_relay_given_dials_the_installs_own_relay`, `w4_iospush_an_unreadable_relay_choice_refuses_the_fetch`; a cold-process wake on an Android emulator against a self-hosted test relay.

### HOL-SEC-205: A received sticker pack was unpacked with no size limit as soon as its card showed

**Severity:** High (Impact M to H, Exploitability H). **Class:** A. **Fixed in:** 0.14 (89d3a85d). **Affected:** every release with sticker packs, from 0.10.0 through 0.13.0; the shards import in every release through 0.13.0.

**Impact.** Every member who viewed the conversation ran out of memory and the app ended, again on every open while the attachment stayed. Anyone who may post a file in a DM or a channel could do it, with no tap from the victim. Nothing was read or written.

**Description.** The chat card of a received `.hollow-pack` reads its manifest as soon as the file is on disk. The manifest was read whole, with no limit on what it inflated to, and the import read each sticker the same way before checking it, so a small pack could inflate about a thousand times. The `.hollow-shards` import had the same gap on a file the person picks.

**Fix.** Every entry of such a zip is read under a cap of its own and one budget for the whole file, counting the bytes it inflates to, and a refused entry still pays for what it inflated. Before the zip reader parses anything, the file's index is walked from its end and may list at most 128 entries for a pack and 65,536 for a bundle. The card reads one pack at a time, remembers a pack it refused and shows that it cannot open it.

**Residual.** None known; a pack inside its budget costs the viewer at most that budget, about 60 MiB.

**Test.** `a_pack_whose_manifest_unpacks_past_its_cap_is_refused`, `a_pack_stops_unpacking_once_its_budget_is_spent`, `a_pack_file_past_its_size_is_refused_before_it_is_read`, `review_t14_a_pack_listing_far_more_entries_than_a_pack_holds_is_refused` (with a peak memory check), `a_bundle_whose_manifest_unpacks_past_its_cap_is_refused`, `shards_together_stop_at_the_bundle_budget`; the widget tests of the pack card; a Windows fleet run with a pack whose manifest inflates to 1 GiB.

### HOL-SEC-206: Importing a shards bundle could replace a vault file's key or store shards no manifest names

**Severity:** Medium (Impact H, Exploitability L). **Class:** C. **Fixed in:** 0.14 (89d3a85d). **Affected:** every release with the evidence recovery pool through 0.13.0.

**Impact.** A held vault file's manifest (its key, name and content id) could be replaced, so the file a member recovered was someone else's bytes, and junk shards took the place of real ones. The person had to choose to import a bundle the attacker gave them.

**Description.** The import wrote every manifest a bundle carried over what was held and stored every shard for whatever server the bundle named. It used neither the live manifest gate nor the shard-write gate.

**Fix.** A bundle names no sender, so it is judged against what the device holds. For a server we hold and are a member of, a manifest only fills a gap, and only one the live gate would take; for a server we no longer hold, no manifest is added. A shard lands only under the server its held manifest names, through the shard gates, so only the bytes that manifest pins are stored.

**Residual.** An ex-member's bundle restores only the shards of manifests the device still holds.

**Test.** `a_bundle_for_a_server_we_do_not_hold_stores_nothing`, `a_bundle_never_replaces_a_held_vault_manifest`, `a_bundle_shard_that_does_not_hash_to_its_manifest_is_not_stored`, `a_bundle_manifest_is_judged_like_a_live_one`, `an_ex_members_bundle_restores_only_the_shards_of_manifests_it_holds`.

### HOL-SEC-207: A member could re-admit someone who left, on a spare ask from before their second leave

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.14.1 (82090231). **Affected:** 0.14.0.

**Impact.** A former member was listed as a member again against their will, so members' messages reached their devices until someone removed them. It needed a member with a modified client, a joiner whose clock ran ahead and a spare copy of an earlier rejoin ask.

**Description.** A rejoin's ask is stamped just after the joiner's own last leave, which can sit ahead of the wall clock. The live gate counted that stamp only when the request named the leave it follows, but the fold had no such rule, and the leave was not signed into the ask. A spare ask from an earlier rejoin could so re-open a membership in the fold after a second leave, whenever a member wrote an admission with it.

**Fix.** A rejoin ask whose stamp leads the joiner's wall clock signs the leave it follows and the time it was made (`hollow-join-ask3`), and the fold refuses an admission whose ask names a leave older than the one that closed the joiner's last membership. Every other ask signs the 0.14.0 bytes, so 0.14.0 members still read it.

**Residual.** Asks signed without that field stay under the 0.14.0 rule. A spare of a first join's ask made before a kick can still open a membership when a member writes the admission; closing that needs a fold change 0.14.0 replicas would not share, planned for 0.15.

**Test.** `a_spare_reask_folds_out_after_a_second_leave`, `a_rejoin_ask_binds_the_leave_it_follows`, `a_rejoin_without_a_clock_lead_signs_the_0140_ask`; harness `t15_a_member_readmits_no_leaver_on_a_spare_ask`.

### HOL-SEC-208: Linux desktop toasts handed a peer's words to the notification server as markup

**Severity:** Low (Impact L, Exploitability M). **Class:** C. **Fixed in:** 0.14.1 (250ae212). **Affected:** every Linux build with desktop toasts through 0.14.0.

**Impact.** A friend's or co-member's message or display name showed as formatting inside a system notification headed by Hollow, and on servers that allow them as a link or a local image. A NUL in the text closed Hollow's connection to the bus, so that toast was lost and GNOME took back the earlier ones.

**Description.** The toast body was a peer's message preview, passed to the notification server as it was. The notification spec lets a server read the body as markup when it says so, and GNOME and KDE Plasma do.

**Fix.** Hollow asks the server what it supports once per connection and escapes the body for a server that reads markup. The summary is never read as markup, and no string with a NUL reaches the bus. A server's error reply or a slow answer no longer replaces the connection.

**Residual.** None known.

**Test.** `test/linux_notifier_test.dart` "a markup server gets peer markup as literal text", "a plain-text server gets the body as typed", "no string reaches the bus with a U+0000 in it"; a probe on a real bus.

### HOL-SEC-209: A leader's catch-up responder could take the leader's KeyPackage unasked

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.15.0 (a8d54877). **Affected:** 0.14.0 to 0.14.4.

**Impact.** A member with a modified client who ranked next to the leader by standing could move the leader onto a copy of the group that member made, and through the fork rule every member that probes the leader. That cost repairs and new media keys. It revealed nothing the member could not already read.

**Description.** A device that holds a leaf hands its KeyPackage only to someone entitled to repair that leaf: the owner, the subgroup's coordinator, or the member its own election names to answer its catch-up. For the leader, that election names the next member by standing. The gate checked who the requester was and never whether this device had turned to it. So the leader's responder could ask for the leader's KeyPackage at any time in a healthy group, then seat the leader in its own copy with a Welcome the leader counted as asked for.

**Fix.** The responder may ask only within 120 s after this device turned to that member in that group, by an epoch probe, an epoch hint in a sync ask, a fork deferral or a repair ask. The stamps live in RAM and are bounded. Routine probes open that window in a healthy group too, so a 0.15 request also states the requester's copy of the group (epoch, `epoch_auth` digest, standing). Inside the window the responder is answered only when that copy says ours needs the repair. A request with no statement, as from 0.14, keeps the window rule.

**Residual.** The statement is optional and cannot be checked. A modified client that leaves it out or lies still gets the 120 s window after one of our probes, sync hints or repair asks, and only the member our election names may act in it. A 0.14 responder can still take the leader's KeyPackage inside that window until members update.

**Test.** `a_responder_repairs_a_held_leaf_only_after_we_invited_it`, `a_stated_copy_decides_whether_our_responder_may_repair_a_held_leaf`, `a_key_package_request_states_our_copy_of_the_group`, `a_carried_epoch_hint_invites_the_masters_repair`; harness `a15_leader_the_responder_never_repairs_the_leader_unasked`, `a15_leader_a_routine_probe_lets_no_responder_take_the_leaders_key_package`, `a15_leader_a_reconnect_lets_no_responder_take_the_leaders_key_package`, `a15_leader_a_fork_whose_copy_that_stays_is_behind_still_heals`. Mutation passes 6/6, 12/12 and 8/8 killed.

### HOL-SEC-210: The relay let a join-lock chain from before device proofs grow without one

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** relay 0.15.0 (a87dcb39). **Affected:** the official relay and every relay build from 0.14.0 through 0.14.4.

**Impact.** A removed or stolen owner, admin or mod device that kept the change key of a lock last moved by a 0.13 client could take the server's door and its ring control on that relay, until the owner reset the lock.

**Description.** Since 0.14 every join-lock link carries a device proof, and the relay takes a new link only from a device its roster authority counts. A chain the relay held from 0.13 had no proofs, and the rule let such a chain keep moving the 0.13 way, so a link signed with the newest lock's change key and no proof was taken from anyone. A device removed after it was handed that key could move the lock first. A link without a proof is never dead, so no counted member could fork past it.

**Fix.** The relay takes every new link only from a device it counts, on the extension path and, on the whole-chain path, for every link past the held newest lock. Links it already holds are still read, so an old chain republishes and compacts as before, and the owner's compaction or reset brings it under the 0.14 rule. Every 0.14 link writer signs with its device, so no 0.14 move is refused. The harness's relay model changes with it.

**Residual.** A member's republish of 0.13 links this relay never held is refused, and the owner's compaction puts the chain back only when an owner device holds the newest change key. The client fold of `JoinLock` operations still lets a link without a proof extend another; those operations are judged by the fold's device authority past the cut.

**Test.** C++ `a_link_without_a_proof_never_extends_a_held_chain` and the flipped pin in `test_dead_links`; Rust `join_lock::tests::a_link_without_a_proof_never_extends_a_held_chain` and `a_removed_device_cannot_extend_a_lock_it_holds_the_key_of`. Relay mutants M26 and M27 and Rust mutants R5 and R6 killed.

### HOL-SEC-211: A member on another relay could grow an island of the server the owner never sees

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.14.2 (f0b54bf3). **Affected:** every release with the join lock, 0.12.0 through 0.14.1 (issue #151).

**Impact.** People the owner never admitted, and could not see or remove, read and posted in a copy of the server with real members, and their admission reached the owner's own copy once the member came back.

**Description.** Nothing bound a server to a relay. A member who switched relays kept the server and put its join lock on the new relay, which any socket that shows the owner's roster can arrange, and an attacker's own relay need not check at all. The member's invites then admitted people there, seated them in the encryption group and talked with them, while the owner on the server's real relay saw none of it.

**Fix.** A server names its home relay in an owner-signed setting, read only when the anchor owner's own op wrote it. A new server names its owner's relay at creation; an older one gets it from its owner's device once. A device whose relay is not the server's home sends nothing for that server through that relay (no room join, lock, answer, Welcome, commit, ring write or file), and the app shows the server read-only with one notice and the relay switch dialog. Invites stamp the home relay.

**Residual.** A member with a modified client, or one still on 0.14.1, can still admit people on another relay. Those admissions reach the owner's copy when that member returns and are judged like any member's admission; the owner's answer is to remove them.

**Test.** Harness `i151_a_member_on_another_relay_serves_nothing_for_the_server`, `i151_a_joiner_answered_on_another_relay_stops_at_the_home_it_learns`, `i151_only_the_owner_names_the_home_relay`, `i151_the_owner_names_a_missing_home_and_servers_follow_the_owner`; unit `op_allowed_ingest_matrix` (home relay rows).

### HOL-SEC-212: The relay host check passed every sudo rule on a host set to another language

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** the relay setup, on 2026-11-20 and in 0.14.2 (5ebafeac). **Affected:** every relay setup since the service-account check.

**Impact.** On a host whose locale is not English, a service account that may become root was reported as one that cannot. The check only reports; it never grants anything.

**Description.** The check looked for the English words "may run" in `sudo -l`, which sudo translates, and an answer it could not read at all also passed.

**Fix.** Both sudo calls run in the C locale, and any answer without one of the two known lines fails as unreadable.

**Residual.** None known.

**Test.** `host_check_tests.sh` "sudo is asked in the C locale"; the unreadable-output cases in `sudo_matrix_tests.sh`.

### HOL-SEC-213: The TURN port check could take a local program for coturn by its name

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** the relay setup, on 2026-11-20 and in 0.14.2 (5ebafeac). **Affected:** every relay setup since the stray-listener check.

**Impact.** A local program listening inside the TURN port range passed as coturn, so the check said ok while TURN could reach it. The firewall rule itself did not change.

**Description.** The check read each listener's owner from the first `pid=` on its `ss -p` line, after the program's own name, which a local program chooses.

**Fix.** The pid is read from the end of the line, which the name cannot reach; a line in any other shape counts as a stray listener.

**Residual.** None known.

**Test.** `test_turn_port_lock.sh` `a_listeners_own_name_cannot_pass_for_coturn` and its box twin.

### HOL-SEC-214: A self-hosted relay kept its old public address in TURN after the address changed

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** the relay setup, on 2026-11-21 and in 0.14.2 (d48ec870, f924f4a5, 5765b584). **Affected:** every relay set up with a DuckDNS name or its own domain, through 0.14.1.

**Impact.** A relay's TURN server could still send UDP to the high ports of an address that was no longer the operator's, and calls through TURN and the forwarder failed until someone ran the setup again.

**Description.** The setup wrote the machine's public address once, at install, into coturn's settings, the TURN port lock and the media forwarder. A home relay on a dynamic address kept its name current through dynamic DNS, so chat followed a new address while TURN and the forwarder did not, and the old address stayed an allowed TURN peer.

**Fix.** An address follower runs every five minutes for relays with a name, and asks only this machine's own DNS, never a third party. It takes a new address only once it is proven to be this machine, and never a private one. The proof is an address on one of its interfaces, or a TLS handshake there that completes with the relay's own key and, with TURN on, a TURN answer signed with the relay's TURN secret. It rewrites the three places together, keeps the old peer locked until coturn has restarted on the new one, and drops an old address only after half an hour of agreeing evidence. `check-host.sh` names any file whose address the name does not point at.

**Residual.** Behind a router without NAT loopback, a changed address waits for the operator to confirm it; a name answered with a LAN address freezes the follower; a forwarder-only relay moves only to an address one of its interfaces holds. `SELF_HOSTING.md` lists these.

**Test.** `address_follow_box_test.sh` in Ubuntu 24.04 and Debian 12 boxes, among them `a_proven_change_rewrites_all_three_and_drops_the_old_peer`, `an_impostor_address_rewrites_nothing`, `a_passthrough_proxy_for_443_alone_is_not_taken`, `a_private_address_is_never_taken` and `the_lock_holds_old_and_new_peers_while_coturn_restarts`.

### HOL-SEC-215: A device the recovery phrase added raised no warning on the identity's other devices

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.14.3 (7fa286cc). **Affected:** 0.12.0 through 0.14.2.

**Impact.** The person learned of a device added with the recovery phrase only from the device list or a contact's warning. Adding one needs the phrase, which already is the identity.

**Description.** The identity's other devices recorded "a device was added" only for a device a sibling vouched for. A device the phrase admitted, or one a phrase recovery kept, became a member with no alert anywhere.

**Fix.** A device newly counted whose root is a phrase admission or a recovery's keep set raises the alert on the other devices, saying it was added with the recovery phrase. The device itself and upgrade admissions raise nothing.

**Residual.** None known.

**Test.** `a_device_the_phrase_admits_alerts_our_other_devices`, `a_device_a_recovery_keeps_alerts_our_other_devices`, `the_device_the_phrase_admitted_alerts_nothing_about_itself`; harness `pr_the_phrase_alert_reaches_a_sibling_that_was_hidden`.

### HOL-SEC-216: A device that first held a server after the moment of loss settled it from its own records

**Severity:** Medium (Impact H, Exploitability M). **Class:** A. **Fixed in:** 0.14.3 (edfce376). **Affected:** 0.14.0 through 0.14.2.

**Impact.** What a lost device did in a server before the person lost it stopped counting: renames, channels, roles and admissions. It followed an honest removal or recovery typed on a device newer than that moment, which a Welcome phrase restore makes common.

**Description.** A lost-device removal, or a phrase recovery, settles each server from the remover's own records from before the moment the person names. The settling never checked that the remover held the server before that moment. A device that first held it later had no restore point from before it, so an owned server settled back to its founding state and a member server got a retire that kept none of the lost device's ops.

**Fix.** A server is settled only where this device held it before the moment named. An owned server it did not hold then goes to the members, whose records restore it; a member server gets no retire from this device. "Longer ago, or not sure" takes each server's oldest restore point held here.

**Residual.** An owned server the members restore keeps only what a checkpoint from before the moment holds, until the person picks a point.

**Test.** `pr216_a_device_that_held_nothing_before_t_keeps_what_the_lost_device_did_before_t`, `pr216_a_recovery_typed_on_a_device_that_joined_after_t_settles_nothing_and_asks_the_witnesses`, `pr216_a_member_server_first_held_after_t_gets_no_retire_from_the_remover`, `held_before_judges_against_t_not_the_recovery`.

### HOL-SEC-217: A phrase restore beside its own database kept the old device's Olm account

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.14.3 (7fa286cc). **Affected:** 0.12.0 through 0.14.2.

**Impact.** Two devices encrypted from the same Olm chains, so they reused message keys where the relay sees the ciphertext, and shared one-time keys. It needed the original device still running beside a restored copy of its data.

**Description.** A phrase restore that kept the identity's database minted a new device but took the old device's Olm account and sessions as its own. The same code overwrote the device key when only the master key file was lost, so the old device stayed counted with no key anywhere.

**Fix.** The restore keeps the old device only when its key opens here, it is not the master, the roster counts it and the database's MLS credential names it; a recovery never keeps it. Every other restore drops the old device's Olm account, sessions, read marks, nonces and MLS rows first (history stays) and writes the new device key last.

**Residual.** None known.

**Test.** `a_restore_that_mints_a_device_beside_its_own_database_starts_a_fresh_olm_account`, `a_restore_over_a_lost_key_file_keeps_its_counted_device`, `a_restore_never_keeps_a_device_its_roster_does_not_count`, `a_recovery_restore_always_mints_a_device`.

### HOL-SEC-218: A phrase admission dated before the identity's current base counted nowhere

**Severity:** Low (Impact L, Exploitability L). **Class:** A. **Fixed in:** 0.14.3 (7fa286cc). **Affected:** 0.12.0 through 0.14.2.

**Impact.** A restored device was cut off from contacts and the relay while it believed it belonged, and the lock then named the wrong cause.

**Description.** A phrase admission counts only when it is dated after the identity's current base. The restore dated it by the machine's clock alone, so a clock behind, or a base signed by a device a few minutes ahead, left the new device uncounted.

**Fix.** The restore dates its statement after the newest one the device holds, as the in-app phrase paths do. A device whose admission the base outdated is told to type its phrase again, which signs a statement dated after that base.

**Residual.** None known.

**Test.** `an_admission_dated_before_the_current_base_never_roots`, `a_restore_beside_a_held_roster_dates_its_admission_after_its_newest_statement`, `roster_status_says_too_early_for_an_admission_the_base_outdated`; harness `pr218_a_restore_on_a_clock_behind_asks_for_the_phrase_again_and_then_counts`.

### HOL-SEC-219: A removed access key left the fetch and guest connections it let in open

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** relay 0.14.3 (774d75fc). **Affected:** every relay with access keys, through 0.14.2.

**Impact.** A person whose access key the operator removed kept a background fetch or a guest view on a members-only relay until that connection closed by itself.

**Description.** A reload that removed a key closed the key's connections by looking them up among full connections only, so the fetch and guest connections the same key let in were never found.

**Fix.** A seat belongs to the connection that took it, so a removed key closes every connection it let in, of any kind, and admits nobody afterwards. The close handler gives every seat back, whatever ended the connection.

**Residual.** None known.

**Test.** Relay live `license_revoked_key_closes_every_socket`, `license_every_path_back_to_zero`; relay unit `test_license_pool`.

### HOL-SEC-220: A members-only relay whose keys.json did not read at boot ran open

**Severity:** Medium (Impact M, Exploitability L). **Class:** C. **Fixed in:** relay 0.14.3 (5e153b1f). **Affected:** every relay with access keys, through 0.14.2.

**Impact.** Anyone could use a relay its operator had limited to key holders, and stayed connected after the file was fixed. It needed the operator's `keys.json` to be unreadable at start, by a typo or the wrong permissions.

**Description.** A `keys.json` that was there but did not read at start left the access-key gate off. Once the operator fixed it, the reload closed only connections holding a seat of a removed key; those let in while the gate was off held none, so they stayed, as did their sessions waiting to resume.

**Fix.** A key file that does not read at start refuses every login with an answer clients retry, until a reload reads it. A reload that turns the gate on closes every connection the open gate let in and ends the waiting sessions it no longer admits; one that turns it off closes nobody. `check-host.sh` fails while the relay cannot read its key file.

**Residual.** None known.

**Test.** Relay unit `test_license_pool` ("an unread keys file refuses every login, with a key or without"); live `test_license_unread`, `license_gate_on_ends_the_keyless`, `license_gate_off_kicks_nobody`, `test_license_grace`; `run_live.sh` "--check-keys fails only a keys file that does not read".

### HOL-SEC-221: A settling dropped the founding op of a server the lost device founded

**Severity:** Low (Impact M, Exploitability L). **Class:** A. **Fixed in:** 0.14.3 (84a80693). **Affected:** 0.14.0 through 0.14.2.

**Impact.** A lost-device removal or a phrase recovery left such a server unsettled, so what only a settling undoes, such as a checkpoint the lost device signed after it was lost, could stay in force. No attacker was needed.

**Description.** A settling counts a dropped device's op only when this device stored it before the moment named. A server's founding op is one of its founder's ops, so on a server the lost device founded it dropped whenever it was stored at or after that moment, which "not sure" always gives. Without it the settling had nothing to fold from and was never written.

**Fix.** The settling keeps the founding op the fold founds on, whoever wrote it and whenever it was stored here, and folds no other founding op. Every other op of the lost founder stored after the moment still drops, as the design intends for a vague answer.

**Residual.** None known. By decision, a "not sure" settling of a server the lost device founded, with no restore point before the moment, undoes everything that device did there.

**Test.** `a_not_sure_settling_stands_on_the_founding_op_the_lost_device_wrote`, `a_settling_stands_on_the_founding_op_the_fold_chose_whenever_stored`, `a_settling_folds_no_founding_op_but_the_stand`; harness `pr216_a_not_sure_recovery_dropping_the_founding_device_settles_its_server`.

### HOL-SEC-222: A removed device could found a held server a second time

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.14.3 (12fbcc06, 3e10e724). **Affected:** 0.14.0 through 0.14.2.

**Impact.** A device the roster removed could rewrite a server's founding op, its name and founding clock included, on every replica that folds the server from the start. It needed the master key a lost or stolen device holds.

**Description.** Past a server's cut only ops from counted devices fold, but the founding op is exempt, since it anchors the server whichever device wrote it. The exemption covered every founding op, not only the one a replica held, so a removed device could sign another of the same id with any name and clock, and a replica folding from the start took the one with the lowest clock.

**Fix.** A replica founds each server on one founding op, chosen only from the ops it holds and its view of the owner's roster, never by arrival order: a counted device's first, then a listed device's, then the earliest clock, then the content id. A later one is refuted by an earlier counted op of the owner. The same choice runs at ingest, in every rebuild and in the settling.

**Residual.** While the founding device is uncounted and no retire endorses the real op, a second founding op it signs differs in nothing a replica can weigh, so the earlier clock founds and the founding name can change where nothing renamed the server since. For new servers, a founding nonce that also commits to the clock and the name is planned.

**Test.** `a_second_founding_op_from_a_removed_device_founds_nothing`, `two_replicas_with_the_same_founding_ops_found_the_same_server`, `a_later_founding_op_is_refuted_by_an_earlier_counted_op_of_the_owner`, `only_a_counted_op_of_the_owner_refutes_a_founding_op`; harness `pr222_a_lost_founders_second_founding_op_changes_only_the_founding_name`.

### HOL-SEC-223: A "not sure" settling undid the owner's home relay

**Severity:** Low (Impact L, Exploitability L). **Class:** A. **Fixed in:** 0.14.3 (db4a011d). **Affected:** 0.14.2.

**Impact.** For a short time the server named no home relay, so HOL-SEC-211's rule was off there and a member on another relay was not told the server lives elsewhere.

**Description.** The owner's device that creates a server names its home relay at once, so on a server the lost device founded the home op was that device's too, and a "not sure" settling dropped it with the rest until an owner device named it again.

**Fix.** The settling keeps the owner's op naming the relay this device dials as the home, whoever wrote it. A home op naming another relay keeps the ordinary rule.

**Residual.** None known.

**Test.** Unit `a_settling_keeps_only_the_home_op_naming_the_relay_this_device_dials`; harness `pr222_a_not_sure_settling_keeps_the_home_relay`.

### HOL-SEC-224: A variant at an endorsed op's key read as endorsed

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.14.3 (3ec9eb23). **Affected:** 0.14.0 through 0.14.2.

**Impact.** One op a retire kept for a removed device dropped out of the server's history. It needed the removed device's key and its identity's master key.

**Description.** A retire names each op of a removed device it keeps by author, clock and content id. The check compared that id with the id of the op held at the same author and clock, not of the op being judged, so a variant at that key signed by the same removed device read as endorsed and could take the endorsed op's place.

**Fix.** The check compares the retire's content id with the judged op's own content id.

**Residual.** None known.

**Test.** `crdt::verdict::tests::a_variant_at_an_endorsed_ops_key_is_not_endorsed`.

### HOL-SEC-225: A floor mark named the op held at its base's key

**Severity:** Low (Impact L, Exploitability L). **Class:** A. **Fixed in:** 0.14.3 (0a6e396a). **Affected:** 0.14.0 through 0.14.2.

**Impact.** During an owner's recovery a member's floor mark could name the wrong checkpoint or fall back to its stale base, so the floor it held was older or missing. It needed the dropped owner device's key and the master key to sign a variant at a checkpoint's clock.

**Description.** The same mix-up as HOL-SEC-224 sat in three paths of the floor round, which took the content id of the op held at a checkpoint's key instead of the checkpoint's own.

**Fix.** The three paths use the op's own content id.

**Residual.** None known.

**Test.** `crdt::hold::tests::a_floor_pick_matches_an_answered_checkpoint_by_its_own_content`, `a_floor_mark_after_restart_names_the_recorded_base_by_its_own_content`.

### HOL-SEC-226: The relay setup read OpenSSH 10.5's password logins as off

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** the relay setup, on 2026-11-22 and in 0.14.3 (6694bc35). **Affected:** every relay setup on OpenSSH 10.5 or newer (Ubuntu 26.10), through 0.14.2.

**Impact.** The setup and `check-host.sh` reported SSH password logins as off while sshd took them, so the advice to turn them off never showed. Nothing was opened.

**Description.** OpenSSH 10.5 prints the keywords of `sshd -T` in mixed case, where every earlier release printed them in lower case. No line matched, and an answer that named nothing counted as "password logins off". The root login check also passed when sshd printed nothing.

**Fix.** Every reader lowers the keywords and fails when sshd cannot answer, so the state is unknown, never off; root's login passes only for a value sshd printed and the check knows to be safe.

**Residual.** None known.

**Test.** `run_tests.sh` `t_ssh_ports` (`sshd_settings_read_in_any_case`, an OpenSSH 10.5 fixture), `host_check_tests.sh` `t_host_ssh` (`an_sshd_that_cannot_say_fails_closed`), `systemd_box_test.sh`.

### HOL-SEC-227: A device away at an in-app phrase recovery never learned it

**Severity:** Medium (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.14.3 (556dbcc5, 0d028ac7). **Affected:** 0.14.0 through 0.14.2.

**Impact.** A lost or stolen device the person recovered the identity from kept running unlocked and never started its erase, although contacts and the relay that held the recovery already refused what it sent. It needed that device to be offline past its relay session's grace when the recovery ran.

**Description.** A recovery typed into the app starts a new base that leaves out every device the person did not keep. A left-out device that was offline missed the live notice, and the hand-off on its return told only devices a removal named, which a recovery does not.

**Fix.** In the identity's own room, a device the roster does not count is handed the roster when it appears, so it learns it was left out. The hand-off is bounded, since anyone with the master key can mint device ids: once per roster revision per device, and at most eight rosters a minute.

**Residual.** None known.

**Test.** Harness `hol_sec_227_an_inapp_recovery_reaches_a_device_away_past_its_grace_on_return`, `pr_b_old_devices_learn_a_welcome_recovery_online_and_on_their_return`, `pr_b_the_own_room_hand_off_skips_another_identitys_device`, `pr_b_the_own_room_hand_off_is_bounded_for_fresh_and_churning_ids`.

### HOL-SEC-228: A carry to our own devices could miss one that left before delivery

**Severity:** Low (Impact L, Exploitability L). **Class:** A. **Fixed in:** 0.14.3 (81e9e3bf, b8b2595a). **Affected:** 0.14.0 through 0.14.2 for the age gate; removal and leave ops since 0.12.1.

**Impact.** A phone kept showing age-restricted servers after a computer of the identity turned them off, or kept a server we had left, until the two devices next met. No attacker was involved.

**Description.** A change sent to every device of our own identity picked a present device's room only when it was delivered. If that device's last room leave landed in between, the change waited in the sender's memory and was lost when the sender went offline first.

**Fix.** The route is fixed when the change is sent, pinned to a room the device rejoins on every connect (our own room, else our inbox), so the relay holds it for the device's return.

**Residual.** None known.

**Test.** Unit `olm_lane::tests::an_own_device_that_leaves_before_delivery_still_gets_the_carry`; harness `agegate_an_off_delivered_after_the_phone_left_still_reaches_it`, `md_a_hidden_sibling_drops_a_server_we_leave_at_once`, `mock_relay_drops_the_directs_the_relay_drops`.

### HOL-SEC-229: A recovery asked the person to approve the device it had just cut off

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.14.3 (447cfab4, f75f41bb, 611b3979). **Affected:** the in-app phrase recovery, 0.12.0 through 0.14.2.

**Impact.** One tap re-admitted a device the person had just said someone else may hold, and the prompt called it a restored backup of theirs.

**Description.** A device a phrase recovery cuts off learns it and, since anyone with the master key may ask to join, asks again at once. The recovered device then showed the pop-up a restored backup gets, on every start, and the device list offered Approve beside it.

**Fix.** Each device records which devices a recovery cut off, inside the roster fold's own transaction, and marks the base, so a device that asks to join later is treated as possibly one of them. No such device is offered as a backup or in a pop-up; the device list names it for what it is. It can be let back in only by a deliberate act on its row, after a confirmation, or by typing the phrase on that device. Who counts does not change.

**Residual.** The record is local. A device that joins the identity after the recovery has it only through its link snapshot, and a device that never held the earlier base treats askers as backups.

**Test.** Harness `pr_c_a_recovered_device_is_not_prompted_to_approve_the_device_it_cut_off`, `pr_c_an_inapp_recovery_is_not_prompted_to_approve_the_device_it_cut_off`; unit `roster_book::tests::a_recovery_records_the_devices_it_cut_off`, `rev229_a_fresh_key_after_a_lost_recovery_is_not_offered_as_a_backup`; widget tests in `pending_device_dialog_test.dart`.

### HOL-SEC-230: A recovery on a server with no checkpoint dropped every member its lost device admitted

**Severity:** Medium (Impact M, Exploitability M). **Class:** A. **Fixed in:** 0.14.3 (854a1d6c, 5c166763, 7be90a60). **Affected:** the in-app phrase recovery, 0.14.0 through 0.14.2.

**Impact.** Every member, channel, role and setting the owner's dropped founding device wrote left the fold at each member that heard of the recovery, with their encryption-group leaves, until the kept device's settling landed. No attacker was needed; it followed the owner's own recovery, on most servers. On the Welcome restore as first built for 0.14.3 the loss was permanent, which the fix closed before release.

**Description.** On a phrase-rooted server an op counts only while its author's roster counts the device that proved it, and checkpoints are written only after 2,000 ops, so most servers have none. The hold that keeps members' seats while a recovery is in progress formed only when a held checkpoint stopped being eligible, so with no checkpoint it never formed.

**Fix.** The owner checkpoints a cut server soon after its first change, then at most hourly while it changes. With no checkpoint held, the hold keeps the whole fold as it was. A member that holds no checkpoint from before the moment named sends a signed record of the dropped device's ops, from which the recovering install restores the server.

**Residual.** None known.

**Test.** Harness `w3c1_a_recovery_on_a_server_without_a_checkpoint_keeps_its_members`, `w3c1_an_owner_checkpoints_a_cut_server_soon_after_its_first_admission`, `pr_a_a_fresh_install_restores_members_from_the_owners_early_checkpoint`, `pr_a_a_fresh_install_restores_a_server_that_never_checkpointed_from_members_records`.

### HOL-SEC-231: A recovery that dropped a moderator's device undid its moderation in the owner's fold

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.14.3 (5c166763). **Affected:** 0.14.0 through 0.14.2.

**Impact.** A ban, kick, admission or grant a moderator's device wrote stopped counting at the owner and at every member that heard of the moderator's recovery, so a banned member was a member again. It followed the moderator's own recovery on any server with no checkpoint.

**Description.** The recovery hold looked only at the base the owner's devices write. When a moderator's recovery dropped the device that banned someone, the owner's fold dropped the ban, and a moderator recovering on a fresh install never wrote the retire that would have kept it.

**Fix.** When a rebuild would drop folded ops of a device the view no longer counts, for another identity, the replica records those ops and keeps counting them until that identity's retire, the view or the owner's newer base decides them. Nothing the device writes later counts.

**Residual.** None known.

**Test.** Harness `rev_f5b_a_recovery_dropping_a_moderators_device_keeps_its_ban`; unit `crdt::hold::tests::a_moderators_dropped_device_keeps_its_ban_in_the_owners_fold`.

### HOL-SEC-232: A recovery stored while the node was down opened no hold at the next start

**Severity:** Medium (Impact M, Exploitability M). **Class:** A. **Fixed in:** 0.14.3 (5c166763). **Affected:** 0.14.0 through 0.14.2.

**Impact.** A member that took the owner's recovery roster while its app was stopped restarted straight into the step-back: the members, seats and encryption-group leaves of the dropped device's admissions went, with no hold and no notice. The push fetch keeps roster removals while the app is closed, so no attacker was needed.

**Description.** The recovery hold was opened only inside a live rebuild. A roster stored while the node was down met the saved rows only in the start-up restore, which refolded under the new view directly.

**Fix.** A restart that refolds judges both recovery triggers against what the saved rows folded, and a hold it opens is saved with the start-up changes.

**Residual.** None known.

**Test.** Harness `rev_f5b_a_recovery_stored_while_the_node_is_down_still_opens_the_hold`; unit `crdt::hold::tests::a_recovery_stored_while_the_node_was_down_opens_the_hold_at_restart`.

### HOL-SEC-233: Two exports at once could ship a database copy with the device's secrets still in it

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.14.4 (09ec7af1). **Affected:** 0.12.0 through 0.14.3.

**Impact.** A backup file or a linked device's snapshot could carry this device's Olm account and sessions, its MLS state and any stored recovery phrase, so whoever later held it could act as this device. It needed two exports crossing inside a short window: a backup during a device link, or two backups.

**Description.** Every export copies the live database to a scratch file, deletes the device's own secrets from that copy and reads it back. The scratch file had one fixed name, and nothing kept two exports apart. A second export that started between the first one's scrub and its read put a fresh, unscrubbed copy under that name, and the first export shipped it.

**Fix.** Exports run one at a time under a process lock held until their scratch files are gone, and each names its copy afresh, so it reads back and removes only the file it scrubbed. The next export removes a copy that a crash left behind.

**Residual.** The lock is per process; a second process exporting from the same data root would rely on the fresh names alone, and none does.

**Test.** `two_exports_at_once_each_ship_their_own_scrubbed_copy`, `an_export_names_its_copy_afresh_and_sweeps_a_cut_short_ones`, `a_snapshot_whose_scrub_fails_never_lands`.

### HOL-SEC-234: A member a recovery settling dropped could keep the server's join key

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.14.4 (0f423e3b). **Affected:** 0.14.3.

**Impact.** A member that the owner's restore dropped, typically one let in by the lost device, kept a working invite key after the settling. It could ask to join again or hand the link on, which the settling's key change exists to stop.

**Description.** When a fresh install restores an owned server from members' witnesses, it holds the server long before the person picks a restore point, and in that window the owner's missing-key tick set a new join key. Members still holding the server under the recovery hold served that key to every peer the hold kept, the members the settling would drop included, and the settling then kept the key because a counted owner device had set it after the cut. An invite reset during the hold went the same way. Over MLS, the only guard counted a seat the hold keeps.

**Fix.** A key stands at a settling only when an earlier settling put it in force; any other key is replaced by a fresh one minted inside the settled state and published after the settling. During a hold, an op that carries the join key, a door or a checkpoint goes only to a peer whose admission the new view counts, on every path that hands one out: the MLS copy, the Olm twin, the sync answers, the join answer, re-sent ops and the floor's carry. Such an op never floods the WebRTC gossip mesh, and a member prunes from its mesh every peer its fold no longer keeps.

**Residual.** A member the lost device admitted before the moment the person names gets no key set during the hold until the settling lands. A server settled by 0.14.3 keeps the key that settling left until its next settling or an invite reset.

**Test.** Harness `a_restore_settling_reaches_no_member_it_drops_live`, `a_settling_reaches_no_member_it_drops_live`, `sec234b_a_kept_member_and_its_newcomer_get_the_key_during_the_hold`, `rev234_a_join_key_taken_over_olm_never_floods_the_mesh`, `an_invite_reset_after_a_kick_never_reaches_the_kicked_member`; unit `a_key_set_outside_a_settling_never_stands`, `during_a_hold_only_a_member_the_new_view_admitted_takes_a_secret`, `the_author_prunes_a_neighbour_its_fold_no_longer_keeps_before_it_floods`.

### HOL-SEC-235: An invite key in force before the owner lost a device kept admitting during the recovery hold

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.14.4 (e035ff27, 84f8d5d6, 4ebc5774). **Affected:** 0.14.3.

**Impact.** Whoever held the owner's lost device knew the invite key in force, so people it handed the link to could join while the restore waited, and they stayed members after the settling. It needed the key to have been set by an owner device the recovery keeps.

**Description.** During the recovery hold, members refused only a key the lost device had set itself. A key another owner device set before the loss went on admitting, although the lost device knew it too, and the owner's own devices, which never enter a recovery hold, admitted on it as well.

**Fix.** The join key is judged by its stamp against the owner identity's newest cut, the same rule on members and on the owner's devices. While the key in force dates from at or before that cut, a newcomer's ask waits: no answer, no ring resolution and nothing kept, and the ask stays open. Old links stay paused until a key set after the cut replaces it, and the owner is told, with a button to reset the link; other members see that links are paused and are shown none. A newcomer let in on an old key by a member that had not heard of the cut takes no key, door or checkpoint, and the settling drops it.

**Residual.** A removal statement carries no time, so a member that opens no hold for the owner's lost device admits on the old key until the settling, which then drops whom it admitted. Invite links shared before the loss stop working until the person sets a new one.

**Test.** Harness `a_key_in_force_at_the_trigger_admits_nobody_during_the_hold`; unit `a_key_in_force_at_the_owners_recovery_waits_until_a_new_one_is_set`, `a_hold_that_ends_without_a_settling_keeps_the_old_key_waiting`, `on_a_server_we_own_a_key_from_before_our_cut_off_waits`, `a_stale_admission_during_the_hold_takes_no_fresh_key`, `join_verdict::tests::a_key_from_before_the_owners_cut_leaves_a_newcomer_unanswered`, `record::tests::a_settling_keeps_no_newcomer_let_in_after_the_cut_off_on_an_older_key`.

### HOL-SEC-236: Sharing a room with us was enough to get a key request from each of our devices

**Severity:** Low (Impact L, Exploitability H). **Class:** P. **Fixed in:** 0.14.4 (36bb3d5a). **Affected:** every release since the WebSocket transport, through 0.14.3.

**Impact.** A stranger learned which of our devices were online and got a request signed by each device's key. Nothing else opened to it.

**Description.** Every node sent a signed key request on its own to each device that joined a room it was in, and to each device a room's member list named. A stranger in a legacy server's room, which no join lock hides, or in our inbox room, which anyone may enter to leave a friend request, got one from every device of ours that was online, and the 30 s sweep asked again.

**Fix.** A key exchange starts unasked only with a related device: one of our own, a member of a server we hold, a bound leaf of a group we hold, a friend, or someone we sent a request to; never a revoked or blocked device. A relationship that begins later keys the device at once, so admitted meeting peers and new co-members can call before their first offer. A call signal to a device with no session waits for one instead of being lost, and after its Welcome a joiner asks for profiles only from devices it can place.

**Residual.** A stranger's own key request, key bundle or undecryptable frame is still answered, since it already knows our device then.

**Test.** Harness `t7_keyx_a_stranger_in_a_legacy_server_room_draws_no_key_request`, `g13_sweep_rekeys_a_friend_but_never_a_stranger_in_the_room`, `t7_keyx_admitted_meeting_strangers_reach_each_others_call_at_once`, `t7_keyx_a_joiners_welcome_asks_no_stranger_in_the_room`; unit `only_a_relationship_starts_a_key_exchange`, `a_revoked_or_blocked_device_starts_no_key_exchange`.

### HOL-SEC-237: Any co-member could learn a member's IP address with no click

**Severity:** Medium (Impact M, Exploitability H). **Class:** P. **Fixed in:** 0.14.4 (f5eb9f9e, 5222fce7). **Affected:** every release through 0.14.3.

**Impact.** Anyone who joined one of our servers, open invites included, learned our public and local IP addresses, a hint to where we are and a target for flooding.

**Description.** With "Always relay calls" off, the default, every WebRTC connection offered direct candidates. The data channel admits friends, our own devices and anyone sharing a server with us, and the app answered such an offer by itself, so a co-member got our addresses without any action from us. Voice channels, meetings and screen-share watches exposed them to everyone in the session the same way, and every connection also asked Google's and Cloudflare's public STUN servers. The whitepaper said the exposure was limited to people in a session the user joined.

**Fix.** A connection with a friend or one of our own devices stays direct unless "Always relay calls" is on. Any other connection is relay-only on our side, the answering side included, unless the new setting "Direct connections with non-friends" is on. One verdict in the node decides it per connection from the peer's master identity, and the app builds each connection with it; a relay-only leg also strips every non-relay address from what it sends, and the node scrubs every outgoing signal the same way. Member-run media forwarders serve only peers both ends may connect to directly. The relay's own coturn is the only STUN server, and the Privacy Policy says who can see an IP address.

**Residual.** On a relay without TURN, connections with non-friends fail unless both people allow direct connections, and the app says so. A connection already open keeps its route until a restart. The relay operator's forwarder still sees the address a device connects from.

**Test.** `test/nonfriend_relay_only_test.dart`, `test/vc_forwarder_share_audio_test.dart`, `node::ice_privacy::tests`, harness `t7ip_a_data_channel_to_a_non_friend_carries_no_direct_address`, `t7ip_always_relay_keeps_a_friends_call_signals_off_direct_addresses`, `t7ip_each_voice_leg_picks_its_own_policy`, `t7ip_our_forwarder_judges_every_leg_before_serving`.

### HOL-SEC-238: The updater could apply a file another download was still writing, had no size cap and no way back

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.14.4 (618bc10a). **Affected:** every desktop release through 0.14.3.

**Impact.** A Cancel and a second Download while a download ran could let bytes no hash had covered reach the extractor, which matters only with a hostile update host. A hostile or broken host could also fill the data disk or hold a download open for good, and a failed copy on macOS or Windows left no working app.

**Description.** Cancel only set the status back to idle, so the first download's loop carried on and applied the archive the second one was still writing to the same file; the hash covered each stream as it arrived, never the file that was extracted. The download had no byte limit and no timeout. The macOS script deleted the installed app before copying the new one, and on Windows `xcopy` wrote over the live folder.

**Fix.** Each download writes its own file and renames it into place only once its size and SHA-256 match the signed manifest; a cancel or a newer download stops the old one at once. The apply step takes the archive under a name no download writes and hashes it as it sits on disk before extracting, on every platform. The signed manifest now carries each download's size: a download is refused when it announces another length, stops when it passes it, and ends after 60 s with no byte or at an overall deadline. macOS and Windows install beside the old build and swap by rename, and go back to the old build when the new one is not running after 8 seconds.

**Residual.** None known.

**Test.** `test/updater_overlap_test.dart`; `integrity_tests::two_downloads_never_write_one_file`, `the_apply_rehashes_the_archive_before_extracting`, `a_download_is_capped_at_its_signed_size`, `a_trickling_download_ends_at_its_deadline`; `sign_refuses_a_hashed_download_without_a_usable_size`; `the_macos_update_rolls_back_when_the_new_bundle_dies`, `update_bat_tests::a_new_build_that_dies_is_swapped_back`.

### HOL-SEC-239: A video texture was freed while the raster thread still read it

**Severity:** Medium (Impact M, Exploitability L to M). **Class:** A. **Fixed in:** 0.14.4 (b853a321). **Affected:** every desktop release with the forked flutter_webrtc, through 0.14.3 (issue #166).

**Impact.** A use-after-free or a corrupted map in the desktop video renderer, seen as a crash when a share stops. A peer drives it by turning a camera or a share on and off, plus a timing window.

**Description.** The engine copies a renderer's pixels on its raster thread while Dart disposes renderers on the platform thread and WebRTC threads deliver frames. On Linux, dispose freed the renderer and its texture at once, under a copy in flight, and the texture table was read from WebRTC threads without a lock. On Windows the dispose callback ran on the raster thread and changed the renderer map there. On every desktop a new track's first frame replaced the pixel buffer the engine was reading, and both task runners ran tasks while holding their queue lock, which could deadlock.

**Fix.** Dispose takes the renderer out of the map on the platform thread and hands its last reference to the registrar, which releases it on the platform thread; Linux keeps the texture 2 s after the engine stops looking it up. The pixel buffer is made once per renderer, the event channel state is locked, and the task runners run each task outside their lock.

**Residual.** The 2 s Linux delay is a margin, not a proof: a GPU stall longer than that could still read a released texture.

**Test.** `packages/flutter_webrtc/linux/test/run_native_tests.sh` (`texture_registrar_race_test.cc` under ThreadSanitizer and AddressSanitizer: modes `race`, `lifetime`, `events`, `order`, `renderer`, `firstframe`, `winrenderer`, `runner`); the Windows task runner by the Windows build and the `regress_voice3` fleet.

### HOL-SEC-240: A history sync page could grow past the relay's frame limit and never arrive

**Severity:** Low (Impact M, Exploitability L). **Class:** A. **Fixed in:** 0.15.0 (194c93aa). **Affected:** every release through 0.14.4.

**Impact.** A channel's history sync stopped at the page that held the planted rows, for every joiner and every catch-up that reached it, and the same held for DM, sibling and guest pages. Live delivery was untouched, and nothing was read or changed.

**Description.** A sync page was bounded by its row count and its link preview budget, and neither measures what the page serializes to. A post at the 64 KiB body cap, written in characters JSON escapes as `\u00XX`, grows to six bytes a character, and reactions rode each item with no count at all. A member could make a page serialize past the relay's 64 MiB frame (about 79 MB for an ascending page in the review's test). The relay refused the frame, the asker could not move past the page, and every later ask for the same stretch met the same page, so the history below it stayed out of reach. DM friend, DM gap, sibling and guest pages had the same count-only bound.

**Fix.** One packer, `sync_handler::fit_page`, cuts every channel, DM, sibling and guest page by its exact serialized size, escaping and reactions included, below `SYNC_PAGE_WIRE_BYTES` (24 MiB of JSON, 32 MiB after Olm's base64, half the relay frame). A cut sets `has_more`, so the walk goes on as a contiguous slice. The first item of a page always rides, so every page moves the walk forward; if that item alone passes the budget, its reactions are trimmed. Newest-first pages also get a total order every holder shares, (timestamp, message id), read strictly below the `until_mid` cursor, so a crowd of posts in one millisecond cannot hide the history below it.

**Residual.** A reaction flood on one post can thin the reactions that sync for it. An ascending or DM page whose single millisecond outweighs the budget still stalls, and guest pages still page by timestamp alone (the HOL-SEC-185 class).

**Test.** `t1rev_a_closed_millisecond_page_fits_one_relay_frame`, `t1rev_preexisting_an_ascending_page_fits_one_relay_frame`, `reactions_count_toward_the_wire_budget`, `t1f_a_row_past_the_page_budget_rides_alone`, `a_dm_page_fits_the_wire_budget`, `a_guest_page_fits_the_wire_budget`, `w1m_fit_page_counts_the_pin_and_the_map`, `t1rev_one_heavy_millisecond_never_hides_the_history_below_it`, `desc_page_walks_one_crowded_millisecond_by_its_cursor`; harness `t1h_a_crowded_millisecond_walks_down_by_its_cursor`.

### HOL-SEC-241: A channel post with no message id was stored again each time sync served it

**Severity:** Low (Impact L, Exploitability M). **Class:** A. **Fixed in:** 0.15.0 (8a5fee5a). **Affected:** 0.14.0 to 0.14.4.

**Impact.** Every holder's channel table gained one copy of such a post at each catch-up that served it again, and the post showed duplicated. Holders served their copies on to other devices. Nothing was read or forged.

**Description.** Channel rows are de-duplicated by message id, and the unique index keys only rows whose id is not NULL. A post signed with no id passed the signature's field check, which allows an absent slot, and the live, sync and push fetch paths took it. It landed again every time a sync page served it, and ascending pages re-serve their last millisecond on purpose. A member with a modified client could grow every holder's table with each catch-up. Honest clients always mint an id.

**Fix.** Every path that takes a channel post (live over Olm and MLS, sync, both push fetch arms, the guest page) refuses one whose id is absent, empty or not the signed id shape before any write, event or banner, and the store's insert refuses it again as a backstop. Every read that serves, digests or counts a channel row for another device shares one predicate, `SERVED_CHANNEL_ROW`, so a holder never hands its old copies on. A one-time startup step keeps the oldest row per (server, channel, sender, timestamp, text) and deletes the other id-less copies; a held row with an empty id is kept, since it is the only copy of its post. Direct messages needed no change, and the empty-id DM case is HOL-SEC-253.

**Test.** `a_channel_post_without_a_message_id_is_stored_by_no_path`, `sec241_the_store_takes_no_channel_row_without_a_well_formed_id`, `sec241_id_less_rows_ride_no_page_and_their_copies_collapse_once`, `sec241_the_guest_answer_serves_no_id_less_row`, `sec241_a_held_empty_id_rides_no_page_digest_or_count`; harness `sec241_an_id_less_post_served_twice_by_sync_never_grows_the_holder`.

### HOL-SEC-242: A copy of a held message moved its signature onto the row without naming the row's other signed fields

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.15.0 (64115ea8). **Affected:** every release with v2 message signatures, through 0.14.4.

**Impact.** A held message stopped verifying under its own fields, so it no longer replicated and its proof checks failed. Nothing was read, and no one else's words were forged. It took the author's master key: the author, a removed device that kept the key, or for cards a stale honest copy of an edit that was later undone.

**Description.** When a copy of a DM we already held came back through the friend's DM sync, a sibling's backfill or the push fetch's caption promotion, its signature, edit stamp or link card could land on the stored row after a compare of only the payload v4 blob pin and extension map. The copy's post date, reply target, attachment, ordering stamp and album were never compared, unlike the channel side's `item_matches_row`, so the row could end up with a signature over fields it does not hold. Writes that keep a row's words had a second gap. A link card, an edit mark, a late caption or a sender repair landed a signature over whatever date the frame named, not the date the row verifies under. Synced channel cards and sender repairs had the same date gap.

**Fix.** A DM copy counts as the held row only when it names the same reply target, attachment, ordering stamp, album, blob pin and extension map (`message_ops::copy_names_held_dm_row`, the DM twin of `item_matches_row`); a channel copy must also name the same post date. A copy that fails the compare is another version and is dropped whole, with its edit, card, deletion, file card and reactions. An edit with new words still applies, since its signature covers its own words and date. Anything that lands without new words must be signed over the date the row verifies under (`message_ops::row_signed_at`), and live and pushed cards verify over the row's date and ignore the frame's. The store keeps replaced words as an edit when it reconciles a DM, and a signed row keeps exactly the ordering stamp its signature binds.

**Residual.** A legacy row whose ordering stamp an old insert defaulted while its signature binds none stays refused. It never verified under its own fields.

**Test.** `a_dm_copy_names_the_held_row_only_with_every_signed_field`, `legacy_dm_rows_meet_their_honest_copies`, `sec242_a_drained_edit_meets_the_authors_copy`, `sec242_a_signature_lands_only_over_the_rows_date`, `sec242_a_live_card_verifies_over_the_rows_date`, `reconcile_keeps_replaced_words_as_an_edit`, `reconcile_keeps_a_stampless_items_stamp_absent`, `a_signed_stampless_channel_post_keeps_its_stamp_absent`, `a_caption_naming_another_file_or_stamp_never_promotes_the_sentinel`, `sec242_a_pushed_card_signed_over_another_date_never_lands`, `sec242_a_pushed_same_words_edit_never_breaks_the_row`, `legacy_channel_rows_meet_their_honest_copies`, `sec242_a_synced_channel_card_signed_over_another_date_never_lands`, `sec242_a_wedged_row_repair_takes_only_its_own_version`; harness `a_synced_dm_with_another_file_or_stamp_leaves_the_held_row`, `sec242_a_synced_copy_with_another_edit_date_leaves_the_held_row_verifying`, `sec242_a_drained_dm_takes_later_synced_changes`.

### HOL-SEC-243: The channel backfill gate let in pages from a key one roster had removed

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.15.0 (41c03071). **Affected:** every release with design ID-1 rosters, through 0.14.4.

**Impact.** A removed device's channel history pages landed. Each row still needed its author's signature and the author's membership when it was written, so the pages carried only posts that could have come from a member.

**Description.** The backfill gate asked whether the master a sending device resolves to may see the channel, never whether the device itself had been removed. It relied on the resolver forgetting a removed device's link. That holds only while no other roster counts the key: when a second identity's roster still lists it, that roster's next fold links the device to a master again, and the gate passed the removed device's pages. They landed over Olm while a session with the device survived, and over MLS until its leaf was committed out.

**Fix.** The old gate is deleted. One gate, `sync_handler::page_sender_allowed`, is the first check of the one path where channel pages land. The sender must be a current member who may see the channel and never a key any roster removed (`resolver::is_revoked`), and it must not be a bare master id. It runs before the ask nonce is read, so a refused page closes no ask. The MLS batch arm lands nothing any more; pages land only through Olm, as the answer to an ask this device recorded.

**Test.** `pre_channel_backfill_gate_refuses_a_key_another_roster_removed`, `pre_channel_backfill_gate_refuses_a_bare_master`; harness `hs_a_device_removed_mid_fill_lands_nothing_and_claims_nothing`; source guards `channel_ingest_gates_stay_wired`, `channel_pages_land_only_through_the_asked_set`.

### HOL-SEC-244: A push fetch spent every frame it does not show

**Severity:** Medium (Impact M, Exploitability none needed). **Class:** A. **Fixed in:** 0.14.2 (fad4026e, ba51b966). **Affected:** every release with the background push fetch, through 0.14.1.

**Impact.** A deletion, a reaction, a sync page or another frame a friend sent the sleeping phone never reached the app, so a message the friend deleted stayed shown there.

**Description.** The relay lets go of a room's buffered frames once it hands them to a woken phone's background fetch. The fetch read direct messages, edits, link cards and file headers and dropped everything else, its own sibling devices' frames and frames it could not decrypt included; a channel wake did the same with every direct that was not a post.

**Fix.** The fetch keeps every durable frame it does not show in the encrypted message database, and the app replays each one through its usual receive path, with every live gate, when it next joins that room, forgetting it only after the replay. A frame the fetch decrypted keeps its plaintext, bound to that ciphertext, so it is never decrypted twice. Only sealed frames from devices counted for the room's people are kept, never from a removed device or a blocked identity, in a bounded store where direct-message rooms and server rooms have separate budgets and each room is one share.

**Residual.** A decrypted frame too large to keep, or turned away by a full share, still has its key spent; sync brings it back.

**Test.** Harness `fetch_keeps_a_durable_carried_frame_for_the_app`, `sec244_a_resumed_app_replays_what_its_push_fetch_kept`; unit `sec244_the_fetch_keeps_a_durable_envelope_it_does_not_show`, `rev244_a_removed_devices_frame_is_never_kept`, `rev244_one_frame_sybils_evict_a_friends_kept_frames`, `a_kept_frame_is_forgotten_only_after_its_replay`, `kept_plaintext_opens_only_its_own_frame_inside_its_replay`.

### HOL-SEC-245: A change to a channel post that a device missed live never reached it

**Severity:** Medium (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.15.0 (e2fcf4cb). **Affected:** every release with server channels, through 0.14.4.

**Impact.** A deletion, edit or reaction removal stayed undone on the devices that missed it, so a post its author deleted could stay readable there for good. No attacker was needed, only a device offline at the wrong time.

**Description.** A change to a post both copies already hold (a deletion, an edit, a link or file card, a reaction added or removed) travels live. Catch-up never carried it. Rows were picked by their sender's mark less 30 minutes, and the gap digest hashed each row's id and date only, so a held row whose content had changed compared as equal. A device that was away kept the old text, the deleted post or the removed reaction until something else touched the row.

**Fix.** Every changed row carries a change key that comes out the same on every holder, a hash of what the row holds, dated at its latest change. Keys are computed in the background, never on the event loop. A catch-up ask carries a per-day digest of the keys of the last 30 days, and a member serves the rows of every day that differs, only from where it vouches. Each served change is judged as a live one is, by the author's or reactor's signature, the device gate past a cut and the stamp limit. Synced reaction removals ride under the reactor's own signature. A responder's echo counts only when it answers the digest the asker sent, and compares are rate limited per channel and per asking device.

**Residual.** A change dated more than 30 days back is never compared. A member choosing many of its own reactions can hide one of its own changes from one comparison, since the day hash is an XOR fold.

**Test.** `hs245_a_deletion_missed_live_heals_by_catch_up`, `gap_rows_of_a_busy_day_page_forward_by_their_cursor`, `a_change_landing_during_a_refresh_keeps_its_row_dirty`, `a_reactor_flooding_removals_never_hides_another_reactors_removal`, `a_synced_removal_needs_the_reactors_signature`, `every_change_stamp_past_its_limit_is_refused_by_the_store`, `a_change_echo_settles_only_days_of_the_digest_we_sent`, `one_devices_compares_are_capped_across_channels`; harness `t9_a_deletion_missed_live_heals_on_the_next_catch_up`, `t9_a_reaction_removal_and_an_edit_missed_live_heal`, `t9_an_014_shaped_responder_never_stamps_and_still_catches_up`.

### HOL-SEC-246: Synced reactions and live removals skipped the emoji check

**Severity:** Low (Impact L, Exploitability M). **Class:** A. **Fixed in:** 0.15.0 (e2fcf4cb). **Affected:** every release with reaction sync, through 0.14.4.

**Impact.** Any member of a channel could store a reaction "emoji" of many kilobytes on every member's device, served again with every sync page that carried the post.

**Description.** The live reaction arm checked the emoji with `emotes::valid_reaction_emoji`. Synced reaction adds and both live removal arms did not, so a signed reaction whose emoji field held kilobytes of text was stored by every member.

**Fix.** The check moved into the store. `MessageStore::add_reaction` and `remove_reaction` refuse any emoji `valid_reaction_emoji` refuses, for channels and DMs, on every path, our own sends included. The same writes refuse a stamp past the limit, keep the three latest reactions per reactor and store each reactor under its master identity. A startup step drops held rows with a malformed emoji or a date past the stored limit.

**Test.** `an_invalid_emoji_is_refused_by_the_store`, `the_startup_step_drops_planted_future_reactions_and_removals`, `the_reaction_cap_keeps_the_three_latest_in_any_order`, `a_synced_reaction_is_stored_under_its_reactors_master`.

### HOL-SEC-247: A change to a direct message a device missed live never came back by catch-up

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.15.0 (fcb2564f, 0518a4b4). **Affected:** every release through 0.14.4.

**Impact.** A device away when a direct message changed (deleted, edited or carded by its author, or a reaction added or taken back) kept the old state unless a pending queue flushed the change. No attacker was needed.

**Description.** The friend's responder served only rows it sent, newer than the asker's newest less 30 minutes or with a newer `updated_at`. A reaction never touches `updated_at`, no reaction removal rode a sync item, and the gap digest hashed ids and dates only. A deletion or edit dated before that point, and any reaction on the asker's own message, stayed missing. The sibling backfill picked rows the same way.

**Fix.** Every changed DM row carries a change key over what the two people did, and a catch-up ask carries a per-day digest of those keys. The responder serves the rows of each differing day in both directions, each change under its own proof, removals included, and every DM change stamp past its ceiling is refused. The review's fix round bounds what an echo can settle (only days of the digest we sent, at most 64 per device and conversation), keeps store reads off the event loop, and makes every RAM table of the compares bounded and fair by identity. A full table drops the first-written key of the identity holding the most, without scanning.

**Residual.** A reaction signature binds no conversation or channel, so a friend who is also a co-member can replay our channel reaction on post X onto a DM row X we hold once we no longer hold the post. This is display-only and needs DM reaction signatures domain-separated in a later wire version.

**Test.** Harness `s247_a_friends_reaction_on_our_message_heals_by_catch_up` and its three twins, `sec244_dm_catch_up_alone_restores_a_lost_deletion_and_a_lost_reaction`; `rev_an_echo_settles_only_days_we_compared_and_never_evicts_another_responder`, `an_echo_settles_only_days_of_the_digest_we_sent`, `settled_days_are_bounded_per_conversation_and_a_flood_evicts_only_its_own`, `dm_compare_store_reads_never_run_inside_the_book`, `rev_rows_a_page_inserted_are_announced_when_its_chain_stops`, `rev_a_change_page_emptied_by_the_gap_page_still_names_its_cursor`, `rev_a_page_whose_item_was_skipped_for_a_future_stamp_does_not_settle`, `a_dm_item_whose_row_did_not_land_writes_no_file_card`, `the_compare_budget_evicts_only_the_flooding_identity`, `fresh_identities_flooding_a_table_displace_one_another`, `the_chain_counts_evict_only_the_flooding_identity`, `parked_answers_evict_only_the_flooding_identity`, `sent_records_evict_the_flooding_identitys_oldest`.

### HOL-SEC-248: A removed device could end a friendship

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.14.2 (12cea33b). **Affected:** every release with device removal, through 0.14.1.

**Impact.** A friendship of the identity ended on the friend's devices until one side added the other again. It needed a device the identity's roster removed.

**Description.** Friend requests and our own devices' friend lists were already refused from a removed device, but the live arms that end a friendship (a removal, and a reject when two requests cross) had no such check.

**Fix.** Every live arm that can end a friendship refuses a device any roster removed, or a master id no roster counts as a device, before anything is written.

**Residual.** None known.

**Test.** Harness `sec248_a_removed_device_cannot_end_a_friendship_live`, `sec248_a_removed_device_cannot_end_a_friendship_by_a_reject`; unit `social::tests::a_removal_from_a_removed_device_or_a_bare_master_is_refused`.

### HOL-SEC-249: A channel push wake spent the keys of group messages it did not show

**Severity:** Low (Impact L, Exploitability none needed). **Class:** A. **Fixed in:** 0.14.2 (b2225d7e). **Affected:** every release with channel push wakes, through 0.14.1.

**Impact.** A channel message the wake read but did not show could no longer be decrypted from the app's own copy.

**Description.** A channel push fetch decrypts every group message it meets to learn what it is, and then saved the group state, which had already used the key of every message it did not show.

**Fix.** The copy of the group state that read every frame is dropped unsaved. A fresh copy decrypts only the posts the fetch stored and is saved, so every other key stays for the app.

**Residual.** None known.

**Test.** Harness `sec249_the_app_still_reads_its_ring_copies_after_a_channel_wake`.

### HOL-SEC-250: The live DM reaction removal arm never checked which row it named

**Severity:** Low (Impact L, Exploitability M). **Class:** C. **Fixed in:** 0.15.0 (fcb2564f). **Affected:** every release through 0.14.4.

**Impact.** A friend, or any device with an Olm session, could leave a reaction removal record on a row of another conversation or on a channel post.

**Description.** A DM reaction removal was judged by its signature alone. The add arm asks `dm_reaction_target_ok`, which requires a row of the reactor's conversation with us; the removal arm did not, so a removal could name any message id and take the reactor's own reaction off it there.

**Fix.** The removal arm asks `dm_reaction_target_ok` before `remove_reaction`, as the add arm does.

**Test.** Harness `s247_a_dm_reaction_removal_names_only_a_row_of_that_conversation`.

### HOL-SEC-251: A DM sync page carried the file card of any file a row named

**Severity:** Low (Impact L, Exploitability M). **Class:** C. **Fixed in:** 0.15.0 (fcb2564f). **Affected:** every release through 0.14.4.

**Impact.** A friend could read the card (name, type, size, thumbnail) of a file from another conversation or a channel that we held.

**Description.** A DM sync page joined each row's file card by file id alone. A sender chooses the file id its signed message names, so a friend's row naming another conversation's file id made our page serve that file's card back to the friend.

**Fix.** A card rides a DM page only when its file belongs to a DM, to the row's conversation and to the row's message id, and the DM change key hashes only that card.

**Test.** `a_dm_page_serves_only_what_belongs_to_its_conversation`.

### HOL-SEC-252: A DM could take a channel post's message id and reach its reactions

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.15.0 (fcb2564f). **Affected:** every release through 0.14.4.

**Impact.** A friend who was also a member of a server we shared could write reactions onto one of that server's posts through DM reaction paths, and our DM pages served the post's reactions back out.

**Description.** Message ids are chosen by their sender, and the reaction tables are keyed by id alone. A friend's DM that reused a channel post's id passed the DM reaction gate, so DM reaction paths wrote that post's reactions.

**Fix.** No DM row takes an id a channel post holds, since both DM id writes refuse it in the same statement. A DM row that shares one anyway, stored before 0.15 or before its post, takes no DM reaction, rides no DM page and gets no change key. Channel paths never read the DM tables, so no DM can keep a post out.

**Residual.** Such a held row still shows the post's reactions locally.

**Test.** `a_dm_never_takes_a_channel_posts_id_and_a_later_post_lands`, `a_dm_reaction_on_a_shared_id_is_refused_and_unkeyed`, `dm_message_id_writes_refuse_a_channel_id`.

### HOL-SEC-253: A DM with an empty message id was stored and swallowed every later one

**Severity:** Low (Impact L, Exploitability M). **Class:** A. **Fixed in:** 0.15.0 (fcb2564f). **Affected:** every release through 0.14.4.

**Impact.** A friend could make a device drop every later DM that also came with an empty id. Honest clients always send an id, so no honest message was lost.

**Description.** DM ingest accepted a message with an empty id. The row was stored under the empty string, and `dm_message_exists("")` then treated every later DM with an empty id as a duplicate and dropped it. This is the DM twin of HOL-SEC-241.

**Fix.** Every DM ingest path (live Olm, the file header's placeholder row in the node and in the push fetch, the friend and sibling sync landings, and the push fetch's DM insert) refuses an absent, empty or malformed id before any write or event. The store refuses an empty or malformed id as well.

**Test.** Harness `s247_an_empty_id_dm_is_refused_and_a_later_honest_dm_still_lands`; unit `a_dm_with_an_empty_message_id_is_refused_on_every_ingest_path`.

### HOL-SEC-254: The loopback media server served any file under the data root

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.15.0 (5229c3ec). **Affected:** 0.12.0 through 0.14.4.

**Impact.** Anyone holding one media URL could read every plaintext file at the data root, `profiles.json` and the debug and crash logs among them. Getting a URL takes a local program that sees one handed to a media player, and such a program already runs as the user.

**Description.** Video and voice players are given a `http://127.0.0.1:<port>/<token>/<path>` URL. The server accepted any path that resolved under the data root, and the at-rest reader passes a plaintext file through unchanged. The per-process token in every such URL therefore opened every file at the root that is not stored encrypted, not only the attachment it was issued for.

**Fix.** The server serves a path only when its first component is one of the content folders (`files`, `audio_cache`, `vault_cache`, `shares`) and its canonical path, with links and junctions followed, still lies inside that folder. The token check, the plain-name rule for each component and the canonical confinement stay. `media_url` refuses the same paths, so a caller gets an error instead of a URL that cannot open.

**Test.** `at_rest_server_serves_only_content_folders`, `media_url_names_only_content_folders` (each layer alone, through Unix links and Windows directory junctions), `rev254_more_escape_probes_and_honest_paths`, `rev254_a_large_dot_named_send_still_pairs_with_its_share`.

### HOL-SEC-255: A padded channel sync page could stall a member's event loop

**Severity:** Medium (Impact M, Exploitability M). **Class:** A. **Fixed in:** 0.15.0 (e2fcf4cb, fcb2564f). **Affected:** every release with channel sync, through 0.14.4.

**Impact.** Any member device asked for a fill, a catch-up or a peek could stop the asking node from reading and sending for seconds per page while it verified.

**Description.** A received channel page was bounded only by the relay's 64 MiB message limit. Removals per item were capped, but reaction adds were not, and each one costs a signature check and a post-gate judgement on the event loop. One item padded to 64 MiB with 275,036 reactions held the node for 14.3 s on one server core; with the cap it took 14.8 ms. The number of items on a received page had no bound either.

**Fix.** A page is capped as soon as it is matched to our ask and before anything is judged. Each item keeps at most three reactions per reactor spelling, 1,536 in all, and 64 removals, and a page spends at most 4,096 signature checks in walk order. The post that does not fit and every post after it are dropped whole, so no post lands without its changes, and the rest is asked again from the last post kept. A page of more than 2,048 items is refused. Responders pack pages under the same budget, so an honest page is never cut. DM pages get the same bound, and the guest twin is HOL-SEC-257.

**Residual.** An honest post with reactions from more than 512 identities loses the surplus on sync. A server's MLS group holds at most 512 members at a time.

**Test.** `an_item_with_too_many_reactions_keeps_only_its_cap`, `a_page_padding_reactions_costs_at_most_its_verify_budget`, `a_capped_page_never_stamps_the_check`, `a_page_past_the_item_cap_is_refused_whole`, `rev_a_capped_fill_page_never_loses_reactions_for_good`, `an_honest_page_of_busy_posts_fits_the_receivers_budget`; bench `bench_a_page_padded_to_the_wire_limit`.

### HOL-SEC-256: Keep & Seed could replace another attachment's file

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.14.4 (cd1b2c8f, Hollow Share removed). **Affected:** every release with Keep & Seed, through 0.14.3.

**Impact.** One attachment's bytes on disk could be replaced by a share's and its key retired, so its card opened the share's content instead. It needed a member's share named like another attachment's file and a person who picked Keep & Seed on it.

**Description.** Keep & Seed moved a finished channel share from the vault cache into `files/` under the name the share landed with, and that name came from the sender's manifest. `files/` also holds other attachments under their own names, and the at-rest move replaced whatever file the target named and retired its key. A finished Share download had a narrower form of the same flaw: with every ` (n)` form of its name already taken, it landed on the last one.

**Fix.** 0.14.4 removed Hollow Share, Keep & Seed with it (HOL-SEC-270), so no release after 0.14.3 has the flaw. The 0.15 history line had a fix (5229c3ec, 0c7cda15) that landed both moves on a free name and refused when none was left, and the removal deleted it with the rest of Hollow Share.

**Test.** `keep_and_seed_never_replaces_an_existing_file`, `keep_and_seed_refuses_when_no_free_name_is_left`, `a_finished_share_never_lands_on_a_taken_name`, removed with the code they tested.

### HOL-SEC-257: A guest checked every post and reaction of a public page with no bound

**Severity:** Medium (Impact M, Exploitability M). **Class:** A. **Fixed in:** 0.14.4 (39d5d2db, public channels removed). **Affected:** every release with public channels and guest views, through 0.14.3.

**Impact.** A guest's event loop stalled for seconds per page, so its node stopped reading and sending until the page was done. Any device that could reach the guest room of a server with a public channel could send such a page, with no membership and no ask from the guest.

**Description.** A guest viewing a public channel checked the post's signature, its hidden-flag proof and every reaction's signature on each item of a `PublicChannelSyncResponse` page before it showed anything. The loop ran on the event loop with no cap on items, none on the reactions of one item and no budget for the page. A guest keeps no record of what it asked for, so the only bound was the relay's 64 MiB message size. The member twin, HOL-SEC-255, measured one padded item at 14.3 s of verification on one core.

**Fix.** 0.14.4 removed public channels and the guest view (HOL-SEC-272), so no release after 0.14.3 has the flaw. The 0.15 history line had a fix (e2fcf4cb) that bounded a guest page the way HOL-SEC-255 bounds a member's, and the removal deleted it with the guest view.

**Test.** `a_guests_public_page_is_bounded_before_any_check`, removed with the code it tested.

### HOL-SEC-258: Pins had no per-channel cap and outlived their channel

**Severity:** Low (Impact L, Exploitability L). **Class:** A. **Fixed in:** 0.15.0 (51a42c46, c1548540). **Affected:** every release with pins, through 0.14.4.

**Impact.** A member with MANAGE_CHANNELS could grow server state, every replica's copy and every checkpoint without bound, and the pins of a removed channel came back when its id was made again. No role, membership or access decision reads pins.

**Description.** Pin and unpin ops passed on MANAGE_CHANNELS alone. The fold kept every pin it was handed, with no limit per channel, no check that the channel existed at the op's point, and any string up to the 1 MiB op bound as the message id. An unpin in a channel that never existed still left a stamp. Removing a channel left its pins and stamps in the state, so a channel made again under the same id showed the old pins, and a pin op older than the removal could pin into the new channel on a replica holding a later checkpoint. All of it rode every owner checkpoint, whose state is capped at 16 MiB. A pin also recorded no pinner, and a message id names no author.

**Fix.** A channel holds at most 50 pins, judged at the op's own point in the fold, so every replica refuses the same pin whatever order the ops arrive in, and a refused pin never evicts an older one. A pin or unpin must name a channel that exists at its point and a message id of the shape a post can sign, and an unpin needs a pin of that message. A channel's removal takes its pins, stamps and pinners, a server deletion takes all pins, and a pin older than a removal never lands in a channel made again. Checkpoint bases and join snapshots keep only the pins a fold would keep. The fold records who pinned each post (`pin_author`). On upgrade every anchored server is folded once from its log, so a state saved by an older build gets the new rules.

**Residual.** A legacy server not yet checkpointed applies the cap at arrival, as it does every rule (AR-10). A pin and unpin cycle leaves one stamp per message in every later checkpoint, growth that HOL-SEC-260 covers. Until every member updates, a 0.14 replica still shows over-cap pins and old pins in a channel made again; the difference is only which pins show, and the digests still agree.

**Test.** `pins_per_channel_are_capped_in_the_fold`, `a_pin_in_an_unknown_channel_is_refused`, `a_pin_with_a_malformed_message_id_is_refused`, `a_removed_channel_keeps_no_pins`, `a_recreated_channel_id_does_not_resurrect_pins`, `two_replicas_in_different_orders_agree_on_pins`, `a_backfilled_over_cap_pin_is_not_stored`, `a_pin_records_its_pinner_deterministically`, `review258_a_saved_pre_fix_state_agrees_with_a_fresh_fold`, `an_upgraded_replica_refolds_once_and_recovers_pinners`, `an_unpin_of_a_message_not_pinned_is_refused`, `rebase_trims_the_base_pin_lists`, `a_pin_put_back_keeps_its_place_and_the_cap`, `review258_undoing_a_deletion_brings_the_channels_pins_back`, `undoing_a_channel_the_lane_made_takes_its_pin_state`.

### HOL-SEC-259: A friend's DM sync pages landed whether we asked for them or not, with no limit

**Severity:** Low (Impact L, Exploitability L). **Class:** A. **Fixed in:** 0.15.0 (a96e7c9e, 0dd763a9). **Affected:** every release with DM catch-up, through 0.14.4.

**Impact.** A device holding an Olm session with us, in practice a friend's or one of our own, could keep our event loop verifying for as long as it kept sending pages, which slowed the node's reading and sending.

**Description.** Every DM sync page that reached a device was landed, and each post, reaction and removal in it was checked on the event loop. Nothing tied a page to an ask of ours or limited how many pages one device could send. Channel pages already needed an ask of ours on the 0.15 history line; DM pages did not.

**Fix.** A DM page lands only as an answer to an ask we sent that device, checked before any verification. Each ask grants the asked device page credits (four for a routine ask, one for each next page we ask for) that last 30 minutes, and a device holds at most 16. A page from a device with no credit left is refused whole. Next-page asks are paced per friend identity across all its devices, at most 24 a minute; one past that waits and goes when the window frees, so a long honest chain is slowed and never cut. An ask back to a friend's catch-up ask goes at most three times a minute per device. A sibling's page lands only within 30 minutes of an ask we sent it. The tables are bounded, and a device we never asked writes nothing there.

**Residual.** An answer that arrives more than 30 minutes after our ask is refused, and the next catch-up asks again.

**Test.** `an_unasked_dm_page_lands_nothing`, `an_asked_dm_page_and_its_next_pages_land`, `a_device_lands_at_most_its_credit`, `next_page_asks_to_one_identity_are_paced_to_the_window`, `an_ask_back_goes_at_most_a_few_times_per_device_a_window`, `an_unasked_sibling_dm_page_lands_nothing`, `rr_an_honest_long_dm_chain_is_never_cut`, `rr_one_friend_identity_lands_at_most_one_window_over_its_devices`.

### HOL-SEC-260: Channels, their tombstones, pins and grants could grow a server past its checkpoint cap

**Severity:** Medium (Impact M, Exploitability L). **Class:** A. **Fixed in:** 0.15.0 (3c67df5d, 6401d030, c920757b, 36ca8be4). **Affected:** every release through 0.14.4.

**Impact.** Once a server's state no longer fit the 16 MiB checkpoint cap, the owner never wrote a new base. The undecided log only grew, every late op rebuilt over the whole log, and a lost or stolen device could no longer be settled on that server. Only deleting the server ended it, and the owner was not told. The attacker needed Manage Channels.

**Description.** A server had no limit on its channels. `ChannelAdded` took any number of them, with names and categories up to the 1 MiB op bound and label lists of any length, and a removal of an id that never existed still minted a tombstone. Removed channels kept their stamps for the server's life, so add and remove churn grew the state even with few channels live. Channel grants took any channel and any peer string, outlived their channel and had no count limit. Pins had a cap per channel (HOL-SEC-258) but none across the server. All of it rode every owner checkpoint.

**Fix.** Every bound the fold puts on a server is declared in `crdt/limits.rs`. A server holds at most 500 live channels and remembers at most 1,000 channel ids, live or removed. Names and categories are 1 to 100 characters with no control character, a label list holds at most 16 ids, and a removal must name a live channel. Pins stop at 1,000 a server. A grant must name a live channel and a recorded member, grant registers stop at 2,048, and a channel's removal lifts its grants. The owner's cadence checkpoint sets a floor 90 days behind its clock, and an element op dated below it is decided by the base. For pins, emotes and stickers, a count floor decides only late adds. The join lock keeps grants only for its two newest door-holding links, in an owner pool and a shared pool of 256 keys, and the sets a checkpoint carries are capped: 256 endorsed refs, 1,024 post windows, 128 answered re-fold entries and 1,024 answer keys. Each rule is judged at the op's point in the fold, so every replica refuses the same op. When a checkpoint does not fit, the owner is told once a day. The whole state at every cap measures 12.3 MiB.

**Residual.** Removed channel ids and grant registers count against their caps until a later release compacts them. An element op more than 90 days late is lost, an access-tightening one included, where a 0.14.x replica still folds it. A 0.14.x replica keeps what 0.15 refuses, and can bring back an old compacted pin, emote or sticker, never an access element. Past the grant key cap a staff device holds no change key of its own. Member records have no count bound yet. A legacy server judges the caps in arrival order until its first owner checkpoint (AR-10).

**Test.** `crdt::channel_cap_tests::channels_are_capped_in_the_fold`, `a_removal_frees_a_live_place_and_a_fresh_id_needs_a_slot`, `channel_names_categories_and_label_lists_are_bounded`; `crdt::floor_tests::a_cadence_floor_decides_late_element_ops_only`, `pins_are_capped_per_server`, `a_grant_needs_a_live_channel_a_recorded_member_and_room`, `a_removed_channel_lifts_its_grants_and_decides_older_ones`; `crdt::lock_state::tests::a_grant_flood_keeps_the_lock_within_its_bounds`; `crdt::limits_tests::the_whole_state_at_every_cap_fits_the_budget`; harness `a260_grants_past_the_key_cap_never_churn`.

### HOL-SEC-261: Nicknames, Twitch names and admission names had no length bound

**Severity:** Medium (Impact M, Exploitability M). **Class:** A. **Fixed in:** 0.15.0 (da0efdda). **Affected:** every release through 0.14.4.

**Impact.** Any member could push a server past its 16 MiB checkpoint cap for good, as in HOL-SEC-260.

**Description.** A member may set its own nickname and Twitch name, and the fold checked only who wrote them, never their length. The name an admission records in a member's record had no bound either. A member could store values up to the 1 MiB op bound in every replica and every owner checkpoint, and with identities it admitted, many of them.

**Fix.** A nickname is at most 64 characters, a Twitch name at most 25 bytes, Twitch's own limit, and neither may hold a control character. An admission name is at most 64 bytes; the app writes an 11-character short id. Each is judged at the op's point in the fold, and a refused rename keeps the previous value. A checkpoint base and a legacy state on load drop nickname and Twitch values past their bound.

**Residual.** A 0.14.x replica still shows an over-long nickname, a cosmetic difference. A legacy server judges these in arrival order until its first owner checkpoint.

**Test.** `crdt::channel_cap_tests::a_member_cannot_set_a_nickname_past_64_chars_or_a_long_twitch_name`, `crdt::pace_tests::an_admission_name_past_64_bytes_is_refused_in_the_fold`, `crdt::settings_tests::a_whole_state_drops_what_no_op_could_write`.

### HOL-SEC-262: Server settings took any key with any value

**Severity:** Medium (Impact M, Exploitability L). **Class:** A. **Fixed in:** 0.15.0 (c7cd07fd, 9abc2d69). **Affected:** every release through 0.14.4.

**Impact.** The same as HOL-SEC-260, for any admin with Manage Server.

**Description.** The settings check knew a handful of keys and let every other key through, so an admin could write any number of keys, each with a value up to the 1 MiB op bound. A server name had no length limit, and the channel layout took any string.

**Fix.** A setting must name one of the 24 keys this build reads or writes, each with a value bound above what its reader accepts. An unknown key or an over-long value is refused at the op's point in the fold, and the previous value stays. A server name is 1 to 100 characters with no control character; a founding op with a longer name founds the server unnamed, since refusing it would orphan a server an older build made. A layout must parse and holds at most 700 entries. A checkpoint base keeps unknown keys only within 4 KiB. A source test fails if the app writes a key that is not on the list.

**Residual.** A key a newer build adds is refused here, and lands after the update only once a catch-up hands the op over again. A legacy server judges these in arrival order until its first owner checkpoint.

**Test.** `crdt::settings_tests::an_unknown_setting_key_is_refused`, `each_listed_setting_takes_values_up_to_its_bound`, `an_over_long_setting_value_keeps_the_previous_one`, `server_names_and_layouts_are_bounded`, `a_founding_name_past_the_bound_founds_the_server_unnamed`, `every_setting_the_app_writes_is_on_the_list`, `unknown_settings_share_one_budget_in_key_order`.

### HOL-SEC-263: Emotes, stickers and labels had no stored cap, and removals minted stamps

**Severity:** Medium (Impact M, Exploitability L). **Class:** A. **Fixed in:** 0.15.0 (3c67df5d, 7a886ce1). **Affected:** every release through 0.14.4.

**Impact.** The same as HOL-SEC-260, reached by a member with Manage Emotes or Manage Roles.

**Description.** The state kept every emote and sticker added. The limit of 50 applied only when the list was read, not to what was stored. Labels had no count limit and no bound on their name or color. A removal of an emote, sticker or label that did not exist, and an unassignment of a label the member did not hold, still minted a stamp under the string it named, and every stamp stayed for the server's life.

**Fix.** A server stores at most 50 emotes and 50 stickers, and a removal must name a live one. It holds at most 100 live labels and 200 label ids in all, with bounded ids, names and colors, and a delete must name a live label. An assignment needs a live label and a current member, and a member holds at most 16 live labels and remembers at most 20, of which its own toggles may fill only 12, so staff can still give it an access label. A leave clears the member's labels.

**Residual.** The 200 label ids and the 20 remembered labels per member are lifetime budgets until a later release compacts removed ones. Labels no longer survive a leave and rejoin on 0.15, while 0.14.x replicas keep them.

**Test.** `crdt::channel_cap_tests::emotes_past_50_are_refused_in_the_fold_and_a_readd_passes`, `stickers_past_50_are_refused_in_the_fold`, `emote_sticker_and_label_removals_name_live_elements`, `labels_are_capped_and_their_fields_bounded`, `a_members_own_toggles_leave_staff_room_for_an_access_label`, `a_leave_clears_the_members_labels_and_a_rejoin_has_none`, `two_replicas_agree_on_emotes_and_labels_in_different_orders`.

### HOL-SEC-264: Unbans needed no ban, pre-bans had no limit, and member records grew with every identity admitted

**Severity:** Medium (Impact M, Exploitability M). **Class:** A. **Fixed in:** 0.15.0 (da0efdda, b2c01039, 3834d985, a9946ac5). **Affected:** every release through 0.14.4.

**Impact.** The same as HOL-SEC-260. Bans needed a moderator; growing member records needed only a member with identities of its own, or an invite link.

**Description.** An unban passed for a target that had no ban and minted a register under any string, and bans of identities that never joined had no limit. A server also keeps a record of every identity it ever admitted, which it cannot simply drop. Nothing bounded how many membership spans one record held, or how many brand-new identities a server took in, and identities are free to make. A member could admit puppets, or join and leave again and again, and grow every replica's state.

**Fix.** An unban needs a ban in force. A ban of an identity with no record is a pre-ban, and each staff author holds at most 64 of them in force, all staff together 2,048; the owner has no limit. A record keeps at most 32 spans. A member answering a join admits at most 500 brand-new identities a day for the server, a pace the owner can set from 1 to 5,000; rejoins and sibling devices are not charged. In 0.15 only the answering member judges the pace and the span cap, because the same rule in the fold would split the MLS group beside 0.14.x answerers. A joiner over the pace hears nothing and asks again after a growing wait, from 15 minutes up to 6 hours, and the owner is told once a day that joins wait. Past the span cap only a moderator, admin or owner admits.

**Residual.** Until a later release, a modified or 0.14.x client can admit past the pace and the span cap, and records have no count bound. One member or invite holder can fill each day's pace and keep honest newcomers waiting. A moderator's 65th pre-ban in force holds only on 0.14.x replicas.

**Test.** `crdt::channel_cap_tests::an_unban_names_a_ban`, `prebans_are_a_share_per_staff_author_and_the_owner_always_prebans`; `crdt::pace_tests::fresh_identities_per_window_are_charged_and_the_window_frees`, `one_identity_keeps_at_most_32_spans`, `past_the_span_cap_only_staff_admit`; `node::sync_handler::sec264_wait_tests::the_wait_doubles_from_15_minutes_to_6_hours_with_full_jitter`; harness `sec264_a_014_admission_over_the_pace_forks_no_group`, `sec264_only_the_owner_hears_that_joins_wait_once_a_day`, `rev260_a_waiting_joiner_is_admitted_when_the_window_frees`.

### HOL-SEC-265: Membership events grew without bound per identity

**Severity:** Medium (Impact M, Exploitability M). **Class:** A. **Fixed in:** 0.15.0 (53897788). **Affected:** every release through 0.14.4.

**Impact.** The same as HOL-SEC-260, open to any member.

**Description.** Each membership span records who admitted it and what closed it, and any member may admit. The fold recorded every admission of a member it held: repeats by one author, any number of admitters, admissions dated inside a span that had already closed, and more than one leave or kick for one span. One member could grow a single identity's record without bound.

**Fix.** An admission lands only in a span open at its clock, a span notes at most 4 admitters, and an author already noted is noted again only for a newer ask. A span takes one closer. A ban of an identity with no open span writes a register and no event. One rule judges all of it in the fold and again where events are recorded. Records already past these bounds keep their events.

**Residual.** A 0.14.x replica can record a repeat admission that moves an admitter's noted time earlier, so standing among answerers can differ between versions.

**Test.** `crdt::member_bounds_tests::a_repeat_admission_by_the_same_author_adds_no_event`, `admitters_per_span_are_capped`, `an_admission_inside_a_closed_span_is_refused`, `a_backdated_leave_into_a_closed_span_is_refused`, `a_ban_of_a_departed_member_is_decided_by_its_register`, `membership_events_per_identity_stay_bounded_under_churn`.

### HOL-SEC-266: Kick, ban and mute targets took any string

**Severity:** Medium (Impact M, Exploitability L). **Class:** A. **Fixed in:** 0.15.0 (53897788). **Affected:** every release through 0.14.4.

**Impact.** The same as HOL-SEC-260, reached by a member with Kick Members.

**Description.** A kick, ban, mute, unmute or unban named its target as a plain string, and any string up to the 1 MiB op bound passed. A kick or a mute needed no record of its target and an unmute needed no mute, so each op could leave a register or an event under a made-up key in every replica and every owner checkpoint.

**Fix.** Every such target must have the shape of a peer id, the relay's own rule. A kick or a mute must name an identity the server has a record of, an unmute needs a mute in force and an unban a ban in force. A mute now stays through a leave and rejoin.

**Test.** `crdt::member_bounds_tests::sanction_targets_pass_the_peer_id_shape`, `a_kick_or_mute_names_a_recorded_peer_id`, `an_unmute_names_a_mute`, `a_mute_survives_a_leave_and_rejoin`, `a_withdrawal_of_a_recordless_joiner_still_folds_after_266`; `crdt::channel_cap_tests::an_unban_names_a_ban`.

### HOL-SEC-267: The GIF metadata strip panicked on a kept block cut short

**Severity:** Low (Impact L, Exploitability L). **Class:** A. **Fixed in:** 0.14.3 (ef8fd4e6). **Affected:** every release with the send-side metadata strip (HOL-SEC-150), through 0.14.2.

**Impact.** Sending, uploading or sharing one crafted GIF someone gave the user failed with a panic instead of a refusal.

**Description.** The strip copied the GIF blocks it keeps up to the end their sub-blocks claimed, with no check that the end was inside the file.

**Fix.** A kept block that runs past the end of the file refuses the file.

**Residual.** None known.

**Test.** `media_strip::tests::a_kept_gif_block_past_the_end_is_refused`, `a_forwarded_crafted_file_is_refused_or_cleaned_in_time`, `strip_answers_as_0_14_did`; harness `fms_a_crafted_file_sent_on_is_refused_or_cleaned_in_time`.

### HOL-SEC-268: The AVI metadata strip recursed without a bound

**Severity:** Medium (Impact M, Exploitability L). **Class:** A. **Fixed in:** 0.14.3 (ef8fd4e6). **Affected:** every release with the send-side metadata strip, through 0.14.2.

**Impact.** Sending a crafted AVI someone gave the user overflowed the stack, which ends the whole app process.

**Description.** The AVI strip stepped one call deeper into every nested header list, and nothing limited how many a file could hold.

**Fix.** Header lists nest at most 16 deep; a deeper one refuses the file. A real AVI nests them once.

**Residual.** None known.

**Test.** `media_strip::tests::a_deeply_nested_avi_is_refused` (200,000 levels refused on a 1 MiB stack), `a_forwarded_crafted_file_is_refused_or_cleaned_in_time`; harness `fms_a_crafted_file_sent_on_is_refused_or_cleaned_in_time`.

### HOL-SEC-269: Crafted MP4 and HEIF tables made the metadata strip run for hours

**Severity:** Low (Impact L, Exploitability L). **Class:** A. **Fixed in:** 0.14.3 (ef8fd4e6, 73f9d9e0). **Affected:** every release with the send-side metadata strip, through 0.14.2.

**Impact.** Sending one crafted video or HEIC never finished and held a thread and a core for hours.

**Description.** Two table walks cost the product of two sizes the file chooses: a GPS track's runs of empty chunks, and a HEIF's metadata items with many empty extents. Samples and extents could also overlap, so a small file could ask for terabytes of zeroing.

**Fix.** Each of those walks takes one step per entry, and one file zeroes at most twice its length plus 4 KiB before it is refused. Every answer for an honest file is the one 0.14 gave.

**Residual.** None known.

**Test.** `media_strip::tests::crafted_tables_take_one_pass`, `metadata_may_cover_the_file_at_most_twice`, `rev_a_heic_whose_exif_extents_overlap_takes_one_pass`, `strip_answers_as_0_14_did`.

### HOL-SEC-270: An asked holder's stream and a raised server limit got past the file size caps

**Severity:** Medium (Impact M, Exploitability M). **Class:** A. **Fixed in:** 0.14.4 (cd1b2c8f). **Affected:** every release through 0.14.3.

**Impact.** A device we asked for a file could fill our disk with a file of any size, and a server admin could lift every member's receive limit.

**Description.** Removing Hollow Share made 34 MB the largest file anything sends, and two paths still let a larger one in. A stream from a holder we had asked could declare any size before its header arrived, so its bytes went to a temporary file with no ceiling, and the header was refused only after the disk had taken them. A server's `max_file_size_mb` had no upper bound, and every member's receive gate took whatever an admin wrote. The vault upload also read a whole file before checking its size, and a vault manifest could pin shards far larger than its file makes.

**Fix.** A stream with no header of its own is held to the send limit, a pull we asked for included, and the server limit can only lower it, wherever it is read. A holder answers a pull of a file over the limit as unavailable before it starts a stream, and the vault upload refuses such a file before reading it. A vault manifest over the limit, or with a shard count no upload makes, is refused at live ingest and at bundle import, and each shard pull is held to the length the manifest's file makes of that shard. Removing Share decrypts the downloads it saved to a folder the person picked, so they stay readable once their keys go, after checking that each noted file is still the download and not a data-root file put in its place.

**Residual.** On FAT and exFAT the file identity check before that decryption is weaker, so there the key binding and the walk of the data root guard data-root files.

**Test.** `file_handler::tests::review_an_asked_holder_cannot_declare_past_the_pull_limit`, `review_a_raised_server_limit_does_not_lift_the_send_limit`, `ws_stream_transfer::tests::a_stream_cannot_declare_past_its_ceiling`, `api::crdt::tests::vault_upload_refuses_a_file_over_the_send_limit`, `vault_ops::tests::a_vault_manifest_over_the_send_limit_never_lands`, `vault_ops::tests::a_pinned_shard_larger_than_its_manifest_names_is_refused`, `at_rest::tests::a_noted_download_replaced_by_a_root_file_stays_sealed`; harness `a_file_over_the_limit_is_never_served`, `a_pinned_oversized_shard_is_refused_at_its_ceiling`.

### HOL-SEC-271: A join ask its joiner gave up was still admitted from the join ring

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.14.4 (fc429405). **Affected:** every release with parked joins (0.12.0 on), through 0.14.3.

**Impact.** Members counted a person who left before being let in, listed them and sent server traffic to their devices until a kick or the departed-member eviction. It happened by itself when a parked join was given up.

**Description.** A join ask made while no member is online waits in the relay's `~join` ring for the ring's lifetime. When the person gave that join up, by leaving the server or discarding the pending tile, nothing told the members, so the first member back read the ask and admitted it.

**Fix.** Giving up a pending join that made an ask now sends, once, the joiner's own master-signed withdrawal, sealed like the ask, into the ring and live. A member keeps a verified withdrawal in a bounded table without writing anything, and refuses an ask it covers that every other gate would let in; a member who may kick the joiner also records it as an op, which counts in the fold only from such an author and only at its own point. A parked ask waits for its ring's replay to end, at most 60 s, so a withdrawal later in the ring is read first.

**Residual.** A member on 0.14.3 or older that reads the ring before any 0.14.4 member admits still admits the ask. A member with kick rights can backdate a record to void an admission, as a backdated kick can.

**Test.** Units `authz_a_join_withdrawal_stands_only_for_its_own_signer`, `a_withdrawn_ask_admits_nobody_after_the_withdrawal_in_any_order`, `rev_a_backdated_record_converges_across_checkpoint_and_log_replicas`, `rev2_a_full_hold_drops_the_withdrawal_and_keeps_the_ask_it_spends`, `t7w_notes_stay_bounded_and_a_flood_pushes_out_its_own`; harness `rv2_a_leave_of_a_parked_join_leaves_no_member_at_the_owner`, `t7w_a_discarded_parked_join_leaves_no_member_at_the_owner`, `t7w_a_forged_withdrawal_spends_no_ask`, `rev_a_strangers_minted_withdrawals_grow_the_owners_log_without_bound`.

### HOL-SEC-272: A channel post or change for a server with no local state skipped its live gates

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.14.4 (39d5d2db). **Affected:** every release through 0.14.3.

**Impact.** A validly signed post from someone who is not a member was stored and shown under a server id the device held no state for. It needed the device to hold that server's MLS group without its state, as a leave or a failed join can leave behind.

**Description.** The channel post ingest took the server's state as an option, and with none it skipped the device proof and the moderation checks (member, may see, may post, not muted, slow mode). The Olm arm already dropped such a post; the MLS arm passed whatever lookup it got. Edits, link cards, deletions, reactions and file cards had the same shape.

**Fix.** The ingest and every change handler drop a frame for a server with no state before any other check, and the gates now take a state rather than an option, so no caller can hand them nothing to judge. The MLS arms drop such frames themselves, as the Olm arms already did, so each layer refuses on its own. The guest path that kept the option was removed with public channels.

**Residual.** None known.

**Test.** `message_ops::tests::review_t7_an_mls_post_for_a_server_we_hold_no_state_for_is_not_stored`, `authz_a_live_change_for_a_server_we_hold_no_state_for_is_dropped`, `authz_olm_channel_changes_need_a_server_we_hold`, `crypto_handler::tests::channel_ingest_gates_stay_wired`.

### HOL-SEC-273: A relay's TURN URI list could write past the desktop ICE server array

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.14.4 (5222fce7). **Affected:** every Windows and Linux release through 0.14.3.

**Impact.** Heap memory past libwebrtc's fixed ICE server array was overwritten in the client, a crash at least. Only a hostile or compromised relay could cause it, by sending eight or more TURN URIs that name its own host.

**Description.** The node kept the relay's TURN URIs that name the relay's host without counting them. On the desktop the forked flutter_webrtc copies the list into libwebrtc's configuration, whose array holds 8 entries, and it wrote one entry per server it was given. The phones' plugin builds a growable list and was not affected.

**Fix.** The native copy stops at the array's size, and the node caps the relay's TURN URIs at 7, the array less the STUN entry, so every platform builds from the same list.

**Residual.** None known.

**Test.** `packages/flutter_webrtc/linux/test/run_native_tests.sh ice-servers` (the shipped copy under AddressSanitizer, 1 to 64 servers), `node::ws_client::tests::a_relay_offering_more_turn_uris_than_a_call_config_holds_is_cut_to_the_cap`, and the "desktop native: ICE servers never run past the native array" guard in `test/nonfriend_relay_only_test.dart`.

### HOL-SEC-274: A peer's voice or call offer could open any number of media sections

**Severity:** Medium (Impact M, Exploitability M). **Class:** A. **Fixed in:** 0.14.4 (1658af7b). **Affected:** every release with voice channels, through 0.14.3.

**Impact.** One seated member, admitted meeting guest or DM friend could add several hundred megabytes to every member it had a leg to, enough to exhaust memory or have iOS end the app.

**Description.** Nothing bounded the media sections a peer's offer or answer opened; the node checked only that the sender sat in the call and that the SDP was under 64 KiB. Every section of an applied offer becomes a transceiver that lives as long as the leg, about 0.9 MB each when idle, and one 64 KiB offer carries 400 to 600 sections.

**Fix.** One gate in the node judges every inbound SDP before it reaches the app or the forwarder: over 64 KiB, more than 64 media sections, or more than 32 that are not rejected. A refused voice or DM call description is never applied; the app rebuilds that leg instead, spaced by a doubling backoff, so a peer on 0.14.3 or older that grew its leg through the #176 leak keeps its voice. The app checks the same numbers before every remote description it applies.

**Residual.** None known.

**Test.** `node::sdp_gate::tests::an_sdp_over_either_section_cap_is_refused`, `node::voice_handler::tests::an_sdp_over_the_section_cap_never_reaches_a_peer_connection`, `every_inbound_sdp_arm_asks_the_section_gate`, `the_dart_mirror_names_the_same_caps`; `test/sdp_section_cap_test.dart`, `test/voice_mic_section_test.dart`.

### HOL-SEC-275: A deleted access label could be assigned again and still opened its channel

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.14.4 (030e5763). **Affected:** every release with access labels (#32), through 0.14.3.

**Impact.** A plain member could read and post in a restricted channel, take its subgroup key and be served its history, while every screen showed the channel as Admin+ only with no labels. Only a member holding Manage roles and running a modified client could arrange it.

**Description.** Deleting a label removes it and its assignments, but its id stays in every channel gate that named it. Nothing stopped the dead id from being assigned again, and the check behind every channel gate matched any id a member held, existing or not.

**Fix.** In the fold an assignment must name a label the server holds at the assignment's own point, and a label made again under the same id takes fresh assignments only. The visibility and posting gates, and the subgroup and history serving that ask them, count only labels that exist.

**Residual.** A member still on 0.14.3 or older keeps applying such an assignment until it updates, and if it leads the channel's subgroup it can add the member's device; updated members refuse that commit and the device's Welcome, so the subgroup stays held while an old member leads.

**Test.** Harness `hs275_a_deleted_label_assigned_again_opens_nothing`; unit `crdt::server_state::tests::hs275_a_deleted_label_cannot_be_assigned`, `hs275_a_dead_label_assignment_opens_no_gate`, `review2_a_dead_assignment_a_re_creation_revives_diverges_legacy_replicas`, `review2_a_checkpoint_carries_a_dead_assignment_a_re_creation_revives`.

### HOL-SEC-276: A voice channel camera turned off and on again was sent without SFrame

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.14.4 (86545460). **Affected:** every release whose voice channel cameras carry SFrame, through 0.14.3.

**Impact.** From the second camera-on of a voice channel session, the camera went out with DTLS-SRTP only, so a device the group's epoch rotated out but whose leg was still up kept seeing it until it was unseated. The relay and TURN still saw only ciphertext.

**Description.** SFrame cryptors are bound to one RTP sender or receiver, and enabling one does nothing when a cryptor for that peer and kind exists. A camera turned off and on again is a new sender, but the cryptor stayed on the removed one, and the receiving side kept its decryptor on the first video receiver of the leg. A camera device switch moved the sender's cryptor but not the receivers', so the camera went dark for every peer. 1:1 calls were not affected.

**Fix.** Every voice channel video sender we add moves the camera cryptor onto it, and every receiver that carries a peer's camera moves the decryptor onto it before a renderer is attached, judged by the sender or receiver object, never its id. Toward a peer on 0.14.3 or older, which binds its decryptor once per leg, a moved cryptor rebuilds the leg, and until then the camera is dark, never in the clear. A camera whose cryptor cannot be made turns off.

**Residual.** None known.

**Test.** `test/vc_camera_sframe_test.dart` ("a re-enabled voice channel camera is encrypted", "a camera device switch keeps SFrame on the new sender", "a camera added again on the same track (Linux keeps it open) is sealed on its new sender", "toward a peer that keeps its decryptor (0.14.x) the camera stays sealed and the leg is rebuilt", "a camera whose cryptor cannot be made stays off"), `test/sframe_camera_gossip_test.dart`.

### HOL-SEC-277: A TIFF, DNG, JPEG XL, Photoshop or 3GP file was sent with its location

**Severity:** Low (Impact L, Exploitability L). **Class:** P. **Fixed in:** 0.14.4 (e81ccd3d, e414182b). **Affected:** every release through 0.14.3.

**Impact.** The place a photo or clip was taken, the camera's make, model and serial number and the capture time reached every recipient of a DM or channel post, and the holders of the server's vault copy. The sender had to pick one of these file types, which arrive as a file card rather than a photo.

**Description.** The metadata strip chose its work by file extension, and a `.tif` or `.tiff` was in neither of its lists. The send path never treated a TIFF as an image to convert, so it left byte for byte with its Exif, GPS, XMP and IPTC data, in the post and in the vault copy, at any size up to the send limit; until Hollow Share was removed in this release, a TIFF over 34 MB sent through Share kept them too. The audit text that said TIFF was re-encoded to WebP was wrong. A DNG is a TIFF and keeps the camera's serial number as well, a JPEG XL keeps Exif and XMP boxes, a Photoshop file keeps Exif, XMP and IPTC resources, and a 3GP or 3G2 clip keeps its 3GPP location box.

**Fix.** TIFF and DNG are cleaned in place without decoding: every image keeps only the tags that lay out, decode and colour its picture, every other tag goes, and every byte no kept tag names is zeroed, so offsets and the file's size stay valid. A JPEG XL keeps only its picture boxes, a Photoshop file only the resources that describe the picture, and a 3GP goes through the MP4 strip. A file the strip cannot clean with certainty is refused, under the same work bound as the other strips. The DM send, the channel post, a received file sent on and the vault upload all carry the same cleaned bytes.

**Residual.** Other camera RAW formats (NEF, CR2, CR3, ARW, ORF, RW2 and the like) were left to HOL-SEC-278, fixed in the same release.

**Test.** `media_strip::hol277::a_tiff_photo_reaches_the_vault_without_its_location`, `a_tiff_keeps_its_pictures_and_loses_every_other_tag`, `a_dng_keeps_its_raw_picture_and_loses_its_location`, `a_damaged_or_crafted_tiff_is_refused_in_time`, `a_jpeg_xl_loses_its_metadata_boxes`, `a_photoshop_file_loses_its_file_info`, `a_3gp_video_loses_its_location`; harness `hol277_a_tiff_photo_sent_leaves_without_its_location`.

### HOL-SEC-278: A camera raw file other than DNG was sent with its location

**Severity:** Low (Impact L, Exploitability L). **Class:** P. **Fixed in:** 0.14.4 (596eba2e, fab96fe3). **Affected:** every release through 0.14.3.

**Impact.** The place a photo was taken reached every recipient of a DM or channel post, and the holders of the server's vault copy. The sender had to pick a raw file, and many raws are over the 34 MB send limit.

**Description.** HOL-SEC-277 added TIFF and DNG to the strip, but no other camera raw format. A NEF, CR2, CR3, ARW, ORF, RW2, RAF, PEF or the like left byte for byte, with its GPS IFD, its XMP packet and the Exif inside its JPEG previews. Some maker notes name a place too: Nikon's location and altitude, Samsung's location names. The TIFF strip could not take these files as they are, because it zeroes the maker note and private tags a raw is developed from.

**Fix.** NEF, NRW, CR2, ARW, ARQ, SR2, SRF, PEF, SRW, ORF and ORI files are cleaned in place without decoding. Every GPS IFD is emptied, and the tags that can name a place or say who took the picture and when are zeroed: XMP, IPTC, GeoTIFF, descriptions and comments, capture times, owner and artist names, serial numbers. Make and Model stay, because raw decoders need them. The JPEG previews lose what a sent JPEG would lose. A maker note is judged by its maker: Canon, Sony and Pentax notes stay whole, a Nikon note loses its location and altitude, an Olympus note its pressure and altitude readings, and a note the strip cannot read for certain is refused. A CR3 loses its GPS and XMP boxes and has its Exif boxes cleaned the same way. A raw that still holds Exif, XMP or IPTC anywhere after the clean is refused, and every other raw format (RAF, RW2, CRW, MRW, X3F and the rest) is refused and not sent. The work stays bounded on crafted files.

**Residual.** A raw keeps what the camera needs to develop it: make, model, software, lens, and the whole maker note of a Canon, Sony or Pentax, so serial numbers, an owner name a Canon or Pentax stores, shutter counts and the world clock city stay; that city is only as fine as a time zone, but it is a place. A CR3 keeps its maker note box, its previews and the metadata copies in its timed tracks.

**Test.** `media_strip::hol278::a_camera_raw_reaches_the_vault_without_its_location`, `a_cleaned_raw_keeps_its_maker_note_and_pictures`, `camera_raw_formats_without_a_cleaner_are_refused`, `a_raw_whose_maker_note_cannot_be_vouched_for_is_refused`, `metadata_the_raw_clean_does_not_know_refuses_the_file`, `a_damaged_or_crafted_raw_is_refused_in_time`, `a_cr3_loses_its_gps_and_xmp_and_keeps_the_rest`, `identity_and_time_tags_outside_the_maker_note_are_zeroed`; harness `hol278_a_camera_raw_sent_leaves_without_its_location`. Real Canon, Nikon, Sony, Pentax, Samsung and Olympus raws changed only in their metadata and developed to the same pixels.

### HOL-SEC-279: A first checkpoint let a removed device's posts in after the fact

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.15.0 (7e0e8c4f). **Affected:** 0.14.0 to 0.14.4.

**Impact.** On a server founded under the cut, every replica that took the owner's first checkpoint admitted and served the posts a removed or stolen device dated between its post window and that checkpoint. The same replica had refused those posts the moment before. It took the removed device's keys and a checkpoint after the removal, and the owner writes one soon after any retire.

**Description.** Past a server's cut, a channel post counts only if a device its author's roster counts wrote it, if a retire's post window covers it, or if it is dated before the lineage's cut clock (rule 3). Rule 3 read the base's `cp_cut`, else the stamped base's own clock. That is right for a server founded before 0.14, whose cut is the owner's first stamped checkpoint. A server founded with a committing nonce is cut at its founding, but its first checkpoint has no `cp_cut`, so rule 3 read that checkpoint's own clock and its children copied it. From then on every replica admitted, live and in backfill, every post a removed device dated before that checkpoint, however long after its removal. Because the owner checkpoints soon after a retire (HOL-SEC-230), the checkpoint that widened the gate usually came right after the removal it should have enforced.

**Fix.** On a lineage cut at its founding, rule 3 admits nothing, since no honest post predates that cut (`ServerState::post_cut_ms`). A self-certifying id whose founding op the replica does not hold yet admits nothing by rule 3 either. Any other lineage reads `cp_cut`, else the stamped base's clock, as before. The change only narrows what is admitted, and checkpoints write `cp_cut` exactly as before, so 0.14 replicas still match every 0.15 checkpoint.

**Residual.** A 0.14.x replica still admits and serves these posts, so its copy of the channel differs from a 0.15 replica's until it updates; a 0.15 catch-up filters such a post like any forged row and does not ask for it again. A replica that holds a stamped base of a self-certifying server but not its founding op admits nothing by rule 3 until the op lands, which no honest replica reaches.

**Test.** `crdt::verdict::tests::hol279_a_lineage_cut_at_its_founding_admits_nothing_by_rule_3_before_or_after_its_first_checkpoint`, `hol279_a_first_checkpoint_never_widens_rule_3_on_a_lineage_cut_at_its_founding`, `hol279_a_self_certifying_base_without_its_founding_op_admits_nothing_by_rule_3`, `hol279_which_founding_op_of_an_id_is_held_never_moves_rule_3`, `hol279_a_legacy_lineage_reads_its_cut_clock_without_a_founding_op`, `hol279_a_lineage_founded_before_the_cut_keeps_its_first_checkpoints_clock`; harness `ar41_a_first_checkpoint_never_admits_a_retired_devices_posts_past_its_window`, `ar41_a_catch_up_settles_on_a_post_only_an_old_replica_admits`.

### HOL-SEC-280: A late retire after a checkpoint ignored the window its base carried

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.15.0 (7e0e8c4f). **Affected:** 0.14.0 to 0.14.4.

**Impact.** A remover could publish a retire whose post window was below the one its base already carried, or the same window again. The post gate keeps the newest window per device, so no post changed verdict, but the extra retires cost the author's quota. It took a checkpoint between a retire and its late mint, and for the lower window a remover that had cleared the device's rows.

**Description.** A retire carries the device's post window. When a retire round mints again, it writes the larger of the window it computes and what our counted retires already hold, so the window never narrows. `retire_payloads` read what our retires hold from the log, the stored rows and the held ops only. Once the owner's checkpoint folded our retire into its base, the retire left the log and its window lived only in the base's `cp_posts_until`. A late mint then saw no held window and wrote the window again on every chunk. If the remover had cleared the device's rows in the meantime, its window fell back to the removal time and the mint wrote that lower date, alone in a retire of its own when nothing else was named.

**Fix.** `retire_payloads` also takes the window the base carries for that device, counted only when the view counts the device that signed it, the same rule the gate and the next checkpoint apply. Every chunk carries the largest of the three, and a lone retire is minted only for a date past all of them.

**Test.** `crdt::verdict::tests::review_a_late_mint_after_a_checkpoint_never_writes_below_the_base`, `review_a_window_the_remover_cleared_is_not_minted_again_below_the_base`.

### HOL-SEC-281: The MLS commit cache took a commit's epoch from the frame's label

**Severity:** Low (Impact L, Exploitability L). **Class:** A. **Fixed in:** 0.15.0 (396d02b4). **Affected:** every release since the MLS commit catch-up (August 2026), through 0.14.4.

**Impact.** A wrong commit sat in one member's catch-up ring at a later epoch. The owner's genuine commit there then read as a fork, so that member probed the owner every 10 s for up to 10 minutes, and a catch-up it served across that epoch was refused and fell back to a repair. No group state, key or message changed. The attacker had to be a member whose commit every receiver accepts, sent with a wrong epoch label.

**Description.** Every member keeps a short RAM ring of the commits it merged, one per epoch, to replay them to a member that missed the broadcast and to judge an owner commit it skips as a fork. The receive path filed an accepted commit under the epoch its sender wrote on the frame (`MlsCommit.epoch`), not the epoch the merge produced, and the first entry at an epoch stayed. A commit valid at epoch N+1 but labelled N+3 was merged at N+1 and filed at N+3, so the owner's real commit for N+3 found the slot taken.

**Fix.** The ring takes only commits this copy merged, under the epoch the merge produced. `MlsManager::cache_commit` takes no epoch and reads the group's own, and every accepted merge feeds it: a received commit, a relayed self-update, our own commits, and a held commit once it merges on a retry. A commit that never merged takes no slot. The frame's label is read only by the skip guard. A newer commit at an epoch replaces the entry there and drops every entry above it, and a new group, a Welcome or a dropped group clears the ring.

**Test.** `node::crypto_handler::a16_owner_seat_tests::a_commit_labelled_with_a_future_epoch_is_cached_at_the_epoch_it_merged_into`, `crypto::mls_manager::commit_cache_tests::only_a_merged_commit_is_cached_under_the_epoch_it_produced`, `the_newest_commit_at_an_epoch_takes_it_and_drops_the_entries_above`.

### HOL-SEC-282: A new server's posts were priced as the biggest server's until the first tick

**Severity:** Low (Impact L, Exploitability L). **Class:** A. **Fixed in:** 0.15.0 (ddbd3dc7). **Affected:** every release since the client pacer shipped (0.13), through 0.14.4.

**Impact.** The owner's own frames, a join answer among them, could wait behind its own burst for minutes. Nothing was lost and the relay never tripped. It took the owner itself posting thousands of messages within 30 s of creating the server.

**Description.** The client pacer prices a broadcast by the node's device bound for its room, and a server room with no bound yet as the biggest server (1,536 devices). The node sent its bounds only on connect and on the 30 s tick, so for up to 30 s after creating a server every post cost the biggest server's price. In a measured run, 10,000 posts sent right after creation held the owner's later frames past two minutes, and a joiner's join parked.

**Fix.** Creating a server sends the room's bound before the room's join and first frame (`room_bounds::send_founded`), from the formula the tick uses. A fresh self-certifying id can hold only our own devices, so this never prices below the relay. A joined server keeps the unknown price until the tick, because nothing known at join time bounds its room. A server the node no longer holds is unbound at once (`WsCommand::RoomUnbound`), so a rejoin in the same run is priced as unknown again.

**Test.** Harness `e15_pace30_a_founded_server_is_bounded_before_its_first_frame`; `relay_pace::tests::a_burst_into_a_founded_server_holds_nothing_behind_it`, `ws_client::tests::review_pace30_a_rejoined_server_is_priced_as_unknown`, `room_bounds::tests::a_server_left_and_joined_again_is_unbound_then_bound_anew`.

### HOL-SEC-283: A photo or video under an unlisted name left with all its metadata

**Severity:** Low (Impact M, Exploitability L). **Class:** P. **Fixed in:** 0.15.0 (c55908c1). **Affected:** every release since the metadata strip shipped in 0.12.0 (HOL-SEC-150), through 0.14.4.

**Impact.** The location, capture time and camera details of a photo or video reached every recipient. The file had to carry a name the strip did not list, or no name.

**Description.** The send path chose whether to clean a file by its extension, and the vault upload used the same rule. A file whose extension was on neither the image path nor the strip's lists left as it was. That covered HEIF and AVIF sequences named `.heics`, `.heifs` or `.avifs`, JPEGs named `.jfif`, `.jpe` or `.jif`, multi-picture `.mpo` files with GPS in each picture, QuickTime `.qt` movies, GoPro and Insta360 videos named `.lrv`, `.insv` or `.360`, a photo named `.svg`, and any photo or video sent under a wrong name or none, a received file sent on included.

**Fix.** A file is judged by its bytes. `content_of` reads the signature and enough of the header after it to be that format, so a text that merely starts like a photo is not taken for one. Each format is cleaned by its strip whatever the file is called, and a file whose header claims a format that then does not parse is refused. Bytes no format claims keep their old answer by name. A movie of sound keeps its tags and loses only where, when and on what it was recorded. A Motion JPEG stream keeps every frame, each cleaned, a Photoshop large document is cleaned like a PSD, a GIF that does not parse is refused rather than cut, and a file ending in Insta360's trailer is refused under any name. Over 288,844 synthetic inputs, 1,302 real files and a sweep of text and source files, only the intended answers changed.

**Residual.** Audio outside an ISO movie (MP3, Ogg, WAV, AIFF) keeps its chunks, and MPEG-TS and AVCHD, ASF and WMV, FLV and JPEG 2000 leave unchanged under any name, as since HOL-SEC-150. An SVG is never changed, so a photo embedded in it keeps its Exif. A real Insta360 video is refused, not cleaned. TIFF-based scientific files lose the private tags their readers need, or are refused. In 0.15 a sound recording keeps its movie header's recording times and any recording date in its user data, key list or XMP packet. 0.16 removes them (HOL-SEC-299), except a date an app writes into the iTunes year tag.

**Test.** `media_strip::tests::a_photo_or_video_is_cleaned_by_its_bytes_under_any_name`, `a_damaged_photo_or_video_is_refused_under_any_name`, `a_file_that_holds_no_photo_or_video_keeps_its_bytes`, `a_camera_raw_under_another_name_is_cleaned_or_refused`, `a_forwarded_photo_under_another_name_is_cleaned`, `a_text_that_starts_like_a_photo_keeps_its_bytes`, `a_gif_that_does_not_parse_is_refused_not_cut`, `a_movie_of_sound_keeps_its_tags`, `a_motion_jpeg_keeps_every_picture`, `a_photoshop_large_document_is_cleaned`, `an_insta360_trailer_refuses_the_file`, `file_handler::tests::only_converted_photos_skip_the_send_reads_clean`; harness `fms283_media_under_any_name_leaves_without_its_location`.

### HOL-SEC-284: A big server's posts were priced below the relay's charge

**Severity:** Low (Impact L, Exploitability L). **Class:** A. **Fixed in:** 0.15.0 (3db362b0). **Affected:** every release since the relay's circuit breaker was enforced (0.14.0), through 0.14.4.

**Impact.** The relay closed an honest poster's socket with 1013 and the session resumed. Nothing was lost. It took a big server of multi-device members and a sustained rate of posts, typing or MLS broadcasts.

**Description.** The client pacer prices a broadcast by the node's device bound for the room. The bound counted each member as the devices the resolver links to it, at least one, but co-members' rosters never reach the resolver. The relay charges for every device in the room that shares its audience, hidden ones included, so every silent multi-device member was priced as one device while the relay charged all of them. The tick also bounded a newly joined server while its member list was still filling in. With 512 identities of three devices each, a post was priced at 692 W while the relay charged up to 1,537 W, and a sustained post rate drained the bucket in minutes without the pacer ever waiting.

**Fix.** Each member counts as the most devices anything the node holds places under it, at least one: the resolver's links, the server's authority view, and the bound leaves of the server's MLS group. Our own devices and the pad go on top, as before. A server whose member list may still grow, during a join or before its first catch-up finishes, is priced at least as the unknown server (1,536 devices). A floor of three devices per member was tried and dropped, since it slowed big single-device servers about threefold.

**Residual.** An online device with no MLS leaf, of a member whose roster we hold nowhere, is not counted, and past the pad that can still trip a 1013. A device back after days prices its rooms by the member list it left with until its catch-up lands. A member who hands the door secret to fresh identities makes the relay charge honest posts more than any client can bound, which pauses posters until a kick moves the lock.

**Test.** `room_bounds::tests::members_the_resolver_cannot_place_count_their_known_devices`, `a_member_counts_its_most_known_devices`, `the_node_counts_a_members_leaves_from_its_group`, `an_unsettled_server_is_priced_as_unknown_at_the_least`, `unsettled_reads_pending_joins_and_the_settled_mark`; harness `e15_pace284_a_hidden_co_member_device_never_bounds_a_room_below_the_relay`.

### HOL-SEC-286: A member an owner's restore dropped guessed its own standing, and its Leave could strand its seat

**Severity:** Low (Impact L, Exploitability L). **Class:** A. **Fixed in:** 0.15.0 (6662df59). **Affected:** 0.14.4.

**Impact.** A member that the owner's restore went on to keep was told it might no longer be a member, and its Leave dropped the server without sending a leave. Every other member kept its seat and its MLS leaf, a seat nobody would use again. A member the restore dropped could not tell either. It needs an owner recovery that steps a member's base back, which an honest owner causes by losing the device that wrote the checkpoint.

**Description.** Owner M has devices D1 and D2. D1 writes the server's checkpoint and then admits member K. M's recovery drops D1 and keeps D2. At K, D1's checkpoint is no longer eligible, the base steps back, and K's fold no longer counts K, while K's recovery hold keeps K's seat. 0.14.4 listed the server as held out ("You may no longer be a member"), and a Leave dropped it with no op. D2's settling then kept K, so every other member still seated K and K's leave never reached anyone. During the hold, a member the settling will keep and one it drops hold the same local state. A settling never reaches the members it drops (HOL-SEC-234), and no clock ends a hold, so the member cannot work out its own standing.

**Fix.** The member no longer guesses. While its hold is open and its fold does not count it on its own, the server is listed as Restoring, with no channels, members, invites or composer. An owner device tells it the outcome in a new Olm-carried notice, `SettledOut`, signed over `hollow-settled-out1` and bound to the server, the member, the settling, the settled checkpoint and the signing device. The settler sends it right after its settling folds, pinned to the server room so the relay keeps it for a device that is away. Any owner device that is on screen, caught up and on its own settled line also answers the member's `SettledAsk`. The asks back off to 6 h, and answers are limited to one per asker every 10 min, 60 a minute and 1,024 askers. The member accepts a notice only for its own open hold on an anchored server, from a device the roster view places under the owner, with every device that opened the hold named and no longer counted. A good notice is kept in a local row, never on server state, and never closes the hold. A notice cannot touch a member whose fold counts it on its own. A Leave by a member the hold keeps without its fold seating it is kept. The server is hidden and muted at once, nothing is sent, and the one signed leave goes once the fold counts the member.

**Residual.** A member whose owner runs 0.14.x, which settles but never tells or answers, stays Restoring until it leaves, and that leave never resolves. An owner device on its own settled line that signs a false notice makes a step-back member's Leave drop the server with nothing sent, so if a later settling keeps that member, the others keep a seat for someone who asked to leave. Until the notice reaches a dropped member that its kept ops still list, that member's posts are refused by its peers.

**Test.** `settled_out::tests::{the_signed_bytes_are_pinned, a_good_notice_is_accepted_and_every_rule_refuses_alone, an_opener_we_cannot_place_fails_closed, a_row_marks_only_the_hold_it_was_judged_against, only_a_settled_owner_on_the_settlings_line_answers, an_ask_never_rereads_our_checkpoints, the_answer_book_is_bounded, asks_back_off_to_a_ceiling, the_way_back_is_kept_only_for_whom_the_hold_names}`, `message_ops::hs286_tests::a_kept_leave_server_takes_no_live_post`, `fetch::tests::a_kept_leave_server_takes_no_pushed_post`, `age_gate::tests::hs286_a_kept_leave_is_muted_at_the_relay_and_no_age_move`; harness `a16g_a_member_past_the_floor_the_in_app_settling_keeps_is_never_listed_held_out` (RED before the fix), `a16g_a_member_a_settling_dropped_lists_its_server_held_out`, `f5lr_a_member_a_settling_dropped_leaves_the_server_without_an_op` and the `hs286_*` block, `forged_wrong_signer_notices_change_nothing` and `a_strangers_ask_is_never_answered` among them; widget `test/widget/restoring_server_test.dart`.

### HOL-SEC-288: A witness count flood keeps the honest restore point out of the check, and the thief's line becomes the pick

**Severity:** Medium (Impact H, Exploitability L). **Class:** C. **Fixed in:** 0.15.0 (ff8cdda2, c18351a1, 032e5750). **Affected:** 0.14.0 to 0.14.4.

**Impact.** After a stolen device, the owner's restore offered the thief's checkpoint as the clear answer and did not list the honest restore point at all, so restoring kept what the thief did after the loss. It needs the stolen owner device, 16 or more puppet identities the thief admitted as members that answer online, and honest members who are not the owner's contacts.

**Description.** A person whose only device was stolen restores each server they own on a fresh install, from what members witnessed before the moment T they last had the device. One honest witness blocks a puppet line, because puppets admitted after T are never members of a checkpoint written before T, but only if the honest point is checked. The restore checked at most 16 distinct contents, ranked by contacts, then by how many identities named each, then by date. It counted every device of an identity toward every content it named. The thief holds the owner's device, so it can sign any number of checkpoints that chain on the honest point and list its puppets, and the restore asks those puppets because honest members' answers list them. With 16 such checkpoints each named by three puppet devices, an honest point named by two members who are not contacts ranked 17th and was never checked. Its witnesses then counted for nothing, and the newest thief checkpoint became the pick. Records of stored owner ops, added in 0.14.3, had the same flood: 16 slots ranked by devices, so 11 puppets with three devices each kept an honest member's record out.

**Fix.** Each asked identity is charged exactly one content or record, the one named by its answer folded longest ago, and a newer sibling answer or a "none" never moves that charge. Each identity keeps at most three answers, and a server holds at most 64 contents and 64 records, one per identity the restore can ask, so every charged point is held and checked. Past 64 MiB the heaviest share gives way, with bytes split across the identities naming a content, never by age, size alone or device count. A content is checked as a base when it is held, so one that is no restore point takes no room. Record checks are paced to one replica fold a tick, and the restore waits for an unchecked record until a fixed bound (504 s); an unchecked record counts for nothing. Each ask takes one answer, and identities named equally often are asked in a salted order, never by id.

**Residual.** A point named by n honest members is safe from byte eviction up to n MiB, so a single honest namer of a checkpoint over 1 MiB can be pushed out by 63 padded puppet checkpoints. The restore asks at most 64 identities, and a puppet has one more source than an honest member no contact or friend names, so 64 or more puppets online when the restore asks take every ask slot. Puppet records can hold the restore at "Checking" for about two minutes. An honest member whose second device holds a thief checkpoint it cannot date can be charged that point instead of the honest one; a fix is planned after 0.15.

**Test.** `restore_flow::tests::a_count_flood_never_keeps_the_honest_point_out_of_the_check` and `witness::tests::a_record_flood_never_keeps_an_honest_record_out` (RED on v0.14.4-beta), `review3_puppet_named_thief_checkpoints_never_evict_the_honest_point`, `a_byte_flood_gives_way_by_heaviest_share`, `held_contents_are_ours_bounded_and_fair`, `every_asked_identity_keeps_its_own_record_past_sixteen`, `record_checks_are_paced_and_kept_until_the_replica_changes`, `review4_a_sibling_devices_none_never_drops_the_honest_point`, `review4_puppets_never_take_every_ask_slot`, `review4_puppet_devices_never_fill_the_book_against_a_late_honest_member`, `review5_puppets_reanswering_with_fresh_records_hold_the_restore_forever`, `review5_three_later_nones_evict_the_identitys_naming_answer`, `review5_an_unchecked_record_past_the_bound_counts_for_nothing`; harness `pr216_a_device_that_held_nothing_before_t_keeps_what_the_lost_device_did_before_t`. The ask-slot residual is pinned by `review4_residual_puppets_named_by_more_sources_take_every_ask_slot`.

### HOL-SEC-289: A JPEG kept any block of a kind it did not know, a damaged Exif block included

**Severity:** Low (Impact L, Exploitability L). **Class:** P. **Fixed in:** 0.15.0 (e3deace0). **Affected:** 0.12.0 through 0.14.4.

**Impact.** A JPEG's Exif block, GPS included, its comment or another application block reached every recipient. The block's marker byte has to be damaged, or the file built that way, or one picture must lack its end and be followed by another.

**Description.** The JPEG strip listed the marker kinds it removed and kept every other kind as written. One changed byte in the marker of an Exif block or a comment, to a reserved or extension kind no JPEG uses, sent the block on with its GPS coordinates or text. The walk also read a picture start inside a picture as a block with a length, so a picture without its end, followed by another, could carry the second picture's comment and Exif out inside that "block". A JFIF, ICC or Adobe block, which the strip keeps, ran over the Exif block or comment after it when its own length byte was damaged. A camera JPEG whose first marker byte was damaged was not taken for a JPEG at all, and under a name outside the photo list it left byte for byte. A picture whose end marker was damaged ran on as scan data over the trailer after it. The JPEGs inside a TIFF, DNG or camera raw were judged by the same rule.

**Fix.** A sent JPEG keeps only the blocks a decoder reads: frame headers, tables, the restart interval, scans, the line count, and JFIF, AVI1, ICC and Adobe application blocks. Every other application block, every comment and any JFXX thumbnail are dropped, and any other marker kind refuses the file, as libjpeg refuses those kinds. Each kept block must hold exactly what its own fields say, so a damaged Exif or comment marker turned into a kept kind fails the check and refuses. A kept application block leaves only as long as its fields define, an ICC profile's chunks must add up to its declared size, and a kept block that still holds an Exif, XMP or Photoshop mark refuses. A file whose first block holds a known payload is a JPEG whatever its marker bytes say, and `.jfif`, `.jpe`, `.jif`, `.pjpeg` and `.pjp` are photo names. A picture without its end refuses when what ran on holds a metadata or movie mark. Of 435 real camera JPEGs, 427 leave byte for byte as before, three damaged ones stay refused, and five change, none refused.

**Residual.** JPEG-LS files are now refused under every name, where they were sent as they were.

**Test.** `media_strip::hol289::a_damaged_exif_or_comment_marker_never_keeps_its_block` (every value of the marker bytes), `a_reserved_or_extension_marker_refuses_the_picture`, `a_well_formed_picture_keeps_every_block_a_decoder_reads`, `a_block_unlike_its_own_fields_refuses_the_picture`, `a_picture_start_inside_a_picture_refuses_it`, `a_damaged_length_never_lets_a_kept_block_carry_metadata`, `kept_blocks_leave_as_their_fields_define`, `a_later_picture_with_a_damaged_comment_marker_keeps_no_metadata`, `a_damaged_first_marker_is_still_a_jpeg_under_any_name`, `a_picture_without_its_end_keeps_no_trailer`, `a_frame_without_its_end_keeps_the_frames_after_it`, `a_jpeg_inside_a_tiff_with_a_damaged_marker_is_refused`, `strip_answers_as_0_14_did`.

### HOL-SEC-290: In a DM call, every screen-share leg after the first ran without SFrame

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.15.1 (4e89f078, 1dc2bc97, 75eb49d1). **Affected:** every release through 0.15.0.

**Impact.** A re-watched, restarted or rebuilt screen share in a DM call kept only DTLS-SRTP, without the SFrame layer every media path promises. Its fingerprints ride Olm, so the relay and TURN still saw only ciphertext. No attacker was needed; it happened by itself.

**Description.** A DM call carries each screen share on its own leg. Its SFrame cryptors were named per peer, enabling one did nothing when a cryptor of that name existed, and nothing dropped them when a leg closed. So only the first leg of each kind in a call was sealed: a re-watch, a share stopped and started or a re-offer at a new size ran unsealed. A media rebuild disposed every share cryptor, so a live share ran unsealed after it too. Both ends did the same, so no picture froze and nobody noticed.

**Fix.** Share legs have their own cryptor service, tied to the call and untouched by a media rebuild, and each leg has its own cryptor name, dropped when the leg closes. Only senders and receivers that carry a track get a cryptor, since native crashes on a trackless one, which Windows lists beside the screen's. Voice room share legs use the same filter. A share offer's session name says what its leg seals, the viewer opens exactly that, and its answer names the offer it answers. Beside a 0.15.0 peer, which seals only its first leg of each kind, each leg is sealed at both ends or at neither, and a media rebuild beside one offers and watches its shares again, sealed afresh. A leg that cannot be sealed or opened is never offered or answered.

**Residual.** Beside a 0.15.0 peer, a second leg built before the first leg's answer arrives can freeze until it is watched again. It is never sent in the clear.

**Test.** `test/dm_share_sframe_rewatch_test.dart` (RED before the fix), `test/dm_share_sframe_test.dart`, `test/share_sframe_test.dart`, `test/vc_share_stop_keeps_watch_test.dart`, unit `scrub_keeps_a_share_offers_session_name`, Windows fleet `dmsf_share_rewatch`.

### HOL-SEC-291: Our own floor mark read as Missing when we authored nothing in the server, so the member stepped out of its own fold

**Severity:** Low (Impact L, Exploitability L). **Class:** A. **Fixed in:** 0.15.1 (5f9efa36). **Affected:** 0.14.0 to 0.15.0.

**Impact.** During an owner recovery hold, a member that had never written an op in the server stopped counting itself until an unrelated rebuild, and handed out no key or link meanwhile. It fails closed, and nobody gains anything.

**Description.** When an owner's recovery drops the only device that wrote a server's checkpoint, each member writes a floor mark and holds every seat until the recovery ends. A member minted its own mark and folded it at once. The authority view is rebuilt from the authority set, so a member with no op of its own in the server had no view entry, and its own mark read as Missing. The member's fold stepped back and no longer counted the member. A fold that took checkpoint rosters it did not hold dropped the entry again mid-fold.

**Fix.** `own_floor_mark` fills our own view entry before it creates the mark, as `author_checked` does for our other ops, and the round end, the mark after a restart and the trigger path all use it. A fold that takes new checkpoint rosters refills the judged authors after its view refresh.

**Residual.** None known.

**Test.** `our_own_floor_mark_counts_when_our_view_held_no_entry_of_ours`, `our_own_mark_after_a_restart_counts_when_our_view_held_no_entry_of_ours`, `our_own_floor_mark_counts_in_a_fold_that_takes_new_checkpoint_rosters`, `our_own_mark_at_a_trigger_without_a_round_counts_when_our_view_held_no_entry_of_ours`; harness `sec234b_a_kept_member_and_its_newcomer_get_the_key_during_the_hold`.

### HOL-SEC-292: The macOS native log sink forwarded libwebrtc INFO lines, ICE passwords among them, into the debug log

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.15.1 (8e5dcdf7, 85b32394). **Affected:** macOS, 0.11.1 to 0.15.0.

**Impact.** On macOS the ICE password of each call leg reached the local debug log, which a person may send to support, and only a substring filter kept SFrame key lines off the disk. An ICE password is useless once its call ends.

**Description.** Hollow forwards libwebrtc's own log lines into `hollow_debug.log` at warning level. The darwin plugin started its log sink before setting its severity, and the engine fixes a sink's severity at start, so on macOS every INFO line was forwarded whatever the app asked for. Those lines include each leg's ICE password and every SFrame key derivation. The filter added for HOL-SEC-142 in 0.12.0 dropped the key lines; in 0.11.1, before it, they reached the log on macOS too.

**Fix.** The darwin sink takes its severity before it starts and restarts on a change, and the plugin's initialize call no longer replaces the asked severity with its default of "none". The filter also drops ICE passwords and libsrtp key and salt dumps, so a run widened by hand keeps them off the disk.

**Residual.** On a run widened by hand, the substring filter is still what keeps key lines off the disk.

**Test.** `run_native_tests.sh log-sink-severity-darwin` (the real method bodies against the WebRTC pod), `test/webrtc_native_log_test.dart`.

### HOL-SEC-293: The @ list, the user menu's Mention and the stream overlay sent the private nickname we gave someone

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.15.2 (0990c4d3). **Affected:** 0.3.1 to 0.15.1.

**Impact.** A nickname you gave someone for yourself, which the app says only you see, went to every member who can read a channel, or to anyone watching your stream. The relay saw none of it. No attacker was needed or could cause it.

**Description.** The functions that choose which name to show for a person put your private nickname before their profile name, and the @ list, "Mention" in the user menu and the stream overlay used them for names that leave the device. Picking someone with a private nickname and no server nickname wrote "@" and the private nickname into the post. The desktop @ list did so from 0.3.1, the phone's from 0.7.0, Mention from 0.10.1, and the overlay showed friends under those names from 0.12.1. The name stood in the message box before sending, but nothing said it was the private one.

**Fix.** Names that leave the device come from `publicNameForPeer`: the server nickname, else the profile name, else the short id. The @ list still shows the private nickname.

**Residual.** Posts sent before the update keep the private nickname until they are edited or deleted. A nickname typed by hand is sent as typed.

**Test.** `test/widget/private_nickname_mention_test.dart`, `test/user_context_menu_test.dart`, `test/overlay_publisher_test.dart`.

### HOL-SEC-294: On Mac and iPhone, closing a data connection at the wrong moment could corrupt memory

**Severity:** Medium (Impact H, Exploitability L). **Class:** A. **Fixed in:** 0.15.2 (1308e944). **Affected:** macOS and iOS, 0.4.0 to 0.15.1.

**Impact.** A peer with a WebRTC connection to the user could corrupt the app's heap through our flutter_webrtc fork on Mac and iPhone, which at least crashes the app. It needs a narrow moment, and no exploit was tried.

**Description.** When two people connect at the same moment, one side drops the connection it had just started, and on December 13 the Mac app aborted there. Two flaws in the plugin could cause it. Data channel events went to Dart from WebRTC's signaling thread, which read the channel's event sink and queue while the main thread freed them. And a closed channel was released while one of its WebRTC callbacks could still run, so the write WebRTC makes after such a callback landed in freed memory. A peer can provoke both by opening, filling and closing data channels, or by dialling at the same time as the user. Outside the app the old plugin gave the exact signature of the December 13 crash in 4 of 22 runs. The crash report holds no heap, so it cannot prove that this was the cause that day.

**Fix.** A channel's event sink and queue are used on the main thread only. A closed channel stays on its connection until WebRTC reports it closed and its last callback has ended, and the other channels go only once the connection has closed. The channel, track and stream dictionaries are locked, and every other event sink another thread reads is atomic. A connection that already holds 16 channels refuses the peer's next one.

**Residual.** None since 0.15.3 (7b5f1346). In 0.15.2 the limit of 16 channels existed on macOS and iOS only (see HOL-SEC-296), and the event handler of a closed connection was never removed, so that connection object stayed in memory until the app quit.

**Test.** `run_native_tests.sh event-race-darwin` (the real plugin classes against the real WebRTC library). The released plugin let go of a channel during one of its callbacks in 25 of 25 closes, the fixed one in none of 83,793.

### HOL-SEC-295: A push notification could show a post from a restricted channel the person may not see

**Severity:** Medium (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.15.2 (5e84f9bd). **Affected:** Android 0.6.0 to 0.15.1; iPhone 0.6.0.

**Impact.** A notification on the phone of someone without access to a restricted channel could show the text of one of its posts, and on Android the channel's name. From 0.7.0 it takes a sender who has not yet heard that the person lost access, or a post sent just before the change.

**Description.** A channel push wakes the phone, which fetches the waiting posts and shows a notification. The fetch showed whatever its keys could open and never asked whether the person may see the channel now. In 0.6.0 restricted channels had no encryption group of their own and a post in one woke every offline member, so a notification could show text from a channel the person was never allowed to see. From 0.7.0 each restricted channel has its own group and the sender leaves out members without access, which left the time between losing access and the group removing the person's device. From 0.9.4 that includes access that came from a label or a temporary grant. The iPhone was affected in 0.6.0 only, since from 0.7.0 its notification extension opens only the server's own group. On Android, a fetch that could not open a post also named its channel in the fallback notification.

**Fix.** The fetch asks whether the person may see the channel now. A post in a channel the stored state hides gives a notification that names nothing, and nothing of the post leaves the fetch. The post is still stored, so it appears if the person regains access. Android's fallback names only the server for such a channel.

**Residual.** None known.

**Test.** `w2push_a_post_in_a_channel_we_may_not_see_alerts_and_names_nothing` and the other `w2push` tests in `node/fetch.rs` and `api/network.rs`.

### HOL-SEC-296: On Windows and Linux a connected peer could corrupt memory by opening data channels or streams

**Severity:** Medium (Impact H, Exploitability L). **Class:** A. **Fixed in:** 0.15.2 (8d2d7f0f). **Affected:** Windows and Linux, 0.4.0 to 0.15.1.

**Impact.** A peer with a WebRTC connection to the user could corrupt the plugin's maps or the heap on Windows and Linux, which at least crashes the app. It needs a narrow moment. The races were shown in a test, not seen in a running app.

**Description.** WebRTC runs its callbacks on its own signaling thread, and Dart's calls run on the platform thread. When a peer opened a data channel, the signaling thread wrote it into a map under a lock, while the platform thread searched and erased in the same map without that lock on every send, buffer check and close. The map of a peer's media streams had the same flaw, and opening a channel also registered a message handler from the signaling thread in a Flutter engine table that has no lock. A sweep of the same code found three more flaws. A track the peer replaced could be freed while a sender, a transceiver or a frame capture still used it. Channels Dart never closed were never freed, so a peer could leave some behind on every connection. A channel WebRTC refused was used as a null pointer and crashed the app, though only when our own call failed. 0.3.1 was built from a copy outside the repository and cannot be checked.

**Fix.** The channel map and the engine's handler table are touched on the platform thread only. A channel the peer opens is observed at once, so no early message is lost, and is added by a task posted to the platform thread. The stream and track maps share a lock that is never held over a call into WebRTC, and tracks and channels that were looked up are held by reference while in use. Channels Dart never closed go with their connection, and a refused channel is returned as an error.

**Residual.** In 0.15.2 a peer could still open any number of channels inside one connection, which cost memory until that connection was disposed, and the observer of a closed connection was never freed. Both are fixed in 0.15.3 (7b5f1346). Races of the same kind in the WebRTC library under the plugin are HOL-SEC-329.

**Test.** `run_native_tests.sh data-channels` under ThreadSanitizer and AddressSanitizer (the whole plugin over a stand-in for WebRTC). Six of its seven cases fail on the old code.

### HOL-SEC-297: On a computer, a file saved from a server's vault could open its save dialog over the app lock

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.15.2 (f904ec3c). **Affected:** desktop, 0.12.0 to 0.15.1.

**Impact.** Someone at an unattended computer could see a file's name while the app lock covered the window, and save that one file, decrypted, to any folder. It needs the owner to start a save and leave while it waits.

**Description.** In a server of six or more members, a file that is not a picture lives only in the server's vault, so saving it first asks other members for its pieces, which can take up to a minute. When the desktop app lock came up during that wait, the save dialog still opened above the lock cover once the pieces arrived. Phones could not save a vaulted file before 0.15.2, so no released phone version was affected.

**Fix.** No save dialog or sheet opens, and nothing is decrypted, while the app is locked. A phone asks only once the app is back on screen, since a phone locks as it returns, and on iPhone a sheet the lock catches open is closed. A desktop dialog that is already open cannot be closed by the app, so its answer is written only after the unlock.

**Residual.** In 0.15.2 a backup, a sticker pack or a server template still opened its dialog without this check, and a phone backup takes long enough to prepare that its sheet could open over the cover. That is HOL-SEC-326, fixed in 0.15.3.

**Test.** `test/attachment_download_test.dart` ("no sheet and no plain copy over the lock cover" and the per-platform cases with no plain copy left), with a mutation of each check.

### HOL-SEC-298: The relay turned away a lost device on 0.12.0 before telling it to destroy itself

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.16.0 (47c416cb). **Affected:** the official relay and relay builds 0.15.0 to 0.15.3.

**Impact.** A lost device still on 0.12.0 kept the identity and messages its owner had ordered erased. 0.12.1 replaced that version after eleven days, and no other version could miss the order.

**Description.** A destroy order for a lost device is signed with the recovery phrase and waits at the relay until the device connects. Since 0.15.0 the relay refuses apps older than 0.14, and one sign of an old app is a full login that asks for no session. The relay refused such a login on the spot, before the step that hands out destroy orders, so the device never heard that one was waiting. Apps before 0.12.0 know no destroy order. An app from 0.12.1 to 0.13 logs in with a session and is refused only at its first join, when it already has its order.

**Fix.** A login the relay would refuse as old goes through when a proven order waits for that device, one whose phrase signature and consent the relay checked at deposit. The device gets the order, is still recorded as running an old app, and is closed at its first join. Once it confirms the order, its logins are refused again. A deposit the relay cannot verify opens nothing.

**Residual.** A 0.12.0 app that turns the order down reconnects about once a second while the order waits, within the limit for its address. The operator's denylist, a missing license, a cooldown and a full address still come before the order.

**Test.** Relay `test_old_clients` and the live checks `old_clients_kill_*` (login, delivered, fetch, join refused, before the close, acked).

### HOL-SEC-299: A sound recording left with the time it was made

**Severity:** Low (Impact L, Exploitability M). **Class:** P. **Fixed in:** 0.16.0 (cf79310f, caabfbda). **Affected:** 0.15.0 to 0.15.3. Earlier releases cleaned no sound file (HOL-SEC-283).

**Impact.** Whoever received an M4A, M4B or 3GA recording could read when it was made, usually to the second. The relay could not, since the file is end-to-end encrypted.

**Description.** 0.15.0 removed the location, the device's make and model and Apple's creation date from a sound file, and left every other date. Ordinary recordings carry the time in the movie, track and media headers. Apple's AVFoundation also writes a `date` box into user data when an app exports a recording with a creation date, and ffmpeg can write one in four more places. An XMP packet and a `prft` box stayed too. The header times were listed as a residual of HOL-SEC-283, but the whitepaper said a sound recording loses its dates. A video kept a `prft` box, and nothing else of these.

**Fix.** The strip zeroes the header times and removes the date boxes in user data, every date in the key list, an XMP packet and a `prft` box, in the clean that streams files over 34 MB as well. A large file whose cleaned copy still holds any of them is refused. The iTunes tags stay, a song's year included.

**Residual.** A full recording time that an app writes into the iTunes year tag stays, because songs keep their release date there. A song tagged the QuickTime, 3GPP or key-list way loses its year.

**Test.** `media_strip::sound_dates::a_real_recording_loses_the_dates_in_its_user_data`, `a_recording_loses_every_date_box_and_nothing_else`, `a_songs_tags_and_year_stay_byte_for_byte`; `strip_stream::tests::rewalk_refuses_a_recording_with_a_date_left`, `the_sound_walker_frees_every_date_box_across_window_edges`.

### HOL-SEC-300: A message id named no author, so a member could take a post's place

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.15.0 (8891c359, 2c8dffd6). **Affected:** every release through 0.14.4.

**Impact.** On a device that lacked the real post, another member's words stood in for it, and every reply, reaction, edit, deletion, pin and file card naming its id landed on theirs. It needs membership in the server, or being the other party of a DM, and the id before the device holds the post.

**Description.** A message id was 32 random hex characters the sender picked, bound to no author, and every store keeps the first row it sees under an id. A member who copied an id it saw (in a reply, a pin, a link card or a sync ask) and posted under it before a device held the real post left that device holding the member's words in the post's place. Such a device is a fresh joiner during backfill, one back from a long absence or one past its history window. It dropped the real post as a duplicate, served the copy onward, refused the author's own edits and deletions as another author's, and pointed replies, reactions, pins and file cards at the copy. A different author's live copy of a held id was also shown until the chat reloaded, and any member could hang a file card under another author's post id.

**Fix.** A post minted on 0.15 carries an `m1` id of 58 characters: a nonce and a hash over `hollow-mid1`, the author's master id, the context the signature binds (server and channel, or the DM recipient) and the nonce. The id rides inside the signed fields, so a 0.14 app still verifies, stores and serves an m1 post. The signer, the verifier, every row writer and every file card arm refuse an m1 id that does not name the row's author or context, and no arm shows a refused copy. A copy of a held id reaches the screen as a duplicate only when the held row is the same message. The app mints ids only through two FFI calls. Once per database a sweep removes stored m1 rows whose id does not name their author and asks for the real posts by id, in the channel or conversation the id names, for up to 7 days. A pin also names the author of the post it pins (`PinnedPostAuthor`), and only that author's row stands for it. A refusal of new legacy ids on the live path is written and switches on when 0.14 interop ends.

**Residual.** Ids minted before 0.15, and every id a 0.14 app sends, name no author. On a device that lacked the real post when another member's copy arrived, such an id stays open to a squat through sync, since backfill keeps taking legacy ids, and only pinned posts are healed. A held legacy row is never replaced or shown over by a different author's copy, and posts with m1 ids are protected from 0.15 on.

**Test.** `mid_commit::tests` (vectors shared with Dart, `test/mid1_vectors.json`), `crypto_handler::s300_sig_tests`, `e15_sec300_tests`, `file_commit::tests::a_card_under_another_authors_m1_id_is_refused`; harness `s300_a_live_squat_is_refused_and_never_shown`, `s300_an_l2_refusal_emits_nothing`, `s300_a_backfilled_copy_of_a_held_legacy_id_is_refused_whole_in_a_channel`, `a_squat_landed_first_heals_to_the_real_post_by_sync`, `a_squat_landed_first_heals_in_a_dm_too`, `s300_live_refuses_a_new_legacy_id_once_interop_ends`, `s300_a_pushed_squat_is_refused`, `s300_a_peeked_squat_is_never_shown`, `s300_a_dm_under_a_channel_id_is_refused`, `s300_old_app_interop_both_ways`, `s300_a_file_card_under_another_authors_id_is_refused_and_the_vault_relink_lands`; Dart `test/sec300_message_id_test.dart`.

### HOL-SEC-301: A WebP of many EXIF chunks made the metadata strip run for hours

**Severity:** Low (Impact L, Exploitability L). **Class:** A. **Fixed in:** 0.14.3 (d2cd7ae4). **Affected:** every release with the send-side metadata strip, through 0.14.2.

**Impact.** Sending one crafted WebP never finished and held a thread and a core for hours.

**Description.** Reading the orientation out of each EXIF chunk walked as many entries as the chunk claimed, up to 65,535, even past the end of the chunk.

**Fix.** The read stops at the first entry that does not fit in the chunk; entries past the end never matched, so every answer is unchanged.

**Residual.** None known.

**Test.** `media_strip::tests::a_webp_of_many_exif_chunks_takes_one_pass`, `strip_answers_as_0_14_did`.

### HOL-SEC-302: The metadata strip held about 24 bytes for every sample of a GPS track

**Severity:** Low (Impact L, Exploitability L). **Class:** A. **Fixed in:** 0.14.3 (d2cd7ae4, 73f9d9e0). **Affected:** every release with the send-side metadata strip, through 0.14.2.

**Impact.** Sending one crafted video took about 24 times its size in memory, enough to end the app on a phone.

**Description.** The strip spread a GPS track's sample tables into a list per sample before zeroing any, and read a table past the end of its box.

**Fix.** Samples are zeroed while the tables are walked, each table is read only inside its own box and held at the width the file wrote it, and a table longer than its box refuses the file.

**Residual.** None known.

**Test.** `media_strip::tests::a_fixed_size_sample_table_is_walked_without_holding_it`, `a_sample_table_longer_than_its_box_is_refused`, `rev_sample_tables_hold_at_most_twice_the_file`, `rev_a_heic_extent_list_holds_at_most_twice_the_file`.

### HOL-SEC-303: The metadata strip's box lists held five times the file

**Severity:** Low (Impact L, Exploitability L). **Class:** A. **Fixed in:** 0.14.3 (73f9d9e0). **Affected:** every release with the send-side metadata strip, through 0.14.2.

**Impact.** Sending one crafted video or HEIC took about five times its size in memory, enough to end the app on a phone.

**Description.** The MP4 and HEIF strips listed each level's boxes at 40 bytes an entry, while a box can be as small as 8.

**Fix.** An entry takes 13 bytes and each list is allocated once at its exact size.

**Residual.** None known.

**Test.** `media_strip::tests::rev_a_box_list_holds_at_most_twice_the_file`, `a_box_list_takes_the_room_it_holds`.

### HOL-SEC-304: A GIF cut inside its header was sent without its metadata removed

**Severity:** Info (Impact L, Exploitability L). **Class:** P. **Fixed in:** 0.14.3 (73f9d9e0). **Affected:** every release with the send-side metadata strip, through 0.14.2.

**Impact.** A GIF of at most 780 bytes went out exactly as it was. Only a vault upload sends such a file.

**Description.** The GIF strip returned a file cut inside its header or colour table unchanged, where every other format refuses a file it cannot read to the end.

**Fix.** Such a GIF is refused.

**Residual.** None known.

**Test.** `media_strip::tests::a_gif_cut_inside_its_header_is_refused`.

### HOL-SEC-305: A fragmented video sent its GPS track's samples untouched

**Severity:** Medium (Impact M, Exploitability none needed). **Class:** P. **Fixed in:** 0.14.3 (68355747, 539f05d5). **Affected:** every release with the send-side metadata strip, through 0.14.2.

**Impact.** The sender's GPS trace reached every recipient of a fragmented video with a timed GPS track.

**Description.** In a fragmented MP4 or MOV most samples sit in the fragments that follow the movie header, and some writers list the first fragment's samples in the header's own tables. The strip walked neither in such a file.

**Fix.** The strip zeroes the samples a timed-metadata track's own tables list and every run its fragments place, as ISO/IEC 14496-12 places them, charged to the file's budget. A run whose place or size cannot be known refuses the file.

**Residual.** None known.

**Test.** `media_strip::tests::a_fragmented_movie_loses_its_gps_samples`, `rev3_a_real_frag_keyframe_movie_loses_its_gps_data_track`, `rev3_overlapping_moof_runs_are_refused`, `a_forwarded_fragment_or_sequence_loses_its_location`.

### HOL-SEC-306: Some places a file keeps a location were never visited by the metadata strip

**Severity:** Low (Impact M, Exploitability none needed). **Class:** P. **Fixed in:** 0.14.3 (68355747, 539f05d5). **Affected:** every release with the send-side metadata strip, through 0.14.2.

**Impact.** A location reached recipients from a few camera and dashcam formats.

**Description.** Google's camera motion tracks carry GPS packets, Novatek dashcams write a `gps ` box, and Matroska files can carry attached files such as a photo with its own Exif. All of them went out as they were.

**Fix.** A camera motion track is treated as a timed-metadata track, a `gps ` box becomes padding of the same size, and a Matroska attachment that is not a font becomes a void element of the same length.

**Residual.** Subtitle tracks some dashcams fill with GPS, the GPS blocks a dashcam keeps inside the media data, and Matroska chapter titles are not removed.

**Test.** `media_strip::tests::other_location_carriers_lose_the_location`, `rev3_an_mkv_keeps_its_subtitle_fonts_and_chapters`, `rev3_an_mkv_image_attachment_is_still_voided`, `rev3_a_real_mkv_keeps_its_font_and_chapters_and_loses_its_cover`.

### HOL-SEC-307: A HEIF-branded file never had its movie walked

**Severity:** Low (Impact M, Exploitability L). **Class:** P. **Fixed in:** 0.14.3 (68355747). **Affected:** every release with the send-side metadata strip, through 0.14.2.

**Impact.** A HEIF image sequence's movie user data and timed GPS track reached every recipient.

**Description.** A HEIF image sequence also holds a movie with tracks and user data of its own, and the HEIF strip never walked it.

**Fix.** When such a file holds a movie, the HEIF strip walks it exactly as the video strip does before it strips the items.

**Residual.** None known.

**Test.** `media_strip::tests::a_heif_with_a_movie_loses_the_movies_location`, `a_forwarded_fragment_or_sequence_loses_its_location`.

### HOL-SEC-308: A HEIC motion photo's clip kept its location

**Severity:** Low (Impact M, Exploitability L). **Class:** P. **Fixed in:** 0.14.3 (c8337ce1). **Affected:** every release with the send-side metadata strip, through 0.14.2.

**Impact.** The place and capture time of a motion photo's clip reached every recipient, on phones that record them into the clip.

**Description.** A HEIC motion photo keeps its short clip, a whole MP4 file, in a top-level box the HEIF strip left as it was. JPEG motion photos were already cleaned on every send path.

**Fix.** The HEIF strip walks each clip as a movie of its own, under the file's one budget; a clip that does not parse refuses the file.

**Residual.** None known.

**Test.** `media_strip::tests::a_heic_motion_photo_clip_loses_its_location`, `a_real_heic_motion_photo_strips_its_clip_as_a_video`, `a_motion_clip_that_does_not_parse_is_refused`; harness `fms308_a_motion_photo_sent_on_leaves_without_its_clips_location`.

### HOL-SEC-309: Samsung's `sefd` box kept the capture time and country code

**Severity:** Low (Impact L, Exploitability L). **Class:** P. **Fixed in:** 0.14.3 (5126de3e). **Affected:** every release with the send-side metadata strip, through 0.14.2.

**Impact.** The capture time, the country code of the phone's network and a hash of the photo's original path reached every recipient of a Samsung phone's video or motion photo.

**Description.** Samsung phones close their videos, motion-photo clips and HEIC photos with a box of extended data that the strip never named.

**Fix.** Every such box where Samsung writes it becomes padding of the same length, so every offset stays valid.

**Residual.** None known.

**Test.** `media_strip::tests::a_samsung_sef_box_becomes_padding`, `a_samsung_photo_and_its_clip_lose_their_sef_box`; harness `fms309_a_samsung_video_sent_on_leaves_without_its_sef_box`.

### HOL-SEC-310: A HEIF image sequence's item list was freed and its Exif left behind

**Severity:** Info (Impact L, Exploitability L). **Class:** P. **Fixed in:** 0.15.0 (c55908c1). **Affected:** 0.12.0 through 0.14.4.

**Impact.** The Exif block, GPS included, and the XMP packet of a HEIF image sequence reached every recipient. No camera puts an item list inside a movie or a motion photo's clip, so the file has to be built that way, or be a HEIF sequence sent under a video's name.

**Description.** The video strip, which also walks a HEIF's movie (HOL-SEC-307) and a motion photo's clip (HOL-SEC-308), turns `meta` and `udta` boxes into padding. A HEIF image sequence keeps its Exif and XMP as items. A `meta` box lists them and says where their bytes are, mostly in `mdat`, outside the box. Padding the box removed the list and left the bytes. Beside it, an `mpvd` clip inside a clip or at the top of a file sent as a video was never walked, `meco` boxes were never walked or freed, and only a HEIF's first item list was cleaned.

**Fix.** Before the walk frees a `udta`, `meta` or `meco` box at any level it reaches, it zeroes the Exif and XMP items that box names, wherever their bytes lie, and charges them to the file's one budget. The file is refused when the walk cannot vouch for what it read: an item list it did not read or that does not parse, a second item list or location table, a second top-level `meta` in a HEIF, or an Exif or XMP item no location table places. An `mpvd` box inside a movie becomes padding. After the strip, a HEIF that still holds the start of an Exif block or an XMP packet outside its item list's own entries is refused, and the XMP marks now include the two namespaces every packet declares. Two libheif fuzzing files that were sent with their marks are now refused, and 13 image sequences from the Nokia and libheif sets that were refused are now cleaned.

**Residual.** A video that is not a HEIF and keeps Exif or XMP where no walk reaches still sends it: an `xml ` box, or a `meta` deeper than a track's media box or inside a box the walk does not know. The leftover check runs on HEIF files only, since a chance match in a video's compressed data would refuse a real one.

**Test.** `media_strip::tests::the_items_a_freed_meta_names_lose_their_bytes`, `a_udta_ending_in_quicktimes_terminator_loses_its_items`, `an_item_list_the_walk_cannot_read_refuses_the_file`, `a_second_item_table_refuses_the_file`, `an_xmp_item_named_by_an_early_entry_loses_its_bytes`, `an_item_without_a_location_refuses_the_file`, `xmp_under_any_prefixes_refuses_a_heif_or_a_raw`, `a_clip_inside_a_movie_becomes_padding`, `exif_or_xmp_the_heif_walk_does_not_reach_refuses_the_file`, `many_item_lists_cost_what_the_file_holds`, `a_forwarded_sequence_loses_its_movies_items`; harness `fms310_a_sequence_sent_on_leaves_without_its_movies_items`, `strip_answers_as_0_14_did`.

### HOL-SEC-311: A connection for files or a screen share played sound its far end added

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.15.3. **Affected:** 0.3.1 to 0.15.2.

**Impact.** A friend, or anyone in a shared server, could play sound on a person's speakers with no call running. Deafen, volume and mute did not reach it, and only blocking the person or closing Hollow stopped it. On a screen share it lasted as long as the share. Nothing was read.

**Description.** A screen share and the exchange of files each run on a connection that has no place for a voice. The WebRTC library offers to receive sound and video unless told not to, and nothing told it. A modified app could add sound to such a connection and the engine played it. It was measured in the app on Linux in every direction; the other platforms have the same code.

**Fix.** Our offers ask for no sound, our answers turn off every section the far end adds, and our own description is checked before it is used. A description that would send media on a general connection is dropped. The side that shares receives no picture either. Nothing rests on a volume.

**Residual.** Members on 0.15.2 or older stay open to it until they update.

**Test.** `silent_leg_test` for each connection and direction. On Linux the same modified far end was silent in all 14 cases after the fix.

### HOL-SEC-312: A caller could open the microphone of the person called before they answered

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.15.3. **Affected:** 0.3.1 to 0.15.2.

**Impact.** An accepted friend with a modified app could hear the person called while the call still rang, until it was declined or timed out. Before 0.12.0 anyone who could get a call to the person could. The screen showed an ordinary ringing call.

**Description.** The connection for the voices is agreed on after a call is accepted. The called app checked that a connection offer belonged to the call, never that the call had been accepted. An offer sent right behind the invite opened the microphone and connected. It was confirmed in the unmodified 0.15.2 app on Linux. A regular app cannot do it by accident, because its own node holds the offer back.

**Fix.** A ringing call, in either direction, acts only on the signals a ringing call needs and drops the rest, unknown ones included. The accepted state is checked again after every wait before the microphone opens. The node drops a caller's media signals as well, until our accept has left and again after our end.

**Residual.** Members on 0.15.2 or older stay open to it until they update.

**Test.** `call_accept_gate_test`; harness `a_ringing_call_takes_no_media_signal_before_our_accept_or_after_our_end`. The same modified caller heard nothing from the fixed app, and calls with 0.15.2 still worked.

### HOL-SEC-313: A voice sent under an undeclared sender id ignored deafen, volume and encryption

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.15.3. **Affected:** 0.3.1 to 0.15.2.

**Impact.** A participant of a call, voice room or meeting could keep playing for a listener who had deafened or silenced them, while showing as muted. The listener could only leave. Neither the relay nor a TURN server could use it.

**Description.** Each side names the sender id its voice will carry, and our volume, deafen and SFrame decryptor follow that id. The engine also plays sound that arrives under an id nobody named, at full level. A modified app could name one id and send under another. HOL-SEC-190 reached the same result through the track id.

**Fix.** Every description of a voice connection passes a guard before the engine sees it. A new sound section starts silent and plays only while the far end names one sender id for it and a decryptor of ours sits on it. What the guard cannot read or silence fails the connection.

**Residual.** Members on 0.15.2 or older stay open to it until they update.

**Test.** `remote_audio_guard_test`, `remote_audio_guard_edges_test`, `voice_leg_audio_guard_test`, `voice_opens_test`; the native case `silence` in `run_native_tests.sh data-channels`.

### HOL-SEC-314: Making an access label cosmetic opened its channels, and the app said it opened none

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.15.3. **Affected:** 0.9.4 to 0.15.2. From 0.12.0 the app also said the label opens no channels.

**Impact.** Every member of a server could read a staff channel, older messages included, or post in one, after staff turned its label cosmetic. A member could not cause that change.

**Description.** Staff hand out an access label, and any member can pick a cosmetic one alone. A channel that asks for a label has never asked which kind it is. Staff could only put access labels on a channel, but a label already on one could be edited and turned cosmetic. The editor saved that without a question, and since 0.12.0 it said "It doesn't open any channels" under the choice. From then on every member could pick the label and walk in.

**Fix.** Saving the change names the channels the label opens, says older messages are included, and waits for a yes. It saves nothing when the channels cannot be read, or when other staff deleted the label or changed its kind while the editor was open. The Channels page marks a channel anyone can join by picking a label with "opt-in".

**Residual.** The fix is in the app's screens: staff on an older version or a modified app still make the change with no question. A channel opened before the update stays open, so owners should look for "opt-in" on their Channels page. When two staff act at the same moment, one putting the label on a channel and the other making it cosmetic, both changes apply and nobody is asked.

**Test.** Harness `optin_an_access_label_made_cosmetic_opens_its_channels_to_any_member`; widget `optin_channels_test` ("Access to Cosmetic names its channels and waits for a yes" on desktop and phone, "a flip saves nothing while its channels cannot be read", "a label that became Access under the editor saves nothing yet", "a label deleted under the editor is not written back").

### HOL-SEC-315: The other person could end a call on screen while its microphone stayed open

**Severity:** High (Impact H, Exploitability M). **Class:** C. **Fixed in:** 0.15.3. **Affected:** 0.3.1 to 0.15.2.

**Impact.** The other person in a direct call, with a modified app, could make the call disappear from the screen and go on hearing the microphone. Another direct call, or closing Hollow, ended it.

**Description.** A decline or a "busy" belongs to a call that still rings, but the app also took one in a running call. It removed the call from the screen and left the microphone and the connection open. A test on the released code showed it; it was not run in the app.

**Fix.** Every way a call ends closes its media first. Each build of a call's media is numbered, and what finishes opening for an older one, for example behind a permission prompt, is closed at once.

**Residual.** Members on 0.15.2 or older stay open to it until they update.

**Test.** `call_accept_gate_test` (a call that ends by a reject or a busy closes the microphone), `voice_build_race_test`.

### HOL-SEC-316: A restricted voice room could be sealed with the key of the whole server

**Severity:** Medium (Impact H, Exploitability L). **Class:** C. **Fixed in:** 0.15.3. **Affected:** 0.7.0 to 0.15.2.

**Impact.** The operator of the relay, holding a key every member of the server has, could have opened a screen share from a restricted room that went through the relay's forwarder. Nobody outside could cause the moment. In practice the others in the room heard silence until the app repaired the key, about 19 seconds in a test.

**Description.** To decide which key a voice room needs, the app looked at the channel list of the server on screen. With another server or a direct message open, a restricted room counted as an open one, and the next key change sealed that person's voice, camera and shares with the server's key. Before 0.9.0 it happened with the room's own server open as well. Voices, cameras and direct shares travel straight between the people in the room, so an outsider had nothing to open there.

**Fix.** One place sets a room's key. It asks the node about the room's own server, counts a room it cannot look up as restricted, and never lets an older answer land last. A room restricted or opened while people sit in it changes key with it.

**Residual.** Members on 0.15.2 or older still do it to their own voice and shares until they update.

**Test.** `vc_room_key_test`; in the app a room kept its own key when a third person joined.

### HOL-SEC-317: In split view, editing one server's channel list sent it another server's category names

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.15.3. **Affected:** desktop, 0.3.1 to 0.15.2. Category names crossed from 0.10.1; before that only channel ids did, through the settings of the server on the right.

**Impact.** Members of one server could read another server's category names, their order and the ids of its channels, and their own server lost its categories and channel order. It took a person who manages channels in the first server and is in the second, editing in split view. Nobody else could cause it.

**Description.** The app kept one loaded channel list and one loaded layout, and both belonged to the server on the left. The menus in the right pane edited that layout and signed the result as the right server's own, so every member of the right server received it. Channel names, messages, member lists and keys never crossed.

**Fix.** The right pane has its own list and layout, read for the server it shows. The write refuses unless both belong to the server it writes to, and the person is told.

**Residual.** The app can't bring an overwritten layout back: someone who manages channels makes the categories again and drags the channels into place. What crossed stays in members' databases until the owner's device has written two more checkpoints. Someone on an older version can still write the wrong layout.

**Test.** `split_view_server_test` (renaming, creating and deleting a category on the right, "Create channel here", an unread list or layout, a channel the editor cannot see); `channel_layout_mutation_test` (a write with either half missing or another server's is refused).

### HOL-SEC-318: One member's storage pledge could stop the app of anyone opening a vault file

**Severity:** Medium (Impact M, Exploitability M). **Class:** A. **Fixed in:** 0.15.3. **Affected:** 0.3.1 to 0.15.2.

**Impact.** Any member of a server of six or more, with a modified app, could stop the node of a person who opened a file from the server's vault, until the app was restarted. No data was lost or exposed.

**Description.** On such a server each device works out which members hold a file's shards, and the share of each follows the storage it pledged. A member sets its own pledge and nothing checked the number. The pledges were added up in a width a member could overflow, and the result was used as a divisor.

**Fix.** A pledge counts for at most 1 PiB wherever it is read, and the pledges are added up in a width that cannot wrap. For the pledges the app offers, every file stays where 0.15.2 looks for it.

**Residual.** Members on 0.15.2 or older stay open to it until they update. In a server that holds a pledge over 1 PiB, older and newer apps can disagree about where a file's shards are.

**Test.** `a_huge_pledge_breaks_no_placement`, `a_members_pledge_breaks_no_download`, `huge_pledges_add_up_without_wrapping`, `honest_pledges_place_as_0_15_2_does`, `vault_gates_stay_wired`.

### HOL-SEC-319: A shard's own header decided how much memory a rebuild reserved

**Severity:** Medium (Impact M, Exploitability M). **Class:** A. **Fixed in:** 0.15.3. **Affected:** 0.3.1 to 0.15.2.

**Impact.** A member who posted a crafted file could stop the app of anyone who downloaded it from the vault. No data was lost or exposed.

**Description.** Each shard of a vault file starts with a header that names the size of the whole file, and a rebuild reserved that much memory before it looked at anything else. The gates in front judge a shard's real length and hash, but the file's creator writes both the shard and the hash.

**Fix.** A rebuild takes the size only when the shards that arrived are as long as a file of that size makes them, and makes room only for the bytes it holds. Such a file fails its own download and nothing else.

**Residual.** Members on 0.15.2 or older stay open to it until they update.

**Test.** `shards_claiming_an_absurd_size_fail_only_their_download`, `a_shard_claiming_more_than_can_exist_breaks_no_decode`, `a_shard_claiming_more_than_there_is_memory_breaks_no_decode`, `a_shard_claiming_another_size_than_its_own_is_refused`, `a_raw_decode_makes_room_only_for_its_shards`.

### HOL-SEC-320: A meeting guest could keep the other participants from connecting to each other

**Severity:** Low (Impact L, Exploitability M). **Class:** A. **Fixed in:** 0.15.3. **Affected:** 0.12.0 to 0.15.2.

**Impact.** A guest admitted to a meeting, with a modified app, could keep new connections between the others from forming and lost ones from being repaired. Voices already connected went on.

**Description.** Each participant answered a join with its own place, to the whole meeting, and each answer counts toward the limit on voice signals its sender has at everyone else. Someone who joined over and over made every participant spend that limit on answers, so their offers to each other were dropped. The deliberate use was read from the code and not demonstrated.

**Fix.** The answer to a join goes to the joining device alone and is not answered again.

**Residual.** A participant on 0.15.2 or older still answers to the whole meeting, which spends its own limit only.

**Test.** Harness `seatlag_two_in_a_meeting_lose_no_offer_to_their_joins`, `seatlag_three_in_a_meeting_lose_no_offer_to_their_joins`.

### HOL-SEC-321: A member could fill another member's disk with copies made for sending

**Severity:** Medium (Impact M, Exploitability M). **Class:** A. **Fixed in:** 0.15.3. **Affected:** 0.3.1 to 0.15.2.

**Impact.** A member who may read a person's files, or the other side of a DM, could fill that person's disk with a modified app. From 0.7.0 the storage limit then removed the person's own older files. Messages stayed and nothing was disclosed.

**Description.** A device asked for a file, or for a piece of a vault file, over a direct connection writes an encrypted copy and keeps it until the send is over. Nothing limited how many could stand. Someone who asked for everything and took nothing from the connection kept every copy there, and the copies counted toward the storage limit, which removes the oldest files first. From 0.7.0 the copies went at the next start.

**Fix.** One person, over all their devices and both ways of sending, has at most 64 files and 408 MB on their way from a device, and at most 16 pieces of vault files and 272 MB. All copies for direct connections stay under 1,088 MB. A request past a limit waits and is checked again when its turn comes. The copies no longer count toward the storage limit, and a send that never ends gives its copy back.

**Residual.** Members on 0.15.2 or older stay open to it until they update.

**Test.** Harness `fac_stalled_data_channels_never_fill_the_holders_disk`, `fac_many_stalled_members_share_one_bound_and_shut_nobody_out`, `vk_a_stalled_data_channel_never_fills_the_authors_disk`, `vk_held_shards_leave_under_one_share_over_both_lanes`; unit `evict_dir_passes_transfer_temps_by`.

### HOL-SEC-322: The first viewer of a screen share could leave later viewers with a black picture

**Severity:** Low (Impact L, Exploitability L). **Class:** A. **Fixed in:** 0.15.3. **Affected:** 0.10.0 to 0.15.2.

**Impact.** Viewers of a share in a voice room who get it through the relay's forwarder could look at black for the whole share. Nothing was exposed, and the picture could not be changed.

**Description.** To save the person sharing one upload, the app asked its first viewer to pass the share on to the forwarder and stopped sending there itself once that viewer said it was ready. Nothing checked that a picture came. Without an attacker, a first viewer who could not reach the forwarder left the third viewer waiting about half a minute.

**Fix.** The person sharing supplies every forwarder that has viewers and keeps doing so. No app offers to pass a share on to a forwarder, asks another one to, or does it when asked.

**Residual.** A share from someone on 0.15.2 or older still works the old way.

**Test.** `vc_share_supply_test`; harness `thirdv_an_older_viewers_feed_report_reaches_no_app`.

### HOL-SEC-323: A screen share could reach the relay's forwarder without its own encryption

**Severity:** Medium (Impact H, Exploitability L). **Class:** C. **Fixed in:** 0.15.3. **Affected:** 0.10.0 to 0.15.2.

**Impact.** Whoever runs the forwarder a share goes through, for the relay's forwarder the relay's operator, could see the shared screen until the room's next key change. It took a new connection to the forwarder while the old one was still closing.

**Description.** A share through a forwarder is encrypted twice, and the outer layer ends at the forwarder. The app kept one inner seal per forwarder under one name. A connection that replaced one still closing found the name taken and went out with no seal. A test on the 0.15.2 code showed it. Nobody has seen it on a real network, and how often it happened is not known.

**Fix.** Each connection to a forwarder has a seal of its own. One that cannot be sealed is never offered, takes an answer only after its sealed offer has left, and keeps its seal until it is closed.

**Residual.** A person on 0.15.2 or older can still send a share this way until they update.

**Test.** `share_leg_close_race_test` ("a new ingest stays sealed when the old one closes late", "an ingest that fails to close keeps its seal", "an answer that arrives before our offer left is ignored").

### HOL-SEC-324: A second connection of a screen share could stay open after Stop sharing

**Severity:** Medium (Impact H, Exploitability L). **Class:** C. **Fixed in:** 0.15.3. **Affected:** 0.9.0 to 0.15.2.

**Impact.** Someone who had been allowed to watch a share, with a modified app and a race won, could have gone on seeing the screen on Windows and Linux after the share ended, in a direct call or a voice room.

**Description.** When a viewer asked for a share again while the old connection was still closing, two requests close together could each build a new one. The app remembered only the last, so nothing ever closed the other. Tests on the 0.15.2 code, with stand-ins for the network connections, showed it open after Stop sharing. That the picture goes on with it on Windows and Linux, and stops on Android, iPhone and Mac, is known from reading the code. Direct calls had it from 0.9.4.

**Fix.** The place for a viewer's connection is checked again after the old one has closed, so two requests leave one connection, and none is built while Stop sharing runs.

**Residual.** A person who shares from 0.15.2 or older stays open to it until they update.

**Test.** `share_sound_call_test`, group "nothing captures after Stop sharing"; `share_leg_close_race_test` "two size changes at once leave no ingest behind".

### HOL-SEC-325: On a phone, picked and exported files stayed behind as plain copies

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.15.3. **Affected:** Android 0.4.2 to 0.15.2; iPhone 0.8.0 to 0.15.2.

**Impact.** Photos and documents picked on a phone stayed on it unencrypted, and so did exports saved from an iPhone. Someone with the unlocked phone could read them, on iPhone also from a device backup or after a wipe.

**Description.** The file picker makes a plain copy of every pick and never deletes it. On Android it lay in the app's cache. On iPhone a library picture lay in Documents and a file from the Files app in the temporary folder. Saving an export on iPhone wrote it to Documents first and left it there: a message archive, the debug logs, a server template, a sticker pack, or a backup, which is itself encrypted. Hollow has encrypted its own files on disk since 0.12.0 and keeps them out of device backups, but these copies had neither protection. Destroy and the duress code emptied Android's cache and the iPhone's temporary folder, not Documents. A remote destroy order carried out in the background left every copy.

**Fix.** A copy goes as soon as its use is over, and every launch and every wipe empties the folders. A phone export lies in a private folder only while the Save sheet is open. A ringtone and an imported archive, which are needed again, are encrypted into Hollow's own folder.

**Residual.** Older copies stay until 0.15.3 has moved the kept ringtone and archives, normally on its first launch. After a remote destroy order that the iPhone's notification extension carries out, a copy stays until Hollow is next opened. A copy already in a device backup stays in that backup.

**Test.** `picked_copies_test`, `kept_picks_test`, `stored_picks_test`, `save_dialogs_lock_test`, `picked_copy_cleanup_test`; `x1_a_wipe_takes_the_android_pickers_copies`, `x1_r5_a_kept_pick_lands_sealed_in_the_data_root`.

### HOL-SEC-326: On a phone, an export could open its save sheet over the app lock

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.15.3. **Affected:** phones, 0.12.0 to 0.15.2.

**Impact.** Someone holding the locked phone could see an export's name and save that one file. It needs the owner to start an export and leave while it is prepared.

**Description.** HOL-SEC-297 gave the lock check to files saved from a chat, not to exports, and said so. On a phone a backup, the debug logs, a message archive, a file of server pieces, a server template or a sticker pack opened the Save sheet without asking whether the app was locked. A backup or an archive can take long enough that the lock is up when the owner comes back, and the sheet then opened above it. A backup is still encrypted with its passphrase, an archive is not.

**Fix.** A phone asks whether the app is locked before it writes anything and before a sheet opens, once the app is back on screen. On iPhone a sheet the lock catches open is closed.

**Residual.** None known.

**Test.** `save_dialogs_lock_test` ("an export under the lock writes and opens nothing" on each platform, "saveExportFromPhone under the lock writes nothing"), with a mutation of each check.

### HOL-SEC-327: The archive viewer left an imported archive's files in plain in the temporary folder

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.15.3. **Affected:** Windows, macOS and Linux 0.3.1 to 0.15.2; iPhone 0.8.0 to 0.15.2.

**Impact.** The pictures and files of an imported message archive stayed readable after Hollow closed, for anyone with the disk or the person's account. With the Linux tarball other accounts on the same computer could read them too.

**Description.** Opening an archive unpacked every file in it into a new folder in the system's temporary folder, and Hollow never deleted it. Showing the Imported list did the same, because the check of an archive ran the same code. The Linux tarball used the `/tmp` all accounts share, with the usual default permissions. The Flatpak has its own `/tmp`. On Android we expect nothing landed, which was not tried on a device. From 0.12.0 Destroy and the duress code deleted these folders.

**Fix.** The viewer encrypts each file into a folder inside Hollow's data folder, with a key per file, and deletes both when it closes. The next start and every wipe delete what a closed app left. Checking an archive unpacks nothing.

**Residual.** Folders an older version left go when 0.15.3 first starts its node.

**Test.** `x1_r4_an_archive_view_seals_its_files_in_the_data_root_temp`, `x1_r4_verifying_an_archive_unpacks_nothing`, `x1_r4_the_old_os_temp_unpacks_are_swept`; `stored_picks_test` (group "archive viewer copies").

### HOL-SEC-328: A member's vault manifest, sent first, could block another member's file

**Severity:** Low (Impact L, Exploitability M). **Class:** A. **Fixed in:** 0.15.3. **Affected:** 0.12.0 to 0.15.2.

**Impact.** A member of a server of six or more, with a modified app, could keep a file from members who were away when it was posted, and could make their devices delete stored copies of it. Nothing was exposed.

**Description.** A manifest names a vault file's content, its key and its post. Since HOL-SEC-024 a device never let a second creator's manifest replace the first one for the same content, so whoever was heard first won. Every member who reads the channel knows a file's content id and key, so a member could send a manifest of their own before the real one arrived, and the real one was refused. HOL-SEC-117 named this as a residual and AR-20 accepted it. The reviews then found that the wrong hashes in such a manifest also made a download from the attacker's post delete the real copies.

**Fix.** A second creator's manifest is kept as a candidate for that creator's own post, and replaces the first only after a download has rebuilt the file the post was signed for. No manifest deletes a stored copy on its word alone. A wrong copy is replaced only once a rebuild has proven the content.

**Residual.** A member can still be first with a post of their own for the same content, which costs one failed download. Members on 0.15.2 or older stay open to it until they update.

**Test.** `rr2_a_live_manifest_for_another_files_content_never_keeps_the_real_one_out`, `a_squatting_manifest_and_its_card_give_way_to_the_proven_card`, `a_squatters_pins_never_delete_held_copies`; harness `r4_planted_copies_give_way_to_the_answers_a_rebuild_proves`.

### HOL-SEC-329: On Windows and Linux a connected peer could crash the app through the WebRTC library

**Severity:** Medium (Impact H, Exploitability L). **Class:** A. **Fixed in:** 0.15.3. **Affected:** Windows and Linux, 0.3.1 to 0.15.2.

**Impact.** A peer with a WebRTC connection to the user could corrupt the app's memory, which at least crashes the app. It needs a narrow moment, and no exploit was tried. Nobody has seen it in the running app.

**Description.** HOL-SEC-296 fixed races in our plugin. These sit one layer down, in the C++ code between the plugin and WebRTC, which comes from an open source project. When a peer added or removed tracks, WebRTC's thread rebuilt a stream's track lists while the plugin copied them with no lock. When a peer opened a data channel just as the app opened one, both threads replaced the same reference, and the old channel could be released twice. The lock around a data channel's observer locked nothing, though we found no way to reach freed memory through it. A test program that runs this code outside the app crashed on the first two, on Windows and Linux.

**Fix.** All three change only under a lock, which is never held over a call into WebRTC, and what a change replaces is released after it. Opening a data channel returns the channel that was made. The libraries shipped for Windows and Linux were rebuilt.

**Residual.** People on 0.15.2 or older stay open to it until they update.

**Test.** `race_probe` (`stream`, `dc-inflight`, `dc-stress`, `pc-dc`, `pc-streams`, `pc-closed`) on Windows and Linux, under ThreadSanitizer on Linux. The old code crashes or fails, the fixed code passes.

### HOL-SEC-330: Opening an imported archive could decode a video from someone else before a tap

**Severity:** Low (Impact H, Exploitability L). **Class:** C. **Fixed in:** 0.15.3. **Affected:** Windows and Linux 0.12.0 to 0.15.2; macOS and iPhone 0.14.1 to 0.15.2.

**Impact.** Whoever made an archive could get a video in it to a decoder on the reader's device without a tap. That does harm only if the decoder has a memory bug, and we know of none that could have been used this way. The person has to import the archive and open it first.

**Description.** Since HOL-SEC-149 a received video waits for a tap, while the app cuts a preview picture from one's own video as soon as it shows. The viewer for imported archives took the sender from the archive, which can name the reader as the sender of any video. The app then handed that video to ffmpeg on Windows and Linux, and from 0.14.1 to the system's decoder on Mac and iPhone. Before 0.12.0 this was part of HOL-SEC-149.

**Fix.** A video in an imported archive counts as received, whoever the archive names. It is decoded, or read whole for a decoder, only after a tap.

**Residual.** People on 0.15.2 or older stay open to it until they update.

**Test.** `archive_video_card_test` (`an_archived_video_claimed_as_mine_waits_for_a_tap`), with a mutation of the rule.

### HOL-SEC-331: A 1:1 call kept sending the camera when its SFrame layer could not be set up

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.16.0 (23e49c77). **Affected:** 0.14.0 to 0.15.3.

**Impact.** The camera in a call between two people went out with one of its two layers of encryption. The other layer still ended at the person called, so nobody new could watch. No peer and no relay could cause it.

**Description.** Since 0.14.0 a 1:1 call seals the camera twice, with SFrame inside and DTLS-SRTP outside. When the app could not build the SFrame part, it wrote a line to the log and sent the camera anyway, and the screen showed it as on. The same could happen after an ICE restart, when the camera was switched during that repair, and in the moment between adding a camera and sealing it. A voice room had one such gap, when an old connection to somebody closed late and took the seal off the new one. From reading the code, the other app most likely dropped such a picture.

**Fix.** A camera is sealed or it is off. One function per service puts it on a connection and seals it first, and the app holds back its offers until that is done. Without a key no camera is sent. An ICE restart leaves the camera's SFrame part alone.

**Residual.** Someone on 0.15.3 or older keeps the old behaviour for the camera they send.

**Test.** `camera_mode_call_test` (groups "a camera that cannot be sealed is off, never out in clear", "after an ICE restart", "a camera that is on its way to its cryptor"), `camera_mode_room_test` ("a leg that closes slowly takes no seal off the next one"), `sframe_camera_gossip_test`.

### HOL-SEC-332: The microphone kept sending when its SFrame layer could not be set up

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.16.0 (23e49c77). **Affected:** 1:1 calls 0.3.1 to 0.15.3; voice rooms and meetings 0.9.0 to 0.15.3.

**Impact.** A voice could go out with one of its two layers of encryption, and nothing on the screen said so. The other layer still ended at the person called or the member of the room, so nobody new could listen. No peer and no relay is known to be able to cause it.

**Description.** This is HOL-SEC-331 for the microphone. A failed SFrame part was only logged, when a connection was set up, after a microphone switch, when a closed section was sent again and in a call after an ICE restart. That restart also took a working SFrame part off the running microphone and built a new one, and the voice went out without it in between. In a voice room the microphone was sent before the room's key had arrived. SFrame did not work in room voices before 0.9.0 (issue #27), so those are outside this finding.

**Fix.** A microphone carries sound only under SFrame. Its SFrame part is made before there is a key, and WebRTC drops every frame until the key is there. If the part cannot be built, the microphone comes off that connection, the app tries again, and then shows the person as muted.

**Residual.** Someone on 0.15.3 or older keeps the old behaviour for the voice they send. In a room without a key they no longer hear a newer version.

**Test.** `mic_seal_call_test`, `mic_seal_room_test`, `mic_seal_provider_test` ("given up on, we read as muted on both ends"), `sframe_camera_gossip_test` ("every microphone sender goes through the one door that seals it").

### HOL-SEC-333: A mute during a microphone switch did not reach every microphone

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.16.0 (23e49c77). **Affected:** 0.8.0 to 0.15.3.

**Impact.** People already in the call or the room could hear somebody whose screen said muted. Nobody else could, and nobody could cause it from outside.

**Description.** Picking another microphone replaces the audio track, and for a short time the app holds two. A mute, or letting go of push-to-talk, switched off only the one that counted as current. In a 1:1 call the new microphone stayed on after the swap, until the next mute or unmute. In a voice room the old one stayed on for every member the switch had not reached yet.

**Fix.** In a call the mute is applied again when the new microphone takes over. In a room a mute also covers the microphone that is being replaced and one that WebRTC refuses to remove.

**Residual.** Someone on 0.15.3 or older keeps the old behaviour for their own microphone.

**Test.** `mic_seal_call_test` ("a mute that lands during a switch holds for the new one"), `mic_seal_room_test` ("a mute during a microphone switch holds on the legs it has not come to yet").

### HOL-SEC-334: In a 1:1 call the camera could stay on after a press on Camera that had to wait

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.16.0 (bd0d236d). **Affected:** 1:1 calls, 0.8.0 to 0.15.3.

**Impact.** The other person in a 1:1 call could see somebody who had pressed "off". It took two quick presses, or one while the call was ending, in which case the camera only stayed on without sending.

**Description.** Turning a camera off takes a few steps, and the button says "on" until they are done. A second press in that time waited, found the camera off and turned it on. The app did not tell the other side again. A press on "on" while a call was closing opened the camera after the app had collected everything it was going to stop, so the camera and its light stayed on until the next call. Voice rooms and meetings decide what a press means when it is made and had neither problem.

**Fix.** A press carries what it asks for, "on" or "off". The app tells the other person about every real change. Once a call starts to close, Camera does nothing.

**Residual.** Someone on 0.15.3 or older keeps the old behaviour for their own camera. Pressing twice while the camera is still turning on leaves it on, and the button says so.

**Test.** `camera_mode_provider_test` (groups "their last press counts, whatever holds the camera meanwhile" and "pressed while the call is ending").

### HOL-SEC-335: After a restart, a removed device could keep the key to a server's room

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.16.0 (b01dcc7f). **Affected:** 0.14.0 to 0.15.3. Earlier releases moved no lock when a device was removed (HOL-SEC-188).

**Impact.** Whoever held a removed device could still see who was in the server's room and when, and answer people who were joining. No message could be read. It needs a modified app, and every staff app that heard of the removal had to stop in a wait of seconds to minutes.

**Description.** When a member removes a device, a staff app gives the server's join lock a new key once the device is out of the server's encryption group. A phone in the background can make that wait longer, and a second removal by the same person waits up to 10 minutes. The app kept what it still had to do in memory only, so an app closed in that time forgot it, and nobody was told. The removed device kept the key until the lock moved for another reason, such as a kick or a member leaving.

**Fix.** The moves an app still owes are stored and read back at its start, together with devices a recovery left out and removed devices still in the group. Where a member ever lost a device and the lock is older than the release, a staff app moves it once.

**Residual.** A server is safe again once one of its staff runs the new version. A server whose saved state cannot be read at a start loses the move owed for it.

**Test.** Harness `e16ld_a_due_lock_move_survives_a_restart`, `e16ld_a_lock_move_nobody_noted_is_found_by_the_leaf`, `e16ld_a_move_the_gap_holds_back_survives_a_restart`, `e16ld_an_older_door_moves_once_where_a_member_lost_a_device`; unit `lock_keeper::tests::a_due_lock_move_survives_a_restart`, with a mutation of each rule.

### HOL-SEC-336: Two devices that removed each other could keep a server's join lock moving without end

**Severity:** Low (Impact M, Exploitability L). **Class:** A. **Fixed in:** 0.16.0 (b01dcc7f). **Affected:** 0.14.0 to 0.15.3.

**Impact.** The other staff apps sent a change to every member again and again. Once the relay's list for the lock was full, a kick or a ban no longer moved it, so that person kept seeing who was in the server's room. Messages stayed safe. It takes a moderator or above with two devices, or a device stolen from one.

**Description.** A move of the join lock counted as done once no device marked as removed held the new key. Two devices of one person can remove each other, and both are then marked, while the rule that hands out the key still counts one of them. For an owner, admin or moderator the move was therefore never done and was repeated as soon as the relay had taken the last one. The relay keeps at most 256 moves, and the step in which the owner's app shortens the list came after the one that never finished.

**Fix.** The app asks the rule that hands out the key which devices count. Whatever else keeps a move open gets one move in 10 minutes from the second one on, and the owner's app shortens a full list first. That also frees a server that is already stuck.

**Residual.** A staff app on 0.15.3 or older repeats the move while it runs. Only the owner can shorten the list, so 256 ordinary moves while the owner is away still stop the lock until the owner returns.

**Test.** Unit `lock_keeper::tests::a_mutual_removal_moves_the_lock_once`, `a_due_nothing_settles_never_takes_every_turn_of_the_lock`, `the_owner_shortens_a_full_chain_before_it_moves_the_lock`; harness `e16ld_a_mutual_removal_lets_the_lock_rest`, with a mutation of each rule.

### HOL-SEC-337: Posts dropped in a rush of messages were not always asked for again

**Severity:** Low (Impact L, Exploitability L). **Class:** A. **Fixed in:** 0.16.0 (40cdfbe0, 85124786, bac2dd1e). **Affected:** 0.12.1 to 0.15.3. Earlier releases have the same limit and never asked again.

**Impact.** After more than about 50 posts in one go, some could stay missing on other members' devices, with nothing to show it. A member could make that last longer by coming and going, but could not cause the loss. Nothing was exposed or forged.

**Description.** A device drops what one sender sends past a fixed rate and asks for it again a few seconds later. For channels that request went onto a list with one entry per server. An entry already worked off stayed for 30 seconds, and a request that landed on it was never sent. Any member coming online made such an entry.

**Fix.** Posts past the rate wait on the receiving device and appear in order. What does not fit in that wait is asked for again from the sender, then from another member, each request only for the posts that were lost and spread over time in a large server.

**Residual.** People on 0.15.3 or older keep losing posts this way. The list of lost posts is kept in memory, so after a restart the ordinary catch-up has to bring them.

**Test.** Harness `bulk_burst_all_comes_live_and_nobody_asks_for_it`, `bulk_drop_of_a_second_member_is_asked_for_again`, `bulk_drop_just_after_another_member_came_online_is_asked_for_again`, `bulk_drops_of_two_members_at_once_are_asked_for_again`, `bulk_drop_of_a_sender_that_left_comes_from_another_member`.

### HOL-SEC-338: A restore by recovery phrase could leave a second lost device undecided

**Severity:** Medium (Impact M, Exploitability none needed). **Class:** A. **Fixed in:** 0.16.0 (5a52339e). **Affected:** 0.14.3 to 0.15.3. Earlier releases leave the device out too, but nothing waits for it.

**Impact.** After an owner restored with the recovery phrase, a server could stay in its recovery state for good. The owner wrote no more checkpoints for it, and their new device stayed outside its encryption group. Nothing was exposed.

**Description.** After a loss the owner's app writes a checkpoint that names the lost devices and decides which of their changes count. We call it a settling. On a freshly restored device the names came from the changes the app had stored, and not from those it had refused at first and kept in memory. A second lost device that had only changed a role or handed out the join lock was left out. Members kept waiting for it, and so did the owner's own device.

**Fix.** The names come from every change the app holds. Where an older version left a device out, one of the owner's devices writes a further settling that names it, at most three times per server and recovery.

**Residual.** The repair needs the owner on 0.16.0 and one member online. A device the owner had already removed is named only after a week, and only if the owner's checkpoint decides everything it did.

**Test.** `a_restore_drops_a_device_known_only_by_an_op_held_unstored`; harness `pr_f5_the_settling_drops_a_lost_device_known_only_by_an_op_held_unstored`, `pr_f5_made_up_devices_never_push_a_lost_device_out_of_the_settling`, `pr_f5_a_server_stuck_by_a_shipped_restore_heals_when_the_owners_app_starts`, with a mutation of each rule.

### HOL-SEC-339: Settling a second lost device reopened the first

**Severity:** Medium (Impact M, Exploitability none needed). **Class:** A. **Fixed in:** 0.16.0 (5a52339e). **Affected:** 0.14.3 to 0.15.3.

**Impact.** An owner who lost two devices at different times got the same result as in HOL-SEC-338. Members went back to the recovery state for the first device, and the owner's devices wrote no more checkpoints.

**Description.** Every app read only the newest settling. The second one named the second device alone, so the first counted as undecided again, and nobody was going to decide it a second time. A device that was let back in and lost again could not be told from one lost once.

**Fix.** Apps follow the settlings back along the line of checkpoints. A settling decides one loss, so a device lost again is open until that loss is settled.

**Residual.** A member on 0.15.3 or older reads the newest settling alone until they update.

**Test.** `a_later_settling_keeps_the_earlier_ones_devices_decided`, `a_settling_on_an_older_point_leaves_the_earlier_ones_device_open`, `a_device_lost_again_owes_its_settling`, `a_device_lost_again_after_a_later_settling_opens_a_hold`.

### HOL-SEC-340: With an owner's master key, made-up devices could keep a server waiting without end

**Severity:** Medium (Impact M, Exploitability M). **Class:** A. **Fixed in:** 0.16.0 (5a52339e). **Affected:** 0.14.3 to 0.15.3.

**Impact.** Whoever had stolen a usable device of an owner could keep the owner's servers without new checkpoints, keep the owner's new devices out of their encryption groups, and put members into the recovery state. Removing the device did not end it. No message could be read this way.

**Description.** A stolen device keeps the owner's master key, and that key can sign changes in the name of any number of made-up devices. Such a change never takes effect. The owner's app still waited for a settling of every device that had signed one, so a single change was enough, and the thief could send the next one after each settling. A member's app that folded its saved changes again at a start treated them as if they had taken effect, and opened the recovery state for a device that never existed.

**Fix.** The owner's app waits only for a device the owner can really have lost. A restart counts only what had taken effect before the app stopped.

**Residual.** While a recovery is not settled, a made-up device cannot be told from a lost one, so the number of settlings is limited. On a server without a checkpoint by a 0.14 or later app, the first one can still put a member into the recovery state for such a device.

**Test.** `one_op_of_a_made_up_device_never_stops_the_owners_checkpoints`, `a_made_up_device_owes_nothing_and_a_lost_one_does`, `a_restart_opens_no_hold_for_a_device_that_never_folded`, `a_restart_opens_no_hold_for_the_writer_of_a_mark`.

### HOL-SEC-341: Pieces of vault files could still leave for a server the relay refuses

**Severity:** Low (Impact L, Exploitability M). **Class:** C. **Fixed in:** 0.16.0 (691643b3). **Affected:** 0.14.0 to 0.15.3.

**Impact.** A relay could go on carrying encrypted file pieces of a server its operator had refused. The pieces went to members of that server, and the relay could not read them.

**Description.** Since 0.14.0 a member's app sends nothing for a server the relay refuses. It checks that where a message is encrypted for the relay, by the server the message names. A piece of a vault file is a plain stream and names none. When two members also shared a direct chat or another server, the stream could leave through that room. An upload did this with an ordinary app. A piece a member was holding left only when a modified app asked for it.

**Fix.** Pieces are judged where the server is still known, at the upload, when somebody asks for one, and again before the relay carries the rest of a broken stream. The same gate now turns away a member the holder has blocked.

**Residual.** A member on 0.15.3 or older still sends pieces this way. A stream already running when the refusal arrives runs to its end.

**Test.** Harness `sr0_an_upload_to_a_refused_server_sends_no_piece`, `sr0_a_send_whose_channel_died_is_judged_again`; unit `sr0_no_held_piece_for_a_blocked_member_or_a_refused_server`.

### HOL-SEC-342: A month after an owner retired a device, their servers got no more checkpoints

**Severity:** Medium (Impact M, Exploitability none needed). **Class:** A. **Fixed in:** 0.16.0 (5a52339e). **Affected:** 0.14.3 to 0.15.3.

**Impact.** An owner who had replaced a phone could stop writing checkpoints a month later. A device linked after that stayed outside the server's encryption group, and a member back from a long absence could stay in the recovery state. Nothing was exposed.

**Description.** Removing a device as retired leaves a record in each server that says what the device did there still counts. The record leaves the log after about two checkpoints, and the owner's own copy goes 30 days later, while older changes of the device stay. If the phone had founded the server, its founding entry stays for good. The app then saw changes of a device that no longer counts and nothing that decided about them, took it for a lost device and waited for a settling nobody owed.

**Fix.** The owner's app remembers which devices it retired or settled, and its checkpoints say so. That word names every device it rests on and ends when one of them no longer counts.

**Residual.** Where nothing remembers the device, the owner's app writes a further settling within about a week of the update, which can end open invite links once. If the device that retired another is retired itself, the first can be open again until such a settling is written.

**Test.** Harness `retire_a_month_ago_stops_neither_checkpoints_nor_a_new_devices_leaf`; unit `an_owner_who_retired_the_founding_phone_still_checkpoints_a_month_later`, `a_retire_without_a_post_window_owes_no_settling_a_month_later`, `a_member_back_after_the_retire_aged_out_holds_nothing`.

### HOL-SEC-343: After a power cut, a device could encrypt two messages with the same key

**Severity:** Low (Impact L, Exploitability L). **Class:** C. **Fixed in:** 0.16.0 (87a8d33e). **Affected:** Windows, macOS, Linux and Android, 0.3.1 to 0.15.3. On iPhone at most the newest save was lost.

**Impact.** Whoever kept both encrypted messages, the relay for example, could tell how far their beginnings are the same. No key and no other text came out. It needs a power cut or a system crash right after a message was sent. The messages of the last minutes were lost as well.

**Description.** Since 0.12.1 a direct message leaves only after the app has saved which key it used (AR-30). The database ran in a mode in which a finished save may still sit in the operating system's memory. A killed app lost nothing, a power cut took everything since the database last wrote its log back. The app then started from an older note and used the next keys a second time. Server messages carry a random part, so there only delivery suffered.

**Fix.** A save counts as done once the system reports it is on the disk, on macOS past the drive's own cache for the encryption state. Everything that belongs to a message is one save, and a received file is on the disk before it counts as complete.

**Residual.** On iPhone the report may come from the drive's cache, so a cut at that very moment can take the newest save. A message somebody sent us is shown a few milliseconds before it is on the disk, and the next catch-up brings back one that a cut takes there.

**Test.** `power_cut::tests::a_commit_is_on_disk_before_it_returns`, `nothing_commits_without_a_sync`, `crypto::store` `a_save_told_stored_is_on_disk`, harness `e16pw_nothing_leaves_before_the_disk_has_answered`, `e16pw_a_dm_is_on_disk_before_it_is_read`, `e16pw_a_post_is_on_disk_before_it_is_read`, with a mutation of each rule.

### HOL-SEC-344: One message with an overlong device id could stop the app of everyone who received it

**Severity:** High (Impact M to H, Exploitability H). **Class:** A. **Fixed in:** 0.16.0 (e351830f). **Affected:** 0.12.0 to 0.15.3; through channel posts since 0.14.0.

**Impact.** Any member who may post could, with a modified app, stop the app of every member who was online. It sent and received nothing for minutes, or until it was restarted if the id was long enough, and the next post could do it again. Nothing was read, changed or forged.

**Description.** A device id is a public key in base58, and decoding it takes time that grows with the square of its length. The app decoded an id before it looked at the length. In an optimised build on a Mac mini 200,000 characters took about 10 seconds, so a million take several minutes, and the app handles nothing else meanwhile. Since 0.14.0 every channel post names the device that wrote it, so one post reached everybody. The relay keeps posts of up to 256 KB for members who are away, and one of that size cost each of them 10 to 20 seconds when they came back. Since 0.12.0 a report that a friend's identity was destroyed was open to the same trick from anyone with whom the app had an encrypted session. We measured the decoder and did not try it against a running app of a released version.

**Fix.** The one function that decodes these ids refuses anything that is not 40 to 64 base58 characters before it decodes.

**Residual.** Whoever stays on 0.15.3 or older stays open to it.

**Test.** `an_overlong_peer_id_is_refused_without_decoding_it` (about 90 seconds on the old code), `every_minted_id_fits_the_shape_the_decoder_asks_for`.

### HOL-SEC-345: A stolen device could settle its own loss

**Severity:** Low (Impact M, Exploitability L). **Class:** C. **Fixed in:** 0.16.0 (5a52339e). **Affected:** 0.14.3 to 0.15.3.

**Impact.** A member who was away could lose the server on a thief's word, and the owner's own devices could leave out honest work the stolen device had done before. It lasted until the owner's real settling arrived. It needs a usable device stolen from the owner, a modified app and the right moment.

**Description.** A settling decides which changes of a lost device count. The app checked whether the newest one named the device and not who had signed it. A stolen device that was not removed yet could write one that named itself. Once another device of the owner had put its next checkpoint on top, members and the owner's devices took the loss as decided.

**Fix.** A settling counts only if a device that still counts signed it and it does not name that device.

**Residual.** A member on 0.15.3 or older keeps the old behaviour until they update.

**Test.** `a_device_that_settles_itself_settles_nothing`, `a_settling_that_names_its_signer_decides_nobody`, `a_recovery_is_settled_only_by_a_device_that_counts`.

### HOL-SEC-346: After a second loss, an invite link the lost device knew kept admitting people

**Severity:** Medium (Impact M, Exploitability M). **Class:** C. **Fixed in:** 0.16.0 (5a52339e). **Affected:** 0.14.4 to 0.15.3. 0.14.3 has the wider flaw, HOL-SEC-235.

**Impact.** Whoever held a second lost device of the owner could hand out the server's invite link, and members let those people in while the owner had not decided yet. They stayed members, visible in the list, until somebody kicked them.

**Description.** Since HOL-SEC-235 a member's app admits nobody on a key from before the owner's loss. When a second device was lost while the first loss was open, the app kept the first moment, so a key set in between counted as fresh although the second device knew it. The same happened when a device was let back in and lost again during one recovery, and when the member's clock had been set back.

**Fix.** The moment moves with every device of the owner that is lost, and never back.

**Residual.** Members on 0.15.3 or older keep admitting on such a key until they update.

**Test.** `a_hold_that_grows_by_a_device_makes_the_key_it_knew_wait`, `a_device_lost_again_inside_one_hold_moves_the_cut`, `a_clock_set_back_never_moves_the_cut_back`; harness `a_further_settling_waits_for_the_remover_of_another_lost_device`.

### HOL-SEC-347: A stolen device removed as retired could go on posting and acting as its owner

**Severity:** Medium (Impact H, Exploitability L). **Class:** C. **Fixed in:** 0.16.0 (5a52339e). **Affected:** 0.14.0 to 0.15.3. The part about the join key: 0.15.0 to 0.15.3.

**Impact.** If an owner removed a stolen device as "I'm retiring this device", its posts could still be accepted, up to a date the thief had chosen. A server change it had signed earlier and held back still counted with the owner's rights. Removing it as "It was lost or stolen" had no such effect.

**Description.** A checkpoint of the owner says until when posts of a retired device count and which of its late changes do. These entries name a signer but are not signed. A stolen device that still counted could write a checkpoint with entries about itself, and the next honest checkpoint copied them. It could also bring a line of checkpoints it had held back. From 0.15.0 a member it had let in could still be handed the join key while the owner's loss was being decided. It needs a modified app that prepares this before the removal.

**Fix.** What a checkpoint says about the device that wrote it counts nowhere and is not carried on.

**Residual.** An entry that another device of the owner copied before the update still counts, because nothing in it shows where it came from. A stolen device can still vouch for a checkpoint of a second device of the owner until it is removed.

**Test.** `an_ordinary_removal_ends_what_the_phone_wrote_for_itself`, `a_stolen_phones_checkpoint_makes_none_it_held_back_eligible`, `an_honest_checkpoint_drops_what_a_device_says_of_itself`.

### HOL-SEC-348: On Windows a call that ended at the first ring could crash the app

**Severity:** Medium (Impact H, Exploitability L). **Class:** A. **Fixed in:** 0.16.0 (bdb61dda). **Affected:** 0.3.1 to 0.15.3 on Windows; before 0.9.4 only with a ringtone of one's own.

**Impact.** A friend who called and hung up at the right moment could make the app work in freed memory, which at least closes it. They could repeat it until they were blocked. Accepting a call at once could do the same by accident.

**Description.** The plugin that plays sounds on Windows loads each one on a thread of its own and gave that thread a plain pointer to the player. When the call was answered or ended while the ringtone still loaded, the app freed the player under the thread. It happened once in our regression gate. A stress test crashed the plugin of 0.15.3 within four seconds. We did not try it against a released app from another computer.

**Fix.** The thread shares the player, a lock guards the address both sides write, and removing a player ends the media engine's callbacks first.

**Residual.** Whoever stays on 0.15.3 or older on Windows stays open to it.

**Test.** `integration_test/windows_audio_dispose_test.dart` on Windows (the old plugin crashes in it); `test/windows_audio_plugin_guard_test.dart`.

### HOL-SEC-349: On Windows, playing a broken sound file somebody sent closed the app

**Severity:** Low (Impact M, Exploitability M). **Class:** A. **Fixed in:** 0.16.0 (bdb61dda). **Affected:** 0.12.0 to 0.15.3 on Windows.

**Impact.** Pressing play on a file that only looked like a sound closed the app. Anyone who could send the person a file could send one. Nothing that was saved was lost.

**Description.** When Windows refuses to open a sound file, the app hands the player its bytes as a second try. The plugin did not check whether Windows could make a sound from them, and used the missing result.

**Fix.** The plugin checks both steps and reports an error.

**Residual.** Whoever stays on 0.15.3 or older on Windows stays open to it.

**Test.** `integration_test/windows_audio_dispose_test.dart` on Windows (the old plugin crashes in it); `test/windows_audio_plugin_guard_test.dart`.

## 6. Accepted risks and open items

### 6.1 Accepted risks

What Hollow knowingly does not defend against, with the reason and a review date, is kept
in `audit/accepted_risks.md`. Its rows at the 0.16.0 release follow, then the entries closed since they were first
accepted. Since 0.14.4, AR-41 is resolved, and the relay no longer leaves AR-38's window open to a removed device
(HOL-SEC-210). 0.15.1 narrowed AR-22 with a new Android release key. 0.16.0 widened AR-05 and AR-42 by the
profile background, and AR-04 names what whoever runs a friend's storage box can see. The other
rows are as at 0.14.

#### AR-01

**Risk.** The relay has no per-message rate limits, although ASVS 17.3.1 wants signalling to survive floods and RFC 9420 16.8 says KeyPackage requests SHOULD be rate-limited.

**Decision.** Revisited in 0.14 (2026-11-12, track t14-relay): still no per-message limit; the circuit breaker enforces by default and the connection limits are operator settings. Revisited in 0.13 (2026-10-23, phase G2): a circuit breaker counting work in shadow mode and a send budget bounding the relay's held bytes. Was accepted (2026-09-26)

**Reason.** Message and binary rate limits were tried and broke the core: a reconnect burst (sync requests, channel probes, profiles, signalling) exceeds any limit, and dropped frames wedge CRDT sync. The protections that stay: per-address connection limits the operator sets (`SELF_HOSTING.md` "Connection limits"; by default 512 open and 120 new a minute after a first burst of 512 per IPv4 address, 128 open and 30 a minute after a burst of 128 per IPv6 /64, at most 256 logins in progress per IPv4 /24 or IPv6 /48 and 10,000 on the whole relay, and a budget of connected sockets set from memory; every limit refusal closes 1008, and a value out of range counts as the nearer end), guest mode with its own limits and room cap, CAKE per-host fair share on the relay's uplink: since 0.14 the setup wizard puts it on every relay it sets up (`hollow-cake.service`, on by default, sized under the line's measured or reported speed; an operator may turn it off, which check-host reports as their choice), the official relay runs the same repo unit at 950 Mbit/s on ens16, and check-host fails a relay host without it, coturn locked to the relay's own peers, the 64 MB payload ceiling and hard backpressure. G2 (0.13): every frame is charged in work units (frames, the writes they cause, signature checks, door proofs, audience size) against session buckets sized above a member of ten 1,536-device servers, and a frame the bucket cannot pay for closes the socket with code 1013 and a reconnect hint (`breaker.h`). A session's frame is never dropped: it stays uncounted and is resent on resume. A fetch or guest socket, which has no session, loses that frame and pauses 30 s. It shipped in shadow mode in 0.13: the relay counted what it would trip and closed nothing, `auth_ok` names the credit, and `enforced` is set only on an enforcing relay, so clients pace themselves the same way (`relay_pace.rs`) without waiting on a shadow relay. Since 0.14 it enforces by default: the official relay's shadow counters over 11 days, the G1 scale run and a probe of 300 fresh sessions behind one address showed no trip; `BREAKER_MODE=shadow` is the operator's way back, and the setup menu names the mode. The fresh-start floor follows the operator's connection rate and burst. The device ladder steps only when a session overspends the whole honest budget within 10 minutes (cap plus 10 minutes of refill, 1.4M units); any other trip is a pause. Separately, the relay's held bytes are bounded (`send_budget.h`): at most 64 MB per socket and a global budget of a quarter of RAM by default, never below 512 MiB or a third of a smaller box's RAM, which an operator may change but not push below that floor, charged per address share; under pressure the least progressed reader of the heaviest share is closed first. That is memory safety, not a volume quota. The breaker's numbers are compiled in; an operator cannot lower them.

**Next review.** When an honest client is reported tripping the breaker, or when the per-share scheduler (A10) is built. Done in 0.14: the breaker enforces (track t14-relay). The plan-level tests for junk lock proofs and non-member leaves (relay mutations C6 and C9) and the guest refusals ahead of the send budget landed in 0.14 (track w2-d, `security_write_gates` §52), and a guest's JSON `msg` broadcasts now share its binary broadcasts' ten a minute.

#### AR-03

**Risk.** Inside a group call, any participant can forge media frames that appear to come from another participant (RFC 9605 7.2, shared SFrame keys).

**Decision.** Accepted (2026-09-26)

**Reason.** As far as we know, no mainstream E2EE call system (Signal, WhatsApp, Meet, Zoom) signs individual frames; all share symmetric frame keys among participants. The forger must be an admitted participant running a modified client. Per-frame signatures cost CPU on every phone. Outsiders cannot forge: the GCM tag stops them, and nonce uniqueness in shared-key mode was checked and found safe (lead L-01, phase E+F media review).

**Next review.** If a mainstream system ships per-frame sender authentication.

#### AR-04

**Risk.** Traffic analysis, relay availability, post-quantum, trust on first use, a compromised unlocked running device.

**Decision.** Accepted

**Reason.** Listed in WP 23.2 and claims.md "What we do not promise". That list also says what the person who runs a friend's storage box can see since 0.16: the IP address of a device that downloads, roughly how large the file is and when.

**Next review.** At each whitepaper revision.

#### AR-05

**Risk.** Any peer in a room we share can ask us for an asset by its hash (server emotes, stickers, GIFs, banners, profile backgrounds, avatar frames and animations, personal emotes), learn whether we hold it and receive its bytes (candidate H20). A profile background is fetched only when its card opens, so for one, holding it says that we opened that person's card at some time (R-ID-21).

**Decision.** Accepted (2026-09-27)

**Reason.** Assets are content-addressed: knowing a hash almost always means the asker has already seen the asset, since server emotes live in the server's state and profile media hashes ride the profile updates people already receive. Since 0.12 (design A) the requests and answers (`EmoteRequest`, `EmoteAssets`) ride inside Olm on the carried lane, so the relay sees neither.

**Next review.** If assets ever need access control beyond a shared room.

#### AR-06

**Risk.** Every `FileRequest` re-encrypts and re-streams the whole file, so a peer entitled to a file can make us upload it repeatedly (candidate H21).

**Decision.** Accepted (2026-09-27)

**Reason.** Honest clients ask only when they need the bytes (a download, a decrypt-fail retry). Only an entitled requester is served: our own devices, the DM counterpart, a member who can read the channel, or anyone for a file in a public channel. The per-sender frame budget (20 frames a second per device) limits how often one device asks, not the work each ask costs: every ask re-reads and re-encrypts the whole file. Since 0.14 the relay fallback no longer queues all its chunks at once, for files, vault shards and recovery-pool shards alike: a stream sends at the socket's pace from a fixed 4 MiB budget per device, and an ask for a file or shard whose relay stream to the same device still runs starts nothing. A device back on a fresh session ends its streams at once, and one that left every room we share (lost, or only hidden and still receiving) keeps its stream until it asks again, when the ask replaces it, so a retry is always served. A device runs at most 16 relay streams per asking identity and 64 in all, with at most 272 MiB staged on disk (one stream alone may hold more). When full, the asker holding the most gives way, public-channel guests before members; our own sends and devices stand outside these caps. A dedup window that outlasts the stream would break the retry. Re-checked with G2 (2026-10-23): the requester pays for its request frame and the serving device pays for the re-stream; bytes are not counted, and volume fairness on the official relay is left to CAKE on its NIC.

**Next review.** The post-0.13 file-traffic measurement (direct, TURN and relay fallback for a large file in a large server).

#### AR-08

**Risk.** Report counts per target on the relay can be inflated with throwaway accounts (one report per reporter, target and category until the relay box reboots, when dedup starts over and the counts stay) (candidate I12, report half).

**Decision.** Accepted (2026-09-27); the full-table half fixed in 0.14 (2026-10-31, track b14-bounds)

**Reason.** Nothing acts on the counts automatically; only the operator reads them. Any future automatic enforcement must not rest on raw counts. The full-table half is fixed in 0.14: the fingerprint table used to hold at most 500,000 reports and take no more once full, so a flood could stop later reports from counting until the box rebooted. Now each report is charged to the reporter's address share and the table is bounded by bytes (128 MiB). Once it is full, the share holding the most gives up its least recently used report and that report's count, so a flood from one address block pushes out only its own reports and every new report still counts. Every report weighs the same, so string length never decides which goes. Counts carried from a file whose fingerprints the key cannot read stand outside the budget and never give way to a flood. Shares ride the restart snapshot, never the disk.

**Next review.** Before any automatic enforcement reads the counts.

#### AR-10

**Risk.** A joiner of a server founded before 0.12 trusts the member that answers (trust on first use) when its invite carries no owner pin, or while the owner has not run 0.12 to sign the checkpoint (design E residual R1). Until that checkpoint, such a server's ops also apply in arrival order over a log capped at 1000, so a member or an Olm peer can hand on a genuine old op from outside that window, or hold one back, and change the order its replicas saw (phase B re-check row 0.5; added 2026-10-02, decision D2). A joiner pinned to such a server's owner takes the answering member's members, channels and settings (never its roles, bans or mutes, HOL-SEC-093) until a member serves the owner's checkpoint, so a hostile member that answers first can withhold the checkpoint for as long as no honest member answers (re-check crdt A-06).

**Decision.** Accepted (2026-09-27, extended 2026-10-02)

**Reason.** Those servers have no founding op anyone can prove: their history predates op signing and was capped at 1000. Every 0.12 server has a self-certifying id, every 0.12 invite to an older server pins its owner, and the owner's first 0.12 start signs the checkpoint. What stays is an old link, or an owner who never updates.

**Next review.** When 0.11 invite links have aged out.

#### AR-11

**Risk.** A demoted admin can still backdate ops to before its demotion, and every member admits them at that time (design E residual R2). Since 0.13 such a backdated role grant also buys MLS precedence while the owner is away (`node/standing.rs` ranks by role tier first). A backdated admission buys no position: an admittee never ranks before its admitter's current span, and one whose admitters all left ranks last within its role tier. Until 0.14 the same held for a kicked or banned member; since 0.14 a kick or ban voids only the target's backdated power-granting ops, so its other backdated acts still fold.

**Decision.** Reopened 2026-11-04 and narrowed in 0.14 for kicks and bans (decision "void granted powers only", track t14-cover): a kick or ban names, by 16-byte content hash, every power-granting op of its target it had seen in the span it closes (admissions, role changes, permission and channel grants, labels given to others, join lock moves, lifted bans; at most 1,024, the rest marked by clock) and the base that decides the rest; every member voids a target op of those kinds dated inside that span and named nowhere. Still accepted: (1) demotions (2026-09-27); (2) a kicked or banned member's backdated acts that grant nothing (kicks, bans, mutes and demotions of others, channel and label removals, renames) still fold inside the span the removal closes; (3) a leave carries no list, so a member that left, was admitted again and is then kicked can backdate grants into its older span, which its own leave closed (review 2026-11-04, MED-3); (4) once a checkpoint decided the removal (its op gone, only the span end recorded), every grant of the target dated in that span that arrives later is void, honest or not and from whatever version the removal came, so a 0.13 kick voids nothing only while its op is retained (the silent re-ask seats a voided admittee again); (5) a rebuild drops a voiding removal that is refused at its own point and folds again, at most four passes: a removal dropped in one pass that folds in a later one voids nothing, and a longer chain keeps the fourth pass.

**Reason.** A demotion closes no span, so nothing marks where the demoted admin's authority ended; without a total order handed out by an authority, no decentralized design tells a backdated op from one authored offline before the demotion (Matrix state resolution has the same gap). Such ops lose every register a later honest write touched, and the admin could do the same things while it held the role. The same holds for (2): every such act is one the member could make while it was a member, and later honest writes win. (3) needs a leave and a re-admission before the kick; giving a leave a list would make every leave a signed audit of grants for one narrow case (no new design rounds for narrow cases, 2026-11-04). (4) and (5) only ever void more or less of the target's own grants, never anyone else's acts. A kick or ban from before 0.14 carries no list and voids nothing while its op is retained.

**Next review.** Reviewed 2026-10-01 with ID-1 and 2026-10-23 with the 0.13 standing rule. 2026-11-04: kicks and bans closed (tests `rev3_cover_a_kicked_member_backdates_an_admission`, `a_ban_after_a_leave_voids_an_admission_backdated_into_that_span`, `a_member_kicked_and_admitted_again_cannot_backdate_into_its_old_span`); 2026-11-05: a refused removal voids nothing (`review4_a_kicked_admins_refused_removal_voids_honest_grants`, `review4_a_demoted_admins_refused_removal_voids_honest_grants`, `a_refused_removal_leaves_the_tail_and_a_rebuild_equal`, `a_removal_parked_by_a_late_kick_of_its_author_voids_nothing`). Next for demotions: if ops ever gain a verifiable author time.

#### AR-13

**Risk.** A file sent before 0.12 has a random 32-character id that commits to nothing, so a holder answering a re-pull, or a member holding a channel file's key, can still hand over other bytes for it (HOL-SEC-060 residual).

**Decision.** Accepted (2026-09-28)

**Reason.** Only history is exposed: a 0.11 client cannot deliver anything to 0.12 at all, since 0.12 refuses unsealed frames. Its author signed only the id, and no one but the author can add a commitment afterwards. Every 0.12 file is committed, the length tells the two kinds apart so a new file cannot be passed off as old, and an old-style id a member mints on 0.12 only ever carries that member's own content. The old delivery gates (owner or asked holder, readable channel, bytes never replaced once on disk) still hold.

**Next review.** When pre-0.12 history has aged out of retention.

#### AR-14

**Risk.** The app pins the first media forwarder each relay names and refuses another until the relay has not reported the pinned one online for 7 days, so on the very first contact a relay that is already hostile can name a forwarder of its choosing (A-D4 residual).

**Decision.** Accepted (2026-09-29)

**Reason.** The forwarder only ever carries SFrame ciphertext; what it learns is viewers' addresses and who watches whose share. Whoever runs the relay already runs its forwarder and sees every address, so a relay hostile from the start gains nothing by naming another one, and the pin slows a relay that turns hostile later: it must stop reporting the pinned forwarder for 7 days before the app takes another, and the app uses no forwarder from it meanwhile. A forwarder id built into the app would make every forwarder change an app update.

**Next review.** If forwarders are ever run by someone other than the relay operator.

#### AR-15

**Risk.** Design ID-1's residuals: a legacy identity (from before 0.12, none of whose devices kept the phrase 0.11 stored, phrase not yet signing a recovery there) still lets the master key admit a device; someone meeting the identity for the first time after a master-key holder published a forged recovery key pins the forged one; whoever learns the phrase is the identity (the newest recovery wins). ID-1R (2026-10-02, HOL-SEC-078) closed the inbox half and left: after the relay box reboots, or after the relay drops an identity's roster record under its fair-share byte budget, the first roster shown for that identity sets its recovery key at that relay, so a master-key holder who shows a forged one first holds that inbox there until that record is lost again; a member that floods its own base pushes out devices deeper than itself until the phrase is typed (HOL-SEC-079); a thief's own vouchees made before its removal stay until removed too (HOL-SEC-080). Meetings (session 33 follow-up, checked in code 2026-10-04): a meeting host who holds no roster for a participant judges that participant's devices by the master-signed certificate alone (`mls_authority::refused` refuses only where a held roster leaves the device out), so a device the participant removed stays seated in a running meeting, can knock on a new one and be admitted, and a master-key holder can mint a device and appear as the identity in any such meeting whose link and `key=` it has. Server joins (0.14, track t14-rostercheck, `security_write_gates` section 70): closed on a relay that answers `roster_check`: a joiner's KeyPackage reaches, and its Welcome comes from, only a device the relay's fold of that identity's rosters counts, merged under our own key. Still open there: a hostile relay that withholds a removal or every answer (the joiner waits and never admits wrongly); a relay that lost the record (a restart without the snapshot, an eviction) and was shown the stale roster first; a removal made by a device that has not been online since; a deliverer the room hides from us, whose staged roster lands alone after 5 s; a placement stands 60 s, so a removal shown inside that window counts at the next ask; a relay without the check (the 0.13 rule); the join-answer path; first contact outside server rooms (friend requests, meetings); and a device holding a pending friend request from someone can read that person's roster through the relay in their DM room.

**Decision.** Accepted (2026-10-01, ID-1R part 2026-10-02, meetings 2026-10-04); narrowed in 0.14 for server joins (2026-11-12, track t14-rostercheck, 5103eeed)

**Reason.** The legacy window closes at the first 0.12 start of any device that kept the phrase 0.11 stored: before it connects, that device signs the identity's first recovery with it (one fixed statement every device of the identity signs alike, so devices that upgrade at different times meet in one base), and its contacts, its other devices and the relay pin the real key when they next hear from it (session 35, decision C). The window stays open only for an identity none of whose devices kept that copy, or whose only such device is missing from its own 0.11 device list, until the phrase signs a recovery there (the phrase check alone signs nothing). A restored backup that nobody refused becomes a member at every contact after seven quiet days on that contact's own clock, even while every owner device is away (phase E+F C-IDENTITY-14); `no_wait` turns that path off. A forged key only fools contacts who never met the identity before; everyone who did keeps the real one and the owner's devices see the conflict. Meetings are the same first-contact case: a host who never met the identity has nothing to tell its devices apart by, every knock is admitted by hand unless the host turned the waiting room off (it is on by default), the link and its key are needed, and participants who hold the roster (friends, co-members) refuse that device's chat and voice inside the meeting (HOL-SEC-123). The fix, if meeting impersonation ever matters: the host asks the relay for the participant's current roster fold (ID-1R) before admitting, at the cost of a new relay query and showing a stranger the participant's device list. A phrase is a bearer secret by design, the same as every recovery phrase. Nothing in an identity's id commits to its recovery key, so a relay that lost its memory cannot tell a forged key from the real one; reboots are rare and planned, a service restart keeps the registry, and pushing a record out under the budget takes many address blocks (the phase G class, as AR-16). A member's flood can only do what it could do by removing devices, and a new base gives it no standing.

**Next review.** When 0.11 identities have aged out, and if identity ids ever change.

#### AR-16

**Risk.** Design D1's residuals (HOL-SEC-091): whoever joins through an open invite is a member and sees the room; someone who already knows a device id can address it in a server's room and learn from a reply that it is there (in a server with a public channel, where members answer strangers); a removed member keeps seeing the room for up to the 60 s grace after the lock moves; a lock record evicted under the fair-share budget leaves its room open until a member puts the chain back; legacy (32-hex) servers and meetings stay open as before.

**Decision.** Accepted (2026-10-02)

**Reason.** Scope Vitalii agreed for D1: it stops scrapers that hold only a server id. The grace is what lets the op carrying the new door reach the members at all. A known device id is already a link across rooms. Eviction needs an attacker holding many address blocks (phase G). Legacy servers have no lock the relay can key by room, as in AR-10.

**Next review.** Phase G (G2, 0.13) kept it as it is; next when 0.11 servers have aged out.

#### AR-18

**Risk.** Design D5's residuals (HOL-SEC-096): a destroy order from an identity that has no recovery yet (none of its devices kept the 0.11 phrase and the phrase never signed a recovery on 0.12) has no key the relay can check, so it stays an opaque deposit under the HOL-SEC-029 eviction rules; proven slots are bounded list-wide by address share, so an attacker minting free identities from many address blocks can still evict one; the relay now reads a parked order and learns that an identity ordered some of its devices wiped.

**Decision.** Accepted (2026-10-03)

**Reason.** The legacy window is AR-15's. It closes at the first 0.12 start of a device that kept the 0.11 phrase, and otherwise only once the phrase signs a recovery in Settings; the phrase check the app offers signs nothing. Eviction takes many address blocks (a block counts as a fresh share each hour), and the genuine order sits alone in its own share, so it goes only once no other share holds more than it does (the phase G class, as AR-16). The relay already knows every device of each identity whose roster it holds and which device ids a deposit targets; reading the order adds only that it is genuine.

**Next review.** Phase G (G2, 0.13) kept it as it is; next when 0.11 identities have aged out.

#### AR-19

**Risk.** Decision D7's accepted residuals (phase B re-check). The Olm part (transport A-T18) is closed in session 33: each sending device's frames are read through a saved mark, the newest seal time we decrypted from it, written after its session by the node and the push fetch, and a decrypt failure on a frame sealed at or before that mark is dropped with no retire and no KeyRequest. What remains of it: a sender whose clock steps back (since 0.12.1 relay auth no longer bounds clocks; the app warns a device whose clock is more than a minute off the relay's) waits for a real re-key until its seals pass the mark, and a frame sealed before one we read that we never read ourselves (a gap past the 40 kept message keys, or a crossed session's frame in flight) is dropped without the re-key's DM resync and returns with the next catch-up. The rest: slow mode judges a post dated older than its window by the post's own signed time, so a member can backdate a burst past slow mode (channel A-CH01, decision 2b); a removed device's own removals still count until the phrase settles it, so a thief and the owner can remove each other and the owner must type the phrase within the 3-day grace (identity A-02); a reboot of the relay box (not a service restart), or the loss of an identity's roster record under the relay's fair-share budget, makes that relay forget the identity's removals, so a removed device can own its inbox there again until another device of the identity connects and shows its roster (the 0.11 device-list marks of HOL-SEC-031 and their switch were deleted in 0.13); the path closes for good when `ACCEPT_DEVICE_LIST_INBOX_PROOF` is switched off after 0.12 (relay A-02c).

**Decision.** Accepted (2026-10-02)

**Reason.** The Olm remainder needs an honest sender's clock to step back, or a frame already lost to its gap; either way the DM catch-up brings the message back. Backdating moves only the poster's own posts, which still pass every membership and posting gate, and slow mode is courtesy, not authority. Mutual removal is the ID-1 design: the phrase is the last word, the 3-day grace exists for it, and the owner's devices show the removal at once. Reboots are rare and planned, every device shows its roster on each connect, and pushing a record out under the budget takes many address blocks (phase G).

**Next review.** If slow mode ever becomes a moderation guarantee, and when 0.11 identities have aged out.

#### AR-21

**Risk.** The update manifest carries no expiry and the app keeps no newest-seen floor, so whoever controls the update host can keep serving an old, validly signed manifest and hide a newer release (a TUF freeze), and a failed background update check stays quiet; the desktop updater trusts the signed manifest's SHA-256 alone and never checks the OS code signature of what it downloaded (phase E+F distribution C-DIST-04, C-DIST-05).

**Decision.** Accepted (2026-10-04)

**Reason.** We run the update host ourselves, over HTTPS. The Ed25519 key that signs the manifest never reaches the update host or the repo; it lives only on the release workstation and one backup machine, so a compromised host can only withhold an update, never install anything, and a downgrade is refused. A held-back release still shows on GitHub, the website and the news feed. A real expiry needs a regular re-signing with the offline key. Someone who installs a modified fork trusts whoever made it.

**Next review.** If the update host is ever run by someone else. The 0.13 close-out left it as it is (status and news feeds are signed with an issued stamp since 0.12.2; the manifest still has no expiry).

#### AR-22

**Risk.** Up to 0.15.0 every Android release was signed with a debug-named certificate (b18fce37) under the Android default password, so possession of that one file was the whole signing key (phase E+F distribution C-DIST-03). Since 0.15.1 releases are signed APK v3 only by a password-protected release key with a signed rotation lineage from that certificate (old signer: installed data and permission capabilities only). The old file keeps power only over Android 7 to 8.1 installs, which get no further updates, and on Android 9 to 12 an app it signs can be granted Hollow's receiver-guard signature permission.

**Decision.** Narrowed (2026-12-11)

**Reason.** Every supported install (Android 9+) accepts only the release key after its first rotated update; rollback is off. The old key file is off the build machine and kept only in two backups (an offline disk and the second workstation); the release key and lineage have the same two backups, and its password is kept apart from every copy. Release APKs are checked against the committed pins by `scripts/android_signing.ps1` and signed only in Vitalii's own terminal.

**Next review.** Before a Play Store listing, or at the next key rotation.

#### AR-23

**Risk.** Ko-fi signs nothing, so the shop's webhook knows an order is genuine only by the artist's Ko-fi verification token inside the POST body (`shop/src/lib/server/kofi.js` `ingestKofiEvent`); whoever holds that artist's token can post orders with fresh message ids and receive codes for that artist's items, up to the per-order ceilings (phase E+F files C-FILES-05).

**Decision.** Accepted (2026-10-04)

**Reason.** The token lives in the artist's own Ko-fi settings, and the shop keeps only its HMAC, compared in constant time, per artist; a missing token refuses. A leaked token reaches only that artist's own listings, and a code still cannot carry a credential to anyone else: redemption blind-signs and every client checks it against the pinned root (C-32). Keeping the token private is the artist's part, the same as their Ko-fi password; an artist who thinks it leaked pastes a new one and mints a new webhook path from the artist settings, and the old ones stop at once. A daily mint cap was dropped on 2026-10-08: it would refuse an artist's genuine orders on exactly the day a piece sells well.

**Next review.** If Ko-fi ever signs its webhooks.

#### AR-24

**Risk.** The App Lock secret is protected by Argon2id alone, with no hardware-enforced attempt limit, so someone holding a copy of the data folder can guess a numeric PIN offline; since 0.12 a new PIN has at least six digits (about a million guesses), and an older shorter PIN keeps working until its owner changes it (phase E+F local C-LOCAL-04, lead L-07, claim C-36).

**Decision.** Narrowed in 0.12.2 (2026-10-18, track B5): on a phone with secure hardware (an Android keystore in StrongBox or the trusted environment, an iPhone's Secure Enclave) the App Lock wrap needs a key that never leaves that hardware, so a copy of the data folder cannot test a single guess, the duress slot included. Guesses on the phone are paced by the app: four misses are free, then each try waits 30 seconds, rising to an hour, counted per profile and kept across restarts. A try is counted before the PIN is checked, so two prompts at once each pay for theirs. Waits run on the phone's boot clock, so setting the clock forward never ends one, and a restart of the phone starts the wait over. Residuals: there is still no hardware attempt counter, because neither Android nor iOS offers an app one for its own PIN, so someone running their own code on the unlocked phone can guess as fast as the hardware key answers, and can reset the count as well. In the default setup, where Hollow starts on its own, and whenever biometric unlock is on, the PIN itself is kept in the OS secure storage (the Android Keystore, the iOS keychain; Credential Manager or the keychain on a computer) so the app can read it at launch or after a fingerprint. Code running as the app can read it there too; a byte copy of the data folder still cannot. Desktops and phones without secure hardware keep the Argon2id wrap alone. A duress code set before 0.12.2 keeps its Argon2id-only wrap until it is set again, and Settings suggests that once. Was accepted (2026-10-04)

**Reason.** A passphrase is always allowed and also closes the on-phone residual, and asking for the PIN before Hollow starts (with biometric unlock off) keeps it out of the OS storage. Taking a copy of the data folder already needs the device or its backups (Android opts out of backups, iOS data is excluded since 0.12). Hollow never wipes after a number of misses: Vitalii decided (2026-10-18) that pacing is enough.

**Next review.** A hardware-held key for the desktop app lock (TPM, Keychain), later.

#### AR-25

**Risk.** Server MLS groups have no post-compromise recovery for a member that never commits: no leaf updates itself and add-only commits carry no path, so a one-time copy of a member's MLS state keeps reading that server's traffic until that member's leaf is replaced (a repair, a rejoin or a removal commit it makes) (phase E+F mls C-MLS-07; RFC 9420 section 16.6, RFC 9750 sections 7 and 8.2.2).

**Decision.** Partly fixed in 0.13 (2026-10-22, wave g13 s3): members refresh their own leaves on turns the committer hands out; the rest accepted. Was accepted (2026-10-04)

**Reason.** Each leaf now refreshes itself with a path-only commit when the group's committer hands it a turn, and the committer broadcasts that commit itself, so one device per group commits and a refresh never races the authority's own commit (`node/mls_turns.rs`, wiki `security_write_gates` §48). A group takes at most 48 self-updates a day up to 512 leaves and fewer above that, since every member processes every commit; a leaf is due at most once a day, so a member is refreshed about daily in groups up to 48 leaves, about every 11 days at 512 leaves and about every 96 days at 1,536. A device that is backgrounded or offline takes no turn, and a device older than 0.13 cannot act on one, so a copy of such a member's state keeps reading until its leaf is replaced another way. That remainder stays accepted: taking the copy needs the member's unlocked database or malware on its device, which reads the same traffic live anyway. WHITEPAPER 5.4 says exactly this.

**Next review.** With the next scale wave (cadence for groups above 512 leaves), and when 0.12.x devices have aged out.

#### AR-27

**Risk.** Any member of a server can make its MLS group move to a new epoch whenever it likes (a commit that only updates its own leaf is accepted), so a hostile member can make every member re-key, and every voice call rotate its SFrame key, over and over (phase E+F mls C-MLS-01 variant b). In a meeting without a waiting room the same holds for a seated guest that knocks again: since 0.12 the host replaces its leaf in a new commit each time (that is what lets a guest who left come back), and a link holder could already force an epoch per fresh device id.

**Decision.** Fixed in 0.13 (2026-10-22, wave g13 s3) for all-0.13 groups; mixed groups and meetings accepted. Was accepted until 0.12.x (2026-10-04)

**Reason.** Every receiver now judges each commit against an epoch-rate rule before any rule that depends on its own view (`mls_rate::rate_refusal`, wiki `security_write_gates` §48): each leaf carries a tally of its master's recent counted commits, a commit that counts against a master must carry exactly the tally the receiver derives, and a master gets at most 3 counted commits in 12 epochs. A KeyPackage cannot plant history for another master, repairs a committer makes for others are charged to their target (an honest committer also paces them to 3 per master per 10 minutes, then a doubling backoff), and a master its own history shows at the cap is never chosen to answer, repair or commit. Still open: the rule applies only where every other master's leaves carry a tally, so a master's commits are not judged while another master keeps a 0.12.x leaf in the group; the server's anchored owner and meetings are exempt (a meeting without a waiting room seats knocks in one commit per batch, at most 6 such commits a minute, and a seated guest that knocks again is re-seated at once the first time, then after a backoff doubling from 30 seconds to 10 minutes); a carried list written while the rule was off can cap repairs of a master it names once the group reaches those epochs (never that master's fitness). It costs only work and a brief media hiccup; no one reads or forges anything, and the member is visible and can be kicked.

**Next review.** The legacy rebind went in 0.14. Next: the "0.13-only" MLS default (option B), which makes every group judged.

#### AR-31

**Risk.** Blocking someone does not recall copies of messages we sent them that the relay had already parked; they are delivered when that person next connects (phase E+F olm, C-OLM-02 follow-up).

**Decision.** Accepted (2026-10-04)

**Reason.** They are messages we sent before the block, on purpose; the relay holds them for at most the retention the recipient's app asked for (3 days by default, 7 at most, 24 hours with its offline inbox off) and the blocked person reads nothing we send afterwards. Recalling them would need a new signed withdraw frame at the relay.

**Next review.** If a recall frame is ever added for another reason.

#### AR-33

**Risk.** Notifications outside the app's own lock. A phone's lock screen shows a message preview whenever Hollow is not under App Lock, as the OS settings allow; when a UnifiedPush distributor fails, the app falls back to Google's push without asking, so someone who chose UnifiedPush to keep Google out is back on FCM (AR-26's metadata); the desktop tray's mute, deafen and leave act on a running call while App Lock is up (phase E+F local C-LOCAL-18, C-LOCAL-22; relay_push C-RP-14).

**Decision.** Partly fixed in 0.12.1 (2026-10-08): the Firebase fallback is an opt-out setting and the chosen distributor is kept and retried; lock-screen previews and the tray stay accepted

**Reason.** The phone's lock-screen previews are the person's OS setting, and App Lock hides them (HOL-SEC-155). The tray acts only on a call already running and reveals no content. The Firebase fallback was the part worth fixing, and 0.12.1 made it an opt-out setting.

**Next review.** If an OS gives apps a per-app preview control, or if the tray ever acts on more than a running call.

#### AR-35

**Risk.** Protocol hygiene the pass recorded. Fixed in 0.13 (g13w3-ar35): the live-frame replay guard outlives a restart (`live_frame_nonces`, each row kept until its frame turns stale; 32,768 rows for our own, friends' and co-members' devices plus 32,768 shared by everyone else, at most 1,024 per known identity or per stranger device, a full pool evicting from its heaviest sender and never refusing; until the stored rows load, live frames stamped before the start are refused); a share manifest must add up (`ShareManifest::well_formed`: chunk count tied to size, at most 2^20 chunks); archives open in format 2 (the signature over a `hollow-archive1` domain tag) as well as format 1; releases carry SLSA L1 provenance (`scripts/release_provenance.py`, unsigned). Fixed in 0.14: archives are written in format 2, a 1:1 call's camera carries SFrame, a forwarded voice counts only once its SFrame cryptor is bound (gossip forwarding ships off), and the legacy MLS rebind is gone (an unbound leaf never commits). Still open: a first sight the store's queue was too far behind to take (1,024 waiting notes for a stranger, 4,096 for a known sender) is guarded only in RAM, so that frame can be replayed once after a restart inside its 5-minute window; a live frame acted on just before the app is killed, before its note committed, can be replayed once after the restart (the note is fire-and-forget on this hot path); a stranger flood can cost other strangers their stored rows, and a flood of co-member identities (strangers who joined a server we are in) can cost friends and our own devices theirs; when the stored rows cannot be read, honest frames stamped before the start are refused for up to 5 minutes (a one-shot call invite shows as missed); the RAM guard bounds nonces per sender, not the number of senders (pruned every 30 s); the media forwarder's replay guard stays in RAM (phase E+F olm C-OLM-05, -07; media C-MEDIA-08; files C-FILES-06; mls I-5; distribution C-DIST-07).

**Decision.** Partly fixed in 0.13 (2026-10-23, wave g13w3) and in 0.14; the rest accepted (2026-10-04)

**Reason.** None of these opens a read or a forgery: the replayed frames are ones the sender sent and heal, the archive hash is computed by the verifier itself, the manifest bound holds (a bitmap of at most 128 KiB), and the release keys never reach the update host or the repo. The forwarder may write nothing to disk on the relay box; every fwd signal is sealed, a stream's owner ops count only from its owner, and a viewer leg needs the owner's allowlist, and a restart drops every stream it held. Refusing pre-start frames while the rows are unreadable is the price of failing closed.

**Next review.** Done in 0.14: archives written in format 2, SFrame on 1:1 camera video and forwarded voice, the legacy rebind removed. Follow-ups: a tier for own and friends' rows co-members cannot reach; the RAM guard's sender count bounded by the same eviction; a signature on the provenance file.

#### AR-36

**Risk.** Resumable sessions residuals (wave 2 reviews, `rs_handshake_review.md`, `rs_bounds_review.md`). A resume costs the relay about 80 ms of CPU for a session in 10,000 rooms (one fresh `members` per room), bounded only by the per-address connection rate; behind one shared address a newcomer that logs in takes the oldest grace slot there (at most 10 a minute), so a neighbour can end another person's session in grace; an attacker holding many address blocks gets many fair shares; an inbox's owner gets its whole mailbox again on every proved or owning re-join of `inbox:{M}` (`replay_mailbox_no_delete`, found in session 3, older than sessions), and a deposit has no size cap below the 64 MiB frame, so someone who fills their own mailbox from throwaway identities turns each tiny re-join into up to hundreds of MB of relay egress. A fifth residual, a fetch socket re-reading its own grace ring on every join, is fixed (resumable sessions session 3): each fetch socket reads a room's grace DMs once (`PerSocketData::grace_reads`, at most 64 rooms, `hs_fetch_reads_grace_once`).

**Decision.** Partly fixed in 0.13 (2026-10-22, wave g13w2-b; G2 circuit breaker 2026-10-23, shadow mode); the resume `members` cost, the halved grace-slot takeover, the mailbox re-read per new socket and the G2 residuals stay accepted

**Reason.** Grace-slot takeovers: a grace session gives its slot to a newcomer only after half its grace, at most 3 a minute per address, decided before any state changes; otherwise the newcomer is refused with ip_limit and retries with backoff (a newcomer behind a full CGNAT address waits). A device's own fetch socket never ends its own session. Mailbox: each socket reads it once (a sequence mark raised only by the replay, never snapshotted); a new socket or a gapped resume reads it all, so that egress per reconnect stays, bounded by the per-address connection rate and the 512 MiB buffer budget. Many address blocks: stays accepted, since weighting by block evicts the honest users who share big carrier blocks first. Resume `members`: a resume still answers one fresh `members` per room it holds (about 80 ms of relay CPU at 10,000 rooms), bounded by the per-address connection rate. Kept after a design and its review: presence frames are uncounted, so the relay cannot know which of them reached a socket that died, and it cannot tell a client whose sockets keep dying from one that pretends to. A rule that answers only rooms that changed must still re-send every room it wrote presence to within the liveness window, its own resume answers included, or an honest client keeps a stale room view (a silent one-way loss in DM, inbox, roster and forwarder rooms that no presence audit heals); with that rule an attacker pays nothing more, so the worst case stays where it is. G2 (2026-10-23) charges presence work in the breaker's work units; 0.13 ran the breaker in shadow mode, and 0.14 enforces it by default, so the bounds below are in force. Its residuals, accepted 2026-10-23 and re-measured 2026-11-12: one abusive IPv4 address that stays under every human reference can spend about 34k units a second per session plus fresh-session churn; with the 0.14 default of 512 open connections per address, that address can drive about 512k units a second of relay work, about 13 times the G2 figure (the per-share scheduler, A10, is the later lever). For IPv6 the unit is a /64, so a /48 holder has 65,536 of them; the fresh-start tier drops to 24k for a flooding /48, but the connection flood itself (TLS, auth) is outside G2. A resume costs a flat 4 units per room (it undercounts a resume of many big rooms, bounded by the connection rate), and, once enforced, a resume of a session in debt waits until it is back at zero. Stranger counts: all payers' trackers share 32 MiB (about 63,000 payers with a few targets, or about 3,000 sketching ones); a full book forgets the heaviest share's least recently used tracker, which then counts afresh (each deposit still pays 3 units). Junk door proofs: a lock move still runs a DH for every stored proof that opened nothing, paid by the relay, not the mover; at most 64 per room plus 8 per address group beyond that, each held by a live socket or session (one IPv4 address adds at most 8, a /56 holder about 2,100 per room, about 50 ms of relay CPU per lock move), and lock moves come only from moderators. Under a crowd of more than 64 such proofs, a ninth member behind one address who proves a door the relay does not hold yet loses its automatic prove on the relock and recovers by DoorAsk or a rejoin. The client's priority lane orders by listed devices, so a hidden or held device can see a direct frame overtake an earlier room broadcast (separate MLS and Olm sessions, no ordering dependency). A churning visible peer costs each co-member's node at most 7 frames per churn (about 21 units of the co-member's own budget, paced, never tripped); churn is bounded per /64 by the connection rate (by default 30 a minute after a first burst of 128), so a /56 holder visible in an unlocked room can cost each co-member up to about 7,680 churns a minute, near 2,700 units a second. Door rooms show strangers no presence, so only unlocked rooms and members' own churn reach that. Connection limits (0.14, track t14-relay, `security_write_gates` section 69): per IPv4 /24 up to 256 addresses of 512 admitted sockets each, and per IPv6 /48 65,536 /64s of 128 each, every one costing one Ed25519 check at login (about 50 us). The pre-login window (256 per block, soft, and 10,000 on the relay) sheds stalled logins first, then the heaviest share; a login stalls when it reaches no new stage (first the hello, then the signed auth) for 5 s, so a repeated `auth_hello` is no progress. With nothing stalled, an attacker needs at least the window's total of fresh pending sockets, over shares each lighter than the honest pool. A paced attacker whose socket says hello just before 5 s stays fresh until the 10 s login timeout; at the default rate of 2 new sockets a second per address after its burst, holding the window takes about 500 IPv4 addresses, and in the first 10 s a burst from at least 20 addresses pushes out the least advanced logins of an honest pool past 512 pending, which retry on the client's backoff. Judging a stall from the socket's open instead of per stage was weighed and the per-stage rule kept.

**Next review.** When the per-share scheduler (A10) is built, or if an honest pool is reported pushed out of the login window. Done in 0.14: the breaker enforces, and the limits on a hidden sender's broadcasts are built (track w2-d, `security_write_gates` §55c): at most three provers per frame, `0x07` only to `~join`.

#### AR-37

**Risk.** What a sender the relay hides in a door-locked server room may reach (0.14, track w2-d, `security_write_gates` §55c). The relay hands such a sender's broadcast to at most three provers its frame picks. Two residuals. (1) Answer slots are per device, not per identity as design G §4.7 planned: one identity with many online proving devices takes slots in proportion to its devices, redrawn on every frame and every retry. (2) 0.13 clients on a 0.14 relay: a 0.13 member answers a door ask only when it ranks among the first three identities by its own order, and serves a hidden joiner only when its whole room view elects it, so the members the relay picked often leave the frame unanswered. A 0.13 door ask is then answered with a chance of about 71% at 10 online provers and 17% at 50, and asked again only on the next door status (20 s); a 0.13 joiner the room hides waits for a retry that reaches a member who got both frames, or for its parked copy. Three more since the w2-d LOW fixes (track t14-w2d, 2026-11-07): a rejoin ask names only a leave our own devices heard, so after a kick racing our leave, or a sibling's leave or rejoin we did not hear, the ask counts by its seal time and waits out the sender's clock lead; an admitting member moves its server clock to a rejoiner's verified ask stamp (at most `MAX_DRIFT` ahead, put back when the fold refuses the admission, and never for a first-time joiner); an away device answers no door ask and no hidden first join ask, so when every prover is away the joiner's 4 s repeat is served by any device that saw its first copy, and a door ask waits for the next door status (20 s).

**Decision.** Accepted 2026-11-01

**Reason.** Per-device slots: the relay cannot tell devices of one master apart outside inboxes, so it cannot pick by identity; every pick is fresh per frame, so no device id can be ground to hold the slots, and three slots still bound what one hidden frame costs. 0.13 clients: 0.14 is a clean break and the relay deploys before the clients (join lock rule). A relay switch that keeps 0.13 picking rules until 0.14 is the floor was weighed and declined: the cost is slower door asks and hidden joins for people still on 0.13, never a wrong admission, and the signed 0.13 status notice already tells them to update. Self-hosters are told to update clients together with the relay (`SELF_HOSTING.md`).

**Next review.** Per-device slots: when the relay learns identities outside inboxes. 0.13 clients: gone once 0.14 is the client floor.

#### AR-38

**Risk.** 0.13 clients on a 0.14 relay lose servers whose join lock a 0.14 device moved (t14-lock, design DEVICE_PROOF §12 "Deploy order"). The first lock link carrying a device proof (`dev`) makes the `JoinLock` op unreadable to a 0.13 build, so every 0.13 member of that server, not only its mods, holds no newer door: it loses the D1 room view (roster, presence, broadcasts, rings) and answers no joins there; a 0.13 mod also cannot open a device-keyed grant and loses the change key. Until that first `dev` link, 0.13 links still extended a 0.13 chain, so a removed device holding a 0.13 tip's change key could extend it without a proof until a 0.14 device's move landed; since 0.15 the relay takes no new link without a counted device's proof (HOL-SEC-210), and the 0.15 relay refuses 0.13 apps. (N12b, a remover's move ahead of a second removal within `REMOVAL_GAP` being skipped, closed in 0.14, track t14-r2: the move ahead of a removal never waits for the gap.)

**Decision.** Accepted 2026-11-02

**Reason.** 0.14 is a clean break and the relay deploys before the clients. The device proof is what keeps the master key from moving the lock (C4); a dual write that 0.13 can read would keep a lock op the master key alone can author. A link without a proof is never treated as dead, so this window cannot be used to take a lock past an honest 0.13 move (review H1). The RED 0.13 status notice tells 0.13 users to update and that they stop seeing servers whose lock a 0.14 device has moved.

**Next review.** Gone once 0.14 is the client floor.

#### AR-40

**Risk.** Two HOL-SEC-190 review residuals in received-voice volume (0.14). (1) With gossip forwarding on, a forward is recognised by the track id its forwarder wrote, so a forwarder that names its own microphone like an asked forward keeps its voice off its member slider (`test/gossip_forward_service_test.dart` "a forwarder naming its own voice like an asked forward keeps its slider": skipped while forwarding ships off, it runs once `gossipForwardingEnabled` ships on and fails until forwards are keyed by mid). (2) The Windows, Linux and Apple native `setVolume` walk the connection's receivers on the platform thread, one signalling-thread hop per call, so a volume change during mute churn could stall the window for as long as the signalling thread is busy.

**Decision.** Accepted for 0.14 (confirmed by Vitalii 2026-11-05)

**Reason.** (1) Gossip forwarding ships OFF (`gossipForwardingEnabled = false`), and with it off no voice is taken as a forward, so nothing is reachable; the fix (key forwards by transceiver mid on both ends) changes every forward table and is a precondition for turning forwarding on. (2) No freeze has been seen; moving the walk off the platform thread means calling into a connection a close may be tearing down, which crashed before (`MediaTrackForId`), so it waits for evidence.

**Next review.** (1) Before `gossipForwardingEnabled` turns on. (2) If a volume stall is reported, else 2027-02-01.

#### AR-41

**Risk.** A retire's post window from a remover that lacks the history (0.14, merged review 2026-11-07). A retire writes as its post window the newest date of what the retired device proved that the remover holds or its own clears took. A remover whose history of the server begins later (a fresh or recovery install, a late-linked device, a copy of a cleared device, a channel it never synced) sets the window below posts the retired device really made before its removal; past the cut those posts are refused on every later backfill and catch-up by devices that do not already hold them (new joiners, devices with a hole), while every device that holds them keeps them (a retire never deletes a held post).

**Decision.** Resolved in 0.15 (Vitalii 2026-11-19, option b; widened to every retire by the lead on 2026-11-20 after the track's hostile review; track a15-ar41). Was accepted for 0.14 (confirmed by Vitalii 2026-11-07).

**Resolution.** Every retire writes as its post window, in every server, the later of the newest date the retired device proved that the remover holds and the removal time, as a lost removal writes T (`node/retire_window.rs`). No mark proves a remover holds the whole history: a hole or floor mark records what a device vouches for (AR-39), not what it holds, so a member back from away, one mid-way through a backfill or a restored copy reads as whole. The removal time is stamped at the first removal command and kept in the held retire record (`retire_round::save_held`), so a restart mid-retire mints with the same time and the retire round's late mint carries it too; a late mint never carries a window below what our retires already hold (`ServerState::retire_payloads`). The precise window (the newest held post alone) returns only with a positive per-channel completeness record (session B track T9); the absence of a mark never counts as complete. The op shape and the fold are unchanged. Accepted cost: a retired key that later leaks can place posts dated up to the removal time, and every retire writes a `DeviceRetired` in every server the remover holds, each taking one of the author's carried post windows there (`MAX_POSTS_UNTIL_PER_AUTHOR`). Tests: harness `ar41_a_returning_sibling_missing_rows_retires_with_the_removal_time`, `ar41_a_retire_and_its_late_mint_write_the_removal_time`, `w3c1_a_retire_held_when_the_app_quits_finishes_after_the_restart`; units `node::retire_window`, `review_a_late_mint_never_carries_a_window_below_the_held_one`, `a_held_retire_keeps_its_removal_time_and_old_records_still_read`.

**Reason (0.14).** Only an honest retire (the device in hand) by a device lacking history; a lost-or-stolen removal writes T and is unaffected. The retire round's answers are CRDT digests and cannot carry a proven post date; a bare date from an answerer is unproven and, taken as a max, lets one answering member widen a retired key's window to the removal time. Candidate fixes: retire from a device that holds the history (the UI could prefer it), or, where the remover has a hole or a floor without counts in that server, write the removal time as a lost removal does (a wider window for a key that later leaks, a design decision).

**Next review.** None (resolved). Reopen on a report of missing posts after a retire.

#### AR-42

**Risk.** Profile updates are signed by the master key alone (0.14 track C review, 2026-11-06). A profile's name, avatar, about, status and showcase, sent through `ProfileRelay` and served as cards to guests, carry only the master signature (`hollow-profile2`), so a stolen device that holds the master key can rename or re-avatar the identity everywhere until the person signs again (a profile background it plants, #187, stays until the person makes a new choice of background, removal included, since the latest choice wins over later edits of the rest); the roster and the device proof do not judge them.

**Decision.** Accepted for 0.14 (Vitalii 2026-11-06)

**Reason.** Identity-level and present in 0.13 too; server history, channel posts and every change to them do carry the device proof since 0.14 (HOL-SEC-188). Removing the device stops nothing here: a profile check against the roster needs its own design (which device may sign a profile, how a card shows it, what an old card means), too large for 0.14.

**Next review.** Design a roster check for profiles after 0.14.

#### AR-43

**Risk.** Two residuals of the rule that an admission opens a span only on an ask newer than the member's own last leave (0.14, w2-d re-check finding 1, `crdt/members.rs` `opens`). (1) A sibling device whose clock lags the device that minted a spare ask (a re-ask made during a lock move, stamped inside a clock lead) can stamp the identity's next leave below that ask; the spare ask then counts as newer than the leave, and a member who still holds it can author `MemberAdded` with it and re-admit the identity. (2) A removal or ban by someone else (`MemberEvent::Remove`) does not move the last leave, so a member holding a spare ask that a kicked member minted before the kick can re-admit that member with it, as long as the ask is newer than every ask that opened a span before.

**Decision.** Accepted for 0.14 (2026-11-07)

**Reason.** Both need a spare ask the identity signed itself: only its own devices mint asks, and a leave is stamped past the ask that admitted it (`witness_own_ask`). So (1) needs a re-ask minted during a clock lead and kept unused, plus a second leave from a device whose clock is behind that lead, and the outcome is the identity a member again on an ask it signed, never someone else admitted. (2) re-admits only someone who asked to join, until a moderator removes them again; a ban is not undone (`admission_refusal` refuses a banned target). The full fix signs the named leave into `JoinAsk` and has `admission_refusal` refuse an ask whose named leave is not the member's own at the op's point, a wire and fold change.

**Next review.** When `JoinAsk` next changes on the wire, or 2027-02-01.

#### AR-44

**Risk.** SQLite's own memory (0.14, HOL-SEC-200 and HOL-SEC-201 residuals). A bound value's copy, record buffers and the decrypted page cache are freed unwiped, since SQLCipher's `cipher_memory_security` stays off; Olm pickles, MLS rows and the signer are wiped in Hollow's own buffers up to the bind.

**Decision.** Accepted for 0.14 (Vitalii 2026-11-07)

**Reason.** Turning it on wipes every SQLite free and locks every allocation in memory, process-wide and one-way. Measured 2026-11-07 (debug test binary, SQLCipher at opt-level 2): on the Mac a 50-message page read went from 6 ms to 49 to 132 ms, a 500-message insert batch from 13 to 18 ms to 62 to 84 ms, an Olm save from 0.02 to 0.08 to 0.15 ms and a CRDT batch from 1.9 to 3.1 ms; on Windows the run with it on overflowed its stack every time, a 256 MB stack included, so it cannot be turned on there as is. Reading it back needs a memory disclosure, a core dump or swap of the device, and core dumps are off at every process entry since 0.14.

**Next review.** With a SQLCipher that does not recurse on Windows, or a narrower wipe (`secure_delete` already covers scrubs).

#### AR-45

**Risk.** An asked sync responder can withhold ops (design E, wiki `security_write_gates` section 40, residual L2; recorded from the 0.14 STRIDE slice `phase_ef/crdt.md`, G-C1). A responder hands a log without an op it holds, and its signature-checked pages still count; a non-partial responder alone clears the whole-log mark, so one malicious member that is asked can keep an op from us. Channel history has the same limit per channel: a holder that leaves rows out keeps them from us until the next holder serves the channel.

**Decision.** Accepted (design E, 2026-09-27; recorded here 2026-11-14)

**Reason.** Ops cannot be forged or altered: every op is author-signed and judged by the fold, the next delta from any member still carries every author's newer ops, the two-identity rule narrows it while the responder is marked, and a channel ask moves to another holder in a random order within 10 minutes. Proving completeness needs a log digest the owner signs.

**Next review.** When the owner signs a log digest, or on the first report of an op lost this way.

#### AR-46

**Risk.** A backdated flood costs every member a rebuild per op (design E residual R4; recorded from the 0.14 STRIDE slice `phase_ef/crdt.md`, G-C1). Every op older than the log's tail rebuilds the server state, so a member flooding backdated ops costs every member CPU per op.

**Decision.** Accepted (design E, 2026-09-27; recorded here 2026-11-14)

**Reason.** Cost, not safety: the fold's result does not change. The owner's compaction checkpoints bound the log, each op is charged against its author's share of the server's quota (0.14, `ServerState::allocate`), and retire-triggered rebuilds are capped per author (4 a minute).

**Next review.** At the next G1 scale run.

#### Closed entries

These risks were accepted at first and fixed since. They stay in the register for the record, and their IDs are never reused.

- **AR-02.** Every device holds the master key, so a stolen usable device can revoke its owner's real devices (they wipe themselves), issue destroy orders, and keep the identity. Closed (2026-10-01, HOL-SEC-077).
- **AR-07.** Once the relay's offline buffer holds its global ceiling of 65,536 recipient keys, a sender holding a single key evicts the oldest deposit of anyone, so many throwaway accounts can push real parked messages out (candidate I9). Closed (2026-09-29, HOL-SEC-070).
- **AR-09.** A signed `KeyRequest` stays valid for the 300 s skew window, so the relay can replay a captured one (resetting a session after the 5 s cooldown), and any new identity can make us mint one-time keys, which can push a friend request's carried key bundle back to the live key exchange (candidate L6). Closed (replay half 2026-09-27, HOL-SEC-054; minting half 2026-10-03, HOL-SEC-111).
- **AR-12.** An op older than a checkpoint's `covers` (the newest clock the owner's state reflects) that the owner had not seen is dropped by every member (design E residual R3). Closed in 0.14 (2026-11-05, 56587ca2).
- **AR-17.** A guest previewing a server was shown its name, avatar, banner and public channel list by whichever peer answered, with nothing tying them to the owner. Closed (2026-12-04): public channels, guest previews and the web viewer were removed in 0.14.4 (HOL-SEC-272).
- **AR-20.** A vault manifest is unsigned and its content id names no author, so the first manifest a member receives for a content id wins: a server member who lands one before the creator's sets that receiver's shard hashes, and the receiver then refuses (and deletes) genuine copies of that one content (HOL-SEC-117 residual, re-check files A-V10). Closed in 0.15.3 (2026-12-18, HOL-SEC-328).
- **AR-26.** Push wakes sent through Google (FCM) and Apple (APNs) carry the sender's device id, and for channel wakes the server id, channel id and mention flag, in the clear, so Google and Apple can see who messages a phone and which servers it belongs to; UnifiedPush already encrypts the same block (phase E+F relay_push C-RP-05). Closed (2026-10-18, 0.12.2).
- **AR-28.** Images from peers still reach Flutter's image decoder (Skia and its libwebp) without a pure-Rust check first in two places: asset-rail blobs (emotes, stickers, avatar frames, banners), which are content-addressed and so cannot be re-encoded without changing their id, and image attachments that auto-download; an attacker who holds a decoder bug and can send us an image could reach it without a tap (phase E+F files C-FILES-04; thumbnails ARE re-encoded in Rust since 0.12). Closed in 0.13 (2026-10-22).
- **AR-29.** A device removal reaches a contact only when that contact hears it: contacts who were offline at the time learn it on a later roster exchange, nothing makes a held roster expire, and nothing notices two contacts holding different rosters for one identity, so a relay that withholds the removal from a contact keeps the removed device receiving that contact's DMs (phase E+F identity C-IDENTITY-05, lead L-05; WhatsApp answers this with a 35-day device list expiry). Closed (2026-10-17, 0.12.2).
- **AR-30.** An Olm session is saved after the message it encrypted has left, without waiting for the save, so a kill in that window restarts on an older copy of the sending chain and the next message reuses a message key; whoever holds both ciphertexts learns where their plaintexts agree (phase E+F olm C-OLM-09). Fixed in 0.12.1 (2026-10-08). Until 0.15.3 this held for a killed app and not for a power cut (HOL-SEC-343). Closed for both in 0.16.0, on iPhone up to what the drive's own cache holds.
- **AR-32.** The relay host's own surface. Closed in 0.13 (2026-10-22).
- **AR-34.** Identity residuals of the phase E+F pass. Fixed in 0.12.1 (2026-10-08).
- **AR-39.** A device that cleared a channel's history answers sync asks below its floor with nothing, so while every online holder of a channel has cleared it, catch-up brings nothing, and once every holder has, the gap is permanent. Opened and closed in 0.14 (track t14-ar39).

### 6.2 Open items

These are known and not fixed at the 0.16.0 release. None is a finding. Each is a hardening
step, or a residual already stated in a finding or an accepted risk.

- **Media.** Forwarding voice along a large channel's gossip tree ships off, so a voice
  channel stays a full mesh up to 16 people, and SFrame on a forwarded voice is proven by
  unit and widget tests only, not on real devices (AR-40).
- **Profiles.** Profile updates are signed by the master key alone, so nothing holds a
  removed device off a profile yet (AR-42).
- **Requirements without their test.** R-RB-02 (every write to the relay socket is bounded
  in time) has no dedicated test. R-AR-07's guard that a future OpenMLS key-material label
  cannot bypass Hollow's wiped writes is planned, a follow-up from HOL-SEC-201.
- **Friend removals.** A stranger's `FriendRemove` with no friend row still makes a
  tombstone, so junk can crowd the 256 shared removals; tombstone only identities we hold
  a row or request for. The residuals of HOL-SEC-181 stand.
- **Smaller protocol follow-ups.** A join request is judged against `left_at` with no
  clock slack; `send_tombstone_if_revoked` still uses a first-match room (HOL-SEC-179); the
  live-frame replay guard's pools should keep friends' and own devices' rows out of reach
  of a co-member flood, and its RAM guard should bound the number of senders (AR-35);
  channel history pages should be verified before they count as progress (HOL-SEC-185);
  the MLS ring pull should wait until a joiner is seated (HOL-SEC-178); big servers need a
  priority lane for posts under the breaker.
- **Platform.** The iOS notification filtering entitlement, requested from Apple on
  2026-09-27, is still pending, so a wake can show a neutral banner the extension cannot
  withhold (HOL-SEC-035, HOL-SEC-156). Under Docker, a TURN port lock that fails at boot
  leaves coturn unlocked until `check-host.sh` flags it. HOL-SEC-187's signed proof ran on
  macOS 26; macOS 12 and 13, which 0.14 still supports, have no signed run.
- **From the patch releases.** A spare of a first join's ask made before a kick can still
  re-open a membership when a member writes the admission. 0.15 keeps the kick with the
  kicked device, so its rejoin is stamped past the kick, but the fold change that closes
  the rest waits for the release that drops 0.14.x, since 0.15 still shares servers with
  0.14 replicas (HOL-SEC-207). New servers should get a founding nonce that also commits
  to the founding clock and name (HOL-SEC-222). The metadata strip leaves GPS in dashcam
  subtitle tracks and media data, and Matroska chapter titles (HOL-SEC-306). A
  forwarder-only relay behind NAT confirms a new address by hand (HOL-SEC-214).
- **From 0.14.4.** A removal statement carries no time, so a member that opens no hold for
  the owner's lost device admits on the old invite key until the settling, which then drops
  whom it admitted (HOL-SEC-235); a signed removal time would close it. Linux keeps a
  released video texture 2 s, a margin rather than a proof (HOL-SEC-239). A camera raw
  keeps its maker note, and a raw format the strip cannot clean is not sent (HOL-SEC-278). Until every member
  updates, a member on 0.14.3 or older still admits a withdrawn parked ask and applies a
  dead label assignment (HOL-SEC-271, 275). On a relay without TURN, people who are not
  friends connect only when both allow direct connections (HOL-SEC-237).
- **From 0.15.0.** Until every member updates, a 0.14.x replica still serves a removed
  device's posts dated before a server's first checkpoint (HOL-SEC-279), shows pins over
  the cap (HOL-SEC-258) and keeps the server state 0.15 refuses (HOL-SEC-260 to 266). A
  member whose owner runs 0.14.x stays restoring, and its leave never resolves
  (HOL-SEC-286). Until a later release, only the answering member judges the pace of
  new identities and the cap on a member's spans, so a modified or 0.14.x client can admit
  past both; removed channel ids, grant registers and label ids count against lifetime
  caps until a later release compacts them (HOL-SEC-260, 263, 264). A change to a channel post dated
  more than 30 days back is never compared (HOL-SEC-245), and a sync page whose single
  millisecond outweighs the page budget still stalls (HOL-SEC-240). A reaction signature
  names no conversation, so a friend who is also a co-member can copy our channel reaction
  onto a direct message with the same id, for display only (HOL-SEC-247). Message ids from
  before 0.15 can still be taken over through sync on a device that lacked the real post
  (HOL-SEC-300). Sixty-four or more online puppet devices can take every ask slot of an
  owner's restore (HOL-SEC-288). A 0.14 responder can still take a leader's KeyPackage
  within the window our probe opens (HOL-SEC-209). The metadata strip still leaves
  metadata in audio outside ISO movies, MPEG-TS and AVCHD, WMV, FLV, JPEG 2000 and photos
  inside an SVG (HOL-SEC-283), and a movie whose place box name or location key is itself
  damaged keeps the place (HOL-SEC-287).
- **From 0.15.1.** Beside a 0.15.0 peer, a DM share leg built before the first leg's
  answer arrives can freeze until it is watched again; it is never sent in the clear
  (HOL-SEC-290).
- **From 0.15.2.** Posts sent before the update keep a private nickname until they are edited
  or deleted (HOL-SEC-293).
- **From 0.15.3.** A channel opened by turning its access label cosmetic before the update
  stays open until staff take the label off, and staff on an older app still make that
  change with no question asked (HOL-SEC-314). Someone on an older app can still write one
  server's channel list into another from split view, and a list overwritten that way is
  put right by hand (HOL-SEC-317). A plain copy that reached an iCloud or computer backup
  before the update stays in that backup (HOL-SEC-325). What the other fixes of 0.15.3 close stays open on every
  device that still runs 0.15.2 or older. The microphone flaws (HOL-SEC-312, 315) are the
  reason to update first.
- **From 0.16.0.** A recording time an app writes into a sound file's iTunes year tag still
  leaves with it (HOL-SEC-299). Until one of its staff updates, a server can still forget a
  lock move (HOL-SEC-335) or repeat one (HOL-SEC-336). With the owner away for a very long
  time, 256 lock moves still stop the lock (HOL-SEC-336). A server that an older version left
  waiting after a loss is repaired only once its owner updates, and one where the owner's
  checkpoint does not decide everything a removed device did stays as it is (HOL-SEC-338). An
  entry a stolen device wrote about itself, copied by another device of the owner before the
  update, still counts (HOL-SEC-347). A post with an overlong device id still stops the apps of
  people on 0.15.3 or older, which is the reason to update first (HOL-SEC-344). On Windows
  a call that ends at the first ring, or a broken sound file, can still crash those versions
  (HOL-SEC-348, 349). An iPhone that
  loses power can still lose its newest save (HOL-SEC-343).
- **Assurance.** An external audit, a formal model of at least one protocol, and property
  tests for the Dart link parsers.

## 7. Code-maturity scorecard

In the style of Trail of Bits' code-maturity evaluation. Ratings: Strong, Satisfactory,
Moderate, Weak, Missing. They were set at the 0.14 tag, after the fixes, and they are the
author's own judgement. Each category was judged again for the 0.14 edition against what
changed since the 0.13 tag: the 0.14 commits, findings HOL-SEC-187 to 206 and the records
in `audit/`. A rating moved only where there was evidence, and new findings in a category
counted against raising it. One rating moved, and it moved down.

The ratings were not judged again for 0.14.3. The findings of the patch releases sit
mostly in authentication and access controls (the phrase recovery and a server's home
relay), data handling (the send-side metadata strip) and configuration (the relay setup
and access keys), and they count against raising those ratings when they are next judged.
Nor were they judged again for 0.14.4. Its findings sit mostly in privacy (addresses and
key requests), authentication and access controls (the recovery hold and access labels),
the native media code (a freed texture and an ICE server array) and data handling (file
size caps and the metadata strip), and they count the same way. They were not judged again
for 0.15.2 either. Its two Medium flaws in our WebRTC plugin (HOL-SEC-294, 296) count
against raising the rating for memory safety and low-level code. Nor were they judged again
for 0.15.3 or 0.16.0. The findings of 0.16.0 sit mostly in authentication and access controls
(what counts after an owner loses a device) and in calls, and they count the same way.

| Category | Rating |
|----------------|--------|
| Arithmetic | Moderate |
| Auditing and logging | Satisfactory |
| Authentication and access controls | Moderate (Satisfactory at 0.13) |
| Complexity management | Weak |
| Configuration | Satisfactory |
| Cryptography and key management | Satisfactory |
| Data handling | Satisfactory |
| Decentralization | Moderate |
| Documentation | Satisfactory |
| Memory safety and low-level code | Moderate |
| Testing and verification | Satisfactory |
| Maintenance and supply chain | Satisfactory |

**Arithmetic: Moderate, kept.** Arithmetic on values a peer chooses failed three times
before 0.14: an HLC counter that wrapped (HOL-SEC-020), unchecked subtraction on
sender-chosen stamps that panicked debug builds (HOL-SEC-145), and a negative size from a
2^63 declaration in the Dart stream intake (HOL-SEC-116). Each site now saturates or
checks, and time comparisons go through a stamp ceiling (`frame_auth::stamp_ceiling`).
0.14 found no arithmetic bug. Its 23 Rust fuzz targets are built with overflow checks on,
and about 30 million executions through the parsers and the op fold hit no overflow. That
covers the fuzzed paths only, run daily on one machine and not in CI. The clippy lints
for arithmetic side effects and indexing are still off, so nothing enforces checked
arithmetic across the code.

**Auditing and logging: Satisfactory, kept.** One logging macro (`hollow_log!`) and a rule
that log lines carry no names, codes, keys or message content (claim C-37, HOL-SEC-160),
with key lines dropped from libwebrtc's logs (HOL-SEC-142) and, since 0.15.1, the macOS
sink held to the warning level like the others (HOL-SEC-292). The relay writes nothing about
clients to disk (HOL-SEC-075) and a wipe leaves no log trace (HOL-SEC-156). Refusals are
logged where a test can see them. The 0.14 code follows the same rule: the macOS keychain
move logs one status line per item and never key bytes, and the relay's denylist counts
reach `/server-stats` only when the operator turns them on. 0.14 found nothing in this
category. There is still no tamper-evident audit trail, and diagnosing an incident depends
on a user exporting a redacted log.

**Authentication and access controls: Moderate, down from Satisfactory.** Authority rests
on signatures bound to their subject and checked at one gate per class: the frame seal
(`node/frame_auth.rs`), the lane rule, `change_may_touch_row` for every remote change to a
message row, `op_allowed` in the CRDT fold, the roster for devices, `mls_authority` for
leaves and commits, the join lock and door proofs at the relay, and since 0.14 a device
proof on server history. The wiki `security_write_gates.md` records 73 sections of gates,
and source-scan tests fail when a receive path stops calling its gate. The rating went
down because 0.14 showed a whole class the gates missed. In every release from 0.12.0 to
0.13.0, a device its owner had removed could still sign server operations, keep the door
to a server's room and have its posts carried into everyone's history, because all of it
was checked against the master signature, which every device holds (HOL-SEC-188, High).
0.14 fixes that with a device proof on every server operation, post and post change past a
server's cut, and a join lock that moves when a device is removed. The same gap stays open
for profiles, which carry only the master signature (AR-42). Five more 0.14 findings sit
here: a removed device's vouches could uncount an honest one (HOL-SEC-189), a received
voice's volume and the share's voice redirect went by a track id its sender chose
(HOL-SEC-190, 191), a member served a public channel's deleted posts to a non-member
(HOL-SEC-194), and a shards import could replace a vault file's key (HOL-SEC-206). 0.14
also recorded new residuals in the same rules (AR-41, AR-43). Most findings of the whole
review are in this category, the gates were added after the code they protect, and the
matrix rows are agent-verified.

**Complexity management: Weak, kept.** The node's event-loop dispatcher (`node/swarm.rs`)
grew from about 15,400 lines at the 0.13 tag to about 17,100, and the relay's handler
(`ws_handler.cpp`) from about 4,600 to about 5,500. 0.14 added rules that touch every
earlier design: device proofs and server cuts on top of the fold, a join lock that follows
device removals, saved marks for servers a relay refuses, the operator denylist and
batched presence. Its findings again sat where two designs meet. A removal the roster knew
never reached the fold's authority (HOL-SEC-188), a removed device's vouches met the
roster's cap (HOL-SEC-189), and a leave during the screen share picker left a share
running for the next room (HOL-SEC-195). Rules are kept in one function where possible and
documented, but the whole is harder for one person to hold than at 0.13.

**Configuration: Satisfactory, kept.** The relay box runs each service under its own
account in a systemd sandbox, keeps secrets in root-only files and nothing about clients
on disk, and `check-host.sh` fails on the old shape (HOL-SEC-073 to 075). Self-hosters get
one `.env`, a TURN port lock and an opt-out for public statistics. Since 0.14 the circuit
breaker enforces by default, connection limits and a denylist are operator settings, and
the setup installs certbot only from hash-pinned packages in a sandbox that
`check-host.sh` checks. The macOS app, though, shipped from 0.5.0 to 0.13.0 with library
search paths outside its bundle and library validation off (HOL-SEC-187, High). 0.14 turns
validation on, runs a load gate test in every Apple release build and has the app check
its own bundle at start. Six more 0.14 findings were configuration: the setup wizard's
take over, rollback, removal and certbot (HOL-SEC-196 to 199), a wrong-typed `keys.json`
that ended the relay without its restart snapshot (HOL-SEC-203), and a self-hosted
install's push fetch that dialled the official relay (HOL-SEC-204). Each is fixed with a
test that failed first, so the rating stays. Gaps: the Docker path's port lock can fail
open at boot, the official relay remains a single box, and HOL-SEC-187's signed proof
covers macOS 26 only.

**Cryptography and key management: Satisfactory, kept.** Primitives come from audited
libraries (vodozemac, OpenMLS, RustCrypto). Every signature carries its own domain tag
(dozens of distinct `hollow-*` tags) and its subject, signed fields are shape-checked by
signer and verifier (HOL-SEC-143), and Rust and C++ share known-answer vectors. The
recovery phrase is never stored. 0.14 moved to vodozemac 0.11.2, which refuses small-order
keys itself (HOL-SEC-161 has no residual left), put SFrame on a 1:1 call's camera, and
wipes Olm pickles and MLS saves after use (HOL-SEC-200, 201). Against that, every signed
macOS build could open the identity key without a prompt (HOL-SEC-187). 0.14 keeps the key
where only fixed builds read it and re-keys each identity off the login keychain item 0.13
wrote, proven by hand on one macOS version. Gaps: no formal model of the protocols;
SQLite's own buffers are freed unwiped (AR-44); an App Lock PIN has no hardware-enforced
attempt limit (AR-24); the Android release key sits on one machine (AR-22); server MLS
groups rely on self-update turns for post-compromise recovery (AR-25).

**Data handling: Satisfactory, kept.** Remote file names go through `safe_file_name`,
client JSON at the relay through one depth-limited parser, message bodies are refused
whole past 64 KiB, peer images are checked in pure Rust before a native decoder, and ids
are shape-checked at every entry. Since 0.14 every zip reader counts what an entry really
inflates to, with a cap per entry and a budget for the whole zip. The 23 Rust fuzz targets
put the peer-facing parsers under about 30 million executions, and they found one Low bug,
a cut file name that could come out as a Windows device name (HOL-SEC-202). Against
raising it: a received sticker pack was unpacked with no size limit as soon as its card
showed (HOL-SEC-205, High), although the rule for zips had stood since HOL-SEC-129, and a
shards import could store shards no manifest names (HOL-SEC-206). Earlier the review found
two remote panics in Rust (HOL-SEC-007, HOL-SEC-173), a canonicalisation bug in the
signing payload (HOL-SEC-143) and a parser differential at the relay (HOL-SEC-186).

**Decentralization: Moderate, kept.** Members hold their servers' state and history, a
server's authority is provable from signed ops, and the relay can neither read nor forge
what it carries (design A). Availability still rests on one relay per user, the official
relay is one machine, phone wakes go through Google and Apple, and update signing rests on
one offline key held by one person. 0.14 lets a relay operator refuse listed servers,
identities and networks; nothing is deleted on any device, but a refused server stays
read-only until the relay lifts it, since a client has no second relay to turn to. A
self-hosted install's push fetch now dials its own relay (HOL-SEC-204). The Apple releases
are built on GitHub's runners, with signing gated by environments that need the author's
approval.

**Documentation: Satisfactory, kept.** A protocol whitepaper, the claims, threat model,
authorisation matrix, accepted-risk register, design documents for every redesign, one
file per finding, and the write-gate wiki. 0.14 added a requirements list
(`audit/requirements.md`) that names, for each security rule, where the code enforces it
and which test proves it (one rule, R-RB-02, has no dedicated test), and the three STRIDE
slices the 0.13 pass left out. Each 0.14 track edited the whitepaper sections it changed.
Gaps: the whitepaper check (appendix B) was made for 0.13 and not repeated against the
0.14 code, and some of the working memory behind decisions lives outside the repository.

**Memory safety and low-level code: Moderate, kept.** The core is Rust; outside test code
it has about 85 `unsafe` blocks (53 at the 0.13 tag), most of the new ones for the macOS
keychain calls of HOL-SEC-187, the rest in FFI, OS keystore and file-locking code. The
relay is C++, sanitized in CI and fuzzed daily in ten targets (the denylist parser is
new); sanitizer runs caught two use-after-free bugs before deploy. The Rust parsers are
fuzzed since 0.14 and showed no memory error. Twice a single client could end the process
of a released relay (HOL-SEC-028, HOL-SEC-128), and review caught a third way in
unreleased code (section 3.7). In 0.14 the macOS app could load libraries from folders
other programs can write (HOL-SEC-187), and a wrong-typed operator file ended the relay
without its restart snapshot (HOL-SEC-203). Native media and decoding code (patched
libwebrtc, ffmpeg, Skia) is large and reached by peer bytes; it is gated, and reviewed
only where Hollow configures it (section 2).

**Testing and verification: Satisfactory, kept.** The last full runs of 0.14 had 3,733
Rust tests (887 multi-node harness tests with a hostile mock relay at the tag, 704 at the
0.13 close) and 3,610 Flutter tests. Around them are relay suites plain and sanitized, a
test that failed before every fix, mutation passes on every security rule, and fleet runs
of the real apps on desktop and phones. Since 0.14 the Rust wire parsers are fuzzed, the
requirements list ties each rule to its test, and the fleet and probe tooling refuses to
reach the official relay unless a run names it. Not Strong because there is no formal
model, the mutation scripts in `audit/mutation_passes/` stop at the 0.13 wave and do not
run against today's tree (the 0.14 passes are recorded in their findings and commits), a
few tests depend on their environment (seven keystore tests fail over SSH), the harness
does not reach the relay C++ or the media plane, and HOL-SEC-187's signed half is proven
only by a hand run on macOS 26, with no CI job.

**Maintenance and supply chain: Satisfactory, kept.** CI runs cargo-deny (advisories,
bans, licences, sources), osv-scanner (since 0.14 over the fuzz lockfile too), gitleaks
over the whole history and zizmor on the workflows; actions are pinned to commit hashes;
Dependabot proposes updates after a seven-day cooldown, and the advisories open before
the 0.14 release were cleared. Update manifests and status feeds are signed with a key kept
outside the repository. 0.14 pins the mdk media engine by SHA-256 on all five platforms,
signs release tags with the keys listed in `.github/allowed_signers`, and builds the Apple
releases on GitHub in signing jobs that run no third-party code. Two gaps the 0.13 rating
had not seen count against raising it: until 0.14 mdk was fetched from a nightly with no
checksum on Windows, Linux and Android, and the setup's certbot came from packages nobody
pinned (HOL-SEC-199). Gaps: ten advisories are ignored in `deny.toml` (each with a written
reason), the forked `flutter_webrtc` and patched libwebrtc are maintained by one person,
Windows releases are signed on one machine, and the build provenance of the other
platforms is unsigned. Since 0.14.4 the provenance is signed, and ffmpeg, the Windows
OpenSSL DLLs and Android's WebRTC library are pinned by hash (ac1296bb).

## 8. Appendices

### Appendix A: Coverage

This document lists what each work package of the audit examined, what it found, what it
examined and found sound, and what it did not examine. It is the `coverage.md` the audit plan
requires before the audit can close (`reports/shipped/security/SECURITY_AUDIT_PLAN.md` section 3
artifact table and section 6 exit criteria), in the style of a Cure53 work-package note,
including "areas examined that yielded no findings". It is an appendix of the final report
`INTERNAL_SECURITY_REVIEW.md`. It records the review up to the 0.13 close; what the 0.14 work
added is in "The 0.14 work" below, and the rows that 0.14 changed say so.

#### Scope and how to read this

- **Scope commit.** `41080e0d` on `main` ("Add a setup wizard for self-hosted
 relays"). Earlier phases ran on the branches that became the 0.12.0 release (2026-10-05),
 0.12.1 (2026-10-16) and 0.12.2 (2026-10-20); the 0.13 wave ran on `security/0.13` from
 `faf97c4b` (Release 0.12.2+1).
- **Period.** 2026-09-26 (plan and phase A) to 2026-10-24 (merged-tree suites and fleets of the
 0.13 wave).
- **Who.** An internal review: the project owner set every policy, and AI agents enumerated
 code, wrote tests and acted as hostile reviewers (plan section 3, "the policy is decided by us,
 the evidence is gathered with help"). No independent human team took part. The final report is
 labelled an internal security review, never a third-party audit.
- **Each section** gives what was examined, how, what it found (HOL-SEC ids, briefly), what it
 examined that yielded no finding, and what it did not examine. Every statement cites its
 source. "No record" means the sources read hold nothing on that point.
- **Finding files.** `audit/findings/` holds 168 files: HOL-SEC-001 to 165 and 170 to 172.
 Numbers 166 to 169 were never used. Severities in the file headers: 8 Critical, 30 High,
 71 Medium, 57 Low, 2 Info (HOL-SEC-002 reads "High, possibly Critical" and is counted High).
 Findings from the 0.13 wave are described by what they are, since the final report numbers
 them.

Source keys used below. Paths are relative to the repository root unless noted.

| Key | Source |
|---|---|
| PLAN | `reports/shipped/security/SECURITY_AUDIT_PLAN.md` |
| CLAIMS, TM, AR | `audit/claims.md`, `audit/threat_model.md`, `audit/accepted_risks.md` (all under `reports/shipped/security/`) |
| MATRIX, CAND | `audit/authz_matrix.md`, `audit/candidate_findings.md` |
| EV, RC | `audit/phase_b_evidence/authz_<area>.md`, `audit/phase_b_recheck/recheck_<area>.md` |
| EF/x, DISP | `audit/phase_ef/<slice>.md`, `audit/phase_ef/dispositions.md` |
| MUT | `audit/mutation_passes/README.md` and the scripts beside it |
| RS-H, RS-B | `audit/rs_handshake_review.md`, `audit/rs_bounds_review.md` |
| SCALE | `reports/shipped/relay-and-sync/SCALE_PROBE_2026_10.md` section 8 |

#### Method in one table

| Activity | What it produced | Source |
|---|---|---|
| Research and method | Digest of eight published messenger audits, STRIDE, LINDDUN GO, ASVS/MASVS, RFC 9420/9750/9605, Olm and Sesame; the method, the work packages, secure-coding rules v0 | PLAN sections 0-5 |
| Phase A | 37 claims (C-01 to C-37, C-23 withdrawn), 12 attacker profiles (P-01 to P-12), 11 assets, 10 trust boundaries, flows F-01 to F-96, attack trees AT-1 to AT-6, the accepted-risk register | CLAIMS, TM sections 1-6, AR |
| Phase B evidence | Nine read-only enumeration passes, about 275 sections and 200 suspicions with `path:line` and verbatim quotes, grouped into candidate classes A to P | EV, CAND, MATRIX "How the rows were built" |
| Phase B re-check | Ten read-only passes at `d16deefe` (2026-10-02) re-checked every section against the code of the day; every FIXED held; leftovers became HOL-SEC-083 to 117 | RC, MATRIX |
| Phase B rebuild | Six passes at `1bac467f` (2026-10-03) rewrote the matrix: 346 rows, 1,737 citations checked by script (quote on its line), 0 wrong; the lead re-read every OPEN row and ten sampled FIXED rows | MATRIX |
| Designs | D (MLS leaves), E (CRDT fold), A (sealed frames, lanes), ID-1 (roster, phrase root, SPAKE2 link), ID-1R (relay rosters), D1 (door-proof rooms), the join lock | `audit/design_*.md`, PLAN state of play |
| Phase H | Relay host hardening (accounts, sandboxes, secrets, logs) | PLAN state of play session 19, HOL-SEC-073 to 075 |
| Phases E and F, merged | Eight read-only slices at `aa104d48` (2026-10-04): STRIDE per element, the 13 bug classes of PLAN 2.2, protocol checklists, LINDDUN GO on relay and push; 443 STRIDE cells, every candidate dispositioned | EF/*, DISP |
| Hostile reviews | Resumable sessions (handshake, bounds) and every 0.13 track (design review, code review, narrow re-review) | RS-H, RS-B |
| Tests | Every fix with a test that failed first; 210 distinct `authz_*` and 10 `c24_*` (wiretap) test functions in `rust/hollow_core/src` at the scope commit (grep count) | finding files, MATRIX "Guard tests" |
| Mutation passes | One mutation at a time, named tests expected to fail, file restored by hash | MUT, finding files, per track |
| Fleet and phones | Throwaway-identity journeys on Windows, macOS, Linux, iOS Simulators, Android emulators | `reports/shipped/security/REGRESSION_PASS_0.12.md` |
| Relay suites | `relay-uws/test/run_tests.sh` plain and with `SANITIZE=1` (ASan, UBSan) on the VPS before every deploy, and in CI job "Relay C++" | CLAUDE.md, `.github/workflows/ci.yml:350-372` |
| Fuzzing | Nine relay libFuzzer targets; 23 Rust cargo-fuzz targets for the wire parsers, ingest folds, zips, pushes and peer images (0.14), plus a harness replay of their corpora into live nodes | commit `22116aa5`, `relay-uws/fuzz/`, `rust/hollow_core/fuzz/` (wiki rust_crypto "Fuzzing the Rust wire parsers") |
| Scale probes | G1 rerun on the merged 0.13 tree | SCALE |

Attacker profiles (TM section 1) are applied with one standing rule: every peer attacker runs a
client of its own making, holds valid keys and signs correctly, so the question is always
whether the signer is allowed.

#### WP1. Identity, devices, linking, revocation, destroy, duress

**Examined.** The Rust identity core (`identity/roster.rs`, `recovery.rs`, `duress.rs`, `keys.rs`,
`device_key.rs`, `platform_keystore.rs`, `node/roster_book.rs`, `node/destroy.rs`,
`node/link_handler.rs`, `node/link_pake.rs`, `node/resolver.rs`, `node/security_alerts.rs`,
`api/roster.rs`, `api/wipe.rs`, `api/identity.rs`, `api/storage.rs`); the Flutter identity UI
(roster, roster lock, link dialog, duress and security sections, unlock and app lock shell,
backup and destroy flows); the push fetch node for kill frames; stores E-10, E-11, E-13, E-14;
flows F-01 to F-07, F-11 to F-13 and the `.hollow` restore; `spake2-0.4.0` and `zip-2.4.2` in the
cargo registry; the relay's mirror of the roster fold (`relay-uws/src/roster.h`). Attackers P-01,
P-03, P-04, P-07, P-08, P-09. Leads L-04, L-05, L-06, L-10, L-11. Attack trees AT-1 (every path
to a wipe) and AT-2 (identity takeover). Sources: EF/identity, EF/identity_part2, EV/identity,
RC/identity, MATRIX identity (35 rows) and new:10-14, 21-26.

**How.** Phase B matrix walk and re-check; designs ID-1 and ID-1R with their mutation passes
(`tmp_id1_mutate.py`, `tmp_id1r_mutate.py`; ID-1R 13 of 14 rules killed, the last an equivalent
mutant, PLAN session 25); 117 roster vectors shared by Rust and the relay's C++ mirror; phase E+F
slice (71 STRIDE cells, protocol checklist RFC 9382, RFC 5869, BIP-39, RFC 8032); fleet journeys
for linking, removal and destroy (PLAN sessions 22, 25, 26).

**Found.** HOL-SEC-001 (a foreign device list wiped devices), 002 (the relay could decrypt
device-link snapshots), 005, 006, 029, 031 to 034, 059, 076, 077 (a stolen device held the
identity for good), 078 to 083, 096, 112, 113, 115, 125, 129 (link snapshot, backup or archive
wrote files anywhere), 130, 152, 153, 154, 157, 162. Residuals accepted as AR-15, AR-18, AR-19
(identity part), AR-34 (later fixed in 0.12.1). The 0.13 wave added three items (see "Phase G"):
revocations kept per (master, device), a device removed while connecting now learns it, and
removals carried inside DMs.

**Examined, no finding.**
- Matrix rows with the binding present on every transport (`V`): `LinkDeclined` and
 `LinkSnapshotAck` (identity:A-23/A-24), every path that ends in a wipe (A-34), `ProfileRelay`
 (A-44), the signed profile card store (N-04), `LinkPake`, `LinkPakeReply`, `LinkSealed`,
 `RosterNotice`, the roster statements Consent, Recovery, PhraseAdmit, Vouch, Pending,
 LegacyClaim and Removal, and `roster_book::ingest` (new:10-14, 21-26). MATRIX.
- L-06 (destroy replay) holds: a new install always runs a new device id, the first start stamps
 the link time, older orders are refused, and copies within a session are refused by the RAM
 stamp (EF/identity_part2 "Leads"; tests `destroy_refuses_signal_older_than_link_time`,
 `destroy_identity_signature_and_freshness_rules`).
- L-10 holds for unsolicited prompts: "Add this device?" appears only after a hello opened under
 the SPAKE2 keys, one handshake per code (EF/identity_part2 "Leads").
- L-11 holds for phrase-protected identities: the master key alone admits nobody
 (`the_master_key_alone_admits_nobody_once_protected`,
 `authz_a_stolen_backup_is_never_a_member_until_approved`).
- L-04: every Ed25519 check is `verify_strict` (EF/olm "L-04").
- AT-1: every path to the wipe routine, the removal lock and the duress wipe is enumerated with
 its gate; duress has no remote trigger (EF/identity summary, EF/identity_part2 "AT-1").
- C-LOCAL-08 (crash between wipe steps): no finding, the marker is the first fallible step
 (DISP).

**Not examined.** Nothing was built or run in the phase E+F slice; test names were checked to
exist, not to pass at that tree (EF/identity header). No formal model of the roster (PLAN
section 2.8 item 9 and decision 3 defer it; no record that one was built). The harness shares
one process-wide resolver, so device-to-master attribution across processes is not covered
there (CLAUDE.md "Multi-node harness").

#### WP2. DMs, Olm key exchange and sessions, friend requests and accepts, blocklist

**Examined.** `crypto/olm_manager.rs`, the KeyRequest, KeyBundle and Encrypted arms of
`node/swarm.rs`, `node/crypto_handler.rs`, `node/olm_lane.rs`, `node/frame_auth.rs`,
`node/dm_room.rs`, DM fan-out in `node/message_ops.rs`, `node/fetch.rs` and `push_enrich.rs`,
the forwarder as an Olm responder, the Olm tables and RAM caches, vodozemac 0.9.0 and
ed25519-dalek 2.2.0 in the registry. Flows F-20 to F-26, the frame seal on every relay frame and
DM room membership. Attackers P-01, P-03, P-04, P-06. Leads L-02, L-04. Sources: EF/olm,
EV/dm, RC/dm, MATRIX dm (30 rows) and new:1-3.

**How.** Phase B matrix walk and re-check; design A (sealed frames, lanes, DM room names from the
masters' X25519 agreement) with `c24_*` wiretap tests on the mock relay; phase E+F slice (57
STRIDE cells, Olm, X3DH, Double Ratchet and Sesame checklists); mutation passes `tmp_s31_olm`,
`tmp_s33_olm` (19/19) and `tmp_s31_friends` (MUT).

**Found.** HOL-SEC-003 (the relay could open an Olm session as any device), 008, 013, 036 (a
stranger befriended us with an accept), 038, 039, 053 and 054 (relay-stamped sender, replays),
057, 062, 087, 089, 111, 143 (a sync responder made a signed message read as a shorter text),
144, 145, 161. AR-19 (Olm half, closed in session 33 with persisted read marks), AR-30 (fixed in
0.12.1), AR-31 accepted. The 0.13 wave fixed a friend re-add that lost to the removal it
replaced, and persisted the live-frame replay guard (AR-35 item 1).

**Examined, no finding.**
- Matrix `V` rows: one-time key publication (dm:A-DM-06), `SessionAck` (A-DM-08),
 `DirectMessage` (A-DM-13), DM `RemoveReaction` (A-DM-17), `StatusUpdate` (A-DM-22),
 `AutoDownloadPref` (A-DM-26), `frame_auth::open`, the plaintext lane drop and
 `MessageEnvelope::Carried` (new:1-3). MATRIX.
- L-02 (vodozemac non-contributory DH) holds: every non-ephemeral key input is signed and
 verified before session creation on every path (EF/olm "L-02"). Since 0.14 vodozemac
 (0.11.2) refuses non-contributory key agreements itself, and Hollow also refuses a
 PreKey's small-order inner ratchet key, which vodozemac reaches only at the first send.
- L-04 holds: every Ed25519 check is strict, and no signature bytes serve as an id, dedup key or
 replay key (EF/olm "L-04").
- The Olm half of AR-19 matches the code as described (EF/olm "AR-19").

**Not examined.** No formal model of the Olm and device-list layer (PLAN 2.8 item 9). The Olm
library itself was read for L-02 only; its audit is upstream (Least Authority, 2022, PLAN 2.9).

#### WP3. Servers, CRDT authority, roles, MLS groups and subgroups, conferences, joins

**Examined.** CRDT ingest and the fold (`crdt/fold.rs`, `crdt/anchor.rs`, `admit_remote_op`,
`op_allowed`), every `CrdtPayload` variant (60 crdt matrix rows), channel content (21 rows),
server joins and MLS (26 rows); `crypto/mls_manager.rs`, `node/mls_authority.rs`, the MLS
ingress arms of `node/swarm.rs`, the committer, `node/conference.rs`, the CryptoStore actor and
OpenMLS's in-RAM state; openmls 0.9.0, tls_codec 0.5.0 and openmls_basic_credential 0.6.0 in the
registry. Flows F-30 to F-37. Attackers P-01, P-03, P-05, P-06, P-07. Leads L-03, L-08. Sources:
EV/crdt, EV/channel, EV/server_mls, RC (same areas), MATRIX, EF/mls, `audit/design_D_mls_authority.md`,
`audit/design_E_crdt_authority.md`, `audit/design_D1_door_rooms.md`.

**How.** Phase B matrix walk, re-check and rebuild; designs D, E, D1 and the join lock, each
with harness tests that failed first; phase E+F MLS slice (63 STRIDE cells, every RFC 9420 and
RFC 9750 obligation on the application); mutation passes `tmp_s32_crdt`, `tmp_s32_kick`,
`tmp_s31_kick`, `tmp_d1`, `tmp_d3` (31/31), `tmp_s32_conf`, `tmp_s33_conf` (17/17),
`tmp_s33_join` (35/35) (MUT).

**Found.** CRDT and channels: HOL-SEC-004, 009, 010, 012, 014, 015, 018 to 021, 046 to 052
(design E: a joiner took its state from whoever answered, replay past the op window, never-member
backfill), 055, 056, 088, 092 to 095, 097 to 101, 118, 119, 121. MLS: HOL-SEC-017, 041 (Critical:
an MLS seat proved nothing about its holder), 042 to 044, 084, 124, 131 (Welcomes would fail once
a leaf was 84 days old), 132 to 135, 137. Conferences: HOL-SEC-061, 072, 123, 134, 136. Door
rooms and joins: HOL-SEC-091, 092, 121, 127. Accepted: AR-10, 11, 12, 16, 17; AR-25 partly
fixed and AR-27 fixed for all-0.13 groups in 0.13 (AR rows). The 0.13
wave found and fixed: siblings could mint the same CRDT op id (silent divergence, live in 0.12.2),
the state-vector sync lost ops for good (live in 0.12.2), stand-in MLS leaders chosen by the
lowest (grindable) id, and a ring replay that kept a joiner from ever taking its MLS seat; it
also built AR-25 self-update turns and the AR-27 receiver epoch cap (see "Phase G").

**Examined, no finding.**
- Matrix `V` rows (16 crdt, 2 channel): `CrdtOp` over MLS (crdt:A-03), transport facts (0.6),
 `ServerRenamed`, `MessagePinned`, `LabelCreated`, `LabelDeleted`, `LabelAssigned`,
 `LabelUnassigned`, `ChannelGrantSet`, `MemberMuted`, `EmojiAdded`, `EmojiRemoved`,
 `StickerAdded`, `StickerRemoved`, `JoinKeySet`, `JoinLock`; `ChannelSyncRequest` serving
 history (channel:A-CH07) and pin and unpin ingest (A-CH19); `ServerCheckpoint`, `JoinSealed`,
 `MeetingSealed` (new:4, 5, 18-20). MATRIX.
- L-03 (credential validation at every RFC 9420 entry point) holds at Add by KeyPackage frame,
 Add by parked join, Add by meeting knock, adds in a received commit, Update on the commit path,
 every proposal type, external commits, the Welcome tree, the application-message sender and
 catch-up; two gaps were filed (C-MLS-01, C-MLS-03, now HOL-SEC-132, 135). EF/mls "Leads".
- L-08 holds for atomicity (the whole OpenMLS store is one snapshot in one statement, so disk
 never holds a torn group) and for allocation from peer input (`tls_codec` caps preallocation at
 4096 bytes; ratchet, catch-up and cache bounds listed). EF/mls "Leads".
- Info notes, not findings: padding 0, the MLS signer stored with the device secret, past-epoch
 senders classified by certificate, the legacy rebind (AR-35, removal in 0.14), the probe digest
 visible to the relay. EF/mls "Info".

**Not examined.** The phase E+F pass had no slice for CRDT ops, public channels or the
backfill responders: flows F-30, F-34 and F-35 appear in no `phase_ef` file (grep), and TM
section 7 still lists the STRIDE walk as "to do". Their coverage is the phase B matrix (crdt,
channel rows) and design E. In the MLS slice nothing was run; C-MLS-04 rested on OpenMLS source
until its fix; RFC section numbers were cited from memory; the push fetch's single-writer guard
was taken from a code comment; relay behaviour after a kick was taken from AR-16 and design D1,
not re-read (EF/mls "What I could not check"). No formal model.

#### WP4. Relay C++, opcode gates, rings, availability cache, snapshot, auth, kill list

**Examined.** `relay-uws/src` handlers (59 relay matrix rows plus new:27-32 for `auth_hello`,
auth v2, `lock_get`, `lock_put`, `inbox_roster`, `lock_chain`, the door challenge), the restart
snapshot, rings and the offline buffer, fair-share tables, the kill list, the session layer of
resumable sessions, the relay host. Flows F-50 to F-53. Attacker P-01 against clients, and P-03
to P-05 against the relay (strangers with free identities, one or many addresses, carrier NAT,
co-members of a big server). Sources: EV/relay, RC/relay, RC/relay_partB, MATRIX relay,
EF/relay_push, RS-H, RS-B, `audit/design_ID1R_relay_rosters.md`, `audit/design_D1_door_rooms.md`.

**How.** Phase B matrix walk and re-check; a live relay test that drives the real
`ws_handler.cpp` (`test_relay_live`, both builds of the release-day switches, MATRIX "Guard
tests"); relay suites plain and under ASan and UBSan on the VPS before every deploy (the first
sanitized run caught a use-after-free in the kill-list eviction, PLAN session 18); relay mutation
passes `tmp_s32_relay`, `tmp_s33_relay` (21/21 on Linux plus 15/15 with `--mock`),
`tmp_s33_join_relay` (5/5); the resumable-sessions reviews (a hostile test first for every case;
handshake relay mutations 22 of 24 killed, client 3 of 4; bounds 19 of 19); phase H; the 0.13
fuzzing and G2 work.

**Found.** HOL-SEC-028 (Critical: one malformed frame from anyone stopped the relay), 029, 030,
031, 063 to 066, 069 to 071, 078, 091, 096, 126, 127, 128 (High: one join frame crashed the
relay), 164, 165, 170 to 172. Phase H: HOL-SEC-073 (the relay, push sender and forwarder ran as an
account with passwordless sudo), 074, 075. Accepted: AR-01, AR-06, AR-08, AR-14, AR-16, AR-18,
AR-32 (closed in 0.13), AR-36 (partly fixed in 0.13). The 0.13 wave found a raw NUL in client JSON
(Low), held bytes that could exhaust the box's memory, and closed the four 0.11 compatibility
switches (see "Phase G").

**Examined, no finding.**
- Matrix `V` rows (17): JSON `leave`, `subscribe`, push token register and unregister,
 `set_push_prefs`, `set_offline_buffer`, `get_turn_credentials`, binary 0x02, opcodes 0x00,
 0x01 and unknown ones, self-hosted license keys, the HTTP endpoints, the restart snapshot,
 client events Connected, LeftRoom and the room budget events, the door challenge and
 `DoorStatus`; plus new:27-32 (auth v2, lock get and put, `inbox_roster`, the lock chain
 reply, the auth challenge). MATRIX.
- Resumable sessions, bounds (RS-B "Attacks examined"): ring floods evict only the flooder (1.1);
 tombstones and gap accounting against a model under 60,000 random operations (1.2); frames
 larger than a ring (1.3); the `OfflineIndex` buffer address reuse with every exit path
 enumerated (3); per-IP grace slots (4.1); table-cap eviction order (4.2); IPv4 and IPv6 /48
 shares and v4-mapped addresses (4.3); snapshot v9 records, truncation and the table cap on
 restore (6.1-6.4); drain on SIGTERM (7); wrong acks (8.2); `end` in a loop (8.4); pushes during
 grace (9).
- Resumable sessions, handshake (RS-H): session ids compared in constant time and drawn from
 libsodium's CSPRNG; ownership on resume needs a current roster record; a door moved during
 grace is judged by the session's own door nonce; after a restart every locked room needs a
 fresh proof; kill signals come first; nothing about sessions is logged; client JSON only
 through `client_json::parse` and pre-auth frames only through `parse_auth_frame`.
- L-09 holds as AR-01 (EF/relay_push "Leads").
- The 0.13 fuzzing found no memory-safety or undefined-behaviour report in relay code in about
 1.36 billion executions over nine targets (commit `22116aa5`).

**Not examined.** The harness does not run the relay C++ (CLAUDE.md "Multi-node harness"); relay
logic is covered by its own suites. No penetration test of the deployed box: the phase E+F slice
did not log into production, so coturn's live `/etc/turnserver.conf` and kdump were taken from the
repo (EF/relay_push "Could not check"); `check-host.sh` is the box check (CLAUDE.md).
Uncovered C++ judge rules after the 0.13 mutation pass: the plan pricing of `lock_put` junk
proofs and of a non-member leave (survivors C6, C9), owed before the breaker's enforce
switch. uWebSockets itself was not reviewed (it is on OSS-Fuzz, PLAN 2.8 item 6).

#### WP5. Updater, manifest signing, release pipeline, flatpak repo

**Examined.** `api/updater.rs`, the updater, news and status providers and widgets, the generated
update and relaunch scripts, the update host, CDN and flatpak repo, flows F-70 to F-73, the
release scripts, the installers (Inno, APK, Linux tarball and flatpak, macOS) and
`.github/workflows`. Attacker P-10 (hostile update host, CDN, flatpak repo, network path or a PR
author). Claims C-33, C-34. Source: EF/distribution (38 STRIDE cells, TUF attack list, SLSA).

**How.** One read-only phase E+F slice; fixes with tests (HOL-SEC-146, 147); feeds signed in
0.12.2 (CLAUDE.md "release feeds are signed").

**Found.** HOL-SEC-146 (links someone else chose opened with any scheme), 147 (news posts fetched
remote images; a manifest version reached file names and update scripts). Accepted: AR-21 (no
manifest expiry, no OS code-signature check), AR-22 (Android release key), AR-35 item 7 (no build
provenance; SLSA L1 provenance script added in 0.13, commit `46898ff4`, unsigned).

**Examined, no finding.** The manifest is verified with `verify_strict` against a baked-in key
before Dart sees a byte; every download is SHA-256-pinned against the signed manifest; non-https
is refused; only a strictly newer `latest` reads as an update. The committed historical manifests
verify under the current key, so they could serve a freeze but not a forgery (EF/distribution
"Summary", "Notes for the lead").

**Not examined.** The `hollow://` feed link was traced statically, not driven at runtime; no
hostile signing key was minted to drive the Windows `update.bat`; the flatpak GPG enforcement and
the Android certificate were confirmed from code and memory, not re-run (EF/distribution "Notes
for the lead"). The self-hosted relay setup wizard and its signed `relay.json` feed (commit
`41080e0d`, inside the scope commit) have no audit or hostile-review record in the sources read;
the commit message notes the first real `relay.json` publish still waits for approval.
Since then (2026-11-07, 0.14) the wizard had its own hostile review, which filed HOL-SEC-196
to 199, and one fix round (3d62ce35); those finding files and requirements R-RS-09 to
R-RS-11 are its record.

#### WP6. Push, FCM, UnifiedPush, iOS NSE, channel push

**Examined.** The push sidecar (`push-sidecar/index.js`, `unifiedpush.js`, `fcm.js`), the push
extension (Android background isolate, UnifiedPush entry, iOS `NotificationService.swift` with
`push_enrich.rs`, `node/fetch.rs`, the iOS hints cache), channel push (0x09), push prefs and
tokens on the relay. Flows F-36, F-53, F-60. Attackers P-01, P-11. Sources: EF/relay_push (79
STRIDE cells across relay and push, LINDDUN GO "relay (P-01) and push providers (P-11)"),
EV/transport, RC/transport, MATRIX transport (24 rows).

**How.** Phase B matrix walk (transport, push fetch); phase E+F slice with LINDDUN GO; the
0.12.2 sealed-wake work (AR-26 row); fleet and phone runs.

**Found.** HOL-SEC-035 (the push path ignored blocks, key changes, mentions and the wake's
sender), 059, 086, 107, 155, 156, 158, 160. AR-26 (wake payloads readable by Google and Apple)
closed in 0.12.2 by RFC 8291 sealing; AR-33 (Firebase fallback, lock-screen previews) partly
fixed in 0.12.1.

**Examined, no finding.** Matrix `V` rows: what the fetch node does not handle (device lists,
CRDT, KeyRequest, friend flows, syncs, channel edits; transport:A-T-NF), `GossipCrdtOp` over a
data channel (A-T14), frames that bypass `handle_incoming_request` (A-T21). The K3 deferral still
matches the code: Android names nobody for an unknown sender
(`authz_an_empty_wake_names_only_a_sender_we_know`). F-53 holds (push token registration);
F-50 answered (inbox rooms show owners only, D1 hides locked rooms, DM rooms are HMAC names).
AR-14, AR-16 and AR-18 unchanged by the slice. EF/relay_push "Leads".

**Not examined.** The iOS stranger-wake suppression waits for Apple's notification filtering
entitlement (requested 2026-09-27): matrix rows transport:A-T10, relay:A-22 and relay:A-24 stay
DEFERRED (MATRIX "Still open after phase B", MEMORY.md). `web-push` 3.6.7 internals were not in
the tree; iOS backup inclusion of the App Group needed a device (EF/relay_push "Could not
check"). The push parsers in `fetch.rs`, `push_enrich.rs` and the sidecar's `parseToken` are
listed as fuzz targets and were not fuzzed (EF/relay_push "Fuzz targets").

#### WP7. Files, at-rest encryption, asset rail, `.hollowpack`, support credentials, link previews

**Examined.** File, vault, share, asset, preview and credential handlers in the Rust core; HFE1
content files at rest; ffmpeg as a helper; the Skia image codec; third-party fetchers (FxEmbed,
TikTok, Klipy, FFZ, IGDB proxies); the shop's Ko-fi webhook and redeem path. Flows F-80 to F-86.
Attackers P-03 to P-05, P-10, P-12. Sources: EV/files, RC/files, MATRIX files (35 rows),
EF/files (31 STRIDE cells; phase B authorisation rows cited, not redone).

**How.** Phase B matrix walk and re-check; design A item A-D2 (self-certifying file ids,
`node/file_commit.rs`); phase E+F slice; mutation passes `tmp_s31_vault`, `tmp_s31_dartfile`,
`tmp_s32_files` (MUT); the 0.13 image check with its own fuzz target.

**Found.** HOL-SEC-022 to 027, 060 (any holder could answer for a file with other bytes), 067,
085, 102 to 106, 116, 117, 122, 148 (link previews fetched loopback and LAN addresses on the
sender), 149 (ffmpeg decoded received media with no tap), 150 (location metadata in sent media),
151, 163 (iOS save let a sender's file name replace sandbox files). Accepted: AR-05, AR-06,
AR-13, AR-20 (closed in 0.15.3), AR-23, AR-35 (share manifest, fixed in 0.13); AR-28 closed in 0.13. The 0.13
image-check track found a panic in `image-webp` 0.2.4 that reached the event loop through a
stranger's friend-request thumbnail (see "Phase G").

**Examined, no finding.**
- Matrix `V` rows: `FileRequest` serving key and bytes (files:A-F3), `FileUnavailable` (A-F4),
 `RecoveryShardReceived` (A-R5), `ShareManifestRequest` (A-S1), `ShareChunkRequest` and
 `ShareChunkResponse` (A-S4, A-S5), `EmoteAssets` (A-E2). MATRIX.
- F-86, the HOL-SEC-002 variant search: no file, share or vault key is ever sent where the relay
 can read it (EF/files "F-86").
- The embed and GIF proxy bases are user-configured, https-only with a host; showcase fetches
 are host-pinned to the Hollow CDN; vault paths sanitise server and shard ids before any join
 (EF/files "Notes / non-findings").
- The at-rest half of L-12 (E-12) holds (EF/files "Leads").

**Not examined.** Of the seven fuzz targets EF/files ranks, only the pure-Rust image check got
one in 0.13; the bundled ffmpeg parsers, Skia's codec, `hollowpack::verify_pack`, libwebp via
`webp_animation`, the `image` crate decoders behind `load_bounded`, `vault/erasure.rs::unpack_shard`
and `link_preview::parse_og_metadata` were not fuzzed (EF/files "Phase-G fuzz targets"). Skia
still decodes an image after the Rust check passes it; the check bounds what reaches Skia, it
does not replace Skia's decoder (commit `a7263f6b`).

#### WP8. Local, SQLCipher, keystore, app lock, logs, deep links, clipboard, notifications

**Examined.** The Flutter UI, the Rust core at process level and the push extensions; stores
E-10 to E-14; flows F-90 to F-96 (FFI, core to storage, the loopback media server, deep links,
notifications, clipboard and screenshots, support logs, helper processes); boundaries TB-4,
TB-8, TB-9. Attacker P-09 (a device holder, a disk copy, another local process or OS user, a web
page or app handing Hollow a link), P-11 (Apple holding an OS backup). Checklist OWASP MASVS v2
L2. Leads L-07, L-12. Source: EF/local (58 STRIDE cells, 40 requirements).

**How.** One read-only phase E+F slice; fixes with tests; the 0.12.2 hardware-wrapped App Lock
(AR-24 row); App Lock and wipe journeys on the fleet and iOS.

**Found.** HOL-SEC-129 (archive and backup extraction wrote outside Hollow's folders), 155 (App
Lock showed notification content and a reply box; a link opened above the lock), 156 (a wipe left
files, log lines and the push registration), 157, 158 (iOS backups carried data and keys; the
phrase in screenshots and the clipboard), 159 (short PINs and backup passphrases), 163. AR-24
(narrowed in 0.12.2), AR-33, AR-04.

**Examined, no finding.** No authorisation decision lives only in Dart (C-LOCAL-14); helper
process arguments are not built from remote input (C-LOCAL-15); Android backup and device
transfer are off (C-LOCAL-16); no remote-triggered panic in the local parsers walked
(C-LOCAL-21); the wipe marker resumes safely (C-LOCAL-08); L-12 holds, the loopback server's four
gates are sound, with two Info residuals (C-LOCAL-12, -13). EF/local, DISP.

**Not examined.** Runtime mobile behaviour (whether the deep-link confirm paints above the mobile
lock cover, the iOS app-switcher snapshot, the App Group backup default) was read in source only;
no test was run in the slice (EF/local "What I could not check"). There is still no hardware
attempt counter for the App Lock PIN, by platform design (AR-24).

#### WP9. Media, SFrame keys and nonces, forwarder lane, call signalling

**Examined.** Media signalling (`node/voice_handler.rs`, `node/call_book.rs`, the CallSignal and
VoiceChannel arms, the Dart call and voice providers), the SFrame layer (`frame_cryptor_service.dart`
over libwebrtc's FrameCryptor and key provider), the standalone and embedded media forwarder,
`screen_audio_capturer` and ffmpeg on peer media, SFrame key material in RAM, TURN. The libwebrtc
frame cryptor was read in the desktop build tree (webrtc-sdk m144, our two patches leave it
unmodified) and cross-checked against the `m144_release` head. Attackers P-01, P-05, P-06, P-10.
Leads L-01. Sources: EF/media (46 STRIDE cells, RFC 9605 checklist), EV/media, RC/media, MATRIX
media (16 rows).

**How.** Phase B matrix walk; phase E+F slice; mutation pass `tmp_s32_media` (MUT); voice and
call fleet runs (mixed iPhone and Android calls).

**Found.** HOL-SEC-016, 037, 040, 045, 058, 090, 108, 109, 110, 120, 126 (anyone could see who
used a media forwarder), 138 (a kicked member stayed in the voice call), 139 (undecryptable
frames pinned a receiver's CPU), 140 (a share passed the forwarder before encryption), 141 (the
Share lane leaked IP addresses with Always relay on), 142. Accepted: AR-03 (members can forge
each other's frames, RFC 9605 7.2), AR-14, AR-35 (1:1 camera video and gossip-forwarded audio
carried no SFrame layer, only DTLS-SRTP, at the 0.13 close; 0.14 added SFrame to both, and
gossip forwarding ships off).

**Examined, no finding.**
- L-01 (SFrame nonce uniqueness): SAFE, no fix required (EF/media "L-01").
- AR-03: the code allows less than the accepted risk says (mesh attribution is per connection,
 so forging needs a forwarding role) (EF/media "Summary").
- Matrix `V` rows: plaintext `Call*` refused (media:A-MED-02), `fwd_*` at an embedded forwarder
 (A-MED-10), client-bound forwarder answers (A-MED-11). MATRIX.
- Info observations I-1 to I-6 (no candidate): forwarder replay and header visibility, an SQLCipher
 open on the event loop, two upstream libwebrtc traps, helpers parse peer media unsandboxed, TURN
 credentials are a shared bearer token, a dead IV seed (harmless under L-01) (EF/media "Info").

**Not examined.** Nothing was built or run in the slice; the CPU cost was computed, not measured;
the mobile libwebrtc binaries (Android 144.7559.01, iOS and macOS 144.7559.09) were not
source-verified file by file; str0m's VP8 descriptor parser and the shipped ffmpeg were not
reviewed; coturn's config came from the repo (EF/media "What I could not check"). The forked
`flutter_webrtc` and our patched libwebrtc build were examined only for the frame cryptor, and
`screen_audio_capturer` was not fuzzed. The multi-node harness does not cover media or native code
(CLAUDE.md).

#### Cross-cutting designs

These designs closed whole candidate classes rather than single rows. Each design file states
its rules and residuals; the plan's state of play records the sessions.

| Design | Examined | Result | Source |
|---|---|---|---|
| D, MLS leaf authority | Leaf credentials, commit and Welcome judging, fork repair | HOL-SEC-041 to 045; residual AR-27 | `audit/design_D_mls_authority.md`, PLAN session 8 |
| E, CRDT state authority | Anchors, the HLC fold, membership records | HOL-SEC-046 to 052; AR-10 to AR-12 | `audit/design_E_crdt_authority.md`, PLAN session 9 |
| A, frame authority | Every message type's lane, sealing, replay rules; five inventories (`design_A_inventory/`) | HOL-SEC-053 to 062, 072; claim C-24 reworded | `audit/design_A_frame_authority.md`, PLAN sessions 10-17 |
| Join lock | Door and change keys, answers judged against a later lock read | Relay half deployed 2026-09-29 | PLAN session 16 |
| ID-1 | The phrase as root, the roster, SPAKE2 linking | HOL-SEC-002, 076, 077; AR-02 closed, AR-15 | `audit/design_ID1_identity_authority.md`, PLAN sessions 20-22 |
| ID-1R | The relay folds rosters, owner-only inboxes | HOL-SEC-078 to 082 | `audit/design_ID1R_relay_rosters.md`, PLAN sessions 25-26 |
| D1, door-proof rooms | Server rooms visible only to door provers | HOL-SEC-091, 127; AR-16 | `audit/design_D1_door_rooms.md` |
| G, MLS turns (0.13) | Self-update cadence and the receiver epoch rule | AR-25 partly fixed, AR-27 fixed for all-0.13 groups | `audit/design_G_mls_turns.md` (archived design; code and wiki `security_write_gates` section 48 win) |
| G, standing (0.13) | A stand-in MLS authority nobody can grind | Built with review changes | `audit/design_G_standing.md` (wiki section 51) |
| G2, circuit breaker (0.13) | Per-session work budgets, shipped in shadow | Enforce switch in 0.14 | `audit/design_G2_breaker.md` (wiki section 52) |

#### Phase G, the 0.13 wave (2026-10-22 to 10-24)

Each track went through a design review where needed, a hostile code review, a fix round,
mutations, the full Rust suite on the PC and a fleet run. Merged-tree results on
`c4e2f7f5`: Rust nextest 2749 of 2758 (7 keystore tests that fail over ssh, 2 load flakes
passing alone), Flutter 2767 with 0 failures, analyze 0 errors, Windows fleet 28 of 28,
every iOS phone scenario and the mixed iPhone and Android pass 10 of 10 in both roles.
`41080e0d` changes no relay C++ or relay test file. The
whole 0.13 relay was deployed on 2026-10-23.

| Track | Examined | Found | Examined, no finding or judged sound | Source |
|---|---|---|---|---|
| Relay fuzzing | `parse_auth_frame`, the binary opcode parsers (moved into `binary_frame.h`), client JSON, `ring_auth`, join-lock links, rosters, kill orders, the snapshot codec, crypto inputs: nine libFuzzer targets with ASan and UBSan | Low: client JSON with a raw NUL was judged as a different value than the client's serde reads; now refused, with regression inputs | About 1.36 billion executions, no memory-safety or UB report in relay code; the parser extraction is byte-identical to the old inline code (exhaustive test up to 9 bytes), no membership gate moved | commit `22116aa5` |
| Image check (AR-28) | Every peer image path into Flutter: rail blobs, attachments, profile stills, push avatars, server icons, guest events, overlay and showcase images, sticker import | A crafted WebP in a stranger's friend-request thumbnail panicked `image-webp` 0.2.4 during re-encoding and ended the event loop task (remote crash in 0.12.2). The new `image_check` cargo-fuzz target also hit an `image-webp` panic (`yuv.rs`), which the check now counts as a refusal | HEIC and AVIF never drawn as images (they stay file cards); 34 of 35 mutations killed, the last a double layer | commit `a7263f6b` |
| HLC lanes | CRDT op ids across sibling devices | Siblings could mint the same op id, so replicas diverged for good (live in 0.12.2) | 15 of 15 mutations, round 2 20 of 20 | commit `6b612cb0` |
| Range-digest sync | Op sync between members | The state vector lost an author's older ops for good (live in 0.12.2); receivers re-forwarded ops N x (N-1) times. Review: an unchecked digest range let a member freeze the event loop (fixed before merge) | 20 of 20 mutations | commit `98b4d842` |
| Presence digest and cap | Peer discovery every 30 s, member cap | A cost, not a security bug: one discovery round at 5k members took 30.4 s of relay CPU and 4.13 GB (now 1.02 s, 1.71 MB); servers admit at most 512 identities | Rust mutations 14 of 15 (one redundant), relay 9 of 9 | commit `70f7f10e` |
| MLS cost | Past-epoch window, whole-store saves | Review: the committer's past copy kept a staged commit's secrets (fixed before merge) | 32 of 32 mutations after the fix round | commit `f6e04a02` |
| AR-25 and AR-27 | Self-update turns, receiver epoch cap | Several review HIGHs in the design and the code (tally parsing, KeyPackage planting), fixed before merge | Voice fleet with SFrame key per epoch: zero heal or decrypt failures | commit `af7196db` |
| Switches removal | The four 0.11 relay compatibility switches | Code deleted; seven live refusal tests fail on the old relay | VPS plain and SAN green | commit `6265b545` |
| AR-32 and AR-36 | TURN reach to the relay host, the report key on disk, public stats, grace-slot takeovers, mailbox re-reads | AR-32 closed; AR-36 partly fixed | Item 7 (members only for changed rooms) judged unsafe to build: presence frames are uncounted, so the relay cannot know what reached a dying socket; kept accepted. Relay mutations 26 of 27 (one equivalent), TURN lock 18 of 18 | commit `5cd8e92f` |
| Roster leftovers | Removals carried inside DMs, push-stored removals, sibling echo hold, new-device alert | Review: a cross-identity un-revoke (a device id's revoked flag followed whichever roster saved last); fixed in `10dac6d6` | 39 of 41 mutations, fix round 17 of 18 | commits `24eeed19`, `10dac6d6` |
| Message-store pool | SQLCipher opens on the event loop | Same-millisecond seals made a receiver treat a second link card as a replay; a send to our own device took a room the sibling had left | 13 of 13, then 7 of 7 mutations | commit `5d5d9116` |
| AR-35 | Replay guard across restarts, share manifests, archive format 2, provenance | A share manifest's size was not tied to its chunk count (sparse file reported complete) | 27 of 27 mutations; residuals in the AR-35 row | commit `46898ff4` |
| Ring bucket | Ring replay against per-sender receive buckets | A busy channel's ring replay starved the owner's direct frames, so a joiner never took its MLS seat (live in 0.12.2) | 6 of 6, then 8 of 8 mutations | commit `892f0dcc` |
| Sync cost | Channel history asks and page queries | Opening a channel asked every member device; per-page cost grew with history; review: an unsolicited page kept every ask alive (fixed) | 21 of 21 mutations after the fix round | commit `e87391e0` |
| OOM send budget and G2 breaker | Bytes uWebSockets holds past backpressure; per-session work | Held frames could take several GB and an OOM kill loses the snapshot; reviews found a malformed-message crash path, a per-payer table that grew without bound and an O(members x links) stall in the new code, all fixed before merge | Honest fleet peaks small (119 frames/s, 7 joins, 36 verifies); enforced-mode fleet runs showed 0 honest trips, a flood tripped; VPS plain and SAN 46 of 46, 0 sanitizer output; relay mutations 29 of 32, survivor S7 argued sound, C6 and C9 not equivalent (tests owed) | commit `986a4d75` |
| Stand-in authority | Who leads an MLS group while the owner is away | Leaders were the lowest master id by string sort, which anyone can grind | 12 of 12 mutations; Windows fleet a, b, c pass; a PC test failure proved to be a test race | commit `eb7ed684` |
| Removed device in a room | A device removed while connecting | It never learned its removal until its next connect | 5 of 5 mutations | commit `60438a4a` |
| Friend re-add | Re-add after a removal | A re-add made shortly after a removal could be undone (wall-clock stamp older than the removal's seal) | 21 of 21 mutations; a reviewer's frame-time rule was rejected (per-copy seals, behind clocks) | commit `c4e2f7f5` |
| G1 rerun | Join, message, reconnect, leave and kick, idle, MLS and relay costs on the merged tree | One regression risk: the digest ask fell back to the full vector under load (fixed in `fbd2b957`); cap stays 512 identities | Leave and kick 34x fewer frames, reconnect sync requests 15x smaller, idle 15x less, MLS 100x faster at 1k; three timing results marked void or unexplained (SCALE 8.5) | SCALE 8.1-8.7 |
| Storage measurement | DB size per message, first sync of a new member | Channel-open asks fanned to every member device; per-page cost was quadratic; a `UNIQUE(...,text)` index drops an identical same-millisecond message with a different id (0.14) | 1.7 KB per message, first sync takes the whole history | - |

Fixed in the same commit, not a separate finding: `announce_door_change` sent presence to the device's
own fetch sockets; since `986a4d75` it skips fetch and guest sockets
(`relay-uws/src/ws_handler.cpp`, the `!d->is_fetch` check in that function).

#### The 0.14 work (2026-10-31 to 2026-11-15)

Each 0.14 track went through a design review where needed, a hostile code review, one fix
round, a mutation pass, the full Rust suite on the PC and, where it changed behaviour, a
fleet run. What it examined and found:

| Work | Examined | Found | Source |
|---|---|---|---|
| macOS app review | The installed app's library search paths, its signature and the keychain item that holds the identity key | HOL-SEC-187; the fix proven by hand on a notarized build | `HOL_SEC_187_KEYCHAIN_DESIGN.md`, finding HOL-SEC-187 |
| Track reviews | Device proof, checkpoint coverage, the join lock bound to devices, hidden senders, stranger bounds, received-voice volume, the relay denylist and limits | HOL-SEC-188 to 193, 195, 203, 204; AR-37, AR-38, AR-40 to AR-43 | `DEVICE_PROOF_DESIGN.md`, `CHECKPOINT_COVERAGE_DESIGN.md`, the finding files |
| Setup wizard review | Take over, rollback, removal, certbot | HOL-SEC-196 to 199 | commit `3d62ce35`, R-RS-09 to R-RS-11 |
| STRIDE slices | Server state, public channels, history sync (flows F-30, F-34, F-35) | HOL-SEC-194; AR-17 extended, AR-45, AR-46 | `audit/phase_ef/crdt.md`, `public_channels.md`, `backfill.md` |
| Rust fuzzing | 23 cargo-fuzz targets: wire parsers, ingest folds, zips, pushes, peer images | HOL-SEC-202 | commit `82df7694` |
| Dependency upgrades | vodozemac 0.11.2 and the Olm and MLS saves around it, the zip and SQLCipher updates and the archives they open | HOL-SEC-200, 201, 205, 206; AR-44 | commits `a6cdf8c4`, `bc2c4bdc`, `89d3a85d` |
| Requirements | Every security rule: where it is enforced, which test proves it | R-RB-02 without a dedicated test, one planned guard (section 6.2) | `audit/requirements.md` |

#### The 0.14 patch releases (2026-11-16 to 2026-11-24)

Each patch track went through a hostile code review and one fix round, its targeted tests
and the full Rust suite, and a fleet run where it changed behaviour.

| Work | Examined | Found | Source |
|---|---|---|---|
| Rejoin asks and Linux toasts (0.14.1) | The leave a rejoin's ask follows; what a toast hands the notification server | HOL-SEC-207, 208 | the finding files, R-PU-05 |
| A server's home relay (0.14.2, issue #151) | Which relay a server lives on, and what a member elsewhere may send for it | HOL-SEC-211 | `MULTI_RELAY_CLIENT_PLAN.md` section 13, R-CR-18 |
| Relay setup and access keys (0.14.2, 0.14.3, issue #153) | Host checks on other systems and locales, TURN after an address change, access-key seats and an unreadable key file | HOL-SEC-212 to 214, 219, 220, 226 | R-RS-08, R-RS-21, R-RS-22, R-RS-25 |
| Push fetch (0.14.2) | What a background fetch reads and what the app still gets afterwards | HOL-SEC-244, 248, 249 | R-PU-07, R-PU-08, R-CH-14 |
| Phrase restore and recovery (0.14.3) | The Welcome restore, the lost-device settling, recovery holds and the owner's way back into owned servers | HOL-SEC-215 to 218, 221 to 225, 227, 229 to 232 | `PHRASE_RESTORE_DESIGN.md`, `PHRASE_RESTORE_F5_OWNER_REENTRY.md` |
| Own-device carries (0.14.3) | A change sent to every device of our own identity | HOL-SEC-228 | R-CH-13 |
| Send-side metadata strip (0.14.3) | What the strip costs on a crafted file, and what it leaves | HOL-SEC-267 to 269, 301 to 309 | R-RB-03 to R-RB-05, R-AR-11 |

#### 0.14.4 (2026-11-25 to 2026-12-04)

Each track went through a hostile code review and one fix round, its targeted tests and
the full Rust suite, and a fleet run where it changed behaviour.

| Work | Examined | Found | Source |
|---|---|---|---|
| Exports | Two database exports at once | HOL-SEC-233 | R-AR-12 |
| Recovery hold follow-ups | What a member hands out while the owner's restore waits, and which invite keys still admit | HOL-SEC-234, 235 | R-CR-10 |
| Key exchange reach | Whom a node keys without being asked | HOL-SEC-236 | R-E2-15 |
| Outside report claims | Who learns a member's address; the updater | HOL-SEC-237, 238 | R-ME-08, R-DI-10 |
| Native media and calls (issues #166, #176) | Renderer lifetimes, the ICE server array, media sections in an offer, camera SFrame | HOL-SEC-239, 273, 274, 276 | R-ME-09 to R-ME-11, R-ME-13 |
| Hollow Share removal | File size caps on every path once 34 MB is the most anything sends | HOL-SEC-270 | R-AR-13 |
| Joins | A parked ask its joiner gave up | HOL-SEC-271 | R-CR-20 |
| Public channel removal | Channel ingest for a server with no local state | HOL-SEC-272 | R-CH-02 |
| Issue wave (#174) | Access labels after a delete | HOL-SEC-275 | R-CH-25 |
| Metadata strip coverage | File types the strip never listed | HOL-SEC-277, 278 | R-AR-11 |

#### 0.15.0 (2026-11-20 to 2026-12-10)

Each track went through a design review where it changed a protocol, a hostile code review
and one fix round, its targeted tests and the full Rust suite, and a fleet run where it
changed behaviour.

| Work | Examined | Found | Source |
|---|---|---|---|
| History sync | Page size, rows with no id, signatures on held copies, backfill from removed keys, changes missed live, what a sync page costs | HOL-SEC-240 to 243, 245, 246, 255, 257, 259 | R-RB-06, R-CH-04, R-CH-12, R-CH-15, R-CH-17, R-CH-20, R-E2-04 |
| DM catch-up | Changes to direct messages missed live, reaction removals, file cards, message ids | HOL-SEC-247, 250 to 253 | R-CH-20, R-CH-21 |
| Local media server | What the loopback server serves, Keep & Seed paths | HOL-SEC-254, 256 | R-E2-07 |
| Server state growth | Every part of server state a member can grow | HOL-SEC-258, 260 to 266 | R-CR-01, R-CR-03, R-CR-06, R-CR-19 to R-CR-34, R-CH-25 |
| Retire windows (AR-41) | A server's first checkpoint, a late retire | HOL-SEC-279, 280 | R-CH-12 |
| MLS leaders and forks | KeyPackage requests to a leader, the commit cache | HOL-SEC-209, 281 | R-E2-11, R-E2-12, R-E2-16 |
| Relay | Join-lock links without a device proof | HOL-SEC-210 | R-RS-06 |
| Relay pacing | The client pacer against the relay's charge | HOL-SEC-282, 284 | R-RS-27 |
| Joins and the owner's restore | The 18+ answer to a joining phone, a dropped member's standing, the restore's witness check | HOL-SEC-285, 286, 288 | R-CH-13, R-CR-12, R-CR-19, R-CR-35 |
| Message ids | Who a message id names | HOL-SEC-300 | R-CH-22, R-CH-26, R-AR-08 |
| Metadata strip | Unlisted names, damaged sound movies, unknown JPEG blocks, HEIF image sequences | HOL-SEC-283, 287, 289, 310 | R-AR-11, R-RB-04 |

#### 0.15.1 (2026-12-11 to 2026-12-13)

Each track went through a hostile code review and one fix round, its targeted tests and
the full suites, and a fleet run where it changed behaviour.

| Work | Examined | Found | Source |
|---|---|---|---|
| DM call screen shares | Which share legs of a DM call carry SFrame, and what a media rebuild leaves | HOL-SEC-290 | R-ME-01 |
| Owner recovery holds | A member's own floor mark when it wrote nothing in the server | HOL-SEC-291 | R-CR-14 |
| iPhone screen shares | What the darwin log sink forwards | HOL-SEC-292 | R-ME-16 |

#### 0.15.2 (2026-12-14 to 2026-12-17)

Each track went through a hostile code review and one fix round, its targeted tests and
the full suites.

| Work | Examined | Found | Source |
|---|---|---|---|
| Mentions and push | Which name of a person a post carries, and who it mentions | HOL-SEC-293 | R-CH-28 |
| WebRTC plugin, Mac and iPhone | Data channel closes and the event sinks other threads read, after a Mac crash report | HOL-SEC-294 | R-ME-17 |
| Push channel banners | Which posts and channel names a push fetch may show | HOL-SEC-295 | R-PU-14 |
| WebRTC plugin, Windows and Linux | The channel, stream and track maps across threads | HOL-SEC-296 | R-ME-18 |
| Saving vaulted files | What opens and what is decrypted while the app is locked | HOL-SEC-297 | R-AR-17 |

#### 0.15.3 (2026-12-18 to 2026-12-25)

| Work | Examined | Found | Source |
|---|---|---|---|
| Opt-in channels | Who may open a channel to every member, and what the app says first | HOL-SEC-314 | R-CH-29 |
| Split view | Whose channel list an edit in the right pane reads and writes | HOL-SEC-317 | R-CH-31 |
| WebRTC m150 and share sound | What every connection receives and plays, and under which name | HOL-SEC-311, 313 | R-ME-04, R-ME-20 |
| Direct calls | Which signals a ringing call takes, and what each way of ending closes | HOL-SEC-312, 315 | R-ME-21 |
| Voice rooms and meetings | Which key a room takes, who hears a join answered | HOL-SEC-316, 320 | R-ME-14, R-ME-23 |
| Screen shares | Who supplies a forwarder, the seal of each connection, what Stop sharing leaves | HOL-SEC-322 to 324 | R-ME-01, R-ME-06, R-ME-19 |
| Vault and files | Numbers a member writes into the vault, copies made for sending, whose manifest counts | HOL-SEC-318, 319, 321, 328 | R-RB-10, R-RB-11, R-AR-16, R-AR-20, R-AR-21 |
| Phone picks and exports | What a pick or an export leaves on the phone, what opens over the lock | HOL-SEC-325, 326 | R-AR-17, R-AR-18 |
| Archive viewer | Where an imported archive's files are unpacked and for how long, what reaches a decoder | HOL-SEC-327, 330 | R-AR-19 |
| WebRTC library, Windows and Linux | What the library's callbacks change while the plugin reads it | HOL-SEC-329 | R-ME-18 |

#### 0.16.0 (2026-11-21 to 2027-01-01)

Each track went through a hostile code review and one fix round and its targeted tests. The work
on lost devices had three reviews.

| Work | Examined | Found | Source |
|---|---|---|---|
| Relay client floor | What a refused old app still has to hear | HOL-SEC-298 | R-RS-24 |
| Metadata strip | Recording dates in sound files, and the clean that streams large files | HOL-SEC-299 | R-AR-11 |
| Camera in calls and rooms | Every path that puts our camera on a connection, and whether its frames are sealed first | HOL-SEC-331 | R-ME-13 |
| Microphone in calls and rooms | Every path that puts our microphone on a connection, before the key too, and what follows a failed seal | HOL-SEC-332 | R-ME-28 |
| Mute and push-to-talk while the microphone is switched | Which audio tracks a mute reaches during a switch, in a call and in a room | HOL-SEC-333 | R-ME-28 |
| Background blur of the camera, and what a press on Camera does | Every way a clear picture could leave the camera while blur is on, on five platforms, and what a press means when it has to wait | HOL-SEC-334 | R-ME-27, R-ME-29 |
| An owner's lost devices | Who decides what a lost, removed or made-up device did, for how long that holds, and which invite key admits meanwhile | HOL-SEC-338 to 340, 342, 345 to 347 | R-CR-13, R-CR-14 |
| Files of deleted posts, vault pieces | Who still gets a file after its post is deleted, and what leaves for a refused server | HOL-SEC-341 | R-CH-09, R-AR-20, R-RS-13 |
| Device ids from peers | What decoding an id costs before anything about it is checked | HOL-SEC-344 | R-AR-23 |
| Join lock | Whether a move the lock owes survives a stop, and what keeps one open for ever | HOL-SEC-335, 336 | R-RS-06 |
| Rush of channel posts | What a device drops past its rate, and whether anybody asks for it again | HOL-SEC-337 | R-CH-33 |
| Saves and power cuts | What a finished save means on each platform, and what leaves on the strength of it | HOL-SEC-343 | R-E2-03 |
| Sounds on Windows | Who still holds a player that goes away while its sound loads, and what bytes that are no sound do | HOL-SEC-348, 349 | R-ME-31 |
| Storage boxes | Who may write to a box, what it learns, what a friend's box can do to the app | R-0.16.0-01 | R-SN-01 to R-SN-36, R-E2-13 |

#### Exit criteria against the record

| Criterion (PLAN section 6) | State in the record |
|---|---|
| Every DFD element walked through its STRIDE cells; LINDDUN GO on relay and push | 443 cells in eight phase E+F slices; LINDDUN GO done in EF/relay_push. Flows F-30, F-34, F-35 (CRDT ops, public channels, backfill responders) had no E+F slice at the 0.13 close; 0.14 wrote them (`audit/phase_ef/crdt.md`, `public_channels.md`, `backfill.md`) |
| Every matrix row has verified code evidence and an `authz_*` test per wrong principal | 346 rows, 0 OPEN, 3 DEFERRED (K3), every row with a guard test column. Most rows are agent-verified with mechanically checked citations; the lead re-read OPEN rows and ten sampled FIXED rows (MATRIX). Per-principal completeness is not recorded per row |
| Every requirement traces to a test | Requirements exist per slice (R-IDENTITY, R-OLM, R-MLS, R-RP, R-DIST, R-FILES, R-LOCAL, R-MEDIA), written at `aa104d48` with some NOT MET at the time. At the 0.13 close there was no consolidated `requirements.md` (PLAN artifact table); 0.14 wrote it (`audit/requirements.md`: each rule, where it is enforced, which test proves it) |
| Every finding fixed and retested, or accepted | Finding headers read "Fixed" or "Fixed... retest at release"; HOL-SEC-015 and 017 read "Fixed" since the close-out (their rest closed by HOL-SEC-062 and 041, as CAND and PLAN record). Retest dates per finding are not filled in |
| Every finding has a variant-analysis section | 51 of 168 finding files mention variants (grep). PLAN phase D (variant analysis as its own session) has no separate record |
| `coverage.md` lists each work package | This file |
| Tooling items 1-5 of PLAN 2.8 run in CI | 1 and 2: CI job "Supply Chain" runs cargo-deny 0.20.2, osv-scanner 2.5.1, gitleaks 8.30.1 over the whole history and zizmor 1.30.1 (`ci.yml:285-347`). 3: the harness runs in nextest. 4 (proptest state machines): no record, `proptest` is not a dependency. 5: relay fuzzing runs daily on the Mac mini by decision, not in public CI (crash inputs stay private); the Rust envelope parsers are fuzzed since 0.14 (23 cargo-fuzz targets) |

#### Not covered and known gaps

- **No independent team and no outside audit yet.** The work was done by the owner with AI agents
 as enumerators, builders and hostile reviewers. An external audit is planned.
- **No formal protocol model.** Verifpal or Tamarin on the roster, destroy orders and a
 relay-controlling attacker was deferred until the device design froze (PLAN 2.8 item 9,
 decision 3); no record that it was done.
- **No penetration test of the deployed relay box.** Host state is checked by `check-host.sh`;
 the slices read repo config, not the live box (EF/relay_push "Could not check").
- **The harness covers neither the relay C++ nor media and native code, nor device-to-master
 attribution across processes** (one process-wide resolver) (CLAUDE.md "Multi-node harness").
 The relay has its own suites; media and native code rely on fleet runs.
- **Media and native code only in part.** The forked `flutter_webrtc` and our libwebrtc build
 were read for the frame cryptor only; mobile WebRTC binaries were not verified file by file;
 `screen_audio_capturer`, ffmpeg and Skia were not fuzzed (EF/media, EF/files).
- **Rust parsers fuzzed only since 0.14.** At the 0.13 close only the image check had a target;
 0.14 added 23 cargo-fuzz targets for the wire parsers, ingest folds, zips, pushes and peer
 images, with about 30 million executions in their first run (PLAN 2.8 item 5, EF/files,
 EF/relay_push).
- **No property-based tests** of the authorisation cores (PLAN 2.8 item 4); no record.
- **Static rules and lint ratchets** (PLAN 2.8 items 7, 8): no record in the audit; an earlier
 Semgrep pass (issue 46) and SonarQube Cloud predate it.
- **Phase E+F slices ran nothing.** Every slice was read-only; their "met with a test" verdicts
 mean the test exists, not that it passed at that tree (EF/local, EF/identity headers).
- **CRDT and channel STRIDE.** Covered by the phase B matrix and design E only at the 0.13
 close (see WP3); 0.14 wrote the three slices (`audit/phase_ef/crdt.md`, `public_channels.md`,
 `backfill.md`).
- **Open accepted risks.** `AR` holds the current state of every row. Among them: no
 per-message relay limits (AR-01, AR-06; the G2 breaker enforces by default since 0.14), member frame forgery in calls (AR-03), the first-contact and legacy residuals of the
 identity designs (AR-10 to AR-19), and the residuals of AR-25, AR-27 (mixed-version groups and
 meetings), AR-33, AR-35 and AR-36.
- **iOS stranger wakes** wait on Apple's filtering entitlement (K3).
- **The 0.13 list for 0.14** (vector sync, the old discovery answer, the ring-1 switch, the MLS
 legacy rebind, SFrame on 1:1 camera and gossip audio, archive format 2 writes, the
 `revoked_devices` dual write, the hidden-sender broadcast limits and the breaker enforce
 switch) is done in 0.14, except that gossip forwarding of voice ships off (section 6.2).

#### Timeline

| Dates | Phase | Main output |
|---|---|---|
| 2026-09-26 | Research, method, phase A | PLAN; claims, threat model, AR register; HOL-SEC-001, 002 |
| 2026-09-26 to 09-29 | Phase B evidence and class fixes | HOL-SEC-003 to 072; designs D, E, A, join lock; relay deploys |
| 2026-09-30 | Phase H | HOL-SEC-073 to 075 |
| 2026-09-30 to 10-02 | ID-1, ID-1R, first regression pass | HOL-SEC-002, 076 to 082; fleet 28 of 28, phones 9 of 9 |
| 2026-10-02 to 10-04 | Phase B re-check, rebuild, close | HOL-SEC-083 to 127; 346 matrix rows, 0 OPEN |
| 2026-10-04 | Phases E and F, merged | HOL-SEC-128 to 162; AR-21 to AR-35; DISP |
| 2026-10-05 | Final regression pass, 0.12.0 released | - |
| 2026-10-06 to 10-07 | Scanner triage; resumable-sessions reviews | HOL-SEC-163, 164, 165, 170 to 172; AR-36 |
| 2026-10-08 to 10-20 | 0.12.1 and 0.12.2 | AR-24 narrowed, AR-26 and AR-29 closed, AR-30 and AR-34 fixed, AR-33 in part |
| 2026-10-22 to 10-24 | Phase G, the 0.13 wave | 26 commits `22116aa5` to `41080e0d`; relay deployed 10-23; merged-tree suites and fleets 10-24 |
| 2026-10-30 | 0.13.0 released | the 0.13 edition of this report |
| 2026-10-31 to 11-15 | The 0.14 work | HOL-SEC-187 to 206; AR-12 and AR-39 closed, AR-37, AR-38 and AR-40 to AR-46 new; the HOL-SEC-187 proof by hand 11-15 |
| 2026-11-16 to 11-19 | 0.14.1 | HOL-SEC-207, 208; released 11-19 |
| 2026-11-20 to 11-21 | 0.14.2 | HOL-SEC-211 to 214, 244, 248, 249; released 11-21 |
| 2026-11-21 to 11-24 | 0.14.3 | HOL-SEC-215 to 232, 267 to 269, 301 to 309; released 11-24 |
| 2026-11-25 | The 0.14.3 edition | every number listed in section 4, reserved ones without detail |
| 2026-11-25 to 2026-12-05 | 0.14.4 | HOL-SEC-233 to 239, 270 to 278; released 2026-12-05 |
| 2026-12-04 | The 0.14.4 edition | the 0.14.4 findings added |
| 2026-11-20 to 2026-12-10 | 0.15.0 | HOL-SEC-209, 210, 240 to 243, 245 to 247, 250 to 266, 279 to 289, 300, 310; released 2026-12-10 |
| 2026-12-10 | The 0.15.0 edition | the 0.15.0 findings added; no number reserved; advisories only from 2026-12-12 |
| 2026-12-11 to 2026-12-13 | 0.15.1 | HOL-SEC-290 to 292; released 2026-12-13 |
| 2026-12-13 | The 0.15.1 edition | the 0.15.1 findings added |
| 2026-12-14 to 2026-12-17 | 0.15.2 | HOL-SEC-293 to 297; released 2026-12-17 |
| 2026-12-17 | The 0.15.2 edition | the 0.15.2 findings added |
| 2026-12-18 to 2026-12-25 | 0.15.3 | HOL-SEC-311 to 330; released 2026-12-25 |
| 2026-12-25 | The 0.15.3 edition | the 0.15.3 findings added |
| 2026-11-21 to 2027-01-01 | 0.16.0 | HOL-SEC-298, 299, 331 to 347; released 2027-01-01 |
| 2027-01-01 | This edition | the 0.16.0 findings added |

### Appendix B: Whitepaper claims check

Made for the 0.13 edition of this report and kept as its record. Close-out item of the
audit plan (`SECURITY_AUDIT_PLAN.md`, phase G close-out): `WHITEPAPER.md` security claims
re-checked against `claims.md` and against the code. Since then each 0.14 track edited the
whitepaper sections it changed, and its version header reads 0.14.0; items 1 and 7 of
section 5 below are done.

- **Scope:** commit `41080e0d` on `main` (tree
  relay `relay-uws/src` and client `rust/hollow_core/src`
  plus `lib/` where a claim lives in Dart.
- **Date:** 2026-10-24.
- **Method:** `WHITEPAPER.md` read whole. Every security-relevant statement, and
  every claim C-01 to C-37 of `claims.md`, was located with code search, floored
  with Grep, and checked by reading the lines cited below. The 0.13 changes named
  in the wiki rows of `security_write_gates.md` §47 to §50 and in the wave g13
  0.13 change list were each checked in code for text they make stale. No tests were
  run for this check; the evidence is the code as written at `41080e0d`.
  Accepted risks are named by their `accepted_risks.md` row.
- **Verdicts:** *Holds* (the code does what the text says), *Holds with a
  residual* (true, with a known limit named by its AR row), *Stale* (the text
  describes older behaviour), *Overclaims* (the text promises more than the code
  does). Every Stale and Overclaims row was edited in `WHITEPAPER.md` to make it
  true; the column "Action" says how.

Paths below are relative to the repository root. `hc/` is
`rust/hollow_core/src/`, `relay/` is `relay-uws/src/`.

#### 1. Whitepaper statements

| Section | Claim (short quote) | Verdict | Evidence | Action |
|---|---|---|---|---|
| 1.1 | "without the relay ever learning that two connections belong to the same person" | Overclaims | The relay sees which device ids join `inbox:{master}` and holds each roster (`relay/roster_book.h`); WP 3.1 and C-24 already say so | Reworded: the relay can tell which device ids belong to one person but reads nothing they send |
| 3 (intro) | "without the relay ever learning that two connections belong to the same human" | Overclaims | as above | Same rewording |
| 3.1 | "The device key drives identity only at the transport layer" | Stale (0.12) | Device key seals every relay frame (`hc/node/frame_auth.rs:175`), signs Olm key exchange (`hc/node/crypto_handler.rs:693`), is the MLS leaf signer (`hc/crypto/mls_manager.rs:632`), signs roster statements (`hc/identity/roster.rs`) | Lists what the device key signs; content, server ops and profiles stay master-keyed |
| 2.3 | "Argon2id (65536 iterations, 3 parallelism, 32-byte output)" | Stale (misdescribed) | `argon2::Params::new(65536, 3, 1, Some(32))` = 64 MiB memory, 3 iterations, 1 lane (`hc/identity/encryption.rs:109`) | Parameters corrected |
| 2.3 | Duress slot always present, both slots derived, wipe shows nothing | Holds | `hc/identity/duress.rs:88`, `:121` (dummy slot); C-07 | none |
| 2.3 | Remote destroy signed by the recovery key, judged against link time and applied stamp | Holds with a residual | `hc/node/destroy.rs:145` (`judge_own_order`); AR-18 | none |
| 2.4 | Content files at rest are per-file AES-256-GCM | Holds | `hc/node/at_rest.rs:271` (`read_all`) and the module's gates | none |
| 2.5 | Backup Argon2id with 64 MB memory | Holds | `hc/api/storage.rs:2247`, `:2311` | none |
| 2.6 | New PIN has at least six digits; on-phone pacing | Holds with a residual | `lib/src/core/services/app_lock_service.dart:10` (`kMinPinDigits = 6`); AR-24 | none |
| 3.2 | Roster fold, removals a union, master key admits nothing | Holds with a residual | `hc/identity/roster.rs:797` (`fold`), `hc/node/resolver.rs:95` (`is_bare_master`); AR-15, AR-19 (mutual removal) | none |
| 3.4 | SPAKE2 link, one guess per code, landing as one set | Holds | `hc/node/link_pake.rs:124`-`146`, `hc/api/storage.rs:2109` (`land_snapshot`), `:2589` (`refuse_while_not_ready`) | none |
| 3.5 | DM room name only its two parties can compute | Holds | `hc/node/dm_room.rs:47` | none |
| 3.6 | Removal reaches contacts through DM roster digests, 35-day re-ask, 10 s hold | Holds with a residual | `hc/node/roster_reach.rs:620` (`hold_for_stale_roster`); AR-29 residuals (no cross-contact comparison, a relay can drop blind) | none |
| 3.6 | Removed device locks and erases after three days | Holds | `lib/src/ui/shell/roster_lock.dart:58`-`83`; 0.13 adds a re-send when the removed device appears in a room (`hc/node/roster_book.rs:420`) | none |
| 3.6 | "The phrase can also turn the wait off" | Overclaims (ambiguous: reads as "admits at once") | `no_wait` means a restored backup never joins by waiting (`hc/identity/roster.rs:86`) | Says the seven-day path is turned off, so a backup joins only by approval or the phrase |
| 4.3 | Frame leaves only after its session save; stale sessions pruned after 7 days | Holds | `hc/node/crypto_handler.rs:828` (`olm_frame`), `hc/node/swarm.rs:6435` | none |
| 5.2 | Subgroup coordinator "the lowest-id online member who both still qualifies and already holds the subgroup" | Stale (0.12 owner first, 0.13 standing) | `hc/node/crypto_handler.rs:2058`-`2090` (`elect_subgroup_coordinator`) | Owner while online, otherwise chosen as in 5.3 |
| 5.2.1 | "Each leaf's credential is the bare device peer ID" | Stale (0.12, design D) | Bound credential `hl1:{device}:{master}:{master_signature}` (`hc/node/mls_authority.rs:64`), signer = device key (`hc/crypto/mls_manager.rs:632`), unbound adds refused (`hc/node/mls_authority.rs:76`) | Describes the bound leaf and that unbound leaves are ignored |
| 5.2.1 | Linked sibling "inherits the source device's MLS signing material ... clears and regenerates"; legacy leaf "never re-keyed" | Stale (0.12) | Backup carries no MLS identity and landing scrubs device secrets (`hc/api/storage.rs:2109`); a pre-0.12 leaf is rebound to the device key (`hc/crypto/mls_manager.rs:1509`) | Rewritten to the 0.12 behaviour |
| 5.3 | "the online member with the lexicographically lowest peer ID ... acts as coordinator" | Stale (0.13) | Owner first (`hc/node/crypto_handler.rs:1825`), standing where every leaf runs 0.13 (`hc/node/standing.rs:91`, `:158`), old rule in mixed groups (`:149`) | Owner, then standing (role, membership position, id), lowest id only in mixed groups |
| 5.3.1 | KeyPackage to "lowest online peer, excluding self" | Stale | as 5.3 | Refers to 5.3 |
| 5.4 | Three past epochs, 512 skipped keys | Holds | `hc/crypto/mls_manager.rs:22`-`30`, `hc/crypto/mls_past.rs:21` | none |
| 5.4 | "Members do not yet refresh their own leaf keys ... Scheduled self-updates are planned" | Stale (0.13, AR-25) | Turns handed by the committer, path-only commit judged and broadcast by it (`hc/node/mls_turns.rs:382`-`497`, `:290`); at most once a day per leaf, at most 48 a day per group, fewer above 512 leaves (`:67`-`79`); only an on-screen device takes a turn (`our_turn`, wiki §48); meetings skipped (`:410`); a pre-0.13 leaf never answers a turn | Rewritten to exactly this, with the residual (rarely online device, 0.12.2 device, large server) |
| 5.6 | Every relay frame signed by the sending device, fixed lanes | Holds | `hc/node/frame_auth.rs:175`, `:211`; `hc/node/types.rs:4488` (`lane`) | none |
| 6.3 | DM camera video and gossip audio have no SFrame layer | Holds with a residual | AR-35 (0.14: SFrame on both) | none |
| 6.4 | "The TURN server sees only SFrame ciphertext" | Overclaims | 6.3's two paths are DTLS-SRTP only | Says ciphertext, SFrame inside DTLS-SRTP or DTLS-SRTP alone on those paths |
| 6.4 | Screen shares stream only on a watch request | Holds | `hc/node/voice_handler.rs:524`; `lib/src/core/providers/voice_channel_provider.dart:359` | none |
| 9.7 | MLS coordinator "(lowest peer ID)" | Stale | as 5.3 | Refers to 5.3 |
| 10.1 | HLC `actor` = "peer ID"; "Monotonically increasing per actor" | Stale (0.13 lanes) | Actor = author's master (`hc/crdt/operations.rs:123`); per-device counter lanes (`hc/crdt/hlc.rs:45`-`55`, `:173`-`179`) | Actor is the master; monotonic per device, siblings mint in their own lanes |
| 10.1, 10.6, 23.1 | Drift bound 5 minutes | Holds | `hc/crdt/hlc.rs:18`, `:138` | none |
| 10.2, 10.6 | Ops signed, author bound to key, unsigned refused | Holds | `hc/crdt/operations.rs:98`-`130`; `hc/crdt/fold.rs:172` (`ingest_remote`); `hc/crdt/server_state.rs:1806` (`op_allowed`) | none |
| 10.5 | "Each sends a state vector" | Stale (0.13 range digest) | `hc/crdt/digest.rs:1`-`29`, `hc/node/op_sync.rs:1`-`11` (vector only for older builds) | Steps 1 and 2 describe the salted range digest; the vector for pre-0.13 peers |
| 10.5 | Server delete honoured only from the owner | Holds | `hc/crdt/server_state.rs:1931` | none |
| 11.5 | "the `author` field is verified against the actual sender's peer ID" | Stale (contradicts 10.2) | `hc/crdt/operations.rs:112`-`130` | Author must match the signing key, never the relayer |
| 11.5 | Every serving path asks the channel ladder | Holds | `hc/node/crypto_handler.rs:1696` (`channel_readable_by`) | none |
| 11.6 | Voice channels never public | Holds | `hc/crdt/server_state.rs:227` (`effective_public`) | none |
| 11.7 | Receivers enforce mutes, posting and media-only on live traffic | Holds with a residual | `hc/node/message_ops.rs:2735`, `:1722`; AR-19 (slow mode by signed time) | none |
| 12.1 | Relay has "no knowledge of ... application state" | Overclaims | Relay holds rosters, join locks, kill orders, push registrations, nickname claims (12.7) | Says the only application state it holds is what 12.7 lists |
| 12.2 | v1 auth payload `hollow-ws-auth:{peer_id}:{ts}`, ±60 s | Stale (0.12; v1 code deleted in 0.13) | `relay/auth_frame.h:18`-`27`, `:160`-`180`; nonce and domain check `relay/ws_handler.cpp:513`-`600`; client `hc/node/ws_client.rs:2547` | Rewritten: `auth_hello`, nonce, signed v2/v3 payload, peer id derived from key, no timestamp judgment, v1 refused |
| 12.3 | DM room = "deterministic hash of both peer IDs" | Stale (0.12) | `hc/node/dm_room.rs:47` | Keyed hash only the two parties compute |
| 12.3 | 10,000 rooms per peer, 64 MB binary, 1 MB text | Holds | `relay/ws_handler.cpp:32`, `:4298`, `:4397` | none |
| 12.5 | "No application-level rate limiting" | Stale (0.13 breaker, shadow) | `relay/breaker.h:16`-`34` (shadow by default, 1013 close plus resume when enforced) | Adds the shadow-mode circuit breaker, which drops nothing |
| 12.5 | "nothing is counted or recorded" | Overclaims (0.13) | The breaker counts work units (`relay/breaker.h`) | "no volume is counted or recorded" |
| 12.5 | Eviction "of whichever sender currently occupies the most slots" | Stale (0.12, HOL-SEC-070) | Heaviest hashed address share (`relay/ws_handler.cpp:2218`-`2222`) | Address share |
| 12.5 | "Hard backpressure: 64 MB per connection" | Stale (0.13 send budget) | `relay/send_budget.h:15`-`60`, `:93`-`103`; `relay/ws_handler.cpp:4249`-`4265` | Adds the whole-relay budget charged to the non-reading socket's share and the two-minute stall close |
| 12.6 | TURN credentials only over the authenticated WebSocket | Holds | `relay/http_handlers.cpp:37`-`43` | none |
| 12.6 | "The only traffic the TURN server can carry is Hollow client to Hollow client" | Overclaims before 0.13 (AR-32); true with the port lock | `relay-uws/deploy/turn-port-lock.sh:1`-`30`, `hollow-turn-port-lock.service` | Adds a "Port lock" bullet; the sentence now depends on it and names the forwarder |
| 12.7 | What the relay sees (table) | Overclaims (omission) | Join lock chains (`relay/join_lock.h:14`-`19`, `relay/door_room.h`), nickname claims (`relay/ws_handler.cpp:2658`) were missing | Two rows added |
| 12.9 | Stats fields; no opt-out | Stale (0.13) | `relay/server_stats.h:11`-`37`, `relay/config.h:32`, `:91`; client hides the count when absent (`lib/src/ui/settings/network_section.dart:268`) | Lists the counters and `PUBLIC_STATS=off` |
| 12.10 | `/register`, `/unregister`, `/bootstrap` endpoints | Stale (removed before 0.12) | `relay/http_handlers.cpp:21`-`33` | Says they are removed |
| 12.12 | Nickname claim within five minutes; resolver refuses older than eleven | Holds | `relay/ws_handler.cpp:2658`; `hc/node/nick_claim.rs:16` | none |
| 12.13 | "A global byte budget ... with oldest-first eviction" | Stale (0.12) | `relay/state.h:104`-`107` | Heaviest address share loses its oldest frame |
| 12.13 | Join ring holds "what the relay already routed in plaintext"; "anyone holding the room's invite can read the ring"; Twitch proof "stripped from the parked copy" | Stale (0.12 join lock) | Request sealed to door and invite key (`hc/node/join_lane.rs:1`-`11`, `:103`-`118`), resolution sealed (`hc/node/sync_handler.rs:1667`-`1700`), parked copy keeps `twitch_proof_json` (`hc/node/join_lane.rs:108`) | Rewritten: sealed copies, readers are current join-key holders, a follow credential may ride |
| 12.13 | Member cap applied at admission | Holds | `hc/node/member_cap.rs:12`, `:21` (512 identities, admission only, advisory per wiki §47) | none |
| 12.14 | Report key "in its own owner-only file" | Stale (0.13, AR-32) | `relay/reports.h:30`-`64`, `relay/reports.cpp:76`-`120` | Key in memory only, handed over in memory, new after a reboot |
| 12.15 | Grace 120 s (30 to 600), 8 MiB and 4,096 frames | Holds | `relay/session.h:29`-`35` | none |
| 12.15 | "A session in grace keeps its connection slot" | Stale (0.13, AR-36) | `relay/session_bounds.h:237`-`265`, `relay/state.h:41` | Adds the half-grace takeover rule, three a minute per address |
| 13.1 | Wake block sealed to the device | Holds with a residual | `hc/crypto/push_seal.rs:373`; `push-sidecar/fcm.js:4`-`7`; AR-26 residuals | none |
| 13.2 | Offline DM buffer 100 messages, 1 image, 24 h | Holds | `relay/state.h:55`-`60` | none |
| 15.1 | Signing v2/v3, album shape-checked | Holds | `hc/node/crypto_handler.rs:374` (`sign_message_versioned`) | none |
| 12.14, 23.1 | Blocks enforced at ingest, master-keyed | Holds with a residual | `hc/node/blocklist.rs:41`; AR-31 | none |
| 16.3 | Archive format 2 domain tag | Holds (clarified) | `hc/archive/loader.rs:347`; exports stay format 1 (`hc/archive/types.rs:5`); AR-35 | Adds "0.13 opens both formats and still writes format 1" |
| 22 | Relay auth "timestamp-bound, ±60s" | Stale | as 12.2 | Row says domain and one-use nonce |
| 23.1 | Link previews make no recipient request | Holds | `hc/node/link_preview.rs:5` | none |
| 23.1 | Resource exhaustion "64 MB hard backpressure" | Stale | as 12.5 | Names the per-connection and whole-relay budget |
| 23.1 | Privilege escalation "verified against the actual sender" | Stale | as 11.5 | Author bound to the signing key |
| 23.1 | Stolen device: "A backup file restored elsewhere waits until one of your devices approves it" | Overclaims | Seven quiet days admit it unless `no_wait` (3.6, AR-15) | Adds the seven-day path and its switch |
| 23.4 | Signed manifest, no downgrade, signed feeds | Holds with a residual | `hc/api/updater.rs:96`, `:171`, `:208`; `lib/src/core/providers/updater_provider.dart:177`-`190`; AR-21, AR-22 | none |
| 23.4 | Flatpak repository GPG-signed | Holds (not re-run) | `scripts/publish_flatpak_repo.sh:10` | none |
| 24 | "MLS post-compromise recovery ... Periodic self-update commits are planned" | Stale (0.13) | as 5.4 | States what 0.13 gives and its limits |

#### 2. claims.md promises

| Claim | Short quote | Verdict | Evidence | Action |
|---|---|---|---|---|
| C-01 | Only a current device or the phrase changes my devices | Holds with a residual | `hc/identity/roster.rs:797`; `hc/node/resolver.rs:95`; AR-15, AR-19, AR-34 | none |
| C-02 | Nothing another identity sends can wipe my devices | Holds with a residual | `hc/node/destroy.rs:145`; relay courier `relay/kill_order.h`; AR-18 | none |
| C-03 | A removed device stops getting anything, locks, erases in three days | Holds with a residual | `hc/node/roster_reach.rs:620`; `hc/node/roster_book.rs:420` (0.13: told on arrival); `lib/src/ui/shell/roster_lock.dart:58`; AR-29 | none |
| C-04 | A replayed roster never brings back a removed device | Holds with a residual | `hc/identity/roster.rs:797` (union of removals); AR-15 | none |
| C-05 | Linking hands the identity only to the confirmed device; one relay guess | Holds | `hc/node/link_pake.rs:124`-`146`; `hc/api/storage.rs:2109` | none |
| C-06 | A copied identity file is useless without machine or password | Holds | `hc/identity/encryption.rs:109`; "no protection" mode excluded by design | WP 2.3 parameters corrected |
| C-07 | Duress destroys, shows nothing, costs the same | Holds | `hc/identity/duress.rs:88`, `:121`; both slots derived (CLAUDE.md, wiki §13) | none |
| C-08 | Only the two people read a DM | Holds with a residual | `hc/node/crypto_handler.rs:828`; `hc/node/dm_room.rs:47`; AR-04 (traffic analysis) | none |
| C-09 | A shown message was signed by that master over exactly what is shown | Holds | `hc/node/crypto_handler.rs:374`; `hc/node/message_ops.rs:1722` | none |
| C-10 | The relay cannot insert itself into a key exchange | Holds with a residual | `hc/node/crypto_handler.rs:687`, `:693`; AR-04 (TOFU) | none |
| C-11 | Safety numbers verify the person; new-device warning | Holds | `hc/crypto/safety_number.rs:80` | none |
| C-12 | Friend accept only answers a request I sent | Holds | `FriendAccept` arm `hc/node/swarm.rs:13218`, lands only on our pending outgoing row of that request or newer (`:13375`); 0.13 removal stamps `hc/node/social.rs:204` (wiki §50) | none |
| C-13 | Blocked identity dropped before store or notify | Holds with a residual | `hc/node/blocklist.rs:41`; AR-31 | none |
| C-14 | Removed or banned member cannot read later content | Holds with a residual | Removal commit judged and merged (`hc/node/mls_authority.rs:70`); AR-16 (room visibility for 60 s, not content); AR-25 narrowed by 0.13 self-updates | none |
| C-15 | Only role holders change server state; false author rejected | Holds with a residual | `hc/crdt/operations.rs:98`-`130`; `hc/crdt/fold.rs:172`; `hc/crdt/server_state.rs:1806`; AR-10, AR-11, AR-12 | WP 11.5 and 23.1 reworded |
| C-16 | Only the owner deletes a server | Holds | `hc/crdt/server_state.rs:1931` | none |
| C-17 | Nobody posts, edits or reacts as someone else; mutes enforced by receivers | Holds with a residual | `hc/node/message_ops.rs:2735`, `:1722`; AR-19 (slow mode) | none |
| C-18 | Restricted channel content reaches only those allowed | Holds | `hc/node/crypto_handler.rs:1696`; subgroups (WP 5.2) | none |
| C-19 | Nobody adds to a group without the admission rules | Holds with a residual | `hc/node/mls_authority.rs:40`, `:70`-`106`; AR-15 (meetings), AR-35 (legacy rebind until 0.14) | WP 5.2.1 now describes the bound leaf |
| C-20 | Public channel messages signed and unforgeable | Retired in 0.14.4, which removed public channels | `audit/claims.md` C-20 | none |
| C-21 | Media readable only by participants | Holds with a residual | `hc/crypto/mls_manager.rs:2139` (`export_secret`); WP 6.3; AR-35 (two DTLS-only paths), AR-03 | WP 6.4 TURN sentence corrected |
| C-22 | My screen share streams only to people who asked | Holds | `hc/node/voice_handler.rs:524`; `lib/src/core/providers/voice_channel_provider.dart:359` | none |
| C-23 | Withdrawn | n/a | AR-03 | none |
| C-24 | A malicious relay sees routing metadata only | Holds with a residual | `hc/node/types.rs:4488` (`lane`); `hc/node/frame_auth.rs:175`, `:211`; `hc/node/join_lane.rs:1`-`11`; AR-04 | WP 1.1, 3, 12.1, 12.7, 12.13 reworded |
| C-25 | A malicious relay can delay or drop, never forge | Holds with a residual | Signatures on every listed object (frame seals, CRDT ops, rosters, accepts, kill orders); AR-29 (withholding) | WP 12.2 updated |
| C-26 | Push providers never receive content; wake block sealed | Holds with a residual | `hc/crypto/push_seal.rs:373`; `push-sidecar/fcm.js:4`-`7`; AR-26 residuals | none |
| C-27 | Reading a link preview makes no request to the site | Holds | `hc/node/link_preview.rs:5` | none |
| C-28 | An invite link never reveals the server id to the website | Holds | `lib/src/ui/chat/hollow_link_utils.dart:14` (fragment link) | none |
| C-29 | Nothing a peer sends writes outside Hollow's folders | Holds | `hc/node/share_handler.rs:304` (`safe_file_name`); `hc/api/storage.rs:2109` | none |
| C-30 | Files E2EE in transit and unreadable at rest without the identity | Holds | `hc/node/at_rest.rs:271`; `hc/node/file_commit.rs:43`, `:161` | none |
| C-31 | An asset shown for a hash is exactly those bytes; unsolicited dropped | Holds with a residual | `hc/node/assets.rs:5`; AR-05; 0.13 pure-Rust pre-check before Skia (`hc/node/image_gate.rs:1`-`6`) closes AR-28's decoder exposure | none |
| C-32 | Support and Twitch credentials issued by the pinned root, not transferable | Holds with a residual | `hc/node/support_creds.rs:642`; AR-23 | none |
| C-33 | Only signed updates, no downgrade | Holds with a residual | `hc/api/updater.rs:171`; `lib/src/core/providers/updater_provider.dart:182`; AR-21, AR-22 | none |
| C-34 | Flatpak accepts only bundles signed by Hollow's key | Holds (not re-run) | `scripts/publish_flatpak_repo.sh:10` | none |
| C-35 | App Lock hides content and notifications until unlock | Holds with a residual | `lib/src/core/providers/system_notification_provider.dart:480`, `:492`; AR-33 | none |
| C-36 | Argon2id per PIN guess, six-digit minimum | Holds with a residual | `lib/src/core/services/app_lock_service.dart:10`; `hc/identity/encryption.rs:109`; AR-24 | none |
| C-37 | Logs never hold content, keys, codes or passphrases | Holds | `hc/lib.rs:154`-`175` (redaction); relay log filter checked in the regression pass | none |

#### 3. Counts

- Whitepaper statements: 70 rows. Holds 25, Holds with a residual 9,
  Stale 27, Overclaims 9. All 36 Stale and Overclaims rows were edited (30
  edits, some covering several rows).
- claims.md: 37 rows. Holds 15, Holds with a residual 21, withdrawn 1. None
  Stale or Overclaimed at `41080e0d`.

#### 4. Edits made to WHITEPAPER.md

1. 1.1 Design goals, multi-device bullet: the relay can tell which device ids belong to one person.
2. 3 intro: same.
3. 3.1: what the device key signs since 0.12.
4. 2.3: Argon2id parameters (64 MiB, 3 iterations, 1 lane).
5. 5.2: subgroup coordinator is the owner, else chosen as in 5.3.
6. 5.2.1: bound leaf credential; linked devices get no MLS signing material; pre-0.12 leaves rebind.
7. 5.3: coordinator by owner, then standing, lowest id only in mixed groups.
8. 5.3.1: coordinator reference.
9. 5.4: self-update turns since 0.13 and what they leave.
10. 9.7: MLS coordinator reference.
11. 10.1: HLC actor is the master; per-device lanes.
12. 10.5: range digest, vector only for pre-0.13 peers.
13. 11.5: CRDT author bound to the signing key.
14. 12.1: the relay's application state is what 12.7 lists.
15. 12.2: v2/v3 challenge login; v1 refused.
16. 12.3: DM room is a keyed hash only the parties compute.
17. 12.5: shadow circuit breaker; "no volume is counted"; eviction by address share; send budget.
18. 12.6: port lock bullet; the "only traffic" sentence tied to it.
19. 12.7: rows for join locks and nickname claims.
20. 12.9: counters listed; `PUBLIC_STATS=off`.
21. 12.10: HTTP discovery endpoints removed.
22. 12.13: global budget evicts by address share; join ring copies sealed, follow credential may ride.
23. 12.14: report key in memory only.
24. 12.15: grace slot takeover rule.
25. 6.4: TURN sees only ciphertext, SFrame or DTLS-SRTP alone on the 6.3 paths.
26. 3.6: the phrase turns the seven-day path off (no ambiguity).
27. 16.3: 0.13 reads both archive formats, writes format 1.
28. 22: relay auth row.
29. 23.1: resource exhaustion, privilege escalation, stolen device rows.
30. 24: MLS post-compromise bullet.
31. 5.4: receiver epoch-rate rule (AR-27), added by the lead after this check.
32. 7.3: image check before display; HEIC and AVIF stay file cards (AR-28), added by the lead after this check.

#### 5. Mismatches not fixed

1. **Version header.** Line 3 still reads `Version 0.12.2` while the text now
   describes 0.13. Left for the release step, as asked.
2. **AR-27, the receiver epoch-rate rule, is not described.** No text was
   stale, so nothing was added. 5.4 could gain one sentence: receivers refuse a
   commit past 3 counted commits per identity in 12 epochs where every device
   runs 0.13 (`hc/crypto/mls_rate.rs:183`, wiki §48). Lead's call.
3. **AR-28, the pure-Rust image pre-check, is not described.** No stale text. A
   sentence in 7.3 or 10.7 would state it (`hc/node/image_gate.rs`). Receivers
   now refuse formats the check cannot decode (HEIC and AVIF among them); 7.3
   says images become WebP on send, but whether every send path and quality tier
   converts HEIC was not verified here.
4. **Designs D and E are under-described, not over-described.** 5 never says
   commits are staged and judged before merge (only 5.3.3 hints at it), and 10.5
   says a joiner "adopts the snapshot" without saying a member's snapshot keeps
   only the owner's role (HOL-SEC-093) or that state folds from a provable
   anchor. 1.1 still says server state has "no authoritative source", while
   design E fixes the owner. These under-claim; a fuller rewrite of 10 is a
   documentation task, not a correction.
5. **Accepted-risk and claims files lag 0.13.** `accepted_risks.md` AR-25,
   AR-27 and AR-28 still read "Accepted until 0.12.x"; claims.md "What we do not
   promise" still says leaf keys are not refreshed on a schedule (AR-25). Both
   files are outside this task's scope; they need the close-out update.
6. **Other id-ordered elections stay grindable.** 9.7 (vault coordinator,
   2nd-lowest id) and 9.8 (recovery pool, lowest id) describe the code as it is;
   the 0.13 design review lists `vault/placement.rs` and `door_room::first_to_answer` as
   out of the standing change. The text is true; whether to promise more is a
   design decision.
7. **The circuit breaker is in shadow mode.** 12.5 now says so. When enforcement
   is switched on (0.14 at the latest), 12.5 and 23.1 need the enforced
   behaviour.
8. **TURN port lock depends on the deployment.** 12.6 says the official relay
   runs it and the setup wizard installs it. A hand-built or Docker relay whose
   lock failed at boot stays unlocked until `check-host.sh` or the next start
   (AR-32 residual); the text does not promise more than that, but a self-hoster
   might read it as automatic.
9. **AR-35 replay guard, presence digest, member cap, per-(master, device)
   revocation, friend re-add stamps.** Checked; none of them makes existing text
   false, and none is described in detail. No edit.
