//! WMV3 video decoding.

use super::filter;
use super::grain;
use super::io::MemoryIo;
use super::Error;
use rusty_ffmpeg::ffi;
use std::ffi::c_int;
use std::ffi::CStr;
use std::time::{Duration, Instant};

#[cfg(all(target_os = "vita", feature = "vita-vc1-probe"))]
extern "C" {
    fn daysengine_vc1_probe_take_v2(codec: *const ffi::AVCodecContext, totals: *mut [u64; 7]);
}

fn timestamp_frame_index(timestamp: i64, origin: i64, time_base: f64, frame_rate: f64) -> u64 {
    let frame = (timestamp.saturating_sub(origin) as f64 * time_base * frame_rate).round();
    if !frame.is_finite() || frame <= 0.0 {
        0
    } else {
        frame.min(u64::MAX as f64) as u64
    }
}

/// One decoded frame.
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    /// The picture: RGBA at the size it was asked for, or the clip's own YUV
    /// for a GPU to convert and scale. See [`VideoScaler::Gpu`].
    pub pixels: Pixels,
    /// 0-based position in the clip. This, not [`Self::timestamp`], is what the
    /// engine schedules against: the script clock counts frames at 24 fps and
    /// every movie in the game is constant frame rate.
    pub index: u64,
    /// Presentation time in seconds from the start of the clip.
    ///
    /// Taken from the container when it has one. The final flushed frame of an
    /// ASF clip carries no timestamp, so that case falls back to
    /// `index / frame_rate`.
    pub timestamp: f64,
}

impl VideoFrame {
    /// Memory retained by the picture, including any shared FFmpeg buffers.
    pub fn buffer_bytes(&self) -> usize {
        match &self.pixels {
            Pixels::Rgba(bytes) | Pixels::I420(bytes) => bytes.capacity(),
            #[cfg(target_os = "vita")]
            Pixels::YuvPlanes(planes) => planes.bytes,
        }
    }
    /// The picture as packed RGBA, or `None` when it is YUV for a GPU.
    pub fn rgba(&self) -> Option<&[u8]> {
        match &self.pixels {
            Pixels::Rgba(rgba) => Some(rgba),
            _ => None,
        }
    }

    /// The picture as packed RGBA. An error when it is YUV for a GPU, which
    /// only a decoder set to [`VideoScaler::Gpu`] makes.
    pub fn into_rgba(self) -> Result<Vec<u8>, Error> {
        match self.pixels {
            Pixels::Rgba(rgba) => Ok(rgba),
            _ => Err(Error::NotRgba),
        }
    }
}

/// A frame's pixels, either packed or retaining the decoder's plane layout.
pub enum Pixels {
    /// `width * height * 4` bytes, row-major. What every CPU consumer reads.
    Rgba(Vec<u8>),
    /// Planar YUV 4:2:0 at the clip's own size, the planes one after another:
    /// Y at `width` x `height`, then U and V at half that each way, rounded
    /// up. The layout `SDL_PIXELFORMAT_IYUV` takes in one upload, which is
    /// what it is for.
    I420(Vec<u8>),
    #[cfg(target_os = "vita")]
    YuvPlanes(YuvPlanes),
}

#[cfg(target_os = "vita")]
pub struct YuvPlanes {
    frame: std::ptr::NonNull<ffi::AVFrame>,
    bytes: usize,
}

// The retained AVFrame owns independent references to read-only pixel buffers.
// FFmpeg's buffer references can be released on any thread.
#[cfg(target_os = "vita")]
unsafe impl Send for YuvPlanes {}

#[cfg(target_os = "vita")]
impl YuvPlanes {
    unsafe fn retain(frame: *mut ffi::AVFrame, width: usize, height: usize) -> Option<Self> {
        if width == 0 || height == 0 || width % 2 != 0 || height % 2 != 0 {
            return None;
        }
        let bytes = unsafe {
            for (plane, (columns, rows)) in [
                (width, height),
                (width / 2, height / 2),
                (width / 2, height / 2),
            ]
            .into_iter()
            .enumerate()
            {
                let pitch = usize::try_from((*frame).linesize[plane]).ok()?;
                if pitch < columns {
                    return None;
                }
                let pixels = (*frame).data[plane];
                let buffer = ffi::av_frame_get_plane_buffer(frame, plane as c_int);
                if pixels.is_null() || buffer.is_null() {
                    return None;
                }
                let offset = (pixels as usize).checked_sub((*buffer).data as usize)?;
                let extent = pitch.checked_mul(rows - 1)?.checked_add(columns)?;
                if offset.checked_add(extent)? > (*buffer).size {
                    return None;
                }
            }
            (*frame)
                .buf
                .iter()
                .filter(|buffer| !buffer.is_null())
                .try_fold(0usize, |total, &buffer| total.checked_add((*buffer).size))?
        };
        let frame = std::ptr::NonNull::new(unsafe { ffi::av_frame_clone(frame) })?;
        Some(Self { frame, bytes })
    }

    pub(crate) fn upload(&self, texture: &mut sdl3::render::Texture<'_>) -> Result<(), String> {
        let query = texture.query();
        let frame = unsafe { self.frame.as_ref() };
        if query.width != frame.width as u32
            || query.height != frame.height as u32
            || query.format != sdl3::pixels::PixelFormat::IYUV
        {
            return Err("YUV plane layout does not match the movie texture".into());
        }
        let uploaded = unsafe {
            sdl3::sys::render::SDL_UpdateYUVTexture(
                texture.raw(),
                std::ptr::null(),
                frame.data[0],
                frame.linesize[0],
                frame.data[1],
                frame.linesize[1],
                frame.data[2],
                frame.linesize[2],
            )
        };
        uploaded
            .then_some(())
            .ok_or_else(|| sdl3::get_error().to_string())
    }
}

#[cfg(target_os = "vita")]
impl Drop for YuvPlanes {
    fn drop(&mut self) {
        unsafe { ffi::av_frame_free(&mut self.frame.as_ptr()) };
    }
}

/// Where decoding time went, summed over the frames since the last
/// [`VideoDecoder::take_timings`].
///
/// One field per stage a frame goes through in [`VideoDecoder::next_frame`],
/// in that order. Wall-clock time on the calling thread: a stage that fans out
/// to slice threads (the scale, and the filters that support it) counts how
/// long the caller waited for it, not the CPU time it spent across cores —
/// which is the number that decides whether a frame fits in its 41ms.
///
/// This is what `daysengine media --at-size` prints and what
/// [`crate::playback::profile`] logs per clip, so a device can say where its
/// frames go without a profiler attached.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Timings {
    /// How many frames were converted and handed back. Every stage but
    /// [`Self::decode`] is summed over these.
    pub frames: u32,
    /// Frames decoded and dropped without being converted, because a caller
    /// that had fallen behind asked for a later one. See
    /// [`VideoDecoder::frame_at`].
    pub skipped: u32,
    /// Output pixel allocations/reuses, excluding FFmpeg reference frames.
    pub pixel_allocations: u32,
    pub pixel_reuses: u32,
    /// Demuxing and decoding: `av_read_frame` through `avcodec_receive_frame`,
    /// for the skipped frames as well as the converted ones.
    pub decode: Duration,
    #[cfg(target_os = "vita")]
    pub demux: Duration,
    #[cfg(target_os = "vita")]
    pub codec: Duration,
    #[cfg(target_os = "vita")]
    pub direct_yuv_frames: u32,
    #[cfg(all(target_os = "vita", feature = "vita-vc1-probe"))]
    pub vc1_probe: [u64; 7],
    /// The `[Video] Filters` graph, before the scale.
    pub filter: Duration,
    /// `sws_scale_frame`: the colour conversion and the scale to the window.
    pub scale: Duration,
    /// The `[Video] FiltersAfterScale` graph.
    pub post: Duration,
    /// Preparing pixel storage for upload, by holding a reference or packing rows.
    pub copy: Duration,
    /// The grain pass.
    pub grain: Duration,
    /// The slowest single frame, all stages together.
    pub worst: Duration,
}

impl Timings {
    /// Every stage together.
    pub fn total(&self) -> Duration {
        self.decode + self.filter + self.scale + self.post + self.copy + self.grain
    }

    /// Adds `other`'s frames to these.
    pub fn merge(&mut self, other: &Timings) {
        self.frames += other.frames;
        self.skipped += other.skipped;
        self.pixel_allocations += other.pixel_allocations;
        self.pixel_reuses += other.pixel_reuses;
        self.decode += other.decode;
        #[cfg(target_os = "vita")]
        {
            self.demux += other.demux;
            self.codec += other.codec;
            self.direct_yuv_frames += other.direct_yuv_frames;
        }
        self.filter += other.filter;
        #[cfg(all(target_os = "vita", feature = "vita-vc1-probe"))]
        for (total, value) in self.vc1_probe.iter_mut().zip(other.vc1_probe) {
            *total += value;
        }
        self.scale += other.scale;
        self.post += other.post;
        self.copy += other.copy;
        self.grain += other.grain;
        self.worst = self.worst.max(other.worst);
    }
}

/// The average frame, one stage after another, in milliseconds.
///
/// The decode is averaged over every frame decoded, skipped ones included, and
/// the other stages over the frames that went through them — so the total is
/// what a frame that is shown costs, and a skipped one costs its decode.
impl std::fmt::Display for Timings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let n = self.frames.max(1);
        let ms = |d: Duration| d.as_secs_f64() * 1000.0 / f64::from(n);
        let decoded = (self.frames + self.skipped).max(1);
        let decode = self.decode.as_secs_f64() * 1000.0 / f64::from(decoded);
        let shown = ms(self.filter + self.scale + self.post + self.copy + self.grain) + decode;
        write!(
            f,
            "decode {decode:.2}ms, filter {:.2}ms, scale {:.2}ms, post {:.2}ms, copy {:.2}ms, \
             grain {:.2}ms = {shown:.2}ms a frame (worst {:.2}ms; pixels alloc={} reuse={})",
            ms(self.filter),
            ms(self.scale),
            ms(self.post),
            ms(self.copy),
            ms(self.grain),
            self.worst.as_secs_f64() * 1000.0,
            self.pixel_allocations,
            self.pixel_reuses,
        )?;
        if self.skipped > 0 {
            write!(f, ", {} more decoded and skipped", self.skipped)?;
        }
        Ok(())
    }
}

/// How a movie frame is scaled to the window.
///
/// These are libswscale's own filters, named as `ffmpeg -sws_flags` names them.
/// The scaling happens inside the colour conversion every frame already goes
/// through — see [`VideoDecoder::set_output_size`] — so which one is chosen
/// costs nothing but the filter's own width.
///
/// Which one a player gets is `DaysEngine.ini`'s `[Video] Scaler`; see
/// [`crate::install::engine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoScaler {
    /// Fastest, and visibly so on the way up.
    FastBilinear,
    /// What the original's Direct3D path gives (`FUN_0044a3d0` sets
    /// `D3DTEXF_LINEAR`), for a player who wants that rather than better.
    Bilinear,
    /// Sharper than bilinear, cheap enough for 4K.
    Bicubic,
    /// Sharper still, and rings a little.
    Lanczos,
    /// The default: a natural bicubic spline, sharp without lanczos' ringing.
    #[default]
    Spline,
    /// Softer than bicubic, with no ringing at all.
    Gaussian,
    /// No filtering. Blocky, and here because someone will want it.
    Neighbour,
    /// Averages the source area, which is the right answer going *down*.
    Area,
    /// No scaling here at all: the clip comes back at its own size as YUV, and
    /// the GPU converts and scales it as it draws — with its linear filter,
    /// which is what the original's Direct3D path did (`FUN_0044a3d0` sets
    /// `D3DTEXF_LINEAR`). The default on Vita.
    ///
    /// Measured on a Snapdragon 8 Gen 2 at 2237x1264, the scale to the window
    /// was 24-27ms of a 31-35ms frame, and the copy and upload of the result
    /// another 3. This puts a third of a megabyte in a texture instead, at any
    /// window size.
    ///
    /// The cost is everything that works on the scaled frame: the
    /// `[Video] FiltersAfterScale` chain and the grain need RGBA at the size
    /// it is seen, and there is none, so they are skipped. A CPU consumer that
    /// has to scale anyway — a headless render, a background through
    /// [`crate::media::ImageScaler`] — scales bilinear, which is the GPU's own
    /// filter done on the CPU; see [`VideoScaler::on_cpu`].
    Gpu,
}

impl VideoScaler {
    /// The `SWS_*` flag this is.
    pub fn flag(self) -> i64 {
        let flag = match self {
            VideoScaler::FastBilinear => ffi::SWS_FAST_BILINEAR,
            VideoScaler::Bilinear => ffi::SWS_BILINEAR,
            VideoScaler::Bicubic => ffi::SWS_BICUBIC,
            VideoScaler::Lanczos => ffi::SWS_LANCZOS,
            VideoScaler::Spline => ffi::SWS_SPLINE,
            VideoScaler::Gaussian => ffi::SWS_GAUSS,
            VideoScaler::Neighbour => ffi::SWS_POINT,
            VideoScaler::Area => ffi::SWS_AREA,
            VideoScaler::Gpu => ffi::SWS_BILINEAR,
        };
        i64::from(flag)
    }

    /// Parses a name as `ffmpeg -sws_flags` spells it, give or take the
    /// separators and the spelling of "neighbour".
    pub fn from_name(name: &str) -> Option<VideoScaler> {
        Some(
            match name.trim().to_ascii_lowercase().replace(['_', '-'], "") {
                n if n == "fastbilinear" => VideoScaler::FastBilinear,
                n if n == "bilinear" || n == "linear" => VideoScaler::Bilinear,
                n if n == "bicubic" || n == "cubic" => VideoScaler::Bicubic,
                n if n == "lanczos" => VideoScaler::Lanczos,
                n if n == "spline" => VideoScaler::Spline,
                n if n == "gauss" || n == "gaussian" => VideoScaler::Gaussian,
                n if n == "neighbour" || n == "neighbor" || n == "point" || n == "nearest" => {
                    VideoScaler::Neighbour
                }
                n if n == "area" => VideoScaler::Area,
                n if n == "gpu" => VideoScaler::Gpu,
                _ => return None,
            },
        )
    }

    /// The name a settings file spells this with.
    pub fn name(self) -> &'static str {
        match self {
            VideoScaler::FastBilinear => "fast_bilinear",
            VideoScaler::Bilinear => "bilinear",
            VideoScaler::Bicubic => "bicubic",
            VideoScaler::Lanczos => "lanczos",
            VideoScaler::Spline => "spline",
            VideoScaler::Gaussian => "gaussian",
            VideoScaler::Neighbour => "neighbour",
            VideoScaler::Area => "area",
            VideoScaler::Gpu => "gpu",
        }
    }

    /// The scaler for something with no GPU to hand the scale to — a headless
    /// render. [`VideoScaler::Gpu`] becomes bilinear, the GPU's own filter;
    /// everything else is already a CPU scaler.
    pub fn on_cpu(self) -> VideoScaler {
        match self {
            VideoScaler::Gpu => VideoScaler::Bilinear,
            other => other,
        }
    }

    /// Every name this accepts, for the message that lists them.
    pub const NAMES: &'static str =
        "fast_bilinear, bilinear, bicubic, lanczos, spline, gaussian, neighbour, area, gpu";
}

/// A lazily-decoding video stream over an in-memory clip.
pub struct VideoDecoder {
    // Field order matters: `_io` must outlive `format`, and Rust drops in
    // declaration order, so `format` is declared first.
    format: *mut ffi::AVFormatContext,
    codec: *mut ffi::AVCodecContext,
    packet: *mut ffi::AVPacket,
    frame: *mut ffi::AVFrame,
    /// The last frame [`VideoDecoder::frame_at`] decoded and passed over, held
    /// in case the clip ends before the one it was asked for. Allocated the
    /// first time a frame is skipped.
    skipped: *mut ffi::AVFrame,
    scaler: *mut ffi::SwsContext,
    /// Lazily allocated conversion output (RGBA or YUV). Null until a frame
    /// needs conversion; reused for subsequent frames of the same shape.
    scaled: *mut ffi::AVFrame,
    /// Which filter [`VideoDecoder::scaler`] was built with.
    filter: VideoScaler,
    /// The `[Video] Filters` chain, and the graph built from it.
    ///
    /// The graph is built from the first frame rather than from the codec
    /// context, because the format a decoder declares before it has decoded
    /// anything is a guess and the graph has to be configured with the real
    /// one. A chain that will not build is reported once and left empty, which
    /// is the unfiltered path.
    filters: String,
    graph: Option<filter::Graph>,
    graph_failed: bool,
    /// The `[Video] FiltersAfterScale` chain, and its graph.
    ///
    /// The same machinery on the other side of the scale, in RGBA at the
    /// window's size. Rebuilt when that size changes, because a graph is
    /// configured for one size and the window is resizable.
    post_filters: String,
    post_graph: Option<filter::Graph>,
    post_failed: bool,
    /// The dither laid over the finished RGBA frame. See [`grain`].
    grain: grain::Grain,
    /// Whether the log has said that [`VideoScaler::Gpu`] leaves the
    /// post-scale chain and the grain out, so it says so once.
    gpu_noted: bool,
    /// Where the frames since the last [`VideoDecoder::take_timings`] went.
    timings: Timings,
    /// One returned output, separate from codec reference frames.
    pixel_pool: super::pixel_pool::PixelPool,
    _io: Box<MemoryIo>,
    stream_index: c_int,
    time_base: f64,
    frame_rate: f64,
    timestamp_origin: Option<i64>,
    /// ASF loads its complete simple index on the first seek. A partial index
    /// from probing cannot prove that a future keyframe does not exist.
    seek_index_ready: bool,
    last_clock_key: Option<u64>,
    index: u64,
    width: u32,
    height: u32,
    /// The size frames are handed back at, which is the size the window wants
    /// them. Starts at the clip's own.
    output: (u32, u32),
    /// Set once the demuxer is exhausted, so we drain the decoder exactly once.
    draining: bool,
    finished: bool,
}

// All pointers are owned solely by this struct.
unsafe impl Send for VideoDecoder {}

impl VideoDecoder {
    /// Opens a clip from its raw bytes (as read out of a `.GPK`).
    pub fn open(data: Vec<u8>) -> Result<VideoDecoder, Error> {
        Self::open_io(MemoryIo::new(data)?, None)
    }

    pub fn open_reader(
        reader: impl std::io::Read + std::io::Seek + Send + 'static,
    ) -> Result<VideoDecoder, Error> {
        Self::open_io(MemoryIo::streaming(Box::new(reader))?, None)
    }

    pub fn open_prepared_stream(reader: super::read_ahead::ReadAhead) -> Result<Self, Error> {
        Self::open_io(MemoryIo::prepared_stream(reader)?, None)
    }

    fn open_io(io: Box<MemoryIo>, demuxer: Option<&CStr>) -> Result<VideoDecoder, Error> {
        let open_started = Instant::now();
        #[cfg(target_os = "vita")]
        unsafe {
            unsafe extern "C" {
                fn daysengine_memory_stats(out: *mut u32);
            }
            let mut memory = [0u32; 5];
            daysengine_memory_stats(memory.as_mut_ptr());
            log::info!("memory at movie open: heap_used={} heap_free={} free_blocks={} system_MAIN_free={} system_CDRAM_free={} (pool-external)",
                memory[0], memory[1], memory[2], memory[3], memory[4]);
        }

        // SAFETY: every pointer below is checked, and the whole constructor
        // unwinds through `Drop` on the partially built decoder only after the
        // struct is assembled, so early returns free what they allocated.
        unsafe {
            #[cfg(target_os = "vita")]
            let demuxer = demuxer.or(Some(c"asf"));
            let input_format = match demuxer {
                Some(name) => {
                    let format = ffi::av_find_input_format(name.as_ptr());
                    if format.is_null() {
                        return Err(Error::NoStream("requested input demuxer"));
                    }
                    format
                }
                None => std::ptr::null(),
            };
            let format = ffi::avformat_alloc_context();
            if format.is_null() {
                return Err(Error::Alloc("AVFormatContext"));
            }
            (*format).pb = io.context();
            // Tell the demuxer not to go looking for a file on disk.
            (*format).flags |= ffi::AVFMT_FLAG_CUSTOM_IO as c_int;
            // These are caller options and must be set before opening the
            // demuxer. A few ASF clips otherwise make stream probing scan the
            // whole in-memory file on Vita.
            #[cfg(target_os = "vita")]
            {
                // ASF/WMV stores the codec configuration in its header.  A
                // large probe budget makes malformed clips scan megabytes of
                // packet data on Vita before returning, stalling a scene cut
                // long enough to look like a black screen.  Keep enough room
                // for the header and a few packets, but bound the fallback
                // scan tightly.
                (*format).probesize = 256 * 1024;
                (*format).max_analyze_duration = 500 * ffi::AV_TIME_BASE as i64 / 1000;
                (*format).max_probe_packets = 32;
                (*format).fps_probe_size = 8;
            }

            let mut format_ptr = format;
            let code = ffi::avformat_open_input(
                &mut format_ptr,
                std::ptr::null(),
                input_format,
                std::ptr::null_mut(),
            );
            if code < 0 {
                // avformat_open_input frees the context itself on failure.
                return Err(Error::Ffmpeg {
                    what: "avformat_open_input",
                    code,
                });
            }
            let format = format_ptr;
            log::debug!(
                "video open: container {:.1}ms",
                open_started.elapsed().as_secs_f64() * 1000.0
            );

            let mut guard = Closing::new(format);
            let probe_started = Instant::now();
            // ASF provides WMV3's dimensions and sequence header directly.
            // Avoid decoding packets just to rediscover that information:
            // some clips make find_stream_info spend tens of seconds there.
            // Other formats and incomplete headers retain the full probe.
            let header_complete = if cfg!(target_os = "vita") {
                let index = ffi::av_find_best_stream(
                    format,
                    ffi::AVMEDIA_TYPE_VIDEO,
                    -1,
                    -1,
                    std::ptr::null_mut(),
                    0,
                );
                if index >= 0 {
                    let stream = *(*format).streams.offset(index as isize);
                    let params = (*stream).codecpar;
                    (*params).codec_id == ffi::AV_CODEC_ID_WMV3
                        && (*params).width > 0
                        && (*params).height > 0
                        && (*params).extradata_size > 0
                        && !(*params).extradata.is_null()
                } else {
                    false
                }
            } else {
                false
            };
            if !header_complete {
                Error::check(
                    "avformat_find_stream_info",
                    ffi::avformat_find_stream_info(format, std::ptr::null_mut()),
                )?;
            }
            log::debug!(
                "video open: stream info {:.1}ms",
                probe_started.elapsed().as_secs_f64() * 1000.0
            );

            let stream_index = ffi::av_find_best_stream(
                format,
                ffi::AVMEDIA_TYPE_VIDEO,
                -1,
                -1,
                std::ptr::null_mut(),
                0,
            );
            if stream_index < 0 {
                return Err(Error::NoStream("video"));
            }

            let stream = *(*format).streams.offset(stream_index as isize);
            let params = (*stream).codecpar;
            let time_base = (*stream).time_base;
            let time_base = f64::from(time_base.num) / f64::from(time_base.den);

            // Used only to timestamp frames the container did not timestamp.
            let rate = |r: ffi::AVRational| {
                (r.num > 0 && r.den > 0).then(|| f64::from(r.num) / f64::from(r.den))
            };
            let frame_rate = rate((*stream).avg_frame_rate)
                .or_else(|| rate((*stream).r_frame_rate))
                .unwrap_or(24.0);

            let decoder = ffi::avcodec_find_decoder((*params).codec_id);
            if decoder.is_null() {
                return Err(Error::NoDecoder(format!("{:?}", (*params).codec_id)));
            }
            let codec = ffi::avcodec_alloc_context3(decoder);
            if codec.is_null() {
                return Err(Error::Alloc("AVCodecContext"));
            }
            guard.codec = codec;

            Error::check(
                "avcodec_parameters_to_context",
                ffi::avcodec_parameters_to_context(codec, params),
            )?;
            #[cfg(target_os = "vita")]
            if (*params).codec_id == ffi::AV_CODEC_ID_WMV3 {
                // Vita's Cortex-A9 is close to the WMV3 software decoder's
                // per-frame budget. Let FFmpeg use its documented fast,
                // non-spec-compliant shortcuts for this fixed retail codec.
                (*codec).flags2 |= ffi::AV_CODEC_FLAG2_FAST as c_int;
            }
            let codec_started = Instant::now();
            Error::check(
                "avcodec_open2",
                ffi::avcodec_open2(codec, decoder, std::ptr::null_mut()),
            )?;
            log::debug!(
                "video open: codec {:.1}ms threads={}",
                codec_started.elapsed().as_secs_f64() * 1000.0,
                (*codec).thread_count
            );

            let width = (*codec).width.max(0) as u32;
            let height = (*codec).height.max(0) as u32;

            let packet = ffi::av_packet_alloc();
            let frame = ffi::av_frame_alloc();
            guard.packet = packet;
            guard.frame = frame;
            if packet.is_null() || frame.is_null() {
                return Err(Error::Alloc("AVPacket/AVFrame"));
            }

            let scaler = new_scaler(VideoScaler::default(), ScaleBackend::Legacy)?;
            // Most Vita clips are uploaded as native YUV. Do not allocate an
            // RGBA frame at open only to replace it on the first GPU frame.
            let scaled = std::ptr::null_mut();

            guard.disarm();
            Ok(VideoDecoder {
                format,
                codec,
                packet,
                frame,
                skipped: std::ptr::null_mut(),
                scaler,
                scaled,
                _io: io,
                stream_index,
                time_base,
                frame_rate,
                timestamp_origin: None,
                seek_index_ready: false,
                last_clock_key: None,
                index: 0,
                width,
                height,
                output: (width, height),
                filter: VideoScaler::default(),
                filters: String::new(),
                graph: None,
                graph_failed: false,
                post_filters: String::new(),
                post_graph: None,
                post_failed: false,
                grain: grain::Grain::new(0),
                gpu_noted: false,
                timings: Timings::default(),
                pixel_pool: super::pixel_pool::PixelPool::default(),
                draining: false,
                finished: false,
            })
        }
    }

    /// Return a replaced picture only after its consumers have finished.
    /// Keeping a single spare bounds the pool to two live outputs in Stage.
    pub fn recycle_frame(&mut self, frame: VideoFrame) {
        let bytes = match frame.pixels {
            Pixels::I420(bytes) | Pixels::Rgba(bytes) => bytes,
            #[cfg(target_os = "vita")]
            Pixels::YuvPlanes(_) => return,
        };
        let (format, (w, h)) = self.target();
        let (w, h) = (w as usize, h as usize);
        let limit = if format == ffi::AV_PIX_FMT_YUV420P {
            w.saturating_mul(h)
                .saturating_add(2 * w.div_ceil(2) * h.div_ceil(2))
        } else {
            w.saturating_mul(h).saturating_mul(4)
        };
        self.pixel_pool.recycle(bytes, limit);
    }

    fn pixel_buffer(&mut self, size: usize, times: &mut Timings) -> Vec<u8> {
        let (bytes, reused) = self.pixel_pool.take(size);
        if reused {
            times.pixel_reuses += 1;
        } else {
            times.pixel_allocations += 1;
        }
        bytes
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Frames per second as the container declares it. Every retail movie is 24.
    pub fn frame_rate(&self) -> f64 {
        self.frame_rate
    }

    /// Seeks back to the first frame, for a clip that is played on a loop.
    ///
    /// The frame indices [`VideoFrame::index`] hands back start again from
    /// zero, so a caller that counts frames across a loop keeps its own base —
    /// which is what the original does too, adding the clip's whole length to
    /// every timestamp after a wrap.
    pub fn rewind(&mut self) -> Result<(), Error> {
        // SAFETY: format and codec are live for the lifetime of self.
        let code = unsafe {
            ffi::av_seek_frame(
                self.format,
                self.stream_index,
                0,
                ffi::AVSEEK_FLAG_BACKWARD as c_int,
            )
        };
        Error::check("av_seek_frame", code)?;
        // The decoder is holding frames from before the seek, and draining may
        // already have been signalled; both are undone here, or the first
        // frame after a rewind is the last frame before it.
        // SAFETY: codec is live.
        unsafe { ffi::avcodec_flush_buffers(self.codec) };
        self.draining = false;
        self.finished = false;
        self.index = 0;
        self.last_clock_key = None;
        Ok(())
    }

    /// Seeks to a nearby keyframe, then decodes forward to the requested frame.
    ///
    /// A wall-clock stall or a 12x/24x playback rate can make the requested
    /// frame hundreds of frames ahead. Feeding all of those WMV packets is
    /// both wasted work and a common source of decoder pressure on the Vita.
    /// ASF seeks land on a preceding keyframe. Decode forward with the same
    /// per-pass budget as normal playback and retain each picture's real index.
    /// The worker continues that recovery across requests, without repeatedly
    /// seeking back to the keyframe while the script clock moves ahead.
    pub fn seek_frame(&mut self, index: u64) -> Result<Option<VideoFrame>, Error> {
        // A resume can seek before the first picture was ever decoded. Establish
        // the clip's timestamp origin before jumping, rather than treating the
        // seek's first keyframe as the beginning of the movie.
        if self.timestamp_origin.is_none() {
            if let Some(first) = self.frame_at(0)? {
                self.recycle_frame(first);
            }
        }
        let timestamp = self.frame_timestamp(index);
        // Some OPs have ten seconds between I-frames. Seeking to a target only
        // five seconds ahead can jump behind the decoder and re-decode an
        // entire GOP. Use the demuxer's known index to reject such a rewind.
        let would_rewind = self
            .indexed_keyframe(timestamp)
            .is_some_and(|key| key <= self.index);
        if index >= self.index && would_rewind {
            return self.frame_at(index);
        }
        self.seek_backward(timestamp)?;
        self.frame_at(index)
    }

    /// Starts a newly reconstructed clip at a script-clock position. Unlike
    /// [`Self::seek_frame`], this deliberately seeks even when the target is
    /// ahead of the decoder's first keyframe. Scene-level fast-forward creates
    /// a fresh decoder and must not replay that clip from frame zero first.
    pub(crate) fn seek_frame_from_start(
        &mut self,
        index: u64,
    ) -> Result<Option<VideoFrame>, Error> {
        if self.timestamp_origin.is_none() {
            if let Some(first) = self.frame_at(0)? {
                self.recycle_frame(first);
            }
        }
        if index == 0 {
            return self.frame_at(0);
        }
        self.seek_backward(self.frame_timestamp(index))?;
        self.frame_at(index)
    }

    fn frame_timestamp(&self, index: u64) -> i64 {
        let seconds = index as f64 / self.frame_rate.max(1.0);
        ((seconds / self.time_base.max(f64::MIN_POSITIVE)).clamp(i64::MIN as f64, i64::MAX as f64)
            as i64)
            .saturating_add(self.timestamp_origin.unwrap_or(0))
    }

    fn indexed_keyframe(&self, timestamp: i64) -> Option<u64> {
        if !self.seek_index_ready {
            return None;
        }
        let stream = unsafe { *(*self.format).streams.add(self.stream_index as usize) };
        let entry = unsafe {
            ffi::avformat_index_get_entry_from_timestamp(
                stream,
                timestamp,
                ffi::AVSEEK_FLAG_BACKWARD as c_int,
            )
            .as_ref()?
        };
        Some(timestamp_frame_index(
            entry.timestamp,
            self.timestamp_origin.unwrap_or(0),
            self.time_base,
            self.frame_rate,
        ))
    }

    fn seek_backward(&mut self, timestamp: i64) -> Result<(), Error> {
        // SAFETY: format and codec are live for the lifetime of self.
        let code = unsafe {
            ffi::av_seek_frame(
                self.format,
                self.stream_index,
                timestamp,
                ffi::AVSEEK_FLAG_BACKWARD as c_int,
            )
        };
        Error::check("av_seek_frame", code)?;
        self.seek_index_ready = true;
        // SAFETY: codec and skipped frame are owned by self.
        unsafe {
            ffi::avcodec_flush_buffers(self.codec);
            if !self.skipped.is_null() {
                ffi::av_frame_unref(self.skipped);
            }
            ffi::av_frame_unref(self.frame);
        }
        self.draining = false;
        self.finished = false;
        Ok(())
    }

    /// Skip obsolete reference chains when real-time fast-forward cannot
    /// decode them before their deadlines. The returned keyframe may be in the
    /// future: the worker must retain it until the script clock reaches it.
    pub fn seek_forward_frame(&mut self, index: u64) -> Result<Option<VideoFrame>, Error> {
        if self.timestamp_origin.is_none() {
            if let Some(first) = self.frame_at(0)? {
                self.recycle_frame(first);
            }
        }
        let seconds = index as f64 / self.frame_rate.max(1.0);
        let timestamp = ((seconds / self.time_base.max(f64::MIN_POSITIVE))
            .clamp(i64::MIN as f64, i64::MAX as f64) as i64)
            .saturating_add(self.timestamp_origin.unwrap_or(0));
        // No BACKWARD flag: ASF chooses the following indexed keyframe rather
        // than making us decode up to ten seconds of expired P-frame history.
        let code = unsafe { ffi::av_seek_frame(self.format, self.stream_index, timestamp, 0) };
        Error::check("av_seek_frame (forward keyframe)", code)?;
        self.seek_index_ready = true;
        unsafe {
            ffi::avcodec_flush_buffers(self.codec);
            if !self.skipped.is_null() {
                ffi::av_frame_unref(self.skipped);
            }
            ffi::av_frame_unref(self.frame);
        }
        self.draining = false;
        self.finished = false;
        // Convert one keyframe. Do not chase a moving target after this seek.
        self.frame_at(0)
    }

    /// Where the frames decoded since the last call went, and a fresh start.
    pub fn take_timings(&mut self) -> Timings {
        #[cfg(all(target_os = "vita", feature = "vita-vc1-probe"))]
        unsafe {
            daysengine_vc1_probe_take_v2(self.codec, &mut self.timings.vc1_probe);
        }
        std::mem::take(&mut self.timings)
    }

    /// Decodes the next frame, or `None` at the end of the clip.
    pub fn next_frame(&mut self) -> Result<Option<VideoFrame>, Error> {
        self.frame_at(self.index)
    }

    /// Decodes forward to the frame at `index` and converts that one only, or
    /// the clip's last frame if it ends first. `None` once nothing is left.
    ///
    /// This is what a caller that has fallen behind wants. Converting a frame
    /// — the filter chain, the scale to the window, the copy — is nearly all
    /// of what one costs, and decoding one is a small part of it, so the
    /// frames passed over on the way are decoded, because the next one
    /// depends on them, and dropped without the rest. Measured on a
    /// Snapdragon 8 Gen 2 before this existed: a pass that had fallen ten
    /// frames behind converted all ten to show one, held the render thread
    /// for half a second, and fell further behind for it, so a clip whose
    /// frames each cost a little over their 41ms played at 5 fps.
    ///
    /// An `index` already behind the decoder is the next frame.
    /// On Vita, returns the latest available frame once the 33ms catch-up
    /// budget expires, even when its actual index is below the requested one.
    /// Seek recovery uses the same budget and always reports the real PTS index.
    pub fn frame_at(&mut self, index: u64) -> Result<Option<VideoFrame>, Error> {
        self.frame_at_inner(
            index,
            cfg!(target_os = "vita").then_some(Duration::from_millis(33)),
        )
    }

    pub(crate) fn frame_at_for_clock(
        &mut self,
        target: u64,
        earliest_recovery_key: u64,
    ) -> Result<Option<VideoFrame>, Error> {
        #[cfg(target_os = "vita")]
        if self.index == 0 && !self.seek_index_ready && self._io.is_buffered() {
            let primed = unsafe {
                ffi::av_seek_frame(
                    self.format,
                    self.stream_index,
                    1,
                    ffi::AVSEEK_FLAG_BACKWARD as c_int,
                )
            } >= 0;
            self.rewind()?;
            self.seek_index_ready = primed;
        }
        if earliest_recovery_key > self.index && self.timestamp_origin.is_some() {
            let timestamp = self.frame_timestamp(target);
            if let Some(key) = self.indexed_keyframe(timestamp).filter(|&key| {
                (earliest_recovery_key..=target).contains(&key)
                    && self.last_clock_key.is_none_or(|last| key > last)
            }) {
                log::debug!(
                    "movie clock recovery: wanted={target} next={} key={key}",
                    self.index
                );
                self.seek_backward(timestamp)?;
                self.last_clock_key = Some(key);
            }
        }
        self.frame_at_inner(target.max(self.index), Some(Duration::from_millis(33)))
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.finished
    }

    pub fn next_frame_index(&self) -> u64 {
        self.index
    }

    fn frame_at_inner(
        &mut self,
        index: u64,
        catch_up_budget: Option<Duration>,
    ) -> Result<Option<VideoFrame>, Error> {
        let started = Instant::now();
        let mut holding = false;
        let mut skipped: u32 = 0;
        loop {
            let received = self.receive()?;
            let frame_index = received.then(|| self.decoded_frame_index());
            if !received {
                // The clip ended on the way. The last frame passed over is its
                // last picture, and is the one to show.
                if !holding {
                    return Ok(None);
                }
                // SAFETY: `skipped` holds a decoded frame and `frame` is empty
                // after a receive that produced nothing.
                unsafe { ffi::av_frame_move_ref(self.frame, self.skipped) };
                self.index -= 1;
                skipped -= 1;
            } else if frame_index.expect("received frame has an index") < index {
                if catch_up_budget.is_none_or(|budget| started.elapsed() < budget) {
                    // SAFETY: both frames are allocated, and `skipped` is
                    // emptied before it takes `frame`'s reference.
                    unsafe {
                        if self.skipped.is_null() {
                            self.skipped = ffi::av_frame_alloc();
                            if self.skipped.is_null() {
                                return Err(Error::Alloc("AVFrame"));
                            }
                        }
                        ffi::av_frame_unref(self.skipped);
                        ffi::av_frame_move_ref(self.skipped, self.frame);
                    }
                    self.index = frame_index
                        .expect("received frame has an index")
                        .saturating_add(1);
                    holding = true;
                    skipped += 1;
                    continue;
                }
                // receive() succeeded: frame contains the newest picture.
                // Drop the older fallback without rolling back self.index.
                // Rolling back would label the next decoded picture with an
                // already-consumed index and accumulate A/V drift each pass.
                if holding {
                    unsafe { ffi::av_frame_unref(self.skipped) };
                }
            } else if holding {
                // SAFETY: `skipped` is allocated; this drops what it held.
                unsafe { ffi::av_frame_unref(self.skipped) };
            }
            self.timings.skipped += skipped;
            let frame_index = self.decoded_frame_index();
            return Ok(Some(self.convert_frame(started.elapsed(), frame_index)?));
        }
    }

    /// Gets a decoded picture's timeline index from its PTS. Seeking in ASF
    /// lands on a keyframe before the requested time, so the request counter
    /// cannot stand in for the picture's actual position.
    fn decoded_frame_index(&mut self) -> u64 {
        // SAFETY: `frame` contains the picture just returned by `receive`.
        let timestamp = unsafe {
            let best = (*self.frame).best_effort_timestamp;
            if best == ffi::AV_NOPTS_VALUE {
                (*self.frame).pts
            } else {
                best
            }
        };
        if timestamp == ffi::AV_NOPTS_VALUE || self.time_base <= 0.0 {
            return self.index;
        }
        let origin = *self.timestamp_origin.get_or_insert(timestamp);
        timestamp_frame_index(timestamp, origin, self.time_base, self.frame_rate)
    }

    /// Receives the next decoded frame into `self.frame`, feeding the decoder
    /// as it asks. `false` at the end of the clip.
    fn receive(&mut self) -> Result<bool, Error> {
        if self.finished {
            return Ok(false);
        }
        loop {
            // SAFETY: all pointers are live for the lifetime of self.
            #[cfg(target_os = "vita")]
            let started = Instant::now();
            let code = unsafe { ffi::avcodec_receive_frame(self.codec, self.frame) };
            #[cfg(target_os = "vita")]
            {
                self.timings.codec += started.elapsed();
            }
            if code == 0 {
                return Ok(true);
            }
            if code == ffi::AVERROR_EOF {
                self.finished = true;
                return Ok(false);
            }
            if code != ffi::AVERROR(ffi::EAGAIN) {
                return Err(Error::Ffmpeg {
                    what: "avcodec_receive_frame",
                    code,
                });
            }

            // Decoder wants more input.
            if self.draining {
                self.finished = true;
                return Ok(false);
            }
            self.feed()?;
        }
    }

    /// Pushes one packet from the demuxer into the decoder, or signals EOF.
    fn feed(&mut self) -> Result<(), Error> {
        loop {
            // SAFETY: format and packet are live.
            #[cfg(target_os = "vita")]
            let started = Instant::now();
            let code = unsafe { ffi::av_read_frame(self.format, self.packet) };
            #[cfg(target_os = "vita")]
            {
                self.timings.demux += started.elapsed();
            }
            if code == ffi::AVERROR_EOF {
                self.draining = true;
                // A null packet flushes the decoder's internal queue.
                // SAFETY: passing null is the documented flush protocol.
                #[cfg(target_os = "vita")]
                let started = Instant::now();
                unsafe { ffi::avcodec_send_packet(self.codec, std::ptr::null()) };
                #[cfg(target_os = "vita")]
                {
                    self.timings.codec += started.elapsed();
                }
                return Ok(());
            }
            Error::check("av_read_frame", code)?;

            // SAFETY: packet is live and owned by us.
            let is_ours = unsafe { (*self.packet).stream_index } == self.stream_index;
            if !is_ours {
                unsafe { ffi::av_packet_unref(self.packet) };
                continue;
            }
            #[cfg(target_os = "vita")]
            let started = Instant::now();
            let send = unsafe { ffi::avcodec_send_packet(self.codec, self.packet) };
            #[cfg(target_os = "vita")]
            {
                self.timings.codec += started.elapsed();
            }
            unsafe { ffi::av_packet_unref(self.packet) };
            Error::check("avcodec_send_packet", send)?;
            return Ok(());
        }
    }

    /// The size frames currently come back at.
    pub fn output_size(&self) -> (u32, u32) {
        self.output
    }

    /// Asks for frames at `width` x `height` instead of the clip's own size.
    ///
    /// This is how a movie gets onto a window that is not 800x452: the scale is
    /// folded into the colour conversion every frame already goes through, in
    /// libswscale's hand-written SIMD, rather than done again afterwards. A
    /// full-screen frame on a 4K panel is the case that makes the difference —
    /// scaling it is otherwise the most expensive thing in a frame, and one a
    /// 24 fps clock has no room for.
    ///
    /// A zero in either dimension, or the size it is already at, is ignored.
    /// Under [`VideoScaler::Gpu`] the size is kept for later and frames still
    /// come back at the clip's own.
    pub fn set_output_size(&mut self, width: u32, height: u32) -> Result<(), Error> {
        if (width, height) == self.output || width == 0 || height == 0 {
            return Ok(());
        }
        self.output = (width, height);
        // The post-scale graph was configured for the old size. The scaler's
        // own frame is resized by the next conversion, see `target`.
        self.post_graph = None;
        Ok(())
    }

    /// The format and size the scaler writes: RGBA at the window's size, or
    /// under [`VideoScaler::Gpu`] the clip's own YUV at its own.
    fn target(&self) -> (ffi::AVPixelFormat, (u32, u32)) {
        if self.filter == VideoScaler::Gpu {
            (ffi::AV_PIX_FMT_YUV420P, (self.width, self.height))
        } else {
            (ffi::AV_PIX_FMT_RGBA, self.output)
        }
    }

    /// Chooses the filter frames are scaled with, from `DaysEngine.ini`.
    ///
    /// Rebuilding the context is the whole of it: libswscale takes the sizes
    /// from the frames it is handed, so this carries no size with it.
    pub fn set_scaler(&mut self, filter: VideoScaler) -> Result<(), Error> {
        if self.filter == filter {
            return Ok(());
        }
        // SAFETY: the new context is built before the old one is freed, so a
        // failure leaves the decoder with the filter it already had.
        let scaler = unsafe { new_scaler(filter, ScaleBackend::Legacy)? };
        unsafe { ffi::sws_freeContext(self.scaler) };
        self.scaler = scaler;
        self.filter = filter;
        Ok(())
    }

    /// Sets the libavfilter chain frames are put through before they are
    /// scaled, from `DaysEngine.ini`'s `[Video] Filters`.
    ///
    /// An empty chain is no graph at all. A chain that will not build is a
    /// warning and then no graph either — a movie that plays with the artifacts
    /// the encoder left in it is a movie, and a typo in a settings file is not
    /// a reason to stop the game. See [`filter`].
    pub fn set_filters(&mut self, chain: &str) {
        let chain = chain.trim();
        if chain == self.filters {
            return;
        }
        chain.clone_into(&mut self.filters);
        self.graph = None;
        self.graph_failed = false;
    }

    /// Sets the chain frames are put through *after* they are scaled, from
    /// `DaysEngine.ini`'s `[Video] FiltersAfterScale`.
    ///
    /// The two stages are for two different kinds of work. What repairs the
    /// encode — a debander, a deblocker — belongs before the scale, where the
    /// artifacts are still the size the encoder made them. What is added to the
    /// picture belongs after it: grain laid down before a 2.4x upscale is not
    /// grain by the time it is seen, it is 2.4x blobs, and the whole point of a
    /// dither is that it sits on the grid the eye is looking at.
    pub fn set_post_filters(&mut self, chain: &str) {
        let chain = chain.trim();
        if chain == self.post_filters {
            return;
        }
        chain.clone_into(&mut self.post_filters);
        self.post_graph = None;
        self.post_failed = false;
    }

    /// Sets the amplitude of the grain laid over the finished frame, in levels
    /// of 255, from `DaysEngine.ini`'s `[Video] Grain`. Zero is none.
    pub fn set_grain(&mut self, amount: u8) {
        self.grain = grain::Grain::new(amount);
    }

    /// The chains in force, before and after the scale, for a caller that wants
    /// to report them.
    pub fn filters(&self) -> (&str, &str) {
        (&self.filters, &self.post_filters)
    }

    /// Puts the current frame through the filter graph, building it on the
    /// first frame, and returns the frame the scaler should read.
    ///
    /// Every way this can go wrong ends at the unfiltered frame: the chain is
    /// an enhancement, and none of what it does is worth losing a movie over.
    ///
    /// # Safety
    ///
    /// `self.frame` holds a decoded frame.
    unsafe fn filtered(&mut self) -> *mut ffi::AVFrame {
        if self.filters.is_empty() || self.graph_failed {
            return self.frame;
        }
        if self.graph.is_none() {
            // SAFETY: the caller's precondition.
            let (size, format, aspect) = unsafe {
                (
                    (
                        (*self.frame).width.max(0) as u32,
                        (*self.frame).height.max(0) as u32,
                    ),
                    (*self.frame).format,
                    (*self.frame).sample_aspect_ratio,
                )
            };
            // SAFETY: the stream is live for the lifetime of self.
            let time_base = unsafe { (*self.codec).pkt_timebase };
            match filter::Graph::new(&self.filters, size, format, time_base, aspect) {
                Ok(graph) => {
                    log::info!("[Video] Filters = {}", graph.spec());
                    self.graph = Some(graph);
                }
                Err(err) => {
                    log::warn!(
                        "[Video] Filters {:?}: {err}; frames go unfiltered",
                        self.filters
                    );
                    self.graph_failed = true;
                    return self.frame;
                }
            }
        }
        let Some(graph) = &mut self.graph else {
            return self.frame;
        };
        // SAFETY: `self.frame` is the decoded frame the graph was built from.
        match unsafe { graph.filter(self.frame) } {
            Ok(Some(filtered)) => filtered,
            Ok(None) => self.frame,
            Err(err) => {
                log::warn!(
                    "[Video] Filters {:?}: {err}; frames go unfiltered",
                    self.filters
                );
                self.graph_failed = true;
                self.graph = None;
                self.frame
            }
        }
    }

    /// Puts the scaled RGBA frame through the post-scale graph, building it on
    /// the first frame at the size the window currently wants.
    ///
    /// Ends at the unscaled-through frame every way it can go wrong, for the
    /// same reason [`VideoDecoder::filtered`] does.
    ///
    /// # Safety
    ///
    /// `self.scaled` holds the scaler's output.
    unsafe fn post_filtered(&mut self) -> *mut ffi::AVFrame {
        if self.post_filters.is_empty() || self.post_failed {
            return self.scaled;
        }
        if self.post_graph.is_none() {
            // One frame per frame and no timestamps involved, so the time base
            // is the clip's frame rate and nothing reads the aspect.
            let square = ffi::AVRational { num: 1, den: 1 };
            let rate = ffi::AVRational {
                num: 1,
                den: self.frame_rate.round().max(1.0) as i32,
            };
            match filter::Graph::new(
                &self.post_filters,
                self.output,
                ffi::AV_PIX_FMT_RGBA as i32,
                rate,
                square,
            ) {
                Ok(graph) => {
                    log::info!(
                        "[Video] FiltersAfterScale = {} at {}x{}",
                        graph.spec(),
                        self.output.0,
                        self.output.1
                    );
                    self.post_graph = Some(graph);
                }
                Err(err) => {
                    log::warn!(
                        "[Video] FiltersAfterScale {:?}: {err}; frames go unfiltered",
                        self.post_filters
                    );
                    self.post_failed = true;
                    return self.scaled;
                }
            }
        }
        let scaled = self.scaled;
        let Some(graph) = &mut self.post_graph else {
            return scaled;
        };
        // SAFETY: `scaled` is the scaler's RGBA output at `self.output`, which
        // is what the graph was built for; a change of size rebuilt it.
        match unsafe { graph.filter(scaled) } {
            Ok(Some(filtered)) => filtered,
            Ok(None) => scaled,
            Err(err) => {
                log::warn!(
                    "[Video] FiltersAfterScale {:?}: {err}; frames go unfiltered",
                    self.post_filters
                );
                self.post_failed = true;
                self.post_graph = None;
                scaled
            }
        }
    }

    /// Converts the decoder's current frame to packed RGBA.
    ///
    /// `decode` is how long getting the frame out of the decoder took, for
    /// [`Timings`]; every stage after it is timed here.
    fn convert_frame(&mut self, decode: Duration, index: u64) -> Result<VideoFrame, Error> {
        let (format, (width, height)) = self.target();
        let (w, h) = (width as usize, height as usize);
        let mut times = Timings {
            frames: 1,
            decode,
            ..Timings::default()
        };
        let mut lap = Instant::now();
        let mut stage = |into: &mut Duration| {
            let now = Instant::now();
            *into = now - lap;
            lap = now;
        };

        self.index = index.saturating_add(1);

        // SAFETY: upload reads the live filtered source at the checked native
        // dimensions, or a conversion frame allocated at the target dimensions.
        // Each plane copy respects its signed FFmpeg row stride.
        let (mut pixels, timestamp) = unsafe {
            let source = self.filtered();
            stage(&mut times.filter);
            // GPU mode at native size needs only the decoded planes. Passing
            // YUV420P through swscale first kept an extra full frame alive
            // and copied it even though no conversion or resizing was needed.
            let direct_yuv = format == ffi::AV_PIX_FMT_YUV420P
                && (*source).format == format as i32
                && (*source).width == width as i32
                && (*source).height == height as i32;
            let upload = if direct_yuv {
                source
            } else {
                let rebuild = self.scaled.is_null()
                    || (
                        (*self.scaled).format,
                        (*self.scaled).width as u32,
                        (*self.scaled).height as u32,
                    ) != (format as i32, width, height);
                if rebuild {
                    let scaled = match new_frame(format, (width, height)) {
                        Ok(scaled) => scaled,
                        Err(err) => {
                            ffi::av_frame_unref(self.frame);
                            return Err(err);
                        }
                    };
                    ffi::av_frame_free(&mut self.scaled);
                    self.scaled = scaled;
                }
                let scaled = ffi::sws_scale_frame(self.scaler, self.scaled, source);
                if scaled < 0 {
                    ffi::av_frame_unref(self.frame);
                    return Err(Error::Ffmpeg {
                        what: "sws_scale_frame",
                        code: scaled,
                    });
                }
                self.scaled
            };
            stage(&mut times.scale);
            let pixels = if format == ffi::AV_PIX_FMT_YUV420P {
                // For the GPU: the three planes, out of the scaler's padded
                // rows and one after another. Nothing has been added to the
                // picture, because there is no picture at the size it is seen
                // to add it to — see `VideoScaler::Gpu`.
                if !self.gpu_noted && (!self.post_filters.is_empty() || self.grain.is_visible()) {
                    self.gpu_noted = true;
                    log::info!(
                        "[Video] Scaler = gpu: FiltersAfterScale and Grain work on the \
                         scaled frame, which the GPU makes, so they are not applied"
                    );
                }
                #[cfg(target_os = "vita")]
                let planes = (upload == self.frame)
                    .then(|| YuvPlanes::retain(upload, w, h))
                    .flatten();
                #[cfg(target_os = "vita")]
                let pixels = if let Some(planes) = planes {
                    times.direct_yuv_frames += 1;
                    Pixels::YuvPlanes(planes)
                } else {
                    self.pack_i420(upload, w, h, &mut times)
                };
                #[cfg(not(target_os = "vita"))]
                let pixels = self.pack_i420(upload, w, h, &mut times);
                stage(&mut times.copy);
                pixels
            } else {
                // Anything that is added to the picture rather than repaired
                // in it happens here, at the size it will be seen — see
                // [`VideoDecoder::set_post_filters`].
                let shown = self.post_filtered();
                stage(&mut times.post);
                // Out of the scaler's own rows, which carry whatever padding
                // its SIMD wanted, into the packed buffer the rest of the
                // engine works in.
                let mut rgba = self.pixel_buffer(w * h * 4, &mut times);
                rgba.resize(w * h * 4, 0);
                let from = (*shown).data[0];
                let from_stride = (*shown).linesize[0] as isize;
                for (row, out) in rgba.chunks_exact_mut(w * 4).enumerate() {
                    std::ptr::copy_nonoverlapping(
                        from.offset(row as isize * from_stride),
                        out.as_mut_ptr(),
                        w * 4,
                    );
                }
                stage(&mut times.copy);
                Pixels::Rgba(rgba)
            };

            let best = (*self.frame).best_effort_timestamp;
            let pts = if best == ffi::AV_NOPTS_VALUE {
                (*self.frame).pts
            } else {
                best
            };
            ffi::av_frame_unref(self.frame);
            let timestamp = if pts == ffi::AV_NOPTS_VALUE {
                index as f64 / self.frame_rate
            } else {
                pts as f64 * self.time_base
            };
            (pixels, timestamp)
        };

        // Last of all, on the frame at the size it will be seen: a dither laid
        // down before the scale is not a dither by the time it is shown.
        if let Pixels::Rgba(rgba) = &mut pixels {
            self.grain.apply(rgba, w, index);
        }
        stage(&mut times.grain);
        times.worst = times.total();
        self.timings.merge(&times);

        Ok(VideoFrame {
            width,
            height,
            pixels,
            index,
            timestamp,
        })
    }

    unsafe fn pack_i420(
        &mut self,
        upload: *mut ffi::AVFrame,
        width: usize,
        height: usize,
        timings: &mut Timings,
    ) -> Pixels {
        let (chroma_width, chroma_height) = (width.div_ceil(2), height.div_ceil(2));
        let mut packed =
            self.pixel_buffer(width * height + 2 * chroma_width * chroma_height, timings);
        for (plane, (columns, rows)) in [
            (width, height),
            (chroma_width, chroma_height),
            (chroma_width, chroma_height),
        ]
        .into_iter()
        .enumerate()
        {
            unsafe {
                let data = (*upload).data[plane];
                let pitch = (*upload).linesize[plane] as isize;
                for row in 0..rows {
                    packed.extend_from_slice(std::slice::from_raw_parts(
                        data.offset(row as isize * pitch),
                        columns,
                    ));
                }
            }
        }
        Pixels::I420(packed)
    }
}

/// Which of libswscale's implementations a context may scale through.
///
/// libswscale 9 has two. The *legacy* backend is the one that has always been
/// there: it scales in an internal planar YUV representation, so a packed-RGB
/// source is converted to YUV on the way in and back to RGB on the way out. The
/// *ops* backend, new in 9, compiles a list of per-pixel operations and runs
/// them through SIMD kernels in whatever format the pixels are already in, so
/// an RGBA source is filtered as RGBA.
///
/// For a movie frame that costs nothing either way — the source is YUV420P
/// already, so the legacy backend's internal format *is* the source format and
/// the YUV-to-RGB step is the colour conversion the frame needs regardless.
/// For a still it is most of the cost of the scale. 800x452 to 1920x1080,
/// bicubic, eight slice threads, this machine:
///
/// ```text
///                           -> 1920x1080   -> 3840x2160
///   still  RGBA    legacy       30.4 ms       131.3 ms
///   still  RGBA    ops           9.5 ms        24.4 ms
///   movie  YUV420P legacy         7.3 ms        16.3 ms
///   movie  YUV420P ops            6.7 ms        19.3 ms
/// ```
///
/// The middle two rows are the same destination, the same filter and the same
/// slice threads; only the source pixel format differs. That is what says the
/// cost is the RGB round trip and not the kernel — and it is also why nearest
/// neighbour used to be no cheaper than bicubic here, since both paid it.
///
/// Two further things the legacy backend does to an RGB source, both from
/// `sws_init_context` in `libswscale/utils.c`: it forces `SWS_FULL_CHR_H_INT`
/// ("Forcing full internal H chroma due to input having non subsampled
/// chroma"), which puts the whole output through the full-chroma writer, and
/// there is no way for a caller to turn that back off. `SWS_FAST_BILINEAR` is
/// the single exception the condition carves out, which is why that one filter
/// was always the fast one.
///
/// [`Ops`](Self::Ops) is set through `SWS_UNSTABLE`, which upstream documents
/// as experimental. Two things make that a supportable thing to ship here: the
/// ffmpeg this links is vendored and pinned to an exact commit in
/// `third_party/`, so "semantics subject to change at any point in time" is a
/// change this project makes deliberately and re-tests; and the flag only
/// *adds* the ops backend to the set `graph.c:add_convert_pass` may choose
/// from, so anything it cannot compile an operation list for still falls back
/// to legacy rather than failing.
///
/// The output was checked against the legacy backend on three real backgrounds
/// from the game, at 1920x1080, 3840x2160, 1366x768 and 1367x771 — the last for
/// an odd width, which is its own path in `sws_init_context`. Bicubic, bilinear,
/// lanczos and area all differ by at most 7 of 255 in any channel, with a mean
/// absolute difference of 0.13 to 0.24: rounding. It is the same filter either
/// way, and swscale's own log names it — `SWS_OP_FILTER_H : 800 -> 1920 bicubic
/// (4 taps)` — so a still and a movie still go up through the filter the player
/// chose, which is the point of [`crate::media::image`].
///
/// Two divergences are real rather than rounding, and both are written down
/// here because a divergence nobody recorded is indistinguishable from one
/// nobody found:
///
/// - **`SWS_FAST_BILINEAR` has no ops-backend filter at all.** `format.c`'s
///   `get_scaler_fallback` maps the legacy flag bits onto the `SwsScaler` enum,
///   and that bit is not in the list, so it falls through to `SWS_SCALE_AUTO`,
///   which `filters.c` resolves to *bicubic*. A still would have been filtered
///   bicubic while the movie beside it kept legacy fast bilinear — exactly the
///   seam this engine puts stills through swscale to avoid. It measured as a
///   mean absolute difference of 3 to 6 of 255 against legacy, two orders of
///   magnitude above every other filter's. So [`Self::for_still`] keeps that
///   one filter on the legacy backend, where it is already the fast path.
/// - **Nearest neighbour picks a different source pixel at some output
///   columns.** Bit-identical between the two backends at 1920x1080 and
///   3840x2160, but at 1366x768 and 1367x771 between 0.1% and 0.5% of pixels
///   take the neighbouring source pixel instead. That is a half-pixel
///   difference in where the sample origin rounds, not a different filter;
///   both answers are nearest neighbour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ScaleBackend {
    /// The legacy backend only. What a movie frame wants.
    Legacy,
    /// Prefer the ops backend, falling back to legacy. What a still wants.
    Ops,
}

impl ScaleBackend {
    /// The backend a still should be scaled through with `filter`.
    ///
    /// Everything but [`VideoScaler::FastBilinear`], which the ops backend
    /// would quietly turn into bicubic; see the note above.
    pub(super) fn for_still(filter: VideoScaler) -> ScaleBackend {
        match filter {
            VideoScaler::FastBilinear => ScaleBackend::Legacy,
            _ => ScaleBackend::Ops,
        }
    }

    /// The `sws_flags` bits this adds.
    fn flag(self) -> i64 {
        match self {
            ScaleBackend::Legacy => 0,
            ScaleBackend::Ops => i64::from(ffi::SWS_UNSTABLE),
        }
    }
}

/// Builds the colour-conversion and scaling context.
///
/// Nothing about a size is set here. Modern libswscale reads what to do from
/// the two frames it is handed and reconfigures itself when they change, so all
/// this fixes is *how*:
///
/// The **filter**, which is where a movie frame is scaled now and not only
/// where it is converted. The original leaves scaling to Direct3D's bilinear
/// filter — `FUN_0044a3d0` sets `D3DTEXF_LINEAR` on every sampler stage — and
/// this engine's deliberate departure is to do better than a driver's bilinear,
/// so the default is [`VideoScaler::Spline`] and `DaysEngine.ini` can say
/// otherwise. At 1:1 it costs nothing either way: swscale takes its unscaled
/// path whatever the flag says.
///
/// **Slice threads**, which is why this goes the long way round through
/// `sws_alloc_context` rather than `sws_getContext`: the convenience
/// constructor has nowhere to put an option, the default is one thread, and one
/// thread scaling a frame to 4K costs more than the whole 41ms a frame gets.
/// Measured on eight cores, 800x452 to 3840x2160 with bicubic: 389ms on one
/// thread against 131ms on eight. The threads are also why
/// [`VideoDecoder::convert_frame`] calls `sws_scale_frame` and not `sws_scale`
/// — the older entry point ignores them.
///
/// And the **backend**, for which see [`ScaleBackend`].
///
/// # Safety
///
/// The returned context is owned by the caller and must be freed with
/// `sws_freeContext`.
pub(super) unsafe fn new_scaler(
    filter: VideoScaler,
    backend: ScaleBackend,
) -> Result<*mut ffi::SwsContext, Error> {
    // SAFETY: the context is freed on the one path that does not return it,
    // and both options below are ones swscale defines on its own context.
    unsafe {
        let scaler = ffi::sws_alloc_context();
        if scaler.is_null() {
            return Err(Error::Alloc("SwsContext"));
        }
        let opt = scaler.cast();
        let set =
            |name: &std::ffi::CStr, value: i64| ffi::av_opt_set_int(opt, name.as_ptr(), value, 0);
        let flags = set(c"sws_flags", filter.flag() | backend.flag());
        // One slice per core. A machine that will not say how many it has gets
        // one, which is swscale's own default.
        // The Vita's WMV3 path is already single-threaded. A second pool in
        // libswscale adds thread wakeups and allocator pressure to every
        // frame, and on Vita3K it can outlive a cut's decoder. Keep the
        // conversion deterministic and on the playback worker there.
        let threads = if cfg!(target_os = "vita") {
            1
        } else {
            std::thread::available_parallelism()
                .map_or(1, std::num::NonZeroUsize::get)
                .min(64)
        } as i64;
        let threaded = set(c"threads", threads);
        if flags < 0 || threaded < 0 {
            // Not fatal on its own — the defaults still convert — but it means
            // this build of swscale is not the one the timing assumes.
            log::warn!("libswscale refused its own options; video scaling will be slow");
        }
        Ok(scaler)
    }
}

/// Allocates an RGBA frame of `size` for the scaler to write into.
///
/// # Safety
///
/// The returned frame is owned by the caller and must be freed with
/// `av_frame_free`.
pub(super) unsafe fn new_rgba_frame(size: (u32, u32)) -> Result<*mut ffi::AVFrame, Error> {
    // SAFETY: the caller's contract, passed on.
    unsafe { new_frame(ffi::AV_PIX_FMT_RGBA, size) }
}

/// Allocates a frame of `format` and `size` for the scaler to write into.
///
/// # Safety
///
/// The returned frame is owned by the caller and must be freed with
/// `av_frame_free`.
unsafe fn new_frame(
    format: ffi::AVPixelFormat,
    size: (u32, u32),
) -> Result<*mut ffi::AVFrame, Error> {
    // SAFETY: the frame is freed on every path that does not return it.
    unsafe {
        let mut frame = ffi::av_frame_alloc();
        if frame.is_null() {
            return Err(Error::Alloc("AVFrame"));
        }
        (*frame).format = format as c_int;
        (*frame).width = size.0 as c_int;
        (*frame).height = size.1 as c_int;
        // 0 lets ffmpeg pick the row alignment its SIMD wants.
        if ffi::av_frame_get_buffer(frame, 0) < 0 {
            ffi::av_frame_free(&mut frame);
            return Err(Error::Alloc("AVFrame buffer"));
        }
        Ok(frame)
    }
}

impl Drop for VideoDecoder {
    fn drop(&mut self) {
        // SAFETY: each pointer was allocated by the matching ffmpeg call and is
        // freed exactly once.
        unsafe {
            ffi::sws_freeContext(self.scaler);
            ffi::av_frame_free(&mut self.scaled);
            ffi::av_frame_free(&mut self.frame);
            // Null when nothing was ever skipped, which av_frame_free accepts.
            ffi::av_frame_free(&mut self.skipped);
            ffi::av_packet_free(&mut self.packet);
            ffi::avcodec_free_context(&mut self.codec);
            ffi::avformat_close_input(&mut self.format);
        }
    }
}

/// Frees partially built ffmpeg state if a constructor bails out part-way.
struct Closing {
    format: *mut ffi::AVFormatContext,
    codec: *mut ffi::AVCodecContext,
    packet: *mut ffi::AVPacket,
    frame: *mut ffi::AVFrame,
}

impl Closing {
    fn disarm(&mut self) {
        self.format = std::ptr::null_mut();
        self.codec = std::ptr::null_mut();
        self.packet = std::ptr::null_mut();
        self.frame = std::ptr::null_mut();
    }
}

#[cfg(test)]
mod tests {
    use super::timestamp_frame_index;

    #[test]
    fn keyframe_timestamp_keeps_its_real_clip_position() {
        assert_eq!(timestamp_frame_index(90_000, 0, 1.0 / 90_000.0, 24.0), 24);
    }

    #[test]
    fn timestamp_origin_is_independent_of_absolute_stream_time() {
        assert_eq!(
            timestamp_frame_index(4_590_000, 4_500_000, 1.0 / 90_000.0, 24.0),
            24
        );
    }

    #[test]
    fn timestamps_before_origin_saturate_to_clip_start() {
        assert_eq!(timestamp_frame_index(-1, 0, 1.0, 24.0), 0);
    }
}

impl Drop for Closing {
    fn drop(&mut self) {
        // SAFETY: ffmpeg's free functions all accept null and no-op.
        unsafe {
            if !self.frame.is_null() {
                ffi::av_frame_free(&mut self.frame);
            }
            if !self.packet.is_null() {
                ffi::av_packet_free(&mut self.packet);
            }
            if !self.codec.is_null() {
                ffi::avcodec_free_context(&mut self.codec);
            }
            if !self.format.is_null() {
                ffi::avformat_close_input(&mut self.format);
            }
        }
    }
}

impl Closing {
    fn new(format: *mut ffi::AVFormatContext) -> Closing {
        Closing {
            format,
            codec: std::ptr::null_mut(),
            packet: std::ptr::null_mut(),
            frame: std::ptr::null_mut(),
        }
    }
}
