//! Settings menu for DaysEngine Vita launcher
//!
//! Combines tools and audio settings into a unified menu

use super::*;
use crate::vita_launcher_audio::{AudioManager, SoundEffect};
use crate::vita_launcher_ui_enhanced as ui_enhanced;
use anyhow::Result;
use sdl3::event::Event;
use sdl3::keyboard::Keycode;
use sdl3::rect::Rect;
use sdl3::render::{Canvas, Texture};
use sdl3::video::Window;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Settings menu categories
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Category {
    Audio,
    Tools,
}

/// Settings menu items
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuItem {
    // Audio settings
    BgmVolume,
    SfxVolume,
    BgmToggle,
    SfxToggle,

    // Tools
    GenerateKey,
    SplitFiles,
}

/// Settings menu state
struct SettingsMenu {
    category: Category,
    selected: usize,
    audio: Arc<Mutex<AudioManager>>,
    adjusting_volume: bool,  // 正在调整音量
}

impl SettingsMenu {
    fn new(audio: Arc<Mutex<AudioManager>>) -> Self {
        Self {
            category: Category::Audio,
            selected: 0,
            audio,
            adjusting_volume: false,
        }
    }

    fn items(&self) -> &'static [MenuItem] {
        match self.category {
            Category::Audio => &[
                MenuItem::BgmVolume,
                MenuItem::SfxVolume,
                MenuItem::BgmToggle,
                MenuItem::SfxToggle,
            ],
            Category::Tools => &[
                MenuItem::GenerateKey,
                MenuItem::SplitFiles,
            ],
        }
    }

    fn item_title(&self, item: MenuItem) -> &'static str {
        match item {
            MenuItem::BgmVolume => "背景音乐音量",
            MenuItem::SfxVolume => "音效音量",
            MenuItem::BgmToggle => "背景音乐",
            MenuItem::SfxToggle => "音效",
            MenuItem::GenerateKey => "Cross Days 生成密钥",
            MenuItem::SplitFiles => "大文件拆分",
        }
    }

    fn item_description(&self, item: MenuItem) -> String {
        match item {
            MenuItem::BgmVolume => {
                if let Ok(audio) = self.audio.lock() {
                    format!("调整背景音乐音量 ({}%)", audio.bgm_volume_percent())
                } else {
                    "调整背景音乐音量".to_string()
                }
            }
            MenuItem::SfxVolume => {
                if let Ok(audio) = self.audio.lock() {
                    format!("调整音效音量 ({}%)", audio.sfx_volume_percent())
                } else {
                    "调整音效音量".to_string()
                }
            }
            MenuItem::BgmToggle => {
                if let Ok(audio) = self.audio.lock() {
                    let settings = audio.get_settings();
                    format!("开关背景音乐 (当前: {})", if settings.bgm_enabled { "开启" } else { "关闭" })
                } else {
                    "开关背景音乐".to_string()
                }
            }
            MenuItem::SfxToggle => {
                if let Ok(audio) = self.audio.lock() {
                    let settings = audio.get_settings();
                    format!("开关音效 (当前: {})", if settings.sfx_enabled { "开启" } else { "关闭" })
                } else {
                    "开关音效".to_string()
                }
            }
            MenuItem::GenerateKey => "从游戏文件提取解密密钥".to_string(),
            MenuItem::SplitFiles => "将大文件拆分为 1GB 片段".to_string(),
        }
    }

    fn item_icon(&self, item: MenuItem) -> &'static str {
        match item {
            MenuItem::BgmVolume => "🎵",
            MenuItem::SfxVolume => "🔊",
            MenuItem::BgmToggle => "🎼",
            MenuItem::SfxToggle => "🔔",
            MenuItem::GenerateKey => "🔑",
            MenuItem::SplitFiles => "📦",
        }
    }
}

/// Draw volume slider
fn draw_volume_slider(
    canvas: &mut Canvas<Window>,
    font: &Texture<'_>,
    x: i32,
    y: i32,
    width: u32,
    percent: u8,
    active: bool,
) -> Result<()> {
    let bar_height = 12u32;

    // Background bar
    super::panel(
        canvas,
        Rect::new(x, y, width, bar_height),
        if active {
            (40, 80, 120, 200)
        } else {
            (30, 40, 60, 180)
        },
    )?;

    // Border
    canvas.set_draw_color(sdl3::pixels::Color::RGBA(
        if active { 90 } else { 60 },
        if active { 140 } else { 90 },
        if active { 200 } else { 130 },
        180,
    ));
    canvas.draw_rect(Rect::new(x, y, width, bar_height))?;

    // Fill bar
    let fill_width = (width as f32 * (percent as f32 / 100.0)) as u32;
    if fill_width > 0 {
        ui_enhanced::draw_gradient_rect(
            canvas,
            Rect::new(x + 2, y + 2, fill_width - 4, bar_height - 4),
            if active {
                (60, 120, 200, 255)
            } else {
                (50, 100, 160, 200)
            },
            if active {
                (90, 190, 255, 255)
            } else {
                (70, 140, 200, 200)
            },
        )?;
    }

    // Percentage text
    let percent_text = format!("{}%", percent);
    let text_x = x + width as i32 + 15;
    super::draw_text(canvas, font, &percent_text, text_x, y - 2, 18)?;

    // Adjustment hint (if active)
    if active {
        let hint = "[←] [→] 调整";
        let hint_x = x;
        super::draw_text(canvas, font, hint, hint_x, y + bar_height as i32 + 5, 14)?;
    }

    Ok(())
}

/// Draw category tabs
fn draw_category_tabs(
    canvas: &mut Canvas<Window>,
    font: &Texture<'_>,
    current: Category,
) -> Result<()> {
    let categories = [
        (Category::Audio, "音频设置", 200),
        (Category::Tools, "实用工具", 500),
    ];

    for (cat, name, x) in &categories {
        let selected = *cat == current;
        let y = 80i32;
        let width = 200u32;
        let height = 40u32;

        if selected {
            // Selected tab
            super::panel(
                canvas,
                Rect::new(*x, y, width, height),
                (40, 70, 120, 230),
            )?;

            canvas.set_draw_color(sdl3::pixels::Color::RGB(90, 190, 255));
            canvas.draw_rect(Rect::new(*x, y, width, height))?;
        } else {
            // Unselected tab
            super::panel(
                canvas,
                Rect::new(*x, y, width, height),
                (25, 40, 60, 180),
            )?;

            canvas.set_draw_color(sdl3::pixels::Color::RGBA(60, 90, 130, 100));
            canvas.draw_rect(Rect::new(*x, y, width, height))?;
        }

        // Tab text
        let text_x = *x + (width as i32 - super::text_width(name, 20)) / 2;
        super::draw_text(canvas, font, name, text_x, y + 10, 20)?;
    }

    Ok(())
}

/// Run settings menu
pub fn run_settings_menu(
    canvas: &mut Canvas<Window>,
    font: &Texture<'_>,
    events: &mut sdl3::EventPump,
    audio: Arc<Mutex<AudioManager>>,
    game: usize,
) -> Result<bool> {
    let mut menu = SettingsMenu::new(audio);
    let mut message = String::new();

    loop {
        // Event handling
        for event in events.poll_iter() {
            match event {
                Event::Quit { .. } => return Ok(true),

                Event::KeyDown { keycode: Some(Keycode::Escape), .. } |
                Event::GamepadButtonDown { button: sdl3::gamepad::Button::East, .. } => {
                    // Play back sound
                    if let Ok(audio) = menu.audio.lock() {
                        let _ = audio.play_sfx(SoundEffect::Back);
                    }
                    return Ok(false);
                }

                // Navigate up/down
                Event::KeyDown { keycode: Some(Keycode::Up), repeat: false, .. } |
                Event::GamepadButtonDown { button: sdl3::gamepad::Button::DPadUp, .. } => {
                    if menu.selected > 0 {
                        menu.selected -= 1;
                        menu.adjusting_volume = false;

                        if let Ok(audio) = menu.audio.lock() {
                            let _ = audio.play_sfx(SoundEffect::Navigate);
                        }
                    }
                }

                Event::KeyDown { keycode: Some(Keycode::Down), repeat: false, .. } |
                Event::GamepadButtonDown { button: sdl3::gamepad::Button::DPadDown, .. } => {
                    if menu.selected < menu.items().len() - 1 {
                        menu.selected += 1;
                        menu.adjusting_volume = false;

                        if let Ok(audio) = menu.audio.lock() {
                            let _ = audio.play_sfx(SoundEffect::Navigate);
                        }
                    }
                }

                // Switch category (L/R)
                Event::KeyDown { keycode: Some(Keycode::Q), .. } |
                Event::GamepadButtonDown { button: sdl3::gamepad::Button::LeftShoulder, .. } => {
                    menu.category = match menu.category {
                        Category::Audio => Category::Tools,
                        Category::Tools => Category::Audio,
                    };
                    menu.selected = 0;
                    menu.adjusting_volume = false;

                    if let Ok(audio) = menu.audio.lock() {
                        let _ = audio.play_sfx(SoundEffect::Navigate);
                    }
                }

                Event::KeyDown { keycode: Some(Keycode::E), .. } |
                Event::GamepadButtonDown { button: sdl3::gamepad::Button::RightShoulder, .. } => {
                    menu.category = match menu.category {
                        Category::Audio => Category::Tools,
                        Category::Tools => Category::Audio,
                    };
                    menu.selected = 0;
                    menu.adjusting_volume = false;

                    if let Ok(audio) = menu.audio.lock() {
                        let _ = audio.play_sfx(SoundEffect::Navigate);
                    }
                }

                // Adjust volume (left/right)
                Event::KeyDown { keycode: Some(Keycode::Left), .. } |
                Event::GamepadButtonDown { button: sdl3::gamepad::Button::DPadLeft, .. } => {
                    let item = menu.items()[menu.selected];
                    match item {
                        MenuItem::BgmVolume => {
                            if let Ok(audio) = menu.audio.lock() {
                                let current = audio.bgm_volume_percent();
                                let new_vol = current.saturating_sub(5);
                                let _ = audio.set_bgm_volume_percent(new_vol);
                                menu.adjusting_volume = true;
                            }
                        }
                        MenuItem::SfxVolume => {
                            if let Ok(audio) = menu.audio.lock() {
                                let current = audio.sfx_volume_percent();
                                let new_vol = current.saturating_sub(5);
                                let _ = audio.set_sfx_volume_percent(new_vol);
                                let _ = audio.play_sfx(SoundEffect::Navigate);
                                menu.adjusting_volume = true;
                            }
                        }
                        _ => {}
                    }
                }

                Event::KeyDown { keycode: Some(Keycode::Right), .. } |
                Event::GamepadButtonDown { button: sdl3::gamepad::Button::DPadRight, .. } => {
                    let item = menu.items()[menu.selected];
                    match item {
                        MenuItem::BgmVolume => {
                            if let Ok(audio) = menu.audio.lock() {
                                let current = audio.bgm_volume_percent();
                                let new_vol = (current + 5).min(100);
                                let _ = audio.set_bgm_volume_percent(new_vol);
                                menu.adjusting_volume = true;
                            }
                        }
                        MenuItem::SfxVolume => {
                            if let Ok(audio) = menu.audio.lock() {
                                let current = audio.sfx_volume_percent();
                                let new_vol = (current + 5).min(100);
                                let _ = audio.set_sfx_volume_percent(new_vol);
                                let _ = audio.play_sfx(SoundEffect::Navigate);
                                menu.adjusting_volume = true;
                            }
                        }
                        _ => {}
                    }
                }

                // Confirm action
                Event::KeyDown { keycode: Some(Keycode::Return), .. } |
                Event::GamepadButtonDown { button: sdl3::gamepad::Button::South, .. } => {
                    let item = menu.items()[menu.selected];

                    if let Ok(audio) = menu.audio.lock() {
                        let _ = audio.play_sfx(SoundEffect::Confirm);
                    }

                    match item {
                        MenuItem::BgmToggle => {
                            if let Ok(audio) = menu.audio.lock() {
                                let _ = audio.toggle_bgm();
                            }
                        }
                        MenuItem::SfxToggle => {
                            if let Ok(audio) = menu.audio.lock() {
                                let _ = audio.toggle_sfx();
                            }
                        }
                        MenuItem::GenerateKey => {
                            message = "Cross Days 密钥生成功能\n请在主工具菜单中使用".to_string();
                        }
                        MenuItem::SplitFiles => {
                            message = "大文件拆分功能\n请在主工具菜单中使用".to_string();
                        }
                        _ => {}
                    }
                }

                _ => {}
            }
        }

        // Render
        canvas.set_draw_color(sdl3::pixels::Color::RGB(15, 20, 30));
        canvas.clear();

        // Header
        ui_enhanced::draw_enhanced_header(canvas, font, GAMES[game].name)?;

        // Category tabs
        draw_category_tabs(canvas, font, menu.category)?;

        // Menu items
        let items = menu.items();
        for (i, item) in items.iter().enumerate() {
            let y = 140 + (i as i32 * 90);
            let selected = i == menu.selected;

            ui_enhanced::draw_option_card(
                canvas,
                font,
                70,
                y,
                820,
                60,
                menu.item_icon(*item),
                menu.item_title(*item),
                &menu.item_description(*item),
                selected,
            )?;

            // Draw volume sliders
            match item {
                MenuItem::BgmVolume | MenuItem::SfxVolume => {
                    if let Ok(audio) = menu.audio.lock() {
                        let percent = match item {
                            MenuItem::BgmVolume => audio.bgm_volume_percent(),
                            MenuItem::SfxVolume => audio.sfx_volume_percent(),
                            _ => 0,
                        };

                        draw_volume_slider(
                            canvas,
                            font,
                            150,
                            y + 65,
                            600,
                            percent,
                            selected && menu.adjusting_volume,
                        )?;
                    }
                }
                _ => {}
            }
        }

        // Message area
        if !message.is_empty() {
            ui_enhanced::draw_info_panel(
                canvas,
                font,
                60,
                420,
                840,
                60,
                "ℹ️ 提示",
                &[message.clone()],
            )?;
        }

        // Button hints
        let hints = [
            ("↑↓", "选择"),
            ("L/R", "切换分类"),
            ("×", "确认"),
            ("○", "返回"),
        ];
        ui_enhanced::draw_button_hints(canvas, font, &hints)?;

        canvas.present();
        std::thread::sleep(Duration::from_millis(16));
    }
}
