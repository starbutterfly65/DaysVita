//! Video and audio decoding for DaysEngine, over the **system** ffmpeg.
//!
//! The game's media is unusual in one helpful way: **the movies carry no audio
//! stream**. Every sound is a separate Ogg Vorbis file triggered by its own
//! script statement. So there is no muxed A/V sync problem — video and audio are
//! independent streams, both slaved to the 24 fps script clock.
//!
//! * Video is WMV3 (VC-1 Main), 800x452, 24 fps. Decoded lazily, frame by frame.
//! * Audio is Vorbis. Decoded eagerly to interleaved stereo f32 at the mixer
//!   rate, because clips are short and the mixer wants random access.
//!
//! This is the only crate in the workspace that uses `unsafe`. It is confined to
//! FFI calls; everything the rest of the engine touches is safe.

#![deny(unsafe_op_in_unsafe_fn)]

use rusty_ffmpeg::ffi;
use std::ffi::c_int;

#[cfg(target_os = "vita")]
use std::ffi::{c_char, c_void, CStr};

#[cfg(target_os = "vita")]
use std::fs::OpenOptions;
#[cfg(target_os = "vita")]
use std::io::Write;
#[cfg(target_os = "vita")]
use std::sync::{Mutex, OnceLock};

mod io;
mod pixel_pool;
pub(crate) mod read_ahead;

pub mod audio;
pub mod filter;
pub mod grain;
pub mod image;
pub mod video;

pub use audio::{decode_audio, decode_audio_progressive, AudioBuffer};
pub use image::{ImageScaler, Scaled};
pub use video::{Pixels, Timings, VideoDecoder, VideoFrame, VideoScaler};

/// Install a small, thread-safe FFmpeg callback on Vita.
///
/// FFmpeg's VC-1 decoder can abort from an internal assertion. The normal
/// Vita stderr is not preserved by the launcher, so keep the fully formatted
/// message beside the engine log. This intentionally does not call `log!`:
/// callbacks run on decoder threads and logging from here can recurse into
/// FFmpeg while it is already handling an error.
#[cfg(target_os = "vita")]
pub fn init_ffmpeg_logging() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    if INSTALLED.get().is_some() {
        return;
    }

    // Keep the callback at ERROR and above. This includes AV_LOG_PANIC, which
    // is what av_assert0 uses, without flooding the log with every packet.
    unsafe {
        ffi::av_log_set_level(ffi::AV_LOG_ERROR as c_int);
        ffi::av_log_set_callback(Some(ffmpeg_log_callback));
    }
    let cpu_flags = unsafe { ffi::av_get_cpu_flags() };
    log::info!(
        "FFmpeg CPU flags={:#x} NEON={}",
        cpu_flags,
        cpu_flags & ffi::AV_CPU_FLAG_NEON as c_int != 0
    );
    let _ = INSTALLED.set(());
}

#[cfg(target_os = "vita")]
unsafe extern "C" fn ffmpeg_log_callback(
    _context: *mut c_void,
    level: c_int,
    format: *const c_char,
    args: ffi::va_list,
) {
    if format.is_null() {
        return;
    }
    // Some FFmpeg builds call a custom callback for messages below the global
    // threshold too. Never let packet-level verbose output contend with the
    // Vita audio and render threads or grow the persistent log without bound.
    if level > ffi::AV_LOG_ERROR as c_int {
        return;
    }

    // The Vita binding exposes the ARM va_list layout used by newlib. Calling
    // vsnprintf once consumes the callback's va_list and yields the same text
    // that FFmpeg's default callback would have printed.
    let mut line = [0i8; 1024];
    let written = unsafe { vsnprintf(line.as_mut_ptr(), line.len(), format, args) };
    if written < 0 {
        return;
    }
    let len = (written as usize).min(line.len().saturating_sub(1));
    let text = unsafe {
        CStr::from_bytes_until_nul(std::slice::from_raw_parts(
            line.as_ptr().cast::<u8>(),
            len + 1,
        ))
    }
    .map(|value| value.to_string_lossy())
    .unwrap_or_default();

    static FILE: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();
    let file = FILE.get_or_init(|| {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(crate::vita_paths::LOG_PATH)
            .ok()
            .map(Mutex::new)
    });
    if let Some(file) = file {
        if let Ok(mut file) = file.lock() {
            let _ = write!(file, "[ffmpeg level={level}] {text}");
            let _ = file.flush();
        }
    }
}

#[cfg(target_os = "vita")]
unsafe extern "C" {
    fn vsnprintf(
        buffer: *mut c_char,
        size: usize,
        format: *const c_char,
        args: ffi::va_list,
    ) -> c_int;
}

/// Mixer sample rate, from `Ini/DX8SOUND.INI` (`SamplePerSec`). Vita's main
/// audio output port is guaranteed at 48 kHz, so the Vita build decodes and
/// mixes at that rate instead of relying on the less portable 44.1 kHz BGM
/// port. Desktop keeps the original game's 44.1 kHz setting.
#[cfg(target_os = "vita")]
pub const SAMPLE_RATE: u32 = 48_000;
#[cfg(not(target_os = "vita"))]
pub const SAMPLE_RATE: u32 = 44_100;
/// Mixer channel count, from `Ini/DX8SOUND.INI` (`Channels`).
pub const CHANNELS: u32 = 2;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{what} failed: {}", describe(*.code))]
    Ffmpeg { what: &'static str, code: c_int },
    #[error("no {0} stream in this file")]
    NoStream(&'static str),
    #[error("no decoder available for codec {0}")]
    NoDecoder(String),
    #[error("out of memory allocating {0}")]
    Alloc(&'static str),
    #[error("invalid audio decode: {0}")]
    Audio(String),
    #[error("{0}")]
    Filter(String),
    #[error(
        "the frame is YUV for the GPU, not RGBA; this decoder was set to [Video] Scaler = gpu"
    )]
    NotRgba,
}

impl Error {
    fn check(what: &'static str, code: c_int) -> Result<c_int, Error> {
        if code < 0 {
            Err(Error::Ffmpeg { what, code })
        } else {
            Ok(code)
        }
    }
}

/// Renders an ffmpeg error code as its human-readable message.
fn describe(code: c_int) -> String {
    let mut buf = [0i8; ffi::AV_ERROR_MAX_STRING_SIZE as usize];
    // SAFETY: buf is correctly sized and av_strerror never writes past it.
    let ok = unsafe { ffi::av_strerror(code, buf.as_mut_ptr().cast(), buf.len()) } == 0;
    if !ok {
        return format!("error {code}");
    }
    // SAFETY: av_strerror wrote a NUL-terminated string on success.
    let s = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr().cast()) };
    s.to_string_lossy().into_owned()
}

/// Version string of the ffmpeg we linked against. For diagnostics.
pub fn ffmpeg_version() -> String {
    // SAFETY: av_version_info returns a static NUL-terminated string.
    unsafe {
        std::ffi::CStr::from_ptr(ffi::av_version_info())
            .to_string_lossy()
            .into_owned()
    }
}

#[cfg(target_os = "vita")]
pub(crate) use audio::wait_for_audio_workers;
