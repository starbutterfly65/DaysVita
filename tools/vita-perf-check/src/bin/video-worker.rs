//! Exercise the production movie worker with a deliberately slow fake codec.
//! Native decoding/PTS accuracy is validated separately against real WMV data.
#![allow(dead_code)]

mod media {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Arc,
    };

    #[derive(Default)]
    pub struct Timings {
        pub frames: u32,
    }
    impl Timings {
        pub fn merge(&mut self, other: &Self) {
            self.frames += other.frames;
        }
    }
    pub struct VideoFrame {
        pub index: u64,
        pub bytes: usize,
    }
    impl VideoFrame {
        pub fn buffer_bytes(&self) -> usize {
            self.bytes
        }
    }
    pub struct VideoDecoder {
        pub next: u64,
        pub seeks: Arc<AtomicUsize>,
        pub forward_seeks: Arc<AtomicUsize>,
        pub gate: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
        pub gate_at: Option<u64>,
        pub dropped: Arc<AtomicUsize>,
        pub calls: Arc<AtomicUsize>,
        pub output_bytes: usize,
        pub end: Option<u64>,
        pub clock_requests: Arc<AtomicUsize>,
    }
    impl VideoDecoder {
        pub fn next_frame_index(&self) -> u64 {
            self.next
        }
        pub fn recycle_frame(&mut self, _: VideoFrame) {}
        pub fn seek_frame(&mut self, target: u64) -> Result<Option<VideoFrame>, String> {
            self.seeks.fetch_add(1, Ordering::SeqCst);
            self.next = target.saturating_sub(100);
            self.frame_at(target)
        }
        pub fn seek_forward_frame(&mut self, target: u64) -> Result<Option<VideoFrame>, String> {
            self.forward_seeks.fetch_add(1, Ordering::SeqCst);
            self.next = target.div_ceil(240) * 240;
            self.frame_at(target)
        }
        pub fn frame_at(&mut self, _: u64) -> Result<Option<VideoFrame>, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.gate_at.is_none_or(|at| self.next == at) {
                if let Some((entered, resume)) = self.gate.take() {
                    entered.send(()).unwrap();
                    resume.recv().unwrap();
                }
            }
            if self.end.is_some_and(|end| self.next >= end) {
                return Ok(None);
            }
            let frame = VideoFrame {
                index: self.next,
                bytes: self.output_bytes,
            };
            self.next += 1;
            Ok(Some(frame))
        }
        pub fn frame_at_for_clock(
            &mut self,
            target: u64,
            _earliest_recovery_key: u64,
        ) -> Result<Option<VideoFrame>, String> {
            self.clock_requests.fetch_add(1, Ordering::SeqCst);
            self.frame_at(target)
        }
        pub fn is_finished(&self) -> bool {
            self.end.is_some_and(|end| self.next >= end)
        }
        pub fn take_timings(&mut self) -> Timings {
            Timings { frames: 1 }
        }
    }
    impl Drop for VideoDecoder {
        fn drop(&mut self) {
            self.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[path = "../../../../src/playback/video_worker.rs"]
mod worker;

fn main() {}

#[cfg(test)]
mod tests {
    use super::{media::*, worker::VideoWorker};
    use std::{
        sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc, Arc,
        },
        time::{Duration, Instant},
    };

    fn decoder() -> VideoDecoder {
        VideoDecoder {
            next: 0,
            seeks: Arc::new(AtomicUsize::new(0)),
            forward_seeks: Arc::new(AtomicUsize::new(0)),
            gate: None,
            gate_at: None,
            dropped: Arc::new(AtomicUsize::new(0)),
            calls: Arc::new(AtomicUsize::new(0)),
            output_bytes: 800 * 452 * 3 / 2,
            end: None,
            clock_requests: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn take(worker: &VideoWorker) -> VideoFrame {
        let end = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(result) = worker.take() {
                return result.unwrap().0;
            }
            assert!(Instant::now() < end, "worker failed to publish a frame");
            std::thread::yield_now();
        }
    }

    #[test]
    fn a_newer_target_queued_during_seek_does_not_discard_progress() {
        let mut codec = decoder();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        codec.gate = Some((entered_tx, resume_rx));
        let worker = VideoWorker::new(codec);
        worker.request(300, true);
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.request(400, true);
        resume_tx.send(()).unwrap();
        assert!(take(&worker).index >= 200);
    }

    #[test]
    fn recovery_decodes_forward_across_many_moving_clock_requests() {
        let codec = decoder();
        let seeks = codec.seeks.clone();
        let worker = VideoWorker::new(codec);
        worker.request(300, true);
        let mut previous = take(&worker).index;
        for target in 400..420 {
            worker.request(target, true);
            let frame = take(&worker);
            assert!(frame.index > previous);
            previous = frame.index;
        }
        assert_eq!(
            seeks.load(Ordering::SeqCst),
            1,
            "seeking again before recovery finishes repeats the same GOP"
        );
    }

    #[test]
    fn dropping_a_clip_releases_its_codec_before_opening_the_next() {
        let codec = decoder();
        let dropped = codec.dropped.clone();
        let worker = VideoWorker::new(codec);
        worker.request(300, true);
        take(&worker);
        drop(worker);
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
    }

    fn wait_future(worker: &VideoWorker, index: u64) {
        let end = Instant::now() + Duration::from_secs(2);
        while worker.future_index() != Some(index) {
            assert!(Instant::now() < end, "future keyframe was not prepared");
            std::thread::yield_now();
        }
    }

    fn wait_buffered(worker: &VideoWorker, frames: usize) {
        let end = Instant::now() + Duration::from_secs(2);
        while worker.buffered().0 != frames {
            assert!(Instant::now() < end, "bounded queue did not fill");
            std::thread::yield_now();
        }
    }

    #[test]
    fn sequential_frames_are_prepared_without_being_shown_early_or_decoded_without_bound() {
        let codec = decoder();
        let calls = codec.calls.clone();
        let worker = VideoWorker::new(codec);
        worker.request_buffered(0, false, 1.0);
        assert_eq!(take(&worker).index, 0);
        wait_buffered(&worker, 2);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert!(worker.take().is_none());
        for _ in 0..100 {
            worker.request_buffered(0, false, 1.0);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        worker.request_buffered(1, false, 1.0);
        assert_eq!(take(&worker).index, 1);
        wait_buffered(&worker, 2);
        assert_eq!(calls.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn decoded_queue_obeys_the_byte_limit_for_large_frames() {
        for (size, expected) in [(1100 * 1024, 1), (3 * 1024 * 1024, 0)] {
            let mut codec = decoder();
            codec.output_bytes = size;
            let calls = codec.calls.clone();
            let worker = VideoWorker::new(codec);
            worker.request_buffered(0, false, 1.0);
            assert_eq!(take(&worker).index, 0);
            wait_buffered(&worker, expected);
            for _ in 0..100 {
                worker.request_buffered(0, false, 1.0);
            }
            assert_eq!(calls.load(Ordering::SeqCst), expected + 1);
            assert!(worker.buffered().1 <= 2 * 1024 * 1024);
        }
    }

    #[test]
    fn final_buffered_picture_remains_available_after_decoder_eof() {
        let mut codec = decoder();
        codec.end = Some(3);
        let worker = VideoWorker::new(codec);
        worker.request_buffered(0, false, 1.0);
        assert_eq!(take(&worker).index, 0);
        wait_buffered(&worker, 2);
        worker.request_buffered(1, false, 1.0);
        assert_eq!(take(&worker).index, 1);
        worker.with_decoder(|_| {}); // Wait until the EOF read has released the codec.
        worker.request_buffered(2, false, 1.0);
        assert_eq!(take(&worker).index, 2);
    }

    #[test]
    fn buffered_picture_is_available_while_the_next_decode_is_blocked() {
        let worker = VideoWorker::new(decoder());
        worker.request_buffered(0, false, 1.0);
        assert_eq!(take(&worker).index, 0);
        wait_buffered(&worker, 2);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        worker.with_decoder(|decoder| decoder.gate = Some((entered_tx, resume_rx)));
        worker.request_buffered(1, false, 1.0);
        let entered = entered_rx.recv_timeout(Duration::from_secs(2));
        let frame = worker.take(); // Does not acquire/wait on the decoder mutex.
        resume_tx.send(()).unwrap();
        entered.unwrap();
        assert_eq!(frame.unwrap().unwrap().0.index, 1);
    }

    #[test]
    fn buffered_twice_and_four_times_never_use_future_keyframe_seeks() {
        for rate in [2.0, 4.0] {
            let codec = decoder();
            let forward = codec.forward_seeks.clone();
            let worker = VideoWorker::new(codec);
            worker.request_buffered(0, false, rate);
            assert_eq!(take(&worker).index, 0);
            wait_buffered(&worker, 2);
            worker.request_buffered(2, false, rate);
            assert_eq!(take(&worker).index, 2);
            assert_eq!(forward.load(Ordering::SeqCst), 0);
            assert_eq!(worker.future_index(), None);
        }
    }

    #[test]
    fn buffered_playback_restores_after_a_sparse_future_keyframe() {
        let codec = decoder();
        let backwards = codec.seeks.clone();
        let worker = VideoWorker::new(codec);
        worker.request_buffered(60, false, 12.0);
        wait_future(&worker, 240);
        worker.request_buffered(60, false, 4.0);
        assert!(take(&worker).index <= 60);
        assert_eq!(backwards.load(Ordering::SeqCst), 1);
        assert_eq!(worker.future_index(), None);
    }

    #[test]
    fn sparse_rate_selected_during_a_buffered_decode_never_publishes_a_future_frame() {
        let mut codec = decoder();
        codec.gate_at = Some(1);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        codec.gate = Some((entered_tx, resume_rx));
        let worker = VideoWorker::new(codec);
        worker.request_buffered(0, false, 4.0);
        assert_eq!(take(&worker).index, 0);
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.request_at_rate(0, false, 12.0);
        resume_tx.send(()).unwrap();
        let end = Instant::now() + Duration::from_secs(2);
        while worker.future_index() != Some(1) {
            assert!(
                Instant::now() < end,
                "in-flight frame was not held for its deadline"
            );
            std::thread::yield_now();
        }
        assert!(
            worker.take().is_none(),
            "frame decoded for the old rate appeared early"
        );
        worker.request_at_rate(1, false, 12.0);
        assert_eq!(take(&worker).index, 1);
    }

    #[test]
    fn sparse_keyframe_is_never_displayed_before_its_audio_deadline() {
        let codec = decoder();
        let forward = codec.forward_seeks.clone();
        let worker = VideoWorker::new(codec);
        worker.request_at_rate(60, false, 12.0);
        wait_future(&worker, 240);
        for target in [60, 70, 100, 200, 239] {
            worker.request_at_rate(target, false, 12.0);
            assert!(worker.take().is_none(), "future picture displayed early");
        }
        assert_eq!(forward.load(Ordering::SeqCst), 1, "re-seek while waiting");
        worker.request_at_rate(240, false, 12.0);
        assert_eq!(take(&worker).index, 240);
    }

    #[test]
    fn four_times_cancels_a_future_preview_and_restores_current_timeline() {
        let codec = decoder();
        let backward = codec.seeks.clone();
        let worker = VideoWorker::new(codec);
        worker.request_at_rate(60, false, 12.0);
        wait_future(&worker, 240);
        worker.with_decoder(|_| {
            // Force target replacement while the worker cannot acquire the
            // codec, so restoration cannot be lost by request coalescing.
            worker.request_at_rate(65, false, 4.0);
            worker.request_at_rate(66, false, 4.0);
        });
        assert!(take(&worker).index < 240);
        assert_eq!(backward.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn twice_and_four_times_use_the_same_continuous_recovery() {
        for rate in [2.0, 4.0] {
            let codec = decoder();
            let forward = codec.forward_seeks.clone();
            let backward = codec.seeks.clone();
            let worker = VideoWorker::new(codec);
            worker.request_at_rate(100, false, rate);
            assert_eq!(take(&worker).index, 0);
            assert_eq!(worker.future_index(), None);
            worker.request_at_rate(300, true, rate);
            assert_eq!(take(&worker).index, 200);
            worker.request_at_rate(400, true, rate);
            assert_eq!(take(&worker).index, 201);
            assert_eq!(backward.load(Ordering::SeqCst), 1);
            assert_eq!(forward.load(Ordering::SeqCst), 0);
        }
    }

    #[test]
    fn buffered_four_times_keeps_presenting_while_decoder_is_behind() {
        let mut codec = decoder();
        let backward = codec.seeks.clone();
        let forward = codec.forward_seeks.clone();
        let requests = codec.clock_requests.clone();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        codec.gate_at = Some(1);
        codec.gate = Some((entered_tx, resume_rx));
        let worker = VideoWorker::new(codec);
        worker.request_buffered(180, true, 4.0);
        let entered = entered_rx.recv_timeout(Duration::from_secs(2));
        let first = worker.take();
        resume_tx.send(()).unwrap();
        entered.unwrap();
        assert_eq!(first.unwrap().unwrap().0.index, 0);
        worker.request_buffered(184, false, 4.0);
        assert!(take(&worker).index > 0);
        assert!(requests.load(Ordering::SeqCst) >= 2);
        assert_eq!(backward.load(Ordering::SeqCst), 0);
        assert_eq!(forward.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn buffered_four_times_keeps_queued_picture_when_the_clock_advances() {
        let worker = VideoWorker::new(decoder());
        worker.request_buffered(0, false, 4.0);
        wait_buffered(&worker, 2);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        worker.with_decoder(|decoder| decoder.gate = Some((entered_tx, resume_rx)));
        worker.request_buffered(96, false, 4.0);
        let entered = entered_rx.recv_timeout(Duration::from_secs(2));
        let old = worker.take();
        resume_tx.send(()).unwrap();
        entered.unwrap();
        assert_eq!(old.unwrap().unwrap().0.index, 2);
        assert!(take(&worker).index > 2);
    }

    #[test]
    fn speed_change_during_forward_seek_restores_even_at_the_same_target() {
        let mut codec = decoder();
        let backward = codec.seeks.clone();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        codec.gate = Some((entered_tx, resume_rx));
        let worker = VideoWorker::new(codec);
        worker.request_at_rate(60, false, 12.0);
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.request_at_rate(60, false, 4.0);
        resume_tx.send(()).unwrap();
        assert!(
            take(&worker).index <= 60,
            "in-flight future keyframe leaked"
        );
        assert_eq!(backward.load(Ordering::SeqCst), 1);
        assert_eq!(worker.future_index(), None);
    }
}
