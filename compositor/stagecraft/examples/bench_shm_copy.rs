//! Standalone SHM copy, L2 cache-pollution, WC SIMD swizzle, and 93%-occluded
//! carrier microbenchmark.
//!
//! Benchmarks:
//! 1. 1220x2712x4 (13.2 MB, roadstr fullscreen) and 32 MB SHM copy throughput:
//!    standard `memcpy` vs non-temporal streaming copy (AArch64 `prfm pldl1strm`
//!    + `ldnp`/`stnp`, x86-64 AVX2 `vmovdqu`/`vmovntdq` + `sfence`).
//! 2. Hot L2 working-set latency immediately after a 13.2 MB SHM copy
//!    (quantifying cache eviction avoided by non-temporal stores).
//! 3. `copy_shm_as_rgba8` WC-burst SIMD swizzle (`Bgra8`, `Bgrx8`, `Rgbx8`) vs
//!    baseline byte-at-a-time loop at 1220x2712x4.
//! 4. 93%-occluded Firefox-style carrier copy (1220x2712 full frame vs 1220x190
//!    visible chrome bar after opaque WebRender child subtraction).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]

use std::hint::black_box;
use std::time::Instant;

use denial_stagecraft::client_buffer::{ShmPixelFormat, copy_shm_as_rgba8};

const ROADSTR_W: usize = 1220;
const ROADSTR_H: usize = 2712;
const ROADSTR_BYTES: usize = ROADSTR_W * ROADSTR_H * 4; // 13,234,560 bytes (~13.2 MB)
const LARGE_BYTES: usize = 32 * 1024 * 1024;

/// AArch64 non-temporal streaming copy (64 bytes/iter) matching `shm_pixel_copy.rs`.
///
/// # Safety
/// `src` and `dst` must cover `len >= 64` non-overlapping bytes.
#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
unsafe fn copy_non_temporal(mut src: *const u8, mut dst: *mut u8, mut len: usize) {
    let align_rem = (64 - (dst as usize & 63)) & 63;
    if align_rem > 0 {
        // SAFETY: caller guarantees non-overlapping `len >= 64 > align_rem`.
        unsafe {
            std::ptr::copy_nonoverlapping(src, dst, align_rem);
            src = src.add(align_rem);
            dst = dst.add(align_rem);
        }
        len -= align_rem;
    }
    let total_chunks = len / 64;
    let rem = len % 64;
    let prefetched_chunks = total_chunks.saturating_sub(4);
    let tail_chunks = total_chunks - prefetched_chunks;
    if prefetched_chunks > 0 {
        // SAFETY: `prefetched_chunks * 64 + 256 <= len`, `dst` is 64-byte aligned.
        unsafe {
            core::arch::asm!(
                "2:",
                "prfm pldl1strm, [{src}, #256]",
                "ldnp q0, q1, [{src}]",
                "ldnp q2, q3, [{src}, #32]",
                "add {src}, {src}, #64",
                "stnp q0, q1, [{dst}]",
                "stnp q2, q3, [{dst}, #32]",
                "add {dst}, {dst}, #64",
                "subs {cnt}, {cnt}, #1",
                "b.ne 2b",
                src = inout(reg) src,
                dst = inout(reg) dst,
                cnt = inout(reg) prefetched_chunks => _,
                out("v0") _,
                out("v1") _,
                out("v2") _,
                out("v3") _,
                options(nostack),
            );
        }
    }
    if tail_chunks > 0 {
        // SAFETY: `tail_chunks * 64` bytes remain, `dst` is 64-byte aligned.
        unsafe {
            core::arch::asm!(
                "2:",
                "ldnp q0, q1, [{src}]",
                "ldnp q2, q3, [{src}, #32]",
                "add {src}, {src}, #64",
                "stnp q0, q1, [{dst}]",
                "stnp q2, q3, [{dst}, #32]",
                "add {dst}, {dst}, #64",
                "subs {cnt}, {cnt}, #1",
                "b.ne 2b",
                src = inout(reg) src,
                dst = inout(reg) dst,
                cnt = inout(reg) tail_chunks => _,
                out("v0") _,
                out("v1") _,
                out("v2") _,
                out("v3") _,
                options(nostack),
            );
        }
    }
    // SAFETY: publish non-temporal stores before returning.
    unsafe {
        core::arch::asm!("dmb ishst", options(nostack, preserves_flags));
    }
    if rem > 0 {
        // SAFETY: `rem` tail bytes remain.
        unsafe {
            std::ptr::copy_nonoverlapping(src, dst, rem);
        }
    }
}

/// x86-64 AVX2 non-temporal streaming copy. `shm_pixel_copy.rs` uses plain
/// `memcpy` on x86-64 because this one measured slower.
///
/// # Safety
/// Caller verifies `is_x86_feature_detected!("avx2")`; `src` and `dst` cover `len >= 64` bytes.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn copy_non_temporal_avx2(mut src: *const u8, mut dst: *mut u8, mut len: usize) {
    use std::arch::x86_64::{
        _MM_HINT_NTA, _mm_prefetch, _mm_sfence, _mm256_loadu_si256, _mm256_stream_si256,
    };
    let align_rem = (32 - (dst as usize & 31)) & 31;
    if align_rem > 0 {
        // SAFETY: caller guarantees `len >= 64 > align_rem`.
        unsafe {
            std::ptr::copy_nonoverlapping(src, dst, align_rem);
            src = src.add(align_rem);
            dst = dst.add(align_rem);
        }
        len -= align_rem;
    }
    while len >= 128 {
        // SAFETY: 128 bytes remain; `dst` is 32-byte aligned.
        unsafe {
            if len >= 384 {
                _mm_prefetch(src.add(256).cast(), _MM_HINT_NTA);
                _mm_prefetch(src.add(320).cast(), _MM_HINT_NTA);
            }
            let v0 = _mm256_loadu_si256(src.cast());
            let v1 = _mm256_loadu_si256(src.add(32).cast());
            let v2 = _mm256_loadu_si256(src.add(64).cast());
            let v3 = _mm256_loadu_si256(src.add(96).cast());
            _mm256_stream_si256(dst.cast(), v0);
            _mm256_stream_si256(dst.add(32).cast(), v1);
            _mm256_stream_si256(dst.add(64).cast(), v2);
            _mm256_stream_si256(dst.add(96).cast(), v3);
            src = src.add(128);
            dst = dst.add(128);
        }
        len -= 128;
    }
    while len >= 32 {
        // SAFETY: 32 bytes remain; `dst` is 32-byte aligned.
        unsafe {
            let v = _mm256_loadu_si256(src.cast());
            _mm256_stream_si256(dst.cast(), v);
            src = src.add(32);
            dst = dst.add(32);
        }
        len -= 32;
    }
    // Fence non-temporal stores before returning.
    _mm_sfence();
    if len > 0 {
        // SAFETY: `len` tail bytes remain.
        unsafe {
            std::ptr::copy_nonoverlapping(src, dst, len);
        }
    }
}

/// Dispatch non-temporal streaming copy on AArch64 or x86-64 AVX2.
///
/// # Safety
/// `src` and `dst` cover `len >= 64` non-overlapping bytes.
#[cfg(target_arch = "x86_64")]
unsafe fn copy_non_temporal(src: *const u8, dst: *mut u8, len: usize) {
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 checked at runtime; caller validated ranges.
        unsafe { copy_non_temporal_avx2(src, dst, len) };
    } else {
        // SAFETY: caller validated non-overlapping ranges.
        unsafe { std::ptr::copy_nonoverlapping(src, dst, len) };
    }
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
unsafe fn copy_non_temporal(src: *const u8, dst: *mut u8, len: usize) {
    // SAFETY: caller validated non-overlapping ranges.
    unsafe { std::ptr::copy_nonoverlapping(src, dst, len) };
}

/// Baseline byte-at-a-time loop previously in `client_buffer::copy_shm_as_rgba8`.
fn copy_shm_as_rgba8_scalar_baseline(src: &[u8], dst: &mut [u8], format: ShmPixelFormat) {
    match format {
        ShmPixelFormat::Rgba8 => dst.copy_from_slice(src),
        ShmPixelFormat::Rgbx8 => {
            for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
                d[0] = s[0];
                d[1] = s[1];
                d[2] = s[2];
                d[3] = 255;
            }
        }
        ShmPixelFormat::Bgra8 => {
            for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = s[3];
            }
        }
        ShmPixelFormat::Bgrx8 => {
            for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = 255;
            }
        }
    }
}

fn stats(samples: &mut [f64]) -> (f64, f64) {
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = samples.len();
    let med = if n % 2 == 1 {
        samples[n / 2]
    } else {
        0.5 * (samples[n / 2 - 1] + samples[n / 2])
    };
    let p90 = samples[((n * 9) / 10).min(n - 1)];
    (med, p90)
}

fn build_pointer_chase(len_bytes: usize) -> Vec<u32> {
    // 64-byte cache-line strided permutation inside `len_bytes` (e.g. 512 KiB L2 working set).
    let lines = len_bytes / 64;
    let elems = len_bytes / 4;
    let mut ring = vec![0u32; elems];
    // Visit every cache line via a coprime stride so hardware stream prefetcher cannot predict it.
    let stride = 73usize;
    debug_assert_eq!(gcd(lines, stride), 1);
    for i in 0..lines {
        let cur = (i * stride) % lines;
        let next = ((i + 1) * stride) % lines;
        ring[cur * 16] = (next * 16) as u32;
    }
    ring
}

fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

fn walk_ring(ring: &[u32], steps: usize) -> u32 {
    let mut idx = 0u32;
    for _ in 0..steps {
        idx = ring[idx as usize];
    }
    idx
}

fn main() {
    println!("=== Stagecraft / Denial SHM Copy + Occlusion Benchmark ===");
    println!("Arch: {}", std::env::consts::ARCH);

    // -------------------------------------------------------------------------
    // 1. Native SHM copy throughput: 13.2 MB (roadstr 1220x2712x4) and 32 MB
    // -------------------------------------------------------------------------
    for (label, bytes, iters) in [
        ("roadstr 1220x2712x4 (13.2 MB)", ROADSTR_BYTES, 40usize),
        ("32 MB large SHM frame", LARGE_BYTES, 20usize),
    ] {
        let src: Vec<u8> = (0..bytes).map(|i| (i.wrapping_mul(31) ^ 0x5a) as u8).collect();
        let mut dst_std = vec![0u8; bytes];
        let mut dst_nt = vec![0u8; bytes];

        // Warmup & verify exact byte equality.
        dst_std.copy_from_slice(&src);
        // SAFETY: equal-sized non-overlapping Vecs.
        unsafe { copy_non_temporal(src.as_ptr(), dst_nt.as_mut_ptr(), bytes) };
        assert_eq!(dst_std, dst_nt, "non-temporal copy mismatch for {label}");

        let mut std_ms = Vec::with_capacity(iters);
        for _ in 0..iters {
            let t0 = Instant::now();
            // SAFETY: equal-sized non-overlapping Vecs.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    black_box(src.as_ptr()),
                    black_box(dst_std.as_mut_ptr()),
                    bytes,
                );
            }
            std_ms.push(t0.elapsed().as_secs_f64() * 1e3);
        }

        let mut nt_ms = Vec::with_capacity(iters);
        for _ in 0..iters {
            let t0 = Instant::now();
            // SAFETY: equal-sized non-overlapping Vecs.
            unsafe {
                copy_non_temporal(
                    black_box(src.as_ptr()),
                    black_box(dst_nt.as_mut_ptr()),
                    bytes,
                );
            }
            nt_ms.push(t0.elapsed().as_secs_f64() * 1e3);
        }

        let (s_med, s_p90) = stats(&mut std_ms);
        let (n_med, n_p90) = stats(&mut nt_ms);
        let gb = bytes as f64 / 1e9;
        println!("\n--- {label} ---");
        println!(
            "  memcpy (baseline):        median={s_med:6.3} ms  p90={s_p90:6.3} ms  ({:5.2} GB/s)",
            gb / (s_med * 1e-3)
        );
        println!(
            "  non-temporal streaming:   median={n_med:6.3} ms  p90={n_p90:6.3} ms  ({:5.2} GB/s)  speedup={:.2}x",
            gb / (n_med * 1e-3),
            s_med / n_med
        );
    }

    // -------------------------------------------------------------------------
    // 2. Cache-pollution latency on a hot 512 KiB L2 working set
    // -------------------------------------------------------------------------
    println!("\n--- Hot L2 Working-Set (512 KiB) Latency After 13.2 MB SHM Copy ---");
    {
        let ws_bytes = 512 * 1024; // 8,192 cache lines (fits in L2/SLC)
        let ring = build_pointer_chase(ws_bytes);
        let steps = ws_bytes / 64;
        let src = vec![0x3cu8; ROADSTR_BYTES];
        let mut dst = vec![0u8; ROADSTR_BYTES];

        let mut hot_us = Vec::new();
        let mut after_std_us = Vec::new();
        let mut after_nt_us = Vec::new();

        for _ in 0..30 {
            black_box(walk_ring(&ring, steps * 2));
            let t0 = Instant::now();
            black_box(walk_ring(&ring, steps));
            hot_us.push(t0.elapsed().as_secs_f64() * 1e6);

            black_box(walk_ring(&ring, steps * 2));
            // SAFETY: equal-sized non-overlapping Vecs.
            unsafe {
                std::ptr::copy_nonoverlapping(src.as_ptr(), dst.as_mut_ptr(), ROADSTR_BYTES);
            }
            let t1 = Instant::now();
            black_box(walk_ring(&ring, steps));
            after_std_us.push(t1.elapsed().as_secs_f64() * 1e6);

            black_box(walk_ring(&ring, steps * 2));
            // SAFETY: equal-sized non-overlapping Vecs.
            unsafe {
                copy_non_temporal(src.as_ptr(), dst.as_mut_ptr(), ROADSTR_BYTES);
            }
            let t2 = Instant::now();
            black_box(walk_ring(&ring, steps));
            after_nt_us.push(t2.elapsed().as_secs_f64() * 1e6);
        }

        let (h_med, _) = stats(&mut hot_us);
        let (s_med, s_p90) = stats(&mut after_std_us);
        let (n_med, n_p90) = stats(&mut after_nt_us);
        println!("  hot L2 baseline (no copy):       median={h_med:7.1} us ({:.2} ns/line)", h_med * 1e3 / steps as f64);
        println!("  after memcpy (L2 evicted):       median={s_med:7.1} us  p90={s_p90:7.1} us ({:.2} ns/line)", s_med * 1e3 / steps as f64);
        println!(
            "  after non-temporal copy:         median={n_med:7.1} us  p90={n_p90:7.1} us ({:.2} ns/line)  speedup={:.2}x",
            n_med * 1e3 / steps as f64,
            s_med / n_med
        );
    }

    // -------------------------------------------------------------------------
    // 3. WC-safe `copy_shm_as_rgba8` SIMD swizzle vs scalar byte loop
    // -------------------------------------------------------------------------
    println!("\n--- copy_shm_as_rgba8 (1220x2712x4 = 13.2 MB) ---");
    {
        let src: Vec<u8> = (0..ROADSTR_BYTES)
            .map(|i| (i.wrapping_mul(53) ^ 0xa5) as u8)
            .collect();
        let mut dst_base = vec![0u8; ROADSTR_BYTES];
        let mut dst_simd = vec![0u8; ROADSTR_BYTES];
        let gb = ROADSTR_BYTES as f64 / 1e9;

        for format in [ShmPixelFormat::Bgra8, ShmPixelFormat::Bgrx8, ShmPixelFormat::Rgbx8] {
            copy_shm_as_rgba8_scalar_baseline(&src, &mut dst_base, format);
            copy_shm_as_rgba8(&src, &mut dst_simd, format);
            assert_eq!(dst_base, dst_simd, "SIMD swizzle mismatch for {format:?}");

            let mut base_ms = Vec::with_capacity(20);
            for _ in 0..20 {
                let t0 = Instant::now();
                copy_shm_as_rgba8_scalar_baseline(black_box(&src), black_box(&mut dst_base), format);
                base_ms.push(t0.elapsed().as_secs_f64() * 1e3);
            }
            let mut simd_ms = Vec::with_capacity(20);
            for _ in 0..20 {
                let t0 = Instant::now();
                copy_shm_as_rgba8(black_box(&src), black_box(&mut dst_simd), format);
                simd_ms.push(t0.elapsed().as_secs_f64() * 1e3);
            }
            let (b_med, _) = stats(&mut base_ms);
            let (s_med, _) = stats(&mut simd_ms);
            println!(
                "  {format:?}: scalar={b_med:6.3} ms ({:5.2} GB/s) -> SIMD={s_med:6.3} ms ({:5.2} GB/s)  speedup={:.2}x",
                gb / (b_med * 1e-3),
                gb / (s_med * 1e-3),
                b_med / s_med
            );
        }
    }

    // -------------------------------------------------------------------------
    // 4. 93%-occluded Firefox-style carrier copy (1220x2712 vs 1220x190 chrome)
    // -------------------------------------------------------------------------
    println!("\n--- 93%-Occluded Firefox-Style Carrier (1220x2712 -> 1220x190 visible chrome) ---");
    {
        let visible_rows = 190usize;
        let visible_bytes = ROADSTR_W * visible_rows * 4; // 927,200 bytes (~7.0%)
        let src: Vec<u8> = (0..ROADSTR_BYTES).map(|i| (i & 0xff) as u8).collect();
        let mut dst = vec![0u8; ROADSTR_BYTES];

        let mut full_us = Vec::with_capacity(40);
        for _ in 0..40 {
            let t0 = Instant::now();
            // SAFETY: equal-sized non-overlapping Vecs.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    black_box(src.as_ptr()),
                    black_box(dst.as_mut_ptr()),
                    ROADSTR_BYTES,
                );
            }
            full_us.push(t0.elapsed().as_secs_f64() * 1e6);
        }
        let mut occluded_us = Vec::with_capacity(40);
        for _ in 0..40 {
            let t0 = Instant::now();
            // SAFETY: `visible_bytes <= ROADSTR_BYTES`.
            unsafe {
                copy_non_temporal(
                    black_box(src.as_ptr()),
                    black_box(dst.as_mut_ptr()),
                    visible_bytes,
                );
            }
            occluded_us.push(t0.elapsed().as_secs_f64() * 1e6);
        }
        let (f_med, f_p90) = stats(&mut full_us);
        let (o_med, o_p90) = stats(&mut occluded_us);
        println!(
            "  before (full 13.2 MB copy):          median={f_med:7.1} us  p90={f_p90:7.1} us"
        );
        println!(
            "  after (93%-occluded 927 KB copy):    median={o_med:7.1} us  p90={o_p90:7.1} us  speedup={:.2}x",
            f_med / o_med
        );
    }
}
