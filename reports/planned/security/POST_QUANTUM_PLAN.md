# Post-quantum migration plan

Status: PLANNED, not scheduled. Written Dec 3 2026 from a web research pass (Opus, sources
below); no product code changed. Supersedes the "Post-quantum key exchange" item in
`HOLLOW_PLAN.md` (its OpenMLS 0.8 / X-Wing notes are out of date). Before building any step,
re-check the library and standards facts in sections 5 and 6: they move fast.

## 0. Verdict

- **Nothing is broken today.** The Nov 28 "RSA-2048 was broken by an AI lab" story is an
  unsourced rumour (no paper, no factored key; BSI "reviewing an allegation").
- **The estimates fell.** 2025-2026 preprints cut the quantum computer needed for RSA-2048
  about 10x (Gidney: under 1M noisy qubits, under a week) and for 256-bit elliptic curves
  about 20x (Google Quantum AI, Mar 2026: under 500k physical qubits, minutes). Elliptic
  curves are now the CHEAPER target: X25519 and Ed25519 are no safer than RSA here.
- **Anthropic's Nov 30 result** is a quantum attack on structured lattices (ML-KEM, ML-DSA)
  that is asymptotic and impractical for real parameters; Anthropic, the independent CIRG
  panel and the Dec 2 joint statement (Amazon, Anthropic, Apple, Cloudflare, Google,
  Microsoft, OpenAI, Oracle) all say keep migrating, with HYBRIDS.
- **Severity for Hollow:** medium-high for message confidentiality (harvest now, decrypt
  later: a messenger is the textbook target), low for signatures today but the identity
  transition needs a design. Expert odds of a code-breaking machine: 28-49% within 10 years.

## 1. Threat split for Hollow

**Harvest now, decrypt later (urgent): key agreement.**
- Olm session setup and ratchet (X25519): all DM content.
- MLS (DHKEM-X25519): KeyPackage init keys, Welcomes, update paths, and everything derived:
  server messages, CRDT content, SFrame media keys.
- Relay TLS: room ids, presence, auth metadata (content inside is already end-to-end).
- DM room ids (HMAC under X25519): recomputable later from public keys, so retroactive
  metadata linkage.
- Community mode's shared community key: whatever delivers it inherits this risk (section 4).
- Low value: push wake sealing (RFC 8291, P-256; carries only a wake), WebRTC DTLS (media
  rides SFrame keys from MLS/Olm inside it).

**Forgery (needs a working quantum computer first): signatures.**
- Ed25519 identity and master keys, roster statements, CRDT op signatures, checkpoints.
- MLS leaf signatures, Olm device keys, relay auth v2, door proofs, join lock proofs.
- Real-time proofs only need replacing before such a machine exists; the persistent
  authority chain (roster, CRDT log, checkpoints) needs a planned cut-over.

**Not affected:** SQLCipher AES-256, per-file AES, SFrame AES-128-GCM, HKDF (Grover only
halves their strength).

## 2. Rules for every step

- **Hybrid only:** X25519 + ML-KEM combined through a KDF, so an attacker must break both.
  Never PQ-only (ML-KEM is young; the Anthropic lattice result is exactly the case hybrid
  survives).
- **No own primitives, no ad-hoc combiners:** use the MLS draft's or X-Wing's combiner.
- **ML-KEM-768 minimum,** 1024 where the size cost is acceptable; never 512.
- **Library:** libcrux (formally verified source, used by Firefox NSS) over RustCrypto
  (`ml-kem` unaudited; `ml-dsa` had timing leak CVE-2026-22705).
- **Crypto agility:** pin provisional codepoints so a second migration (final RFC values)
  is a version gate, not a fork.
- This never displaces classical security work: implementation bugs are still the nearer risk.

## 3. Steps, in priority order

### Step 1: relay TLS (cheap)
- Client: switch rustls 0.23 from the `ring` provider to `aws-lc-rs` (X25519MLKEM768,
  RFC 10024, `prefer-post-quantum` on by default). Cost: a C/asm build on every platform
  (check Android, iOS, flatpak, F-Droid reproducibility).
- Relay: confirm relay-uws links OpenSSL 3.5+ (hybrid group on by default) on the VPS and in
  `SELF_HOSTING.md`'s requirements.
- Cost: ~1.2 KB more ClientHello; old clients fall back. Protects metadata only.

### Step 2: MLS hybrid ciphersuite (highest value)
- OpenMLS 0.9.2 has `MLS_128_MLKEM768X25519_AES128GCM_SHA256_Ed25519` (79) behind the
  `draft-ietf-mls-pq-ciphersuites` feature, on the `openmls_libcrux_crypto` 0.4 provider:
  our current suite with only key agreement made hybrid. Signatures stay Ed25519.
- New servers and subgroups first; existing groups need a ReInit or a new group, and every
  member device must support the suite: version gate, and a mixed group keeps the old suite.
- Sizes: each HPKE public key 32 B -> ~1,216 B, each encrypted path secret ~1,120 B.
  KeyPackages, Commits and the Welcome's ratchet tree grow (~2.4 MB tree at 1,000 members).
  Measure against mobile bandwidth, relay ring budgets, the breaker and `frame_budget`
  before shipping.
- Codepoint is provisional (draft-ietf-mls-pq-ciphersuites-06): plan the move to final values.

### Step 3: Olm DMs (hardest)
vodozemac has no PQ Olm upstream (only an experimental extension shown at Matrix 2026).
Options:
- (a) Wait for, or fund, upstream PQ Olm.
- (b) A PQXDH-style ML-KEM encapsulation at session setup mixed into the root key. Modifies
  a vetted protocol: needs external review.
- (c) Move DMs to 2-member MLS groups and inherit step 2.
Never build our own SPQR-style ratchet. Signal (PQXDH 2023, SPQR triple ratchet Oct 2025)
and iMessage PQ3 (2024) are the references.

### Step 4: signatures (design now, ship later)
- An ML-DSA-65 identity key derived from the BIP-39 phrase (no new phrase for users),
  endorsed by the current Ed25519 key while Ed25519 is still trusted; then roster, CRDT ops,
  checkpoints and MLS leaves move to hybrid signatures.
- Cost: ML-DSA-65 signature ~3.3 KB, public key ~1.9 KB (vs 64 B / 32 B), on every CRDT op
  and roster statement: weigh against the 1 MiB/op and 16 MiB checkpoint caps.
- Wait for the IETF hybrid-signature work to settle. No major messenger has moved identity
  signatures yet.

## 4. Community mode (servers without MLS)

Community mode (one shared community key for large servers, see
`reports/shipped/relay-and-sync/SCALE_PROBE_2026_10.md` section 5) is still to be built, so
design it PQ-ready from the start instead of retrofitting:
- The community key's DELIVERY is the key agreement to protect: if it rides Olm, it is only
  as quantum-safe as step 3; a hybrid KEM wrap (X25519 + ML-KEM-768 per recipient device,
  libcrux, standard combiner) avoids waiting on vodozemac.
- Rotation (on removal or ban) re-wraps to every device: ML-KEM ciphertexts are ~1.1 KB each,
  so size the rotation fan-out at the member counts community mode targets.
- Keep the symmetric content layer as is (AES is fine).

## 5. Side finding to check (classical, not quantum)

Soatok (Feb 2026) reports vodozemac's Olm Diffie-Hellman accepts the identity element; Matrix
disputes parts of it. Check whether Hollow's key-exchange path (signed key exchange, glare,
retire) is exposed before any PQ work:
https://soatok.blog/2026/02/17/cryptographic-issues-in-matrixs-rust-library-vodozemac/

## 6. Sources

- RSA rumour: https://tech.yahoo.com/cybersecurity/articles/elon-musk-claims-heard-frontier-184127626.html ,
  https://thehackacademy.com/bsi-rsa-2048-break-claim-review.htm (press only)
- Gidney 2025: https://arxiv.org/abs/2505.15917
- Google ECDLP 2026: https://research.google/blog/safeguarding-cryptocurrency-by-disclosing-quantum-vulnerabilities-responsibly/ ,
  https://arxiv.org/abs/2603.28846
- Anthropic lattice papers: https://github.com/anthropics/formal-math/tree/main/lattices ;
  coverage https://www.technologyreview.com/2026/12/01/1150237/anthropics-bombshell-cryptography-breakthrough-is-kind-of-fine-actually/
- CIRG statement: https://cirg.org/statements/1/
- Joint statement Dec 2: https://openai.com/index/joint-statement-post-quantum-cryptography/ ;
  US agencies: https://www.cisa.gov/news-events/news/joint-statement-recent-advances-cryptographic-and-cybersecurity-capabilities
- Timelines: https://globalriskinstitute.org/publication/quantum-threat-timeline-report-2025b/ ,
  https://csrc.nist.gov/pubs/ir/8547/final , https://www.ncsc.gov.uk/guidance/pqc-migration-timelines ,
  https://blog.cloudflare.com/post-quantum-eo-2026
- Signal SPQR: https://signal.org/blog/spqr/ ; iMessage PQ3: https://eprint.iacr.org/2024/1395.pdf
- TLS hybrid: https://www.rfc-editor.org/rfc/rfc10024.html ; rustls features:
  https://docs.rs/crate/rustls/latest/features ; OpenSSL 3.5: https://openssl-library.org/news/openssl-3.5-notes
- MLS PQ draft: https://datatracker.ietf.org/doc/html/draft-ietf-mls-pq-ciphersuites-06 ;
  OpenMLS suites: https://docs.rs/openmls/latest/openmls/prelude/enum.Ciphersuite.html
- Crates: https://github.com/cryspen/libcrux , https://github.com/RustCrypto/KEMs/tree/master/ml-kem ,
  https://www.projecteleven.com/blog/pq-implementation-vulnerabilities-volume-1-a-rustcrypto-side-channel-cve
