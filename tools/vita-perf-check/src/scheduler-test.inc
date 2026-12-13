use std::sync::Weak;
// The real Vita scheduler is included by build.rs. Only codec work is faked;
// queue selection, weak ownership, worker count, backpressure and shutdown
// are production code running on host threads without FFmpeg/SDL.
const TAIL_SECONDS: usize = 4;
static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static MAX_ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
struct Decoder { slices: usize }
impl Decoder {
    fn open(data: Vec<u8>) -> std::io::Result<Self> {
        Self::open_shared(Arc::new(data))
    }

    fn open_shared(data: Arc<Vec<u8>>) -> std::io::Result<Self> {
        Ok(Self { slices: data[0] as usize })
    }
    fn decode(&mut self, out: &mut Vec<i16>, frames: usize) -> std::io::Result<bool> {
        let active = ACTIVE.fetch_add(1, Ordering::SeqCst) + 1;
        MAX_ACTIVE.fetch_max(active, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(2));
        let len = out.len() + frames * AudioBuffer::CHANNELS;
        out.resize(len, 123 + self.slices as i16);
        self.slices -= 1;
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
        Ok(self.slices == 0)
    }
}

#[test]
fn launcher_playlist_plays_each_track_once_per_round_without_a_boundary_repeat() {
    use std::collections::HashSet;
    use std::path::PathBuf;

    let tracks: Vec<PathBuf> = ["one", "two", "three", "four", "five"]
        .into_iter()
        .map(PathBuf::from)
        .collect();
    let mut first_tracks = HashSet::new();
    for seed in 1..32 {
        let mut playlist = LauncherPlaylist::new(tracks.clone(), seed);
        let mut previous = None;
        first_tracks.insert(playlist.take_next().unwrap());
        playlist = LauncherPlaylist::new(tracks.clone(), seed);
        for _round in 0..6 {
            let mut played = HashSet::new();
            for _track in &tracks {
                let next = playlist.take_next().unwrap();
                assert_ne!(previous.as_ref(), Some(&next));
                assert!(played.insert(next.clone()));
                playlist.played.push(next.clone());
                previous = Some(next);
            }
            assert_eq!(played.len(), tracks.len());
        }
    }
    assert!(first_tracks.len() > 1);
}

#[test]
fn real_scheduler_bounds_workers_backpressures_and_cancels_without_a_consumer() {
    let _guard = TEST_LOCK.lock().unwrap();
    use std::time::{Duration, Instant};
    let pool = AudioPool::new(2).unwrap();
    let buffers: Vec<_> = (0..6).map(|_| Arc::new(AudioBuffer::pending(vec![0; 2]))).collect();
    for buffer in &buffers {
        pool.submit(AudioJob { decoder: Decoder { slices: 2 }, continuation: None, buffer: Arc::downgrade(buffer) });
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while buffers.iter().any(|b| !b.is_complete()) {
        assert!(Instant::now() < deadline, "scheduler stalled a waiting sound");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(MAX_ACTIVE.load(Ordering::SeqCst) <= 2);
    assert!(buffers.iter().all(|b| b.frames() == 1 + 8 * SAMPLE_RATE as usize));

    let mut bounded = AudioBuffer::pending(vec![0; SAMPLE_RATE as usize * 2]);
    bounded.consumed = Some(std::sync::atomic::AtomicUsize::new(0));
    let bounded = Arc::new(bounded);
    pool.submit(AudioJob { decoder: Decoder { slices: 1000 }, continuation: None, buffer: Arc::downgrade(&bounded) });
    let deadline = Instant::now() + Duration::from_secs(3);
    while bounded.frames() < 9 * SAMPLE_RATE as usize {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(bounded.frames(), 9 * SAMPLE_RATE as usize);
    assert!(!bounded.is_complete());
    bounded.consumed_until(5 * SAMPLE_RATE as usize);
    let deadline = Instant::now() + Duration::from_secs(3);
    while bounded.frames() < 13 * SAMPLE_RATE as usize {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(bounded.rest.read().unwrap().chunks.len() <= 2);
    // Paused consumer still alive: shutdown must cancel rather than wait for
    // its PCM frontier to advance or finish a thousand slices.
    let began = Instant::now();
    drop(pool);
    assert!(began.elapsed() < Duration::from_secs(1));
    assert_eq!(ACTIVE.load(Ordering::SeqCst), 0);
}

#[test]
fn looping_bgm_reopens_without_losing_pcm_and_recycles_consumed_loops() {
    let _guard = TEST_LOCK.lock().unwrap();
    let mut buffer = AudioBuffer::pending(Vec::new());
    buffer.consumed = Some(std::sync::atomic::AtomicUsize::new(0));
    let buffer = Arc::new(buffer);
    let mut job = Some(AudioJob {
        decoder: Decoder { slices: 2 },
        continuation: Some(AudioContinuation::Repeat(Arc::new(vec![2]))),
        buffer: Arc::downgrade(&buffer),
    });
    let mixer = crate::mixer::Mixer::new();
    mixer.play_bgm(Some(Arc::new(AudioBuffer::complete(vec![0.25; 4]))), buffer.clone());
    let mut intro = [0.0; 4];
    mixer.render(&mut intro);
    assert_eq!(intro, [0.25; 4]);
    let slice = TAIL_SECONDS * SAMPLE_RATE as usize;
    // Sixteen codec slices cover eight restarts. Exercise the production
    // scheduler, eviction and mixer together; values change at every seam.
    for index in 0..16 {
        job = job.take().unwrap().step();
        assert!(job.is_some());
        assert!(!buffer.is_complete());
        assert!(buffer.rest.read().unwrap().chunks.len() <= 2);
        mixer.pause_script();
        let mut paused = [1.0; 8];
        mixer.render(&mut paused);
        assert_eq!(paused, [0.0; 8]);
        mixer.resume_script();
        // Alternate normal/fractional/fast rates, including 4x -> 1x.
        let rate = [1.0, 1.5, 2.0, 4.0][index % 4];
        mixer.set_rate(rate);
        let mut out = vec![0.0; (slice as f32 / rate) as usize * AudioBuffer::CHANNELS];
        mixer.render(&mut out);
        let expected = (if index % 2 == 0 { 125.0 } else { 124.0 }) / 32768.0;
        assert!(out.iter().all(|&v| v == expected), "lost/repeated PCM at slice {index}");
    }
    // A paused queue stops accepting work at the lookahead limit.
    while job.as_ref().unwrap().ready() {
        job = job.take().unwrap().step();
    }
    let tail = buffer.rest.read().unwrap();
    assert!(tail.chunks.len() <= 3);
    assert!(tail.chunks.iter().map(Vec::len).sum::<usize>() <= 12 * SAMPLE_RATE as usize * 2);
    drop(tail);
    mixer.stop_bgm();
    drop(buffer);
    assert!(job.take().unwrap().step().is_none());
}

#[test]
fn forward_bgm_failure_ends_instead_of_repeating_evicted_samples() {
    let mut buffer = AudioBuffer::pending(vec![8192; 4]);
    buffer.consumed = Some(std::sync::atomic::AtomicUsize::new(0));
    buffer.complete.store(true, Ordering::Release);
    let mixer = crate::mixer::Mixer::new();
    mixer.play_bgm(None, Arc::new(buffer));
    let mut out = [0.0; 12];
    mixer.render(&mut out);
    assert_eq!(out, [0.25, 0.25, 0.25, 0.25, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
}

#[test]
fn address_limit_stops_a_forward_job_before_32_bit_sample_indices_wrap() {
    let mut buffer = AudioBuffer::pending(Vec::new());
    buffer.consumed = Some(std::sync::atomic::AtomicUsize::new(0));
    buffer.rest.get_mut().unwrap().len = usize::MAX - 2;
    let buffer = Arc::new(buffer);
    let job = AudioJob { decoder: Decoder { slices: 2 }, continuation: None,
        buffer: Arc::downgrade(&buffer) };
    assert!(job.step().is_none());
    assert!(buffer.is_complete());
}

#[test]
fn a_rate_change_refills_the_music_reserve_and_publishes_smaller_blocks() {
    let _guard = TEST_LOCK.lock().unwrap();
    let mut buffer = AudioBuffer::pending(vec![0; SAMPLE_RATE as usize * 2]);
    buffer.consumed = Some(std::sync::atomic::AtomicUsize::new(0));
    let buffer = Arc::new(buffer);
    let mut job = AudioJob { decoder: Decoder { slices: 100 }, continuation: None,
        buffer: Arc::downgrade(&buffer) };
    while job.ready() { job = job.step().unwrap(); }
    assert_eq!(buffer.frames(), 9 * SAMPLE_RATE as usize);
    let mixer = crate::mixer::Mixer::new();
    mixer.play_se(1, buffer.clone());
    mixer.set_rate(24.0);
    assert!(job.ready(), "a formerly full queue must refill after speeding up");
    let before = buffer.frames();
    job = job.step().unwrap();
    assert_eq!(buffer.frames() - before, SAMPLE_RATE as usize,
        "high-speed music must publish each second without waiting for four");
    while job.ready() { job = job.step().unwrap(); }
    assert_eq!(buffer.frames(), 24 * SAMPLE_RATE as usize);
    mixer.set_rate(1.0);
    assert!(!job.ready(), "slowing down must stop growing the larger reserve");
    drop(mixer);
    drop(buffer);
    assert!(job.step().is_none());
}

#[test]
fn pending_music_is_prioritized_by_wall_time_until_starvation() {
    let _guard = TEST_LOCK.lock().unwrap();
    let make = |rate| {
        let mut buffer = AudioBuffer::pending(vec![0; 2 * SAMPLE_RATE as usize * 2]);
        buffer.consumed = Some(std::sync::atomic::AtomicUsize::new(0));
        buffer.set_playback_rate(rate);
        Arc::new(buffer)
    };
    let slow = make(1.0);
    let fast = make(24.0);
    let slow_job = AudioJob { decoder: Decoder { slices: 2 }, continuation: None,
        buffer: Arc::downgrade(&slow) };
    let fast_job = AudioJob { decoder: Decoder { slices: 2 }, continuation: None,
        buffer: Arc::downgrade(&fast) };
    assert!(fast_job.urgency() < slow_job.urgency());
    let mut queue = AudioQueue::default();
    queue.jobs.extend([slow_job, fast_job]);
    let selected = queue.take_ready().unwrap();
    assert!(selected.buffer.ptr_eq(&Arc::downgrade(&fast)));
}
