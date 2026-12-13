//! Launcher settings and controller hints.

use anyhow::Result;
use sdl3::pixels::Color;
use sdl3::rect::Rect;
use sdl3::render::{Canvas, Texture};
use sdl3::video::Window;

pub fn draw_settings_header(
    canvas: &mut Canvas<Window>,
    font: &Texture<'_>,
    title: &str,
) -> Result<()> {
    super::panel(canvas, Rect::new(64, 69, 832, 1), (54, 69, 80, 255))?;
    super::draw_text(canvas, font, title, 64, 20, 36)?;
    super::draw_text(
        canvas,
        font,
        "DaysVita",
        896 - super::text_width("DaysVita", 20),
        31,
        20,
    )
}

pub fn draw_settings_group(
    canvas: &mut Canvas<Window>,
    font: &Texture<'_>,
    y: i32,
    name: &str,
) -> Result<()> {
    super::draw_text(canvas, font, name, 64, y, 18)
}

pub enum SettingValue {
    None,
    Volume(u8),
    Toggle(bool),
}

pub fn draw_settings_row(
    canvas: &mut Canvas<Window>,
    font: &Texture<'_>,
    y: i32,
    label: &str,
    value: SettingValue,
    selected: bool,
) -> Result<()> {
    let background = if selected {
        (32, 54, 64, 255)
    } else {
        (25, 32, 41, 255)
    };
    let row = Rect::new(64, y, 832, 52);
    super::panel(canvas, row, background)?;
    if selected {
        canvas.set_draw_color(Color::RGB(69, 121, 132));
        canvas.draw_rect(row)?;
        super::panel(canvas, Rect::new(64, y + 1, 4, 50), (109, 222, 203, 255))?;
    }
    super::draw_text(canvas, font, label, 84, y + 13, 24)?;
    let right = 872;
    let draw_value = |canvas: &mut Canvas<Window>, text: &str, edge| {
        super::draw_text(
            canvas,
            font,
            text,
            edge - super::text_width(text, 20),
            y + 15,
            20,
        )
    };
    match value {
        SettingValue::None => {}
        SettingValue::Volume(percent) => {
            let slider_x = 624;
            let slider_width = 172;
            let filled = slider_width * u32::from(percent.min(100)) / 100;
            super::panel(
                canvas,
                Rect::new(slider_x, y + 23, slider_width, 6),
                (12, 18, 24, 255),
            )?;
            if filled > 0 {
                super::panel(
                    canvas,
                    Rect::new(slider_x, y + 23, filled, 6),
                    (100, 202, 186, 255),
                )?;
            }
            draw_rounded_rect(
                canvas,
                Rect::new(slider_x + filled as i32 - 5, y + 19, 10, 14),
                4,
                Color::RGB(190, 241, 226),
            )?;
            draw_value(canvas, &format!("{percent}%"), right)?;
        }
        SettingValue::Toggle(on) => {
            let track = if on {
                Color::RGB(76, 175, 155)
            } else {
                Color::RGB(73, 83, 96)
            };
            draw_rounded_rect(canvas, Rect::new(right - 44, y + 15, 44, 22), 7, track)?;
            let thumb = if on { right - 19 } else { right - 41 };
            draw_rounded_rect(
                canvas,
                Rect::new(thumb, y + 18, 16, 16),
                7,
                Color::RGB(233, 244, 243),
            )?;
            draw_value(canvas, if on { "开启" } else { "关闭" }, right - 56)?;
        }
    }
    Ok(())
}

pub fn draw_control_help(
    canvas: &mut Canvas<Window>,
    font: &Texture<'_>,
    icons: &Texture<'_>,
) -> Result<()> {
    let sections: [(i32, &str, &[(&str, &str)]); 6] = [
        (
            64,
            "启动器",
            &[
                ("← →", "选择游戏"),
                ("×", "打开游戏页面"),
                ("△", "打开设置"),
                ("○", "退出启动器"),
            ],
        ),
        (
            64,
            "School Days 二级菜单",
            &[
                ("△", "切换 HQ 和原版"),
                ("×", "启动游戏"),
                ("○", "返回主界面"),
            ],
        ),
        (
            64,
            "设置",
            &[
                ("↑ ↓", "选择项目"),
                ("← →", "调节当前项目"),
                ("×", "确认"),
                ("○", "返回"),
            ],
        ),
        (
            488,
            "剧情播放",
            &[
                ("←", "后退 5 秒"),
                ("→", "跳到下一句"),
                ("×", "暂停或继续"),
                ("□", "跳到本段选项"),
                ("△", "切换自动播放"),
                ("L / R", "减速 / 加速"),
                ("SELECT", "打开游戏设置"),
                ("START", "退出游戏"),
            ],
        ),
        (
            488,
            "顶部工具栏",
            &[("↑ / ↓", "呼出 / 收起"), ("← →", "选择工具"), ("×", "确认")],
        ),
        (
            488,
            "剧情选项",
            &[("↑ ↓", "选择答案"), ("×", "确认答案")],
        ),
    ];
    let mut next_y = [82, 82];
    for (x, heading, rows) in sections {
        let y = &mut next_y[usize::from(x == 488)];
        super::draw_text(canvas, font, heading, x, *y, 18)?;
        *y += 24;
        for (keys, description) in rows {
            super::panel(canvas, Rect::new(x, *y, 408, 24), (25, 32, 41, 255))?;
            let mut key_x = x + 10;
            for key in keys.chars() {
                if let Some(icon) = button_icon_index(key).filter(|&index| index >= 4) {
                    canvas.copy(
                        icons,
                        Rect::new(icon as i32 * 48, 0, 48, 48),
                        Rect::new(key_x, *y + 2, 20, 20),
                    )?;
                    key_x += 22;
                } else {
                    let mut bytes = [0; 4];
                    let label = key.encode_utf8(&mut bytes);
                    super::draw_text(canvas, font, label, key_x, *y + 2, 20)?;
                    key_x += super::text_width(label, 20);
                }
            }
            super::draw_text(canvas, font, description, x + 105, *y + 3, 18)?;
            *y += 25;
        }
        *y += 6;
    }
    Ok(())
}

/// Draw information panel with enhanced styling
pub fn draw_info_panel(
    canvas: &mut Canvas<Window>,
    font: &Texture<'_>,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    title: &str,
    info_lines: &[String],
) -> Result<()> {
    super::panel(canvas, Rect::new(x, y, width, height), (20, 28, 36, 255))?;
    super::panel(canvas, Rect::new(x, y, width, 1), (54, 69, 80, 255))?;
    super::draw_text(canvas, font, title, x + 20, y + 8, 18)?;
    for (i, line) in info_lines.iter().enumerate().take(4) {
        let line_y = y + 32 + (i as i32 * 19);
        let space = width as i32 - 40;
        let text_size = 17;
        if super::text_width(line, text_size) <= space {
            super::draw_text(canvas, font, line, x + 20, line_y, text_size)?;
        } else {
            let mut truncated = line.clone();
            let limit = space - super::text_width("…", text_size);
            while super::text_width(&truncated, text_size) > limit {
                truncated.pop();
            }
            truncated.push('…');
            super::draw_text(canvas, font, &truncated, x + 20, line_y, text_size)?;
        }
    }

    Ok(())
}

/// Draw a rounded rectangle (approximation using filled rects)
fn draw_rounded_rect(
    canvas: &mut Canvas<Window>,
    rect: Rect,
    radius: i32,
    color: Color,
) -> Result<()> {
    canvas.set_draw_color(color);
    let radius = radius
        .max(0)
        .min((rect.width().min(rect.height()) / 2) as i32);
    if radius == 0 {
        canvas.fill_rect(rect)?;
        return Ok(());
    }
    canvas.fill_rect(Rect::new(
        rect.x(),
        rect.y() + radius,
        rect.width(),
        rect.height() - radius as u32 * 2,
    ))?;
    for offset in 0..radius {
        let dy = radius - offset;
        let inset = radius - ((radius * radius - dy * dy) as f64).sqrt().floor() as i32;
        let width = rect.width() as i32 - inset * 2;
        if width <= 0 {
            continue;
        }
        canvas.fill_rect(Rect::new(
            rect.x() + inset,
            rect.y() + offset,
            width as u32,
            1,
        ))?;
        canvas.fill_rect(Rect::new(
            rect.x() + inset,
            rect.y() + rect.height() as i32 - offset - 1,
            width as u32,
            1,
        ))?;
    }
    Ok(())
}

/// Draw button hints with enhanced styling (right-aligned, circular buttons)
pub fn draw_button_hints(
    canvas: &mut Canvas<Window>,
    font: &Texture<'_>,
    icons: &Texture<'_>,
    hints: &[(&str, &str)],
) -> Result<()> {
    let key_size = 28u32;
    let key_gap = 2i32;
    let label_gap = 8i32;
    let item_gap = 16i32;
    let text_size = 20u32;
    let y = 507i32;
    let key_width =
        |button: &str| button.chars().count() as i32 * (key_size as i32 + key_gap) - key_gap;
    let item_width = |button: &str, label: &str| {
        key_width(button) + label_gap + super::text_width(label, text_size)
    };
    let total_width = hints
        .iter()
        .map(|(button, label)| item_width(button, label))
        .sum::<i32>()
        + item_gap * hints.len().saturating_sub(1) as i32;
    let mut x = (960 - total_width - 28).max(12);

    for (button, label) in hints {
        let combo_width = key_width(button);
        for (index, symbol) in button.chars().enumerate() {
            let key_x = x + index as i32 * (key_size as i32 + key_gap);
            if let Some(icon) = button_icon_index(symbol) {
                canvas.copy(
                    icons,
                    Rect::new(icon as i32 * 48, 0, 48, 48),
                    Rect::new(key_x, y - 1, key_size, key_size),
                )?;
            } else {
                let key = Rect::new(key_x, y, key_size, key_size);
                draw_rounded_rect(canvas, key, 5, Color::RGBA(40, 60, 90, 200))?;
                let glyph = symbol.to_string();
                let glyph_width = super::text_width(&glyph, 18);
                super::draw_text(
                    canvas,
                    font,
                    &glyph,
                    key_x + (key_size as i32 - glyph_width) / 2,
                    y + 3,
                    18,
                )?;
            }
        }
        let label_x = x + combo_width + label_gap;
        super::draw_text(canvas, font, label, label_x, y + 3, text_size)?;
        x = label_x + super::text_width(label, text_size) + item_gap;
    }

    Ok(())
}

fn button_icon_index(symbol: char) -> Option<usize> {
    match symbol {
        '↑' => Some(0),
        '→' => Some(1),
        '↓' => Some(2),
        '←' => Some(3),
        '△' => Some(4),
        '○' => Some(5),
        '×' => Some(6),
        '□' => Some(7),
        _ => None,
    }
}

/// Format information lines from raw message
pub fn format_info_lines(message: &str) -> Vec<String> {
    let mut lines = Vec::new();

    for line in message.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        // Remove existing bullet points
        let cleaned = trimmed
            .trim_start_matches("• ")
            .trim_start_matches("- ")
            .trim_start_matches("* ");

        lines.push(cleaned.to_string());
    }

    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_info_lines() {
        let message = "待拆分：3 个文件\n每片最多：1024 MiB\n\n可用空间：2048 MiB";
        let lines = format_info_lines(message);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "待拆分：3 个文件");
    }
}
