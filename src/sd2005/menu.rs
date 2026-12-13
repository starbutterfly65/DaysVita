use super::{input, pointer_position, texture, viewport, Input};
use crate::{install::vfs::Vfs, playback::text};
use anyhow::{Context, Result};
use days_ui::{Cmap, Image};
use sdl3::{
    pixels::{Color, PixelFormat},
    rect::Rect,
    render::{BlendMode, Canvas, FRect, Texture, TextureCreator},
    video::{Window, WindowContext},
    EventPump,
};
use std::time::{Duration, Instant};

type Creator = TextureCreator<WindowContext>;
type Screen = Canvas<Window>;

fn clickable_input(
    canvas: &Screen,
    events: &mut EventPump,
    selected: &mut u8,
    hit: impl FnOnce(u32, u32) -> Option<u8>,
) -> Result<Option<Input>> {
    let event = input(events);
    let Some(Input::Pointer(x, y, touch)) = event else {
        return Ok(event);
    };
    let Some(id) = pointer_position(canvas, x, y, touch)?.and_then(|(x, y)| hit(x, y)) else {
        return Ok(None);
    };
    *selected = id;
    Ok(Some(Input::Confirm))
}

fn region(map: &Cmap, x: u32, y: u32, ids: std::ops::RangeInclusive<u8>) -> Option<u8> {
    let id = map.region_at(x, y);
    ids.contains(&id).then_some(id)
}

fn art<'a>(creator: &'a Creator, vfs: &Vfs, path: &str) -> Result<Texture<'a>> {
    texture(creator, &Image::decode_png(&vfs.read_path(path)?)?)
}

#[derive(PartialEq, Eq)]
struct MenuSprite {
    source: (u32, u32, u32, u32),
    x: u32,
    y: u32,
}

struct MenuFrame<'a> {
    background: Image,
    atlas: Image,
    pixels: Image,
    texture: Texture<'a>,
    sprites: Vec<MenuSprite>,
    displayed: Vec<MenuSprite>,
}

impl<'a> MenuFrame<'a> {
    fn new(creator: &'a Creator, vfs: &Vfs, base: &str, chip: &str) -> Result<Self> {
        let base = Image::decode_png(&vfs.read_path(base)?)?;
        let atlas = Image::decode_png(&vfs.read_path(chip)?)?;
        let mut background = Image::black(640, 480);
        background.blit_scaled(&base, (0, 0, base.width, base.height), (0, 0, 640, 480));
        let pixels = background.clone();
        let texture = texture(creator, &pixels)?;
        Ok(Self {
            background,
            atlas,
            pixels,
            texture,
            sprites: Vec::new(),
            displayed: Vec::new(),
        })
    }

    fn copy(&mut self, source: (u32, u32, u32, u32), x: u32, y: u32) {
        self.sprites.push(MenuSprite { source, x, y });
    }

    fn present(&mut self, canvas: &mut Screen) -> Result<()> {
        if self.sprites != self.displayed {
            // Filter the composed screen. Sampling directly from a scaled
            // atlas cut can mix adjacent frames and transparent white pixels.
            self.pixels.rgba.copy_from_slice(&self.background.rgba);
            for &MenuSprite { source, x, y } in &self.sprites {
                let (_, _, width, height) = source;
                self.pixels.blit_scaled(
                    &self.atlas,
                    source,
                    (i64::from(x), i64::from(y), width, height),
                );
            }
            self.texture.update(None, &self.pixels.rgba, 640 * 4)?;
            std::mem::swap(&mut self.sprites, &mut self.displayed);
        }
        self.sprites.clear();
        Layout::new(canvas)?.background(canvas, &self.texture)
    }
}

fn map(vfs: &Vfs, path: &str) -> Result<Cmap> {
    Ok(Cmap::parse(&vfs.read_path(path)?)?)
}

#[derive(Clone, Copy)]
struct Layout(f32, f32, f32);

impl Layout {
    fn new(canvas: &Screen) -> Result<Self> {
        let (x, y, scale) = viewport(canvas)?;
        Ok(Self(x, y, scale))
    }

    fn rect(self, x: u32, y: u32, w: u32, h: u32) -> FRect {
        FRect::new(
            self.0 + x as f32 * self.2,
            self.1 + y as f32 * self.2,
            w as f32 * self.2,
            h as f32 * self.2,
        )
    }

    fn copy(
        self,
        canvas: &mut Screen,
        image: &Texture<'_>,
        source: (u32, u32, u32, u32),
        x: u32,
        y: u32,
    ) -> Result<()> {
        let (sx, sy, w, h) = source;
        canvas.copy(
            image,
            Rect::new(sx as i32, sy as i32, w, h),
            self.rect(x, y, w, h),
        )?;
        Ok(())
    }

    fn copy_alpha(
        self,
        canvas: &mut Screen,
        image: &mut Texture<'_>,
        source: (u32, u32, u32, u32),
        x: u32,
        y: u32,
        alpha: u8,
    ) -> Result<()> {
        image.set_alpha_mod(alpha);
        self.copy(canvas, image, source, x, y)?;
        image.set_alpha_mod(255);
        Ok(())
    }

    fn focus(self, canvas: &mut Screen, bounds: days_ui::Rect, offset: u32) -> Result<()> {
        canvas.set_draw_color(Color::RGB(100, 224, 255));
        canvas.draw_rect(self.rect(bounds.x, bounds.y + offset, bounds.width, bounds.height))?;
        Ok(())
    }

    fn background(self, canvas: &mut Screen, background: &Texture<'_>) -> Result<()> {
        canvas.set_draw_color(Color::BLACK);
        canvas.clear();
        canvas.copy(background, None, self.rect(0, 0, 640, 480))?;
        Ok(())
    }
}

fn bounds(cmap: &Cmap, id: u8) -> Result<days_ui::Rect> {
    cmap.bounds(id)
        .with_context(|| format!("missing SD2005 control {id}"))
}

fn tick() {
    std::thread::sleep(Duration::from_millis(16));
}

/// PC capture: menu changes blend directly over about 500 ms. Returning
/// to the title darkens the old screen for 400 ms and brings the title up in 1 s.
pub(super) struct Transition<'a> {
    creator: &'a Creator,
    previous: Option<Texture<'a>>,
    fade: Option<(Instant, u128)>,
}

impl<'a> Transition<'a> {
    pub fn new(creator: &'a Creator) -> Self {
        Self {
            creator,
            previous: None,
            fade: None,
        }
    }

    pub fn capture(
        &mut self,
        canvas: &mut Screen,
        draw: impl FnOnce(&mut Screen) -> Result<()>,
    ) -> Result<()> {
        self.previous = None;
        self.fade = None;
        let mut frame = match self
            .creator
            .create_texture_target(PixelFormat::RGBA32, 640, 480)
        {
            Ok(frame) => frame,
            Err(err) => {
                log::warn!("SD2005 menu transition texture: {err}");
                return Ok(());
            }
        };
        frame.set_blend_mode(BlendMode::Blend);
        let mut result = Ok(());
        canvas.with_texture_canvas(&mut frame, |canvas| result = draw(canvas))?;
        result?;
        self.previous = Some(frame);
        Ok(())
    }

    pub fn from_black(&mut self) -> Result<()> {
        self.previous = Some(texture(
            self.creator,
            &Image::from_rgba(1, 1, vec![0, 0, 0, 255]),
        )?);
        self.fade = None;
        Ok(())
    }

    pub fn present(&mut self, canvas: &mut Screen, duration_ms: u128) -> Result<()> {
        if let Some(frame) = &mut self.previous {
            let (started, duration) = *self
                .fade
                .get_or_insert_with(|| (Instant::now(), duration_ms));
            let left = duration.saturating_sub(started.elapsed().as_millis());
            if left == 0 {
                self.previous = None;
                self.fade = None;
            } else {
                frame.set_alpha_mod((left * 255 / duration) as u8);
                let layout = Layout::new(canvas)?;
                canvas.copy(frame, None, layout.rect(0, 0, 640, 480))?;
            }
        }
        canvas.present();
        Ok(())
    }

    fn to_black(&mut self, canvas: &mut Screen) -> Result<()> {
        while self.previous.is_some() {
            canvas.set_draw_color(Color::BLACK);
            canvas.clear();
            self.present(canvas, 400)?;
            tick();
        }
        self.from_black()
    }
}

fn hover_frame(started: Instant) -> u32 {
    // The three transient cuts play on focus entry and settle on the last cut.
    (started.elapsed().as_millis() / 100).min(2) as u32
}

pub(super) enum Action {
    Select(u8),
    Back,
    Quit,
}

fn vertical(id: u8, count: u8, forward: bool) -> u8 {
    if forward {
        id % count + 1
    } else {
        (id + count - 2) % count + 1
    }
}

pub(super) fn title<'a>(
    canvas: &mut Screen,
    creator: &'a Creator,
    events: &mut EventPump,
    vfs: &Vfs,
    id: &mut u8,
    transition: &mut Transition<'a>,
    returning_from_slots: bool,
) -> Result<Action> {
    let mut menu = MenuFrame::new(
        creator,
        vfs,
        "etc/title/title.png",
        "etc/title/titlechip.png",
    )?;
    let mut focus_started = Instant::now();
    // SD.exe title sprite tables at 0x42fdc8–0x42fdf7.
    let buttons = [(0, 137, 66), (138, 137, 99), (276, 157, 133), (434, 137, 167)];
    let draw = |menu: &mut MenuFrame<'_>, id: u8, elapsed: u128| {
        let focus_frame = 2 + (elapsed / 100).min(3) as u32;
        for (index, (source_x, width, y)) in buttons.into_iter().enumerate() {
            let frame = if index + 1 == usize::from(id) {
                focus_frame
            } else {
                1
            };
            menu.copy((source_x, frame * 26, width, 26), 60, y);
        }
    };
    let result = loop {
        draw(&mut menu, *id, focus_started.elapsed().as_millis());
        menu.present(canvas)?;
        transition.present(canvas, if returning_from_slots { 500 } else { 1000 })?;
        match clickable_input(canvas, events, id, |x, y| {
            buttons.iter().position(|&(_, w, top)| {
                (60..60 + w).contains(&x) && (top..top + 26).contains(&y)
            }).map(|index| index as u8 + 1)
        })? {
            Some(dir @ (Input::Up | Input::Down)) => {
                *id = vertical(*id, 4, matches!(dir, Input::Down));
                focus_started = Instant::now();
            }
            Some(Input::Confirm) => break Action::Select(*id),
            Some(Input::Cancel) => break Action::Back,
            Some(Input::Quit) => break Action::Quit,
            _ => {}
        }
        tick();
    };
    if !matches!(result, Action::Quit) {
        transition.previous = Some(menu.texture);
        transition.fade = None;
        if matches!(result, Action::Select(1)) {
            transition.to_black(canvas)?;
        }
    }
    Ok(result)
}

pub(super) fn title_confirmation(
    canvas: &mut Screen,
    creator: &Creator,
    events: &mut EventPump,
    vfs: &Vfs,
    transition: &mut Transition<'_>,
) -> Result<Action> {
    let base = art(creator, vfs, "etc/title/title.png")?;
    transition.previous = None;
    transition.fade = None;
    confirm(
        canvas,
        creator,
        events,
        vfs,
        Dialog::Exit,
        transition,
        |canvas| Layout::new(canvas)?.background(canvas, &base),
    )
}

#[derive(Clone, Copy)]
enum Dialog {
    Exit,
    Title,
    Slot(Slots),
}

fn confirm(
    canvas: &mut Screen,
    creator: &Creator,
    events: &mut EventPump,
    vfs: &Vfs,
    kind: Dialog,
    transition: &mut Transition<'_>,
    mut behind: impl FnMut(&mut Screen) -> Result<()>,
) -> Result<Action> {
    let (path, x, y) = match kind {
        Dialog::Exit => ("etc/quit.png", 0, 0),
        Dialog::Title => ("etc/option/optionchip.png", 0, 512),
        Dialog::Slot(mode) => (mode.chip(), 512, 272),
    };
    let image = art(creator, vfs, path)?;
    let mut selected = 2;
    let mut focused = Instant::now();
    let mut draw = |canvas: &mut Screen, selected, elapsed: u128| -> Result<()> {
        behind(canvas)?;
        let layout = Layout::new(canvas)?;
        layout.copy(canvas, &image, (x, y, 512, 256), 64, 112)?;
        let (dest_x, width, chip_offset) = if selected == 1 {
            (118, 106, 0)
        } else {
            (302, 88, 106)
        };
        let frame = (elapsed / 100).min(2) as u32;
        let (src_x, src_y, x, y) = match kind {
            Dialog::Exit => (
                106 * frame,
                if selected == 1 { 256 } else { 304 },
                64 + dest_x,
                203,
            ),
            Dialog::Title => (
                512 + chip_offset,
                512 + 48 * ((elapsed % 1500) / 100).min(3) as u32,
                if selected == 1 { 176 } else { 362 },
                201,
            ),
            Dialog::Slot(_) => (318 + chip_offset, 336 + 48 * frame, 64 + dest_x, 203),
        };
        layout.copy(canvas, &image, (src_x, src_y, width, 47), x, y)?;
        Ok(())
    };
    let result = loop {
        draw(canvas, selected, focused.elapsed().as_millis())?;
        canvas.present();
        match clickable_input(canvas, events, &mut selected, |x, y| {
            let (yes, no, top) = if matches!(kind, Dialog::Title) {
                (176, 362, 201)
            } else {
                (182, 366, 203)
            };
            if !(top..top + 47).contains(&y) {
                None
            } else if (yes..yes + 106).contains(&x) {
                Some(1)
            } else if (no..no + 88).contains(&x) {
                Some(2)
            } else {
                None
            }
        })? {
            Some(Input::Left | Input::Right | Input::Up | Input::Down) => {
                selected = 3 - selected;
                focused = Instant::now();
            }
            Some(Input::Confirm) => break Action::Select(selected),
            Some(Input::Cancel) => break Action::Back,
            Some(Input::Quit) => break Action::Quit,
            _ => {}
        }
        tick();
    };
    if matches!(result, Action::Select(1)) && matches!(kind, Dialog::Exit | Dialog::Title) {
        transition.capture(canvas, |canvas| {
            draw(canvas, selected, focused.elapsed().as_millis())
        })?;
        transition.to_black(canvas)?;
    }
    Ok(result)
}

#[derive(Clone, Copy)]
pub(super) struct Options {
    pub volume: u8,
    pub male_breath: bool,
    pub subtitles: bool,
    pub speed_mute: bool,
    pub full_screen: bool,
    pub select_speed_reset: bool,
}

impl Options {
    pub fn read(root: &std::path::Path) -> Self {
        let xml = std::fs::read_to_string(root.join("Config.xml")).unwrap_or_default();
        let doc = roxmltree::Document::parse(&xml).ok();
        let section = doc.as_ref().and_then(|doc| {
            doc.root_element()
                .children()
                .find(|node| node.has_tag_name("SD"))
        });
        let number = |name| {
            section
                .and_then(|node| node.children().find(|child| child.has_tag_name(name)))
                .map(|node| node.text().unwrap_or_default().parse::<i32>().unwrap_or(0))
        };
        Self {
            volume: number("MasterVolume")
                .map(|value| (value.clamp(0, 9) + 1) as u8)
                .unwrap_or(10),
            male_breath: number("VoiceMale").unwrap_or(-1) != 0,
            subtitles: number("DrawText").unwrap_or(-1) != 0,
            speed_mute: number("SpeedMute").unwrap_or(0) != 0,
            full_screen: number("WindowMode").unwrap_or(1) != 0,
            select_speed_reset: number("SelectSpeedReset").unwrap_or(-1) != 0,
        }
    }

    pub fn write(&self, root: &std::path::Path) -> Result<()> {
        let path = root.join("Config.xml");
        let mut xml = std::fs::read_to_string(&path)?;
        for (name, value) in [
            ("MasterVolume", self.volume.saturating_sub(1).to_string()),
            ("VoiceMale", i32::from(self.male_breath).to_string()),
            ("DrawText", i32::from(self.subtitles).to_string()),
            ("SpeedMute", i32::from(self.speed_mute).to_string()),
            (
                "WindowMode",
                if self.full_screen { "1" } else { "0" }.to_owned(),
            ),
        ] {
            replace_config_value(&mut xml, name, &value)?;
        }
        let temporary = path.with_extension("xml.tmp");
        std::fs::write(&temporary, xml)?;
        std::fs::rename(temporary, path)?;
        Ok(())
    }
}

fn replace_config_value(xml: &mut String, name: &str, value: &str) -> Result<()> {
    let opening = format!("<{name}>");
    let closing = format!("</{name}>");
    let empty = format!("<{name}/>");
    if let Some(start) = xml.find(&opening) {
        let content = start + opening.len();
        let end = xml[content..]
            .find(&closing)
            .context("malformed School Days 2005 Config.xml")?
            + content;
        xml.replace_range(content..end, value);
    } else if let Some(start) = xml.find(&empty) {
        xml.replace_range(
            start..start + empty.len(),
            &format!("{opening}{value}{closing}"),
        );
    } else {
        anyhow::bail!("missing {name} setting in School Days 2005 Config.xml");
    }
    Ok(())
}

pub(super) fn option<'a>(
    canvas: &mut Screen,
    creator: &'a Creator,
    events: &mut EventPump,
    vfs: &Vfs,
    options: &mut Options,
    focus: &mut (usize, usize),
    transition: &mut Transition<'a>,
) -> Result<Action> {
    let mut menu = MenuFrame::new(
        creator,
        vfs,
        "etc/option/option.png",
        "etc/option/optionchip.png",
    )?;
    let cmap = map(vfs, "etc/option/option.cmap")?;
    let rows: &[&[u8]] = &[
        &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
        &[11, 12],
        &[15, 16],
        &[17, 18],
        &[19, 20],
        &[21],
        &[22],
        &[23],
    ];
    // SD.exe OPTION sprite tables at 0x42fab8 and 0x42fb18.
    // VoiceFemale (atlas row 2) is hidden in the PC menu as well.
    let labels = [
        (0, 99, 121, 76, 107),
        (20, 111, 284, 195, 177),
        (60, 145, 189, 145, 234),
        (80, 145, 189, 67, 268),
        (100, 145, 189, 67, 302),
    ];
    let volume_x = [251, 274, 297, 321, 344, 368, 391, 414, 438, 461];
    let mut label_x: [u32; 5] = std::array::from_fn(|index| {
        let (_, _, closed, open, _) = labels[index];
        if index == focus.0 {
            open
        } else {
            closed
        }
    });
    let slide_started = Instant::now();
    let mut slide_last_tick = slide_started;
    let mut volume_started = slide_started;
    let (row, column) = (&mut focus.0, &mut focus.1);
    let mut focused = slide_started;
    let draw = |menu: &mut MenuFrame<'_>,
                options: &Options,
                id: u8,
                label_x: &[u32; 5],
                elapsed: u128,
                volume_elapsed: u128| {
        for ((source_y, width, _, _, y), x) in labels.into_iter().zip(label_x) {
            menu.copy((0, source_y, width, 19), *x, y);
        }

        if id <= 10 {
            let phase = elapsed % 1000;
            let frame = match phase {
                0..=99 => 0,
                100..=199 | 900..=999 => 1,
                _ => 2,
            };
            let step = u32::from(id - 1);
            let source = (18 * (step % 5), 256 + 20 * (3 * (step / 5) + frame), 18, 19);
            menu.copy(source, volume_x[step as usize], 107);
        }
        let arrow_frame = match volume_elapsed % 1500 {
            0..=499 => 0,
            500..=599 => 1,
            600..=1399 => 2,
            _ => 3,
        };
        menu.copy(
            (90, 256 + 38 * arrow_frame, 18, 37),
            volume_x[usize::from(options.volume - 1)],
            70,
        );

        // Each cut includes the button, connecting lines and the moving blue lights.
        let button_frame = 1 + (elapsed / 100).min(2) as u32;
        for (on_id, enabled, source_x, width, on_x, off_x, y) in [
            (11, options.male_breath, 164, 112, 406, 501, 170),
            (15, options.subtitles, 388, 142, 346, 470, 227),
            (17, options.speed_mute, 530, 142, 346, 470, 261),
            (19, options.full_screen, 672, 142, 346, 470, 295),
        ] {
            for (button_id, x, state_offset, active) in
                [(on_id, on_x, 0, enabled), (on_id + 1, off_x, 256, !enabled)]
            {
                let frame = if id == button_id { button_frame } else { 0 };
                let source_y = state_offset + u32::from(active) * 128 + 32 * frame;
                menu.copy((source_x, source_y, width, 32), x, y);
            }
        }
        match id {
            21 => menu.copy((814, 32 * button_frame, 258, 30), 49, 353),
            22 => menu.copy((814, 256 + 32 * button_frame, 260, 30), 334, 371),
            23 => {
                let frame = ((elapsed % 1000) / 100).min(3) as u32;
                menu.copy((0, 408 + frame * 26, 164, 26), 473, 417);
            }
            _ => {}
        }
    };
    let result = loop {
        let id = rows[*row][*column];
        // Retain the intermediate positions when switching rows mid-slide.
        let now = Instant::now();
        let pixels = (now.duration_since(slide_last_tick).as_millis() / 2) as u32;
        slide_last_tick = now;
        for (index, (x, (_, _, closed, open, _))) in label_x.iter_mut().zip(labels).enumerate() {
            if index == *row {
                *x = (*x).saturating_sub(pixels).max(open);
            } else {
                *x = (*x + pixels).min(closed);
            }
        }
        draw(
            &mut menu,
            options,
            id,
            &label_x,
            focused.elapsed().as_millis(),
            volume_started.elapsed().as_millis(),
        );
        menu.present(canvas)?;
        transition.present(canvas, 500)?;
        let before = (*row, *column);
        let old_volume = options.volume;
        let mut event = input(events);
        if let Some(Input::Pointer(pointer_x, pointer_y, touch)) = event {
            let id = pointer_position(canvas, pointer_x, pointer_y, touch)?
                .map_or(0, |(x, y)| cmap.region_at(x, y));
            if let Some((next_row, next_column)) =
                rows.iter().enumerate().find_map(|(r, values)| {
                    values.iter().position(|value| *value == id).map(|c| (r, c))
                })
            {
                *row = next_row;
                *column = next_column;
                event = Some(Input::Confirm);
            } else {
                event = None;
            }
        }
        let id = rows[*row][*column];
        match event {
            Some(direction @ (Input::Up | Input::Down)) => {
                let forward = matches!(direction, Input::Down);
                *row = if forward {
                    (*row + 1) % rows.len()
                } else {
                    (*row + rows.len() - 1) % rows.len()
                };
                *column = match *row {
                    0 => usize::from(options.volume.saturating_sub(1)),
                    1 => usize::from(!options.male_breath),
                    2 => usize::from(!options.subtitles),
                    3 => usize::from(!options.speed_mute),
                    4 => usize::from(!options.full_screen),
                    _ => 0,
                };
            }
            Some(Input::Left) => {
                *column = column.saturating_sub(1);
                if *row == 0 {
                    options.volume = rows[*row][*column];
                }
            }
            Some(Input::Right) => {
                *column = (*column + 1).min(rows[*row].len() - 1);
                if *row == 0 {
                    options.volume = rows[*row][*column];
                }
            }
            Some(Input::Confirm) => match id {
                1..=10 => options.volume = id,
                11..=12 => options.male_breath = id == 11,
                15..=16 => options.subtitles = id == 15,
                17..=18 => options.speed_mute = id == 17,
                19..=20 => options.full_screen = id == 19,
                21 => break Action::Select(id),
                22 => match confirm(
                    canvas,
                    creator,
                    events,
                    vfs,
                    Dialog::Title,
                    transition,
                    |canvas| {
                        draw(
                            &mut menu,
                            options,
                            id,
                            &label_x,
                            focused.elapsed().as_millis(),
                            volume_started.elapsed().as_millis(),
                        );
                        menu.present(canvas)
                    },
                )? {
                    Action::Select(1) => break Action::Select(22),
                    Action::Quit => return Ok(Action::Quit),
                    _ => {}
                },
                _ => break Action::Back,
            },
            Some(Input::Cancel | Input::Menu) => break Action::Back,
            Some(Input::Quit) => break Action::Quit,
            _ => {}
        }
        if options.volume != old_volume {
            volume_started = Instant::now();
        }
        if (*row, *column) != before {
            focused = Instant::now();
        }
        tick();
    };
    if !matches!(result, Action::Quit | Action::Select(22)) {
        transition.previous = Some(menu.texture);
        transition.fade = None;
    }
    options.write(vfs.root())?;
    Ok(result)
}

pub(super) fn backlog(
    canvas: &mut Screen,
    creator: &Creator,
    events: &mut EventPump,
    vfs: &Vfs,
    font: &days_font::Font,
    lines: &std::collections::VecDeque<String>,
    transition: &mut Transition<'_>,
) -> Result<Action> {
    let base = art(creator, vfs, "etc/log/backlog.png")?;
    let chip = art(creator, vfs, "etc/log/logchip.png")?;
    let cmap = map(vfs, "etc/log/logmap.cmap")?;
    let last = lines.len().saturating_sub(12);
    let mut first = last;
    let mut focus = 5;
    let mut focused = Instant::now();
    loop {
        let labels = lines
            .iter()
            .skip(first)
            .take(12)
            .map(|line| label(creator, font, line))
            .collect::<Result<Vec<_>>>()?;
        let draw = |canvas: &mut Screen, focus: u8, frame: u32| -> Result<()> {
            let layout = Layout::new(canvas)?;
            layout.background(canvas, &base)?;
            for (row, label) in labels.iter().enumerate() {
                if let Some(label) = label {
                    centered(layout, canvas, label, 20, 70 + row as u32 * 28, 530, 23)?;
                }
            }
            if focus == 5 {
                layout.copy(canvas, &chip, (40, frame * 26, 164, 25), 470, 415)?;
            } else {
                layout.focus(canvas, bounds(&cmap, focus)?, 0)?;
            }
            Ok(())
        };
        loop {
            draw(canvas, focus, hover_frame(focused))?;
            transition.present(canvas, 500)?;
            let page = match clickable_input(canvas, events, &mut focus, |x, y| {
                region(&cmap, x, y, 1..=5)
            })? {
                Some(Input::Up) => {
                    focus = vertical(focus, 5, false);
                    focused = Instant::now();
                    0
                }
                Some(Input::Down) => {
                    focus = vertical(focus, 5, true);
                    focused = Instant::now();
                    0
                }
                Some(Input::PageLeft) => -12,
                Some(Input::PageRight) => 12,
                Some(Input::Confirm) => match focus {
                    1 => -12,
                    2 => -1,
                    3 => 1,
                    4 => 12,
                    _ => {
                        transition
                            .capture(canvas, |canvas| draw(canvas, focus, hover_frame(focused)))?;
                        return Ok(Action::Back);
                    }
                },
                Some(Input::Cancel | Input::Menu) => {
                    transition
                        .capture(canvas, |canvas| draw(canvas, focus, hover_frame(focused)))?;
                    return Ok(Action::Back);
                }
                Some(Input::Quit) => {
                    return Ok(Action::Quit);
                }
                _ => 0,
            };
            if page != 0 {
                first = first.saturating_add_signed(page).min(last);
                break;
            }
            tick();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Slots {
    Save,
    Load,
    Replay,
}

impl Slots {
    fn picture(self) -> &'static str {
        match self {
            Self::Save => "etc/saveload/save.png",
            Self::Load => "etc/saveload/load.png",
            Self::Replay => "etc/saveload/replay.png",
        }
    }

    fn chip(self) -> &'static str {
        match self {
            Self::Save => "etc/saveload/savechip.png",
            Self::Load => "etc/saveload/loadchip.png",
            Self::Replay => "etc/saveload/repchip.png",
        }
    }
}

#[derive(Default, Clone)]
pub(super) struct SlotLabel {
    pub date: String,
    pub comment: String,
}

pub(super) enum SlotAction {
    Select(usize),
    Back,
    Quit,
}

fn label<'a>(
    creator: &'a Creator,
    font: &days_font::Font,
    value: &str,
) -> Result<Option<Texture<'a>>> {
    if value.is_empty() {
        return Ok(None);
    }
    let line = text::render_line(font, value, [255; 3], false);
    Ok(Some(texture(
        creator,
        &Image::from_rgba(line.width as u32, line.height as u32, line.rgba),
    )?))
}

fn centered(
    layout: Layout,
    canvas: &mut Screen,
    label: &Texture<'_>,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> Result<()> {
    let q = label.query();
    let ratio = (width as f32 / q.width.max(1) as f32).min(height as f32 / q.height.max(1) as f32);
    let w = (q.width as f32 * ratio) as u32;
    let h = (q.height as f32 * ratio) as u32;
    canvas.copy(
        label,
        None,
        layout.rect(x + (width - w) / 2, y + (height - h) / 2, w, h),
    )?;
    Ok(())
}

pub(super) fn slots(
    canvas: &mut Screen,
    creator: &Creator,
    events: &mut EventPump,
    vfs: &Vfs,
    font: &days_font::Font,
    mode: Slots,
    page: &mut usize,
    transition: &mut Transition<'_>,
    mut save: impl FnMut(usize) -> Result<()>,
    mut get_labels: impl FnMut(usize) -> [Option<SlotLabel>; 10],
) -> Result<SlotAction> {
    let base = art(creator, vfs, mode.picture())?;
    let chip = art(creator, vfs, mode.chip())?;
    let cmap = map(vfs, "etc/saveload/saveload.cmap")?;
    let mut selected = 11;
    let mut focused = Instant::now();
    'pages: loop {
        let labels = get_labels(*page);
        let textures = labels
            .iter()
            .map(|entry| {
                let Some(entry) = entry else {
                    return Ok((None, None));
                };
                Ok::<_, anyhow::Error>((
                    label(creator, font, &entry.date)?,
                    label(creator, font, &entry.comment)?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        let draw = |canvas: &mut Screen, selected: u8, frame: u32| -> Result<()> {
            let layout = Layout::new(canvas)?;
            layout.background(canvas, &base)?;
            let current = bounds(&cmap, *page as u8 + 1)?;
            layout.copy(
                canvas,
                &chip,
                (512 + 50 * (*page as u32), 130, 46, 26),
                current.x.saturating_sub(7),
                current.y.saturating_sub(4),
            )?;
            layout.copy(
                canvas,
                &chip,
                (
                    ((*page % 5) as u32) * 60,
                    320 + ((*page / 5) as u32) * 24,
                    59,
                    24,
                ),
                563,
                6,
            )?;
            for (row, (date, comment)) in textures.iter().enumerate() {
                let b = bounds(&cmap, 11 + row as u8)?;
                if selected == 11 + row as u8 {
                    layout.copy(
                        canvas,
                        &chip,
                        (0, 32 * row as u32, 448, 31),
                        b.x.saturating_sub(13),
                        b.y,
                    )?;
                }
                if let Some(date) = date {
                    centered(layout, canvas, date, b.x + 9, b.y + 7, 149, 13)?;
                }
                if let Some(comment) = comment {
                    centered(layout, canvas, comment, b.x + 182, b.y + 7, 244, 15)?;
                }
            }
            if selected <= 10 {
                let tab = bounds(&cmap, selected)?;
                let source_y = 156 + 26 * frame.min(3);
                layout.copy(
                    canvas,
                    &chip,
                    (512 + 50 * u32::from(selected - 1), source_y, 44, 24),
                    tab.x.saturating_sub(7),
                    tab.y - 4,
                )?;
            } else if selected == 21 {
                layout.copy(
                    canvas,
                    &chip,
                    (0, 394 + 26 * frame.min(3), 160, 23),
                    470,
                    415,
                )?;
            }
            Ok(())
        };
        loop {
            draw(canvas, selected, hover_frame(focused))?;
            transition.present(canvas, 500)?;
            let before = selected;
            match clickable_input(canvas, events, &mut selected, |x, y| {
                region(&cmap, x, y, 1..=21)
            })? {
                Some(Input::Up) => {
                    selected = match selected {
                        1..=10 => 21,
                        11 => *page as u8 + 1,
                        _ => selected - 1,
                    }
                }
                Some(Input::Down) => {
                    selected = match selected {
                        1..=10 => 11,
                        21 => *page as u8 + 1,
                        _ => selected + 1,
                    }
                }
                Some(Input::Left) if selected <= 10 => selected = vertical(selected, 10, false),
                Some(Input::Right) if selected <= 10 => selected = vertical(selected, 10, true),
                Some(Input::PageLeft) => {
                    *page = (*page + 9) % 10;
                    continue 'pages;
                }
                Some(Input::PageRight) => {
                    *page = (*page + 1) % 10;
                    continue 'pages;
                }
                Some(Input::Confirm) if selected <= 10 => {
                    *page = usize::from(selected - 1);
                    selected = 11;
                    continue 'pages;
                }
                Some(Input::Confirm) if selected == 21 => {
                    transition.capture(canvas, |canvas| {
                        draw(canvas, selected, hover_frame(focused))
                    })?;
                    return Ok(SlotAction::Back);
                }
                Some(Input::Confirm) => {
                    let row = usize::from(selected - 11);
                    if mode != Slots::Save && labels[row].is_none() {
                        continue;
                    }
                    if labels[row].is_some() {
                        match confirm(
                            canvas,
                            creator,
                            events,
                            vfs,
                            Dialog::Slot(mode),
                            transition,
                            |canvas| draw(canvas, selected, hover_frame(focused)),
                        )? {
                            Action::Select(1) => {}
                            Action::Quit => {
                                return Ok(SlotAction::Quit);
                            }
                            _ => continue,
                        }
                    }
                    let index = *page * 10 + row;
                    if mode == Slots::Save {
                        save(index)?;
                        continue 'pages;
                    }
                    transition.capture(canvas, |canvas| {
                        draw(canvas, selected, hover_frame(focused))
                    })?;
                    return Ok(SlotAction::Select(index));
                }
                Some(Input::Cancel) => {
                    transition.capture(canvas, |canvas| {
                        draw(canvas, selected, hover_frame(focused))
                    })?;
                    return Ok(SlotAction::Back);
                }
                Some(Input::Quit) => return Ok(SlotAction::Quit),
                _ => {}
            }
            if selected != before {
                focused = Instant::now();
            }
            tick();
        }
    }
}

pub(super) struct Bar<'a> {
    chip: Texture<'a>,
    replay_chip: Texture<'a>,
    map: Cmap,
    replay_map: Cmap,
    focus: Option<u8>,
    focus_started: Instant,
}

impl<'a> Bar<'a> {
    pub fn button_at(&self, x: u32, y: u32, replay: bool) -> Option<u8> {
        let map = if replay { &self.replay_map } else { &self.map };
        region(map, x, y, 1..=9).filter(|&id| !replay || id != 8)
    }

    pub fn load(creator: &'a Creator, vfs: &Vfs) -> Result<Self> {
        Ok(Self {
            chip: art(creator, vfs, "etc/menu/systemmenu.png")?,
            replay_chip: art(creator, vfs, "etc/menu/systemmenu2.png")?,
            map: map(vfs, "etc/menu/systemmenu.cmap")?,
            replay_map: map(vfs, "etc/menu/systemmenu2.cmap")?,
            focus: None,
            focus_started: Instant::now(),
        })
    }

    pub fn draw(
        &mut self,
        canvas: &mut Screen,
        focus: Option<u8>,
        speed: u8,
        auto: bool,
        replay: bool,
        alpha: u8,
    ) -> Result<()> {
        if self.focus != focus {
            self.focus = focus;
            self.focus_started = Instant::now();
        }
        let layout = Layout::new(canvas)?;
        if alpha == 0 {
            return Ok(());
        }
        let chip = if replay {
            &mut self.replay_chip
        } else {
            &mut self.chip
        };
        let map = if replay { &self.replay_map } else { &self.map };
        let speed_label_x = if replay { 212 } else { 122 };
        layout.copy_alpha(
            canvas,
            chip,
            (speed_label_x, 124, 53, 27),
            speed_label_x,
            33,
            alpha,
        )?;
        let icons: [(u32, u32); 9] = [
            (309, 32),
            (342, 28),
            (372, 28),
            (402, 28),
            (433, 32),
            (3, 65),
            (68, 78),
            (149, 94),
            (248, 59),
        ];
        for (index, (x, width)) in icons.into_iter().enumerate() {
            let id = index as u8 + 1;
            if replay && id == 8 {
                continue;
            }
            let b = bounds(map, id)?;
            let active = (id == speed.saturating_add(1).min(5)) || (id == 6 && auto);
            let y = if focus == Some(id) {
                384 + hover_frame(self.focus_started) * 32
            } else if active {
                352
            } else {
                320
            };
            layout.copy_alpha(
                canvas,
                chip,
                (x, y, width.saturating_sub(4), 26),
                b.x + b.width / 2 - width / 2,
                33,
                alpha,
            )?;
        }
        if replay {
            layout.copy_alpha(canvas, chip, (514, 1, 76, 19), 10, 12, alpha)?;
        }
        Ok(())
    }
}
