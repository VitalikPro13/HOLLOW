//! The profile card: the name and avatar a person shows to someone it is not close
//! to (A28): either side of a pending friend request, the other people in a meeting,
//! the members of a server it asked to join. The rest of a profile goes only to our
//! own devices, friends and co-members.

use base64::Engine;

use crate::identity::native_identity::NativeKeypair;

use super::types::{SealedCard, SignedCard};

const SEAL_DOMAIN: &[u8] = b"hollow-card-seal1";

/// Our own card, signed now from the stored profile. `None` with no name to show.
pub(crate) fn own_card(master_keypair: &NativeKeypair, db_path: &str, db_passphrase: &str) -> Option<SignedCard> {
    let master = master_keypair.peer_id();
    let store = crate::storage::MessageStore::lease(db_path, db_passphrase).ok()?;
    let profile = store.load_profile(&master).ok().flatten()?;
    if profile.display_name.trim().is_empty() {
        return None;
    }
    let avatar_hash = super::social::profile_blob_hash(profile.avatar_bytes.as_deref());
    let payload = super::crypto_handler::card_signing_payload(&master, profile.updated_at, &profile.display_name, &avatar_hash);
    let pk = base64::engine::general_purpose::STANDARD.encode(master_keypair.public_key_protobuf());
    let (Some(sig), Some(pk)) = super::crypto_handler::sign_message(master_keypair, &pk, &payload) else {
        return None;
    };
    let stream_overlay = super::overlay::own_field(&store, &master).map(Box::new);
    Some(SignedCard { master, display_name: profile.display_name, avatar_hash, updated_at: profile.updated_at, sig, pk, stream_overlay })
}

/// Our own avatar bytes, for a card pulled by someone who lacks them.
pub(crate) fn own_avatar(master: &str, db_path: &str, db_passphrase: &str) -> Option<Vec<u8>> {
    crate::storage::MessageStore::lease(db_path, db_passphrase)
        .ok()?
        .load_profile(master)
        .ok()
        .flatten()?
        .avatar_bytes
        .filter(|b| !b.is_empty())
}

/// Whether `card` is its master's own, within the profile name limit.
pub(crate) fn card_holds(card: &SignedCard) -> bool {
    card.display_name.len() <= super::social::PROFILE_NAME_MAX_BYTES
        && (card.avatar_hash.is_empty() || crate::crdt::valid_emote_hash(&card.avatar_hash))
        && super::crypto_handler::verify_message_signature(
            &card.master,
            Some(&card.sig),
            Some(&card.pk),
            &super::crypto_handler::card_signing_payload(&card.master, card.updated_at, &card.display_name, &card.avatar_hash),
        )
}

fn seal_cipher(local_master: &str, other_master: &str) -> Option<aes_gcm::Aes256Gcm> {
    let key = super::dm_room::pair_key(local_master, other_master, SEAL_DOMAIN)?;
    <aes_gcm::Aes256Gcm as aes_gcm::KeyInit>::new_from_slice(key.as_slice()).ok()
}

fn seal_aad(requester: &str, target: &str, requested_at: i64) -> Vec<u8> {
    [SEAL_DOMAIN, b"\0", requester.as_bytes(), b"\0", target.as_bytes(), &requested_at.to_le_bytes()].concat()
}

/// What a sealed card holds: the signed card and a base64 WebP thumbnail of its
/// avatar, which only the two sides of a pending friend request ever see.
#[derive(serde::Serialize, serde::Deserialize)]
struct SealedBody {
    #[serde(flatten)]
    card: SignedCard,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    thumb: String,
}

/// A sealed card that opened: the card, and its thumbnail as we may keep and paint it.
pub(crate) struct OpenedCard {
    pub card: SignedCard,
    pub thumb: Option<Vec<u8>>,
}

/// Our card and our avatar's thumbnail, sealed to the other side of a pending friend
/// request stamped `requested_at`.
pub(crate) fn sealed_own_card(
    master_keypair: &NativeKeypair,
    other_master: &str,
    requested_at: i64,
    db_path: &str,
    db_passphrase: &str,
) -> Option<SealedCard> {
    let card = own_card(master_keypair, db_path, db_passphrase)?;
    let thumb = (!card.avatar_hash.is_empty())
        .then(|| own_avatar(&card.master, db_path, db_passphrase))
        .flatten()
        .and_then(|avatar| super::image_convert::encode_card_thumb(&avatar));
    seal_for(&card, thumb.as_deref(), other_master, requested_at)
}

/// Our card sealed to one friend-request target: only the two identities can open
/// it, so the relay that carries the request never reads the name or sees the face.
pub(crate) fn seal_for(card: &SignedCard, thumb: Option<&[u8]>, target_master: &str, requested_at: i64) -> Option<SealedCard> {
    use aes_gcm::aead::{Aead, Payload};
    let thumb = thumb.map(|t| base64::engine::general_purpose::STANDARD.encode(t)).unwrap_or_default();
    let plain = serde_json::to_vec(&SealedBody { card: card.clone(), thumb }).ok()?;
    let mut nonce = [0u8; 12];
    getrandom::fill(&mut nonce).ok()?;
    let aad = seal_aad(&card.master, target_master, requested_at);
    let ct = seal_cipher(&card.master, target_master)?
        .encrypt(aes_gcm::Nonce::from_slice(&nonce), Payload { msg: &plain, aad: &aad })
        .ok()?;
    let engine = base64::engine::general_purpose::STANDARD;
    Some(SealedCard { nonce: engine.encode(nonce), ct: engine.encode(ct) })
}

/// The card a friend request from `requester_master` sealed to us, if it opens and
/// is that requester's own. A thumbnail that fails its gate is dropped, never the card.
pub(crate) fn open_from(sealed: &SealedCard, local_master: &str, requester_master: &str, requested_at: i64) -> Option<OpenedCard> {
    use aes_gcm::aead::{Aead, Payload};
    let engine = base64::engine::general_purpose::STANDARD;
    let nonce: [u8; 12] = engine.decode(&sealed.nonce).ok()?.try_into().ok()?;
    let ct = engine.decode(&sealed.ct).ok()?;
    let aad = seal_aad(requester_master, local_master, requested_at);
    let plain = seal_cipher(local_master, requester_master)?
        .decrypt(aes_gcm::Nonce::from_slice(&nonce), Payload { msg: &ct, aad: &aad })
        .ok()?;
    let SealedBody { card, thumb } = serde_json::from_slice(&plain).ok()?;
    if card.master != requester_master || !card_holds(&card) {
        return None;
    }
    // Unsigned on purpose: only the pair key seals it, and its owner may show any picture.
    let thumb = super::image_convert::card_thumb_for_display(&thumb);
    Some(OpenedCard { card, thumb })
}

/// Keep a sealed card's thumbnail on the pending friend row of the request it came
/// with (`master`, `direction`, `requested_at`), and nowhere else. `None` clears an
/// older one. Returns whether the row changed.
pub(crate) fn keep_thumb(
    store: &crate::storage::MessageStore,
    master: &str,
    direction: &str,
    requested_at: i64,
    thumb: Option<&[u8]>,
) -> bool {
    store.set_friend_card_thumb(master, direction, requested_at, thumb).unwrap_or(false)
}

fn stored(card: &SignedCard) -> crate::storage::messages::StoredCard {
    crate::storage::messages::StoredCard {
        master: card.master.clone(),
        display_name: card.display_name.clone(),
        updated_at: card.updated_at,
        avatar_hash: card.avatar_hash.clone(),
        sig: card.sig.clone(),
        pk: card.pk.clone(),
    }
}

/// Keep `card` as `master`'s newest signed card, when it is that master's own. Only the
/// card: a co-member's full profile stays what decides how we show them. `ceiling` is
/// the frame's [`super::frame_auth::stamp_ceiling`].
pub(crate) fn keep_card(card: &SignedCard, master: &str, ceiling: i64, db_path: &str, db_passphrase: &str) -> bool {
    if card.master != master
        || !card_holds(card)
        || super::social::profile_from_the_future(&card.master, card.updated_at, ceiling)
    {
        return false;
    }
    let Ok(st) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return false };
    super::overlay::ingest_field(&st, &card.master, card.stream_overlay.as_deref(), ceiling, None);
    st.save_signed_card(&stored(card)).unwrap_or(false)
}

/// Store a card that `card_holds` passed, with the avatar when its bytes hash to the
/// signed hash, unless it is stamped past `ceiling` (the frame's
/// [`super::frame_auth::stamp_ceiling`]). Returns whether anything was written.
pub(crate) fn store_card(card: &SignedCard, avatar: Option<&[u8]>, ceiling: i64, db_path: &str, db_passphrase: &str) -> bool {
    if super::social::profile_from_the_future(&card.master, card.updated_at, ceiling) {
        return false;
    }
    let avatar = avatar
        .filter(|b| super::social::profile_blob_hash(Some(b)) == card.avatar_hash)
        .and_then(|b| {
            super::social::gated_profile_image(
                &card.master, "card avatar", super::image_convert::PROFILE_AVATAR_RECV_MAX_BYTES, Some(b),
            )
        });
    crate::storage::MessageStore::lease(db_path, db_passphrase)
        .ok()
        .and_then(|st| {
            // Two devices of one identity can sign different cards at one stamp; the
            // higher signature replaces the other, as `save_signed_card` decides.
            let won_tie = st.load_signed_card(&card.master).is_some_and(|held| held.updated_at == card.updated_at && card.sig > held.sig);
            let _ = st.save_signed_card(&stored(card));
            let written = if won_tie {
                st.replace_tied_profile_card(&card.master, &card.display_name, card.updated_at, &card.avatar_hash, avatar)
            } else {
                st.save_profile_card(&card.master, &card.display_name, card.updated_at, &card.avatar_hash, avatar)
            }
            .ok();
            // After the card, so a first card made the row the field lives on.
            super::overlay::ingest_field(&st, &card.master, card.stream_overlay.as_deref(), ceiling, None);
            written
        })
        .unwrap_or(false)
}

/// A card a peer sealed to us, its plaintext of the peer's choosing (fuzzing and its
/// replay tests).
#[cfg(any(fuzzing, test))]
pub(crate) mod fuzz_hooks {
    use super::*;

    pub(crate) fn open(plain: &[u8]) {
        use aes_gcm::aead::{Aead, Payload};
        static PAIR: std::sync::OnceLock<(String, String)> = std::sync::OnceLock::new();
        let (us, them) = PAIR.get_or_init(|| {
            let us = NativeKeypair::from_secret_bytes(&[1; 32]);
            let them = NativeKeypair::from_secret_bytes(&[2; 32]);
            super::super::dm_room::register(&us);
            super::super::dm_room::register(&them);
            (us.peer_id(), them.peer_id())
        });
        let nonce = [7u8; 12];
        let aad = seal_aad(them, us, 5);
        let Some(cipher) = seal_cipher(them, us) else { return };
        let Ok(ct) = cipher.encrypt(aes_gcm::Nonce::from_slice(&nonce), Payload { msg: plain, aad: &aad }) else { return };
        let engine = base64::engine::general_purpose::STANDARD;
        let sealed = SealedCard { nonce: engine.encode(nonce), ct: engine.encode(ct) };
        let _ = open_from(&sealed, us, them, 5);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes_gcm::aead::{Aead, Payload};

    fn keypair(seed: u8) -> NativeKeypair {
        NativeKeypair::from_secret_bytes(&[seed; 32])
    }

    fn genuine_card(owner: &NativeKeypair, name: &str) -> SignedCard {
        card_with(owner, name, "")
    }

    fn card_with(owner: &NativeKeypair, name: &str, avatar_hash: &str) -> SignedCard {
        let master = owner.peer_id();
        let payload = crate::node::crypto_handler::card_signing_payload(&master, 7, name, avatar_hash);
        let pk = base64::engine::general_purpose::STANDARD.encode(owner.public_key_protobuf());
        let (Some(sig), Some(pk)) = crate::node::crypto_handler::sign_message(owner, &pk, &payload) else {
            panic!("signing never fails");
        };
        SignedCard { master, display_name: name.into(), avatar_hash: avatar_hash.into(), updated_at: 7, sig, pk, stream_overlay: None }
    }

    /// D6: a card is kept only for the identity that signed it.
    #[test]
    fn a_card_is_kept_only_for_its_signer() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("m.db").to_string_lossy().into_owned();
        let key = "ab".repeat(32);
        let (a, b, c) = (keypair(53), keypair(54), keypair(55));
        let a_card = genuine_card(&a, "Ay");
        assert!(!keep_card(&a_card, &c.peer_id(), i64::MAX, &db, &key), "a card kept for someone else");
        assert!(keep_card(&a_card, &a.peer_id(), i64::MAX, &db, &key));
        let store = crate::storage::MessageStore::open(&db, &key).unwrap();
        assert_eq!(store.load_signed_card(&a.peer_id()).map(|c| c.display_name), Some("Ay".to_string()));
        assert!(store.load_signed_card(&b.peer_id()).is_none(), "a card nobody handed us");
    }

    /// `card` sealed under the `sealer`/`target` pair secret, whoever the card names.
    fn seal_as(card: &SignedCard, sealer: &str, target: &str, ts: i64) -> SealedCard {
        let ct = seal_cipher(sealer, target)
            .expect("sealer registered")
            .encrypt(aes_gcm::Nonce::from_slice(&[9u8; 12]), Payload {
                msg: &serde_json::to_vec(card).unwrap(),
                aad: &seal_aad(sealer, target, ts),
            })
            .unwrap();
        let engine = base64::engine::general_purpose::STANDARD;
        SealedCard { nonce: engine.encode([9u8; 12]), ct: engine.encode(ct) }
    }

    #[test]
    fn a_sealed_card_naming_another_master_is_refused() {
        let (a, b, c) = (keypair(41), keypair(42), keypair(43));
        for k in [&a, &b, &c] {
            crate::node::dm_room::register(k);
        }
        let (a_id, b_id, c_id) = (a.peer_id(), b.peer_id(), c.peer_id());

        let own = seal_as(&genuine_card(&c, "Cee"), &c_id, &b_id, 100);
        assert!(open_from(&own, &b_id, &c_id, 100).is_some(), "the requester's own card opens");
        assert!(open_from(&own, &b_id, &c_id, 100).unwrap().thumb.is_none(), "a bare card carries no thumb");

        // C holds A's genuine signed card and seals it inside its own request to B.
        let borrowed = seal_as(&genuine_card(&a, "Ay"), &c_id, &b_id, 100);
        assert!(open_from(&borrowed, &b_id, &c_id, 100).is_none(), "C cannot show B someone else's card");
        assert!(open_from(&borrowed, &b_id, &a_id, 100).is_none(), "nor can it pass for a request from A");
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_fn(w, h, |x, y| image::Rgba([(x * 3) as u8, (y * 5) as u8, 90, 255]));
        let mut out = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    /// Decision D: a pending request's card carries a thumbnail of the avatar, and what
    /// comes out the other side is our own re-encode of it.
    #[test]
    fn a_sealed_card_carries_its_thumb_reencoded() {
        let (a, b) = (keypair(44), keypair(45));
        for k in [&a, &b] {
            crate::node::dm_room::register(k);
        }
        let (a_id, b_id) = (a.peer_id(), b.peer_id());
        let card = genuine_card(&a, "Ay");
        let thumb = crate::node::image_convert::encode_card_thumb(&png(512, 512)).unwrap();

        let opened = open_from(&seal_for(&card, Some(&thumb), &b_id, 100).unwrap(), &b_id, &a_id, 100).expect("opens");
        assert_eq!(opened.card, card);
        let shown = opened.thumb.expect("the thumb rides inside the seal");
        assert_ne!(shown, thumb, "the peer's bytes were kept as they came");
        let (w, h) = crate::node::image_convert::webp_header_dimensions(&shown).expect("a WebP");
        assert!(w <= crate::node::image_convert::CARD_THUMB_DIM && h <= crate::node::image_convert::CARD_THUMB_DIM);

        let bare = open_from(&seal_for(&card, None, &b_id, 100).unwrap(), &b_id, &a_id, 100).expect("opens");
        assert!(bare.thumb.is_none(), "no thumb sealed, none shown");
    }

    /// Decision D: a thumb over the byte or side ceiling, or one that does not decode,
    /// is dropped whole; the card it came with still opens.
    #[test]
    fn an_oversize_or_garbage_thumb_is_dropped_whole() {
        use crate::node::image_convert::{CARD_THUMB_MAX_BYTES, convert_to_webp_lossless, convert_to_webp_preview, encode_card_thumb};
        let engine = base64::engine::general_purpose::STANDARD;
        let (a, b) = (keypair(46), keypair(47));
        for k in [&a, &b] {
            crate::node::dm_room::register(k);
        }
        let (a_id, b_id) = (a.peer_id(), b.peer_id());
        let card = genuine_card(&a, "Ay");
        let seal_body = |thumb: String| {
            let plain = serde_json::to_vec(&SealedBody { card: card.clone(), thumb }).unwrap();
            let ct = seal_cipher(&a_id, &b_id)
                .unwrap()
                .encrypt(aes_gcm::Nonce::from_slice(&[7u8; 12]), Payload { msg: &plain, aad: &seal_aad(&a_id, &b_id, 100) })
                .unwrap();
            SealedCard { nonce: engine.encode([7u8; 12]), ct: engine.encode(ct) }
        };

        let fits = encode_card_thumb(&png(256, 256)).unwrap();
        assert!(open_from(&seal_body(engine.encode(&fits)), &b_id, &a_id, 100).unwrap().thumb.is_some(), "control");
        let padded = |len: usize| {
            let mut t = fits.clone();
            t.resize(len, 0);
            engine.encode(t)
        };
        let (wide, ..) = convert_to_webp_preview(&png(97, 8), 200).unwrap();
        let noise = image::RgbaImage::from_fn(64, 64, |x, y| {
            let n = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)).wrapping_mul(2_246_822_519);
            image::Rgba([(n >> 24) as u8, (n >> 16) as u8, (n >> 8) as u8, 255])
        });
        let mut noise_png = Vec::new();
        noise.write_to(&mut std::io::Cursor::new(&mut noise_png), image::ImageFormat::Png).unwrap();
        let (heavy, ..) = convert_to_webp_lossless(&noise_png).unwrap();
        assert!((CARD_THUMB_MAX_BYTES + 1..3 * CARD_THUMB_MAX_BYTES).contains(&heavy.len()), "{} bytes", heavy.len());
        for (what, thumb) in [
            ("a real WebP over the cap", engine.encode(&heavy)),
            ("one byte over the cap", padded(CARD_THUMB_MAX_BYTES + 1)),
            ("far over the cap", padded(64 * 1024)),
            ("a side over the ceiling", engine.encode(&wide)),
            ("an undecodable body", engine.encode(&fits[..48])),
            ("not a WebP", engine.encode(png(8, 8))),
            ("not base64", "%%%".to_string()),
        ] {
            let opened = open_from(&seal_body(thumb), &b_id, &a_id, 100).unwrap_or_else(|| panic!("{what}: the card was lost"));
            assert_eq!(opened.card.display_name, "Ay");
            assert!(opened.thumb.is_none(), "{what} was kept");
        }
    }
}
