//! `hollow-blobd --version`, on the built program.

use std::process::Command;

/// People ask this of a box that will not start, so it needs no setting and
/// minds no broken one, and it creates nothing.
#[test]
fn version_needs_no_settings() {
    let want = match option_env!("HOLLOW_BLOBD_COMMIT").filter(|c| !c.is_empty()) {
        Some(commit) => format!("hollow-blobd {} ({commit})\n", env!("CARGO_PKG_VERSION")),
        None => format!("hollow-blobd {}\n", env!("CARGO_PKG_VERSION")),
    };
    for flag in ["--version", "-V"] {
        for setting in [None, Some(("BLOBD_NO_SUCH_SETTING", "1"))] {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_hollow-blobd"));
            cmd.arg(flag).env_clear().envs(setting);
            let out = cmd.output().unwrap();
            assert!(out.status.success(), "{flag} {setting:?}: {out:?}");
            assert_eq!(String::from_utf8(out.stdout).unwrap(), want, "{flag} {setting:?}");
            assert!(out.stderr.is_empty(), "{flag} {setting:?}");
        }
    }
}
