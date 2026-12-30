//! Which storage node addresses a client may be told to contact (design V2 B2, F7).
//!
//! An endpoint is signed in its canonical text, so signer and verifier run the same
//! [`endpoint_canonical`] and refuse anything it would change. A node a FRIEND names must
//! be public: a name or address that reaches the friend's own network (a router, a NAS,
//! a cloud metadata address) is refused here, and the connect-time resolver judges every
//! resolved address with [`public_ip`] again (S4), so a rebinding answer gains nothing.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// The longest endpoint an offer may carry.
pub(crate) const MAX_ENDPOINT: usize = 200;

/// Names that only ever reach a local network: search domains and mDNS.
const LOCAL_SUFFIXES: &[&str] = &[".local", ".localhost", ".internal", ".home.arpa", ".lan"];

/// `endpoint` in its canonical form, or why not. The canonical form is exactly what the
/// URL parser reqwest uses serialises, so a host that parses to something else (a case
/// change, punycode, a numeric shorthand like `127.1`) is refused rather than rewritten.
/// `friend` applies the public-address rule; our own node may live on a home network.
pub(crate) fn endpoint_canonical(endpoint: &str, friend: bool) -> Result<String, &'static str> {
    if endpoint.len() > MAX_ENDPOINT || !endpoint.is_ascii() {
        return Err("not a short ASCII address");
    }
    let url = reqwest::Url::parse(endpoint).map_err(|_| "not a URL")?;
    if url.scheme() != "https" {
        return Err("not https");
    }
    if !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
        return Err("carries a user, query or fragment");
    }
    if !url.path().bytes().all(|b| b.is_ascii_alphanumeric() || b"._~/-".contains(&b)) {
        return Err("path has other characters");
    }
    if url.as_str() != endpoint {
        return Err("not in canonical form");
    }
    let host = url.host_str().ok_or("no host")?;
    if let Some(v6) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        let ip: Ipv6Addr = v6.parse().map_err(|_| "not an address")?;
        if friend && !public_ip(IpAddr::V6(ip)) {
            return Err("not a public address");
        }
    } else if let Ok(ip) = host.parse::<Ipv4Addr>() {
        if friend && !public_ip(IpAddr::V4(ip)) {
            return Err("not a public address");
        }
    } else {
        if !domain_ok(host) {
            return Err("not a usable name");
        }
        if friend && is_local_name(host) {
            return Err("names a local network");
        }
    }
    Ok(url.as_str().to_string())
}

/// What a user typed, made canonical when the parser can (adds the trailing slash,
/// lowercases); the result must still pass [`endpoint_canonical`].
pub(crate) fn normalize_typed(endpoint: &str, friend: bool) -> Result<String, &'static str> {
    let url = reqwest::Url::parse(endpoint.trim()).map_err(|_| "not a URL")?;
    endpoint_canonical(url.as_str(), friend)
}

fn domain_ok(d: &str) -> bool {
    !d.ends_with('.')
        && d.len() <= 253
        && d.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        // A name of digits and dots alone is an address the parser did not take as one.
        && !d.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

fn is_local_name(d: &str) -> bool {
    !d.contains('.') || d == "localhost" || LOCAL_SUFFIXES.iter().any(|s| d.ends_with(s))
}

/// Whether an address is on the public internet: what a friend's client may connect to.
pub(crate) fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => public_v6(v6),
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    let in_net = |net: [u8; 4], bits: u32| {
        let mask = if bits == 0 { 0 } else { u32::MAX << (32 - bits) };
        (u32::from_be_bytes(o) & mask) == (u32::from_be_bytes(net) & mask)
    };
    let refused: &[([u8; 4], u32)] = &[
        ([0, 0, 0, 0], 8),
        ([10, 0, 0, 0], 8),
        ([100, 64, 0, 0], 10),
        ([127, 0, 0, 0], 8),
        ([169, 254, 0, 0], 16),
        ([172, 16, 0, 0], 12),
        ([192, 0, 0, 0], 24),
        ([192, 0, 2, 0], 24),
        ([192, 168, 0, 0], 16),
        ([198, 18, 0, 0], 15),
        ([198, 51, 100, 0], 24),
        ([203, 0, 113, 0], 24),
        ([224, 0, 0, 0], 4),
        ([240, 0, 0, 0], 4),
    ];
    !refused.iter().any(|(net, bits)| in_net(*net, *bits))
}

fn public_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    let embedded = |hi: u16, lo: u16| Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8);
    // Forms that carry a v4 address are judged by it.
    if s[..5] == [0, 0, 0, 0, 0] && (s[5] == 0 || s[5] == 0xffff) {
        // ::a.b.c.d, ::ffff:a.b.c.d, and :: / ::1 themselves.
        return ip != Ipv6Addr::UNSPECIFIED && ip != Ipv6Addr::LOCALHOST && public_v4(embedded(s[6], s[7]));
    }
    if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return public_v4(embedded(s[6], s[7]));
    }
    if s[0] == 0x64 && s[1] == 0xff9b && s[2] == 1 {
        return false;
    }
    if s[0] == 0x2002 {
        return public_v4(embedded(s[1], s[2]));
    }
    if s[0] == 0x2001 && s[1] == 0 {
        return public_v4(embedded(!s[6], !s[7]));
    }
    let refused = (s[0] & 0xfe00) == 0xfc00 // unique local
        || (s[0] & 0xffc0) == 0xfe80 // link-local
        || (s[0] & 0xffc0) == 0xfec0 // site-local
        || (s[0] & 0xff00) == 0xff00 // multicast
        || (s[0] == 0x2001 && s[1] == 0x0db8) // documentation
        || (s[..4] == [0x0100, 0, 0, 0]); // discard
    !refused
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s3_endpoint_canonical_refuses_what_it_would_change() {
        for ok in ["https://node.example.com/", "https://node.example.com:8443/hbp/", "https://93.184.216.34/", "https://[2606:4700::1111]/"] {
            assert_eq!(endpoint_canonical(ok, true).as_deref(), Ok(ok), "{ok}");
        }
        let refused = [
            "http://node.example.com/",
            "https://node.example.com",
            "https://Node.example.com/",
            "https://node.example.com./",
            "https://user@node.example.com/",
            "https://node.example.com/?a=1",
            "https://node.example.com/#x",
            "https://node.example.com:443/",
            "https://2130706433/",
            "https://0x7f.1/",
            "https://127.1/",
            "https://0177.0.0.1/",
            "https://nodé.example.com/",
            "https://node.example.com/a b",
            "https://node.example.com/%2e%2e/",
        ];
        for bad in refused {
            assert!(endpoint_canonical(bad, true).is_err(), "{bad} must be refused");
        }
        let long = format!("https://{}.example.com/", "a".repeat(MAX_ENDPOINT));
        assert!(endpoint_canonical(&long, false).is_err());
    }

    #[test]
    fn s3_a_friend_offer_never_names_a_local_network() {
        let local = [
            "https://nas/",
            "https://localhost/",
            "https://box.local/",
            "https://box.localhost/",
            "https://box.internal/",
            "https://box.home.arpa/",
            "https://box.lan/",
            "https://127.0.0.1/",
            "https://10.1.2.3/",
            "https://100.100.1.1/",
            "https://172.20.0.1/",
            "https://192.168.1.1/",
            "https://169.254.169.254/",
            "https://0.0.0.0/",
            "https://192.0.0.8/",
            "https://198.18.0.1/",
            "https://224.0.0.1/",
            "https://240.0.0.1/",
            "https://255.255.255.255/",
            "https://[::1]/",
            "https://[::]/",
            "https://[fd00::1]/",
            "https://[fe80::1]/",
            "https://[fec0::1]/",
            "https://[ff02::1]/",
            "https://[::ffff:192.168.1.1]/",
            "https://[::ffff:c0a8:101]/",
            "https://[64:ff9b::c0a8:101]/",
            "https://[64:ff9b:1::1]/",
            "https://[2002:c0a8:101::1]/",
            "https://[2001:0:4136:e378:8000:63bf:3f57:fefe]/",
        ];
        for bad in local {
            let canon = reqwest::Url::parse(bad).map(|u| u.as_str().to_string()).unwrap_or_else(|_| bad.to_string());
            assert!(endpoint_canonical(&canon, true).is_err(), "{bad} ({canon}) must be refused for a friend");
        }
        // Our own node may be on the home network.
        assert!(endpoint_canonical("https://192.168.1.10/", false).is_ok());
        assert!(endpoint_canonical("https://nas.local/", false).is_ok());
    }

    #[test]
    fn s3_embedded_v4_forms_are_judged_by_the_v4_inside() {
        assert!(public_ip("64:ff9b::5db8:d822".parse().unwrap()), "NAT64 of a public v4");
        assert!(!public_ip("64:ff9b::7f00:1".parse().unwrap()), "NAT64 of loopback");
        assert!(public_ip("2002:5db8:d822::1".parse().unwrap()), "6to4 of a public v4");
        assert!(!public_ip("2002:0a00:0001::1".parse().unwrap()), "6to4 of 10/8");
        // Teredo: the client address is the last 32 bits inverted (here 192.168.1.1).
        assert!(!public_ip("2001:0:4136:e378:8000:63bf:3f57:fefe".parse().unwrap()));
        assert!(public_ip("2606:4700::1111".parse().unwrap()));
        assert!(public_ip("93.184.216.34".parse().unwrap()));
    }
}
