//! Script audio owns [start, end) windows, including looping music.
use days_script::{Command, Frame, Script};

/// The latest command wins, even when it has expired: never revive an older
/// overlapping event just because its nominal end happens to be later.
pub fn bgm_at(script: &Script, at: Frame) -> Option<&str> {
    script
        .events
        .iter()
        .rev()
        .find_map(|event| {
            if event.start > at {
                return None;
            }
            match &event.command {
                Command::PlayBgm { path } => Some((event.end > at).then_some(path.as_str())),
                _ => None,
            }
        })
        .flatten()
}

/// At a natural boundary only a track whose event reaches that boundary can
/// be handed to the next script. The next script must also request it at zero.
pub fn bgm_reaches_end(script: &Script) -> bool {
    script.length.0 > 0
        && bgm_at(script, Frame(script.length.0 - 1)).is_some_and(|_| {
            script
                .events
                .iter()
                .rev()
                .find(|event| {
                    event.start < script.length && matches!(event.command, Command::PlayBgm { .. })
                })
                .is_some_and(|event| event.end >= script.length)
        })
}

pub fn se_active(script: &Script, slot: u8, at: Frame) -> bool {
    script
        .events
        .iter()
        .rev()
        .find(|event| {
            event.start <= at
                && match event.command {
                    Command::PlaySe { slot: s, .. } => s == slot,
                    Command::EndBgm { .. } => slot == 8,
                    _ => false,
                }
        })
        .is_some_and(|event| event.end > at)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn script(body: &str) -> Script {
        Script::parse("test", body.as_bytes()).unwrap()
    }
    #[test]
    fn bgm_expires_at_its_end_even_before_an_end_roll_or_without_a_movie() {
        let s = script(
            "[PlayBgm]=00:00:00,a,00:01:00;\n[EndRoll]=00:02:00,ed,00:04:00;\n[Next]=00:04:00;",
        );
        assert_eq!(bgm_at(&s, Frame(23)), Some("a"));
        assert_eq!(bgm_at(&s, Frame(24)), None);
        assert_eq!(bgm_at(&s, Frame(48)), None);
        assert!(!bgm_reaches_end(&s));
    }
    #[test]
    fn op_with_only_a_vocal_se_does_not_request_the_previous_bgm() {
        let s = script("[PlaySe]=00:00:00,1,vocal,00:10:00;\n[PlayMovie]=00:00:00,System/OP/video,0,00:10:00;\n[Next]=00:10:00;");
        assert_eq!(bgm_at(&s, Frame::ZERO), None);
        assert!(se_active(&s, 1, Frame(239)));
        assert!(!se_active(&s, 1, Frame(240)));
    }
    #[test]
    fn adjacent_same_track_can_continue_but_a_gap_or_delayed_start_cannot() {
        let s = script("[PlayBgm]=00:00:00,a,00:10:00;\n[Next]=00:10:00;");
        assert!(bgm_reaches_end(&s));
        assert_eq!(bgm_at(&s, Frame::ZERO), Some("a"));
        let delayed = script("[PlayBgm]=00:01:00,a,00:10:00;\n[Next]=00:10:00;");
        assert_eq!(bgm_at(&delayed, Frame::ZERO), None);
    }
    #[test]
    fn latest_command_replaces_an_older_overlapping_window_without_reviving_it() {
        let s = script("[PlayBgm]=00:00:00,a,00:10:00;\n[PlayBgm]=00:01:00,b,00:02:00;\n[PlaySe]=00:00:00,8,long,00:10:00;\n[EndBGM]=00:01:00,short,00:02:00;\n[Next]=00:10:00;");
        assert_eq!(bgm_at(&s, Frame(24)), Some("b"));
        assert_eq!(bgm_at(&s, Frame(48)), None);
        assert!(!bgm_reaches_end(&s));
        assert!(se_active(&s, 8, Frame(47)));
        assert!(!se_active(&s, 8, Frame(48)));
    }
}
