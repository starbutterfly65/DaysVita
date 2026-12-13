//! Timeline playback: what is on screen and what is audible at a given frame.
//!
//! The engine holds one clock over the whole script. Each statement carries a
//! `[start, end)` window, so [`Stage::seek_to`] fires everything whose start it
//! has just crossed and then reports the visual state for that frame.
//!
//! Assets are loaded when their statement fires rather than up front: a script
//! can reference a hundred movies and thirty minutes of voice, and the game only
//! ever needs the next few seconds. The playback loop has those few seconds
//! got ready on a worker thread first — [`Stage::look_ahead`] — so that the
//! statement collects its movie or sound instead of loading it on the pass
//! that cuts.

use crate::install::vfs::Vfs;
use crate::media::{AudioBuffer, Timings, VideoDecoder, VideoFrame};
use crate::playback::lipsync::{self, Envelope, Mouth};
use crate::playback::prefetch::Prefetch;
use crate::playback::som;
use crate::playback::video_worker::VideoWorker;
use anyhow::{Context, Result};
use days_script::{Command, Fade, Frame, Script};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use crate::Mixer;

/// Resolve aliases before comparing music across commands or scripts.
pub fn bgm_key(vfs: &Vfs, path: &str) -> Option<String> {
    let bgm = vfs.resolve_bgm(path)?;
    Some(format!(
        "{}|{}",
        bgm.intro
            .filter(|h| *h != bgm.looped)
            .map_or("", |h| vfs.entry(h).name.as_str()),
        vfs.entry(bgm.looped).name
    ))
}

/// Applies the route module's end-roll decision to a parsed script.
///
/// The executable does this in two places, and both have to agree or the film
/// runs past its own picture. `FUN_0042a8d0`, the pass that works out how long
/// a script is, normally takes the length from `[Next]`; at an `[EndRoll]`
/// whose `_CheckEndRollView@4` answers 0 it sets the length **and** the skip
/// target to that statement's own start and latches `this + 0x418`, which
/// stops the later `[Next]` putting the length back. `FUN_0042b770`, which
/// runs the statements, then never creates the movie. So a suppressed end roll
/// ends the film where it would have begun, and that is what removing the
/// statement and cutting the length to its start reproduces.
///
/// The letter is the other half: at a position whose end roll ships as a pair,
/// `FUN_0042b770` erases the path's last character (`0x0042c222`) and appends
/// `A` or `B` before opening it.
///
/// See [`crate::install::progress::Progress::end_roll`] for where the answers
/// come from. A title whose route module exports neither always plays the
/// statement as written, so this is a no-op on School Days HQ.
pub fn apply_end_roll(script: &mut Script, decision: crate::install::progress::EndRoll) {
    let Some(i) = script
        .events
        .iter()
        .position(|e| matches!(e.command, Command::EndRoll { .. }))
    else {
        return;
    };
    if !decision.plays {
        let at = script.events[i].start;
        log::info!(
            "{}: the route module suppresses the end roll at {at}",
            script.name
        );
        script.events.remove(i);
        script.length = at;
        script.skip_to = at;
        return;
    }
    let Some(letter) = decision.letter else {
        return;
    };
    if let Command::EndRoll { path } = &mut script.events[i].command {
        path.pop();
        path.push(letter);
        log::info!("{}: the route module picks end roll {path}", script.name);
    }
}

/// Applies the engine's skip flag to a script as it is loaded.
///
/// `[SkipFRAME]` is **not** always recorded. `FUN_0043b640` is the line parser
/// `FUN_0043c110` runs over the `.ORS` as it opens it, and its `[SkipFRAME]`
/// arm sits inside `if (FUN_004401c0(engine))` — the skip flag at
/// `engine + 0x5c9`. With the flag down, the script object's `+0x22c` is never
/// written at all, and the two seeks that read it back through `FUN_004315c0`
/// — the skip button's case 6 and the end-of-part button's case 3 — compare
/// something the parse never set.
///
/// The flag is raised by exactly one thing: the control bar's widget 4,
/// through host `+0x12c(1)` (`FUN_0042c000`, whose only caller is that vtable
/// slot), and `FUN_00425bf0`'s cases 6 and 7 put it down again as soon as the
/// chase settles. So a script reached by ordinary chaining has no skip target
/// and the first press of either button leaves it, while a script the chase
/// itself loaded has one and a press inside it jumps to the choice.
///
/// **The one place this engine does not reproduce the original.** With the
/// flag down the shipped member holds whatever was already in that heap block
/// — the object is a plain `malloc(0x418)` in `FUN_00430d20`,
/// `FUN_004388c0` never writes `+0x22c`, and the only two writes to it
/// anywhere in `.text` are the pair in `FUN_0043b640` (Ghidra's listing and a
/// raw byte scan of the section agree on that). There is no right value to
/// substitute for an uninitialised one, so the script is given **no target**,
/// which is the answer the comparison reaches on any clock past the stale
/// frame. Note `engine + 0x22c` is a different member of a different object
/// and is written all over the executable; the one that matters here is the
/// script object's.
pub fn apply_skip_flag(_script: &mut Script, flag: bool) {
    // `[SkipFRAME]` belongs to the parsed script timeline. Clearing it during
    // ordinary loads made SKIP chase through every following part and consume
    // all option windows. The native flag controls request handling, not the
    // existence of this marker.
    let _ = flag;
}

/// Time spent starting the statements one [`Stage::seek_to`] reached.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Started {
    /// Every statement together.
    pub total: Duration,
    /// The slowest one, and what it was.
    pub slowest: Option<(Duration, String)>,
}

impl Started {
    fn add(&mut self, took: Duration, command: &Command) {
        self.total += took;
        if self.slowest.as_ref().is_none_or(|(worst, _)| took > *worst) {
            self.slowest = Some((took, label(command)));
        }
    }
}

/// A statement as a log line names it: its kind, and what it loads if it
/// loads anything.
fn label(command: &Command) -> String {
    match command {
        Command::PlayVoice { path, .. } => format!("PlayVoice {path}"),
        Command::CreateBg { path, .. } => format!("CreateBG {path}"),
        Command::PlaySe { path, .. } => format!("PlaySe {path}"),
        Command::PlayMovie { path, .. } => format!("PlayMovie {path}"),
        Command::PlayBgm { path } => format!("PlayBgm {path}"),
        Command::EndBgm { path } => format!("EndBgm {path}"),
        Command::EndRoll { path } => format!("EndRoll {path}"),
        other => {
            let debug = format!("{other:?}");
            debug
                .split([' ', '(', '{'])
                .next()
                .unwrap_or(&debug)
                .to_string()
        }
    }
}

/// A movie being played, with its position on the script timeline.
struct Movie {
    decoder: VideoWorker,
    /// Script frame at which this movie's frame 0 shows.
    start: Frame,
    /// Index the decoder will return next.
    next_index: u64,
    /// Last high-speed keyframe seek, to avoid restarting the decoder every
    /// display tick while the script clock outruns WMV decoding.
    last_seek: Option<Instant>,
    /// Most recently decoded frame, held so a stalled or finished movie keeps
    /// showing its last image rather than flashing.
    current: Option<VideoFrame>,
    /// A short presentation fallback, not a substitute for preparing the cut.
    /// Its original clip identity prevents an old texture becoming a new clip.
    placeholder: Option<(String, VideoFrame)>,
    cut_started: Instant,
    last_sync_report: Instant,
    #[cfg(target_os = "vita")]
    last_picture_at: Option<Instant>,
    #[cfg(target_os = "vita")]
    peak_picture_hold: Duration,
    path: String,
}

#[cfg(target_os = "vita")]
impl Movie {
    fn log_decode_probe(&self, rate: f32, wanted: u64, now: Instant) {
        let (next, timings) = self.decoder.decode_probe();
        let source_frames = timings.frames + timings.skipped;
        let per_source_frame = |duration: Duration| {
            duration.as_secs_f64() * 1000.0 / f64::from(source_frames.max(1))
        };
        let hold = now.duration_since(self.last_picture_at.unwrap_or(self.cut_started));
        log::info!(
            "movie decode probe {}: rate={rate} wanted={wanted} next={next} source_frames={source_frames} converted={} direct_yuv={} demux={:.3}ms/source codec={:.3}ms/source copy={:.3}ms/converted hold={:.1}ms max_hold={:.1}ms",
            self.path,
            timings.frames,
            timings.direct_yuv_frames,
            per_source_frame(timings.demux),
            per_source_frame(timings.codec),
            timings.copy.as_secs_f64() * 1000.0 / f64::from(timings.frames.max(1)),
            hold.as_secs_f64() * 1000.0,
            hold.max(self.peak_picture_hold).as_secs_f64() * 1000.0,
        );
        #[cfg(feature = "vita-vc1-probe")]
        {
            let [coefficients, motion, reconstruction, filter, writeback, total, samples] =
                timings.vc1_probe;
            if samples > 0 {
                log::info!(
                    "movie WMV3 macroblock probe v2 {}: rate={rate} wanted={wanted} samples={samples} coeff_us={coefficients} motion_us={motion} recon_us={reconstruction} filter_us={filter} writeback_us={writeback} total_us={total}",
                    self.path,
                );
            }
        }
    }
}

/// How movie frames are scaled and filtered, all of it from `DaysEngine.ini`.
#[derive(Debug, Clone, Default, PartialEq)]
struct VideoSettings {
    /// The filter frames are scaled with.
    scaler: crate::media::VideoScaler,
    /// What frames are put through on either side of that scale, and the grain
    /// laid over the result. See [`crate::media::filter`] and
    /// [`crate::media::grain`].
    filters: (String, String),
    grain: u8,
    /// The size frames are wanted at, or `None` for the clip's own.
    ///
    /// The window is almost never 800x452, and a frame has to be scaled to it
    /// somewhere. Here is the cheapest place: libswscale is already converting
    /// every frame out of the codec's colour space, so the scale is folded into
    /// a pass the frame was making anyway. See
    /// [`crate::media::VideoDecoder::set_output_size`].
    size: Option<(u32, u32)>,
}

impl VideoSettings {
    /// Puts the filtering in place on one clip.
    fn filter(&self, decoder: &mut VideoDecoder) {
        decoder.set_filters(&self.filters.0);
        decoder.set_post_filters(&self.filters.1);
        decoder.set_grain(self.grain);
    }

    /// Puts all of it on a freshly opened clip.
    fn apply(&self, decoder: &mut VideoDecoder, path: &str) {
        if let Err(err) = decoder.set_scaler(self.scaler) {
            log::warn!("{path}: cannot scale with {:?}: {err}", self.scaler);
        }
        self.filter(decoder);
        let Some((width, height)) = self.size else {
            return;
        };
        if let Err(err) = decoder.set_output_size(width, height) {
            log::warn!("{path}: cannot decode at {width}x{height}: {err}");
        }
    }
}

/// How far ahead of the clock [`Stage::look_ahead`] gets movie data ready.
///
/// What it has to cover is the worker's queue at a cut: a movie and the few
/// sounds that start with it, about 25ms each on a Snapdragon 8 Gen 2 — call
/// it a tenth of a second. Two seconds is twenty times that, and short enough
/// that what is held ready is never more than the next cut or two.
#[cfg(target_os = "vita")]
const MOVIE_LOOKAHEAD: u32 = 2 * days_script::FPS;
#[cfg(not(target_os = "vita"))]
const MOVIE_LOOKAHEAD: u32 = 2 * days_script::FPS;

/// Audio stays on a short horizon: unlike a movie byte blob, a decoded sound
/// can occupy many megabytes while its background worker finishes.
const AUDIO_LOOKAHEAD: u32 = 2 * days_script::FPS;
const FAST_VISUAL_INTERVAL: Duration = Duration::from_millis(250);
const FAST_SEEK_INTERVAL: Duration = Duration::from_millis(500);

fn preview_due(
    last: Option<Instant>,
    shown: Option<Frame>,
    candidate: Frame,
    now: Instant,
) -> bool {
    shown != Some(candidate)
        && last.is_none_or(|last| now.saturating_duration_since(last) >= FAST_VISUAL_INTERVAL)
}

fn movie_seek_due(gap: u64, high_speed: bool, last: Option<Instant>, now: Instant) -> bool {
    gap > 120
        && (!high_speed
            || last.is_none_or(|last| now.saturating_duration_since(last) >= FAST_SEEK_INTERVAL))
}

/// Hardware traces contain 2-3.5 MiB clips taking 145-257 ms to read.
/// One raw blob covers these cuts without opening a second decoder. The
/// 5.2 MiB OP lead-in took 300 ms synchronously with the former 4 MiB cap.
#[cfg(target_os = "vita")]
const MOVIE_PREFETCH_BYTES: u64 = 4 * 1024 * 1024;

/// What [`Stage::look_ahead`] gets ready, by what collects it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Item {
    /// A `[PlayMovie]` or `[EndRoll]`: its start frame and its path.
    Movie(u32, String),
    Still(u32, String),
    /// A sound, by its pack entry's name — the key of [`Stage::audio_cache`].
    Sound(String),
    OneShot(u32, String),
    Bgm(u32, String, bool),
}

enum Prepared {
    /// Boxed: an open decoder is some six hundred bytes, a sound a pointer.
    Movie(Box<Result<OpenMovie>>),
    /// Vita reads only raw bytes ahead, never a second WMV decoder.
    MovieBytes(Result<Vec<u8>>),
    MovieStream(Result<crate::media::read_ahead::ReadAhead>),
    Still(Result<Option<Still>>),
    Sound(Result<Arc<AudioBuffer>>),
}

/// A movie read, opened, set up and decoded to its first frame.
struct OpenMovie {
    decoder: VideoDecoder,
    first: Option<VideoFrame>,
    /// What it was set up with. Settings that have changed since — a window
    /// resized while the worker had it — make it no use, because its first
    /// frame was made with the old ones.
    settings: VideoSettings,
}

/// Timeline frames convert using the actual mixer rate (48 kHz on Vita).
fn audio_frame(frame: Frame) -> u64 {
    u64::from(frame.0) * u64::from(crate::media::SAMPLE_RATE) / u64::from(days_script::FPS)
}

/// Reads and opens a movie and puts the stage's settings on it.
fn open_movie(vfs: &Vfs, path: &str, settings: &VideoSettings) -> Result<VideoDecoder> {
    let read_started = Instant::now();
    #[cfg(target_os = "vita")]
    if std::env::var("DAYSENGINE_MEDIA_STREAM").as_deref() != Ok("0") {
        if let Some(handle) = vfs.resolve_as(path, "wmv") {
            let entry = vfs.entry(handle);
            if entry.decoded_len() > MOVIE_PREFETCH_BYTES {
                if let Some(reader) = vfs.reader(handle) {
                    match VideoDecoder::open_reader(reader) {
                        Ok(mut decoder) => {
                            settings.apply(&mut decoder, path);
                            log::info!(
                                "movie stream {path}: {} bytes, windows<=2MiB, open {:.1}ms",
                                entry.decoded_len(),
                                read_started.elapsed().as_secs_f64() * 1000.0
                            );
                            return Ok(decoder);
                        }
                        Err(err) => {
                            log::warn!("stream open failed for {path}: {err}; retrying memory IO")
                        }
                    }
                }
            }
        }
    }
    let bytes = vfs
        .read_path_as(path, "wmv")
        .with_context(|| format!("loading movie {path}"))?;
    log::info!(
        "movie read {path}: {} bytes {:.1}ms",
        bytes.len(),
        read_started.elapsed().as_secs_f64() * 1000.0
    );
    let mut decoder = VideoDecoder::open(bytes).with_context(|| format!("opening movie {path}"))?;
    settings.apply(&mut decoder, path);
    Ok(decoder)
}

/// What the worker does for a movie: [`open_movie`], and its first frame.
///
/// The first frame is where the codec and the filter graphs are built, so it
/// is most of what a cut costs that is not the open itself. Its decode time is
/// the worker's and is dropped rather than reported as though the pass that
/// shows it had spent it.
fn prepare_movie(vfs: &Vfs, path: &str, settings: VideoSettings) -> Result<OpenMovie> {
    let started = Instant::now();
    let mut decoder = open_movie(vfs, path, &settings)?;
    let opened = started.elapsed();
    let first = match decoder.frame_at(0) {
        Ok(first) => first,
        Err(err) => {
            // Left for the stage to meet again and report as it plays.
            log::debug!("{path}: no first frame ahead of time: {err}");
            decoder.rewind().ok();
            None
        }
    };
    decoder.take_timings();
    let elapsed = started.elapsed();
    if elapsed >= Duration::from_millis(100) {
        log::info!(
            "prepared movie {path}: open={:.1}ms total={:.1}ms",
            opened.as_secs_f64() * 1000.0,
            elapsed.as_secs_f64() * 1000.0,
        );
    }
    Ok(OpenMovie {
        decoder,
        first,
        settings,
    })
}

/// Reads a sound out of the packs and decodes it: the head now and the rest on
/// a thread, because some of the script's sounds are minutes long and decoding
/// one whole stopped the movie for as long as it took. See
/// `media::audio::decode_audio_progressive`.
fn decode_sound(
    vfs: &Vfs,
    handle: crate::install::vfs::Handle,
    key: &str,
) -> Result<Arc<AudioBuffer>> {
    let bytes = vfs.read(handle)?;
    crate::media::decode_audio_progressive(bytes).with_context(|| format!("decoding {key}"))
}

/// A still background image, decoded from PNG.
pub struct Still {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub path: String,
}

/// What should be drawn for the current frame.
#[derive(Default)]
pub struct Visual<'a> {
    /// The movie frame to show, if a movie is playing.
    pub movie: Option<&'a VideoFrame>,
    /// Which picture [`Self::movie`] is: the clip's path and the frame's
    /// 0-based index in it.
    ///
    /// The playback loop runs far faster than 24 fps — it has to, to stay
    /// responsive to the pointer — so it asks for the visual many times per
    /// movie frame and would resample the same picture over and over. Two
    /// visuals carrying the same pair here are the same picture, and the second
    /// one needs no work at all.
    pub movie_id: Option<(&'a str, u64)>,
    /// What decoding the movie forward to this frame cost, stage by stage. No
    /// frames at all on a pass that found the picture already decoded; more
    /// than one on a pass that had fallen behind. See
    /// [`crate::playback::profile`].
    pub decoded: Timings,
    /// The still background to show, if one is set and no movie covers it.
    pub still: Option<&'a Still>,
    /// The `Ex01` episode title card, over both of them, while its window is
    /// open. See [`crate::install::progress::Progress::end_roll`].
    pub card: Option<&'a Still>,
    /// Speaker and line of the active `[PrintText]`.
    pub text: Option<(&'a str, &'a str)>,
    /// Which `[PrintText]` [`Self::text`] is: the statement's start frame.
    ///
    /// Two visuals carrying the same value are the same statement. The backlog
    /// needs that rather than the words: the original logs a statement once,
    /// where `FUN_0043dbe0` dispatches it, and two statements in a row can
    /// carry the same line — a `......` follows a `......` often enough.
    pub text_id: Option<Frame>,
    /// The active `[SetSELECT]`, with the window it owns.
    ///
    /// The window is part of it because the choice box is driven by it: the
    /// original raises the box at `start` and decides for the player once
    /// `frame + 1` reaches `end`, so a caller given only the labels could not
    /// reproduce the timeout. See [`crate::ui::select`].
    pub select: Option<SelectWindow<'a>>,
    /// Fade overlay: colour and opacity in `0.0..=1.0`.
    pub fade: Option<([u8; 3], f32)>,
    /// The level the active `[MoveSom]` asks the peripheral for, or `None`
    /// where no statement covers this frame.
    ///
    /// Not a visual, but it belongs to the same walk for the same reason the
    /// choice window does: it is a statement with a `[start, end)` window, and
    /// the tick that reads the timeline is the tick that has to act on it. The
    /// gates the original puts in front of it — a device at all, the engine on
    /// its playback tick, and 1x — are the caller's, because only the caller
    /// knows any of them. See [`crate::playback::som`].
    pub som: Option<u8>,
    /// Mouth patches to draw over the still, each with the index of the image
    /// showing this frame. Empty unless a tagged voice line is speaking over a
    /// background that ships overlays for it.
    pub mouths: Vec<(&'a Mouth, usize)>,
}

/// The active `[SetSELECT]`: its labels and the frames it runs between.
#[derive(Debug, Clone, Copy)]
pub struct SelectWindow<'a> {
    pub a: &'a str,
    pub b: Option<&'a str>,
    pub start: Frame,
    pub end: Frame,
}

/// Tracks a fade in progress.
///
/// The overlay is a layer with the statement's own `[start, end)` window and
/// nothing more: `FUN_0042b770`'s fade arm builds a `FILMOBJ::Mono` through
/// `FUN_00436b70(clip, start, rate, end)`, and `FILM::objectBase`'s
/// constructor `FUN_00437e60` puts those two frames at `+0x48` and `+0x4c` —
/// the same pair every clip in the film gets. Its z is `0x1d4c`, 7500, which
/// is why a fade covers the end roll's picture and the ending card both.
///
/// So it stops at `end`, and the shipped scripts are written for exactly that:
/// of Shiny Days' 1,131 `Fade OUT` statements, 589 end at the script's own
/// `[Next]` and 524 have a `[CreateBG]`, `[PlayMovie]` or `[EndRoll]` starting
/// on the very frame they end — 351 of those with a `Fade IN` starting there
/// too, which is the ordinary cut-and-fade-up. The other 18 have one within
/// six frames either side. Holding the overlay past its window instead blanks
/// 45 of the game's 66 end rolls, which is what this engine used to do.
struct FadeState {
    colour: [u8; 3],
    start: Frame,
    end: Frame,
    direction: Fade,
}

impl FadeState {
    /// Opacity of the overlay at `at`.
    ///
    /// `IN` means "fade from the colour into the scene", so the overlay starts
    /// opaque and clears; `OUT` is the reverse.
    fn opacity(&self, at: Frame) -> f32 {
        let span = self.end.0.saturating_sub(self.start.0);
        let progress = if span == 0 {
            1.0
        } else {
            ((at.0.saturating_sub(self.start.0)) as f32 / span as f32).clamp(0.0, 1.0)
        };
        match self.direction {
            Fade::In => 1.0 - progress,
            Fade::Out => progress,
        }
    }
}

/// One script, playing.
pub struct Stage {
    script: Script,
    /// Frame most recently played. Events are fired for `(played, target]`.
    played: Option<Frame>,
    /// What the last [`Stage::seek_to`] spent starting statements.
    started: Started,
    movie: Option<Movie>,
    resume_movie: Option<(Frame, String)>,
    deferred_visual: Option<(Command, Frame, Frame)>,
    last_preview: Option<Instant>,
    previewed_visual: Option<Frame>,
    still: Option<Still>,
    still_start: Frame,
    fade: Option<FadeState>,
    /// Decoded audio kept alive so repeated plays do not re-decode. Voice lines
    /// are one-shot but SE and BGM repeat constantly within a scene.
    audio_cache: HashMap<String, Arc<AudioBuffer>>,
    /// Voice lines that could drive a mouth, keyed by speaker tag. The retail
    /// engine keeps ten slots on the background object and matches an incoming
    /// line against them by tag (`FUN_004448f0`), so a tag has one line at a
    /// time.
    voices: BTreeMap<String, VoiceLine>,
    /// The player's `MenVoice` option. `FUN_0044e800` refuses to start a clip
    /// whose `[PlayVoice]` male-voice flag is set when this is off; the
    /// option's default is on. The other title's pair of the same function,
    /// `FUN_00431430` and `FUN_0043b110` in `SHINYDAYS.exe`, asks the same
    /// export the same way.
    men_voice: bool,
    /// Male voice lines that `men_voice` has refused so far, still inside
    /// their window and still being offered.
    ///
    /// The refusal is not final. `FUN_0044e800` returns **without latching**
    /// the object's started flag at `+0x29`, and `FUN_0043c900` walks the live
    /// voice list once per frame calling `FUN_0044e8d0` on every object that
    /// has not latched — so the question is re-asked on every tick of the
    /// line's window, and the clip starts from its beginning the moment the
    /// player turns the option back on. Dropping the statement where it fired
    /// would make the option take hold only from the following line.
    held_voices: Vec<HeldVoice>,
    /// Mouth art for the current background, by tag. A `None` is a tag this
    /// background has no complete set for — the engine caches that rejection
    /// per background too, and re-checking it every frame would mean three
    /// failed pack lookups per speaker per frame.
    mouths: BTreeMap<String, Option<Mouth>>,
    /// How movie frames are scaled and filtered, from `DaysEngine.ini`.
    video: VideoSettings,
    /// Movies and sounds being got ready ahead of their statements. See
    /// [`Stage::look_ahead`].
    prefetch: Prefetch<Item, Prepared>,
    /// Movie preparation has its own worker. A long audio decode must never
    /// occupy the only queue while the next movie is approaching.
    movie_prefetch: Prefetch<Item, Prepared>,
    /// The movie frame [`Stage::look_ahead`] has asked for everything up to.
    looked_movie_to: Option<Frame>,
    /// The audio frame [`Stage::look_ahead`] has asked for everything up to.
    looked_audio_to: Option<Frame>,
    /// The rate the control bar's speed widgets have selected, from
    /// [`crate::ui::bar::SPEEDS`].
    ///
    /// It is a property of the film object in the original too, not of the
    /// clock alone: `FUN_00422520` hands host slot `+0x134`'s answer to the
    /// `FILMOBJ::BaseLayer` constructor, and every clip that object builds
    /// carries it — `FILM::objectBase`'s `+0x54`, set by `FUN_00437e60`
    /// alongside the clip's own `[start, end)` at `+0x48`/`+0x4c`. Only the
    /// ending card reads it back here; see [`Stage::card_frames`].
    rate: f32,
    /// Whether the route module asks for the `Ex01` episode title card over
    /// this script's end roll. See
    /// [`crate::install::progress::Progress::end_roll`].
    ending_card: bool,
    /// The card, once the `[EndRoll]` has built it.
    card: Option<Card>,
    /// Whether a card has been built at all in this stage's life.
    ///
    /// The original's own latch, `FUN_0042b770`'s `this + 0x38c` — the film
    /// object's `+0x49c`, because that handler is slot 0 of the secondary
    /// vftable installed at the object's `+0x110`. Its constructor
    /// `FUN_0042fa20` zeroes it, `FUN_0042b770` sets it to 1 once the card is
    /// registered, and nothing else in the executable touches either offset
    /// (Ghidra's reference index and a raw scan of `.text` for the disp32
    /// agree). The gate it feeds is `subtitle == 0 && latch == 0` — so a
    /// second `[EndRoll]` in the same script would get a card whether the
    /// route module asked for one or not. No shipped script reaches that: the
    /// one position that answers 1 is `03/03-K2-F01`, which has exactly one
    /// `[EndRoll]`, and a fresh film object is built per script load
    /// (`FUN_00422520`, from six call sites, all of them a script name).
    /// [`Stage::reset`] leaves it alone for the same reason the original's
    /// restart does: `FUN_0042a090` clears `+0x388` and `+0x38c` on the
    /// complete object and never reaches `+0x49c`.
    card_built: bool,
    dispatch_late: usize,
}

/// The `Ex01` episode title card, laid over the start of the end roll.
///
/// `FUN_0042b770` builds it as a `FILMOBJ::ImageChar` — the class `[CreateBG]`
/// uses, `operator new(0x2d4)` then `FUN_00434270` — at the `[EndRoll]`'s own
/// start, with its top-left at `(0, 0)` (`vt[0x58]`) and z 7000 (`vt[0x70]`),
/// which is above the end roll's own `BGS` counter + 1000 and below the 7500
/// the fade layer takes. Like every clip the dispatcher builds, it is then
/// handed the film object's `+0xc`, `+0x10` and `+0x14` through `vt[0x50]`
/// (`FUN_00438130`): the stage transform — an x offset, a y offset and a
/// uniform scale that `FUN_00437fd0` applies to a layer's four corners as
/// `dst = src * scale + offset` on every frame it draws. `FUN_00421b60` sets
/// it to `(-0.5, -0.5, 1.0)` unless the display mode is the widescreen one,
/// and re-broadcasts it to every registered layer (`FUN_00427c90`) when the
/// player toggles widescreen or fullscreen. The `-0.5` is the Direct3D 9
/// half-texel rule. This engine has no counterpart member: it composes at
/// 800x450 and letterboxes that box into the window, which is where the
/// original's per-layer offset and scale land. Shiny Days only — `SCHOOLDAYS
/// HQ.exe` has no such transform. See `docs/FORMATS.md`.
struct Card {
    still: Still,
    start: Frame,
    end: Frame,
}

/// What this tick does with a held male voice line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    /// The option is back on and the window is still open: start the clip,
    /// from its beginning.
    Start,
    /// Still refused, and still worth asking again next tick.
    Hold,
    /// The window has run out; the line never plays.
    Expire,
}

/// One tick's verdict on a held line.
///
/// There is no latch on a refusal — `FUN_0044e800` leaves `+0x29` alone when
/// `GetMenVoice` says no — so the only thing that ends a held line is its
/// window closing, and the only thing that starts it is the option coming
/// back on.
fn held_verdict(at: Frame, end: Frame, men_voice: bool) -> Held {
    if at >= end {
        Held::Expire
    } else if men_voice {
        Held::Start
    } else {
        Held::Hold
    }
}

/// A male voice line the `MenVoice` option has refused so far, kept for the
/// rest of its window in case the option comes back on. See
/// [`Stage::held_voices`].
struct HeldVoice {
    path: String,
    tag: String,
    start: Frame,
    end: Frame,
}

/// A voice line that may be flapping a mouth.
struct VoiceLine {
    start: Frame,
    end: Frame,
    envelope: Envelope,
    /// The mixer/cache owns the PCM; lip sync must not prolong its lifetime.
    pending_audio: Option<Weak<AudioBuffer>>,
}

impl Stage {
    pub fn new(script: Script) -> Stage {
        Stage {
            script,
            played: None,
            started: Started::default(),
            movie: None,
            resume_movie: None,
            deferred_visual: None,
            last_preview: None,
            previewed_visual: None,
            still: None,
            still_start: Frame::ZERO,
            fade: None,
            audio_cache: HashMap::new(),
            men_voice: true,
            held_voices: Vec::new(),
            voices: BTreeMap::new(),
            mouths: BTreeMap::new(),
            video: VideoSettings::default(),
            prefetch: Prefetch::new(),
            // A prepared movie owns its compressed bytes, codec state and
            // first frame. Two workers let the next clip open while the
            // current clip is being prepared; without this, a slow WMV3 open
            // serializes the next cut and leaves the render thread waiting
            // for tens of seconds. The queue is still capped at two clips.
            // FFmpeg's WMV3 contexts and frame buffers are large on Vita's
            // 32-bit main heap. Keep only one decoder in flight there: two
            // concurrent opens were enough to corrupt the allocator while a
            // cut was starting. Desktop keeps the same single worker too;
            // parallel decode is not needed for the short look-ahead window.
            movie_prefetch: Prefetch::with_workers(1),
            looked_movie_to: None,
            looked_audio_to: None,
            rate: 1.0,
            ending_card: false,
            card: None,
            card_built: false,
            dispatch_late: 0,
        }
    }

    /// Sets the rate the control bar's speed widgets have selected.
    pub fn set_rate(&mut self, rate: f32) {
        if self.rate <= crate::playback::mixer::MUTE_ABOVE
            && rate > crate::playback::mixer::MUTE_ABOVE
        {
            // Discard work scheduled for the old timeline. The next look-ahead
            // repopulates the single audio slot from the new high-speed window.
            self.prefetch.clear();
            self.movie_prefetch.clear();
            self.voices.clear();
            self.held_voices.clear();
            self.mouths.clear();
        }
        self.rate = rate;
    }

    #[inline]
    fn suppress_media(&self) -> bool {
        cfg!(target_os = "vita") && self.rate > crate::playback::mixer::MUTE_ABOVE
    }

    /// Says whether the route module wants the `Ex01` episode title card over
    /// this script's end roll.
    pub fn set_ending_card(&mut self, on: bool) {
        self.ending_card = on;
    }

    /// How many frames the ending card is up for, at `rate`.
    ///
    /// `FUN_0042b770` asks host slot `+0x134` (`FUN_0041dac0`, the film
    /// object's own rate at the engine's `+0x594`) and compares it against two
    /// float constants: `0x2d0` frames at 24.0 (`_DAT_0048ddd0`), `0x168` at
    /// 12.0 (`_DAT_0048eda8`) and `0x90` at anything else. The engine's
    /// `+0x594` is the same value the bar's speed row stores — `FUN_00417780`
    /// and `FUN_00417870` both write `DAT_004a1b3c[index]` there out of the
    /// five-rate table [`crate::ui::bar::SPEEDS`] reads, and `FUN_0041e230`
    /// starts a run at 1.0 — so the two fast widgets hold the card for the
    /// same 1.25 seconds of wall clock the slower three give 6, 3 and 1.5.
    fn card_frames(rate: f32) -> u32 {
        if rate == 24.0 {
            0x2d0
        } else if rate == 12.0 {
            0x168
        } else {
            0x90
        }
    }

    /// Asks for movie frames at `width` x `height`, applying it to whatever is
    /// playing and to every clip this stage opens afterwards.
    ///
    /// A size the decoder will not take is reported and otherwise ignored: a
    /// movie at the wrong size is still a movie, and losing playback over it
    /// would be worse.
    pub fn set_video_size(&mut self, width: u32, height: u32) {
        #[cfg(target_os = "vita")]
        let requested = (width.saturating_add(1) / 2, height.saturating_add(1) / 2);
        #[cfg(not(target_os = "vita"))]
        let requested = (width, height);
        if self.video.size == Some(requested) {
            return;
        }
        self.video.size = Some(requested);
        if let Some(movie) = &mut self.movie {
            if let Err(err) = movie
                .decoder
                .with_decoder(|decoder| decoder.set_output_size(requested.0, requested.1))
            {
                log::warn!(
                    "{}: cannot decode at {}x{}: {err}",
                    movie.path,
                    requested.0,
                    requested.1
                );
            }
        }
    }

    /// Chooses the filter movie frames are scaled with, applying it to whatever
    /// is playing and to every clip this stage opens afterwards.
    pub fn set_video_scaler(&mut self, scaler: crate::media::VideoScaler) {
        if self.video.scaler == scaler {
            return;
        }
        self.video.scaler = scaler;
        if let Some(movie) = &mut self.movie {
            if let Err(err) = movie
                .decoder
                .with_decoder(|decoder| decoder.set_scaler(scaler))
            {
                log::warn!("{}: cannot scale with {scaler:?}: {err}", movie.path);
            }
        }
    }

    /// Chooses what movie frames are filtered with before and after the scale,
    /// and how much grain goes over the result, applying it to whatever is
    /// playing and to every clip this stage opens afterwards.
    ///
    /// Nothing here can fail: a chain libavfilter will not build is reported by
    /// the decoder and then not used. See [`VideoDecoder::set_filters`].
    pub fn set_video_filters(&mut self, before: &str, after: &str, grain: u8) {
        if (before, after, grain)
            == (
                &*self.video.filters.0,
                &*self.video.filters.1,
                self.video.grain,
            )
        {
            return;
        }
        before.clone_into(&mut self.video.filters.0);
        after.clone_into(&mut self.video.filters.1);
        self.video.grain = grain;
        if let Some(movie) = &mut self.movie {
            movie
                .decoder
                .with_decoder(|decoder| self.video.filter(decoder));
        }
    }

    /// Sets the player's `MenVoice` option, which gates male voice clips.
    ///
    /// Nothing starts here. The original asks the option afresh on the next
    /// tick rather than acting when it changes — `FUN_0043c900` polls, the
    /// Option screen only writes the member the `GetMenVoice` export reads
    /// (`FUN_10008260` widgets 10 and 11 store `+0xa8`) — so a line this turns
    /// back on begins on the following frame, out of [`Stage::seek_to`].
    pub fn set_men_voice(&mut self, on: bool) {
        self.men_voice = on;
    }

    pub fn script(&self) -> &Script {
        &self.script
    }

    pub fn length(&self) -> Frame {
        self.script.length
    }

    /// Where a control bar seek lands from `at`, or `None` when there is
    /// nothing ahead to skip to.
    ///
    /// **Two buttons ask this, not one.** `FUN_00425bf0`'s case 6 is the state
    /// the skip's `+0xfc(5)` selects, and its case 3 under code 2 — widget 3,
    /// `Skip to end of current part` — asks the same question with the same
    /// two members and lands on the same frame. They differ in what happens
    /// when the answer is `None`: the skip chases across scripts (case 7)
    /// while the end-of-part button simply ends the script. Widget 2's second
    /// press is code 2 as well, with the rewind flag, which is a third term in
    /// case 3's test and forces the "nothing ahead" branch — see
    /// [`crate::ui::bar::Seek::END_OF_SCRIPT`].
    ///
    /// The question compares the script's skip target (`FUN_004315c0`, the
    /// `[SkipFRAME]` frame) against its end (`FUN_004315a0`, the `[Next]`
    /// frame): equal means the script has no choice to skip to, and a target
    /// already behind the clock means the choice has been passed. Either way
    /// this answers `None`, and the button's other half takes over — case 7,
    /// which loads the following scripts one after another and passes over
    /// every one whose two frames also match, until it reaches one that raises
    /// a choice and plays that from its start. The engine's loop is the outer
    /// one in `main.rs`; this method is only the within-script half.
    ///
    /// Otherwise it seeks to the target **less one second** — `iVar6 -
    /// DAT_0050c468`, and `DAT_0050c468` is `0x18`, set at `0x0044a623` — so
    /// the run-up to the choice plays rather than the box appearing out of a
    /// cut. That is also why this returns a frame to seek to rather than just
    /// the choice's: landing on the choice exactly would skip the line that
    /// sets it up.
    ///
    /// A script whose `[SkipFRAME]` was never recorded has no target and this
    /// answers `None` for every frame — that is the engine's skip flag, and
    /// [`apply_skip_flag`] is where it is applied.
    pub fn skip_target(&self, at: Frame) -> Option<Frame> {
        let to = self.script.skip_to;
        if to >= self.script.length || to < at {
            return None;
        }
        Some(Frame(to.0.saturating_sub(days_script::FPS)))
    }

    /// True once the clock has passed the end of the script.
    pub fn finished(&self, at: Frame) -> bool {
        at >= self.script.length
    }

    pub fn next_dialogue_frame(&self, at: Frame) -> Option<Frame> {
        super::dialogue::next_frame(&self.script, at)
    }

    /// A player-requested clock jump replaces dialogue, while music keeps its
    /// existing channels. Never infer this from elapsed time: a render stall
    /// or fast playback may also cross several voice statements naturally.
    pub fn jump_to(&mut self, target: Frame, vfs: &Vfs, mixer: &Mixer) -> Result<()> {
        self.advance_to(target, vfs, mixer, true)
    }

    /// Advances to `target`, firing every statement that starts in between.
    ///
    /// Only forward motion is supported; a backward target restarts from the
    /// beginning, which is what the skip/replay controls need.
    pub fn seek_to(&mut self, target: Frame, vfs: &Vfs, mixer: &Mixer) -> Result<()> {
        self.advance_to(target, vfs, mixer, false)
    }

    fn advance_to(&mut self, target: Frame, vfs: &Vfs, mixer: &Mixer, manual: bool) -> Result<()> {
        let rewinding = self.played.is_some_and(|p| target < p);
        if rewinding {
            self.reset(mixer);
        }
        let manual = manual || rewinding;
        if manual {
            mixer.discard_queued_output();
            mixer.stop_dialogue();
            self.voices.clear();
            self.held_voices.clear();
            log::info!("{}: manual dialogue seek to {}", self.script.name, target);
        }

        let after = self.played.unwrap_or(Frame::ZERO);
        let first = self.played.is_none();
        if first || target.0 / days_script::FPS != after.0 / days_script::FPS {
            mixer.log_audio_health();
        }
        if first {
            mixer.begin_voice_timeline();
        }
        mixer.sync_voice_timeline(audio_frame(target));

        // Collected first so the borrow of `self.script` ends before dispatch.
        let due: Vec<_> = super::dialogue::due_events(&self.script, self.played, target, manual)
            .cloned()
            .collect();

        self.started = Started::default();
        if !self.suppress_media() {
            if let Some((command, start, end)) = self.deferred_visual.take() {
                self.drop_background();
                if let Err(err) = self.dispatch(&command, start, end, vfs, mixer) {
                    log::warn!("restoring visual after fast-forward: {err:#}");
                }
                self.previewed_visual = None;
            }
        }
        for event in due {
            let began = Instant::now();
            self.dispatch_late = target.0.saturating_sub(event.start.0) as usize;
            if matches!(event.command, Command::PlayBgm { .. }) {
                // Do not open an obsolete BGM on a seek past its window.
                if event.end <= target {
                    continue;
                }
                // Adjacent same-track windows continue; a real gap restarts.
                if event.start.0 > 0
                    && super::audio_windows::bgm_at(&self.script, Frame(event.start.0 - 1))
                        .is_none()
                {
                    mixer.stop_bgm();
                }
            }
            if let Err(err) = self.dispatch(&event.command, event.start, event.end, vfs, mixer) {
                // A missing asset must not end playback: 166 voice references in
                // the retail scripts point at clips that were never recorded.
                log::warn!("{}: {err:#}", self.script.name);
            }
            self.started.add(began.elapsed(), &event.command);
        }
        // The most recently started event owns each channel. Expiry must
        // also run on clock jumps and must not resurrect older overlaps.
        if super::audio_windows::bgm_at(&self.script, target).is_none() {
            mixer.stop_bgm();
        }
        for slot in 0..crate::playback::mixer::SE_SLOTS as u8 {
            if !super::audio_windows::se_active(&self.script, slot, target) {
                mixer.stop_se(slot);
            }
        }
        self.dispatch_late = 0;

        // During fast-forward, open only the newest visual event and cap
        // scene changes at four per second. The active movie keeps decoding
        // between these opens, rather than becoming a three-second thumbnail.
        let now = Instant::now();
        if self.suppress_media() {
            if let Some((command, start, end)) =
                self.deferred_visual.clone().filter(|(_, start, _)| {
                    preview_due(self.last_preview, self.previewed_visual, *start, now)
                })
            {
                self.last_preview = Some(now);
                self.previewed_visual = Some(start);
                self.card = None;
                let rate = self.rate;
                self.rate = 1.0;
                let result = self.dispatch(&command, start, end, vfs, mixer);
                self.rate = rate;
                if let Err(err) = result {
                    log::warn!("fast-forward preview failed: {err:#}");
                } else if let Some(movie) = &mut self.movie {
                    movie.decoder.request(0, false);
                }
            }
        }

        // Then the male lines a closed `MenVoice` has been refusing, which the
        // original re-offers on every tick rather than on the statement.
        self.release_held_voices(target, vfs, mixer);

        // Whatever was got ready for a statement this pass has passed and that
        // it did not collect, nothing will.
        self.prefetch.forget_until(target);
        self.movie_prefetch.forget_until(target);
        #[cfg(target_os = "vita")]
        {
            // Voice and SE buffers are cached for repeat playback on desktop,
            // but a long route can reference thousands of one-shot clips.
            // Once the mixer is the only remaining owner, release the PCM so
            // later WMV/still allocations do not exhaust Vita's heap.
            self.audio_cache
                .retain(|_, buffer| Arc::strong_count(buffer) > 1);
        }
        if self.movie.is_none() {
            if let Some((start, path)) = self.resume_movie.take() {
                if target >= start {
                    match open_movie(vfs, &path, &self.video) {
                        Ok(decoder) => {
                            log::info!(
                                "resuming movie {path} after menu at script frame {}",
                                target.0
                            );
                            self.movie = Some(Movie {
                                decoder: VideoWorker::new(decoder),
                                start,
                                next_index: 0,
                                last_seek: None,
                                current: None,
                                placeholder: None,
                                cut_started: Instant::now(),
                                last_sync_report: Instant::now(),
                                #[cfg(target_os = "vita")]
                                last_picture_at: None,
                                #[cfg(target_os = "vita")]
                                peak_picture_hold: Duration::ZERO,
                                path,
                            });
                        }
                        Err(err) => log::warn!("resuming movie after menu failed: {err:#}"),
                    }
                }
            }
        }
        self.played = Some(target);
        Ok(())
    }

    /// What the last [`Stage::seek_to`] spent starting statements, for
    /// [`crate::playback::profile`]. Starting one can mean reading a movie out
    /// of the packs and opening it, or decoding a sound's head, on the thread
    /// that draws — or, for one [`Stage::look_ahead`] got ready in time, only
    /// collecting it.
    pub fn started(&self) -> &Started {
        &self.started
    }

    /// Offers every held male voice line again, and forgets the ones whose
    /// window has run out.
    ///
    /// One tick of `FUN_0043c900`'s walk over the live voice list: an object
    /// that has not latched is passed to `FUN_0044e8d0` again, which reaches
    /// `FUN_0044e800` and re-asks `GetMenVoice`. A line released late still
    /// starts at the top of its clip — `FUN_0044e800` plays it from the
    /// beginning — so the mouth it drives runs from the frame it actually
    /// started, not from the statement's.
    fn release_held_voices(&mut self, at: Frame, vfs: &Vfs, mixer: &Mixer) {
        if self.held_voices.is_empty() {
            return;
        }
        let held = std::mem::take(&mut self.held_voices);
        for line in held {
            match held_verdict(at, line.end, self.men_voice) {
                Held::Expire => continue,
                Held::Hold => self.held_voices.push(line),
                Held::Start => {
                    let span = line.end.0.saturating_sub(line.start.0);
                    let end = Frame(at.0.saturating_add(span));
                    if let Err(err) = self.start_voice(&line.path, &line.tag, at, end, vfs, mixer) {
                        log::warn!("{}: {err:#}", self.script.name);
                    }
                }
            }
        }
    }

    fn reset(&mut self, mixer: &Mixer) {
        mixer.stop_all();
        self.movie = None;
        self.deferred_visual = None;
        self.last_preview = None;
        self.previewed_visual = None;
        self.still = None;
        self.card = None;
        // `stop_all` drops the mixer owners; release the stage cache too so a
        // new route can allocate its BGM and first voice on Vita.
        self.audio_cache.clear();
        self.fade = None;
        self.played = None;
        self.voices.clear();
        self.held_voices.clear();
        self.mouths.clear();
        self.prefetch.clear();
        self.movie_prefetch.clear();
        self.looked_movie_to = None;
        self.looked_audio_to = None;
    }

    /// Releases speculative media before a system menu is opened over the
    /// film. The menu can load a large texture table while the paused stage
    /// still owns decoded audio and prepared movie blobs; on Vita that peak
    /// can exhaust the main heap even though playback is not advancing.
    pub fn trim_for_menu(&mut self) {
        if let Some(movie) = self.movie.take() {
            self.resume_movie = Some((movie.start, movie.path));
        }
        self.trim_speculative_media();
    }

    pub fn trim_speculative_media(&mut self) {
        self.audio_cache
            .retain(|_, buffer| Arc::strong_count(buffer) > 1);
        self.prefetch.clear();
        self.movie_prefetch.clear();
    }

    /// Starts a voice clip: the tail of `FUN_0044e800`, past the `MenVoice`
    /// question. `start` and `end` are the window the mouth is driven over,
    /// which is the statement's for a line that starts on time.
    fn start_voice(
        &mut self,
        path: &str,
        tag: &str,
        start: Frame,
        end: Frame,
        vfs: &Vfs,
        mixer: &Mixer,
    ) -> Result<()> {
        let prepare = Instant::now();
        if self.suppress_media() {
            return Ok(());
        }
        let buffer = self.audio_by_path(vfs, path)?;
        let audio_ready = prepare.elapsed();
        let mouth_start = Instant::now();
        if !tag.is_empty() {
            self.voices.insert(
                tag.to_string(),
                VoiceLine {
                    start,
                    end,
                    envelope: Envelope::from_available(&buffer),
                    pending_audio: Some(Arc::downgrade(&buffer)),
                },
            );
            self.load_mouth(vfs, tag);
        }
        let mouth_ready = mouth_start.elapsed();
        if prepare.elapsed() >= Duration::from_millis(8) {
            log::info!(
                "voice prepare {path}: audio/head={:.1}ms envelope/mouth={:.1}ms complete={}",
                audio_ready.as_secs_f64() * 1000.0,
                mouth_ready.as_secs_f64() * 1000.0,
                buffer.is_complete()
            );
        }
        mixer.play_voice_window(
            buffer,
            audio_frame(start),
            audio_frame(Frame(
                start
                    .0
                    .saturating_add(self.dispatch_late.min(u32::MAX as usize) as u32),
            )),
            Some(audio_frame(end)),
        );
        Ok(())
    }

    fn dispatch(
        &mut self,
        command: &Command,
        start: Frame,
        end: Frame,
        vfs: &Vfs,
        mixer: &Mixer,
    ) -> Result<()> {
        match command {
            Command::PlayMovie { path, looping } => {
                if self.suppress_media() {
                    self.deferred_visual = Some((command.clone(), start, end));
                    // Keep the last decoded frame visible while the script
                    // clock advances. Opening every crossed WMV would
                    // recreate the memory spike this mode is meant to avoid.
                    log::debug!("skipping movie {path} at high playback rate");
                    return Ok(());
                }
                if *looping {
                    // No retail statement sets this; flag it if one ever does.
                    log::warn!("[PlayMovie] {path} requests looping, which is unimplemented");
                }
                self.start_movie(vfs, start, path)?;
                // A movie covers the whole frame, so the still under it is
                // done. Keep the still when the platform has no WMV decoder;
                // this lets the script, text, and separate audio continue.
                if self.movie.is_some() {
                    // Keep a still until the first real movie picture arrives.
                    self.mouths.clear();
                }
            }
            Command::CreateBg { kind, path } => {
                if self.suppress_media() {
                    self.deferred_visual = Some((command.clone(), start, end));
                    // Freeze the previous background. It is already decoded
                    // and costs no additional Vita heap while fast-forwarding.
                    log::debug!("skipping background {path} at high playback rate");
                    return Ok(());
                }
                if kind != "BGS" {
                    log::warn!("[CreateBG] unknown kind {kind:?} for {path}");
                }
                let key = Item::Still(start.0, path.clone());
                let waited = Instant::now();
                let prepared = match self.movie_prefetch.take_wait(&key) {
                    Some(Prepared::Still(still)) => still?,
                    _ => None,
                };
                let hit = prepared.is_some();
                self.still = Some(match prepared {
                    Some(still) => still,
                    None => load_still(vfs, path)?,
                });
                self.still_start = start;
                log::info!(
                    "still cut {path}: prepared={hit} wait={:.1}ms",
                    waited.elapsed().as_secs_f64() * 1000.0
                );
                self.movie = None;
                // The overlays belong to the background, so a new one starts
                // with none loaded — and then picks up every line still
                // speaking, which is what lets a mouth carry across a
                // background change mid-sentence (`FUN_00438de0`'s
                // `[CreateBG]` arm).
                self.mouths.clear();
                let speaking: Vec<String> = self
                    .voices
                    .iter()
                    .filter(|(_, v)| start >= v.start && start < v.end)
                    .map(|(tag, _)| tag.clone())
                    .collect();
                for tag in speaking {
                    self.load_mouth(vfs, &tag);
                }
            }
            Command::PlayBgm { path } => {
                let bgm = vfs
                    .resolve_bgm(path)
                    .with_context(|| format!("resolving BGM {path}"))?;
                let key = bgm_key(vfs, path).expect("resolved BGM key");
                if mixer.bgm_is_playing(&key) {
                    return Ok(());
                }
                let intro = match bgm.intro {
                    Some(h) if Some(h) != Some(bgm.looped) => {
                        Some(self.bgm_audio(vfs, h, start, false)?)
                    }
                    _ => None,
                };
                let looped = self.bgm_audio(vfs, bgm.looped, start, true)?;
                mixer.play_bgm_named(key, intro, looped);
            }
            // Not a BGM stream. `[EndBGM]` opens its sound with
            // `FUN_00442bf0(obj, path, NULL, 0)` — no `_int`/`_loop` pair, no
            // looping — and stores it in the ninth sound slot, so it is a
            // one-shot on the sound-effect volume. See [`mixer::END_BGM_SLOT`].
            Command::EndBgm { path } => {
                let buffer = self.audio_by_path(vfs, path)?;
                mixer.play_se_late(
                    crate::playback::mixer::END_BGM_SLOT,
                    buffer,
                    audio_frame(Frame(self.dispatch_late.min(u32::MAX as usize) as u32)) as usize,
                );
            }
            Command::PlaySe { slot, path } => {
                let handle = vfs
                    .resolve_as(path, "ogg")
                    .with_context(|| format!("resolving audio {path}"))?;
                let buffer =
                    if cfg!(target_os = "vita") && vfs.entry(handle).decoded_len() >= 512 * 1024 {
                        let ticket = Item::OneShot(start.0, vfs.entry(handle).name.clone());
                        match self.prefetch.take_wait(&ticket) {
                            Some(Prepared::Sound(prepared)) => prepared?,
                            _ => crate::media::audio::decode_audio_one_shot_at_rate(
                                vfs.read(handle)?,
                                self.rate,
                            )?,
                        }
                    } else {
                        self.audio(vfs, handle)?
                    };
                mixer.play_se_late(
                    *slot,
                    buffer,
                    audio_frame(Frame(self.dispatch_late.min(u32::MAX as usize) as u32)) as usize,
                );
            }
            Command::PlayVoice {
                path,
                men_voice,
                tag,
            } => {
                if self.suppress_media() {
                    return Ok(());
                }
                // `FUN_0044e800` asks the menu DLL's `GetMenVoice` export and
                // returns without playing when the option is off — and without
                // latching, so the clip is held rather than dropped and every
                // later tick of its window offers it again. See
                // [`Stage::held_voices`].
                if *men_voice && !self.men_voice {
                    log::debug!("{path}: male line held, MenVoice is off");
                    self.held_voices.push(HeldVoice {
                        path: path.clone(),
                        tag: tag.clone(),
                        start,
                        end,
                    });
                    return Ok(());
                }
                self.start_voice(path, tag, start, end, vfs, mixer)?;
            }
            Command::BlackFade(direction) => {
                self.fade = Some(FadeState {
                    colour: [0, 0, 0],
                    start,
                    end,
                    direction: *direction,
                });
            }
            Command::WhiteFade(direction) => {
                self.fade = Some(FadeState {
                    colour: [255, 255, 255],
                    start,
                    end,
                    direction: *direction,
                });
            }
            Command::EndRoll { path } => {
                if self.suppress_media() {
                    self.deferred_visual = Some((command.clone(), start, end));
                    // Restore this visual when normal playback resumes.
                    log::debug!("skipping end roll {path} at high playback rate");
                    return Ok(());
                }
                self.start_movie(vfs, start, path)?;
                // The card is built from the same string the movie was opened
                // from -- `FUN_0041a300` inserts `L"Ex01/"` at position 0 of
                // it, after `_CheckEndRollSelect@8`'s letter has already been
                // substituted -- so it follows whichever of a pair plays.
                if self.ending_card || self.card_built {
                    let card = format!("Ex01/{path}");
                    match load_still(vfs, &card) {
                        Ok(still) => {
                            let frames = Self::card_frames(self.rate);
                            log::info!("the ending card {card} is up for {frames} frames");
                            self.card = Some(Card {
                                still,
                                start,
                                end: Frame(start.0.saturating_add(frames)),
                            });
                            self.card_built = true;
                        }
                        // `FUN_0042b770` logs `CreateError File "%s"` and
                        // drops the clip; the end roll still plays.
                        Err(err) => log::warn!("{err:#}"),
                    }
                }
            }
            // Text and choices are read out of the script by `visual_at` rather
            // than latched here, so seeking lands mid-line correctly.
            Command::PrintText { .. } | Command::SetSelect { .. } => {}
            // Peripheral control; no hardware, nothing to do.
            Command::MoveSom { .. } => {}
            Command::SkipFrame | Command::Next => {}
        }
        Ok(())
    }

    /// Drops the background and everything loaded onto it.
    ///
    /// The mouth overlays are part of the background object, not a layer over
    /// it: `FUN_004453e0` fills the `FILMOBJ::ImageChar`'s own slots, so
    /// destroying the background destroys them. `FILMOBJ::MovieChar` carries
    /// ten slots of its own at `+0xe4` and nothing in the retail install fills
    /// those — no `MovieNN` pack holds a single `.A`/`.B`/`.C` overlay — so a
    /// movie has no mouths, rather than inheriting the last background's.
    ///
    /// Keeping them is what stamped the previous background's mouth over the
    /// movie, in the same place on every frame of it. 483 of the shipped
    /// scripts start a movie while a tagged line is still speaking, so it was
    /// not a corner.
    fn drop_background(&mut self) {
        self.still = None;
        self.mouths.clear();
    }

    /// Loads the mouth set for `tag` on the current background, once.
    fn load_mouth(&mut self, vfs: &Vfs, tag: &str) {
        let Some(still) = &self.still else { return };
        if self.mouths.contains_key(tag) {
            return;
        }
        let mouth = match Mouth::load(
            vfs,
            &still.path,
            (still.width, still.height),
            &still.rgba,
            tag,
        ) {
            Ok(mouth) => mouth,
            Err(err) => {
                log::warn!("loading {tag} mouth for {}: {err:#}", still.path);
                None
            }
        };
        self.mouths.insert(tag.to_string(), mouth);
    }

    fn audio(
        &mut self,
        vfs: &Vfs,
        handle: crate::install::vfs::Handle,
    ) -> Result<Arc<AudioBuffer>> {
        let key = vfs.entry(handle).name.clone();
        // Vita has a 282 MiB process budget and cannot afford a route-wide
        // decoded sound cache. Keep the Arc only in the mixer channel that is
        // currently playing it; the next statement can decode it again after
        // the previous channel has released its buffer.
        #[cfg(target_os = "vita")]
        {
            return match self.prefetch.take_wait(&Item::Sound(key.clone())) {
                Some(Prepared::Sound(prepared)) => Ok(prepared?),
                _ => decode_sound(vfs, handle, &key),
            };
        }
        if let Some(cached) = self.audio_cache.get(&key) {
            return Ok(cached.clone());
        }
        let buffer = match self.prefetch.take(&Item::Sound(key.clone())) {
            Some(Prepared::Sound(prepared)) => prepared?,
            _ => decode_sound(vfs, handle, &key)?,
        };
        self.audio_cache.insert(key, buffer.clone());
        Ok(buffer)
    }

    /// Starts the movie a `[PlayMovie]` or `[EndRoll]` at `start` plays: the
    /// one [`Stage::look_ahead`] got ready if it did, and otherwise opened
    /// here and now.
    fn start_movie(&mut self, vfs: &Vfs, start: Frame, path: &str) -> Result<()> {
        let cut_started = Instant::now();
        // Release the previous clip before opening or taking the next one.
        // Keeping both clips alive across a cut briefly doubles the compressed
        // WMV and decoder working memory, which is enough to exhaust the Vita
        // main heap on the larger scene packs.
        let placeholder = self.movie.take().and_then(|mut previous| {
            #[cfg(target_os = "vita")]
            if self.rate >= 2.0 {
                previous.log_decode_probe(
                    self.rate,
                    u64::from(start.0.saturating_sub(previous.start.0)),
                    cut_started,
                );
            }
            previous
                .current
                .take()
                .map(|frame| (previous.path, frame))
                .or(previous.placeholder.take())
        });
        let stopped = cut_started.elapsed();
        if stopped >= Duration::from_millis(33) {
            log::info!(
                "movie previous worker stop before {path}: {:.1}ms",
                stopped.as_secs_f64() * 1000.0
            );
        }
        let key = Item::Movie(start.0, path.to_string());
        let was_queued = self.movie_prefetch.contains(&key);
        let wait_started = Instant::now();
        let prepared = match self.movie_prefetch.take_wait(&key) {
            Some(Prepared::MovieBytes(bytes)) => {
                let mut decoder = VideoDecoder::open(bytes?)
                    .with_context(|| format!("opening prefetched movie {path}"))?;
                self.video.apply(&mut decoder, path);
                Some(OpenMovie {
                    decoder,
                    first: None,
                    settings: self.video.clone(),
                })
            }
            Some(Prepared::MovieStream(reader)) => {
                let mut decoder = VideoDecoder::open_prepared_stream(reader?)
                    .with_context(|| format!("opening pre-read movie stream {path}"))?;
                self.video.apply(&mut decoder, path);
                Some(OpenMovie {
                    decoder,
                    first: None,
                    settings: self.video.clone(),
                })
            }
            Some(Prepared::Movie(prepared)) => match *prepared {
                Ok(open) if open.settings == self.video => Some(open),
                Ok(_) => {
                    log::debug!("{path}: the video settings changed while it was opened ahead");
                    None
                }
                Err(err) => return Err(err),
            },
            _ => None,
        };
        let waited = wait_started.elapsed();
        if was_queued && waited >= Duration::from_millis(100) {
            log::info!(
                "movie prefetch wait {path} at script frame {}: {:.1}ms result={}",
                start.0,
                waited.as_secs_f64() * 1000.0,
                prepared.is_some(),
            );
        }
        let prefetched = prepared.is_some();
        let (decoder, current) = match prepared {
            Some(open) => (open.decoder, open.first),
            None => (open_movie(vfs, path, &self.video)?, None),
        };
        log::info!(
            "starting movie {path} at script frame {}; source={}",
            start.0,
            if prefetched {
                "prefetch"
            } else {
                "playback thread"
            },
        );
        self.movie = Some(Movie {
            decoder: VideoWorker::new(decoder),
            start,
            next_index: current.as_ref().map_or(0, |frame| frame.index + 1),
            last_seek: None,
            #[cfg(target_os = "vita")]
            last_picture_at: current.as_ref().map(|_| Instant::now()),
            #[cfg(target_os = "vita")]
            peak_picture_hold: Duration::ZERO,
            current,
            placeholder,
            cut_started,
            last_sync_report: cut_started,
            path: path.to_string(),
        });
        Ok(())
    }

    /// Gets upcoming movies and sounds ready on worker threads, so the pass
    /// their statements fire on only has to collect them.
    ///
    /// The playback loop calls this after [`Stage::seek_to`]; nothing else
    /// needs to, because a statement nobody looked ahead for is started the way
    /// it always was. What it moves off the thread that draws is the pack read
    /// and everything after it — a movie's open and first frame, a sound's
    /// head. Packs are opened at mount and read with ordinary seekable file I/O.
    /// See [`crate::playback::prefetch`].
    pub fn look_ahead(&mut self, at: Frame, vfs: &Arc<Vfs>) {
        // Vita permits one audio preparation and no speculative WMV decoder.
        // Keep bounded audio look-ahead at high speed, while deferring movies
        // to the active decoder so audio output does not stall the picture.
        #[cfg(target_os = "vita")]
        self.audio_cache
            .retain(|_, buffer| Arc::strong_count(buffer) > 1);
        // Movies are scanned on every tick. The queue is deliberately bounded
        // because a prepared movie owns its complete WMV blob; scanning again
        // after each cut fills the slot that just became free without losing a
        // statement that was beyond the bound on an earlier scan.
        let first_audio_window = cfg!(target_os = "vita") || self.looked_audio_to.is_none();
        let audio_from = if cfg!(target_os = "vita") {
            // A bounded queue may reject later items in this horizon. Rescan
            // them after its single slot is collected instead of skipping them
            // forever with the desktop look-ahead cursor.
            Frame(at.0.saturating_sub(1))
        } else {
            self.looked_audio_to
                .map_or(Frame(at.0.saturating_sub(1)), |to| to.max(at))
        };
        let audio_until = Frame(at.0.saturating_add(AUDIO_LOOKAHEAD));
        if audio_until <= audio_from {
            // Audio has its own, shorter cursor; movies still need a scan.
            if !self.suppress_media() {
                self.queue_movies(at, vfs);
            }
            return;
        }
        self.looked_audio_to = Some(audio_until);
        // Borrow one event only until its handles have been resolved. Cloning
        // the entire timeline here copied every dialogue/path string per tick.
        for index in 0..self.script.events.len() {
            let event = &self.script.events[index];
            let due = event.start;
            if !(((first_audio_window && due >= at) || due > audio_from) && due <= audio_until) {
                continue;
            }
            let handles = match &event.command {
                Command::PlayVoice { .. } if self.suppress_media() => continue,
                Command::PlaySe { path, .. }
                | Command::EndBgm { path }
                | Command::PlayVoice { path, .. } => [vfs.resolve_as(path, "ogg"), None],
                Command::PlayBgm { path } => {
                    #[cfg(target_os = "vita")]
                    {
                        if let Some(bgm) = vfs.resolve_bgm(path) {
                            if let Some(intro) = bgm.intro.filter(|h| *h != bgm.looped) {
                                self.prefetch_bgm(vfs, due, intro, false);
                            }
                            self.prefetch_bgm(vfs, due, bgm.looped, true);
                        }
                        continue;
                    }
                    #[cfg(not(target_os = "vita"))]
                    vfs.resolve_bgm(path)
                        .map_or([None, None], |bgm| [bgm.intro, Some(bgm.looped)])
                }
                _ => continue,
            };
            for handle in handles {
                let bounded = cfg!(target_os = "vita")
                    && matches!(&self.script.events[index].command, Command::PlaySe { .. })
                    && handle.is_some_and(|h| vfs.entry(h).decoded_len() >= 512 * 1024);
                self.prefetch_sound(vfs, due, handle, bounded);
            }
        }
        if !self.suppress_media() {
            self.queue_movies(at, vfs);
        }
    }

    /// Fills the bounded movie queue with the nearest two upcoming clips.
    fn queue_movies(&mut self, at: Frame, vfs: &Arc<Vfs>) {
        // Existing 6 MiB speculative budget is divided into 4 MiB for one
        // upcoming visual and <=2 MiB for the active decoder's output queue.
        // No second WMV codec or additional GPU texture is allocated.
        #[cfg(target_os = "vita")]
        {
            if self.movie_prefetch.len() >= 1 {
                return;
            }
            let horizon = (MOVIE_LOOKAHEAD as f32 * self.rate.clamp(1.0, 4.0)).ceil() as u32;
            let until = Frame(at.0.saturating_add(horizon));
            let next = self
                .script
                .events
                .iter()
                .filter_map(|event| {
                    if event.start <= at || event.start > until {
                        return None;
                    }
                    match &event.command {
                        Command::PlayMovie { path, .. }
                        | Command::EndRoll { path }
                        | Command::CreateBg { path, .. } => Some((
                            event.start,
                            path,
                            matches!(event.command, Command::CreateBg { .. }),
                        )),
                        _ => None,
                    }
                })
                .min_by_key(|(due, _, _)| *due);
            if let Some((due, path, still)) = next {
                if still {
                    if let Some(handle) = vfs.resolve_as(path, "png") {
                        if vfs.entry(handle).decoded_len() <= MOVIE_PREFETCH_BYTES {
                            let (vfs, path) = (vfs.clone(), path.clone());
                            self.movie_prefetch.request(
                                Item::Still(due.0, path.clone()),
                                due,
                                move || {
                                    Prepared::Still(load_still_bounded(
                                        &vfs,
                                        &path,
                                        Some(MOVIE_PREFETCH_BYTES as usize),
                                    ))
                                },
                            );
                        }
                    }
                    return;
                }
                if let Some(handle) = vfs.resolve_as(path, "wmv") {
                    let entry = vfs.entry(handle);
                    if !entry.is_compressed() && entry.decoded_len() <= MOVIE_PREFETCH_BYTES {
                        let (vfs, path) = (vfs.clone(), path.clone());
                        self.movie_prefetch
                            .request(Item::Movie(due.0, path), due, move || {
                                Prepared::MovieBytes(vfs.read(handle).map_err(anyhow::Error::from))
                            });
                    } else if !entry.is_compressed()
                        && std::env::var("DAYSENGINE_MEDIA_STREAM").as_deref() != Ok("0")
                    {
                        if let Some(source) = vfs.reader(handle) {
                            let path = path.clone();
                            self.movie_prefetch.request(
                                Item::Movie(due.0, path.clone()),
                                due,
                                move || {
                                    Prepared::MovieStream((|| {
                                        let mut reader = crate::media::read_ahead::ReadAhead::new(
                                            Box::new(source),
                                            1024 * 1024,
                                        )?;
                                        reader.warm()?;
                                        log::info!(
                                            "prepared movie stream {path}: windows<=2MiB; no codec"
                                        );
                                        Ok(reader)
                                    })())
                                },
                            );
                        }
                    }
                }
            }
            return;
        }
        let until = Frame(at.0.saturating_add(MOVIE_LOOKAHEAD));
        for event in &self.script.events {
            let movie_limit = if cfg!(target_os = "vita") { 1 } else { 2 };
            if self.movie_prefetch.len() >= movie_limit {
                break;
            }
            let (path, due) = match &event.command {
                Command::PlayMovie { path, .. } | Command::EndRoll { path }
                    if event.start >= at && event.start <= until =>
                {
                    (path, event.start)
                }
                _ => continue,
            };
            if self
                .movie
                .as_ref()
                .is_some_and(|movie| movie.start == due && movie.path == *path)
            {
                continue;
            }
            if self
                .movie_prefetch
                .contains(&Item::Movie(due.0, path.clone()))
            {
                continue;
            }
            let (vfs, path, settings) = (vfs.clone(), path.clone(), self.video.clone());
            self.movie_prefetch
                .request(Item::Movie(due.0, path.clone()), due, move || {
                    Prepared::Movie(Box::new(prepare_movie(&vfs, &path, settings)))
                });
        }
    }

    fn bgm_audio(
        &mut self,
        vfs: &Vfs,
        handle: crate::install::vfs::Handle,
        due: Frame,
        looping: bool,
    ) -> Result<Arc<AudioBuffer>> {
        #[cfg(target_os = "vita")]
        {
            let ticket = Item::Bgm(due.0, vfs.entry(handle).name.clone(), looping);
            return match self.prefetch.take_wait(&ticket) {
                Some(Prepared::Sound(sound)) => sound,
                _ => Ok(crate::media::audio::decode_audio_bgm_at_rate(
                    vfs.read(handle)?,
                    looping,
                    self.rate,
                )?),
            };
        }
        #[cfg(not(target_os = "vita"))]
        {
            let _ = (due, looping);
            self.audio(vfs, handle)
        }
    }

    #[cfg(target_os = "vita")]
    fn prefetch_bgm(
        &mut self,
        vfs: &Arc<Vfs>,
        due: Frame,
        handle: crate::install::vfs::Handle,
        looping: bool,
    ) {
        if self.prefetch.len() >= 1 {
            return;
        }
        let ticket = Item::Bgm(due.0, vfs.entry(handle).name.clone(), looping);
        if self.prefetch.contains(&ticket) {
            return;
        }
        let rate = self.rate;
        let vfs = vfs.clone();
        self.prefetch.request(ticket, due, move || {
            Prepared::Sound((|| {
                Ok(crate::media::audio::decode_audio_bgm_at_rate(
                    vfs.read(handle)?,
                    looping,
                    rate,
                )?)
            })())
        });
    }

    /// Queues one sound handle if it is present and not already cached.
    fn prefetch_sound(
        &mut self,
        vfs: &Arc<Vfs>,
        due: Frame,
        handle: Option<crate::install::vfs::Handle>,
        bounded: bool,
    ) {
        let Some(handle) = handle else { return };
        let key = vfs.entry(handle).name.clone();
        #[cfg(target_os = "vita")]
        if self.prefetch.len() >= 1 {
            return;
        }
        let ticket = if bounded {
            Item::OneShot(due.0, key.clone())
        } else {
            Item::Sound(key.clone())
        };
        if self.prefetch.contains(&ticket) {
            return;
        }
        if self.audio_cache.contains_key(&key) {
            return;
        }
        let (vfs, name) = (vfs.clone(), key.clone());
        let rate = self.rate;
        self.prefetch.request(ticket, due, move || {
            Prepared::Sound(if bounded {
                vfs.read(handle)
                    .map_err(anyhow::Error::from)
                    .and_then(|bytes| {
                        crate::media::audio::decode_audio_one_shot_at_rate(bytes, rate)
                            .map_err(anyhow::Error::from)
                    })
            } else {
                decode_sound(&vfs, handle, &name)
            })
        });
    }

    fn audio_by_path(&mut self, vfs: &Vfs, path: &str) -> Result<Arc<AudioBuffer>> {
        let handle = vfs
            .resolve_as(path, "ogg")
            .with_context(|| format!("resolving audio {path}"))?;
        self.audio(vfs, handle)
    }

    /// Decodes forward so the movie shows the right frame for `at`, then reports
    /// everything that should be drawn.
    pub fn visual_at(&mut self, at: Frame) -> Visual<'_> {
        for voice in self
            .voices
            .values_mut()
            .filter(|v| at >= v.start && at < v.end)
        {
            if let Some(pending) = &voice.pending_audio {
                let finished = pending
                    .upgrade()
                    .is_none_or(|audio| voice.envelope.update_available(&audio));
                if finished {
                    voice.pending_audio = None;
                }
            }
        }
        let mut decoded = Timings::default();
        let mut first_picture_ready = false;
        let high_speed = self.suppress_media();
        if !high_speed || self.movie.is_some() {
            if let Some(movie) = &mut self.movie {
                let wanted = u64::from(at.0.saturating_sub(movie.start.0));
                // Promote prepared pictures before polling, but keep their
                // deadlines tied to the script/audio clock, including pauses.
                let gap = wanted.saturating_sub(movie.next_index);
                let now = Instant::now();
                let seek = !(cfg!(target_os = "vita") && self.rate == 4.0)
                    && movie_seek_due(gap, high_speed, movie.last_seek, now);
                if seek {
                    movie.last_seek = Some(now);
                }
                if cfg!(target_os = "vita") {
                    movie.decoder.request_buffered(wanted, seek, self.rate);
                } else if movie.next_index <= wanted {
                    movie.decoder.request_at_rate(wanted, seek, 1.0);
                }
                if let Some(result) = movie.decoder.take() {
                    match result {
                        Ok((frame, timings)) => {
                            if movie
                                .current
                                .as_ref()
                                .is_none_or(|current| frame.index > current.index)
                            {
                                if movie.current.is_none() {
                                    log::info!("movie first picture {}: cut-to-picture={:.1}ms shown={} wanted={}",
                                        movie.path, movie.cut_started.elapsed().as_secs_f64() * 1000.0,
                                        frame.index, at.0.saturating_sub(movie.start.0));
                                }
                                movie.next_index = frame.index + 1;
                                #[cfg(target_os = "vita")]
                                {
                                    let now = Instant::now();
                                    let last = movie.last_picture_at.replace(now);
                                    movie.peak_picture_hold = movie.peak_picture_hold.max(
                                        now.duration_since(last.unwrap_or(movie.cut_started)),
                                    );
                                }
                                if let Some(previous) = movie.current.replace(frame) {
                                    movie.decoder.recycle(previous);
                                }
                                movie.placeholder = None;
                                first_picture_ready = true;
                            } else {
                                movie.decoder.recycle(frame);
                            }
                            decoded = timings;
                        }
                        Err(error) => log::warn!("decoding {}: {error}", movie.path),
                    }
                }
                if self.rate >= 2.0 && movie.last_sync_report.elapsed() >= Duration::from_secs(1) {
                    movie.last_sync_report = Instant::now();
                    #[cfg(target_os = "vita")]
                    movie.log_decode_probe(self.rate, wanted, movie.last_sync_report);
                    let shown = movie.current.as_ref().map(|frame| frame.index);
                    log::info!(
                        "movie sync {}: rate={} wanted={} shown={:?} lag_frames={:?} future={:?}",
                        movie.path,
                        self.rate,
                        wanted,
                        shown,
                        shown.map(|shown| wanted.saturating_sub(shown)),
                        movie.decoder.future_index()
                    );
                }
            }
        }

        if first_picture_ready {
            self.drop_background();
        }

        let movie = self.movie.as_ref().and_then(|m| {
            m.current
                .as_ref()
                .map(|frame| (m.path.as_str(), frame))
                .or_else(|| {
                    m.placeholder
                        .as_ref()
                        .map(|(path, frame)| (path.as_str(), frame))
                })
        });
        let mut visual = Visual {
            movie: movie.map(|(_, frame)| frame),
            movie_id: movie.map(|(path, frame)| (path, frame.index)),
            decoded,
            still: self.still.as_ref(),
            card: self
                .card
                .as_ref()
                .filter(|c| at >= c.start && at < c.end)
                .map(|c| &c.still),
            fade: self
                .fade
                .as_ref()
                .filter(|f| at < f.end)
                .map(|f| (f.colour, f.opacity(at))),
            ..Default::default()
        };

        visual.mouths = self
            .voices
            .iter()
            .filter(|(_, v)| at >= v.start && at < v.end)
            .filter_map(|(tag, v)| {
                let mouth = self.mouths.get(tag)?.as_ref()?;
                let phase = lipsync::image_index(&v.envelope, v.start, self.still_start, at)?;
                Some((mouth, phase))
            })
            .collect();

        for event in self.script.events.iter().filter(|e| e.is_active_at(at)) {
            match &event.command {
                Command::PrintText { speaker, text } => {
                    visual.text = Some((speaker.as_str(), text.as_str()));
                    visual.text_id = Some(event.start);
                }
                Command::SetSelect { a, b } => {
                    visual.select = Some(SelectWindow {
                        a: a.as_str(),
                        b: b.as_deref(),
                        start: event.start,
                        end: event.end,
                    })
                }
                // `FUN_0043dbe0` refuses an intensity of zero or less before
                // it maps it, so a statement asking for nothing at all is not
                // a statement that moves the device to zero — it is one the
                // engine never dispatches.
                Command::MoveSom { intensity } if *intensity > 0 => {
                    visual.som = Some(som::level(*intensity))
                }
                _ => {}
            }
        }
        visual
    }
}

/// Expands RGB backwards in the same allocation. Callers reserve RGBA space
/// before PNG decoding so a large still never needs two full pixel buffers.
fn expand_rgb_in_place(buf: &mut Vec<u8>) {
    assert_eq!(buf.len() % 3, 0);
    let pixels = buf.len() / 3;
    buf.resize(pixels * 4, 0);
    for pixel in (0..pixels).rev() {
        let src = pixel * 3;
        let rgb = [buf[src], buf[src + 1], buf[src + 2], 255];
        buf[pixel * 4..pixel * 4 + 4].copy_from_slice(&rgb);
    }
}

fn still_prefetch_fits(input_capacity: usize, output_capacity: usize, budget: usize) -> bool {
    input_capacity.saturating_add(output_capacity) <= budget
}

#[cfg(test)]
mod rgb_expansion_tests {
    use super::expand_rgb_in_place;

    #[test]
    fn backwards_expansion_preserves_every_pixel_without_reallocation() {
        let rgb: Vec<u8> = (0..3000).map(|n| (n % 251) as u8).collect();
        let expected: Vec<u8> = rgb
            .chunks_exact(3)
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect();
        let mut data = Vec::with_capacity(expected.len());
        data.extend_from_slice(&rgb);
        let ptr = data.as_ptr();
        expand_rgb_in_place(&mut data);
        assert_eq!(data, expected);
        assert_eq!(data.as_ptr(), ptr);
    }

    #[test]
    fn empty_and_single_pixel_expand_correctly() {
        let mut empty = Vec::new();
        expand_rgb_in_place(&mut empty);
        assert!(empty.is_empty());
        let mut single = vec![10, 20, 30];
        expand_rgb_in_place(&mut single);
        assert_eq!(single, [10, 20, 30, 255]);
    }
}

/// Decodes a background PNG to RGBA.
fn load_still(vfs: &Vfs, path: &str) -> Result<Still> {
    load_still_bounded(vfs, path, None)?.context("unbounded background decode returned no image")
}

fn load_still_bounded(vfs: &Vfs, path: &str, budget: Option<usize>) -> Result<Option<Still>> {
    let started = Instant::now();
    let bytes = vfs
        .read_path_as(path, "png")
        .with_context(|| format!("loading background {path}"))?;
    let compressed_size = bytes.len();
    let input_capacity = bytes.capacity();
    let read_time = started.elapsed();
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder
        .read_info()
        .with_context(|| format!("reading PNG header of {path}"))?;
    let output_size = reader.output_buffer_size().unwrap_or(0);
    log::info!(
        "still PNG {path}: compressed={} dimensions={}x{} output={}",
        compressed_size,
        reader.info().width,
        reader.info().height,
        output_size,
    );
    let capacity = if reader.output_color_type() == (png::ColorType::Rgb, png::BitDepth::Eight) {
        (output_size / 3)
            .checked_mul(4)
            .context("PNG RGBA size overflow")?
    } else {
        output_size
    };
    if budget.is_some_and(|budget| !still_prefetch_fits(input_capacity, capacity, budget)) {
        log::info!("still prefetch declined {path}: input={input_capacity} output={capacity} budget={budget:?}");
        return Ok(None);
    }
    let mut buf = Vec::with_capacity(capacity);
    buf.resize(output_size, 0);
    let info = reader
        .next_frame(&mut buf)
        .with_context(|| format!("decoding {path}"))?;
    let decoded_time = started.elapsed();

    // Backgrounds are colour type 6 (RGBA) in the retail packs, but expand
    // anything else rather than assuming.
    let rgba = match info.color_type {
        // Keep the decoder buffer itself. A second full-size copy here was a
        // sizeable transient peak on Vita when a large still was cut in.
        png::ColorType::Rgba => {
            buf.truncate(info.buffer_size());
            buf
        }
        png::ColorType::Rgb => {
            buf.truncate(info.buffer_size());
            expand_rgb_in_place(&mut buf);
            buf
        }
        other => anyhow::bail!("{path} has unsupported PNG colour type {other:?}"),
    };
    log::info!(
        "still prepare {path}: read={:.1}ms png={:.1}ms rgba={:.1}ms bytes={} capacity={}",
        read_time.as_secs_f64() * 1000.0,
        (decoded_time - read_time).as_secs_f64() * 1000.0,
        (started.elapsed() - decoded_time).as_secs_f64() * 1000.0,
        rgba.len(),
        rgba.capacity()
    );

    Ok(Some(Still {
        width: info.width,
        height: info.height,
        rgba,
        path: path.to_string(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use days_script::Script;

    #[test]
    fn still_prefetch_reserves_both_compressed_and_decoded_allocations() {
        assert!(still_prefetch_fits(
            1 * 1024 * 1024,
            3 * 1024 * 1024,
            4 * 1024 * 1024
        ));
        assert!(!still_prefetch_fits(
            1536 * 1024,
            3 * 1024 * 1024,
            4 * 1024 * 1024
        ));
        assert!(!still_prefetch_fits(usize::MAX, 1, usize::MAX));
    }

    #[test]
    fn fast_visuals_change_only_for_new_events_at_the_bounded_interval() {
        let now = Instant::now();
        assert!(preview_due(None, None, Frame(10), now));
        assert!(!preview_due(
            Some(now),
            Some(Frame(10)),
            Frame(10),
            now + Duration::from_secs(2),
        ));
        assert!(!preview_due(
            Some(now),
            Some(Frame(10)),
            Frame(11),
            now + Duration::from_millis(249),
        ));
        assert!(preview_due(
            Some(now),
            Some(Frame(10)),
            Frame(11),
            now + FAST_VISUAL_INTERVAL,
        ));
    }

    #[test]
    fn high_speed_video_catchup_does_not_seek_every_display_tick() {
        let now = Instant::now();
        assert!(!movie_seek_due(120, true, None, now));
        assert!(movie_seek_due(121, true, None, now));
        assert!(!movie_seek_due(
            400,
            true,
            Some(now - Duration::from_millis(FAST_SEEK_INTERVAL.as_millis() as u64 - 1)),
            now,
        ));
        assert!(movie_seek_due(
            400,
            true,
            Some(now - FAST_SEEK_INTERVAL),
            now,
        ));
        assert!(movie_seek_due(121, false, Some(now), now));
    }

    #[test]
    fn fade_in_clears_the_overlay_and_fade_out_fills_it() {
        let f = FadeState {
            colour: [0, 0, 0],
            start: Frame(0),
            end: Frame(10),
            direction: Fade::In,
        };
        assert_eq!(f.opacity(Frame(0)), 1.0);
        assert_eq!(f.opacity(Frame(5)), 0.5);
        assert_eq!(f.opacity(Frame(10)), 0.0);
        // Holds past the end rather than snapping back.
        assert_eq!(f.opacity(Frame(50)), 0.0);

        let f = FadeState {
            direction: Fade::Out,
            ..f
        };
        assert_eq!(f.opacity(Frame(0)), 0.0);
        assert_eq!(f.opacity(Frame(10)), 1.0);
        assert_eq!(f.opacity(Frame(50)), 1.0);
    }

    /// Builds a stage over a script with the two boundaries set.
    fn staged(skip_to: &str, length: &str) -> Stage {
        Stage::new(Script {
            skip_to: Frame::parse(skip_to).unwrap(),
            length: Frame::parse(length).unwrap(),
            ..Default::default()
        })
    }

    /// Shiny Days' `03/03-M3-B00`, whose end roll ships as `-ENDA`/`-ENDB`:
    /// the executable erases the path's last character and appends the letter
    /// `_CheckEndRollSelect@8` chose, so it is a replacement and not a suffix.
    #[test]
    fn the_end_roll_letter_replaces_the_last_character() {
        let mut script = ending_script("System/EndRoll/03-M3-B00-ENDA");
        apply_end_roll(
            &mut script,
            crate::install::progress::EndRoll {
                plays: true,
                letter: Some('B'),
                card: false,
            },
        );
        assert_eq!(
            script.events[0].command,
            Command::EndRoll {
                path: "System/EndRoll/03-M3-B00-ENDB".into()
            }
        );
        assert_eq!(script.length, Frame::parse("02:17:19").unwrap());
    }

    /// A suppressed end roll does not just go unplayed: `FUN_0042a8d0` latches
    /// the length at the statement's own start, so the film ends where the
    /// roll would have begun rather than running on to `[Next]` with nothing
    /// on screen.
    #[test]
    fn a_suppressed_end_roll_shortens_the_script() {
        let mut script = ending_script("System/EndRoll/04-Y5-B00-END");
        apply_end_roll(
            &mut script,
            crate::install::progress::EndRoll {
                plays: false,
                letter: None,
                card: false,
            },
        );
        let at = Frame::parse("00:46:06").unwrap();
        assert!(script.events.is_empty());
        assert_eq!(script.length, at);
        assert_eq!(script.skip_to, at);
    }

    /// One `[EndRoll]` running to `[Next]`, laid out the way the ending
    /// scripts are.
    fn ending_script(path: &str) -> Script {
        Script {
            name: "ending".into(),
            length: Frame::parse("02:17:19").unwrap(),
            skip_to: Frame::parse("02:17:19").unwrap(),
            events: vec![days_script::Event {
                start: Frame::parse("00:46:06").unwrap(),
                end: Frame::parse("02:17:19").unwrap(),
                command: Command::EndRoll { path: path.into() },
            }],
        }
    }

    /// The two fast widgets hold the ending card longer, and 4x -- which is
    /// still fast -- does not. `FUN_0042b770` compares the rate against 24.0
    /// and 12.0 only, so the card is 720 frames at the top two rates and 144
    /// at the other three: 1.25 seconds of wall clock against 6, 3 and 1.5.
    #[test]
    fn only_the_top_two_rates_lengthen_the_ending_card() {
        let held: Vec<u32> = crate::ui::bar::SPEEDS
            .iter()
            .map(|&r| Stage::card_frames(r))
            .collect();
        assert_eq!(held, vec![0x90, 0x90, 0x90, 0x168, 0x2d0]);
    }

    /// A fade is a layer with the statement's own window, not a wash that
    /// stays. Holding a `[WhiteFade] OUT` past its end whited out the 45 of
    /// Shiny Days' 66 end rolls that start on the frame one ends.
    #[test]
    fn a_fade_stops_at_the_end_of_its_own_window() {
        let mut stage = Stage::new(Script::default());
        stage.fade = Some(FadeState {
            colour: [255, 255, 255],
            start: Frame::parse("00:15:07").unwrap(),
            end: Frame::parse("00:16:07").unwrap(),
            direction: Fade::Out,
        });
        let mut at = |t: &str| stage.visual_at(Frame::parse(t).unwrap()).fade.is_some();
        assert!(at("00:15:07"), "the frame it starts on");
        assert!(at("00:16:06"), "the last frame of the window");
        assert!(!at("00:16:07"), "the frame the next picture takes over");
    }

    /// Skip lands one second before the choice, not on it: `FUN_00425bf0`'s
    /// case 6 seeks to the `[SkipFRAME]` frame less `DAT_0050c468`, which is
    /// `0x18`. Landing on the choice exactly would cut the line that sets it up.
    #[test]
    fn skip_lands_a_second_before_the_choice() {
        let stage = staged("01:02:09", "01:09:00");
        assert_eq!(
            stage.skip_target(Frame::parse("00:10:00").unwrap()),
            Some(Frame::parse("01:01:09").unwrap())
        );
    }

    /// A script with no choice spells that as a target equal to the end, and
    /// then there is nothing to skip to — the bar's press finishes the script
    /// instead, which is case 6's other branch.
    #[test]
    fn a_script_without_a_choice_has_nothing_to_skip_to() {
        let stage = staged("01:35:06", "01:35:06");
        assert_eq!(stage.skip_target(Frame::parse("00:10:00").unwrap()), None);
    }

    /// `[SkipFRAME]` is only recorded while the engine's skip flag is up, and
    /// the flag is up only during a chase. So the choice a script raises is
    /// not a target for the script the player is simply watching: the press
    /// leaves the part instead, and the chase reaches the choice from outside.
    #[test]
    fn a_script_loaded_with_the_skip_flag_down_keeps_its_target() {
        let mut script = Script {
            skip_to: Frame::parse("01:02:09").unwrap(),
            length: Frame::parse("01:09:00").unwrap(),
            ..Script::default()
        };
        apply_skip_flag(&mut script, false);
        let stage = Stage::new(script);
        assert_eq!(
            stage.skip_target(Frame::parse("00:10:00").unwrap()),
            Some(Frame::parse("01:01:09").unwrap())
        );
    }

    /// And a script the chase loaded keeps it, which is what makes the second
    /// press inside that script land on the choice.
    #[test]
    fn a_script_loaded_with_the_skip_flag_up_keeps_its_target() {
        let mut script = Script {
            skip_to: Frame::parse("01:02:09").unwrap(),
            length: Frame::parse("01:09:00").unwrap(),
            ..Script::default()
        };
        apply_skip_flag(&mut script, true);
        let stage = Stage::new(script);
        assert_eq!(
            stage.skip_target(Frame::parse("00:10:00").unwrap()),
            Some(Frame::parse("01:01:09").unwrap())
        );
    }

    /// The script runs past its choice. Taking the length from `[SkipFRAME]`
    /// ended it on the exact frame the choice was raised, so the player loop —
    /// which checks [`Stage::finished`] before it looks at the choice at all —
    /// left for the next script instead of ever showing the box.
    #[test]
    fn a_script_is_not_finished_while_its_choice_is_up() {
        // 00-00-A03: choice at 01:02:09 running to 01:08:00, script ends
        // 01:09:00.
        let stage = staged("01:02:09", "01:09:00");
        let raised = Frame::parse("01:02:09").unwrap();
        assert!(!stage.finished(raised), "the frame the choice is raised on");
        assert!(!stage.finished(Frame::parse("01:07:23").unwrap()));
        assert!(stage.finished(Frame::parse("01:09:00").unwrap()));
    }

    /// The mouth overlays belong to the background object, so losing the
    /// background loses them. This is the step `[PlayMovie]` takes; a movie
    /// that inherited them drew the last background's mouth over itself.
    #[test]
    fn dropping_the_background_drops_its_mouths() {
        let mut stage = Stage::new(Script::default());
        stage.still = Some(Still {
            path: "Event00/x".into(),
            width: 800,
            height: 452,
            rgba: vec![0u8; 800 * 452 * 4],
        });
        stage.mouths.insert("mak".into(), None);
        stage.mouths.insert("sek".into(), None);

        stage.drop_background();

        assert!(stage.still.is_none());
        assert!(
            stage.mouths.is_empty(),
            "a movie must not inherit the background's mouths"
        );
    }

    /// `[MoveSom]` is live exactly across its own window and nowhere else,
    /// and an intensity the original refuses is not a statement that moves the
    /// device to nothing — `FUN_0043dbe0` never dispatches it at all. The
    /// script here is 05-SE-N00's first two statements, which are real.
    #[test]
    fn a_movesom_is_live_across_its_own_window_and_no_further() {
        let event = |start: &str, end: &str, intensity: i32| days_script::Event {
            start: Frame::parse(start).unwrap(),
            end: Frame::parse(end).unwrap(),
            command: Command::MoveSom { intensity },
        };
        let mut stage = Stage::new(Script {
            length: Frame::parse("01:00:00").unwrap(),
            events: vec![
                event("00:04:11", "00:06:18", 5),
                event("00:06:18", "00:09:12", 4),
                event("00:10:00", "00:11:00", 0),
            ],
            ..Default::default()
        });
        let mut at = |frame: &str| stage.visual_at(Frame::parse(frame).unwrap()).som;

        assert_eq!(at("00:04:10"), None, "before the first window");
        assert_eq!(at("00:04:11"), Some(0xff), "the frame it starts on");
        assert_eq!(at("00:06:17"), Some(0xff), "the last frame of it");
        assert_eq!(at("00:06:18"), Some(0xcc), "the next statement takes over");
        assert_eq!(at("00:09:12"), None, "the end frame is past it");
        assert_eq!(at("00:10:12"), None, "an intensity of zero is refused");
    }

    /// A zero-length fade is instant, not a divide by zero.
    #[test]
    fn zero_length_fade_is_instant() {
        let f = FadeState {
            colour: [0, 0, 0],
            start: Frame(7),
            end: Frame(7),
            direction: Fade::Out,
        };
        assert_eq!(f.opacity(Frame(7)), 1.0);
    }

    /// A male line refused by `MenVoice` is held, not dropped: `FUN_0044e800`
    /// returns without latching `+0x29`, so `FUN_0043c900`'s per-frame walk
    /// offers it again on every tick of its window. Turning the option back on
    /// part-way through starts it; letting the window run out is the only thing
    /// that ends it.
    #[test]
    fn a_refused_male_line_is_re_offered_until_its_window_runs_out() {
        let end = Frame::parse("00:02:00").unwrap();
        let inside = Frame::parse("00:01:12").unwrap();

        assert_eq!(held_verdict(inside, end, false), Held::Hold);
        assert_eq!(held_verdict(inside, end, true), Held::Start);
        assert_eq!(held_verdict(end, end, false), Held::Expire);
        assert_eq!(
            held_verdict(end, end, true),
            Held::Expire,
            "the option coming back on after the window does not resurrect it"
        );
    }

    #[test]
    fn text_is_reported_only_inside_its_window() {
        let script = Script::parse_str(
            "t",
            "[SkipFRAME]=00:10:00;\n\
             [PrintText]=00:01:00\tMakoto\tHello.\t00:02:00;\n\
             [Next]=00:10:00;\n",
        )
        .unwrap();
        let mut stage = Stage::new(script);
        assert!(stage
            .visual_at(Frame::parse("00:00:12").unwrap())
            .text
            .is_none());
        assert_eq!(
            stage.visual_at(Frame::parse("00:01:12").unwrap()).text,
            Some(("Makoto", "Hello."))
        );
        assert!(stage
            .visual_at(Frame::parse("00:02:00").unwrap())
            .text
            .is_none());
    }
}
