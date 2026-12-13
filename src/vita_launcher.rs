//! Vita-only game selector. Launcher textures are short-lived: this module
//! returns before the selected game mounts its VFS, and creates them again
//! when the game exits.

use anyhow::{Context, Result};
use sdl3::event::Event;
use sdl3::gamepad::Button;
use sdl3::keyboard::Keycode;
use sdl3::pixels::PixelFormat;
use sdl3::rect::Rect;
use sdl3::render::{Canvas, FPoint, Texture, TextureCreator, Vertex};
use sdl3::video::{Window, WindowContext};
use std::fs;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
#[path = "vita_launcher_text.rs"]
mod text;
#[path = "vita_launcher_tools.rs"]
mod tools;

use crate::vita_paths::{APP_NAME, DATA_ROOT as ROOT};
const SCREEN: (u32, u32) = (960, 544);

struct GameEntry {
    dir: &'static str,
    name: &'static str,
    cover: &'static str,
}

const GAMES: [GameEntry; 3] = [
    GameEntry {
        dir: "school days HQ",
        name: "SCHOOL DAYS HQ",
        cover: "launcher/school_days_hq.png",
    },
    GameEntry {
        dir: "shiny days",
        name: "SHINY DAYS",
        cover: "launcher/shiny_days.png",
    },
    GameEntry {
        dir: "cross days",
        name: "CROSS DAYS",
        cover: "launcher/cross_days.png",
    },
];

struct PngTexture<'a> {
    texture: Texture<'a>,
    width: u32,
    height: u32,
}

fn load_png<'a>(creator: &'a TextureCreator<WindowContext>, path: &Path) -> Result<PngTexture<'a>> {
    let file = fs::File::open(path)
        .with_context(|| format!("opening launcher image {}", path.display()))?;
    let decoder = png::Decoder::new(BufReader::new(file));
    let mut reader = decoder.read_info().context("reading launcher PNG")?;
    let mut data = vec![
        0;
        reader
            .output_buffer_size()
            .context("launcher PNG has no output size")?
    ];
    let info = reader
        .next_frame(&mut data)
        .context("decoding launcher PNG")?;
    let bytes = &data[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => bytes.to_vec(),
        png::ColorType::Rgb => bytes
            .chunks_exact(3)
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        png::ColorType::Grayscale => bytes.iter().flat_map(|p| [*p, *p, *p, 255]).collect(),
        png::ColorType::GrayscaleAlpha => bytes
            .chunks_exact(2)
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        png::ColorType::Indexed => anyhow::bail!("indexed launcher PNG is unsupported"),
    };
    let mut texture =
        creator.create_texture_streaming(PixelFormat::RGBA32, info.width, info.height)?;
    texture.set_blend_mode(sdl3::render::BlendMode::Blend);
    texture.set_scale_mode(sdl3::render::ScaleMode::Linear);
    texture.update(None, &rgba, info.width as usize * 4)?;
    Ok(PngTexture {
        texture,
        width: info.width,
        height: info.height,
    })
}

fn load_font<'a>(creator: &'a TextureCreator<WindowContext>, path: &Path) -> Result<PngTexture<'a>> {
    let mut font = load_png(creator, path)?;
    font.texture.set_scale_mode(sdl3::render::ScaleMode::Linear);
    Ok(font)
}

fn draw_fit(
    canvas: &mut Canvas<Window>,
    texture: &Texture<'_>,
    size: (u32, u32),
    area: Rect,
) -> Result<()> {
    let scale = (area.width() as f32 / size.0 as f32).min(area.height() as f32 / size.1 as f32);
    let w = (size.0 as f32 * scale).round() as u32;
    let h = (size.1 as f32 * scale).round() as u32;
    let dst = Rect::new(
        area.x() + ((area.width() - w) / 2) as i32,
        area.y() + ((area.height() - h) / 2) as i32,
        w,
        h,
    );
    canvas.copy(texture, None, dst)?;
    Ok(())
}

fn trace(stage: &str) {
    log::info!("launcher transition: {stage}");
}

fn draw_reflection(canvas: &mut Canvas<Window>, texture: &Texture<'_>, cover: Rect) -> Result<()> {
    // Sample the lower part of the cover in reverse at the SAME pixel scale.
    // A vertex-alpha gradient fades the mirror; no intermediate texture or CPU readback.
    let height = 64.0;
    let x = cover.x() as f32;
    let y = (cover.y() + cover.height() as i32) as f32;
    let right = x + cover.width() as f32;
    let upper_v = 1.0 - height / cover.height() as f32;
    let vertex = |x, y, u, v, alpha| Vertex {
        position: FPoint::new(x, y),
        tex_coord: FPoint::new(u, v),
        color: sdl3::pixels::FColor {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: alpha,
        },
    };
    let vertices = [
        vertex(x, y, 0.0, 1.0, 0.55),
        vertex(right, y, 1.0, 1.0, 0.55),
        vertex(right, y + height, 1.0, upper_v, 0.0),
        vertex(x, y + height, 0.0, upper_v, 0.0),
    ];
    canvas.render_geometry(&vertices, Some(texture), &[0u16, 1, 2, 0, 2, 3][..])?;
    Ok(())
}

fn draw_selection_glow(canvas: &mut Canvas<Window>, area: Rect, time: f32) -> Result<()> {
    let pulse = 0.75 + 0.25 * (time * 1.8).sin();
    for spread in (1..=12).rev() {
        let strength = (1.0 - spread as f32 / 13.0).powi(2);
        canvas.set_draw_color(sdl3::pixels::Color::RGBA(
            70,
            175,
            255,
            (95.0 * strength * pulse) as u8,
        ));
        canvas.draw_rect(Rect::new(
            area.x() - spread,
            area.y() - spread,
            area.width() + 2 * spread as u32,
            area.height() + 2 * spread as u32,
        ))?;
    }
    Ok(())
}

fn draw_selection_particles(canvas: &mut Canvas<Window>, area: Rect, time: f32) -> Result<()> {
    let w = area.width() as f32 + 10.0;
    let h = area.height() as f32 + 10.0;
    let perimeter = 2.0 * (w + h);
    for i in 0..18 {
        let phase = i as f32 * 2.39996;
        let distance =
            (i as f32 / 18.0 * perimeter + time * (12.0 + (i % 3) as f32 * 3.0)) % perimeter;
        let (dx, dy) = if distance < w {
            (distance, 0.0)
        } else if distance < w + h {
            (w, distance - w)
        } else if distance < 2.0 * w + h {
            (2.0 * w + h - distance, h)
        } else {
            (0.0, perimeter - distance)
        };
        let drift = (time * 1.2 + phase).sin() * 2.5;
        let x = area.x() as f32 - 5.0 + dx + drift;
        let y = area.y() as f32 - 5.0 + dy + (time + phase).cos() * 2.5;
        let alpha = 0.35 + 0.55 * (0.5 + 0.5 * (time * 2.0 + phase).sin());
        let radius = 1.5 + (i % 3) as f32 * 0.65;
        let vertex = |x, y, a| Vertex {
            position: FPoint::new(x, y),
            tex_coord: FPoint::new(0.0, 0.0),
            color: sdl3::pixels::FColor {
                r: 0.92,
                g: 0.97,
                b: 1.0,
                a,
            },
        };
        let vertices = [
            vertex(x, y, alpha),
            vertex(x, y - radius, 0.0),
            vertex(x + radius, y, 0.0),
            vertex(x, y + radius, 0.0),
            vertex(x - radius, y, 0.0),
        ];
        canvas.render_geometry(
            &vertices,
            None,
            &[0u16, 1, 2, 0, 2, 3, 0, 3, 4, 0, 4, 1][..],
        )?;
    }
    Ok(())
}

fn asset_root() -> PathBuf {
    PathBuf::from("app0:/")
}

fn installed(dir: &str) -> bool {
    let root = Path::new(ROOT).join(dir);
    (root.join("Packs").is_dir() || root.join("packs").is_dir())
        && crate::install::binaries::find_executable(&root).is_ok()
}

fn button_confirm(event: &Event) -> bool {
    matches!(
        event,
        Event::KeyDown {
            keycode: Some(Keycode::Return | Keycode::KpEnter | Keycode::Space),
            repeat: false,
            ..
        } | Event::GamepadButtonDown {
            button: Button::South,
            ..
        }
    )
}

fn button_back(event: &Event) -> bool {
    matches!(
        event,
        Event::KeyDown {
            keycode: Some(Keycode::Escape | Keycode::Backspace),
            repeat: false,
            ..
        } | Event::GamepadButtonDown {
            button: Button::East,
            ..
        }
    )
}

fn move_left(event: &Event) -> bool {
    matches!(
        event,
        Event::KeyDown {
            keycode: Some(Keycode::Left),
            repeat: false,
            ..
        } | Event::GamepadButtonDown {
            button: Button::DPadLeft,
            ..
        }
    )
}

fn move_right(event: &Event) -> bool {
    matches!(
        event,
        Event::KeyDown {
            keycode: Some(Keycode::Right),
            repeat: false,
            ..
        } | Event::GamepadButtonDown {
            button: Button::DPadRight,
            ..
        }
    )
}

fn draw_text(
    canvas: &mut Canvas<Window>,
    font: &Texture<'_>,
    value: &str,
    mut x: i32,
    y: i32,
    size: u32,
) -> Result<()> {
    for c in value.chars() {
        if let Some(i) = text::GLYPHS.chars().position(|glyph| glyph == c) {
            canvas.copy(
                font,
                Rect::new(
                    (i % text::COLUMNS as usize) as i32 * text::CELL as i32,
                    (i / text::COLUMNS as usize) as i32 * text::CELL as i32,
                    text::CELL,
                    text::CELL,
                ),
                Rect::new(x, y, size, size),
            )?;
            x += ((u32::from(text::ADVANCES[i]) * size + 16) / 32) as i32;
        } else {
            x += size as i32;
        }
    }
    Ok(())
}

fn draw_text_bold(
    canvas: &mut Canvas<Window>,
    font: &Texture<'_>,
    value: &str,
    x: i32,
    y: i32,
    size: u32,
) -> Result<()> {
    draw_text(canvas, font, value, x, y, size)?;
    draw_text(canvas, font, value, x + 1, y, size)
}

fn panel(canvas: &mut Canvas<Window>, area: Rect, alpha: u8) -> Result<()> {
    canvas.set_draw_color(sdl3::pixels::Color::RGBA(12, 28, 46, alpha));
    canvas.fill_rect(area)?;
    Ok(())
}

fn choose(
    canvas: &mut Canvas<Window>,
    creator: &TextureCreator<WindowContext>,
    events: &mut sdl3::EventPump,
    failed: bool,
) -> Result<Option<usize>> {
    let background = load_png(creator, &asset_root().join("launcher/background.png"))?;
    let font = load_font(creator, &asset_root().join("launcher/glyphs.png"))?;
    let covers: Vec<_> = GAMES
        .iter()
        .map(|game| load_png(creator, &asset_root().join(game.cover)))
        .collect::<Result<_>>()?;
    let mut notice = if failed {
        "游戏启动失败，请检查文件与日志"
    } else {
        ""
    };
    let mut selected = 0usize;
    let animation_start = Instant::now();

    // Installation detection reads executable resources, not just filenames.
    // Keep it outside the render loop so an idle launcher does no game-file IO.
    let mut available = GAMES.each_ref().map(|game| installed(game.dir));
    loop {
        for event in events.poll_iter().collect::<Vec<_>>() {
            log::debug!("launcher event: {event:?}");
            if matches!(event, Event::Quit { .. }) || button_back(&event) {
                return Ok(None);
            }
            if matches!(
                event,
                Event::GamepadButtonDown {
                    button: Button::North,
                    ..
                } | Event::KeyDown {
                    keycode: Some(Keycode::T),
                    repeat: false,
                    ..
                }
            ) {
                if tools::run(canvas, &font.texture, events, selected)? {
                    return Ok(None);
                }
                available = GAMES.each_ref().map(|game| installed(game.dir));
            }
            if move_left(&event) {
                selected = selected.checked_sub(1).unwrap_or(GAMES.len() - 1);
            }
            if move_right(&event) {
                selected = (selected + 1) % GAMES.len();
            }
            if button_confirm(&event) {
                // Catch files copied/removed while this screen was open, but
                // only on an explicit launch request rather than every frame.
                available[selected] = installed(GAMES[selected].dir);
                if selected <= 1 || available[selected] {
                    return Ok(Some(selected));
                }
                notice = "请将完整游戏放入对应文件夹";
            }
        }
        canvas.set_draw_color(sdl3::pixels::Color::RGB(32, 36, 44));
        canvas.clear();
        draw_fit(
            canvas,
            &background.texture,
            (background.width, background.height),
            Rect::new(0, 0, SCREEN.0, SCREEN.1),
        )?;
        panel(canvas, Rect::new(0, 0, 960, 60), 115)?;
        draw_text(canvas, &font.texture, APP_NAME, 34, 12, 30)?;
        let animation_time = animation_start.elapsed().as_secs_f32();
        for (index, cover) in covers.iter().enumerate() {
            let x = 70 + index as i32 * 294;
            draw_text(
                canvas,
                &font.texture,
                ["日在校园 HQ", "日在闪耀", "日在交错"][index],
                x + 8,
                70,
                27,
            )?;
            draw_text(canvas, &font.texture, GAMES[index].name, x + 8, 100, 20)?;
            draw_text(
                canvas,
                &font.texture,
                if available[index] {
                    "已安装"
                } else {
                    "未安装"
                },
                x + 11,
                122,
                16,
            )?;
            let area = Rect::new(x + 11, 140, 192, 288);
            if index == selected {
                draw_selection_glow(canvas, area, animation_time)?;
            }
            draw_fit(canvas, &cover.texture, (cover.width, cover.height), area)?;
            draw_reflection(canvas, &cover.texture, area)?;
            if index == selected {
                draw_selection_particles(canvas, area, animation_time)?;
            }
        }
        panel(canvas, Rect::new(0, 493, 960, 51), 190)?;
        draw_text(canvas, &font.texture, notice, 24, 470, 18)?;
        draw_text(
            canvas,
            &font.texture,
            "← → 选择    × 确认    △ 工具    ○ 退出",
            200,
            506,
            23,
        )?;
        canvas.present();
        std::thread::sleep(Duration::from_millis(16));
    }
}

#[derive(PartialEq)]
enum DetailAction {
    Launch,
    Back,
    Quit,
}

fn text_width(value: &str, size: u32) -> i32 {
    value
        .chars()
        .map(|c| {
            text::GLYPHS
                .chars()
                .position(|g| g == c)
                .map(|i| ((u32::from(text::ADVANCES[i]) * size + 16) / 32) as i32)
                .unwrap_or(size as i32)
        })
        .sum()
}

fn shiny_detail(
    canvas: &mut Canvas<Window>,
    creator: &TextureCreator<WindowContext>,
    events: &mut sdl3::EventPump,
) -> Result<DetailAction> {
    trace("Shiny introduction opened");
    let available = installed(GAMES[1].dir);
    // Menu graphics ship in the VPK; ux0 only holds the user's game data.
    let assets = asset_root().join("launcher/shiny");
    let background = load_png(creator, &assets.join("background.png"))?;
    let overlay = load_png(creator, &assets.join("overlay.png"))?;
    let logo = load_png(creator, &assets.join("logo.png"))?;
    let title = load_png(creator, &assets.join("title.png"))?;
    let story = load_png(creator, &assets.join("story.png"))?;
    let font = load_font(creator, &asset_root().join("launcher/glyphs.png"))?;
    loop {
        for event in events.poll_iter() {
            if matches!(event, Event::Quit { .. }) {
                return Ok(DetailAction::Quit);
            }
            if button_back(&event) {
                return Ok(DetailAction::Back);
            }
            if button_confirm(&event) && available {
                trace("Shiny launch confirmed; releasing detail textures");
                return Ok(DetailAction::Launch);
            }
        }
        canvas.set_draw_color(sdl3::pixels::Color::RGB(30, 35, 55));
        canvas.clear();
        canvas.copy(&background.texture, None, Rect::new(0, 0, 960, 544))?;
        canvas.copy(&overlay.texture, None, Rect::new(0, 0, 960, 544))?;
        draw_fit(
            canvas,
            &title.texture,
            (title.width, title.height),
            Rect::new(398, 25, 326, 52),
        )?;
        draw_fit(
            canvas,
            &logo.texture,
            (logo.width, logo.height),
            Rect::new(758, 4, 184, 106),
        )?;
        canvas.copy(&story.texture, None, Rect::new(0, 0, 960, 544))?;
        panel(canvas, Rect::new(0, 496, 960, 48), 195)?;
        if !available {
            draw_text(
                canvas,
                &font.texture,
                "请将完整游戏放入对应文件夹",
                26,
                509,
                20,
            )?;
        }
        draw_text(
            canvas,
            &font.texture,
            "× 启动游戏    ○ 返回选择菜单",
            585,
            509,
            22,
        )?;
        canvas.present();
        std::thread::sleep(Duration::from_millis(16));
    }
}

/// Cross Days uses the supplied composition as a finished 960x544 page.  The
/// story layer is deliberately rasterized from the reference PSD: its line
/// breaks, tracking and Japanese-to-Chinese replacement font are part of the
/// artwork, not a second layout approximation at runtime.
fn cross_detail(
    canvas: &mut Canvas<Window>,
    creator: &TextureCreator<WindowContext>,
    events: &mut sdl3::EventPump,
) -> Result<DetailAction> {
    trace("Cross Days introduction opened");
    let available = installed(GAMES[2].dir);
    let assets = asset_root().join("launcher/cross");
    let background = load_png(creator, &assets.join("background.png"))?;
    let overlay = load_png(creator, &assets.join("overlay.png"))?;
    let story = load_png(creator, &assets.join("story.png"))?;
    let logo = load_png(creator, &assets.join("logo.png"))?;
    let font = load_font(creator, &asset_root().join("launcher/glyphs.png"))?;
    loop {
        for event in events.poll_iter() {
            if matches!(event, Event::Quit { .. }) {
                return Ok(DetailAction::Quit);
            }
            if button_back(&event) {
                return Ok(DetailAction::Back);
            }
            if button_confirm(&event) && available {
                trace("Cross Days launch confirmed; releasing detail textures");
                return Ok(DetailAction::Launch);
            }
        }
        canvas.set_draw_color(sdl3::pixels::Color::RGB(30, 35, 55));
        canvas.clear();
        canvas.copy(&background.texture, None, Rect::new(0, 0, 960, 544))?;
        canvas.copy(&overlay.texture, None, Rect::new(0, 0, 960, 544))?;
        canvas.copy(&story.texture, None, Rect::new(0, 0, 960, 544))?;
        // The opaque Chinese logo is the top-left block in the new Cross Days
        // composition; it intentionally covers the original logo in the art.
        canvas.copy(&logo.texture, None, Rect::new(0, 0, 477, 86))?;
        panel(canvas, Rect::new(0, 496, 960, 48), 195)?;
        if !available {
            draw_text(
                canvas,
                &font.texture,
                "请将完整游戏放入对应文件夹",
                26,
                509,
                20,
            )?;
        }
        draw_text(
            canvas,
            &font.texture,
            "× 启动游戏    ○ 返回选择菜单",
            585,
            509,
            22,
        )?;
        canvas.present();
        std::thread::sleep(Duration::from_millis(16));
    }
}

fn hq_detail(
    canvas: &mut Canvas<Window>,
    creator: &TextureCreator<WindowContext>,
    events: &mut sdl3::EventPump,
) -> Result<DetailAction> {
    trace("HQ introduction opened");
    let available = installed(GAMES[0].dir);
    let intro = load_png(creator, &asset_root().join("launcher/station.png"))?;
    let logo = load_png(creator, &asset_root().join("launcher/logo.png"))?;
    let cover = load_png(creator, &asset_root().join("launcher/hq_portrait.png"))?;
    let story = load_png(creator, &asset_root().join("launcher/hq_story.png"))?;
    let font = load_font(creator, &asset_root().join("launcher/glyphs.png"))?;
    loop {
        for event in events.poll_iter() {
            log::debug!("launcher event: {event:?}");
            if matches!(event, Event::Quit { .. }) {
                return Ok(DetailAction::Quit);
            }
            if button_back(&event) {
                return Ok(DetailAction::Back);
            }
            if button_confirm(&event) && available {
                trace("HQ launch confirmed; releasing detail textures");
                return Ok(DetailAction::Launch);
            }
        }
        canvas.set_draw_color(sdl3::pixels::Color::RGB(20, 24, 30));
        canvas.clear();
        draw_fit(
            canvas,
            &intro.texture,
            (intro.width, intro.height),
            Rect::new(0, 0, SCREEN.0, SCREEN.1),
        )?;
        panel(canvas, Rect::new(0, 0, 960, 544), 55)?;
        draw_fit(
            canvas,
            &cover.texture,
            (cover.width, cover.height),
            Rect::new(35, 27, 308, 451),
        )?;
        draw_fit(
            canvas,
            &logo.texture,
            (logo.width, logo.height),
            Rect::new(385, 27, 540, 113),
        )?;
        panel(canvas, Rect::new(385, 151, 540, 325), 165)?;
        canvas.copy(&story.texture, None, Rect::new(0, 0, 960, 544))?;
        panel(canvas, Rect::new(0, 496, 960, 48), 195)?;
        if !available {
            draw_text(
                canvas,
                &font.texture,
                "请将完整游戏放入对应文件夹",
                26,
                509,
                20,
            )?;
        }
        draw_text(
            canvas,
            &font.texture,
            "× 启动游戏    ○ 返回选择菜单",
            585,
            509,
            22,
        )?;
        canvas.present();
        std::thread::sleep(Duration::from_millis(16));
    }
}

pub fn run() -> Result<()> {
    tools::install_file_io();
    for game in GAMES {
        fs::create_dir_all(Path::new(ROOT).join(game.dir))?;
    }
    let sdl = sdl3::init().map_err(|e| anyhow::anyhow!("SDL init: {e}"))?;
    let video = sdl.video().map_err(|e| anyhow::anyhow!("SDL video: {e}"))?;
    let pads = sdl.gamepad().map_err(|e| anyhow::anyhow!(e))?;
    let controllers = pads
        .gamepads()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|id| pads.open(id).ok())
        .collect::<Vec<_>>();
    log::info!("launcher opened {} controllers", controllers.len());
    let window = video
        .window(APP_NAME, SCREEN.0, SCREEN.1)
        .position_centered()
        .build()?;
    let mut canvas = window.into_canvas();
    canvas.set_blend_mode(sdl3::render::BlendMode::Blend);
    let creator = canvas.texture_creator();
    let mut events = sdl.event_pump()?;

    // === Initialize BGM ===
    #[cfg(target_os = "vita")]
    {
        use sdl3::mixer::{self, Music};

        // Initialize SDL mixer (non-fatal if fails)
        if let Ok(_) = mixer::open_audio(44100, mixer::AUDIO_S16LSB, 2, 2048) {
            // Load and play BGM
            if let Ok(music) = Music::from_file("app0:/launcher/bgm.mp3") {
                Music::set_volume(64); // 50% volume
                let _ = music.play(-1); // Loop infinitely

                // Keep music alive
                std::mem::forget(music);

                log::info!("BGM started");
            } else {
                log::warn!("Failed to load BGM file");
            }
        } else {
            log::warn!("Failed to initialize audio mixer");
        }
    }
    // === End BGM ===

    let mut failed = false;
    loop {
        let index = loop {
            let Some(index) = choose(&mut canvas, &creator, &mut events, failed)? else {
                return Ok(());
            };
            if index == 0 {
                match hq_detail(&mut canvas, &creator, &mut events)? {
                    DetailAction::Back => continue,
                    DetailAction::Quit => return Ok(()),
                    DetailAction::Launch => {}
                }
            }
            if index == 1 {
                match shiny_detail(&mut canvas, &creator, &mut events) {
                    Ok(DetailAction::Back) => continue,
                    Ok(DetailAction::Quit) => return Ok(()),
                    Ok(DetailAction::Launch) => {}
                    Err(err) => {
                        log::error!("Shiny introduction assets unavailable: {err:#}");
                        failed = true;
                        continue;
                    }
                }
            }
            if index == 2 {
                match cross_detail(&mut canvas, &creator, &mut events) {
                    Ok(DetailAction::Back) => continue,
                    Ok(DetailAction::Quit) => return Ok(()),
                    Ok(DetailAction::Launch) => {}
                    Err(err) => {
                        log::error!("Cross Days introduction assets unavailable: {err:#}");
                        failed = true;
                        continue;
                    }
                }
            }
            break index;
        };
        let root = Path::new(ROOT).join(GAMES[index].dir);
        if !installed(GAMES[index].dir) {
            log::warn!("game directory is not installed: {}", root.display());
            continue;
        }
        trace("launcher textures released; keeping the SDL/GXM renderer for game transition");
        failed = false;
        if let Err(err) = crate::game::run_with_canvas(
            vec!["--game".to_owned(), root.to_string_lossy().into_owned()],
            &mut canvas,
            &mut events,
        ) {
            log::error!("game returned to launcher: {err:#}");
            failed = true;
        }
        crate::media::wait_for_audio_workers();
        log::info!("game resources and media workers released; returning to launcher");
        canvas.set_draw_color(sdl3::pixels::Color::RGB(32, 36, 44));
        canvas.clear();
        canvas.present();
    }
}
