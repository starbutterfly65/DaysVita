//! A single spare output buffer; codec reference pictures are never pooled here.
#[derive(Default)]
pub(super) struct PixelPool {
    spare: Vec<u8>,
}
impl PixelPool {
    pub fn take(&mut self, size: usize) -> (Vec<u8>, bool) {
        if self.spare.capacity() >= size {
            (std::mem::take(&mut self.spare), true)
        } else {
            self.spare = Vec::new();
            (Vec::with_capacity(size), false)
        }
    }
    pub fn recycle(&mut self, mut bytes: Vec<u8>, limit: usize) {
        bytes.clear();
        if bytes.capacity() <= limit && bytes.capacity() >= self.spare.capacity() {
            self.spare = bytes;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn two_outputs_recycle_without_overwriting_the_displayed_frame() {
        let mut pool = PixelPool::default();
        let (mut first, reused) = pool.take(800 * 452 * 3 / 2);
        assert!(!reused);
        first.resize(800 * 452 * 3 / 2, 17);
        let pointer = first.as_ptr();
        let (mut current, reused) = pool.take(first.len());
        assert!(!reused);
        current.resize(first.len(), 29);
        let length = first.len();
        pool.recycle(first, length);
        let (mut next, reused) = pool.take(length);
        assert!(reused);
        assert_eq!(next.as_ptr(), pointer);
        next.resize(length, 42);
        assert!(current.iter().all(|&byte| byte == 29));
        // A resolution/format change must not retain an oversized old buffer.
        pool.recycle(next, 1024);
        let (_, reused) = pool.take(1024);
        assert!(!reused);
    }
}
