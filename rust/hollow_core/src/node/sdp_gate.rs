//! The one bound on a peer's session description before any WebRTC stack
//! applies it (HOL-SEC-274): size, then how many media sections it opens.
//!
//! Every section of an applied offer becomes a transceiver on our side for as
//! long as the connection lives (later offers must repeat it), about 1 MB each
//! on desktop, and each one the sender may send on fires a track event. A 64 KiB
//! offer fits 400-600 of them. Dart mirrors these numbers in
//! `lib/src/core/services/sdp_sections.dart`; change both.

use super::types::MAX_SDP_SIZE;

/// Sections that are not rejected (port 0). An honest leg holds the shared
/// audio section, a camera section, a retired mic and a retired camera section
/// awaiting their stop at the next offer and, with gossip forwarding on, one
/// per forwarded voice (15 in a full mesh). A 0.14.x peer adds one per mic
/// re-capture and camera toggle and never stops them; past this it is
/// answered with a fresh leg instead (`sdp_over_cap`), never silence.
pub(crate) const MAX_SDP_LIVE_SECTIONS: usize = 32;

/// Every `m=` line, rejected ones included: a stopped section stays in later
/// offers until a new transceiver recycles its slot.
pub(crate) const MAX_SDP_MEDIA_SECTIONS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SdpRefusal {
    TooLarge,
    TooManySections { total: usize, live: usize },
}

impl std::fmt::Display for SdpRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SdpRefusal::TooLarge => write!(f, "over {MAX_SDP_SIZE} bytes"),
            SdpRefusal::TooManySections { total, live } => write!(
                f,
                "{total} media sections ({live} live), over {MAX_SDP_MEDIA_SECTIONS} ({MAX_SDP_LIVE_SECTIONS} live)"
            ),
        }
    }
}

/// (all `m=` lines, the ones not rejected). A port-0 section marked
/// bundle-only still carries media, so it counts as live.
pub(crate) fn section_counts(sdp: &str) -> (usize, usize) {
    let (mut total, mut live) = (0usize, 0usize);
    let mut open: Option<(bool, bool)> = None; // (rejected, bundle_only)
    fn close(s: Option<(bool, bool)>, live: &mut usize) {
        if matches!(s, Some((rejected, bundle_only)) if !rejected || bundle_only) {
            *live += 1;
        }
    }
    for line in sdp.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(rest) = line.strip_prefix("m=") {
            close(open.take(), &mut live);
            total += 1;
            let port = rest.split_whitespace().nth(1).unwrap_or("");
            let port = port.split('/').next().unwrap_or("");
            open = Some((port == "0", false));
        } else if let Some(s) = open.as_mut().filter(|_| has_attribute(line, "bundle-only")) {
            s.1 = true;
        }
    }
    close(open, &mut live);
    (total, live)
}

/// libwebrtc's `HasAttribute` (pc/webrtc_sdp.cc): `a=` + [name], then the end
/// of the line, `:` or a space. Anything looser or stricter lets a section the
/// stack treats as live pass as rejected.
fn has_attribute(line: &str, name: &str) -> bool {
    line.strip_prefix("a=")
        .and_then(|rest| rest.strip_prefix(name))
        .is_some_and(|rest| rest.is_empty() || rest.starts_with([':', ' ']))
}

/// Why a peer's SDP must not reach a peer connection, or None when it may.
pub(crate) fn refusal(sdp: &str) -> Option<SdpRefusal> {
    if sdp.len() > MAX_SDP_SIZE {
        return Some(SdpRefusal::TooLarge);
    }
    let (total, live) = section_counts(sdp);
    (total > MAX_SDP_MEDIA_SECTIONS || live > MAX_SDP_LIVE_SECTIONS)
        .then_some(SdpRefusal::TooManySections { total, live })
}

#[cfg(test)]
pub(crate) fn offer_with_sections(live: usize, rejected: usize) -> String {
    let mut sdp = String::from("v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n");
    for i in 0..live {
        sdp.push_str(&format!("m=audio 9 UDP/TLS/RTP/SAVPF 111\r\nc=IN IP4 0.0.0.0\r\na=mid:{i}\r\na=sendrecv\r\n"));
    }
    for i in 0..rejected {
        sdp.push_str(&format!("m=audio 0 UDP/TLS/RTP/SAVPF 111\r\nc=IN IP4 0.0.0.0\r\na=mid:r{i}\r\na=inactive\r\n"));
    }
    sdp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_every_section_and_the_live_ones() {
        assert_eq!(section_counts("v=0\r\n"), (0, 0));
        assert_eq!(section_counts(&offer_with_sections(3, 2)), (5, 3));
        // LF-only lines, a port with a count, and a bundle-only section on port 0.
        let sdp = "v=0\nm=audio 9/2 RTP/AVP 0\nm=video 0 RTP/AVP 96\na=bundle-only\nm=video 0 RTP/AVP 96\n";
        assert_eq!(section_counts(sdp), (3, 2));
        // Only a line that STARTS with m= opens a section.
        assert_eq!(section_counts("v=0\r\na=x m=audio 9 RTP/AVP 0\r\n"), (0, 0));
    }

    /// HOL-SEC-274: the cap sits exactly at the two numbers, live and total.
    #[test]
    fn an_sdp_over_either_section_cap_is_refused() {
        assert_eq!(refusal(&offer_with_sections(MAX_SDP_LIVE_SECTIONS, 0)), None);
        assert_eq!(
            refusal(&offer_with_sections(MAX_SDP_LIVE_SECTIONS + 1, 0)),
            Some(SdpRefusal::TooManySections { total: MAX_SDP_LIVE_SECTIONS + 1, live: MAX_SDP_LIVE_SECTIONS + 1 })
        );
        let full = offer_with_sections(MAX_SDP_LIVE_SECTIONS, MAX_SDP_MEDIA_SECTIONS - MAX_SDP_LIVE_SECTIONS);
        assert_eq!(refusal(&full), None);
        let over = offer_with_sections(1, MAX_SDP_MEDIA_SECTIONS);
        assert_eq!(refusal(&over), Some(SdpRefusal::TooManySections { total: MAX_SDP_MEDIA_SECTIONS + 1, live: 1 }));
        assert_eq!(refusal(&"a".repeat(MAX_SDP_SIZE + 1)), Some(SdpRefusal::TooLarge));
        assert_eq!(refusal(&"a".repeat(MAX_SDP_SIZE)), None);
    }

    /// The vectors the Dart mirror reads too (`test/sdp_section_vectors.json`),
    /// so both parsers count what libwebrtc counts.
    #[test]
    fn the_shared_section_vectors_count_as_libwebrtc_does() {
        let raw = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test/sdp_section_vectors.json"),
        )
        .expect("read sdp_section_vectors.json");
        let doc: serde_json::Value = serde_json::from_str(&raw).expect("parse sdp_section_vectors.json");
        let vectors = doc["vectors"].as_array().expect("vectors");
        assert!(vectors.len() >= 10);
        for v in vectors {
            let sdp = v["sdp"].as_str().expect("sdp");
            let want = (v["total"].as_u64().expect("total") as usize, v["live"].as_u64().expect("live") as usize);
            assert_eq!(section_counts(sdp), want, "{}", v["name"]);
        }
    }

    /// The Dart mirror keeps the same numbers.
    #[test]
    fn the_dart_mirror_names_the_same_caps() {
        let dart = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lib/src/core/services/sdp_sections.dart"),
        )
        .expect("read sdp_sections.dart")
        .replace("\r\n", "\n");
        assert!(dart.contains(&format!("const maxSdpLiveSections = {MAX_SDP_LIVE_SECTIONS};")));
        assert!(dart.contains(&format!("const maxSdpMediaSections = {MAX_SDP_MEDIA_SECTIONS};")));
    }
}
