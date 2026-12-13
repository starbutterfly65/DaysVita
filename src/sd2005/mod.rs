//! School Days 2005 playback and controller input on Vita.
mod menu;
mod retail_save;
mod script;

use crate::install::vfs::{self, Vfs};
use crate::media::{self, Pixels, VideoDecoder, VideoScaler};
use crate::playback::{
    mixer::{Gains, Mixer},
    text,
};
use anyhow::{Context, Result};
use days_ui::Image;
use script::{Art, Command, Scene, FPS};
use sdl3::event::Event;
use sdl3::gamepad::Button;
use sdl3::keyboard::Keycode;
use sdl3::mouse::MouseButton;
use sdl3::pixels::{Color, PixelFormat};
use sdl3::rect::Rect;
use sdl3::render::{BlendMode, Canvas, FRect, ScaleMode, Texture, TextureCreator};
use sdl3::video::{Window, WindowContext};
use std::path::Path;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub(crate) const DIRECTORY: &str = "school days 2005";

/// The retail control bar stores an index into this shared five-rate table.
const PLAYBACK_RATES: [f32; 5] = crate::ui::bar::SPEEDS;

fn audio_frame(script_frame: f64) -> u64 {
    (script_frame.max(0.0) * media::SAMPLE_RATE as f64 / FPS as f64) as u64
}

fn speed_button(speed: usize) -> u8 {
    speed.saturating_add(1).min(5) as u8
}

fn next_bar_button(current: u8, forward: bool, replay: bool) -> u8 {
    const PLAY_BUTTONS: [u8; 9] = [1, 2, 3, 4, 5, 6, 7, 8, 9];
    const REPLAY_BUTTONS: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 9];
    let buttons = if replay {
        &REPLAY_BUTTONS[..]
    } else {
        &PLAY_BUTTONS[..]
    };
    let index = buttons
        .iter()
        .position(|button| *button == current)
        .unwrap_or(0);
    let next = if forward {
        (index + 1) % buttons.len()
    } else {
        (index + buttons.len() - 1) % buttons.len()
    };
    buttons[next]
}

struct SaveData {
    scene: String,
    state: script::State,
    frame: u64,
    chosen: Option<String>,
}

struct ResumeData {
    scene: String,
    state: script::State,
}

fn load_resume(path: &Path) -> Option<ResumeData> {
    let contents = std::fs::read_to_string(path).ok()?;
    let mut lines = contents.lines();
    let scene = script::route(&format!("@{}", lines.next()?)).ok()?;
    let result = lines.next().unwrap_or_default().to_owned();
    let mut state = script::State {
        result,
        ..Default::default()
    };
    for line in lines {
        let (key, value) = line.split_once('=')?;
        state.flags.insert(key.to_owned(), value.parse().ok()?);
    }
    Some(ResumeData { scene, state })
}

fn save_resume(path: &Path, scene: &str, state: &script::State) -> Result<()> {
    let mut data = format!("{scene}\n{}\n", state.result);
    for (key, value) in &state.flags {
        data.push_str(&format!("{key}={value}\n"));
    }
    let tmp = path.with_extension("resume.tmp");
    std::fs::write(&tmp, data)?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

enum TitleAction {
    NewGame,
    Load(SaveData, Vec<SaveData>, bool),
    Back,
}

#[derive(Clone, Copy)]
enum Input {
    Confirm,
    Cancel,
    Quit,
    Up,
    Down,
    Left,
    Right,
    PageLeft,
    PageRight,
    Menu,
    Auto,
    SkipToChoice,
    FocusBar,
    SpeedUp,
    SpeedDown,
    Pointer(f32, f32, bool),
}

fn navigate_toolbar(
    focus: &mut Option<u8>,
    input: Input,
    choosing: bool,
    replay: bool,
    speed: usize,
) -> bool {
    match (*focus, input) {
        (Some(_), Input::Down) => *focus = None,
        (Some(id), Input::Left) => *focus = Some(next_bar_button(id, false, replay)),
        (Some(id), Input::Right) => *focus = Some(next_bar_button(id, true, replay)),
        (Some(_), Input::Up | Input::FocusBar | Input::Cancel) => {}
        (None, Input::FocusBar) => *focus = Some(speed_button(speed)),
        (None, Input::Up) if !choosing => *focus = Some(speed_button(speed)),
        _ => return false,
    }
    true
}

fn resume_path(root: &Path) -> PathBuf {
    root.join("SAVE").join("DaysVita-SD2005.resume")
}

fn slot_path(root: &Path, index: usize) -> PathBuf {
    root.join("SAVE")
        .join(format!("DaysVita-SD2005-{index:02}.save"))
}

fn read_native_slot(path: &Path) -> Option<SaveData> {
    fn unhex(value: &str) -> Option<String> {
        let (pairs, remainder) = value.as_bytes().as_chunks::<2>();
        if !remainder.is_empty() {
            return None;
        }
        let bytes = pairs
            .iter()
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
            .collect::<Option<Vec<_>>>()?;
        String::from_utf8(bytes).ok()
    }
    let contents = std::fs::read_to_string(path).ok()?;
    let mut lines = contents.lines();
    if lines.next()? != "DAYSVITA-SD2005-SAVE-2" {
        return None;
    }
    let scene = script::route(&format!("@{}", lines.next()?)).ok()?;
    let frame = lines.next()?.parse().ok()?;
    let chosen = match lines.next()? {
        "-" => None,
        route => Some(script::route(&format!("@{route}")).ok()?),
    };
    let mut state = script::State {
        result: unhex(lines.next()?)?,
        ..Default::default()
    };
    for line in lines {
        let (key, value) = line.split_once('=')?;
        state.flags.insert(unhex(key)?, value.parse().ok()?);
    }
    Some(SaveData {
        scene,
        state,
        frame,
        chosen,
    })
}

fn write_slot(
    path: &Path,
    scene: &str,
    frame: u64,
    chosen: Option<&str>,
    state: &script::State,
) -> Result<()> {
    let hex = |text: &str| {
        text.as_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    let mut data = format!(
        "DAYSVITA-SD2005-SAVE-2\n{scene}\n{frame}\n{}\n{}\n",
        chosen.unwrap_or("-"),
        hex(&state.result)
    );
    for (key, value) in &state.flags {
        data.push_str(&format!("{}={value}\n", hex(key)));
    }
    let temporary = path.with_extension("save.tmp");
    std::fs::write(&temporary, data)?;
    std::fs::rename(temporary, path)?;
    Ok(())
}

fn slot(root: &Path, index: usize) -> Option<(menu::SlotLabel, SaveData, Vec<SaveData>)> {
    let path = slot_path(root, index);
    if let Some(save) = read_native_slot(&path) {
        let date = std::fs::metadata(&path)
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .map(crate::install::clock::local_time)
            .map(|date| {
                format!(
                    "{:04}/{:02}/{:02} {:02}:{:02}",
                    date.year, date.month, date.day, date.hour, date.minute
                )
            })
            .unwrap_or_default();
        let comment = save
            .state
            .flags
            .keys()
            .find_map(|key| key.strip_prefix("$SAVECMNT:"))
            .unwrap_or(&save.scene)
            .to_owned();
        return Some((menu::SlotLabel { date, comment }, save, Vec::new()));
    }
    retail_save::read(&root.join("SAVE").join(format!("SDLOCAL{index:03}.DAT")))
        .ok()
        .or_else(|| {
            if index != 99 {
                return None;
            }
            let resume = load_resume(&resume_path(root))?;
            let comment = format!("{} (自动进度)", resume.scene);
            Some((
                menu::SlotLabel {
                    date: String::new(),
                    comment,
                },
                SaveData {
                    scene: resume.scene,
                    state: resume.state,
                    frame: 0,
                    chosen: None,
                },
                Vec::new(),
            ))
        })
}

fn slot_label(root: &Path, index: usize) -> Option<menu::SlotLabel> {
    let path = slot_path(root, index);
    if path.is_file() || index == 99 {
        return slot(root, index).map(|entry| entry.0);
    }
    retail_save::label(&root.join("SAVE").join(format!("SDLOCAL{index:03}.DAT"))).ok()
}

fn input(events: &mut sdl3::EventPump) -> Option<Input> {
    events.poll_iter().find_map(|event| match event {
        // SDL can also synthesize a mouse click for the same touch.
        Event::MouseButtonDown { which, mouse_btn: MouseButton::Left, x, y, .. }
            if which != u32::MAX => Some(Input::Pointer(x, y, false)),
        // Vita SDL assigns touch ID 1 to the front panel and 2 to the rear.
        Event::FingerDown { touch_id: 1, x, y, .. } => Some(Input::Pointer(x, y, true)),
        Event::Quit { .. } => Some(Input::Quit),
        Event::GamepadButtonDown {
            button: Button::East,
            ..
        }
        | Event::KeyDown {
            keycode: Some(Keycode::Escape | Keycode::Backspace),
            ..
        } => Some(Input::Cancel),
        Event::GamepadButtonDown {
            button: Button::Start,
            ..
        } => Some(Input::Quit),
        Event::GamepadButtonDown {
            button: Button::Back | Button::Misc1,
            ..
        } => Some(Input::Menu),
        Event::GamepadButtonDown {
            button: Button::RightStick,
            ..
        }
        | Event::KeyDown {
            keycode: Some(Keycode::Tab),
            repeat: false,
            ..
        } => Some(Input::FocusBar),
        Event::GamepadButtonDown {
            button: Button::West,
            ..
        }
        | Event::KeyDown {
            keycode: Some(Keycode::S),
            repeat: false,
            ..
        } => Some(Input::SkipToChoice),
        Event::GamepadButtonDown {
            button: Button::North,
            ..
        }
        | Event::KeyDown {
            keycode: Some(Keycode::A),
            repeat: false,
            ..
        } => Some(Input::Auto),
        Event::GamepadButtonDown {
            button: Button::South,
            ..
        }
        | Event::KeyDown {
            keycode: Some(Keycode::Return),
            repeat: false,
            ..
        } => Some(Input::Confirm),
        Event::GamepadButtonDown {
            button: Button::DPadUp,
            ..
        }
        | Event::KeyDown {
            keycode: Some(Keycode::Up),
            ..
        } => Some(Input::Up),
        Event::GamepadButtonDown {
            button: Button::DPadDown,
            ..
        }
        | Event::KeyDown {
            keycode: Some(Keycode::Down),
            ..
        } => Some(Input::Down),
        Event::GamepadButtonDown {
            button: Button::DPadLeft,
            ..
        }
        | Event::KeyDown {
            keycode: Some(Keycode::Left),
            ..
        } => Some(Input::Left),
        Event::GamepadButtonDown {
            button: Button::DPadRight,
            ..
        }
        | Event::KeyDown {
            keycode: Some(Keycode::Right),
            ..
        } => Some(Input::Right),
        Event::GamepadButtonDown {
            button: Button::LeftShoulder,
            ..
        }
        | Event::KeyDown {
            keycode: Some(Keycode::PageUp),
            repeat: false,
            ..
        } => Some(Input::PageLeft),
        Event::GamepadButtonDown {
            button: Button::RightShoulder,
            ..
        }
        | Event::KeyDown {
            keycode: Some(Keycode::PageDown),
            repeat: false,
            ..
        } => Some(Input::PageRight),
        Event::KeyDown {
            keycode: Some(Keycode::RightBracket),
            repeat: false,
            ..
        } => Some(Input::SpeedUp),
        Event::KeyDown {
            keycode: Some(Keycode::LeftBracket),
            repeat: false,
            ..
        } => Some(Input::SpeedDown),
        _ => None,
    })
}

fn texture<'a>(creator: &'a TextureCreator<WindowContext>, image: &Image) -> Result<Texture<'a>> {
    let mut texture =
        creator.create_texture_streaming(PixelFormat::RGBA32, image.width, image.height)?;
    texture.update(None, &image.rgba, image.width as usize * 4)?;
    texture.set_blend_mode(BlendMode::Blend);
    texture.set_scale_mode(ScaleMode::Linear);
    Ok(texture)
}

struct ToolbarState {
    focus: Option<u8>,
    fade_at: Instant,
}

impl ToolbarState {
    const HOLD: Duration = Duration::from_secs(5);
    const FADE: Duration = Duration::from_millis(500);

    fn new(now: Instant) -> Self {
        Self {
            focus: None,
            fade_at: now + Self::HOLD,
        }
    }

    fn alpha(&self, now: Instant) -> u8 {
        let elapsed = now.saturating_duration_since(self.fade_at);
        (Self::FADE.saturating_sub(elapsed).as_millis() * 255 / Self::FADE.as_millis()) as u8
    }

    fn update(
        &mut self,
        now: Instant,
        event: Option<Input>,
        visible: bool,
        choosing: bool,
        replay: bool,
        speed: usize,
    ) -> Option<Input> {
        // Drop hidden focus before dispatch so a later confirm cannot activate an invisible button.
        if now.saturating_duration_since(self.fade_at) >= Self::FADE {
            self.focus = None;
        }
        let key = event?;
        let exiting = visible && self.focus.is_some() && matches!(key, Input::Down);
        self.fade_at = if exiting {
            self.fade_at.min(now)
        } else {
            now + Self::HOLD
        };
        if visible && navigate_toolbar(&mut self.focus, key, choosing, replay, speed) {
            None
        } else {
            Some(key)
        }
    }
}

fn feel_value(from: f32, target: f32, elapsed: Option<Duration>) -> f32 {
    let Some(elapsed) = elapsed else {
        return target;
    };
    let progress = elapsed.as_millis().saturating_sub(500).min(1500) as f32 / 1500.0;
    from + (target - from) * progress
}

#[cfg(test)]
mod regression_tests {
    use super::*;

    #[test]
    fn stage_fits_the_output_without_changing_its_aspect_ratio() {
        let (x, y, scale) = fit_stage((960, 544));
        assert_eq!(y, 0.0);
        assert!(x > 0.0);
        assert!((x * 2.0 + 640.0 * scale - 960.0).abs() < 0.001);
        assert!((480.0 * scale - 544.0).abs() < 0.001);
        assert_eq!(fit_stage((640, 480)), (0.0, 0.0, 1.0));
        assert_eq!(fit_stage((640, 600)), (0.0, 60.0, 1.0));
    }

    #[test]
    fn toolbar_fades_after_five_seconds_even_with_focus() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut bar = ToolbarState::new(start);
        bar.update(start, Some(Input::Up), true, false, false, 1);
        bar.update(at(3000), Some(Input::Right), true, false, false, 1);
        bar.update(at(7999), None, true, false, false, 1);
        assert_eq!(bar.focus, Some(3));
        assert_eq!(bar.alpha(at(8000)), 255);
        assert_eq!(bar.alpha(at(8250)), 127);
        assert_eq!(bar.alpha(at(8500)), 0);
        assert!(matches!(
            bar.update(at(8500), Some(Input::Confirm), true, false, false, 1),
            Some(Input::Confirm)
        ));
        assert_eq!(bar.focus, None);
        assert_eq!(bar.alpha(at(8500)), 255);
    }

    #[test]
    fn down_alone_exits_and_fades_immediately_even_during_a_choice() {
        let now = Instant::now();
        let mut bar = ToolbarState::new(now);
        bar.update(now, Some(Input::Up), true, false, false, 1);
        for key in [Input::FocusBar, Input::Cancel, Input::Up] {
            assert!(bar.update(now, Some(key), true, true, false, 1).is_none());
            assert_eq!(bar.focus, Some(2));
        }
        let exit = now + Duration::from_secs(2);
        assert!(bar
            .update(exit, Some(Input::Down), true, true, false, 1)
            .is_none());
        assert_eq!(bar.focus, None);
        assert_eq!(bar.alpha(exit + Duration::from_millis(250)), 127);
        assert_eq!(bar.alpha(exit + Duration::from_millis(500)), 0);
        assert!(matches!(
            bar.update(
                exit + Duration::from_secs(1),
                Some(Input::Down),
                true,
                true,
                false,
                1
            ),
            Some(Input::Down)
        ));
    }

    #[test]
    fn feel_value_stays_at_the_target_after_the_slide() {
        let value = |ms| feel_value(10.0, 14.0, Some(Duration::from_millis(ms)));
        assert_eq!(value(0), 10.0);
        assert_eq!(value(1250), 12.0);
        assert_eq!(value(2000), 14.0);
        assert_eq!(value(5500), 14.0);
        assert_eq!(feel_value(10.0, 14.0, None), 14.0);
    }

    #[test]
    fn cgs_delta_keeps_the_previous_pixel_at_an_opaque_white_marker() {
        let mut canvas = Image::from_rgba(3, 1, vec![42; 12]);
        let patch = Image::from_rgba(2, 1, vec![255, 255, 255, 255, 255, 255, 254, 255]);
        cgs_copy_region(&mut canvas, &patch, (1, 0), true).unwrap();
        assert_eq!(
            canvas.rgba,
            [42, 42, 42, 42, 42, 42, 42, 42, 255, 255, 254, 255]
        );
        cgs_copy_region(&mut canvas, &patch, (1, 0), false).unwrap();
        assert_eq!(
            canvas.rgba,
            [42, 42, 42, 42, 255, 255, 255, 255, 255, 255, 254, 255]
        );
    }
}

struct FeelGauge<'a> {
    texture: Texture<'a>,
    from: f32,
    target: f32,
    changed_at: Option<Instant>,
}

impl<'a> FeelGauge<'a> {
    fn load(creator: &'a TextureCreator<WindowContext>, vfs: &Vfs) -> Result<Self> {
        let image = Image::decode_png(&vfs.read_path_as("etc/menu/systemmenu", "png")?)?;
        Ok(Self {
            texture: texture(creator, &image)?,
            from: 10.0,
            target: 10.0,
            changed_at: None,
        })
    }

    fn set(&mut self, from: i64, to: i64, animate: bool) {
        self.from = from.clamp(0, 20) as f32;
        self.target = to.clamp(0, 20) as f32;
        self.changed_at = (animate && self.from != self.target).then(Instant::now);
    }

    fn restore(&mut self, state: &script::State) {
        let value = state.flags.get("LVDIFF").copied().unwrap_or(10);
        self.set(value, value, false);
    }

    fn draw(&mut self, canvas: &mut Canvas<Window>, alpha: u8) -> Result<()> {
        if alpha == 0 {
            return Ok(());
        }
        let value = feel_value(
            self.from,
            self.target,
            self.changed_at.map(|at| at.elapsed()),
        );
        let (left, top, scale) = viewport(canvas)?;
        let bar_y = (top + 11.0 * scale).round() as i32;
        self.texture.set_alpha_mod(alpha);
        canvas.copy(
            &self.texture,
            Rect::new(64, 0, 320, 18),
            Rect::new(
                (left + 158.0 * scale).round() as i32,
                bar_y,
                (320.0 * scale).round() as u32,
                (18.0 * scale).round() as u32,
            ),
        )?;
        canvas.copy(
            &self.texture,
            Rect::new(2, 40, 118, 16),
            Rect::new(
                (left + (96.0 + 36.0 + value * 12.7) * scale).round() as i32,
                (top + 12.0 * scale).round() as i32,
                (118.0 * scale).round() as u32,
                (16.0 * scale).round() as u32,
            ),
        )?;
        canvas.copy(
            &self.texture,
            Rect::new(2, 21, 444, 18),
            Rect::new(
                (left + 96.0 * scale).round() as i32,
                bar_y,
                (444.0 * scale).round() as u32,
                (18.0 * scale).round() as u32,
            ),
        )?;
        self.texture.set_alpha_mod(255);
        Ok(())
    }
}

struct Sprite<'a> {
    id: String,
    texture: Option<Texture<'a>>,
    decoder: Option<Box<VideoDecoder>>,
    start: u64,
    shown: Option<u64>,
    size: (u32, u32),
    cgs_canvas: Option<Image>,
    cgs_frames: Vec<CgsFrame>,
    cgs_next_frame: usize,
    cgs_last_time: Option<u64>,
    cgs_mouths: Vec<CgsMouth>,
    shown_mouths: Vec<usize>,
    position: ([f32; 2], [f32; 2], u64, u64),
    zoom: ([f32; 2], [f32; 2], u64, u64),
    // from, to, first frame and duration in script frames.
    colour: ([u8; 4], [u8; 4], u64, u64),
}

struct CgsMouth {
    speaker: u8,
    bounds: (u32, u32, u32, u32),
    frames: Vec<Vec<u8>>,
}

struct CgsPatch {
    position: (u32, u32),
    png: Vec<u8>,
}

struct CgsFrame {
    at: u64,
    patches: Vec<CgsPatch>,
    mouths: Vec<CgsMouth>,
}

#[derive(Default)]
struct VoiceActivity {
    started: u64,
    seconds: Vec<Vec<(u8, u8)>>,
}

impl VoiceActivity {
    fn is_active(&self, speaker: u8, now: u64) -> bool {
        let elapsed = now.saturating_sub(self.started);
        let Some(entries) = self.seconds.get((elapsed / script::FPS) as usize) else {
            return false;
        };
        let eighth = ((elapsed % script::FPS) * 8 / script::FPS) as u32;
        let bit = 1 << (7 - eighth);
        entries
            .iter()
            .any(|(id, mask)| *id == speaker && mask & bit != 0)
    }
}

fn decode_voice_activity(bytes: &[u8]) -> Result<Vec<Vec<(u8, u8)>>> {
    anyhow::ensure!(bytes.starts_with(b"VoCD"), "invalid SD2005 VoCD stream");
    let mut cursor = 4usize;
    let mut seconds = Vec::new();
    loop {
        let count = bytes
            .get(cursor..cursor + 2)
            .context("truncated SD2005 VoCD record")?;
        let count = u16::from_le_bytes(count.try_into()?);
        cursor += 2;
        if count == u16::MAX {
            break;
        }
        let length = usize::from(count)
            .checked_mul(2)
            .context("oversized SD2005 VoCD record")?;
        let record = bytes
            .get(cursor..cursor + length)
            .context("truncated SD2005 VoCD speakers")?;
        cursor += length;
        seconds.push(
            record
                .chunks_exact(2)
                .map(|entry| (entry[0], entry[1]))
                .collect(),
        );
    }
    Ok(seconds)
}

fn png_end(bytes: &[u8], start: usize) -> Result<usize> {
    anyhow::ensure!(
        bytes.get(start..start + 8) == Some(b"\x89PNG\r\n\x1a\n"),
        "missing PNG in SD2005 CGS"
    );
    let mut cursor = start + 8;
    loop {
        let header = bytes
            .get(cursor..cursor + 8)
            .context("truncated SD2005 CGS PNG chunk")?;
        let length = u32::from_be_bytes(header[..4].try_into()?) as usize;
        let end = cursor
            .checked_add(12)
            .and_then(|value| value.checked_add(length))
            .context("oversized SD2005 CGS PNG chunk")?;
        anyhow::ensure!(end <= bytes.len(), "truncated SD2005 CGS PNG data");
        if &header[4..8] == b"IEND" {
            return Ok(end);
        }
        cursor = end;
    }
}

fn cgs_copy_region(
    target: &mut Image,
    source: &Image,
    target_position: (u32, u32),
    delta: bool,
) -> Result<()> {
    let (target_x, target_y) = target_position;
    let (width, height) = (source.width, source.height);
    anyhow::ensure!(
        target_x
            .checked_add(width)
            .is_some_and(|right| right <= target.width)
            && target_y
                .checked_add(height)
                .is_some_and(|bottom| bottom <= target.height),
        "SD2005 CGS copy region is outside its image"
    );
    for row in 0..height as usize {
        let target_start =
            ((target_y as usize + row) * target.width as usize + target_x as usize) * 4;
        let length = width as usize * 4;
        let source_start = row * length;
        let target_row = &mut target.rgba[target_start..target_start + length];
        let source_row = &source.rgba[source_start..source_start + length];
        if delta {
            // An all-ones pixel in a CGS delta leaves the current canvas intact.
            for (dst, src) in target_row
                .chunks_exact_mut(4)
                .zip(source_row.chunks_exact(4))
            {
                if src != [255; 4] {
                    dst.copy_from_slice(src);
                }
            }
        } else {
            target_row.copy_from_slice(source_row);
        }
    }
    Ok(())
}

fn cgs_image(bytes: &[u8]) -> Result<(Image, Vec<CgsFrame>)> {
    anyhow::ensure!(
        bytes.starts_with(b"SFD2") && bytes.len() >= 56,
        "invalid SD2005 CGS"
    );
    fn u32_at(bytes: &[u8], offset: usize) -> Result<u32> {
        Ok(u32::from_le_bytes(
            bytes
                .get(offset..offset + 4)
                .context("truncated SD2005 CGS record")?
                .try_into()?,
        ))
    }

    fn png_blob(bytes: &[u8], offset: usize, prefix: usize, length: usize) -> Result<Vec<u8>> {
        let start = offset.checked_add(prefix).context("CGS offset overflow")?;
        let end = offset
            .checked_add(prefix)
            .and_then(|value| value.checked_add(length))
            .context("CGS length overflow")?;
        let png = bytes.get(start..end).context("truncated SD2005 CGS PNG")?;
        let png_size = png_end(png, 0)?;
        anyhow::ensure!(png_size <= png.len(), "invalid SD2005 CGS PNG size");
        Ok(png[..png_size].to_vec())
    }

    let total = u32_at(bytes, 4)? as usize;
    let duration_ticks = u64::from(u32_at(bytes, 12)?);
    let width = u32_at(bytes, 16)?;
    let height = u32_at(bytes, 20)?;
    anyhow::ensure!(
        total.abs_diff(bytes.len()) <= 2,
        "invalid SD2005 CGS file size"
    );
    let mut cursor = 24usize;
    let mut elapsed = 0u64;
    let mut base = None;
    let mut frames = Vec::new();

    while cursor < bytes.len() {
        let record_start = cursor;
        let record_size = u32_at(bytes, cursor)? as usize;
        let mouth_offset = u32_at(bytes, cursor + 4)? as usize;
        let patch_count = u32_at(bytes, cursor + 8)? as usize;
        let duration = u32_at(bytes, cursor + 12)? as u64 + 1;
        let png_bytes = u32_at(bytes, cursor + 16)? as usize;
        let declared_record_end = record_start
            .checked_add(record_size)
            .context("SD2005 CGS frame size overflow")?;
        let record_end = if declared_record_end.abs_diff(bytes.len()) <= 4 {
            bytes.len()
        } else {
            declared_record_end
        };
        anyhow::ensure!(
            record_size >= 20 && declared_record_end.abs_diff(bytes.len()) <= 2
                || record_size >= 20 && declared_record_end <= bytes.len(),
            "invalid SD2005 CGS frame size"
        );
        let mut data = record_start + 20;
        let mut patches = Vec::with_capacity(patch_count);
        let mut image_bytes = 0usize;
        for _ in 0..patch_count {
            let length = u32_at(bytes, data)? as usize;
            let x = u32_at(bytes, data + 4)?;
            let y = u32_at(bytes, data + 8)?;
            anyhow::ensure!(length >= 12, "invalid SD2005 CGS patch length");
            let png = png_blob(bytes, data, 12, length - 12)?;
            let image = Image::decode_png(&png)?;
            anyhow::ensure!(
                x.checked_add(image.width)
                    .is_some_and(|right| right <= width)
                    && y.checked_add(image.height)
                        .is_some_and(|bottom| bottom <= height),
                "SD2005 CGS patch is outside the canvas"
            );
            image_bytes = image_bytes
                .checked_add(length)
                .context("SD2005 CGS image byte count overflow")?;
            if base.is_none() {
                base = Some(image);
            } else {
                patches.push(CgsPatch {
                    position: (x, y),
                    png,
                });
            }
            data = data
                .checked_add(length)
                .context("SD2005 CGS patch offset overflow")?;
        }
        anyhow::ensure!(
            image_bytes == png_bytes,
            "invalid SD2005 CGS image byte count"
        );

        let mut mouths = Vec::new();
        if mouth_offset != 0 {
            let mut mouth_cursor = record_start
                .checked_add(mouth_offset)
                .context("SD2005 CGS mouth offset overflow")?;
            let group_count = u32_at(bytes, mouth_cursor)? as usize;
            let group_bytes = u32_at(bytes, mouth_cursor + 4)? as usize;
            mouth_cursor += 8;
            for _ in 0..group_count {
                let group_start = mouth_cursor;
                let group_size = u32_at(bytes, group_start)? as usize;
                let speaker = u32_at(bytes, group_start + 4)?;
                let count = u32_at(bytes, group_start + 8)? as usize;
                let x = u32_at(bytes, group_start + 12)?;
                let y = u32_at(bytes, group_start + 16)?;
                let mouth_width = u32_at(bytes, group_start + 20)?;
                let mouth_height = u32_at(bytes, group_start + 24)?;
                anyhow::ensure!(
                    speaker <= u8::MAX as u32
                        && count > 0
                        && mouth_width > 0
                        && mouth_height > 0
                        && x.checked_add(mouth_width)
                            .is_some_and(|right| right <= width)
                        && y.checked_add(mouth_height)
                            .is_some_and(|bottom| bottom <= height),
                    "invalid SD2005 CGS mouth group"
                );
                let mut mouth_frames = Vec::with_capacity(count);
                let mut frame_cursor = group_start + 28;
                for _ in 0..count {
                    let length = u32_at(bytes, frame_cursor)? as usize;
                    anyhow::ensure!(length >= 4, "invalid SD2005 CGS mouth frame length");
                    let png = png_blob(bytes, frame_cursor, 4, length - 4)?;
                    let image = Image::decode_png(&png)?;
                    anyhow::ensure!(
                        (image.width, image.height) == (mouth_width, mouth_height),
                        "invalid SD2005 CGS mouth frame dimensions"
                    );
                    mouth_frames.push(png);
                    frame_cursor += length;
                }
                anyhow::ensure!(
                    frame_cursor <= group_start + group_size + 4 && frame_cursor <= record_end,
                    "SD2005 CGS mouth frames exceed their group"
                );
                mouths.push(CgsMouth {
                    speaker: speaker as u8,
                    bounds: (x, y, mouth_width, mouth_height),
                    frames: mouth_frames,
                });
                mouth_cursor = group_start + group_size;
            }
            anyhow::ensure!(
                mouth_cursor <= record_end
                    && mouth_cursor - (record_start + mouth_offset + 8) == group_bytes,
                "invalid SD2005 CGS mouth data size"
            );
        }

        if let Some(image) = &base {
            anyhow::ensure!(
                (image.width, image.height) == (width, height),
                "invalid SD2005 CGS base dimensions"
            );
        }
        frames.push(CgsFrame {
            at: elapsed,
            patches,
            mouths,
        });
        elapsed = elapsed.saturating_add(duration);
        cursor = record_end;
    }
    anyhow::ensure!(
        elapsed == duration_ticks && base.is_some(),
        "invalid SD2005 CGS duration"
    );
    Ok((base.context("SD2005 CGS has no base image")?, frames))
}

impl Sprite<'_> {
    fn position_at(&self, now: u64) -> [f32; 2] {
        let (from, to, start, duration) = self.position;
        if duration == 0 || now >= start + duration {
            return to;
        }
        let fraction = now.saturating_sub(start) as f32 / duration as f32;
        std::array::from_fn(|i| from[i] + (to[i] - from[i]) * fraction)
    }
    fn colour_at(&self, now: u64) -> [u8; 4] {
        let (from, to, start, duration) = self.colour;
        if duration == 0 || now >= start + duration {
            return to;
        }
        let weight = now.saturating_sub(start) as f32 / duration as f32;
        std::array::from_fn(|i| {
            (f32::from(from[i]) + (f32::from(to[i]) - f32::from(from[i])) * weight).round() as u8
        })
    }

    fn zoom_at(&self, now: u64) -> [f32; 2] {
        let (from, to, start, duration) = self.zoom;
        if duration == 0 || now >= start + duration {
            return to;
        }
        let fraction = now.saturating_sub(start) as f32 / duration as f32;
        std::array::from_fn(|i| from[i] + (to[i] - from[i]) * fraction)
    }

    fn upload_cgs_region(&mut self, bounds: (u32, u32, u32, u32)) -> Result<()> {
        let Some(canvas) = &self.cgs_canvas else {
            return Ok(());
        };
        let (x, y, width, height) = bounds;
        let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
        for row in y..y + height {
            let start = (row as usize * canvas.width as usize + x as usize) * 4;
            let end = start + width as usize * 4;
            pixels.extend_from_slice(&canvas.rgba[start..end]);
        }
        self.texture
            .as_mut()
            .context("missing SD2005 CGS texture")?
            .update(
                Some(Rect::new(x as i32, y as i32, width, height)),
                &pixels,
                width as usize * 4,
            )?;
        Ok(())
    }

    fn update_cgs(&mut self, now: u64) -> Result<()> {
        if self.cgs_canvas.is_none() {
            return Ok(());
        }
        let elapsed = now.saturating_sub(self.start);
        if self.cgs_last_time.is_some_and(|last| elapsed < last) {
            self.cgs_next_frame = 0;
            self.cgs_mouths.clear();
            self.shown_mouths.clear();
        }
        self.cgs_last_time = Some(elapsed);

        while self
            .cgs_frames
            .get(self.cgs_next_frame)
            .is_some_and(|frame| frame.at <= elapsed)
        {
            let frame_index = self.cgs_next_frame;
            let patches = std::mem::take(&mut self.cgs_frames[frame_index].patches);
            let mouths = std::mem::take(&mut self.cgs_frames[frame_index].mouths);
            let old_mouth_bounds = self
                .cgs_mouths
                .iter()
                .map(|mouth| mouth.bounds)
                .collect::<Vec<_>>();
            for bounds in old_mouth_bounds {
                self.upload_cgs_region(bounds)?;
            }
            for patch in patches {
                let image = Image::decode_png(&patch.png)?;
                let (x, y) = patch.position;
                let bounds = (x, y, image.width, image.height);
                cgs_copy_region(
                    self.cgs_canvas
                        .as_mut()
                        .context("missing SD2005 CGS canvas")?,
                    &image,
                    (x, y),
                    true,
                )?;
                self.upload_cgs_region(bounds)?;
            }
            self.cgs_mouths = mouths;
            self.shown_mouths = vec![usize::MAX; self.cgs_mouths.len()];
            self.cgs_next_frame += 1;
        }
        Ok(())
    }

    fn update_mouths(&mut self, voice: &VoiceActivity, now: u64) -> Result<()> {
        if self.cgs_canvas.is_none() {
            return Ok(());
        }
        for (index, mouth) in self.cgs_mouths.iter().enumerate() {
            let frame = if voice.is_active(mouth.speaker, now) {
                if mouth.frames.len() > 1 {
                    1 + ((now / 3) as usize % (mouth.frames.len() - 1))
                } else {
                    0
                }
            } else {
                0
            };
            if self.shown_mouths[index] == frame {
                continue;
            }
            let (x, y, width, height) = mouth.bounds;
            let mut patch = Image::empty(width, height);
            let canvas = self.cgs_canvas.as_ref().unwrap();
            for row in 0..height as usize {
                let source_start = ((y as usize + row) * canvas.width as usize + x as usize) * 4;
                let source_end = source_start + width as usize * 4;
                let target_start = row * width as usize * 4;
                patch.rgba[target_start..target_start + width as usize * 4]
                    .copy_from_slice(&canvas.rgba[source_start..source_end]);
            }
            let image = Image::decode_png(&mouth.frames[frame])?;
            cgs_copy_region(&mut patch, &image, (0, 0), false)?;
            self.texture
                .as_mut()
                .context("missing SD2005 CGS texture")?
                .update(
                    Some(Rect::new(x as i32, y as i32, width, height)),
                    &patch.rgba,
                    width as usize * 4,
                )?;
            self.shown_mouths[index] = frame;
        }
        Ok(())
    }
}

impl<'a> Sprite<'a> {
    fn update_movie(
        &mut self,
        creator: &'a TextureCreator<WindowContext>,
        now: u64,
        jumped: bool,
    ) -> Result<()> {
        let Some(decoder) = self.decoder.as_mut() else {
            return Ok(());
        };
        let target =
            ((now.saturating_sub(self.start)) as f64 * decoder.frame_rate() / FPS as f64) as u64;
        if self.shown.is_some_and(|last| target <= last) || decoder.is_finished() {
            return Ok(());
        }
        let frame = if self.shown.is_none() && target > 0 {
            decoder.seek_frame_from_start(target)?
        } else if jumped {
            decoder.seek_frame(target)?
        } else {
            decoder.frame_at(target)?
        };
        let Some(frame) = frame else {
            return Ok(());
        };
        if self.texture.is_none() {
            let format = if frame.rgba().is_some() {
                PixelFormat::RGBA32
            } else {
                PixelFormat::IYUV
            };
            let mut next = creator.create_texture_streaming(format, frame.width, frame.height)?;
            next.set_blend_mode(BlendMode::Blend);
            next.set_scale_mode(ScaleMode::Linear);
            self.texture = Some(next);
        }
        let target = self
            .texture
            .as_mut()
            .context("missing SD2005 movie texture")?;
        match &frame.pixels {
            Pixels::Rgba(rgba) => target.update(None, rgba, frame.width as usize * 4)?,
            Pixels::I420(yuv) => target.update(None, yuv, frame.width as usize)?,
            Pixels::YuvPlanes(planes) => planes.upload(target).map_err(anyhow::Error::msg)?,
        }
        self.shown = Some(frame.index);
        decoder.recycle_frame(frame);
        Ok(())
    }
}

fn still(vfs: &Vfs, path: &str) -> Result<Image> {
    if let Some(png) = vfs.resolve_as(path, "png") {
        return Ok(Image::decode_png(&vfs.read(png)?)?);
    }
    let jpg = vfs
        .resolve_as(path, "jpg")
        .or_else(|| vfs.resolve_as(path, "jpeg"))
        .with_context(|| format!("missing SD2005 still {path}"))?;
    let bytes = vfs.read(jpg)?;
    let mut decoder = jpeg_decoder::Decoder::new(std::io::Cursor::new(bytes));
    let pixels = decoder.decode().context("decoding SD2005 JPEG still")?;
    let info = decoder.info().context("missing SD2005 JPEG dimensions")?;
    let pixel_count = usize::from(info.width) * usize::from(info.height);
    let mut rgba = Vec::with_capacity(pixel_count * 4);
    match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => {
            anyhow::ensure!(
                pixels.len() == pixel_count * 3,
                "invalid SD2005 RGB JPEG size"
            );
            for pixel in pixels.chunks_exact(3) {
                rgba.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
            }
        }
        jpeg_decoder::PixelFormat::L8 => {
            anyhow::ensure!(
                pixels.len() == pixel_count,
                "invalid SD2005 grayscale JPEG size"
            );
            for &luminance in &pixels {
                rgba.extend_from_slice(&[luminance, luminance, luminance, 255]);
            }
        }
        format => anyhow::bail!("unsupported SD2005 JPEG pixel format {format:?}"),
    }
    Ok(Image::from_rgba(
        u32::from(info.width),
        u32::from(info.height),
        rgba,
    ))
}

fn create<'a>(
    creator: &'a TextureCreator<WindowContext>,
    vfs: &Vfs,
    id: String,
    art: Art,
    size: (u32, u32),
    path: &str,
    start: u64,
) -> Result<Sprite<'a>> {
    let mut sprite = Sprite {
        id,
        texture: None,
        decoder: None,
        start,
        shown: None,
        size,
        cgs_canvas: None,
        cgs_frames: Vec::new(),
        cgs_next_frame: 0,
        cgs_last_time: None,
        cgs_mouths: Vec::new(),
        shown_mouths: Vec::new(),
        position: (
            [0.0; 2],
            [size.0 as f32 / 2.0, size.1 as f32 / 2.0],
            start,
            0,
        ),
        zoom: ([1.0; 2], [1.0; 2], start, 0),
        colour: ([255; 4], [255; 4], start, 0),
    };
    if art == Art::Movie {
        let handle = vfs
            .resolve_as(path, "wmv")
            .with_context(|| format!("missing SD2005 movie {path}"))?;
        let mut decoder = match vfs.reader(handle) {
            Some(reader) => VideoDecoder::open_reader(reader)?,
            None => VideoDecoder::open(vfs.read(handle)?)?,
        };
        decoder.set_scaler(VideoScaler::Gpu)?;
        sprite.decoder = Some(Box::new(decoder));
    } else if art == Art::Solid {
        sprite.texture = Some(texture(creator, &Image::from_rgba(1, 1, vec![255; 4]))?);
    } else if art == Art::Cgs {
        let bytes = vfs.read_path_as(path, "cgs")?;
        let (image, frames) = cgs_image(&bytes)?;
        sprite.texture = Some(texture(creator, &image)?);
        sprite.cgs_canvas = Some(image);
        sprite.cgs_frames = frames;
    } else {
        let image = still(vfs, path)?;
        sprite.texture = Some(texture(creator, &image)?);
    }
    Ok(sprite)
}

fn viewport(canvas: &Canvas<Window>) -> Result<(f32, f32, f32)> {
    Ok(fit_stage(canvas.output_size()?))
}

fn pointer_position(canvas: &Canvas<Window>, x: f32, y: f32, touch: bool) -> Result<Option<(u32, u32)>> {
    let size = canvas.output_size()?;
    let (width, height) = if touch { (1, 1) } else { canvas.window().size() };
    if width == 0 || height == 0 {
        return Ok(None);
    }
    Ok(stage_point(size, x * size.0 as f32 / width as f32, y * size.1 as f32 / height as f32))
}

fn stage_point(size: (u32, u32), x: f32, y: f32) -> Option<(u32, u32)> {
    let (left, top, scale) = fit_stage(size);
    let x = (x - left) / scale;
    let y = (y - top) / scale;
    ((0.0..640.0).contains(&x) && (0.0..480.0).contains(&y))
        .then_some((x as u32, y as u32))
}

// Playback and its toolbar share a 640x480 stage. Even with Full selected in
// the original game's options, fit that stage inside the Vita surface.
fn fit_stage((width, height): (u32, u32)) -> (f32, f32, f32) {
    let scale = (width as f32 / 640.0).min(height as f32 / 480.0);
    (
        (width as f32 - 640.0 * scale) / 2.0,
        (height as f32 - 480.0 * scale) / 2.0,
        scale,
    )
}

fn draw_scene(
    canvas: &mut Canvas<Window>,
    sprites: &mut [Sprite<'_>],
    captions: &[Texture<'_>],
    choice: Option<(&mut [Texture<'_>], usize)>,
    now: u64,
    film_layout: (u32, u32, u32, u32),
) -> Result<()> {
    let (left, top, scale) = viewport(canvas)?;
    let (film_width, film_height, center_x, center_y) = film_layout;
    let film_left = left + (center_x as f32 - film_width as f32 / 2.0) * scale;
    let film_top = top + (center_y as f32 - film_height as f32 / 2.0) * scale;
    canvas.set_draw_color(Color::BLACK);
    canvas.clear();
    canvas.set_clip_rect(Rect::new(
        film_left.round() as i32,
        film_top.round() as i32,
        (film_width as f32 * scale).round() as u32,
        (film_height as f32 * scale).round() as u32,
    ));
    for sprite in sprites.iter_mut() {
        let rgba = sprite.colour_at(now);
        let (w, h) = (sprite.size.0 as f32, sprite.size.1 as f32);
        let [x, y] = sprite.position_at(now);
        let [zoom_x, zoom_y] = sprite.zoom_at(now);
        let area = FRect::new(
            film_left + (x - w * zoom_x / 2.0) * scale,
            film_top + (y - h * zoom_y / 2.0) * scale,
            w * zoom_x * scale,
            h * zoom_y * scale,
        );
        if let Some(texture) = sprite.texture.as_mut() {
            texture.set_color_mod(rgba[0], rgba[1], rgba[2]);
            texture.set_alpha_mod(rgba[3]);
            canvas.copy(texture, None, area)?;
        }
    }
    canvas.set_clip_rect(None);
    let mut y = top + 414.0 * scale;
    for caption in captions.iter().rev() {
        let q = caption.query();
        let line_scale = (576.0 / q.width as f32).min(0.68);
        let (width, height) = (
            q.width as f32 * line_scale * scale,
            q.height as f32 * line_scale * scale,
        );
        y -= height + 2.0 * scale;
        canvas.copy(
            caption,
            None,
            FRect::new(left + (640.0 * scale - width) / 2.0, y, width, height),
        )?;
    }
    if let Some((labels, selected)) = choice {
        let item_width = 640.0 / labels.len().max(1) as f32;
        for (i, label) in labels.iter_mut().enumerate() {
            let q = label.query();
            let ratio = (item_width - 24.0).min(280.0) / q.width.max(1) as f32;
            let ratio = ratio.min(0.68);
            let width = q.width as f32 * ratio * scale;
            let height = q.height as f32 * ratio * scale;
            let x = left + (i as f32 * item_width + (item_width - width / scale) / 2.0) * scale;
            let y = top + 435.0 * scale;
            label.set_color_mod(
                if i == selected { 220 } else { 165 },
                if i == selected { 220 } else { 165 },
                if i == selected { 220 } else { 165 },
            );
            canvas.copy(label, None, FRect::new(x, y, width, height))?;
        }
    }
    Ok(())
}

enum SceneResult {
    Exit(bool),
    Title,
    Load(SaveData),
    Seek(u64),
    Next(Option<String>),
}

struct Playback {
    speed: usize,
    auto: bool,
    options: menu::Options,
    backlog: std::collections::VecDeque<String>,
    toolbar: ToolbarState,
}

#[derive(Default)]
struct BgmState {
    slot: Option<u8>,
    name: Option<String>,
}

impl Playback {
    fn rate(&self) -> f32 {
        PLAYBACK_RATES[self.speed.saturating_sub(1).min(PLAYBACK_RATES.len() - 1)]
    }
    fn gains(&self, bgm: f32) -> Gains {
        let gain = if self.options.speed_mute && self.rate() > 1.0 {
            0.0
        } else {
            f32::from(self.options.volume) / 10.0
        };
        Gains {
            bgm: bgm * gain,
            voice: gain,
            se: gain,
            system: gain,
        }
    }
}

struct SceneVoice {
    source: std::sync::Arc<Vec<u8>>,
    start: u64,
    origin: u64,
    pcm: std::sync::Arc<media::AudioBuffer>,
}

impl SceneVoice {
    fn play_at(&mut self, mixer: &Mixer, now: u64, rate: f32) -> Result<()> {
        let offset = now.saturating_sub(self.origin) as usize;
        // A forward skip can reuse samples already published by the worker.
        // Leave enough reserve for the worker to publish its next block.
        let ready = {
            let pcm = self.pcm.snapshot();
            let reserve = (media::SAMPLE_RATE as f32 * rate * 0.25) as usize;
            (pcm.is_complete() || pcm.frames().saturating_sub(offset) >= reserve)
                && (offset >= pcm.frames() || !pcm.run(offset).is_empty())
        };
        if !ready || now < self.origin {
            self.pcm = media::audio::decode_scene_voice(
                self.source.clone(),
                now.saturating_sub(self.start),
                rate,
            )?;
            self.origin = now;
        }
        mixer.play_voice_on_timeline(self.pcm.clone(), self.origin, now);
        Ok(())
    }
}

fn play_scene(
    canvas: &mut Canvas<Window>,
    creator: &TextureCreator<WindowContext>,
    events: &mut sdl3::EventPump,
    vfs: &Vfs,
    mixer: &Mixer,
    font: &days_font::Font,
    root: &Path,
    name: &str,
    state_at_start: &script::State,
    start_frame: u64,
    start_choice: Option<String>,
    playback: &mut Playback,
    slot_page: &mut usize,
    replay: bool,
    replay_stop: Option<u64>,
    feel_gauge: &mut FeelGauge<'_>,
    bar: &mut menu::Bar<'_>,
    bgm_state: &mut BgmState,
    state: &mut script::State,
    scene: Scene,
) -> Result<SceneResult> {
    let mut sprites: Vec<Sprite<'_>> = Vec::new();
    let mut captions = Vec::new();
    let mut caption_ids = Vec::new();
    let mut pending_captions = scene.captions.iter().peekable();
    let mut voice_activity = VoiceActivity::default();
    let mut voice = None;
    if let Some((frame, path)) = scene
        .actions
        .iter()
        .find_map(|(frame, command)| match command {
            Command::Voice(path) => Some((*frame, path)),
            _ => None,
        })
    {
        let track = vfs.read_path_as(&format!("scene/{path}"), "wma")?;
        let source = std::sync::Arc::new(track);
        let origin = audio_frame(frame.max(start_frame) as f64);
        let offset = origin - audio_frame(frame as f64);
        let pcm = media::audio::decode_scene_voice(source.clone(), offset, playback.rate())
            .context("decoding SD2005 WMA voice")?;
        voice = Some(SceneVoice {
            source,
            start: audio_frame(frame as f64),
            origin,
            pcm,
        });
    }
    let mut start_voice = false;
    let mut jumped = start_frame > 0;
    let mut actions = scene.actions.into_iter().peekable();
    let mut labels = Vec::new();
    if let Some(choice) = &scene.choice {
        for (_, label) in &choice.routes {
            let rendered = text::render_line(font, label, [255; 3], false);
            let image =
                Image::from_rgba(rendered.width as u32, rendered.height as u32, rendered.rgba);
            labels.push(texture(creator, &image)?);
        }
    }
    let mut selected = 0;
    let mut choice_open = false;
    let mut chosen = start_choice;
    let mut scene_frames = start_frame as f64;
    let ui_creator = canvas.texture_creator();
    let mut menu_transition = menu::Transition::new(&ui_creator);
    let mut paused = false;
    let mut bgm_gain = 1.0;
    let mut film_layout = (640, 348, 320, 240);
    let mut system_menu_visible = true;
    let mut last_tick = Instant::now();
    mixer.reanchor_script_timeline(audio_frame(scene_frames));
    let mut last_audio_health = last_tick;
    loop {
        let tick = Instant::now();
        if !paused {
            scene_frames += tick.duration_since(last_tick).as_secs_f64()
                * FPS as f64
                * f64::from(playback.rate());
        }
        last_tick = tick;
        let now = scene_frames as u64;
        mixer.sync_script_timeline(audio_frame(scene_frames));
        if tick.duration_since(last_audio_health) >= Duration::from_secs(1) {
            mixer.log_audio_health();
            last_audio_health = tick;
        }
        while let Some(caption) = pending_captions.next_if(|caption| caption.start <= now) {
            for line in &caption.lines {
                if playback.backlog.len() == 512 {
                    playback.backlog.pop_front();
                }
                playback.backlog.push_back(line.clone());
            }
        }
        let choosing = scene.choice.as_ref().filter(|choice| {
            chosen.is_none()
                && !replay
                && !playback.auto
                && now >= choice.start
                && (choice.end <= choice.start || now < choice.end)
        });
        if choosing.is_some() && !choice_open && playback.options.select_speed_reset {
            playback.speed = 1;
            mixer.set_rate(1.0);
            mixer.set_gains(playback.gains(bgm_gain));
        }
        choice_open = choosing.is_some();
        let event = playback.toolbar.update(
            tick,
            input(events),
            system_menu_visible,
            choosing.is_some(),
            replay,
            playback.speed,
        );
        let bar_focus = if system_menu_visible {
            playback.toolbar.focus
        } else {
            None
        };
        let mut open = 0;
        let mut jump_to = None;
        let mut choice_click = None;
        match event {
            Some(Input::Pointer(x, y, touch)) => {
                if let Some((x, y)) = pointer_position(canvas, x, y, touch)? {
                    if let Some(button) = system_menu_visible
                        .then(|| bar.button_at(x, y, replay))
                        .flatten()
                    {
                        if button != 5 || playback.speed != 5 {
                            open = button;
                        }
                    } else if choosing.is_some() && y >= 430 && !labels.is_empty() {
                        choice_click = Some(x as usize * labels.len() / 640);
                    }
                }
            }
            Some(Input::Quit) => return Ok(SceneResult::Exit(true)),
            Some(Input::Cancel) if replay => return Ok(SceneResult::Title),
            Some(Input::Cancel) if choosing.is_some() => selected = (selected + 1) % labels.len(),
            Some(Input::Menu) => open = 7,
            Some(Input::Left) if choosing.is_none() && !replay => {
                return Ok(SceneResult::Seek(now.saturating_sub(5 * FPS)));
            }
            Some(Input::Right) if choosing.is_none() && !replay => {
                jump_to = scene
                    .captions
                    .iter()
                    .find(|caption| caption.start > now)
                    .map(|caption| caption.start);
            }
            Some(Input::Confirm) if bar_focus.is_some() => {
                let button = bar_focus.unwrap_or(1);
                open = if button == 5 && playback.speed == 5 {
                    0
                } else {
                    button
                };
            }
            Some(Input::Confirm) if choosing.is_some() => {
                let (route, label) = &choosing.unwrap().routes[selected];
                if route.is_empty() {
                    state.result = label.clone();
                } else {
                    chosen = Some(route.clone());
                }
            }
            Some(Input::Confirm) => open = 1,
            Some(Input::SpeedUp | Input::PageRight) => {
                if usize::from(playback.speed) < PLAYBACK_RATES.len() {
                    playback.speed += 1;
                    mixer.set_rate(playback.rate());
                    mixer.set_gains(playback.gains(bgm_gain));
                    paused = false;
                    mixer.resume_script();
                }
            }
            Some(Input::SpeedDown | Input::PageLeft) => {
                if playback.speed > 1 {
                    playback.speed -= 1;
                    mixer.set_rate(playback.rate());
                    mixer.set_gains(playback.gains(bgm_gain));
                    paused = false;
                    mixer.resume_script();
                }
            }
            Some(Input::Auto) => open = 6,
            Some(Input::SkipToChoice) if choosing.is_some() => {}
            Some(Input::SkipToChoice) => {
                jump_to = scene
                    .choice
                    .as_ref()
                    .filter(|choice| choice.start > now)
                    .map(|choice| choice.start);
            }
            Some(Input::Up) if choosing.is_some() => {
                selected = (selected + labels.len() - 1) % labels.len()
            }
            Some(Input::Down) if choosing.is_some() => selected = (selected + 1) % labels.len(),
            _ => {}
        }
        if let Some(index) = choice_click {
            selected = index;
            let (route, label) = &choosing.expect("choice is visible").routes[index];
            if route.is_empty() {
                state.result = label.clone();
            } else {
                chosen = Some(route.clone());
            }
        }
        if let Some(frame) = jump_to {
            // Retain the scene and its forward PCM window. Only dialogue
            // changes position. BGM keeps playing through the clock jump.
            mixer.discard_queued_output();
            mixer.stop_dialogue();
            scene_frames = frame as f64;
            let target = audio_frame(scene_frames);
            mixer.reanchor_script_timeline(target);
            jumped = true;
            start_voice = voice.as_ref().is_some_and(|track| track.start <= target);
            last_tick = Instant::now();
            continue;
        }
        match open {
            0 => {}
            1 => {
                paused = !paused;
                if paused {
                    mixer.pause_script();
                } else {
                    mixer.resume_script();
                }
            }
            2..=5 => {
                playback.speed = usize::from(open - 1);
                mixer.set_rate(playback.rate());
                mixer.set_gains(playback.gains(bgm_gain));
                paused = false;
                mixer.resume_script();
            }
            6 => playback.auto = !playback.auto,
            7..=9 => {
                mixer.pause_script();
                let displayed_captions = if playback.options.subtitles {
                    captions.as_slice()
                } else {
                    &[]
                };
                menu_transition.capture(canvas, |canvas| {
                    draw_scene(
                        canvas,
                        &mut sprites,
                        displayed_captions,
                        None,
                        now,
                        film_layout,
                    )
                })?;
                match open {
                    7 => {
                        let mut focus = (0, usize::from(playback.options.volume - 1));
                        loop {
                            let action = menu::option(
                                canvas,
                                &ui_creator,
                                events,
                                vfs,
                                &mut playback.options,
                                &mut focus,
                                &mut menu_transition,
                            )?;
                            if matches!(&action, menu::Action::Select(_) | menu::Action::Back) {
                                playback.options.write(root)?;
                            }
                            match action {
                                menu::Action::Select(21) => {
                                    match menu::slots(
                                        canvas,
                                        &ui_creator,
                                        events,
                                        vfs,
                                        font,
                                        menu::Slots::Load,
                                        slot_page,
                                        &mut menu_transition,
                                        |_| Ok(()),
                                        |page| {
                                            std::array::from_fn(|row| {
                                                slot_label(root, page * 10 + row)
                                            })
                                        },
                                    )? {
                                        menu::SlotAction::Select(index) => {
                                            if let Some((_, data, _)) = slot(root, index) {
                                                return Ok(SceneResult::Load(data));
                                            }
                                        }
                                        menu::SlotAction::Quit => {
                                            return Ok(SceneResult::Exit(true));
                                        }
                                        menu::SlotAction::Back => {}
                                    }
                                }
                                menu::Action::Select(22) => return Ok(SceneResult::Title),
                                menu::Action::Quit => return Ok(SceneResult::Exit(true)),
                                _ => break,
                            }
                        }
                    }
                    8 => {
                        if matches!(
                            menu::backlog(
                                canvas,
                                &ui_creator,
                                events,
                                vfs,
                                font,
                                &playback.backlog,
                                &mut menu_transition,
                            )?,
                            menu::Action::Quit
                        ) {
                            return Ok(SceneResult::Exit(true));
                        }
                    }
                    9 => {
                        if matches!(
                            menu::slots(
                                canvas,
                                &ui_creator,
                                events,
                                vfs,
                                font,
                                menu::Slots::Save,
                                slot_page,
                                &mut menu_transition,
                                |index| write_slot(
                                    &slot_path(root, index),
                                    name,
                                    now.min(scene.end.saturating_sub(1)),
                                    chosen.as_deref(),
                                    state_at_start
                                ),
                                |page| std::array::from_fn(|row| slot_label(root, page * 10 + row)),
                            )?,
                            menu::SlotAction::Quit
                        ) {
                            return Ok(SceneResult::Exit(true));
                        }
                    }
                    _ => unreachable!(),
                }
                mixer.set_gains(playback.gains(bgm_gain));
                if !paused {
                    mixer.resume_script();
                }
                last_tick = Instant::now();
            }
            _ => {}
        }
        if now >= replay_stop.unwrap_or(scene.end).min(scene.end) {
            let timeout = scene
                .choice
                .as_ref()
                .and_then(|choice| choice.timeout.clone());
            return Ok(SceneResult::Next(
                chosen
                    .or(timeout)
                    .or_else(|| (!scene.next.is_empty()).then_some(scene.next)),
            ));
        }
        while actions.peek().is_some_and(|(frame, _)| *frame <= now) {
            let (frame, command) = actions.next().unwrap();
            match command {
                Command::Create {
                    id,
                    art,
                    size,
                    path,
                } => {
                    let old = sprites.iter().position(|sprite| sprite.id == id);
                    let sprite =
                        create(creator, vfs, id, art, size, &format!("scene/{path}"), frame)
                            .with_context(|| format!("loading SD2005 art {path}"))?;
                    if let Some(i) = old {
                        sprites[i] = sprite;
                    } else {
                        sprites.push(sprite);
                    }
                }
                Command::Erase(id) => sprites.retain(|sprite| sprite.id != id),
                Command::Position(id, x, y, duration) => {
                    if let Some(sprite) = sprites.iter_mut().find(|sprite| sprite.id == id) {
                        sprite.position = (sprite.position_at(frame), [x, y], frame, duration);
                    }
                }
                Command::Zoom(id, scale, duration) => {
                    if let Some(sprite) = sprites.iter_mut().find(|sprite| sprite.id == id) {
                        let current = sprite.zoom_at(frame);
                        sprite.zoom = (current, [scale; 2], frame, duration);
                    }
                }
                Command::Colour(id, colour, duration) => {
                    if let Some(sprite) = sprites.iter_mut().find(|sprite| sprite.id == id) {
                        let [a, r, g, b] = colour.to_be_bytes();
                        sprite.colour = (sprite.colour_at(frame), [r, g, b, a], frame, duration);
                    }
                }
                Command::Voice(_) => {
                    if voice
                        .as_ref()
                        .is_some_and(|track| track.start == audio_frame(frame as f64))
                    {
                        start_voice = true;
                    }
                }
                Command::LipSync(path) => {
                    let bytes = vfs.read_path_as(&format!("scene/{path}"), "vc")?;
                    voice_activity = VoiceActivity {
                        started: frame,
                        seconds: decode_voice_activity(&bytes)
                            .with_context(|| format!("decoding SD2005 lip sync {path}"))?,
                    };
                }
                Command::Music { slot, name, gain } => {
                    bgm_gain = gain;
                    mixer.set_gains(playback.gains(bgm_gain));
                    if bgm_state.name.as_deref() != Some(name.as_str()) {
                        let path = format!("etc/bgm/{name}");
                        let music =
                            media::audio::decode_audio_bgm(vfs.read_path_as(&path, "ogg")?, true)?;
                        mixer.play_bgm_named_on_timeline(
                            path,
                            None,
                            music,
                            frame.saturating_mul(u64::from(media::SAMPLE_RATE)) / FPS,
                            audio_frame(scene_frames),
                        );
                        bgm_state.name = Some(name);
                    }
                    bgm_state.slot = Some(slot);
                }
                Command::StopMusic(slot) if bgm_state.slot == Some(slot) => {
                    mixer.stop_bgm();
                    bgm_state.slot = None;
                    bgm_state.name = None;
                }
                Command::StopMusic(_) => {}
                Command::Feeling { from, to } => feel_gauge.set(from, to, frame >= start_frame),
                Command::FilmLayout {
                    width,
                    height,
                    center_x,
                    center_y,
                } => film_layout = (width, height, center_x, center_y),
                Command::SystemMenu(visible) => system_menu_visible = visible,
            }
        }
        for sprite in &mut sprites {
            sprite.update_movie(creator, now, jumped)?;
            sprite.update_cgs(now)?;
            sprite.update_mouths(&voice_activity, now)?;
        }
        if start_voice && !paused {
            if let Some(track) = &mut voice {
                track.play_at(mixer, audio_frame(scene_frames), playback.rate())?;
            }
            start_voice = false;
        }
        if jumped {
            last_tick = Instant::now();
            jumped = false;
        }
        let mut visible = Vec::new();
        for (i, caption) in scene.captions.iter().enumerate() {
            if (caption.start..caption.end).contains(&now) {
                if !caption.append {
                    visible.clear();
                }
                visible.push(i);
            }
        }
        if caption_ids != visible {
            captions.clear();
            for i in &visible {
                for line in &scene.captions[*i].lines {
                    let rendered = text::render_line(font, line, [255; 3], false);
                    let image = Image::from_rgba(
                        rendered.width as u32,
                        rendered.height as u32,
                        rendered.rgba,
                    );
                    captions.push(texture(creator, &image)?);
                }
            }
            caption_ids = visible;
        }
        let choice_alpha = choosing.map(|choice| {
            let remaining = choice.end.saturating_sub(now);
            if choice.end > choice.start && remaining < FPS {
                (remaining.saturating_mul(255) / FPS).min(255) as u8
            } else {
                255
            }
        });
        for label in &mut labels {
            label.set_alpha_mod(choice_alpha.unwrap_or(255));
        }
        let selection = choosing.map(|_| (labels.as_mut_slice(), selected));
        let displayed_captions = if playback.options.subtitles {
            captions.as_slice()
        } else {
            &[]
        };
        draw_scene(
            canvas,
            &mut sprites,
            displayed_captions,
            selection,
            now,
            film_layout,
        )?;
        for label in &mut labels {
            label.set_alpha_mod(255);
            label.set_color_mod(255, 255, 255);
        }
        if system_menu_visible {
            let bar_focus = playback.toolbar.focus;
            let alpha = playback.toolbar.alpha(tick);
            feel_gauge.draw(canvas, alpha)?;
            bar.draw(
                canvas,
                bar_focus,
                if paused {
                    0
                } else {
                    speed_button(playback.speed) - 1
                },
                playback.auto,
                replay,
                alpha,
            )?;
        }
        if paused {
            mixer.pause_script();
        }
        menu_transition.present(canvas, 500)?;
        std::thread::sleep(Duration::from_millis(4));
    }
}

pub(crate) fn run(
    root: &Path,
    canvas: &mut Canvas<Window>,
    events: &mut sdl3::EventPump,
    audio: Option<&crate::vita_launcher::audio::AudioManager>,
) -> Result<bool> {
    anyhow::ensure!(
        vfs::is_school_days_2005(root),
        "missing School Days 2005 files in {}",
        root.display()
    );
    let creator = canvas.texture_creator();
    use crate::vita_loading_screen_enhanced::{LoadingConfig, LoadingScreen};
    let mut loading = LoadingScreen::new(&creator, LoadingConfig::school_days_2005())?;
    loading.render(canvas, 0.0)?;
    let root_path = root.to_owned();
    let (vfs, background) = loading.wait(canvas, events, 0.0, 0.65, move || {
        let vfs = Vfs::mount(&root_path)?;
        let background = (|| -> Result<Image> {
            Ok(Image::decode_png(&vfs.read_path("etc/title/title.png")?)?)
        })();
        Ok((vfs, background))
    })?;
    match background.and_then(|image| loading.set_background(&image)) {
        Ok(()) => {}
        Err(error) => log::warn!("SD2005 loading background: {error:#}"),
    }
    loading.render(canvas, 0.65)?;
    let root_path = root.to_owned();
    let (font, mut options) = loading.wait(canvas, events, 0.65, 0.9, move || {
        std::fs::create_dir_all(root_path.join("SAVE"))?;
        let raw = crate::ui::font_inflate::inflate(
            include_bytes!("../../assets/daysengine-font.dat.zlib"),
            crate::ui::font_inflate::FONT_BYTES,
        )?;
        Ok((days_font::Font::parse(raw)?, menu::Options::read(&root_path)))
    })?;
    let resume_file = resume_path(root);
    let mixer = Mixer::new();
    // Keep the launcher's device alive across the game and launcher handoff.
    let _game_audio = audio.map(|audio| audio.play_game(mixer.clone())).transpose()?;
    let mut slot_page = 0;
    let mut title_focus = 1;
    loading.finish(canvas)?;
    drop(loading);
    let mut title_transition = menu::Transition::new(&creator);
    'title: loop {
        title_transition.from_black()?;
        let mut returning_from_slots = false;
        let title_action = loop {
            match menu::title(
                canvas,
                &creator,
                events,
                &vfs,
                &mut title_focus,
                &mut title_transition,
                returning_from_slots,
            )? {
                menu::Action::Select(1) => break TitleAction::NewGame,
                menu::Action::Select(index @ (2 | 3)) => {
                    let mode = if index == 2 {
                        menu::Slots::Load
                    } else {
                        menu::Slots::Replay
                    };

                    match menu::slots(
                        canvas,
                        &creator,
                        events,
                        &vfs,
                        &font,
                        mode,
                        &mut slot_page,
                        &mut title_transition,
                        |_| Ok(()),
                        |page| std::array::from_fn(|row| slot_label(root, page * 10 + row)),
                    )? {
                        menu::SlotAction::Select(index) => {
                            if let Some((_, data, mut history)) = slot(root, index) {
                                if mode == menu::Slots::Replay {
                                    history.push(data);
                                    let mut playback = history.into_iter();
                                    let first =
                                        playback.next().expect("replay includes saved scene");
                                    break TitleAction::Load(first, playback.collect(), true);
                                }
                                break TitleAction::Load(data, Vec::new(), false);
                            }
                        }
                        menu::SlotAction::Quit => return Ok(true),
                        menu::SlotAction::Back => {}
                    }
                    returning_from_slots = true;
                }
                menu::Action::Select(4) | menu::Action::Back => {
                    let action = menu::title_confirmation(
                        canvas,
                        &creator,
                        events,
                        &vfs,
                        &mut title_transition,
                    )?;
                    if matches!(action, menu::Action::Select(1)) {
                        break TitleAction::Back;
                    }
                    if matches!(action, menu::Action::Quit) {
                        return Ok(true);
                    }
                }
                menu::Action::Quit => return Ok(true),
                _ => {}
            }
        };

        let mut playback = Playback {
            speed: 1,
            auto: false,
            options,
            backlog: Default::default(),
            toolbar: ToolbarState::new(Instant::now()),
        };
        mixer.set_rate(1.0);
        mixer.set_gains(playback.gains(1.0));
        let mut feel_gauge = FeelGauge::load(&creator, &vfs)?;
        let mut bar = menu::Bar::load(&creator, &vfs)?;
        let mut bgm_state = BgmState::default();
        let (mut next, mut state, mut resume_frame, mut resume_choice, mut replay_path, mut replay) =
            match title_action {
                TitleAction::Load(data, history, replay) => (
                    data.scene,
                    data.state,
                    data.frame,
                    data.chosen,
                    history.into_iter(),
                    replay,
                ),
                TitleAction::NewGame => {
                    let _ = std::fs::remove_file(&resume_file);
                    (
                        "chap0".to_owned(),
                        script::State::default(),
                        0,
                        None,
                        Vec::new().into_iter(),
                        false,
                    )
                }
                TitleAction::Back => return Ok(false),
            };
        feel_gauge.restore(&state);
        for _ in 0..100_000usize {
            let name = next.clone();
            let path = format!("script/{name}.xml");
            let bytes = match vfs.read_path(&path) {
                Ok(bytes) => bytes,
                Err(error) => {
                    log::error!("SD2005 route stopped at {name}: {error}");
                    break;
                }
            };
            let state_at_start = state.clone();
            let start_frame = resume_frame;
            let start_choice = resume_choice.take();
            let mut parsed_state = state_at_start.clone();
            let scene = Scene::parse_with(&bytes, &mut parsed_state, &|target| {
                let path = target.replace('\\', "/").to_ascii_lowercase();
                vfs.read_path(&format!("script/{path}.xml")).ok()
            })
            .with_context(|| format!("reading SD2005 scene {name}"))?;
            let scene_end = scene.end;
            state = parsed_state;
            log::info!("SD2005 playing {name}, {} script frames", scene.end);
            let action = play_scene(
                canvas,
                &creator,
                events,
                &vfs,
                &mixer,
                &font,
                root,
                &name,
                &state_at_start,
                if replay {
                    0
                } else {
                    start_frame.min(scene.end.saturating_sub(1))
                },
                start_choice,
                &mut playback,
                &mut slot_page,
                replay,
                (replay && (start_frame > 0 || replay_path.len() == 0)).then_some(start_frame),
                &mut feel_gauge,
                &mut bar,
                &mut bgm_state,
                &mut state,
                scene,
            )
            .with_context(|| format!("playing SD2005 scene {name}"))?;
            if matches!(&action, SceneResult::Seek(_) | SceneResult::Next(_)) {
                mixer.stop_scene_sounds();
            } else {
                mixer.stop_all();
            }
            options = playback.options;
            match action {
                SceneResult::Exit(quit) => return Ok(quit),
                SceneResult::Title => continue 'title,
                SceneResult::Load(data) => {
                    playback.backlog.clear();
                    feel_gauge.restore(&data.state);
                    next = data.scene;
                    state = data.state;
                    resume_frame = data.frame;
                    resume_choice = data.chosen;
                    replay_path = Vec::new().into_iter();
                    replay = false;
                    continue;
                }
                SceneResult::Seek(frame) => {
                    state = state_at_start;
                    feel_gauge.restore(&state);
                    resume_frame = frame.min(scene_end.saturating_sub(1));
                    resume_choice = None;
                    continue;
                }
                SceneResult::Next(_) if replay => {
                    let Some(data) = replay_path.next() else {
                        mixer.stop_all();
                        continue 'title;
                    };
                    feel_gauge.restore(&data.state);
                    next = data.scene;
                    state = data.state;
                    resume_frame = data.frame;
                    resume_choice = data.chosen;
                }
                SceneResult::Next(Some(target)) => {
                    next = target;
                    resume_frame = 0;
                    resume_choice = None;
                    save_resume(&resume_file, &next, &state)?;
                }
                SceneResult::Next(None) => {
                    mixer.stop_all();
                    let _ = std::fs::remove_file(&resume_file);
                    break;
                }
            }
        }
        log::info!("SD2005 route finished at {next}");
    }
}
