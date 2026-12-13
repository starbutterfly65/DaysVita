//! Ogg Vorbis decoding to the game's mixer format.
//!
//! The mixer wants random access into a decoded clip — a loop wraps, a rate
//! resamples, a seek starts a sound part-way — so every clip is decoded to
//! samples. Unique Vita BGM/effect instances use forward PCM windows instead;
//! a looping BGM worker appends successive decoded passes to that window.
//!
//! **Not all of it at once, though.** The assumption this module used to rest
//! on, that "voice lines and SFX are a few seconds each", is false of the
//! retail data: several `[PlaySe]` clips are ambient beds, `SE00-00-A00-003`
//! and `-004` run 167 seconds, and decoding one whole took 160-190ms on a
//! Snapdragon 8 Gen 2 — on the thread that draws, so the movie under it lost
//! frames every time one started. [`decode_audio_progressive`] decodes the
//! first [`HEAD_SECONDS`] there and then, which is a few milliseconds, and
//! hands the rest to a thread of its own. [`decode_audio`] is still the whole
//! clip at once, for the callers that need all of it before they start.

use super::io::MemoryIo;
use super::{Error, CHANNELS, SAMPLE_RATE};
use rusty_ffmpeg::ffi;
use std::ffi::c_int;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, RwLock, RwLockReadGuard, Weak,
};

/// How much of a clip [`decode_audio_progressive`] decodes before it returns.
///
/// What it has to outlast is the worker decoding everything after it. That
/// measured about 1.1ms per second of audio on a Snapdragon 8 Gen 2 — a
/// 167-second bed in 190ms — so four seconds of head is some twenty times what
/// the longest clip in the game needs, and costs about 5ms to decode.
#[cfg(target_os = "vita")]
pub const HEAD_SECONDS: usize = 1;
#[cfg(not(target_os = "vita"))]
pub const HEAD_SECONDS: usize = 4;

// The tail is published in blocks rather than growing one Vec for the whole
// clip. One-second blocks kept a long-lived Vorbis decoder alive through
// hundreds of small heap allocations on Vita; four seconds gives the mixer
// the same progressive behaviour with far fewer allocator boundaries.
#[cfg(target_os = "vita")]
const TAIL_SECONDS: usize = 4;
#[cfg(not(target_os = "vita"))]
const TAIL_SECONDS: usize = 1;

// A Vorbis frame is normally 64-4096 samples. These limits are deliberately
// much higher than valid game data, but keep a corrupt decoder result from
// turning into an unbounded allocation on Vita's 32-bit heap.
const MAX_RESAMPLE_INPUT_FRAMES: i64 = 1_048_576;
const MAX_RESAMPLE_OUTPUT_FRAMES: i64 = 2_097_152;

/// Reads the Vorbis identification header without asking FFmpeg to populate
/// codec metadata. This is intentionally a tiny probe: the Ogg packet header
/// is enough for the channel count and sample rate needed by `libswresample`.
fn probe_vorbis_identification(data: &[u8]) -> Option<(c_int, c_int)> {
    let marker = [0x01, b'v', b'o', b'r', b'b', b'i', b's'];
    let at = data
        .windows(marker.len())
        .position(|window| window == marker)?;
    let channels = *data.get(at + 11)? as c_int;
    let rate = c_int::try_from(u32::from_le_bytes(
        data.get(at + 12..at + 16)?.try_into().ok()?,
    ))
    .ok()?;
    (rate > 0 && channels > 0).then_some((rate, channels))
}

/// Decoded audio, interleaved stereo signed 16-bit PCM at [`SAMPLE_RATE`].
///
/// In two parts: the **head**, decoded before the buffer existed, and the
/// **rest**, which a worker may still be decoding — see
/// [`decode_audio_progressive`]. Workers publish chunks under a write lock;
/// the mixer takes a read view per span. One-shot effects can recycle consumed
/// chunks; voices preserve random access. Reaching the
/// decoded frontier waits for more samples rather than ending the sound.
pub struct AudioBuffer {
    /// Interleaved signed 16-bit L,R,L,R... samples. Keeping decoded clips in
    /// the device's PCM format halves the memory used by long BGM tracks.
    head: Vec<i16>,
    rest: RwLock<AudioTail>,
    complete: AtomicBool,
    /// Unique forward effects and BGM opt in. Voices keep
    /// random access and may never evict samples still needed by callers.
    consumed: Option<std::sync::atomic::AtomicUsize>,
    /// A forward queue's real-time reserve changes when its consumer speeds up.
    playback_rate: std::sync::atomic::AtomicU32,
}

/// Immutable PCM blocks avoid reallocating a whole long ambience track on
/// Vita's small, fragmented heap. Offsets allow seeks without joining blocks.
#[derive(Debug, Default)]
struct AudioTail {
    chunks: Vec<Vec<i16>>,
    ends: Vec<usize>,
    len: usize,
    base: usize,
}

impl AudioTail {
    fn push(&mut self, samples: Vec<i16>) {
        if samples.is_empty() {
            return;
        }
        self.len += samples.len();
        self.ends.push(self.len);
        self.chunks.push(samples);
    }

    fn discard_before(&mut self, at: usize) -> Option<Vec<i16>> {
        let mut spare = None;
        while self.ends.first().is_some_and(|&end| end <= at) {
            self.base = self.ends.remove(0);
            let mut bytes = self.chunks.remove(0);
            bytes.clear();
            spare = Some(bytes);
        }
        spare
    }

    fn run(&self, at: usize) -> &[i16] {
        if at < self.base {
            return &[];
        }
        let chunk = self.ends.partition_point(|&end| end <= at);
        let base = chunk
            .checked_sub(1)
            .map_or(self.base, |previous| self.ends[previous]);
        self.chunks
            .get(chunk)
            .and_then(|data| data.get(at - base..))
            .unwrap_or(&[])
    }
}

impl AudioBuffer {
    pub const CHANNELS: usize = CHANNELS as usize;

    /// A clip decoded whole: interleaved L,R,L,R... in `-1.0..=1.0`.
    pub fn complete(samples: Vec<f32>) -> AudioBuffer {
        Self::complete_i16(
            samples
                .into_iter()
                .map(|sample| (sample.clamp(-1.0, 1.0) * 32768.0) as i16)
                .collect(),
        )
    }

    fn complete_i16(samples: Vec<i16>) -> AudioBuffer {
        AudioBuffer {
            head: samples,
            rest: RwLock::new(AudioTail::default()),
            complete: AtomicBool::new(true),
            consumed: None,
            playback_rate: std::sync::atomic::AtomicU32::new(1.0f32.to_bits()),
        }
    }

    /// A clip whose head is here and whose rest is not yet, for a test of
    /// what reads one. The rest arrives with [`Self::arrive`].
    #[cfg(test)]
    pub(crate) fn pending(head: Vec<i16>) -> AudioBuffer {
        AudioBuffer {
            head,
            rest: RwLock::new(AudioTail::default()),
            complete: AtomicBool::new(false),
            consumed: None,
            playback_rate: std::sync::atomic::AtomicU32::new(1.0f32.to_bits()),
        }
    }

    /// The rest of a [`Self::pending`] clip, as the worker would set it.
    #[cfg(test)]
    pub(crate) fn arrive(&self, rest: Vec<i16>) {
        self.rest
            .write()
            .expect("audio tail lock poisoned")
            .push(rest);
        self.complete.store(true, Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn publish(&self, rest: Vec<i16>) {
        self.rest
            .write()
            .expect("audio tail lock poisoned")
            .push(rest);
    }

    pub fn silent() -> AudioBuffer {
        AudioBuffer::complete(Vec::new())
    }

    /// Forward streams must never wrap to already evicted PCM, even on error.
    pub fn is_forward_only(&self) -> bool {
        self.consumed.is_some()
    }

    /// The mixer publishes progress without taking an additional lock.
    pub fn consumed_until(&self, frame: usize) {
        if let Some(consumed) = &self.consumed {
            consumed.fetch_max(frame, Ordering::Release);
        }
    }

    pub fn set_playback_rate(&self, rate: f32) {
        let rate = if rate.is_finite() {
            rate.clamp(1.0, 24.0)
        } else {
            1.0
        };
        self.playback_rate.store(rate.to_bits(), Ordering::Relaxed);
    }

    fn playback_rate(&self) -> f32 {
        f32::from_bits(self.playback_rate.load(Ordering::Relaxed))
    }

    fn decode_ahead_frames(&self) -> usize {
        // Eight source seconds normally; one wall second at high speed.
        self.playback_rate().ceil().max(8.0) as usize * SAMPLE_RATE as usize
    }

    /// Absolute decoded frontier; looping forward queues can exceed one pass.
    pub fn frames(&self) -> usize {
        let tail = self.rest.read().expect("audio tail lock poisoned");
        (self.head.len() + tail.len) / Self::CHANNELS
    }

    /// Whether every frame of the clip is here.
    pub fn is_complete(&self) -> bool {
        self.complete.load(Ordering::Acquire)
    }

    /// Blocks until [`Self::is_complete`], for a caller that needs the whole
    /// clip before it can start — lip sync reads a voice line end to end.
    pub fn wait(&self) {
        while !self.is_complete() {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// One interleaved sample, `frame * CHANNELS + channel`. Must be below
    /// `frames() * CHANNELS`.
    pub fn sample(&self, index: usize) -> f32 {
        match index.checked_sub(self.head.len()) {
            None => f32::from(self.head[index]) / 32768.0,
            Some(at) => self
                .rest
                .read()
                .ok()
                .and_then(|rest| rest.run(at).first().copied())
                .map_or(0.0, |sample| f32::from(sample) / 32768.0),
        }
    }

    /// The interleaved samples from frame `at` to the end of whichever part
    /// holds it: contiguous, so a caller can sum straight down it. Empty at
    /// or past [`Self::frames`].
    pub fn snapshot(&self) -> AudioSnapshot<'_> {
        AudioSnapshot {
            head: &self.head,
            rest: self.rest.read().expect("audio tail lock poisoned"),
            complete: self.is_complete(),
        }
    }

    /// SDL's Vita audio callback runs on a native thread. A contended Rust
    /// read lock would park it through pthreads, which requires pthread TLS.
    pub(crate) fn try_snapshot(&self) -> Option<AudioSnapshot<'_>> {
        Some(AudioSnapshot {
            head: &self.head,
            rest: self.rest.try_read().ok()?,
            complete: self.is_complete(),
        })
    }

    pub fn run(&self, at: usize) -> Vec<i16> {
        let index = at * Self::CHANNELS;
        match index.checked_sub(self.head.len()) {
            None => self.head[index..].to_vec(),
            Some(at) => self
                .rest
                .read()
                .map(|rest| rest.run(at).to_vec())
                .unwrap_or_default(),
        }
    }

    /// Every sample decoded so far, in order.
    pub fn samples(&self) -> impl Iterator<Item = f32> {
        let mut samples = self.head.clone();
        samples.extend(
            self.rest
                .read()
                .expect("audio tail lock poisoned")
                .chunks
                .iter()
                .flatten()
                .copied(),
        );
        samples
            .into_iter()
            .map(|sample| f32::from(sample) / 32768.0)
    }

    pub fn duration_seconds(&self) -> f64 {
        self.frames() as f64 / f64::from(SAMPLE_RATE)
    }

    pub fn is_empty(&self) -> bool {
        self.frames() == 0
    }
}

/// A stable read view held for one mixer pass. The worker can publish the
/// next decoded block between passes without making the audio callback lock
/// once per sample.
pub struct AudioSnapshot<'a> {
    head: &'a [i16],
    rest: RwLockReadGuard<'a, AudioTail>,
    complete: bool,
}

#[cfg(test)]
#[test]
fn a_pcm_snapshot_can_be_retried_after_the_publisher_releases_its_lock() {
    let buffer = AudioBuffer::pending(vec![1, 2]);
    let writer = buffer.rest.write().unwrap();
    assert!(buffer.try_snapshot().is_none());
    drop(writer);
    assert_eq!(buffer.try_snapshot().unwrap().run(0), &[1, 2]);
}

impl AudioSnapshot<'_> {
    pub fn frames(&self) -> usize {
        (self.head.len() + self.rest.len) / AudioBuffer::CHANNELS
    }

    pub fn is_complete(&self) -> bool {
        self.complete
    }

    pub fn sample(&self, index: usize) -> f32 {
        match index.checked_sub(self.head.len()) {
            None => f32::from(self.head[index]) / 32768.0,
            Some(at) => self
                .rest
                .run(at)
                .first()
                .copied()
                .map_or(0.0, |sample| f32::from(sample) / 32768.0),
        }
    }

    pub fn run(&self, at: usize) -> &[i16] {
        let index = at * AudioBuffer::CHANNELS;
        match index.checked_sub(self.head.len()) {
            None => &self.head[index..],
            Some(at) => self.rest.run(at),
        }
    }
}

impl std::fmt::Debug for AudioBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioBuffer")
            .field("frames", &self.frames())
            .field("seconds", &self.duration_seconds())
            .field("complete", &self.is_complete())
            .finish()
    }
}

#[cfg(test)]
mod rolling_pcm_tests {
    use super::*;
    #[test]
    fn evicting_consumed_blocks_preserves_absolute_sample_addresses() {
        let mut tail = AudioTail::default();
        tail.push(vec![10, 11, 12, 13]);
        tail.push(vec![20, 21, 22, 23]);
        assert_eq!(tail.discard_before(3), None);
        let spare = tail.discard_before(4).unwrap();
        assert!(spare.is_empty());
        assert!(spare.capacity() >= 4);
        assert_eq!(tail.len, 8);
        assert!(tail.run(2).is_empty());
        assert_eq!(tail.run(4), &[20, 21, 22, 23]);
        assert_eq!(tail.run(6), &[22, 23]);
        tail.push(vec![30, 31]);
        tail.discard_before(8);
        assert_eq!(tail.run(8), &[30, 31]);
        tail.discard_before(10);
        assert!(tail.run(9).is_empty());
        tail.push(vec![40, 41]);
        assert_eq!(tail.run(10), &[40, 41]);
        assert_eq!(tail.len, 12);
    }
}

/// Decodes a complete audio file, resampling to the mixer's format.
pub fn decode_audio(data: Vec<u8>) -> Result<AudioBuffer, Error> {
    let mut decoder = Decoder::open(data)?;
    let mut samples = Vec::new();
    decoder.decode(&mut samples, usize::MAX)?;
    Ok(AudioBuffer::complete_i16(samples))
}

// A bounded number of decoder threads, with cooperative slices so a long
// BGM cannot monopolise a worker until its entire PCM tail has been produced.
#[cfg(target_os = "vita")]
static AUDIO_POOL: std::sync::Mutex<Option<AudioPool>> = std::sync::Mutex::new(None);

#[cfg(target_os = "vita")]
pub(crate) fn wait_for_audio_workers() {
    let pool = AUDIO_POOL.lock().unwrap_or_else(|e| e.into_inner()).take();
    drop(pool);
}

#[cfg(target_os = "vita")]
struct AudioJob {
    decoder: Decoder,
    /// A unique BGM consumer expands successive loops into a forward PCM queue.
    continuation: Option<AudioContinuation>,
    buffer: Weak<AudioBuffer>,
}
#[cfg(target_os = "vita")]
impl AudioJob {
    fn ready(&self) -> bool {
        let Some(buffer) = self.buffer.upgrade() else {
            return true;
        };
        let Some(consumed) = &buffer.consumed else {
            return true;
        };
        buffer
            .frames()
            .saturating_sub(consumed.load(Ordering::Acquire))
            < buffer.decode_ahead_frames()
    }
    fn urgency(&self) -> usize {
        let Some(buffer) = self.buffer.upgrade() else {
            return 0;
        };
        let consumed = buffer
            .consumed
            .as_ref()
            .map_or(0, |at| at.load(Ordering::Acquire));
        (buffer.frames().saturating_sub(consumed) as f64 / f64::from(buffer.playback_rate()))
            as usize
    }
    fn step(mut self) -> Option<Self> {
        let slice = {
            let buffer = self.buffer.upgrade()?;
            let seconds = if buffer.is_forward_only() && buffer.playback_rate() > 4.0 {
                1
            } else {
                TAIL_SECONDS
            };
            seconds * SAMPLE_RATE as usize
        };
        let mut chunk = {
            let buffer = self.buffer.upgrade()?;
            if buffer.frames() > usize::MAX / CHANNELS as usize - 16 * SAMPLE_RATE as usize {
                log::warn!("forward PCM reached its address limit; ending sound safely");
                buffer.complete.store(true, Ordering::Release);
                return None;
            }
            let spare = if let Some(consumed) = &buffer.consumed {
                let at = consumed
                    .load(Ordering::Acquire)
                    .saturating_mul(CHANNELS as usize)
                    .saturating_sub(buffer.head.len());
                buffer
                    .rest
                    .write()
                    .expect("audio tail lock poisoned")
                    .discard_before(at)
            } else {
                None
            };
            spare.unwrap_or_else(|| Vec::with_capacity(slice * CHANNELS as usize))
        };
        let mut decoded = self.decoder.decode(&mut chunk, slice);
        // The worker opens the next decoder ahead of the playback cursor.
        // Game BGM loops reuse their compressed bytes. Launcher BGM reads
        // one track at a time and appends it to the same PCM stream.
        if matches!(decoded, Ok(true)) {
            let next = match &mut self.continuation {
                Some(AudioContinuation::Repeat(data)) => {
                    Decoder::open_shared(data.clone()).map(Some)
                }
                Some(AudioContinuation::Playlist(playlist)) => Ok(playlist.open_next()),
                None => Ok(None),
            };
            match next {
                Ok(Some(decoder)) => {
                    self.decoder = decoder;
                    decoded = Ok(false);
                }
                Ok(None) => {}
                Err(err) => decoded = Err(err),
            }
        }
        {
            let buffer = self.buffer.upgrade()?;
            buffer
                .rest
                .write()
                .expect("audio tail lock poisoned")
                .push(chunk);
            match decoded {
                Ok(false) => {}
                end => {
                    if let Err(err) = end {
                        log::warn!("decoding sound tail: {err}");
                    }
                    buffer.complete.store(true, Ordering::Release);
                    return None;
                }
            }
        }
        Some(self)
    }
}

#[cfg(target_os = "vita")]
enum AudioContinuation {
    Repeat(Arc<Vec<u8>>),
    Playlist(LauncherPlaylist),
}

#[cfg(target_os = "vita")]
struct LauncherPlaylist {
    remaining: Vec<std::path::PathBuf>,
    played: Vec<std::path::PathBuf>,
    random_state: u64,
}

#[cfg(target_os = "vita")]
impl LauncherPlaylist {
    fn new(paths: Vec<std::path::PathBuf>, seed: u64) -> Self {
        Self {
            remaining: paths,
            played: Vec::new(),
            random_state: seed.max(1),
        }
    }

    fn take_next(&mut self) -> Option<std::path::PathBuf> {
        let mut choices = self.remaining.len();
        if choices == 0 {
            if self.played.is_empty() {
                return None;
            }
            std::mem::swap(&mut self.played, &mut self.remaining);
            choices = self.remaining.len().saturating_sub(1).max(1);
        }
        self.random_state ^= self.random_state << 13;
        self.random_state ^= self.random_state >> 7;
        self.random_state ^= self.random_state << 17;
        let index = (self.random_state % choices as u64) as usize;
        Some(self.remaining.swap_remove(index))
    }

    fn open_next(&mut self) -> Option<Decoder> {
        let attempts = self.remaining.len() + self.played.len();
        for _ in 0..attempts {
            let path = self.take_next()?;
            let decoder = std::fs::read(&path)
                .map_err(|error| error.to_string())
                .and_then(|data| Decoder::open(data).map_err(|error| error.to_string()));
            match decoder {
                Ok(decoder) => {
                    log::info!("launcher BGM track: {}", path.display());
                    self.played.push(path);
                    return Some(decoder);
                }
                Err(error) => log::warn!("skipping launcher BGM {}: {error}", path.display()),
            }
        }
        None
    }
}
#[cfg(target_os = "vita")]
#[derive(Default)]
struct AudioQueue {
    jobs: std::collections::VecDeque<AudioJob>,
    stopping: bool,
}
#[cfg(target_os = "vita")]
impl AudioQueue {
    fn take_ready(&mut self) -> Option<AudioJob> {
        let index = self
            .jobs
            .iter()
            .enumerate()
            .filter(|(_, job)| job.ready())
            .min_by_key(|(_, job)| job.urgency())
            .map(|(index, _)| index)?;
        self.jobs.remove(index)
    }
}
#[cfg(target_os = "vita")]
struct AudioPool {
    state: Arc<(std::sync::Mutex<AudioQueue>, std::sync::Condvar)>,
    workers: Vec<std::thread::JoinHandle<()>>,
}
#[cfg(target_os = "vita")]
impl AudioPool {
    fn new(worker_count: usize) -> std::io::Result<Self> {
        let state = Arc::new((
            std::sync::Mutex::new(AudioQueue::default()),
            std::sync::Condvar::new(),
        ));
        let mut workers = Vec::new();
        for index in 0..worker_count {
            let state = state.clone();
            let worker = std::thread::Builder::new()
                .name(format!("audio-decode-{index}"))
                .spawn(move || loop {
                    let job = {
                        let (lock, wake) = &*state;
                        let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if queue.stopping {
                                return;
                            }
                            if let Some(job) = queue.take_ready() {
                                break job;
                            }
                            // Consumer progress is atomic-only in the callback;
                            // no scheduler mutex or notification is required there.
                            queue = wake
                                .wait_timeout(queue, std::time::Duration::from_millis(4))
                                .unwrap_or_else(|e| e.into_inner())
                                .0;
                        }
                    };
                    let buffer = job.buffer.clone();
                    let result =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job.step()));
                    match result {
                        Ok(Some(job)) => {
                            let (lock, wake) = &*state;
                            let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
                            if !queue.stopping {
                                queue.jobs.push_back(job);
                                wake.notify_one();
                            }
                        }
                        Ok(None) => {}
                        Err(_) => {
                            if let Some(buffer) = buffer.upgrade() {
                                buffer.complete.store(true, Ordering::Release);
                            }
                            log::error!("audio decode job panicked; ending that sound");
                        }
                    }
                });
            match worker {
                Ok(worker) => workers.push(worker),
                Err(err) if workers.is_empty() => return Err(err),
                Err(err) => {
                    log::warn!("using one audio worker: {err}");
                    break;
                }
            }
        }
        Ok(Self { state, workers })
    }
    fn submit(&self, job: AudioJob) {
        let (lock, wake) = &*self.state;
        lock.lock()
            .unwrap_or_else(|e| e.into_inner())
            .jobs
            .push_back(job);
        wake.notify_one();
    }
}
#[cfg(target_os = "vita")]
impl Drop for AudioPool {
    fn drop(&mut self) {
        let (lock, wake) = &*self.state;
        {
            let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
            queue.stopping = true;
            queue.jobs.clear();
        }
        wake.notify_all();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

/// Decodes the first [`HEAD_SECONDS`] of a clip now and the rest on a thread
/// of its own, returning as soon as the head is ready.
///
/// A clip that ends inside its head comes back complete and starts no thread,
/// which is every short sound. The worker holds the buffer weakly and stops
/// when nothing else does — a script that ends mid-decode does not leave it
/// running — and a clip that fails part-way is kept as far as it decoded, so
/// a sound that is waiting on it ends rather than waiting for ever.
pub fn decode_audio_progressive(data: Vec<u8>) -> Result<Arc<AudioBuffer>, Error> {
    decode_progressive(data, false, false, 1.0)
}

/// Bounded forward-only PCM for a uniquely owned, non-looping effect. Never
/// use for lip sync, BGM loops, or buffers shared between independent players.
pub fn decode_audio_one_shot(data: Vec<u8>) -> Result<Arc<AudioBuffer>, Error> {
    decode_audio_one_shot_at_rate(data, 1.0)
}

pub fn decode_audio_one_shot_at_rate(data: Vec<u8>, rate: f32) -> Result<Arc<AudioBuffer>, Error> {
    decode_progressive(data, true, false, rate)
}

/// SD2005 stores the whole scene in one WMA. Return a bounded PCM queue
/// whose first sample is the requested mixer frame.
#[cfg(target_os = "vita")]
pub(crate) fn decode_scene_voice(
    data: Arc<Vec<u8>>,
    offset: u64,
    rate: f32,
) -> Result<Arc<AudioBuffer>, Error> {
    let mut decoder = Decoder::open_shared(data.clone())?;
    let skipped = match decoder.skip_wma_packets(offset) {
        Ok(Some(frames)) => frames,
        Ok(None) => return Ok(Arc::new(AudioBuffer::silent())),
        Err(err) => {
            log::warn!("SD2005 WMA skip unavailable: {err}");
            decoder = Decoder::open_shared(data)?;
            0
        }
    };
    decode_progressive_in(decoder, true, rate, offset - skipped, None, None)
}

/// BGM buffers have one consumer and are never put in the reusable sound cache.
/// Short loops remain resident; longer loops retain only a bounded PCM window.
#[cfg(target_os = "vita")]
pub fn decode_audio_bgm(data: Vec<u8>, looping: bool) -> Result<Arc<AudioBuffer>, Error> {
    decode_audio_bgm_at_rate(data, looping, 1.0)
}

#[cfg(target_os = "vita")]
pub fn decode_audio_bgm_at_rate(
    data: Vec<u8>,
    looping: bool,
    rate: f32,
) -> Result<Arc<AudioBuffer>, Error> {
    if std::env::var("DAYSENGINE_BGM_STREAM").as_deref() == Ok("0") {
        return decode_audio_progressive(data);
    }
    log::info!(
        "BGM forward PCM: source={} bytes loop={looping} rate={rate}; reserve=8..24s",
        data.len()
    );
    decode_progressive(data, true, looping, rate)
}

#[cfg(target_os = "vita")]
pub(crate) struct LauncherBgmDecoder {
    _pool: AudioPool,
}

#[cfg(target_os = "vita")]
impl LauncherBgmDecoder {
    pub(crate) fn start(
        paths: Vec<std::path::PathBuf>,
    ) -> anyhow::Result<(Arc<AudioBuffer>, Self)> {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        let mut playlist = LauncherPlaylist::new(paths, seed);
        let decoder = playlist
            .open_next()
            .ok_or_else(|| anyhow::anyhow!("no playable launcher BGM tracks"))?;
        let pool = AudioPool::new(1)?;
        let clip = decode_progressive_in(
            decoder,
            true,
            1.0,
            0,
            Some(AudioContinuation::Playlist(playlist)),
            Some(&pool),
        )?;
        Ok((clip, Self { _pool: pool }))
    }
}

fn decode_progressive(
    data: Vec<u8>,
    bounded: bool,
    looping: bool,
    rate: f32,
) -> Result<Arc<AudioBuffer>, Error> {
    let (decoder, loop_source) = if looping {
        let source = Arc::new(data);
        (Decoder::open_shared(source.clone())?, Some(source))
    } else {
        (Decoder::open(data)?, None)
    };
    #[cfg(not(target_os = "vita"))]
    drop(loop_source);
    decode_progressive_in(
        decoder,
        bounded,
        rate,
        #[cfg(target_os = "vita")]
        0,
        #[cfg(target_os = "vita")]
        loop_source.map(AudioContinuation::Repeat),
        #[cfg(target_os = "vita")]
        None,
    )
}

fn decode_progressive_in(
    mut decoder: Decoder,
    bounded: bool,
    rate: f32,
    #[cfg(target_os = "vita")] mut discard: u64,
    #[cfg(target_os = "vita")] continuation: Option<AudioContinuation>,
    #[cfg(target_os = "vita")] dedicated_pool: Option<&AudioPool>,
) -> Result<Arc<AudioBuffer>, Error> {
    let head_seconds = if cfg!(target_os = "vita") && bounded {
        (rate * 0.15).ceil().clamp(1.0, 4.0) as usize
    } else {
        HEAD_SECONDS
    };
    let mut head = Vec::with_capacity(head_seconds * SAMPLE_RATE as usize * CHANNELS as usize);
    #[cfg(target_os = "vita")]
    while discard > 0 {
        head.clear();
        let ended = decoder.decode(&mut head, discard.min(u64::from(SAMPLE_RATE)) as usize)?;
        let take = discard.min((head.len() / AudioBuffer::CHANNELS) as u64);
        discard -= take;
        head.drain(..take as usize * AudioBuffer::CHANNELS);
        if ended {
            return Ok(Arc::new(AudioBuffer::complete_i16(head)));
        }
    }
    let ended = decoder.decode(&mut head, head_seconds * SAMPLE_RATE as usize)?;
    #[cfg(target_os = "vita")]
    let ended = ended && !matches!(&continuation, Some(AudioContinuation::Playlist(_)));
    if ended {
        return Ok(Arc::new(AudioBuffer::complete_i16(head)));
    }
    // The Vita worker is safe here because high-speed playback suppresses new
    // audio opens before they reach this function. Keep the tail progressive
    // so normal-speed voices, effects and BGM are not truncated to one second.
    let buffer = Arc::new(AudioBuffer {
        head,
        rest: RwLock::new(AudioTail::default()),
        complete: AtomicBool::new(false),
        consumed: bounded.then(|| std::sync::atomic::AtomicUsize::new(0)),
        playback_rate: std::sync::atomic::AtomicU32::new(1.0f32.to_bits()),
    });
    buffer.set_playback_rate(rate);
    let weak = Arc::downgrade(&buffer);
    #[cfg(not(target_os = "vita"))]
    let spawned = std::thread::Builder::new()
        .name("audio-decode".into())
        .spawn(move || finish(decoder, weak))
        .map(|_| ());
    #[cfg(target_os = "vita")]
    let spawned = (|| {
        let job = AudioJob {
            decoder,
            continuation,
            buffer: weak,
        };
        if let Some(pool) = dedicated_pool {
            pool.submit(job);
            return Ok(());
        }
        let mut pool = AUDIO_POOL.lock().unwrap_or_else(|e| e.into_inner());
        if pool.is_none() {
            *pool = Some(AudioPool::new(2)?);
        }
        pool.as_ref().expect("audio pool initialised").submit(job);
        Ok::<(), std::io::Error>(())
    })();
    if let Err(err) = spawned {
        // No thread to be had: the sound is its head and no more, which is a
        // short sound rather than a stuck one.
        log::warn!("no thread to decode the rest of a sound on: {err}");
        buffer.complete.store(true, Ordering::Release);
    }
    Ok(buffer)
}

/// The worker: everything after the head, in slices so it can notice that
/// nobody wants the clip any more.
#[cfg(not(target_os = "vita"))]
fn finish(mut decoder: Decoder, buffer: Weak<AudioBuffer>) {
    // A second of audio at a time; a check of the weak count between them is
    // nothing next to decoding one.
    let slice = TAIL_SECONDS * SAMPLE_RATE as usize;
    loop {
        if buffer.strong_count() == 0 {
            return;
        }
        let mut spare = None;
        let mut full = false;
        if let Some(buffer) = buffer.upgrade() {
            if let Some(consumed) = &buffer.consumed {
                let consumed = consumed.load(Ordering::Acquire);
                let head = buffer.head.len();
                let mut tail = buffer.rest.write().expect("audio tail lock poisoned");
                spare = tail.discard_before(
                    consumed
                        .saturating_mul(CHANNELS as usize)
                        .saturating_sub(head),
                );
                let decoded_frames = (head + tail.len) / CHANNELS as usize;
                full = decoded_frames.saturating_sub(consumed) >= 8 * SAMPLE_RATE as usize;
            }
        }
        if full {
            // No Arc is held while waiting: channel replacement/drop must be
            // able to stop this worker, including while playback is paused.
            std::thread::sleep(std::time::Duration::from_millis(4));
            continue;
        }
        let mut chunk = spare.unwrap_or_else(|| Vec::with_capacity(slice * CHANNELS as usize));
        let decoded = decoder.decode(&mut chunk, slice);
        if let Some(buffer) = buffer.upgrade() {
            buffer
                .rest
                .write()
                .expect("audio tail lock poisoned")
                .push(chunk);
        } else {
            return;
        }
        match decoded {
            Ok(false) => continue,
            Ok(true) => break,
            Err(err) => {
                log::warn!("decoding the rest of a sound: {err}; it ends where it got to");
                break;
            }
        }
    }
    if let Some(buffer) = buffer.upgrade() {
        buffer.complete.store(true, Ordering::Release);
    }
}

/// An open clip, part-way or not at all decoded.
struct Decoder {
    state: AudioState,
    /// The audio stream's index, against packets of other streams.
    index: c_int,
    /// Whether the demuxer has run out and the decoder been flushed.
    flushed: bool,
    // Declared last so it is dropped last: the format context reads through it.
    _io: Box<MemoryIo>,
}

// Every pointer in `state` is owned by this decoder alone, and the one thread
// that holds it is the only one that touches them.
unsafe impl Send for Decoder {}

impl Decoder {
    fn open(data: Vec<u8>) -> Result<Decoder, Error> {
        // Vita's FFmpeg build may leave both AVCodecParameters and
        // AVCodecContext audio metadata unset for Vorbis until packet decode.
        // The identification header is self-describing, so use it as a
        // conservative fallback for the resampler setup.
        let vorbis = probe_vorbis_identification(&data);
        Self::open_io(MemoryIo::new(data)?, vorbis)
    }

    fn open_shared(data: Arc<Vec<u8>>) -> Result<Decoder, Error> {
        let vorbis = probe_vorbis_identification(&data);
        Self::open_io(MemoryIo::shared(data)?, vorbis)
    }

    fn open_io(io: Box<MemoryIo>, vorbis: Option<(c_int, c_int)>) -> Result<Decoder, Error> {
        let mut state = AudioState::default();

        // SAFETY: `state` frees everything it owns on drop, including on the
        // early returns below, and `io` outlives the format context because
        // the decoder drops it last.
        unsafe {
            let format = ffi::avformat_alloc_context();
            if format.is_null() {
                return Err(Error::Alloc("AVFormatContext"));
            }
            (*format).pb = io.context();
            (*format).flags |= ffi::AVFMT_FLAG_CUSTOM_IO as c_int;

            let mut format_ptr = format;
            let code = ffi::avformat_open_input(
                &mut format_ptr,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
            );
            if code < 0 {
                return Err(Error::Ffmpeg {
                    what: "avformat_open_input",
                    code,
                });
            }
            state.format = format_ptr;

            // The OGG/Vorbis stream header already contains the codec, rate,
            // and channel count. On Vita, find_stream_info scans and decodes
            // a large part of the file to estimate duration, which made a
            // short menu click take tens of seconds to become usable. Use the
            // stream table populated by avformat_open_input for Vorbis and
            // retain the full probe for other container/codec combinations.
            let mut index = ffi::av_find_best_stream(
                state.format,
                ffi::AVMEDIA_TYPE_AUDIO,
                -1,
                -1,
                std::ptr::null_mut(),
                0,
            );
            if index < 0 {
                let code = ffi::avformat_find_stream_info(state.format, std::ptr::null_mut());
                Error::check("avformat_find_stream_info", code)?;
                index = ffi::av_find_best_stream(
                    state.format,
                    ffi::AVMEDIA_TYPE_AUDIO,
                    -1,
                    -1,
                    std::ptr::null_mut(),
                    0,
                );
            }
            if index < 0 {
                return Err(Error::NoStream("audio"));
            }

            let stream = *(*state.format).streams.offset(index as isize);
            let params = (*stream).codecpar;
            let decoder = ffi::avcodec_find_decoder((*params).codec_id);
            if decoder.is_null() {
                return Err(Error::NoDecoder(format!("{:?}", (*params).codec_id)));
            }

            state.codec = ffi::avcodec_alloc_context3(decoder);
            if state.codec.is_null() {
                return Err(Error::Alloc("AVCodecContext"));
            }
            Error::check(
                "avcodec_parameters_to_context",
                ffi::avcodec_parameters_to_context(state.codec, params),
            )?;
            Error::check(
                "avcodec_open2",
                ffi::avcodec_open2(state.codec, decoder, std::ptr::null_mut()),
            )?;

            // Target layout: interleaved stereo f32 at the mixer rate. Some
            // Vita FFmpeg decoders leave ch_layout zeroed even though the
            // codec has a usable channel count. swr_alloc_set_opts2 rejects
            // that layout with EINVAL, so validate it and provide a default
            // layout when necessary.
            let codec_layout = &(*state.codec).ch_layout;
            let params_layout = &(*params).ch_layout;
            let codec_layout_valid = ffi::av_channel_layout_check(codec_layout) != 0;
            let params_layout_valid = ffi::av_channel_layout_check(params_layout) != 0;
            let is_vorbis = (*params).codec_id == ffi::AV_CODEC_ID_VORBIS;
            let input_channels = if let Some((_, channels)) = vorbis {
                channels
            } else if is_vorbis {
                2
            } else if codec_layout_valid {
                codec_layout.nb_channels
            } else {
                params_layout.nb_channels
            };
            let input_rate = if let Some((rate, _)) = vorbis {
                rate
            } else if is_vorbis {
                44_100
            } else if (*state.codec).sample_rate > 0 {
                (*state.codec).sample_rate
            } else {
                // The School Days OGG assets are Vorbis 44.1 kHz. Vita's
                // FFmpeg 9 build can leave both container and codec rates at
                // zero, but the Vorbis decoder still emits that format.
                44_100
            };
            let input_format = if is_vorbis {
                ffi::AV_SAMPLE_FMT_FLTP
            } else if (*state.codec).sample_fmt != ffi::AV_SAMPLE_FMT_NONE {
                (*state.codec).sample_fmt
            } else {
                (*params).format as ffi::AVSampleFormat
            };
            log::debug!(
                "audio resampler input: vorbis={} header={:?} rate={} channels={} format={:?}",
                is_vorbis,
                vorbis,
                input_rate,
                input_channels,
                input_format
            );
            log::debug!(
                "audio input: codec={:?} ctx_rate={} ctx_format={:?} ctx_layout_order={:?} ctx_channels={} ctx_valid={} params_rate={} params_format={:?} params_layout_order={:?} params_channels={} params_valid={}",
                (*state.codec).codec_id,
                (*state.codec).sample_rate,
                (*state.codec).sample_fmt,
                codec_layout.order,
                codec_layout.nb_channels,
                codec_layout_valid,
                (*params).sample_rate,
                (*params).format,
                params_layout.order,
                params_layout.nb_channels,
                params_layout_valid
            );

            let mut input_layout: ffi::AVChannelLayout = std::mem::zeroed();
            if let Some((_, channels)) = vorbis {
                ffi::av_channel_layout_default(&mut input_layout, channels);
            } else if is_vorbis {
                ffi::av_channel_layout_default(&mut input_layout, 2);
            } else if codec_layout_valid {
                Error::check(
                    "av_channel_layout_copy",
                    ffi::av_channel_layout_copy(&mut input_layout, codec_layout),
                )?;
            } else if params_layout_valid {
                Error::check(
                    "av_channel_layout_copy",
                    ffi::av_channel_layout_copy(&mut input_layout, params_layout),
                )?;
            } else {
                let channels = input_channels.max(2);
                log::warn!(
                    "audio decoder supplied invalid channel layout (ctx order={:?}, ctx channels={}, params valid={}); using default {}-channel layout",
                    codec_layout.order,
                    codec_layout.nb_channels,
                    params_layout_valid,
                    channels
                );
                ffi::av_channel_layout_default(&mut input_layout, channels);
            }

            let mut out_layout: ffi::AVChannelLayout = std::mem::zeroed();
            ffi::av_channel_layout_default(&mut out_layout, CHANNELS as c_int);

            let mut resampler: *mut ffi::SwrContext = std::ptr::null_mut();
            let swr_code = ffi::swr_alloc_set_opts2(
                &mut resampler,
                &out_layout,
                ffi::AV_SAMPLE_FMT_S16,
                SAMPLE_RATE as c_int,
                &input_layout,
                if input_format == ffi::AV_SAMPLE_FMT_NONE {
                    ffi::AV_SAMPLE_FMT_FLTP
                } else {
                    input_format
                },
                input_rate,
                0,
                std::ptr::null_mut(),
            );
            ffi::av_channel_layout_uninit(&mut input_layout);
            ffi::av_channel_layout_uninit(&mut out_layout);
            Error::check("swr_alloc_set_opts2", swr_code)?;
            state.resampler = resampler;
            state.input_rate = input_rate;
            Error::check("swr_init", ffi::swr_init(state.resampler))?;

            state.packet = ffi::av_packet_alloc();
            state.frame = ffi::av_frame_alloc();
            if state.packet.is_null() || state.frame.is_null() {
                return Err(Error::Alloc("AVPacket/AVFrame"));
            }

            Ok(Decoder {
                state,
                index,
                flushed: false,
                _io: io,
            })
        }
    }

    /// ASF timestamps are rounded. Count 2048-sample WMA v2 frames instead,
    /// leaving at least 500ms for the reservoir and overlap after the largest
    /// possible packet (15 frames, 697ms).
    #[cfg(target_os = "vita")]
    fn skip_wma_packets(&mut self, offset: u64) -> Result<Option<u64>, Error> {
        let state = &self.state;
        let mut samples = 0u64;
        let mut skipped = 0u64;
        // SAFETY: fresh, exclusively owned decoder. Packet data is inspected
        // before unref. Only use the superframe count for reservoir streams.
        unsafe {
            let codec = &*state.codec;
            if codec.codec_id != ffi::AV_CODEC_ID_WMAV2
                || codec.sample_rate != 44100
                || codec.extradata_size < 6
                || codec.extradata.is_null()
                || *codec.extradata.add(4) & 2 == 0
            {
                return Ok(Some(0));
            }
            while offset - skipped > u64::from(SAMPLE_RATE) * 12 / 10 {
                let code = ffi::av_read_frame(state.format, state.packet);
                if code == ffi::AVERROR_EOF {
                    return Ok(None);
                }
                Error::check("av_read_frame (WMA skip)", code)?;
                let packet = &*state.packet;
                if packet.stream_index == self.index {
                    let count = if packet.size == codec.block_align
                        && packet.size > 0
                        && !packet.data.is_null()
                    {
                        *packet.data & 15
                    } else {
                        0
                    };
                    if count == 0 {
                        ffi::av_packet_unref(state.packet);
                        return Err(Error::Audio("unsupported WMA superframe".into()));
                    }
                    samples += u64::from(count) * 2048;
                    skipped = (samples * u64::from(SAMPLE_RATE) + 22050) / 44100;
                }
                ffi::av_packet_unref(state.packet);
            }
        }
        Ok(Some(skipped))
    }

    /// Appends decoded frames to `out` until at least `frames` more are there
    /// or the clip ends, answering whether it ended. Stops on a packet
    /// boundary, so it may go a packet past `frames`.
    fn decode(&mut self, out: &mut Vec<i16>, frames: usize) -> Result<bool, Error> {
        if self.flushed {
            return Ok(true);
        }
        let goal = out
            .len()
            .saturating_add(frames.saturating_mul(AudioBuffer::CHANNELS));
        let state = &self.state;
        // SAFETY: `state` was fully initialised by `open` and is only used
        // here, by whichever thread holds the decoder.
        unsafe {
            while out.len() < goal {
                let code = ffi::av_read_frame(state.format, state.packet);
                if code == ffi::AVERROR_EOF {
                    // Flush the decoder, then the resampler's own tail.
                    ffi::avcodec_send_packet(state.codec, std::ptr::null());
                    drain(state, out)?;
                    flush_resampler(state, out)?;
                    self.flushed = true;
                    return Ok(true);
                }
                Error::check("av_read_frame", code)?;

                if (*state.packet).stream_index != self.index {
                    ffi::av_packet_unref(state.packet);
                    continue;
                }
                let send = ffi::avcodec_send_packet(state.codec, state.packet);
                ffi::av_packet_unref(state.packet);
                Error::check("avcodec_send_packet", send)?;
                drain(state, out)?;
            }
        }
        Ok(false)
    }
}

/// Pulls every frame the decoder currently has and resamples it.
///
/// # Safety
/// `state` must be fully initialised.
unsafe fn drain(state: &AudioState, out: &mut Vec<i16>) -> Result<(), Error> {
    loop {
        let code = unsafe { ffi::avcodec_receive_frame(state.codec, state.frame) };
        if code == ffi::AVERROR_EOF || code == ffi::AVERROR(ffi::EAGAIN) {
            return Ok(());
        }
        Error::check("avcodec_receive_frame", code)?;
        unsafe {
            resample(
                state,
                (*state.frame).extended_data as *const *const u8,
                (*state.frame).nb_samples,
                out,
            )?;
            ffi::av_frame_unref(state.frame);
        }
    }
}

/// Pushes buffered samples out of the resampler at end of stream.
///
/// # Safety
/// `state` must be fully initialised.
unsafe fn flush_resampler(state: &AudioState, out: &mut Vec<i16>) -> Result<(), Error> {
    unsafe { resample(state, std::ptr::null(), 0, out) }
}

/// Converts `in_samples` frames of input to the mixer format and appends them.
///
/// # Safety
/// `input` must point at `in_samples` frames in the decoder's format, or be null
/// to flush.
unsafe fn resample(
    state: &AudioState,
    input: *const *const u8,
    in_samples: c_int,
    out: &mut Vec<i16>,
) -> Result<(), Error> {
    let input_samples = i64::from(in_samples);
    if input_samples < 0 || input_samples > MAX_RESAMPLE_INPUT_FRAMES {
        let message = format!("input frames {in_samples} exceed limit {MAX_RESAMPLE_INPUT_FRAMES}");
        log::error!("audio resampler rejected input: {message}");
        return Err(Error::Audio(message));
    }

    let input_rate = i64::from(state.input_rate);
    if input_rate <= 0 {
        let message = format!("invalid input sample rate {}", state.input_rate);
        log::error!("audio resampler rejected input: {message}");
        return Err(Error::Audio(message));
    }

    // swr_get_delay() is measured in input samples when passed the input
    // rate. This is the same conservative bound recommended by FFmpeg, but
    // calculated in i64 before converting to a Rust Vec length.
    let delay = unsafe { ffi::swr_get_delay(state.resampler, input_rate) };
    if delay < 0 || delay > MAX_RESAMPLE_INPUT_FRAMES {
        let message =
            format!("resampler delay {delay} is outside 0..={MAX_RESAMPLE_INPUT_FRAMES} ");
        log::error!(
            "audio resampler rejected delay: {message}; in_samples={in_samples} input_rate={input_rate}"
        );
        return Err(Error::Audio(message));
    }
    let bound = delay
        .checked_add(input_samples)
        .and_then(|total| {
            // av_rescale_rnd avoids overflowing the intermediate product.
            let scaled = unsafe {
                ffi::av_rescale_rnd(total, i64::from(SAMPLE_RATE), input_rate, ffi::AV_ROUND_UP)
            };
            (scaled >= 0).then_some(scaled)
        })
        .ok_or_else(|| Error::Audio("resampler output bound overflow".into()))?;

    // Keep calling swr_get_out_samples: it is the safest capacity when it is
    // sane. Vita's FFmpeg build has also returned an enormous positive value
    // for a valid Vorbis frame, so fall back to the independently calculated
    // bound instead of trusting an impossible result for allocation.
    let reported = unsafe { ffi::swr_get_out_samples(state.resampler, in_samples) };
    let reported = Error::check("swr_get_out_samples", reported)?;
    let reported = i64::from(reported);
    let abnormal =
        reported > MAX_RESAMPLE_OUTPUT_FRAMES || (bound > 0 && reported > bound.saturating_mul(4));
    if abnormal && !state.capacity_anomaly_logged.swap(true, Ordering::Relaxed) {
        log::error!(
            "audio resampler returned abnormal capacity: reported={} calculated={} delay={} in_samples={} input_rate={} output_rate={}; using bounded capacity",
            reported,
            bound,
            delay,
            in_samples,
            input_rate,
            SAMPLE_RATE
        );
    }
    let capacity = if reported > MAX_RESAMPLE_OUTPUT_FRAMES {
        bound
    } else {
        reported.max(bound)
    };
    if capacity > MAX_RESAMPLE_OUTPUT_FRAMES {
        let message =
            format!("output frames {capacity} exceed limit {MAX_RESAMPLE_OUTPUT_FRAMES} ");
        log::error!(
            "audio resampler rejected capacity: {message}; reported={} calculated={} delay={} in_samples={} input_rate={} output_rate={}",
            reported,
            bound,
            delay,
            in_samples,
            input_rate,
            SAMPLE_RATE
        );
        return Err(Error::Audio(message));
    }

    let capacity = usize::try_from(capacity)
        .map_err(|_| Error::Audio(format!("output frames {capacity} do not fit usize")))?;
    if capacity == 0 {
        return Ok(());
    }

    let base = out.len();
    let samples = capacity
        .checked_mul(AudioBuffer::CHANNELS)
        .and_then(|count| base.checked_add(count))
        .ok_or_else(|| Error::Audio("output sample buffer length overflow".into()))?;
    #[cfg(target_os = "vita")]
    if samples > out.capacity() {
        // Vec's geometric growth can reserve nearly twice a minutes-long
        // ambience track, and realloc needs the old and new blocks alive at
        // once. Grow in one-second PCM increments on the handheld instead.
        let chunk = SAMPLE_RATE as usize * AudioBuffer::CHANNELS;
        let target = samples.div_ceil(chunk) * chunk;
        out.try_reserve_exact(target - out.len()).map_err(|err| {
            Error::Audio(format!("reserving PCM buffer ({target} samples): {err}"))
        })?;
    }
    out.resize(samples, 0);

    let written = unsafe {
        // One plane: the output format is interleaved, so swr_convert wants an
        // array of exactly one pointer.
        let dst: [*mut u8; 1] = [out.as_mut_ptr().add(base).cast::<u8>()];
        ffi::swr_convert(
            state.resampler,
            dst.as_ptr(),
            capacity as c_int,
            input,
            in_samples,
        )
    };
    let written = usize::try_from(Error::check("swr_convert", written)?)
        .map_err(|_| Error::Audio("swr_convert returned a negative sample count".into()))?;
    let written_samples = written
        .checked_mul(AudioBuffer::CHANNELS)
        .and_then(|count| base.checked_add(count))
        .ok_or_else(|| Error::Audio("converted sample buffer length overflow".into()))?;
    out.truncate(written_samples);
    Ok(())
}

/// Owns the ffmpeg state for one decode, freeing it on drop.
#[derive(Default)]
struct AudioState {
    format: *mut ffi::AVFormatContext,
    codec: *mut ffi::AVCodecContext,
    resampler: *mut ffi::SwrContext,
    packet: *mut ffi::AVPacket,
    frame: *mut ffi::AVFrame,
    input_rate: c_int,
    capacity_anomaly_logged: AtomicBool,
}

impl Drop for AudioState {
    fn drop(&mut self) {
        // SAFETY: ffmpeg's free functions accept null and no-op.
        unsafe {
            if !self.frame.is_null() {
                ffi::av_frame_free(&mut self.frame);
            }
            if !self.packet.is_null() {
                ffi::av_packet_free(&mut self.packet);
            }
            if !self.resampler.is_null() {
                ffi::swr_free(&mut self.resampler);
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
