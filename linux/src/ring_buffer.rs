//! A fixed-capacity byte ring.
//!
//! The log path uses this to stage formatted lines before copying them into
//! the log entry ring, so formatting never allocates and never grows beyond
//! a compile-time bound. Producers that overflow lose bytes and the ring
//! records that fact, so callers can mark truncated output. The ring has a
//! single owner at a time, which is all the log path needs, and it keeps
//! the implementation free of atomics and interior mutability.

/// A bounded byte ring of `CAPACITY` bytes.
///
/// Capacity is a power of two so that index wrapping is a mask, never a
/// modulo branch.
pub struct ByteRing<const CAPACITY: usize> {
    bytes: [u8; CAPACITY],
    // Read and write cursors are monotonic; the ring slots are masked.
    read_cursor: usize,
    write_cursor: usize,
    lost_bytes: usize,
}

impl<const CAPACITY: usize> ByteRing<CAPACITY> {
    /// Creates an empty ring.
    #[must_use]
    pub const fn new() -> Self {
        assert!(
            CAPACITY.is_power_of_two(),
            "ring capacity must be a power of two"
        );
        ByteRing {
            bytes: [0; CAPACITY],
            read_cursor: 0,
            write_cursor: 0,
            lost_bytes: 0,
        }
    }

    /// Returns the number of bytes currently stored.
    #[must_use]
    pub fn len(&self) -> usize {
        let used = self.write_cursor - self.read_cursor;
        debug_assert!(used <= CAPACITY, "ring invariant: used bytes within capacity");
        used
    }

    /// Returns `true` when no bytes are stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the number of bytes lost to overflow since the last reset.
    #[must_use]
    pub fn lost_bytes(&self) -> usize {
        self.lost_bytes
    }

    /// Appends as many of `bytes` as fit; overflow is counted in `lost_bytes`.
    ///
    /// Accepts a partial write instead of failing so that a producer can
    /// always make progress; callers check `lost_bytes` to detect truncation.
    pub fn push(&mut self, bytes: &[u8]) {
        let write = self.write_cursor;
        let used = self.len();
        let free = CAPACITY - used;
        let take = bytes.len().min(free);
        for (offset, byte) in bytes.iter().take(take).enumerate() {
            self.bytes[(write + offset) & (CAPACITY - 1)] = *byte;
        }
        if bytes.len() > free {
            self.lost_bytes += bytes.len() - free;
        }
        self.write_cursor += take;
    }

    /// Removes up to `out.len()` bytes; returns how many were copied.
    pub fn pop(&mut self, out: &mut [u8]) -> usize {
        let read = self.read_cursor;
        let stored = self.len();
        let take = stored.min(out.len());
        for (offset, slot) in out.iter_mut().take(take).enumerate() {
            *slot = self.bytes[(read + offset) & (CAPACITY - 1)];
        }
        self.read_cursor += take;
        take
    }

    /// Clears stored bytes and the lost-byte counter.
    pub fn reset(&mut self) {
        self.read_cursor = self.write_cursor;
        self.lost_bytes = 0;
    }
}

impl<const CAPACITY: usize> Default for ByteRing<CAPACITY> {
    fn default() -> Self {
        Self::new()
    }
}

/// Writes formatted text into a [`ByteRing`] without allocating.
///
/// Formatting stops at `line_bytes_max` so no single line can grow the
/// staging ring beyond a known bound.
pub struct RingLineWriter<'ring, const CAPACITY: usize> {
    ring: &'ring mut ByteRing<CAPACITY>,
    written_bytes: usize,
}

impl<'ring, const CAPACITY: usize> RingLineWriter<'ring, CAPACITY> {
    /// Maximum bytes a single line may occupy in the staging ring.
    pub const LINE_BYTES_MAX: usize = CAPACITY / 4;

    /// Creates a writer that appends into `ring`.
    #[must_use]
    pub fn new(ring: &'ring mut ByteRing<CAPACITY>) -> Self {
        RingLineWriter {
            ring,
            written_bytes: 0,
        }
    }
}

impl<const CAPACITY: usize> std::fmt::Write for RingLineWriter<'_, CAPACITY> {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        let budget = Self::LINE_BYTES_MAX.saturating_sub(self.written_bytes);
        if budget == 0 {
            return Err(std::fmt::Error);
        }
        let take = text.len().min(budget);
        self.ring.push(&text.as_bytes()[..take]);
        self.written_bytes += take;
        if take < text.len() {
            // Signal truncation to the caller without failing the line.
            self.ring.push(b"+");
            self.written_bytes += 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{ByteRing, RingLineWriter};
    use std::fmt::Write as _;

    #[test]
    fn push_then_pop_round_trips() {
        let mut ring = ByteRing::<64>::new();
        ring.push(b"hello, ");
        ring.push(b"world");
        let mut out = [0u8; 32];
        let taken = ring.pop(&mut out);
        assert_eq!(taken, 12);
        assert_eq!(&out[..12], b"hello, world");
        assert!(ring.is_empty());
    }

    #[test]
    fn wraparound_preserves_order() {
        let mut ring = ByteRing::<16>::new();
        ring.push(b"0123456789abcdef");
        assert!(!ring.is_empty());
        let mut out = [0u8; 4];
        assert_eq!(ring.pop(&mut out), 4);
        assert_eq!(&out, b"0123");
        // The next writes wrap around the end of the backing array.
        ring.push(b"ghij");
        let mut rest = [0u8; 16];
        let taken = ring.pop(&mut rest);
        assert_eq!(taken, 12);
        assert_eq!(&rest[..12], b"456789abcdefghij");
        assert!(ring.is_empty());
    }

    #[test]
    fn overflow_counts_lost_bytes() {
        let mut ring = ByteRing::<8>::new();
        ring.push(b"0123456789ABCDEF");
        assert_eq!(ring.len(), 8);
        assert_eq!(ring.lost_bytes(), 8);
        let mut out = [0u8; 8];
        ring.pop(&mut out);
        assert_eq!(&out, b"01234567");
        ring.reset();
        assert_eq!(ring.lost_bytes(), 0);
    }

    #[test]
    fn formatted_line_truncates_at_bound() {
        let mut ring = ByteRing::<256>::new();
        {
            let mut writer = RingLineWriter::new(&mut ring);
            for word in ["a", "very", "long", "line"] {
                let _ = writer.write_str(word);
                let _ = writer.write_char(' ');
            }
        }
        let mut out = [0u8; 256];
        let taken = ring.pop(&mut out);
        assert!(taken <= RingLineWriter::<256>::LINE_BYTES_MAX);
        assert!(out[..taken].starts_with(b"a very long line "));
    }
}
