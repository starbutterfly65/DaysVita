//! Launcher BGM playlist using the engine's existing FFmpeg
//! decoder and SDL3 audio stream. It does not initialize SDL_mixer.

use crate::media::audio::LauncherBgmDecoder;
use crate::playback::mixer::Mixer;
use anyhow::{Context, Result};
use sdl3::audio::{AudioCallback, AudioFormat, AudioSpec, AudioStream, AudioStreamWithCallback};
use sdl3::AudioSubsystem;
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering},
    Arc, Mutex,
};

const MAX_BGM_GAIN: f32 = 0.20;
const BGM_TRACKS: [&str; 5] = [
    "bgm.ogg",
    "bgm-dear-my-friend.ogg",
    "bgm-school-days.ogg",
    "bgm-akane-iro-no-sora.ogg",
    "bgm-ienai-kimochi.ogg",
];

fn bgm_gain(percent: u8) -> f32 {
    MAX_BGM_GAIN * (f32::from(percent.min(100)) / 100.0)
}

#[derive(Clone, Copy)]
pub struct LauncherSettings {
    pub bgm_enabled: bool,
    pub bgm_volume_percent: u8,
}

impl LauncherSettings {
    pub fn load(path: &str) -> Self {
        let mut settings = Self {
            bgm_enabled: true,
            bgm_volume_percent: 45,
        };
        let Ok(contents) = std::fs::read_to_string(path) else {
            return settings;
        };
        for line in contents.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key.trim() {
                "bgm_enabled" => settings.bgm_enabled = value.trim() != "0",
                "bgm_volume" => {
                    if let Ok(percent) = value.trim().parse::<u8>() {
                        settings.bgm_volume_percent = percent.min(100);
                    }
                }
                _ => {}
            }
        }
        settings
    }

    pub fn save(self, path: &str) -> Result<()> {
        std::fs::write(
            path,
            format!(
                "bgm_enabled={}\nbgm_volume={}\n",
                u8::from(self.bgm_enabled),
                self.bgm_volume_percent.min(100)
            ),
        )?;
        Ok(())
    }
}

struct BgmSource {
    clip: Option<Arc<crate::media::AudioBuffer>>,
    game: Arc<Mutex<Option<Mixer>>>,
    game_samples: Vec<f32>,
    volume: Arc<AtomicU32>,
    enabled: Arc<AtomicBool>,
    cursor: usize,
    samples: Vec<i16>,
}

impl AudioCallback<i16> for BgmSource {
    fn callback(&mut self, stream: &mut AudioStream, requested: i32) {
        let count = requested.max(0) as usize;
        self.samples.resize(count, 0);
        let Ok(game) = self.game.try_lock() else {
            self.samples.fill(0);
            let _ = stream.put_data_i16(&self.samples);
            return;
        };
        if let Some(mixer) = game.as_ref() {
            self.game_samples.resize(count, 0.0);
            mixer.render(&mut self.game_samples);
            for (out, &sample) in self.samples.iter_mut().zip(&self.game_samples) {
                *out = (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
            }
            let _ = stream.put_data_i16(&self.samples);
            return;
        }
        drop(game);
        let gain = f32::from_bits(self.volume.load(Ordering::Relaxed));
        if let Some(clip) = self.clip.as_ref().filter(|_| self.enabled.load(Ordering::Relaxed)) {
            let channels = crate::media::AudioBuffer::CHANNELS;
            let mut written = 0;
            while written < count {
                let Some(snapshot) = clip.try_snapshot() else {
                    self.samples[written..].fill(0);
                    break;
                };
                let available = snapshot.frames().saturating_mul(channels);
                if self.cursor >= available {
                    self.samples[written..].fill(0);
                    break;
                }

                let frame = self.cursor / channels;
                let offset = self.cursor % channels;
                let run = snapshot.run(frame);
                let available_in_run = run.len().saturating_sub(offset);
                if available_in_run == 0 {
                    drop(snapshot);
                    self.samples[written..].fill(0);
                    break;
                }
                let amount = available_in_run.min(count - written);
                for index in 0..amount {
                    let sample = f32::from(run[offset + index]) / 32768.0;
                    self.samples[written + index] = (sample * gain * i16::MAX as f32)
                        .clamp(i16::MIN as f32, i16::MAX as f32)
                        as i16;
                }
                self.cursor += amount;
                written += amount;
            }
            clip.consumed_until(self.cursor / channels);
        } else {
            self.samples.fill(0);
        }
        if let Err(error) = stream.put_data_i16(&self.samples) {
            log::warn!("launcher BGM audio queue: {error}");
        }
    }
}

pub struct AudioManager {
    stream: Option<AudioStreamWithCallback<BgmSource>>,
    _decoder: Option<LauncherBgmDecoder>,
    _audio: AudioSubsystem,
    volume: Arc<AtomicU32>,
    enabled: Arc<AtomicBool>,
    game: Arc<Mutex<Option<Mixer>>>,
}

pub(crate) struct GameAudio<'a>(&'a AudioManager);

impl Drop for GameAudio<'_> {
    fn drop(&mut self) {
        let manager = self.0;
        manager.pause();
        *manager.game.lock().unwrap_or_else(|err| err.into_inner()) = None;
        if let Some(stream) = &manager.stream {
            let _ = stream.clear();
        }
        // The launcher resumes only after the game's decode workers drain.
    }
}

impl AudioManager {
    pub fn start(sdl: &sdl3::Sdl, directory: &Path, settings: LauncherSettings) -> Result<Self> {
        let tracks = BGM_TRACKS
            .into_iter()
            .map(|track| directory.join(track))
            .collect();
        let (clip, decoder) = match LauncherBgmDecoder::start(tracks) {
            Ok((clip, decoder)) => (Some(clip), Some(decoder)),
            Err(err) => {
                log::warn!("launcher BGM decoding unavailable: {err:#}");
                (None, None)
            }
        };
        let audio = sdl.audio().context("opening SDL audio subsystem")?;
        let volume = Arc::new(AtomicU32::new(
            bgm_gain(settings.bgm_volume_percent).to_bits(),
        ));
        let enabled = Arc::new(AtomicBool::new(settings.bgm_enabled));
        let game = Arc::new(Mutex::new(None));
        let spec = AudioSpec {
            freq: Some(crate::media::SAMPLE_RATE as i32),
            channels: Some(crate::media::CHANNELS as i32),
            format: Some(AudioFormat::S16LE),
        };
        let stream = audio
            .open_playback_stream(
                &spec,
                BgmSource {
                    clip,
                    game: game.clone(),
                    game_samples: Vec::with_capacity(4096),
                    volume: volume.clone(),
                    enabled: enabled.clone(),
                    cursor: 0,
                    samples: Vec::new(),
                },
            )
            .context("opening launcher BGM stream")?;
        if settings.bgm_enabled {
            stream.resume().context("starting launcher BGM")?;
        }
        Ok(Self {
            stream: Some(stream),
            _decoder: decoder,
            _audio: audio,
            volume,
            enabled,
            game,
        })
    }

    pub(crate) fn play_game(&self, mixer: Mixer) -> Result<GameAudio<'_>> {
        let stream = self.stream.as_ref().context("missing launcher audio stream")?;
        stream.pause()?;
        stream.clear()?;
        *self.game.lock().unwrap_or_else(|err| err.into_inner()) = Some(mixer);
        let session = GameAudio(self);
        stream.resume()?;
        Ok(session)
    }

    pub fn pause(&self) {
        if let Some(stream) = &self.stream {
            let _ = stream.pause();
        }
    }

    pub fn resume(&self) {
        if self.is_bgm_enabled() {
            if let Some(stream) = &self.stream {
                let _ = stream.resume();
            }
        }
    }

    pub fn set_volume_percent(&self, percent: u8) {
        self.volume
            .store(bgm_gain(percent).to_bits(), Ordering::Relaxed);
    }

    pub fn set_bgm_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
        if let Some(stream) = &self.stream {
            if enabled {
                let _ = stream.resume();
            } else {
                let _ = stream.pause();
            }
        }
    }

    pub fn is_bgm_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }
}
