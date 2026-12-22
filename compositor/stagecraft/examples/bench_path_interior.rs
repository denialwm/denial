//! Microbenchmark comparing Stagecraft's legacy scalar `path_inscribed_interior`
//! against the NEON `ld4` inline-assembly (AArch64) / AVX2+SSE2 (x86-64) SIMD
//! implementation across realistic Denial clip paths.

use std::hint::black_box;
use std::time::Instant;

use denial_stagecraft::bench_support::{
    path_inscribed_interior, path_inscribed_interior_scalar, point_in_path_scalar,
    segment_intersects_aabb_scalar, simd_backend_name,
};

struct ShapeCase {
    name: &'static str,
    bounds: [f32; 4],
    edges: Vec<[f32; 4]>,
    even_odd: bool,
    pad: f32,
}

fn edges_from_points(pts: &[(f32, f32)]) -> Vec<[f32; 4]> {
    let n = pts.len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let (x0, y0) = pts[i];
        let (x1, y1) = pts[(i + 1) % n];
        out.push([x0, y0, x1, y1]);
    }
    out
}

fn bounds_of(edges: &[[f32; 4]]) -> [f32; 4] {
    let mut x0 = f32::INFINITY;
    let mut y0 = f32::INFINITY;
    let mut x1 = f32::NEG_INFINITY;
    let mut y1 = f32::NEG_INFINITY;
    for &[ax, ay, bx, by] in edges {
        x0 = x0.min(ax.min(bx));
        y0 = y0.min(ay.min(by));
        x1 = x1.max(ax.max(bx));
        y1 = y1.max(ay.max(by));
    }
    [x0, y0, x1, y1]
}

fn make_rounded_rect(x0: f32, y0: f32, x1: f32, y1: f32, r: f32, corner_segs: usize) -> Vec<[f32; 4]> {
    let mut pts = Vec::with_capacity(corner_segs * 4 + 4);
    let corners = [
        (x1 - r, y0 + r, -std::f32::consts::FRAC_PI_2, 0.0),
        (x1 - r, y1 - r, 0.0, std::f32::consts::FRAC_PI_2),
        (x0 + r, y1 - r, std::f32::consts::FRAC_PI_2, std::f32::consts::PI),
        (x0 + r, y0 + r, std::f32::consts::PI, 1.5 * std::f32::consts::PI),
    ];
    for (cx, cy, a0, a1) in corners {
        for i in 0..=corner_segs {
            let t = i as f32 / corner_segs as f32;
            let a = a0 + (a1 - a0) * t;
            pts.push((cx + r * a.cos(), cy + r * a.sin()));
        }
    }
    edges_from_points(&pts)
}

fn make_squircle_card(x0: f32, y0: f32, x1: f32, y1: f32, r: f32, corner_segs: usize) -> Vec<[f32; 4]> {
    // Superellipse-like continuous curvature corners with flat vertical sides
    // (matches Denial's iOS/Flutter smooth-corner squircle cards).
    let mut pts = Vec::with_capacity(corner_segs * 4 + 4);
    let corners = [
        (x1 - r, y0 + r, -std::f32::consts::FRAC_PI_2, 0.0),
        (x1 - r, y1 - r, 0.0, std::f32::consts::FRAC_PI_2),
        (x0 + r, y1 - r, std::f32::consts::FRAC_PI_2, std::f32::consts::PI),
        (x0 + r, y0 + r, std::f32::consts::PI, 1.5 * std::f32::consts::PI),
    ];
    for (cx, cy, a0, a1) in corners {
        for i in 0..=corner_segs {
            let t = i as f32 / corner_segs as f32;
            let a = a0 + (a1 - a0) * t;
            let (s, c) = a.sin_cos();
            let dx = c.signum() * c.abs().powf(0.72);
            let dy = s.signum() * s.abs().powf(0.72);
            pts.push((cx + r * dx, cy + r * dy));
        }
    }
    edges_from_points(&pts)
}

fn make_wavy_pill(
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    amp: f32,
    waves: f32,
    steps_per_edge: usize,
) -> Vec<[f32; 4]> {
    let mut pts = Vec::with_capacity(steps_per_edge * 2 + 2);
    for i in 0..=steps_per_edge {
        let t = i as f32 / steps_per_edge as f32;
        let x = x0 + (x1 - x0) * t;
        let y = y0 + amp * (t * waves * std::f32::consts::TAU).sin();
        pts.push((x, y));
    }
    for i in (0..=steps_per_edge).rev() {
        let t = i as f32 / steps_per_edge as f32;
        let x = x0 + (x1 - x0) * t;
        let y = y1 + amp * (t * waves * std::f32::consts::TAU + 0.5).cos();
        pts.push((x, y));
    }
    edges_from_points(&pts)
}

fn make_pure_squircle_oval(cx: f32, cy: f32, rx: f32, ry: f32, n: usize) -> Vec<[f32; 4]> {
    let mut pts = Vec::with_capacity(n);
    for i in 0..n {
        let a = (i as f32 / n as f32) * std::f32::consts::TAU;
        let (s, c) = a.sin_cos();
        let x = cx + rx * c.signum() * c.abs().powf(0.65);
        let y = cy + ry * s.signum() * s.abs().powf(0.65);
        pts.push((x, y));
    }
    edges_from_points(&pts)
}

fn verify_case(case: &ShapeCase) {
    let expected = path_inscribed_interior_scalar(case.bounds, &case.edges, case.even_odd, case.pad);
    let actual = path_inscribed_interior(case.bounds, &case.edges, case.even_odd, case.pad);
    assert_eq!(
        actual.map(|r| r.map(f32::to_bits)),
        expected.map(|r| r.map(f32::to_bits)),
        "equivalence failure on {}: actual={actual:?}, expected={expected:?}",
        case.name
    );
    if let Some([rx0, ry0, rx1, ry1]) = actual {
        assert!(rx0 < rx1 && ry0 < ry1, "degenerate rect on {}", case.name);
        let verify = [rx0 - 0.6, ry0 - 0.6, rx1 + 0.6, ry1 + 0.6];
        for (i, &e) in case.edges.iter().enumerate() {
            assert!(
                !segment_intersects_aabb_scalar(e, verify),
                "soundness violation on {}: edge {i} intersects {verify:?}",
                case.name
            );
        }
        assert!(
            point_in_path_scalar(&case.edges, case.even_odd, 0.5 * (rx0 + rx1), 0.5 * (ry0 + ry1)),
            "soundness violation on {}: center outside path",
            case.name
        );
    }
}

fn bench_ns<F: FnMut() -> Option<[f32; 4]>>(calls_per_sample: usize, mut f: F) -> f64 {
    let warmup = (calls_per_sample / 4).max(256);
    let mut sink = 0.0f32;
    for _ in 0..warmup {
        if let Some(r) = f() {
            sink += r[0] + r[2];
        }
    }
    black_box(sink);

    let samples = 41usize;
    let mut ns_per_call = Vec::with_capacity(samples);
    for _ in 0..samples {
        let start = Instant::now();
        let mut acc = 0.0f32;
        for _ in 0..calls_per_sample {
            if let Some(r) = f() {
                acc += r[0] + r[1] + r[2] + r[3];
            }
        }
        let elapsed = start.elapsed().as_nanos() as f64;
        black_box(acc);
        ns_per_call.push(elapsed / calls_per_sample as f64);
    }
    ns_per_call.sort_by(f64::total_cmp);
    ns_per_call[samples / 2]
}

fn main() {
    let rr16 = make_rounded_rect(0.0, 0.0, 360.0, 220.0, 24.0, 3);
    assert_eq!(rr16.len(), 16);

    let sq48 = make_squircle_card(0.0, 0.0, 420.0, 680.0, 44.0, 11);
    assert_eq!(sq48.len(), 48);

    let wavy96 = make_wavy_pill(0.0, 20.0, 480.0, 220.0, 12.0, 3.0, 47);
    assert_eq!(wavy96.len(), 96);

    let curved200 = make_wavy_pill(0.0, 30.0, 1080.0, 640.0, 18.0, 6.0, 99);
    assert_eq!(curved200.len(), 200);

    let oval64 = make_pure_squircle_oval(200.0, 200.0, 180.0, 180.0, 64);
    assert_eq!(oval64.len(), 64);

    let cases = [
        ShapeCase {
            name: "16-edge rounded rect (interior)",
            bounds: bounds_of(&rr16),
            edges: rr16,
            even_odd: false,
            pad: 1.5,
        },
        ShapeCase {
            name: "48-edge squircle card (interior)",
            bounds: bounds_of(&sq48),
            edges: sq48,
            even_odd: false,
            pad: 1.5,
        },
        ShapeCase {
            name: "96-edge wavy pill (interior)",
            bounds: bounds_of(&wavy96),
            edges: wavy96,
            even_odd: false,
            pad: 1.5,
        },
        ShapeCase {
            name: "200-edge complex curved clip (interior)",
            bounds: bounds_of(&curved200),
            edges: curved200,
            even_odd: false,
            pad: 1.5,
        },
        ShapeCase {
            name: "64-edge closed oval (early-reject None)",
            bounds: bounds_of(&oval64),
            edges: oval64,
            even_odd: false,
            pad: 1.5,
        },
    ];

    println!("=== Stagecraft path_inscribed_interior Benchmark ===");
    println!(
        "arch={}  simd_backend={}",
        std::env::consts::ARCH,
        simd_backend_name()
    );
    println!();

    for case in &cases {
        verify_case(case);
    }
    println!("Equivalence & soundness checks: PASS (bit-for-bit identical to scalar)");
    println!();
    println!(
        "{:<42} {:>12} {:>12} {:>10}  {:>6}",
        "Shape", "scalar (ns)", "simd (ns)", "speedup", "result"
    );
    println!("{}", "-".repeat(88));

    let mut total_scalar = 0.0f64;
    let mut total_simd = 0.0f64;
    for case in &cases {
        let calls = if case.edges.len() >= 150 { 4_000 } else { 10_000 };
        let b = case.bounds;
        let e = &case.edges;
        let eo = case.even_odd;
        let pad = case.pad;

        let scalar_ns = bench_ns(calls, || {
            path_inscribed_interior_scalar(black_box(b), black_box(e), black_box(eo), black_box(pad))
        });
        let simd_ns = bench_ns(calls, || {
            path_inscribed_interior(black_box(b), black_box(e), black_box(eo), black_box(pad))
        });
        let speedup = scalar_ns / simd_ns;
        let tag = if path_inscribed_interior(b, e, eo, pad).is_some() {
            "Some"
        } else {
            "None"
        };
        total_scalar += scalar_ns;
        total_simd += simd_ns;
        println!(
            "{:<42} {:>12.1} {:>12.1} {:>9.2}x  {:>6}",
            case.name, scalar_ns, simd_ns, speedup, tag
        );
    }
    println!("{}", "-".repeat(88));
    println!(
        "{:<42} {:>12.1} {:>12.1} {:>9.2}x",
        "Sum across all 5 shapes",
        total_scalar,
        total_simd,
        total_scalar / total_simd
    );
}
