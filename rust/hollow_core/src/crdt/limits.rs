//! Every bound the fold puts on what one server's state may hold, in one place
//! (HOL-SEC-260..266). A new growable table or string field joins this list with its
//! bound, and the budget test proves the state at every bound still fits a checkpoint.

/// Spans one identity's record may hold: a puppet cannot grow one record by join-leave
/// churn (HOL-SEC-264).
pub(crate) const MAX_SPANS_PER_IDENTITY: usize = 32;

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
/// so until the 0.16 relay floor only the answerer judges them.
pub(crate) const FOLD_PACE: bool = false;

/// The pace and the backdating clause judge only fresh admissions dated at or after this,
/// so no fold, a no-base record settling included, re-judges an earlier burst.
pub(crate) const PACE_FROM_MS: u64 = 1_796_083_200_000;

/// The pace in force for a server whose owner set `setting` (or nothing).
pub(crate) fn fresh_member_pace(setting: Option<&str>) -> u32 {
    #[cfg(test)]
    if let Some(pace) = test_pace() {
        return pace;
    }
    setting
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|p| FRESH_MEMBER_PACE_RANGE.contains(p))
        .unwrap_or(DEFAULT_FRESH_MEMBER_PACE)
}

#[cfg(test)]
static TEST_PACE: std::sync::Mutex<Option<u32>> = std::sync::Mutex::new(None);

#[cfg(test)]
fn test_pace() -> Option<u32> {
    TEST_PACE.lock().ok().and_then(|p| *p)
}

/// A test's pace, over any setting; `None` restores the setting's.
#[cfg(test)]
pub(crate) fn set_pace_for_test(pace: Option<u32>) {
    if let Ok(mut p) = TEST_PACE.lock() {
        *p = pace;
    }
}

/// Test only: identities whose replicas fold as 0.14.x does, none of this track's rules.
#[cfg(test)]
static OLD_FOLDS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::LazyLock::new(Default::default);

#[cfg(test)]
pub(crate) fn fold_as_014(master: &str, old: bool) {
    let mut set = OLD_FOLDS.lock().unwrap_or_else(|p| p.into_inner());
    if old {
        set.insert(master.to_string());
    } else {
        set.remove(master);
    }
}

#[cfg(test)]
pub(crate) fn folds_as_014(master: &str) -> bool {
    OLD_FOLDS.lock().unwrap_or_else(|p| p.into_inner()).contains(master)
}

#[cfg(test)]
pub(crate) fn clear_for_test() {
    set_pace_for_test(None);
    OLD_FOLDS.lock().unwrap_or_else(|p| p.into_inner()).clear();
}
