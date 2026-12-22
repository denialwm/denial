//! Benchmark comparing legacy scalar 3D LUT baking against the vectorized
//! `denial_color::color_grade::bake` across 33^3 and 65^3 LUTs.

use std::hint::black_box;
use std::time::Instant;

use denial_color::color_grade::{Grade, bake, sample};
use denial_color::output_color::Lut;

const PIVOT: f32 = 0.458_7;
const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];
const GRADE_LUT_SIZE: usize = 33;

/// Exact legacy scalar `bake()` implementation: per-texel integer div/mod,
/// 8-corner trilinear `sample(base, color)`, and unconditional scalar `powf`.
fn bake_reference(base: Option<&Lut>, grade: &Grade) -> Lut {
    let size = base.map_or(GRADE_LUT_SIZE, |base| base.size.max(2));
    let last = (size - 1) as f32;
    let matrix = grade.matrix();
    let slope = grade.contrast.exp2();
    let lift = grade.lift;
    let gain = grade.gain.map(f32::exp2);
    let power = grade.gamma.map(|gamma| (-gamma).exp2());
    let vibrance = grade.vibrance;
    let slice = size * size * 4;
    let mut texels = vec![0.0; size * slice];

    let apply_legacy = |encoded: [f32; 3]| -> [f32; 3] {
        let encoded = if vibrance == 0.0 {
            encoded.map(|v| v.clamp(0.0, 1.0))
        } else {
            let light = encoded.map(|v| v.max(0.0).powf(2.2));
            let luma = LUMA[0] * light[0] + LUMA[1] * light[1] + LUMA[2] * light[2];
            let high = light[0].max(light[1]).max(light[2]);
            let low = light[0].min(light[1]).min(light[2]);
            let chroma = if high > 0.0 { (high - low) / high } else { 0.0 };
            let factor = (1.0 + vibrance * (1.0 - chroma)).max(0.0);
            light.map(|v| (luma + (v - luma) * factor).max(0.0).powf(1.0 / 2.2).min(1.0))
        };
        let mixed = [0, 1, 2].map(|row| {
            (matrix[row * 3] * encoded[0]
                + matrix[row * 3 + 1] * encoded[1]
                + matrix[row * 3 + 2] * encoded[2])
            .clamp(0.0, 1.0)
        });
        [0, 1, 2].map(|channel| {
            let v = mixed[channel].clamp(0.0, 1.0);
            let v = if v <= PIVOT {
                PIVOT * (v / PIVOT).powf(slope)
            } else {
                1.0 - (1.0 - PIVOT) * ((1.0 - v) / (1.0 - PIVOT)).powf(slope)
            };
            let lifted = v + lift[channel] * (1.0 - v);
            (lifted * gain[channel]).max(0.0).powf(power[channel]).min(1.0)
        })
    };

    let bake_chunk = |chunk: usize, slices_per_worker: usize, slices: &mut [f32]| {
        for (offset, texel) in slices.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let index = chunk * slices_per_worker * size * size + offset;
            let (r, g, b) = (index % size, index / size % size, index / (size * size));
            let color = [r as f32 / last, g as f32 / last, b as f32 / last];
            let color = base.map_or(color, |base| sample(base, color));
            let [ro, go, bo] = apply_legacy(color);
            *texel = [ro, go, bo, 1.0];
        }
    };

    let workers = if size <= GRADE_LUT_SIZE {
        1
    } else {
        std::thread::available_parallelism()
            .map_or(1, usize::from)
            .clamp(1, 4)
    };
    if workers <= 1 {
        bake_chunk(0, size, &mut texels);
    } else {
        let slices_per_worker = size.div_ceil(workers.min(size));
        std::thread::scope(|scope| {
            for (chunk, slices) in texels.chunks_mut(slices_per_worker * slice).enumerate() {
                scope.spawn(move || bake_chunk(chunk, slices_per_worker, slices));
            }
        });
    }

    Lut {
        size,
        title: Some("Reference".to_owned()),
        texels,
    }
}

fn make_base_lut(size: usize) -> Lut {
    let last = (size - 1) as f32;
    let mut texels = vec![0.0_f32; size * size * size * 4];
    for b in 0..size {
        let bv = b as f32 / last;
        for g in 0..size {
            let gv = g as f32 / last;
            for r in 0..size {
                let rv = r as f32 / last;
                let idx = ((b * size + g) * size + r) * 4;
                // Gentle filmic curve so base texels are non-trivial.
                texels[idx] = (rv * 0.96 + 0.02).clamp(0.0, 1.0);
                texels[idx + 1] = (gv * 0.98 + 0.01).clamp(0.0, 1.0);
                texels[idx + 2] = (bv * 0.94 + 0.03).clamp(0.0, 1.0);
                texels[idx + 3] = 1.0;
            }
        }
    }
    Lut {
        size,
        title: Some(format!("Base{size}")),
        texels,
    }
}

fn run_case(name: &str, base: Option<&Lut>, grade: &Grade, iters: usize) {
    let reference = bake_reference(base, grade);
    let optimized = bake(base, grade);
    assert_eq!(reference.size, optimized.size);
    assert_eq!(reference.texels.len(), optimized.texels.len());

    let mut max_abs_err = 0.0_f32;
    for (&a, &b) in reference.texels.iter().zip(&optimized.texels) {
        max_abs_err = max_abs_err.max((a - b).abs());
    }
    assert!(
        max_abs_err < 1e-4,
        "{name}: max_abs_err {max_abs_err} exceeded 1e-4"
    );

    // Warm up caches and thread scheduling.
    black_box(bake_reference(base, grade));
    black_box(bake(base, grade));

    let t0 = Instant::now();
    for _ in 0..iters {
        black_box(bake_reference(black_box(base), black_box(grade)));
    }
    let ref_ms = t0.elapsed().as_secs_f64() * 1e3 / iters as f64;

    let t1 = Instant::now();
    for _ in 0..iters {
        black_box(bake(black_box(base), black_box(grade)));
    }
    let opt_ms = t1.elapsed().as_secs_f64() * 1e3 / iters as f64;

    let speedup = ref_ms / opt_ms;
    println!(
        "{name:<38} | ref: {ref_ms:7.3} ms | opt: {opt_ms:7.3} ms | speedup: {speedup:6.2}x | max_err: {max_abs_err:.2e}"
    );
}

fn main() {
    let base33 = make_base_lut(33);
    let base65 = make_base_lut(65);

    let neutral_curves = Grade {
        exposure: 0.45,
        saturation: 0.25,
        temperature: 0.35,
        tint: -0.15,
        ..Grade::default()
    };
    let full_grade = Grade {
        exposure: 0.35,
        contrast: 0.7,
        saturation: 0.25,
        vibrance: 0.65,
        temperature: 0.4,
        tint: -0.3,
        lift: [0.04, -0.02, 0.03],
        gamma: [0.3, -0.4, 0.2],
        gain: [0.15, 0.05, -0.2],
    };

    println!("color_grade::bake benchmark (arch: {})", std::env::consts::ARCH);
    println!("{}", "-".repeat(104));
    run_case("33^3 no-base   matrix-only", None, &neutral_curves, 30);
    run_case("33^3 with-base matrix-only", Some(&base33), &neutral_curves, 30);
    run_case("33^3 no-base   full+vibrance", None, &full_grade, 20);
    run_case("33^3 with-base full+vibrance", Some(&base33), &full_grade, 20);
    run_case("65^3 with-base matrix-only", Some(&base65), &neutral_curves, 10);
    run_case("65^3 with-base full+vibrance", Some(&base65), &full_grade, 10);
}
