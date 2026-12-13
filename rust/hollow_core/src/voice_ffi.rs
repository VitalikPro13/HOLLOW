//! C ABI (and Android JNI) for the capture voice chain in `hollow_voice` (V2 seam 2).
//!
//! Raw `extern "C"`, outside `api` so flutter_rust_bridge never scans it. The forked
//! flutter_webrtc capture processors bind these symbols at RUNTIME, so the names are a
//! contract: Linux `dlopen` + `dlsym` (Dart's own dlopen is RTLD_LOCAL), darwin
//! `dlsym`, Windows `GetProcAddress`; Android binds the natives of
//! `com.cloudwebrtc.webrtc.audio.VoiceBridge`, which drift silently at runtime if
//! that class ever moves.
//!
//! Samples cross this boundary as int16-scale floats (+-32768), the scale WebRTC's APM
//! hands the ports; the chain works at +-1.0 inside.
//!
//! Threads: `create` may block (model load + timing), so background threads only;
//! `process` on the audio thread only, one thread at a time per handle; every other
//! call from any thread. A panic never unwinds into the caller: it is caught, logged,
//! and the handle answers rc 3 from then on with frames untouched.

use std::cell::UnsafeCell;
use std::ffi::{c_char, c_void, CStr};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use hollow_voice::settings::Settings;
use hollow_voice::{frame_len, Control, Outcome, Stats, Voice};

/// Bump on ANY signature or semantic change; ports refuse to bind on mismatch.
pub const HOLLOW_VOICE_ABI_VERSION: u32 = 1;

/// int16 scale of the samples crossing the ABI.
const I16: f32 = 32768.0;
/// Marks a live handle; best effort against a stale or foreign pointer (cleared on free).
const MAGIC: u64 = 0x484f_4c4c_4f57_5631; // "HOLLOWV1"

static LIVE: AtomicUsize = AtomicUsize::new(0);

/// Chains alive right now (created through this ABI, not yet freed).
pub fn live_chains() -> usize {
    LIVE.load(Ordering::Relaxed)
}

/// Seam 2 `HollowVoiceStats`. The caller sets `size` to its own `sizeof`; Rust fills
/// `min(size, sizeof(HollowVoiceStats))` bytes and sets `size` to the bytes it wrote.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct HollowVoiceStats {
    pub size: u32,
    pub engine: i32,
    pub fallback: i32,
    pub ns_ms_ema: f32,
    pub ns_ms_p99: f32,
    pub vad: f32,
    pub input_db: f32,
    pub output_db: f32,
    pub leveler_db: f32,
    pub upward_db: f32,
    pub comp_gr_db: f32,
    pub limiter_gr_db: f32,
    pub deess_gr_db: f32,
    pub delay_ms: f32,
    pub frames: u64,
}

const _: () = assert!(std::mem::size_of::<HollowVoiceStats>() == 64);

impl From<Stats> for HollowVoiceStats {
    fn from(s: Stats) -> Self {
        HollowVoiceStats {
            size: std::mem::size_of::<HollowVoiceStats>() as u32,
            engine: s.engine,
            fallback: s.fallback,
            ns_ms_ema: s.ns_ms_ema,
            ns_ms_p99: s.ns_ms_p99,
            vad: s.vad,
            input_db: s.input_db,
            output_db: s.output_db,
            leveler_db: s.leveler_db,
            upward_db: s.upward_db,
            comp_gr_db: s.comp_gr_db,
            limiter_gr_db: s.limiter_gr_db,
            deess_gr_db: s.deess_gr_db,
            delay_ms: s.delay_ms,
            frames: s.frames,
        }
    }
}

struct Handle {
    magic: AtomicU64,
    ctl: Arc<Control>,
    /// Audio thread only (the `process` contract).
    voice: UnsafeCell<Voice>,
    scratch: UnsafeCell<[f32; hollow_voice::FRAME]>,
    poisoned: AtomicBool,
}

// SAFETY: `voice` and `scratch` are touched only inside `hollow_voice_process`, which the
// ABI contract confines to one thread at a time; everything else goes through `ctl`,
// which is Sync, or atomics.
unsafe impl Sync for Handle {}

/// The handle behind `h`, or None for NULL or a pointer that does not carry the mark.
///
/// # Safety
/// `h` must be NULL or a pointer `hollow_voice_create` returned and not yet freed.
unsafe fn handle<'a>(h: *mut c_void) -> Option<&'a Handle> {
    if h.is_null() || !(h as usize).is_multiple_of(std::mem::align_of::<Handle>()) {
        return None;
    }
    let r = unsafe { &*(h as *const Handle) };
    (r.magic.load(Ordering::Acquire) == MAGIC).then_some(r)
}

/// Reads a NUL-terminated UTF-8 string; None for NULL or invalid UTF-8.
///
/// # Safety
/// `s` must be NULL or point to a NUL-terminated string.
unsafe fn c_str<'a>(s: *const c_char) -> Option<Result<&'a str, ()>> {
    if s.is_null() {
        return None;
    }
    Some(unsafe { CStr::from_ptr(s) }.to_str().map_err(|_| ()))
}

#[unsafe(no_mangle)]
pub extern "C" fn hollow_voice_abi_version() -> u32 {
    HOLLOW_VOICE_ABI_VERSION
}

/// Parses seam-1 settings off the audio thread; a newer version is logged (it parses
/// field by field).
fn parse_settings(j: &str) -> Result<Settings, String> {
    let s = catch_unwind(|| Settings::from_json(j))
        .unwrap_or_else(|_| Err("the parser panicked".to_owned()))?;
    if s.is_newer() {
        crate::hollow_log!(
            "[voice] settings version {} is newer than {}: read field by field",
            s.v,
            hollow_voice::settings::VERSION
        );
    }
    Ok(s)
}

/// Creates a chain for `rate` with seam-1 settings (`json` NULL = defaults; JSON that
/// does not parse also takes the defaults, so the call still gets a chain); NULL on
/// failure (unsupported rate, panic). May block: background threads only.
///
/// # Safety
/// `json` must be NULL or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hollow_voice_create(rate: i32, json: *const c_char) -> *mut c_void {
    let settings = match unsafe { c_str(json) } {
        None => Settings::default(),
        Some(Ok(j)) => parse_settings(j).unwrap_or_else(|e| {
            crate::hollow_log!("[voice] create: settings do not parse, defaults used: {e}");
            Settings::default()
        }),
        Some(Err(())) => {
            crate::hollow_log!("[voice] create: settings are not UTF-8, defaults used");
            Settings::default()
        }
    };
    if rate <= 0 || frame_len(rate as u32).is_none() {
        crate::hollow_log!("[voice] create refused: unsupported rate {rate}");
        return std::ptr::null_mut();
    }
    let t0 = std::time::Instant::now();
    match catch_unwind(|| Voice::new(rate as u32, settings)) {
        Ok(Ok(voice)) => {
            let st = voice.last_stats();
            let precision = hollow_voice::ns::dpdf_shared()
                .map(|s| {
                    format!(
                        "{:?} (calibration fast frames {:.2} ms, p99 {:.2} ms)",
                        s.precision, s.calib_fast_ms, s.calib_p99_ms
                    )
                })
                .unwrap_or_else(|e| format!("unavailable: {e}"));
            let live = LIVE.fetch_add(1, Ordering::Relaxed) + 1;
            // Logged on purpose: "chain running" and "chain absent" must never look alike.
            crate::hollow_log!(
                "[voice] chain ready at {rate} Hz in {} ms: engine {} fallback {}, DPDFNet {precision} (live chains {live})",
                t0.elapsed().as_millis(),
                st.engine,
                st.fallback
            );
            let h = Box::new(Handle {
                magic: AtomicU64::new(MAGIC),
                ctl: voice.control(),
                voice: UnsafeCell::new(voice),
                scratch: UnsafeCell::new([0.0; hollow_voice::FRAME]),
                poisoned: AtomicBool::new(false),
            });
            Box::into_raw(h) as *mut c_void
        }
        Ok(Err(e)) => {
            crate::hollow_log!("[voice] create failed: {e}");
            std::ptr::null_mut()
        }
        Err(_) => {
            crate::hollow_log!("[voice] create panicked");
            std::ptr::null_mut()
        }
    }
}

/// Stages new settings, taken at the next frame boundary: 0 ok, 1 parse error (settings
/// unchanged) or bad handle. Any thread.
///
/// # Safety
/// `h` from `hollow_voice_create` (or NULL); `json` NULL or NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hollow_voice_set_settings(h: *mut c_void, json: *const c_char) -> i32 {
    let Some(h) = (unsafe { handle(h) }) else {
        return 1;
    };
    let Some(Ok(j)) = (unsafe { c_str(json) }) else {
        return 1;
    };
    match catch_unwind(AssertUnwindSafe(|| {
        parse_settings(j).map(|s| h.ctl.set_settings(s))
    })) {
        Ok(Ok(())) => 0,
        Ok(Err(e)) => {
            crate::hollow_log!("[voice] settings refused (kept the old): {e}");
            1
        }
        Err(_) => {
            crate::hollow_log!("[voice] set_settings panicked");
            1
        }
    }
}

/// One 10 ms fullband mono frame in place, `len == rate / 100`, int16-scale floats.
/// 0 ok, 1 bad args, 2 engine error (frame passed through, the engine falls back),
/// 3 panic (frame untouched), 4 unsupported rate or length (frame untouched).
///
/// # Safety
/// `h` from `hollow_voice_create`; `buf` points to `len` writable floats; one thread at
/// a time per handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hollow_voice_process(
    h: *mut c_void,
    buf: *mut f32,
    len: i32,
    rate: i32,
) -> i32 {
    let Some(h) = (unsafe { handle(h) }) else {
        return 1;
    };
    if buf.is_null() || len <= 0 || !(buf as usize).is_multiple_of(std::mem::align_of::<f32>()) {
        return 1;
    }
    if h.poisoned.load(Ordering::Relaxed) {
        return 3;
    }
    let n = len as usize;
    if rate <= 0 || frame_len(rate as u32) != Some(n) {
        return 4;
    }
    // SAFETY: the caller hands `len` valid floats and this thread owns the handle's
    // audio side for the call.
    let buf = unsafe { std::slice::from_raw_parts_mut(buf, n) };
    let voice = unsafe { &mut *h.voice.get() };
    let scratch = unsafe { &mut *h.scratch.get() };
    for (d, s) in scratch.iter_mut().zip(buf.iter()) {
        *d = s / I16;
    }
    // The chain works on the copy, so a panic leaves the caller's frame as it was.
    match catch_unwind(AssertUnwindSafe(|| {
        voice.process(&mut scratch[..n], rate as u32)
    })) {
        Ok(Outcome::Unsupported) => 4,
        Ok(o) => {
            for (d, s) in buf.iter_mut().zip(scratch.iter()) {
                *d = s * I16;
            }
            if o == Outcome::EngineError {
                2
            } else {
                0
            }
        }
        Err(_) => {
            h.poisoned.store(true, Ordering::Relaxed);
            crate::hollow_log!("[voice] process panicked; this chain stays off");
            3
        }
    }
}

/// Muted: the leveler freezes (the mic keeps running under a WebRTC mute). Any thread.
///
/// # Safety
/// `h` from `hollow_voice_create` (or NULL).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hollow_voice_set_muted(h: *mut c_void, muted: i32) {
    if let Some(h) = unsafe { handle(h) } {
        h.ctl.set_muted(muted != 0);
    }
}

/// Hold while share audio plays or is sent: the leveler freezes. Any thread.
///
/// # Safety
/// `h` from `hollow_voice_create` (or NULL).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hollow_voice_set_hold(h: *mut c_void, hold: i32) {
    if let Some(h) = unsafe { handle(h) } {
        h.ctl.set_hold(hold != 0);
    }
}

/// Stream restart: state cleared before the next frame, settings kept. Any thread.
///
/// # Safety
/// `h` from `hollow_voice_create` (or NULL).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hollow_voice_reset(h: *mut c_void) {
    if let Some(h) = unsafe { handle(h) } {
        h.ctl.request_reset();
    }
}

/// Lock-free stats snapshot into `out` (see [`HollowVoiceStats`] for `size`): 0 ok,
/// 1 bad handle, NULL `out` or a `size` under 4. Any thread.
///
/// # Safety
/// `h` from `hollow_voice_create` (or NULL); `out` NULL or `out->size` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hollow_voice_stats(h: *mut c_void, out: *mut HollowVoiceStats) -> i32 {
    let Some(h) = (unsafe { handle(h) }) else {
        return 1;
    };
    if out.is_null() || !(out as usize).is_multiple_of(std::mem::align_of::<u32>()) {
        return 1;
    }
    let want = unsafe { std::ptr::read(out as *const u32) } as usize;
    if want < 4 {
        return 1;
    }
    let n = want.min(std::mem::size_of::<HollowVoiceStats>());
    let mut s = HollowVoiceStats::from(h.ctl.stats());
    s.size = n as u32;
    // SAFETY: the caller declared `want` writable bytes at `out`; n <= want.
    unsafe {
        std::ptr::copy_nonoverlapping(
            &s as *const HollowVoiceStats as *const u8,
            out as *mut u8,
            n,
        );
    }
    0
}

/// Frees a chain. ONLY through the port's retire path (#176): no call on this handle may
/// run concurrently with `free` or follow it, on any thread: `process` (the audio thread),
/// and `set_settings`, `set_muted`, `set_hold`, `reset` and `stats` alike. The handle's
/// mark catches a later call only while the allocator has not reused the memory.
///
/// # Safety
/// `h` from `hollow_voice_create` (or NULL), freed at most once, with every other call
/// on it finished.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hollow_voice_free(h: *mut c_void) {
    let Some(r) = (unsafe { handle(h) }) else {
        return;
    };
    // Clear the mark first, so a second free of the same pointer meets no mark (while
    // the allocator has not reused the memory).
    if r.magic
        .compare_exchange(MAGIC, 0, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    drop(unsafe { Box::from_raw(h as *mut Handle) });
    let live = LIVE.fetch_sub(1, Ordering::Relaxed).saturating_sub(1);
    crate::hollow_log!("[voice] chain freed (live chains {live})");
}

// Android JNI for com.cloudwebrtc.webrtc.audio.VoiceBridge. That Java class calls
// System.loadLibrary("hollow_core") in its static initializer, because FRB's Dart-side
// dlopen does NOT register the .so with ART.
#[cfg(target_os = "android")]
mod android {
    use super::*;
    use jni::objects::{JByteBuffer, JClass, JFloatArray, JLongArray, JString};
    use jni::sys::{jboolean, jint, jlong};
    use jni::JNIEnv;
    use std::ffi::CString;

    /// A Java string as a C string (None for null or an interior NUL).
    fn cstring(env: &mut JNIEnv, s: &JString) -> Option<Option<CString>> {
        if s.is_null() {
            return Some(None);
        }
        let js = env.get_string(s).ok()?;
        let st: String = js.into();
        CString::new(st).ok().map(Some)
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_cloudwebrtc_webrtc_audio_VoiceBridge_nativeAbiVersion(
        _env: JNIEnv,
        _class: JClass,
    ) -> jint {
        HOLLOW_VOICE_ABI_VERSION as jint
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_cloudwebrtc_webrtc_audio_VoiceBridge_nativeCreate(
        mut env: JNIEnv,
        _class: JClass,
        rate: jint,
        json: JString,
    ) -> jlong {
        let Some(c) = cstring(&mut env, &json) else {
            return 0;
        };
        let p = c.as_ref().map(|c| c.as_ptr()).unwrap_or(std::ptr::null());
        unsafe { hollow_voice_create(rate, p) as jlong }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_cloudwebrtc_webrtc_audio_VoiceBridge_nativeSetSettings(
        mut env: JNIEnv,
        _class: JClass,
        handle: jlong,
        json: JString,
    ) -> jint {
        let Some(Some(c)) = cstring(&mut env, &json) else {
            return 1;
        };
        unsafe { hollow_voice_set_settings(handle as *mut c_void, c.as_ptr()) }
    }

    /// Processes `len` native-order floats from offset 0 of a DIRECT ByteBuffer, in place.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_cloudwebrtc_webrtc_audio_VoiceBridge_nativeProcess(
        env: JNIEnv,
        _class: JClass,
        handle: jlong,
        buffer: JByteBuffer,
        len: jint,
        rate: jint,
    ) -> jint {
        if handle == 0 || len <= 0 || buffer.is_null() {
            return 1;
        }
        let addr = match env.get_direct_buffer_address(&buffer) {
            Ok(p) if !p.is_null() => p,
            _ => return 1,
        };
        let cap = match env.get_direct_buffer_capacity(&buffer) {
            Ok(c) => c,
            Err(_) => return 1,
        };
        if (len as usize).saturating_mul(4) > cap {
            return 1;
        }
        unsafe { hollow_voice_process(handle as *mut c_void, addr as *mut f32, len, rate) }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_cloudwebrtc_webrtc_audio_VoiceBridge_nativeSetMuted(
        _env: JNIEnv,
        _class: JClass,
        handle: jlong,
        muted: jboolean,
    ) {
        unsafe { hollow_voice_set_muted(handle as *mut c_void, (muted != 0) as i32) }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_cloudwebrtc_webrtc_audio_VoiceBridge_nativeSetHold(
        _env: JNIEnv,
        _class: JClass,
        handle: jlong,
        hold: jboolean,
    ) {
        unsafe { hollow_voice_set_hold(handle as *mut c_void, (hold != 0) as i32) }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_cloudwebrtc_webrtc_audio_VoiceBridge_nativeReset(
        _env: JNIEnv,
        _class: JClass,
        handle: jlong,
    ) {
        unsafe { hollow_voice_reset(handle as *mut c_void) }
    }

    /// Fills `f` (at least 13 floats: engine, fallback, nsMsEma, nsMsP99, vad, inputDb,
    /// outputDb, levelerDb, upwardDb, compGrDb, limiterGrDb, deessGrDb, delayMs) and
    /// `frames[0]`. 0 ok, 1 bad handle or arrays.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_cloudwebrtc_webrtc_audio_VoiceBridge_nativeStats(
        env: JNIEnv,
        _class: JClass,
        handle: jlong,
        f: JFloatArray,
        frames: JLongArray,
    ) -> jint {
        let mut s = HollowVoiceStats {
            size: std::mem::size_of::<HollowVoiceStats>() as u32,
            ..Default::default()
        };
        if unsafe { hollow_voice_stats(handle as *mut c_void, &mut s) } != 0
            || f.is_null()
            || frames.is_null()
        {
            return 1;
        }
        let vals = [
            s.engine as f32,
            s.fallback as f32,
            s.ns_ms_ema,
            s.ns_ms_p99,
            s.vad,
            s.input_db,
            s.output_db,
            s.leveler_db,
            s.upward_db,
            s.comp_gr_db,
            s.limiter_gr_db,
            s.deess_gr_db,
            s.delay_ms,
        ];
        match env.get_array_length(&f) {
            Ok(n) if n as usize >= vals.len() => {}
            _ => return 1,
        }
        match env.get_array_length(&frames) {
            Ok(n) if n >= 1 => {}
            _ => return 1,
        }
        if env.set_float_array_region(&f, 0, &vals).is_err()
            || env
                .set_long_array_region(&frames, 0, &[s.frames as i64])
                .is_err()
        {
            return 1;
        }
        0
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_cloudwebrtc_webrtc_audio_VoiceBridge_nativeFree(
        _env: JNIEnv,
        _class: JClass,
        handle: jlong,
    ) {
        unsafe { hollow_voice_free(handle as *mut c_void) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    fn tone(n: usize, off: usize, rate: f32) -> Vec<f32> {
        (0..n)
            .map(|i| {
                let t = (off + i) as f32 / rate;
                3000.0 * (2.0 * std::f32::consts::PI * 220.0 * t).sin()
            })
            .collect()
    }

    #[test]
    fn abi_round_trip_and_misuse_answers_codes() {
        assert_eq!(hollow_voice_abi_version(), HOLLOW_VOICE_ABI_VERSION);
        // Bad create arguments: NULL, never a crash.
        assert!(unsafe { hollow_voice_create(22050, std::ptr::null()) }.is_null());
        assert!(unsafe { hollow_voice_create(-1, std::ptr::null()) }.is_null());
        let junk = CString::new("{not json").unwrap();

        let h = unsafe { hollow_voice_create(48000, std::ptr::null()) };
        assert!(!h.is_null());
        let mut frame = tone(480, 0, 48000.0);
        // Misuse: NULL handle, NULL buffer, bad length, bad rate.
        assert_eq!(
            unsafe { hollow_voice_process(std::ptr::null_mut(), frame.as_mut_ptr(), 480, 48000) },
            1
        );
        assert_eq!(
            unsafe { hollow_voice_process(h, std::ptr::null_mut(), 480, 48000) },
            1
        );
        assert_eq!(
            unsafe { hollow_voice_process(h, frame.as_mut_ptr(), 0, 48000) },
            1
        );
        let before = frame.clone();
        assert_eq!(
            unsafe { hollow_voice_process(h, frame.as_mut_ptr(), 479, 48000) },
            4
        );
        assert_eq!(
            unsafe { hollow_voice_process(h, frame.as_mut_ptr(), 480, 22050) },
            4
        );
        assert_eq!(frame, before, "an unsupported frame stays untouched");
        // A pointer that is not a handle carries no mark.
        let mut fake = [0u64; 16];
        assert_eq!(
            unsafe {
                hollow_voice_process(
                    fake.as_mut_ptr() as *mut c_void,
                    frame.as_mut_ptr(),
                    480,
                    48000,
                )
            },
            1
        );

        for n in 0..50 {
            let mut f = tone(480, n * 480, 48000.0);
            assert_eq!(
                unsafe { hollow_voice_process(h, f.as_mut_ptr(), 480, 48000) },
                0
            );
            assert!(f.iter().all(|v| v.is_finite() && v.abs() <= I16));
        }
        // Another rate on the same handle (device switch): processed, not refused.
        let mut f16 = tone(160, 0, 16000.0);
        assert_eq!(
            unsafe { hollow_voice_process(h, f16.as_mut_ptr(), 160, 16000) },
            0
        );

        // Settings: good JSON 0, bad JSON 1, NULL 1.
        let good = CString::new(r#"{"ns":{"engine":"rnnoise"}}"#).unwrap();
        assert_eq!(unsafe { hollow_voice_set_settings(h, good.as_ptr()) }, 0);
        assert_eq!(unsafe { hollow_voice_set_settings(h, junk.as_ptr()) }, 1);
        assert_eq!(unsafe { hollow_voice_set_settings(h, std::ptr::null()) }, 1);
        assert_eq!(
            unsafe { hollow_voice_set_settings(std::ptr::null_mut(), good.as_ptr()) },
            1
        );

        unsafe {
            hollow_voice_set_muted(h, 1);
            hollow_voice_set_hold(h, 1);
            hollow_voice_reset(h);
            hollow_voice_set_muted(std::ptr::null_mut(), 1);
            hollow_voice_reset(std::ptr::null_mut());
        }
        let mut f = tone(480, 0, 48000.0);
        assert_eq!(
            unsafe { hollow_voice_process(h, f.as_mut_ptr(), 480, 48000) },
            0
        );

        // Stats: full struct, a shorter caller struct, and misuse.
        let mut s = HollowVoiceStats {
            size: std::mem::size_of::<HollowVoiceStats>() as u32,
            ..Default::default()
        };
        assert_eq!(unsafe { hollow_voice_stats(h, &mut s) }, 0);
        assert_eq!(s.size, 64);
        assert!(s.frames > 0, "frames {}", s.frames);
        assert!((1..=2).contains(&s.engine));
        let mut short = [0u32; 3];
        short[0] = 8;
        assert_eq!(
            unsafe { hollow_voice_stats(h, short.as_mut_ptr() as *mut HollowVoiceStats) },
            0
        );
        assert_eq!(short[0], 8);
        assert_ne!(short[1], 0, "engine written");
        assert_eq!(short[2], 0, "nothing past the caller's size");
        assert_eq!(unsafe { hollow_voice_stats(h, std::ptr::null_mut()) }, 1);
        let mut tiny = HollowVoiceStats::default();
        assert_eq!(unsafe { hollow_voice_stats(h, &mut tiny) }, 1);
        assert_eq!(
            unsafe { hollow_voice_stats(std::ptr::null_mut(), &mut s) },
            1
        );

        let live = live_chains();
        unsafe { hollow_voice_free(h) };
        assert_eq!(live_chains(), live - 1);
        unsafe { hollow_voice_free(std::ptr::null_mut()) };
    }

    /// Settings that do not parse (a downgrade meeting a newer stored setting, a corrupt
    /// value) still get a chain, on the defaults; a newer version keeps what parses.
    #[test]
    fn create_with_unreadable_settings_gets_a_default_chain() {
        let stats = |h: *mut c_void| {
            let mut s = HollowVoiceStats {
                size: std::mem::size_of::<HollowVoiceStats>() as u32,
                ..Default::default()
            };
            assert_eq!(unsafe { hollow_voice_stats(h, &mut s) }, 0);
            s
        };
        let bad_utf8 = [0xffu8, 0xfe, 0];
        for j in [
            CString::new("{not json").unwrap(),
            CString::new(r#"{"gain_db": "loud"}"#).unwrap(),
            CString::new(r#"{"v": 2, "ns": {"on": false, "engine": 3}, "gain_db": []}"#).unwrap(),
            CString::from_vec_with_nul(bad_utf8.to_vec()).unwrap(),
        ] {
            let h = unsafe { hollow_voice_create(48000, j.as_ptr()) };
            assert!(!h.is_null(), "{j:?}");
            let mut f = tone(480, 0, 48000.0);
            assert_eq!(
                unsafe { hollow_voice_process(h, f.as_mut_ptr(), 480, 48000) },
                0
            );
            let want_off = j.as_bytes().starts_with(b"{\"v\": 2");
            assert_eq!(stats(h).engine == 0, want_off, "{j:?}");
            unsafe { hollow_voice_free(h) };
        }
        // A newer version through set_settings applies too (0), the old one stays strict.
        let h = unsafe { hollow_voice_create(48000, std::ptr::null()) };
        let newer = CString::new(r#"{"v": 3, "preset": 9, "ns": {"on": false}, "x": 1}"#).unwrap();
        let strict = CString::new(r#"{"v": 1, "ns": {"on": 0}}"#).unwrap();
        assert_eq!(unsafe { hollow_voice_set_settings(h, newer.as_ptr()) }, 0);
        assert_eq!(unsafe { hollow_voice_set_settings(h, strict.as_ptr()) }, 1);
        let mut f = tone(480, 0, 48000.0);
        unsafe { hollow_voice_process(h, f.as_mut_ptr(), 480, 48000) };
        assert_eq!(
            stats(h).engine,
            0,
            "the newer settings turned noise suppression off"
        );
        unsafe { hollow_voice_free(h) };
    }
}
