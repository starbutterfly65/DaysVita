//! Minimal Vita FFmpeg ABI probe.
//!
//! This deliberately exposes only the version query in the first native
//! milestone. Decoders will be moved here after the Vita FFmpeg link order and
//! memory budget are validated by the front-end.

use rusty_ffmpeg::ffi;

#[cfg(target_os = "vita")]
#[allow(unsafe_code)]
unsafe extern "C" {
    fn vita_pin_thread_to_core(core: i32);
}

#[allow(unsafe_code)]
pub fn linked_version() -> u32 {
    // FFmpeg encodes major/minor/micro in this integer. Calling the function
    // here makes bindgen and the Vita static libraries part of the build.
    unsafe { ffi::avutil_version() }
}

#[cfg(target_os = "vita")]
#[allow(unsafe_code)]
pub fn pin_thread_to_core(core: i32) {
    // SAFETY: the Vita runtime exports this helper and accepts only core IDs 0-2.
    unsafe { vita_pin_thread_to_core(core) }
}
