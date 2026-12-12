# Security Policy

Hollow is an end-to-end encrypted messenger, so a security bug can expose exactly what people chose to keep private. Please report one privately.

## Reporting a vulnerability

**Don't open a public GitHub issue for a security vulnerability.**

Report it in one of two ways:

- Through GitHub: the repository's **Security** tab, then **Report a vulnerability**. This opens a private advisory only the maintainers can see.
- By email to **privacy@anonlisten.com**.

Include:

- what the vulnerability is
- how to reproduce it, if you can
- what an attacker could do with it
- a suggested fix, if you have one (optional, but welcome)

You'll get an acknowledgment within 48 hours. We'll work with you to understand the issue, fix it and agree on when to disclose it.

## Scope

In scope:

- Weaknesses in the Olm, MLS or SFrame implementations, or in key exchange
- Ways around Ed25519 signature checks, and flaws in key derivation
- Unauthorized access to a relay, message interception, or relay compromise
- Unencrypted data leaving the client, and metadata exposure
- Ways around SQLCipher, keys stored in plain text, and unsafe file handling

Out of scope:

- Denial of service against self-hosted relays (that's the operator's responsibility)
- Social engineering
- Bugs in upstream dependencies that don't affect Hollow specifically (please report those upstream)

## Supported versions

| Version | Supported |
|---------|-----------|
| Latest beta | Yes |
| Older builds | Best effort |

## Verifying a release

Every release since 0.14.0 has a signed Git tag, named `vX.Y.Z-beta`. Older tags are not signed. To check a tag before you build from it:

```bash
git clone --recurse-submodules https://github.com/VitalikPro13/HOLLOW.git
cd HOLLOW
git -c gpg.ssh.allowedSignersFile=.github/allowed_signers verify-tag v0.14.0-beta
git checkout v0.14.0-beta
```

A good tag prints a line starting with `Good "git" signature` and the release tag key's fingerprint. The command trusts the keys in `.github/allowed_signers` from the same checkout, so compare the fingerprint it prints with the list below.

| Key | Fingerprint |
|-----|-------------|
| Release tags | `SHA256:S474PF7v/QSTHwpXexCX4EzKFsNfDajUtcfP71jO+R4` |
| Release tags, recovery (kept offline, used only if the main key has to be replaced) | `SHA256:t2SgLyt37RDVcPNofDMdPPJYrbfH6GmLso+bAGLHDF0` |
| Commits on `main` | `SHA256:g92cPD7LGn7PROHB2c0rwWUuOaICuYcNjzqufzBm+7Q` |

Commits are signed with their own key. `.github/allowed_signers` lists only the tag keys, so it doesn't include this one; GitHub shows commits signed with it as Verified.

If a check fails or prints a different key, don't build from that copy. Report it as described above.

## Disclosure

We follow coordinated disclosure. Once a fix is ready, we:

1. Release a patched version
2. Credit the reporter (unless they'd rather stay anonymous)
3. Publish a short advisory describing the issue and the fix

Flaws we find ourselves go the same way. The fix ships first, and the finding is published with the release that carries it.

## How we review

Every change to the Rust core, the relay or the push service gets a hostile review before it merges, and so does any other change that touches security. The reviewer looks for the path nobody tested and proves each finding with a test that fails until the fix lands. Logic that runs between devices is tested in a harness that runs several nodes at once, and the parsers for anything another person sends run under fuzzers. For the key rules we break each one on purpose and check that a test notices. The review is our own. Vitalii Rovinskyi, who maintains Hollow, runs it with AI agents, so it isn't the work of an independent firm. An external audit is planned.

## What counts as an advisory

An advisory is a flaw in a version of Hollow that someone could install, or in the official relay while it ran the flawed code. It gets a HOL-SEC number and a finding file, and the [Internal Security Review](reports/shipped/security/INTERNAL_SECURITY_REVIEW.pdf) lists it with the releases it affected and the release that fixed it. Some also have a GitHub security advisory.

A flaw our reviews catch before any release carries it isn't an advisory, because no released version had it and nobody had anything to update. We fix it before the release and add a line to that release's [review record](reports/shipped/security/reviews/README.md), under an id such as `R-0.15.1-03`. Until December 2026 such catches were given HOL-SEC numbers too. Those 26 keep their numbers, and the review records list them.
