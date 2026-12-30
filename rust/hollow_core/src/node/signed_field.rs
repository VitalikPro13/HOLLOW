//! Profile fields that sit OUTSIDE `hollow-profile2` under a master signature of their
//! own ([`super::name_color`], [`super::profile_background`]).
//!
//! A new field inside that signature would make every shipped client refuse the WHOLE
//! profile. Outside it, a field is signed over (master, the profile's `updated_at`, that
//! profile's own signature, value) under its own domain, so it can be neither rewritten
//! nor stripped nor moved onto another profile or into another field.

use base64::Engine;

use crate::identity::native_identity::NativeKeypair;

/// The bytes a field signature covers. Length-prefixed, so one segment can never
/// impersonate the next boundary; `domain` names exactly one field.
pub(crate) fn payload(domain: &str, master: &str, updated_at: i64, profile_sig: &str, value: &str) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(updated_at.to_le_bytes());
    for part in [master, profile_sig, value] {
        h.update((part.len() as u64).to_le_bytes());
        h.update(part.as_bytes());
    }
    format!("{domain}:{}", hex::encode(h.finalize())).into_bytes()
}

/// OUR field for the profile stamped `updated_at` and signed `profile_sig`, signed.
pub(crate) fn sign(domain: &str, kp: &NativeKeypair, master: &str, updated_at: i64, profile_sig: &str, value: &str) -> String {
    let sig = kp.sign(&payload(domain, master, updated_at, profile_sig, value));
    base64::engine::general_purpose::STANDARD.encode(sig)
}

/// What WE sign of a stored field when we announce our profile, `None` = say nothing, so
/// receivers keep what they hold. The column is NULL until this identity's value reaches
/// this device: a device that was updated after its sibling set the field must not sign a
/// clear over it. A value a later build signed and we cannot read is stored as `""` beside
/// its exact words, and is repeated in those words.
pub(crate) fn to_announce<'a>(shown: Option<&'a str>, sig: Option<&str>, signed: Option<&'a str>) -> Option<&'a str> {
    match shown? {
        "" if sig.is_some() => signed,
        shown => Some(shown),
    }
}

/// `true` = `master` itself signed `value` for exactly that profile. `pk_b64` must derive
/// `master`: a real signature by someone else is not this identity's.
pub(crate) fn verify(
    domain: &str,
    master: &str,
    updated_at: i64,
    profile_sig: &str,
    value: &str,
    sig_b64: Option<&str>,
    pk_b64: Option<&str>,
) -> bool {
    let (Some(sig), Some(pk)) = (sig_b64, pk_b64) else {
        return false;
    };
    let b64 = base64::engine::general_purpose::STANDARD;
    let (Ok(pk), Ok(sig)) = (b64.decode(pk), b64.decode(sig)) else {
        return false;
    };
    if NativeKeypair::peer_id_from_pubkey_protobuf(&pk).as_deref() != Some(master) {
        return false;
    }
    NativeKeypair::verify_peer_signature(&pk, &sig, &payload(domain, master, updated_at, profile_sig, value))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::to_announce;

    /// Only a value this device knows is signed: never heard and too long to repeat are
    /// silence, never a clear.
    #[test]
    fn signed_field_announces_only_what_this_device_knows() {
        assert_eq!(to_announce(None, None, None), None, "never heard of");
        assert_eq!(to_announce(Some(""), None, None), Some(""), "our own Remove");
        assert_eq!(to_announce(Some("1:a"), None, None), Some("1:a"), "our own pick");
        assert_eq!(to_announce(Some("1:a"), Some("s"), Some("1:a")), Some("1:a"), "a sibling's");
        assert_eq!(to_announce(Some(""), Some("s"), Some("")), Some(""), "a sibling's Remove");
        assert_eq!(to_announce(Some(""), Some("s"), Some("2:x")), Some("2:x"), "a later build's, word for word");
        assert_eq!(to_announce(Some(""), Some("s"), None), None, "a later build's, too long to keep");
    }
}
