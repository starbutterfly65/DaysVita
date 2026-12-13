//! Enhanced loading screen with font atlas integration
//!
//! This version uses the existing font system from vita_launcher_text.rs

use anyhow::{Context, Result};
use sdl3::pixels::PixelFormat;
use sdl3::rect::Rect;
use sdl3::render::{Canvas, Texture, TextureCreator};
use sdl3::video::{Window, WindowContext};
use std::fs;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::Instant;

// Import font system from launcher
#[path = "vita_launcher_text.rs"]
mod text;

const SCREEN_WIDTH: u32 = 960;
const SCREEN_HEIGHT: u32 = 544;
const FONT_GLYPH_SIZE: i32 = text::CELL as i32;
const FONT_ATLAS_COLUMNS: i32 = text::COLUMNS as i32;

/// Loading screen configuration
pub struct LoadingConfig {
    pub theme_color: (u8, u8, u8),
    pub bar_bg_color: (u8, u8, u8),
    fit_background: bool,
}

impl LoadingConfig {
    pub fn for_game(game_index: usize, game_root: &Path) -> Self {
        match game_index {
            0 => Self::school_days_hq(game_root),
            1 => Self::shiny_days(game_root),
            2 => Self::cross_days(game_root),
            _ => Self::school_days_hq(game_root),
        }
    }

    pub fn school_days_hq(_game_root: &Path) -> Self {
        Self {
            theme_color: (70, 140, 200),
            bar_bg_color: (20, 40, 60),
            fit_background: false,
        }
    }

    pub fn shiny_days(_game_root: &Path) -> Self {
        Self {
            theme_color: (255, 180, 80),
            bar_bg_color: (60, 40, 20),
            fit_background: false,
        }
    }

    pub fn cross_days(_game_root: &Path) -> Self {
        Self {
            theme_color: (100, 180, 140),
            bar_bg_color: (20, 40, 35),
            fit_background: false,
        }
    }

    pub fn school_days_2005() -> Self {
        Self {
            theme_color: (205, 98, 106),
            bar_bg_color: (64, 35, 43),
            fit_background: true,
        }
    }
}

/// Layout configuration
struct LoadingLayout;
impl LoadingLayout {
    const BAR_Y: i32 = 414;
    const BAR_HEIGHT: u32 = 130;
    const BAR_INNER_PADDING: i32 = 20;
    const BAR_PROGRESS_HEIGHT: u32 = 8;

    const TEXT_Y: i32 = 424;
    const TEXT_SIZE: u32 = 28;

    const PERCENTAGE_Y: i32 = 497;
    const PERCENTAGE_SIZE: u32 = 20;
}

/// Load PNG texture
fn load_png_texture<'a>(
    creator: &'a TextureCreator<WindowContext>,
    path: &Path,
) -> Result<Texture<'a>> {
    let file = fs::File::open(path)
        .with_context(|| format!("opening: {}", path.display()))?;
    let decoder = png::Decoder::new(BufReader::new(file));
    let mut reader = decoder.read_info()?;
    let mut data = vec![0; reader.output_buffer_size().context("buffer size")?];
    let info = reader.next_frame(&mut data)?;

    let rgba = match info.color_type {
        png::ColorType::Rgba => data[..info.buffer_size()].to_vec(),
        png::ColorType::Rgb => data[..info.buffer_size()]
            .chunks_exact(3)
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        png::ColorType::Grayscale => data[..info.buffer_size()]
            .iter()
            .flat_map(|&p| [p, p, p, 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => data[..info.buffer_size()]
            .chunks_exact(2)
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        png::ColorType::Indexed => anyhow::bail!("indexed PNG unsupported"),
    };

    let mut texture = creator.create_texture_streaming(
        PixelFormat::RGBA32,
        info.width,
        info.height,
    )?;
    texture.set_blend_mode(sdl3::render::BlendMode::Blend);
    texture.set_scale_mode(sdl3::render::ScaleMode::Linear);
    texture.update(None, &rgba, info.width as usize * 4)?;

    Ok(texture)
}

/// Draw text using font atlas (same as launcher)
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
            let glyph_x = (i % FONT_ATLAS_COLUMNS as usize) as i32 * FONT_GLYPH_SIZE;
            let glyph_y = (i / FONT_ATLAS_COLUMNS as usize) as i32 * FONT_GLYPH_SIZE;
            canvas.copy(
                font,
                Rect::new(glyph_x, glyph_y, FONT_GLYPH_SIZE as u32, FONT_GLYPH_SIZE as u32),
                Rect::new(x, y, size, size),
            )?;
            x += ((u32::from(text::ADVANCES[i]) * size + 16) / 32) as i32;
        } else {
            x += size as i32;
        }
    }
    Ok(())
}

/// Calculate text width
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

/// Draw progress bar
fn draw_progress_bar(
    canvas: &mut Canvas<Window>,
    progress: f32,
    theme_color: (u8, u8, u8),
    bg_color: (u8, u8, u8),
) -> Result<()> {
    let bar_x = LoadingLayout::BAR_INNER_PADDING;
    let bar_width = (SCREEN_WIDTH as i32 - 2 * LoadingLayout::BAR_INNER_PADDING) as u32;
    let bar_y = LoadingLayout::BAR_Y +
                62;

    // Background
    canvas.set_draw_color(sdl3::pixels::Color::RGB(bg_color.0, bg_color.1, bg_color.2));
    canvas.fill_rect(Rect::new(bar_x, bar_y, bar_width, LoadingLayout::BAR_PROGRESS_HEIGHT))?;

    // Progress fill
    let progress_width = (bar_width as f32 * progress.clamp(0.0, 1.0)) as u32;
    if progress_width > 0 {
        canvas.set_draw_color(sdl3::pixels::Color::RGB(theme_color.0, theme_color.1, theme_color.2));
        canvas.fill_rect(Rect::new(bar_x, bar_y, progress_width, LoadingLayout::BAR_PROGRESS_HEIGHT))?;
    }

    Ok(())
}

/// Loading screen with font support
pub struct LoadingScreen<'a> {
    progress: std::sync::Arc<std::sync::atomic::AtomicU32>,
    creator: &'a TextureCreator<WindowContext>,
    background: Option<Texture<'a>>,
    font: Option<Texture<'a>>,
    config: LoadingConfig,
    start_time: Instant,
}

impl<'a> LoadingScreen<'a> {
    /// Create new loading screen
    pub fn new(
        creator: &'a TextureCreator<WindowContext>,
        config: LoadingConfig,
    ) -> Result<Self> {
        // Load font atlas from app0:/
        let font_path = PathBuf::from("app0:/launcher/glyphs.png");
        let font = load_png_texture(creator, &font_path)
            .context("loading font atlas for loading screen")?;

        Ok(Self {
            progress: Default::default(),
            creator,
            background: None,
            font: Some(font),
            config,
            start_time: Instant::now(),
        })
    }

    /// Render loading screen
    pub fn render(&mut self, canvas: &mut Canvas<Window>, progress: f32) -> Result<()> {
        let Some(font) = self.font.as_ref() else { return Ok(()); };
        // Clear with dark background
        canvas.set_draw_color(sdl3::pixels::Color::RGB(15, 15, 20));
        canvas.clear();

        // Draw background
        if let Some(ref bg) = self.background {
            let mut dest = Rect::new(0, 0, SCREEN_WIDTH, SCREEN_HEIGHT);
            if self.config.fit_background {
                let size = bg.query();
                let scale = (SCREEN_WIDTH as f32 / size.width as f32)
                    .min(SCREEN_HEIGHT as f32 / size.height as f32);
                let w = (size.width as f32 * scale).round() as u32;
                let h = (size.height as f32 * scale).round() as u32;
                dest = Rect::new(((SCREEN_WIDTH - w) / 2) as i32, ((SCREEN_HEIGHT - h) / 2) as i32, w, h);
            }
            canvas.copy(bg, None, dest)?;

            // Semi-transparent overlay for text visibility
            canvas.set_draw_color(sdl3::pixels::Color::RGBA(0, 0, 0, 120));
            canvas.fill_rect(Rect::new(0, LoadingLayout::BAR_Y, SCREEN_WIDTH, LoadingLayout::BAR_HEIGHT))?;
        }

        // Animate dots (0-6)
        let elapsed_ms = self.start_time.elapsed().as_millis();
        let dot_count = ((elapsed_ms / 300) % 7) as usize;

        // Build loading text
        let loading_text = format!("LOADING{}", ".".repeat(dot_count));
        let text_w = text_width(&loading_text, LoadingLayout::TEXT_SIZE);
        let text_x = (SCREEN_WIDTH as i32 - text_w) / 2;

        // Draw "LOADING......"
        draw_text(
            canvas,
            font,
            &loading_text,
            text_x,
            LoadingLayout::TEXT_Y,
            LoadingLayout::TEXT_SIZE,
        )?;

        // Draw progress bar
        draw_progress_bar(
            canvas,
            progress,
            self.config.theme_color,
            self.config.bar_bg_color,
        )?;

        // Draw percentage if meaningful progress
        {
            let percentage_text = format!("{}%", (progress * 100.0) as u32);
            let perc_w = text_width(&percentage_text, LoadingLayout::PERCENTAGE_SIZE);
            let perc_x = (SCREEN_WIDTH as i32 - perc_w) / 2;

            draw_text(
                canvas,
                font,
                &percentage_text,
                perc_x,
                LoadingLayout::PERCENTAGE_Y,
                LoadingLayout::PERCENTAGE_SIZE,
            )?;
        }

        canvas.present();
        Ok(())
    }

    pub fn has_background(&self) -> bool { self.background.is_some() }

    pub fn use_progress(&mut self, progress: std::sync::Arc<std::sync::atomic::AtomicU32>) {
        self.progress = progress;
    }

    pub fn progress(&self) -> std::sync::Arc<std::sync::atomic::AtomicU32> {
        self.progress.clone()
    }

    /// Upload only on the rendering thread. Drop decoded CPU pixels immediately.
    pub fn set_background(&mut self, image: &days_ui::Image) -> Result<()> {
        let mut texture = self.creator.create_texture_streaming(PixelFormat::RGBA32, image.width, image.height)?;
        texture.set_scale_mode(sdl3::render::ScaleMode::Linear);
        texture.update(None, &image.rgba, image.width as usize * 4)?;
        self.background = Some(texture);
        Ok(())
    }

    /// Keep SDL/GXM on its owning thread while a bounded worker does CPU/I/O work.
    /// A percentage advances only after the supplied real task has completed.
    pub fn wait<T: Send, F: FnOnce() -> Result<T> + Send>(
        &mut self, canvas: &mut Canvas<Window>, events: &mut sdl3::EventPump,
        before: f32, after: f32, work: F,
    ) -> Result<T> {
        self.progress.store((before * 1000.0) as u32, std::sync::atomic::Ordering::Relaxed);
        std::thread::scope(|scope| {
            let worker = std::thread::Builder::new().name("game-boot".into())
                .stack_size(1024 * 1024).spawn_scoped(scope, work)?;
            let mut quit = false;
            while !worker.is_finished() {
                for event in events.poll_iter() {
                    if matches!(event, sdl3::event::Event::Quit { .. }) { quit = true; }
                }
                let completed = self.progress.load(std::sync::atomic::Ordering::Relaxed) as f32 / 1000.0;
                self.render(canvas, completed.clamp(before, after))?;
                std::thread::sleep(std::time::Duration::from_millis(16));
            }
            let result = worker.join().map_err(|_| anyhow::anyhow!("game loading worker panicked"))??;
            if quit { anyhow::bail!("game loading cancelled"); }
            self.render(canvas, after)?;
            log::info!("game loading completed: {}%", (after * 100.0).round() as u32);
            Ok(result)
        })
    }

    /// Release loading textures before the game starts using CDRAM.
    pub fn finish(&mut self, canvas: &mut Canvas<Window>) -> Result<()> {
        self.render(canvas, 1.0)?;
        self.background = None;
        self.font = None;
        Ok(())
    }
}
