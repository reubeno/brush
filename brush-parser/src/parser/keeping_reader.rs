//! A reader that keeps what's read through it.

use std::io::{self, BufRead, Read};

/// Reads from another reader, keeping all that was read. It takes over whole buffers, but only asks
/// for the next once the last is used up, so it reads no further ahead than the other reader does.
pub(super) struct KeepingReader<'a, R> {
    inner: &'a mut R,
    /// All the input read from `inner`.
    pub(super) kept: Vec<u8>,
    /// How much of `kept` has been consumed.
    consumed: usize,
}

impl<'a, R: BufRead> KeepingReader<'a, R> {
    pub(super) const fn new(inner: &'a mut R) -> Self {
        Self {
            inner,
            kept: vec![],
            consumed: 0,
        }
    }
}

impl<R: BufRead> BufRead for KeepingReader<'_, R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.consumed >= self.kept.len() {
            let buffer = self.inner.fill_buf()?;
            let len = buffer.len();
            self.kept.extend_from_slice(buffer);
            self.inner.consume(len);
        }
        Ok(self.kept.get(self.consumed..).unwrap_or_default())
    }

    fn consume(&mut self, amount: usize) {
        self.consumed += amount;
    }
}

impl<R: BufRead> Read for KeepingReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let amount = self.fill_buf()?.read(buffer)?;
        self.consume(amount);
        Ok(amount)
    }
}
