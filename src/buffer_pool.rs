//! Bounded cross-thread byte buffer pool backed by `Vec<u8>` reuse.

use bytes::{BufMut, Bytes};
use std::cell::RefCell;
use std::fmt;
use std::io;
use std::ops::{Deref, DerefMut};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

#[cfg(test)]
use std::sync::Arc;

const BUCKET_CAPS: [usize; 15] = [
    256, 512, 1_024, 2_048, 4_096, 8_192, 16_384, 32_768, 65_536, 131_072, 262_144, 524_288,
    1_048_576, 2_097_152, 4_194_304,
];
const BUCKET_MAX_ENTRIES: [usize; 15] =
    [256, 256, 128, 128, 128, 64, 64, 32, 32, 16, 16, 8, 8, 4, 4];
const MIN_COPY_BYTES_POOLED: usize = 64;

/// Largest buffer capacity retained in the cross-thread byte pool.
pub const MAX_POOLED_BYTES: usize = 4_194_304;

static GLOBAL_POOL: LazyLock<ByteVecPoolInner> = LazyLock::new(ByteVecPoolInner::new);

// Buckets up to 4 KiB (datagrams, audio, control payloads) get per-thread magazines, so
// high-rate takes and returns skip the shared bucket lock. One thread retains at most
// MAGAZINE_CAPACITY * (256 + 512 + 1_024 + 2_048 + 4_096) bytes = 62 KiB.
const MAGAZINE_BUCKETS: usize = 5;
const MAGAZINE_CAPACITY: usize = 8;
const MAGAZINE_BATCH: usize = 4;

const MIN_BUCKET_SHIFT: u32 = 8;

const _: () = {
    assert!(BUCKET_CAPS[0] == (1usize << MIN_BUCKET_SHIFT));
    let mut idx = 1;
    while idx < BUCKET_CAPS.len() {
        assert!(BUCKET_CAPS[idx] == BUCKET_CAPS[idx - 1] * 2);
        idx += 1;
    }
    assert!(BUCKET_CAPS[BUCKET_CAPS.len() - 1] == MAX_POOLED_BYTES);
    assert!(MAGAZINE_BUCKETS <= BUCKET_CAPS.len());
    assert!(MAGAZINE_BATCH > 0 && MAGAZINE_BATCH <= MAGAZINE_CAPACITY);
};

thread_local! {
    static MAGAZINES: RefCell<Magazines> =
        const { RefCell::new(Magazines([const { Vec::new() }; MAGAZINE_BUCKETS])) };
}

/// Per-thread stacks of cleared buffers for the small global buckets.
struct Magazines([Vec<Vec<u8>>; MAGAZINE_BUCKETS]);

impl Magazines {
    fn take(&mut self, idx: usize) -> Vec<u8> {
        let magazine = &mut self.0[idx];
        if magazine.is_empty() {
            if magazine.capacity() < MAGAZINE_CAPACITY {
                magazine.reserve_exact(MAGAZINE_CAPACITY);
            }
            GLOBAL_POOL.refill(idx, magazine);
        }
        let buf = magazine
            .pop()
            .unwrap_or_else(|| Vec::with_capacity(BUCKET_CAPS[idx]));
        debug_assert!(buf.is_empty());
        debug_assert!(buf.capacity() >= BUCKET_CAPS[idx]);
        buf
    }

    fn put(&mut self, idx: usize, buf: Vec<u8>) {
        debug_assert!(buf.is_empty());
        let magazine = &mut self.0[idx];
        if magazine.len() >= MAGAZINE_CAPACITY {
            GLOBAL_POOL.flush(idx, magazine, MAGAZINE_CAPACITY - MAGAZINE_BATCH);
        } else if magazine.capacity() < MAGAZINE_CAPACITY {
            magazine.reserve_exact(MAGAZINE_CAPACITY);
        }
        magazine.push(buf);
        assert!(magazine.len() <= MAGAZINE_CAPACITY);
    }
}

impl Drop for Magazines {
    fn drop(&mut self) {
        for (idx, magazine) in self.0.iter_mut().enumerate() {
            if !magazine.is_empty() {
                GLOBAL_POOL.flush(idx, magazine, 0);
            }
        }
    }
}

fn take_global(min_capacity: usize) -> Vec<u8> {
    if let Some(idx) = bucket_for_take(min_capacity)
        && idx < MAGAZINE_BUCKETS
        && let Ok(buf) = MAGAZINES.try_with(|magazines| magazines.borrow_mut().take(idx))
    {
        return buf;
    }
    GLOBAL_POOL.take_raw(min_capacity)
}

fn return_global(mut buf: Vec<u8>) {
    let Some(idx) = bucket_for_return(buf.capacity()) else {
        return;
    };
    buf.clear();
    if idx >= MAGAZINE_BUCKETS {
        GLOBAL_POOL.return_to_bucket(idx, buf);
        return;
    }
    // The thread-local slot is gone during thread exit. Return straight to the shared bucket then.
    let mut slot = Some(buf);
    let stored = MAGAZINES.try_with(|magazines| {
        if let Some(buf) = slot.take() {
            magazines.borrow_mut().put(idx, buf);
        }
    });
    if stored.is_err()
        && let Some(buf) = slot
    {
        GLOBAL_POOL.return_to_bucket(idx, buf);
    }
}

const fn bucket_for_take(min_capacity: usize) -> Option<usize> {
    if min_capacity <= BUCKET_CAPS[0] {
        return Some(0);
    }
    if min_capacity > MAX_POOLED_BYTES {
        return None;
    }
    Some(((min_capacity - 1).ilog2() - (MIN_BUCKET_SHIFT - 1)) as usize)
}

const fn bucket_for_return(capacity: usize) -> Option<usize> {
    if capacity < BUCKET_CAPS[0] || capacity > MAX_POOLED_BYTES {
        return None;
    }
    Some((capacity.ilog2() - MIN_BUCKET_SHIFT) as usize)
}

#[derive(Debug)]
struct ByteVecPoolInner {
    // ponytail: Per-bucket mutexes keep lock scopes to one Vec::pop/push. Per-thread magazines absorb contention on the small global buckets.
    buckets: [Mutex<Vec<Vec<u8>>>; BUCKET_CAPS.len()],
}

impl ByteVecPoolInner {
    fn new() -> Self {
        Self {
            buckets: std::array::from_fn(|_| Mutex::new(Vec::new())),
        }
    }

    fn bucket(&self, idx: usize) -> MutexGuard<'_, Vec<Vec<u8>>> {
        self.buckets[idx]
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Moves up to `MAGAZINE_BATCH` buffers from bucket `idx` into `magazine`.
    fn refill(&self, idx: usize, magazine: &mut Vec<Vec<u8>>) {
        let mut bucket = self.bucket(idx);
        let keep = bucket.len().saturating_sub(MAGAZINE_BATCH);
        magazine.extend(bucket.drain(keep..));
    }

    /// Moves `magazine[keep..]` into bucket `idx` up to its entry limit and frees the rest.
    fn flush(&self, idx: usize, magazine: &mut Vec<Vec<u8>>, keep: usize) {
        debug_assert!(keep <= magazine.len());
        {
            let mut bucket = self.bucket(idx);
            let room = BUCKET_MAX_ENTRIES[idx].saturating_sub(bucket.len());
            let end = magazine.len().min(keep.saturating_add(room));
            bucket.extend(magazine.drain(keep..end));
            assert!(bucket.len() <= BUCKET_MAX_ENTRIES[idx]);
        }
        magazine.truncate(keep);
    }

    fn take_raw(&self, min_capacity: usize) -> Vec<u8> {
        if let Some(idx) = bucket_for_take(min_capacity) {
            let recycled = self.bucket(idx).pop();
            if let Some(buf) = recycled {
                debug_assert!(buf.is_empty());
                debug_assert!(buf.capacity() >= BUCKET_CAPS[idx]);
                return buf;
            }
            return Vec::with_capacity(BUCKET_CAPS[idx]);
        }
        Vec::with_capacity(min_capacity)
    }

    #[cfg(test)]
    fn return_raw(&self, mut buf: Vec<u8>) {
        let Some(idx) = bucket_for_return(buf.capacity()) else {
            return;
        };
        buf.clear();
        self.return_to_bucket(idx, buf);
    }

    fn return_to_bucket(&self, idx: usize, buf: Vec<u8>) {
        debug_assert!(buf.is_empty());
        let rejected = {
            let mut bucket = self.bucket(idx);
            if bucket.len() < BUCKET_MAX_ENTRIES[idx] {
                bucket.push(buf);
                None
            } else {
                Some(buf)
            }
        };
        drop(rejected);
    }

    #[cfg(test)]
    fn pooled_count(&self) -> usize {
        self.buckets
            .iter()
            .map(|bucket| bucket.lock().unwrap_or_else(PoisonError::into_inner).len())
            .sum()
    }
}

#[derive(Clone, Debug)]
enum PoolRef {
    Global,
    #[cfg(test)]
    Local(Arc<ByteVecPoolInner>),
}

impl PoolRef {
    fn take_raw(&self, min_capacity: usize) -> Vec<u8> {
        match self {
            Self::Global => take_global(min_capacity),
            #[cfg(test)]
            Self::Local(inner) => inner.take_raw(min_capacity),
        }
    }

    fn return_raw(&self, buf: Vec<u8>) {
        match self {
            Self::Global => return_global(buf),
            #[cfg(test)]
            Self::Local(inner) => inner.return_raw(buf),
        }
    }

    #[cfg(test)]
    fn inner(&self) -> &ByteVecPoolInner {
        match self {
            Self::Global => &GLOBAL_POOL,
            Self::Local(inner) => inner,
        }
    }
}

/// Bounded cross-thread pool of reusable byte buffers (`Vec<u8>`).
#[derive(Clone, Debug)]
pub struct ByteVecPool {
    pool: PoolRef,
}

#[cfg(test)]
impl Default for ByteVecPool {
    fn default() -> Self {
        Self::new()
    }
}

impl ByteVecPool {
    /// Creates an isolated pool instance (primarily for unit tests).
    #[cfg(test)]
    pub fn new() -> Self {
        Self {
            pool: PoolRef::Local(Arc::new(ByteVecPoolInner::new())),
        }
    }

    /// Returns a handle backed by the process-wide pool.
    pub const fn global() -> Self {
        Self {
            pool: PoolRef::Global,
        }
    }

    /// Acquires a cleared `PooledVec` with capacity at least `min_capacity`.
    pub fn take(&self, min_capacity: usize) -> PooledVec {
        let buf = self.pool.take_raw(min_capacity);
        debug_assert!(buf.is_empty());
        debug_assert!(buf.capacity() >= min_capacity);
        PooledVec {
            buf,
            pool: self.pool.clone(),
        }
    }

    /// Wraps an existing `Vec<u8>` so its backing allocation returns to this pool on drop.
    pub fn adopt(&self, buf: Vec<u8>) -> PooledVec {
        PooledVec {
            buf,
            pool: self.pool.clone(),
        }
    }

    /// Copies `slice` into a pooled buffer and returns an immutable [`Bytes`] handle.
    pub fn copy_bytes(&self, slice: &[u8]) -> Bytes {
        if slice.is_empty() {
            return Bytes::new();
        }
        if slice.len() < MIN_COPY_BYTES_POOLED || slice.len() > MAX_POOLED_BYTES {
            return Bytes::copy_from_slice(slice);
        }
        let mut buf = self.take(slice.len());
        buf.extend_from_slice(slice);
        buf.into_bytes()
    }

    /// Wraps an existing `Vec<u8>` into a pooled [`Bytes`] handle.
    pub fn adopt_bytes(&self, vec: Vec<u8>) -> Bytes {
        if vec.is_empty() {
            drop(self.adopt(vec));
            return Bytes::new();
        }
        if bucket_for_return(vec.capacity()).is_none() {
            return Bytes::from(vec);
        }
        self.adopt(vec).into_bytes()
    }

    /// Encodes a protobuf message into a pooled buffer.
    pub fn encode_prost<M: prost::Message>(&self, message: &M) -> PooledVec {
        let len = message.encoded_len();
        let mut buf = self.take(len);
        message
            .encode(&mut buf)
            .expect("Vec<u8> prost encoding must succeed");
        buf
    }

    /// Reads exactly `len` bytes from `reader` into a pooled buffer.
    pub fn read_exact(&self, reader: &mut impl io::Read, len: usize) -> io::Result<PooledVec> {
        let mut buf = self.take(len);
        buf.resize(len, 0);
        reader.read_exact(&mut buf)?;
        Ok(buf)
    }

    #[cfg(test)]
    pub fn pooled_count(&self) -> usize {
        self.pool.inner().pooled_count()
    }
}

/// Owned `Vec<u8>` guard whose backing allocation returns to the pool when dropped.
pub struct PooledVec {
    buf: Vec<u8>,
    pool: PoolRef,
}

impl PooledVec {
    /// Detaches the inner `Vec<u8>` so ownership can pass across a raw `Vec<u8>` API.
    ///
    /// Return the detached buffer via [`adopt`] or [`adopt_bytes`] to recycle it.
    pub fn into_raw_vec(mut self) -> Vec<u8> {
        std::mem::take(&mut self.buf)
    }

    /// Clears this buffer and encodes `message` into it, reusing capacity when possible.
    pub fn encode_prost_into<M: prost::Message>(&mut self, message: &M) {
        self.buf.clear();
        self.buf.reserve(message.encoded_len());
        message
            .encode(&mut self.buf)
            .expect("Vec<u8> prost encoding must succeed");
    }

    /// Converts this pooled buffer into [`Bytes`] without copying its payload.
    ///
    /// When the final [`Bytes`] clone drops on any thread, the underlying `Vec<u8>`
    /// returns to its pool bucket automatically.
    pub fn into_bytes(mut self) -> Bytes {
        if self.buf.is_empty() {
            return Bytes::new();
        }
        if bucket_for_return(self.buf.capacity()).is_none() {
            return Bytes::from(std::mem::take(&mut self.buf));
        }
        Bytes::from_owner(self)
    }
}

impl fmt::Debug for PooledVec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PooledVec")
            .field("len", &self.buf.len())
            .field("capacity", &self.buf.capacity())
            .finish()
    }
}

impl Deref for PooledVec {
    type Target = Vec<u8>;

    fn deref(&self) -> &Self::Target {
        &self.buf
    }
}

impl DerefMut for PooledVec {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.buf
    }
}

impl AsRef<[u8]> for PooledVec {
    fn as_ref(&self) -> &[u8] {
        &self.buf
    }
}

impl io::Write for PooledVec {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// SAFETY: Delegates every `BufMut` method directly to `Vec<u8>`, preserving its initialization invariants.
unsafe impl BufMut for PooledVec {
    fn remaining_mut(&self) -> usize {
        self.buf.remaining_mut()
    }

    unsafe fn advance_mut(&mut self, cnt: usize) {
        // SAFETY: Delegates directly to `Vec<u8>::advance_mut`, preserving its preconditions.
        unsafe { self.buf.advance_mut(cnt) }
    }

    fn chunk_mut(&mut self) -> &mut bytes::buf::UninitSlice {
        self.buf.chunk_mut()
    }

    fn put<T: bytes::Buf>(&mut self, src: T)
    where
        Self: Sized,
    {
        self.buf.put(src);
    }

    fn put_u8(&mut self, n: u8) {
        self.buf.put_u8(n);
    }

    fn put_i8(&mut self, n: i8) {
        self.buf.put_i8(n);
    }

    fn put_slice(&mut self, src: &[u8]) {
        self.buf.put_slice(src);
    }

    fn put_bytes(&mut self, val: u8, cnt: usize) {
        self.buf.put_bytes(val, cnt);
    }
}

impl Drop for PooledVec {
    fn drop(&mut self) {
        let buf = std::mem::take(&mut self.buf);
        self.pool.return_raw(buf);
    }
}

/// Acquires a cleared `PooledVec` from the global cross-thread pool.
pub fn take(min_capacity: usize) -> PooledVec {
    ByteVecPool::global().take(min_capacity)
}

/// Wraps an existing `Vec<u8>` so it recycles into the global pool on drop.
pub fn adopt(buf: Vec<u8>) -> PooledVec {
    ByteVecPool::global().adopt(buf)
}

/// Copies `slice` into a globally pooled buffer and returns an immutable [`Bytes`].
pub fn copy_bytes(slice: &[u8]) -> Bytes {
    ByteVecPool::global().copy_bytes(slice)
}

/// Wraps an existing `Vec<u8>` into a globally pooled [`Bytes`].
pub fn adopt_bytes(vec: Vec<u8>) -> Bytes {
    ByteVecPool::global().adopt_bytes(vec)
}

/// Encodes a protobuf message into a globally pooled buffer.
pub fn encode_prost<M: prost::Message>(message: &M) -> PooledVec {
    ByteVecPool::global().encode_prost(message)
}

/// Reads exactly `len` bytes from `reader` into a globally pooled buffer.
pub fn read_exact(reader: &mut impl io::Read, len: usize) -> io::Result<PooledVec> {
    ByteVecPool::global().read_exact(reader, len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn take_drop_take_reuses_exact_backing_pointer() {
        let pool = ByteVecPool::new();
        let mut first = pool.take(1_500);
        first.extend_from_slice(b"frame-bytes");
        let ptr = first.as_ptr();
        let cap = first.capacity();
        assert!(cap >= 2_048);
        drop(first);

        assert_eq!(pool.pooled_count(), 1);
        let second = pool.take(1_500);
        assert!(second.is_empty());
        assert_eq!(second.as_ptr(), ptr);
        assert_eq!(second.capacity(), cap);
        assert_eq!(pool.pooled_count(), 0);
    }

    #[test]
    fn into_bytes_recycles_after_last_cross_thread_clone_drops() {
        let pool = ByteVecPool::new();
        let mut buf = pool.take(2_048);
        buf.extend_from_slice(&[0xAB; 2_048]);
        let ptr = buf.as_ptr() as usize;
        let shared = buf.into_bytes();
        let clone_a = shared.clone();
        let clone_b = shared.clone();
        drop(shared);

        let handle_a = std::thread::spawn(move || {
            assert_eq!(clone_a.len(), 2_048);
            drop(clone_a);
        });
        let handle_b = std::thread::spawn(move || {
            assert_eq!(clone_b.as_ptr() as usize, ptr);
            drop(clone_b);
        });
        handle_a.join().unwrap();
        handle_b.join().unwrap();

        assert_eq!(pool.pooled_count(), 1);
        let reused = pool.take(2_048);
        assert_eq!(reused.as_ptr() as usize, ptr);
        assert!(reused.is_empty());
    }

    #[test]
    fn bucket_limits_and_oversized_buffers_remain_bounded() {
        let pool = ByteVecPool::new();
        for _ in 0..(BUCKET_MAX_ENTRIES[0] + 16) {
            pool.adopt(Vec::with_capacity(BUCKET_CAPS[0]));
        }
        assert_eq!(pool.pooled_count(), BUCKET_MAX_ENTRIES[0]);

        let oversized = pool.take(MAX_POOLED_BYTES + 1);
        assert!(oversized.capacity() > MAX_POOLED_BYTES);
        drop(oversized);
        assert_eq!(pool.pooled_count(), BUCKET_MAX_ENTRIES[0]);

        // Undersized capacity is not retained.
        pool.adopt(Vec::with_capacity(128));
        assert_eq!(pool.pooled_count(), BUCKET_MAX_ENTRIES[0]);
    }

    #[test]
    fn adopt_copy_encode_and_empty_paths_recycle_cleanly() {
        let pool = ByteVecPool::new();

        let empty_copied = pool.copy_bytes(&[]);
        assert!(empty_copied.is_empty());
        assert_eq!(pool.pooled_count(), 0);

        let mut empty_cap_vec = Vec::with_capacity(1_024);
        let ptr = empty_cap_vec.as_ptr();
        let empty_adopted = pool.adopt_bytes(std::mem::take(&mut empty_cap_vec));
        assert!(empty_adopted.is_empty());
        assert_eq!(pool.pooled_count(), 1);

        let reused = pool.take(1_024);
        assert_eq!(reused.as_ptr(), ptr);
        drop(reused);
        assert_eq!(pool.pooled_count(), 1);

        let raw = Vec::with_capacity(1_024);
        let raw_ptr = raw.as_ptr();
        let mut owned = raw;
        owned.extend_from_slice(b"adopted");
        let adopted_bytes = pool.adopt_bytes(owned);
        assert_eq!(adopted_bytes.as_ref(), b"adopted");
        assert_eq!(adopted_bytes.as_ptr(), raw_ptr);
        drop(adopted_bytes);
        assert_eq!(pool.pooled_count(), 2);

        let msg = crate::api::proto::Notification::default();
        let mut encoded = pool.encode_prost(&msg);
        assert_eq!(encoded.len(), prost::Message::encoded_len(&msg));
        assert!(encoded.capacity() >= BUCKET_CAPS[0]);
        encoded.encode_prost_into(&msg);
        assert_eq!(encoded.len(), prost::Message::encoded_len(&msg));
        drop(encoded);

        let mut cursor = io::Cursor::new(vec![0x5Au8; 300]);
        let read_buf = pool.read_exact(&mut cursor, 300).unwrap();
        assert_eq!(read_buf.len(), 300);
        assert!(read_buf.capacity() >= 512);
        drop(read_buf);

        // Tiny slices and unpoolable capacities bypass pooling cleanly.
        let count_before = pool.pooled_count();
        let tiny = pool.copy_bytes(&[1, 2, 3, 4]);
        assert_eq!(tiny.as_ref(), &[1, 2, 3, 4]);
        drop(tiny);
        let unpoolable = pool.adopt_bytes(vec![9u8; 128]);
        assert_eq!(unpoolable.len(), 128);
        drop(unpoolable);
        assert_eq!(pool.pooled_count(), count_before);
    }

    #[test]
    fn bucket_index_math_matches_bucket_table() {
        assert_eq!(bucket_for_take(0), Some(0));
        assert_eq!(bucket_for_take(1), Some(0));
        assert_eq!(bucket_for_return(0), None);
        assert_eq!(bucket_for_return(BUCKET_CAPS[0] - 1), None);

        for (idx, &cap) in BUCKET_CAPS.iter().enumerate() {
            assert_eq!(bucket_for_take(cap), Some(idx));
            assert_eq!(bucket_for_return(cap), Some(idx));
            if idx > 0 {
                assert_eq!(bucket_for_take(BUCKET_CAPS[idx - 1] + 1), Some(idx));
                assert_eq!(bucket_for_return(cap - 1), Some(idx - 1));
            }
        }

        assert_eq!(bucket_for_take(MAX_POOLED_BYTES + 1), None);
        assert_eq!(bucket_for_take(usize::MAX), None);
        assert_eq!(bucket_for_return(MAX_POOLED_BYTES + 1), None);
        assert_eq!(bucket_for_return(usize::MAX), None);
    }

    #[test]
    fn global_magazine_reuses_locally_and_flushes_on_overflow_and_exit() {
        const IDX: usize = 1;
        const CAP: usize = BUCKET_CAPS[IDX];

        let flushed_ptrs: Vec<usize> = std::thread::spawn(|| {
            // Same-thread adopt -> drop -> take must hit the TLS magazine directly.
            let raw = Vec::with_capacity(CAP);
            let expected_ptr = raw.as_ptr() as usize;
            drop(adopt(raw));
            let reused = take(CAP);
            assert_eq!(reused.as_ptr() as usize, expected_ptr);
            assert!(reused.is_empty());
            drop(reused);

            // Overflowing the magazine must flush a bounded batch and stay <= MAGAZINE_CAPACITY.
            let mut ptrs = vec![expected_ptr];
            for _ in 0..MAGAZINE_CAPACITY {
                let extra = Vec::with_capacity(CAP);
                ptrs.push(extra.as_ptr() as usize);
                drop(adopt(extra));
            }
            let local_len = MAGAZINES.with(|magazines| magazines.borrow().0[IDX].len());
            assert_eq!(local_len, MAGAZINE_CAPACITY - MAGAZINE_BATCH + 1);
            ptrs
        })
        .join()
        .unwrap();

        let bucket = GLOBAL_POOL.bucket(IDX);
        assert!(bucket.len() <= BUCKET_MAX_ENTRIES[IDX]);
        assert!(
            bucket
                .iter()
                .any(|buf| flushed_ptrs.contains(&(buf.as_ptr() as usize))),
            "thread exit must flush cached magazine buffers to the shared bucket"
        );
    }
}
