//! What our WebRTC legs may tell a peer about our network addresses (HOL-SEC-237).
//!
//! A leg with anyone who is not a friend or one of our own devices is relay-only on
//! our side unless the person allowed direct connections with non-friends; "Always
//! relay calls" makes every leg relay-only. [`relay_only_in`] is the ONE verdict:
//! Dart builds every peer connection from it (`peer_leg_relay_only` FFI, then
//! `iceTransportPolicy: relay`), which is the gate, since a connection built with
//! policy `all` sends checks from host sockets that tell the far side our address
//! whatever its signals say. [`outgoing`] is a signal scrub on top: the last point an
//! outgoing signal passes before it is sealed, where a non-relay candidate never
//! leaves. Share is not covered (STUN-only by design); forwarder legs carry no ICE
//! servers and drop only non-public host candidates toward the relay's forwarder
//! ([`strip_private_hosts`]).

use super::types::MessageEnvelope;

/// Settings row Dart writes for "Always relay calls".
pub(crate) const ALWAYS_RELAY_KEY: &str = "always_relay_calls";
/// Settings row Dart writes for "Direct connections with non-friends".
pub(crate) const DIRECT_NON_FRIENDS_KEY: &str = "direct_with_non_friends";

/// The decision, pure. `trusted` = a friend or one of our own devices.
pub(crate) fn relay_only(always_relay: bool, direct_with_non_friends: bool, trusted: bool, blocked: bool) -> bool {
    if always_relay || blocked {
        return true;
    }
    !trusted && !direct_with_non_friends
}

/// Whether `peer` (a device or a master) is trusted with a direct leg: one of our
/// own devices or a friend's, judged on the MASTER. A bare master id (G1), a revoked
/// device and anyone blocked never are; a device nobody places resolves to itself
/// and counts as a stranger. Reads no setting: the toggles are [`relay_only`]'s.
pub(crate) fn peer_trusted_in(store: &crate::storage::MessageStore, local_master: &str, peer: &str) -> bool {
    if super::blocklist::is_blocked(peer) || super::resolver::is_bare_master(peer) || super::resolver::is_revoked(peer) {
        return false;
    }
    if !local_master.is_empty() && super::resolver::same_identity(peer, local_master) {
        return true;
    }
    let master = super::resolver::resolve(peer);
    store.get_friend_status(&master).ok().flatten().as_deref() == Some("accepted")
}

/// Whether a leg with `peer` (a device or a master) is relay-only on our side, from
/// an open store: [`peer_trusted_in`] under the two toggles.
pub(crate) fn relay_only_in(store: &crate::storage::MessageStore, local_master: &str, peer: &str) -> bool {
    let on = |key: &str| store.load_setting(key).ok().flatten().as_deref() == Some("true");
    let blocked = super::blocklist::is_blocked(peer);
    relay_only(on(ALWAYS_RELAY_KEY), on(DIRECT_NON_FRIENDS_KEY), peer_trusted_in(store, local_master, peer), blocked)
}

/// [`relay_only_in`] read per signal from this node's own store, so a toggle reaches
/// the next signal. Fails closed: an unreadable store means relay only.
pub(crate) fn relay_only_with(db_path: &str, db_passphrase: &str, local_master: &str, peer: &str) -> bool {
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else {
        return true;
    };
    relay_only_in(&store, local_master, peer)
}

/// [`relay_only_with`] for the event loop: the store is read on the blocking pool.
pub(crate) async fn relay_only_with_off_loop(db_path: &str, db_passphrase: &str, local_master: &str, peer: &str) -> bool {
    let (db, pass, me, peer) = (db_path.to_string(), db_passphrase.to_string(), local_master.to_string(), peer.to_string());
    tokio::task::spawn_blocking(move || relay_only_with(&db, &pass, &me, &peer)).await.unwrap_or(true)
}

/// True for a candidate (`candidate:...` or `a=candidate:...`) of type relay, judged
/// by the token after `typ`, never a substring.
pub(crate) fn is_relay_candidate(candidate: &str) -> bool {
    let mut tokens = candidate.split_whitespace();
    while let Some(t) = tokens.next() {
        if t == "typ" {
            return tokens.next() == Some("relay");
        }
    }
    false
}

/// A relay candidate with its related address zeroed: gathered without the relay
/// policy, `raddr` names our server-reflexive address (libwebrtc's relay filter
/// zeroes it the same way).
pub(crate) fn clean_relay_candidate(candidate: &str) -> String {
    let mut tokens: Vec<&str> = candidate.split(' ').collect();
    for i in 1..tokens.len() {
        match tokens[i - 1] {
            "raddr" => tokens[i] = "0.0.0.0",
            "rport" => tokens[i] = "0",
            _ => {}
        }
    }
    tokens.join(" ")
}

/// `sdp` with every non-relay `a=candidate` line dropped and the connection
/// addresses (`c=`, `a=rtcp:`) zeroed: a description taken after gathering names
/// the default candidate there.
pub(crate) fn scrub_sdp(sdp: &str) -> String {
    let sep = if sdp.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out: Vec<String> = Vec::new();
    for line in sdp.split(sep) {
        if line.starts_with("a=candidate:") {
            if is_relay_candidate(line) {
                out.push(clean_relay_candidate(line));
            }
            continue;
        }
        if line.starts_with("c=IN IP4 ") {
            out.push("c=IN IP4 0.0.0.0".to_string());
            continue;
        }
        if line.starts_with("c=IN IP6 ") {
            out.push("c=IN IP6 ::".to_string());
            continue;
        }
        if line.starts_with("a=rtcp:") {
            let parts: Vec<&str> = line.split(' ').collect();
            if parts.len() == 4 && parts[1] == "IN" {
                let zero = if parts[2] == "IP6" { "::" } else { "0.0.0.0" };
                out.push(format!("{} IN {} {zero}", parts[0], parts[2]));
                continue;
            }
        }
        out.push(line.to_string());
    }
    out.join(sep)
}

/// Whether `addr` (a candidate's or `c=` line's address) may reach the relay's
/// forwarder: a public unicast address. Private (RFC 1918), shared (CGNAT
/// 100.64/10), unique-local, link-local, loopback, unspecified, multicast and
/// mDNS names are not; the forwarder is on the public internet and learns our
/// NAT's address from the checks anyway.
pub(crate) fn is_public_address(addr: &str) -> bool {
    use std::net::IpAddr;
    let Ok(ip) = addr.trim_matches(['[', ']']).parse::<IpAddr>() else {
        return false;
    };
    let v4_public = |v4: std::net::Ipv4Addr| {
        let [a, b, ..] = v4.octets();
        !(v4.is_private()
            || v4.is_loopback()
            || v4.is_link_local()
            || (a == 100 && (64..128).contains(&b))
            || a == 0
            || a >= 224)
    };
    match ip {
        IpAddr::V4(v4) => v4_public(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return v4_public(v4);
            }
            let first = v6.segments()[0];
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (first & 0xfe00) == 0xfc00
                || (first & 0xffc0) == 0xfe80)
        }
    }
}

/// `sdp` for a leg to the relay's forwarder: every candidate whose address is not
/// public is dropped and a non-public connection address (`c=`, `a=rtcp:`) zeroed,
/// so the operator's box never learns our LAN. Public candidates stay, or the leg
/// would not form.
pub(crate) fn strip_private_hosts(sdp: &str) -> String {
    let sep = if sdp.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out: Vec<String> = Vec::new();
    for line in sdp.split(sep) {
        if line.starts_with("a=candidate:") {
            // candidate:<foundation> <component> <transport> <priority> <address> <port> typ ...
            if line.split_whitespace().nth(4).is_some_and(is_public_address) {
                // A reflexive candidate's related address names the host socket.
                let raddr = line.split_whitespace().skip_while(|t| *t != "raddr").nth(1);
                out.push(if raddr.is_some_and(|a| !is_public_address(a)) {
                    clean_relay_candidate(line)
                } else {
                    line.to_string()
                });
            }
            continue;
        }
        if let Some(addr) = line.strip_prefix("c=IN IP4 ") {
            out.push(if is_public_address(addr) { line.to_string() } else { "c=IN IP4 0.0.0.0".to_string() });
            continue;
        }
        if let Some(addr) = line.strip_prefix("c=IN IP6 ") {
            out.push(if is_public_address(addr) { line.to_string() } else { "c=IN IP6 ::".to_string() });
            continue;
        }
        if line.starts_with("a=rtcp:") {
            let parts: Vec<&str> = line.split(' ').collect();
            if parts.len() == 4 && parts[1] == "IN" && !is_public_address(parts[3]) {
                let zero = if parts[2] == "IP6" { "::" } else { "0.0.0.0" };
                out.push(format!("{} IN {} {zero}", parts[0], parts[2]));
                continue;
            }
        }
        out.push(line.to_string());
    }
    out.join(sep)
}

/// One outgoing signal payload as a relay-only leg may send it: a raw SDP (the data
/// channel's offer and answer) or a JSON object whose top-level `sdp` is scrubbed
/// and whose non-relay `candidate` drops the whole signal (`None`). Anything else
/// (a bare call id, a state flag) leaves unchanged.
pub(crate) fn scrub_payload(payload: &str) -> Option<String> {
    if payload.trim_start().starts_with("v=") {
        return Some(scrub_sdp(payload));
    }
    let Ok(serde_json::Value::Object(mut obj)) = serde_json::from_str::<serde_json::Value>(payload) else {
        return Some(payload.to_string());
    };
    let mut changed = false;
    if let Some(serde_json::Value::String(c)) = obj.get_mut("candidate")
        && !c.is_empty()
    {
        if !is_relay_candidate(c) {
            return None;
        }
        *c = clean_relay_candidate(c);
        changed = true;
    }
    if let Some(serde_json::Value::String(sdp)) = obj.get_mut("sdp") {
        *sdp = scrub_sdp(sdp);
        changed = true;
    }
    Some(if changed { serde_json::Value::Object(obj).to_string() } else { payload.to_string() })
}

/// The gate every covered send runs: `payload` as it may leave toward `peer`, `None`
/// when the signal must not leave at all.
pub(crate) async fn outgoing(
    payload: String,
    peer: &str,
    local_master: &str,
    db_path: &str,
    db_passphrase: &str,
) -> Option<String> {
    if !relay_only_with_off_loop(db_path, db_passphrase, local_master, peer).await {
        return Some(payload);
    }
    let kept = scrub_payload(&payload);
    if kept.is_none() {
        hollow_log!("[HOLLOW-ICE] Kept back a direct candidate to {peer}: the leg is relay-only");
    }
    kept
}

/// Whether `peer` names nobody we know: no device we place, no master we hold. The
/// relay's own forwarder is such a peer (a relay naming a person is ignored where it
/// advertises one), so its legs get [`strip_private_hosts`].
pub(crate) fn names_no_person(peer: &str) -> bool {
    super::resolver::resolve(peer) == peer && !super::resolver::is_known_master(peer)
}

/// A client fwd envelope as it may leave toward `forwarder`: toward the relay's own
/// forwarder its SDP names no LAN address of ours.
pub(crate) fn fwd_envelope_for(envelope: MessageEnvelope, forwarder: &str) -> MessageEnvelope {
    if !names_no_person(forwarder) {
        return envelope;
    }
    strip_fwd_envelope(envelope)
}

/// [`strip_private_hosts`] on the SDP a client or feeding forwarder sends.
pub(crate) fn strip_fwd_envelope(envelope: MessageEnvelope) -> MessageEnvelope {
    match envelope {
        MessageEnvelope::FwdIngestOffer { origin, sdp } => {
            MessageEnvelope::FwdIngestOffer { origin, sdp: strip_private_hosts(&sdp) }
        }
        MessageEnvelope::FwdEgressAnswer { origin, sdp } => {
            MessageEnvelope::FwdEgressAnswer { origin, sdp: strip_private_hosts(&sdp) }
        }
        other => other,
    }
}

/// Whether our embedded forwarder must judge its leg to the sender of `envelope`
/// before serving: a register (the sharer's ingest leg) and an attach (a viewer's
/// egress leg) are the two that open one, and both hand that sender our address.
#[cfg_attr(not(all(feature = "forwarder", not(any(target_os = "android", target_os = "ios")))), allow(dead_code))]
pub(crate) fn fwd_opens_leg(envelope: &MessageEnvelope) -> bool {
    matches!(envelope, MessageEnvelope::FwdStreamRegister { .. } | MessageEnvelope::FwdAttach { .. })
}

/// The refusal our embedded forwarder answers `envelope` with when the leg it opens
/// would be relay-only on our side (`relay_only`): an engine leg has no relay, so we
/// serve only peers our policy connects to directly. `None` = serve.
#[cfg_attr(not(all(feature = "forwarder", not(any(target_os = "android", target_os = "ios")))), allow(dead_code))]
pub(crate) fn fwd_serve_refusal(envelope: &MessageEnvelope, relay_only: bool) -> Option<MessageEnvelope> {
    if !relay_only {
        return None;
    }
    let origin = match envelope {
        MessageEnvelope::FwdStreamRegister { origin, .. } | MessageEnvelope::FwdAttach { origin } => origin.clone(),
        _ => return None,
    };
    Some(MessageEnvelope::FwdError {
        origin,
        code: "not_authorized".to_string(),
        detail: "relay_only".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = "candidate:1 1 udp 2122260223 192.168.1.20 50000 typ host generation 0";
    const SRFLX: &str = "candidate:2 1 udp 1686052607 203.0.113.7 50001 typ srflx raddr 192.168.1.20 rport 50000";
    const RELAY: &str = "candidate:3 1 udp 41885439 198.51.100.9 60000 typ relay raddr 203.0.113.7 rport 50001";
    const MDNS: &str = "candidate:4 1 udp 2122260223 4b1e-ab.local 50002 typ host";

    fn sdp() -> String {
        [
            "v=0",
            "o=- 1 2 IN IP4 127.0.0.1",
            "s=-",
            "m=audio 50001 UDP/TLS/RTP/SAVPF 111",
            "c=IN IP4 203.0.113.7",
            "a=rtcp:50001 IN IP4 203.0.113.7",
            &format!("a={HOST}"),
            &format!("a={SRFLX}"),
            &format!("a={RELAY}"),
            &format!("a={MDNS}"),
            "m=video 9 UDP/TLS/RTP/SAVPF 96",
            "c=IN IP6 2001:db8::7",
            "a=rtcp:9 IN IP6 2001:db8::7",
            "a=mid:1",
            "",
        ]
        .join("\r\n")
    }

    /// A DM share offer names the kinds it seals in its session name, the
    /// only place the far side reads it (`share_sframe.dart`).
    #[test]
    fn scrub_keeps_a_share_offers_session_name() {
        let sdp = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=hollow-share-sframe1 seals=screen_video\r\n\
                   t=0 0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\nc=IN IP4 0.0.0.0\r\n";
        assert_eq!(scrub_sdp(sdp), sdp);
        let payload = serde_json::json!({"call_id": "c1", "sdp": sdp}).to_string();
        let out: serde_json::Value =
            serde_json::from_str(&scrub_payload(&payload).unwrap()).unwrap();
        assert_eq!(out["sdp"], sdp);
    }

    #[test]
    fn the_policy_keeps_friends_direct_and_strangers_relayed() {
        // (always_relay, direct_with_non_friends, trusted, blocked) -> relay only
        assert!(!relay_only(false, false, true, false), "a friend stays direct");
        assert!(relay_only(false, false, false, false), "a stranger is relayed by default");
        assert!(!relay_only(false, true, false, false), "the toggle lets a stranger connect directly");
        assert!(relay_only(true, false, true, false), "Always relay covers friends");
        assert!(relay_only(true, true, false, false), "Always relay beats the toggle");
        assert!(relay_only(false, true, false, true), "someone blocked is relayed whatever the toggle says");
    }

    #[test]
    fn a_relay_candidate_is_judged_by_its_type_token() {
        assert!(is_relay_candidate(RELAY));
        assert!(is_relay_candidate(&format!("a={RELAY}")));
        assert!(!is_relay_candidate(HOST));
        assert!(!is_relay_candidate(SRFLX));
        assert!(!is_relay_candidate(MDNS));
        assert!(!is_relay_candidate("candidate:relay 1 udp 1 10.0.0.1 1 typ host"), "the word elsewhere is not the type");
        assert!(!is_relay_candidate("candidate:1 1 udp 1 10.0.0.1 1 typ"), "a dangling typ is no type");
    }

    #[test]
    fn a_scrubbed_sdp_names_no_host_or_reflexive_address() {
        let out = scrub_sdp(&sdp());
        for leak in ["192.168.1.20", "203.0.113.7", "2001:db8::7", ".local", "50000"] {
            assert!(!out.contains(leak), "{leak} survived:\n{out}");
        }
        assert!(out.contains("a=candidate:3 1 udp 41885439 198.51.100.9 60000 typ relay raddr 0.0.0.0 rport 0"), "{out}");
        assert!(out.contains("c=IN IP4 0.0.0.0") && out.contains("c=IN IP6 ::"));
        assert!(out.contains("a=rtcp:50001 IN IP4 0.0.0.0") && out.contains("a=rtcp:9 IN IP6 ::"));
        assert!(out.contains("a=mid:1") && out.contains("o=- 1 2 IN IP4 127.0.0.1"), "everything else is kept");
        assert!(out.contains("\r\n") && !out.replace("\r\n", "").contains('\n'), "line endings are kept");
    }

    #[test]
    fn only_the_relay_candidate_is_kept() {
        let out = scrub_sdp(&sdp());
        assert_eq!(out.matches("a=candidate:").count(), 1, "{out}");
    }

    #[test]
    fn a_payload_is_scrubbed_in_every_shape_a_lane_sends() {
        assert!(!scrub_payload(&sdp()).unwrap().contains("192.168.1.20"), "a raw SDP (data channel)");
        let json = serde_json::json!({"sdp": sdp(), "call_id": "c1", "ice_restart": false}).to_string();
        let out = scrub_payload(&json).unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert!(!v["sdp"].as_str().unwrap().contains("192.168.1.20"), "a JSON sdp (calls, voice channels)");
        assert_eq!(v["call_id"], "c1", "the other fields ride along");
        for c in [HOST, SRFLX, MDNS] {
            let ice = serde_json::json!({"candidate": c, "sdpMid": "0", "sdpMLineIndex": 0}).to_string();
            assert_eq!(scrub_payload(&ice), None, "{c} must not leave");
        }
        let relay = serde_json::json!({"candidate": RELAY, "sdpMid": "0"}).to_string();
        let v: serde_json::Value = serde_json::from_str(&scrub_payload(&relay).unwrap()).unwrap();
        assert_eq!(
            v["candidate"], "candidate:3 1 udp 41885439 198.51.100.9 60000 typ relay raddr 0.0.0.0 rport 0",
            "a relay candidate leaves without the reflexive address it names"
        );
        let end = serde_json::json!({"candidate": "", "sdpMid": "0"}).to_string();
        assert!(scrub_payload(&end).is_some(), "the end-of-candidates marker leaves");
        assert_eq!(scrub_payload("call-123").as_deref(), Some("call-123"), "a bare call id is untouched");
        let state = serde_json::json!({"muted": true}).to_string();
        assert_eq!(scrub_payload(&state).as_deref(), Some(state.as_str()));
    }

    #[test]
    fn the_store_decides_per_peer_and_fails_closed() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("m.db").to_string_lossy().to_string();
        let pass = "pw";
        let me = "12D3KooWLocalMasterAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let friend = "12D3KooWFriendBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
        let stranger = "12D3KooWStrangerCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC";
        {
            let store = crate::storage::MessageStore::lease(&db, pass).unwrap();
            store.save_friend(friend, "accepted", "", 0).unwrap();
        }
        assert!(!relay_only_with(&db, pass, me, friend), "a friend stays direct");
        assert!(relay_only_with(&db, pass, me, stranger), "a stranger is relay-only");
        assert!(!relay_only_with(&db, pass, me, me), "our own identity stays direct");
        {
            let store = crate::storage::MessageStore::lease(&db, pass).unwrap();
            store.save_setting(DIRECT_NON_FRIENDS_KEY, "true").unwrap();
        }
        assert!(!relay_only_with(&db, pass, me, stranger), "the toggle opens strangers");
        {
            let store = crate::storage::MessageStore::lease(&db, pass).unwrap();
            store.save_setting(ALWAYS_RELAY_KEY, "true").unwrap();
        }
        assert!(relay_only_with(&db, pass, me, friend), "Always relay covers friends");
        assert!(relay_only_with(&db, "wrong", me, friend), "an unreadable store fails closed");
    }
    #[test]
    fn only_public_addresses_reach_the_relays_forwarder() {
        for public in ["203.0.113.7", "8.8.8.8", "2001:db8::7", "2a01:4f8::1", "[2606:4700::1]", "::ffff:8.8.8.8"] {
            assert!(is_public_address(public), "{public}");
        }
        for private in [
            "10.1.2.3", "172.16.0.1", "172.31.255.255", "192.168.1.20", "100.64.0.1", "100.127.255.254",
            "169.254.1.1", "127.0.0.1", "0.0.0.0", "fd12:3456::1", "fc00::1", "fe80::1", "::1", "::",
            "4b1e-ab.local", "::ffff:192.168.1.2", "garbage",
        ] {
            assert!(!is_public_address(private), "{private}");
        }
        assert!(is_public_address("100.63.255.255") && is_public_address("100.128.0.0"), "CGNAT is only 100.64/10");
    }

    #[test]
    fn a_forwarder_sdp_keeps_public_candidates_and_drops_the_lan() {
        let sdp = [
            "v=0",
            "m=video 50000 UDP/TLS/RTP/SAVPF 96",
            "c=IN IP4 192.168.1.20",
            "a=rtcp:50000 IN IP4 192.168.1.20",
            &format!("a={HOST}"),
            "a=candidate:5 1 udp 2122260223 100.70.1.2 50003 typ host",
            "a=candidate:6 1 udp 2122260223 fd00::5 50004 typ host",
            "a=candidate:7 1 udp 2122260223 fe80::5 50005 typ host",
            &format!("a={MDNS}"),
            "a=candidate:8 1 udp 2122194687 2001:db8::9 50006 typ host",
            &format!("a={SRFLX}"),
            "a=mid:0",
            "",
        ]
        .join("\r\n");
        let out = strip_private_hosts(&sdp);
        for leak in ["192.168.1.20", "100.70.1.2", "fd00::5", "fe80::5", ".local"] {
            assert!(!out.contains(leak), "{leak} survived:\n{out}");
        }
        assert!(out.contains("2001:db8::9 50006 typ host"), "a public v6 host stays, or the leg cannot form");
        assert!(
            out.contains("203.0.113.7 50001 typ srflx raddr 0.0.0.0 rport 0"),
            "a public reflexive candidate stays, without the host address it names:\n{out}"
        );
        assert!(out.contains("c=IN IP4 0.0.0.0") && out.contains("a=rtcp:50000 IN IP4 0.0.0.0"));
        assert!(out.contains("a=mid:0") && out.contains("\r\n"));
        let public_c = "c=IN IP4 203.0.113.7\r\na=rtcp:9 IN IP4 203.0.113.7";
        assert_eq!(strip_private_hosts(public_c), public_c, "a public connection address stays");
    }

    #[test]
    fn a_fwd_sdp_to_the_relays_forwarder_is_stripped_and_a_friends_is_not() {
        let _g = super::super::resolver::test_lock();
        let friend_device = "12D3KooWFwdFriendDeviceAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let friend_master = "12D3KooWFwdFriendMasterAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let infra = "12D3KooWFwdOperatorBoxAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        super::super::resolver::update(friend_device, friend_master);
        let sdp = format!("v=0\r\na={HOST}\r\n");
        let offer = || MessageEnvelope::FwdIngestOffer { origin: Box::default(), sdp: sdp.clone() };
        let sdp_of = |e: MessageEnvelope| match e {
            MessageEnvelope::FwdIngestOffer { sdp, .. } | MessageEnvelope::FwdEgressAnswer { sdp, .. } => sdp,
            _ => String::new(),
        };
        assert!(!sdp_of(fwd_envelope_for(offer(), infra)).contains("192.168.1.20"), "the operator's box");
        assert!(sdp_of(fwd_envelope_for(offer(), friend_device)).contains("192.168.1.20"), "a friend on our LAN");
        let answer = MessageEnvelope::FwdEgressAnswer { origin: Box::default(), sdp: sdp.clone() };
        assert!(!sdp_of(fwd_envelope_for(answer, infra)).contains("192.168.1.20"), "the egress answer too");
        super::super::resolver::forget_for_test(friend_device);
    }

    #[test]
    fn our_forwarder_serves_only_a_leg_it_would_connect_directly() {
        let origin = Box::new(super::super::types::StreamOrigin { peer: "s".into(), kind: "screen".into(), stream: "ab".into() });
        let attach = MessageEnvelope::FwdAttach { origin: origin.clone() };
        let register = MessageEnvelope::FwdStreamRegister {
            origin: origin.clone(),
            allowed_viewers: vec![],
            low_viewers: vec![],
            feeder: String::new(),
        };
        let detach = MessageEnvelope::FwdDetach { origin };
        assert!(fwd_opens_leg(&attach) && fwd_opens_leg(&register) && !fwd_opens_leg(&detach));
        for env in [&attach, &register] {
            assert!(fwd_serve_refusal(env, false).is_none(), "a direct leg is served");
            match fwd_serve_refusal(env, true) {
                Some(MessageEnvelope::FwdError { code, detail, origin }) => {
                    assert_eq!((code.as_str(), detail.as_str(), origin.peer.as_str()), ("not_authorized", "relay_only", "s"));
                }
                other => panic!("a relay-only leg must be refused, got {other:?}"),
            }
        }
        assert!(fwd_serve_refusal(&detach, true).is_none(), "a detach opens nothing");
    }

    #[test]
    fn a_bare_master_a_revoked_device_and_a_blocked_friend_are_strangers() {
        let _g = super::super::resolver::test_lock();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("v.db").to_string_lossy().to_string();
        let me = "12D3KooWVerdictMeAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let my_phone = "12D3KooWVerdictMyPhoneAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let friend = "12D3KooWVerdictFriendAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let friend_laptop = "12D3KooWVerdictFriendLaptopAAAAAAAAAAAAAAAAAAAAA";
        let friend_old = "12D3KooWVerdictFriendOldAAAAAAAAAAAAAAAAAAAAAAAAA";
        let store = crate::storage::MessageStore::lease(&db, "pw").unwrap();
        store.save_friend(friend, "accepted", "", 0).unwrap();
        super::super::resolver::update(my_phone, me);
        super::super::resolver::update(friend_laptop, friend);
        super::super::resolver::update(friend_old, friend);
        assert!(!relay_only_in(&store, me, my_phone), "our own device");
        assert!(!relay_only_in(&store, me, friend_laptop), "a friend's device, judged on the master");
        super::super::resolver::note_roster(friend);
        assert!(relay_only_in(&store, me, friend), "a bare master id is nobody's device (G1)");
        assert!(!peer_trusted_in(&store, me, friend), "nor trusted");
        assert!(peer_trusted_in(&store, me, my_phone) && peer_trusted_in(&store, me, friend_laptop));
        super::super::resolver::mark_revoked(&[friend_old.to_string()]);
        // A revocation drops the link; the mark holds if a link ever comes back.
        super::super::resolver::update(friend_old, friend);
        assert!(relay_only_in(&store, me, friend_old), "a revoked device, even linked");
        assert!(!peer_trusted_in(&store, me, friend_old), "nor trusted");
        super::super::blocklist::block(friend);
        assert!(relay_only_in(&store, me, friend_laptop), "a blocked friend, whatever the friend row says");
        store.save_setting(DIRECT_NON_FRIENDS_KEY, "true").unwrap();
        assert!(relay_only_in(&store, me, friend_laptop), "and whatever the toggle says");
        assert!(!peer_trusted_in(&store, me, friend_laptop), "a blocked friend is not trusted");
        assert!(!relay_only_in(&store, me, "12D3KooWVerdictStrangerAAAAAAAAAAAAAAAAAAAAAAAAAA"), "the toggle lets a stranger go direct");
        assert!(!peer_trusted_in(&store, me, "12D3KooWVerdictStrangerAAAAAAAAAAAAAAAAAAAAAAAAAA"), "but never makes them trusted");
        super::super::blocklist::unblock(friend);
        super::super::resolver::unmark_revoked(&[friend_old.to_string()]);
        for d in [my_phone, friend_laptop, friend_old] {
            super::super::resolver::forget_for_test(d);
        }
        super::super::resolver::forget_for_test(friend);
    }

}
