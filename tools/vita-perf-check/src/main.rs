#![allow(dead_code, unused_imports)]
use std::{
    alloc::{GlobalAlloc, Layout, System},
    hint::black_box,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Instant,
};
struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static CALLS: AtomicUsize = AtomicUsize::new(0);
fn add(size: usize) {
    let live = LIVE.fetch_add(size, Ordering::Relaxed) + size;
    PEAK.fetch_max(live, Ordering::Relaxed);
    CALLS.fetch_add(1, Ordering::Relaxed);
}
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            add(layout.size());
        }
        ptr
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            add(layout.size());
        }
        ptr
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) };
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let out = unsafe { System.realloc(ptr, layout, size) };
        if !out.is_null() {
            LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
            add(size);
        }
        out
    }
}
#[global_allocator]
static ALLOCATOR: Counting = Counting;
mod baseline_gpk {
    include!(concat!(env!("OUT_DIR"), "/gpk.rs"));
}
pub use baseline_gpk::Error; // baseline pe.rs resolves its owning crate's Error
pub mod media {
    pub const CHANNELS: u32 = 2;
    pub const SAMPLE_RATE: u32 = 48000;
    mod pcm {
        include!(concat!(env!("OUT_DIR"), "/pcm.rs"));
    }
    pub use pcm::AudioBuffer;
}
#[path = "../../../src/playback/audio_windows.rs"]
mod audio_windows;
#[path = "../../../src/playback/dialogue.rs"]
mod dialogue;
#[path = "../../../src/playback/mixer.rs"]
mod mixer;
#[path = "../../../src/media/read_ahead.rs"]
mod read_ahead;
mod envelope {
    include!(concat!(env!("OUT_DIR"), "/envelope.rs"));
}
mod rgb {
    include!(concat!(env!("OUT_DIR"), "/rgb.rs"));
}
#[path = "../../../src/ui/font_inflate.rs"]
mod font_inflate;
mod baseline_mixer {
    include!(concat!(env!("OUT_DIR"), "/baseline_mixer.rs"));
}
#[path = "../../../src/media/pixel_pool.rs"]
mod pixel_pool;
#[path = "../../../src/playback/prefetch.rs"]
mod prefetch;
fn measure<R>(work: impl FnOnce() -> R) -> (R, serde_json::Value) {
    let before = LIVE.load(Ordering::Relaxed);
    let calls = CALLS.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let start = Instant::now();
    let result = work();
    let micros = start.elapsed().as_micros();
    let peak = PEAK.load(Ordering::Relaxed).saturating_sub(before);
    let allocations = CALLS.load(Ordering::Relaxed) - calls;
    (
        result,
        serde_json::json!({"us":micros,"peak_requested_bytes":peak,"allocations_and_reallocations":allocations}),
    )
}
fn audio_bench() -> serde_json::Value {
    let sound = Arc::new(media::AudioBuffer::complete(
        (0..48000 * 2).map(|i| (i % 503) as f32 / 1024.0).collect(),
    ));
    let mut stats = Vec::new();
    for rate in [1.0, 1.5, 2.0, 4.0] {
        let old = baseline_mixer::Mixer::new();
        let new = mixer::Mixer::new();
        old.play_bgm(None, sound.clone());
        new.play_bgm(None, sound.clone());
        old.set_rate(rate);
        new.set_rate(rate);
        let mut a = vec![0.0; 2048];
        let mut b = a.clone();
        // Same evolving buffer/loop history; compare every generated sample.
        for _ in 0..64 {
            old.render(&mut a);
            new.render(&mut b);
            assert_eq!(a, b);
        }
        let mut runs = Vec::new();
        for round in 0..6 {
            let mut old_run = || {
                measure(|| {
                    for _ in 0..500 {
                        old.render(black_box(&mut a));
                    }
                })
                .1
            };
            let mut new_run = || {
                measure(|| {
                    for _ in 0..500 {
                        new.render(black_box(&mut b));
                    }
                })
                .1
            };
            let (before, after) = if round % 2 == 0 {
                (old_run(), new_run())
            } else {
                let n = new_run();
                (old_run(), n)
            };
            runs.push(serde_json::json!({"baseline":before,"optimized":after}));
        }
        stats.push(serde_json::json!({"rate":rate,"callbacks_per_run":500,"frames_per_callback":1024,"runs":runs}));
    }
    serde_json::json!(stats)
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let root = std::path::PathBuf::from(args.next().ok_or("game directory required")?);
    let report = std::path::PathBuf::from(args.next().ok_or("report JSON path required")?);
    let exe = ["CrossDays.exe", "SHINYDAYS.exe", "SCHOOLDAYS HQ.exe"]
        .into_iter()
        .map(|name| root.join(name))
        .find(|p| p.is_file())
        .ok_or("game executable not found")?;
    let key = days_gpk::Key::from_executable(&exe)?;
    let oldkey = baseline_gpk::Key::from_executable(&exe)?;
    let mut packs: Vec<_> = std::fs::read_dir(root.join("Packs"))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("gpk")))
        .collect();
    packs.sort();
    let mut checked = 0;
    let mut decoded = 0u64;
    let mut timings = Vec::new();
    let mut streams = Vec::new();
    for path in packs {
        let new = match days_gpk::Archive::open(&path, &key) {
            Ok(a) => a,
            Err(days_gpk::Error::NotGpk(_))
                if path
                    .file_stem()
                    .is_some_and(|n| n.eq_ignore_ascii_case("Script")) =>
            {
                let k: [u8; 48] = std::fs::read(root.join("CrossDays.packkey"))?
                    .try_into()
                    .map_err(|_| "bad wrapper key")?;
                days_gpk::Archive::from_file_wrapped(
                    path.clone(),
                    std::fs::File::open(&path)?,
                    &key,
                    k,
                )?
            }
            Err(e) => return Err(e.into()),
        };
        let old = match baseline_gpk::Archive::open(&path, &oldkey) {
            Ok(a) => a,
            Err(baseline_gpk::Error::NotGpk(_)) => {
                let k: [u8; 48] = std::fs::read(root.join("CrossDays.packkey"))?
                    .try_into()
                    .map_err(|_| "bad wrapper key")?;
                baseline_gpk::Archive::from_file_wrapped(
                    path.clone(),
                    std::fs::File::open(&path)?,
                    &oldkey,
                    k,
                )?
            }
            Err(e) => return Err(e.into()),
        };
        let new = Arc::new(new);
        assert_eq!(old.entries().len(), new.entries().len());
        let stem = path.file_stem().unwrap().to_string_lossy();
        let all = stem.eq_ignore_ascii_case("Script") || stem.eq_ignore_ascii_case("System");
        let mut indices: Vec<_> = if all {
            (0..new.entries().len()).collect()
        } else {
            (0..new.entries().len().min(3)).collect()
        };
        if !all {
            if let Some((i, _)) = new
                .entries()
                .iter()
                .enumerate()
                .max_by_key(|(_, e)| e.decoded_len())
            {
                if !indices.contains(&i) {
                    indices.push(i);
                }
            }
        }
        for index in indices {
            let entry = &new.entries()[index];
            let oldentry = &old.entries()[index];
            assert_eq!(entry.name, oldentry.name);
            let (before, after) = if checked % 2 == 0 {
                let (a, ta) = measure(|| old.read(oldentry).unwrap());
                let (b, tb) = measure(|| new.read(entry).unwrap());
                assert_eq!(a, b, "{}", entry.name);
                (ta, tb)
            } else {
                let (b, tb) = measure(|| new.read(entry).unwrap());
                let (a, ta) = measure(|| old.read(oldentry).unwrap());
                assert_eq!(a, b, "{}", entry.name);
                (ta, tb)
            };
            if let Some(mut stream) = new.reader(entry) {
                use std::io::{Read, Seek, SeekFrom};
                let expected = new.read(entry)?;
                if expected.len() >= 8 * 1024 * 1024 {
                    let (_, stats) = measure(|| {
                        let cursor = new.reader(entry).unwrap();
                        let mut reader =
                            read_ahead::ReadAhead::new(Box::new(cursor), 1024 * 1024).unwrap();
                        let mut buffer = vec![0u8; 32768];
                        let mut done = 0;
                        loop {
                            let n = reader.read(&mut buffer).unwrap();
                            if n == 0 {
                                break;
                            }
                            assert_eq!(buffer[..n], expected[done..done + n]);
                            done += n;
                        }
                        assert_eq!(done, expected.len());
                        for at in [0, expected.len() / 2, expected.len() - 19] {
                            reader.seek(SeekFrom::Start(at as u64)).unwrap();
                            let n = reader.read(&mut buffer[..19]).unwrap();
                            assert_eq!(buffer[..n], expected[at..at + n]);
                        }
                    });
                    streams.push(serde_json::json!({"pack":stem,"entry":entry.name,"source_bytes":expected.len(),"bounded_stream":stats}));
                }
                let mut bytes = Vec::new();
                stream.read_to_end(&mut bytes)?;
                assert_eq!(bytes, expected, "stream {}", entry.name);
                for at in [0, expected.len() / 2, expected.len().saturating_sub(17)] {
                    stream.seek(SeekFrom::Start(at as u64))?;
                    let mut probe = vec![0; (expected.len() - at).min(4096)];
                    stream.read_exact(&mut probe)?;
                    assert_eq!(probe, expected[at..at + probe.len()], "seek {}", entry.name);
                }
            }
            checked += 1;
            decoded += entry.decoded_len();
            if entry.is_compressed() || entry.decoded_len() > 512 * 1024 {
                timings.push(serde_json::json!({"pack":stem,"entry":entry.name,"compressed":entry.is_compressed(),"decoded_bytes":entry.decoded_len(),"baseline":before,"optimized":after}));
            }
        }
    }
    let audio = audio_bench();
    let result = serde_json::json!({"scope":"Windows host; requested allocation bytes, not Vita RSS; cold/warm cache not controlled","entries_compared":checked,"decoded_bytes_compared":decoded,"assets":timings,"streams":streams,"audio":audio});
    std::fs::write(&report, serde_json::to_string_pretty(&result)?)?;
    println!(
        "Compared {checked} assets ({decoded} decoded bytes); mixer samples identical; report {}",
        report.display()
    );
    Ok(())
}

#[cfg(test)]
mod regression {
    use super::*;
    #[test]
    fn resampling_matches_stable03_across_loops_and_progressive_boundaries() {
        for rate in [0.5, 1.0, 1.5, 2.0, 4.0, 12.0, 24.0] {
            let sound = Arc::new(media::AudioBuffer::pending(vec![
                100, 200, 300, 400, 500, 600,
            ]));
            let old = baseline_mixer::Mixer::new();
            let new = mixer::Mixer::new();
            old.play_bgm(None, sound.clone());
            new.play_bgm(None, sound.clone());
            old.set_rate(rate);
            new.set_rate(rate);
            for part in 0..6 {
                if part == 1 {
                    sound.publish(vec![700, 800, 900, 1000]);
                }
                if part == 3 {
                    sound.arrive(vec![1100, 1200, 1300, 1400]);
                }
                let mut a = [0.0; 34];
                let mut b = [0.0; 34];
                old.render(&mut a);
                new.render(&mut b);
                assert_eq!(a, b, "rate {rate} part {part}");
            }
        }
    }
}
