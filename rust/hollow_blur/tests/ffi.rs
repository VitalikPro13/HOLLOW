//! Runs the C ABI's own tests (`hollow_core/src/blur_ffi.rs`) without building hollow_core.

#[macro_export]
macro_rules! hollow_log {
    ($($arg:tt)*) => {
        println!($($arg)*)
    };
}

// hollow_core formats it, in its own edition.
#[rustfmt::skip]
#[path = "../../hollow_core/src/blur_ffi.rs"]
mod blur_ffi;
