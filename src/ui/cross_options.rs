//! Cross Days uses one 50-region Option page, not the later games' tabs.
use super::options::{Act, Dir, Display, DisplayRequest, Som, Step, Tab, WINDOW_MODE_SELECTABLE};
use crate::install::config::{Channel, Config, Flag};
use days_ui::{Atlas, Widget};

pub fn action(tab: Tab, widget: usize, display: Display) -> Act {
    if tab == Tab::SomCon {
        return match widget {
            0 => Act::SomDetect,
            1 => Act::SomRelease,
            2..=10 => Act::SomPort(widget - 2),
            12 => Act::SomTest(true),
            13 => Act::SomTest(false),
            14 => Act::Tab(Tab::Def),
            _ => Act::None,
        };
    }
    match widget {
        0..=5 => Act::StepVolume(
            [Channel::Bgm, Channel::Se, Channel::Voice][widget / 2],
            if widget % 2 == 0 {
                Step::Quieter
            } else {
                Step::Louder
            },
        ),
        6 | 7 => Act::SetFlag(Flag::MenVoice, widget == 6),
        8 | 9 => Act::SetFlag(Flag::Mute, widget == 8),
        10 if !display.wide => Act::Display(DisplayRequest::Wide),
        11 if display.wide => Act::Display(DisplayRequest::Normal),
        12 if WINDOW_MODE_SELECTABLE && display.full_screen => {
            Act::Display(DisplayRequest::Windowed)
        }
        13 if WINDOW_MODE_SELECTABLE && !display.full_screen => {
            Act::Display(DisplayRequest::FullScreen)
        }
        14 | 15 => Act::SetFlag(Flag::TextView, widget == 14),
        16 | 17 => Act::SetFlag(Flag::Skip, widget == 16),
        18 => Act::Tab(Tab::SomCon),
        19 => Act::Close,
        20..=49 => Act::SetVolume(
            [Channel::Bgm, Channel::Se, Channel::Voice][(widget - 20) / 10],
            ((widget - 20) % 10 + 1) as i32,
        ),
        _ => Act::None,
    }
}

pub fn enabled(tab: Tab, widget: usize, som: Som) -> bool {
    if tab != Tab::SomCon {
        return widget < 50;
    }
    match widget {
        0 | 1 | 14 => true,
        2..=10 | 12 | 13 => som.attached && som.enabled,
        _ => false,
    }
}

fn values(tab: Tab, config: &Config, display: Display, som: Som) -> Vec<usize> {
    if tab == Tab::SomCon {
        let mut out = vec![usize::from(!som.enabled)];
        if som.attached {
            out.push(som.port + 2);
        }
        if som.enabled {
            out.push(if som.testing { 12 } else { 13 });
        }
        return out;
    }
    vec![
        if config.flag(Flag::MenVoice) { 6 } else { 7 },
        if config.flag(Flag::Mute) { 8 } else { 9 },
        if display.wide { 10 } else { 11 },
        if display.full_screen { 13 } else { 12 },
        if config.flag(Flag::TextView) { 14 } else { 15 },
        if config.flag(Flag::Skip) { 16 } else { 17 },
    ]
}

pub fn sprites(
    atlas: &Atlas,
    tab: Tab,
    config: &Config,
    display: Display,
    som: Som,
) -> Vec<Widget> {
    let mut out = values(tab, config, display, som)
        .into_iter()
        .filter_map(|i| atlas.widgets.get(i).copied())
        .collect::<Vec<_>>();
    if tab != Tab::SomCon {
        for (row, channel) in [Channel::Bgm, Channel::Se, Channel::Voice]
            .into_iter()
            .enumerate()
        {
            // Each cell's source includes its gap, so use its own full record.
            for i in 0..config.volume(channel) as usize {
                if let Some(w) = atlas.widgets.get(20 + row * 10 + i) {
                    out.push(*w);
                }
            }
        }
    }
    out
}

pub fn extra(
    tab: Tab,
    widget: usize,
    config: &Config,
    display: Display,
    som: Som,
) -> Option<usize> {
    if !values(tab, config, display, som).contains(&widget) {
        return None;
    }
    if tab == Tab::SomCon {
        Some(widget)
    } else {
        widget.checked_sub(6).filter(|i| *i < 12)
    }
}

/// Controller navigation follows visual direction, using the actual DLL rectangles.
pub fn navigate(
    atlas: &Atlas,
    tab: Tab,
    current: Option<usize>,
    dir: Dir,
    som: Som,
) -> Option<usize> {
    let Some(current) = current else {
        return Some(if tab == Tab::SomCon { 14 } else { 19 });
    };
    let rect = atlas.widgets.get(current)?.dst;
    let center = |r: days_ui::Rect| {
        (
            r.x as i64 * 2 + r.width as i64,
            r.y as i64 * 2 + r.height as i64,
        )
    };
    let (x, y) = center(rect);
    atlas
        .widgets
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != current && enabled(tab, *i, som))
        .filter_map(|(i, w)| {
            let (nx, ny) = center(w.dst);
            let (along, across) = match dir {
                Dir::Left => (x - nx, ny - y),
                Dir::Right => (nx - x, ny - y),
                Dir::Up => (y - ny, nx - x),
                Dir::Down => (ny - y, nx - x),
            };
            (along > 0).then_some((i, along * along + across * across * 4))
        })
        .min_by_key(|(_, score)| *score)
        .map(|(i, _)| i)
        .or(Some(current))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_page_controls_do_not_dispatch_to_tabs() {
        assert!(matches!(
            action(Tab::Def, 0, Display::default()),
            Act::StepVolume(Channel::Bgm, Step::Quieter)
        ));
        assert!(matches!(
            action(Tab::Def, 19, Display::default()),
            Act::Close
        ));
        for (first, channel) in [(20, Channel::Bgm), (30, Channel::Se), (40, Channel::Voice)] {
            for level in 1..=10 {
                assert_eq!(
                    action(Tab::Def, first + level - 1, Display::default()),
                    Act::SetVolume(channel, level as i32)
                );
            }
        }
        assert!(matches!(
            action(Tab::Def, 18, Display::default()),
            Act::Tab(Tab::SomCon)
        ));
        assert!(matches!(
            action(Tab::SomCon, 14, Display::default()),
            Act::Tab(Tab::Def)
        ));
    }
}
