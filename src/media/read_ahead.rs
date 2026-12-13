//! Bounded raw-byte read ahead, independent of FFmpeg and its decoder threads.
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub trait ReadSeek: Read + Seek + Send {}
impl<T: Read + Seek + Send> ReadSeek for T {}

struct Block {
    offset: u64,
    bytes: Vec<u8>,
}

/// Two reusable byte windows and at most one pending request. Seeking discards
/// a stale response before scheduling another; the queue never grows. Drop
/// cancels between bounded reads and joins before the archive can be released.
pub struct ReadAhead {
    requests: Option<mpsc::SyncSender<Block>>,
    responses: mpsc::Receiver<io::Result<Block>>,
    worker: Option<JoinHandle<()>>,
    cancelled: Arc<AtomicBool>,
    cache: Block,
    pending: bool,
    position: u64,
    len: u64,
    window: usize,
    pub waits: Duration,
    pub misses: usize,
    pub discarded_bytes: usize,
    pub bytes_served: u64,
}

impl ReadAhead {
    pub fn new(mut source: Box<dyn ReadSeek>, window: usize) -> io::Result<Self> {
        if window == 0 || window > 4 * 1024 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid IO window",
            ));
        }
        let len = source.seek(SeekFrom::End(0))?;
        source.seek(SeekFrom::Start(0))?;
        let (requests, rx) = mpsc::sync_channel::<Block>(1);
        let (tx, responses) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        let worker = std::thread::Builder::new()
            .name("media-io".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                while let Ok(mut block) = rx.recv() {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let result = (|| {
                        source.seek(SeekFrom::Start(block.offset))?;
                        let size = (len.saturating_sub(block.offset)).min(window as u64) as usize;
                        block.bytes.resize(size, 0);
                        let mut done = 0;
                        while done < size {
                            if stop.load(Ordering::Acquire) {
                                return Err(io::Error::new(
                                    io::ErrorKind::Interrupted,
                                    "IO cancelled",
                                ));
                            }
                            let end = (done + 256 * 1024).min(size);
                            match source.read(&mut block.bytes[done..end]) {
                                Ok(0) => {
                                    return Err(io::Error::new(
                                        io::ErrorKind::UnexpectedEof,
                                        "media truncated",
                                    ))
                                }
                                Ok(n) => done += n,
                                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                                Err(err) => return Err(err),
                            }
                        }
                        Ok(block)
                    })();
                    if tx.send(result).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            requests: Some(requests),
            responses,
            worker: Some(worker),
            cancelled,
            cache: Block {
                offset: 0,
                bytes: Vec::with_capacity(window),
            },
            pending: false,
            position: 0,
            len,
            window,
            waits: Duration::ZERO,
            misses: 0,
            discarded_bytes: 0,
            bytes_served: 0,
        })
    }

    fn request(&mut self, offset: u64, mut bytes: Vec<u8>) -> io::Result<()> {
        bytes.clear();
        self.requests
            .as_ref()
            .ok_or_else(|| io::Error::other("IO closed"))?
            .send(Block { offset, bytes })
            .map_err(|_| io::Error::other("IO worker stopped"))?;
        self.pending = true;
        Ok(())
    }

    /// Prime the existing windows on the preparation thread, without advancing
    /// the consumer cursor or allocating a second set at handoff.
    pub fn warm(&mut self) -> io::Result<()> {
        if self.len > 0 && self.cache.bytes.is_empty() {
            self.fill()?;
        }
        Ok(())
    }

    fn fill(&mut self) -> io::Result<()> {
        self.misses += 1;
        if !self.pending {
            self.request(self.position, Vec::with_capacity(self.window))?;
        }
        loop {
            let began = Instant::now();
            let result = self
                .responses
                .recv()
                .map_err(|_| io::Error::other("IO worker stopped"));
            self.waits += began.elapsed();
            self.pending = false;
            let block = result??;
            let end = block.offset + block.bytes.len() as u64;
            if self.position < block.offset || self.position >= end {
                self.discarded_bytes += block.bytes.len();
                self.request(self.position, block.bytes)?;
                continue;
            }
            let old = std::mem::replace(&mut self.cache, block);
            if end < self.len {
                self.request(end, old.bytes)?;
            }
            return Ok(());
        }
    }
}

impl Read for ReadAhead {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() || self.position >= self.len {
            return Ok(0);
        }
        let end = self.cache.offset + self.cache.bytes.len() as u64;
        if self.position < self.cache.offset || self.position >= end {
            self.fill()?;
        }
        let at = (self.position - self.cache.offset) as usize;
        let count = out.len().min(self.cache.bytes.len() - at);
        out[..count].copy_from_slice(&self.cache.bytes[at..at + count]);
        self.position += count as u64;
        self.bytes_served += count as u64;
        Ok(count)
    }
}

impl Seek for ReadAhead {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(n) => i128::from(n),
            SeekFrom::Current(n) => i128::from(self.position) + i128::from(n),
            SeekFrom::End(n) => i128::from(self.len) + i128::from(n),
        };
        if !(0..=i128::from(self.len)).contains(&target) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek outside media",
            ));
        }
        self.position = target as u64;
        Ok(self.position)
    }
}

impl Drop for ReadAhead {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        self.requests.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn warming_transfers_windows_without_advancing_or_reading_the_prefix_twice() {
        use std::sync::atomic::AtomicUsize;
        struct Counted {
            source: Cursor<Vec<u8>>,
            bytes: Arc<AtomicUsize>,
        }
        impl Read for Counted {
            fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
                let n = self.source.read(output)?;
                self.bytes.fetch_add(n, Ordering::SeqCst);
                Ok(n)
            }
        }
        impl Seek for Counted {
            fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
                self.source.seek(from)
            }
        }
        let reads = Arc::new(AtomicUsize::new(0));
        let data: Vec<_> = (0..4096).map(|n| (n % 251) as u8).collect();
        let mut prepared = ReadAhead::new(
            Box::new(Counted {
                source: Cursor::new(data.clone()),
                bytes: reads.clone(),
            }),
            256,
        )
        .unwrap();
        prepared.warm().unwrap();
        assert_eq!(prepared.position, 0);
        let pointer = prepared.cache.bytes.as_ptr();
        let mut active = prepared;
        let mut header = [0; 128];
        active.read_exact(&mut header).unwrap();
        assert_eq!(header, data[..128]);
        assert_eq!(active.cache.bytes.as_ptr(), pointer);
        assert!(reads.load(Ordering::SeqCst) <= 512);
        active.seek(SeekFrom::Start(0)).unwrap();
        active.read_exact(&mut header).unwrap();
        assert_eq!(active.cache.bytes.as_ptr(), pointer);
        active.seek(SeekFrom::Start(2048)).unwrap();
        active.read_exact(&mut header).unwrap();
        assert_eq!(header, data[2048..2176]);
    }

    #[test]
    fn random_seeks_and_window_edges_match_source() {
        let data: Vec<u8> = (0..8193).map(|n| (n % 251) as u8).collect();
        let mut io = ReadAhead::new(Box::new(Cursor::new(data.clone())), 257).unwrap();
        for at in [0, 255, 257, 4000, 20, 8192, 0, 8193] {
            io.seek(SeekFrom::Start(at)).unwrap();
            let mut got = vec![0; (data.len() - at as usize).min(600)];
            io.read_exact(&mut got).unwrap();
            assert_eq!(got, data[at as usize..at as usize + got.len()]);
        }
        assert_eq!(io.read(&mut [0; 1]).unwrap(), 0);
        assert!(io.seek(SeekFrom::End(1)).is_err());
        assert!(io.seek(SeekFrom::Start(u64::MAX)).is_err());
    }

    #[test]
    fn drop_joins_an_unconsumed_prefetch_and_errors_propagate() {
        for _ in 0..25 {
            let mut io = ReadAhead::new(Box::new(Cursor::new(vec![3; 4096])), 256).unwrap();
            assert_eq!(io.read(&mut [0; 4]).unwrap(), 4);
        }
        struct Broken(Cursor<Vec<u8>>);
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("injected failure"))
            }
        }
        impl Seek for Broken {
            fn seek(&mut self, p: SeekFrom) -> io::Result<u64> {
                self.0.seek(p)
            }
        }
        let mut io = ReadAhead::new(Box::new(Broken(Cursor::new(vec![0; 4096]))), 256).unwrap();
        assert!(io.read(&mut [0; 4]).is_err());
    }
}
