//! Microbenchmark comparing Stagecraft's scalar geometry and clip-interning
//! kernels against the hand-rolled AArch64 NEON / x86-64 SSE implementations:
//!
//! 1. `scene_quad_to_target` (batch of 512 quads across axis-aligned + rotated/scaled matrices)
//! 2. `scene_rect_inner_cover` (batch of 512 axis-aligned rects)
//! 3. `map_bounds` (batch of 512 f64 rects across affine and projective matrices)
//! 4. `clip_records_eq` (equal + worst-case last-field-diff slices of depth 1..4)
//! 5. `intern_clip_records` (64 unique clip stacks of depth 1..4 interned 2000 times)

use std::hint::black_box;
use std::time::Instant;

use denial_stagecraft::quad_clip_simd::bench::{
    BenchClipRecord, InternArena, scalar_clip_records_eq, scalar_map_bounds,
    scalar_scene_quad_to_target, scalar_scene_rect_inner_cover, simd_clip_records_eq,
    simd_map_bounds, simd_scene_quad_to_target, simd_scene_rect_inner_cover,
};

struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_f32(&mut self, lo: f32, hi: f32) -> f32 {
        let u = (self.next_u64() >> 40) as f32 / ((1u64 << 24) as f32);
        lo + (hi - lo) * u
    }
}

fn bench_ns_per_op<F: FnMut() -> u64>(
    warmup: usize,
    samples: usize,
    iters_per_sample: usize,
    ops_per_iter: usize,
    mut f: F,
) -> (f64, u64) {
    let mut sink = 0u64;
    for _ in 0..warmup {
        sink ^= f();
    }
    black_box(sink);

    let mut per_op = Vec::with_capacity(samples);
    let mut digest = 0u64;
    for _ in 0..samples {
        let start = Instant::now();
        let mut acc = 0u64;
        for _ in 0..iters_per_sample {
            acc = acc.wrapping_add(f());
        }
        let elapsed_ns = start.elapsed().as_nanos() as f64;
        digest = acc;
        black_box(acc);
        per_op.push(elapsed_ns / (iters_per_sample * ops_per_iter) as f64);
    }
    per_op.sort_by(f64::total_cmp);
    (per_op[samples / 2], digest)
}

fn make_matrices() -> Vec<[f32; 9]> {
    let rot = |deg: f32, tx: f32, ty: f32, sx: f32, sy: f32| {
        let (s, c) = deg.to_radians().sin_cos();
        [c * sx, -s * sy, tx, s * sx, c * sy, ty, 0.0, 0.0, 1.0]
    };
    vec![
        // Axis-aligned (most common on mobile 120 Hz)
        [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
        [2.625, 0.0, 0.5, 0.0, 2.625, -0.5, 0.0, 0.0, 1.0],
        [0.0, -1.0, 1080.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0],
        [-1.0, 0.0, 1080.0, 0.0, -1.0, 2400.0, 0.0, 0.0, 1.0],
        // Rotated / scaled / sheared
        rot(17.0, 120.3, 45.7, 1.5, 1.25),
        rot(45.0, 540.0, 1200.0, 1.2, 1.2),
        rot(133.0, 300.0, 800.0, 0.85, 1.15),
        [1.15, 0.25, -14.5, -0.3, 0.92, 72.1, 0.0, 0.0, 1.0],
    ]
}

fn verify_and_bench_quad_to_target(rng: &mut XorShift64) {
    let mats = make_matrices();
    let mut quads = Vec::with_capacity(512);
    for i in 0..512 {
        let l = rng.next_f32(-50.0, 900.0);
        let t = rng.next_f32(-50.0, 2100.0);
        let w = rng.next_f32(1.0, 400.0);
        let h = rng.next_f32(1.0, 400.0);
        quads.push((mats[i % mats.len()], [l, t, l + w, t + h]));
    }

    // Exact equivalence verification before timing.
    for (i, &(m, q)) in quads.iter().enumerate() {
        let (s_bf, s_bi) = scalar_scene_quad_to_target(&m, q);
        let (v_bf, v_bi) = simd_scene_quad_to_target(&m, q);
        for lane in 0..4 {
            assert_eq!(
                v_bf[lane].to_bits(),
                s_bf[lane].to_bits(),
                "scene_quad_to_target bf mismatch at item {i} lane {lane}"
            );
        }
        assert_eq!(v_bi, s_bi, "scene_quad_to_target bi mismatch at item {i}");
    }

    let (scalar_ns, d0) = bench_ns_per_op(32, 41, 128, quads.len(), || {
        let mut acc = 0u64;
        for &(m, q) in black_box(quads.as_slice()) {
            let (bf, bi) = scalar_scene_quad_to_target(&m, q);
            acc = acc
                .wrapping_add(bi[0] as u64)
                .wrapping_add(bi[2] as u64)
                .wrapping_add(bf[1].to_bits() as u64);
        }
        acc
    });
    let (simd_ns, d1) = bench_ns_per_op(32, 41, 128, quads.len(), || {
        let mut acc = 0u64;
        for &(m, q) in black_box(quads.as_slice()) {
            let (bf, bi) = simd_scene_quad_to_target(&m, q);
            acc = acc
                .wrapping_add(bi[0] as u64)
                .wrapping_add(bi[2] as u64)
                .wrapping_add(bf[1].to_bits() as u64);
        }
        acc
    });
    assert_eq!(d0, d1, "scene_quad_to_target digest mismatch");
    println!(
        "{:<38} | {:>9.2} ns | {:>9.2} ns | {:>6.2}x",
        "scene_quad_to_target (512 mixed)",
        scalar_ns,
        simd_ns,
        scalar_ns / simd_ns
    );
}

fn verify_and_bench_inner_cover(rng: &mut XorShift64) {
    let mats = &make_matrices()[..4];
    let target = [0, 0, 1080, 2400];
    let mut rects = Vec::with_capacity(512);
    for i in 0..512 {
        let l = rng.next_f32(-20.0, 900.0);
        let t = rng.next_f32(-20.0, 2100.0);
        let w = rng.next_f32(8.0, 500.0);
        let h = rng.next_f32(8.0, 500.0);
        rects.push((mats[i % mats.len()], [l, t, l + w, t + h]));
    }

    for (i, &(m, r)) in rects.iter().enumerate() {
        let s = scalar_scene_rect_inner_cover(&m, r, target);
        let v = simd_scene_rect_inner_cover(&m, r, target);
        assert_eq!(v, s, "scene_rect_inner_cover mismatch at item {i}");
    }

    let (scalar_ns, d0) = bench_ns_per_op(32, 41, 128, rects.len(), || {
        let mut acc = 0u64;
        for &(m, r) in black_box(rects.as_slice()) {
            let b = scalar_scene_rect_inner_cover(&m, r, target);
            acc = acc.wrapping_add((b[2] - b[0]) as u64 ^ (b[3] as u64));
        }
        acc
    });
    let (simd_ns, d1) = bench_ns_per_op(32, 41, 128, rects.len(), || {
        let mut acc = 0u64;
        for &(m, r) in black_box(rects.as_slice()) {
            let b = simd_scene_rect_inner_cover(&m, r, target);
            acc = acc.wrapping_add((b[2] - b[0]) as u64 ^ (b[3] as u64));
        }
        acc
    });
    assert_eq!(d0, d1, "scene_rect_inner_cover digest mismatch");
    println!(
        "{:<38} | {:>9.2} ns | {:>9.2} ns | {:>6.2}x",
        "scene_rect_inner_cover (512 rects)",
        scalar_ns,
        simd_ns,
        scalar_ns / simd_ns
    );
}

fn verify_and_bench_map_bounds(rng: &mut XorShift64) {
    let mut mats = make_matrices();
    let affine_count = mats.len();
    mats.push([1.0, 0.0, 12.0, 0.0, 1.0, 24.0, 0.0002, -0.0001, 1.15]);

    let mut affine_items = Vec::with_capacity(512);
    let mut mixed_items = Vec::with_capacity(512);
    for i in 0..512 {
        let l = f64::from(rng.next_f32(-50.0, 900.0));
        let t = f64::from(rng.next_f32(-50.0, 2100.0));
        let w = f64::from(rng.next_f32(1.0, 400.0));
        let h = f64::from(rng.next_f32(1.0, 400.0));
        let rect = [l, t, l + w, t + h];
        affine_items.push((mats[i % affine_count], rect));
        mixed_items.push((mats[i % mats.len()], rect));
    }

    for (label, items) in [
        ("map_bounds (512 affine)", affine_items.as_slice()),
        ("map_bounds (512 affine+proj)", mixed_items.as_slice()),
    ] {
        for (i, &(m, r)) in items.iter().enumerate() {
            let s = scalar_map_bounds(&m, r);
            let v = simd_map_bounds(&m, r);
            match (s, v) {
                (Some(sb), Some(vb)) => {
                    for lane in 0..4 {
                        assert_eq!(
                            vb[lane].to_bits(),
                            sb[lane].to_bits(),
                            "{label} mismatch at {i} lane {lane}"
                        );
                    }
                }
                (None, None) => {}
                _ => panic!("{label} Option mismatch at {i}"),
            }
        }

        let (scalar_ns, d0) = bench_ns_per_op(32, 41, 128, items.len(), || {
            let mut acc = 0u64;
            for &(m, r) in black_box(items) {
                if let Some(b) = scalar_map_bounds(&m, r) {
                    acc = acc.wrapping_add(b[0].to_bits() ^ b[3].to_bits());
                }
            }
            acc
        });
        let (simd_ns, d1) = bench_ns_per_op(32, 41, 128, items.len(), || {
            let mut acc = 0u64;
            for &(m, r) in black_box(items) {
                if let Some(b) = simd_map_bounds(&m, r) {
                    acc = acc.wrapping_add(b[0].to_bits() ^ b[3].to_bits());
                }
            }
            acc
        });
        assert_eq!(d0, d1, "{label} digest mismatch");
        println!(
            "{:<38} | {:>9.2} ns | {:>9.2} ns | {:>6.2}x",
            label,
            scalar_ns,
            simd_ns,
            scalar_ns / simd_ns
        );
    }
}

fn verify_and_bench_clips(rng: &mut XorShift64) {
    // Build 64 unique clip stacks of depth 1..=4.
    let mut stacks: Vec<Vec<BenchClipRecord>> = Vec::with_capacity(64);
    for s in 0..64usize {
        let depth = (s % 4) + 1;
        let mut stack = Vec::with_capacity(depth);
        for d in 0..depth {
            let x = (s * 13 + d * 7) as f32;
            let y = (s * 19 + d * 11) as f32;
            let rect = [x, y, x + 320.0, y + 180.0];
            let rec = match (s + d) % 3 {
                0 => BenchClipRecord::rect(rect),
                1 => {
                    let r = 8.0 + (d as f32) * 4.0;
                    BenchClipRecord::rrect(rect, [r; 4], [r; 4])
                }
                _ => BenchClipRecord::path_clip_fill(rect, (s * 8) as u32, 16, d % 2 == 1),
            };
            stack.push(rec);
        }
        stacks.push(stack);
    }

    // Worst-case near-identical pairs: identical across all 27 earlier fields,
    // differing only in the very last field (`path[3]`) of the last ClipRecord!
    let mut near_a = Vec::with_capacity(64);
    let mut near_b = Vec::with_capacity(64);
    for stack in &stacks {
        let a = stack.clone();
        let mut b = stack.clone();
        if let Some(last) = b.last_mut() {
            last.set_path_field(3, 99);
        }
        near_a.push(a);
        near_b.push(b);
    }

    // Verify exact IEEE-754 equivalence (equal, last-field diff, -0.0 == +0.0, NaN != NaN).
    for i in 0..64 {
        assert!(simd_clip_records_eq(&stacks[i], &stacks[i]));
        assert!(scalar_clip_records_eq(&stacks[i], &stacks[i]));
        assert!(!simd_clip_records_eq(&near_a[i], &near_b[i]));
        assert!(!scalar_clip_records_eq(&near_a[i], &near_b[i]));
    }
    let mut zero_a = [BenchClipRecord::rect([0.0, 0.0, 100.0, 100.0])];
    let mut zero_b = zero_a;
    zero_b[0].set_f32_field(12, -0.0);
    assert!(simd_clip_records_eq(&zero_a, &zero_b));
    assert!(scalar_clip_records_eq(&zero_a, &zero_b));
    zero_a[0].set_f32_field(15, f32::NAN);
    assert!(!simd_clip_records_eq(&zero_a, &zero_a));
    assert!(!scalar_clip_records_eq(&zero_a, &zero_a));

    // Benchmark 1: clip_records_eq on equal slices (depth 1..4).
    let (sc_eq, d0) = bench_ns_per_op(32, 41, 256, stacks.len(), || {
        let mut hits = 0u64;
        for s in black_box(stacks.as_slice()) {
            hits += u64::from(scalar_clip_records_eq(s, s));
        }
        hits
    });
    let (si_eq, d1) = bench_ns_per_op(32, 41, 256, stacks.len(), || {
        let mut hits = 0u64;
        for s in black_box(stacks.as_slice()) {
            hits += u64::from(simd_clip_records_eq(s, s));
        }
        hits
    });
    assert_eq!(d0, d1);
    println!(
        "{:<38} | {:>9.2} ns | {:>9.2} ns | {:>6.2}x",
        "clip_records_eq (64 equal, d=1..4)",
        sc_eq,
        si_eq,
        sc_eq / si_eq
    );

    // Benchmark 2: clip_records_eq worst-case differing only in last field.
    let (sc_ne, d0) = bench_ns_per_op(32, 41, 256, near_a.len(), || {
        let mut hits = 0u64;
        for (a, b) in black_box(near_a.as_slice())
            .iter()
            .zip(black_box(near_b.as_slice()).iter())
        {
            hits += u64::from(scalar_clip_records_eq(a, b));
        }
        hits
    });
    let (si_ne, d1) = bench_ns_per_op(32, 41, 256, near_a.len(), || {
        let mut hits = 0u64;
        for (a, b) in black_box(near_a.as_slice())
            .iter()
            .zip(black_box(near_b.as_slice()).iter())
        {
            hits += u64::from(simd_clip_records_eq(a, b));
        }
        hits
    });
    assert_eq!(d0, d1);
    println!(
        "{:<38} | {:>9.2} ns | {:>9.2} ns | {:>6.2}x",
        "clip_records_eq (worst-case tail diff)",
        sc_ne,
        si_ne,
        sc_ne / si_ne
    );

    // Benchmark 3: intern_clip_records (64 unique stacks interned 2000 times with
    // realistic consecutive-draw run reuse: ~75% consecutive hit rate).
    let mut indices = Vec::with_capacity(2000);
    let mut cur = 0usize;
    for _ in 0..2000 {
        if (rng.next_u64() & 3) == 0 {
            cur = (rng.next_u64() as usize) % stacks.len();
        }
        indices.push(cur);
    }

    let mut arena_sc = InternArena::with_capacity(2000 * 4);
    let mut arena_si = InternArena::with_capacity(2000 * 4);
    assert_eq!(
        arena_sc.run_scalar(&stacks, &indices),
        arena_si.run_simd(&stacks, &indices),
        "intern_clip_records digest mismatch"
    );

    let (sc_int, d0) = bench_ns_per_op(8, 41, 8, indices.len(), || {
        arena_sc.run_scalar(black_box(&stacks), black_box(&indices)) as u64
    });
    let (si_int, d1) = bench_ns_per_op(8, 41, 8, indices.len(), || {
        arena_si.run_simd(black_box(&stacks), black_box(&indices)) as u64
    });
    assert_eq!(d0, d1);
    println!(
        "{:<38} | {:>9.2} ns | {:>9.2} ns | {:>6.2}x",
        "intern_clip_records (2000 draws)",
        sc_int,
        si_int,
        sc_int / si_int
    );
}

fn main() {
    println!("=== Stagecraft Quad & Clip SIMD Benchmark ===");
    println!("arch={}", std::env::consts::ARCH);
    println!();
    println!(
        "{:<38} | {:>12} | {:>12} | {:>7}",
        "Kernel", "Scalar", "SIMD/ASM", "Speedup"
    );
    println!("{}", "-".repeat(78));

    let mut rng = XorShift64(0x9e37_79b9_7f4a_7c15);
    verify_and_bench_quad_to_target(&mut rng);
    verify_and_bench_inner_cover(&mut rng);
    verify_and_bench_map_bounds(&mut rng);
    verify_and_bench_clips(&mut rng);
}
