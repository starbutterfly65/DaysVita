//! The audio mixer.
//!
//! `DX8SOUND.INI` declares the output format as 44.1 kHz, 16-bit, stereo, and
//! everything is decoded to that up front, so mixing is a straight sum. The
//! channel layout follows the script commands rather than anything in the
//! engine's own design:
//!
//! * one **BGM** channel, driven by `[PlayBgm]`
//! * nine **SE** slots, addressed by number in `[PlaySe]` — and slot 8 is also
//!   what `[EndBGM]` plays into
//! * one **voice** channel, driven by `[PlayVoice]`
//!
//! Scripts hand the SE slots a `Voice...` path fairly often — the game reuses
//! the SE slots for lines that are not lip-synced — so they are not
//! special-cased for sound effects.
//!
//! Those are the script's channels, and they are the ones
//! [`Mixer::pause_script`] holds. The menus' own sounds go to a channel beside
//! them ([`Mixer::play_system_se`]), because in the original they are a
//! different object: the script's slots belong to the timeline, the menus' run
//! hangs off the engine at `+0x540`, and a menu that is up over a paused script
//! still clicks.
//!
//! # The three volume options
//!
//! Each channel here belongs to exactly one of the Sound tab's sliders, and
//! which one is recovered rather than guessed — every sound object asks
//! `_GetMasterVolume@4` for a category, and the category is the slider:
//!
//! ```text
//! category 0  VoiceVolume   the voice list at +0x364      FUN_0043c900
//! category 1  SeVolume      the nine slots at +0x39c      FUN_0043ea80
//!                           the menus' own run at +0x540  FUN_00429c80
//! category 2  BgmVolume     the script streams at +0x304  FUN_00429250
//! category 3  (muted)       a fixed level of 2
//! ```
//!
//! So the menus are on the **sound-effect** slider. `Mute` swaps category 3 in
//! for the script's three, which is an attenuation; the menus' run is not
//! swept at all, and is silenced one sound at a time instead — see
//! [`crate::install::config::Config::system_se_gain`]. See
//! [`crate::install::config::Config::centibels`] for what a level is worth.

use crate::media::AudioBuffer;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};

/// How many `[PlaySe]` slots exist, and the number a script may write.
///
/// `FUN_0043ea80` walks eight at `+0x39c` and then one more at `+0x3bc`, and
/// `[PlaySe]`'s own arm stores at `slot * 4 + 0x39c` with **no adjustment and
/// no bounds check** — so the slot in the script is the index, `0` included,
/// and `8` lands on that ninth pointer. Retail scripts use every one of 0 to 8.
///
/// A slot above 8 would run off the end of the run in the original, over the
/// pointer `[PlayBgm]` keeps at `+0x3c4`. No shipped script does it, so nothing
/// here reproduces that; [`Mixer::play_se`] logs and drops instead.
pub const SE_SLOTS: usize = 9;

/// The slot `[EndBGM]` plays into.
///
/// It is not a BGM stream at all. The `[EndBGM]` arm stores its sound at the
/// ninth slot — `this + 0x2b4`, which is `+0x39c + 8 * 4` — after stopping
/// whatever was there with `FUN_0043ebb0(timeline, 8)`, and opens it with
/// `FUN_00442bf0(obj, path, NULL, 0)`: no `_int`/`_loop` pair and no looping,
/// exactly as `[PlaySe]` does. So it is a one-shot on the sound-effect slider,
/// and a `[PlaySe]` on slot 8 cuts it off.
pub const END_BGM_SLOT: u8 = 8;

/// The playback rate above which the original stops letting script audio be heard.
///
/// `FUN_004433d0` is the stream's rate setter, and before it forwards the rate
/// it compares it against the **double** at `0x004d5080` — `FCOMP double ptr`,
/// and the eight bytes there are `4.0`. Above that it latches `+0x40` and calls
/// the mute helper `FUN_00443650(this, 1)`; at or below it, it restores
/// whatever `_GetMute@0` says. The Vita port keeps all script audio audible at
/// these rates; bounded prefetching keeps voice/effect decode work off the
/// render thread where possible.
///
/// Read as a 4-byte float those bytes are `0.0`, which would make every rate
/// mute. The operand width is the authority.
///
/// [`SPEEDS`]: crate::ui::bar::SPEEDS
pub const MUTE_ABOVE: f32 = 4.0;

fn script_audio_is_silent(rate: f32, vita_build: bool) -> bool {
    rate > MUTE_ABOVE && !vita_build
}

fn dialogue_is_suppressed(rate: f32, vita_build: bool) -> bool {
    vita_build && rate > MUTE_ABOVE
}

/// One playing sound.
struct Voice {
    buffer: Arc<AudioBuffer>,
    /// Position in sample frames. Fractional because the playback rate the
    /// speed widgets select resamples every channel — see [`MixerState::rate`].
    position: f64,
    /// Script sample-frame origin; None for menu/backlog playback.
    timeline_start: Option<i128>,
    /// A real decoder wait since the last clock update permits PCM catch-up.
    starved: bool,
    /// Buffer to switch to when this one ends, used for BGM intro -> loop.
    then: Option<Arc<AudioBuffer>>,
    /// Restart at the end instead of stopping.
    repeat: bool,
    volume: f32,
    /// Held where it is, neither heard nor advanced. See
    /// [`Mixer::pause_script`].
    paused: bool,
    end_frame: Option<usize>,
}

impl Voice {
    fn once(buffer: Arc<AudioBuffer>, volume: f32) -> Voice {
        Voice {
            buffer,
            position: 0.0,
            timeline_start: None,
            starved: false,
            then: None,
            repeat: false,
            volume,
            paused: false,
            end_frame: None,
        }
    }

    /// Advances to the next source frame, saying whether there is one to
    /// play, the voice is waiting for one, or it has finished. The wrap keeps
    /// the fractional part, so a resampled loop does not drift or click at
    /// the seam.
    ///
    /// The end of what is decoded is only the end of the clip once the clip
    /// is complete. Before that it is the head of a clip whose rest is still
    /// being decoded — see `media::audio::decode_audio_progressive` — and the
    /// voice waits there, neither ending nor looping early.
    fn wrap(&mut self, frames: usize, complete: bool) -> Step {
        loop {
            if self.position < frames as f64 {
                return Step::Play;
            }
            if !complete {
                return Step::Wait;
            }
            // End of this buffer: move to the follow-on, loop, or stop.
            if let Some(next) = self.then.take() {
                self.position -= frames as f64;
                self.buffer = next;
                // The follow-on half of a BGM track is the looping half.
                self.repeat = true;
                return Step::Switch;
            }
            if self.repeat && !self.buffer.is_forward_only() && frames > 0 {
                self.position -= frames as f64;
                continue;
            }
            return Step::Done;
        }
    }

    /// Adds this voice's next sample frames into `out`, returning false once
    /// the voice has finished.
    ///
    /// `rate` is the playback rate: 1.0 reads one source frame per output
    /// frame, 2.0 reads two, and so on. `silent` advances the position without
    /// writing anything, which is how a muted-but-running stream stays in step
    /// with the timeline.
    fn mix_into(
        &mut self,
        out: &mut [f32],
        rate: f64,
        silent: bool,
        health: &mut AudioHealth,
    ) -> bool {
        // A paused stream is not silence with the clock running: the original
        // stops the buffer where it stands and starts it again from there.
        if self.paused {
            return true;
        }
        let channels = AudioBuffer::CHANNELS;
        self.buffer.set_playback_rate(rate as f32);
        let wanted = out.len() / channels;
        let mut written = 0usize;
        while written < wanted {
            let limit = self.end_frame.unwrap_or(usize::MAX);
            if self.position >= limit as f64 {
                return false;
            }
            self.buffer.consumed_until(self.position as usize);
            // Keep one published tail view for this section of the callback.
            // The decoder can append a block after this read lock is released.
            let buffer = self.buffer.clone();
            let Some(snapshot) = buffer.try_snapshot() else {
                self.starved = true;
                health.decoder_waits += 1;
                return true;
            };
            match self.wrap(snapshot.frames(), snapshot.is_complete()) {
                Step::Play => {}
                Step::Switch => continue,
                Step::Wait => {
                    self.starved = true;
                    health.decoder_waits += 1;
                    return true;
                }
                Step::Done => return false,
            }

            if rate == 1.0 && self.position.fract() == 0.0 {
                let at = self.position as usize;
                let run = snapshot.run(at);
                let take = (run.len() / channels)
                    .min(wanted - written)
                    .min(limit - at);
                if take == 0 {
                    return true;
                }
                if !silent {
                    let src = &run[..take * channels];
                    let dst = &mut out[written * channels..(written + take) * channels];
                    for (d, &s) in dst.iter_mut().zip(src) {
                        *d += (f32::from(s) / 32768.0) * self.volume;
                    }
                }
                self.position += take as f64;
                written += take;
                continue;
            }

            // Keep the published view across the whole resampled span, just
            // like the 1x fast path above. Taking a snapshot per output frame
            // used to acquire the tail lock and clone the Arc 48,000 times per
            // second per channel at 2x/4x.
            let available = snapshot.frames().min(limit);
            while written < wanted && self.position < available as f64 {
                if !silent {
                    // The final frame interpolates against itself, including
                    // at a progressive decode boundary. Wrap/switch afterwards.
                    let at = self.position as usize;
                    let next = (at + 1).min(available - 1);
                    let frac = (self.position - at as f64) as f32;
                    for channel in 0..channels {
                        let a = snapshot.sample(at * channels + channel);
                        let b = snapshot.sample(next * channels + channel);
                        out[written * channels + channel] += (a + (b - a) * frac) * self.volume;
                    }
                }
                self.position += rate;
                written += 1;
            }
        }
        true
    }

    fn sync_after_underrun(&mut self, now: u64, health: &mut AudioHealth) {
        if self.starved && !self.paused {
            if let Some(start) = self.timeline_start {
                let target = (i128::from(now) - start).max(0) as f64;
                if target > self.position {
                    health.sync_corrections += 1;
                    health.skipped_frames += (target - self.position) as u64;
                    self.position = target;
                }
                // A worker may already have resumed before this game-thread
                // update. Clear the debt here, not when PCM first reappears.
                self.starved = false;
            }
        }
    }
}

/// Counts events without logging or allocating on the audio callback thread.
#[derive(Debug, Default)]
pub struct AudioHealth {
    pub decoder_waits: u64,
    pub bgm_waits: u64,
    pub se_waits: u64,
    pub voice_waits: u64,
    pub sync_corrections: u64,
    pub skipped_frames: u64,
    pub clipped_samples: u64,
}

/// What a voice's next source frame is. See [`Voice::wrap`].
enum Step {
    /// There, at the position.
    Play,
    /// Not decoded yet. Nothing is written and the position holds.
    Wait,
    /// Switched to a different buffer; take a new snapshot.
    Switch,
    /// Past the end of a clip that has one.
    Done,
}

/// Mixer state, shared between the game thread and the audio callback.
#[derive(Default)]
pub struct MixerState {
    health: AudioHealth,
    bgm: Option<Voice>,
    bgm_key: Option<String>,
    se: [Option<Voice>; SE_SLOTS],
    /// Active voice lines. Retail keeps a line alive when the next one starts,
    /// so the final frames can overlap at a dialogue boundary.
    voice: Vec<Voice>,
    /// The menus' own sound. Outside the script's channels, so pausing the
    /// script does not silence a menu over it and a script cannot cut a click
    /// short by reusing a slot.
    system: Option<Voice>,
    /// One gain per Sound-tab slider, and the menus' own. Every sound in the
    /// original carries the level of the category it asks for, so these are
    /// applied per channel on the way into the sum rather than over the mix.
    gains: Gains,
    /// The playback rate the control bar's speed widgets select, as a
    /// multiplier on the source. `None` is 1x.
    ///
    /// `FUN_00424f90` hands the rate it stores at `engine + 0x538` to the
    /// script's audio through `FUN_00429500` -> `FUN_004433d0`, which sets the
    /// stream's rate with `FUN_0041a050` — a bare rate message (`0x8005`) on
    /// the sound object, so the original resamples and the pitch rises with the
    /// speed. Nothing time-stretches.
    rate: Option<f32>,
}

/// The gain each group of sounds plays at, as [`Mixer::set_gains`] was last
/// told.
///
/// Not the levels and not the settings: the linear factor the samples are
/// multiplied by, so the mixer needs to know nothing about the ladder.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gains {
    pub bgm: f32,
    pub se: f32,
    pub voice: f32,
    /// The menus' own sounds, which follow `SeVolume` but not `Mute`.
    pub system: f32,
}

impl Default for Gains {
    fn default() -> Gains {
        Gains {
            bgm: 1.0,
            se: 1.0,
            voice: 1.0,
            system: 1.0,
        }
    }
}

impl MixerState {
    fn rate(&self) -> f32 {
        self.rate.unwrap_or(1.0)
    }

    /// Every channel a script owns: the ones the pause holds.
    fn script_voices(&mut self) -> impl Iterator<Item = &mut Voice> {
        self.bgm
            .iter_mut()
            .chain(self.voice.iter_mut())
            .chain(self.se.iter_mut().flatten())
    }

    /// Sums every active channel into `out`, which arrives zeroed.
    fn render(&mut self, out: &mut [f32]) {
        out.fill(0.0);

        let rate = self.rate();
        // The desktop follows the original mute above 4x. Vita keeps music
        // and effects audible; dialogue is discarded on high-speed selection.
        let silent = script_audio_is_silent(rate, cfg!(target_os = "vita"));
        let rate = f64::from(rate);

        if let Some(v) = &mut self.bgm {
            v.volume = self.gains.bgm;
            let before = self.health.decoder_waits;
            if !v.mix_into(out, rate, silent, &mut self.health) {
                self.bgm = None;
                self.bgm_key = None;
            }
            self.health.bgm_waits += self.health.decoder_waits - before;
        }
        for slot in &mut self.se {
            if let Some(v) = slot {
                v.volume = self.gains.se;
                let before = self.health.decoder_waits;
                if !v.mix_into(out, rate, silent, &mut self.health) {
                    *slot = None;
                }
                self.health.se_waits += self.health.decoder_waits - before;
            }
        }
        let before = self.health.decoder_waits;
        self.voice.retain_mut(|v| {
            v.volume = self.gains.voice;
            v.mix_into(out, rate, silent, &mut self.health)
        });
        self.health.voice_waits += self.health.decoder_waits - before;
        // The menus are not on the rate-adjusted stream and are never muted by
        // it: the speed widgets belong to the script.
        if let Some(v) = &mut self.system {
            v.volume = self.gains.system;
            if !v.mix_into(out, 1.0, false, &mut self.health) {
                self.system = None;
            }
        }
        // Several channels can peak together; clamp rather than wrap.
        for s in out.iter_mut() {
            if *s > 1.0 || *s < -1.0 {
                self.health.clipped_samples += 1;
            }
            *s = s.clamp(-1.0, 1.0);
        }
    }
}

/// Handle used by the game thread to start and stop sounds.
#[derive(Clone, Default)]
pub struct Mixer {
    state: Arc<Mutex<MixerState>>,
    output_generation: Arc<AtomicU64>,
}

impl Mixer {
    pub fn new() -> Mixer {
        Mixer {
            state: Arc::default(),
            output_generation: Arc::default(),
        }
    }

    /// Called when a manual dialogue seek discards already queued SDL audio.
    pub fn discard_queued_output(&self) {
        self.output_generation.fetch_add(1, Ordering::Release);
    }

    pub fn output_generation(&self) -> u64 {
        self.output_generation.load(Ordering::Acquire)
    }

    fn with<R>(&self, f: impl FnOnce(&mut MixerState) -> R) -> R {
        let mut guard = self.state.lock().expect("mixer mutex poisoned");
        f(&mut guard)
    }

    /// Starts background music: `intro` once if present, then `looped` forever.
    pub fn play_bgm(&self, intro: Option<Arc<AudioBuffer>>, looped: Arc<AudioBuffer>) {
        self.start_bgm(None, intro, looped, None);
    }

    /// Plays a script BGM against its frame clock so a forward-decoder stall
    /// can catch up to the picture clock once PCM is available again.
    pub fn play_bgm_on_timeline(
        &self,
        intro: Option<Arc<AudioBuffer>>,
        looped: Arc<AudioBuffer>,
        start: u64,
        now: u64,
    ) {
        self.start_bgm(None, intro, looped, Some((start, now)));
    }

    pub fn play_bgm_named_on_timeline(
        &self,
        key: String,
        intro: Option<Arc<AudioBuffer>>,
        looped: Arc<AudioBuffer>,
        start: u64,
        now: u64,
    ) {
        self.start_bgm(Some(key), intro, looped, Some((start, now)));
    }

    pub fn bgm_is_playing(&self, key: &str) -> bool {
        self.with(|s| s.bgm.is_some() && s.bgm_key.as_deref() == Some(key))
    }

    /// Repeated script commands for the same resolved track keep its clock.
    pub fn play_bgm_named(
        &self,
        key: String,
        intro: Option<Arc<AudioBuffer>>,
        looped: Arc<AudioBuffer>,
    ) {
        self.start_bgm(Some(key), intro, looped, None);
    }

    fn start_bgm(
        &self,
        key: Option<String>,
        intro: Option<Arc<AudioBuffer>>,
        looped: Arc<AudioBuffer>,
        timeline: Option<(u64, u64)>,
    ) {
        self.with(|s| {
            if key.is_some() && s.bgm.is_some() && s.bgm_key == key {
                return;
            }
            s.bgm_key = key;
            let mut bgm = match intro {
                Some(intro) => Voice {
                    buffer: intro,
                    position: 0.0,
                    timeline_start: None,
                    starved: false,
                    then: Some(looped),
                    repeat: false,
                    volume: 1.0,
                    paused: false,
                    end_frame: None,
                },
                None => Voice {
                    repeat: true,
                    ..Voice::once(looped, 1.0)
                },
            };
            if let Some((start, now)) = timeline {
                bgm.position = now.saturating_sub(start) as f64;
                bgm.timeline_start = Some(i128::from(start));
            }
            s.bgm = Some(bgm);
        });
    }

    pub fn stop_bgm(&self) {
        self.with(|s| {
            s.bgm = None;
            s.bgm_key = None;
        });
    }

    /// Plays a sound on one of the numbered slots.
    ///
    /// The slot is the script's own number and indexes the run directly — see
    /// [`SE_SLOTS`]. Starting a slot stops whatever it held, which is the
    /// original's `FUN_0043ebb0` before the store.
    pub fn play_se(&self, slot: u8, buffer: Arc<AudioBuffer>) {
        let index = slot as usize;
        if index >= SE_SLOTS {
            log::warn!("[PlaySe] slot {slot} is past the {SE_SLOTS} the game has; ignoring");
            return;
        }
        self.with(|s| s.se[index] = Some(Voice::once(buffer, 1.0)));
    }

    /// Starts a late-dispatched one-shot at its timeline position. A render
    /// stall can deliver an old event several frames after its timestamp; the
    /// audio must catch up instead of adding that stall to the sound's tail.
    pub fn play_se_late(&self, slot: u8, buffer: Arc<AudioBuffer>, frames: usize) {
        let index = slot as usize;
        if index >= SE_SLOTS {
            return;
        }
        self.with(|s| {
            let mut voice = Voice::once(buffer, 1.0);
            voice.position = frames as f64;
            s.se[index] = Some(voice);
        });
    }

    /// Ends a timeline-owned one-shot when its script window closes.
    pub fn stop_se(&self, slot: u8) {
        let index = slot as usize;
        if index < SE_SLOTS {
            self.with(|s| s.se[index] = None);
        }
    }

    pub fn play_voice(&self, buffer: Arc<AudioBuffer>) {
        self.with(|s| s.voice.push(Voice::once(buffer, 1.0)));
    }

    pub fn play_voice_late(&self, buffer: Arc<AudioBuffer>, frames: usize) {
        self.with(|s| {
            let mut voice = Voice::once(buffer, 1.0);
            voice.position = frames as f64;
            s.voice.push(voice);
        });
    }

    /// A new Stage has a local clock starting at zero. Existing tails may
    /// finish, but must not be synchronised against this new clock's origin.
    pub fn begin_voice_timeline(&self) {
        self.with(|s| {
            for voice in &mut s.voice {
                voice.timeline_start = None;
            }
        });
    }

    /// Correct actual decoder-underrun drift. Healthy audio keeps its sample
    /// clock: the 24 Hz picture clock and device callbacks have different phases,
    /// so taking max(position, script_time) every pass cuts healthy waveforms.
    pub fn sync_voice_timeline(&self, now: u64) {
        self.with(|s| {
            for voice in &mut s.voice {
                voice.sync_after_underrun(now, &mut s.health);
            }
        });
    }

    /// Reanchors active script channels to a new local scene clock without
    /// changing their sample positions or correcting a healthy stream.
    pub fn reanchor_script_timeline(&self, now: u64) {
        self.with(|s| {
            for voice in s.script_voices() {
                voice.timeline_start = Some(i128::from(now) - voice.position as i128);
            }
        });
    }

    /// Corrects only channels that actually ran out of decoded PCM.
    pub fn sync_script_timeline(&self, now: u64) {
        self.with(|s| {
            let health = &mut s.health;
            if let Some(bgm) = &mut s.bgm {
                bgm.sync_after_underrun(now, health);
            }
            for voice in &mut s.voice {
                voice.sync_after_underrun(now, health);
            }
            for voice in &mut s.se {
                if let Some(voice) = voice {
                    voice.sync_after_underrun(now, health);
                }
            }
        });
    }

    pub fn play_voice_on_timeline(&self, buffer: Arc<AudioBuffer>, start: u64, now: u64) {
        self.play_voice_window(buffer, start, now, None);
    }

    /// The script can schedule an excerpt of a longer recording.
    pub fn play_voice_window(
        &self,
        buffer: Arc<AudioBuffer>,
        start: u64,
        now: u64,
        end: Option<u64>,
    ) {
        if end.is_some_and(|end| now >= end || end <= start) {
            return;
        }
        self.with(|s| {
            // Bring old lines to this boundary before adding the next line.
            // They may still have a legitimate short tail at this position.
            for voice in &mut s.voice {
                voice.sync_after_underrun(now, &mut s.health);
            }
            let mut voice = Voice::once(buffer, 1.0);
            voice.position = now.saturating_sub(start) as f64;
            voice.timeline_start = Some(i128::from(start));
            voice.end_frame = end.map(|end| (end - start).min(usize::MAX as u64) as usize);
            s.voice.push(voice);
        });
    }

    /// Plays one of the menus' own sounds, beside the script's channels.
    pub fn play_system_se(&self, buffer: Arc<AudioBuffer>) {
        self.with(|s| s.system = Some(Voice::once(buffer, 1.0)));
    }

    /// Silences the script's channels. Used when the timeline jumps, and when
    /// playback is left for good.
    ///
    /// The menus' own channel is left alone: a click that was still ringing
    /// when the screen changed rings out, as it does in the original, where it
    /// belongs to the menu module and not to the timeline being torn down.
    pub fn stop_all(&self) {
        self.with(|s| {
            s.bgm = None;
            s.bgm_key = None;
            s.voice.clear();
            s.se = Default::default();
        });
    }

    /// A natural scene transition ends dialogue/effects but carries the BGM.
    pub fn stop_scene_sounds(&self) {
        self.with(|s| {
            s.voice.clear();
            s.se = Default::default();
        });
    }

    /// Dialogue has its own channel. OP/ED vocals often use numbered SE slots.
    pub fn stop_dialogue(&self) {
        self.with(|s| s.voice.clear());
    }

    /// Holds every script channel where it stands.
    ///
    /// `FUN_00424910`, reached through `FUN_00424e20`, which everything that
    /// suspends playback calls first: host `+0xf4` (the bar's pause widget,
    /// `FUN_00424f40`), `+0xf8` (open a menu over the script, `FUN_0042a430`),
    /// `+0xfc` (skip) and `+0x100` (leave playback, `FUN_0042a500`). It folds
    /// the frames run so far into the clock's base and then pauses the engine's
    /// two script streams at `+0x304` and `+0x30c` and, through the timeline
    /// object at `+0x1e4` (`FUN_0043edd0`), its eight `FILMOBJ::BgmSound` slots
    /// at `+0x39c`, the one at `+0x3bc`, and the movie. Pausing is
    /// `FUN_004431e0` -> `FUN_0041a7a0`, which stops the buffer and latches
    /// `+0x28`; the position is kept.
    ///
    /// Nothing here is heard and nothing advances, so a script resumes on the
    /// frame it was interrupted on rather than a menu's worth of audio later.
    pub fn pause_script(&self) {
        self.with(|s| {
            for v in s.script_voices() {
                v.paused = true;
            }
        });
    }

    /// Drops paused script channels before a memory-heavy system menu opens.
    /// At high playback rates their decoded tails can keep large buffers alive
    /// even though no samples will be rendered while the menu is up.
    pub fn release_script(&self) {
        self.with(|s| {
            s.bgm = None;
            s.bgm_key = None;
            s.voice.clear();
            s.se = Default::default();
        });
    }

    /// Starts the script's channels again where [`Mixer::pause_script`] left
    /// them.
    ///
    /// `FUN_00424a10`, through `FUN_00424eb0`. Its six call sites — Ghidra's
    /// reference index and a raw scan of `.text` for `E8` displacements
    /// agree — are all paths back into playback: `FUN_00425550` case 8 (a menu
    /// the control bar opened was closed), `FUN_00426620` cases 7 and 9,
    /// `FUN_00426bd0` case 6, `FUN_00425bf0` and `FUN_00424f40`. Leaving
    /// playback for the title reaches none of them, so the sound stays stopped
    /// and the title screen is silent but for its own `[TitleBGM]`.
    pub fn resume_script(&self) {
        self.with(|s| {
            for v in s.script_voices() {
                v.paused = false;
            }
        });
    }

    /// Sets the gain each group plays at.
    ///
    /// Applied on the next block rather than to the sounds already started,
    /// which is what the original does too: every per-frame updater pushes the
    /// category's level onto its objects again, so a slider moved mid-line
    /// takes hold on the line in hand.
    pub fn set_gains(&self, gains: Gains) {
        let clamp = |g: f32| {
            if g.is_finite() {
                g.clamp(0.0, 1.0)
            } else {
                1.0
            }
        };
        self.with(|s| {
            s.gains = Gains {
                bgm: clamp(gains.bgm),
                se: clamp(gains.se),
                voice: clamp(gains.voice),
                system: clamp(gains.system),
            }
        });
    }

    /// What the groups are playing at now.
    pub fn gains(&self) -> Gains {
        self.with(|s| s.gains)
    }

    /// Sets the playback rate every channel is resampled at.
    ///
    /// The engine calls this from the control bar's speed widgets, so the
    /// audio keeps up with the timeline instead of playing on at 1x under a
    /// picture running four times as fast. The desktop follows the original
    /// mute above [`MUTE_ABOVE`]; Vita preserves BGM and every SE music slot.
    pub fn set_rate(&self, rate: f32) {
        self.set_rate_for_platform(rate, cfg!(target_os = "vita"));
    }

    fn set_rate_for_platform(&self, rate: f32, vita_build: bool) {
        let rate = if rate.is_finite() && rate > 0.0 {
            rate
        } else {
            1.0
        };
        self.with(|s| {
            s.rate = Some(rate);
            if dialogue_is_suppressed(rate, vita_build) {
                s.voice.clear();
            }
            for voice in s.script_voices() {
                voice.buffer.set_playback_rate(rate);
                if let Some(next) = &voice.then {
                    next.set_playback_rate(rate);
                }
            }
        });
    }

    /// Fills `out` with the next block of mixed audio.
    pub fn render(&self, out: &mut [f32]) {
        // Never park SDL's native Vita audio thread on a Rust lock.
        if let Ok(mut state) = self.state.try_lock() {
            state.render(out);
        } else {
            out.fill(0.0);
        }
    }

    pub fn take_audio_health(&self) -> AudioHealth {
        self.with(|s| std::mem::take(&mut s.health))
    }

    /// Called from the game thread, never from an audio callback.
    pub fn log_audio_health(&self) {
        let h = self.take_audio_health();
        if h.decoder_waits != 0 || h.sync_corrections != 0 || h.clipped_samples != 0 {
            log::info!("audio health: decoder_waits={} sync_corrections={} skipped_frames={} clipped_samples={} bgm_waits={} se_waits={} voice_waits={}",
                h.decoder_waits, h.sync_corrections, h.skipped_frames, h.clipped_samples,
                h.bgm_waits, h.se_waits, h.voice_waits);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;


    #[test]
    fn a_busy_mixer_silences_the_callback_and_can_render_again() {
        let mixer = Mixer::new();
        mixer.play_bgm(None, buffer(8, 0.25));
        let mut out = [1.0; 4];
        let guard = mixer.state.lock().unwrap();
        mixer.render(&mut out);
        assert_eq!(out, [0.0; 4]);
        drop(guard);
        mixer.render(&mut out);
        assert_eq!(out, [0.25; 4]);
    }

    fn buffer(frames: usize, value: f32) -> Arc<AudioBuffer> {
        Arc::new(AudioBuffer::complete(vec![
            value;
            frames * AudioBuffer::CHANNELS
        ]))
    }

    /// A ramp, so a resampled read is distinguishable from a plain one.
    ///
    /// The step is 1/256 because `render` clamps the mix to +/-1: a ramp in
    /// whole numbers would come back flattened and every rate would look the
    /// same.
    fn ramp(frames: usize) -> Arc<AudioBuffer> {
        let channels = AudioBuffer::CHANNELS;
        Arc::new(AudioBuffer::complete(
            (0..frames * channels).map(|i| step(i / channels)).collect(),
        ))
    }

    /// The ramp's value at source frame `n`.
    fn step(n: usize) -> f32 {
        n as f32 / 256.0
    }

    /// The left channel of each output frame.
    fn left(out: &[f32]) -> Vec<f32> {
        out.iter().step_by(AudioBuffer::CHANNELS).copied().collect()
    }

    /// 2x reads two source frames per output frame, so the ramp comes back
    /// stepping by two. This is the whole point: the audio keeps up with the
    /// picture instead of playing on at 1x underneath it.
    #[test]
    fn a_doubled_rate_reads_the_source_twice_as_fast() {
        let m = Mixer::new();
        m.set_rate(2.0);
        m.play_se(1, ramp(16));
        let mut out = vec![0.0; 4 * AudioBuffer::CHANNELS];
        m.render(&mut out);
        assert_eq!(left(&out), vec![step(0), step(2), step(4), step(6)]);
    }

    #[test]
    fn replacing_script_audio_keeps_the_selected_rate() {
        let m = Mixer::new();
        let mut out = vec![0.0; 4 * AudioBuffer::CHANNELS];
        for rate in [2.0, 4.0, 12.0, 24.0] {
            m.set_rate(rate);
            for _ in 0..3 {
                m.stop_all();
                m.play_se(1, ramp(128));
                m.render(&mut out);
                let expected = if script_audio_is_silent(rate, cfg!(target_os = "vita")) {
                    vec![0.0; 4]
                } else {
                    (0..4).map(|i| step(i * rate as usize)).collect()
                };
                assert_eq!(left(&out), expected, "rate {rate} after script change");
                m.pause_script();
                m.resume_script();
                m.release_script();
            }
        }
        m.set_rate(1.0);
        m.play_se(1, ramp(16));
        m.render(&mut out);
        assert_eq!(left(&out), vec![step(0), step(1), step(2), step(3)]);
    }

    #[test]
    fn timeline_catches_up_an_underrun_before_the_next_line_and_after_rate_change() {
        let m = Mixer::new();
        let old = Arc::new(AudioBuffer::pending(vec![8192; 2 * AudioBuffer::CHANNELS]));
        m.set_rate(4.0);
        m.play_voice_on_timeline(old.clone(), 0, 0);
        let mut out = vec![0.0; 4 * AudioBuffer::CHANNELS];
        m.render(&mut out); // Runs into the un-decoded frontier.
        old.arrive(vec![8192; 10 * AudioBuffer::CHANNELS]);
        m.set_rate(1.0);
        m.sync_voice_timeline(12); // The script kept moving during the wait.
        m.play_voice_on_timeline(buffer(8, 0.5), 12, 12);
        m.render(&mut out);
        assert!(out.iter().all(|&v| (v - 0.5).abs() < 1e-6));
    }

    #[test]
    fn streamed_bgm_catches_up_when_restoring_normal_speed_after_an_underrun() {
        let samples = |range: std::ops::Range<usize>| {
            range
                .flat_map(|frame| {
                    // Signed PCM is scaled by 1/32768. Match step(frame) = frame/256.
                    let value = (frame as i16) * 128;
                    [value, value]
                })
                .collect::<Vec<_>>()
        };
        let bgm = Arc::new(AudioBuffer::pending(samples(0..2)));
        let mixer = Mixer::new();
        mixer.set_rate(4.0);
        mixer.play_bgm_on_timeline(None, bgm.clone(), 0, 0);

        let mut out = vec![0.0; AudioBuffer::CHANNELS];
        mixer.render(&mut out);
        mixer.render(&mut out);
        assert_eq!(mixer.take_audio_health().bgm_waits, 1);

        bgm.publish(samples(2..20));
        mixer.set_rate(1.0);
        mixer.sync_script_timeline(12);
        let mut out = vec![0.0; 2 * AudioBuffer::CHANNELS];
        mixer.render(&mut out);
        assert_eq!(left(&out), vec![step(12), step(13)]);
        assert_eq!(mixer.take_audio_health().sync_corrections, 1);
    }

    #[test]
    fn timeline_preserves_real_tail_overlap_and_does_not_rewind_or_cross_stage_origins() {
        let m = Mixer::new();
        m.play_voice_on_timeline(buffer(8, 0.25), 100, 100);
        // Six frames actually reached the device before this script tick.
        m.render(&mut vec![0.0; 6 * AudioBuffer::CHANNELS]);
        m.sync_voice_timeline(106);
        m.play_voice_on_timeline(buffer(8, 0.5), 106, 106);
        let mut out = vec![0.0; 2 * AudioBuffer::CHANNELS];
        m.render(&mut out);
        assert!(out.iter().all(|&v| (v - 0.75).abs() < 1e-6));
        m.sync_voice_timeline(106); // An old clock sample cannot replay audio.
        m.render(&mut out);
        assert!(out.iter().all(|&v| (v - 0.5).abs() < 1e-6));
        m.begin_voice_timeline();
        m.sync_voice_timeline(10000); // Next script's unrelated local clock.
        m.render(&mut out);
        assert!(out.iter().all(|&v| (v - 0.5).abs() < 1e-6));
    }

    #[test]
    fn healthy_voice_is_sample_continuous_despite_picture_clock_phase_and_new_lines() {
        let m = Mixer::new();
        let reference = Mixer::new();
        let sound = Arc::new(AudioBuffer::complete(
            (0..8192)
                .flat_map(|n| {
                    let phase = n as f32 * 0.057;
                    [phase.sin() * 0.4, phase.cos() * 0.3]
                })
                .collect(),
        ));
        m.play_voice_on_timeline(sound.clone(), 0, 0);
        reference.play_voice(sound);
        for block in 0..12 {
            // A render tick can precede the next device callback by hundreds
            // of samples, without any decoder underrun or actual clock drift.
            m.sync_voice_timeline(block * 256 + 480);
            if block == 6 {
                m.play_voice_on_timeline(buffer(256, 0.0), block * 256, block * 256);
            }
            let mut out = vec![0.0; 256 * AudioBuffer::CHANNELS];
            let mut expected = out.clone();
            m.render(&mut out);
            reference.render(&mut expected);
            assert_eq!(out, expected, "healthy PCM jumped in block {block}");
        }
        let health = m.take_audio_health();
        assert_eq!(health.decoder_waits, 0);
        assert_eq!(health.sync_corrections, 0);
        assert_eq!(health.skipped_frames, 0);
    }

    #[test]
    fn underrun_debt_survives_pcm_resuming_before_the_next_game_tick() {
        let channels = AudioBuffer::CHANNELS;
        let samples = |range: std::ops::Range<usize>| {
            range
                .flat_map(|n| [(step(n) * 32768.0) as i16; 2])
                .collect()
        };
        let audio = Arc::new(AudioBuffer::pending(samples(0..2)));
        let m = Mixer::new();
        m.play_voice_on_timeline(audio.clone(), 0, 0);
        m.render(&mut vec![0.0; 5 * channels]); // Two frames, then decoder wait.
        audio.arrive(samples(2..32));
        m.render(&mut vec![0.0; 4 * channels]); // Device recovers before game tick.
        m.pause_script();
        m.sync_voice_timeline(12); // A pause must not consume the catch-up debt.
        m.resume_script();
        m.sync_voice_timeline(12);
        let mut out = vec![0.0; 2 * channels];
        m.render(&mut out);
        assert_eq!(left(&out), [step(12), step(13)]);
        let health = m.take_audio_health();
        assert_eq!(health.decoder_waits, 1);
        assert_eq!(health.sync_corrections, 1);
        assert_eq!(health.skipped_frames, 6);
    }

    #[test]
    fn scripted_voice_window_cuts_a_long_recording_at_the_end() {
        let m = Mixer::new();
        m.play_voice_window(buffer(24, 0.25), 100, 101, Some(104));
        let mut out = [0.0; 5 * AudioBuffer::CHANNELS];
        m.render(&mut out);
        assert_eq!(left(&out), [0.25, 0.25, 0.25, 0.0, 0.0]);

        m.play_voice_window(buffer(24, 0.25), 100, 105, Some(104));
        m.render(&mut out);
        assert_eq!(left(&out), [0.0; 5]);
    }

    #[test]
    fn voice_lines_overlap_at_a_dialogue_boundary() {
        let m = Mixer::new();
        m.play_voice_window(buffer(8, 0.25), 0, 0, Some(4));
        let mut out = vec![0.0; 2 * AudioBuffer::CHANNELS];
        m.render(&mut out);
        assert!(out.iter().all(|&sample| (sample - 0.25).abs() < 1e-6));

        // A new line starts before the previous line's tail has finished. The
        // retail engine keeps both sound objects alive for this overlap.
        m.play_voice_window(buffer(8, 0.5), 2, 2, Some(6));
        m.render(&mut out);
        assert!(out.iter().all(|&sample| (sample - 0.75).abs() < 1e-6));
        m.render(&mut out);
        assert_eq!(left(&out), [0.5, 0.5]);
    }

    /// The pause is not silence with the clock running: the stream stands
    /// still and starts again on the frame it stopped on, because the original
    /// stops the buffer and keeps its position (`FUN_004431e0` / `FUN_00443340`
    /// around the `+0x28` latch).
    #[test]
    fn a_paused_stream_stands_still_and_goes_on_where_it_stopped() {
        let m = Mixer::new();
        m.play_se(1, ramp(16));
        let mut out = vec![0.0; 2 * AudioBuffer::CHANNELS];
        m.render(&mut out);
        assert_eq!(left(&out), vec![step(0), step(1)]);

        m.pause_script();
        m.render(&mut out);
        assert_eq!(left(&out), vec![0.0, 0.0]);

        m.resume_script();
        m.render(&mut out);
        assert_eq!(left(&out), vec![step(2), step(3)]);
    }

    /// The menus are not the script. Their sounds are separate objects in the
    /// original, so a screen over a paused script still clicks — and it clicks
    /// at 1x, whatever speed the control bar was left at, including the two
    /// rates that silence the script's own streams.
    #[test]
    fn the_menus_sound_over_a_paused_script() {
        let m = Mixer::new();
        m.set_rate(24.0);
        m.play_se(1, buffer(16, 0.5));
        m.pause_script();
        m.play_system_se(ramp(16));
        let mut out = vec![0.0; 2 * AudioBuffer::CHANNELS];
        m.render(&mut out);
        assert_eq!(left(&out), vec![step(0), step(1)]);
    }

    /// 4x is the last audible rate, and it is audible.
    #[test]
    fn four_times_is_still_heard() {
        let m = Mixer::new();
        m.set_rate(MUTE_ABOVE);
        m.play_se(1, ramp(32));
        let mut out = vec![0.0; 3 * AudioBuffer::CHANNELS];
        m.render(&mut out);
        assert_eq!(left(&out), vec![step(0), step(4), step(8)]);
    }

    /// The desktop remains silent above the original threshold; Vita outputs
    /// the resampled stream at the same high rates.
    #[test]
    fn past_the_threshold_audio_is_kept_on_vita() {
        for rate in [12.0f32, 24.0] {
            let m = Mixer::new();
            m.set_rate(rate);
            m.play_se(1, ramp(256));
            let mut out = vec![0.0; 4 * AudioBuffer::CHANNELS];
            m.render(&mut out);
            if cfg!(target_os = "vita") {
                assert!(out.iter().any(|s| *s != 0.0), "{rate}x should be audible");
            } else {
                assert!(out.iter().all(|s| *s == 0.0), "{rate}x should be silent");
            }
            // Dropping back to 1x picks up where the fast stretch ended.
            m.set_rate(1.0);
            m.render(&mut out);
            assert_eq!(
                out[0],
                step(4 * rate as usize),
                "{rate}x resumed in the wrong place"
            );
        }
    }

    /// 1x is exactly what it was before rates existed — the fast path, and no
    /// interpolation of a signal that is not being resampled.
    #[test]
    fn one_times_is_unchanged() {
        let m = Mixer::new();
        m.play_se(1, ramp(4));
        let mut out = vec![0.0; 4 * AudioBuffer::CHANNELS];
        m.render(&mut out);
        assert_eq!(left(&out), vec![step(0), step(1), step(2), step(3)]);
    }

    /// A rate that could only come from a bug does not take the mixer with it.
    #[test]
    fn a_nonsense_rate_falls_back_to_1x() {
        for bad in [0.0f32, -2.0, f32::NAN, f32::INFINITY] {
            let m = Mixer::new();
            m.set_rate(bad);
            m.play_se(1, ramp(4));
            let mut out = vec![0.0; 2 * AudioBuffer::CHANNELS];
            m.render(&mut out);
            assert_eq!(left(&out), vec![step(0), step(1)], "rate {bad}");
        }
    }

    /// Looping BGM keeps the fractional position across the seam, so a
    /// resampled loop neither drifts nor lands on the same sample twice.
    #[test]
    fn a_resampled_loop_carries_its_fraction_over_the_seam() {
        let m = Mixer::new();
        m.set_rate(1.5);
        m.play_bgm(None, ramp(4));
        let mut out = vec![0.0; 5 * AudioBuffer::CHANNELS];
        m.render(&mut out);
        // 0, 1.5, 3.0, then the seam carries 4.5 - 4 = 0.5 over, then 2.0.
        let heard = left(&out);
        assert_eq!(heard[0], step(0));
        assert_eq!(heard[1], (step(1) + step(2)) / 2.0);
        assert_eq!(heard[2], step(3));
        assert_eq!(heard[3], (step(0) + step(1)) / 2.0);
        assert_eq!(heard[4], step(2));
    }

    #[test]
    fn a_one_shot_stops_and_leaves_silence() {
        let m = Mixer::new();
        m.play_se(1, buffer(2, 0.5));
        let mut out = vec![0.0; 8];
        m.render(&mut out);
        assert_eq!(out, vec![0.5, 0.5, 0.5, 0.5, 0.0, 0.0, 0.0, 0.0]);
    }

    /// BGM plays its intro once and then loops the second half forever.
    #[test]
    fn bgm_runs_the_intro_then_repeats_the_loop() {
        let m = Mixer::new();
        m.play_bgm(Some(buffer(1, 0.25)), buffer(2, 0.5));
        let mut out = vec![0.0; 2 * 7];
        m.render(&mut out);
        let frames: Vec<f32> = out.iter().step_by(2).copied().collect();
        assert_eq!(frames, vec![0.25, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5]);
    }

    /// A loop-only track (nine of the game's BGM entries ship without an intro)
    /// repeats from the first sample.
    #[test]
    fn loop_only_bgm_repeats_immediately() {
        let m = Mixer::new();
        m.play_bgm(None, buffer(2, 1.0));
        let mut out = vec![0.0; 2 * 5];
        m.render(&mut out);
        assert!(out.iter().all(|&s| s == 32767.0 / 32768.0));
    }

    #[test]
    fn channels_sum_and_clamp() {
        let m = Mixer::new();
        m.play_se(1, buffer(4, 0.7));
        m.play_se(2, buffer(4, 0.7));
        m.play_voice(buffer(4, 0.7));
        let mut out = vec![0.0; 4];
        m.render(&mut out);
        assert!(out.iter().all(|&s| s == 1.0), "{out:?}");
    }

    /// Slot 0 is a real slot — the script's number is the index — and the
    /// retail scripts use it. Only a slot past the ninth has nowhere to go.
    #[test]
    fn slot_zero_plays_and_only_past_the_ninth_is_dropped() {
        let m = Mixer::new();
        m.play_se(0, buffer(4, 0.5));
        let mut out = vec![0.0; 4];
        m.render(&mut out);
        assert!(out.iter().all(|&s| (s - 0.5).abs() < 1e-6), "{out:?}");

        let m = Mixer::new();
        m.play_se(END_BGM_SLOT, buffer(4, 0.5));
        m.play_se(9, buffer(4, 1.0));
        let mut out = vec![0.0; 4];
        m.render(&mut out);
        assert!(out.iter().all(|&s| (s - 0.5).abs() < 1e-6), "{out:?}");
    }

    /// Each slider scales its own group and nothing else, which is the whole
    /// point of them: a quiet BGM must not quieten the voice over it.
    #[test]
    fn each_group_is_scaled_on_its_own() {
        let m = Mixer::new();
        m.set_gains(Gains {
            bgm: 0.5,
            se: 0.25,
            voice: 1.0,
            system: 0.5,
        });
        let sound = buffer(2, 0.4);
        let pcm = sound.sample(0);
        m.play_bgm(None, sound);
        let mut out = vec![0.0; 4];
        m.render(&mut out);
        assert!(
            out.iter().all(|&s| (s - pcm * 0.5).abs() < 1e-6),
            "bgm {out:?}"
        );

        let m = Mixer::new();
        m.set_gains(Gains {
            bgm: 0.5,
            se: 0.25,
            voice: 1.0,
            system: 0.5,
        });
        let sound = buffer(2, 0.4);
        let pcm = sound.sample(0);
        m.play_se(1, sound.clone());
        m.play_voice(sound);
        let mut out = vec![0.0; 4];
        m.render(&mut out);
        assert!(
            out.iter().all(|&s| (s - pcm * 1.25).abs() < 1e-6),
            "se+voice {out:?}"
        );
    }

    /// A sound that catches up with its own decoding waits where it is: it
    /// neither ends nor loops at the end of the head, and when the rest
    /// arrives it carries on from the very next frame.
    #[test]
    fn a_sound_still_being_decoded_waits_for_the_rest() {
        let channels = AudioBuffer::CHANNELS;
        let frame = |n: usize| step(n);
        let samples = |range: std::ops::Range<usize>| -> Vec<i16> {
            range
                .flat_map(|n| {
                    let sample = (frame(n) * 32768.0) as i16;
                    [sample; 2]
                })
                .collect()
        };
        let pending = Arc::new(AudioBuffer::pending(samples(0..3)));
        let mixer = Mixer::new();
        mixer.play_bgm(None, pending.clone());

        // Three frames are there and five are asked for: the three, then
        // nothing, and the sound is still playing.
        let mut out = vec![0.0; 5 * channels];
        mixer.render(&mut out);
        assert_eq!(left(&out), [frame(0), frame(1), frame(2), 0.0, 0.0]);
        let mut out = vec![0.0; 2 * channels];
        mixer.render(&mut out);
        assert_eq!(left(&out), [0.0, 0.0], "it moved on without the rest");

        // The first tail block is visible before the rest of the decoder has
        // finished; the clip picks up at frame 3 and waits again at frame 5.
        pending.publish(samples(3..5));
        let mut out = vec![0.0; 4 * channels];
        mixer.render(&mut out);
        assert_eq!(left(&out), [frame(3), frame(4), 0.0, 0.0]);

        // The final block completes it, so playback continues at frame 5 and
        // loops at the actual end rather than at the former one-second head.
        pending.arrive(samples(5..6));
        let mut out = vec![0.0; 4 * channels];
        mixer.render(&mut out);
        assert_eq!(left(&out), [frame(5), frame(0), frame(1), frame(2)]);
    }
}

#[cfg(test)]
mod bgm_continuity_tests {
    use super::*;
    fn ramp() -> Arc<AudioBuffer> {
        Arc::new(AudioBuffer::complete(
            (0..16).flat_map(|n| [n as f32 / 32.0; 2]).collect(),
        ))
    }
    #[test]
    fn duplicate_bgm_and_natural_scene_change_keep_position_but_explicit_stop_resets() {
        let m = Mixer::new();
        m.play_bgm_named("track-a".into(), None, ramp());
        let mut out = [0.0; 4];
        m.render(&mut out);
        assert!(m.bgm_is_playing("track-a"));
        m.pause_script();
        m.stop_scene_sounds();
        m.resume_script();
        m.play_bgm_named("track-a".into(), None, ramp());
        m.render(&mut out);
        assert_eq!(out, [2.0 / 32.0, 2.0 / 32.0, 3.0 / 32.0, 3.0 / 32.0]);
        m.play_bgm_named("track-b".into(), None, ramp());
        m.render(&mut out);
        assert_eq!(out, [0.0, 0.0, 1.0 / 32.0, 1.0 / 32.0]);
        for stop in [Mixer::stop_all, Mixer::stop_bgm, Mixer::release_script] {
            stop(&m);
            assert!(!m.bgm_is_playing("track-b"));
            m.play_bgm_named("track-b".into(), None, ramp());
            m.render(&mut out);
            assert_eq!(out, [0.0, 0.0, 1.0 / 32.0, 1.0 / 32.0]);
        }
    }
}

#[cfg(test)]
mod bgm_speed_continuity_tests {
    use super::*;

    #[test]
    fn vita_keeps_script_audio_audible_above_the_original_mute_threshold() {
        assert!(!script_audio_is_silent(4.0, true));
        assert!(!script_audio_is_silent(12.0, true));
        assert!(!script_audio_is_silent(24.0, true));
        assert!(script_audio_is_silent(12.0, false));
    }

    #[test]
    fn vita_suppresses_only_dialogue_above_the_threshold() {
        assert!(!dialogue_is_suppressed(4.0, true));
        assert!(dialogue_is_suppressed(12.0, true));
        assert!(dialogue_is_suppressed(24.0, true));
        assert!(!dialogue_is_suppressed(12.0, false));
    }

    #[test]
    fn every_se_music_slot_survives_vita_rate_changes_without_restart() {
        let clip = || Arc::new(AudioBuffer::complete(vec![0.125; 4096]));
        for slot in 0..SE_SLOTS as u8 {
            let m = Mixer::new();
            m.play_bgm_named("bgm".into(), None, clip());
            m.play_se(slot, clip());
            m.play_voice(clip());
            let mut position = 0.0;
            for rate in [4.0, 12.0, 24.0, 12.0, 4.0, 1.0] {
                m.set_rate_for_platform(rate, true);
                m.with(|s| {
                    assert_eq!(s.se[slot as usize].as_ref().unwrap().position, position);
                    assert_eq!(s.bgm.as_ref().unwrap().position, position);
                    assert_eq!(s.bgm_key.as_deref(), Some("bgm"));
                    if rate > MUTE_ABOVE {
                        assert!(s.voice.is_empty());
                    }
                });
                let mut out = [0.0; 4];
                m.render(&mut out);
                position += 2.0 * rate as f64;
                if rate == 1.0 {
                    assert_eq!(out, [0.25; 4]);
                }
            }
        }
    }

    #[test]
    fn trimming_dialogue_for_a_menu_preserves_music_channels() {
        let clip = || Arc::new(AudioBuffer::complete(vec![0.125; 64]));
        let m = Mixer::new();
        m.play_bgm(None, clip());
        m.play_se(1, clip());
        m.play_voice(clip());
        m.render(&mut [0.0; 4]);
        m.stop_dialogue();
        m.pause_script();
        m.render(&mut [0.0; 4]);
        m.resume_script();
        let mut out = [0.0; 4];
        m.render(&mut out);
        assert_eq!(out, [0.25; 4]);
        m.with(|s| {
            assert!(s.voice.is_empty());
            assert_eq!(s.bgm.as_ref().unwrap().position, 4.0);
            assert_eq!(s.se[1].as_ref().unwrap().position, 4.0);
        });
    }

    #[test]
    fn repeated_manual_dialogue_skips_replace_voice_without_touching_any_music_slot() {
        let clip = |value| Arc::new(AudioBuffer::complete(vec![value; 4096]));
        for rate in [1.0, 2.0, 4.0] {
            for slot in 0..SE_SLOTS as u8 {
                let m = Mixer::new();
                m.set_rate_for_platform(rate, true);
                m.play_bgm_named("continuing-bgm".into(), None, clip(0.0625));
                m.play_se(slot, clip(0.125));
                m.play_voice_on_timeline(clip(0.5), 0, 0);
                m.render(&mut [0.0; 4]);
                for (jump, target) in [(100, Some(0.25)), (200, Some(0.375)), (300, None)] {
                    m.stop_dialogue();
                    if let Some(value) = target {
                        m.play_voice_on_timeline(clip(value), jump, jump);
                    }
                    let mut out = [0.0; 4];
                    m.render(&mut out);
                    assert_eq!(out, [0.1875 + target.unwrap_or(0.0); 4]);
                }
                m.with(|s| {
                    assert_eq!(s.bgm_key.as_deref(), Some("continuing-bgm"));
                    assert_eq!(s.bgm.as_ref().unwrap().position, 8.0 * rate as f64);
                    assert_eq!(
                        s.se[slot as usize].as_ref().unwrap().position,
                        8.0 * rate as f64
                    );
                    assert!(s.voice.is_empty());
                });
            }
        }
    }

    #[test]
    fn music_and_dialogue_underruns_are_counted_separately() {
        let pending = || Arc::new(AudioBuffer::pending(Vec::new()));
        let m = Mixer::new();
        m.play_bgm(None, pending());
        m.play_se(1, pending());
        m.play_voice(pending());
        m.render(&mut [0.0; 8]);
        let health = m.take_audio_health();
        assert_eq!(health.decoder_waits, 3);
        assert_eq!(health.bgm_waits, 1);
        assert_eq!(health.se_waits, 1);
        assert_eq!(health.voice_waits, 1);
    }

    #[test]
    fn fast_forward_and_a_repeated_intro_do_not_restart_music() {
        let clip = || {
            Arc::new(AudioBuffer::complete(
                (0..64).flat_map(|n| [n as f32 / 128.0; 2]).collect(),
            ))
        };
        let m = Mixer::new();
        m.play_bgm_named("a".into(), Some(clip()), clip());
        m.render(&mut [0.0; 4]);
        m.play_bgm_named("a".into(), Some(clip()), clip());
        m.set_rate(24.0);
        let mut out = [1.0; 2];
        m.render(&mut out);
        let audible = if cfg!(target_os = "vita") {
            2.0 / 128.0
        } else {
            0.0
        };
        assert_eq!(out, [audible; 2]);
        m.stop_scene_sounds();
        m.set_rate(1.0);
        m.render(&mut out);
        assert_eq!(out, [26.0 / 128.0; 2]);
    }
}
