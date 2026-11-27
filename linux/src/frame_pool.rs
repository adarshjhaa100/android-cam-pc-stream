//! The fixed-capacity encoded-frame pool.
//!
//! The receive path never allocates: every incoming frame is copied into a
//! pre-allocated slot exactly once, moved through a bounded channel, and
//! returned to the pool when the pipeline consumer drops its handle. Pool
//! exhaustion is an operational condition that drops the frame, counts it,
//! and asks the phone for a keyframe; it is never an allocation.

use std::sync::{Arc, Mutex};

/// Maximum bytes of one encoded frame, from the protocol limits.
pub const FRAME_BYTES_MAX: u32 = 16 * 1024 * 1024;

/// Number of slots. It matches `FRAME_QUEUE_DEPTH_MAX` so that a full queue
/// and an exhausted pool degrade at the same point.
pub const FRAME_POOL_SLOTS: u32 = 4;

/// Frame flag: keyframe (IDR).
pub const FRAME_FLAG_KEYFRAME: u32 = 1;

/// Frame flag: codec configuration bytes (SPS/PPS or VPS/SPS/PPS).
pub const FRAME_FLAG_CODEC_CONFIG: u32 = 2;

/// Metadata carried with every pooled frame.
#[derive(Clone, Copy, Debug)]
pub struct FrameMeta {
    /// Encoded payload bytes, 1..=`FRAME_BYTES_MAX`.
    pub frame_bytes: u32,
    /// Unix wall-clock microseconds stamped by the sender at capture.
    pub pts_us: u64,
    /// Frame flags, a combination of the `FRAME_FLAG_*` values.
    pub flags: u32,
}

impl FrameMeta {
    /// Returns whether the keyframe flag is set.
    #[must_use]
    pub fn is_keyframe(self) -> bool {
        self.flags & FRAME_FLAG_KEYFRAME != 0
    }

    /// Returns whether the codec-config flag is set.
    #[must_use]
    pub fn is_codec_config(self) -> bool {
        self.flags & FRAME_FLAG_CODEC_CONFIG != 0
    }
}

/// Ways a pool acquisition can fail.
#[derive(Debug, PartialEq, Eq)]
pub enum FramePoolError {
    /// Every slot is referenced by a queued frame.
    Exhausted,
    /// The frame size exceeds the protocol maximum.
    FrameTooLarge(u32),
}

struct PoolInner {
    free_indices: Vec<u32>,
    slots: Vec<Box<[u8; FRAME_BYTES_MAX as usize]>>,
}

/// A pool of `FRAME_POOL_SLOTS` buffers of `FRAME_BYTES_MAX` bytes each.
///
/// Memory is allocated once at construction; 4 slots times 16 MiB is 64 MiB,
/// the price of a no-allocation receive path. The pool is shared through
/// [`FramePoolArc`]; frames hold that arc so dropping a frame returns its
/// slot from any thread.
pub struct FramePool {
    state: Mutex<PoolInner>,
}

/// A pooled frame. Dropping the handle returns the slot to the pool.
#[derive(Debug)]
pub struct FrameHandle {
    pool: FramePoolArc,
    slot_index: u32,
    /// Metadata is public and copyable; the payload is pool-mediated.
    pub meta: FrameMeta,
}

impl std::fmt::Debug for FramePool {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("FramePool").finish_non_exhaustive()
    }
}

/// Shared ownership of a pool; handles keep it alive.
pub type FramePoolArc = Arc<FramePool>;

impl FramePool {
    /// Allocates all slots up front.
    ///
    /// # Panics
    ///
    /// Panics if slot allocation fails; startup is the one place where an
    /// allocation failure is fatal by design.
    #[must_use]
    pub fn new() -> FramePoolArc {
        let mut slots = Vec::with_capacity(FRAME_POOL_SLOTS as usize);
        let mut free_indices = Vec::with_capacity(FRAME_POOL_SLOTS as usize);
        for slot_index in 0..FRAME_POOL_SLOTS {
            slots.push(Box::new(
                [0u8; FRAME_BYTES_MAX as usize],
            ));
            free_indices.push(slot_index);
        }
        Arc::new(FramePool {
            state: Mutex::new(PoolInner {
                free_indices,
                slots,
            }),
        })
    }

    /// Tries to take a free slot for a frame of `meta.frame_bytes`.
    ///
    /// # Errors
    ///
    /// Returns [`FramePoolError::Exhausted`] when no slot is free; the caller
    /// drops the frame, counts it, and requests a keyframe. Returns
    /// [`FramePoolError::FrameTooLarge`] for sizes above the protocol maximum.
    pub fn acquire(
        pool: &FramePoolArc,
        meta: FrameMeta,
    ) -> Result<FrameHandle, FramePoolError> {
        if meta.frame_bytes == 0 || meta.frame_bytes > FRAME_BYTES_MAX {
            return Err(FramePoolError::FrameTooLarge(meta.frame_bytes));
        }
        let mut inner = pool.state.lock().expect("pool lock is not poisoned");
        match inner.free_indices.pop() {
            Some(slot_index) => Ok(FrameHandle {
                pool: Arc::clone(pool),
                slot_index,
                meta,
            }),
            None => Err(FramePoolError::Exhausted),
        }
    }

    /// Copies `payload` into the frame's slot.
    ///
    /// # Panics
    ///
    /// Panics when `payload` is larger than the frame metadata claims; only
    /// protocol-validated callers reach this point.
    pub fn store(pool: &FramePoolArc, frame: &mut FrameHandle, payload: &[u8]) {
        assert!(
            payload.len() <= usize::try_from(frame.meta.frame_bytes).expect("u32 fits usize"),
            "payload fits the frame metadata"
        );
        let mut inner = pool.state.lock().expect("pool lock is not poisoned");
        let slot = inner
            .slots
            .get_mut(frame.slot_index as usize)
            .expect("slot index came from the pool");
        slot[..payload.len()].copy_from_slice(payload);
    }

    /// Runs `reader` against the frame payload while holding the pool lock.
    pub fn with_bytes<R>(
        pool: &FramePoolArc,
        frame: &FrameHandle,
        reader: impl FnOnce(&[u8]) -> R,
    ) -> R {
        let inner = pool.state.lock().expect("pool lock is not poisoned");
        let frame_bytes = usize::try_from(frame.meta.frame_bytes).expect("u32 fits usize");
        let slot = inner
            .slots
            .get(frame.slot_index as usize)
            .expect("slot index came from the pool");
        reader(&slot[..frame_bytes])
    }

    /// Runs `writer` against the mutable frame payload.
    ///
    /// The network reader uses this to read bytes straight into the pool
    /// slot, avoiding any intermediate copy.
    pub fn with_bytes_mut<R>(
        pool: &FramePoolArc,
        frame: &FrameHandle,
        writer: impl FnOnce(&mut [u8]) -> R,
    ) -> R {
        let mut inner = pool.state.lock().expect("pool lock is not poisoned");
        let frame_bytes = usize::try_from(frame.meta.frame_bytes).expect("u32 fits usize");
        let slot = inner
            .slots
            .get_mut(frame.slot_index as usize)
            .expect("slot index came from the pool");
        writer(&mut slot[..frame_bytes])
    }

    /// Number of slots currently free.
    #[must_use]
    pub fn free_slots(pool: &FramePoolArc) -> u32 {
        let inner = pool.state.lock().expect("pool lock is not poisoned");
        inner.free_indices.len() as u32
    }
}

impl Drop for FrameHandle {
    fn drop(&mut self) {
        let mut inner = self.pool.state.lock().expect("pool lock is not poisoned");
        debug_assert!(
            !inner.free_indices.contains(&self.slot_index),
            "a slot is never released twice"
        );
        inner.free_indices.push(self.slot_index);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FrameHandle, FrameMeta, FramePool, FramePoolError, FRAME_BYTES_MAX, FRAME_FLAG_KEYFRAME,
        FRAME_POOL_SLOTS,
    };
    use std::sync::Arc;

    fn small_frame(frame_bytes: u32) -> FrameMeta {
        FrameMeta {
            frame_bytes,
            pts_us: 1_000,
            flags: FRAME_FLAG_KEYFRAME,
        }
    }

    #[test]
    fn acquire_store_read_round_trip() {
        let pool = FramePool::new();
        let mut frame = FramePool::acquire(&pool, small_frame(5)).expect("pool has space");
        FramePool::store(&pool, &mut frame, b"hello");
        let read = FramePool::with_bytes(&pool, &frame, |bytes| bytes.to_vec());
        assert_eq!(read, b"hello");
        assert!(frame.meta.is_keyframe());
    }

    #[test]
    fn exhaustion_and_release() {
        let pool = FramePool::new();
        let mut held: Vec<FrameHandle> = Vec::new();
        for _ in 0..FRAME_POOL_SLOTS {
            held.push(FramePool::acquire(&pool, small_frame(1)).expect("slot"));
        }
        assert_eq!(
            FramePool::acquire(&pool, small_frame(1)),
            Err(FramePoolError::Exhausted)
        );
        drop(held.pop().expect("slot was held"));
        assert!(
            FramePool::acquire(&pool, small_frame(1)).is_ok(),
            "released slot is reusable"
        );
    }

    #[test]
    fn oversized_frame_is_rejected() {
        let pool = FramePool::new();
        assert_eq!(
            FramePool::acquire(&pool, small_frame(FRAME_BYTES_MAX + 1)),
            Err(FramePoolError::FrameTooLarge(FRAME_BYTES_MAX + 1))
        );
    }

    #[test]
    fn arcs_from_new_are_shared() {
        let pool_a: super::FramePoolArc = FramePool::new();
        let pool_b = Arc::clone(&pool_a);
        let frame = FramePool::acquire(&pool_b, small_frame(2)).expect("slot");
        assert_eq!(FramePool::free_slots(&pool_a), FRAME_POOL_SLOTS - 1);
        drop(frame);
        assert_eq!(FramePool::free_slots(&pool_a), FRAME_POOL_SLOTS);
    }
}
