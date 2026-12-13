//! Vita-only game selector (REFACTORED VERSION)
//!
//! This is a refactored version of vita_launcher.rs that improves code readability
//! and maintainability by:
//! - Extracting all layout constants into configuration structures
//! - Creating shared UI component functions
//! - Unifying text and color management
//! - Reducing code duplication across detail pages
//!
//! Functional behavior remains identical to the original implementation.

use crate::vita_paths::{APP_NAME, DATA_ROOT, LAUNCHER_SETTINGS_PATH};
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

#[path = "vita_launcher_audio.rs"]
pub(crate) mod audio;
#[path = "vita_launcher_flip.rs"]
mod flip;
#[path = "vita_launcher_text.rs"]
mod text;
#[path = "vita_launcher_tools.rs"]
mod tools;
#[path = "vita_launcher_ui_enhanced.rs"]
mod ui_enhanced;

// ============================================================================
// CONSTANTS AND CONFIGURATION
// ============================================================================

const SCREEN: (u32, u32) = (960, 544);

/// Asset paths
const ASSET_BACKGROUND: &str = "launcher/background.png";
const ASSET_FONT: &str = "launcher/glyphs.png";
const ASSET_BUTTON_HINTS: &str = "launcher/button_hints.png";
const ASSET_STATION: &str = "launcher/station.png";
const ASSET_LOGO: &str = "launcher/logo.png";

/// Color palette for consistent theming
struct Colors;
impl Colors {
    const BACKGROUND: (u8, u8, u8) = (32, 36, 44);
    const DETAIL_BACKGROUND: (u8, u8, u8) = (30, 35, 55);
    const HQ_BACKGROUND: (u8, u8, u8) = (20, 24, 30);
    const PANEL_BASE: (u8, u8, u8, u8) = (12, 28, 46, 115);
    const PANEL_FOOTER: (u8, u8, u8, u8) = (12, 28, 46, 190);
    const PANEL_DETAIL_FOOTER: (u8, u8, u8, u8) = (12, 28, 46, 195);
    const PANEL_DETAIL_CONTENT: (u8, u8, u8, u8) = (12, 28, 46, 165);
    const PANEL_HQ_OVERLAY: (u8, u8, u8, u8) = (12, 28, 46, 55);
    const SELECTION_GLOW: (u8, u8, u8) = (70, 175, 255);
    const PARTICLE_COLOR: (f32, f32, f32) = (0.92, 0.97, 1.0);
}

/// Main page layout configuration
struct MainPageLayout;
impl MainPageLayout {
    const HEADER_HEIGHT: u32 = 60;
    const HEADER_ALPHA: u8 = 115;
    const TITLE_X: i32 = 34;
    const TITLE_Y: i32 = 12;
    const TITLE_SIZE: u32 = 30;

    const GAME_CARD_START_X: i32 = 70;
    const GAME_CARD_SPACING: i32 = 294;
    const GAME_CARD_OFFSET_X: i32 = 8;
    const GAME_TITLE_CN_Y: i32 = 70;
    const GAME_TITLE_CN_SIZE: u32 = 27;
    const GAME_TITLE_EN_Y: i32 = 100;
    const GAME_TITLE_EN_SIZE: u32 = 20;
    const GAME_STATUS_Y: i32 = 122;
    const GAME_STATUS_SIZE: u32 = 16;
    const GAME_STATUS_OFFSET_X: i32 = 11;

    const COVER_START_Y: i32 = 140;
    const COVER_OFFSET_X: i32 = 11;
    const COVER_WIDTH: u32 = 192;
    const COVER_HEIGHT: u32 = 288;

    const FOOTER_Y: i32 = 493;
    const FOOTER_HEIGHT: u32 = 51;
    const FOOTER_ALPHA: u8 = 190;
    const NOTICE_X: i32 = 24;
    const NOTICE_Y: i32 = 470;
    const NOTICE_SIZE: u32 = 18;
    const HINT_X: i32 = 200;
    const HINT_Y: i32 = 506;
    const HINT_SIZE: u32 = 23;
}

/// Detail page common layout
struct DetailPageLayout;
impl DetailPageLayout {
    const FOOTER_Y: i32 = 496;
    const FOOTER_HEIGHT: u32 = 48;
    const FOOTER_ALPHA: u8 = 195;
    const WARNING_X: i32 = 26;
    const WARNING_Y: i32 = 509;
    const WARNING_SIZE: u32 = 20;
    const HINT_X: i32 = 585;
    const HINT_Y: i32 = 509;
    const HINT_SIZE: u32 = 22;
}

/// HQ detail page specific layout
struct HqDetailLayout;
impl HqDetailLayout {
    const COVER_X: i32 = 35;
    const COVER_Y: i32 = 27;
    const COVER_WIDTH: u32 = 308;
    const COVER_HEIGHT: u32 = 451;

    const LOGO_X: i32 = 385;
    const LOGO_Y: i32 = 27;
    const LOGO_WIDTH: u32 = 540;
    const LOGO_HEIGHT: u32 = 113;

    const CONTENT_PANEL_X: i32 = 385;
    const CONTENT_PANEL_Y: i32 = 151;
    const CONTENT_PANEL_WIDTH: u32 = 540;
    const CONTENT_PANEL_HEIGHT: u32 = 325;
    const CONTENT_PANEL_ALPHA: u8 = 165;
}

/// Shiny Days detail page specific layout
struct ShinyDetailLayout;
impl ShinyDetailLayout {
    const TITLE_X: i32 = 398;
    const TITLE_Y: i32 = 25;
    const TITLE_WIDTH: u32 = 326;
    const TITLE_HEIGHT: u32 = 52;

    const LOGO_X: i32 = 758;
    const LOGO_Y: i32 = 4;
    const LOGO_WIDTH: u32 = 184;
    const LOGO_HEIGHT: u32 = 106;
}

/// Cross Days detail page specific layout
struct CrossDetailLayout;
impl CrossDetailLayout {
    const LOGO_X: i32 = 0;
    const LOGO_Y: i32 = 0;
    const LOGO_WIDTH: u32 = 477;
    const LOGO_HEIGHT: u32 = 86;
}

/// Animation parameters
struct AnimationParams;
impl AnimationParams {
    const GLOW_PULSE_SPEED: f32 = 1.8;
    const GLOW_MIN_INTENSITY: f32 = 0.75;
    const GLOW_MAX_INTENSITY: f32 = 1.0;
    const GLOW_MAX_SPREAD: i32 = 12;
    const GLOW_BASE_ALPHA: f32 = 95.0;

    const PARTICLE_COUNT: usize = 18;
    const PARTICLE_BASE_SPEED: f32 = 12.0;
    const PARTICLE_SPEED_VARIATION: f32 = 3.0;
    const PARTICLE_DRIFT_AMPLITUDE: f32 = 2.5;
    const PARTICLE_DRIFT_SPEED: f32 = 1.2;
    const PARTICLE_MIN_ALPHA: f32 = 0.35;
    const PARTICLE_MAX_ALPHA: f32 = 0.9;
    const PARTICLE_ALPHA_SPEED: f32 = 2.0;
    const PARTICLE_BASE_RADIUS: f32 = 1.5;
    const PARTICLE_RADIUS_VARIATION: f32 = 0.65;
    const PARTICLE_PHASE_OFFSET: f32 = 2.39996;
}

/// Reflection effect parameters
struct ReflectionParams;
impl ReflectionParams {
    const HEIGHT: f32 = 64.0;
    const TOP_ALPHA: f32 = 0.55;
    const BOTTOM_ALPHA: f32 = 0.0;
}

/// Font glyph atlas parameters
struct FontAtlasParams;
impl FontAtlasParams {
    const GLYPH_SIZE: i32 = text::CELL as i32;
    const ATLAS_COLUMNS: i32 = text::COLUMNS as i32;
    // Keep the filtered source rectangle away from the neighbouring cell.
    // The atlas generator leaves a transparent one-pixel gutter, but SDL's
    // linear sampler can still read just outside a full-cell rectangle.
    const FILTER_INSET: i32 = 1;
}

/// Localized text strings
struct Texts;
impl Texts {
    const GAME_TITLES_CN: [&'static str; 3] = ["日在校园 HQ", "日在闪耀", "日在交错"];
    const STATUS_INSTALLED: &'static str = "已安装";
    const STATUS_NOT_INSTALLED: &'static str = "未安装";
    const NOTICE_LAUNCH_FAILED: &'static str = "游戏启动失败，请检查文件与日志";
    const NOTICE_INSTALL_REQUIRED: &'static str = "请将完整游戏放入对应文件夹";
    const HINT_MAIN: &'static str = "← → 选择    × 确认    △ 设置    ○ 退出";
    const HINT_DETAIL: &'static str = "× 启动游戏    ○ 返回选择菜单";
    const WARNING_NOT_INSTALLED: &'static str = "请将完整游戏放入对应文件夹";
}

/// Game entry definition
struct GameEntry {
    dir: &'static str,
    name: &'static str,
    cover: &'static str,
}

const SHINY_DAYS_DIR: &str = "shiny days";

const GAMES: [GameEntry; 3] = [
    GameEntry {
        dir: "school days HQ",
        name: "SCHOOL DAYS HQ",
        cover: "launcher/school_days_hq.png",
    },
    GameEntry {
        dir: SHINY_DAYS_DIR,
        name: "SHINY DAYS",
        cover: "launcher/shiny_days.png",
    },
    GameEntry {
        dir: "cross days",
        name: "CROSS DAYS",
        cover: "launcher/cross_days.png",
    },
];

// ============================================================================
// TEXTURE AND ASSET MANAGEMENT
// ============================================================================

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

/// Load the glyph atlas with its own sampling policy. The atlas has a
/// transparent gutter around every cell, so linear filtering stays smooth
/// without borrowing pixels from the previous glyph.
fn load_font<'a>(
    creator: &'a TextureCreator<WindowContext>,
    path: &Path,
) -> Result<PngTexture<'a>> {
    let mut font = load_png(creator, path)?;
    font.texture.set_scale_mode(sdl3::render::ScaleMode::Linear);
    Ok(font)
}

fn asset_root() -> PathBuf {
    PathBuf::from("app0:/")
}

fn is_game_install(root: &Path) -> bool {
    (root.join("Packs").is_dir() || root.join("packs").is_dir())
        && !crate::install::vfs::is_school_days_2005(root)
        && crate::install::binaries::find_executable(root).is_ok()
}

fn game_root(dir: &str) -> PathBuf {
    Path::new(DATA_ROOT).join(dir)
}

fn installed(dir: &str) -> bool {
    is_game_install(&game_root(dir))
}

fn trace(stage: &str) {
    log::info!("launcher transition: {stage}");
}

// ============================================================================
// INPUT HANDLING
// ============================================================================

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

fn button_tools(event: &Event) -> bool {
    matches!(
        event,
        Event::GamepadButtonDown {
            button: Button::North,
            ..
        } | Event::KeyDown {
            keycode: Some(Keycode::T),
            repeat: false,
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

// ============================================================================
// SHARED UI COMPONENTS
// ============================================================================

/// Draw a semi-transparent panel
fn panel(canvas: &mut Canvas<Window>, area: Rect, color: (u8, u8, u8, u8)) -> Result<()> {
    canvas.set_draw_color(sdl3::pixels::Color::RGBA(
        color.0, color.1, color.2, color.3,
    ));
    canvas.fill_rect(area)?;
    Ok(())
}

/// Draw text using the glyph atlas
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
            let glyph_x =
                (i % FontAtlasParams::ATLAS_COLUMNS as usize) as i32 * FontAtlasParams::GLYPH_SIZE;
            let glyph_y =
                (i / FontAtlasParams::ATLAS_COLUMNS as usize) as i32 * FontAtlasParams::GLYPH_SIZE;
            canvas.copy(
                font,
                Rect::new(
                    glyph_x + FontAtlasParams::FILTER_INSET,
                    glyph_y + FontAtlasParams::FILTER_INSET,
                    (FontAtlasParams::GLYPH_SIZE - FontAtlasParams::FILTER_INSET * 2) as u32,
                    (FontAtlasParams::GLYPH_SIZE - FontAtlasParams::FILTER_INSET * 2) as u32,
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

/// Draw bold text (double pass with 1px offset)
#[allow(dead_code)]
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

/// Calculate text width for centering or alignment
#[allow(dead_code)]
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

/// Draw texture with aspect-ratio-preserving fit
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

/// Draw the header bar with title
fn draw_header(canvas: &mut Canvas<Window>, font: &Texture<'_>) -> Result<()> {
    panel(
        canvas,
        Rect::new(0, 0, SCREEN.0, MainPageLayout::HEADER_HEIGHT),
        (
            Colors::PANEL_BASE.0,
            Colors::PANEL_BASE.1,
            Colors::PANEL_BASE.2,
            MainPageLayout::HEADER_ALPHA,
        ),
    )?;
    draw_text(
        canvas,
        font,
        APP_NAME,
        MainPageLayout::TITLE_X,
        MainPageLayout::TITLE_Y,
        MainPageLayout::TITLE_SIZE,
    )
}

/// Draw the footer bar with button hints
fn draw_footer_hints(
    canvas: &mut Canvas<Window>,
    font: &Texture<'_>,
    hint_text: &str,
    x: i32,
    y: i32,
    size: u32,
) -> Result<()> {
    draw_text(canvas, font, hint_text, x, y, size)
}

/// Draw detail page footer with warning and hints
fn draw_detail_footer(
    canvas: &mut Canvas<Window>,
    font: &Texture<'_>,
    icons: &Texture<'_>,
    available: bool,
) -> Result<()> {
    if !available {
        draw_text(
            canvas,
            font,
            Texts::WARNING_NOT_INSTALLED,
            DetailPageLayout::WARNING_X,
            DetailPageLayout::WARNING_Y,
            DetailPageLayout::WARNING_SIZE,
        )?;
    }

    ui_enhanced::draw_button_hints(
        canvas,
        font,
        icons,
        &[("×", "启动游戏"), ("○", "返回选择菜单")],
    )
}

// ============================================================================
// VISUAL EFFECTS
// ============================================================================

/// Draw reflection effect below cover art
fn draw_reflection(canvas: &mut Canvas<Window>, texture: &Texture<'_>, cover: Rect) -> Result<()> {
    let height = ReflectionParams::HEIGHT;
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
        vertex(x, y, 0.0, 1.0, ReflectionParams::TOP_ALPHA),
        vertex(right, y, 1.0, 1.0, ReflectionParams::TOP_ALPHA),
        vertex(
            right,
            y + height,
            1.0,
            upper_v,
            ReflectionParams::BOTTOM_ALPHA,
        ),
        vertex(x, y + height, 0.0, upper_v, ReflectionParams::BOTTOM_ALPHA),
    ];

    canvas.render_geometry(&vertices, Some(texture), &[0u16, 1, 2, 0, 2, 3][..])?;
    Ok(())
}

/// Draw animated glow effect around selected item
fn draw_selection_glow(canvas: &mut Canvas<Window>, area: Rect, time: f32) -> Result<()> {
    use AnimationParams as AP;
    let pulse = AP::GLOW_MIN_INTENSITY
        + (AP::GLOW_MAX_INTENSITY - AP::GLOW_MIN_INTENSITY) * (time * AP::GLOW_PULSE_SPEED).sin();

    for spread in (1..=AP::GLOW_MAX_SPREAD).rev() {
        let strength = (1.0 - spread as f32 / (AP::GLOW_MAX_SPREAD + 1) as f32).powi(2);
        let alpha = (AP::GLOW_BASE_ALPHA * strength * pulse) as u8;
        canvas.set_draw_color(sdl3::pixels::Color::RGBA(
            Colors::SELECTION_GLOW.0,
            Colors::SELECTION_GLOW.1,
            Colors::SELECTION_GLOW.2,
            alpha,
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

/// Draw animated particles around selected item
fn draw_selection_particles(canvas: &mut Canvas<Window>, area: Rect, time: f32) -> Result<()> {
    use AnimationParams as AP;
    let w = area.width() as f32 + 10.0;
    let h = area.height() as f32 + 10.0;
    let perimeter = 2.0 * (w + h);

    for i in 0..AP::PARTICLE_COUNT {
        let phase = i as f32 * AP::PARTICLE_PHASE_OFFSET;
        let speed_variation = (i % 3) as f32 * AP::PARTICLE_SPEED_VARIATION;
        let distance = (i as f32 / AP::PARTICLE_COUNT as f32 * perimeter
            + time * (AP::PARTICLE_BASE_SPEED + speed_variation))
            % perimeter;

        let (dx, dy) = if distance < w {
            (distance, 0.0)
        } else if distance < w + h {
            (w, distance - w)
        } else if distance < 2.0 * w + h {
            (2.0 * w + h - distance, h)
        } else {
            (0.0, perimeter - distance)
        };

        let drift = (time * AP::PARTICLE_DRIFT_SPEED + phase).sin() * AP::PARTICLE_DRIFT_AMPLITUDE;
        let x = area.x() as f32 - 5.0 + dx + drift;
        let y = area.y() as f32 - 5.0 + dy + (time + phase).cos() * AP::PARTICLE_DRIFT_AMPLITUDE;
        let alpha = AP::PARTICLE_MIN_ALPHA
            + (AP::PARTICLE_MAX_ALPHA - AP::PARTICLE_MIN_ALPHA)
                * (0.5 + 0.5 * (time * AP::PARTICLE_ALPHA_SPEED + phase).sin());
        let radius = AP::PARTICLE_BASE_RADIUS + (i % 3) as f32 * AP::PARTICLE_RADIUS_VARIATION;

        let vertex = |x, y, a| Vertex {
            position: FPoint::new(x, y),
            tex_coord: FPoint::new(0.0, 0.0),
            color: sdl3::pixels::FColor {
                r: Colors::PARTICLE_COLOR.0,
                g: Colors::PARTICLE_COLOR.1,
                b: Colors::PARTICLE_COLOR.2,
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

// ============================================================================
// MAIN PAGE (GAME SELECTION)
// ============================================================================

fn choose(
    canvas: &mut Canvas<Window>,
    creator: &TextureCreator<WindowContext>,
    events: &mut sdl3::EventPump,
    mut selected: usize,
    failed: bool,
    launcher_bgm: Option<&audio::AudioManager>,
    launcher_settings: &mut audio::LauncherSettings,
) -> Result<Option<usize>> {
    let background = load_png(creator, &asset_root().join(ASSET_BACKGROUND))?;
    let font = load_font(creator, &asset_root().join(ASSET_FONT))?;
    let hint_icons = load_png(creator, &asset_root().join(ASSET_BUTTON_HINTS))?;
    let covers: Vec<_> = GAMES
        .iter()
        .map(|game| load_png(creator, &asset_root().join(game.cover)))
        .collect::<Result<_>>()?;

    let mut notice = if failed {
        Texts::NOTICE_LAUNCH_FAILED
    } else {
        ""
    };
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

            if button_tools(&event) {
                if tools::run(
                    canvas,
                    &font.texture,
                    &hint_icons.texture,
                    events,
                    launcher_bgm,
                    launcher_settings,
                )? {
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
                if selected <= 2 || available[selected] {
                    return Ok(Some(selected));
                }
                notice = Texts::NOTICE_INSTALL_REQUIRED;
            }
        }

        // Render
        canvas.set_draw_color(sdl3::pixels::Color::RGB(
            Colors::BACKGROUND.0,
            Colors::BACKGROUND.1,
            Colors::BACKGROUND.2,
        ));
        canvas.clear();

        draw_fit(
            canvas,
            &background.texture,
            (background.width, background.height),
            Rect::new(0, 0, SCREEN.0, SCREEN.1),
        )?;

        draw_header(canvas, &font.texture)?;

        let animation_time = animation_start.elapsed().as_secs_f32();

        // Draw game cards
        for (index, cover) in covers.iter().enumerate() {
            let x = MainPageLayout::GAME_CARD_START_X
                + index as i32 * MainPageLayout::GAME_CARD_SPACING;

            // Chinese title
            draw_text(
                canvas,
                &font.texture,
                Texts::GAME_TITLES_CN[index],
                x + MainPageLayout::GAME_CARD_OFFSET_X,
                MainPageLayout::GAME_TITLE_CN_Y,
                MainPageLayout::GAME_TITLE_CN_SIZE,
            )?;

            // English title
            draw_text(
                canvas,
                &font.texture,
                GAMES[index].name,
                x + MainPageLayout::GAME_CARD_OFFSET_X,
                MainPageLayout::GAME_TITLE_EN_Y,
                MainPageLayout::GAME_TITLE_EN_SIZE,
            )?;

            // Installation status
            draw_text(
                canvas,
                &font.texture,
                if available[index] {
                    Texts::STATUS_INSTALLED
                } else {
                    Texts::STATUS_NOT_INSTALLED
                },
                x + MainPageLayout::GAME_STATUS_OFFSET_X,
                MainPageLayout::GAME_STATUS_Y,
                MainPageLayout::GAME_STATUS_SIZE,
            )?;

            // Cover art with selection effects
            let area = Rect::new(
                x + MainPageLayout::COVER_OFFSET_X,
                MainPageLayout::COVER_START_Y,
                MainPageLayout::COVER_WIDTH,
                MainPageLayout::COVER_HEIGHT,
            );

            if index == selected {
                draw_selection_glow(canvas, area, animation_time)?;
            }

            draw_fit(canvas, &cover.texture, (cover.width, cover.height), area)?;
            draw_reflection(canvas, &cover.texture, area)?;

            if index == selected {
                draw_selection_particles(canvas, area, animation_time)?;
            }
        }

        if !notice.is_empty() {
            draw_text(
                canvas,
                &font.texture,
                notice,
                24,
                466,
                MainPageLayout::NOTICE_SIZE,
            )?;
        }

        ui_enhanced::draw_button_hints(
            canvas,
            &font.texture,
            &hint_icons.texture,
            &[("←→", "选择"), ("×", "确认"), ("△", "设置"), ("○", "退出")],
        )?;

        canvas.present();
        std::thread::sleep(Duration::from_millis(16));
    }
}

// ============================================================================
// DETAIL PAGES
// ============================================================================

#[derive(PartialEq)]
enum DetailAction {
    Launch,
    Back,
    Quit,
}

fn shiny_detail(
    canvas: &mut Canvas<Window>,
    creator: &TextureCreator<WindowContext>,
    events: &mut sdl3::EventPump,
    preparation: &mut crate::vita_loading_integration::LaunchPreparation,
) -> Result<DetailAction> {
    trace("Shiny introduction opened");
    let prepare_root = game_root(GAMES[1].dir);
    let available = is_game_install(&prepare_root);

    let assets = asset_root().join("launcher/shiny");
    let background = load_png(creator, &assets.join("background.png"))?;
    let overlay = load_png(creator, &assets.join("overlay.png"))?;
    let logo = load_png(creator, &assets.join("logo.png"))?;
    let title = load_png(creator, &assets.join("title.png"))?;
    let story = load_png(creator, &assets.join("story.png"))?;
    let font = load_font(creator, &asset_root().join(ASSET_FONT))?;
    let hint_icons = load_png(creator, &asset_root().join(ASSET_BUTTON_HINTS))?;

    loop {
        if available {
            preparation.prepare(&prepare_root);
        }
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

        canvas.set_draw_color(sdl3::pixels::Color::RGB(
            Colors::DETAIL_BACKGROUND.0,
            Colors::DETAIL_BACKGROUND.1,
            Colors::DETAIL_BACKGROUND.2,
        ));
        canvas.clear();

        canvas.copy(
            &background.texture,
            None,
            Rect::new(0, 0, SCREEN.0, SCREEN.1),
        )?;
        canvas.copy(&overlay.texture, None, Rect::new(0, 0, SCREEN.0, SCREEN.1))?;

        draw_fit(
            canvas,
            &title.texture,
            (title.width, title.height),
            Rect::new(
                ShinyDetailLayout::TITLE_X,
                ShinyDetailLayout::TITLE_Y,
                ShinyDetailLayout::TITLE_WIDTH,
                ShinyDetailLayout::TITLE_HEIGHT,
            ),
        )?;

        draw_fit(
            canvas,
            &logo.texture,
            (logo.width, logo.height),
            Rect::new(
                ShinyDetailLayout::LOGO_X,
                ShinyDetailLayout::LOGO_Y,
                ShinyDetailLayout::LOGO_WIDTH,
                ShinyDetailLayout::LOGO_HEIGHT,
            ),
        )?;

        canvas.copy(&story.texture, None, Rect::new(0, 0, SCREEN.0, SCREEN.1))?;

        draw_detail_footer(canvas, &font.texture, &hint_icons.texture, available)?;

        canvas.present();
        std::thread::sleep(Duration::from_millis(16));
    }
}

fn cross_detail(
    canvas: &mut Canvas<Window>,
    creator: &TextureCreator<WindowContext>,
    events: &mut sdl3::EventPump,
    preparation: &mut crate::vita_loading_integration::LaunchPreparation,
) -> Result<DetailAction> {
    trace("Cross Days introduction opened");
    let prepare_root = game_root(GAMES[2].dir);
    let available = is_game_install(&prepare_root);

    let assets = asset_root().join("launcher/cross");
    let background = load_png(creator, &assets.join("background.png"))?;
    let overlay = load_png(creator, &assets.join("overlay.png"))?;
    let story = load_png(creator, &assets.join("story.png"))?;
    let logo = load_png(creator, &assets.join("logo.png"))?;
    let font = load_font(creator, &asset_root().join(ASSET_FONT))?;
    let hint_icons = load_png(creator, &asset_root().join(ASSET_BUTTON_HINTS))?;

    loop {
        if available {
            preparation.prepare(&prepare_root);
        }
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

        canvas.set_draw_color(sdl3::pixels::Color::RGB(
            Colors::DETAIL_BACKGROUND.0,
            Colors::DETAIL_BACKGROUND.1,
            Colors::DETAIL_BACKGROUND.2,
        ));
        canvas.clear();

        canvas.copy(
            &background.texture,
            None,
            Rect::new(0, 0, SCREEN.0, SCREEN.1),
        )?;
        canvas.copy(&overlay.texture, None, Rect::new(0, 0, SCREEN.0, SCREEN.1))?;
        canvas.copy(&story.texture, None, Rect::new(0, 0, SCREEN.0, SCREEN.1))?;

        // The opaque Chinese logo is the top-left block in the new Cross Days
        // composition; it intentionally covers the original logo in the art.
        canvas.copy(
            &logo.texture,
            None,
            Rect::new(
                CrossDetailLayout::LOGO_X,
                CrossDetailLayout::LOGO_Y,
                CrossDetailLayout::LOGO_WIDTH,
                CrossDetailLayout::LOGO_HEIGHT,
            ),
        )?;

        draw_detail_footer(canvas, &font.texture, &hint_icons.texture, available)?;

        canvas.present();
        std::thread::sleep(Duration::from_millis(16));
    }
}

fn draw_flipping_art(
    canvas: &mut Canvas<Window>,
    hq: &PngTexture<'_>,
    classic: &PngTexture<'_>,
    area: Rect,
    axis: flip::Axis,
    elapsed: Duration,
    toward_2005: bool,
) -> Result<()> {
    let pose = flip::Flip::at(axis, elapsed, toward_2005);
    let art = if pose.shows_2005() { classic } else { hq };
    if pose.flat() {
        return draw_fit(canvas, &art.texture, (art.width, art.height), area);
    }
    let scale =
        (area.width() as f32 / art.width as f32).min(area.height() as f32 / art.height as f32);
    let (w, h) = (art.width as f32 * scale, art.height as f32 * scale);
    let center = area.center();
    // Subdivide along the rotating axis to approximate perspective-correct
    // UVs with SDL's affine geometry and avoid a seam through the artwork.
    const STRIPS: u16 = 16;
    let mut vertices = Vec::with_capacity(usize::from(STRIPS + 1) * 2);
    let mut indices = Vec::with_capacity(usize::from(STRIPS) * 6);
    for i in 0..=STRIPS {
        let along = f32::from(i) / f32::from(STRIPS);
        for edge in [0.0, 1.0] {
            let (u, v) = match axis {
                flip::Axis::Horizontal => (edge, along),
                flip::Axis::Vertical => (along, edge),
            };
            let [x, y] = pose.project(axis, (u - 0.5) * w, (v - 0.5) * h, w, h);
            vertices.push(Vertex {
                position: FPoint::new(center.x as f32 + x, center.y as f32 + y),
                tex_coord: FPoint::new(u, v),
                color: sdl3::pixels::FColor {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 1.0,
                },
            });
        }
        if i < STRIPS {
            let j = i * 2;
            indices.extend_from_slice(&[j, j + 1, j + 2, j + 2, j + 1, j + 3]);
        }
    }
    canvas.render_geometry(&vertices, Some(&art.texture), indices.as_slice())?;
    Ok(())
}

fn hq_detail(
    canvas: &mut Canvas<Window>,
    creator: &TextureCreator<WindowContext>,
    events: &mut sdl3::EventPump,
    preparation: &mut crate::vita_loading_integration::LaunchPreparation,
    classic: &mut bool,
    failed: bool,
) -> Result<DetailAction> {
    trace("HQ introduction opened");
    let prepare_root = game_root(GAMES[0].dir);
    let classic_root = game_root(crate::sd2005::DIRECTORY);
    let mut available = [
        is_game_install(&prepare_root),
        crate::install::vfs::is_school_days_2005(&classic_root),
    ];
    let mut transition = None::<Instant>;
    let duration = flip::Axis::Horizontal
        .duration()
        .max(flip::Axis::Vertical.duration());

    let intro = load_png(creator, &asset_root().join(ASSET_STATION))?;
    let logo = load_png(creator, &asset_root().join(ASSET_LOGO))?;
    let cover = load_png(creator, &asset_root().join("launcher/hq_portrait.png"))?;
    let classic_logo = load_png(creator, &asset_root().join("launcher/sd2005/logo.png"))?;
    let classic_cover = load_png(creator, &asset_root().join("launcher/sd2005/cover.png"))?;
    let story = load_png(creator, &asset_root().join("launcher/hq_story.png"))?;
    let font = load_font(creator, &asset_root().join(ASSET_FONT))?;
    let hint_icons = load_png(creator, &asset_root().join(ASSET_BUTTON_HINTS))?;

    loop {
        if transition.is_some_and(|start| start.elapsed() >= duration) {
            transition = None;
        }
        if !*classic && available[0] {
            preparation.prepare(&prepare_root);
        }
        for event in events.poll_iter() {
            log::debug!("launcher event: {event:?}");
            if matches!(event, Event::Quit { .. }) {
                return Ok(DetailAction::Quit);
            }
            if button_back(&event) {
                return Ok(DetailAction::Back);
            }
            if transition.is_some() {
                continue;
            }
            if button_tools(&event) {
                *classic = !*classic;
                transition = Some(Instant::now());
            } else if button_confirm(&event) {
                let installed = if *classic {
                    crate::install::vfs::is_school_days_2005(&classic_root)
                } else {
                    is_game_install(&prepare_root)
                };
                available[usize::from(*classic)] = installed;
                if installed {
                    trace(if *classic {
                        "School Days 2005 launch confirmed"
                    } else {
                        "HQ launch confirmed"
                    });
                    return Ok(DetailAction::Launch);
                }
            }
        }
        let elapsed = transition.map_or(duration, |start| start.elapsed());

        canvas.set_draw_color(sdl3::pixels::Color::RGB(
            Colors::HQ_BACKGROUND.0,
            Colors::HQ_BACKGROUND.1,
            Colors::HQ_BACKGROUND.2,
        ));
        canvas.clear();

        draw_fit(
            canvas,
            &intro.texture,
            (intro.width, intro.height),
            Rect::new(0, 0, SCREEN.0, SCREEN.1),
        )?;

        panel(
            canvas,
            Rect::new(0, 0, SCREEN.0, SCREEN.1),
            Colors::PANEL_HQ_OVERLAY,
        )?;

        draw_flipping_art(
            canvas,
            &cover,
            &classic_cover,
            Rect::new(
                HqDetailLayout::COVER_X,
                HqDetailLayout::COVER_Y,
                HqDetailLayout::COVER_WIDTH,
                HqDetailLayout::COVER_HEIGHT,
            ),
            flip::Axis::Vertical,
            elapsed,
            *classic,
        )?;

        draw_flipping_art(
            canvas,
            &logo,
            &classic_logo,
            Rect::new(
                HqDetailLayout::LOGO_X,
                HqDetailLayout::LOGO_Y,
                HqDetailLayout::LOGO_WIDTH,
                HqDetailLayout::LOGO_HEIGHT,
            ),
            flip::Axis::Horizontal,
            elapsed,
            *classic,
        )?;

        panel(
            canvas,
            Rect::new(
                HqDetailLayout::CONTENT_PANEL_X,
                HqDetailLayout::CONTENT_PANEL_Y,
                HqDetailLayout::CONTENT_PANEL_WIDTH,
                HqDetailLayout::CONTENT_PANEL_HEIGHT,
            ),
            (
                Colors::PANEL_DETAIL_CONTENT.0,
                Colors::PANEL_DETAIL_CONTENT.1,
                Colors::PANEL_DETAIL_CONTENT.2,
                HqDetailLayout::CONTENT_PANEL_ALPHA,
            ),
        )?;

        canvas.copy(&story.texture, None, Rect::new(0, 0, SCREEN.0, SCREEN.1))?;

        if !available[usize::from(*classic)] {
            let warning = if *classic {
                "请安装至 school days 2005"
            } else {
                Texts::WARNING_NOT_INSTALLED
            };
            draw_text(canvas, &font.texture, warning, 26, 509, 20)?;
        } else if failed && *classic {
            draw_text(
                canvas,
                &font.texture,
                Texts::NOTICE_LAUNCH_FAILED,
                26,
                509,
                20,
            )?;
        }
        ui_enhanced::draw_button_hints(
            canvas,
            &font.texture,
            &hint_icons.texture,
            &[
                ("△", "切换"),
                ("×", "启动游戏"),
                ("○", "返回选择菜单"),
            ],
        )?;

        canvas.present();
        std::thread::sleep(Duration::from_millis(16));
    }
}

// ============================================================================
// PUBLIC ENTRY POINT
// ============================================================================

pub fn run() -> Result<()> {
    tools::install_file_io();
    for game in GAMES {
        fs::create_dir_all(Path::new(DATA_ROOT).join(game.dir))?;
    }
    fs::create_dir_all(game_root(crate::sd2005::DIRECTORY))?;
    let sdl = sdl3::init().map_err(|e| anyhow::anyhow!("SDL init: {e}"))?;
    let mut launcher_settings = audio::LauncherSettings::load(LAUNCHER_SETTINGS_PATH);
    let launcher_bgm =
        match audio::AudioManager::start(&sdl, &asset_root().join("launcher"), launcher_settings) {
            Ok(audio) => {
                log::info!("launcher background music started");
                Some(audio)
            }
            Err(error) => {
                log::warn!("launcher background music is unavailable: {error:#}");
                None
            }
        };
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
    let mut failed = false;
    let mut selected = 0;
    let mut preparation = crate::vita_loading_integration::LaunchPreparation::default();
    let mut classic = false;
    loop {
        let index = 'choose_game: loop {
            preparation.discard_ready();
            let Some(index) = choose(
                &mut canvas,
                &creator,
                &mut events,
                selected,
                failed,
                launcher_bgm.as_ref(),
                &mut launcher_settings,
            )?
            else {
                return Ok(());
            };
            selected = index;
            if index == 0 {
                loop {
                    match hq_detail(
                        &mut canvas,
                        &creator,
                        &mut events,
                        &mut preparation,
                        &mut classic,
                        failed,
                    )? {
                        DetailAction::Back => continue 'choose_game,
                        DetailAction::Quit => return Ok(()),
                        DetailAction::Launch if !classic => break,
                        DetailAction::Launch => {
                            // Finish and release any HQ preparation before mounting 2005.
                            preparation = Default::default();
                            if let Some(audio) = &launcher_bgm {
                                audio.pause();
                            }
                            let root = game_root(crate::sd2005::DIRECTORY);
                            let result = crate::sd2005::run(
                                &root, &mut canvas, &mut events, launcher_bgm.as_ref(),
                            );
                            crate::media::wait_for_audio_workers();
                            if let Some(audio) = &launcher_bgm {
                                audio.resume();
                            }
                            failed = false;
                            match result {
                                Ok(true) => return Ok(()),
                                Ok(false) => {}
                                Err(err) => {
                                    log::error!("School Days 2005: {err:#}");
                                    failed = true;
                                }
                            }
                        }
                    }
                }
            }
            if index == 1 {
                match shiny_detail(&mut canvas, &creator, &mut events, &mut preparation) {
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
                match cross_detail(&mut canvas, &creator, &mut events, &mut preparation) {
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
        let root = game_root(GAMES[index].dir);
        if !is_game_install(&root) {
            log::warn!("game directory is not installed: {}", root.display());
            continue;
        }
        log::info!("launching game from {}", root.display());
        trace("launcher textures released; keeping the SDL/GXM renderer for game transition");
        failed = false;
        if let Some(audio) = &launcher_bgm {
            audio.pause();
        }
        if let Err(err) = crate::vita_loading_integration::run_game_with_loading_screen(
            index,
            &root,
            &mut canvas,
            &creator,
            &mut events,
            &mut preparation,
        ) {
            log::error!("game returned to launcher: {err:#}");
            failed = true;
        }
        crate::media::wait_for_audio_workers();
        if let Some(audio) = &launcher_bgm {
            audio.resume();
        }
        log::info!("game resources and media workers released; returning to launcher");
        canvas.set_draw_color(sdl3::pixels::Color::RGB(
            Colors::BACKGROUND.0,
            Colors::BACKGROUND.1,
            Colors::BACKGROUND.2,
        ));
        canvas.clear();
        canvas.present();
    }
}
