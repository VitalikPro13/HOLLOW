//! One byte range per request (RFC 7233 section 2.1), nothing more. A multi-range
//! or malformed `bytes=` request is refused with 416 rather than answered with the
//! whole blob, which for a video could be gigabytes nobody asked for.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeReq {
    Full,
    /// Inclusive bounds, both inside the blob.
    Partial { start: u64, end: u64 },
    Unsatisfiable,
    Refused,
}

fn digits(s: &str) -> Option<u64> {
    if s.is_empty() || s.len() > 19 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// Judges a `Range` header against a blob of `len` bytes (len > 0).
pub fn parse(header: Option<&[u8]>, len: u64) -> RangeReq {
    let Some(raw) = header else { return RangeReq::Full };
    let Ok(text) = std::str::from_utf8(raw) else { return RangeReq::Refused };
    let text = text.trim_matches(|c| c == ' ' || c == '\t');
    let Some((unit, set)) = text.split_once('=') else { return RangeReq::Refused };
    if !unit.eq_ignore_ascii_case("bytes") {
        // A unit we do not understand is ignored (RFC 7233 section 3.1).
        return if !unit.is_empty() && unit.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            RangeReq::Full
        } else {
            RangeReq::Refused
        };
    }
    let spec = set;
    if spec.contains(',') {
        return RangeReq::Refused;
    }
    let Some((a, b)) = spec.split_once('-') else { return RangeReq::Refused };
    if a.is_empty() {
        let Some(n) = digits(b) else { return RangeReq::Refused };
        if n == 0 {
            return RangeReq::Unsatisfiable;
        }
        return RangeReq::Partial { start: len.saturating_sub(n), end: len - 1 };
    }
    let Some(start) = digits(a) else { return RangeReq::Refused };
    let end = if b.is_empty() {
        len.saturating_sub(1)
    } else {
        let Some(end) = digits(b) else { return RangeReq::Refused };
        if end < start {
            return RangeReq::Refused;
        }
        end.min(len - 1)
    };
    if start >= len {
        return RangeReq::Unsatisfiable;
    }
    RangeReq::Partial { start, end }
}

#[cfg(test)]
mod tests {
    use super::*;
    use RangeReq::*;

    fn p(h: &str, len: u64) -> RangeReq {
        parse(Some(h.as_bytes()), len)
    }

    #[test]
    fn rfc7233_cases() {
        // RFC 7233 section 2.1 examples on a 10000-byte representation.
        assert_eq!(p("bytes=0-499", 10000), Partial { start: 0, end: 499 });
        assert_eq!(p("bytes=500-999", 10000), Partial { start: 500, end: 999 });
        assert_eq!(p("bytes=-500", 10000), Partial { start: 9500, end: 9999 });
        assert_eq!(p("bytes=9500-", 10000), Partial { start: 9500, end: 9999 });
        assert_eq!(p("bytes=0-0", 10000), Partial { start: 0, end: 0 });
        assert_eq!(p("bytes=-1", 10000), Partial { start: 9999, end: 9999 });
        // A last-byte-pos past the end is clamped; a suffix longer than the body is all of it.
        assert_eq!(p("bytes=9000-20000", 10000), Partial { start: 9000, end: 9999 });
        assert_eq!(p("bytes=-20000", 10000), Partial { start: 0, end: 9999 });
        assert_eq!(p("Bytes=1-2", 10000), Partial { start: 1, end: 2 });
        assert_eq!(p(" bytes=1-2 ", 10000), Partial { start: 1, end: 2 });
        // Unsatisfiable: first byte at or past the end, or an empty suffix.
        assert_eq!(p("bytes=10000-", 10000), Unsatisfiable);
        assert_eq!(p("bytes=10000-10005", 10000), Unsatisfiable);
        assert_eq!(p("bytes=-0", 10000), Unsatisfiable);
        // One range only.
        assert_eq!(p("bytes=0-1,5-6", 10000), Refused);
        assert_eq!(p("bytes=0-1, 5-6", 10000), Refused);
        assert_eq!(p("bytes=500-600,601-999", 10000), Refused);
        assert_eq!(p("bytes=0-1,", 10000), Refused);
        // Malformed.
        for bad in [
            "bytes=", "bytes=-", "bytes=5-4", "bytes=a-b", "bytes=1-2-3", "bytes=+1-2", "bytes= 1-2", "bytes=1 -2",
            "bytes=0x1-2", "bytes=99999999999999999999-", "bytes 0-1", "=0-1", "", "bytes=1--2",
        ] {
            assert_eq!(p(bad, 10000), Refused, "{bad:?}");
        }
        assert_eq!(parse(Some(&[0xff, b'=']), 10), Refused);
        // An unknown unit is ignored.
        assert_eq!(p("items=0-5", 10000), Full);
        assert_eq!(parse(None, 10000), Full);
    }

    proptest::proptest! {
        #[test]
        fn any_partial_answer_lies_inside_the_blob(h in "[ -~]{0,40}", len in 1u64..1_000_000) {
            if let Partial { start, end } = parse(Some(h.as_bytes()), len) {
                proptest::prop_assert!(start <= end && end < len);
            }
        }

        #[test]
        fn well_formed_single_ranges_match_the_model(a in 0u64..2000, b in 0u64..2000, len in 1u64..1500) {
            let r = p(&format!("bytes={a}-{b}"), len);
            let model = if b < a { Refused } else if a >= len { Unsatisfiable } else { Partial { start: a, end: b.min(len - 1) } };
            proptest::prop_assert_eq!(r, model);
        }

        #[test]
        fn suffix_ranges_match_the_model(n in 0u64..3000, len in 1u64..1500) {
            let model = if n == 0 { Unsatisfiable } else { Partial { start: len.saturating_sub(n), end: len - 1 } };
            proptest::prop_assert_eq!(p(&format!("bytes=-{n}"), len), model);
        }

        #[test]
        fn two_ranges_are_always_refused(a in 0u64..100, b in 0u64..100, c in 0u64..100, d in 0u64..100) {
            proptest::prop_assert_eq!(p(&format!("bytes={a}-{b},{c}-{d}"), 1000), Refused);
        }
    }
}
