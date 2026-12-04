// Remote file names reduced to one inert path component, before any path join
// (CLAUDE.md "remote filenames via safe_file_name()").

/// Max length, in bytes, of a sanitized file name. Most filesystems cap a single
/// component at 255; this leaves headroom for a collision suffix.
const MAX_DOWNLOAD_NAME_BYTES: usize = 200;

/// Name used when nothing usable survives sanitization.
const FALLBACK_DOWNLOAD_NAME: &str = "download";

/// SECURITY: reduce a sender-controlled file name to a single, inert path component.
///
/// A name someone else wrote (a file card, an archive entry, a save-as default) is
/// never a trust signal, whatever hash or signature it rides under. Joined to a
/// directory unchanged it lets a peer write anywhere the process can reach:
/// `..\..\poc.txt` walks out, and an ABSOLUTE name makes `Path::join` DISCARD the
/// base entirely, so a traversal-only filter would miss it. One landing in an OS
/// autostart directory is code execution at next login.
///
/// Rules, in order: keep only the text after the last `/` or `\` (BOTH are
/// separators on every platform here, so a Linux-minted name cannot become a
/// traversal on Windows); trim leading whitespace and trailing dots and whitespace (Windows
/// strips those at create time, so a check on the un-stripped form is bypassable);
/// reject `.` and `..`; map control characters and the Windows-illegal set to `_`,
/// including `:`, which kills drive-relative names and NTFS alternate data
/// streams; truncate on a char boundary; prefix reserved device names with `_`.
///
/// The result is always exactly one component, never empty and never `.`/`..`, so
/// `dir.join(safe_file_name(x))` is always inside `dir`.
pub(crate) fn safe_file_name(raw: &str) -> String {
    // 1. Last component only, treating both separators as separators everywhere.
    let name = raw.rsplit(['/', '\\']).next().unwrap_or(raw);

    // 2. Windows-equivalent trailing junk, and whitespace at either end.
    let name = name.trim_start().trim_end_matches(trailing_junk);

    // 3. Pure-dot components are traversal, not names.
    if name.is_empty() || name == "." || name == ".." {
        return FALLBACK_DOWNLOAD_NAME.to_string();
    }

    // 4. Neutralize control chars and everything Windows forbids in a component,
    //    plus the bidi override characters.
    let cleaned: String = name
        .chars()
        .map(|c| if unsafe_name_char(c) { '_' } else { c })
        .collect();

    // 5. Byte-cap on a char boundary (never split a multi-byte character). The cut
    //    can re-expose a trailing dot or space, and could empty the string.
    let kept = cut_name(&cleaned);

    // 6. Reserved device names, judged on the name as it is kept: a cut can leave one.
    let kept = if reserved_device_name(kept) { cut_name(&format!("_{kept}")).to_string() } else { kept.to_string() };
    if kept.is_empty() || kept == "." || kept == ".." {
        return FALLBACK_DOWNLOAD_NAME.to_string();
    }
    kept
}

/// `name` cut to [`MAX_DOWNLOAD_NAME_BYTES`] on a char boundary, trailing dots and
/// spaces trimmed after the cut.
fn cut_name(name: &str) -> &str {
    let mut end = name.len().min(MAX_DOWNLOAD_NAME_BYTES);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    name[..end].trim_end_matches(trailing_junk)
}

/// What a kept name never ends with: Windows strips dots and spaces at create time.
fn trailing_junk(c: char) -> bool {
    c == '.' || c.is_whitespace()
}

/// Control characters, everything Windows forbids in a component (`:` included, which
/// kills drive-relative names and NTFS alternate data streams), and the bidi overrides:
/// they are category Cf, so `is_control()` misses them, and `evil\u{202E}txt.exe`
/// renders as `evil exe.txt`.
fn unsafe_name_char(c: char) -> bool {
    c.is_control()
        || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        || matches!(c,
            '\u{202A}'..='\u{202E}'   // LRE/RLE/PDF/LRO/RLO
            | '\u{2066}'..='\u{2069}' // LRI/RLI/FSI/PDI
            | '\u{200E}' | '\u{200F}' // LRM/RLM
        )
}

/// A Windows device name, with or without an extension (`CON.txt` counts) and with
/// any spaces before it (`CON .txt`).
fn reserved_device_name(name: &str) -> bool {
    const RESERVED: &[&str] = &[
        "CON", "PRN", "AUX", "NUL",
        "COM0", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
        "COM\u{b9}", "COM\u{b2}", "COM\u{b3}",
        "LPT0", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
        "LPT\u{b9}", "LPT\u{b2}", "LPT\u{b3}",
    ];
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ').to_ascii_uppercase();
    RESERVED.contains(&stem.as_str())
}

/// Whether `name`, read from a file someone else made, already is one inert path
/// component: what [`safe_file_name`] leaves as it is, at any length a filesystem takes.
pub(crate) fn is_inert_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.ends_with(trailing_junk)
        && !name.starts_with(char::is_whitespace)
        && !name.chars().any(unsafe_name_char)
        && !reserved_device_name(name)
}


#[cfg(test)]
mod tests {
    use super::*;

    /// Every sanitized name must be a single component that stays inside `dir`.
    fn assert_contained(raw: &str) {
        let dir = std::path::Path::new("/base/files");
        let joined = dir.join(safe_file_name(raw));
        assert_eq!(
            joined.parent(),
            Some(dir),
            "{raw:?} escaped the download directory as {joined:?}"
        );
    }

    #[test]
    fn safe_name_blocks_relative_traversal() {
        // The reported PoC payload, both separator flavours.
        assert_eq!(safe_file_name(r"..\..\..\..\Downloads\poc.txt"), "poc.txt");
        assert_eq!(safe_file_name("../../../../Downloads/poc.txt"), "poc.txt");
        assert_eq!(safe_file_name(".."), FALLBACK_DOWNLOAD_NAME);
        assert_eq!(safe_file_name("."), FALLBACK_DOWNLOAD_NAME);
        for raw in [r"..\..\poc.txt", "../../poc.txt", "..", ".", r"..\", "../"] {
            assert_contained(raw);
        }
    }

    #[test]
    fn safe_name_blocks_absolute_paths() {
        // `Path::join` DISCARDS the base for an absolute argument, so these are
        // arbitrary writes with no `..` involved.
        assert_eq!(
            safe_file_name(r"C:\Users\v\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup\x.exe"),
            "x.exe"
        );
        assert_eq!(safe_file_name("/home/u/.bashrc"), ".bashrc");
        assert_eq!(safe_file_name(r"\\evil-host\share\x.dll"), "x.dll");
        for raw in [
            r"C:\Windows\System32\x.dll",
            "/etc/cron.d/x",
            r"\\host\share\x",
            r"C:evil.exe",
        ] {
            assert_contained(raw);
        }
    }

    #[test]
    fn safe_name_blocks_drive_relative_and_ads() {
        // `C:evil` is drive-RELATIVE, still a `join` prefix; `a.txt:evil` is an
        // NTFS alternate data stream.
        assert_eq!(safe_file_name("C:evil.exe"), "C_evil.exe");
        assert_eq!(safe_file_name("a.txt:evil"), "a.txt_evil");
    }

    #[test]
    fn safe_name_strips_windows_trailing_junk() {
        // Windows silently drops trailing dots/spaces at create time.
        assert_eq!(safe_file_name("evil.exe. "), "evil.exe");
        assert_eq!(safe_file_name("  spaced.txt  "), "spaced.txt");
        assert_eq!(safe_file_name("..."), FALLBACK_DOWNLOAD_NAME);
    }

    #[test]
    fn safe_name_escapes_reserved_device_names() {
        // Reserved with ANY extension and on every drive.
        assert_eq!(safe_file_name("CON"), "_CON");
        assert_eq!(safe_file_name("con.txt"), "_con.txt");
        assert_eq!(safe_file_name("COM1.pdf"), "_COM1.pdf");
        assert_eq!(safe_file_name("LPT9"), "_LPT9");
        // Not reserved — must pass through untouched.
        assert_eq!(safe_file_name("CONTACT.txt"), "CONTACT.txt");
        assert_eq!(safe_file_name("COM10.txt"), "COM10.txt");
    }

    /// HOL-SEC-202: the device-name check judges the name as it is kept, after the cut
    /// to length and the trim behind it, and every name Windows reserves.
    #[test]
    fn a_device_name_is_judged_on_the_name_kept() {
        let cut = format!("CON{}x", " ".repeat(MAX_DOWNLOAD_NAME_BYTES));
        assert_eq!(safe_file_name(&cut), "_CON");
        for raw in ["CON .txt", "aux  .log", "COM0", "lpt0.txt", "COM\u{b9}", "LPT\u{b3}.pdf"] {
            assert!(!is_inert_file_name(raw), "{raw:?} passed as inert");
            assert_eq!(safe_file_name(raw), format!("_{raw}"), "{raw:?} was not escaped");
        }
        assert!(is_inert_file_name(&safe_file_name(&format!("{}{}", "a".repeat(199), "CON"))));
    }

    /// A trim that exposes whitespace trims it too, so a kept name passes the sanitizer
    /// unchanged (the `file_names` fuzz target's stability property).
    #[test]
    fn a_kept_name_ends_and_starts_with_no_whitespace() {
        for (raw, kept) in [("a\u{2000}.", "a"), ("b.\u{200a}", "b"), ("c \u{3000} .", "c"), ("\u{3000}d", "d")] {
            assert_eq!(safe_file_name(raw), kept, "{raw:?}");
            assert!(!is_inert_file_name(raw), "{raw:?} passed as inert");
            assert_eq!(safe_file_name(kept), kept, "{kept:?} is not stable");
        }
    }

    #[test]
    fn safe_name_preserves_legitimate_names() {
        // Regression guard: the sanitizer must NOT be the alphanumeric-only
        // filter used for file IDs — that would reduce these to "pdf"/"png".
        assert_eq!(safe_file_name("Отчёт за июль.pdf"), "Отчёт за июль.pdf");
        assert_eq!(safe_file_name("会议记录.docx"), "会议记录.docx");
        assert_eq!(safe_file_name("vacation 🏖️ (final).png"), "vacation 🏖️ (final).png");
        assert_eq!(safe_file_name("my-file_v2.tar.gz"), "my-file_v2.tar.gz");
    }

    #[test]
    fn safe_name_truncates_on_char_boundary() {
        // 300 Cyrillic chars = 600 bytes; the cap must not split a character.
        let long = "я".repeat(300);
        let out = safe_file_name(&long);
        assert!(out.len() <= MAX_DOWNLOAD_NAME_BYTES);
        assert!(!out.is_empty());
        // Round-trips as valid UTF-8 with no replacement characters.
        assert!(out.chars().all(|c| c == 'я'));
    }

    #[test]
    fn safe_name_strips_bidi_override_spoof() {
        // U+202E makes "evil\u{202E}txt.exe" render as "evil exe.txt".
        assert_eq!(safe_file_name("evil\u{202E}txt.exe"), "evil_txt.exe");
        assert_eq!(safe_file_name("a\u{2066}b\u{2069}c.png"), "a_b_c.png");
        for out in [safe_file_name("x\u{202E}y"), safe_file_name("\u{200F}z")] {
            assert!(!out.chars().any(|c| matches!(c,
                '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}')));
        }
    }

    #[test]
    fn safe_name_never_empty_or_control() {
        for raw in ["", "   ", "\u{0}\u{1}", "/", r"\", "//", r"\\"] {
            let out = safe_file_name(raw);
            assert!(!out.is_empty(), "{raw:?} produced an empty name");
            assert!(!out.contains('/') && !out.contains('\\'));
            assert_contained(raw);
        }
    }

    /// An inert name is exactly one `safe_file_name` keeps: every hostile shape fails it,
    /// and everything the sanitizer makes passes it.
    #[test]
    fn inert_names_are_the_ones_safe_file_name_keeps() {
        for raw in [
            "", ".", "..", "...", "../poc.txt", r"..\poc.txt", "a/b", r"a\b", "/etc/passwd",
            r"C:\x\evil.exe", "C:evil.exe", "a.txt:evil", "evil.exe.", "evil.exe ", "CON",
            "con.txt", "LPT9", "x\u{0}y", "tab\there", "evil\u{202E}txt.exe", "a\u{2066}b",
        ] {
            assert!(!is_inert_file_name(raw), "{raw:?} passed as inert");
            assert!(is_inert_file_name(&safe_file_name(raw)), "{raw:?} sanitized to a name that is not inert");
        }
        for name in ["ab12.png", ".bashrc", "Отчёт за июль.pdf", "vacation 🏖️ (final).png", "CONTACT.txt", "COM10.txt"] {
            assert!(is_inert_file_name(name), "{name:?} is a fine name");
        }
        assert!(is_inert_file_name(&"a".repeat(255)));
        assert!(!is_inert_file_name(&"a".repeat(256)), "a name no filesystem takes");
    }
}
