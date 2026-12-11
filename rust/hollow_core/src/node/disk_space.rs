//! Free space on the volume holding a folder, and how much of a file is really on disk.
//!
//! A storage-node partial is sized to its full length up front; on APFS, ext4 and F2FS that
//! reserves nothing (sparse), on NTFS it allocates. The fill's space check counts what each
//! partial may still grow by, so two fills can never both pass on the same free bytes.

use std::path::Path;

#[cfg(test)]
fn test_free() -> &'static std::sync::Mutex<Option<u64>> {
    static FREE: std::sync::OnceLock<std::sync::Mutex<Option<u64>>> = std::sync::OnceLock::new();
    FREE.get_or_init(Default::default)
}

/// Pretend the volume has `bytes` free (`None` = ask the OS again).
#[cfg(test)]
pub(crate) fn set_free_for_test(bytes: Option<u64>) {
    if let Ok(mut f) = test_free().lock() {
        *f = bytes;
    }
}

/// Bytes an unprivileged writer may still use on the volume holding `dir`; `None` when the OS
/// does not say (the caller treats that as no room).
pub(crate) fn available(dir: &Path) -> Option<u64> {
    #[cfg(test)]
    if let Ok(f) = test_free().lock()
        && let Some(b) = *f
    {
        return Some(b);
    }
    os_available(dir)
}

#[cfg(unix)]
fn os_available(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a NUL-terminated path and `s` a writable statvfs.
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)] // the field widths differ by platform
    Some((s.f_bavail as u64).saturating_mul(s.f_frsize as u64))
}

#[cfg(windows)]
fn os_available(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut avail: u64 = 0;
    // SAFETY: `wide` is NUL-terminated; the two totals we do not need may be null.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(avail)
}

#[cfg(not(any(unix, windows)))]
fn os_available(_dir: &Path) -> Option<u64> {
    None
}

/// Pretend every file's length is allocated, as NTFS does at `set_len` (false = ask the OS).
#[cfg(test)]
pub(crate) fn allocate_whole_for_test(on: bool) {
    WHOLE.store(on, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(test)]
static WHOLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Bytes the file's blocks take on disk now (Windows allocates the whole length at `set_len`).
pub(crate) fn allocated(meta: &std::fs::Metadata) -> u64 {
    #[cfg(test)]
    if WHOLE.load(std::sync::atomic::Ordering::SeqCst) {
        return meta.len();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.blocks().saturating_mul(512).min(meta.len())
    }
    #[cfg(not(unix))]
    {
        meta.len()
    }
}

/// How many more bytes `path` may take as it fills: its length less what is allocated.
pub(crate) fn may_grow(path: &Path) -> u64 {
    match std::fs::metadata(path) {
        Ok(m) => m.len().saturating_sub(allocated(&m)),
        Err(_) => 0,
    }
}
