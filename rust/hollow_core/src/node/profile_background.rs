//! The `background` profile field (#187): the picture, still or animated, a person puts
//! behind their profile card and showcase.
//!
//! The field sits OUTSIDE `hollow-profile2` under its own master signature
//! ([`super::signed_field`]), REQUIRED at every ingest, `""` included: a refused field
//! PRESERVES what we stored. [`gated`] is the one ingest gate.
//!
//! Grammar, version 1: `1:<still>` or `1:<still>:<animation>`, each a 64-digit lowercase
//! hex SHA-256 of a blob on the asset rail. Anything else the owner signed is shown as
//! `""`: they have moved on from the picture we hold. NULL in the store = never heard of,
//! which our own announce passes over in silence ([`super::signed_field::to_announce`]).
//!
//! The field also says when its value was CHOSEN (`BackgroundField::at`). Every device of a
//! person signs what it holds for whichever edit it holds, so without that a device that
//! missed a Remove would sign the old picture for a newer edit and bring it back. A later
//! choice wins on every row, ours and a friend's (`MessageStore::set_background`).
//!
//! PRIVACY: the bytes are asked for when a card opens ([`super::background_asks`]), so
//! whoever is asked for them learns that this device is opening it.

use std::collections::HashSet;

use super::assets::AssetKind;
use super::types::BackgroundField;
use crate::identity::native_identity::NativeKeypair;

/// Domain of the field signature, distinct from every other profile signature.
const SIG_DOMAIN: &str = "hollow-profile-bg1";

/// Largest signed value kept verbatim so a `ProfileRelay` can carry it on; a version 1
/// field is at most 131 bytes. A longer one is stored as `""` and never relayed.
pub(crate) const RELAY_MAX: usize = 256;

/// The blobs a version 1 field names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Art {
    pub still: String,
    pub animation: Option<String>,
}

/// The blobs `s` names, or `None` when it is not a version 1 field in its single
/// canonical spelling. One blob never plays both parts: a still that moves would play
/// for a person who asked for reduced motion.
pub(crate) fn parse_v1(s: &str) -> Option<Art> {
    let mut parts = s.strip_prefix("1:")?.split(':');
    let still = parts.next().filter(|h| crate::crdt::valid_emote_hash(h))?;
    let animation = match parts.next() {
        None => None,
        Some(h) if crate::crdt::valid_emote_hash(h) && h != still => Some(h.to_string()),
        Some(_) => return None,
    };
    parts.next().is_none().then(|| Art { still: still.to_string(), animation })
}

/// The canonical version 1 field for the blobs we just made.
pub(crate) fn encode_v1(still: &str, animation: Option<&str>) -> String {
    match animation {
        Some(a) => format!("1:{still}:{a}"),
        None => format!("1:{still}"),
    }
}

/// Whether our own UI may publish `value`: a clear or a canonical version 1 field.
pub(crate) fn valid_own(value: &str) -> bool {
    value.is_empty() || parse_v1(value).is_some()
}

/// The words the field signature covers: `at` is a number, so its first `:` ends it.
fn signed_words(at: i64, value: &str) -> String {
    format!("{at}:{value}")
}

/// OUR field, chosen by the edit stamped `at`, as it rides the profile stamped `updated_at`
/// and signed `profile_sig`; an unsigned profile carries none.
pub(crate) fn own_field(
    kp: &NativeKeypair,
    master: &str,
    updated_at: i64,
    profile_sig: Option<&str>,
    value: &str,
    at: i64,
) -> Option<Box<BackgroundField>> {
    // Our own row may have given up a stamp from a clock far ahead.
    let at = at.min(updated_at);
    let sig = super::signed_field::sign(SIG_DOMAIN, kp, master, updated_at, profile_sig?, &signed_words(at, value));
    Some(Box::new(BackgroundField { value: value.to_string(), at, sig }))
}

/// A received field that passed [`gated`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Gated<'a> {
    /// What this build stores and shows: a version 1 field or `""`.
    pub shown: &'a str,
    /// The exact signed value, kept for a `ProfileRelay`; `None` past [`RELAY_MAX`].
    pub signed: Option<&'a str>,
    /// The stamp of the edit that chose it.
    pub at: i64,
    pub sig: &'a str,
}

/// The ONE ingest gate for a received background (wiki `security_write_gates.md`).
/// `profile_sig` and `profile_pk` are what the profile itself verified under.
///
/// `None` = PRESERVE: absent, chosen later than the profile it rides, or no valid master
/// signature over exactly this value, both stamps and the profile. The caller writes it only onto the row holding that very profile
/// (`MessageStore::set_background`).
pub(crate) fn gated<'a>(
    master: &str,
    updated_at: i64,
    profile_sig: &str,
    profile_pk: &str,
    field: Option<&'a BackgroundField>,
) -> Option<Gated<'a>> {
    let field = field?;
    let words = signed_words(field.at, &field.value);
    if field.at > updated_at || !super::signed_field::verify(
        SIG_DOMAIN, master, updated_at, profile_sig, &words, Some(&field.sig), Some(profile_pk),
    ) {
        refused(master);
        return None;
    }
    Some(Gated {
        shown: if parse_v1(&field.value).is_some() { &field.value } else { "" },
        signed: (field.value.len() <= RELAY_MAX).then_some(field.value.as_str()),
        at: field.at,
        sig: &field.sig,
    })
}

/// One log line per master, so a reconnect storm cannot flood the log.
fn refused(master: &str) {
    static SEEN: std::sync::OnceLock<std::sync::Mutex<HashSet<String>>> = std::sync::OnceLock::new();
    if let Ok(mut seen) = SEEN.get_or_init(Default::default).lock()
        && seen.insert(master.to_string())
    {
        hollow_log!("[HOLLOW-SECURITY] REFUSED the profile background of {master}: no valid signature over it; keeping what we stored");
    }
}

/// The field a `ProfileRelay` may carry: exactly what its owner signed for the relayed
/// profile, else `None`, which receivers read as absent.
pub(crate) fn relayable(
    master: &str,
    updated_at: i64,
    profile_sig: &str,
    profile_pk: &str,
    signed: Option<String>,
    at: Option<i64>,
    sig: Option<String>,
) -> Option<Box<BackgroundField>> {
    let field = BackgroundField { value: signed?, at: at?, sig: sig? };
    gated(master, updated_at, profile_sig, profile_pk, Some(&field))?;
    Some(Box::new(field))
}

/// The blobs `value` names, each with the part it plays.
pub(crate) fn wanted(value: &str) -> Vec<(String, AssetKind)> {
    let Some(art) = parse_v1(value) else { return Vec::new() };
    std::iter::once((art.still, AssetKind::BackgroundStill))
        .chain(art.animation.map(|a| (a, AssetKind::BackgroundAnimation)))
        .collect()
}

/// Whether our own UI may publish `value`: [`valid_own`], and every picture it names is
/// here. Published without them, nobody could ever show it.
pub(crate) fn may_publish(store: &crate::storage::MessageStore, value: &str) -> bool {
    valid_own(value) && wanted(value).iter().all(|(h, _)| store.has_emote_blob(h).unwrap_or(false))
}

/// A profile of ours that another device of ours sent, as it verified.
pub(crate) struct FromSibling<'a> {
    pub device: &'a str,
    pub updated_at: i64,
    pub profile_sig: &'a str,
    pub profile_pk: &'a str,
    pub background: Option<&'a BackgroundField>,
}

/// Our own profile came from another device of ours. Its background is ours to keep and to
/// hand on, so it is pulled and pinned without a card being opened. A sibling that sent
/// none, or an older choice than ours, is answered with ours. The answer carries the later
/// choice of the two, so two devices never answer each other.
pub(crate) fn own_profile_arrived(
    asks: &mut super::background_asks::BackgroundAsks,
    ctx: super::background_asks::Ctx<'_>,
    master_keypair: &NativeKeypair,
    sent: FromSibling<'_>,
    is_invisible: bool,
) {
    let (held, chosen) = {
        let Ok(store) = crate::storage::MessageStore::lease(ctx.db_path, ctx.db_passphrase) else { return };
        if let Some(bg) = gated(ctx.local_master, sent.updated_at, sent.profile_sig, sent.profile_pk, sent.background) {
            let signed = crate::storage::SignedField { sig: bg.sig, value: bg.signed, profile_sig: sent.profile_sig };
            let _ = store.adopt_background(ctx.local_master, bg.shown, (signed, bg.at), sent.updated_at);
        }
        let Some(profile) = store.load_profile(ctx.local_master).ok().flatten() else { return };
        let chosen = profile.background_to_announce().map(|(_, at)| at);
        let held = profile.background.unwrap_or_default();
        if store.load_setting(MY_BACKGROUND_SETTING).ok().flatten().unwrap_or_default() != held {
            pin_own(&store, &held);
        }
        (held, chosen)
    };
    if !held.is_empty() {
        asks.fetch_own(ctx);
    }
    if chosen.is_some_and(|at| sent.background.is_none_or(|theirs| theirs.at < at)) {
        super::social::send_own_profile_to_peer(
            ctx.ws_cmd_tx, ctx.ws_room_peers, ctx.server_states, ctx.local_master, master_keypair, sent.device,
            is_invisible, ctx.db_path, ctx.db_passphrase,
        );
    }
}

/// `app_settings` key mirroring our own background, so the asset evictor pins its blobs
/// without resolving our identity.
pub(crate) const MY_BACKGROUND_SETTING: &str = "my_background";

/// Keep our own background's blobs from the evictor: nobody else may hold them.
pub(crate) fn pin_own(store: &crate::storage::MessageStore, value: &str) {
    let _ = store.save_setting(MY_BACKGROUND_SETTING, value);
}

/// The blobs [`pin_own`] keeps.
pub(crate) fn pinned(store: &crate::storage::MessageStore) -> Vec<String> {
    let value = store.load_setting(MY_BACKGROUND_SETTING).ok().flatten().unwrap_or_default();
    parse_v1(&value).map(|a| std::iter::once(a.still).chain(a.animation).collect()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    const PS: &str = "cHJvZmlsZS1h";
    const PS2: &str = "cHJvZmlsZS1i";

    fn hash(b: u8) -> String {
        hex::encode([b; 32])
    }

    fn keys(seed: u8) -> (NativeKeypair, String, String) {
        let kp = NativeKeypair::from_secret_bytes(&[seed; 32]);
        let id = kp.peer_id();
        let pk = base64::engine::general_purpose::STANDARD.encode(kp.public_key_protobuf());
        (kp, id, pk)
    }

    #[test]
    fn background_v1_grammar_is_strict_and_canonical() {
        let (a, b) = (hash(0xaa), hash(0xbb));
        assert_eq!(parse_v1(&format!("1:{a}")), Some(Art { still: a.clone(), animation: None }));
        assert_eq!(parse_v1(&format!("1:{a}:{b}")), Some(Art { still: a.clone(), animation: Some(b.clone()) }));
        for value in [encode_v1(&a, None), encode_v1(&a, Some(&b))] {
            assert!(valid_own(&value) && value.len() <= RELAY_MAX, "{value}");
        }
        assert!(valid_own(""));
        for bad in [
            String::new(), "1:".into(), a.clone(), format!("1:{a}:"), format!("1::{b}"), format!("1:{a}:{b}:"),
            format!("1:{a}:{b}:{a}"), format!("1:{a}:{a}"), format!("2:{a}"), format!("01:{a}"),
            format!("1:{}", a.to_uppercase()), format!("1:{}", &a[1..]), format!("1:{a}0"), format!("1: {a}"),
            format!("1:{a} "), format!("1:{a}\n"), format!("1:{a},{b}"), format!("1:{}g", &a[1..]),
            format!("1:{}", "é".repeat(32)),
        ] {
            assert_eq!(parse_v1(&bad), None, "{bad:?} must not parse");
        }
    }

    #[test]
    fn background_gate_takes_only_the_owners_signature_for_this_profile() {
        let (kp, id, pk) = keys(0x51);
        let value = format!("1:{}:{}", hash(1), hash(2));
        let field = own_field(&kp, &id, 1_000, Some(PS), &value, 1_000).unwrap();
        let ok = gated(&id, 1_000, PS, &pk, Some(&field)).expect("the owner's own field");
        assert_eq!((ok.shown, ok.signed, ok.sig), (value.as_str(), Some(value.as_str()), field.sig.as_str()));

        assert_eq!(gated(&id, 1_000, PS, &pk, None), None, "absent");
        assert_eq!(gated(&id, 1_001, PS, &pk, Some(&field)), None, "another stamp");
        assert_eq!(gated(&id, 1_000, PS2, &pk, Some(&field)), None, "moved to another profile of its stamp");
        let with = |value: &str, sig: &str| BackgroundField { value: value.into(), at: 1_000, sig: sig.into() };
        for (what, bad) in [
            ("rewritten", with(&format!("1:{}", hash(3)), &field.sig)),
            ("stripped of its animation", with(&format!("1:{}", hash(1)), &field.sig)),
            ("stripped to a clear", with("", &field.sig)),
            ("unsigned", with(&value, "")),
            ("an unsigned clear", with("", "")),
            ("not base64", with(&value, "%%")),
        ] {
            assert_eq!(gated(&id, 1_000, PS, &pk, Some(&bad)), None, "{what}");
        }
        let dated = |at: i64| BackgroundField { at, ..(*field).clone() };
        assert_eq!(gated(&id, 1_000, PS, &pk, Some(&dated(999))), None, "chosen at another moment");
        let later = super::super::signed_field::sign(SIG_DOMAIN, &kp, &id, 1_000, PS, &signed_words(1_001, &value));
        let later = BackgroundField { value: value.clone(), at: 1_001, sig: later };
        assert_eq!(gated(&id, 1_000, PS, &pk, Some(&later)), None, "a choice the profile cannot know yet");
        let old = own_field(&kp, &id, 1_000, Some(PS), &value, 7).unwrap();
        assert_eq!(gated(&id, 1_000, PS, &pk, Some(&old)).map(|g| g.at), Some(7), "an old choice, carried on");
        let ahead = own_field(&kp, &id, 1_000, Some(PS), &value, 9_000).unwrap();
        assert!(gated(&id, 1_000, PS, &pk, Some(&ahead)).is_some(), "our own stamp from a clock once ahead");
        let (other, _, other_pk) = keys(0x52);
        let forged = own_field(&other, &id, 1_000, Some(PS), &value, 1_000).unwrap();
        assert_eq!(gated(&id, 1_000, PS, &pk, Some(&forged)), None, "another key's signature");
        assert_eq!(gated(&id, 1_000, PS, &other_pk, Some(&forged)), None, "another key altogether");
        // A colour's signature over the very same bytes never stands in.
        let colour = super::super::name_color::sign(&kp, &id, 1_000, Some(PS), Some(&value)).unwrap();
        assert_eq!(gated(&id, 1_000, PS, &pk, Some(&with(&value, &colour))), None, "another field's signature");
        assert!(own_field(&kp, &id, 1_000, None, &value, 1_000).is_none(), "an unsigned profile carries none");
    }

    #[test]
    fn background_a_signed_other_value_is_a_clear_and_a_long_one_is_never_relayed() {
        let (kp, id, pk) = keys(0x53);
        let clear = own_field(&kp, &id, 5, Some(PS), "", 5).unwrap();
        assert_eq!(gated(&id, 5, PS, &pk, Some(&clear)).map(|g| (g.shown, g.signed)), Some(("", Some(""))));
        let later = own_field(&kp, &id, 5, Some(PS), "2:something newer", 5).unwrap();
        assert_eq!(
            gated(&id, 5, PS, &pk, Some(&later)).map(|g| (g.shown, g.signed)),
            Some(("", Some("2:something newer"))),
        );
        let (edge, long) = ("2".repeat(RELAY_MAX), "2".repeat(RELAY_MAX + 1));
        let at_edge = own_field(&kp, &id, 5, Some(PS), &edge, 5).unwrap();
        assert_eq!(gated(&id, 5, PS, &pk, Some(&at_edge)).unwrap().signed, Some(edge.as_str()));
        let past = own_field(&kp, &id, 5, Some(PS), &long, 5).unwrap();
        assert_eq!(gated(&id, 5, PS, &pk, Some(&past)).map(|g| (g.shown, g.signed)), Some(("", None)));

        let field = own_field(&kp, &id, 5, Some(PS), "2:x", 5).unwrap();
        let pass = |at: i64, ps: &str| relayable(&id, at, ps, &pk, Some("2:x".into()), Some(5), Some(field.sig.clone()));
        assert_eq!(pass(5, PS), Some(field.clone()), "exactly what was signed rides on");
        assert_eq!(pass(6, PS), None, "a field held over from an older profile");
        assert_eq!(pass(5, PS2), None, "or from another profile of the stamp");
    }

    #[test]
    fn background_signature_payload_is_pinned() {
        // Pinned: a change here strands every stored and in-flight signature.
        let value = format!("1:{}", hash(0xab));
        let payload = super::super::signed_field::payload(
            SIG_DOMAIN, "12D3KooWTest", 1_700_000_000_000, "cHJvZmlsZQ==", &signed_words(1_690_000_000_000, &value),
        );
        assert_eq!(String::from_utf8(payload).unwrap(), "hollow-profile-bg1:5939968ce43fad21d0dc5ff49e5869d2d74276b6be105cb69c93b87f78d866ff");
    }
}
