//! The signed extension map of a `hollow-msg4` message (storage nodes W1): named
//! fields a later build adds without a new signing version. Every entry is bound by
//! the message signature through the extras digest (`crypto_handler::extras_digest`).
//!
//! The map is kept exactly as it arrived (order, duplicates, overflow), never
//! re-canonicalized: a map that is not already canonical is refused by signer and
//! verifier alike ([`SignedExt::canonical`]), so ONE encoding is ever digested. Parsing
//! itself never fails on a bad map, so one hostile item cannot wedge a whole sync batch.

use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// At most this many entries.
pub(crate) const MAX_EXT_ENTRIES: usize = 16;
/// Names are 1 to this many bytes of `[a-z0-9_]`.
pub(crate) const MAX_EXT_NAME: usize = 32;
/// Values are 1 to this many bytes.
pub(crate) const MAX_EXT_VALUE: usize = 1024;
/// Names the typed v4 fields and the `mid` slot own. One of them inside the map would
/// let a holder move a typed field into the map, keep the digest and strip its meaning.
pub(crate) const RESERVED_EXT_NAMES: [&str; 7] = ["album", "blob", "file_id", "lp", "mid", "order_us", "reply_to"];

/// The map as it rode the wire. `overflow` = the wire held more entries than were kept.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SignedExt {
    entries: Vec<(String, String)>,
    overflow: bool,
}

impl SignedExt {
    /// A map from `pairs` in the given order; [`Self::canonical`] judges it.
    #[cfg_attr(not(test), allow(dead_code))] // only the test producer builds a map in 0.15
    pub(crate) fn from_pairs<N: Into<String>, V: Into<String>>(pairs: impl IntoIterator<Item = (N, V)>) -> Self {
        Self { entries: pairs.into_iter().map(|(n, v)| (n.into(), v.into())).collect(), overflow: false }
    }

    pub(crate) fn entries(&self) -> &[(String, String)] {
        &self.entries
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty() && !self.overflow
    }

    /// Bytes of every name and value, counted against the message body limit.
    pub(crate) fn byte_len(&self) -> usize {
        self.entries.iter().map(|(n, v)| n.len() + v.len()).sum()
    }

    /// Whether this is the one encoding signer and verifier accept: within the bounds,
    /// names well shaped, unreserved and strictly increasing (sorted, no duplicate).
    pub(crate) fn canonical(&self) -> bool {
        !self.overflow
            && self.entries.len() <= MAX_EXT_ENTRIES
            && self.entries.iter().all(|(n, v)| {
                is_ext_name(n) && !RESERVED_EXT_NAMES.contains(&n.as_str()) && (1..=MAX_EXT_VALUE).contains(&v.len())
            })
            && self.entries.windows(2).all(|w| w[0].0.as_bytes() < w[1].0.as_bytes())
    }
}

fn is_ext_name(n: &str) -> bool {
    (1..=MAX_EXT_NAME).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

impl Serialize for SignedExt {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut m = s.serialize_map(Some(self.entries.len()))?;
        for (n, v) in &self.entries {
            m.serialize_entry(n, v)?;
        }
        m.end()
    }
}

impl<'de> Deserialize<'de> for SignedExt {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = SignedExt;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a map of string names to string values")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<SignedExt, A::Error> {
                let mut out = SignedExt::default();
                while let Some(name) = a.next_key::<String>()? {
                    if out.entries.len() > MAX_EXT_ENTRIES {
                        out.overflow = true;
                        a.next_value::<IgnoredAny>()?;
                        continue;
                    }
                    let value = a.next_value::<String>()?;
                    out.entries.push((name, value));
                }
                Ok(out)
            }
        }
        d.deserialize_map(V)
    }
}

/// The v4 fields a NEW message we send carries. Always none in a build: no 0.15 path
/// creates a blob or an extension, and only tests attach one (`test_sign`), so the
/// production send paths exercise the real v4 signer without a producer.
pub(crate) fn new_send_v4(mid: &str) -> (Option<String>, Option<SignedExt>) {
    #[cfg(test)]
    if let Some(fields) = test_sign::take(mid) {
        return fields;
    }
    let _ = mid;
    (None, None)
}

/// Test-only producer: the next send of message `mid` carries these v4 fields. Each
/// entry is consumed by the send that reads it.
#[cfg(test)]
pub(crate) mod test_sign {
    use super::SignedExt;
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    type Fields = (Option<String>, Option<SignedExt>);

    fn book() -> &'static Mutex<HashMap<String, Fields>> {
        static BOOK: OnceLock<Mutex<HashMap<String, Fields>>> = OnceLock::new();
        BOOK.get_or_init(Default::default)
    }

    pub(crate) fn attach(mid: &str, blob_pin: Option<String>, ext: Option<SignedExt>) {
        book().lock().unwrap_or_else(|e| e.into_inner()).insert(mid.to_owned(), (blob_pin, ext));
    }

    pub(crate) fn take(mid: &str) -> Option<Fields> {
        book().lock().unwrap_or_else(|e| e.into_inner()).remove(mid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> SignedExt {
        serde_json::from_str(json).expect("a map always parses")
    }

    #[test]
    fn w1_a_canonical_map_round_trips_byte_for_byte() {
        let json = r#"{"a_1":"x","zz":"y"}"#;
        let m = parse(json);
        assert!(m.canonical());
        assert_eq!(serde_json::to_string(&m).unwrap(), json);
    }

    /// serde into a BTreeMap would keep the last duplicate and sort silently; this
    /// keeps what arrived so the judge sees the duplicate and the order.
    #[test]
    fn w1_duplicates_and_disorder_are_kept_and_refused() {
        let dup = parse(r#"{"a":"1","a":"2"}"#);
        assert_eq!(dup.entries().len(), 2);
        assert!(!dup.canonical(), "a duplicate name");
        let unsorted = parse(r#"{"b":"1","a":"2"}"#);
        assert!(!unsorted.canonical(), "names out of order");
        assert_eq!(serde_json::to_string(&unsorted).unwrap(), r#"{"b":"1","a":"2"}"#, "never re-sorted");
    }

    #[test]
    fn w1_bounds_hold() {
        let name = |i: usize| format!("n{i:02}");
        let full = SignedExt::from_pairs((0..MAX_EXT_ENTRIES).map(|i| (name(i), "v")));
        assert!(full.canonical(), "16 entries");
        let over = SignedExt::from_pairs((0..=MAX_EXT_ENTRIES).map(|i| (name(i), "v")));
        assert!(!over.canonical(), "17 entries");
        let wire: String = format!("{{{}}}", (0..40).map(|i| format!("\"{}\":\"v\"", name(i))).collect::<Vec<_>>().join(","));
        let parsed = parse(&wire);
        assert!(!parsed.canonical() && parsed.entries().len() <= MAX_EXT_ENTRIES + 1, "a long wire map is cut at parse and refused");

        assert!(SignedExt::from_pairs([("a".repeat(32), "v")]).canonical());
        for bad in ["a".repeat(33), String::new(), "Up".into(), "a-b".into(), "a b".into(), "é".into()] {
            assert!(!SignedExt::from_pairs([(bad.clone(), "v")]).canonical(), "name {bad:?}");
        }
        assert!(SignedExt::from_pairs([("a", "v".repeat(MAX_EXT_VALUE))]).canonical());
        assert!(!SignedExt::from_pairs([("a", "v".repeat(MAX_EXT_VALUE + 1))]).canonical(), "value over 1 KiB");
        assert!(!SignedExt::from_pairs([("a", "")]).canonical(), "an empty value");
        for reserved in RESERVED_EXT_NAMES {
            assert!(!SignedExt::from_pairs([(reserved, "v")]).canonical(), "reserved {reserved}");
        }
    }

    /// A wrong value type fails the parse, as any malformed field of the payload does.
    #[test]
    fn w1_only_string_values_parse() {
        assert!(serde_json::from_str::<SignedExt>(r#"{"a":1}"#).is_err());
    }
}

// w1: source guards for the test-only producer and for logging v4 values.
#[cfg(test)]
mod w1_source_guards {
    fn sources() -> Vec<(String, String)> {
        fn walk(dir: &std::path::Path, out: &mut Vec<(String, String)>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let text = std::fs::read_to_string(&p).unwrap().replace("\r\n", "\n");
                    out.push((p.to_string_lossy().replace('\\', "/"), text));
                }
            }
        }
        let mut out = Vec::new();
        walk(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut out);
        out
    }

    /// Where a file's trailing test modules start (the crate keeps them at the end).
    fn test_tail(text: &str) -> usize {
        text.find("#[cfg(test)]\nmod ").unwrap_or(text.len())
    }

    /// Only tests can make a send carry v4 fields: the producer is reached from
    /// production code at one place, under `#[cfg(test)]`, so no build creates a
    /// blob pin or an extension map (W1 freezes the receive side only).
    #[test]
    fn w1_the_test_producer_is_reachable_only_under_cfg_test() {
        let mut stray = Vec::new();
        for (path, text) in sources() {
            if path.ends_with("node/test_harness.rs") {
                continue;
            }
            let tail = test_tail(&text);
            for (at, _) in text.match_indices("test_sign::").filter(|(at, _)| *at < tail) {
                let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
                let above = text[..line_start.saturating_sub(1)].lines().last().unwrap_or("").trim();
                let guarded = path.ends_with("node/signed_ext.rs") && above == "#[cfg(test)]";
                if !guarded {
                    stray.push(format!("{path}:{}", text[..at].lines().count()));
                }
            }
        }
        assert!(stray.is_empty(), "test_sign reached outside #[cfg(test)]: {stray:?}");
    }

    /// Plan section 11: no v4 value reaches a log line, so `hollow_log!` never names one.
    #[test]
    fn w1_no_log_line_names_a_v4_value() {
        let mut hits = Vec::new();
        for (path, text) in sources() {
            for (at, _) in text.match_indices("hollow_log!(") {
                let mut depth = 0usize;
                let mut end = at;
                for (i, c) in text[at..].char_indices() {
                    match c {
                        '(' => depth += 1,
                        ')' => {
                            depth -= 1;
                            if depth == 0 {
                                end = at + i;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                let call = &text[at..end];
                if ["blob_pin", "blob_id", "msg_ext", "BlobRef", "signed_ext", "held_ref", "HeldBlobRef", "held_blob"].iter().any(|t| call.contains(t)) {
                    hits.push(format!("{path}:{}", text[..at].lines().count()));
                }
            }
        }
        assert!(hits.is_empty(), "hollow_log! names a v4 value at {hits:?}");
    }
}
