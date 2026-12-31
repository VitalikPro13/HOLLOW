//! Every bound the fold puts on what one server's state may hold, in one place
//! (HOL-SEC-260..266). A new growable table or string field joins this list with its
//! bound, and the budget test proves the state at every bound still fits a checkpoint.

/// Live channels, text and voice alike (HOL-SEC-260).
pub(crate) const MAX_CHANNELS: usize = 500;

/// Channel ids the state holds stamps for, live and removed: a fresh id past it is
/// refused, a remembered one still comes back. Lifetime until a later release compacts removed ones.
pub(crate) const MAX_CHANNEL_SLOTS: usize = 1000;

/// Characters of a channel name or category, and of a label name (the app writes 32).
pub(crate) const MAX_NAME_CHARS: usize = 100;

/// Labels one channel's visibility or posting list names.
pub(crate) const MAX_CHANNEL_LABELS: usize = 16;

/// Live labels, and label ids remembered live or deleted (HOL-SEC-263).
pub(crate) const MAX_LABELS: usize = 100;
pub(crate) const MAX_LABEL_SLOTS: usize = 200;

/// Bytes of a label's color (the app writes `#rrggbb`).
pub(crate) const MAX_LABEL_COLOR_BYTES: usize = 16;

/// Live labels one member holds, and labels remembered for one member (assigned or not).
pub(crate) const MAX_LABELS_PER_MEMBER: usize = 16;
pub(crate) const MAX_REMEMBERED_LABELS_PER_MEMBER: usize = 20;

/// Of a member's remembered labels, how many the member's own toggles may fill: the rest
/// is room only staff (`MANAGE_ROLES`) assign in, so nobody can take away staff's way to
/// give them an access label.
pub(crate) const MAX_SELF_REMEMBERED_LABELS: usize = 12;

/// Bytes of a label id: the app writes `lbl-` and 8 hex digits.
pub(crate) const MAX_LABEL_ID_BYTES: usize = 16;

// Listed for the budget test; the fold reads them where they are defined.
#[cfg_attr(not(test), allow(unused_imports))]
pub(crate) use super::server_state::{MAX_SERVER_EMOTES, MAX_SERVER_STICKERS};

/// Entries of the channel layout: every live channel plus categories and separators.
pub(crate) const MAX_LAYOUT_ITEMS: usize = MAX_CHANNELS + 200;

/// Bytes a whole state keeps of the settings no build here reads (ones a newer build
/// wrote), keys and values together.
pub(crate) const MAX_UNKNOWN_SETTING_BYTES: usize = 4096;

/// The registers of the channels' NSFW marks (`nsfw:<channel_id>` = `true` or `false`),
/// written by `ChannelNsfwChanged` alone. They live in the settings because a 0.15.2 owner
/// device drops a `ChannelInfo` field it does not know from the checkpoints it writes, for
/// everyone, while it keeps an unknown setting ([`MAX_UNKNOWN_SETTING_BYTES`]).
const NSFW_PREFIX: &str = "nsfw:";

pub(crate) fn nsfw_key(channel_id: &str) -> String {
    format!("{NSFW_PREFIX}{channel_id}")
}

/// The channel whose NSFW mark `key` holds.
pub(crate) fn nsfw_key_channel(key: &str) -> Option<&str> {
    key.strip_prefix(NSFW_PREFIX)
}

/// The register of the server's AFK voice room, written by `VoiceAfkChanged` alone: a
/// setting for the reason the NSFW marks are. It sorts before them, since an older build
/// keeps the settings it cannot read in key order, within [`MAX_UNKNOWN_SETTING_BYTES`].
pub(crate) const AFK_VOICE_KEY: &str = "afk_voice";

/// The minutes away an AFK room may ask for.
pub(crate) const AFK_MINUTES: [u32; 4] = [5, 15, 30, 60];

/// The register's text for a room, or for none (empty).
pub(crate) fn afk_voice_value(channel_id: &str, minutes: u32) -> String {
    if channel_id.is_empty() { String::new() } else { format!("{minutes}:{channel_id}") }
}

/// What [`afk_voice_value`] wrote: `Some(None)` for no room, `None` for garbage.
pub(crate) fn afk_voice_parse(value: &str) -> Option<Option<(&str, u32)>> {
    if value.is_empty() {
        return Some(None);
    }
    let (minutes, channel) = value.split_once(':')?;
    let minutes = AFK_MINUTES.into_iter().find(|m| m.to_string() == minutes)?;
    super::valid_channel_id(channel).then_some(Some((channel, minutes)))
}

/// A register only its own payload writes: never `ServerSettingChanged`, and never charged
/// to the unknown settings' budget.
pub(crate) fn own_payload_key(key: &str) -> bool {
    key == AFK_VOICE_KEY || nsfw_key_channel(key).is_some()
}

/// The still server icon's key, whose value is the one large setting.
pub(crate) const SERVER_AVATAR_KEY: &str = "server_avatar";

/// Whether `value` has a shape `key`'s reader takes. The still icon is standard base64,
/// all `get_server_avatar` decodes, so its quarter of a MiB never escapes in a checkpoint.
pub(crate) fn setting_shape_fits(key: &str, value: &str) -> bool {
    key != SERVER_AVATAR_KEY || value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
}

/// The server settings this build reads or writes, each with the most bytes its value may
/// hold (HOL-SEC-262). Every bound sits above what the key's reader parses as valid, so
/// 0.15 is never stricter about a value than 0.14 reads it. A key a newer build adds is
/// refused here: it joins this list, with its bound, in the diff that adds it.
pub(crate) const SETTINGS: &[(&str, usize)] = &[
    ("description", 4096),
    // Base64 of a still icon (`image_convert::MAX_SERVER_ICON_STILL_BYTES`), with room
    // for icons made before that cap.
    (SERVER_AVATAR_KEY, 256 * 1024),
    ("server_avatar_anim", 64),
    ("server_banner", 64),
    ("server_banner_animated", 16),
    ("is_private", 16),
    ("is_nsfw", 16),
    ("max_members", 20),
    ("max_file_size_mb", 20),
    ("min_pledge_mb", 20),
    ("relay_catchup_secs", 20),
    ("twitch_verification_enabled", 16),
    ("twitch_owner_verify", 16),
    ("twitch_require_sub", 16),
    ("twitch_min_follow_days", 20),
    ("twitch_channel_id", 32),
    ("twitch_channel_name", 25),
    ("retention_files", 16),
    ("retention_messages", 16),
    ("retention_files_since", 20),
    ("retention_messages_since", 20),
    (super::server_state::VOICE_TEXT_CHAT_KEY, 16),
    (super::server_state::HOME_RELAY_KEY, 256),
    (FRESH_MEMBER_PACE_KEY, 20),
];

/// The bound of a listed setting; `None` for a key this build does not know.
pub(crate) fn setting_bound(key: &str) -> Option<usize> {
    #[cfg(test)]
    if key.len() > 1 && key.starts_with('k') && key[1..].bytes().all(|b| b.is_ascii_digit()) {
        // The digest fixtures' numbered registers.
        return Some(64);
    }
    #[cfg(test)]
    if let Some(max) = switches::read(|s| s.newer.iter().find(|(k, _)| k == key).map(|(_, m)| *m)) {
        return Some(max);
    }
    SETTINGS.iter().find(|(k, _)| *k == key).map(|(_, max)| *max)
}

/// Test only: keys a newer build lists, for the upgrade the test plays.
#[cfg(test)]
pub(crate) fn learn_setting_for_test(key: &str, max: usize) {
    switches::write(|s| s.newer.push((key.to_string(), max)));
}

/// A server name: 1 to 100 characters, none a control character.
pub(crate) const MAX_SERVER_NAME_CHARS: usize = 100;

/// 1 to `max` characters, none a control character (Unicode Cc only, so ZWJ emoji pass).
pub(crate) fn valid_text(s: &str, max: usize) -> bool {
    !s.is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control)
}

/// A label id: the channel id's characters, at most [`MAX_LABEL_ID_BYTES`].
pub(crate) fn valid_label_id(id: &str) -> bool {
    id.len() <= MAX_LABEL_ID_BYTES && super::valid_channel_id(id)
}

/// Characters of a nickname (the app writes 32; empty clears it) (HOL-SEC-261).
pub(crate) const MAX_NICKNAME_CHARS: usize = 64;

/// Live pins across the whole server (HOL-SEC-260); each channel keeps its own 50 too.
pub(crate) const MAX_PINS_PER_SERVER: usize = 1000;

/// Grant registers across the server, revoked ones included: lifetime until a later release
/// compacts revoked ones (HOL-SEC-260).
pub(crate) const MAX_GRANTS: usize = 2048;

/// How far behind its writer's clock a cadence checkpoint puts its element floor
/// (`ServerState::cp_elem_floor`): every channel, layout, pin, label, assignment, emote,
/// sticker and grant op at or below it is decided. Past every re-fold's reach, so no
/// re-fold reverts an op the floor decided.
pub(crate) const ELEM_FLOOR_LAG_MS: u64 = 90 * 24 * 3600 * 1000;
const _: () = assert!(ELEM_FLOOR_LAG_MS > super::refold::R_REACH_MS + super::refold::LISTED_TIMEOUT_MS);

/// Removed elements a cadence checkpoint keeps the stamps of: per channel for unpinned
/// messages, server-wide for emotes and stickers. The newest one it drops becomes that
/// scope's count floor, which decides late ADDS only (HOL-SEC-260).
pub(crate) const PIN_TOMBSTONES_KEPT: usize = 5;
pub(crate) const EMOTE_TOMBSTONES_KEPT: usize = 100;
pub(crate) const STICKER_TOMBSTONES_KEPT: usize = 100;

// Listed for the budget test; the fold reads them where they are defined.
#[cfg_attr(not(test), allow(unused_imports))]
pub(crate) use super::dominance::{WITHDRAWN_MAX, WITHDRAWN_PER_JOINER};

/// [`ELEM_FLOOR_LAG_MS`], or a test's.
pub(crate) fn elem_floor_lag_ms() -> u64 {
    #[cfg(test)]
    if let Some(lag) = switches::read(|s| s.lag) {
        return lag;
    }
    ELEM_FLOOR_LAG_MS
}

/// A test's element floor lag; `None` restores the real one.
#[cfg(test)]
pub(crate) fn set_elem_floor_lag_for_test(lag: Option<u64>) {
    switches::write(|s| s.lag = lag);
}

/// Bytes of a Twitch username (Twitch's own limit).
pub(crate) const MAX_TWITCH_NAME_BYTES: usize = 25;

/// Active bans one staff author may hold on identities with no record (pre-bans), and
/// all staff together; the owner is exempt (HOL-SEC-264).
pub(crate) const PREBANS_PER_AUTHOR: usize = 64;
pub(crate) const MAX_STAFF_PREBANS: usize = 2048;

/// Spans one identity's record may hold: a puppet cannot grow one record by join-leave
/// churn (HOL-SEC-264).
pub(crate) const MAX_SPANS_PER_IDENTITY: usize = 32;

/// Distinct members recorded admitting one span: answerers race, three at most in practice
/// (HOL-SEC-265).
pub(crate) const MAX_ADMITTERS_PER_SPAN: usize = 4;

/// Bytes of the display name an admission carries. The answerer writes the joiner's
/// short id (11 characters), so no honest admission meets it.
pub(crate) const MAX_ADMISSION_NAME_BYTES: usize = 64;

/// Brand-new identities a server admits per [`PACE_WINDOW_MS`] of fold clock, unless the
/// owner's `fresh_member_pace` says otherwise. Above the MLS live cap of 512 per day is
/// churn rather than growth; a server shared on a stream stays inside it.
pub(crate) const DEFAULT_FRESH_MEMBER_PACE: u32 = 500;

/// The owner's `fresh_member_pace` setting takes values in this range.
pub(crate) const FRESH_MEMBER_PACE_RANGE: std::ops::RangeInclusive<u32> = 1..=5000;

/// The owner-only setting that sets the pace.
pub(crate) const FRESH_MEMBER_PACE_KEY: &str = "fresh_member_pace";

pub(crate) const PACE_WINDOW_MS: u64 = 24 * 3600 * 1000;

/// A fresh admission dated this far before the base it folds on is refused: without it an
/// old member could date puppet admissions into past windows with room. The `~join`
/// ring's lifetime, the admission's last-resort carrier.
pub(crate) const BACKDATE_MS: u64 = 72 * 3600 * 1000;

/// Whether the fold judges the span cap, the backdating clause and the pace. Off while a
/// 0.14.x answerer can admit past them: its MLS add of that leaf would be held for good on
/// 0.15 members and split the group (`sec264_a_014_admission_over_the_pace_forks_no_group`),
/// so until `FOLD_PACE` is on only the answerer judges them.
pub(crate) const FOLD_PACE: bool = false;

/// The pace and the backdating clause judge only fresh admissions dated at or after this,
/// so no fold, a no-base record settling included, re-judges an earlier burst.
pub(crate) const PACE_FROM_MS: u64 = 1_796_860_800_000;

/// The pace in force for a server whose owner set `setting` (or nothing).
pub(crate) fn fresh_member_pace(setting: Option<&str>) -> u32 {
    #[cfg(test)]
    if let Some(pace) = switches::read(|s| s.pace) {
        return pace;
    }
    setting
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|p| FRESH_MEMBER_PACE_RANGE.contains(p))
        .unwrap_or(DEFAULT_FRESH_MEMBER_PACE)
}

/// A test's pace, over any setting; `None` restores the setting's.
#[cfg(test)]
pub(crate) fn set_pace_for_test(pace: Option<u32>) {
    switches::write(|s| s.pace = pace);
}

/// A parked joiner's first wait between live asks; each unanswered one doubles it up to
/// [`JOIN_WAIT_MAX_MS`]. The joiner cannot tell a full day of new members from nobody
/// online, so every parked join waits, and waiting joiners spread their asks (HOL-SEC-264).
pub(crate) const JOIN_WAIT_BASE_MS: u64 = 15 * 60 * 1000;
pub(crate) const JOIN_WAIT_MAX_MS: u64 = 6 * 3600 * 1000;
/// Doublings counted; past it every wait is drawn under [`JOIN_WAIT_MAX_MS`].
pub(crate) const JOIN_WAIT_MAX_STEP: u8 = 5;

/// The wait before a parked join's next live ask, after `step` unanswered ones: drawn
/// uniformly up to its cap from `roll` (full jitter), so joiners waiting on one server
/// do not ask together.
pub(crate) fn join_wait_ms(step: u8, roll: u64) -> u64 {
    #[cfg(test)]
    if let Some(wait) = switches::read(|s| s.wait) {
        return wait;
    }
    roll % (join_wait_cap_ms(step) + 1)
}

/// The longest wait after `step` unanswered asks.
pub(crate) fn join_wait_cap_ms(step: u8) -> u64 {
    JOIN_WAIT_BASE_MS.saturating_mul(1u64 << step.min(JOIN_WAIT_MAX_STEP)).min(JOIN_WAIT_MAX_MS)
}

/// A test's exact joiner wait, no jitter; `None` restores the drawn one.
#[cfg(test)]
pub(crate) fn set_join_wait_for_test(wait: Option<u64>) {
    switches::write(|s| s.wait = wait);
}

/// Test only: identities whose replicas fold as 0.14.x does, none of this track's rules
/// (`"*"`: every replica).
#[cfg(test)]
pub(crate) fn fold_as_014(master: &str, old: bool) {
    switches::write(|s| {
        if old {
            s.old_folds.insert(master.to_string());
        } else {
            s.old_folds.remove(master);
        }
    });
}

#[cfg(test)]
pub(crate) fn folds_as_014(master: &str) -> bool {
    switches::read(|s| s.old_folds.contains(master).then_some(())).is_some()
}

/// Ends every switch this thread's test set (and, inside a runtime, the harness's).
#[cfg(test)]
pub(crate) fn clear_for_test() {
    switches::write(|s| *s = Default::default());
    switches::LOCAL.with(|l| *l.borrow_mut() = Default::default());
}

/// A unit test's switches, ended when it drops, pass or panic.
#[cfg(test)]
#[must_use]
pub(crate) struct TestSwitches(());

#[cfg(test)]
pub(crate) fn test_switches() -> TestSwitches {
    clear_for_test();
    TestSwitches(())
}

#[cfg(test)]
impl Drop for TestSwitches {
    fn drop(&mut self) {
        clear_for_test();
    }
}

/// Where the test switches live. A plain test sets them for its own thread only, so
/// `cargo test` threads never see each other's; a harness test, inside its runtime,
/// sets them for every node task it spawns, and only code inside a runtime reads those.
#[cfg(test)]
mod switches {
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::sync::Mutex;

    #[derive(Default)]
    pub(super) struct Switches {
        pub(super) pace: Option<u32>,
        pub(super) lag: Option<u64>,
        pub(super) wait: Option<u64>,
        pub(super) newer: Vec<(String, usize)>,
        pub(super) old_folds: HashSet<String>,
    }

    thread_local! {
        pub(super) static LOCAL: RefCell<Switches> = RefCell::new(Switches::default());
    }
    static RUNTIME: Mutex<Option<Switches>> = Mutex::new(None);

    fn in_runtime() -> bool {
        tokio::runtime::Handle::try_current().is_ok()
    }

    pub(super) fn read<T>(f: impl Fn(&Switches) -> Option<T>) -> Option<T> {
        LOCAL.with(|l| f(&l.borrow())).or_else(|| {
            if !in_runtime() {
                return None;
            }
            RUNTIME.lock().unwrap_or_else(|p| p.into_inner()).as_ref().and_then(&f)
        })
    }

    pub(super) fn write(f: impl FnOnce(&mut Switches)) {
        if in_runtime() {
            f(RUNTIME.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert_with(Default::default));
        } else {
            LOCAL.with(|l| f(&mut l.borrow_mut()));
        }
    }
}

#[cfg(test)]
#[path = "limits_tests.rs"]
mod limits_tests;
