//! Microbenchmark comparing Stagecraft's legacy serial `wymix` `FastHasher`
//! against the new 4-lane hardware AES `FastHasher` and zero-copy record
//! fingerprinting.

use std::hash::Hasher;
use std::hint::black_box;
use std::time::Instant;

use denial_stagecraft::bench_support::{
    FastHasher, LegacyWymixHasher, MobileSceneFixture, record_sizes,
};

const RAW_SIZES: &[(&str, usize)] = &[
    ("16 B", 16),
    ("64 B", 64),
    ("112 B (ClipRecord)", 112),
    ("256 B (Draw)", 256),
    ("1 KiB", 1024),
    ("4 KiB", 4096),
];

fn make_buffer(len: usize) -> Vec<u8> {
    let mut state = 0x9e37_79b9_7f4a_7c15u64 ^ (len as u64);
    let mut out = vec![0u8; len];
    for chunk in out.chunks_mut(8) {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        let bytes = (z ^ (z >> 31)).to_le_bytes();
        chunk.copy_from_slice(&bytes[..chunk.len()]);
    }
    out
}

fn bench_raw_ns<F: FnMut(&[u8]) -> u64>(buf: &[u8], calls_per_sample: usize, mut f: F) -> f64 {
    let warmup_calls = (calls_per_sample / 4).max(64);
    let mut sink = 0u64;
    for _ in 0..warmup_calls {
        sink ^= f(black_box(buf));
    }
    black_box(sink);

    let samples = 41usize;
    let mut ns_per_call = Vec::with_capacity(samples);
    for _ in 0..samples {
        let start = Instant::now();
        let mut acc = 0u64;
        for _ in 0..calls_per_sample {
            acc ^= f(black_box(buf));
        }
        let elapsed = start.elapsed().as_nanos() as f64;
        black_box(acc);
        ns_per_call.push(elapsed / calls_per_sample as f64);
    }
    ns_per_call.sort_by(f64::total_cmp);
    ns_per_call[samples / 2]
}

fn bench_frame_us<F: FnMut() -> u64>(
    warmup_iters: usize,
    samples: usize,
    frames_per_sample: usize,
    mut f: F,
) -> (f64, f64, u64) {
    let mut sink = 0u64;
    for _ in 0..warmup_iters {
        sink ^= f();
    }
    black_box(sink);

    let mut us_per_frame = Vec::with_capacity(samples);
    let mut digest = 0u64;
    for _ in 0..samples {
        let start = Instant::now();
        let mut acc = 0u64;
        for _ in 0..frames_per_sample {
            acc = acc.wrapping_add(f());
        }
        let elapsed_us = start.elapsed().as_nanos() as f64 / 1_000.0;
        digest = acc;
        black_box(acc);
        us_per_frame.push(elapsed_us / frames_per_sample as f64);
    }
    us_per_frame.sort_by(f64::total_cmp);
    let median = us_per_frame[samples / 2];
    let p95 = us_per_frame[((samples as f64 * 0.95).ceil() as usize).min(samples - 1)];
    (median, p95, digest)
}

fn main() {
    let aes_active = FastHasher::hw_aes_active();
    let sizes = record_sizes();

    println!("=== Stagecraft FastHasher Benchmark ===");
    println!(
        "arch={}  hw_aes_active={}",
        std::env::consts::ARCH,
        aes_active
    );
    println!(
        "record sizes: Draw={}B  ClipRecord={}B  Glass={}B  Shape={}B  TexQuad={}B  GradStop={}B",
        sizes.draw, sizes.clip_record, sizes.glass, sizes.shape, sizes.tex_quad, sizes.grad_stop
    );
    println!();

    println!("--- Raw Byte Throughput (median over 41 samples) ---");
    println!(
        "{:<20} | {:>10} {:>9} | {:>10} {:>9} | {:>10} {:>9} | {:>8}",
        "Size",
        "Legacy ns",
        "GB/s",
        "AES ns",
        "GB/s",
        "Fallb ns",
        "GB/s",
        "Speedup"
    );
    println!("{}", "-".repeat(102));

    for &(label, len) in RAW_SIZES {
        let buf = make_buffer(len);
        // Scale calls per sample so each sample takes ~0.5-2 ms.
        let calls = (200_000usize / (len / 16).max(1)).clamp(2_000, 120_000);

        let legacy_ns = bench_raw_ns(&buf, calls, |b| {
            let mut h = LegacyWymixHasher::new();
            h.write(b);
            h.finish()
        });
        let aes_ns = bench_raw_ns(&buf, calls, |b| {
            let mut h = FastHasher::new();
            h.write(b);
            h.finish()
        });
        let fb_ns = bench_raw_ns(&buf, calls, |b| {
            let mut h = FastHasher::new();
            h.write_fallback(b);
            h.finish()
        });

        let legacy_gbs = (len as f64) / legacy_ns;
        let aes_gbs = (len as f64) / aes_ns;
        let fb_gbs = (len as f64) / fb_ns;
        let speedup = legacy_ns / aes_ns;

        println!(
            "{:<20} | {:>10.2} {:>9.2} | {:>10.2} {:>9.2} | {:>10.2} {:>9.2} | {:>7.2}x",
            label, legacy_ns, legacy_gbs, aes_ns, aes_gbs, fb_ns, fb_gbs, speedup
        );
    }

    println!();
    let fixture = MobileSceneFixture::realistic_mobile();
    let (n_draws, n_clips, n_edges, n_glasses, n_shapes, n_tex) = fixture.counts();
    println!(
        "--- Full-Frame Mobile Scene Fingerprinting ({n_draws} Draw + {n_clips} ClipRecord + {n_edges} edges + {n_glasses} Glass + {n_shapes} Shape + {n_tex} TexQuad) ---"
    );

    let warmup = 400usize;
    let samples = 101usize;
    let frames_per_sample = 32usize;

    let (leg_med, leg_p95, leg_hash) = bench_frame_us(warmup, samples, frames_per_sample, || {
        black_box(&fixture).fingerprint_frame_legacy()
    });
    let (zc_med, zc_p95, zc_hash) = bench_frame_us(warmup, samples, frames_per_sample, || {
        black_box(&fixture).fingerprint_frame_legacy_hasher_zerocopy()
    });
    let (cur_med, cur_p95, cur_hash) = bench_frame_us(warmup, samples, frames_per_sample, || {
        black_box(&fixture).fingerprint_frame_current()
    });

    println!(
        "{:<42} | {:>10} | {:>10} | {:>8}",
        "Variant", "Median us", "p95 us", "Speedup"
    );
    println!("{}", "-".repeat(80));
    println!(
        "{:<42} | {:>10.2} | {:>10.2} | {:>7.2}x",
        "Legacy wymix + struct copies", leg_med, leg_p95, 1.00
    );
    println!(
        "{:<42} | {:>10.2} | {:>10.2} | {:>7.2}x",
        "Legacy wymix + zero-copy records",
        zc_med,
        zc_p95,
        leg_med / zc_med
    );
    println!(
        "{:<42} | {:>10.2} | {:>10.2} | {:>7.2}x",
        if aes_active {
            "New 4-lane AES + zero-copy records"
        } else {
            "New fallback + zero-copy records"
        },
        cur_med,
        cur_p95,
        leg_med / cur_med
    );
    println!(
        "(check digests: legacy={:#018x}, zerocopy={:#018x}, current={:#018x})",
        leg_hash, zc_hash, cur_hash
    );
}
