//! Custom FFmpeg IO: short clips retain their complete byte buffer; long
//! uncompressed archive entries use bounded, reusable read-ahead windows.

use super::read_ahead::{ReadAhead, ReadSeek};
use rusty_ffmpeg::ffi;
use std::ffi::c_void;
use std::io::{Read, Seek, SeekFrom};
use std::os::raw::c_int;

/// Size of the intermediate buffer ffmpeg reads through. 32 KiB is ffmpeg's own
/// default for file I/O.
const IO_BUFFER_SIZE: usize = 32 * 1024;

/// Owns a media buffer and the `AVIOContext` that reads it.
///
/// The callback holds a pointer to this struct. Keep it boxed and alive
/// until its format context is closed; the source owns its byte buffers.
pub struct MemoryIo {
    source: Source,
    position: u64,
    len: u64,
    /// Allocated by `avio_alloc_context`; freed in `Drop`.
    context: *mut ffi::AVIOContext,
}

// The pointer is owned exclusively by this struct and never aliased; ffmpeg only
// touches it from whichever thread drives the decoder.
unsafe impl Send for MemoryIo {}

enum Source {
    Memory(Vec<u8>),
    Shared(std::sync::Arc<Vec<u8>>),
    Stream(ReadAhead),
}

impl MemoryIo {
    /// Wraps a buffer. The returned box must outlive any format context built on it.
    pub fn new(data: Vec<u8>) -> Result<Box<MemoryIo>, super::Error> {
        let len = data.len() as u64;
        Self::with_source(Source::Memory(data), len)
    }

    /// Reopening a looping sound shares compressed bytes, without copying them.
    pub fn shared(data: std::sync::Arc<Vec<u8>>) -> Result<Box<MemoryIo>, super::Error> {
        let len = data.len() as u64;
        Self::with_source(Source::Shared(data), len)
    }

    pub fn streaming(source: Box<dyn ReadSeek>) -> Result<Box<MemoryIo>, super::Error> {
        let reader = ReadAhead::new(source, 1024 * 1024)
            .map_err(|_| super::Error::Alloc("media IO worker/windows"))?;
        Self::prepared_stream(reader)
    }

    /// Transfers warmed windows directly; never wraps them in another reader.
    pub fn prepared_stream(mut reader: ReadAhead) -> Result<Box<MemoryIo>, super::Error> {
        let len = reader
            .seek(SeekFrom::End(0))
            .map_err(|_| super::Error::Alloc("media length"))?;
        reader
            .seek(SeekFrom::Start(0))
            .map_err(|_| super::Error::Alloc("media seek"))?;
        Self::with_source(Source::Stream(reader), len)
    }

    fn with_source(source: Source, len: u64) -> Result<Box<MemoryIo>, super::Error> {
        let mut io = Box::new(MemoryIo {
            // Preserve the archive's allocation class. Boxing shrinks to the
            // exact file length and introduces another allocator operation at
            // every cut. Moving the Vec keeps its allocation and pointer.
            source,
            len,
            position: 0,
            context: std::ptr::null_mut(),
        });

        // ffmpeg takes ownership of this buffer and may reallocate it, so it has
        // to come from av_malloc rather than Rust's allocator.
        let buffer = unsafe { ffi::av_malloc(IO_BUFFER_SIZE) } as *mut u8;
        if buffer.is_null() {
            return Err(super::Error::Alloc("AVIO buffer"));
        }

        let opaque = (&mut *io) as *mut MemoryIo as *mut c_void;
        let context = unsafe {
            ffi::avio_alloc_context(
                buffer,
                IO_BUFFER_SIZE as c_int,
                0, // read-only
                opaque,
                Some(read_packet),
                None,
                Some(seek),
            )
        };
        if context.is_null() {
            unsafe { ffi::av_free(buffer.cast()) };
            return Err(super::Error::Alloc("AVIOContext"));
        }
        io.context = context;
        Ok(io)
    }

    pub fn context(&self) -> *mut ffi::AVIOContext {
        self.context
    }

    #[cfg(target_os = "vita")]
    pub(crate) fn is_buffered(&self) -> bool {
        !matches!(self.source, Source::Stream(_))
    }
}

impl Drop for MemoryIo {
    fn drop(&mut self) {
        if self.context.is_null() {
            return;
        }
        if let Source::Stream(reader) = &self.source {
            log::info!("media IO: served={} bytes misses={} wait={:.1}ms discarded={} bytes; windows<=2MiB",
                reader.bytes_served, reader.misses, reader.waits.as_secs_f64() * 1000.0, reader.discarded_bytes);
        }
        unsafe {
            // `avio_context_free` does not free the read buffer, and because
            // we set AVFMT_FLAG_CUSTOM_IO the format context will not have freed it
            // either — so it is ours to release. ffmpeg may have replaced the
            // buffer we handed it, so free whatever the context currently holds.
            //
            // `av_freep` takes a pointer TO the pointer, not the pointer itself.
            ffi::av_freep(std::ptr::addr_of_mut!((*self.context).buffer) as *mut c_void);
            ffi::avio_context_free(&mut self.context);
        }
    }
}

/// ffmpeg read callback. Returns bytes read, or `AVERROR_EOF` at the end.
unsafe extern "C" fn read_packet(opaque: *mut c_void, buf: *mut u8, size: c_int) -> c_int {
    let io = unsafe { &mut *(opaque as *mut MemoryIo) };
    if size <= 0 {
        return -22;
    } // AVERROR(EINVAL)
    let remaining = io.len.saturating_sub(io.position);
    if remaining == 0 {
        return ffi::AVERROR_EOF;
    }
    let n = remaining.min(size as u64) as usize;
    let out = unsafe { std::slice::from_raw_parts_mut(buf, n) };
    let result = match &mut io.source {
        Source::Memory(data) => {
            out.copy_from_slice(&data[io.position as usize..io.position as usize + n]);
            Ok(n)
        }
        Source::Shared(data) => {
            out.copy_from_slice(&data[io.position as usize..io.position as usize + n]);
            Ok(n)
        }
        Source::Stream(reader) => reader.read(out),
    };
    match result {
        Ok(0) => ffi::AVERROR_EOF,
        Ok(n) => {
            io.position += n as u64;
            n as c_int
        }
        Err(err) => {
            log::warn!("media read failed: {err}");
            -5
        } // AVERROR(EIO)
    }
}

/// ffmpeg seek callback. Also answers `AVSEEK_SIZE`, which ASF demuxing needs.
unsafe extern "C" fn seek(opaque: *mut c_void, offset: i64, whence: c_int) -> i64 {
    let io = unsafe { &mut *(opaque as *mut MemoryIo) };
    let len = io.len as i64;

    if whence & ffi::AVSEEK_SIZE as c_int != 0 {
        return len;
    }
    let base = match whence & !(ffi::AVSEEK_FORCE as c_int) {
        0 /* SEEK_SET */ => 0,
        1 /* SEEK_CUR */ => io.position as i64,
        2 /* SEEK_END */ => len,
        _ => return -1,
    };
    let target = base.saturating_add(offset);
    if !(0..=len).contains(&target) {
        return -1;
    }
    if let Source::Stream(reader) = &mut io.source {
        if reader.seek(SeekFrom::Start(target as u64)).is_err() {
            return -1;
        }
    }
    io.position = target as u64;
    target
}
