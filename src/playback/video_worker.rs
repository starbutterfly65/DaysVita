//! A single decoder thread keeps WMV work off the render loop.

use crate::media::{Timings, VideoDecoder, VideoFrame};
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
struct Request {
    target: u64,
    seek: bool,
    rate: f32,
    restore: bool,
    ahead: u64,
}

const AHEAD_FRAMES: u64 = 2;
const AHEAD_BYTES: usize = 2 * 1024 * 1024;
const RECOVERY_WINDOW_FRAMES_4X: u64 = 12;

impl Request {
    fn earliest_recovery_key(self) -> Option<u64> {
        (self.ahead > 0 && self.rate == 4.0)
            .then(|| self.target.saturating_sub(RECOVERY_WINDOW_FRAMES_4X))
    }
}

fn sparse_playback(rate: f32) -> bool {
    rate > 4.0
}

fn realtime_seek_due(target: u64, next: u64, rate: f32) -> bool {
    sparse_playback(rate) && target.saturating_sub(next) > (rate * 24.0 * 0.15).ceil() as u64
}

#[derive(Default)]
struct State {
    requested: Option<Request>,
    working: Option<Request>,
    highest_published: Option<u64>,
    completed: Option<Result<(VideoFrame, Timings), String>>,
    recycled: Option<VideoFrame>,
    /// Only sequential frames beyond the last requested playback clock.
    ahead: VecDeque<VideoFrame>,
    clock: Option<Request>,
    output_bytes: usize,
    next_decoded: u64,
    ahead_hits: u64,
    ahead_peak_bytes: usize,
    ahead_peak_frames: usize,
    timings: Timings,
    #[cfg(target_os = "vita")]
    probe_timings: Timings,
    /// A forward keyframe is decoded early, but is never displayed early.
    future: Option<VideoFrame>,
    finished: bool,
    stopped: bool,
}

fn should_publish(index: u64, highest: Option<u64>, requested: Option<Request>) -> bool {
    !highest.is_some_and(|published| index <= published)
        // A newer forward target must not starve the display while decoding is
        // slower than the clock. Only a result past a backward target is stale.
        && !requested.is_some_and(|request| index > request.target)
}

fn promote_ahead(state: &mut State, target: u64) {
    while state
        .ahead
        .front()
        .is_some_and(|frame| frame.index <= target)
    {
        let frame = state.ahead.pop_front().expect("front checked");
        if state
            .highest_published
            .is_none_or(|highest| frame.index > highest)
        {
            state.highest_published = Some(frame.index);
            state.ahead_hits += 1;
            if let Some(Ok((old, _))) = state.completed.replace(Ok((frame, Timings::default()))) {
                state.recycled = Some(old);
            }
        } else {
            state.recycled = Some(frame);
        }
    }
}

#[derive(Default)]
struct SeekRecovery {
    target: Option<u64>,
    last_seek: Option<Instant>,
}

impl SeekRecovery {
    fn begin(&mut self, wanted: u64, seek: bool, next: u64) -> bool {
        if self.target.is_some_and(|target| next > target) {
            self.target = None;
        }
        if !seek
            || wanted < next
            || self.target.is_some()
            || self
                .last_seek
                .is_some_and(|last| last.elapsed() < Duration::from_millis(500))
        {
            return false;
        }
        self.target = Some(wanted);
        self.last_seek = Some(Instant::now());
        true
    }
}

/// Owns one movie decoder and coalesces requests to its newest target frame.
pub struct VideoWorker {
    decoder: Arc<Mutex<VideoDecoder>>,
    state: Arc<(Mutex<State>, Condvar)>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl VideoWorker {
    pub fn new(decoder: VideoDecoder) -> Self {
        let decoder = Arc::new(Mutex::new(decoder));
        let state = Arc::new((Mutex::new(State::default()), Condvar::new()));
        let thread_decoder = decoder.clone();
        let thread_state = state.clone();
        let thread = std::thread::Builder::new()
            .name("movie-decode".into())
            .spawn(move || {
                #[cfg(target_os = "vita")]
                crate::vita_media::pin_thread_to_core(1);
                let mut recovery = SeekRecovery::default();
                loop {
                    let (request, recycled) = {
                        let (lock, ready) = &*thread_state;
                        let mut state = lock.lock().unwrap_or_else(|p| p.into_inner());
                        while state.requested.is_none() && !state.stopped {
                            state = ready.wait(state).unwrap_or_else(|p| p.into_inner());
                        }
                        if state.stopped {
                            break;
                        }
                        let request = state.requested.take().expect("request checked");
                        state.working = Some(request);
                        (request, state.recycled.take())
                    };
                    let Request { target, seek, rate, restore, ahead } = request;

                    let (frame, timings, next, finished) = {
                        let mut decoder = thread_decoder.lock().unwrap_or_else(|p| p.into_inner());
                        if let Some(frame) = recycled {
                            decoder.recycle_frame(frame);
                        }
                        let next = decoder.next_frame_index();
                        let frame = if realtime_seek_due(target, next, rate) {
                            recovery = SeekRecovery::default();
                            log::info!("movie realtime skip: wanted={target} decoded_next={next} rate={rate}");
                            decoder.seek_forward_frame(target)
                        } else if restore {
                            // A speed reduction cancels a cached future keyframe.
                            // Restore a reference chain at the current clock.
                            recovery = SeekRecovery::default();
                            decoder.seek_frame(target)
                        } else if let Some(earliest) = request.earliest_recovery_key() {
                            recovery = SeekRecovery::default();
                            decoder.frame_at_for_clock(target, earliest)
                        } else if recovery.begin(target, seek, next) {
                            decoder.seek_frame(target)
                        } else {
                            decoder.frame_at(if ahead > 0 { target.max(next) } else { target })
                        };
                        (
                            frame,
                            decoder.take_timings(),
                            decoder.next_frame_index(),
                            decoder.is_finished(),
                        )
                    };

                    let (lock, ready) = &*thread_state;
                    let mut state = lock.lock().unwrap_or_else(|p| p.into_inner());
                    state.working = None;
                    state.next_decoded = next;
                    state.record_timings(&timings);
                    match frame {
                        Ok(Some(frame)) => {
                            let latest = state.clock.unwrap_or(request);
                            state.output_bytes = frame.buffer_bytes();
                            if ahead > 0 && !sparse_playback(latest.rate) && frame.index > latest.target {
                                // Produced ahead of the clock: keep it in order,
                                // never publish an image before its deadline.
                                let buffered: usize = state.ahead.iter().map(VideoFrame::buffer_bytes).sum();
                                if buffered.saturating_add(frame.buffer_bytes()) <= AHEAD_BYTES
                                    && state.ahead.len() < AHEAD_FRAMES as usize {
                                    state.ahead.push_back(frame);
                                } else {
                                    // Settings may change the output size while
                                    // a decode is in flight. Never exceed the cap.
                                    state.recycled = Some(frame);
                                }
                                let bytes = state.ahead.iter().map(VideoFrame::buffer_bytes).sum();
                                state.ahead_peak_bytes = state.ahead_peak_bytes.max(bytes);
                                state.ahead_peak_frames = state.ahead_peak_frames.max(state.ahead.len());
                            } else {
                            if frame.index > latest.target
                                && (sparse_playback(rate) || sparse_playback(latest.rate))
                            {
                                if sparse_playback(latest.rate) {
                                    state.future = Some(frame);
                                    state.requested = None;
                                } else {
                                    // The speed changed while the forward seek
                                    // was running. Its future reference chain
                                    // must be restored before normal decoding.
                                    state.recycled = Some(frame);
                                    state.requested = Some(Request { restore: true, ..latest });
                                }
                                ready.notify_all();
                                continue;
                            }
                            let backwards = state
                                .highest_published
                                .is_some_and(|highest| frame.index <= highest);
                            if !should_publish(
                                frame.index,
                                state.highest_published,
                                state.requested,
                            ) {
                                log::debug!(
                                    "dropping stale movie frame {} (already published: {backwards})",
                                    frame.index
                                );
                                state.recycled = Some(frame);
                            } else {
                                state.highest_published = Some(frame.index);
                                if let Some(Ok((old, _))) =
                                    state.completed.replace(Ok((frame, Timings::default())))
                                {
                                    state.recycled = Some(old);
                                }
                            }
                            }
                        }
                        Ok(None) => state.finished = finished,
                        Err(error) => {
                            state.finished = true;
                            state.completed = Some(Err(error.to_string()));
                        }
                    }
                    // Decode continuously up to the bounded horizon, rather
                    // than idling until the next display tick. Reserve room for
                    // the next output before starting it, including in-flight work.
                    if !state.finished && state.requested.is_none() {
                        if let Some(clock) = state.clock.filter(|clock| clock.ahead > 0) {
                            let buffered: usize = state.ahead.iter().map(VideoFrame::buffer_bytes).sum();
                            if next <= clock.target.saturating_add(clock.ahead)
                                && (next <= clock.target || (state.ahead.len() < AHEAD_FRAMES as usize
                                    && state.output_bytes > 0
                                    && buffered.saturating_add(state.output_bytes) <= AHEAD_BYTES))
                            {
                                state.requested = Some(Request { seek: false, restore: false, ..clock });
                            }
                        }
                    }
                    ready.notify_all();
                    if state.finished {
                        break;
                    }
                }
            })
            .ok();

        if thread.is_none() {
            log::warn!("could not start movie decoder thread; decoding on render thread");
        }
        Self {
            decoder,
            state,
            thread,
        }
    }

    pub fn request(&self, target: u64, seek: bool) {
        self.request_at_rate(target, seek, 1.0);
    }

    pub fn request_at_rate(&self, target: u64, seek: bool, rate: f32) {
        self.request_inner(target, seek, rate, 0);
    }

    pub fn request_buffered(&self, target: u64, seek: bool, rate: f32) {
        self.request_inner(
            target,
            seek,
            rate,
            if sparse_playback(rate) {
                0
            } else {
                AHEAD_FRAMES
            },
        );
    }

    fn request_inner(&self, target: u64, seek: bool, rate: f32, ahead: u64) {
        let (lock, ready) = &*self.state;
        let mut state = lock.lock().unwrap_or_else(|p| p.into_inner());
        if state.stopped {
            return;
        }
        let clock = Request {
            target,
            seek,
            rate,
            restore: false,
            ahead,
        };
        state.clock = Some(clock);
        promote_ahead(&mut state, target);
        if state.finished {
            return;
        }
        if sparse_playback(rate) {
            state.ahead.clear();
        } else if ahead > 0
            && state.next_decoded > target
            && state.future.is_none()
            && !state.requested.is_some_and(|request| request.restore)
            && !state.working.is_some_and(|request| request.restore)
        {
            // The queue is already ahead; only refill when there is capacity.
            let bytes: usize = state.ahead.iter().map(VideoFrame::buffer_bytes).sum();
            if state.ahead.len() >= AHEAD_FRAMES as usize
                || state.next_decoded > target.saturating_add(ahead)
                || state.output_bytes == 0
                || bytes.saturating_add(state.output_bytes) > AHEAD_BYTES
            {
                return;
            }
        }
        let mut restore = false;
        if let Some(future) = state.future.as_ref() {
            if future.index > target && sparse_playback(rate) {
                return;
            }
            let future = state.future.take().expect("future checked");
            if future.index <= target {
                if state
                    .highest_published
                    .is_none_or(|highest| future.index > highest)
                {
                    state.highest_published = Some(future.index);
                    if let Some(Ok((old, _))) =
                        state.completed.replace(Ok((future, Timings::default())))
                    {
                        state.recycled = Some(old);
                    }
                } else {
                    state.recycled = Some(future);
                }
            } else {
                state.recycled = Some(future);
                restore = true;
            }
        }
        if self.thread.is_none() {
            if clock.earliest_recovery_key().is_some() && !restore && state.next_decoded > target {
                return;
            }
            drop(state);
            let (frame, timings, next, finished) = self.with_decoder(|decoder| {
                let frame = if restore {
                    decoder.seek_frame(target)
                } else if let Some(earliest) = clock.earliest_recovery_key() {
                    decoder.frame_at_for_clock(target, earliest)
                } else if seek {
                    decoder.seek_frame(target)
                } else {
                    decoder.frame_at(target)
                };
                (
                    frame,
                    decoder.take_timings(),
                    decoder.next_frame_index(),
                    decoder.is_finished(),
                )
            });
            let mut state = lock.lock().unwrap_or_else(|p| p.into_inner());
            state.next_decoded = next;
            state.record_timings(&timings);
            match frame {
                Ok(Some(frame)) if clock.earliest_recovery_key().is_some() && frame.index > target => {
                    if frame.buffer_bytes() <= AHEAD_BYTES {
                        state.ahead.push_back(frame);
                    }
                }
                Ok(Some(frame)) => state.completed = Some(Ok((frame, timings))),
                Ok(None) => state.finished = finished,
                Err(error) => {
                    state.finished = true;
                    state.completed = Some(Err(error.to_string()));
                }
            }
            return;
        }
        if !restore
            && (state
                .working
                .is_some_and(|working| working.target == target && working.rate == rate)
                || state
                    .requested
                    .is_some_and(|pending| pending.target == target && pending.rate == rate))
        {
            return;
        }
        // Coalescing targets must retain a pending speed-change restoration.
        restore |= state.requested.is_some_and(|pending| pending.restore);
        state.requested = Some(Request {
            target,
            seek,
            rate,
            restore,
            ahead,
        });
        ready.notify_one();
    }

    pub fn take(&self) -> Option<Result<(VideoFrame, Timings), String>> {
        let mut state = self.state.0.lock().unwrap_or_else(|p| p.into_inner());
        match state.completed.take()? {
            Ok((frame, _)) => Some(Ok((frame, std::mem::take(&mut state.timings)))),
            Err(error) => Some(Err(error)),
        }
    }

    pub fn recycle(&self, frame: VideoFrame) {
        let (lock, ready) = &*self.state;
        let mut state = lock.lock().unwrap_or_else(|p| p.into_inner());
        state.recycled = Some(frame);
        ready.notify_one();
    }

    pub fn with_decoder<R>(&self, f: impl FnOnce(&mut VideoDecoder) -> R) -> R {
        let mut decoder = self.decoder.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut decoder)
    }

    pub fn future_index(&self) -> Option<u64> {
        self.state
            .0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .future
            .as_ref()
            .map(|frame| frame.index)
    }

    #[cfg(target_os = "vita")]
    pub fn decode_probe(&self) -> (u64, Timings) {
        let state = self.state.0.lock().unwrap_or_else(|p| p.into_inner());
        (state.next_decoded, state.probe_timings)
    }

    #[cfg(test)]
    pub fn buffered(&self) -> (usize, usize) {
        let state = self.state.0.lock().unwrap_or_else(|p| p.into_inner());
        (
            state.ahead.len(),
            state.ahead.iter().map(VideoFrame::buffer_bytes).sum(),
        )
    }
}

impl State {
    fn record_timings(&mut self, timings: &Timings) {
        self.timings.merge(timings);
        #[cfg(target_os = "vita")]
        self.probe_timings.merge(timings);
    }
}

impl Drop for VideoWorker {
    fn drop(&mut self) {
        let (lock, ready) = &*self.state;
        lock.lock().unwrap_or_else(|p| p.into_inner()).stopped = true;
        ready.notify_all();
        // Every Vita pass is bounded, including seek recovery. Reap the old
        // worker before allocating another codec: detached catch-up threads
        // used to decode for seconds after their clips had already been cut.
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let state = lock.lock().unwrap_or_else(|p| p.into_inner());
        log::info!("movie queue: ahead_hits={} peak_frames={} peak_bytes={} limit_frames={} limit_bytes={}",
            state.ahead_hits, state.ahead_peak_frames, state.ahead_peak_bytes, AHEAD_FRAMES, AHEAD_BYTES);
    }
}

#[cfg(test)]
mod tests {
    use super::{should_publish, Request};

    fn request(target: u64, seek: bool) -> Request {
        Request {
            target,
            seek,
            rate: 1.0,
            restore: false,
            ahead: 0,
        }
    }

    #[test]
    fn normal_playback_keeps_a_frame_when_the_clock_is_ahead() {
        assert!(should_publish(20, Some(19), Some(request(23, false))));
    }

    #[test]
    fn newer_forward_seek_keeps_progress_instead_of_starving_video() {
        assert!(should_publish(20, Some(19), Some(request(40, true))));
        assert!(!should_publish(40, Some(19), Some(request(20, true))));
    }

    #[test]
    fn displayed_frame_indices_never_move_backwards() {
        assert!(!should_publish(20, Some(21), None));
    }

    #[test]
    fn a_moving_target_cannot_restart_unfinished_keyframe_recovery() {
        let mut recovery = super::SeekRecovery::default();
        assert!(recovery.begin(300, true, 30));
        // More than the cooldown has passed, but the decoder has not reached
        // the original seek target. Restarting here would repeat the same GOP.
        recovery.last_seek = Some(std::time::Instant::now() - std::time::Duration::from_secs(1));
        assert!(!recovery.begin(400, true, 200));
        assert!(recovery.begin(500, true, 301));
    }

    #[test]
    fn realtime_skip_is_disabled_through_four_times() {
        assert!(!super::realtime_seek_due(500, 0, 2.0));
        assert!(!super::realtime_seek_due(500, 0, 4.0));
        assert!(!super::realtime_seek_due(43, 0, 12.0));
        assert!(super::realtime_seek_due(45, 0, 12.0));
        assert!(super::realtime_seek_due(88, 0, 24.0));
        assert!(!super::realtime_seek_due(100, 101, 4.0));
    }
}
