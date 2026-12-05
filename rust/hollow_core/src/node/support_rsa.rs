//! The RSA half of a support credential, pinned to ONE variant of RFC 9474:
//! RSABSSA-SHA384-PSS-Deterministic over RSA-3072. The app compiles this file and
//! the shop's `hollowpack` binary `#[path]`-includes it, because a second
//! definition of the variant anywhere else would be a second protocol. Keys
//! travel as DER (SPKI public, PKCS#8 secret; PKCS#1 also parses), and the
//! bytes the issuer signed are never re-encoded. The only dependency is the
//! RFC 9474 crate; `support_rsa_fixtures/` pins what its 0.17.2 made.

// The issuing half (keygen, secret keys, blind_sign) belongs to the CLI; the app
// compiles it, because this is one file, and never calls it.
#![allow(dead_code)]

use blind_rsa_signatures::{
    BlindSignature, BlindingResult, DefaultRng, Deterministic, KeyPair, PublicKey, SecretKey,
    Sha384, Signature, PSS,
};

/// The RFC 9474 variant of every support credential.
pub type SupportPublicKey = PublicKey<Sha384, PSS, Deterministic>;
pub type SupportSecretKey = SecretKey<Sha384, PSS, Deterministic>;
pub type SupportKeyPair = KeyPair<Sha384, PSS, Deterministic>;

/// Modulus size of an issuing key. 3072 bits: 384-byte signatures, which is
/// what bounds a credential entry at about 1.4 KB.
pub const MODULUS_BITS: usize = 3072;
/// A blinded message, a blind signature and a signature are all exactly the
/// modulus in bytes.
pub const MODULUS_BYTES: usize = MODULUS_BITS / 8;

/// A fresh issuing key pair, as (secret PKCS#8 DER, public SPKI DER).
pub fn generate_issuing_key() -> Result<(Vec<u8>, Vec<u8>), String> {
    let kp = SupportKeyPair::generate(&mut DefaultRng, MODULUS_BITS)
        .map_err(|e| format!("RSA key generation failed: {e}"))?;
    let sk = kp.sk.to_der().map_err(|e| format!("secret key encoding failed: {e}"))?;
    let pk = kp.pk.to_der().map_err(|e| format!("public key encoding failed: {e}"))?;
    Ok((sk, pk))
}

/// Parse an issuing PUBLIC key. Refuses anything but 3072-bit RSA with a
/// standard exponent: a credential under a 2048-bit key is not one this
/// protocol issued.
pub fn public_key_from_der(der: &[u8]) -> Result<SupportPublicKey, String> {
    let pk = SupportPublicKey::from_der(der).map_err(|e| format!("bad issuing key: {e}"))?;
    // The modulus's top bit is set, so its big-endian length IS the key size.
    if pk.components().n().len() != MODULUS_BYTES {
        return Err("bad issuing key: not RSA-3072".into());
    }
    Ok(pk)
}

/// Parse an issuing SECRET key (the shop's side).
pub fn secret_key_from_der(der: &[u8]) -> Result<SupportSecretKey, String> {
    let sk = SupportSecretKey::from_der(der).map_err(|e| format!("bad issuing secret key: {e}"))?;
    if sk.components().n().len() != MODULUS_BYTES {
        return Err("bad issuing secret key: not RSA-3072".into());
    }
    Ok(sk)
}

/// Blind `message` under `pk`. Returns the blinded message to send and the
/// secret blinding state to finalize with; the state never leaves the client.
pub fn blind(pk: &SupportPublicKey, message: &[u8]) -> Result<(Vec<u8>, BlindingResult), String> {
    let result = pk
        .blind(&mut DefaultRng, message)
        .map_err(|e| format!("blinding failed: {e}"))?;
    Ok((result.blind_message.0.clone(), result))
}

/// The shop's side: sign a blinded message with the listing's secret key.
/// The signer never sees the message and cannot pick which identity it is
/// vouching for; that is the whole privacy property.
pub fn blind_sign(sk: &SupportSecretKey, blinded: &[u8]) -> Result<Vec<u8>, String> {
    if blinded.len() != MODULUS_BYTES {
        return Err("the blinded message has the wrong length".into());
    }
    let sig = sk
        .blind_sign(blinded)
        .map_err(|e| format!("blind signing failed: {e}"))?;
    Ok(sig.0)
}

/// Unblind and verify: the credential's signature, or why it is not one.
pub fn finalize(
    pk: &SupportPublicKey,
    blinding: &BlindingResult,
    blind_sig: &[u8],
    message: &[u8],
) -> Result<Vec<u8>, String> {
    if blind_sig.len() != MODULUS_BYTES {
        return Err("the blind signature has the wrong length".into());
    }
    let sig = pk
        .finalize(&BlindSignature(blind_sig.to_vec()), blinding, message)
        .map_err(|e| format!("the shop's signature did not verify: {e}"))?;
    Ok(sig.0)
}

/// Verify a finished signature over `message` under `pk`.
pub fn verify(pk: &SupportPublicKey, signature: &[u8], message: &[u8]) -> bool {
    signature.len() == MODULUS_BYTES
        && pk.verify(&Signature(signature.to_vec()), None, message).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use blind_rsa_signatures::{BlindMessage, Secret};

    /// Keys and signatures made by blind-rsa-signatures 0.17.2, the crate every
    /// shipped app and the shop's stored listing keys were made with.
    const V0172: &str = include_str!("support_rsa_fixtures/blind_rsa_0_17_2.json");

    fn fixture() -> serde_json::Value {
        serde_json::from_str(V0172).expect("fixture")
    }

    fn hx(v: &serde_json::Value, k: &str) -> Vec<u8> {
        hex::decode(v[k].as_str().expect(k)).expect(k)
    }

    #[test]
    fn keys_made_by_0_17_2_parse_and_encode_unchanged() {
        let f = fixture();
        let (pk_der, sk_der) = (hx(&f, "pk_der"), hx(&f, "sk_der"));
        let pk = public_key_from_der(&pk_der).expect("0.17.2 public key");
        let sk = secret_key_from_der(&sk_der).expect("0.17.2 secret key");
        assert_eq!(pk.to_der().unwrap(), pk_der);
        assert_eq!(sk.to_der().unwrap(), sk_der);
        assert_eq!(sk.public_key().unwrap().to_der().unwrap(), pk_der);

        // A key made today has the 0.17.2 shape: SPKI public, PKCS#8 secret,
        // e = 65537, so a shipped app parses what the shop mints next.
        let (new_sk, new_pk) = generate_issuing_key().expect("keygen");
        assert_eq!(new_pk.len(), pk_der.len());
        assert_eq!(new_pk[..32], pk_der[..32], "SPKI header and modulus length");
        assert_eq!(new_pk[new_pk.len() - 5..], pk_der[pk_der.len() - 5..], "exponent");
        assert_eq!(new_sk[4..23], sk_der[4..23], "PKCS#8 version, algorithm, key tag");
        secret_key_from_der(&new_sk).expect("new secret key");
        public_key_from_der(&new_pk).expect("new public key");
    }

    #[test]
    fn blind_signatures_made_by_0_17_2_reproduce_byte_for_byte() {
        let f = fixture();
        let pk = public_key_from_der(&hx(&f, "pk_der")).unwrap();
        let sk = secret_key_from_der(&hx(&f, "sk_der")).unwrap();
        let samples = f["samples"].as_array().unwrap();
        assert!(!samples.is_empty());
        for s in samples {
            let (message, blinded) = (hx(s, "message"), hx(s, "blinded"));
            let (blind_sig, sig) = (hx(s, "blind_sig"), hx(s, "sig"));
            // The shop's side: the RSA private operation is deterministic, so
            // the same blinded message must give the same bytes.
            assert_eq!(blind_sign(&sk, &blinded).unwrap(), blind_sig);
            // The app's side: the 0.17.2 blinding state unblinds to the same
            // signature, which verifies.
            let state = BlindingResult {
                blind_message: BlindMessage(blinded),
                secret: Secret(hx(s, "unblinder")),
                msg_randomizer: None,
            };
            assert_eq!(finalize(&pk, &state, &blind_sig, &message).unwrap(), sig);
            assert!(verify(&pk, &sig, &message));
        }
    }

    #[test]
    fn verify_refuses_a_changed_signature_or_message() {
        let f = fixture();
        let pk = public_key_from_der(&hx(&f, "pk_der")).unwrap();
        let s = &f["samples"][0];
        let (message, sig) = (hx(s, "message"), hx(s, "sig"));
        assert!(verify(&pk, &sig, &message));
        let mut bad = sig.clone();
        bad[100] ^= 1;
        assert!(!verify(&pk, &bad, &message));
        let mut other = message.clone();
        *other.last_mut().unwrap() ^= 1;
        assert!(!verify(&pk, &sig, &other));
        assert!(!verify(&pk, &sig[..MODULUS_BYTES - 1], &message));
        let mut long = sig.clone();
        long.push(0);
        assert!(!verify(&pk, &long, &message));
        // Another sample's signature is not this message's.
        assert!(!verify(&pk, &hx(&f["samples"][1], "sig"), &message));
    }

    #[test]
    fn finalize_refuses_a_blind_signature_that_does_not_verify() {
        let f = fixture();
        let pk = public_key_from_der(&hx(&f, "pk_der")).unwrap();
        let s = &f["samples"][0];
        let state = BlindingResult {
            blind_message: BlindMessage(hx(s, "blinded")),
            secret: Secret(hx(s, "unblinder")),
            msg_randomizer: None,
        };
        let mut blind_sig = hx(s, "blind_sig");
        blind_sig[7] ^= 1;
        assert!(finalize(&pk, &state, &blind_sig, &hx(s, "message")).is_err());
        assert!(finalize(&pk, &state, &hx(s, "blind_sig")[1..], &hx(s, "message")).is_err());
        let sk = secret_key_from_der(&hx(&f, "sk_der")).unwrap();
        assert!(blind_sign(&sk, &hx(s, "blinded")[1..]).is_err());
    }

    #[test]
    fn a_key_that_is_not_rsa_3072_is_refused() {
        let kp = SupportKeyPair::generate(&mut DefaultRng, 2048).expect("keygen");
        assert!(public_key_from_der(&kp.pk.to_der().unwrap()).is_err());
        assert!(secret_key_from_der(&kp.sk.to_der().unwrap()).is_err());
    }
}
