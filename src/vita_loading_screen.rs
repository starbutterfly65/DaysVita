//! Game loading screen for PS Vita
//!
//! Displays a loading screen with:
//! - Random ending background from the game being loaded
//! - Colored progress bar at the bottom
//! - "LOADING......" text with animated dots
//! - Optional progress percentage display

use anyhow::{Context, Result};
use sdl3::pixels::PixelFormat;
use sdl3::rect::Rect;
use sdl3::render::{Canvas, Texture, TextureCreator};
use sdl3::video::{Window, WindowContext};
use std::fs;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::Instant;

const SCREEN_WIDTH: u32 = 960;
const SCREEN_HEIGHT: u32 = 544;

/// Loading screen configuration for each game
pub struct LoadingConfig {
    /// Game index (0=HQ, 1=Shiny, 2=Cross)
    pub game_index: usize,
    /// Directory containing ending backgrounds
    pub backgrounds_dir: PathBuf,
    /// Theme color (RGB) for the progress bar
    pub theme_color: (u8, u8, u8),
    /// Background color (RGB) for the progress bar background
    pub bar_bg_color: (u8, u8, u8),
}

impl LoadingConfig {
    /// Create loading config for School Days HQ
    pub fn school_days_hq(game_root: &Path) -> Self {
        Self {
            game_index: 0,
            backgrounds_dir: game_root.join("Packs/HQ/BG"),
            theme_color: (70, 140, 200),      // School Days blue
            bar_bg_color: (20, 40, 60),
        }
    }

    /// Create loading config for Shiny Days
    pub fn shiny_days(game_root: &Path) -> Self {
        Self {
            game_index: 1,
            backgrounds_dir: game_root.join("packs/shiny/bg"),
            theme_color: (255, 180, 80),      // Shiny Days warm orange
            bar_bg_color: (60, 40, 20),
        }
    }

    /// Create loading config for Cross Days
    pub fn cross_days(game_root: &Path) -> Self {
        Self {
            game_index: 2,
            backgrounds_dir: game_root.join("packs/cross/bg"),
            theme_color: (100, 180, 140),     // Cross Days teal/cyan
            bar_bg_color: (20, 40, 35),
        }
    }
}

/// Loading screen layout configuration
struct LoadingLayout;
impl LoadingLayout {
    const BAR_Y: i32 = 444;               // Progress bar Y position
    const BAR_HEIGHT: u32 = 60;           // Progress bar height
    const BAR_INNER_PADDING: i32 = 20;    // Padding inside the bar area
    const BAR_PROGRESS_HEIGHT: u32 = 8;   // Actual progress bar thickness

    const TEXT_Y: i32 = 454;              // "LOADING......" text Y position
    const TEXT_SIZE: u32 = 32;            // Text size
    const TEXT_SPACING: i32 = 18;         // Spacing between letters

    const PERCENTAGE_Y: i32 = 485;        // Progress percentage Y position
    const PERCENTAGE_SIZE: u32 = 20;      // Percentage text size
}

/// Loads a PNG texture from file
fn load_png_texture<'a>(
    creator: &'a TextureCreator<WindowContext>,
    path: &Path,
) -> Result<Texture<'a>> {
    let file = fs::File::open(path)
        .with_context(|| format!("opening loading screen image: {}", path.display()))?;
    let decoder = png::Decoder::new(BufReader::new(file));
    let mut reader = decoder.read_info().context("reading PNG info")?;
    let mut data = vec![0; reader.output_buffer_size().context("PNG buffer size")?];
    let info = reader.next_frame(&mut data).context("decoding PNG")?;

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
        png::ColorType::Indexed => anyhow::bail!("indexed PNG not supported"),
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

/// Select a random ending background from the game directory
fn select_random_background(config: &LoadingConfig) -> Option<PathBuf> {
    let bg_dir = &config.backgrounds_dir;
    if !bg_dir.is_dir() {
        log::warn!("Background directory not found: {}", bg_dir.display());
        return None;
    }

    // Find all PNG/JPG files in the backgrounds directory
    let mut backgrounds: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = fs::read_dir(bg_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(ext) = path.extension() {
                let ext = ext.to_string_lossy().to_lowercase();
                if ext == "png" || ext == "jpg" || ext == "jpeg" {
                    backgrounds.push(path);
                }
            }
        }
    }

    if backgrounds.is_empty() {
        log::warn!("No background images found in {}", bg_dir.display());
        return None;
    }

    // Use a simple pseudo-random selection based on current time
    let index = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as usize) % backgrounds.len();

    Some(backgrounds[index].clone())
}

/// Draw "LOADING" text with simple block rendering (no font atlas needed)
fn draw_loading_text(
    canvas: &mut Canvas<Window>,
    x: i32,
    y: i32,
    dot_count: usize,
    color: (u8, u8, u8),
) -> Result<()> {
    // For now, we'll draw simple rectangles as placeholder
    // In production, you'd use the font atlas from vita_launcher_text.rs

    let text = "LOADING";
    let dot_text = ".".repeat(dot_count);
    let full_text = format!("{}{}", text, dot_text);

    canvas.set_draw_color(sdl3::pixels::Color::RGB(color.0, color.1, color.2));

    // Simple block letter rendering (placeholder - should use actual font)
    let char_width = 20;
    let char_height = 28;
    for (i, _c) in full_text.chars().enumerate() {
        let char_x = x + (i as i32 * (char_width + 4));
        canvas.fill_rect(Rect::new(char_x, y, char_width as u32, char_height as u32))?;
    }

    Ok(())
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
                ((LoadingLayout::BAR_HEIGHT as i32 - LoadingLayout::BAR_PROGRESS_HEIGHT as i32) / 2);

    // Draw background bar
    canvas.set_draw_color(sdl3::pixels::Color::RGB(bg_color.0, bg_color.1, bg_color.2));
    canvas.fill_rect(Rect::new(
        bar_x,
        bar_y,
        bar_width,
        LoadingLayout::BAR_PROGRESS_HEIGHT,
    ))?;

    // Draw progress fill
    let progress_width = (bar_width as f32 * progress.clamp(0.0, 1.0)) as u32;
    if progress_width > 0 {
        canvas.set_draw_color(sdl3::pixels::Color::RGB(
            theme_color.0,
            theme_color.1,
            theme_color.2,
        ));
        canvas.fill_rect(Rect::new(
            bar_x,
            bar_y,
            progress_width,
            LoadingLayout::BAR_PROGRESS_HEIGHT,
        ))?;
    }

    Ok(())
}

/// Draw progress percentage text
fn draw_percentage(
    canvas: &mut Canvas<Window>,
    progress: f32,
    color: (u8, u8, u8),
) -> Result<()> {
    let percentage = (progress * 100.0) as u32;

    // Simple number rendering (placeholder)
    let text_x = (SCREEN_WIDTH / 2) as i32 - 30;
    let text_y = LoadingLayout::PERCENTAGE_Y;

    canvas.set_draw_color(sdl3::pixels::Color::RGB(color.0, color.1, color.2));

    // Draw percentage as simple blocks (placeholder)
    let char_width = 12;
    let char_height = 18;
    let percentage_text = format!("{}%", percentage);
    for (i, _c) in percentage_text.chars().enumerate() {
        let char_x = text_x + (i as i32 * (char_width + 2));
        canvas.fill_rect(Rect::new(
            char_x,
            text_y,
            char_width as u32,
            char_height as u32,
        ))?;
    }

    Ok(())
}

/// Loading screen state
pub struct LoadingScreen<'a> {
    background: Option<Texture<'a>>,
    config: LoadingConfig,
    start_time: Instant,
    last_progress: f32,
}

impl<'a> LoadingScreen<'a> {
    /// Create a new loading screen
    pub fn new(
        creator: &'a TextureCreator<WindowContext>,
        config: LoadingConfig,
    ) -> Result<Self> {
        // Try to load a random background
        let background = if let Some(bg_path) = select_random_background(&config) {
            log::info!("Loading screen background: {}", bg_path.display());
            match load_png_texture(creator, &bg_path) {
                Ok(tex) => Some(tex),
                Err(e) => {
                    log::warn!("Failed to load background: {:#}", e);
                    None
                }
            }
        } else {
            None
        };

        Ok(Self {
            background,
            config,
            start_time: Instant::now(),
            last_progress: 0.0,
        })
    }

    /// Render the loading screen with current progress
    pub fn render(
        &mut self,
        canvas: &mut Canvas<Window>,
        progress: f32,
    ) -> Result<()> {
        self.last_progress = progress;

        // Clear screen with dark background
        canvas.set_draw_color(sdl3::pixels::Color::RGB(15, 15, 20));
        canvas.clear();

        // Draw background image if available
        if let Some(ref bg) = self.background {
            canvas.copy(bg, None, Rect::new(0, 0, SCREEN_WIDTH, SCREEN_HEIGHT))?;

            // Draw semi-transparent overlay to ensure text is visible
            canvas.set_draw_color(sdl3::pixels::Color::RGBA(0, 0, 0, 100));
            canvas.fill_rect(Rect::new(
                0,
                LoadingLayout::BAR_Y,
                SCREEN_WIDTH,
                LoadingLayout::BAR_HEIGHT,
            ))?;
        }

        // Animate dots (cycle through 0-6 dots)
        let elapsed = self.start_time.elapsed().as_millis();
        let dot_count = ((elapsed / 300) % 7) as usize;

        // Draw "LOADING......" text
        let text_x = (SCREEN_WIDTH / 2) as i32 - 120;
        draw_loading_text(
            canvas,
            text_x,
            LoadingLayout::TEXT_Y,
            dot_count,
            (255, 255, 255),
        )?;

        // Draw progress bar
        draw_progress_bar(
            canvas,
            progress,
            self.config.theme_color,
            self.config.bar_bg_color,
        )?;

        // Draw percentage if progress is available
        if progress > 0.0 {
            draw_percentage(canvas, progress, (200, 200, 200))?;
        }

        canvas.present();
        Ok(())
    }

    /// Update and render (convenience method for loops without external progress)
    pub fn update_and_render(&mut self, canvas: &mut Canvas<Window>) -> Result<()> {
        // Use elapsed time to simulate progress if no real progress is available
        let elapsed_secs = self.start_time.elapsed().as_secs_f32();
        let simulated_progress = (elapsed_secs / 30.0).min(0.95); // Cap at 95%

        self.render(canvas, simulated_progress)
    }
}

/// Example usage in launcher integration:
///
/// ```rust,ignore
/// // Before calling run_with_canvas, show loading screen:
/// let config = LoadingConfig::school_days_hq(&game_root);
/// let mut loading_screen = LoadingScreen::new(&creator, config)?;
///
/// // Render loading screen in a loop while game loads:
/// loop {
///     loading_screen.update_and_render(&mut canvas)?;
///     std::thread::sleep(Duration::from_millis(16));
///
///     // Check if game is ready (in real implementation, this would be
///     // signaled from the loading thread)
///     if game_ready {
///         break;
///     }
/// }
/// ```
