//! Perspective projection for the two artwork flips in the School Days menu.

use std::f32::consts::TAU;
use std::time::Duration;

#[derive(Clone, Copy)]
pub(super) enum Axis {
    Horizontal,
    Vertical,
}

impl Axis {
    pub(super) fn duration(self) -> Duration {
        Duration::from_millis(match self {
            Self::Horizontal => 1500,
            Self::Vertical => 1400,
        })
    }
}

pub(super) struct Flip {
    turn: f32,
    toward_2005: bool,
}

impl Flip {
    const SWAP_AT: f32 = 0.75;

    pub(super) fn at(axis: Axis, elapsed: Duration, toward_2005: bool) -> Self {
        let progress = (elapsed.as_secs_f32() / axis.duration().as_secs_f32()).clamp(0.0, 1.0);
        Self {
            turn: progress * progress * (3.0 - 2.0 * progress),
            toward_2005,
        }
    }

    pub(super) fn shows_2005(&self) -> bool {
        // Each half-turn reads as one flip. Keep the starting art for
        // three quarter-turns and swap when the card is edge-on again.
        (self.turn >= Self::SWAP_AT) == self.toward_2005
    }

    pub(super) fn flat(&self) -> bool {
        self.turn == 0.0 || self.turn == 1.0
    }

    pub(super) fn project(&self, axis: Axis, x: f32, y: f32, w: f32, h: f32) -> [f32; 2] {
        let (sin, cos) = (self.turn * TAU).sin_cos();
        let (x, y, depth, extent) = match axis {
            Axis::Horizontal => (x, y * cos, -y * sin, h),
            Axis::Vertical => (x * cos, y, -x * sin, w),
        };
        let camera = extent * 2.6;
        let scale = camera / (camera - depth);
        [x * scale, y * scale]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_mirrors_the_first_image_before_switching_edge_on() {
        for axis in [Axis::Horizontal, Axis::Vertical] {
            let whole = axis.duration();
            let half = Flip::at(axis, whole / 2, true);
            assert!(!half.shows_2005());
            let [x, y] = half.project(axis, 20.0, 20.0, 100.0, 100.0);
            match axis {
                Axis::Horizontal => assert!(y < 0.0 && x > 0.0),
                Axis::Vertical => assert!(x < 0.0 && y > 0.0),
            }
            assert!(!Flip {
                turn: 0.749,
                toward_2005: true
            }
            .shows_2005());
            assert!(Flip {
                turn: 0.75,
                toward_2005: true
            }
            .shows_2005());
            assert!(Flip::at(axis, whole, true).shows_2005());
            assert!(Flip::at(axis, whole, true).flat());
        }
    }

    #[test]
    fn return_matches_the_forward_motion_and_swaps_only_at_the_second_edge() {
        for axis in [Axis::Horizontal, Axis::Vertical] {
            let mut edge_crossings = 0;
            let mut prior_direction = 1.0_f32;
            let mut prior_art = true;
            let mut swaps = 0;
            for ms in 0..=axis.duration().as_millis() as u64 {
                let time = Duration::from_millis(ms);
                let forward = Flip::at(axis, time, true);
                let returning = Flip::at(axis, time, false);
                let [x, y] = returning.project(axis, 50.0, 50.0, 100.0, 100.0);
                assert_eq!([x, y], forward.project(axis, 50.0, 50.0, 100.0, 100.0));
                let direction = match axis {
                    Axis::Horizontal => y.signum(),
                    Axis::Vertical => x.signum(),
                };
                if direction != prior_direction {
                    edge_crossings += 1;
                    prior_direction = direction;
                }
                let shows_2005 = returning.shows_2005();
                if shows_2005 != prior_art {
                    assert_eq!(edge_crossings, 2);
                    assert!(!shows_2005);
                    swaps += 1;
                    prior_art = shows_2005;
                }
            }
            assert_eq!(edge_crossings, 2);
            assert_eq!(swaps, 1);
            let end = Flip::at(axis, axis.duration(), false);
            assert!(!end.shows_2005());
            assert!(end.flat());
        }
    }
}
