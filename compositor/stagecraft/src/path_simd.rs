//! SIMD-accelerated `path_inscribed_interior` for Stagecraft path clips.
//!
//! Computes a provably sound axis-aligned interior rectangle strictly inside a
//! polygon (`edges: &[[f32; 4]]`) with at least `pad` clearance from every edge:
//! - On AArch64: hand-rolled NEON inline `asm!` using `ld4` deinterleaving into
//!   32-byte aligned stack SoA buffers, online connected-chain Y-span
//!   coalescing, 8-edge unrolled NEON scanline filtering, 8-edge NEON
//!   `point_in_path`, and 8-edge Y-first AABB rejection before exact scalar
//!   Liang-Barsky.
//! - On x86-64: runtime-detected AVX2 (8-wide SoA) with an SSE2 (4-wide SoA)
//!   baseline.
//! - Branchless compare-swap sorting networks for small scanline crossing counts
//!   (`n <= 8`), eliminating `insertion_sort_shift_left` overhead on the hot
//!   path.
//! - Size-specialized stack buffers (`<= 64` edges uses < 2 KiB stack, avoiding
//!   page stack-probing on all common UI shapes; `65..=256` uses 256-edge
//!   buffers in a separate non-inlined path).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]

use std::mem::MaybeUninit;
use std::ptr::addr_of_mut;

/// Small-path fast capacity (covers rounded rects, squircles, wavy reveals
/// with <= 64 edges in a < 2 KiB stack frame, avoiding stack probes).
const SMALL_EDGES: usize = 64;

/// Maximum number of edges supported by `path_inscribed_interior`.
const MAX_EDGES: usize = 256;

/// Verify-box expansion margin matching the AA coverage proof in `record.rs`.
const VERIFY_MARGIN: f32 = 0.6;

/// Horizontal-span threshold distinguishing non-vertical edges from vertical edges.
const NON_VERT_EPS: f32 = 1e-3;

/// 32-byte aligned Structure-of-Arrays edge storage on the stack.
/// Only `[0..n_pad8]` is initialized and accessed per call.
#[repr(C, align(32))]
struct EdgeSoa<const N: usize> {
    x0: [f32; N],
    y0: [f32; N],
    x1: [f32; N],
    y1: [f32; N],
}

/// Exact scalar ray-crossing point-in-polygon test matching `clip_coverage.glsl`'s
/// `pathCoverage` (half-open vertical span, nonzero or even-odd fill rule).
#[inline]
pub fn point_in_path_scalar(edges: &[[f32; 4]], even_odd: bool, px: f32, py: f32) -> bool {
    let mut winding = 0i32;
    for &[x0, y0, x1, y1] in edges {
        if (y0 <= py) != (y1 <= py) {
            let up = y1 > y0;
            let lhs = (py - y0) * (x1 - x0);
            let rhs = (px - x0) * (y1 - y0);
            if if up { lhs > rhs } else { lhs < rhs } {
                winding += if up { 1 } else { -1 };
            }
        }
    }
    if even_odd {
        (winding & 1) != 0
    } else {
        winding != 0
    }
}

/// Exact Liang-Barsky clip test after AABB overlap is already known.
#[inline(always)]
fn liang_barsky([x0, y0, x1, y1]: [f32; 4], [rx0, ry0, rx1, ry1]: [f32; 4]) -> bool {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let mut t0 = 0.0f32;
    let mut t1 = 1.0f32;
    for (p, q) in [
        (-dx, x0 - rx0),
        (dx, rx1 - x0),
        (-dy, y0 - ry0),
        (dy, ry1 - y0),
    ] {
        if p.abs() <= 1e-12 {
            if q < 0.0 {
                return false;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return false;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 {
                    return false;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }
    t0 <= t1
}

/// Exact scalar Liang-Barsky test: true if closed segment `(x0, y0)-(x1, y1)`
/// touches or intersects closed axis-aligned rectangle `[rx0, ry0, rx1, ry1]`.
#[inline]
pub fn segment_intersects_aabb_scalar(
    [x0, y0, x1, y1]: [f32; 4],
    [rx0, ry0, rx1, ry1]: [f32; 4],
) -> bool {
    if x0.max(x1) < rx0 || x0.min(x1) > rx1 || y0.max(y1) < ry0 || y0.min(y1) > ry1 {
        return false;
    }
    liang_barsky([x0, y0, x1, y1], [rx0, ry0, rx1, ry1])
}

/// Original scalar reference implementation kept for differential testing and
/// benchmarking.
pub fn path_inscribed_interior_scalar(
    bounds: [f32; 4],
    edges: &[[f32; 4]],
    even_odd: bool,
    pad: f32,
) -> Option<[f32; 4]> {
    if edges.len() < 5 || edges.len() > MAX_EDGES {
        return None;
    }
    let [bx0, by0, bx1, by1] = bounds;
    if bx1 - bx0 <= 2.0 * pad + 2.0 || by1 - by0 <= 2.0 * pad + 2.0 {
        return None;
    }

    let mut y_spans = [(0.0f32, 0.0f32); MAX_EDGES];
    let mut y_len = 0usize;
    for &[x0, y0, x1, y1] in edges {
        if (x1 - x0).abs() > NON_VERT_EPS {
            y_spans[y_len] = (y0.min(y1), y0.max(y1));
            y_len += 1;
        }
    }
    let y_spans = &mut y_spans[..y_len];
    y_spans.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));

    let mut best_y = (0.0f32, 0.0f32);
    let mut cur_max = by0;
    for &(s0, s1) in y_spans.iter() {
        if s0 > cur_max && (s0 - cur_max) > (best_y.1 - best_y.0) {
            best_y = (cur_max, s0);
        }
        cur_max = cur_max.max(s1);
    }
    if by1 > cur_max && (by1 - cur_max) > (best_y.1 - best_y.0) {
        best_y = (cur_max, by1);
    }
    let (gy0, gy1) = best_y;
    if gy1 - gy0 <= 2.0 * pad + 2.0 {
        return None;
    }

    let y_mid = 0.5 * (gy0 + gy1);
    let mut xs = [0.0f32; MAX_EDGES];
    let mut x_len = 0usize;
    for &[x0, y0, x1, y1] in edges {
        if (y0 <= y_mid) != (y1 <= y_mid) {
            let x = x0 + (y_mid - y0) * (x1 - x0) / (y1 - y0);
            xs[x_len] = x;
            x_len += 1;
        }
    }
    if x_len < 2 {
        return None;
    }
    let xs = &mut xs[..x_len];
    xs.sort_unstable_by(|a, b| a.total_cmp(b));

    let mut best_x = (0.0f32, 0.0f32);
    for pair in xs.windows(2) {
        let (xa, xb) = (pair[0], pair[1]);
        if xb - xa > best_x.1 - best_x.0
            && point_in_path_scalar(edges, even_odd, 0.5 * (xa + xb), y_mid)
        {
            best_x = (xa, xb);
        }
    }
    let rx0 = best_x.0 + pad;
    let ry0 = gy0 + pad;
    let rx1 = best_x.1 - pad;
    let ry1 = gy1 - pad;
    if rx1 <= rx0 + 1.0 || ry1 <= ry0 + 1.0 {
        return None;
    }

    let verify = [
        rx0 - VERIFY_MARGIN,
        ry0 - VERIFY_MARGIN,
        rx1 + VERIFY_MARGIN,
        ry1 + VERIFY_MARGIN,
    ];
    for &e in edges {
        if segment_intersects_aabb_scalar(e, verify) {
            return None;
        }
    }
    if !point_in_path_scalar(edges, even_odd, 0.5 * (rx0 + rx1), 0.5 * (ry0 + ry1)) {
        return None;
    }
    Some([rx0, ry0, rx1, ry1])
}

/// Outlined fallback sort so `driftsort` scratch space never bloats the hot
/// SIMD stack frame.
#[cold]
#[inline(never)]
fn sort_xs_cold(xs: &mut [f32]) {
    xs.sort_unstable_by(f32::total_cmp);
}

/// Outlined fallback sort for disconnected polygons with > 8 coalesced Y-spans.
#[cold]
#[inline(never)]
fn sort_y_spans_cold(spans: &mut [(f32, f32)]) {
    spans.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
}

/// Branchless compare-swap for two finite `f32` values (compiles to `fcmp` +
/// `fcsel` on AArch64 without sNaN-quieting `fminnm s, s, s` ops).
#[inline(always)]
fn cswap_finite(xs: &mut [f32], i: usize, j: usize) {
    let a = xs[i];
    let b = xs[j];
    let lt = a < b;
    xs[i] = if lt { a } else { b };
    xs[j] = if lt { b } else { a };
}

/// Optimal branchless sorting networks for `xs.len() <= 8` when all values are
/// finite (`sum_finite == true`), falling back to `sort_xs_cold` otherwise.
#[inline(always)]
fn sort_xs_fast(xs: &mut [f32], sum_finite: bool) {
    let n = xs.len();
    if n == 2 && sum_finite {
        cswap_finite(xs, 0, 1);
        return;
    }
    if n <= 1 {
        return;
    }
    if !sum_finite || n > 8 {
        sort_xs_cold(xs);
        return;
    }
    sort_xs_network_3_to_8(xs);
}

/// Out-of-the-way sorting networks for `3 <= xs.len() <= 8` finite elements.
#[inline]
fn sort_xs_network_3_to_8(xs: &mut [f32]) {
    match xs.len() {
        3 => {
            cswap_finite(xs, 0, 2);
            cswap_finite(xs, 0, 1);
            cswap_finite(xs, 1, 2);
        }
        4 => {
            cswap_finite(xs, 0, 1);
            cswap_finite(xs, 2, 3);
            cswap_finite(xs, 0, 2);
            cswap_finite(xs, 1, 3);
            cswap_finite(xs, 1, 2);
        }
        5 => {
            cswap_finite(xs, 0, 1);
            cswap_finite(xs, 3, 4);
            cswap_finite(xs, 2, 4);
            cswap_finite(xs, 2, 3);
            cswap_finite(xs, 0, 3);
            cswap_finite(xs, 0, 2);
            cswap_finite(xs, 1, 4);
            cswap_finite(xs, 1, 3);
            cswap_finite(xs, 1, 2);
        }
        6 => {
            cswap_finite(xs, 1, 2);
            cswap_finite(xs, 0, 2);
            cswap_finite(xs, 0, 1);
            cswap_finite(xs, 4, 5);
            cswap_finite(xs, 3, 5);
            cswap_finite(xs, 3, 4);
            cswap_finite(xs, 0, 3);
            cswap_finite(xs, 1, 4);
            cswap_finite(xs, 2, 5);
            cswap_finite(xs, 2, 4);
            cswap_finite(xs, 1, 3);
            cswap_finite(xs, 2, 3);
        }
        7 => {
            cswap_finite(xs, 1, 2);
            cswap_finite(xs, 3, 4);
            cswap_finite(xs, 5, 6);
            cswap_finite(xs, 0, 2);
            cswap_finite(xs, 3, 5);
            cswap_finite(xs, 4, 6);
            cswap_finite(xs, 0, 1);
            cswap_finite(xs, 4, 5);
            cswap_finite(xs, 2, 6);
            cswap_finite(xs, 0, 4);
            cswap_finite(xs, 1, 5);
            cswap_finite(xs, 0, 3);
            cswap_finite(xs, 2, 5);
            cswap_finite(xs, 1, 3);
            cswap_finite(xs, 2, 4);
            cswap_finite(xs, 2, 3);
        }
        8 => {
            cswap_finite(xs, 0, 1);
            cswap_finite(xs, 2, 3);
            cswap_finite(xs, 4, 5);
            cswap_finite(xs, 6, 7);
            cswap_finite(xs, 0, 2);
            cswap_finite(xs, 1, 3);
            cswap_finite(xs, 4, 6);
            cswap_finite(xs, 5, 7);
            cswap_finite(xs, 1, 2);
            cswap_finite(xs, 5, 6);
            cswap_finite(xs, 0, 4);
            cswap_finite(xs, 3, 7);
            cswap_finite(xs, 1, 5);
            cswap_finite(xs, 2, 6);
            cswap_finite(xs, 1, 4);
            cswap_finite(xs, 3, 6);
            cswap_finite(xs, 2, 4);
            cswap_finite(xs, 3, 5);
            cswap_finite(xs, 3, 4);
        }
        _ => unreachable!(),
    }
}

/// Online interval coalescer for Y-spans: merges any overlapping or touching
/// interval `[s0, s1]` into the active span `(cur_s0, cur_s1)` without changing
/// the exact set union.
#[inline(always)]
fn push_or_coalesce_span<const N: usize>(
    spans: &mut [MaybeUninit<(f32, f32)>; N],
    span_len: &mut usize,
    has_cur: &mut bool,
    cur_s0: &mut f32,
    cur_s1: &mut f32,
    s0: f32,
    s1: f32,
) {
    if !*has_cur {
        *cur_s0 = s0;
        *cur_s1 = s1;
        *has_cur = true;
    } else if s0 <= *cur_s1 && s1 >= *cur_s0 {
        *cur_s0 = (*cur_s0).min(s0);
        *cur_s1 = (*cur_s1).max(s1);
    } else {
        spans[*span_len].write((*cur_s0, *cur_s1));
        *span_len += 1;
        *cur_s0 = s0;
        *cur_s1 = s1;
    }
}

/// Finds the widest uncovered Y-gap inside `[by0, by1]` given coalesced spans.
#[inline(always)]
fn widest_y_gap(spans: &mut [(f32, f32)], by0: f32, by1: f32) -> (f32, f32) {
    let n = spans.len();
    if n == 0 {
        return if by1 > by0 { (by0, by1) } else { (0.0, 0.0) };
    }
    if n == 2 {
        if spans[0].0.total_cmp(&spans[1].0).is_gt() {
            spans.swap(0, 1);
        }
    } else if n > 2 && n <= 8 {
        for i in 1..n {
            let key = spans[i];
            let mut j = i;
            while j > 0 && spans[j - 1].0.total_cmp(&key.0).is_gt() {
                spans[j] = spans[j - 1];
                j -= 1;
            }
            spans[j] = key;
        }
    } else if n > 8 {
        sort_y_spans_cold(spans);
    }

    let mut best_y = (0.0f32, 0.0f32);
    let mut cur_max = by0;
    for &(s0, s1) in spans.iter() {
        if s0 > cur_max && (s0 - cur_max) > (best_y.1 - best_y.0) {
            best_y = (cur_max, s0);
        }
        cur_max = cur_max.max(s1);
    }
    if by1 > cur_max && (by1 - cur_max) > (best_y.1 - best_y.0) {
        best_y = (cur_max, by1);
    }
    best_y
}

/// Evaluates exact scanline crossings from packed `(base << 8) | mask8` hits.
///
/// # Safety
/// - Every index `base + lane` implied by `hits` must be `< len` (which holds
///   because padding lanes use `y0 = y1 = -INF` and never cross).
/// - `x0, y0, x1, y1` must be readable for `len` elements.
/// - `xs_out` must be writable for at least `len` `f32` elements.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
#[inline(always)]
unsafe fn collect_crossings_from_hits(
    hits: &[u16],
    x0: *const f32,
    y0: *const f32,
    x1: *const f32,
    y1: *const f32,
    y_mid: f32,
    xs_out: *mut f32,
) -> (usize, bool) {
    let mut x_len = 0usize;
    let mut sum = 0.0f32;
    for &packed in hits {
        let base = (packed >> 8) as usize;
        let mut mask = (packed & 0xFF) as u32;
        while mask != 0 {
            let lane = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let idx = base + lane;
            // SAFETY: Caller guarantees every hit index is in-bounds of the SoA arrays.
            let (ex0, ey0, ex1, ey1) = unsafe {
                (
                    *x0.add(idx),
                    *y0.add(idx),
                    *x1.add(idx),
                    *y1.add(idx),
                )
            };
            let x = ex0 + (y_mid - ey0) * (ex1 - ex0) / (ey1 - ey0);
            // SAFETY: At most `edges.len()` crossings exist, within `xs_out` capacity.
            unsafe {
                *xs_out.add(x_len) = x;
            }
            sum += x;
            x_len += 1;
        }
    }
    (x_len, sum.is_finite())
}

/// Runs exact scalar Liang-Barsky on the rare edges that survived SIMD 2D AABB
/// rejection.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
#[inline(always)]
fn verify_aabb_hits(hits: &[u16], edges: &[[f32; 4]], verify: [f32; 4]) -> bool {
    let len = edges.len();
    for &packed in hits {
        let base = (packed >> 8) as usize;
        let mut mask = (packed & 0xFF) as u32;
        while mask != 0 {
            let lane = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let idx = base + lane;
            if idx < len && liang_barsky(edges[idx], verify) {
                return true;
            }
        }
    }
    false
}

/// Fills remaining tail edges `full..len` into SoA, updates Y-spans, and pads
/// `len..n_pad8` with `y0 = y1 = -INF` so padding lanes never trigger crossings
/// or AABB overlap.
///
/// # Safety
/// `x0, y0, x1, y1` must each be valid for writes of `n_pad8` elements, with
/// `full <= edges.len() <= n_pad8 <= N`.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
unsafe fn finish_soa_tail<const N: usize>(
    edges: &[[f32; 4]],
    full: usize,
    n_pad8: usize,
    x0_ptr: *mut f32,
    y0_ptr: *mut f32,
    x1_ptr: *mut f32,
    y1_ptr: *mut f32,
    spans: &mut [MaybeUninit<(f32, f32)>; N],
    span_len: &mut usize,
    has_cur: &mut bool,
    cur_s0: &mut f32,
    cur_s1: &mut f32,
) {
    let len = edges.len();
    for (offset, &[ex0, ey0, ex1, ey1]) in edges[full..len].iter().enumerate() {
        let idx = full + offset;
        // SAFETY: `idx < len <= n_pad8` and caller guarantees `n_pad8` capacity.
        unsafe {
            *x0_ptr.add(idx) = ex0;
            *y0_ptr.add(idx) = ey0;
            *x1_ptr.add(idx) = ex1;
            *y1_ptr.add(idx) = ey1;
        }
        if (ex1 - ex0).abs() > NON_VERT_EPS {
            push_or_coalesce_span(
                spans,
                span_len,
                has_cur,
                cur_s0,
                cur_s1,
                ey0.min(ey1),
                ey0.max(ey1),
            );
        }
    }
    for idx in len..n_pad8 {
        // SAFETY: `idx < n_pad8` and caller guarantees `n_pad8` capacity.
        unsafe {
            *x0_ptr.add(idx) = 0.0;
            *y0_ptr.add(idx) = f32::NEG_INFINITY;
            *x1_ptr.add(idx) = 0.0;
            *y1_ptr.add(idx) = f32::NEG_INFINITY;
        }
    }
}

// ============================================================================
// AArch64 Hand-Rolled NEON `ld4` Inline Assembly Backend
// ============================================================================

#[cfg(target_arch = "aarch64")]
mod neon {
    use std::arch::asm;

    use super::*;

    #[repr(C, align(16))]
    struct Align16([u32; 4]);

    static BITS_LO: Align16 = Align16([1, 2, 4, 8]);
    static CONN_BITS: Align16 = Align16([16, 32, 64, 0]);
    static BITS_HI: Align16 = Align16([16, 32, 64, 128]);

    /// Hand-rolled NEON `ld4` deinterleaver: loads 4 `[x0, y0, x1, y1]` edges
    /// per iteration, stores SoA `x0, y0, x1, y1`, computes per-chunk `ymin`
    /// and `ymax` via `fminnmv`/`fmaxnmv`, and packs 7-bit chunk metadata
    /// (bits 0..3 = non-vertical mask `|x1-x0| > 1e-3`, bits 4..6 = interior
    /// vertex connectivity `y1[k] == y0[k+1]`).
    ///
    /// # Safety
    /// - `src` must be valid for reads of `n_chunks4 * 4` `[f32; 4]` elements.
    /// - `dx0, dy0, dx1, dy1` must be valid for writes of `n_chunks4 * 4` `f32`s.
    /// - `meta, cmin, cmax` must be valid for writes of `n_chunks4` elements.
    /// - `n_chunks4 >= 1`.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    unsafe fn deinterleave_edges_neon(
        src: *const [f32; 4],
        n_chunks4: usize,
        dx0: *mut f32,
        dy0: *mut f32,
        dx1: *mut f32,
        dy1: *mut f32,
        meta: *mut u8,
        cmin: *mut f32,
        cmax: *mut f32,
    ) {
        let eps_bits = NON_VERT_EPS.to_bits();
        let bits_lo = BITS_LO.0.as_ptr();
        let conn_bits = CONN_BITS.0.as_ptr();

        // SAFETY: Caller guarantees all pointer bounds and `n_chunks4 >= 1`.
        // Only caller-saved NEON registers (v0..v7, v16..v18) are clobbered.
        unsafe {
            asm!(
                "dup v16.4s, {eps:w}",
                "ldr q17, [{bits_lo}]",
                "ldr q18, [{conn_bits}]",
                "2:",
                "ld4 {{v0.4s, v1.4s, v2.4s, v3.4s}}, [{src}], #64",
                "str q0, [{dx0}], #16",
                "str q1, [{dy0}], #16",
                "str q2, [{dx1}], #16",
                "str q3, [{dy1}], #16",
                "fabd v4.4s, v2.4s, v0.4s",
                "fcmgt v4.4s, v4.4s, v16.4s",
                "ext v5.16b, v1.16b, v1.16b, #4",
                "fcmeq v5.4s, v3.4s, v5.4s",
                "and v4.16b, v4.16b, v17.16b",
                "and v5.16b, v5.16b, v18.16b",
                "orr v4.16b, v4.16b, v5.16b",
                "addv s4, v4.4s",
                "fminnm v6.4s, v1.4s, v3.4s",
                "fmaxnm v7.4s, v1.4s, v3.4s",
                "fminnmv s6, v6.4s",
                "fmaxnmv s7, v7.4s",
                "fmov {tmp:w}, s4",
                "strb {tmp:w}, [{meta}], #1",
                "str s6, [{cmin}], #4",
                "str s7, [{cmax}], #4",
                "subs {cnt}, {cnt}, #1",
                "b.ne 2b",
                src = inout(reg) src => _,
                cnt = inout(reg) n_chunks4 => _,
                dx0 = inout(reg) dx0 => _,
                dy0 = inout(reg) dy0 => _,
                dx1 = inout(reg) dx1 => _,
                dy1 = inout(reg) dy1 => _,
                meta = inout(reg) meta => _,
                cmin = inout(reg) cmin => _,
                cmax = inout(reg) cmax => _,
                eps = in(reg) eps_bits,
                bits_lo = in(reg) bits_lo,
                conn_bits = in(reg) conn_bits,
                tmp = out(reg) _,
                out("v0") _, out("v1") _, out("v2") _, out("v3") _,
                out("v4") _, out("v5") _, out("v6") _, out("v7") _,
                out("v16") _, out("v17") _, out("v18") _,
                options(nostack),
            );
        }
    }

    /// 8-edge unrolled NEON scanline filter: finds every 8-edge chunk containing
    /// at least one edge with `(y0 <= y_mid) != (y1 <= y_mid)` and packs
    /// `(base << 8) | mask8` into `hits`.
    ///
    /// # Safety
    /// - `py0` and `py1` must be readable for `n_chunks8 * 8` `f32` elements.
    /// - `hits` must be writable for `n_chunks8` `u16` elements.
    /// - `1 <= n_chunks8 <= 32`.
    #[inline(always)]
    unsafe fn scanline_crossings_neon(
        py0: *const f32,
        py1: *const f32,
        n_chunks8: usize,
        y_mid: f32,
        hits: *mut u16,
    ) -> usize {
        let ymid_bits = y_mid.to_bits();
        let bits_lo = BITS_LO.0.as_ptr();
        let bits_hi = BITS_HI.0.as_ptr();
        let mut hits_cur = hits;
        let base: u32 = 0;

        // SAFETY: Caller guarantees all pointers and `1 <= n_chunks8 <= 32`.
        // Only caller-saved NEON registers (v0..v7, v16..v18) are clobbered.
        unsafe {
            asm!(
                "dup v16.4s, {ymid:w}",
                "ldr q17, [{bits_lo}]",
                "ldr q18, [{bits_hi}]",
                "2:",
                "ldr q0, [{py0}], #16",
                "ldr q1, [{py1}], #16",
                "ldr q2, [{py0}], #16",
                "ldr q3, [{py1}], #16",
                "fcmge v4.4s, v16.4s, v0.4s",
                "fcmge v5.4s, v16.4s, v1.4s",
                "fcmge v6.4s, v16.4s, v2.4s",
                "fcmge v7.4s, v16.4s, v3.4s",
                "eor v4.16b, v4.16b, v5.16b",
                "eor v6.16b, v6.16b, v7.16b",
                "orr v5.16b, v4.16b, v6.16b",
                "umaxv s5, v5.4s",
                "fmov {tmp:w}, s5",
                "cbz {tmp:w}, 3f",
                "and v4.16b, v4.16b, v17.16b",
                "and v6.16b, v6.16b, v18.16b",
                "orr v4.16b, v4.16b, v6.16b",
                "addv s4, v4.4s",
                "fmov {tmp:w}, s4",
                "orr {tmp:w}, {tmp:w}, {base:w}, lsl #8",
                "strh {tmp:w}, [{hits}], #2",
                "3:",
                "add {base:w}, {base:w}, #8",
                "subs {cnt}, {cnt}, #1",
                "b.ne 2b",
                py0 = inout(reg) py0 => _,
                py1 = inout(reg) py1 => _,
                cnt = inout(reg) n_chunks8 => _,
                hits = inout(reg) hits_cur,
                base = inout(reg) base => _,
                ymid = in(reg) ymid_bits,
                bits_lo = in(reg) bits_lo,
                bits_hi = in(reg) bits_hi,
                tmp = out(reg) _,
                out("v0") _, out("v1") _, out("v2") _, out("v3") _,
                out("v4") _, out("v5") _, out("v6") _, out("v7") _,
                out("v16") _, out("v17") _, out("v18") _,
                options(nostack),
            );
        }
        (hits_cur as usize - hits as usize) / std::mem::size_of::<u16>()
    }

    /// 8-edge unrolled NEON ray-casting `point_in_path`: skips non-crossing
    /// 8-edge chunks without loading `x0`/`x1`, and computes exact signed
    /// winding in NEON for crossing chunks without divisions or FMA rounding.
    ///
    /// # Safety
    /// - `px0, py0, px1, py1` must each be readable for `n_chunks8 * 8` `f32`s.
    /// - `n_chunks8 >= 1`.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    unsafe fn point_in_path_soa_neon(
        px0: *const f32,
        py0: *const f32,
        px1: *const f32,
        py1: *const f32,
        n_chunks8: usize,
        even_odd: bool,
        px: f32,
        py: f32,
    ) -> bool {
        let py_bits = py.to_bits();
        let px_bits = px.to_bits();
        let off: usize = 0;
        let winding: i32;

        // SAFETY: Caller guarantees all 4 SoA pointers are readable for `n_chunks8 * 8`
        // `f32` elements and `n_chunks8 >= 1`. Only caller-saved NEON registers
        // (v0..v7, v16..v26) are used.
        unsafe {
            asm!(
                "dup v16.4s, {py:w}",
                "dup v17.4s, {px:w}",
                "movi v20.4s, #0",
                "2:",
                "ldr q0, [{py0}], #16",
                "ldr q1, [{py1}], #16",
                "ldr q2, [{py0}], #16",
                "ldr q3, [{py1}], #16",
                "fcmge v4.4s, v16.4s, v0.4s",
                "fcmge v5.4s, v16.4s, v1.4s",
                "fcmge v6.4s, v16.4s, v2.4s",
                "fcmge v7.4s, v16.4s, v3.4s",
                "eor v4.16b, v4.16b, v5.16b",
                "eor v6.16b, v6.16b, v7.16b",
                "orr v5.16b, v4.16b, v6.16b",
                "umaxv s5, v5.4s",
                "fmov {tmp:w}, s5",
                "cbz {tmp:w}, 3f",
                // Crossing chunk: load x0/x1 for lanes 0..3 and 4..7.
                "add {p0}, {px0}, {off}",
                "add {p1}, {px1}, {off}",
                // Lanes 0..3
                "ldr q18, [{p0}]",
                "ldr q19, [{p1}]",
                "fsub v21.4s, v16.4s, v0.4s",
                "fsub v22.4s, v19.4s, v18.4s",
                "fmul v21.4s, v21.4s, v22.4s",
                "fsub v23.4s, v17.4s, v18.4s",
                "fsub v24.4s, v1.4s, v0.4s",
                "fmul v23.4s, v23.4s, v24.4s",
                "fcmgt v25.4s, v1.4s, v0.4s",
                "fcmgt v26.4s, v21.4s, v23.4s",
                "fcmlt v22.4s, v21.4s, v23.4s",
                "and v26.16b, v26.16b, v25.16b",
                "and v26.16b, v26.16b, v4.16b",
                "bic v22.16b, v22.16b, v25.16b",
                "and v22.16b, v22.16b, v4.16b",
                "sub v20.4s, v20.4s, v26.4s",
                "add v20.4s, v20.4s, v22.4s",
                // Lanes 4..7
                "ldr q18, [{p0}, #16]",
                "ldr q19, [{p1}, #16]",
                "fsub v21.4s, v16.4s, v2.4s",
                "fsub v22.4s, v19.4s, v18.4s",
                "fmul v21.4s, v21.4s, v22.4s",
                "fsub v23.4s, v17.4s, v18.4s",
                "fsub v24.4s, v3.4s, v2.4s",
                "fmul v23.4s, v23.4s, v24.4s",
                "fcmgt v25.4s, v3.4s, v2.4s",
                "fcmgt v26.4s, v21.4s, v23.4s",
                "fcmlt v22.4s, v21.4s, v23.4s",
                "and v26.16b, v26.16b, v25.16b",
                "and v26.16b, v26.16b, v6.16b",
                "bic v22.16b, v22.16b, v25.16b",
                "and v22.16b, v22.16b, v6.16b",
                "sub v20.4s, v20.4s, v26.4s",
                "add v20.4s, v20.4s, v22.4s",
                "3:",
                "add {off}, {off}, #32",
                "subs {cnt}, {cnt}, #1",
                "b.ne 2b",
                "addv s20, v20.4s",
                "fmov {winding:w}, s20",
                px0 = in(reg) px0,
                py0 = inout(reg) py0 => _,
                px1 = in(reg) px1,
                py1 = inout(reg) py1 => _,
                cnt = inout(reg) n_chunks8 => _,
                off = inout(reg) off => _,
                py = in(reg) py_bits,
                px = in(reg) px_bits,
                p0 = out(reg) _,
                p1 = out(reg) _,
                tmp = out(reg) _,
                winding = lateout(reg) winding,
                out("v0") _, out("v1") _, out("v2") _, out("v3") _,
                out("v4") _, out("v5") _, out("v6") _, out("v7") _,
                out("v16") _, out("v17") _, out("v18") _, out("v19") _,
                out("v20") _, out("v21") _, out("v22") _, out("v23") _,
                out("v24") _, out("v25") _, out("v26") _,
                options(pure, readonly, nostack),
            );
        }
        if even_odd {
            (winding & 1) != 0
        } else {
            winding != 0
        }
    }

    /// 8-edge unrolled NEON Y-first AABB rejector: checks `ymax < vy0 || ymin > vy1`
    /// across 8 edges without touching `x0`/`x1`; only loads `x0`/`x1` on Y-survivors
    /// and packs `(base << 8) | survive_mask8` into `hits` for any 2D AABB survivor.
    ///
    /// # Safety
    /// - `px0, py0, px1, py1` must each be readable for `n_chunks8 * 8` `f32`s.
    /// - `hits` must be writable for `n_chunks8` `u16` elements.
    /// - `1 <= n_chunks8 <= 32`.
    #[inline(always)]
    unsafe fn aabb_filter_soa_neon(
        px0: *const f32,
        py0: *const f32,
        px1: *const f32,
        py1: *const f32,
        n_chunks8: usize,
        verify: [f32; 4],
        hits: *mut u16,
    ) -> usize {
        let vx0_bits = verify[0].to_bits();
        let vy0_bits = verify[1].to_bits();
        let vx1_bits = verify[2].to_bits();
        let vy1_bits = verify[3].to_bits();
        let bits_lo = BITS_LO.0.as_ptr();
        let bits_hi = BITS_HI.0.as_ptr();
        let mut hits_cur = hits;
        let off: usize = 0;

        // SAFETY: Caller guarantees all pointer bounds and `1 <= n_chunks8 <= 32`.
        // Only caller-saved NEON registers (v0..v7, v16..v29) are used.
        unsafe {
            asm!(
                "dup v16.4s, {vy0:w}",
                "dup v17.4s, {vy1:w}",
                "dup v18.4s, {vx0:w}",
                "dup v19.4s, {vx1:w}",
                "ldr q20, [{bits_lo}]",
                "ldr q21, [{bits_hi}]",
                "2:",
                "ldr q0, [{py0}], #16",
                "ldr q1, [{py1}], #16",
                "ldr q2, [{py0}], #16",
                "ldr q3, [{py1}], #16",
                "fminnm v4.4s, v0.4s, v1.4s",
                "fmaxnm v5.4s, v0.4s, v1.4s",
                "fminnm v6.4s, v2.4s, v3.4s",
                "fmaxnm v7.4s, v2.4s, v3.4s",
                "fcmgt v4.4s, v4.4s, v17.4s",
                "fcmlt v5.4s, v5.4s, v16.4s",
                "fcmgt v6.4s, v6.4s, v17.4s",
                "fcmlt v7.4s, v7.4s, v16.4s",
                "orr v4.16b, v4.16b, v5.16b",
                "orr v6.16b, v6.16b, v7.16b",
                "and v5.16b, v4.16b, v6.16b",
                "uminv s5, v5.4s",
                "fmov {tmp:w}, s5",
                "cbnz {tmp:w}, 3f",
                // Y-survivor: load x0/x1 and test X rejection.
                "add {p0}, {px0}, {off}",
                "add {p1}, {px1}, {off}",
                "ldr q22, [{p0}]",
                "ldr q23, [{p1}]",
                "ldr q24, [{p0}, #16]",
                "ldr q25, [{p1}, #16]",
                "fminnm v26.4s, v22.4s, v23.4s",
                "fmaxnm v27.4s, v22.4s, v23.4s",
                "fminnm v28.4s, v24.4s, v25.4s",
                "fmaxnm v29.4s, v24.4s, v25.4s",
                "fcmgt v26.4s, v26.4s, v19.4s",
                "fcmlt v27.4s, v27.4s, v18.4s",
                "fcmgt v28.4s, v28.4s, v19.4s",
                "fcmlt v29.4s, v29.4s, v18.4s",
                "orr v4.16b, v4.16b, v26.16b",
                "orr v4.16b, v4.16b, v27.16b",
                "orr v6.16b, v6.16b, v28.16b",
                "orr v6.16b, v6.16b, v29.16b",
                "and v5.16b, v4.16b, v6.16b",
                "uminv s5, v5.4s",
                "fmov {tmp:w}, s5",
                "cbnz {tmp:w}, 3f",
                // Full 2D AABB survivor: pack `(base << 8) | survive_mask8`.
                // `off == base * 4`, so `off << 6 == base << 8`.
                "bic v4.16b, v20.16b, v4.16b",
                "bic v6.16b, v21.16b, v6.16b",
                "orr v4.16b, v4.16b, v6.16b",
                "addv s4, v4.4s",
                "fmov {tmp:w}, s4",
                "orr {tmp:w}, {tmp:w}, {off:w}, lsl #6",
                "strh {tmp:w}, [{hits}], #2",
                "3:",
                "add {off}, {off}, #32",
                "subs {cnt}, {cnt}, #1",
                "b.ne 2b",
                px0 = in(reg) px0,
                py0 = inout(reg) py0 => _,
                px1 = in(reg) px1,
                py1 = inout(reg) py1 => _,
                cnt = inout(reg) n_chunks8 => _,
                hits = inout(reg) hits_cur,
                off = inout(reg) off => _,
                vy0 = in(reg) vy0_bits,
                vy1 = in(reg) vy1_bits,
                vx0 = in(reg) vx0_bits,
                vx1 = in(reg) vx1_bits,
                bits_lo = in(reg) bits_lo,
                bits_hi = in(reg) bits_hi,
                p0 = out(reg) _,
                p1 = out(reg) _,
                tmp = out(reg) _,
                out("v0") _, out("v1") _, out("v2") _, out("v3") _,
                out("v4") _, out("v5") _, out("v6") _, out("v7") _,
                out("v16") _, out("v17") _, out("v18") _, out("v19") _,
                out("v20") _, out("v21") _, out("v22") _, out("v23") _,
                out("v24") _, out("v25") _, out("v26") _, out("v27") _,
                out("v28") _, out("v29") _,
                options(nostack),
            );
        }
        (hits_cur as usize - hits as usize) / std::mem::size_of::<u16>()
    }

    /// Size-specialized AArch64 NEON pipeline (`N = 64` keeps the entire frame
    /// under 2 KiB with zero stack probes; `N = 256` handles up to 256 edges).
    #[inline(never)]
    fn path_inscribed_interior_neon_sized<const N: usize, const C4: usize, const C8: usize>(
        bounds: [f32; 4],
        edges: &[[f32; 4]],
        even_odd: bool,
        pad: f32,
    ) -> Option<[f32; 4]> {
        let len = edges.len();
        let [_bx0, by0, _bx1, by1] = bounds;
        let n_chunks4 = len / 4;
        let full = n_chunks4 * 4;
        let n_pad8 = (len + 7) & !7;
        let n_chunks8 = n_pad8 / 8;

        let mut soa = MaybeUninit::<EdgeSoa<N>>::uninit();
        let base_ptr = soa.as_mut_ptr();
        // SAFETY: `base_ptr` is valid and 32-byte aligned; `addr_of_mut!` projects
        // field pointers without dereferencing uninitialized data.
        let (x0_ptr, y0_ptr, x1_ptr, y1_ptr) = unsafe {
            (
                addr_of_mut!((*base_ptr).x0).cast::<f32>(),
                addr_of_mut!((*base_ptr).y0).cast::<f32>(),
                addr_of_mut!((*base_ptr).x1).cast::<f32>(),
                addr_of_mut!((*base_ptr).y1).cast::<f32>(),
            )
        };

        let (gy0, gy1) = {
            let mut meta = MaybeUninit::<[u8; C4]>::uninit();
            let mut cmin = MaybeUninit::<[f32; C4]>::uninit();
            let mut cmax = MaybeUninit::<[f32; C4]>::uninit();
            let meta_ptr = meta.as_mut_ptr().cast::<u8>();
            let cmin_ptr = cmin.as_mut_ptr().cast::<f32>();
            let cmax_ptr = cmax.as_mut_ptr().cast::<f32>();

            // SAFETY: `edges` has `len >= 5`, so `n_chunks4 >= 1` and `n_chunks4 * 4 <= len <= N`.
            unsafe {
                deinterleave_edges_neon(
                    edges.as_ptr(),
                    n_chunks4,
                    x0_ptr,
                    y0_ptr,
                    x1_ptr,
                    y1_ptr,
                    meta_ptr,
                    cmin_ptr,
                    cmax_ptr,
                );
            }

            let mut y_spans = [MaybeUninit::<(f32, f32)>::uninit(); N];
            let mut span_len = 0usize;
            let mut has_cur = false;
            let mut cur_s0 = 0.0f32;
            let mut cur_s1 = 0.0f32;

            for c in 0..n_chunks4 {
                // SAFETY: `c < n_chunks4`, initialized by `deinterleave_edges_neon`.
                let tag = unsafe { *meta_ptr.add(c) };
                if tag == 0x7F {
                    // SAFETY: `c < n_chunks4`, initialized by `deinterleave_edges_neon`.
                    let (lo, hi) = unsafe { (*cmin_ptr.add(c), *cmax_ptr.add(c)) };
                    push_or_coalesce_span(
                        &mut y_spans,
                        &mut span_len,
                        &mut has_cur,
                        &mut cur_s0,
                        &mut cur_s1,
                        lo,
                        hi,
                    );
                } else {
                    let mut m = (tag & 0x0F) as u32;
                    let base = c * 4;
                    while m != 0 {
                        let lane = m.trailing_zeros() as usize;
                        m &= m - 1;
                        // SAFETY: `base + lane < full <= len`, initialized by `deinterleave_edges_neon`.
                        let (a, b) = unsafe { (*y0_ptr.add(base + lane), *y1_ptr.add(base + lane)) };
                        push_or_coalesce_span(
                            &mut y_spans,
                            &mut span_len,
                            &mut has_cur,
                            &mut cur_s0,
                            &mut cur_s1,
                            a.min(b),
                            a.max(b),
                        );
                    }
                }
            }

            // SAFETY: `full <= len <= n_pad8 <= N` and all 4 SoA arrays have `N` slots.
            unsafe {
                finish_soa_tail(
                    edges,
                    full,
                    n_pad8,
                    x0_ptr,
                    y0_ptr,
                    x1_ptr,
                    y1_ptr,
                    &mut y_spans,
                    &mut span_len,
                    &mut has_cur,
                    &mut cur_s0,
                    &mut cur_s1,
                );
            }
            if has_cur {
                y_spans[span_len].write((cur_s0, cur_s1));
                span_len += 1;
            }

            // SAFETY: `y_spans[..span_len]` has been fully initialized above.
            let y_spans_init = unsafe {
                std::slice::from_raw_parts_mut(y_spans.as_mut_ptr().cast::<(f32, f32)>(), span_len)
            };
            widest_y_gap(y_spans_init, by0, by1)
        };

        if gy1 - gy0 <= 2.0 * pad + 2.0 {
            return None;
        }

        let y_mid = 0.5 * (gy0 + gy1);
        let mut hits = MaybeUninit::<[u16; C8]>::uninit();
        let hits_ptr = hits.as_mut_ptr().cast::<u16>();

        let (best_x, best_mid_x) = {
            // SAFETY: `y0_ptr` and `y1_ptr` are initialized for `n_pad8 = n_chunks8 * 8` elements,
            // `hits` has `C8 >= n_chunks8` slots.
            let hit_count = unsafe {
                scanline_crossings_neon(y0_ptr, y1_ptr, n_chunks8, y_mid, hits_ptr)
            };
            // SAFETY: `scanline_crossings_neon` wrote `hit_count` initialized `u16` entries.
            let hits_slice = unsafe { std::slice::from_raw_parts(hits_ptr, hit_count) };

            let mut xs_buf = MaybeUninit::<[f32; N]>::uninit();
            let xs_ptr = xs_buf.as_mut_ptr().cast::<f32>();
            // SAFETY: Every hit index is `< len` because padding lanes use `y0 = y1 = -INF`.
            let (x_len, sum_finite) = unsafe {
                collect_crossings_from_hits(
                    hits_slice, x0_ptr, y0_ptr, x1_ptr, y1_ptr, y_mid, xs_ptr,
                )
            };
            if x_len < 2 {
                return None;
            }
            // SAFETY: `collect_crossings_from_hits` initialized `xs_ptr[..x_len]`.
            let xs = unsafe { std::slice::from_raw_parts_mut(xs_ptr, x_len) };
            sort_xs_fast(xs, sum_finite);

            let mut best_x = (0.0f32, 0.0f32);
            let mut best_mid_x = f32::NAN;
            for pair in xs.windows(2) {
                let (xa, xb) = (pair[0], pair[1]);
                if xb - xa > best_x.1 - best_x.0 {
                    let mx = 0.5 * (xa + xb);
                    // SAFETY: All 4 SoA arrays are initialized for `n_chunks8 * 8` elements.
                    let inside = unsafe {
                        point_in_path_soa_neon(
                            x0_ptr, y0_ptr, x1_ptr, y1_ptr, n_chunks8, even_odd, mx, y_mid,
                        )
                    };
                    if inside {
                        best_x = (xa, xb);
                        best_mid_x = mx;
                    }
                }
            }
            (best_x, best_mid_x)
        };

        let rx0 = best_x.0 + pad;
        let ry0 = gy0 + pad;
        let rx1 = best_x.1 - pad;
        let ry1 = gy1 - pad;
        if rx1 <= rx0 + 1.0 || ry1 <= ry0 + 1.0 {
            return None;
        }

        let verify = [
            rx0 - VERIFY_MARGIN,
            ry0 - VERIFY_MARGIN,
            rx1 + VERIFY_MARGIN,
            ry1 + VERIFY_MARGIN,
        ];
        // SAFETY: All 4 SoA arrays are initialized for `n_chunks8 * 8` elements, and
        // `hits` has `C8 >= n_chunks8` slots.
        let aabb_hits = unsafe {
            aabb_filter_soa_neon(
                x0_ptr, y0_ptr, x1_ptr, y1_ptr, n_chunks8, verify, hits_ptr,
            )
        };
        if aabb_hits != 0 {
            // SAFETY: `aabb_filter_soa_neon` initialized `hits_ptr[..aabb_hits]`.
            let aabb_slice = unsafe { std::slice::from_raw_parts(hits_ptr, aabb_hits) };
            if verify_aabb_hits(aabb_slice, edges, verify) {
                return None;
            }
        }

        let cx = 0.5 * (rx0 + rx1);
        let cy = 0.5 * (ry0 + ry1);
        if cx.to_bits() != best_mid_x.to_bits() || cy.to_bits() != y_mid.to_bits() {
            // SAFETY: All 4 SoA arrays are initialized for `n_chunks8 * 8` elements.
            let inside = unsafe {
                point_in_path_soa_neon(
                    x0_ptr, y0_ptr, x1_ptr, y1_ptr, n_chunks8, even_odd, cx, cy,
                )
            };
            if !inside {
                return None;
            }
        }
        Some([rx0, ry0, rx1, ry1])
    }

    /// Full AArch64 NEON `path_inscribed_interior` dispatcher.
    pub(super) fn path_inscribed_interior_neon(
        bounds: [f32; 4],
        edges: &[[f32; 4]],
        even_odd: bool,
        pad: f32,
    ) -> Option<[f32; 4]> {
        let len = edges.len();
        if !(5..=MAX_EDGES).contains(&len) {
            return None;
        }
        let [bx0, by0, bx1, by1] = bounds;
        if bx1 - bx0 <= 2.0 * pad + 2.0 || by1 - by0 <= 2.0 * pad + 2.0 {
            return None;
        }
        if len <= SMALL_EDGES {
            path_inscribed_interior_neon_sized::<SMALL_EDGES, { SMALL_EDGES / 4 }, { SMALL_EDGES / 8 }>(
                bounds, edges, even_odd, pad,
            )
        } else {
            path_inscribed_interior_neon_sized::<MAX_EDGES, { MAX_EDGES / 4 }, { MAX_EDGES / 8 }>(
                bounds, edges, even_odd, pad,
            )
        }
    }
}

// ============================================================================
// x86-64 AVX2 (8-wide) + SSE2 (4-wide) Backend
// ============================================================================

#[cfg(target_arch = "x86_64")]
mod x86 {
    use std::arch::x86_64::*;
    use std::sync::atomic::{AtomicU8, Ordering};

    use super::*;

    #[cfg(not(target_feature = "avx2"))]
    static AVX2_CACHE: AtomicU8 = AtomicU8::new(0);

    #[cfg(not(target_feature = "avx2"))]
    #[cold]
    #[inline(never)]
    fn detect_avx2_slow() -> bool {
        let ok = std::arch::is_x86_feature_detected!("avx2");
        AVX2_CACHE.store(if ok { 2 } else { 1 }, Ordering::Relaxed);
        ok
    }

    #[inline(always)]
    pub(super) fn avx2_enabled() -> bool {
        #[cfg(target_feature = "avx2")]
        {
            true
        }
        #[cfg(not(target_feature = "avx2"))]
        {
            match AVX2_CACHE.load(Ordering::Relaxed) {
                2 => true,
                1 => false,
                _ => detect_avx2_slow(),
            }
        }
    }

    // ---- AVX2 8-wide SoA pipeline ----

    /// Horizontal min of 8 non-NaN lanes in `__m256`.
    ///
    /// # Safety
    /// Caller must ensure CPU supports AVX2.
    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn hmin_ps256(v: __m256) -> f32 {
        let hi = _mm256_extractf128_ps::<1>(v);
        let lo = _mm256_castps256_ps128(v);
        let m4 = _mm_min_ps(lo, hi);
        let shuf = _mm_movehl_ps(m4, m4);
        let m2 = _mm_min_ps(m4, shuf);
        let m1 = _mm_min_ss(m2, _mm_shuffle_ps::<0x55>(m2, m2));
        _mm_cvtss_f32(m1)
    }

    /// Horizontal max of 8 non-NaN lanes in `__m256`.
    ///
    /// # Safety
    /// Caller must ensure CPU supports AVX2.
    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn hmax_ps256(v: __m256) -> f32 {
        let hi = _mm256_extractf128_ps::<1>(v);
        let lo = _mm256_castps256_ps128(v);
        let m4 = _mm_max_ps(lo, hi);
        let shuf = _mm_movehl_ps(m4, m4);
        let m2 = _mm_max_ps(m4, shuf);
        let m1 = _mm_max_ss(m2, _mm_shuffle_ps::<0x55>(m2, m2));
        _mm_cvtss_f32(m1)
    }

    /// AVX2 8-wide `point_in_path` on aligned SoA arrays.
    ///
    /// # Safety
    /// - Caller must ensure CPU supports AVX2.
    /// - `x0_ptr, y0_ptr, x1_ptr, y1_ptr` must be 32-byte aligned and readable
    ///   for `n_chunks8 * 8` `f32` elements.
    #[target_feature(enable = "avx2")]
    #[allow(clippy::too_many_arguments)]
    unsafe fn point_in_path_soa_avx2(
        x0_ptr: *const f32,
        y0_ptr: *const f32,
        x1_ptr: *const f32,
        y1_ptr: *const f32,
        n_chunks8: usize,
        even_odd: bool,
        px: f32,
        py: f32,
    ) -> bool {
        let v_py = _mm256_set1_ps(py);
        let v_px = _mm256_set1_ps(px);
        let mut acc = _mm256_setzero_si256();

        for c in 0..n_chunks8 {
            let off = c * 8;
            // SAFETY: `off + 8 <= n_chunks8 * 8` and pointers are 32-byte aligned.
            let (vy0, vy1) = unsafe { (_mm256_load_ps(y0_ptr.add(off)), _mm256_load_ps(y1_ptr.add(off))) };
            let le0 = _mm256_cmp_ps::<_CMP_LE_OQ>(vy0, v_py);
            let le1 = _mm256_cmp_ps::<_CMP_LE_OQ>(vy1, v_py);
            let cross = _mm256_xor_ps(le0, le1);
            if _mm256_movemask_ps(cross) == 0 {
                continue;
            }
            // SAFETY: `off + 8 <= n_chunks8 * 8` and pointers are 32-byte aligned.
            let (vx0, vx1) = unsafe { (_mm256_load_ps(x0_ptr.add(off)), _mm256_load_ps(x1_ptr.add(off))) };
            let lhs = _mm256_mul_ps(_mm256_sub_ps(v_py, vy0), _mm256_sub_ps(vx1, vx0));
            let rhs = _mm256_mul_ps(_mm256_sub_ps(v_px, vx0), _mm256_sub_ps(vy1, vy0));
            let up = _mm256_cmp_ps::<_CMP_GT_OQ>(vy1, vy0);
            let gt = _mm256_cmp_ps::<_CMP_GT_OQ>(lhs, rhs);
            let lt = _mm256_cmp_ps::<_CMP_LT_OQ>(lhs, rhs);
            let hit_up = _mm256_castps_si256(_mm256_and_ps(cross, _mm256_and_ps(up, gt)));
            let hit_dn = _mm256_castps_si256(_mm256_and_ps(cross, _mm256_andnot_ps(up, lt)));
            acc = _mm256_sub_epi32(acc, hit_up);
            acc = _mm256_add_epi32(acc, hit_dn);
        }

        let hi = _mm256_extracti128_si256::<1>(acc);
        let lo = _mm256_castsi256_si128(acc);
        let s4 = _mm_add_epi32(lo, hi);
        let s2 = _mm_add_epi32(s4, _mm_shuffle_epi32::<0xEE>(s4));
        let s1 = _mm_add_epi32(s2, _mm_shuffle_epi32::<0x55>(s2));
        let winding = _mm_cvtsi128_si32(s1);
        if even_odd {
            (winding & 1) != 0
        } else {
            winding != 0
        }
    }

    /// Size-specialized x86-64 AVX2 8-wide pipeline.
    ///
    /// # Safety
    /// Caller must ensure CPU supports AVX2 and `5 <= edges.len() <= N`.
    #[target_feature(enable = "avx2")]
    #[inline(never)]
    unsafe fn path_inscribed_interior_avx2_sized<const N: usize, const C8: usize>(
        bounds: [f32; 4],
        edges: &[[f32; 4]],
        even_odd: bool,
        pad: f32,
    ) -> Option<[f32; 4]> {
        let len = edges.len();
        let [_bx0, by0, _bx1, by1] = bounds;
        let n_chunks8_full = len / 8;
        let full = n_chunks8_full * 8;
        let n_pad8 = (len + 7) & !7;
        let n_chunks8 = n_pad8 / 8;

        let mut soa = MaybeUninit::<EdgeSoa<N>>::uninit();
        let base_ptr = soa.as_mut_ptr();
        // SAFETY: `base_ptr` is valid and 32-byte aligned; `addr_of_mut!` projects
        // field pointers without dereferencing uninitialized data.
        let (x0_ptr, y0_ptr, x1_ptr, y1_ptr) = unsafe {
            (
                addr_of_mut!((*base_ptr).x0).cast::<f32>(),
                addr_of_mut!((*base_ptr).y0).cast::<f32>(),
                addr_of_mut!((*base_ptr).x1).cast::<f32>(),
                addr_of_mut!((*base_ptr).y1).cast::<f32>(),
            )
        };

        let (gy0, gy1) = {
            let mut y_spans = [MaybeUninit::<(f32, f32)>::uninit(); N];
            let mut span_len = 0usize;
            let mut has_cur = false;
            let mut cur_s0 = 0.0f32;
            let mut cur_s1 = 0.0f32;

            let v_eps = _mm256_set1_ps(NON_VERT_EPS);
            let v_abs_mask = _mm256_castsi256_ps(_mm256_set1_epi32(0x7FFF_FFFF));
            let shift_idx = _mm256_setr_epi32(1, 2, 3, 4, 5, 6, 7, 0);

            let src_ptr = edges.as_ptr().cast::<f32>();
            for c in 0..n_chunks8_full {
                let off = c * 8;
                let s = off * 4;
                // SAFETY: `off + 8 <= len`, so `s + 32 <= len * 4`.
                let (a0, a1, a2, a3) = unsafe {
                    let e0 = _mm_loadu_ps(src_ptr.add(s));
                    let e1 = _mm_loadu_ps(src_ptr.add(s + 4));
                    let e2 = _mm_loadu_ps(src_ptr.add(s + 8));
                    let e3 = _mm_loadu_ps(src_ptr.add(s + 12));
                    let e4 = _mm_loadu_ps(src_ptr.add(s + 16));
                    let e5 = _mm_loadu_ps(src_ptr.add(s + 20));
                    let e6 = _mm_loadu_ps(src_ptr.add(s + 24));
                    let e7 = _mm_loadu_ps(src_ptr.add(s + 28));
                    (
                        _mm256_insertf128_ps::<1>(_mm256_castps128_ps256(e0), e4),
                        _mm256_insertf128_ps::<1>(_mm256_castps128_ps256(e1), e5),
                        _mm256_insertf128_ps::<1>(_mm256_castps128_ps256(e2), e6),
                        _mm256_insertf128_ps::<1>(_mm256_castps128_ps256(e3), e7),
                    )
                };
                let t0 = _mm256_unpacklo_ps(a0, a1);
                let t1 = _mm256_unpackhi_ps(a0, a1);
                let t2 = _mm256_unpacklo_ps(a2, a3);
                let t3 = _mm256_unpackhi_ps(a2, a3);
                let vx0 = _mm256_shuffle_ps::<0x44>(t0, t2);
                let vy0 = _mm256_shuffle_ps::<0xEE>(t0, t2);
                let vx1 = _mm256_shuffle_ps::<0x44>(t1, t3);
                let vy1 = _mm256_shuffle_ps::<0xEE>(t1, t3);

                // SAFETY: `off + 8 <= n_pad8 <= N` and pointers are 32-byte aligned.
                unsafe {
                    _mm256_store_ps(x0_ptr.add(off), vx0);
                    _mm256_store_ps(y0_ptr.add(off), vy0);
                    _mm256_store_ps(x1_ptr.add(off), vx1);
                    _mm256_store_ps(y1_ptr.add(off), vy1);
                }

                let abs_dx = _mm256_and_ps(_mm256_sub_ps(vx1, vx0), v_abs_mask);
                let nv_mask = _mm256_movemask_ps(_mm256_cmp_ps::<_CMP_GT_OQ>(abs_dx, v_eps)) as u32;
                if nv_mask == 0xFF {
                    let y0_next = _mm256_permutevar8x32_ps(vy0, shift_idx);
                    let conn = _mm256_movemask_ps(_mm256_cmp_ps::<_CMP_EQ_OQ>(vy1, y0_next)) as u32;
                    let ord = _mm256_movemask_ps(_mm256_cmp_ps::<_CMP_ORD_Q>(vy0, vy1)) as u32;
                    if (conn & 0x7F) == 0x7F && ord == 0xFF {
                        // SAFETY: We are inside an `#[target_feature(enable = "avx2")]` function.
                        let (lo, hi) = unsafe {
                            (
                                hmin_ps256(_mm256_min_ps(vy0, vy1)),
                                hmax_ps256(_mm256_max_ps(vy0, vy1)),
                            )
                        };
                        push_or_coalesce_span(
                            &mut y_spans,
                            &mut span_len,
                            &mut has_cur,
                            &mut cur_s0,
                            &mut cur_s1,
                            lo,
                            hi,
                        );
                        continue;
                    }
                }
                let mut m = nv_mask;
                while m != 0 {
                    let lane = m.trailing_zeros() as usize;
                    m &= m - 1;
                    // SAFETY: `off + lane < full <= len`, stored above.
                    let (a, b) = unsafe { (*y0_ptr.add(off + lane), *y1_ptr.add(off + lane)) };
                    push_or_coalesce_span(
                        &mut y_spans,
                        &mut span_len,
                        &mut has_cur,
                        &mut cur_s0,
                        &mut cur_s1,
                        a.min(b),
                        a.max(b),
                    );
                }
            }

            // SAFETY: `full <= len <= n_pad8 <= N`.
            unsafe {
                finish_soa_tail(
                    edges,
                    full,
                    n_pad8,
                    x0_ptr,
                    y0_ptr,
                    x1_ptr,
                    y1_ptr,
                    &mut y_spans,
                    &mut span_len,
                    &mut has_cur,
                    &mut cur_s0,
                    &mut cur_s1,
                );
            }
            if has_cur {
                y_spans[span_len].write((cur_s0, cur_s1));
                span_len += 1;
            }

            // SAFETY: `y_spans[..span_len]` has been fully initialized above.
            let y_spans_init = unsafe {
                std::slice::from_raw_parts_mut(y_spans.as_mut_ptr().cast::<(f32, f32)>(), span_len)
            };
            widest_y_gap(y_spans_init, by0, by1)
        };

        if gy1 - gy0 <= 2.0 * pad + 2.0 {
            return None;
        }

        let y_mid = 0.5 * (gy0 + gy1);
        let mut hits = MaybeUninit::<[u16; C8]>::uninit();
        let hits_ptr = hits.as_mut_ptr().cast::<u16>();

        let (best_x, best_mid_x) = {
            let v_ymid = _mm256_set1_ps(y_mid);
            let mut hit_count = 0usize;
            for c in 0..n_chunks8 {
                let off = c * 8;
                // SAFETY: `off + 8 <= n_pad8` and pointers are 32-byte aligned.
                let (vy0, vy1) =
                    unsafe { (_mm256_load_ps(y0_ptr.add(off)), _mm256_load_ps(y1_ptr.add(off))) };
                let le0 = _mm256_cmp_ps::<_CMP_LE_OQ>(vy0, v_ymid);
                let le1 = _mm256_cmp_ps::<_CMP_LE_OQ>(vy1, v_ymid);
                let mask = _mm256_movemask_ps(_mm256_xor_ps(le0, le1)) as u32;
                if mask != 0 {
                    // SAFETY: `hit_count < n_chunks8 <= C8`.
                    unsafe {
                        *hits_ptr.add(hit_count) = ((off as u16) << 8) | (mask as u16);
                    }
                    hit_count += 1;
                }
            }

            // SAFETY: `hits_ptr[..hit_count]` was initialized in the loop above.
            let hits_slice = unsafe { std::slice::from_raw_parts(hits_ptr, hit_count) };
            let mut xs_buf = MaybeUninit::<[f32; N]>::uninit();
            let xs_ptr = xs_buf.as_mut_ptr().cast::<f32>();
            // SAFETY: Every hit index is `< len` because padding lanes use `y0 = y1 = -INF`.
            let (x_len, sum_finite) = unsafe {
                collect_crossings_from_hits(
                    hits_slice, x0_ptr, y0_ptr, x1_ptr, y1_ptr, y_mid, xs_ptr,
                )
            };
            if x_len < 2 {
                return None;
            }
            // SAFETY: `collect_crossings_from_hits` initialized `xs_ptr[..x_len]`.
            let xs = unsafe { std::slice::from_raw_parts_mut(xs_ptr, x_len) };
            sort_xs_fast(xs, sum_finite);

            let mut best_x = (0.0f32, 0.0f32);
            let mut best_mid_x = f32::NAN;
            for pair in xs.windows(2) {
                let (xa, xb) = (pair[0], pair[1]);
                if xb - xa > best_x.1 - best_x.0 {
                    let mx = 0.5 * (xa + xb);
                    // SAFETY: AVX2 is active and all 4 SoA arrays are initialized for `n_pad8`.
                    let inside = unsafe {
                        point_in_path_soa_avx2(
                            x0_ptr, y0_ptr, x1_ptr, y1_ptr, n_chunks8, even_odd, mx, y_mid,
                        )
                    };
                    if inside {
                        best_x = (xa, xb);
                        best_mid_x = mx;
                    }
                }
            }
            (best_x, best_mid_x)
        };

        let rx0 = best_x.0 + pad;
        let ry0 = gy0 + pad;
        let rx1 = best_x.1 - pad;
        let ry1 = gy1 - pad;
        if rx1 <= rx0 + 1.0 || ry1 <= ry0 + 1.0 {
            return None;
        }

        let verify = [
            rx0 - VERIFY_MARGIN,
            ry0 - VERIFY_MARGIN,
            rx1 + VERIFY_MARGIN,
            ry1 + VERIFY_MARGIN,
        ];
        let v_vx0 = _mm256_set1_ps(verify[0]);
        let v_vy0 = _mm256_set1_ps(verify[1]);
        let v_vx1 = _mm256_set1_ps(verify[2]);
        let v_vy1 = _mm256_set1_ps(verify[3]);
        let mut aabb_hits = 0usize;
        for c in 0..n_chunks8 {
            let off = c * 8;
            // SAFETY: `off + 8 <= n_pad8` and pointers are 32-byte aligned.
            let (vy0, vy1) = unsafe { (_mm256_load_ps(y0_ptr.add(off)), _mm256_load_ps(y1_ptr.add(off))) };
            let ymin = _mm256_min_ps(vy0, vy1);
            let ymax = _mm256_max_ps(vy0, vy1);
            let y_rej = _mm256_or_ps(
                _mm256_cmp_ps::<_CMP_LT_OQ>(ymax, v_vy0),
                _mm256_cmp_ps::<_CMP_GT_OQ>(ymin, v_vy1),
            );
            let y_rej_mask = _mm256_movemask_ps(y_rej) as u32;
            if y_rej_mask == 0xFF {
                continue;
            }
            // SAFETY: `off + 8 <= n_pad8` and pointers are 32-byte aligned.
            let (vx0, vx1) = unsafe { (_mm256_load_ps(x0_ptr.add(off)), _mm256_load_ps(x1_ptr.add(off))) };
            let xmin = _mm256_min_ps(vx0, vx1);
            let xmax = _mm256_max_ps(vx0, vx1);
            let x_rej = _mm256_or_ps(
                _mm256_cmp_ps::<_CMP_LT_OQ>(xmax, v_vx0),
                _mm256_cmp_ps::<_CMP_GT_OQ>(xmin, v_vx1),
            );
            let rej_mask = y_rej_mask | (_mm256_movemask_ps(x_rej) as u32);
            let surv_mask = (!rej_mask) & 0xFF;
            if surv_mask != 0 {
                // SAFETY: `aabb_hits < n_chunks8 <= C8`.
                unsafe {
                    *hits_ptr.add(aabb_hits) = ((off as u16) << 8) | (surv_mask as u16);
                }
                aabb_hits += 1;
            }
        }
        if aabb_hits != 0 {
            // SAFETY: `hits_ptr[..aabb_hits]` was initialized above.
            let aabb_slice = unsafe { std::slice::from_raw_parts(hits_ptr, aabb_hits) };
            if verify_aabb_hits(aabb_slice, edges, verify) {
                return None;
            }
        }

        let cx = 0.5 * (rx0 + rx1);
        let cy = 0.5 * (ry0 + ry1);
        if cx.to_bits() != best_mid_x.to_bits() || cy.to_bits() != y_mid.to_bits() {
            // SAFETY: AVX2 is active and all 4 SoA arrays are initialized for `n_pad8`.
            let inside = unsafe {
                point_in_path_soa_avx2(
                    x0_ptr, y0_ptr, x1_ptr, y1_ptr, n_chunks8, even_odd, cx, cy,
                )
            };
            if !inside {
                return None;
            }
        }
        Some([rx0, ry0, rx1, ry1])
    }

    /// Full x86-64 AVX2 8-wide dispatcher.
    ///
    /// # Safety
    /// Caller must ensure CPU supports AVX2.
    #[inline(always)]
    pub(super) unsafe fn path_inscribed_interior_avx2(
        bounds: [f32; 4],
        edges: &[[f32; 4]],
        even_odd: bool,
        pad: f32,
    ) -> Option<[f32; 4]> {
        let len = edges.len();
        if !(5..=MAX_EDGES).contains(&len) {
            return None;
        }
        let [bx0, by0, bx1, by1] = bounds;
        if bx1 - bx0 <= 2.0 * pad + 2.0 || by1 - by0 <= 2.0 * pad + 2.0 {
            return None;
        }
        if len <= SMALL_EDGES {
            // SAFETY: Caller guarantees AVX2 support and `5 <= len <= SMALL_EDGES`.
            unsafe {
                path_inscribed_interior_avx2_sized::<SMALL_EDGES, { SMALL_EDGES / 8 }>(
                    bounds, edges, even_odd, pad,
                )
            }
        } else {
            // SAFETY: Caller guarantees AVX2 support and `len <= MAX_EDGES`.
            unsafe {
                path_inscribed_interior_avx2_sized::<MAX_EDGES, { MAX_EDGES / 8 }>(
                    bounds, edges, even_odd, pad,
                )
            }
        }
    }

    // ---- SSE2 4-wide SoA baseline ----

    /// Horizontal min of 4 non-NaN lanes in `__m128`.
    #[inline(always)]
    fn hmin_ps128(v: __m128) -> f32 {
        // SAFETY: SSE2 is baseline on x86-64.
        unsafe {
            let shuf = _mm_movehl_ps(v, v);
            let m2 = _mm_min_ps(v, shuf);
            let m1 = _mm_min_ss(m2, _mm_shuffle_ps::<0x55>(m2, m2));
            _mm_cvtss_f32(m1)
        }
    }

    /// Horizontal max of 4 non-NaN lanes in `__m128`.
    #[inline(always)]
    fn hmax_ps128(v: __m128) -> f32 {
        // SAFETY: SSE2 is baseline on x86-64.
        unsafe {
            let shuf = _mm_movehl_ps(v, v);
            let m2 = _mm_max_ps(v, shuf);
            let m1 = _mm_max_ss(m2, _mm_shuffle_ps::<0x55>(m2, m2));
            _mm_cvtss_f32(m1)
        }
    }

    /// SSE2 4-wide `point_in_path` on aligned SoA arrays.
    ///
    /// # Safety
    /// `x0_ptr, y0_ptr, x1_ptr, y1_ptr` must be 16-byte aligned and readable
    /// for `n_chunks4 * 4` `f32` elements.
    #[allow(clippy::too_many_arguments)]
    unsafe fn point_in_path_soa_sse2(
        x0_ptr: *const f32,
        y0_ptr: *const f32,
        x1_ptr: *const f32,
        y1_ptr: *const f32,
        n_chunks4: usize,
        even_odd: bool,
        px: f32,
        py: f32,
    ) -> bool {
        // SAFETY: SSE2 is baseline on x86-64; caller guarantees SoA bounds and alignment.
        unsafe {
            let v_py = _mm_set1_ps(py);
            let v_px = _mm_set1_ps(px);
            let mut acc = _mm_setzero_si128();

            for c in 0..n_chunks4 {
                let off = c * 4;
                let vy0 = _mm_load_ps(y0_ptr.add(off));
                let vy1 = _mm_load_ps(y1_ptr.add(off));
                let le0 = _mm_cmple_ps(vy0, v_py);
                let le1 = _mm_cmple_ps(vy1, v_py);
                let cross = _mm_xor_ps(le0, le1);
                if _mm_movemask_ps(cross) == 0 {
                    continue;
                }
                let vx0 = _mm_load_ps(x0_ptr.add(off));
                let vx1 = _mm_load_ps(x1_ptr.add(off));
                let lhs = _mm_mul_ps(_mm_sub_ps(v_py, vy0), _mm_sub_ps(vx1, vx0));
                let rhs = _mm_mul_ps(_mm_sub_ps(v_px, vx0), _mm_sub_ps(vy1, vy0));
                let up = _mm_cmpgt_ps(vy1, vy0);
                let gt = _mm_cmpgt_ps(lhs, rhs);
                let lt = _mm_cmplt_ps(lhs, rhs);
                let hit_up = _mm_castps_si128(_mm_and_ps(cross, _mm_and_ps(up, gt)));
                let hit_dn = _mm_castps_si128(_mm_and_ps(cross, _mm_andnot_ps(up, lt)));
                acc = _mm_sub_epi32(acc, hit_up);
                acc = _mm_add_epi32(acc, hit_dn);
            }

            let s2 = _mm_add_epi32(acc, _mm_shuffle_epi32::<0xEE>(acc));
            let s1 = _mm_add_epi32(s2, _mm_shuffle_epi32::<0x55>(s2));
            let winding = _mm_cvtsi128_si32(s1);
            if even_odd {
                (winding & 1) != 0
            } else {
                winding != 0
            }
        }
    }

    /// Size-specialized x86-64 SSE2 4-wide pipeline.
    #[inline(never)]
    fn path_inscribed_interior_sse2_sized<const N: usize, const C4: usize>(
        bounds: [f32; 4],
        edges: &[[f32; 4]],
        even_odd: bool,
        pad: f32,
    ) -> Option<[f32; 4]> {
        let len = edges.len();
        let [_bx0, by0, _bx1, by1] = bounds;
        let n_chunks4_full = len / 4;
        let full = n_chunks4_full * 4;
        let n_pad8 = (len + 7) & !7;
        let n_chunks4 = n_pad8 / 4;

        let mut soa = MaybeUninit::<EdgeSoa<N>>::uninit();
        let base_ptr = soa.as_mut_ptr();
        // SAFETY: `base_ptr` is valid and 32-byte aligned; `addr_of_mut!` projects
        // field pointers without dereferencing uninitialized data.
        let (x0_ptr, y0_ptr, x1_ptr, y1_ptr) = unsafe {
            (
                addr_of_mut!((*base_ptr).x0).cast::<f32>(),
                addr_of_mut!((*base_ptr).y0).cast::<f32>(),
                addr_of_mut!((*base_ptr).x1).cast::<f32>(),
                addr_of_mut!((*base_ptr).y1).cast::<f32>(),
            )
        };

        let (gy0, gy1) = {
            let mut y_spans = [MaybeUninit::<(f32, f32)>::uninit(); N];
            let mut span_len = 0usize;
            let mut has_cur = false;
            let mut cur_s0 = 0.0f32;
            let mut cur_s1 = 0.0f32;

            // SAFETY: SSE2 is baseline on x86-64; all pointer accesses stay within
            // `edges` (`full <= len`) and `EdgeSoa` (`n_pad8 <= N`).
            unsafe {
                let v_eps = _mm_set1_ps(NON_VERT_EPS);
                let v_abs_mask = _mm_castsi128_ps(_mm_set1_epi32(0x7FFF_FFFF));
                let src_ptr = edges.as_ptr().cast::<f32>();

                for c in 0..n_chunks4_full {
                    let off = c * 4;
                    let s = off * 4;
                    let e0 = _mm_loadu_ps(src_ptr.add(s));
                    let e1 = _mm_loadu_ps(src_ptr.add(s + 4));
                    let e2 = _mm_loadu_ps(src_ptr.add(s + 8));
                    let e3 = _mm_loadu_ps(src_ptr.add(s + 12));

                    let t0 = _mm_unpacklo_ps(e0, e1);
                    let t1 = _mm_unpackhi_ps(e0, e1);
                    let t2 = _mm_unpacklo_ps(e2, e3);
                    let t3 = _mm_unpackhi_ps(e2, e3);
                    let vx0 = _mm_movelh_ps(t0, t2);
                    let vy0 = _mm_movehl_ps(t2, t0);
                    let vx1 = _mm_movelh_ps(t1, t3);
                    let vy1 = _mm_movehl_ps(t3, t1);

                    _mm_store_ps(x0_ptr.add(off), vx0);
                    _mm_store_ps(y0_ptr.add(off), vy0);
                    _mm_store_ps(x1_ptr.add(off), vx1);
                    _mm_store_ps(y1_ptr.add(off), vy1);

                    let abs_dx = _mm_and_ps(_mm_sub_ps(vx1, vx0), v_abs_mask);
                    let nv_mask = _mm_movemask_ps(_mm_cmpgt_ps(abs_dx, v_eps)) as u32;
                    if nv_mask == 0x0F {
                        let y0_next = _mm_shuffle_ps::<0x39>(vy0, vy0);
                        let conn = _mm_movemask_ps(_mm_cmpeq_ps(vy1, y0_next)) as u32;
                        let ord = _mm_movemask_ps(_mm_cmpord_ps(vy0, vy1)) as u32;
                        if (conn & 0x07) == 0x07 && ord == 0x0F {
                            let lo = hmin_ps128(_mm_min_ps(vy0, vy1));
                            let hi = hmax_ps128(_mm_max_ps(vy0, vy1));
                            push_or_coalesce_span(
                                &mut y_spans,
                                &mut span_len,
                                &mut has_cur,
                                &mut cur_s0,
                                &mut cur_s1,
                                lo,
                                hi,
                            );
                            continue;
                        }
                    }
                    let mut m = nv_mask;
                    while m != 0 {
                        let lane = m.trailing_zeros() as usize;
                        m &= m - 1;
                        let a = *y0_ptr.add(off + lane);
                        let b = *y1_ptr.add(off + lane);
                        push_or_coalesce_span(
                            &mut y_spans,
                            &mut span_len,
                            &mut has_cur,
                            &mut cur_s0,
                            &mut cur_s1,
                            a.min(b),
                            a.max(b),
                        );
                    }
                }

                finish_soa_tail(
                    edges,
                    full,
                    n_pad8,
                    x0_ptr,
                    y0_ptr,
                    x1_ptr,
                    y1_ptr,
                    &mut y_spans,
                    &mut span_len,
                    &mut has_cur,
                    &mut cur_s0,
                    &mut cur_s1,
                );
            }
            if has_cur {
                y_spans[span_len].write((cur_s0, cur_s1));
                span_len += 1;
            }

            // SAFETY: `y_spans[..span_len]` has been fully initialized above.
            let y_spans_init = unsafe {
                std::slice::from_raw_parts_mut(y_spans.as_mut_ptr().cast::<(f32, f32)>(), span_len)
            };
            widest_y_gap(y_spans_init, by0, by1)
        };

        if gy1 - gy0 <= 2.0 * pad + 2.0 {
            return None;
        }

        let y_mid = 0.5 * (gy0 + gy1);
        let mut hits = MaybeUninit::<[u16; C4]>::uninit();
        let hits_ptr = hits.as_mut_ptr().cast::<u16>();

        let (best_x, best_mid_x) = {
            let mut hit_count = 0usize;
            // SAFETY: SSE2 is baseline on x86-64; `y0_ptr, y1_ptr` are 32-byte aligned and
            // initialized for `n_chunks4 * 4` elements.
            unsafe {
                let v_ymid = _mm_set1_ps(y_mid);
                for c in 0..n_chunks4 {
                    let off = c * 4;
                    let vy0 = _mm_load_ps(y0_ptr.add(off));
                    let vy1 = _mm_load_ps(y1_ptr.add(off));
                    let le0 = _mm_cmple_ps(vy0, v_ymid);
                    let le1 = _mm_cmple_ps(vy1, v_ymid);
                    let mask = _mm_movemask_ps(_mm_xor_ps(le0, le1)) as u32;
                    if mask != 0 {
                        *hits_ptr.add(hit_count) = ((off as u16) << 8) | (mask as u16);
                        hit_count += 1;
                    }
                }
            }

            // SAFETY: `hits_ptr[..hit_count]` was initialized above.
            let hits_slice = unsafe { std::slice::from_raw_parts(hits_ptr, hit_count) };
            let mut xs_buf = MaybeUninit::<[f32; N]>::uninit();
            let xs_ptr = xs_buf.as_mut_ptr().cast::<f32>();
            // SAFETY: Every hit index is `< len` because padding lanes use `y0 = y1 = -INF`.
            let (x_len, sum_finite) = unsafe {
                collect_crossings_from_hits(
                    hits_slice, x0_ptr, y0_ptr, x1_ptr, y1_ptr, y_mid, xs_ptr,
                )
            };
            if x_len < 2 {
                return None;
            }
            // SAFETY: `collect_crossings_from_hits` initialized `xs_ptr[..x_len]`.
            let xs = unsafe { std::slice::from_raw_parts_mut(xs_ptr, x_len) };
            sort_xs_fast(xs, sum_finite);

            let mut best_x = (0.0f32, 0.0f32);
            let mut best_mid_x = f32::NAN;
            for pair in xs.windows(2) {
                let (xa, xb) = (pair[0], pair[1]);
                if xb - xa > best_x.1 - best_x.0 {
                    let mx = 0.5 * (xa + xb);
                    // SAFETY: All 4 SoA arrays are aligned and initialized for `n_chunks4 * 4`.
                    let inside = unsafe {
                        point_in_path_soa_sse2(
                            x0_ptr, y0_ptr, x1_ptr, y1_ptr, n_chunks4, even_odd, mx, y_mid,
                        )
                    };
                    if inside {
                        best_x = (xa, xb);
                        best_mid_x = mx;
                    }
                }
            }
            (best_x, best_mid_x)
        };

        let rx0 = best_x.0 + pad;
        let ry0 = gy0 + pad;
        let rx1 = best_x.1 - pad;
        let ry1 = gy1 - pad;
        if rx1 <= rx0 + 1.0 || ry1 <= ry0 + 1.0 {
            return None;
        }

        let verify = [
            rx0 - VERIFY_MARGIN,
            ry0 - VERIFY_MARGIN,
            rx1 + VERIFY_MARGIN,
            ry1 + VERIFY_MARGIN,
        ];
        let mut aabb_hits = 0usize;
        // SAFETY: SSE2 is baseline on x86-64; all 4 SoA arrays are aligned and
        // initialized for `n_chunks4 * 4` elements.
        unsafe {
            let v_vx0 = _mm_set1_ps(verify[0]);
            let v_vy0 = _mm_set1_ps(verify[1]);
            let v_vx1 = _mm_set1_ps(verify[2]);
            let v_vy1 = _mm_set1_ps(verify[3]);
            for c in 0..n_chunks4 {
                let off = c * 4;
                let vy0 = _mm_load_ps(y0_ptr.add(off));
                let vy1 = _mm_load_ps(y1_ptr.add(off));
                let ymin = _mm_min_ps(vy0, vy1);
                let ymax = _mm_max_ps(vy0, vy1);
                let y_rej = _mm_or_ps(_mm_cmplt_ps(ymax, v_vy0), _mm_cmpgt_ps(ymin, v_vy1));
                let y_rej_mask = _mm_movemask_ps(y_rej) as u32;
                if y_rej_mask == 0x0F {
                    continue;
                }
                let vx0 = _mm_load_ps(x0_ptr.add(off));
                let vx1 = _mm_load_ps(x1_ptr.add(off));
                let xmin = _mm_min_ps(vx0, vx1);
                let xmax = _mm_max_ps(vx0, vx1);
                let x_rej = _mm_or_ps(_mm_cmplt_ps(xmax, v_vx0), _mm_cmpgt_ps(xmin, v_vx1));
                let rej_mask = y_rej_mask | (_mm_movemask_ps(x_rej) as u32);
                let surv_mask = (!rej_mask) & 0x0F;
                if surv_mask != 0 {
                    *hits_ptr.add(aabb_hits) = ((off as u16) << 8) | (surv_mask as u16);
                    aabb_hits += 1;
                }
            }
        }
        if aabb_hits != 0 {
            // SAFETY: `hits_ptr[..aabb_hits]` was initialized above.
            let aabb_slice = unsafe { std::slice::from_raw_parts(hits_ptr, aabb_hits) };
            if verify_aabb_hits(aabb_slice, edges, verify) {
                return None;
            }
        }

        let cx = 0.5 * (rx0 + rx1);
        let cy = 0.5 * (ry0 + ry1);
        if cx.to_bits() != best_mid_x.to_bits() || cy.to_bits() != y_mid.to_bits() {
            // SAFETY: All 4 SoA arrays are aligned and initialized for `n_chunks4 * 4`.
            let inside = unsafe {
                point_in_path_soa_sse2(
                    x0_ptr, y0_ptr, x1_ptr, y1_ptr, n_chunks4, even_odd, cx, cy,
                )
            };
            if !inside {
                return None;
            }
        }
        Some([rx0, ry0, rx1, ry1])
    }

    /// Full x86-64 SSE2 4-wide dispatcher.
    pub(super) fn path_inscribed_interior_sse2(
        bounds: [f32; 4],
        edges: &[[f32; 4]],
        even_odd: bool,
        pad: f32,
    ) -> Option<[f32; 4]> {
        let len = edges.len();
        if !(5..=MAX_EDGES).contains(&len) {
            return None;
        }
        let [bx0, by0, bx1, by1] = bounds;
        if bx1 - bx0 <= 2.0 * pad + 2.0 || by1 - by0 <= 2.0 * pad + 2.0 {
            return None;
        }
        if len <= SMALL_EDGES {
            path_inscribed_interior_sse2_sized::<SMALL_EDGES, { SMALL_EDGES / 4 }>(
                bounds, edges, even_odd, pad,
            )
        } else {
            path_inscribed_interior_sse2_sized::<MAX_EDGES, { MAX_EDGES / 4 }>(
                bounds, edges, even_odd, pad,
            )
        }
    }
}

/// Returns the active SIMD backend name for diagnostics and benchmarks.
pub fn simd_backend_name() -> &'static str {
    #[cfg(target_arch = "aarch64")]
    {
        "aarch64-neon-ld4"
    }
    #[cfg(target_arch = "x86_64")]
    {
        if x86::avx2_enabled() {
            "x86_64-avx2"
        } else {
            "x86_64-sse2"
        }
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        "scalar"
    }
}

/// Computes a provably sound axis-aligned rectangle strictly inside a polygon
/// (`edges`) with at least `pad` clearance from every polygon edge, using
/// architecture-specific SIMD kernels (AArch64 NEON `ld4` inline `asm!`,
/// x86-64 AVX2/SSE2) and branchless small-N scanline sorting networks.
pub fn path_inscribed_interior(
    bounds: [f32; 4],
    edges: &[[f32; 4]],
    even_odd: bool,
    pad: f32,
) -> Option<[f32; 4]> {
    #[cfg(target_arch = "aarch64")]
    {
        neon::path_inscribed_interior_neon(bounds, edges, even_odd, pad)
    }
    #[cfg(target_arch = "x86_64")]
    {
        if x86::avx2_enabled() {
            // SAFETY: `avx2_enabled()` verified AVX2 support on this CPU.
            unsafe { x86::path_inscribed_interior_avx2(bounds, edges, even_odd, pad) }
        } else {
            x86::path_inscribed_interior_sse2(bounds, edges, even_odd, pad)
        }
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        path_inscribed_interior_scalar(bounds, edges, even_odd, pad)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

        fn next_f32(&mut self) -> f32 {
            ((self.next_u64() >> 40) as f32) / ((1u32 << 24) as f32)
        }

        fn range(&mut self, lo: f32, hi: f32) -> f32 {
            lo + (hi - lo) * self.next_f32()
        }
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
        let r = r.min(0.45 * (x1 - x0)).min(0.45 * (y1 - y0));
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

    fn make_squircle(cx: f32, cy: f32, rx: f32, ry: f32, power: f32, n: usize) -> Vec<[f32; 4]> {
        let mut pts = Vec::with_capacity(n);
        let exp = 2.0 / power;
        for i in 0..n {
            let a = (i as f32 / n as f32) * std::f32::consts::TAU;
            let (s, c) = a.sin_cos();
            let x = cx + rx * c.signum() * c.abs().powf(exp);
            let y = cy + ry * s.signum() * s.abs().powf(exp);
            pts.push((x, y));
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
        steps_per_wave: usize,
    ) -> Vec<[f32; 4]> {
        let mut pts = Vec::with_capacity(steps_per_wave * 2 + 2);
        for i in 0..=steps_per_wave {
            let t = i as f32 / steps_per_wave as f32;
            let x = x0 + (x1 - x0) * t;
            let y = y0 + amp * (t * waves * std::f32::consts::TAU).sin();
            pts.push((x, y));
        }
        for i in (0..=steps_per_wave).rev() {
            let t = i as f32 / steps_per_wave as f32;
            let x = x0 + (x1 - x0) * t;
            let y = y1 + amp * (t * waves * std::f32::consts::TAU + 0.7).cos();
            pts.push((x, y));
        }
        edges_from_points(&pts)
    }

    fn assert_sound_and_matches(
        label: &str,
        bounds: [f32; 4],
        edges: &[[f32; 4]],
        even_odd: bool,
        pad: f32,
    ) {
        let expected = path_inscribed_interior_scalar(bounds, edges, even_odd, pad);
        let actual = path_inscribed_interior(bounds, edges, even_odd, pad);
        assert_eq!(
            actual.map(|r| r.map(f32::to_bits)),
            expected.map(|r| r.map(f32::to_bits)),
            "{label}: SIMD mismatch vs scalar (actual={actual:?}, expected={expected:?})"
        );
        #[cfg(target_arch = "x86_64")]
        {
            let sse = x86::path_inscribed_interior_sse2(bounds, edges, even_odd, pad);
            assert_eq!(
                sse.map(|r| r.map(f32::to_bits)),
                expected.map(|r| r.map(f32::to_bits)),
                "{label}: SSE2 mismatch vs scalar (sse={sse:?}, expected={expected:?})"
            );
        }
        if let Some([rx0, ry0, rx1, ry1]) = actual {
            assert!(rx0 < rx1 && ry0 < ry1, "{label}: degenerate rect {actual:?}");
            let verify = [
                rx0 - VERIFY_MARGIN,
                ry0 - VERIFY_MARGIN,
                rx1 + VERIFY_MARGIN,
                ry1 + VERIFY_MARGIN,
            ];
            for (i, &e) in edges.iter().enumerate() {
                assert!(
                    !segment_intersects_aabb_scalar(e, verify),
                    "{label}: edge {i} ({e:?}) intersects verify box {verify:?}"
                );
            }
            assert!(
                point_in_path_scalar(edges, even_odd, 0.5 * (rx0 + rx1), 0.5 * (ry0 + ry1)),
                "{label}: rect center is outside polygon"
            );
        }
    }

    #[test]
    fn sorting_networks_exhaustive_zero_one_principle() {
        for n in 2..=8usize {
            for mask in 0..(1u32 << n) {
                let mut arr = [0.0f32; 8];
                for (i, slot) in arr.iter_mut().enumerate().take(n) {
                    *slot = if ((mask >> i) & 1) != 0 { 1.0 } else { 0.0 };
                }
                sort_xs_fast(&mut arr[..n], true);
                let ones = mask.count_ones() as usize;
                for (i, &val) in arr.iter().enumerate().take(n - ones) {
                    assert_eq!(val, 0.0, "n={n} mask={mask:#b} idx={i}");
                }
                for (i, &val) in arr.iter().enumerate().take(n).skip(n - ones) {
                    assert_eq!(val, 1.0, "n={n} mask={mask:#b} idx={i}");
                }
            }
        }
    }

    #[test]
    fn sorting_network_handles_nans_and_large_n() {
        let mut with_nan = [10.0f32, f32::NAN, -3.0, 4.0];
        let mut expected = with_nan;
        sort_xs_fast(&mut with_nan, false);
        expected.sort_unstable_by(f32::total_cmp);
        assert_eq!(with_nan.map(f32::to_bits), expected.map(f32::to_bits));

        let mut big = [9.0f32, 1.0, 7.0, 3.0, 5.0, 2.0, 8.0, 4.0, 6.0, 0.0];
        let mut exp_big = big;
        sort_xs_fast(&mut big, true);
        exp_big.sort_unstable_by(f32::total_cmp);
        assert_eq!(big, exp_big);
    }

    #[test]
    fn boundary_and_degenerate_inputs() {
        // Fewer than 5 edges -> None.
        let box4 = [
            [0.0, 0.0, 200.0, 0.0],
            [200.0, 0.0, 200.0, 200.0],
            [200.0, 200.0, 0.0, 200.0],
            [0.0, 200.0, 0.0, 0.0],
        ];
        assert_sound_and_matches("box4", [0.0, 0.0, 200.0, 200.0], &box4, false, 1.5);
        assert!(path_inscribed_interior([0.0, 0.0, 200.0, 200.0], &box4, false, 1.5).is_none());

        // > 256 edges -> None.
        let big = make_squircle(100.0, 100.0, 90.0, 90.0, 4.0, 257);
        assert_sound_and_matches("257-edges", bounds_of(&big), &big, false, 1.5);
        assert!(path_inscribed_interior(bounds_of(&big), &big, false, 1.5).is_none());

        // Exact 5, 64, 65, and 256 edges (exercises SMALL_EDGES boundary).
        let pent = edges_from_points(&[
            (0.0, 0.0),
            (100.0, 10.0),
            (200.0, 0.0),
            (200.0, 200.0),
            (0.0, 200.0),
        ]);
        assert_sound_and_matches("pent5", [0.0, 0.0, 200.0, 200.0], &pent, false, 1.5);
        assert!(path_inscribed_interior([0.0, 0.0, 200.0, 200.0], &pent, false, 1.5).is_some());

        let rr64 = make_rounded_rect(0.0, 0.0, 400.0, 400.0, 30.0, 15);
        assert_eq!(rr64.len(), 64);
        assert_sound_and_matches("rr64", [0.0, 0.0, 400.0, 400.0], &rr64, false, 1.5);
        assert!(path_inscribed_interior([0.0, 0.0, 400.0, 400.0], &rr64, false, 1.5).is_some());

        let mut rr65 = rr64.clone();
        rr65.push([0.0, 0.0, 0.0, 0.0]);
        assert_eq!(rr65.len(), 65);
        assert_sound_and_matches("rr65", [0.0, 0.0, 400.0, 400.0], &rr65, false, 1.5);

        let rr256 = make_rounded_rect(0.0, 0.0, 400.0, 400.0, 30.0, 63);
        assert_eq!(rr256.len(), 256);
        assert_sound_and_matches("rr256", [0.0, 0.0, 400.0, 400.0], &rr256, false, 1.5);
        assert!(path_inscribed_interior([0.0, 0.0, 400.0, 400.0], &rr256, false, 1.5).is_some());

        // Degenerate bounds.
        assert_sound_and_matches("tiny-bounds", [0.0, 0.0, 4.0, 4.0], &pent, false, 1.5);

        // NaN edge inside otherwise valid polygon.
        let mut nan_edges = pent.clone();
        nan_edges.push([f32::NAN, 100.0, 50.0, 100.0]);
        assert_sound_and_matches("nan-x0", [0.0, 0.0, 200.0, 200.0], &nan_edges, false, 1.5);

        let mut nan_both_y = pent.clone();
        nan_both_y.push([10.0, f32::NAN, 190.0, f32::NAN]);
        assert_sound_and_matches("nan-both-y", [0.0, 0.0, 200.0, 200.0], &nan_both_y, false, 1.5);

        // Zero-length, horizontal, vertical, and collinear edges.
        let mut degen = pent.clone();
        degen.push([100.0, 100.0, 100.0, 100.0]);
        degen.push([0.0, 0.0, 200.0, 0.0]);
        degen.push([200.0, 0.0, 200.0, 200.0]);
        assert_sound_and_matches("degenerate-extras", [0.0, 0.0, 200.0, 200.0], &degen, false, 1.5);
    }

    #[test]
    fn concave_l_u_c_and_comb_shapes() {
        // Concave L-shape.
        let l_shape = edges_from_points(&[
            (0.0, 0.0),
            (100.0, 0.0),
            (100.0, 120.0),
            (240.0, 120.0),
            (240.0, 240.0),
            (0.0, 240.0),
        ]);
        for even_odd in [false, true] {
            assert_sound_and_matches("L-shape", [0.0, 0.0, 240.0, 240.0], &l_shape, even_odd, 1.5);
        }

        // Concave U-shape (4 vertical crossings in top band, 2 in bottom band).
        let u_shape = edges_from_points(&[
            (0.0, 0.0),
            (80.0, 0.0),
            (80.0, 160.0),
            (160.0, 160.0),
            (160.0, 0.0),
            (240.0, 0.0),
            (240.0, 240.0),
            (0.0, 240.0),
        ]);
        for even_odd in [false, true] {
            assert_sound_and_matches("U-shape", [0.0, 0.0, 240.0, 240.0], &u_shape, even_odd, 1.5);
        }

        // Concave C-shape.
        let c_shape = edges_from_points(&[
            (0.0, 0.0),
            (200.0, 0.0),
            (200.0, 50.0),
            (60.0, 50.0),
            (60.0, 190.0),
            (200.0, 190.0),
            (200.0, 240.0),
            (0.0, 240.0),
        ]);
        for even_odd in [false, true] {
            assert_sound_and_matches("C-shape", [0.0, 0.0, 200.0, 240.0], &c_shape, even_odd, 1.5);
        }

        // Comb with 10 vertical crossings (> 8, exercises fallback sort).
        let mut comb_pts = vec![(0.0f32, 260.0f32)];
        for i in 0..5 {
            let x = i as f32 * 50.0;
            comb_pts.push((x, 0.0));
            comb_pts.push((x + 30.0, 0.0));
            comb_pts.push((x + 30.0, 180.0));
            comb_pts.push((x + 50.0, 180.0));
        }
        comb_pts.push((250.0, 260.0));
        let comb = edges_from_points(&comb_pts);
        for even_odd in [false, true] {
            assert_sound_and_matches("comb-10x", [0.0, 0.0, 250.0, 260.0], &comb, even_odd, 1.5);
        }
    }

    #[test]
    fn exhaustive_randomized_500_plus_shapes() {
        let mut rng = XorShift64(0x5eed_cafe_1234_5678);
        let mut checked = 0usize;
        let mut non_none = 0usize;

        // 1. Squircles & circles across edge counts (5..=256).
        for &n in &[5usize, 7, 8, 12, 16, 24, 32, 48, 64, 65, 96, 128, 200, 256] {
            for trial in 0..8 {
                let cx = rng.range(-500.0, 500.0);
                let cy = rng.range(-500.0, 500.0);
                let rx = rng.range(10.0, 400.0);
                let ry = rng.range(10.0, 400.0);
                let power = if trial % 2 == 0 { 2.0 } else { rng.range(2.5, 8.0) };
                let edges = make_squircle(cx, cy, rx, ry, power, n);
                let b = bounds_of(&edges);
                let pad = rng.range(0.5, 4.0);
                let eo = (trial & 1) != 0;
                assert_sound_and_matches("squircle", b, &edges, eo, pad);
                if path_inscribed_interior(b, &edges, eo, pad).is_some() {
                    non_none += 1;
                }
                checked += 1;
            }
        }

        // 2. Rounded rects with varied radii, coordinates, and segment counts.
        for trial in 0..120 {
            let x0 = rng.range(-1000.0, 1000.0);
            let y0 = rng.range(-1000.0, 1000.0);
            let w = rng.range(20.0, 800.0);
            let h = rng.range(20.0, 800.0);
            let r = rng.range(2.0, 0.4 * w.min(h));
            let segs = 1 + (trial % 40);
            let edges = make_rounded_rect(x0, y0, x0 + w, y0 + h, r, segs);
            if edges.len() <= MAX_EDGES {
                let b = [x0, y0, x0 + w, y0 + h];
                let pad = rng.range(0.25, 3.0);
                let eo = (trial & 1) != 0;
                assert_sound_and_matches("rrect", b, &edges, eo, pad);
                if path_inscribed_interior(b, &edges, eo, pad).is_some() {
                    non_none += 1;
                }
                checked += 1;
            }
        }

        // 3. Wavy pills & sinusoidal blobs (Denial's signature wavy shapes).
        for trial in 0..120 {
            let x0 = rng.range(-200.0, 200.0);
            let y0 = rng.range(-200.0, 200.0);
            let w = rng.range(40.0, 600.0);
            let h = rng.range(40.0, 400.0);
            let amp = rng.range(2.0, 0.2 * h);
            let waves = rng.range(0.5, 5.0);
            let steps = 4 + (trial % 100);
            let edges = make_wavy_pill(x0, y0, x0 + w, y0 + h, amp, waves, steps);
            if edges.len() <= MAX_EDGES {
                let b = bounds_of(&edges);
                let pad = rng.range(0.5, 3.0);
                let eo = (trial & 1) != 0;
                assert_sound_and_matches("wavy-pill", b, &edges, eo, pad);
                if path_inscribed_interior(b, &edges, eo, pad).is_some() {
                    non_none += 1;
                }
                checked += 1;
            }
        }

        // 4. Stars & jagged concave polygons.
        for trial in 0..100 {
            let spikes = 3 + (trial % 40);
            let n = spikes * 2;
            let cx = rng.range(-100.0, 100.0);
            let cy = rng.range(-100.0, 100.0);
            let r_out = rng.range(40.0, 300.0);
            let r_in = r_out * rng.range(0.2, 0.8);
            let mut pts = Vec::with_capacity(n);
            for i in 0..n {
                let a = (i as f32 / n as f32) * std::f32::consts::TAU;
                let r = if i % 2 == 0 { r_out } else { r_in };
                pts.push((cx + r * a.cos(), cy + r * a.sin()));
            }
            let edges = edges_from_points(&pts);
            let b = bounds_of(&edges);
            let eo = (trial & 1) != 0;
            assert_sound_and_matches("star", b, &edges, eo, 1.5);
            checked += 1;
        }

        // 5. Shuffled-edge polygons and multi-subpath donut polygons.
        for trial in 0..100 {
            let mut edges = make_rounded_rect(0.0, 0.0, 400.0, 300.0, 24.0, 8);
            if trial % 2 == 0 {
                let mut hole = make_rounded_rect(120.0, 100.0, 280.0, 200.0, 12.0, 6);
                if trial % 4 == 0 {
                    for e in &mut hole {
                        *e = [e[2], e[3], e[0], e[1]];
                    }
                }
                edges.extend_from_slice(&hole);
            }
            for i in (1..edges.len()).rev() {
                let j = (rng.next_u64() as usize) % (i + 1);
                edges.swap(i, j);
            }
            let b = bounds_of(&edges);
            for eo in [false, true] {
                assert_sound_and_matches("shuffled-or-donut", b, &edges, eo, 1.5);
                if path_inscribed_interior(b, &edges, eo, 1.5).is_some() {
                    non_none += 1;
                }
                checked += 1;
            }
        }

        // 6. Extreme scales (tiny & huge coordinates).
        for &scale in &[1e-2f32, 1e4f32, 1e5f32] {
            let edges = make_rounded_rect(
                -100.0 * scale,
                -100.0 * scale,
                100.0 * scale,
                100.0 * scale,
                20.0 * scale,
                10,
            );
            let b = bounds_of(&edges);
            assert_sound_and_matches("extreme-scale", b, &edges, false, 1.5 * scale.min(1.0));
            checked += 1;
        }

        assert!(checked >= 500, "expected >= 500 shapes tested, got {checked}");
        assert!(non_none >= 200, "expected >= 200 non-None interiors, got {non_none}");
    }
}
