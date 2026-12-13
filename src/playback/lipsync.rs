//! Lip sync: mouth overlays patched into a still background.
//!
//! When a `[PlayVoice]` statement names a speaker tag, the engine looks beside
//! the current background for three small PNGs and flaps the character's mouth
//! with them for as long as the clip is audible. The art lives in the `EventNN`
//! packs next to the background frame it belongs to:
//!
//! ```text
//! Event00/00-00/00-00-A02/00-00-A02-001B.PNG        the background
//! Event00/00-00/00-00-A02/00-00-A02-001BMAK.A.PNG   Makoto's mouth, closed
//! Event00/00-00/00-00-A02/00-00-A02-001BMAK.B.PNG
//! Event00/00-00/00-00-A02/00-00-A02-001BMAK.C.PNG
//! ```
//!
//! Everything here was recovered from `SCHOOLDAYS HQ.exe`. The background is a
//! `FILMOBJ::ImageChar` (vftable `0x004d535c`, constructed at `FUN_00443900`),
//! and the pieces are:
//!
//! * `FUN_00438de0` — the statement dispatcher. Its `[PlayVoice]` arm hands the
//!   current `BGS<n>` object the statement's speaker tag through vtable slot
//!   `+0x90`; its `[CreateBG]` arm walks the live voice list and hands the new
//!   background every tag already speaking, which is why a background change
//!   mid-line picks the mouth up again.
//! * `FUN_004453e0` (slot `+0x90`) — loads the three images for one tag. The
//!   path is the background's own path with the tag appended, then `.A`, `.B`
//!   or `.C`, then `.png` (`FUN_00444f70`, literals at `0x004d5268`,
//!   `0x004d5270`, `0x004d5278`). All three must load or the tag goes into a
//!   per-background reject set and that speaker simply never flaps here.
//! * `FUN_00445240` — derives the patch rectangle from the first image's alpha.
//! * `FUN_00444b80` — copies that rectangle straight into the background's
//!   surface. It is a `memcpy`, not an alpha blend; the shipped overlays have
//!   binary alpha and a solid opaque rectangle, so the two agree.
//! * `FUN_00444cf0` — the per-frame cadence, called from the object's update
//!   (`FUN_00443e30`).
//!
//! The tag is appended to the path exactly as the script spells it (lowercase);
//! the packs store the names uppercase, and pack lookups are case-insensitive.
//!
//! Only still backgrounds are handled. `FILMOBJ::MovieChar` carries the same
//! ten lip-sync slots at `+0xe4` (`FUN_0044a2c0`), but no `MovieNN` pack in the
//! retail install contains a single `.A`/`.B`/`.C` overlay, so nothing can
//! drive it.

use crate::install::vfs::Vfs;
use crate::media::AudioBuffer;
use anyhow::{Context, Result};
use days_script::Frame;

/// Canvas the retail engine scans for the patch rectangle, from the loop bounds
/// in `FUN_00445240`. Overlays that are not this size are rejected rather than
/// scanned with the wrong stride.
pub const CANVAS: (usize, usize) = (800, 452);

/// Filename pieces for the three mouth images, in the order `FUN_00444f70`
/// indexes them.
const SUFFIXES: [&str; 3] = [".A", ".B", ".C"];

/// One speaker's three mouth images for one background, cropped to the patch
/// rectangle.
pub struct Mouth {
    /// Patch rectangle on the 800x452 background.
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
    /// `width * height * 4` RGBA bytes each, in `.A`, `.B`, `.C` order.
    pub images: [Vec<u8>; 3],
}

impl Mouth {
    /// Loads the authored mouth set for `tag`, with corrections for identified
    /// retail assets. An incomplete set has no animation.
    pub fn load(
        vfs: &Vfs,
        background: &str,
        size: (u32, u32),
        rgba: &[u8],
        tag: &str,
    ) -> Result<Option<Mouth>> {
        if size != (CANVAS.0 as u32, CANVAS.1 as u32) || rgba.len() != CANVAS.0 * CANVAS.1 * 4 {
            return Ok(None);
        }
        let stem = format!("{background}{tag}");
        let first_path = format!("{stem}{}", SUFFIXES[0]);
        let Some(first) = read_overlay(vfs, &first_path)? else {
            return Ok(None);
        };
        let Some((x, y, width, height)) = patch_rect(&first) else {
            log::warn!("{stem}.A is fully transparent; no mouth to patch");
            return Ok(None);
        };
        if x + width > CANVAS.0 || y + height > CANVAS.1 {
            anyhow::bail!("mouth rectangle for {stem} exceeds the overlay canvas");
        }

        // Crop each canvas as it arrives. Keeping all three 800x452 RGBA
        // images alive until after cropping needlessly doubled the peak.
        let a = crop(&first, x, y, width, height);
        drop(first);
        let mut images = [a, Vec::new(), Vec::new()];
        for (slot, suffix) in SUFFIXES.iter().enumerate().skip(1) {
            let path = format!("{stem}{suffix}");
            let Some(image) = read_overlay(vfs, &path)? else {
                return Ok(None);
            };
            images[slot] = crop(&image, x, y, width, height);
        }
        let mut mouth = Mouth {
            x,
            y,
            width,
            height,
            images,
        };
        Ok(correct_retail_mouth(background, tag, rgba, &mut mouth).then_some(mouth))
    }

    /// The rectangle to draw for mouth image `index`.
    pub fn image(&self, index: usize) -> &[u8] {
        &self.images[index % 3]
    }
}

/// Reads one overlay PNG as full-canvas RGBA, or `None` if it is not there.
fn read_overlay(vfs: &Vfs, path: &str) -> Result<Option<Vec<u8>>> {
    let Ok(bytes) = vfs.read_path_as(path, "png") else {
        return Ok(None);
    };
    let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
        .read_info()
        .with_context(|| format!("reading PNG header of {path}"))?;
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap_or(0)];
    let info = reader
        .next_frame(&mut buf)
        .with_context(|| format!("decoding {path}"))?;
    if info.color_type != png::ColorType::Rgba {
        anyhow::bail!("overlay {path} is {:?}, not RGBA", info.color_type);
    }
    if (info.width as usize, info.height as usize) != CANVAS {
        anyhow::bail!(
            "overlay {path} is {}x{}, not {}x{}",
            info.width,
            info.height,
            CANVAS.0,
            CANVAS.1
        );
    }
    buf.truncate(info.buffer_size());
    Ok(Some(buf))
}

/// Finds the rectangle the engine patches, from `FUN_00445240`.
///
/// It is not a bounding box of every opaque pixel. The scan takes the first
/// opaque pixel in raster order as the corner, counts the opaque pixels on that
/// row for the width, and counts how far column `x` stays opaque for the
/// height — then stops looking. That is only the same thing because the shipped
/// overlays are a solid opaque rectangle on a fully transparent canvas, which
/// is also what makes the engine's straight `memcpy` of the region correct.
fn patch_rect(rgba: &[u8]) -> Option<(usize, usize, usize, usize)> {
    let (canvas_w, canvas_h) = CANVAS;
    let alpha = |x: usize, y: usize| rgba[(y * canvas_w + x) * 4 + 3];

    let (mut x, mut y) = (0, 0);
    let (mut width, mut height) = (0, 0);
    let (mut found_corner, mut row_done, mut column_started) = (false, false, false);

    for row in 0..canvas_h {
        if !row_done {
            for col in 0..canvas_w {
                if alpha(col, row) == 0 {
                    if found_corner {
                        row_done = true;
                    }
                } else {
                    if !found_corner {
                        (x, y) = (col, row);
                        found_corner = true;
                    }
                    width += 1;
                }
            }
        }
        if alpha(x, row) == 0 {
            if column_started {
                break;
            }
        } else {
            height += 1;
            column_started = true;
        }
    }

    found_corner.then_some((x, y, width, height))
}

/// Cuts the patch rectangle out of a full-canvas overlay.
fn crop(rgba: &[u8], x: usize, y: usize, width: usize, height: usize) -> Vec<u8> {
    let stride = CANVAS.0 * 4;
    let mut out = Vec::with_capacity(width * height * 4);
    for row in y..y + height {
        let start = row * stride + x * 4;
        out.extend_from_slice(&rgba[start..start + width * 4]);
    }
    out
}

fn correct_retail_mouth(
    path: &str,
    tag: &str,
    background: &[u8],
    mouth: &mut Mouth,
) -> bool {
    if !tag.eq_ignore_ascii_case("mak") {
        return true;
    }
    let path = path.replace('\\', "/").to_ascii_lowercase();
    let (rect, checksums, destination) = match path.as_str() {
        "event03/03-sb/03-sb-c02/03-sb-c02-003" => (
            (468, 161, 74, 59),
            [0x21fb14ef, 0xaab73ed5, 0x6d98373e, 0x45a0e451],
            None,
        ),
        "event05/05-kb/05-kb-f03/05-kb-f03-003" => (
            (146, 293, 66, 43),
            [0x35e050d6, 0x738a72d2, 0x0b5517e6, 0x743e09b3],
            None,
        ),
        "event05/05-kb/05-kb-e00/05-kb-e00-018" => (
            (620, 58, 65, 45),
            [0x677b2f1f, 0x97ae52c5, 0xa8a2ccad, 0x375f67e0],
            None,
        ),
        "event04/04-se/04-se-d02/04-se-d02-001f" => (
            (436, 210, 49, 38),
            [0xa4656c1e, 0xa4ed2099, 0xb004d5a8, 0x6f74e68a],
            Some((636, 210)),
        ),
        _ => return true,
    };
    let (x, y, width, height) = rect;
    if (mouth.x, mouth.y, mouth.width, mouth.height) != rect
        || crc32fast::hash(&crop(background, x, y, width, height)) != checksums[0]
        || !mouth
            .images
            .iter()
            .zip(&checksums[1..])
            .all(|(image, &checksum)| crc32fast::hash(image) == checksum)
    {
        return true;
    }
    let Some((draw_x, draw_y)) = destination else {
        log::debug!("ignoring mis-authored retail mouth {path}{tag}");
        return false;
    };
    if crop(background, draw_x, draw_y, width, height) == mouth.images[0] {
        (mouth.x, mouth.y) = (draw_x, draw_y);
    }
    true
}

/// Writes mouth patches into a copy of a background surface.
///
/// `FUN_00444b80` copies the patch rectangle straight into the background
/// object's own surface — a `memcpy`, not an alpha blend — and does it before
/// anything composites or scales that surface. Both halves of that matter:
///
/// * **A copy, not a blend.** The shipped overlays have binary alpha and a
///   solid opaque rectangle, so for them the two agree; doing what the engine
///   does means they agree for anything else the packs hold too.
/// * **Before the scale.** The patch and the face around it then go through one
///   filter on one grid. Scaling them separately and placing the smaller one by
///   arithmetic gives the patch a grid of its own, which is a fraction of a
///   pixel out at 1:1 and a visible step at anything larger.
///
/// Returns `None` when there is nothing to patch, so the caller can keep using
/// the surface it already has. A patch that would fall outside `size` is
/// clipped rather than dropped: only the rows and columns that land are
/// written.
pub fn compose_mouths(
    rgba: &[u8],
    size: (u32, u32),
    mouths: &[(&Mouth, usize)],
) -> Option<Vec<u8>> {
    if mouths.is_empty() {
        return None;
    }
    let (width, height) = (size.0 as usize, size.1 as usize);
    if rgba.len() != width * height * 4 {
        log::warn!("background is not {width}x{height}; the mouths are left off it");
        return None;
    }
    let mut out = rgba.to_vec();
    let stride = width * 4;
    for (mouth, index) in mouths {
        let image = mouth.image(*index);
        let columns = mouth.width.min(width.saturating_sub(mouth.x));
        for row in 0..mouth.height.min(height.saturating_sub(mouth.y)) {
            let from = row * mouth.width * 4;
            let to = (mouth.y + row) * stride + mouth.x * 4;
            out[to..to + columns * 4].copy_from_slice(&image[from..from + columns * 4]);
        }
    }
    Some(out)
}

/// Per-frame "is this clip making a sound" flags for one voice line.
///
/// The retail engine builds this while the clip decodes (`FUN_0041ba90`): it
/// appends one flag per tick, taking a single 16-bit sample and calling it
/// silent when it lies in `-59..=60`. The flag is then looked up by the elapsed
/// frame count, converted to 100ns units with `FUN_00428140` — whose divisor
/// `DAT_0050c468` is the engine-wide 24 fps, written once at `0x0044a623` and
/// also what the `MM:SS:FF` parser multiplies by.
///
/// **Which sample the retail build tests is not reproducible.** The index it
/// computes is relative to the decoder's current packet
/// (`packet_bytes * n / 23 - consumed_samples`), so it depends on how the
/// shipped Ogg reader happens to chunk the stream. We sample at the frame's own
/// position instead, and keep the threshold, which is what decides the result
/// for anything but a sample or two around an edge.
pub struct Envelope {
    voiced: Vec<bool>,
}

/// Silence window on a 16-bit sample, from the comparisons in `FUN_0041ba90`.
const SILENT_MIN: i32 = -59;
const SILENT_MAX: i32 = 60;

impl Envelope {
    /// Samples `audio` once per 24 fps frame, end to end — so a clip still
    /// being decoded is waited for first.
    pub fn from_audio(audio: &AudioBuffer) -> Envelope {
        audio.wait();
        Self::from_available(audio)
    }

    /// Starts from published PCM only; never waits for the decoder worker.
    pub fn from_available(audio: &AudioBuffer) -> Envelope {
        let mut envelope = Envelope { voiced: Vec::new() };
        envelope.update_available(audio);
        envelope
    }

    /// Appends newly decoded ticks. Returns true once the clip is complete.
    pub fn update_available(&mut self, audio: &AudioBuffer) -> bool {
        let audio = audio.snapshot();
        let rate = f64::from(crate::media::SAMPLE_RATE);
        let total = audio.frames();
        let ticks = (total as f64 / rate * f64::from(FPS)).ceil() as usize;
        for n in self.voiced.len()..ticks {
            let at = (n as f64 * rate / f64::from(FPS)).round() as usize;
            if at >= total && !audio.is_complete() {
                // A rounded index at the frontier may arrive next time.
                break;
            }
            let voiced = if at < total {
                let sample = audio.sample(at * AudioBuffer::CHANNELS);
                let pcm = (sample.clamp(-1.0, 1.0) * 32768.0) as i32;
                !(SILENT_MIN..=SILENT_MAX).contains(&pcm)
            } else {
                false
            };
            self.voiced.push(voiced);
        }
        audio.is_complete()
    }

    /// Whether the clip is audible `elapsed` frames after it started.
    ///
    /// Past the end of the clip this is false, matching the retail lookup:
    /// `FUN_0041a830` walks the flag list for an exact timestamp match and
    /// returns zero when it runs off the end.
    pub fn voiced(&self, elapsed: u32) -> bool {
        self.voiced.get(elapsed as usize).copied().unwrap_or(false)
    }
}

/// The engine's frame rate, and the rate the envelope is sampled at.
pub const FPS: u32 = 24;

#[cfg(test)]
mod progressive_envelope_tests {
    use super::*;

    #[test]
    fn pending_pcm_does_not_wait_and_appended_ticks_match_whole_clip() {
        let step = crate::media::SAMPLE_RATE as usize / FPS as usize;
        let samples: Vec<i16> = (0..step * 7 * AudioBuffer::CHANNELS)
            .map(|i| if (i / AudioBuffer::CHANNELS / step) % 2 == 0 { 1000 } else { 0 })
            .collect();
        let split = step * 2 * AudioBuffer::CHANNELS;
        let audio = AudioBuffer::pending(samples[..split].to_vec());
        let mut envelope = Envelope::from_available(&audio);
        assert_eq!(envelope.voiced.len(), 2);
        assert!(!envelope.update_available(&audio));
        audio.publish(samples[split..split * 2].to_vec());
        assert!(!envelope.update_available(&audio));
        assert_eq!(envelope.voiced.len(), 4);
        audio.arrive(samples[split * 2..].to_vec());
        assert!(envelope.update_available(&audio));
        let whole = AudioBuffer::complete(samples.iter().map(|&s| f32::from(s) / 32768.0).collect());
        let expected = Envelope::from_audio(&whole);
        assert_eq!(envelope.voiced, expected.voiced);
        let count = envelope.voiced.len();
        assert!(envelope.update_available(&audio));
        assert_eq!(envelope.voiced.len(), count);
    }

    #[test]
    fn empty_pending_clip_can_receive_its_first_tick_later() {
        let audio = AudioBuffer::pending(Vec::new());
        let mut envelope = Envelope::from_available(&audio);
        assert!(!envelope.voiced(0));
        audio.arrive(vec![1000, 1000]);
        assert!(envelope.update_available(&audio));
        assert!(envelope.voiced(0));
        assert!(!envelope.voiced(1));
    }
}

/// Which mouth image is showing at `at` for a line that started at `start`.
///
/// From `FUN_00444cf0`. A phase counter steps on every frame whose number is
/// divisible by three — so the mouth changes at 8 Hz, phase-locked to the
/// engine clock rather than to the line — and the image is that counter modulo
/// three. The counter only steps while the clip is audible, with one exception:
/// once it has left image `.A` it keeps stepping through silence until it comes
/// back round to `.A`, so the mouth always closes rather than freezing open.
pub fn image_index(envelope: &Envelope, start: Frame, still_start: Frame, at: Frame) -> Option<usize> {
    let mut phase = 0usize;
    let bound = start.0.max(still_start.0);
    let first_tick = bound.saturating_add((3 - bound % 3) % 3);
    for frame in (first_tick..=at.0).step_by(3) {
        if envelope.voiced(frame - start.0) || !phase.is_multiple_of(3) {
            phase += 1;
        }
    }
    (phase != 0).then_some(phase % 3)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a canvas with one solid opaque rectangle on it.
    fn canvas_with(x: usize, y: usize, w: usize, h: usize) -> Vec<u8> {
        let (cw, ch) = CANVAS;
        let mut rgba = vec![0u8; cw * ch * 4];
        for row in y..y + h {
            for col in x..x + w {
                rgba[(row * cw + col) * 4 + 3] = 255;
            }
        }
        rgba
    }

    #[test]
    fn patch_rect_finds_a_solid_rectangle() {
        assert_eq!(
            patch_rect(&canvas_with(392, 160, 48, 43)),
            Some((392, 160, 48, 43))
        );
    }

    #[test]
    fn a_replacement_asset_at_a_corrected_path_keeps_its_authored_position() {
        let path = "event05/05-kb/05-kb-e00/05-kb-e00-018";
        let background = vec![0; CANVAS.0 * CANVAS.1 * 4];
        let mut mouth = mouth_at(620, 58, 65, 45, [[255; 4]; 3]);
        assert!(correct_retail_mouth(path, "mak", &background, &mut mouth));
        assert_eq!((mouth.x, mouth.y), (620, 58));
    }

    /// Builds a `Mouth` directly, standing in for one loaded off the packs.
    fn mouth_at(x: usize, y: usize, w: usize, h: usize, colours: [[u8; 4]; 3]) -> Mouth {
        let fill = |c: [u8; 4]| c.iter().copied().cycle().take(w * h * 4).collect();
        Mouth {
            x,
            y,
            width: w,
            height: h,
            images: [fill(colours[0]), fill(colours[1]), fill(colours[2])],
        }
    }

    /// The patch is copied, not blended, and it lands on exactly the rectangle
    /// the scan found — every pixel inside it is the overlay's and every pixel
    /// outside is the background's.
    #[test]
    fn a_mouth_is_copied_onto_its_own_rectangle() {
        let (w, h) = (40usize, 20usize);
        let background: Vec<u8> = [1u8, 2, 3, 255]
            .iter()
            .copied()
            .cycle()
            .take(w * h * 4)
            .collect();
        let mouth = mouth_at(5, 4, 6, 3, [[9, 9, 9, 255], [8, 8, 8, 255], [7, 7, 7, 255]]);
        let out = compose_mouths(&background, (w as u32, h as u32), &[(&mouth, 1)])
            .expect("a mouth to patch");
        for y in 0..h {
            for x in 0..w {
                let px = &out[(y * w + x) * 4..(y * w + x) * 4 + 4];
                let inside = (5..11).contains(&x) && (4..7).contains(&y);
                let want: [u8; 4] = if inside {
                    [8, 8, 8, 255]
                } else {
                    [1, 2, 3, 255]
                };
                assert_eq!(px, want, "at ({x}, {y})");
            }
        }
    }

    /// A half-transparent overlay pixel still replaces the background outright.
    /// `FUN_00444b80` is a `memcpy`; blending instead would tint the patch with
    /// whatever the face underneath happens to be.
    #[test]
    fn a_mouth_replaces_rather_than_blends() {
        let (w, h) = (4usize, 4usize);
        let background: Vec<u8> = [200u8, 200, 200, 255]
            .iter()
            .copied()
            .cycle()
            .take(w * h * 4)
            .collect();
        let mouth = mouth_at(0, 0, 2, 2, [[0, 0, 0, 128]; 3]);
        let out = compose_mouths(&background, (w as u32, h as u32), &[(&mouth, 0)])
            .expect("a mouth to patch");
        assert_eq!(&out[0..4], &[0, 0, 0, 128]);
        assert_eq!(&out[8..12], &[200, 200, 200, 255]);
    }

    /// A patch whose rectangle runs off the surface is clipped to what lands.
    /// The scan bounds it to the 800x452 canvas, so this only happens to a
    /// background that is not that size — which must not panic.
    #[test]
    fn a_patch_running_off_the_surface_is_clipped() {
        let (w, h) = (8usize, 8usize);
        let background = vec![0u8; w * h * 4];
        let mouth = mouth_at(6, 6, 4, 4, [[5, 5, 5, 255]; 3]);
        let out = compose_mouths(&background, (w as u32, h as u32), &[(&mouth, 0)])
            .expect("a mouth to patch");
        assert_eq!(&out[(6 * w + 6) * 4..(6 * w + 6) * 4 + 4], &[5, 5, 5, 255]);
        assert_eq!(&out[(7 * w + 7) * 4..(7 * w + 7) * 4 + 4], &[5, 5, 5, 255]);
        assert_eq!(out.len(), w * h * 4);
    }

    #[test]
    fn a_fully_transparent_overlay_has_no_patch_rectangle() {
        assert_eq!(patch_rect(&vec![0u8; CANVAS.0 * CANVAS.1 * 4]), None);
    }

    #[test]
    fn crop_takes_only_the_rectangle() {
        let out = crop(&canvas_with(10, 5, 3, 2), 10, 5, 3, 2);
        assert_eq!(out.len(), 3 * 2 * 4);
        assert!(out.as_chunks::<4>().0.iter().all(|px| px[3] == 255));
    }

    fn envelope(flags: &[bool]) -> Envelope {
        Envelope {
            voiced: flags.to_vec(),
        }
    }

    /// The image steps once every three frames while the clip is audible.
    #[test]
    fn the_mouth_cycles_every_third_frame() {
        let env = envelope(&[true; 24]);
        let got: Vec<_> = (0..12)
            .map(|f| image_index(&env, Frame(0), Frame(0), Frame(f)).unwrap())
            .collect();
        assert_eq!(got, [1, 1, 1, 2, 2, 2, 0, 0, 0, 1, 1, 1]);
    }

    /// Silence at the start leaves the mouth closed rather than flapping.
    #[test]
    fn silence_holds_the_mouth_shut() {
        let env = envelope(&[false; 24]);
        assert!((0..12).all(|f| image_index(&env, Frame(0), Frame(0), Frame(f)).is_none()));
    }

    /// Once open, the cycle runs to the end even if the clip goes quiet, so the
    /// mouth closes instead of freezing part-way.
    #[test]
    fn an_open_mouth_finishes_its_cycle_through_silence() {
        let mut flags = [false; 24];
        flags[0] = true;
        let env = envelope(&flags);
        // Frame 0 opens it; frames 3 and 6 carry it round to closed, and it
        // then stays closed.
        assert_eq!(image_index(&env, Frame(0), Frame(0), Frame(0)), Some(1));
        assert_eq!(image_index(&env, Frame(0), Frame(0), Frame(3)), Some(2));
        assert_eq!(image_index(&env, Frame(0), Frame(0), Frame(6)), Some(0));
        assert_eq!(image_index(&env, Frame(0), Frame(0), Frame(9)), Some(0));
    }

    /// Past the end of the clip there are no flags, which reads as silence.
    #[test]
    fn a_finished_clip_reads_as_silent() {
        let env = envelope(&[true, true]);
        assert!(!env.voiced(5));
    }

    /// The phase is locked to the engine clock, not to the line, so a line that
    /// starts off the beat waits for the next multiple of three.
    #[test]
    fn the_cycle_is_locked_to_the_engine_clock() {
        let env = envelope(&[true; 24]);
        assert_eq!(image_index(&env, Frame(1), Frame(0), Frame(1)), None);
        assert_eq!(image_index(&env, Frame(1), Frame(0), Frame(2)), None);
        assert_eq!(image_index(&env, Frame(1), Frame(0), Frame(3)), Some(1));
    }

    #[test]
    fn a_still_cut_restarts_the_cycle_at_the_current_voice_offset() {
        let env = envelope(&[true, true, true, true, true, true, false, true, true, true]);
        assert_eq!(image_index(&env, Frame(0), Frame(0), Frame(5)), Some(2));
        assert_eq!(image_index(&env, Frame(0), Frame(4), Frame(6)), None);
        assert_eq!(image_index(&env, Frame(0), Frame(4), Frame(9)), Some(1));
    }

    #[test]
    fn the_silence_window_is_the_engines() {
        // Three 24 fps frames: silent, just inside the window, just outside.
        let per_frame = crate::media::SAMPLE_RATE as usize / FPS as usize;
        let mut samples = vec![0.0; per_frame * 3 * AudioBuffer::CHANNELS];
        let mut set = |n: usize, pcm: i32| {
            let at =
                (n as f64 * f64::from(crate::media::SAMPLE_RATE) / f64::from(FPS)).round() as usize;
            samples[at * AudioBuffer::CHANNELS] = pcm as f32 / 32768.0;
        };
        set(0, 0);
        set(1, SILENT_MAX);
        set(2, SILENT_MAX + 1);
        let env = Envelope::from_audio(&AudioBuffer::complete(samples));
        assert!(!env.voiced(0));
        assert!(!env.voiced(1));
        assert!(env.voiced(2));
    }
}
