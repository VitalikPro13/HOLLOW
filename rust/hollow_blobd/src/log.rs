//! Log lines go to stderr (the journal under systemd or docker). Rule: counts and
//! error kinds only; never a blob id, an address, a pass or device key, a path
//! under the data directory or a request line. A closed stderr never panics.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};

static DEBUG: AtomicBool = AtomicBool::new(false);

pub fn set_debug(on: bool) {
    DEBUG.store(on, Ordering::Relaxed);
}

pub fn debug_on() -> bool {
    DEBUG.load(Ordering::Relaxed)
}

pub fn emit(level: &str, args: std::fmt::Arguments<'_>) {
    let _ = writeln!(std::io::stderr().lock(), "hollow-blobd {level}: {args}");
}

#[macro_export]
macro_rules! info {
    ($($t:tt)*) => { $crate::log::emit("info", format_args!($($t)*)) };
}

#[macro_export]
macro_rules! debug {
    ($($t:tt)*) => { if $crate::log::debug_on() { $crate::log::emit("debug", format_args!($($t)*)) } };
}

#[cfg(test)]
mod tests {
    /// Source scan: no log line formats anything that could name a blob, a person or an address.
    #[test]
    fn logs_name_no_id_address_or_key() {
        let forbidden = ["id", "hex", "ip", "peer", "addr", "device", "dev", "pass", "path", "nonce", "key", "token", "upload", "url", "scope", "master", "sub"];
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = vec![];
        for e in std::fs::read_dir(&dir).unwrap() {
            let p = e.unwrap().path();
            if p.extension().is_some_and(|x| x == "rs") {
                files.push(p);
            }
        }
        let mut lines = 0;
        for f in files {
            let text = std::fs::read_to_string(&f).unwrap().replace("\r\n", "\n");
            for (n, line) in text.lines().enumerate() {
                let Some(at) = line.find("info!(").or_else(|| line.find("debug!(")) else { continue };
                if line.trim_start().starts_with("//") || line.contains("macro_rules") {
                    continue;
                }
                lines += 1;
                // Literal words are fine; what is formatted (arguments, `{name}` captures) is not.
                let mut call = String::new();
                let (mut in_str, mut in_brace) = (false, false);
                for c in line[at..].chars() {
                    match (in_str, c) {
                        (false, '"') => in_str = true,
                        (true, '"') => in_str = false,
                        (true, '{') => in_brace = true,
                        (true, '}') => {
                            in_brace = false;
                            call.push(' ');
                        }
                        (true, c) if in_brace => call.push(c),
                        (true, _) => {}
                        (false, c) => call.push(c),
                    }
                }
                let words: Vec<&str> = call
                    .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .filter(|w| !w.is_empty())
                    .collect();
                for w in &words {
                    assert!(!forbidden.contains(w), "{}:{} logs `{w}`: {line}", f.display(), n + 1);
                }
            }
        }
        assert!(lines >= 8, "the scan found the log lines ({lines})");
    }
}
