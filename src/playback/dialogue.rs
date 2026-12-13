//! Explicit dialogue navigation is a discontinuity, unlike a slow render tick.
use days_script::{Command, Event, Frame, Script};

pub fn next_frame(script: &Script, at: Frame) -> Option<Frame> {
    script.events.iter().find_map(|event| {
        (event.start > at && matches!(event.command, Command::PrintText { .. }))
            .then_some(event.start)
    })
}

/// The newest line owns a manual seek. Do not fall back to an older tail if
/// the newest line has ended, has no asset, or is disabled by MenVoice.
pub fn voice_at(script: &Script, at: Frame) -> Option<usize> {
    script
        .events
        .iter()
        .enumerate()
        .rev()
        .find(|(_, event)| event.start <= at && matches!(event.command, Command::PlayVoice { .. }))
        .filter(|(_, event)| event.is_active_at(at))
        .map(|(index, _)| index)
}

/// Keep normal statement dispatch for visuals/music. On an explicit seek,
/// replace all crossed dialogue with only the line active at the destination,
/// including when that line began before the previous playback tick.
pub fn due_events(
    script: &Script,
    after: Option<Frame>,
    target: Frame,
    manual: bool,
) -> impl Iterator<Item = &Event> {
    let voice = manual.then(|| voice_at(script, target)).flatten();
    script
        .events
        .iter()
        .enumerate()
        .filter_map(move |(index, event)| {
            let due = if manual && matches!(event.command, Command::PlayVoice { .. }) {
                Some(index) == voice
            } else {
                event.start <= target && after.is_none_or(|after| event.start > after)
            };
            due.then_some(event)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn script(body: &str) -> Script {
        Script::parse("school-days-seek", body.as_bytes()).unwrap()
    }
    fn voices(script: &Script, after: Option<Frame>, to: Frame, manual: bool) -> Vec<&str> {
        due_events(script, after, to, manual)
            .filter_map(|event| match &event.command {
                Command::PlayVoice { path, .. } => Some(path.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn right_selects_the_next_subtitle_instead_of_five_seconds() {
        let s = script("[PrintText]=00:00:00,A,one,00:01:00;\n[PrintText]=00:01:00,B,two,00:01:12;\n[PrintText]=00:01:12,C,three,00:03:00;\n[Next]=00:05:00;");
        assert_eq!(next_frame(&s, Frame(0)), Some(Frame(24)));
        assert_eq!(next_frame(&s, Frame(24)), Some(Frame(36)));
        assert_eq!(next_frame(&s, Frame(36)), None);
    }

    #[test]
    fn manual_skip_dispatches_only_destination_voice_and_keeps_music_commands() {
        let s = script("[PlayVoice]=00:00:00,old,0,a,00:06:00;\n[PlayBgm]=00:01:00,bgm,00:10:00;\n[PlayVoice]=00:02:00,crossed,0,b,00:07:00;\n[PlaySe]=00:03:00,1,op,00:10:00;\n[PlayVoice]=00:04:00,target,0,c,00:08:00;\n[Next]=00:10:00;");
        assert_eq!(voices(&s, Some(Frame(12)), Frame(96), true), ["target"]);
        let events: Vec<_> = due_events(&s, Some(Frame(12)), Frame(96), true).collect();
        assert!(events
            .iter()
            .any(|event| matches!(event.command, Command::PlayBgm { .. })));
        assert!(events
            .iter()
            .any(|event| matches!(event.command, Command::PlaySe { .. })));
        // A render stall/4x clock advance is not a manual skip.
        assert_eq!(
            voices(&s, Some(Frame(12)), Frame(96), false),
            ["crossed", "target"]
        );
    }

    #[test]
    fn a_sub_second_skip_still_cuts_the_old_line_and_repeated_seek_does_not_stack_it() {
        let s = script("[PlayVoice]=00:00:00,one,0,a,00:03:00;\n[PlayVoice]=00:00:12,two,0,b,00:03:00;\n[PlayVoice]=00:01:00,three,0,c,00:03:00;\n[Next]=00:04:00;");
        assert_eq!(voices(&s, Some(Frame(10)), Frame(12), true), ["two"]);
        assert_eq!(voices(&s, Some(Frame(12)), Frame(24), true), ["three"]);
        assert_eq!(voices(&s, Some(Frame(24)), Frame(25), true), ["three"]);
        assert!(voices(&s, Some(Frame(24)), Frame(25), false).is_empty());
    }

    #[test]
    fn expired_or_disabled_latest_line_never_resurrects_an_older_overlap() {
        let s = script("[PlayVoice]=00:00:00,old,0,a,00:10:00;\n[PlayVoice]=00:01:00,missing-male,1,b,00:02:00;\n[PrintText]=00:03:00,A,silent,00:04:00;\n[Next]=00:10:00;");
        assert_eq!(
            voices(&s, Some(Frame(1)), Frame(24), true),
            ["missing-male"]
        );
        assert!(voices(&s, Some(Frame(1)), Frame(72), true).is_empty());
        assert!(voices(&s, None, Frame(48), true).is_empty());
    }

    #[test]
    fn seek_into_a_line_redispatches_it_even_if_its_start_was_already_crossed() {
        let s = script("[PlayVoice]=00:01:00,target,0,a,00:04:00;\n[Next]=00:05:00;");
        assert_eq!(voices(&s, Some(Frame(48)), Frame(60), true), ["target"]);
        assert_eq!(voices(&s, None, Frame(30), true), ["target"]);
        assert!(voices(&s, Some(Frame(48)), Frame(60), false).is_empty());
    }
}
