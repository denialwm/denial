//! Microbenchmark comparing:
//! 1. O(1) generation-stamped `BindlessTable` (with 1-entry MRU hit cache)
//!    against the legacy linear-scan `Vec::position` implementation.
//! 2. `FastHashMap<u64, u32>` (hardware CRC32C) against `std::collections::HashMap<u64, u32>`
//!    (SipHash-1-3) across 64 / 256 / 1024 entries (insert + lookup + clear).
//! 3. `FastHashMap<(u64, u32), u64>` against `std::collections::HashMap<(u64, u32), u64>`
//!    for composite descriptor keys.

use std::collections::HashMap;
use std::hint::black_box;
use std::time::Instant;

use ash::vk::{self, Handle as _};
use denial_stagecraft::BindlessTable;
use denial_stagecraft::fast_map::{Crc32BuildHasher, FastHashMap, hw_crc32_enabled};

/// Legacy linear-scan BindlessTable preserved for A/B benchmarking.
struct LegacyBindlessTable {
    entries: Vec<(vk::ImageView, vk::ImageLayout)>,
    capacity: usize,
}

impl LegacyBindlessTable {
    fn new(capacity: usize) -> Self {
        Self {
            entries: Vec::with_capacity(capacity),
            capacity,
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
    }

    fn register(&mut self, view: vk::ImageView, layout: vk::ImageLayout) -> Option<u32> {
        if let Some(pos) = self
            .entries
            .iter()
            .position(|&(v, l)| v == view && l == layout)
        {
            return Some(pos as u32);
        }
        if self.entries.len() >= self.capacity {
            return None;
        }
        let slot = self.entries.len() as u32;
        self.entries.push((view, layout));
        Some(slot)
    }
}

struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

/// Generates a realistic per-frame draw stream of `(ImageView, ImageLayout)`
/// queries with 60% consecutive-glyph locality (repeating the previous draw's
/// atlas) and 40% mixed draws across `unique_textures` textures.
fn build_bindless_workload(
    unique_textures: usize,
    draws_per_frame: usize,
) -> Vec<(vk::ImageView, vk::ImageLayout)> {
    let mut rng = XorShift64::new(0x9e37_79b9_7f4a_7c15 ^ (unique_textures as u64));
    let mut palette = Vec::with_capacity(unique_textures);
    for i in 0..unique_textures {
        let view = vk::ImageView::from_raw(0x7f80_0000_0000 + (i as u64 + 1) * 64);
        let layout = if (i & 3) == 0 {
            vk::ImageLayout::GENERAL
        } else {
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
        };
        palette.push((view, layout));
    }

    let mut draws = Vec::with_capacity(draws_per_frame);
    let mut current = palette[0];
    for step in 0..draws_per_frame {
        if step < unique_textures {
            // Ensure every texture in the frame appears at least once.
            current = palette[step];
        } else if (rng.next() % 100) < 60 {
            // 60% consecutive locality (glyph runs, repeated UI tiles).
        } else {
            let idx = (rng.next() as usize) % unique_textures;
            current = palette[idx];
        }
        draws.push(current);
    }
    draws
}

fn bench_bindless(unique_textures: usize) {
    let draws_per_frame = (unique_textures * 12).max(512);
    let workload = build_bindless_workload(unique_textures, draws_per_frame);
    let capacity = 256;

    // Verify exact slot-by-slot equivalence before timing.
    let mut legacy = LegacyBindlessTable::new(capacity);
    let mut fast = BindlessTable::new(capacity);
    for &(view, layout) in &workload {
        let a = legacy.register(view, layout);
        let b = fast.register(view, layout);
        assert_eq!(a, b, "bindless register mismatch for unique={unique_textures}");
    }
    assert_eq!(fast.entries(), legacy.entries.as_slice());

    let frames = if unique_textures <= 32 {
        8_000
    } else if unique_textures <= 80 {
        4_000
    } else {
        1_500
    };
    let total_ops = frames * draws_per_frame;

    // Warmup
    for _ in 0..32 {
        legacy.clear();
        fast.clear();
        for &(v, l) in &workload {
            black_box(legacy.register(v, l));
            black_box(fast.register(v, l));
        }
    }

    let t0 = Instant::now();
    let mut legacy_acc = 0u64;
    for _ in 0..frames {
        legacy.clear();
        for &(v, l) in black_box(&workload) {
            legacy_acc = legacy_acc.wrapping_add(u64::from(legacy.register(v, l).unwrap_or(0)));
        }
    }
    let legacy_ns = t0.elapsed().as_nanos() as f64 / total_ops as f64;
    black_box(legacy_acc);

    let t1 = Instant::now();
    let mut fast_acc = 0u64;
    for _ in 0..frames {
        fast.clear();
        for &(v, l) in black_box(&workload) {
            fast_acc = fast_acc.wrapping_add(u64::from(fast.register(v, l).unwrap_or(0)));
        }
    }
    let fast_ns = t1.elapsed().as_nanos() as f64 / total_ops as f64;
    black_box(fast_acc);

    assert_eq!(legacy_acc, fast_acc);
    let speedup = legacy_ns / fast_ns;
    println!(
        "BindlessTable ({unique_textures:>3} unique, {draws_per_frame:>4} draws/frame): \
         legacy={legacy_ns:>7.2} ns/op  fast={fast_ns:>6.2} ns/op  speedup={speedup:>5.2}x"
    );
}

fn bench_u64_map(entries: usize) {
    let mut rng = XorShift64::new(0xa076_1d64_78bd_642f ^ (entries as u64));
    let keys: Vec<u64> = (0..entries)
        .map(|i| 0x7f80_0000_0000_u64 + (i as u64) * 64 + ((rng.next() & 7) << 20))
        .collect();
    let lookups: Vec<u64> = (0..(entries * 4))
        .map(|i| {
            if (i & 7) == 7 {
                // 12.5% misses
                0xdead_0000_0000 + (i as u64) * 64
            } else {
                keys[(rng.next() as usize) % entries]
            }
        })
        .collect();

    // Verify exact lookup equivalence before timing.
    let mut std_map: HashMap<u64, u32> = HashMap::with_capacity(entries);
    let mut fast_map: FastHashMap<u64, u32> =
        FastHashMap::with_capacity_and_hasher(entries, Crc32BuildHasher);
    for (idx, &k) in keys.iter().enumerate() {
        std_map.insert(k, idx as u32);
        fast_map.insert(k, idx as u32);
    }
    for &k in &lookups {
        assert_eq!(std_map.get(&k), fast_map.get(&k));
    }

    let rounds = (400_000 / entries).max(500);
    let ops_per_round = entries + lookups.len();
    let total_ops = rounds * ops_per_round;

    // Warmup
    for _ in 0..32 {
        std_map.clear();
        fast_map.clear();
        for (idx, &k) in keys.iter().enumerate() {
            std_map.insert(k, idx as u32);
            fast_map.insert(k, idx as u32);
        }
        for &k in &lookups {
            black_box(std_map.get(&k));
            black_box(fast_map.get(&k));
        }
    }

    let t0 = Instant::now();
    let mut std_acc = 0u64;
    for _ in 0..rounds {
        std_map.clear();
        for (idx, &k) in black_box(&keys).iter().enumerate() {
            std_map.insert(k, idx as u32);
        }
        for &k in black_box(&lookups) {
            if let Some(&v) = std_map.get(&k) {
                std_acc = std_acc.wrapping_add(u64::from(v));
            }
        }
    }
    let std_ns = t0.elapsed().as_nanos() as f64 / total_ops as f64;
    black_box(std_acc);

    let t1 = Instant::now();
    let mut fast_acc = 0u64;
    for _ in 0..rounds {
        fast_map.clear();
        for (idx, &k) in black_box(&keys).iter().enumerate() {
            fast_map.insert(k, idx as u32);
        }
        for &k in black_box(&lookups) {
            if let Some(&v) = fast_map.get(&k) {
                fast_acc = fast_acc.wrapping_add(u64::from(v));
            }
        }
    }
    let fast_ns = t1.elapsed().as_nanos() as f64 / total_ops as f64;
    black_box(fast_acc);

    assert_eq!(std_acc, fast_acc);
    let speedup = std_ns / fast_ns;
    println!(
        "HashMap<u64, u32>        ({entries:>4} entries, ins+get+clr): \
         siphash={std_ns:>6.2} ns/op  crc32={fast_ns:>6.2} ns/op  speedup={speedup:>5.2}x"
    );
}

fn bench_composite_map(entries: usize) {
    let mut rng = XorShift64::new(0xe703_7ed1_a0b4_28db ^ (entries as u64));
    let keys: Vec<(u64, u32)> = (0..entries)
        .map(|i| {
            (
                0x7f80_0000_0000_u64 + (i as u64) * 64,
                ((rng.next() & 0xff) as u32) | ((i as u32 & 3) << 16),
            )
        })
        .collect();
    let lookups: Vec<(u64, u32)> = (0..(entries * 4))
        .map(|i| {
            if (i & 7) == 7 {
                (0xdead_0000_0000 + (i as u64) * 64, i as u32)
            } else {
                keys[(rng.next() as usize) % entries]
            }
        })
        .collect();

    // Verify exact lookup equivalence before timing.
    let mut std_map: HashMap<(u64, u32), u64> = HashMap::with_capacity(entries);
    let mut fast_map: FastHashMap<(u64, u32), u64> =
        FastHashMap::with_capacity_and_hasher(entries, Crc32BuildHasher);
    for (idx, &k) in keys.iter().enumerate() {
        let v = (idx as u64).wrapping_mul(0x9e37_79b9);
        std_map.insert(k, v);
        fast_map.insert(k, v);
    }
    for &k in &lookups {
        assert_eq!(std_map.get(&k), fast_map.get(&k));
    }

    let rounds = (400_000 / entries).max(500);
    let ops_per_round = entries + lookups.len();
    let total_ops = rounds * ops_per_round;

    // Warmup
    for _ in 0..32 {
        std_map.clear();
        fast_map.clear();
        for (idx, &k) in keys.iter().enumerate() {
            let v = (idx as u64).wrapping_mul(0x9e37_79b9);
            std_map.insert(k, v);
            fast_map.insert(k, v);
        }
        for &k in &lookups {
            black_box(std_map.get(&k));
            black_box(fast_map.get(&k));
        }
    }

    let t0 = Instant::now();
    let mut std_acc = 0u64;
    for _ in 0..rounds {
        std_map.clear();
        for (idx, &k) in black_box(&keys).iter().enumerate() {
            std_map.insert(k, (idx as u64).wrapping_mul(0x9e37_79b9));
        }
        for &k in black_box(&lookups) {
            if let Some(&v) = std_map.get(&k) {
                std_acc = std_acc.wrapping_add(v);
            }
        }
    }
    let std_ns = t0.elapsed().as_nanos() as f64 / total_ops as f64;
    black_box(std_acc);

    let t1 = Instant::now();
    let mut fast_acc = 0u64;
    for _ in 0..rounds {
        fast_map.clear();
        for (idx, &k) in black_box(&keys).iter().enumerate() {
            fast_map.insert(k, (idx as u64).wrapping_mul(0x9e37_79b9));
        }
        for &k in black_box(&lookups) {
            if let Some(&v) = fast_map.get(&k) {
                fast_acc = fast_acc.wrapping_add(v);
            }
        }
    }
    let fast_ns = t1.elapsed().as_nanos() as f64 / total_ops as f64;
    black_box(fast_acc);

    assert_eq!(std_acc, fast_acc);
    let speedup = std_ns / fast_ns;
    println!(
        "HashMap<(u64, u32), u64> ({entries:>4} entries, ins+get+clr): \
         siphash={std_ns:>6.2} ns/op  crc32={fast_ns:>6.2} ns/op  speedup={speedup:>5.2}x"
    );
}

fn main() {
    println!(
        "bench_crc_bindless: arch={} hw_crc32_enabled={}",
        std::env::consts::ARCH,
        hw_crc32_enabled()
    );
    println!("--- Workload 1: BindlessTable::register (60% MRU locality, 40% mixed) ---");
    for &unique in &[16usize, 64, 180] {
        bench_bindless(unique);
    }
    println!("--- Workload 2: FastHashMap<u64, u32> vs std::HashMap (SipHash-1-3) ---");
    for &entries in &[64usize, 256, 1024] {
        bench_u64_map(entries);
    }
    println!("--- Workload 3: FastHashMap<(u64, u32), u64> vs std::HashMap (SipHash-1-3) ---");
    for &entries in &[64usize, 256, 1024] {
        bench_composite_map(entries);
    }
}
