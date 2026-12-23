//! Microbenchmark comparing Stagecraft's legacy scalar `batch_direct_steps`
//! (per-frame heap `Vec`s + scalar overlap scan + `sort_unstable_by_key`)
//! against the new zero-allocation SIMD SoA + zero-sort bucket-partitioned
//! batcher.

use std::hint::black_box;
use std::time::Instant;

use denial_stagecraft::batch_direct_bench::{BenchScene, BenchScratch, active_simd_backend};

struct Workload {
    name: &'static str,
    scene: BenchScene,
    has_bindless: bool,
    batch_size: usize,
    samples: usize,
}

fn bench_pure_ns<F: FnMut(&mut BenchScene) -> u64>(
    base: &BenchScene,
    batch_size: usize,
    samples: usize,
    mut f: F,
) -> (f64, f64, u64) {
    // Pre-allocate `batch_size` working scenes so `copy_from` runs strictly
    // outside the timed window while preserving steady-state buffer capacities.
    let mut ring: Vec<BenchScene> = (0..batch_size).map(|_| base.clone()).collect();

    // Warmup passes so both the ring buffers and scratch reach steady state.
    let mut sink = 0u64;
    for _ in 0..4 {
        for s in &mut ring {
            s.copy_from(base);
            sink ^= f(black_box(s));
        }
    }
    black_box(sink);

    let mut ns_per_frame = Vec::with_capacity(samples);
    let mut last_digest = 0u64;
    for _ in 0..samples {
        for s in &mut ring {
            s.copy_from(base);
        }
        let start = Instant::now();
        let mut acc = 0u64;
        for s in &mut ring {
            acc = acc.wrapping_add(f(black_box(s)));
        }
        let elapsed_ns = start.elapsed().as_nanos() as f64;
        last_digest = acc;
        black_box(acc);
        ns_per_frame.push(elapsed_ns / batch_size as f64);
    }
    ns_per_frame.sort_by(f64::total_cmp);
    let median = ns_per_frame[samples / 2];
    let p95 = ns_per_frame[((samples as f64 * 0.95).ceil() as usize).min(samples - 1)];
    (median, p95, last_digest)
}

fn main() {
    let workloads = vec![
        Workload {
            name: "icon_grid_64_1tex_bindless",
            scene: BenchScene::mobile_icon_grid(64, 1, 4),
            has_bindless: true,
            batch_size: 64,
            samples: 51,
        },
        Workload {
            name: "icon_grid_64_4tex_nobind",
            scene: BenchScene::mobile_icon_grid(64, 4, 4),
            has_bindless: false,
            batch_size: 64,
            samples: 51,
        },
        Workload {
            name: "icon_grid_180_4tex_bindless",
            scene: BenchScene::mobile_icon_grid(180, 4, 6),
            has_bindless: true,
            batch_size: 32,
            samples: 51,
        },
        Workload {
            name: "icon_grid_180_4tex_nobind",
            scene: BenchScene::mobile_icon_grid(180, 4, 6),
            has_bindless: false,
            batch_size: 32,
            samples: 51,
        },
        Workload {
            name: "icon_grid_480_4tex_bindless",
            scene: BenchScene::mobile_icon_grid(480, 4, 8),
            has_bindless: true,
            batch_size: 16,
            samples: 51,
        },
        Workload {
            name: "icon_grid_480_4tex_nobind",
            scene: BenchScene::mobile_icon_grid(480, 4, 8),
            has_bindless: false,
            batch_size: 16,
            samples: 51,
        },
        Workload {
            name: "dense_stack_128_bindless",
            scene: BenchScene::dense_overlapping_stack(128),
            has_bindless: true,
            batch_size: 32,
            samples: 51,
        },
        Workload {
            name: "dense_stack_128_nobind",
            scene: BenchScene::dense_overlapping_stack(128),
            has_bindless: false,
            batch_size: 32,
            samples: 51,
        },
    ];

    println!("=== Stagecraft batch_direct_steps Benchmark ===");
    println!(
        "arch={}  simd_backend={}",
        std::env::consts::ARCH,
        active_simd_backend()
    );
    println!();
    println!(
        "{:<30} | {:>12} {:>10} | {:>12} {:>10} | {:>8} | {:>6}",
        "Workload", "Legacy ns", "p95 ns", "SIMD+0S ns", "p95 ns", "Speedup", "Steps"
    );
    println!("{}", "-".repeat(106));

    let mut scratch = BenchScratch::default();

    for w in &workloads {
        // Verify exact bit-for-bit equivalence before timing.
        let mut verify_legacy = w.scene.clone();
        let mut verify_simd = w.scene.clone();
        verify_legacy.batch_scalar_legacy(w.has_bindless);
        verify_simd.batch_simd_soa(w.has_bindless, &mut scratch);
        assert!(
            verify_legacy.eq_exact(&verify_simd),
            "equivalence failure on workload {}",
            w.name
        );
        let out_steps = verify_simd.steps.len();

        let (leg_med, leg_p95, leg_digest) =
            bench_pure_ns(&w.scene, w.batch_size, w.samples, |s| {
                s.batch_scalar_legacy(w.has_bindless);
                s.steps.len() as u64
            });

        let (simd_med, simd_p95, simd_digest) =
            bench_pure_ns(&w.scene, w.batch_size, w.samples, |s| {
                s.batch_simd_soa(w.has_bindless, &mut scratch);
                s.steps.len() as u64
            });
        assert_eq!(leg_digest, simd_digest);

        let speedup = leg_med / simd_med;
        println!(
            "{:<30} | {:>12.1} {:>10.1} | {:>12.1} {:>10.1} | {:>7.2}x | {:>6}",
            w.name, leg_med, leg_p95, simd_med, simd_p95, speedup, out_steps
        );
    }

    println!();
    println!(
        "All workloads verified bit-for-bit identical between scalar_legacy and simd_soa_zero_sort."
    );
}
