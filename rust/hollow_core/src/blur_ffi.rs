//! C ABI (and Android JNI) for the camera background blur in `hollow_blur` (#31).
//!
//! Raw `extern "C"`, outside `api` so flutter_rust_bridge never scans it. The forked
//! flutter_webrtc camera filters bind these symbols at RUNTIME, exactly as the capture
//! processors bind `voice_ffi`: Linux `dlopen` + `dlsym`, darwin `dlsym`, Windows
//! `GetProcAddress`; Android binds the natives of
//! `com.cloudwebrtc.webrtc.video.BlurBridge`, which drift silently at runtime if that class
//! ever moves.
//!
//! The contract is a privacy promise. `hollow_blur_process` answers [`HOLLOW_BLUR_SEND`] or
//! something else, and on anything else the port sends NOTHING: never the output, never the
//! camera's own picture. Only a switch the person turned off lets the port skip this filter.
//!
//! Threads: `create` loads the models (a few ms), so not on the camera thread; `process` on
//! the camera thread, one at a time per handle; every other call from any thread, `free`
//! during `process` included. A handle is a number behind the pointer type, never memory: a
//! freed or foreign one is refused, whatever call it comes with. A panic never unwinds into
//! the caller: it is caught, logged, and the handle sends nothing from then on.

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};

use hollow_blur::{Answer, Blur, Control, Format, Level, Picture, PictureMut};

/// Bump on ANY signature or semantic change; `create` refuses a port built for another one.
pub const HOLLOW_BLUR_ABI_VERSION: u32 = 1;

/// The one answer on which the output may be sent. Not 0: a stub or a zeroed return value
/// must not read as "send".
pub const HOLLOW_BLUR_SEND: i32 = 1;
/// Bad or freed handle, bad pointers, sizes that do not match this ABI, or planes that overlap.
pub const HOLLOW_BLUR_BAD_ARGS: i32 = -1;
/// The picture or the output cannot be right (size, stride, length, format).
pub const HOLLOW_BLUR_REFUSED: i32 = -2;
/// The filter broke for good; the camera must be turned off.
pub const HOLLOW_BLUR_DEAD: i32 = -3;
/// Another thread is inside `process` on this handle.
pub const HOLLOW_BLUR_BUSY: i32 = -4;

/// `format` of an input with three planes.
pub const HOLLOW_BLUR_I420: u32 = 1;
/// `format` of an input whose `u` plane holds U and V in turns; `v` may be NULL.
pub const HOLLOW_BLUR_NV12: u32 = 2;

/// A camera picture. `size` = `sizeof`, `len_*` = readable bytes behind each pointer,
/// `rotation` = degrees clockwise to stand upright, `full_range` != 0 = luma uses 0..255.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct HollowBlurInput {
    pub size: u32,
    pub format: u32,
    pub width: i32,
    pub height: i32,
    pub rotation: i32,
    pub full_range: u32,
    pub y: *const u8,
    pub u: *const u8,
    pub v: *const u8,
    pub len_y: u64,
    pub len_u: u64,
    pub len_v: u64,
    pub stride_y: i32,
    pub stride_u: i32,
    pub stride_v: i32,
    pub reserved: u32,
}

/// Where the filtered I420 picture goes. Width and height as `hollow_blur_output_size` says;
/// no plane may overlap another one or the input. Rotation and range stay the input's.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct HollowBlurOutput {
    pub size: u32,
    pub width: i32,
    pub height: i32,
    pub reserved: u32,
    pub y: *mut u8,
    pub u: *mut u8,
    pub v: *mut u8,
    pub len_y: u64,
    pub len_u: u64,
    pub len_v: u64,
    pub stride_y: i32,
    pub stride_u: i32,
    pub stride_v: i32,
    pub reserved2: u32,
}

/// The caller sets `size` to its own `sizeof`; Rust fills what fits. Times in ms.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HollowBlurStats {
    pub size: u32,
    /// 1 full, 2 smaller picture, 3 everything blurred.
    pub level: u32,
    /// Everything is blurred for longer than a moment and the person should be told:
    /// 0 no, 1 the device is too slow, 2 the model gives no usable mask.
    pub trouble: u32,
    /// 1 once the camera should come down to 30 pictures a second.
    pub wants_30: u32,
    pub out_width: u32,
    pub out_height: u32,
    pub ms_avg: f32,
    pub ms_p95: f32,
    pub ms_shrink: f32,
    pub ms_model: f32,
    pub ms_mask: f32,
    pub ms_room: f32,
    pub ms_mix: f32,
    pub reserved: u32,
    pub sent: u64,
    /// Of `sent`, pictures blurred whole.
    pub whole: u64,
    pub refused: u64,
}

const _: () = assert!(std::mem::size_of::<HollowBlurStats>() == 80);
// The numbers `level` promises the ports.
const _: () =
    assert!(Level::Full as u32 == 1 && Level::Smaller as u32 == 2 && Level::Whole as u32 == 3);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(
    std::mem::size_of::<HollowBlurInput>() == 88 && std::mem::size_of::<HollowBlurOutput>() == 80
);

impl From<hollow_blur::Stats> for HollowBlurStats {
    fn from(s: hollow_blur::Stats) -> Self {
        let [ms_shrink, ms_model, ms_mask, ms_room, ms_mix] = s.ms_stage;
        HollowBlurStats {
            size: std::mem::size_of::<HollowBlurStats>() as u32,
            level: s.level as u32,
            trouble: s.trouble as u32,
            wants_30: s.wants_30 as u32,
            out_width: s.out_width,
            out_height: s.out_height,
            ms_avg: s.ms_avg,
            ms_p95: s.ms_p95,
            ms_shrink,
            ms_model,
            ms_mask,
            ms_room,
            ms_mix,
            reserved: 0,
            sent: s.sent,
            whole: s.whole,
            refused: s.refused,
        }
    }
}

struct Handle {
    ctl: Arc<Control>,
    /// Held for the whole of `process`. A panic inside poisons it, and that is what makes the
    /// filter dead: whoever takes the lock learns both at once.
    blur: Mutex<Blur>,
    /// Freed, although a picture may still be inside.
    closed: AtomicBool,
    /// The first refusal is logged, not sixty a second.
    refusal_logged: AtomicBool,
}

/// The filters not freed yet. Every call takes its own `Arc`, so a filter freed during a
/// picture goes when that picture is done.
static LIVE: Mutex<Vec<(usize, Arc<Handle>)>> = Mutex::new(Vec::new());

fn live() -> MutexGuard<'static, Vec<(usize, Arc<Handle>)>> {
    // Nothing panics while it is held, and a list is whole either way.
    LIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Handle {
    fn into_raw(blur: Blur) -> *mut c_void {
        // Never used twice, and too small to be anybody's pointer.
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let h = Arc::new(Handle {
            ctl: blur.control(),
            blur: Mutex::new(blur),
            closed: AtomicBool::new(false),
            refusal_logged: AtomicBool::new(false),
        });
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        live().push((id, h));
        std::ptr::without_provenance_mut(id)
    }
}

/// The filter behind `h`, or None for NULL, a freed handle or anything else.
fn handle(h: *mut c_void) -> Option<Arc<Handle>> {
    let list = live();
    let (_, found) = list.iter().find(|(id, _)| *id == h.addr())?;
    Some(found.clone())
}

#[unsafe(no_mangle)]
pub extern "C" fn hollow_blur_abi_version() -> u32 {
    HOLLOW_BLUR_ABI_VERSION
}

/// Creates the filter of one camera; `abi` is the version the port was built for. NULL when
/// it differs or the models do not load: then the camera stays off.
#[unsafe(no_mangle)]
pub extern "C" fn hollow_blur_create(abi: u32) -> *mut c_void {
    if abi != HOLLOW_BLUR_ABI_VERSION {
        crate::hollow_log!(
            "[blur] create refused: the port speaks ABI {abi}, this is {HOLLOW_BLUR_ABI_VERSION}"
        );
        return std::ptr::null_mut();
    }
    match catch_unwind(Blur::new) {
        Ok(Ok(blur)) => {
            crate::hollow_log!("[blur] filter ready ({})", hollow_blur::simd_name());
            Handle::into_raw(blur)
        }
        Ok(Err(e)) => {
            crate::hollow_log!("[blur] create failed: {e}");
            std::ptr::null_mut()
        }
        Err(_) => {
            crate::hollow_log!("[blur] create panicked");
            std::ptr::null_mut()
        }
    }
}

/// The size the next output must have for a camera picture of `width` x `height`: smaller
/// than the camera's while the device is slow, so ask before every picture. 1 ok, else a bad
/// handle, size or pointer, and nothing is written.
///
/// # Safety
/// The pointers NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hollow_blur_output_size(
    h: *mut c_void,
    width: i32,
    height: i32,
    out_width: *mut i32,
    out_height: *mut i32,
) -> i32 {
    let Some(h) = handle(h) else {
        return HOLLOW_BLUR_BAD_ARGS;
    };
    let side = 1..=16384;
    let aligned = |p: *mut i32| !p.is_null() && p.is_aligned();
    if !side.contains(&width)
        || !side.contains(&height)
        || !aligned(out_width)
        || !aligned(out_height)
    {
        return HOLLOW_BLUR_BAD_ARGS;
    }
    let (w, hh) = h.ctl.output_size(width as usize, height as usize);
    // SAFETY: both pointers are writable by contract, checked for NULL and alignment.
    unsafe {
        out_width.write(w as i32);
        out_height.write(hh as i32);
    }
    1
}

/// The memory of one plane as numbers, to compare before any slice exists.
fn span(p: *const u8, len: u64) -> Option<(usize, usize)> {
    let len = usize::try_from(len)
        .ok()
        .filter(|&n| n <= isize::MAX as usize)?;
    if p.is_null() {
        return (len == 0).then_some((0, 0));
    }
    Some((p as usize, (p as usize).checked_add(len)?))
}

/// True when every plane is memory that can exist, no output plane is empty, and none meets
/// another plane. An output written over the input would leave the clear picture in reach.
fn apart(i: &HollowBlurInput, o: &HollowBlurOutput) -> bool {
    let planes = [
        (o.y as *const u8, o.len_y),
        (o.u as *const u8, o.len_u),
        (o.v as *const u8, o.len_v),
        (i.y, i.len_y),
        (i.u, i.len_u),
        (i.v, i.len_v),
    ];
    let mut at = [(0usize, 0usize); 6];
    for (at, (p, len)) in at.iter_mut().zip(planes) {
        let Some(s) = span(p, len) else {
            return false;
        };
        *at = s;
    }
    (0..3)
        .all(|a| at[a].1 > at[a].0 && (a + 1..6).all(|b| at[a].1 <= at[b].0 || at[b].1 <= at[a].0))
}

/// Filters one picture. [`HOLLOW_BLUR_SEND`]: send the output. ANYTHING else: send nothing.
/// On [`HOLLOW_BLUR_DEAD`] the camera must go off: this handle never sends again.
///
/// # Safety
/// `input` and `output` NULL or readable, their planes readable (writable) for the lengths
/// they name, until THIS call returns; `hollow_blur_free` returning does not end it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hollow_blur_process(
    h: *mut c_void,
    input: *const HollowBlurInput,
    output: *const HollowBlurOutput,
) -> i32 {
    let Some(h) = handle(h) else {
        return HOLLOW_BLUR_BAD_ARGS;
    };
    if input.is_null() || output.is_null() || !input.is_aligned() || !output.is_aligned() {
        return HOLLOW_BLUR_BAD_ARGS;
    }
    // SAFETY: both start with their own size, which is read before anything else.
    let sizes = unsafe { ((*input).size as usize, (*output).size as usize) };
    if sizes
        != (
            std::mem::size_of::<HollowBlurInput>(),
            std::mem::size_of::<HollowBlurOutput>(),
        )
    {
        return HOLLOW_BLUR_BAD_ARGS;
    }
    let (i, o) = unsafe { (*input, *output) };
    if !apart(&i, &o) {
        return HOLLOW_BLUR_BAD_ARGS;
    }
    let mut blur = match h.blur.try_lock() {
        Ok(blur) => blur,
        Err(TryLockError::WouldBlock) => return HOLLOW_BLUR_BUSY,
        Err(TryLockError::Poisoned(_)) => return HOLLOW_BLUR_DEAD,
    };
    // The guard moves in, so a panic drops it on its way out and poisons the lock.
    // SAFETY: the planes are valid by contract, no output plane overlaps anything (`apart`).
    let answer = catch_unwind(AssertUnwindSafe(move || unsafe { run(&mut blur, &i, &o) }));
    match answer {
        Ok(Some(Answer::Send(_))) if h.closed.load(Ordering::Acquire) => HOLLOW_BLUR_BAD_ARGS,
        Ok(Some(Answer::Send(_))) => HOLLOW_BLUR_SEND,
        Ok(refused) => {
            if !h.refusal_logged.swap(true, Ordering::Relaxed) {
                crate::hollow_log!(
                    "[blur] picture refused ({refused:?}): {}x{} turned {} format {} strides {} {} {}, output {}x{}",
                    i.width,
                    i.height,
                    i.rotation,
                    i.format,
                    i.stride_y,
                    i.stride_u,
                    i.stride_v,
                    o.width,
                    o.height
                );
            }
            HOLLOW_BLUR_REFUSED
        }
        Err(_) => {
            crate::hollow_log!("[blur] process panicked; this camera sends nothing any more");
            HOLLOW_BLUR_DEAD
        }
    }
}

/// None = a format or a negative number that has no picture behind it.
///
/// # Safety
/// As `hollow_blur_process`, after its checks.
unsafe fn run(blur: &mut Blur, i: &HollowBlurInput, o: &HollowBlurOutput) -> Option<Answer> {
    let n = |v: i32| usize::try_from(v).ok();
    let slice = |p: *const u8, len: u64| match p.is_null() {
        true => &[][..],
        false => unsafe { std::slice::from_raw_parts(p, len as usize) },
    };
    let input = Picture {
        format: match i.format {
            HOLLOW_BLUR_I420 => Format::I420,
            HOLLOW_BLUR_NV12 => Format::Nv12,
            _ => return None,
        },
        width: n(i.width)?,
        height: n(i.height)?,
        rotation: u32::try_from(i.rotation).ok()?,
        full_range: i.full_range != 0,
        y: slice(i.y, i.len_y),
        u: slice(i.u, i.len_u),
        v: slice(i.v, i.len_v),
        stride_y: n(i.stride_y)?,
        stride_u: n(i.stride_u)?,
        stride_v: match i.format {
            HOLLOW_BLUR_NV12 => 0,
            _ => n(i.stride_v)?,
        },
    };
    let mut output = unsafe {
        PictureMut {
            width: n(o.width)?,
            height: n(o.height)?,
            y: std::slice::from_raw_parts_mut(o.y, o.len_y as usize),
            u: std::slice::from_raw_parts_mut(o.u, o.len_u as usize),
            v: std::slice::from_raw_parts_mut(o.v, o.len_v as usize),
            stride_y: n(o.stride_y)?,
            stride_u: n(o.stride_u)?,
            stride_v: n(o.stride_v)?,
        }
    };
    Some(blur.process(&input, &mut output))
}

/// Another lens, a camera back from a pause, blur switched on: the next picture gets a mask
/// of its own. Any thread, before that picture.
#[unsafe(no_mangle)]
pub extern "C" fn hollow_blur_reset(h: *mut c_void) {
    if let Some(h) = handle(h) {
        h.ctl.request_reset();
    }
}

/// Stats snapshot into `out` (see [`HollowBlurStats`] for `size`): 0 ok, 1 bad handle, NULL
/// `out` or a `size` under 4. Any thread.
///
/// # Safety
/// `out` NULL or `out->size` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hollow_blur_stats(h: *mut c_void, out: *mut HollowBlurStats) -> i32 {
    let Some(h) = handle(h) else {
        return 1;
    };
    if out.is_null() || !(out as usize).is_multiple_of(std::mem::align_of::<u32>()) {
        return 1;
    }
    let want = unsafe { std::ptr::read(out as *const u32) } as usize;
    if want < 4 {
        return 1;
    }
    let n = want.min(std::mem::size_of::<HollowBlurStats>());
    let mut s = HollowBlurStats::from(h.ctl.stats());
    s.size = n as u32;
    // SAFETY: the caller declared `want` writable bytes at `out`; n <= want.
    unsafe {
        std::ptr::copy_nonoverlapping(&s as *const HollowBlurStats as *const u8, out as *mut u8, n);
    }
    0
}

/// Frees a filter. Any thread, any time: a picture inside runs to its end on the camera's
/// thread, is not sent, and takes the filter's memory with it. Every later call with this
/// handle is refused.
#[unsafe(no_mangle)]
pub extern "C" fn hollow_blur_free(h: *mut c_void) {
    let freed = {
        let mut list = live();
        let at = list.iter().position(|(id, _)| *id == h.addr());
        at.map(|at| list.swap_remove(at).1)
    };
    // The list is open again before the filter goes: that is a few megabytes to give back.
    if let Some(h) = freed {
        h.closed.store(true, Ordering::Release);
    }
}

// Android JNI for com.cloudwebrtc.webrtc.video.BlurBridge. That Java class calls
// System.loadLibrary("hollow_core") in its static initializer, as VoiceBridge does.
#[cfg(target_os = "android")]
mod android {
    use super::*;
    use jni::JNIEnv;
    use jni::objects::{JByteBuffer, JClass, JFloatArray, JIntArray, JLongArray};
    use jni::sys::{jboolean, jint, jlong};

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_cloudwebrtc_webrtc_video_BlurBridge_nativeAbiVersion(
        _env: JNIEnv,
        _class: JClass,
    ) -> jint {
        HOLLOW_BLUR_ABI_VERSION as jint
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_cloudwebrtc_webrtc_video_BlurBridge_nativeCreate(
        _env: JNIEnv,
        _class: JClass,
        abi: jint,
    ) -> jlong {
        hollow_blur_create(abi as u32) as jlong
    }

    /// Width in the upper 32 bits, height in the lower; 0 for a bad handle or size.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_cloudwebrtc_webrtc_video_BlurBridge_nativeOutputSize(
        _env: JNIEnv,
        _class: JClass,
        handle: jlong,
        width: jint,
        height: jint,
    ) -> jlong {
        let (mut w, mut h) = (0, 0);
        let rc = unsafe {
            hollow_blur_output_size(handle as *mut c_void, width, height, &mut w, &mut h)
        };
        if rc == 1 {
            (w as jlong) << 32 | h as jlong
        } else {
            0
        }
    }

    /// Address and capacity of a DIRECT ByteBuffer (its position is not looked at, so hand
    /// over slices, as `VideoFrame.I420Buffer` does).
    fn plane(env: &JNIEnv, b: &JByteBuffer) -> Option<(*mut u8, u64)> {
        if b.is_null() {
            return None;
        }
        let p = env
            .get_direct_buffer_address(b)
            .ok()
            .filter(|p| !p.is_null())?;
        Some((p, env.get_direct_buffer_capacity(b).ok()? as u64))
    }

    /// I420 in, I420 out; [`HOLLOW_BLUR_SEND`] or send nothing. `strides` = in y, u, v, out
    /// y, u, v.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_cloudwebrtc_webrtc_video_BlurBridge_nativeProcess(
        env: JNIEnv,
        _class: JClass,
        handle: jlong,
        y: JByteBuffer,
        u: JByteBuffer,
        v: JByteBuffer,
        width: jint,
        height: jint,
        rotation: jint,
        full_range: jboolean,
        out_y: JByteBuffer,
        out_u: JByteBuffer,
        out_v: JByteBuffer,
        out_width: jint,
        out_height: jint,
        strides: JIntArray,
    ) -> jint {
        let mut s = [0 as jint; 6];
        if strides.is_null() || env.get_int_array_region(&strides, 0, &mut s).is_err() {
            // A pending Java exception must not surprise the camera thread.
            let _ = env.exception_clear();
            return HOLLOW_BLUR_BAD_ARGS;
        }
        let planes = [&y, &u, &v, &out_y, &out_u, &out_v].map(|b| plane(&env, b));
        let [Some(y), Some(u), Some(v), Some(oy), Some(ou), Some(ov)] = planes else {
            return HOLLOW_BLUR_BAD_ARGS;
        };
        let input = HollowBlurInput {
            size: std::mem::size_of::<HollowBlurInput>() as u32,
            format: HOLLOW_BLUR_I420,
            width,
            height,
            rotation,
            full_range: (full_range != 0) as u32,
            y: y.0,
            u: u.0,
            v: v.0,
            len_y: y.1,
            len_u: u.1,
            len_v: v.1,
            stride_y: s[0],
            stride_u: s[1],
            stride_v: s[2],
            reserved: 0,
        };
        let output = HollowBlurOutput {
            size: std::mem::size_of::<HollowBlurOutput>() as u32,
            width: out_width,
            height: out_height,
            reserved: 0,
            y: oy.0,
            u: ou.0,
            v: ov.0,
            len_y: oy.1,
            len_u: ou.1,
            len_v: ov.1,
            stride_y: s[3],
            stride_u: s[4],
            stride_v: s[5],
            reserved2: 0,
        };
        unsafe { hollow_blur_process(handle as *mut c_void, &input, &output) }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_cloudwebrtc_webrtc_video_BlurBridge_nativeReset(
        _env: JNIEnv,
        _class: JClass,
        handle: jlong,
    ) {
        hollow_blur_reset(handle as *mut c_void)
    }

    /// Fills `f` (at least 12 floats: level, trouble, wants30, outWidth, outHeight, msAvg,
    /// msP95, msShrink, msModel, msMask, msRoom, msMix) and `counts` (at least 3: sent,
    /// whole, refused). 0 ok, 1 bad handle or arrays.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_cloudwebrtc_webrtc_video_BlurBridge_nativeStats(
        env: JNIEnv,
        _class: JClass,
        handle: jlong,
        f: JFloatArray,
        counts: JLongArray,
    ) -> jint {
        let mut s = HollowBlurStats {
            size: std::mem::size_of::<HollowBlurStats>() as u32,
            ..Default::default()
        };
        if unsafe { hollow_blur_stats(handle as *mut c_void, &mut s) } != 0
            || f.is_null()
            || counts.is_null()
        {
            return 1;
        }
        let vals = [
            s.level as f32,
            s.trouble as f32,
            s.wants_30 as f32,
            s.out_width as f32,
            s.out_height as f32,
            s.ms_avg,
            s.ms_p95,
            s.ms_shrink,
            s.ms_model,
            s.ms_mask,
            s.ms_room,
            s.ms_mix,
        ];
        let n = [s.sent as i64, s.whole as i64, s.refused as i64];
        match env.get_array_length(&f) {
            Ok(k) if k as usize >= vals.len() => {}
            _ => return 1,
        }
        match env.get_array_length(&counts) {
            Ok(k) if k as usize >= n.len() => {}
            _ => return 1,
        }
        let ok = env.set_float_array_region(&f, 0, &vals).is_ok()
            && env.set_long_array_region(&counts, 0, &n).is_ok();
        !ok as jint
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_cloudwebrtc_webrtc_video_BlurBridge_nativeFree(
        _env: JNIEnv,
        _class: JClass,
        handle: jlong,
    ) {
        hollow_blur_free(handle as *mut c_void)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hollow_blur::{Finder, Shape};
    use std::sync::mpsc::{Receiver, Sender, channel};

    const W: usize = 320;
    const H: usize = 240;

    /// A camera picture with a fine pattern, and room for the output.
    struct Frame {
        planes: [Vec<u8>; 3],
        out: [Vec<u8>; 3],
    }

    impl Frame {
        fn new() -> Frame {
            let y = (0..W * H)
                .map(|i| {
                    if (i % W / 2 + i / W / 2).is_multiple_of(2) {
                        40
                    } else {
                        210
                    }
                })
                .collect();
            let c = || vec![128u8; W * H / 4];
            Frame {
                planes: [y, c(), c()],
                out: [vec![0; W * H], vec![0; W * H / 4], vec![0; W * H / 4]],
            }
        }

        fn args(&mut self) -> (HollowBlurInput, HollowBlurOutput) {
            let [y, u, v] = &self.planes;
            let [oy, ou, ov] = &mut self.out;
            (
                HollowBlurInput {
                    size: std::mem::size_of::<HollowBlurInput>() as u32,
                    format: HOLLOW_BLUR_I420,
                    width: W as i32,
                    height: H as i32,
                    rotation: 0,
                    full_range: 0,
                    y: y.as_ptr(),
                    u: u.as_ptr(),
                    v: v.as_ptr(),
                    len_y: y.len() as u64,
                    len_u: u.len() as u64,
                    len_v: v.len() as u64,
                    stride_y: W as i32,
                    stride_u: W as i32 / 2,
                    stride_v: W as i32 / 2,
                    reserved: 0,
                },
                HollowBlurOutput {
                    size: std::mem::size_of::<HollowBlurOutput>() as u32,
                    width: W as i32,
                    height: H as i32,
                    reserved: 0,
                    y: oy.as_mut_ptr(),
                    u: ou.as_mut_ptr(),
                    v: ov.as_mut_ptr(),
                    len_y: oy.len() as u64,
                    len_u: ou.len() as u64,
                    len_v: ov.len() as u64,
                    stride_y: W as i32,
                    stride_u: W as i32 / 2,
                    stride_v: W as i32 / 2,
                    reserved2: 0,
                },
            )
        }
    }

    fn go(h: *mut c_void, i: &HollowBlurInput, o: &HollowBlurOutput) -> i32 {
        unsafe { hollow_blur_process(h, i, o) }
    }

    fn stats(h: *mut c_void) -> HollowBlurStats {
        let mut s = HollowBlurStats {
            size: std::mem::size_of::<HollowBlurStats>() as u32,
            ..Default::default()
        };
        assert_eq!(unsafe { hollow_blur_stats(h, &mut s) }, 0);
        s
    }

    #[test]
    fn a_port_for_another_abi_gets_no_filter() {
        assert_eq!(hollow_blur_abi_version(), HOLLOW_BLUR_ABI_VERSION);
        for abi in [0, HOLLOW_BLUR_ABI_VERSION + 1, u32::MAX] {
            assert!(hollow_blur_create(abi).is_null());
        }
        let h = hollow_blur_create(HOLLOW_BLUR_ABI_VERSION);
        assert!(!h.is_null());
        hollow_blur_free(h);
    }

    #[test]
    fn a_picture_goes_through_and_comes_out_blurred() {
        let h = hollow_blur_create(HOLLOW_BLUR_ABI_VERSION);
        let mut f = Frame::new();
        let (i, o) = f.args();
        let (mut w, mut hh) = (0, 0);
        assert_eq!(
            unsafe { hollow_blur_output_size(h, W as i32, H as i32, &mut w, &mut hh) },
            1
        );
        assert_eq!((w, hh), (W as i32, H as i32));
        assert_eq!(go(h, &i, &o), HOLLOW_BLUR_SEND);
        // Nobody is there: the whole pattern is gone.
        let (lo, hi) = (f.out[0].iter().min(), f.out[0].iter().max());
        assert!(
            hi.unwrap() - lo.unwrap() < 40,
            "{lo:?} {hi:?} of 40 and 210"
        );
        // NV12 with no V plane works too.
        let both = vec![128u8; W * H / 2];
        let (mut i, o) = f.args();
        (i.format, i.u, i.len_u) = (HOLLOW_BLUR_NV12, both.as_ptr(), both.len() as u64);
        (i.stride_u, i.v, i.len_v, i.stride_v) = (W as i32, std::ptr::null(), 0, 0);
        assert_eq!(go(h, &i, &o), HOLLOW_BLUR_SEND);
        let s = stats(h);
        assert_eq!((s.size, s.sent, s.refused, s.trouble), (80, 2, 0, 0));
        assert_eq!((s.out_width, s.out_height), (W as u32, H as u32));
        assert!(s.ms_avg > 0.0 && s.level >= 1);
        hollow_blur_free(h);
    }

    /// Whatever is wrong with a call, the answer is never "send" and the filter lives on.
    #[test]
    fn no_wrong_call_is_ever_answered_with_send() {
        let h = hollow_blur_create(HOLLOW_BLUR_ABI_VERSION);
        let mut f = Frame::new();
        let (i, o) = f.args();
        let null = std::ptr::null_mut();
        assert_eq!(go(null, &i, &o), HOLLOW_BLUR_BAD_ARGS);
        let mut fake = [0u64; 64];
        assert_eq!(go(fake.as_mut_ptr() as _, &i, &o), HOLLOW_BLUR_BAD_ARGS);
        unsafe {
            assert_eq!(
                hollow_blur_process(h, std::ptr::null(), &o),
                HOLLOW_BLUR_BAD_ARGS
            );
            assert_eq!(
                hollow_blur_process(h, &i, std::ptr::null()),
                HOLLOW_BLUR_BAD_ARGS
            );
        }
        type Break = fn(&mut HollowBlurInput, &mut HollowBlurOutput);
        let bad_args: [(&str, Break); 11] = [
            ("another input struct", |i, _| i.size -= 8),
            ("another output struct", |_, o| o.size += 8),
            ("no luma", |i, _| i.y = std::ptr::null()),
            ("no output", |_, o| o.y = std::ptr::null_mut()),
            ("absurd length", |i, _| i.len_u = u64::MAX),
            ("absurd output length", |_, o| o.len_v = u64::MAX),
            ("in place", |i, o| o.y = i.y as *mut u8),
            ("output over the input's end", |i, o| {
                o.y = unsafe { (i.y as *mut u8).add(W * H - 1) }
            }),
            ("colours in place", |i, o| o.v = i.v as *mut u8),
            ("output planes in one place", |_, o| o.v = o.u),
            ("empty output", |_, o| o.len_u = 0),
        ];
        for (what, change) in bad_args {
            let (mut i, mut o) = f.args();
            change(&mut i, &mut o);
            assert_eq!(go(h, &i, &o), HOLLOW_BLUR_BAD_ARGS, "{what}");
        }
        let refused: [(&str, Break); 12] = [
            ("format 0", |i, _| i.format = 0),
            ("format 3", |i, _| i.format = 3),
            ("zero width", |i, _| i.width = 0),
            ("negative height", |i, _| i.height = -240),
            ("negative stride", |i, _| i.stride_y = -320),
            ("narrow stride", |i, _| i.stride_u = 100),
            ("a rotation of 45", |i, _| i.rotation = 45),
            ("a rotation of -90", |i, _| i.rotation = -90),
            ("short luma", |i, _| i.len_y -= 1),
            ("short V", |i, _| i.len_v -= 1),
            ("another output size", |_, o| o.width = 160),
            ("short output", |_, o| o.len_y -= 1),
        ];
        for (what, change) in refused {
            let (mut i, mut o) = f.args();
            change(&mut i, &mut o);
            assert_eq!(go(h, &i, &o), HOLLOW_BLUR_REFUSED, "{what}");
        }
        let (i, o) = f.args();
        assert_eq!(go(h, &i, &o), HOLLOW_BLUR_SEND, "still alive");
        assert_eq!(stats(h).sent, 1);
        hollow_blur_free(h);
    }

    struct Breaks(usize);
    impl Finder for Breaks {
        fn find(&mut self, _: Shape, _: &[f32], mask: &mut [f32]) {
            self.0 += 1;
            // Only once: the filter must stay dead although the finder would work again.
            assert!(self.0 != 3, "the third picture breaks the filter, as asked");
            mask.fill(0.0);
        }
    }

    /// A panic is caught, and from then on nothing is sent, however good the picture.
    #[test]
    fn a_broken_filter_never_sends_again() {
        let h = Handle::into_raw(Blur::with_finder(Box::new(Breaks(0))));
        let mut f = Frame::new();
        let (i, o) = f.args();
        assert_eq!(go(h, &i, &o), HOLLOW_BLUR_SEND);
        assert_eq!(go(h, &i, &o), HOLLOW_BLUR_SEND);
        for _ in 0..5 {
            assert_eq!(go(h, &i, &o), HOLLOW_BLUR_DEAD);
        }
        hollow_blur_reset(h);
        assert_eq!(go(h, &i, &o), HOLLOW_BLUR_DEAD, "a reset does not mend it");
        assert_eq!(stats(h).sent, 2);
        hollow_blur_free(h);
    }

    struct Waits(Mutex<(Sender<()>, Receiver<()>)>);
    impl Finder for Waits {
        fn find(&mut self, _: Shape, _: &[f32], mask: &mut [f32]) {
            let c = self.0.lock().unwrap();
            c.0.send(()).unwrap();
            c.1.recv().unwrap();
            mask.fill(0.0);
        }
    }

    /// Two threads on one handle: the second is sent away, it does not share the memory.
    #[test]
    fn a_second_thread_is_sent_away() {
        let ((inside, wait_inside), (go_on, wait_go_on)) = (channel(), channel());
        let finder = Waits(Mutex::new((inside, wait_go_on)));
        let h = Handle::into_raw(Blur::with_finder(Box::new(finder))) as usize;
        let first = std::thread::spawn(move || {
            let mut f = Frame::new();
            let (i, o) = f.args();
            go(h as *mut c_void, &i, &o)
        });
        wait_inside.recv().unwrap();
        let mut f = Frame::new();
        let (i, o) = f.args();
        assert_eq!(go(h as *mut c_void, &i, &o), HOLLOW_BLUR_BUSY);
        go_on.send(()).unwrap();
        assert_eq!(first.join().unwrap(), HOLLOW_BLUR_SEND);
        hollow_blur_free(h as *mut c_void);
    }

    /// Every call a freed handle can meet.
    fn refused_everywhere(h: *mut c_void) {
        let mut f = Frame::new();
        let (i, o) = f.args();
        assert_eq!(go(h, &i, &o), HOLLOW_BLUR_BAD_ARGS);
        let mut s = HollowBlurStats {
            size: std::mem::size_of::<HollowBlurStats>() as u32,
            ..Default::default()
        };
        assert_eq!(unsafe { hollow_blur_stats(h, &mut s) }, 1);
        let (mut w, mut hh) = (0, 0);
        let rc = unsafe { hollow_blur_output_size(h, W as i32, H as i32, &mut w, &mut hh) };
        assert_eq!(rc, HOLLOW_BLUR_BAD_ARGS);
        hollow_blur_reset(h);
        hollow_blur_free(h);
    }

    /// The camera is closed while a picture is inside: that picture ends in memory that is
    /// still there, is not sent, and nothing is left behind.
    #[test]
    fn a_filter_freed_during_a_picture_goes_with_that_picture() {
        struct Held {
            waits: Waits,
            _token: Arc<()>,
        }
        impl Finder for Held {
            fn find(&mut self, s: Shape, rgb: &[f32], mask: &mut [f32]) {
                self.waits.find(s, rgb, mask);
            }
        }
        let ((inside, wait_inside), (go_on, wait_go_on)) = (channel(), channel());
        let token = Arc::new(());
        let alive = Arc::downgrade(&token);
        let finder = Held {
            waits: Waits(Mutex::new((inside, wait_go_on))),
            _token: token,
        };
        let h = Handle::into_raw(Blur::with_finder(Box::new(finder))) as usize;
        let camera = std::thread::spawn(move || {
            let mut f = Frame::new();
            let (i, o) = f.args();
            go(h as *mut c_void, &i, &o)
        });
        wait_inside.recv().unwrap();
        hollow_blur_free(h as *mut c_void);
        refused_everywhere(h as *mut c_void);
        assert!(alive.upgrade().is_some(), "the picture still needs it");
        go_on.send(()).unwrap();
        assert_eq!(camera.join().unwrap(), HOLLOW_BLUR_BAD_ARGS, "not sent");
        assert!(alive.upgrade().is_none(), "the filter was left behind");
        refused_everywhere(h as *mut c_void);
    }

    /// The same without anybody waiting for anybody; AddressSanitizer looks at this one.
    #[test]
    fn a_camera_may_be_closed_at_any_moment() {
        // A freed filter that lives on is a failure here, not a test that never ends.
        let soon = || {
            let start = std::time::Instant::now();
            move || assert!(start.elapsed().as_secs() < 20, "freed, and it goes on")
        };
        for round in 0..20 {
            let (camera_soon, app_soon) = (soon(), soon());
            let h = hollow_blur_create(HOLLOW_BLUR_ABI_VERSION) as usize;
            let camera = std::thread::spawn(move || {
                let mut f = Frame::new();
                let (i, o) = f.args();
                let mut sent = 0;
                while go(h as *mut c_void, &i, &o) == HOLLOW_BLUR_SEND {
                    sent += 1;
                    camera_soon();
                }
                assert_eq!(go(h as *mut c_void, &i, &o), HOLLOW_BLUR_BAD_ARGS);
                sent
            });
            let app = std::thread::spawn(move || {
                let mut s = HollowBlurStats {
                    size: std::mem::size_of::<HollowBlurStats>() as u32,
                    ..Default::default()
                };
                while unsafe { hollow_blur_stats(h as *mut c_void, &mut s) } == 0 {
                    hollow_blur_reset(h as *mut c_void);
                    app_soon();
                }
            });
            std::thread::sleep(std::time::Duration::from_micros(10_000 + 700 * round));
            hollow_blur_free(h as *mut c_void);
            app.join().unwrap();
            println!("round {round}: {} sent", camera.join().unwrap());
        }
    }

    /// Whoever comes in after the panic finds a dead filter, however closely it follows.
    #[test]
    fn no_other_thread_gets_a_picture_out_of_a_broken_filter() {
        struct Once(bool);
        impl Finder for Once {
            fn find(&mut self, _: Shape, _: &[f32], mask: &mut [f32]) {
                assert!(
                    std::mem::replace(&mut self.0, true),
                    "breaks once, as asked"
                );
                mask.fill(0.0);
            }
        }
        for _ in 0..50 {
            let h = Handle::into_raw(Blur::with_finder(Box::new(Once(false)))) as usize;
            let threads: Vec<_> = (0..4)
                .map(|_| {
                    std::thread::spawn(move || {
                        let mut f = Frame::new();
                        let (i, o) = f.args();
                        loop {
                            match go(h as *mut c_void, &i, &o) {
                                HOLLOW_BLUR_BUSY => {}
                                rc => return rc,
                            }
                        }
                    })
                })
                .collect();
            for t in threads {
                assert_eq!(t.join().unwrap(), HOLLOW_BLUR_DEAD);
            }
            hollow_blur_free(h as *mut c_void);
        }
    }

    #[test]
    fn stats_and_sizes_take_no_bad_pointer() {
        let h = hollow_blur_create(HOLLOW_BLUR_ABI_VERSION);
        let null = std::ptr::null_mut();
        let mut short = [0u32; 4];
        short[0] = 8;
        assert_eq!(
            unsafe { hollow_blur_stats(h, short.as_mut_ptr() as *mut HollowBlurStats) },
            0
        );
        assert_eq!(
            (short[0], short[2]),
            (8, 0),
            "nothing past the caller's size"
        );
        assert_ne!(short[1], 0, "the level is there");
        assert_eq!(unsafe { hollow_blur_stats(h, std::ptr::null_mut()) }, 1);
        let mut tiny = HollowBlurStats::default();
        assert_eq!(unsafe { hollow_blur_stats(h, &mut tiny) }, 1);
        assert_eq!(unsafe { hollow_blur_stats(null, &mut tiny) }, 1);
        let (mut w, mut hh) = (7, 7);
        for (handle, a, b) in [
            (null, 640, 480),
            (h, 0, 480),
            (h, 640, -1),
            (h, i32::MAX, 9),
        ] {
            let rc = unsafe { hollow_blur_output_size(handle, a, b, &mut w, &mut hh) };
            assert_eq!(rc, HOLLOW_BLUR_BAD_ARGS);
        }
        assert_eq!((w, hh), (7, 7));
        unsafe {
            assert_ne!(
                hollow_blur_output_size(h, 640, 480, std::ptr::null_mut(), &mut hh),
                1
            );
        }
        hollow_blur_reset(null);
        hollow_blur_free(null);
        hollow_blur_free(h);
    }
}
