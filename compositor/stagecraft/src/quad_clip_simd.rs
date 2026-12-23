//! Hand-rolled AArch64 NEON inline assembly and x86-64 SSE4.1/SSE2 kernels for
//! Stagecraft's hottest CPU geometry and clip-interning paths:
//!
//! - `scene_quad_to_target`: 4-corner affine transform + min/max reduction +
//!   IEEE-754 floor/ceil saturating `i32` conversion.
//! - `scene_rect_inner_cover`: 2-corner affine transform + min/max reduction +
//!   ceil/floor saturating `i32` conversion + target intersection.
//! - `map_bounds`: 4-corner `f64` projective/affine bounds with branchless
//!   affine fast path (`m[6..9] == [0, 0, 1]`) and finiteness check.
//! - `clip_records_eq` / `clip_record_eq`: branchless IEEE-754 exact comparison
//!   of 112-byte `ClipRecord` slices (`-0.0 == +0.0` is `true`, `NaN == NaN` is
//!   `false`), reducing 28 scalar compare-and-branch ops per record to one
//!   vector reduction and one branch.
//! - `clip_radii_zero` and `clip_axis_aligned_scene_space`: fast SIMD/bitwise
//!   predicates used inside `fold_clip_slice`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]

use denial_flutter_engine::scene::Matrix3;

use crate::record::{ClipRecord, pixels_intersect};

// Compile-time layout proofs for our direct 128-bit vector loads in
// `clip_records_eq` and `clip_record_eq`.
const _: () = {
    assert!(std::mem::size_of::<ClipRecord>() == 112);
    assert!(std::mem::offset_of!(ClipRecord, m0) == 0);
    assert!(std::mem::offset_of!(ClipRecord, m1) == 16);
    assert!(std::mem::offset_of!(ClipRecord, m2) == 32);
    assert!(std::mem::offset_of!(ClipRecord, rect) == 48);
    assert!(std::mem::offset_of!(ClipRecord, radii_top) == 64);
    assert!(std::mem::offset_of!(ClipRecord, radii_bottom) == 80);
    assert!(std::mem::offset_of!(ClipRecord, path) == 96);
};

/// Branchless exact check for `m.0[6] == 0.0 && m.0[7] == 0.0 && m.0[8] == 1.0`,
/// collapsing 3 FP comparisons + 3 branches into 1 integer comparison.
#[inline(always)]
fn is_unit_affine_row2(m: &Matrix3) -> bool {
    const ONE_BITS: u32 = 1.0f32.to_bits();
    (((m.0[6].to_bits() | m.0[7].to_bits()) & 0x7FFF_FFFF) | (m.0[8].to_bits() ^ ONE_BITS)) == 0
}

// ============================================================================
// Runtime SSE4.1 detection cache (x86-64 only, when not statically enabled)
// ============================================================================

#[cfg(all(target_arch = "x86_64", not(target_feature = "sse4.1")))]
mod sse41_detect {
    use std::sync::atomic::{AtomicU8, Ordering};

    static CACHE: AtomicU8 = AtomicU8::new(0);

    #[cold]
    #[inline(never)]
    fn probe() -> bool {
        let supported = std::arch::is_x86_feature_detected!("sse4.1");
        CACHE.store(if supported { 2 } else { 1 }, Ordering::Relaxed);
        supported
    }

    #[inline(always)]
    pub(super) fn enabled() -> bool {
        match CACHE.load(Ordering::Relaxed) {
            2 => true,
            1 => false,
            _ => probe(),
        }
    }
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse4.1"))]
mod sse41_detect {
    #[inline(always)]
    pub(super) fn enabled() -> bool {
        true
    }
}

// ============================================================================
// Scalar reference implementations (fallbacks, tests, and benchmarks)
// ============================================================================

/// Scalar reference implementation of `scene_quad_to_target`.
#[inline]
pub(crate) fn scene_quad_to_target_scalar(m: &Matrix3, q: [f32; 4]) -> ([f32; 4], [i32; 4]) {
    let m = m.0;
    let pt = |x: f32, y: f32| (m[0] * x + m[1] * y + m[2], m[3] * x + m[4] * y + m[5]);
    let c0 = pt(q[0], q[1]);
    let c1 = pt(q[2], q[1]);
    let c2 = pt(q[0], q[3]);
    let c3 = pt(q[2], q[3]);
    let bf = [
        c0.0.min(c1.0).min(c2.0).min(c3.0),
        c0.1.min(c1.1).min(c2.1).min(c3.1),
        c0.0.max(c1.0).max(c2.0).max(c3.0),
        c0.1.max(c1.1).max(c2.1).max(c3.1),
    ];
    let bi = [
        bf[0].floor() as i32,
        bf[1].floor() as i32,
        bf[2].ceil() as i32,
        bf[3].ceil() as i32,
    ];
    (bf, bi)
}

/// Scalar reference implementation of `scene_rect_inner_cover`.
#[inline]
pub(crate) fn scene_rect_inner_cover_scalar(
    m: &Matrix3,
    r: [f32; 4],
    target: [i32; 4],
) -> [i32; 4] {
    let m = m.0;
    let r0 = (
        m[0] * r[0] + m[1] * r[1] + m[2],
        m[3] * r[0] + m[4] * r[1] + m[5],
    );
    let r1 = (
        m[0] * r[2] + m[1] * r[3] + m[2],
        m[3] * r[2] + m[4] * r[3] + m[5],
    );
    pixels_intersect(
        [
            r0.0.min(r1.0).ceil() as i32,
            r0.1.min(r1.1).ceil() as i32,
            r0.0.max(r1.0).floor() as i32,
            r0.1.max(r1.1).floor() as i32,
        ],
        target,
    )
}

/// Scalar reference implementation of `map_bounds`.
#[inline]
pub(crate) fn map_bounds_scalar(m: &Matrix3, rect: [f64; 4]) -> Option<[f64; 4]> {
    let m = m.0.map(f64::from);
    let mut bounds = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    for (x, y) in [
        (rect[0], rect[1]),
        (rect[2], rect[1]),
        (rect[2], rect[3]),
        (rect[0], rect[3]),
    ] {
        let w = m[6] * x + m[7] * y + m[8];
        if w <= 0.0 || w.is_nan() {
            return None;
        }
        let tx = (m[0] * x + m[1] * y + m[2]) / w;
        let ty = (m[3] * x + m[4] * y + m[5]) / w;
        bounds = [
            bounds[0].min(tx),
            bounds[1].min(ty),
            bounds[2].max(tx),
            bounds[3].max(ty),
        ];
    }
    bounds
        .iter()
        .all(|value| value.is_finite())
        .then_some(bounds)
}

/// Scalar reference implementation matching derived `PartialEq` for `ClipRecord`.
#[inline]
pub(crate) fn clip_record_eq_scalar(a: &ClipRecord, b: &ClipRecord) -> bool {
    a.m0 == b.m0
        && a.m1 == b.m1
        && a.m2 == b.m2
        && a.rect == b.rect
        && a.radii_top == b.radii_top
        && a.radii_bottom == b.radii_bottom
        && a.path == b.path
}

/// Scalar reference implementation matching derived slice `PartialEq` for `&[ClipRecord]`.
#[inline]
pub(crate) fn clip_records_eq_scalar(a: &[ClipRecord], b: &[ClipRecord]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    for (x, y) in a.iter().zip(b.iter()) {
        if !clip_record_eq_scalar(x, y) {
            return false;
        }
    }
    true
}

/// Scalar reference implementation of `ClipRecord::is_hard`.
#[inline]
#[allow(dead_code)]
pub(crate) fn clip_radii_zero_scalar(radii_top: &[f32; 4], radii_bottom: &[f32; 4]) -> bool {
    *radii_top == [0.0; 4] && *radii_bottom == [0.0; 4]
}

/// Scalar reference implementation of `ClipRecord::axis_aligned_scene_space`.
#[inline]
#[allow(dead_code)]
pub(crate) fn clip_axis_aligned_scene_space_scalar(cl: &ClipRecord) -> Option<([f32; 4], f32, f32)> {
    if cl.m2 != [0.0, 0.0, 1.0, 0.0]
        || cl.m0[1] != 0.0
        || cl.m1[0] != 0.0
        || cl.m0[0] <= 0.0
        || cl.m1[1] <= 0.0
    {
        return None;
    }
    let inv_sx = 1.0 / cl.m0[0];
    let inv_sy = 1.0 / cl.m1[1];
    let sr = [
        (cl.rect[0] - cl.m0[2]) * inv_sx,
        (cl.rect[1] - cl.m1[2]) * inv_sy,
        (cl.rect[2] - cl.m0[2]) * inv_sx,
        (cl.rect[3] - cl.m1[2]) * inv_sy,
    ];
    Some((sr, inv_sx, inv_sy))
}

// ============================================================================
// AArch64 NEON hand-rolled inline assembly implementations
// ============================================================================

#[cfg(target_arch = "aarch64")]
mod aarch64_impl {
    use std::arch::aarch64::{
        float32x2_t, float32x4_t, float64x2_t, int32x4_t, vld1_f32, vld1q_f32, vld1q_f64,
        vld1q_s32, vst1q_f32, vst1q_f64, vst1q_s32,
    };
    use std::arch::asm;

    use denial_flutter_engine::scene::Matrix3;

    use crate::record::ClipRecord;

    #[inline(always)]
    pub(super) fn scene_quad_to_target(m: &Matrix3, q: [f32; 4]) -> ([f32; 4], [i32; 4]) {
        // SAFETY: `m.0` has 9 `f32` elements (indices 0..4 and 4..6 are valid),
        // `q` has 4 `f32` elements, and AdvSIMD (NEON) is mandatory on AArch64.
        // Separate `fmul` + `fadd` (not `fmla`) preserves Rust's exact IEEE-754
        // two-rounding evaluation order; `fminnmp`/`fmaxnmp` match Rust's
        // IEEE-754-2008 `minNum`/`maxNum`; `fcvtms`/`fcvtps` match Rust's
        // saturating `floor() as i32` / `ceil() as i32` including NaN -> 0 and
        // out-of-range saturation to `i32::MIN` / `i32::MAX`.
        unsafe {
            let qv: float32x4_t = vld1q_f32(q.as_ptr());
            let m0: float32x4_t = vld1q_f32(m.0.as_ptr());
            let m1: float32x2_t = vld1_f32(m.0.as_ptr().add(4));
            let bf_v: float32x4_t;
            let bi_v: int32x4_t;
            asm!(
                "uzp1    {xs:v}.4s, {q:v}.4s, {q:v}.4s",
                "uzp2    {ys:v}.4s, {q:v}.4s, {q:v}.4s",
                "dup     {a:v}.4s, {m0:v}.s[2]",
                "dup     {b:v}.4s, {m1:v}.s[1]",
                "zip1    {ys:v}.4s, {ys:v}.4s, {ys:v}.4s",
                "fmul    {tx:v}.4s, {xs:v}.4s, {m0:v}.s[0]",
                "fmul    {ty:v}.4s, {xs:v}.4s, {m0:v}.s[3]",
                "fmul    {xs:v}.4s, {ys:v}.4s, {m0:v}.s[1]",
                "fmul    {ys:v}.4s, {ys:v}.4s, {m1:v}.s[0]",
                "fadd    {tx:v}.4s, {tx:v}.4s, {xs:v}.4s",
                "fadd    {ty:v}.4s, {ty:v}.4s, {ys:v}.4s",
                "fadd    {tx:v}.4s, {tx:v}.4s, {a:v}.4s",
                "fadd    {ty:v}.4s, {ty:v}.4s, {b:v}.4s",
                "fminnmp {a:v}.4s, {tx:v}.4s, {ty:v}.4s",
                "fmaxnmp {b:v}.4s, {tx:v}.4s, {ty:v}.4s",
                "fminnmp {a:v}.4s, {a:v}.4s, {a:v}.4s",
                "fmaxnmp {b:v}.4s, {b:v}.4s, {b:v}.4s",
                "zip1    {bf:v}.2d, {a:v}.2d, {b:v}.2d",
                "fcvtms  {xs:v}.2s, {a:v}.2s",
                "fcvtps  {ys:v}.2s, {b:v}.2s",
                "zip1    {bi:v}.2d, {xs:v}.2d, {ys:v}.2d",
                q = in(vreg) qv,
                m0 = in(vreg_low16) m0,
                m1 = in(vreg_low16) m1,
                xs = out(vreg) _,
                ys = out(vreg) _,
                tx = out(vreg) _,
                ty = out(vreg) _,
                a = out(vreg) _,
                b = out(vreg) _,
                bf = lateout(vreg) bf_v,
                bi = lateout(vreg) bi_v,
                options(pure, nomem, nostack, preserves_flags),
            );
            let mut bf = [0.0f32; 4];
            let mut bi = [0i32; 4];
            vst1q_f32(bf.as_mut_ptr(), bf_v);
            vst1q_s32(bi.as_mut_ptr(), bi_v);
            (bf, bi)
        }
    }

    #[inline(always)]
    pub(super) fn scene_rect_inner_cover(m: &Matrix3, r: [f32; 4], target: [i32; 4]) -> [i32; 4] {
        // SAFETY: `m.0` has 9 `f32` elements, `r` has 4 `f32` elements, and
        // `target` has 4 `i32` elements. AdvSIMD (NEON) is mandatory on AArch64.
        unsafe {
            let rv: float32x4_t = vld1q_f32(r.as_ptr());
            let m0: float32x4_t = vld1q_f32(m.0.as_ptr());
            let m1: float32x2_t = vld1_f32(m.0.as_ptr().add(4));
            let tv: int32x4_t = vld1q_s32(target.as_ptr());
            let out_v: int32x4_t;
            asm!(
                "uzp1    {xs:v}.4s, {r:v}.4s, {r:v}.4s",
                "uzp2    {ys:v}.4s, {r:v}.4s, {r:v}.4s",
                "dup     {a:v}.2s, {m0:v}.s[2]",
                "dup     {b:v}.2s, {m1:v}.s[1]",
                "fmul    {tx:v}.2s, {xs:v}.2s, {m0:v}.s[0]",
                "fmul    {ty:v}.2s, {xs:v}.2s, {m0:v}.s[3]",
                "fmul    {xs:v}.2s, {ys:v}.2s, {m0:v}.s[1]",
                "fmul    {ys:v}.2s, {ys:v}.2s, {m1:v}.s[0]",
                "fadd    {tx:v}.2s, {tx:v}.2s, {xs:v}.2s",
                "fadd    {ty:v}.2s, {ty:v}.2s, {ys:v}.2s",
                "fadd    {tx:v}.2s, {tx:v}.2s, {a:v}.2s",
                "fadd    {ty:v}.2s, {ty:v}.2s, {b:v}.2s",
                "fminnmp {a:v}.2s, {tx:v}.2s, {ty:v}.2s",
                "fmaxnmp {b:v}.2s, {tx:v}.2s, {ty:v}.2s",
                "fcvtps  {a:v}.2s, {a:v}.2s",
                "fcvtms  {b:v}.2s, {b:v}.2s",
                "zip1    {a:v}.2d, {a:v}.2d, {b:v}.2d",
                "smax    {tx:v}.4s, {a:v}.4s, {tgt:v}.4s",
                "smin    {ty:v}.4s, {a:v}.4s, {tgt:v}.4s",
                "ins     {tx:v}.d[1], {ty:v}.d[1]",
                r = in(vreg) rv,
                m0 = in(vreg_low16) m0,
                m1 = in(vreg_low16) m1,
                tgt = in(vreg) tv,
                xs = out(vreg) _,
                ys = out(vreg) _,
                tx = out(vreg) out_v,
                ty = out(vreg) _,
                a = out(vreg) _,
                b = out(vreg) _,
                options(pure, nomem, nostack, preserves_flags),
            );
            let mut out = [0i32; 4];
            vst1q_s32(out.as_mut_ptr(), out_v);
            out
        }
    }

    #[inline(always)]
    fn map_bounds_affine(m: &Matrix3, rect: [f64; 4]) -> Option<[f64; 4]> {
        // SAFETY: `m.0` has 9 `f32` elements (0..6 in bounds), `rect` has 4 `f64`
        // elements (0..2 and 2..4 in bounds), and AdvSIMD is mandatory on AArch64.
        // Caller verified `m.0[6] == 0.0 && m.0[7] == 0.0 && m.0[8] == 1.0`, and
        // this block verifies both `rect` and all 4 output bounds are finite.
        unsafe {
            let r0: float64x2_t = vld1q_f64(rect.as_ptr());
            let r1: float64x2_t = vld1q_f64(rect.as_ptr().add(2));
            let mf0: float32x4_t = vld1q_f32(m.0.as_ptr());
            let mf1: float32x2_t = vld1_f32(m.0.as_ptr().add(4));
            let out_lo: float64x2_t;
            let out_hi: float64x2_t;
            let ok: u32;
            asm!(
                // Deinterleave x = [l, r], y = [t, b] and test rect finiteness.
                "uzp1    {x:v}.2d, {r0:v}.2d, {r1:v}.2d",
                "uzp2    {y:v}.2d, {r0:v}.2d, {r1:v}.2d",
                "fsub    {t3:v}.2d, {r0:v}.2d, {r0:v}.2d",
                "fsub    {t4:v}.2d, {r1:v}.2d, {r1:v}.2d",
                "fcmeq   {t3:v}.2d, {t3:v}.2d, #0.0",
                "fcmeq   {t4:v}.2d, {t4:v}.2d, #0.0",
                "and     {okv:v}.16b, {t3:v}.16b, {t4:v}.16b",
                // Widen m[0..6] from f32 to f64x2.
                "fcvtl   {t3:v}.2d, {mf0:v}.2s",
                "fcvtl2  {t4:v}.2d, {mf0:v}.4s",
                "fcvtl   {t5:v}.2d, {mf1:v}.2s",
                // X row: mx0 = m0 * [l, r], my0 = m1 * [t, b], add m2.
                "fmul    {t6:v}.2d, {x:v}.2d, {t3:v}.d[0]",
                "fmul    {t7:v}.2d, {y:v}.2d, {t3:v}.d[1]",
                "dup     {t8:v}.2d, {t7:v}.d[0]",
                "dup     {t7:v}.2d, {t7:v}.d[1]",
                "dup     {t3:v}.2d, {t4:v}.d[0]",
                "fadd    {t8:v}.2d, {t6:v}.2d, {t8:v}.2d",
                "fadd    {t7:v}.2d, {t6:v}.2d, {t7:v}.2d",
                "fadd    {t8:v}.2d, {t8:v}.2d, {t3:v}.2d",
                "fadd    {t7:v}.2d, {t7:v}.2d, {t3:v}.2d",
                "fminnm  {t6:v}.2d, {t8:v}.2d, {t7:v}.2d",
                "fmaxnm  {t7:v}.2d, {t8:v}.2d, {t7:v}.2d",
                // Y row: mx1 = m3 * [l, r], my1 = m4 * [t, b], add m5.
                "fmul    {t8:v}.2d, {x:v}.2d, {t4:v}.d[1]",
                "fmul    {t3:v}.2d, {y:v}.2d, {t5:v}.d[0]",
                "dup     {x:v}.2d, {t3:v}.d[0]",
                "dup     {y:v}.2d, {t3:v}.d[1]",
                "dup     {t4:v}.2d, {t5:v}.d[1]",
                "fadd    {x:v}.2d, {t8:v}.2d, {x:v}.2d",
                "fadd    {y:v}.2d, {t8:v}.2d, {y:v}.2d",
                "fadd    {x:v}.2d, {x:v}.2d, {t4:v}.2d",
                "fadd    {y:v}.2d, {y:v}.2d, {t4:v}.2d",
                "fminnm  {t3:v}.2d, {x:v}.2d, {y:v}.2d",
                "fmaxnm  {t8:v}.2d, {x:v}.2d, {y:v}.2d",
                // Combine [min_x, min_y] and [max_x, max_y].
                "fminnmp {lo:v}.2d, {t6:v}.2d, {t3:v}.2d",
                "fmaxnmp {hi:v}.2d, {t7:v}.2d, {t8:v}.2d",
                // Verify all 4 output bounds (and input rect) are finite.
                "fsub    {t3:v}.2d, {lo:v}.2d, {lo:v}.2d",
                "fsub    {t4:v}.2d, {hi:v}.2d, {hi:v}.2d",
                "fcmeq   {t3:v}.2d, {t3:v}.2d, #0.0",
                "fcmeq   {t4:v}.2d, {t4:v}.2d, #0.0",
                "and     {okv:v}.16b, {okv:v}.16b, {t3:v}.16b",
                "and     {okv:v}.16b, {okv:v}.16b, {t4:v}.16b",
                "uminv   {okv:s}, {okv:v}.4s",
                "umov    {ok:w}, {okv:v}.s[0]",
                r0 = in(vreg) r0,
                r1 = in(vreg) r1,
                mf0 = in(vreg) mf0,
                mf1 = in(vreg) mf1,
                x = out(vreg) _,
                y = out(vreg) _,
                okv = out(vreg) _,
                t3 = out(vreg) _,
                t4 = out(vreg) _,
                t5 = out(vreg) _,
                t6 = out(vreg) _,
                t7 = out(vreg) _,
                t8 = out(vreg) _,
                lo = lateout(vreg) out_lo,
                hi = lateout(vreg) out_hi,
                ok = lateout(reg) ok,
                options(pure, nomem, nostack, preserves_flags),
            );
            if ok != u32::MAX {
                return None;
            }
            let mut out = [0.0f64; 4];
            vst1q_f64(out.as_mut_ptr(), out_lo);
            vst1q_f64(out.as_mut_ptr().add(2), out_hi);
            Some(out)
        }
    }

    #[cold]
    #[inline(never)]
    fn map_bounds_projective(m: &Matrix3, rect: [f64; 4]) -> Option<[f64; 4]> {
        // SAFETY: `m.0` has 9 `f32` elements (0..9 in bounds), `rect` has 4 `f64`
        // elements, and AdvSIMD is mandatory on AArch64.
        unsafe {
            let r0: float64x2_t = vld1q_f64(rect.as_ptr());
            let r1: float64x2_t = vld1q_f64(rect.as_ptr().add(2));
            let mf0: float32x4_t = vld1q_f32(m.0.as_ptr());
            let mf1: float32x4_t = vld1q_f32(m.0.as_ptr().add(4));
            let m8: f64 = f64::from(m.0[8]);
            let out_lo: float64x2_t;
            let out_hi: float64x2_t;
            let ok: u32;
            asm!(
                // Deinterleave x = [l, r], y = [t, b].
                "uzp1    {x:v}.2d, {r0:v}.2d, {r1:v}.2d",
                "uzp2    {y:v}.2d, {r0:v}.2d, {r1:v}.2d",
                // Widen m[6..8] and compute w_top, w_bot.
                "fcvtl2  {t0:v}.2d, {mf1:v}.4s",
                "fmul    {wt:v}.2d, {x:v}.2d, {t0:v}.d[0]",
                "fmul    {t1:v}.2d, {y:v}.2d, {t0:v}.d[1]",
                "dup     {t2:v}.2d, {t1:v}.d[0]",
                "dup     {t1:v}.2d, {t1:v}.d[1]",
                "dup     {t3:v}.2d, {m8:v}.d[0]",
                "fadd    {wb:v}.2d, {wt:v}.2d, {t1:v}.2d",
                "fadd    {wt:v}.2d, {wt:v}.2d, {t2:v}.2d",
                "fadd    {wb:v}.2d, {wb:v}.2d, {t3:v}.2d",
                "fadd    {wt:v}.2d, {wt:v}.2d, {t3:v}.2d",
                // Check all 4 w > 0.0.
                "fcmgt   {t0:v}.2d, {wt:v}.2d, #0.0",
                "fcmgt   {t1:v}.2d, {wb:v}.2d, #0.0",
                "and     {okv:v}.16b, {t0:v}.16b, {t1:v}.16b",
                // Widen m[0..6].
                "fcvtl   {t0:v}.2d, {mf0:v}.2s",
                "fcvtl2  {t1:v}.2d, {mf0:v}.4s",
                "fcvtl   {t2:v}.2d, {mf1:v}.2s",
                // X row / w.
                "fmul    {t3:v}.2d, {x:v}.2d, {t0:v}.d[0]",
                "fmul    {t4:v}.2d, {y:v}.2d, {t0:v}.d[1]",
                "dup     {t5:v}.2d, {t4:v}.d[0]",
                "dup     {t4:v}.2d, {t4:v}.d[1]",
                "dup     {t0:v}.2d, {t1:v}.d[0]",
                "fadd    {t5:v}.2d, {t3:v}.2d, {t5:v}.2d",
                "fadd    {t4:v}.2d, {t3:v}.2d, {t4:v}.2d",
                "fadd    {t5:v}.2d, {t5:v}.2d, {t0:v}.2d",
                "fadd    {t4:v}.2d, {t4:v}.2d, {t0:v}.2d",
                "fdiv    {t5:v}.2d, {t5:v}.2d, {wt:v}.2d",
                "fdiv    {t4:v}.2d, {t4:v}.2d, {wb:v}.2d",
                "fminnm  {t3:v}.2d, {t5:v}.2d, {t4:v}.2d",
                "fmaxnm  {t4:v}.2d, {t5:v}.2d, {t4:v}.2d",
                // Y row / w.
                "fmul    {t5:v}.2d, {x:v}.2d, {t1:v}.d[1]",
                "fmul    {t0:v}.2d, {y:v}.2d, {t2:v}.d[0]",
                "dup     {x:v}.2d, {t0:v}.d[0]",
                "dup     {y:v}.2d, {t0:v}.d[1]",
                "dup     {t1:v}.2d, {t2:v}.d[1]",
                "fadd    {x:v}.2d, {t5:v}.2d, {x:v}.2d",
                "fadd    {y:v}.2d, {t5:v}.2d, {y:v}.2d",
                "fadd    {x:v}.2d, {x:v}.2d, {t1:v}.2d",
                "fadd    {y:v}.2d, {y:v}.2d, {t1:v}.2d",
                "fdiv    {x:v}.2d, {x:v}.2d, {wt:v}.2d",
                "fdiv    {y:v}.2d, {y:v}.2d, {wb:v}.2d",
                "fminnm  {t0:v}.2d, {x:v}.2d, {y:v}.2d",
                "fmaxnm  {t5:v}.2d, {x:v}.2d, {y:v}.2d",
                // Combine [min_x, min_y] and [max_x, max_y].
                "fminnmp {lo:v}.2d, {t3:v}.2d, {t0:v}.2d",
                "fmaxnmp {hi:v}.2d, {t4:v}.2d, {t5:v}.2d",
                // Verify output finiteness combined with w > 0.0 mask.
                "fsub    {t0:v}.2d, {lo:v}.2d, {lo:v}.2d",
                "fsub    {t1:v}.2d, {hi:v}.2d, {hi:v}.2d",
                "fcmeq   {t0:v}.2d, {t0:v}.2d, #0.0",
                "fcmeq   {t1:v}.2d, {t1:v}.2d, #0.0",
                "and     {okv:v}.16b, {okv:v}.16b, {t0:v}.16b",
                "and     {okv:v}.16b, {okv:v}.16b, {t1:v}.16b",
                "uminv   {okv:s}, {okv:v}.4s",
                "umov    {ok:w}, {okv:v}.s[0]",
                r0 = in(vreg) r0,
                r1 = in(vreg) r1,
                mf0 = in(vreg) mf0,
                mf1 = in(vreg) mf1,
                m8 = in(vreg) m8,
                x = out(vreg) _,
                y = out(vreg) _,
                wt = out(vreg) _,
                wb = out(vreg) _,
                okv = out(vreg) _,
                t0 = out(vreg) _,
                t1 = out(vreg) _,
                t2 = out(vreg) _,
                t3 = out(vreg) _,
                t4 = out(vreg) _,
                t5 = out(vreg) _,
                lo = lateout(vreg) out_lo,
                hi = lateout(vreg) out_hi,
                ok = lateout(reg) ok,
                options(pure, nomem, nostack, preserves_flags),
            );
            if ok != u32::MAX {
                return None;
            }
            let mut out = [0.0f64; 4];
            vst1q_f64(out.as_mut_ptr(), out_lo);
            vst1q_f64(out.as_mut_ptr().add(2), out_hi);
            Some(out)
        }
    }

    #[inline(always)]
    pub(super) fn map_bounds(m: &Matrix3, rect: [f64; 4]) -> Option<[f64; 4]> {
        if super::is_unit_affine_row2(m) {
            map_bounds_affine(m, rect)
        } else {
            map_bounds_projective(m, rect)
        }
    }

    #[inline(always)]
    pub(super) fn clip_record_eq(a: &ClipRecord, b: &ClipRecord) -> bool {
        let pa = (a as *const ClipRecord).cast::<u8>();
        let pb = (b as *const ClipRecord).cast::<u8>();
        let acc: u32;
        // SAFETY: `a` and `b` are valid references to 112-byte `ClipRecord`
        // values whose layout (6x `[f32; 4]` at offsets 0..96, `[u32; 4]` at
        // 96..112) is verified by compile-time assertions. NEON `fcmeq.4s`
        // evaluates `-0.0 == +0.0` as true and `NaN == NaN` as false, matching
        // Rust's `f32::eq` (`PartialEq`).
        unsafe {
            asm!(
                "ldp     {t0:q}, {t1:q}, [{pa}]",
                "ldp     {t2:q}, {t3:q}, [{pb}]",
                "ldp     {t4:q}, {t5:q}, [{pa}, #32]",
                "ldp     {t6:q}, {t7:q}, [{pb}, #32]",
                "fcmeq   {t0:v}.4s, {t0:v}.4s, {t2:v}.4s",
                "fcmeq   {t1:v}.4s, {t1:v}.4s, {t3:v}.4s",
                "fcmeq   {t4:v}.4s, {t4:v}.4s, {t6:v}.4s",
                "fcmeq   {t5:v}.4s, {t5:v}.4s, {t7:v}.4s",
                "ldp     {t2:q}, {t3:q}, [{pa}, #64]",
                "ldp     {t6:q}, {t7:q}, [{pb}, #64]",
                "and     {t0:v}.16b, {t0:v}.16b, {t1:v}.16b",
                "and     {t4:v}.16b, {t4:v}.16b, {t5:v}.16b",
                "ldr     {t1:q}, [{pa}, #96]",
                "ldr     {t5:q}, [{pb}, #96]",
                "fcmeq   {t2:v}.4s, {t2:v}.4s, {t6:v}.4s",
                "fcmeq   {t3:v}.4s, {t3:v}.4s, {t7:v}.4s",
                "cmeq    {t1:v}.4s, {t1:v}.4s, {t5:v}.4s",
                "and     {t0:v}.16b, {t0:v}.16b, {t4:v}.16b",
                "and     {t2:v}.16b, {t2:v}.16b, {t3:v}.16b",
                "and     {t0:v}.16b, {t0:v}.16b, {t1:v}.16b",
                "and     {t0:v}.16b, {t0:v}.16b, {t2:v}.16b",
                "uminv   {t0:s}, {t0:v}.4s",
                "umov    {acc:w}, {t0:v}.s[0]",
                pa = in(reg) pa,
                pb = in(reg) pb,
                acc = lateout(reg) acc,
                t0 = out(vreg) _,
                t1 = out(vreg) _,
                t2 = out(vreg) _,
                t3 = out(vreg) _,
                t4 = out(vreg) _,
                t5 = out(vreg) _,
                t6 = out(vreg) _,
                t7 = out(vreg) _,
                options(readonly, nostack, preserves_flags),
            );
        }
        acc == u32::MAX
    }

    #[inline]
    pub(super) fn clip_records_eq(a: &[ClipRecord], b: &[ClipRecord]) -> bool {
        if a.len() != b.len() {
            return false;
        }
        let rem = a.len();
        if rem == 0 {
            return true;
        }
        let pa = a.as_ptr().cast::<u8>();
        let pb = b.as_ptr().cast::<u8>();
        let acc: u32;
        // SAFETY: `a` and `b` both hold `rem >= 1` contiguous 112-byte
        // `ClipRecord` elements. The loop reads `[0..112)` per iteration and
        // advances both pointers by 112 bytes at most `rem` times. `fcmeq.4s`
        // + `cmeq.4s` match Rust's exact IEEE-754 `PartialEq` semantics.
        unsafe {
            asm!(
                "2:",
                "ldp     {t0:q}, {t1:q}, [{pa}]",
                "ldp     {t2:q}, {t3:q}, [{pb}]",
                "ldp     {t4:q}, {t5:q}, [{pa}, #32]",
                "ldp     {t6:q}, {t7:q}, [{pb}, #32]",
                "fcmeq   {t0:v}.4s, {t0:v}.4s, {t2:v}.4s",
                "fcmeq   {t1:v}.4s, {t1:v}.4s, {t3:v}.4s",
                "fcmeq   {t4:v}.4s, {t4:v}.4s, {t6:v}.4s",
                "fcmeq   {t5:v}.4s, {t5:v}.4s, {t7:v}.4s",
                "ldp     {t2:q}, {t3:q}, [{pa}, #64]",
                "ldp     {t6:q}, {t7:q}, [{pb}, #64]",
                "and     {t0:v}.16b, {t0:v}.16b, {t1:v}.16b",
                "and     {t4:v}.16b, {t4:v}.16b, {t5:v}.16b",
                "ldr     {t1:q}, [{pa}, #96]",
                "ldr     {t5:q}, [{pb}, #96]",
                "fcmeq   {t2:v}.4s, {t2:v}.4s, {t6:v}.4s",
                "fcmeq   {t3:v}.4s, {t3:v}.4s, {t7:v}.4s",
                "cmeq    {t1:v}.4s, {t1:v}.4s, {t5:v}.4s",
                "and     {t0:v}.16b, {t0:v}.16b, {t4:v}.16b",
                "and     {t2:v}.16b, {t2:v}.16b, {t3:v}.16b",
                "and     {t0:v}.16b, {t0:v}.16b, {t1:v}.16b",
                "and     {t0:v}.16b, {t0:v}.16b, {t2:v}.16b",
                "uminv   {t0:s}, {t0:v}.4s",
                "umov    {acc:w}, {t0:v}.s[0]",
                "cmn     {acc:w}, #1",
                "b.ne    3f",
                "add     {pa}, {pa}, #112",
                "add     {pb}, {pb}, #112",
                "subs    {rem}, {rem}, #1",
                "b.ne    2b",
                "3:",
                pa = inout(reg) pa => _,
                pb = inout(reg) pb => _,
                rem = inout(reg) rem => _,
                acc = out(reg) acc,
                t0 = out(vreg) _,
                t1 = out(vreg) _,
                t2 = out(vreg) _,
                t3 = out(vreg) _,
                t4 = out(vreg) _,
                t5 = out(vreg) _,
                t6 = out(vreg) _,
                t7 = out(vreg) _,
                options(readonly, nostack),
            );
        }
        acc == u32::MAX
    }

    #[inline(always)]
    pub(super) fn clip_radii_zero(radii_top: &[f32; 4], radii_bottom: &[f32; 4]) -> bool {
        // SAFETY: Both slices have 4 `f32` elements; AdvSIMD is mandatory on AArch64.
        // `fcmeq #0.0` evaluates `-0.0 == 0.0` as true and `NaN == 0.0` as false.
        unsafe {
            let a: float32x4_t = vld1q_f32(radii_top.as_ptr());
            let b: float32x4_t = vld1q_f32(radii_bottom.as_ptr());
            let acc: u32;
            asm!(
                "fcmeq   {t0:v}.4s, {a:v}.4s, #0.0",
                "fcmeq   {t1:v}.4s, {b:v}.4s, #0.0",
                "and     {t0:v}.16b, {t0:v}.16b, {t1:v}.16b",
                "uminv   {t0:s}, {t0:v}.4s",
                "umov    {acc:w}, {t0:v}.s[0]",
                a = in(vreg) a,
                b = in(vreg) b,
                t0 = out(vreg) _,
                t1 = out(vreg) _,
                acc = lateout(reg) acc,
                options(pure, nomem, nostack, preserves_flags),
            );
            acc == u32::MAX
        }
    }
}

// ============================================================================
// x86-64 SSE4.1 / SSE2 implementations
// ============================================================================

#[cfg(target_arch = "x86_64")]
mod x86_64_impl {
    use std::arch::x86_64::{
        __m128, __m128d, __m128i, _mm_add_pd, _mm_add_ps, _mm_and_pd, _mm_and_ps, _mm_and_si128,
        _mm_andnot_pd, _mm_blend_ps, _mm_blendv_ps, _mm_castps_si128, _mm_ceil_ps, _mm_cmpeq_epi32,
        _mm_cmpeq_pd, _mm_cmpeq_ps, _mm_cmpge_ps, _mm_cmpgt_pd, _mm_cmpord_ps, _mm_cmpunord_pd,
        _mm_cmpunord_ps, _mm_cvtps_pd, _mm_cvttps_epi32, _mm_div_pd, _mm_floor_ps, _mm_loadu_pd,
        _mm_loadu_ps, _mm_loadu_si128, _mm_max_epi32, _mm_max_pd, _mm_max_ps, _mm_min_epi32,
        _mm_min_pd, _mm_min_ps, _mm_movemask_epi8, _mm_movemask_pd, _mm_movemask_ps, _mm_mul_pd,
        _mm_mul_ps, _mm_or_pd, _mm_set1_pd, _mm_set1_ps, _mm_setzero_pd, _mm_setzero_ps,
        _mm_shuffle_ps, _mm_storeu_pd, _mm_storeu_ps, _mm_storeu_si128, _mm_sub_pd,
        _mm_unpackhi_pd, _mm_unpacklo_pd, _mm_xor_si128,
    };

    use denial_flutter_engine::scene::Matrix3;

    use crate::record::ClipRecord;

    /// IEEE-754 `minNum` for SSE4.1 (`a` wins when `b` is NaN, matching Rust `f32::min`).
    ///
    /// # Safety
    /// Caller must ensure SSE4.1 is available on the current CPU.
    #[target_feature(enable = "sse4.1")]
    #[inline]
    unsafe fn sse41_minnum_ps(a: __m128, b: __m128) -> __m128 {
        let m = _mm_min_ps(a, b);
        let b_nan = _mm_cmpunord_ps(b, b);
        _mm_blendv_ps(m, a, b_nan)
    }

    /// IEEE-754 `maxNum` for SSE4.1 (`a` wins when `b` is NaN, matching Rust `f32::max`).
    ///
    /// # Safety
    /// Caller must ensure SSE4.1 is available on the current CPU.
    #[target_feature(enable = "sse4.1")]
    #[inline]
    unsafe fn sse41_maxnum_ps(a: __m128, b: __m128) -> __m128 {
        let m = _mm_max_ps(a, b);
        let b_nan = _mm_cmpunord_ps(b, b);
        _mm_blendv_ps(m, a, b_nan)
    }

    /// Branchless exact Rust saturating `f32 as i32` across all 4 lanes.
    ///
    /// # Safety
    /// Caller must ensure SSE2 is available (always true on x86-64).
    #[inline(always)]
    unsafe fn sse2_f32_to_i32_sat(r: __m128) -> __m128i {
        // SAFETY: SSE2 is baseline on all x86-64 CPUs.
        // NaN -> 0.0 via `_mm_cmpord_ps`; values >= 2^31 saturate from
        // `_mm_cvttps_epi32`'s `0x8000_0000` to `0x7FFF_FFFF` via XOR with
        // the `>= 2^31` mask (`0xFFFF_FFFF`). Values <= -2^31 already yield
        // `0x8000_0000` (`i32::MIN`).
        unsafe {
            let is_ord = _mm_cmpord_ps(r, r);
            let r_nonan = _mm_and_ps(r, is_ord);
            let too_hi = _mm_cmpge_ps(r_nonan, _mm_set1_ps(2147483648.0));
            let truncated = _mm_cvttps_epi32(r_nonan);
            _mm_xor_si128(truncated, _mm_castps_si128(too_hi))
        }
    }

    /// SSE4.1 `scene_quad_to_target`.
    ///
    /// # Safety
    /// Caller must ensure SSE4.1 is available on the current CPU.
    #[target_feature(enable = "sse4.1")]
    pub(super) unsafe fn scene_quad_to_target_sse41(
        m: &Matrix3,
        q: [f32; 4],
    ) -> ([f32; 4], [i32; 4]) {
        // SAFETY: SSE4.1 is guaranteed by caller; `q` has 4 `f32` elements.
        unsafe {
            let qv = _mm_loadu_ps(q.as_ptr());
            // xs = [q0, q2, q0, q2], ys = [q1, q1, q3, q3]
            let xs = _mm_shuffle_ps(qv, qv, 0b10_00_10_00);
            let ys = _mm_shuffle_ps(qv, qv, 0b11_11_01_01);

            let m0 = _mm_set1_ps(m.0[0]);
            let m1 = _mm_set1_ps(m.0[1]);
            let m2 = _mm_set1_ps(m.0[2]);
            let m3 = _mm_set1_ps(m.0[3]);
            let m4 = _mm_set1_ps(m.0[4]);
            let m5 = _mm_set1_ps(m.0[5]);

            let tx = _mm_add_ps(_mm_add_ps(_mm_mul_ps(xs, m0), _mm_mul_ps(ys, m1)), m2);
            let ty = _mm_add_ps(_mm_add_ps(_mm_mul_ps(xs, m3), _mm_mul_ps(ys, m4)), m5);

            // Pack [tx0, tx1, ty0, ty1] and [tx2, tx3, ty2, ty3].
            let lo = _mm_shuffle_ps(tx, ty, 0b01_00_01_00);
            let hi = _mm_shuffle_ps(tx, ty, 0b11_10_11_10);
            let mn0 = sse41_minnum_ps(lo, hi);
            let mx0 = sse41_maxnum_ps(lo, hi);
            let mn1 = sse41_minnum_ps(mn0, _mm_shuffle_ps(mn0, mn0, 0b10_11_00_01));
            let mx1 = sse41_maxnum_ps(mx0, _mm_shuffle_ps(mx0, mx0, 0b10_11_00_01));
            let bf_v = _mm_shuffle_ps(mn1, mx1, 0b10_00_10_00);

            let fl = _mm_floor_ps(bf_v);
            let cl = _mm_ceil_ps(bf_v);
            let rounded = _mm_blend_ps(fl, cl, 0b1100);
            let bi_v = sse2_f32_to_i32_sat(rounded);

            let mut bf = [0.0f32; 4];
            let mut bi = [0i32; 4];
            _mm_storeu_ps(bf.as_mut_ptr(), bf_v);
            _mm_storeu_si128(bi.as_mut_ptr().cast(), bi_v);
            (bf, bi)
        }
    }

    /// SSE4.1 `scene_rect_inner_cover`.
    ///
    /// # Safety
    /// Caller must ensure SSE4.1 is available on the current CPU.
    #[target_feature(enable = "sse4.1")]
    pub(super) unsafe fn scene_rect_inner_cover_sse41(
        m: &Matrix3,
        r: [f32; 4],
        target: [i32; 4],
    ) -> [i32; 4] {
        // SAFETY: SSE4.1 is guaranteed by caller; `r` and `target` have 4 elements.
        unsafe {
            let rv = _mm_loadu_ps(r.as_ptr());
            // xs = [r0, r2, r0, r2], ys = [r1, r3, r1, r3]
            let xs = _mm_shuffle_ps(rv, rv, 0b10_00_10_00);
            let ys = _mm_shuffle_ps(rv, rv, 0b11_01_11_01);

            let m0 = _mm_set1_ps(m.0[0]);
            let m1 = _mm_set1_ps(m.0[1]);
            let m2 = _mm_set1_ps(m.0[2]);
            let m3 = _mm_set1_ps(m.0[3]);
            let m4 = _mm_set1_ps(m.0[4]);
            let m5 = _mm_set1_ps(m.0[5]);

            let tx = _mm_add_ps(_mm_add_ps(_mm_mul_ps(xs, m0), _mm_mul_ps(ys, m1)), m2);
            let ty = _mm_add_ps(_mm_add_ps(_mm_mul_ps(xs, m3), _mm_mul_ps(ys, m4)), m5);

            // p0 = [r0.0, r0.1, r0.0, r0.1], p1 = [r1.0, r1.1, r1.0, r1.1]
            let p0 = _mm_shuffle_ps(tx, ty, 0b00_00_00_00);
            let p1 = _mm_shuffle_ps(tx, ty, 0b01_01_01_01);
            let p0 = _mm_shuffle_ps(p0, p0, 0b10_00_10_00);
            let p1 = _mm_shuffle_ps(p1, p1, 0b10_00_10_00);

            let mn = sse41_minnum_ps(p0, p1);
            let mx = sse41_maxnum_ps(p0, p1);
            let ceiled = _mm_ceil_ps(mn);
            let floored = _mm_floor_ps(mx);
            let rounded = _mm_blend_ps(ceiled, floored, 0b1100);
            let inner = sse2_f32_to_i32_sat(rounded);

            let tv = _mm_loadu_si128(target.as_ptr().cast());
            let hi_lo = _mm_max_epi32(inner, tv);
            let lo_hi = _mm_min_epi32(inner, tv);
            // Take lanes 0..2 from max and lanes 2..4 from min.
            let out_v = _mm_castps_si128(_mm_blend_ps(
                std::arch::x86_64::_mm_castsi128_ps(hi_lo),
                std::arch::x86_64::_mm_castsi128_ps(lo_hi),
                0b1100,
            ));

            let mut out = [0i32; 4];
            _mm_storeu_si128(out.as_mut_ptr().cast(), out_v);
            out
        }
    }

    #[inline(always)]
    unsafe fn sse2_minnum_pd(a: __m128d, b: __m128d) -> __m128d {
        // SAFETY: SSE2 is baseline on x86-64.
        unsafe {
            let m = _mm_min_pd(a, b);
            let b_nan = _mm_cmpunord_pd(b, b);
            _mm_or_pd(_mm_and_pd(b_nan, a), _mm_andnot_pd(b_nan, m))
        }
    }

    #[inline(always)]
    unsafe fn sse2_maxnum_pd(a: __m128d, b: __m128d) -> __m128d {
        // SAFETY: SSE2 is baseline on x86-64.
        unsafe {
            let m = _mm_max_pd(a, b);
            let b_nan = _mm_cmpunord_pd(b, b);
            _mm_or_pd(_mm_and_pd(b_nan, a), _mm_andnot_pd(b_nan, m))
        }
    }

    #[inline(always)]
    pub(super) fn map_bounds(m: &Matrix3, rect: [f64; 4]) -> Option<[f64; 4]> {
        // SAFETY: SSE2 is baseline on all x86-64 CPUs; `m.0` has 9 `f32`
        // elements and `rect` has 4 `f64` elements.
        unsafe {
            let r0 = _mm_loadu_pd(rect.as_ptr());
            let r1 = _mm_loadu_pd(rect.as_ptr().add(2));
            let x = _mm_unpacklo_pd(r0, r1); // [l, r]
            let y = _mm_unpackhi_pd(r0, r1); // [t, b]
            let zero = _mm_setzero_pd();

            let mf0 = _mm_loadu_ps(m.0.as_ptr());
            let m01 = _mm_cvtps_pd(mf0);
            let m23 = _mm_cvtps_pd(_mm_shuffle_ps(mf0, mf0, 0b11_10_11_10));
            let m4 = _mm_set1_pd(f64::from(m.0[4]));
            let m5 = _mm_set1_pd(f64::from(m.0[5]));

            let m0 = _mm_unpacklo_pd(m01, m01);
            let m1 = _mm_unpackhi_pd(m01, m01);
            let m2 = _mm_unpacklo_pd(m23, m23);
            let m3 = _mm_unpackhi_pd(m23, m23);

            let mx0 = _mm_mul_pd(x, m0);
            let my0 = _mm_mul_pd(y, m1);
            let tx_top = _mm_add_pd(_mm_add_pd(mx0, _mm_unpacklo_pd(my0, my0)), m2);
            let tx_bot = _mm_add_pd(_mm_add_pd(mx0, _mm_unpackhi_pd(my0, my0)), m2);

            let mx1 = _mm_mul_pd(x, m3);
            let my1 = _mm_mul_pd(y, m4);
            let ty_top = _mm_add_pd(_mm_add_pd(mx1, _mm_unpacklo_pd(my1, my1)), m5);
            let ty_bot = _mm_add_pd(_mm_add_pd(mx1, _mm_unpackhi_pd(my1, my1)), m5);

            let (tx_top, tx_bot, ty_top, ty_bot, pre_ok) = if super::is_unit_affine_row2(m) {
                let ok_r0 = _mm_cmpeq_pd(_mm_sub_pd(r0, r0), zero);
                    let ok_r1 = _mm_cmpeq_pd(_mm_sub_pd(r1, r1), zero);
                    (tx_top, tx_bot, ty_top, ty_bot, _mm_and_pd(ok_r0, ok_r1))
                } else {
                    let m6 = _mm_set1_pd(f64::from(m.0[6]));
                    let m7 = _mm_set1_pd(f64::from(m.0[7]));
                    let m8 = _mm_set1_pd(f64::from(m.0[8]));
                    let mx2 = _mm_mul_pd(x, m6);
                    let my2 = _mm_mul_pd(y, m7);
                    let w_top = _mm_add_pd(_mm_add_pd(mx2, _mm_unpacklo_pd(my2, my2)), m8);
                    let w_bot = _mm_add_pd(_mm_add_pd(mx2, _mm_unpackhi_pd(my2, my2)), m8);
                    let w_ok = _mm_and_pd(_mm_cmpgt_pd(w_top, zero), _mm_cmpgt_pd(w_bot, zero));
                    if _mm_movemask_pd(w_ok) != 0b11 {
                        return None;
                    }
                    (
                        _mm_div_pd(tx_top, w_top),
                        _mm_div_pd(tx_bot, w_bot),
                        _mm_div_pd(ty_top, w_top),
                        _mm_div_pd(ty_bot, w_bot),
                        w_ok,
                    )
                };

            let tx_min = sse2_minnum_pd(tx_top, tx_bot);
            let tx_max = sse2_maxnum_pd(tx_top, tx_bot);
            let ty_min = sse2_minnum_pd(ty_top, ty_bot);
            let ty_max = sse2_maxnum_pd(ty_top, ty_bot);

            let out_lo = sse2_minnum_pd(
                _mm_unpacklo_pd(tx_min, ty_min),
                _mm_unpackhi_pd(tx_min, ty_min),
            );
            let out_hi = sse2_maxnum_pd(
                _mm_unpacklo_pd(tx_max, ty_max),
                _mm_unpackhi_pd(tx_max, ty_max),
            );

            let ok_lo = _mm_cmpeq_pd(_mm_sub_pd(out_lo, out_lo), zero);
            let ok_hi = _mm_cmpeq_pd(_mm_sub_pd(out_hi, out_hi), zero);
            let all_ok = _mm_and_pd(pre_ok, _mm_and_pd(ok_lo, ok_hi));
            if _mm_movemask_pd(all_ok) != 0b11 {
                return None;
            }
            let mut out = [0.0f64; 4];
            _mm_storeu_pd(out.as_mut_ptr(), out_lo);
            _mm_storeu_pd(out.as_mut_ptr().add(2), out_hi);
            Some(out)
        }
    }

    #[inline(always)]
    pub(super) fn clip_record_eq(a: &ClipRecord, b: &ClipRecord) -> bool {
        let pa = (a as *const ClipRecord).cast::<f32>();
        let pb = (b as *const ClipRecord).cast::<f32>();
        // SAFETY: SSE2 is baseline on x86-64. `ClipRecord` is 112 bytes with
        // 6 `[f32; 4]` at float offsets 0..24 and `[u32; 4]` at float offset 24.
        // `_mm_cmpeq_ps` matches Rust `f32::eq` (`-0.0 == +0.0` true, `NaN == NaN` false).
        unsafe {
            let c0 = _mm_cmpeq_ps(_mm_loadu_ps(pa), _mm_loadu_ps(pb));
            let c1 = _mm_cmpeq_ps(_mm_loadu_ps(pa.add(4)), _mm_loadu_ps(pb.add(4)));
            let c2 = _mm_cmpeq_ps(_mm_loadu_ps(pa.add(8)), _mm_loadu_ps(pb.add(8)));
            let c3 = _mm_cmpeq_ps(_mm_loadu_ps(pa.add(12)), _mm_loadu_ps(pb.add(12)));
            let c4 = _mm_cmpeq_ps(_mm_loadu_ps(pa.add(16)), _mm_loadu_ps(pb.add(16)));
            let c5 = _mm_cmpeq_ps(_mm_loadu_ps(pa.add(20)), _mm_loadu_ps(pb.add(20)));
            let c6 = _mm_cmpeq_epi32(
                _mm_loadu_si128(pa.add(24).cast()),
                _mm_loadu_si128(pb.add(24).cast()),
            );
            let a01 = _mm_and_ps(c0, c1);
            let a23 = _mm_and_ps(c2, c3);
            let a45 = _mm_and_ps(c4, c5);
            let af = _mm_and_ps(_mm_and_ps(a01, a23), a45);
            let all = _mm_and_si128(_mm_castps_si128(af), c6);
            _mm_movemask_epi8(all) == 0xFFFF
        }
    }

    #[inline]
    pub(super) fn clip_records_eq(a: &[ClipRecord], b: &[ClipRecord]) -> bool {
        if a.len() != b.len() {
            return false;
        }
        let mut i = 0;
        let n = a.len();
        while i < n {
            // SAFETY: `i < n == a.len() == b.len()`.
            let (xa, xb) = unsafe { (a.get_unchecked(i), b.get_unchecked(i)) };
            if !clip_record_eq(xa, xb) {
                return false;
            }
            i += 1;
        }
        true
    }

    #[inline(always)]
    pub(super) fn clip_radii_zero(radii_top: &[f32; 4], radii_bottom: &[f32; 4]) -> bool {
        // SAFETY: SSE2 is baseline on x86-64; both inputs have 4 `f32` elements.
        unsafe {
            let z = _mm_setzero_ps();
            let c0 = _mm_cmpeq_ps(_mm_loadu_ps(radii_top.as_ptr()), z);
            let c1 = _mm_cmpeq_ps(_mm_loadu_ps(radii_bottom.as_ptr()), z);
            _mm_movemask_ps(_mm_and_ps(c0, c1)) == 0xF
        }
    }
}

// ============================================================================
// Architecture-dispatched crate-internal entry points
// ============================================================================

/// Maps a scene-space quad `[l, t, r, b]` through an affine `output_from_scene`
/// matrix to target-pixel bounds `(float_bounds, rounded_out_int_bounds)`.
#[inline(always)]
pub(crate) fn scene_quad_to_target(m: &Matrix3, q: [f32; 4]) -> ([f32; 4], [i32; 4]) {
    #[cfg(target_arch = "aarch64")]
    {
        aarch64_impl::scene_quad_to_target(m, q)
    }
    #[cfg(target_arch = "x86_64")]
    {
        if sse41_detect::enabled() {
            // SAFETY: `sse41_detect::enabled()` verified SSE4.1 support.
            unsafe { x86_64_impl::scene_quad_to_target_sse41(m, q) }
        } else {
            scene_quad_to_target_scalar(m, q)
        }
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        scene_quad_to_target_scalar(m, q)
    }
}

/// Target-pixel rectangle strictly covered by an axis-aligned scene-space rect
/// (`ceil` inside left/top, `floor` inside right/bottom), clamped to `target`.
#[inline(always)]
pub(crate) fn scene_rect_inner_cover(m: &Matrix3, r: [f32; 4], target: [i32; 4]) -> [i32; 4] {
    #[cfg(target_arch = "aarch64")]
    {
        aarch64_impl::scene_rect_inner_cover(m, r, target)
    }
    #[cfg(target_arch = "x86_64")]
    {
        if sse41_detect::enabled() {
            // SAFETY: `sse41_detect::enabled()` verified SSE4.1 support.
            unsafe { x86_64_impl::scene_rect_inner_cover_sse41(m, r, target) }
        } else {
            scene_rect_inner_cover_scalar(m, r, target)
        }
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        scene_rect_inner_cover_scalar(m, r, target)
    }
}

/// The bounds of `rect` (left, top, right, bottom) mapped through `m`; `None`
/// when a corner lands behind the eye or at infinity.
#[inline(always)]
pub(crate) fn map_bounds(m: &Matrix3, rect: [f64; 4]) -> Option<[f64; 4]> {
    #[cfg(target_arch = "aarch64")]
    {
        aarch64_impl::map_bounds(m, rect)
    }
    #[cfg(target_arch = "x86_64")]
    {
        x86_64_impl::map_bounds(m, rect)
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        map_bounds_scalar(m, rect)
    }
}

/// Exact IEEE-754 SIMD equality for a single 112-byte `ClipRecord`.
#[inline(always)]
pub(crate) fn clip_record_eq(a: &ClipRecord, b: &ClipRecord) -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        aarch64_impl::clip_record_eq(a, b)
    }
    #[cfg(target_arch = "x86_64")]
    {
        x86_64_impl::clip_record_eq(a, b)
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        clip_record_eq_scalar(a, b)
    }
}

/// Exact IEEE-754 SIMD equality for two `&[ClipRecord]` slices.
#[inline]
pub(crate) fn clip_records_eq(a: &[ClipRecord], b: &[ClipRecord]) -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        aarch64_impl::clip_records_eq(a, b)
    }
    #[cfg(target_arch = "x86_64")]
    {
        x86_64_impl::clip_records_eq(a, b)
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        clip_records_eq_scalar(a, b)
    }
}

/// Exact IEEE-754 SIMD zero check for rounded-rectangle clip radii (`-0.0 == 0.0`).
#[inline(always)]
pub(crate) fn clip_radii_zero(radii_top: &[f32; 4], radii_bottom: &[f32; 4]) -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        aarch64_impl::clip_radii_zero(radii_top, radii_bottom)
    }
    #[cfg(target_arch = "x86_64")]
    {
        x86_64_impl::clip_radii_zero(radii_top, radii_bottom)
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        clip_radii_zero_scalar(radii_top, radii_bottom)
    }
}

/// Fast axis-aligned scene-space extraction for `ClipRecord`, with a zero-division
/// exact bitwise identity fast path for the common `[1,0,0,0] / [0,1,0,0] / [0,0,1,0]`
/// clip transform.
#[inline(always)]
pub(crate) fn clip_axis_aligned_scene_space(cl: &ClipRecord) -> Option<([f32; 4], f32, f32)> {
    const ONE_BITS: u32 = 1.0f32.to_bits();
    // Exact bitwise identity check: avoids 8 scalar FP comparisons, 2 `fdiv`s,
    // 4 `fsub`s, and 4 `fmul`s on every direct-slice clip while preserving
    // identical IEEE-754 bits (including `-0.0`, `NaN`, `Inf` in `cl.rect`).
    let diff = (cl.m0[0].to_bits() ^ ONE_BITS)
        | cl.m0[1].to_bits()
        | cl.m0[2].to_bits()
        | cl.m0[3].to_bits()
        | cl.m1[0].to_bits()
        | (cl.m1[1].to_bits() ^ ONE_BITS)
        | cl.m1[2].to_bits()
        | cl.m1[3].to_bits()
        | cl.m2[0].to_bits()
        | cl.m2[1].to_bits()
        | (cl.m2[2].to_bits() ^ ONE_BITS)
        | cl.m2[3].to_bits();
    if diff == 0 {
        return Some((cl.rect, 1.0, 1.0));
    }
    clip_axis_aligned_scene_space_slow(cl)
}

#[inline]
fn clip_axis_aligned_scene_space_slow(cl: &ClipRecord) -> Option<([f32; 4], f32, f32)> {
    if cl.m2 != [0.0, 0.0, 1.0, 0.0]
        || cl.m0[1] != 0.0
        || cl.m1[0] != 0.0
        || cl.m0[0] <= 0.0
        || cl.m1[1] <= 0.0
    {
        return None;
    }
    let inv_sx = 1.0 / cl.m0[0];
    let inv_sy = 1.0 / cl.m1[1];
    let sr = [
        (cl.rect[0] - cl.m0[2]) * inv_sx,
        (cl.rect[1] - cl.m1[2]) * inv_sy,
        (cl.rect[2] - cl.m0[2]) * inv_sx,
        (cl.rect[3] - cl.m1[2]) * inv_sy,
    ];
    Some((sr, inv_sx, inv_sy))
}

// ============================================================================
// Hidden benchmark harness surface for `examples/bench_quad_clip.rs`
// ============================================================================

#[doc(hidden)]
pub mod bench {
    use denial_flutter_engine::scene::Matrix3;

    use crate::record::{ClipRecord, ClipSpan, intern_clip_records};

    use super::{
        clip_records_eq, clip_records_eq_scalar, map_bounds, map_bounds_scalar,
        scene_quad_to_target, scene_quad_to_target_scalar, scene_rect_inner_cover,
        scene_rect_inner_cover_scalar,
    };

    /// Transparent wrapper around `ClipRecord` for standalone benchmarks.
    #[repr(transparent)]
    #[derive(Clone, Copy, Debug)]
    pub struct BenchClipRecord(pub(crate) ClipRecord);

    /// Transparent wrapper around `ClipSpan` for standalone benchmarks.
    #[repr(transparent)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct BenchClipSpan(pub(crate) ClipSpan);

    impl BenchClipRecord {
        pub fn rect(rect: [f32; 4]) -> Self {
            Self(ClipRecord::rect(rect))
        }

        pub fn rrect(rect: [f32; 4], radii_top: [f32; 4], radii_bottom: [f32; 4]) -> Self {
            Self(ClipRecord::rrect(rect, radii_top, radii_bottom))
        }

        pub fn path_clip_fill(rect: [f32; 4], first: u32, count: u32, even_odd: bool) -> Self {
            Self(ClipRecord::path_clip_fill(rect, first, count, even_odd))
        }

        pub fn set_path_field(&mut self, idx: usize, val: u32) {
            self.0.path[idx] = val;
        }

        pub fn set_f32_field(&mut self, idx: usize, val: f32) {
            match idx {
                0..=3 => self.0.m0[idx] = val,
                4..=7 => self.0.m1[idx - 4] = val,
                8..=11 => self.0.m2[idx - 8] = val,
                12..=15 => self.0.rect[idx - 12] = val,
                16..=19 => self.0.radii_top[idx - 16] = val,
                20..=23 => self.0.radii_bottom[idx - 20] = val,
                _ => panic!("f32 field index out of range"),
            }
        }
    }

    #[inline(always)]
    fn as_records(slice: &[BenchClipRecord]) -> &[ClipRecord] {
        // SAFETY: `BenchClipRecord` is `#[repr(transparent)]` over `ClipRecord`.
        unsafe { std::slice::from_raw_parts(slice.as_ptr().cast::<ClipRecord>(), slice.len()) }
    }

    #[inline(never)]
    pub fn simd_scene_quad_to_target(m: &[f32; 9], q: [f32; 4]) -> ([f32; 4], [i32; 4]) {
        scene_quad_to_target(&Matrix3(*m), q)
    }

    #[inline(never)]
    pub fn scalar_scene_quad_to_target(m: &[f32; 9], q: [f32; 4]) -> ([f32; 4], [i32; 4]) {
        scene_quad_to_target_scalar(&Matrix3(*m), q)
    }

    #[inline(never)]
    pub fn simd_scene_rect_inner_cover(m: &[f32; 9], r: [f32; 4], target: [i32; 4]) -> [i32; 4] {
        scene_rect_inner_cover(&Matrix3(*m), r, target)
    }

    #[inline(never)]
    pub fn scalar_scene_rect_inner_cover(m: &[f32; 9], r: [f32; 4], target: [i32; 4]) -> [i32; 4] {
        scene_rect_inner_cover_scalar(&Matrix3(*m), r, target)
    }

    #[inline(never)]
    pub fn simd_map_bounds(m: &[f32; 9], rect: [f64; 4]) -> Option<[f64; 4]> {
        map_bounds(&Matrix3(*m), rect)
    }

    #[inline(never)]
    pub fn scalar_map_bounds(m: &[f32; 9], rect: [f64; 4]) -> Option<[f64; 4]> {
        map_bounds_scalar(&Matrix3(*m), rect)
    }

    #[inline(never)]
    pub fn simd_clip_records_eq(a: &[BenchClipRecord], b: &[BenchClipRecord]) -> bool {
        clip_records_eq(as_records(a), as_records(b))
    }

    #[inline(never)]
    pub fn scalar_clip_records_eq(a: &[BenchClipRecord], b: &[BenchClipRecord]) -> bool {
        clip_records_eq_scalar(as_records(a), as_records(b))
    }

    /// Runs `intern_clip_records` with a preallocated `Vec<ClipRecord>` so
    /// allocator time is excluded from the microbenchmark.
    pub struct InternArena {
        buf: Vec<ClipRecord>,
    }

    impl InternArena {
        pub fn with_capacity(cap: usize) -> Self {
            Self {
                buf: Vec::with_capacity(cap),
            }
        }

        #[inline(never)]
        pub fn run_simd(&mut self, stacks: &[Vec<BenchClipRecord>], indices: &[usize]) -> usize {
            self.buf.clear();
            let mut last = ClipSpan::default();
            let mut reused = 0usize;
            for &idx in indices {
                let clips = as_records(&stacks[idx]);
                let prev_len = self.buf.len();
                let span = intern_clip_records(clips, last, &mut self.buf);
                if self.buf.len() == prev_len && !clips.is_empty() {
                    reused += 1;
                }
                if !span.is_empty() {
                    last = span;
                }
            }
            reused ^ (self.buf.len() << 16)
        }

        #[inline(never)]
        pub fn run_scalar(&mut self, stacks: &[Vec<BenchClipRecord>], indices: &[usize]) -> usize {
            self.buf.clear();
            let mut last = ClipSpan::default();
            let mut reused = 0usize;
            for &idx in indices {
                let clips = as_records(&stacks[idx]);
                if clips.is_empty() {
                    continue;
                }
                let previous = last.first as usize..(last.first + last.count) as usize;
                let span = if last.count as usize == clips.len()
                    && self
                        .buf
                        .get(previous)
                        .is_some_and(|prev| clip_records_eq_scalar(prev, clips))
                {
                    reused += 1;
                    last
                } else {
                    let first = self.buf.len() as u32;
                    self.buf.extend_from_slice(clips);
                    ClipSpan {
                        first,
                        count: clips.len() as u32,
                    }
                };
                if !span.is_empty() {
                    last = span;
                }
            }
            reused ^ (self.buf.len() << 16)
        }
    }
}

// ============================================================================
// Exhaustive unit tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_f32_eq_exact(got: f32, exp: f32, ctx: &str) {
        if exp.is_nan() {
            assert!(got.is_nan(), "{ctx}: expected NaN, got {got}");
        } else if exp == 0.0 {
            assert_eq!(got, 0.0, "{ctx}: expected zero, got {got}");
            #[cfg(target_arch = "aarch64")]
            assert_eq!(
                got.to_bits(),
                exp.to_bits(),
                "{ctx}: signed zero mismatch got={got:?} exp={exp:?}"
            );
        } else {
            assert_eq!(
                got.to_bits(),
                exp.to_bits(),
                "{ctx}: bit mismatch got={got} ({:#010x}) exp={exp} ({:#010x})",
                got.to_bits(),
                exp.to_bits()
            );
        }
    }

    fn assert_f64_eq_exact(got: f64, exp: f64, ctx: &str) {
        if exp.is_nan() {
            assert!(got.is_nan(), "{ctx}: expected NaN, got {got}");
        } else if exp == 0.0 {
            assert_eq!(got, 0.0, "{ctx}: expected zero, got {got}");
            #[cfg(target_arch = "aarch64")]
            assert_eq!(
                got.to_bits(),
                exp.to_bits(),
                "{ctx}: signed zero mismatch got={got:?} exp={exp:?}"
            );
        } else {
            assert_eq!(
                got.to_bits(),
                exp.to_bits(),
                "{ctx}: bit mismatch got={got} ({:#018x}) exp={exp} ({:#018x})",
                got.to_bits(),
                exp.to_bits()
            );
        }
    }

    fn test_matrices() -> Vec<(&'static str, Matrix3)> {
        let rot = |deg: f32, tx: f32, ty: f32, sx: f32, sy: f32| {
            let rad = deg.to_radians();
            let (s, c) = rad.sin_cos();
            Matrix3([c * sx, -s * sy, tx, s * sx, c * sy, ty, 0.0, 0.0, 1.0])
        };
        vec![
            ("identity", Matrix3::IDENTITY),
            (
                "translate",
                Matrix3([1.0, 0.0, 13.25, 0.0, 1.0, -47.75, 0.0, 0.0, 1.0]),
            ),
            (
                "scale",
                Matrix3([2.625, 0.0, 0.5, 0.0, 2.625, -0.5, 0.0, 0.0, 1.0]),
            ),
            (
                "flip_x",
                Matrix3([-1.0, 0.0, 1080.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
            ),
            (
                "flip_xy",
                Matrix3([-2.0, 0.0, 500.0, 0.0, -3.0, 900.0, 0.0, 0.0, 1.0]),
            ),
            (
                "rot90",
                Matrix3([0.0, -1.0, 1080.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0]),
            ),
            (
                "rot180",
                Matrix3([-1.0, 0.0, 1080.0, 0.0, -1.0, 2400.0, 0.0, 0.0, 1.0]),
            ),
            (
                "rot270",
                Matrix3([0.0, 1.0, 0.0, -1.0, 0.0, 2400.0, 0.0, 0.0, 1.0]),
            ),
            ("rot17", rot(17.0, 120.3, 45.7, 1.5, 1.25)),
            ("rot45", rot(45.0, -10.5, 20.25, 2.0, 2.0)),
            ("rot133", rot(133.0, 540.0, 1200.0, 0.75, 1.33)),
            (
                "shear",
                Matrix3([1.2, 0.35, -17.1, -0.42, 0.88, 91.4, 0.0, 0.0, 1.0]),
            ),
            (
                "zero",
                Matrix3([0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0]),
            ),
            (
                "neg_zero",
                Matrix3([-0.0, -0.0, -0.0, -0.0, -0.0, -0.0, 0.0, 0.0, 1.0]),
            ),
            (
                "huge_scale",
                Matrix3([1e12, 0.0, 0.0, 0.0, -1e12, 0.0, 0.0, 0.0, 1.0]),
            ),
        ]
    }

    fn test_quads() -> Vec<[f32; 4]> {
        vec![
            [0.0, 0.0, 100.0, 200.0],
            [-0.0, -0.0, 0.0, 0.0],
            [-0.0001, 0.0001, 0.0001, -0.0001],
            [-10.25, -20.75, 30.125, 40.875],
            [100.0, 200.0, 10.0, 20.0], // inverted
            [10.0, 10.0, 10.0, 10.0],   // empty point
            [-1e12, -1e12, 1e12, 1e12],
            [2147483520.0, -2147483648.0, 2147483648.0, -2147483904.0],
            [-f32::MAX * 0.5, -f32::MAX * 0.5, f32::MAX * 0.5, f32::MAX * 0.5],
            [f32::NEG_INFINITY, -1.0, f32::INFINITY, 1.0],
            [f32::NAN, 1.0, 2.0, 3.0],
            [1.0, f32::NAN, 2.0, 3.0],
            [1.0, 2.0, f32::NAN, 3.0],
            [1.0, 2.0, 3.0, f32::NAN],
            [f32::NAN, f32::NAN, f32::NAN, f32::NAN],
            [f32::MIN_POSITIVE, -f32::MIN_POSITIVE, 1e-40, -1e-40],
        ]
    }

    #[test]
    fn scene_quad_to_target_matches_scalar_exhaustively() {
        for (name, m) in test_matrices() {
            for q in test_quads() {
                let (got_bf, got_bi) = scene_quad_to_target(&m, q);
                let (exp_bf, exp_bi) = scene_quad_to_target_scalar(&m, q);
                for i in 0..4 {
                    assert_f32_eq_exact(
                        got_bf[i],
                        exp_bf[i],
                        &format!("scene_quad_to_target bf[{i}] m={name} q={q:?}"),
                    );
                }
                assert_eq!(
                    got_bi, exp_bi,
                    "scene_quad_to_target bi mismatch m={name} q={q:?}"
                );
            }
        }
        // Matrix with NaN / Inf entries.
        let bad_mats = [
            Matrix3([f32::NAN, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
            Matrix3([f32::INFINITY, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
            Matrix3([1.0, 0.0, f32::NEG_INFINITY, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
        ];
        for m in bad_mats {
            for q in [[0.0, 0.0, 10.0, 10.0], [-5.5, 2.3, 4.1, 8.9]] {
                let (got_bf, got_bi) = scene_quad_to_target(&m, q);
                let (exp_bf, exp_bi) = scene_quad_to_target_scalar(&m, q);
                for i in 0..4 {
                    assert_f32_eq_exact(got_bf[i], exp_bf[i], "bad_mat bf");
                }
                assert_eq!(got_bi, exp_bi, "bad_mat bi");
            }
        }
    }

    #[test]
    fn scene_rect_inner_cover_matches_scalar_exhaustively() {
        let targets = [
            [0, 0, 1080, 2400],
            [10, 20, 100, 200],
            [-500, -500, 500, 500],
            [i32::MIN, i32::MIN, i32::MAX, i32::MAX],
        ];
        for (name, m) in test_matrices() {
            for q in test_quads() {
                for target in targets {
                    let got = scene_rect_inner_cover(&m, q, target);
                    let exp = scene_rect_inner_cover_scalar(&m, q, target);
                    assert_eq!(
                        got, exp,
                        "scene_rect_inner_cover mismatch m={name} q={q:?} target={target:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn map_bounds_matches_scalar_affine_and_projective() {
        let mut mats = test_matrices();
        mats.extend([
            (
                "proj_valid",
                Matrix3([1.0, 0.0, 10.0, 0.0, 1.0, 20.0, 0.0005, -0.0002, 1.2]),
            ),
            (
                "proj_scale_w",
                Matrix3([2.0, 0.1, 5.0, -0.1, 2.0, 3.0, 0.0, 0.0, 2.5]),
            ),
            (
                "proj_behind_eye",
                Matrix3([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.05, 0.0, -1.0]),
            ),
            (
                "proj_zero_w",
                Matrix3([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0]),
            ),
            (
                "proj_nan_w",
                Matrix3([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, f32::NAN]),
            ),
            (
                "affine_inf_m0",
                Matrix3([f32::INFINITY, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
            ),
            (
                "affine_nan_m2",
                Matrix3([1.0, 0.0, f32::NAN, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
            ),
            (
                "affine_zero_tx",
                Matrix3([0.0, 0.0, 5.0, 0.0, 0.0, 5.0, 0.0, 0.0, 1.0]),
            ),
        ]);

        let rects: [[f64; 4]; 12] = [
            [0.0, 0.0, 100.0, 200.0],
            [-0.0, -0.0, 0.0, 0.0],
            [-12.345, -67.89, 123.456, 789.012],
            [100.0, 200.0, 10.0, 20.0],
            [-1e12, -1e12, 1e12, 1e12],
            [0.0, 0.0, f64::INFINITY, 10.0],
            [f64::NEG_INFINITY, 0.0, 10.0, 10.0],
            [f64::NAN, 0.0, 10.0, 10.0],
            [0.0, 0.0, 10.0, f64::NAN],
            [1e308, 0.0, 1e308, 10.0],
            [-0.0001, 0.0001, 0.0001, -0.0001],
            [50.0, 50.0, 50.0, 50.0],
        ];

        for (name, m) in mats {
            for r in rects {
                let got = map_bounds(&m, r);
                let exp = map_bounds_scalar(&m, r);
                match (got, exp) {
                    (None, None) => {}
                    (Some(g), Some(e)) => {
                        for i in 0..4 {
                            assert_f64_eq_exact(
                                g[i],
                                e[i],
                                &format!("map_bounds[{i}] m={name} r={r:?}"),
                            );
                        }
                    }
                    _ => panic!("map_bounds Option mismatch m={name} r={r:?} got={got:?} exp={exp:?}"),
                }
            }
        }
    }

    fn sample_clip(seed: u32) -> ClipRecord {
        let f = |k: u32| ((seed.wrapping_mul(17).wrapping_add(k)) as f32) * 0.375 - 12.5;
        ClipRecord {
            m0: [f(0), f(1), f(2), f(3)],
            m1: [f(4), f(5), f(6), f(7)],
            m2: [f(8), f(9), f(10), f(11)],
            rect: [f(12), f(13), f(14), f(15)],
            radii_top: [f(16), f(17), f(18), f(19)],
            radii_bottom: [f(20), f(21), f(22), f(23)],
            path: [seed, seed ^ 0x5555, seed & 1, (seed >> 1) & 1],
        }
    }

    fn set_clip_f32(c: &mut ClipRecord, idx: usize, val: f32) {
        match idx {
            0..=3 => c.m0[idx] = val,
            4..=7 => c.m1[idx - 4] = val,
            8..=11 => c.m2[idx - 8] = val,
            12..=15 => c.rect[idx - 12] = val,
            16..=19 => c.radii_top[idx - 16] = val,
            20..=23 => c.radii_bottom[idx - 20] = val,
            _ => unreachable!(),
        }
    }

    fn get_clip_f32(c: &ClipRecord, idx: usize) -> f32 {
        match idx {
            0..=3 => c.m0[idx],
            4..=7 => c.m1[idx - 4],
            8..=11 => c.m2[idx - 8],
            12..=15 => c.rect[idx - 12],
            16..=19 => c.radii_top[idx - 16],
            20..=23 => c.radii_bottom[idx - 20],
            _ => unreachable!(),
        }
    }

    #[test]
    fn clip_records_eq_every_field_signed_zero_and_nan() {
        let base = sample_clip(7);
        assert!(clip_record_eq(&base, &base));
        assert!(clip_records_eq(&[base], &[base]));

        // Single-bit difference in every one of the 24 f32 fields.
        for field in 0..24 {
            let mut mutated = base;
            let orig = get_clip_f32(&mutated, field);
            set_clip_f32(&mut mutated, field, f32::from_bits(orig.to_bits() ^ 1));
            assert!(!clip_record_eq(&base, &mutated), "f32 field {field} diff missed");
            assert!(!clip_records_eq(&[base], &[mutated]), "slice f32 field {field} diff missed");
            assert_eq!(
                clip_record_eq(&base, &mutated),
                clip_record_eq_scalar(&base, &mutated)
            );
        }

        // Single-bit difference in every one of the 4 u32 path fields (fields 24..28).
        for bit_field in 0..4 {
            let mut mutated = base;
            mutated.path[bit_field] ^= 1;
            assert!(!clip_record_eq(&base, &mutated), "u32 field {bit_field} diff missed");
            assert!(!clip_records_eq(&[base], &[mutated]), "slice u32 field {bit_field} diff missed");
        }

        // -0.0 == +0.0 MUST return true in every one of the 24 f32 fields.
        for field in 0..24 {
            let mut a = base;
            let mut b = base;
            set_clip_f32(&mut a, field, 0.0);
            set_clip_f32(&mut b, field, -0.0);
            assert!(clip_record_eq(&a, &b), "-0.0 == +0.0 failed at f32 field {field}");
            assert!(clip_records_eq(&[a], &[b]), "slice -0.0 == +0.0 failed at f32 field {field}");
            assert_eq!(clip_record_eq(&a, &b), clip_record_eq_scalar(&a, &b));
        }

        // NaN == NaN MUST return false in every one of the 24 f32 fields (even same ptr!).
        for field in 0..24 {
            let mut a = base;
            set_clip_f32(&mut a, field, f32::NAN);
            assert!(!clip_record_eq(&a, &a), "NaN == NaN must be false at f32 field {field}");
            assert!(
                !clip_records_eq(&[a], &[a]),
                "slice NaN == NaN must be false at f32 field {field}"
            );
            assert_eq!(clip_record_eq(&a, &a), clip_record_eq_scalar(&a, &a));
        }

        // Multi-record slices: len 0, 1, 2, 4, 8, 16, mismatch at every position.
        for len in [0usize, 1, 2, 4, 8, 16] {
            let a: Vec<ClipRecord> = (0..len).map(|i| sample_clip(i as u32 + 1)).collect();
            let b = a.clone();
            assert!(clip_records_eq(&a, &b));
            assert_eq!(clip_records_eq(&a, &b), clip_records_eq_scalar(&a, &b));
            if len > 0 {
                assert!(!clip_records_eq(&a, &b[..len - 1]));
                for pos in 0..len {
                    let mut c = b.clone();
                    c[pos].path[3] ^= 1;
                    assert!(!clip_records_eq(&a, &c));
                    assert_eq!(clip_records_eq(&a, &c), clip_records_eq_scalar(&a, &c));

                    let mut d = b.clone();
                    d[pos].radii_bottom[3] = f32::NAN;
                    assert!(!clip_records_eq(&d, &d));
                }
            }
        }
    }

    #[test]
    fn clip_radii_zero_and_axis_aligned_match_scalar() {
        let zero = [0.0f32; 4];
        let neg_zero = [-0.0f32; 4];
        assert!(clip_radii_zero(&zero, &zero));
        assert!(clip_radii_zero(&neg_zero, &zero));
        assert!(clip_radii_zero(&zero, &neg_zero));
        for lane in 0..4 {
            let mut a = zero;
            a[lane] = 1e-6;
            assert!(!clip_radii_zero(&a, &zero));
            assert!(!clip_radii_zero(&zero, &a));
            a[lane] = f32::NAN;
            assert!(!clip_radii_zero(&a, &zero));
            assert!(!clip_radii_zero(&zero, &a));
        }

        let cases = [
            ClipRecord::rect([10.0, 20.0, 300.0, 400.0]),
            ClipRecord::rect([-0.0, 0.0, f32::NAN, f32::INFINITY]),
            ClipRecord {
                m0: [2.0, 0.0, 10.0, 0.0],
                m1: [0.0, 3.0, -20.0, 0.0],
                m2: [0.0, 0.0, 1.0, 0.0],
                rect: [10.0, 20.0, 100.0, 200.0],
                ..ClipRecord::default()
            },
            ClipRecord {
                m0: [1.0, -0.0, -0.0, 0.0],
                m1: [0.0, 1.0, 0.0, 0.0],
                m2: [0.0, 0.0, 1.0, 0.0],
                rect: [-0.0, -0.0, 10.0, 20.0],
                ..ClipRecord::default()
            },
            ClipRecord {
                m0: [0.0, 1.0, 0.0, 0.0],
                m1: [-1.0, 0.0, 0.0, 0.0],
                m2: [0.0, 0.0, 1.0, 0.0],
                rect: [0.0, 0.0, 10.0, 10.0],
                ..ClipRecord::default()
            },
            ClipRecord {
                m0: [-1.0, 0.0, 0.0, 0.0],
                m1: [0.0, 1.0, 0.0, 0.0],
                m2: [0.0, 0.0, 1.0, 0.0],
                rect: [0.0, 0.0, 10.0, 10.0],
                ..ClipRecord::default()
            },
        ];
        for cl in cases {
            let got = clip_axis_aligned_scene_space(&cl);
            let exp = clip_axis_aligned_scene_space_scalar(&cl);
            match (got, exp) {
                (None, None) => {}
                (Some((gr, gx, gy)), Some((er, ex, ey))) => {
                    for i in 0..4 {
                        assert_f32_eq_exact(gr[i], er[i], "axis_aligned sr");
                    }
                    assert_f32_eq_exact(gx, ex, "axis_aligned inv_sx");
                    assert_f32_eq_exact(gy, ey, "axis_aligned inv_sy");
                }
                _ => panic!("axis_aligned Option mismatch got={got:?} exp={exp:?}"),
            }
        }
    }

    #[test]
    fn intern_clip_records_reuses_signed_zero_and_splits_nan() {
        use crate::record::{ClipSpan, intern_clip_records};

        let mut records = Vec::new();
        let c_pos = ClipRecord::rect([0.0, 0.0, 100.0, 200.0]);
        let mut c_neg = c_pos;
        c_neg.rect[0] = -0.0;
        let mut c_nan = c_pos;
        c_nan.rect[1] = f32::NAN;

        let s0 = intern_clip_records(&[c_pos], ClipSpan::default(), &mut records);
        assert_eq!(s0, ClipSpan { first: 0, count: 1 });
        // -0.0 == +0.0 reuses the previous span.
        let s1 = intern_clip_records(&[c_neg], s0, &mut records);
        assert_eq!(s1, s0);
        assert_eq!(records.len(), 1);
        // NaN != NaN MUST NOT reuse a span containing NaN.
        let s2 = intern_clip_records(&[c_nan], s1, &mut records);
        assert_eq!(s2, ClipSpan { first: 1, count: 1 });
        let s3 = intern_clip_records(&[c_nan], s2, &mut records);
        assert_eq!(s3, ClipSpan { first: 2, count: 1 });
        assert_eq!(records.len(), 3);
    }
}
