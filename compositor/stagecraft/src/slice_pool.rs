//! Retired slice images kept for later slice versions. Every version the
//! engine renders gets fresh storage; most take a pooled image instead of
//! new memory. A pooled image unused for `IDLE` is destroyed by the pool's
//! own thread, so a still screen, which reaps nothing, gives the memory back
//! too. The thread sleeps without a timeout while the pool is empty.

use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::device::Image;

/// A pooled image unused this long is destroyed.
const IDLE: Duration = Duration::from_secs(1);

/// At most this many bytes stay pooled; the oldest go first.
const BYTES: u64 = 96 << 20;

pub(super) struct SlicePool {
    shared: Arc<Shared>,
    janitor: Option<JoinHandle<()>>,
}

struct Shared {
    entries: Mutex<Entries>,
    wake: Condvar,
}

trait PoolItem {
    fn pool_size(&self) -> (u32, u32);
    fn pool_bytes(&self) -> u64;
}

impl PoolItem for Image {
    fn pool_size(&self) -> (u32, u32) {
        self.size
    }

    fn pool_bytes(&self) -> u64 {
        self.allocated_bytes()
    }
}

struct Entries<T = Image> {
    /// Oldest first, with when each retired.
    images: Vec<(Instant, T)>,
    /// Running sum of `pool_bytes()` across `images`.
    total_bytes: u64,
    closing: bool,
}

impl<T> Default for Entries<T> {
    fn default() -> Self {
        Self {
            images: Vec::new(),
            total_bytes: 0,
            closing: false,
        }
    }
}

impl<T: PoolItem> Entries<T> {
    fn put_item(&mut self, now: Instant, item: T, max_bytes: u64) -> (bool, Vec<(Instant, T)>) {
        let was_empty = self.images.is_empty();
        self.total_bytes += item.pool_bytes();
        self.images.push((now, item));
        let mut over = 0;
        while self.total_bytes > max_bytes && over < self.images.len() {
            self.total_bytes -= self.images[over].1.pool_bytes();
            over += 1;
        }
        (was_empty, self.images.drain(..over).collect())
    }

    fn take_item(&mut self, width: u32, height: u32) -> Option<T> {
        let needed = u64::from(width) * u64::from(height);
        let index = self
            .images
            .iter()
            .enumerate()
            .filter(|(_, (_, image))| {
                let (w, h) = image.pool_size();
                let area = u64::from(w) * u64::from(h);
                w >= width && h >= height && area * 2 <= needed * 3
            })
            .min_by_key(|(_, (_, image))| {
                let (w, h) = image.pool_size();
                u64::from(w) * u64::from(h)
            })
            .map(|(index, _)| index)?;
        let image = self.images.remove(index).1;
        self.total_bytes -= image.pool_bytes();
        Some(image)
    }

    fn expire_items(&mut self, now: Instant) -> Vec<(Instant, T)> {
        let idle = self
            .images
            .iter()
            .take_while(|(retired, _)| now.duration_since(*retired) >= IDLE)
            .count();
        for (_, image) in &self.images[..idle] {
            self.total_bytes -= image.pool_bytes();
        }
        self.images.drain(..idle).collect()
    }
}

fn lock(shared: &Shared) -> std::sync::MutexGuard<'_, Entries> {
    shared
        .entries
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl SlicePool {
    pub(super) fn new() -> Self {
        let shared = Arc::new(Shared {
            entries: Mutex::new(Entries::default()),
            wake: Condvar::new(),
        });
        let janitor = std::thread::Builder::new()
            .name("stagecraft-pool".into())
            .spawn({
                let shared = Arc::clone(&shared);
                move || janitor(&shared)
            })
            .map_err(|error| tracing::warn!(%error, "Stagecraft slice pool expires only on reap"))
            .ok();
        Self { shared, janitor }
    }

    /// Keeps a retired image the GPU no longer uses.
    pub(super) fn put(&self, image: Image) {
        let evicted = {
            let mut entries = lock(&self.shared);
            let (was_empty, evicted) = entries.put_item(Instant::now(), image, BYTES);
            if was_empty {
                self.shared.wake.notify_one();
            }
            evicted
        };
        // Destroyed outside the pool's lock.
        drop(evicted);
    }

    /// The smallest pooled image at least `width`x`height` and at most half
    /// as large again in area: slices change size as the shell moves.
    pub(super) fn take(&self, width: u32, height: u32) -> Option<Image> {
        lock(&self.shared).take_item(width, height)
    }

    /// The allocator bytes of the pooled images; for the log marks.
    pub(super) fn bytes(&self) -> u64 {
        lock(&self.shared).total_bytes
    }
}

impl Drop for SlicePool {
    fn drop(&mut self) {
        lock(&self.shared).closing = true;
        self.shared.wake.notify_one();
        if let Some(janitor) = self.janitor.take() {
            let _ = janitor.join();
        }
    }
}

/// Takes the images idle for `IDLE` at `now` out of the pool.
fn expired(entries: &mut Entries, now: Instant) -> Vec<(Instant, Image)> {
    entries.expire_items(now)
}

fn janitor(shared: &Shared) {
    let mut entries = lock(shared);
    loop {
        if entries.closing {
            return;
        }
        let gone = expired(&mut entries, Instant::now());
        if !gone.is_empty() {
            // Destroyed outside the pool's lock.
            drop(entries);
            drop(gone);
            entries = lock(shared);
            continue;
        }
        entries = match entries.images.first() {
            None => shared
                .wake
                .wait(entries)
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            Some((retired, _)) => {
                let wait = IDLE.saturating_sub(retired.elapsed());
                shared
                    .wake
                    .wait_timeout(entries, wait)
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0
            }
        };
    }
}

#[cfg(test)]
impl SlicePool {
    pub(super) fn len(&self) -> usize {
        lock(&self.shared).images.len()
    }

    /// Expires as if `IDLE` had passed since every image retired.
    pub(super) fn expire_all(&self) {
        drop(expired(&mut lock(&self.shared), Instant::now() + IDLE));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq, Eq)]
    struct DummyImage {
        size: (u32, u32),
        bytes: u64,
    }

    impl PoolItem for DummyImage {
        fn pool_size(&self) -> (u32, u32) {
            self.size
        }

        fn pool_bytes(&self) -> u64 {
            self.bytes
        }
    }

    #[test]
    fn total_bytes_tracks_put_evict_take_and_expire() {
        let mut entries: Entries<DummyImage> = Entries::default();
        let t0 = Instant::now();
        let (was_empty, evicted) = entries.put_item(
            t0,
            DummyImage {
                size: (100, 100),
                bytes: 40_000,
            },
            100_000,
        );
        assert!(was_empty);
        assert!(evicted.is_empty());
        assert_eq!(entries.total_bytes, 40_000);

        let (was_empty, evicted) = entries.put_item(
            t0 + Duration::from_millis(100),
            DummyImage {
                size: (120, 120),
                bytes: 50_000,
            },
            100_000,
        );
        assert!(!was_empty);
        assert!(evicted.is_empty());
        assert_eq!(entries.total_bytes, 90_000);

        // Putting another 30_000 exceeds 100_000 and evicts the oldest (40_000).
        let (_, evicted) = entries.put_item(
            t0 + Duration::from_millis(200),
            DummyImage {
                size: (110, 110),
                bytes: 30_000,
            },
            100_000,
        );
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].1.bytes, 40_000);
        assert_eq!(entries.total_bytes, 80_000);

        // Taking the 110x110 image subtracts its 30_000 bytes.
        let taken = entries.take_item(105, 105).expect("110x110 fits 105x105");
        assert_eq!(taken.bytes, 30_000);
        assert_eq!(entries.total_bytes, 50_000);

        // Expiring after IDLE clears remaining entries and zeroes total_bytes.
        let gone = entries.expire_items(t0 + Duration::from_millis(100) + IDLE);
        assert_eq!(gone.len(), 1);
        assert_eq!(entries.total_bytes, 0);
        assert!(entries.images.is_empty());
    }
}
