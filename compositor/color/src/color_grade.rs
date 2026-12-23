//! The tuning editor's grade, baked over a target's base look into the one
//! 3D LUT the renderer already applies. Both work on the scene's encoded
//! values: sRGB primaries, gamma 2.2, SDR white at 1.
//!
//! The grade runs in the order a display's CRTC color stages run, so that a
//! grade without vibrance can be shown by them instead of a table, and look
//! the same: vibrance (a table only), then one 3x3 matrix on the encoded
//! values (white balance, exposure, saturation: the CTM), each result
//! clamped to 0..1, then one curve per channel (contrast, lift, gamma,
//! gain: the gamma LUT).
// Only the Flutter compositor reads displays and applies looks.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use super::output_color::Lut;

/// Zero everywhere is the identity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct Grade {
    /// Stops.
    pub exposure: f32,
    /// Log2 of the slope at middle grey; the ends stay put.
    pub contrast: f32,
    /// Added to a saturation factor of one.
    pub saturation: f32,
    /// Saturation that favours dull colors over vivid ones.
    pub vibrance: f32,
    /// Warmer above zero, cooler below.
    pub temperature: f32,
    /// Magenta above zero, green below.
    pub tint: f32,
    /// Shadows: added per channel, fading out towards white.
    pub lift: [f32; 3],
    /// Midtones: log2 of the inverse power per channel.
    pub gamma: [f32; 3],
    /// Highlights: log2 of the multiplier per channel.
    pub gain: [f32; 3],
}

/// Each control's range; the editor's sliders span the same.
const EXPOSURE: f32 = 3.0;
const CONTRAST: f32 = 1.5;
const LIFT: f32 = 0.25;
const GAMMA_GAIN: f32 = 1.5;

/// The size a grade without a base look bakes at.
const GRADE_LUT_SIZE: usize = 33;

/// Middle grey, encoded: the contrast pivot.
const PIVOT: f32 = 0.458_7;

/// Rec. 709 luminance weights: saturation turns around this.
const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

impl Grade {
    pub fn is_neutral(&self) -> bool {
        *self == Self::default()
    }

    pub fn validate(&self) -> Result<(), String> {
        let scalars = [
            ("exposure", self.exposure, EXPOSURE),
            ("contrast", self.contrast, CONTRAST),
            ("saturation", self.saturation, 1.0),
            ("vibrance", self.vibrance, 1.0),
            ("temperature", self.temperature, 1.0),
            ("tint", self.tint, 1.0),
        ];
        let channels = [
            ("lift", self.lift, LIFT),
            ("gamma", self.gamma, GAMMA_GAIN),
            ("gain", self.gain, GAMMA_GAIN),
        ];
        let values = scalars.into_iter().chain(
            channels
                .into_iter()
                .flat_map(|(name, rgb, range)| rgb.map(|value| (name, value, range))),
        );
        for (name, value, range) in values {
            if !value.is_finite() || value.abs() > range {
                return Err(format!("{name} {value} is outside -{range}..={range}"));
            }
        }
        Ok(())
    }

    /// Whether only a 3D table can show this grade: vibrance weighs each
    /// color by its own chroma, which no matrix or per-channel curve does.
    pub fn needs_table(&self) -> bool {
        self.vibrance != 0.0
    }

    /// Whether the matrix stage is the identity: no white balance,
    /// exposure or saturation.
    pub fn matrix_is_identity(&self) -> bool {
        [self.exposure, self.temperature, self.tint, self.saturation] == [0.0; 4]
    }

    /// Whether the curve stage is the identity: no contrast, lift, gamma or
    /// gain.
    pub fn curves_are_identity(&self) -> bool {
        self.contrast == 0.0 && [self.lift, self.gamma, self.gain] == [[0.0; 3]; 3]
    }

    /// The matrix stage, row-major (`out[r] = Σ m[3r + c] · in[c]`) on
    /// encoded values: white balance and exposure scale each channel, then
    /// saturation turns around luminance.
    pub fn matrix(&self) -> [f32; 9] {
        let balance = white_balance(self.temperature, self.tint);
        let scale = self.exposure.exp2();
        // A gain on light is the same gain to the 1/2.2 on encoded values.
        let channel = balance.map(|gain| (gain * scale).powf(1.0 / 2.2));
        let saturation = 1.0 + self.saturation;
        let mut matrix = [0.0; 9];
        for row in 0..3 {
            for column in 0..3 {
                let identity = if row == column { saturation } else { 0.0 };
                matrix[row * 3 + column] =
                    (identity + (1.0 - saturation) * LUMA[column]) * channel[column];
            }
        }
        matrix
    }

    /// The curve stage: one curve per channel over encoded values in 0..1.
    pub fn curves(&self) -> Curves {
        Curves {
            slope: self.contrast.exp2(),
            lift: self.lift,
            gain: self.gain.map(f32::exp2),
            power: self.gamma.map(|gamma| (-gamma).exp2()),
        }
    }

    /// The grade's constants, worked out once per bake.
    fn prepared(&self) -> Prepared {
        let curves = self.curves();
        Prepared {
            vibrance: self.vibrance,
            matrix: self.matrix(),
            matrix_is_identity: self.matrix_is_identity(),
            curves,
            curves_are_identity: self.curves_are_identity(),
            has_contrast: curves.slope != 1.0,
            has_lift: curves.lift.map(|v| v != 0.0),
            has_gain: curves.gain.map(|v| v != 1.0),
            has_power: curves.power.map(|v| v != 1.0),
        }
    }
}

/// The grade's per-channel curves: contrast around middle grey, then lift,
/// gain and gamma.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Curves {
    slope: f32,
    lift: [f32; 3],
    gain: [f32; 3],
    power: [f32; 3],
}

impl Curves {
    /// `channel`'s curve at the encoded value `v`, both in 0..1.
    #[inline]
    pub fn apply(&self, channel: usize, v: f32) -> f32 {
        let mut v = v.clamp(0.0, 1.0);
        if self.slope != 1.0 {
            v = contrast_curve(v, self.slope);
        }
        let lift = self.lift[channel];
        if lift != 0.0 {
            v += lift * (1.0 - v);
        }
        let gain = self.gain[channel];
        if gain != 1.0 {
            v *= gain;
        }
        v = v.max(0.0);
        let power = self.power[channel];
        if power != 1.0 {
            v = v.powf(power);
        }
        v.min(1.0)
    }
}

#[derive(Clone, Copy)]
struct Prepared {
    vibrance: f32,
    matrix: [f32; 9],
    matrix_is_identity: bool,
    curves: Curves,
    curves_are_identity: bool,
    has_contrast: bool,
    has_lift: [bool; 3],
    has_gain: [bool; 3],
    has_power: [bool; 3],
}

impl Prepared {
    /// One encoded color through the grade.
    #[inline]
    fn apply(&self, encoded: [f32; 3]) -> [f32; 3] {
        // Vibrance acts on light around its luminance, more on dull colors.
        let encoded = if self.vibrance == 0.0 {
            encoded.map(|v| v.clamp(0.0, 1.0))
        } else {
            let light = encoded.map(|v| v.max(0.0).powf(2.2));
            let luma = LUMA[0] * light[0] + LUMA[1] * light[1] + LUMA[2] * light[2];
            let high = light[0].max(light[1]).max(light[2]);
            let low = light[0].min(light[1]).min(light[2]);
            let chroma = if high > 0.0 { (high - low) / high } else { 0.0 };
            let factor = (1.0 + self.vibrance * (1.0 - chroma)).max(0.0);
            light.map(|v| (luma + (v - luma) * factor).max(0.0).powf(1.0 / 2.2).min(1.0))
        };
        let mixed = if self.matrix_is_identity {
            encoded
        } else {
            let m = &self.matrix;
            [
                (m[0] * encoded[0] + m[1] * encoded[1] + m[2] * encoded[2]).clamp(0.0, 1.0),
                (m[3] * encoded[0] + m[4] * encoded[1] + m[5] * encoded[2]).clamp(0.0, 1.0),
                (m[6] * encoded[0] + m[7] * encoded[1] + m[8] * encoded[2]).clamp(0.0, 1.0),
            ]
        };
        if self.curves_are_identity {
            mixed
        } else {
            [
                self.curves.apply(0, mixed[0]),
                self.curves.apply(1, mixed[1]),
                self.curves.apply(2, mixed[2]),
            ]
        }
    }
}

/// Channel gains that move white along warm-cool and green-magenta while
/// keeping its luminance.
fn white_balance(temperature: f32, tint: f32) -> [f32; 3] {
    let gains = [
        (0.25 * temperature).exp2(),
        (-0.2 * tint).exp2(),
        (-0.25 * temperature).exp2(),
    ];
    let luma = LUMA[0] * gains[0] + LUMA[1] * gains[1] + LUMA[2] * gains[2];
    gains.map(|gain| gain / luma)
}

/// An S-curve with `slope` at the pivot that keeps black and white.
fn contrast_curve(v: f32, slope: f32) -> f32 {
    if v <= PIVOT {
        PIVOT * (v / PIVOT).powf(slope)
    } else {
        1.0 - (1.0 - PIVOT) * ((1.0 - v) / (1.0 - PIVOT)).powf(slope)
    }
}

/// `lut` at `color`, filtered as GL filters a look texture: trilinear
/// between nodes, input clamped to the unit cube.
pub fn sample(lut: &Lut, color: [f32; 3]) -> [f32; 3] {
    let last = (lut.size - 1) as f32;
    let at = color.map(|v| v.clamp(0.0, 1.0) * last);
    let low = at.map(|v| (v.floor() as usize).min(lut.size - 2));
    let weight = [0, 1, 2].map(|c| at[c] - low[c] as f32);
    let texel = |r: usize, g: usize, b: usize| {
        let index = ((b * lut.size + g) * lut.size + r) * 4;
        [
            lut.texels[index],
            lut.texels[index + 1],
            lut.texels[index + 2],
        ]
    };
    let mut out = [0.0; 3];
    for corner in 0..8 {
        let pick = [corner & 1, (corner >> 1) & 1, (corner >> 2) & 1];
        let share: f32 = (0..3)
            .map(|c| {
                if pick[c] == 1 {
                    weight[c]
                } else {
                    1.0 - weight[c]
                }
            })
            .product();
        if share == 0.0 {
            continue;
        }
        let value = texel(low[0] + pick[0], low[1] + pick[1], low[2] + pick[2]);
        for c in 0..3 {
            out[c] += share * value[c];
        }
    }
    out
}

/// Vectorized 3D LUT baking kernels (4-wide NEON on AArch64, 4-wide SSE2 and
/// runtime-dispatched 8-wide AVX2+FMA on x86-64).
mod simd {
    use std::mem::MaybeUninit;

    use super::{LUMA, PIVOT, Prepared};

    // Bit pattern of sqrt(0.5) = 0.70710677 for range-reducing mantissas into
    // [sqrt(0.5), sqrt(2.0)).
    const SQRT_HALF_BITS: i32 = 0x3f35_04f3_u32 as i32;
    const MANTISSA_MASK: i32 = 0x007f_ffff;
    const EXP_BIAS: i32 = 127;

    // Degree-6 minimax polynomial for log2(1 + f) / f on [sqrt(0.5) - 1, sqrt(2) - 1].
    // Exact at f = 0 (log2(1.0) = 0.0); max abs error < 4.2e-6.
    const LOG2_C0: f32 = 1.442_700_4;
    const LOG2_C1: f32 = -0.721_195_76;
    const LOG2_C2: f32 = 0.479_925_57;
    const LOG2_C3: f32 = -0.366_925_78;
    const LOG2_C4: f32 = 0.316_898_2;
    const LOG2_C5: f32 = -0.202_289_27;

    // Degree-4 minimax polynomial for (exp2(r) - 1) / r on [-0.5, 0.5].
    // Exact at r = 0 (exp2(0.0) = 1.0); max rel error < 7.0e-6.
    const EXP2_C1: f32 = 0.693_136_75;
    const EXP2_C2: f32 = 0.240_225_3;
    const EXP2_C3: f32 = 0.055_838_283;
    const EXP2_C4: f32 = 0.009_656_71;

    const INV_PIVOT: f32 = 1.0 / PIVOT;
    const ONE_MINUS_PIVOT: f32 = 1.0 - PIVOT;
    const INV_ONE_MINUS_PIVOT: f32 = 1.0 / (1.0 - PIVOT);
    const GAMMA_DECODE: f32 = 2.2;
    const GAMMA_ENCODE: f32 = 1.0 / 2.2;

    /// Generates `fast_pow`, `contrast_curve_vec`, `apply_rgb`, `bake_direct`,
    /// and `bake_grid` for one SIMD vector backend. Keeping the macro expansion
    /// inside each target-feature module ensures LLVM inlines every operation
    /// with the backend's full ISA (including AVX2+FMA).
    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    macro_rules! define_simd_pipeline {
        ($vec:ty, $lanes:expr $(, #[$attr:meta])*) => {
            $(#[$attr])*
            #[inline]
            fn fast_pow(x: $vec, p: $vec) -> $vec {
                let zero = <$vec>::splat(0.0);
                let safe_x = x.max(<$vec>::splat(f32::MIN_POSITIVE));
                let y = safe_x.log2_pos().mul(p).exp2_clamped();
                <$vec>::select_gt(x, zero, y, zero)
            }

            $(#[$attr])*
            #[inline]
            fn contrast_curve_vec(v: $vec, slope: $vec) -> $vec {
                let pivot = <$vec>::splat(PIVOT);
                let one = <$vec>::splat(1.0);
                let one_minus_pivot = <$vec>::splat(ONE_MINUS_PIVOT);
                let lo_t = v.mul(<$vec>::splat(INV_PIVOT));
                let hi_t = one.sub(v).mul(<$vec>::splat(INV_ONE_MINUS_PIVOT));
                let t = <$vec>::select_le(v, pivot, lo_t, hi_t);
                let p = fast_pow(t, slope);
                let lo_out = pivot.mul(p);
                let hi_out = one.sub(one_minus_pivot.mul(p));
                <$vec>::select_le(v, pivot, lo_out, hi_out)
            }

            $(#[$attr])*
            #[inline]
            fn apply_rgb(grade: &Prepared, mut rgb: [$vec; 3]) -> [$vec; 3] {
                let zero = <$vec>::splat(0.0);
                let one = <$vec>::splat(1.0);

                if grade.vibrance == 0.0 {
                    rgb = [
                        rgb[0].max(zero).min(one),
                        rgb[1].max(zero).min(one),
                        rgb[2].max(zero).min(one),
                    ];
                } else {
                    let dec_exp = <$vec>::splat(GAMMA_DECODE);
                    let enc_exp = <$vec>::splat(GAMMA_ENCODE);
                    let light = [
                        fast_pow(rgb[0].max(zero), dec_exp),
                        fast_pow(rgb[1].max(zero), dec_exp),
                        fast_pow(rgb[2].max(zero), dec_exp),
                    ];
                    let luma = light[2].fma(
                        <$vec>::splat(LUMA[2]),
                        light[1].fma(<$vec>::splat(LUMA[1]), light[0].mul(<$vec>::splat(LUMA[0]))),
                    );
                    let high = light[0].max(light[1]).max(light[2]);
                    let low = light[0].min(light[1]).min(light[2]);
                    let safe_high = high.max(<$vec>::splat(f32::MIN_POSITIVE));
                    let chroma = <$vec>::select_gt(high, zero, high.sub(low).div(safe_high), zero);
                    let factor = one
                        .sub(chroma)
                        .fma(<$vec>::splat(grade.vibrance), one)
                        .max(zero);
                    rgb = [
                        fast_pow(light[0].sub(luma).fma(factor, luma).max(zero), enc_exp).min(one),
                        fast_pow(light[1].sub(luma).fma(factor, luma).max(zero), enc_exp).min(one),
                        fast_pow(light[2].sub(luma).fma(factor, luma).max(zero), enc_exp).min(one),
                    ];
                }

                if !grade.matrix_is_identity {
                    let m = &grade.matrix;
                    let [r, g, b] = rgb;
                    let mr = b
                        .fma(
                            <$vec>::splat(m[2]),
                            g.fma(<$vec>::splat(m[1]), r.mul(<$vec>::splat(m[0]))),
                        )
                        .max(zero)
                        .min(one);
                    let mg = b
                        .fma(
                            <$vec>::splat(m[5]),
                            g.fma(<$vec>::splat(m[4]), r.mul(<$vec>::splat(m[3]))),
                        )
                        .max(zero)
                        .min(one);
                    let mb = b
                        .fma(
                            <$vec>::splat(m[8]),
                            g.fma(<$vec>::splat(m[7]), r.mul(<$vec>::splat(m[6]))),
                        )
                        .max(zero)
                        .min(one);
                    rgb = [mr, mg, mb];
                }

                if !grade.curves_are_identity {
                    let slope = <$vec>::splat(grade.curves.slope);
                    for c in 0..3 {
                        let mut v = rgb[c];
                        if grade.has_contrast {
                            v = contrast_curve_vec(v, slope);
                        }
                        if grade.has_lift[c] {
                            v = one.sub(v).fma(<$vec>::splat(grade.curves.lift[c]), v);
                        }
                        if grade.has_gain[c] {
                            v = v.mul(<$vec>::splat(grade.curves.gain[c]));
                        }
                        if grade.has_lift[c] || grade.has_gain[c] {
                            v = v.max(zero);
                        }
                        if grade.has_power[c] {
                            v = fast_pow(v, <$vec>::splat(grade.curves.power[c]));
                        }
                        if grade.has_lift[c] || grade.has_gain[c] || grade.has_power[c] {
                            v = v.min(one);
                        }
                        rgb[c] = v;
                    }
                }

                rgb
            }

            $(#[$attr])*
            pub(super) fn bake_direct(base: &[f32], dst: &mut [MaybeUninit<f32>], grade: &Prepared) {
                debug_assert_eq!(base.len(), dst.len());
                debug_assert_eq!(dst.len() % 4, 0);
                let step = $lanes * 4;
                let dst_ptr = dst.as_mut_ptr().cast::<f32>();
                let mut i = 0;
                while i + step <= dst.len() {
                    // SAFETY: `i + step <= dst.len() == base.len()`, so both
                    // buffers cover `$lanes * 4` valid contiguous `f32` slots.
                    let rgb = unsafe { <$vec>::load_rgba(base.as_ptr().add(i)) };
                    let out = apply_rgb(grade, rgb);
                    // SAFETY: `i + step <= dst.len()`, non-overlapping mutable dst.
                    unsafe { <$vec>::store_rgba(dst_ptr.add(i), out) };
                    i += step;
                }
                while i < dst.len() {
                    let [r, g, b] = grade.apply([base[i], base[i + 1], base[i + 2]]);
                    dst[i].write(r);
                    dst[i + 1].write(g);
                    dst[i + 2].write(b);
                    dst[i + 3].write(1.0);
                    i += 4;
                }
            }

            $(#[$attr])*
            pub(super) fn bake_grid(
                coords_padded: &[f32],
                size: usize,
                b_start: usize,
                dst: &mut [MaybeUninit<f32>],
                grade: &Prepared,
            ) {
                debug_assert!(coords_padded.len() >= size + $lanes);
                let row_floats = size * 4;
                let slice_floats = size * row_floats;
                debug_assert_eq!(dst.len() % slice_floats, 0);
                let b_count = dst.len() / slice_floats;
                let mut tail_buf = [0.0f32; $lanes * 4];
                for b_off in 0..b_count {
                    let bv_scalar = coords_padded[b_start + b_off];
                    let bv = <$vec>::splat(bv_scalar);
                    let slice_dst = &mut dst[b_off * slice_floats..(b_off + 1) * slice_floats];
                    for (g, row_dst) in slice_dst.chunks_exact_mut(row_floats).enumerate() {
                        let gv_scalar = coords_padded[g];
                        let gv = <$vec>::splat(gv_scalar);
                        let row_ptr = row_dst.as_mut_ptr().cast::<f32>();
                        let mut r = 0;
                        while r + $lanes <= size {
                            // SAFETY: `r + $lanes <= size < coords_padded.len()`.
                            let rv = unsafe { <$vec>::load_slice(coords_padded.as_ptr().add(r)) };
                            let out = apply_rgb(grade, [rv, gv, bv]);
                            // SAFETY: `(r + $lanes) * 4 <= size * 4 == row_dst.len()`.
                            unsafe { <$vec>::store_rgba(row_ptr.add(r * 4), out) };
                            r += $lanes;
                        }
                        if r < size {
                            // Evaluate the row tail in SIMD as well so 33^3/65^3
                            // rows never fall back to per-row scalar libm powf.
                            // SAFETY: `coords_padded` has at least `size + $lanes` elements.
                            let rv = unsafe { <$vec>::load_slice(coords_padded.as_ptr().add(r)) };
                            let out = apply_rgb(grade, [rv, gv, bv]);
                            // SAFETY: `tail_buf` has `$lanes * 4` writable `f32`s.
                            unsafe { <$vec>::store_rgba(tail_buf.as_mut_ptr(), out) };
                            let rem_floats = (size - r) * 4;
                            // SAFETY: `r * 4 + rem_floats == row_dst.len()` and
                            // `rem_floats < tail_buf.len()`.
                            unsafe {
                                std::ptr::copy_nonoverlapping(
                                    tail_buf.as_ptr(),
                                    row_ptr.add(r * 4),
                                    rem_floats,
                                );
                            }
                        }
                    }
                }
            }
        };
    }

    #[cfg(target_arch = "aarch64")]
    pub(super) mod neon {
        use std::arch::aarch64::*;

        use super::*;

        #[derive(Clone, Copy)]
        struct NeonF32x4(float32x4_t);

        impl NeonF32x4 {
            #[target_feature(enable = "neon")]
            #[inline]
            fn splat(v: f32) -> Self {
                Self(vdupq_n_f32(v))
            }

            #[target_feature(enable = "neon")]
            #[inline]
            fn sub(self, rhs: Self) -> Self {
                Self(vsubq_f32(self.0, rhs.0))
            }

            #[target_feature(enable = "neon")]
            #[inline]
            fn mul(self, rhs: Self) -> Self {
                Self(vmulq_f32(self.0, rhs.0))
            }

            #[target_feature(enable = "neon")]
            #[inline]
            fn fma(self, b: Self, c: Self) -> Self {
                // NEON vfmaq_f32(acc, x, y) computes acc + x * y.
                Self(vfmaq_f32(c.0, self.0, b.0))
            }

            #[target_feature(enable = "neon")]
            #[inline]
            fn div(self, rhs: Self) -> Self {
                Self(vdivq_f32(self.0, rhs.0))
            }

            #[target_feature(enable = "neon")]
            #[inline]
            fn max(self, rhs: Self) -> Self {
                Self(vmaxq_f32(self.0, rhs.0))
            }

            #[target_feature(enable = "neon")]
            #[inline]
            fn min(self, rhs: Self) -> Self {
                Self(vminq_f32(self.0, rhs.0))
            }

            #[target_feature(enable = "neon")]
            #[inline]
            fn select_gt(a: Self, b: Self, if_true: Self, if_false: Self) -> Self {
                Self(vbslq_f32(vcgtq_f32(a.0, b.0), if_true.0, if_false.0))
            }

            #[target_feature(enable = "neon")]
            #[inline]
            fn select_le(a: Self, b: Self, if_true: Self, if_false: Self) -> Self {
                Self(vbslq_f32(vcleq_f32(a.0, b.0), if_true.0, if_false.0))
            }

            #[target_feature(enable = "neon")]
            #[inline]
            fn log2_pos(self) -> Self {
                let xi = vreinterpretq_s32_f32(self.0);
                let adj = vsubq_s32(xi, vdupq_n_s32(SQRT_HALF_BITS));
                let e = vcvtq_f32_s32(vshrq_n_s32::<23>(adj));
                let m_bits = vaddq_s32(
                    vandq_s32(adj, vdupq_n_s32(MANTISSA_MASK)),
                    vdupq_n_s32(SQRT_HALF_BITS),
                );
                let f = vsubq_f32(vreinterpretq_f32_s32(m_bits), vdupq_n_f32(1.0));
                let p = vfmaq_f32(vdupq_n_f32(LOG2_C4), f, vdupq_n_f32(LOG2_C5));
                let p = vfmaq_f32(vdupq_n_f32(LOG2_C3), f, p);
                let p = vfmaq_f32(vdupq_n_f32(LOG2_C2), f, p);
                let p = vfmaq_f32(vdupq_n_f32(LOG2_C1), f, p);
                let p = vfmaq_f32(vdupq_n_f32(LOG2_C0), f, p);
                Self(vfmaq_f32(e, f, p))
            }

            #[target_feature(enable = "neon")]
            #[inline]
            fn exp2_clamped(self) -> Self {
                let y = vminq_f32(vmaxq_f32(self.0, vdupq_n_f32(-126.0)), vdupq_n_f32(127.0));
                let k = vcvtnq_s32_f32(y);
                let r = vsubq_f32(y, vcvtq_f32_s32(k));
                let pow2_k =
                    vreinterpretq_f32_s32(vshlq_n_s32::<23>(vaddq_s32(k, vdupq_n_s32(EXP_BIAS))));
                let p = vfmaq_f32(vdupq_n_f32(EXP2_C3), r, vdupq_n_f32(EXP2_C4));
                let p = vfmaq_f32(vdupq_n_f32(EXP2_C2), r, p);
                let p = vfmaq_f32(vdupq_n_f32(EXP2_C1), r, p);
                let p = vfmaq_f32(vdupq_n_f32(1.0), r, p);
                Self(vmulq_f32(pow2_k, p))
            }

            /// # Safety
            /// `ptr` must be valid for reading 4 contiguous `f32` values.
            #[target_feature(enable = "neon")]
            #[inline]
            unsafe fn load_slice(ptr: *const f32) -> Self {
                // SAFETY: upheld by caller.
                Self(unsafe { vld1q_f32(ptr) })
            }

            /// # Safety
            /// `ptr` must be valid for reading 16 contiguous `f32` values.
            #[target_feature(enable = "neon")]
            #[inline]
            unsafe fn load_rgba(ptr: *const f32) -> [Self; 3] {
                // SAFETY: upheld by caller.
                let rgba = unsafe { vld4q_f32(ptr) };
                [Self(rgba.0), Self(rgba.1), Self(rgba.2)]
            }

            /// # Safety
            /// `ptr` must be valid for writing 16 contiguous `f32` values.
            #[target_feature(enable = "neon")]
            #[inline]
            unsafe fn store_rgba(ptr: *mut f32, rgb: [Self; 3]) {
                let packed = float32x4x4_t(rgb[0].0, rgb[1].0, rgb[2].0, vdupq_n_f32(1.0));
                // SAFETY: upheld by caller.
                unsafe { vst4q_f32(ptr, packed) };
            }
        }

        define_simd_pipeline!(NeonF32x4, 4, #[target_feature(enable = "neon")]);

        #[cfg(test)]
        #[target_feature(enable = "neon")]
        pub(in super::super) fn pow_x4_test(x: [f32; 4], p: f32) -> [f32; 4] {
            // SAFETY: `[f32; 4]` has 4 contiguous `f32` elements.
            let vx = unsafe { NeonF32x4::load_slice(x.as_ptr()) };
            let out = fast_pow(vx, NeonF32x4::splat(p));
            let mut result = [0.0f32; 4];
            // SAFETY: `result` has 4 writable contiguous `f32` elements.
            unsafe { vst1q_f32(result.as_mut_ptr(), out.0) };
            result
        }
    }

    #[cfg(target_arch = "x86_64")]
    pub(super) mod sse2 {
        use std::arch::x86_64::*;

        use super::*;

        #[derive(Clone, Copy)]
        struct Sse2F32x4(__m128);

        impl Sse2F32x4 {
            #[target_feature(enable = "sse2")]
            #[inline]
            fn splat(v: f32) -> Self {
                Self(_mm_set1_ps(v))
            }

            #[target_feature(enable = "sse2")]
            #[inline]
            fn sub(self, rhs: Self) -> Self {
                Self(_mm_sub_ps(self.0, rhs.0))
            }

            #[target_feature(enable = "sse2")]
            #[inline]
            fn mul(self, rhs: Self) -> Self {
                Self(_mm_mul_ps(self.0, rhs.0))
            }

            #[target_feature(enable = "sse2")]
            #[inline]
            fn fma(self, b: Self, c: Self) -> Self {
                Self(_mm_add_ps(_mm_mul_ps(self.0, b.0), c.0))
            }

            #[target_feature(enable = "sse2")]
            #[inline]
            fn div(self, rhs: Self) -> Self {
                Self(_mm_div_ps(self.0, rhs.0))
            }

            #[target_feature(enable = "sse2")]
            #[inline]
            fn max(self, rhs: Self) -> Self {
                Self(_mm_max_ps(self.0, rhs.0))
            }

            #[target_feature(enable = "sse2")]
            #[inline]
            fn min(self, rhs: Self) -> Self {
                Self(_mm_min_ps(self.0, rhs.0))
            }

            #[target_feature(enable = "sse2")]
            #[inline]
            fn select_gt(a: Self, b: Self, if_true: Self, if_false: Self) -> Self {
                let mask = _mm_cmpgt_ps(a.0, b.0);
                Self(_mm_or_ps(
                    _mm_and_ps(mask, if_true.0),
                    _mm_andnot_ps(mask, if_false.0),
                ))
            }

            #[target_feature(enable = "sse2")]
            #[inline]
            fn select_le(a: Self, b: Self, if_true: Self, if_false: Self) -> Self {
                let mask = _mm_cmple_ps(a.0, b.0);
                Self(_mm_or_ps(
                    _mm_and_ps(mask, if_true.0),
                    _mm_andnot_ps(mask, if_false.0),
                ))
            }

            #[target_feature(enable = "sse2")]
            #[inline]
            fn log2_pos(self) -> Self {
                let xi = _mm_castps_si128(self.0);
                let sqrt_half = _mm_set1_epi32(SQRT_HALF_BITS);
                let adj = _mm_sub_epi32(xi, sqrt_half);
                let e = _mm_cvtepi32_ps(_mm_srai_epi32::<23>(adj));
                let m_bits = _mm_add_epi32(_mm_and_si128(adj, _mm_set1_epi32(MANTISSA_MASK)), sqrt_half);
                let f = _mm_sub_ps(_mm_castsi128_ps(m_bits), _mm_set1_ps(1.0));
                let p = _mm_add_ps(_mm_mul_ps(f, _mm_set1_ps(LOG2_C5)), _mm_set1_ps(LOG2_C4));
                let p = _mm_add_ps(_mm_mul_ps(f, p), _mm_set1_ps(LOG2_C3));
                let p = _mm_add_ps(_mm_mul_ps(f, p), _mm_set1_ps(LOG2_C2));
                let p = _mm_add_ps(_mm_mul_ps(f, p), _mm_set1_ps(LOG2_C1));
                let p = _mm_add_ps(_mm_mul_ps(f, p), _mm_set1_ps(LOG2_C0));
                Self(_mm_add_ps(_mm_mul_ps(f, p), e))
            }

            #[target_feature(enable = "sse2")]
            #[inline]
            fn exp2_clamped(self) -> Self {
                let y = _mm_min_ps(_mm_max_ps(self.0, _mm_set1_ps(-126.0)), _mm_set1_ps(127.0));
                let k = _mm_cvtps_epi32(y);
                let r = _mm_sub_ps(y, _mm_cvtepi32_ps(k));
                let pow2_k = _mm_castsi128_ps(_mm_slli_epi32::<23>(_mm_add_epi32(
                    k,
                    _mm_set1_epi32(EXP_BIAS),
                )));
                let p = _mm_add_ps(_mm_mul_ps(r, _mm_set1_ps(EXP2_C4)), _mm_set1_ps(EXP2_C3));
                let p = _mm_add_ps(_mm_mul_ps(r, p), _mm_set1_ps(EXP2_C2));
                let p = _mm_add_ps(_mm_mul_ps(r, p), _mm_set1_ps(EXP2_C1));
                let p = _mm_add_ps(_mm_mul_ps(r, p), _mm_set1_ps(1.0));
                Self(_mm_mul_ps(pow2_k, p))
            }

            /// # Safety
            /// `ptr` must be valid for reading 4 contiguous `f32` values.
            #[target_feature(enable = "sse2")]
            #[inline]
            unsafe fn load_slice(ptr: *const f32) -> Self {
                // SAFETY: upheld by caller.
                Self(unsafe { _mm_loadu_ps(ptr) })
            }

            /// # Safety
            /// `ptr` must be valid for reading 16 contiguous `f32` values.
            #[target_feature(enable = "sse2")]
            #[inline]
            unsafe fn load_rgba(ptr: *const f32) -> [Self; 3] {
                // SAFETY: upheld by caller (16 contiguous `f32`s = 4 RGBA texels).
                let (t0, t1, t2, t3) = unsafe {
                    (
                        _mm_loadu_ps(ptr),
                        _mm_loadu_ps(ptr.add(4)),
                        _mm_loadu_ps(ptr.add(8)),
                        _mm_loadu_ps(ptr.add(12)),
                    )
                };
                let lo01 = _mm_unpacklo_ps(t0, t1);
                let lo23 = _mm_unpacklo_ps(t2, t3);
                let hi01 = _mm_unpackhi_ps(t0, t1);
                let hi23 = _mm_unpackhi_ps(t2, t3);
                let r = _mm_movelh_ps(lo01, lo23);
                let g = _mm_movehl_ps(lo23, lo01);
                let b = _mm_movelh_ps(hi01, hi23);
                [Self(r), Self(g), Self(b)]
            }

            /// # Safety
            /// `ptr` must be valid for writing 16 contiguous `f32` values.
            #[target_feature(enable = "sse2")]
            #[inline]
            unsafe fn store_rgba(ptr: *mut f32, rgb: [Self; 3]) {
                let r = rgb[0].0;
                let g = rgb[1].0;
                let b = rgb[2].0;
                let a = _mm_set1_ps(1.0);
                let rg_lo = _mm_unpacklo_ps(r, g);
                let rg_hi = _mm_unpackhi_ps(r, g);
                let ba_lo = _mm_unpacklo_ps(b, a);
                let ba_hi = _mm_unpackhi_ps(b, a);
                let t0 = _mm_movelh_ps(rg_lo, ba_lo);
                let t1 = _mm_movehl_ps(ba_lo, rg_lo);
                let t2 = _mm_movelh_ps(rg_hi, ba_hi);
                let t3 = _mm_movehl_ps(ba_hi, rg_hi);
                // SAFETY: upheld by caller (16 contiguous writable `f32`s).
                unsafe {
                    _mm_storeu_ps(ptr, t0);
                    _mm_storeu_ps(ptr.add(4), t1);
                    _mm_storeu_ps(ptr.add(8), t2);
                    _mm_storeu_ps(ptr.add(12), t3);
                }
            }
        }

        define_simd_pipeline!(Sse2F32x4, 4, #[target_feature(enable = "sse2")]);

        #[cfg(test)]
        #[target_feature(enable = "sse2")]
        pub(in super::super) fn pow_x4_test(x: [f32; 4], p: f32) -> [f32; 4] {
            // SAFETY: `[f32; 4]` has 4 contiguous `f32` elements.
            let vx = unsafe { Sse2F32x4::load_slice(x.as_ptr()) };
            let out = fast_pow(vx, Sse2F32x4::splat(p));
            let mut result = [0.0f32; 4];
            // SAFETY: `result` has 4 writable contiguous `f32` elements.
            unsafe { _mm_storeu_ps(result.as_mut_ptr(), out.0) };
            result
        }
    }

    #[cfg(target_arch = "x86_64")]
    pub(super) mod avx2_fma {
        use std::arch::x86_64::*;

        use super::*;

        #[derive(Clone, Copy)]
        struct Avx2F32x8(__m256);

        impl Avx2F32x8 {
            #[target_feature(enable = "avx2,fma")]
            #[inline]
            fn splat(v: f32) -> Self {
                Self(_mm256_set1_ps(v))
            }

            #[target_feature(enable = "avx2,fma")]
            #[inline]
            fn sub(self, rhs: Self) -> Self {
                Self(_mm256_sub_ps(self.0, rhs.0))
            }

            #[target_feature(enable = "avx2,fma")]
            #[inline]
            fn mul(self, rhs: Self) -> Self {
                Self(_mm256_mul_ps(self.0, rhs.0))
            }

            #[target_feature(enable = "avx2,fma")]
            #[inline]
            fn fma(self, b: Self, c: Self) -> Self {
                Self(_mm256_fmadd_ps(self.0, b.0, c.0))
            }

            #[target_feature(enable = "avx2,fma")]
            #[inline]
            fn div(self, rhs: Self) -> Self {
                Self(_mm256_div_ps(self.0, rhs.0))
            }

            #[target_feature(enable = "avx2,fma")]
            #[inline]
            fn max(self, rhs: Self) -> Self {
                Self(_mm256_max_ps(self.0, rhs.0))
            }

            #[target_feature(enable = "avx2,fma")]
            #[inline]
            fn min(self, rhs: Self) -> Self {
                Self(_mm256_min_ps(self.0, rhs.0))
            }

            #[target_feature(enable = "avx2,fma")]
            #[inline]
            fn select_gt(a: Self, b: Self, if_true: Self, if_false: Self) -> Self {
                let mask = _mm256_cmp_ps::<_CMP_GT_OQ>(a.0, b.0);
                Self(_mm256_blendv_ps(if_false.0, if_true.0, mask))
            }

            #[target_feature(enable = "avx2,fma")]
            #[inline]
            fn select_le(a: Self, b: Self, if_true: Self, if_false: Self) -> Self {
                let mask = _mm256_cmp_ps::<_CMP_LE_OQ>(a.0, b.0);
                Self(_mm256_blendv_ps(if_false.0, if_true.0, mask))
            }

            #[target_feature(enable = "avx2,fma")]
            #[inline]
            fn log2_pos(self) -> Self {
                let xi = _mm256_castps_si256(self.0);
                let sqrt_half = _mm256_set1_epi32(SQRT_HALF_BITS);
                let adj = _mm256_sub_epi32(xi, sqrt_half);
                let e = _mm256_cvtepi32_ps(_mm256_srai_epi32::<23>(adj));
                let m_bits = _mm256_add_epi32(
                    _mm256_and_si256(adj, _mm256_set1_epi32(MANTISSA_MASK)),
                    sqrt_half,
                );
                let f = _mm256_sub_ps(_mm256_castsi256_ps(m_bits), _mm256_set1_ps(1.0));
                let p = _mm256_fmadd_ps(f, _mm256_set1_ps(LOG2_C5), _mm256_set1_ps(LOG2_C4));
                let p = _mm256_fmadd_ps(f, p, _mm256_set1_ps(LOG2_C3));
                let p = _mm256_fmadd_ps(f, p, _mm256_set1_ps(LOG2_C2));
                let p = _mm256_fmadd_ps(f, p, _mm256_set1_ps(LOG2_C1));
                let p = _mm256_fmadd_ps(f, p, _mm256_set1_ps(LOG2_C0));
                Self(_mm256_fmadd_ps(f, p, e))
            }

            #[target_feature(enable = "avx2,fma")]
            #[inline]
            fn exp2_clamped(self) -> Self {
                let y = _mm256_min_ps(
                    _mm256_max_ps(self.0, _mm256_set1_ps(-126.0)),
                    _mm256_set1_ps(127.0),
                );
                let k = _mm256_cvtps_epi32(y);
                let r = _mm256_sub_ps(y, _mm256_cvtepi32_ps(k));
                let pow2_k = _mm256_castsi256_ps(_mm256_slli_epi32::<23>(_mm256_add_epi32(
                    k,
                    _mm256_set1_epi32(EXP_BIAS),
                )));
                let p = _mm256_fmadd_ps(r, _mm256_set1_ps(EXP2_C4), _mm256_set1_ps(EXP2_C3));
                let p = _mm256_fmadd_ps(r, p, _mm256_set1_ps(EXP2_C2));
                let p = _mm256_fmadd_ps(r, p, _mm256_set1_ps(EXP2_C1));
                let p = _mm256_fmadd_ps(r, p, _mm256_set1_ps(1.0));
                Self(_mm256_mul_ps(pow2_k, p))
            }

            /// # Safety
            /// `ptr` must be valid for reading 8 contiguous `f32` values.
            #[target_feature(enable = "avx2,fma")]
            #[inline]
            unsafe fn load_slice(ptr: *const f32) -> Self {
                // SAFETY: upheld by caller.
                Self(unsafe { _mm256_loadu_ps(ptr) })
            }

            /// # Safety
            /// `ptr` must be valid for reading 32 contiguous `f32` values.
            #[target_feature(enable = "avx2,fma")]
            #[inline]
            unsafe fn load_rgba(ptr: *const f32) -> [Self; 3] {
                #[target_feature(enable = "avx2,fma")]
                #[inline]
                unsafe fn load4(p: *const f32) -> (__m128, __m128, __m128) {
                    // SAFETY: upheld by caller (16 contiguous `f32`s).
                    let (t0, t1, t2, t3) = unsafe {
                        (
                            _mm_loadu_ps(p),
                            _mm_loadu_ps(p.add(4)),
                            _mm_loadu_ps(p.add(8)),
                            _mm_loadu_ps(p.add(12)),
                        )
                    };
                    let lo01 = _mm_unpacklo_ps(t0, t1);
                    let lo23 = _mm_unpacklo_ps(t2, t3);
                    let hi01 = _mm_unpackhi_ps(t0, t1);
                    let hi23 = _mm_unpackhi_ps(t2, t3);
                    (
                        _mm_movelh_ps(lo01, lo23),
                        _mm_movehl_ps(lo23, lo01),
                        _mm_movelh_ps(hi01, hi23),
                    )
                }
                // SAFETY: caller guarantees 32 contiguous readable `f32`s.
                let (r0, g0, b0) = unsafe { load4(ptr) };
                // SAFETY: caller guarantees 32 contiguous readable `f32`s.
                let (r1, g1, b1) = unsafe { load4(ptr.add(16)) };
                [
                    Self(_mm256_set_m128(r1, r0)),
                    Self(_mm256_set_m128(g1, g0)),
                    Self(_mm256_set_m128(b1, b0)),
                ]
            }

            /// # Safety
            /// `ptr` must be valid for writing 32 contiguous `f32` values.
            #[target_feature(enable = "avx2,fma")]
            #[inline]
            unsafe fn store_rgba(ptr: *mut f32, rgb: [Self; 3]) {
                #[target_feature(enable = "avx2,fma")]
                #[inline]
                unsafe fn store4(p: *mut f32, r: __m128, g: __m128, b: __m128) {
                    let a = _mm_set1_ps(1.0);
                    let rg_lo = _mm_unpacklo_ps(r, g);
                    let rg_hi = _mm_unpackhi_ps(r, g);
                    let ba_lo = _mm_unpacklo_ps(b, a);
                    let ba_hi = _mm_unpackhi_ps(b, a);
                    // SAFETY: upheld by caller (16 contiguous writable `f32`s).
                    unsafe {
                        _mm_storeu_ps(p, _mm_movelh_ps(rg_lo, ba_lo));
                        _mm_storeu_ps(p.add(4), _mm_movehl_ps(ba_lo, rg_lo));
                        _mm_storeu_ps(p.add(8), _mm_movelh_ps(rg_hi, ba_hi));
                        _mm_storeu_ps(p.add(12), _mm_movehl_ps(ba_hi, rg_hi));
                    }
                }
                // SAFETY: caller guarantees 32 contiguous writable `f32`s.
                unsafe {
                    store4(
                        ptr,
                        _mm256_castps256_ps128(rgb[0].0),
                        _mm256_castps256_ps128(rgb[1].0),
                        _mm256_castps256_ps128(rgb[2].0),
                    );
                    store4(
                        ptr.add(16),
                        _mm256_extractf128_ps::<1>(rgb[0].0),
                        _mm256_extractf128_ps::<1>(rgb[1].0),
                        _mm256_extractf128_ps::<1>(rgb[2].0),
                    );
                }
            }
        }

        define_simd_pipeline!(Avx2F32x8, 8, #[target_feature(enable = "avx2,fma")]);

        #[cfg(test)]
        #[target_feature(enable = "avx2,fma")]
        pub(in super::super) fn pow_x8_test(x: [f32; 8], p: f32) -> [f32; 8] {
            // SAFETY: `[f32; 8]` has 8 contiguous `f32` elements.
            let vx = unsafe { Avx2F32x8::load_slice(x.as_ptr()) };
            let out = fast_pow(vx, Avx2F32x8::splat(p));
            let mut result = [0.0f32; 8];
            // SAFETY: `result` has 8 writable contiguous `f32` elements.
            unsafe { _mm256_storeu_ps(result.as_mut_ptr(), out.0) };
            result
        }
    }

    /// Bakes a flat RGBA slice directly from 1:1 aligned base LUT texels.
    pub(super) fn bake_direct_chunk(base: &[f32], dst: &mut [MaybeUninit<f32>], grade: &Prepared) {
        #[cfg(target_arch = "aarch64")]
        {
            // SAFETY: NEON is mandatory on aarch64.
            unsafe { neon::bake_direct(base, dst, grade) };
        }
        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma")
            {
                // SAFETY: runtime detection verified both AVX2 and FMA.
                unsafe { avx2_fma::bake_direct(base, dst, grade) };
            } else {
                // SAFETY: SSE2 is mandatory on x86_64.
                unsafe { sse2::bake_direct(base, dst, grade) };
            }
        }
        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
        {
            for (src, out) in base
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst.as_chunks_mut::<4>().0.iter_mut())
            {
                let [r, g, b] = grade.apply([src[0], src[1], src[2]]);
                out[0].write(r);
                out[1].write(g);
                out[2].write(b);
                out[3].write(1.0);
            }
        }
    }

    /// Bakes a contiguous range of blue slices starting at `b_start` directly
    /// from padded grid coordinates `coords_padded[i] = i / (size - 1)`.
    pub(super) fn bake_grid_chunk(
        coords_padded: &[f32],
        size: usize,
        b_start: usize,
        dst: &mut [MaybeUninit<f32>],
        grade: &Prepared,
    ) {
        #[cfg(target_arch = "aarch64")]
        {
            // SAFETY: NEON is mandatory on aarch64.
            unsafe { neon::bake_grid(coords_padded, size, b_start, dst, grade) };
        }
        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma")
            {
                // SAFETY: runtime detection verified both AVX2 and FMA.
                unsafe { avx2_fma::bake_grid(coords_padded, size, b_start, dst, grade) };
            } else {
                // SAFETY: SSE2 is mandatory on x86_64.
                unsafe { sse2::bake_grid(coords_padded, size, b_start, dst, grade) };
            }
        }
        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
        {
            let row_floats = size * 4;
            let slice_floats = size * row_floats;
            let b_count = dst.len() / slice_floats;
            for b_off in 0..b_count {
                let bv = coords_padded[b_start + b_off];
                let slice_dst = &mut dst[b_off * slice_floats..(b_off + 1) * slice_floats];
                for (g, row_dst) in slice_dst.chunks_exact_mut(row_floats).enumerate() {
                    let gv = coords_padded[g];
                    for (r, texel) in row_dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let [ro, go, bo] = grade.apply([coords_padded[r], gv, bv]);
                        texel[0].write(ro);
                        texel[1].write(go);
                        texel[2].write(bo);
                        texel[3].write(1.0);
                    }
                }
            }
        }
    }
}

/// `grade` over `base`, at the base's size. Larger grids (such as 65^3) split
/// blue slices across up to 4 worker threads; 33^3 bakes directly in-place
/// without spawning short-lived threads on every slider movement.
pub fn bake(base: Option<&Lut>, grade: &Grade) -> Lut {
    use std::mem::MaybeUninit;

    let size = base.map_or(GRADE_LUT_SIZE, |base| base.size.max(2));
    let last = (size - 1) as f32;
    let prepared = grade.prepared();
    let slice = size * size * 4;
    let total_floats = size * slice;

    let direct_base = base
        .filter(|base| base.size == size && base.texels.len() == total_floats)
        .map(|base| base.texels.as_slice());

    // Pad coordinates with 8 trailing zeros so SIMD grid loads can safely read
    // the final partial vector of each row without branching to scalar libm powf.
    const COORD_PAD: usize = 8;
    let coords: Vec<f32> = if direct_base.is_some() {
        Vec::new()
    } else {
        let mut v = Vec::with_capacity(size + COORD_PAD);
        for i in 0..size {
            v.push(i as f32 / last);
        }
        v.resize(size + COORD_PAD, 0.0);
        v
    };

    let workers = if size <= GRADE_LUT_SIZE {
        1
    } else {
        std::thread::available_parallelism()
            .map_or(1, usize::from)
            .clamp(1, 4)
    };

    let bake_chunk = |chunk: usize, slices_per_worker: usize, dst: &mut [MaybeUninit<f32>]| {
        let b_start = chunk * slices_per_worker;
        if let Some(src_all) = direct_base {
            let start = b_start * slice;
            let src = &src_all[start..start + dst.len()];
            simd::bake_direct_chunk(src, dst, &prepared);
        } else if let Some(base) = base {
            // Fallback for mismatched or undersized base LUTs.
            let row_floats = size * 4;
            let b_count = dst.len() / slice;
            for b_off in 0..b_count {
                let bv = coords[b_start + b_off];
                let slice_dst = &mut dst[b_off * slice..(b_off + 1) * slice];
                for (g, row_dst) in slice_dst.chunks_exact_mut(row_floats).enumerate() {
                    let gv = coords[g];
                    for (r, texel) in row_dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let color = sample(base, [coords[r], gv, bv]);
                        let [ro, go, bo] = prepared.apply(color);
                        texel[0].write(ro);
                        texel[1].write(go);
                        texel[2].write(bo);
                        texel[3].write(1.0);
                    }
                }
            }
        } else {
            simd::bake_grid_chunk(&coords, size, b_start, dst, &prepared);
        }
    };

    // Allocate without zero-filling so multi-threaded 65^3 bakes fault and
    // write their output pages in parallel on first touch.
    let mut texels: Vec<f32> = Vec::with_capacity(total_floats);
    {
        let uninit = &mut texels.spare_capacity_mut()[..total_floats];
        if workers <= 1 {
            bake_chunk(0, size, uninit);
        } else {
            let slices_per_worker = size.div_ceil(workers.min(size));
            std::thread::scope(|scope| {
                for (chunk, slices) in uninit.chunks_mut(slices_per_worker * slice).enumerate() {
                    scope.spawn(move || bake_chunk(chunk, slices_per_worker, slices));
                }
            });
        }
    }
    // SAFETY: Every element in `0..total_floats` was unconditionally written
    // by `bake_chunk` across the complete partition of `uninit`.
    unsafe { texels.set_len(total_floats) };
    let title = match base.and_then(|base| base.title.as_deref()) {
        Some(title) => format!("{title}, graded"),
        None => "Graded".to_owned(),
    };
    Lut {
        size,
        title: Some(title),
        texels,
    }
}

/// What a target shows: a base look from a `.cube` file and a grade over it.
#[derive(Clone, Default)]
pub struct Look {
    pub base: Option<Arc<Lut>>,
    pub grade: Grade,
}

impl Look {
    /// Whether baking this look requires running the 3D LUT generator rather
    /// than reusing `base` directly (or clearing it).
    pub fn needs_bake(&self, keep: bool) -> bool {
        !self.grade.is_neutral() || keep
    }

    /// The LUT to apply: none for a neutral look without a base, unless the
    /// target must keep one (`keep`).
    pub fn baked(&self, keep: bool) -> Option<Lut> {
        if !self.needs_bake(keep) {
            return self.base.as_deref().cloned();
        }
        Some(bake(self.base.as_deref(), &self.grade))
    }

    /// Like [`Self::baked`], reusing the `Arc<Lut>` directly without cloning
    /// texels when the grade is neutral and no forced identity LUT is required.
    pub fn baked_arc(&self, keep: bool) -> Option<Arc<Lut>> {
        if !self.needs_bake(keep) {
            return self.base.clone();
        }
        Some(Arc::new(bake(self.base.as_deref(), &self.grade)))
    }
}

static DESKTOP: Mutex<Option<Look>> = Mutex::new(None);
static DESKTOP_GENERATION: AtomicU64 = AtomicU64::new(0);
static APPS: Mutex<BTreeMap<String, Look>> = Mutex::new(BTreeMap::new());
static APP_GENERATIONS: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());

/// Set once the editor opened: gaining or losing the desktop look restarts
/// the shell, so from then on the desktop keeps one until Denial restarts.
static KEEP_DESKTOP_LOOK: AtomicBool = AtomicBool::new(false);

pub fn keep_desktop_look() {
    KEEP_DESKTOP_LOOK.store(true, Ordering::Relaxed);
}

pub fn keeps_desktop_look() -> bool {
    KEEP_DESKTOP_LOOK.load(Ordering::Relaxed)
}

pub fn desktop_look() -> Look {
    DESKTOP
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .unwrap_or_default()
}

pub fn desktop_look_generation() -> u64 {
    DESKTOP_GENERATION.load(Ordering::Acquire)
}

/// Updates the desktop look under its lock without baking, returning a cloned
/// snapshot, `keep`, and a monotonically increasing generation for off-thread
/// baking and stale-result rejection.
pub fn update_desktop_look(change: impl FnOnce(&mut Look)) -> (Look, bool, u64) {
    let mut desktop = DESKTOP.lock().unwrap_or_else(PoisonError::into_inner);
    let look = desktop.get_or_insert_with(Look::default);
    change(look);
    let generation = DESKTOP_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    (look.clone(), keeps_desktop_look(), generation)
}

/// Edits the desktop's look and hands its LUT to `install`, all under one
/// lock, so concurrent edits never install an older bake last.
pub fn change_desktop_look(
    change: impl FnOnce(&mut Look),
    install: impl FnOnce(Option<Lut>),
) {
    let mut desktop = DESKTOP.lock().unwrap_or_else(PoisonError::into_inner);
    let look = desktop.get_or_insert_with(Look::default);
    change(look);
    DESKTOP_GENERATION.fetch_add(1, Ordering::AcqRel);
    install(look.baked(keeps_desktop_look()));
}

pub fn app_look(app_id: &str) -> Look {
    APPS.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(app_id)
        .cloned()
        .unwrap_or_default()
}

pub fn app_look_generation(app_id: &str) -> u64 {
    APP_GENERATIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(app_id)
        .copied()
        .unwrap_or(0)
}

/// Updates one app's look under its lock without baking, returning a cloned
/// snapshot and generation for off-thread baking and stale-result rejection.
pub fn update_app_look(app_id: &str, change: impl FnOnce(&mut Look)) -> (Look, u64) {
    let mut apps = APPS.lock().unwrap_or_else(PoisonError::into_inner);
    let mut look = apps.remove(app_id).unwrap_or_default();
    change(&mut look);
    let snapshot = look.clone();
    if look.base.is_some() || !look.grade.is_neutral() {
        apps.insert(app_id.to_owned(), look);
    }
    let mut generations = APP_GENERATIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let entry = generations.entry(app_id.to_owned()).or_insert(0);
    *entry = entry.wrapping_add(1);
    (snapshot, *entry)
}

/// As [change_desktop_look], for one app's look.
pub fn change_app_look(
    app_id: &str,
    change: impl FnOnce(&mut Look),
    install: impl FnOnce(Option<Lut>),
) {
    let mut apps = APPS.lock().unwrap_or_else(PoisonError::into_inner);
    let mut look = apps.remove(app_id).unwrap_or_default();
    change(&mut look);
    {
        let mut generations = APP_GENERATIONS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = generations.entry(app_id.to_owned()).or_insert(0);
        *entry = entry.wrapping_add(1);
    }
    install(look.baked(false));
    if look.base.is_some() || !look.grade.is_neutral() {
        apps.insert(app_id.to_owned(), look);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [f32; 3], b: [f32; 3], tolerance: f32) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() <= tolerance)
    }

    #[test]
    fn a_neutral_grade_bakes_the_identity() {
        let lut = bake(None, &Grade::default());
        assert_eq!(lut.size, GRADE_LUT_SIZE);
        for color in [[0.0, 0.0, 0.0], [1.0, 1.0, 1.0], [0.25, 0.5, 0.75]] {
            let out = sample(&lut, color);
            assert!(close(out, color, 1e-4), "{color:?} -> {out:?}");
        }
    }

    #[test]
    fn a_neutral_grade_keeps_its_base() {
        let warm = bake(
            None,
            &Grade {
                temperature: 0.8,
                ..Grade::default()
            },
        );
        let again = bake(Some(&warm), &Grade::default());
        for color in [[0.2, 0.4, 0.6], [0.9, 0.1, 0.5]] {
            assert!(close(sample(&again, color), sample(&warm, color), 1e-3));
        }
    }

    #[test]
    fn controls_move_colors_the_expected_way() {
        let grey = [PIVOT; 3];
        let brighter = Grade {
            exposure: 1.0,
            ..Grade::default()
        }
        .prepared()
        .apply(grey);
        assert!(brighter[1] > grey[1] + 0.1);
        let warm = Grade {
            temperature: 1.0,
            ..Grade::default()
        }
        .prepared()
        .apply(grey);
        assert!(warm[0] > warm[1] && warm[1] > warm[2], "{warm:?}");
        let contrast = Grade {
            contrast: 1.0,
            ..Grade::default()
        }
        .prepared();
        assert!(close(contrast.apply(grey), grey, 1e-4));
        assert!(contrast.apply([0.2; 3])[0] < 0.2);
        assert!(contrast.apply([0.8; 3])[0] > 0.8);
        assert!(close(contrast.apply([1.0; 3]), [1.0; 3], 1e-5));
        let grey_out = Grade {
            saturation: -1.0,
            ..Grade::default()
        }
        .prepared()
        .apply([0.8, 0.2, 0.2]);
        assert!(close(grey_out, [grey_out[0]; 3], 1e-4), "{grey_out:?}");
        let lifted = Grade {
            lift: [0.1, 0.0, 0.0],
            ..Grade::default()
        }
        .prepared()
        .apply([0.0; 3]);
        assert!(lifted[0] > 0.05 && lifted[1] == 0.0);
    }

    #[test]
    fn the_matrix_and_curves_are_the_whole_grade_without_vibrance() {
        let grade = Grade {
            exposure: 0.4,
            contrast: 0.6,
            saturation: 0.5,
            temperature: -0.3,
            tint: 0.2,
            lift: [0.02, -0.01, 0.0],
            gamma: [0.1, 0.0, -0.2],
            gain: [0.0, 0.2, 0.1],
            ..Grade::default()
        };
        assert!(!grade.needs_table());
        let (matrix, curves) = (grade.matrix(), grade.curves());
        for color in [[0.1, 0.5, 0.9], [0.8, 0.2, 0.3], [1.0, 1.0, 1.0], [0.0; 3]] {
            let mixed = [0, 1, 2].map(|r| {
                (0..3)
                    .map(|c| matrix[r * 3 + c] * color[c])
                    .sum::<f32>()
                    .clamp(0.0, 1.0)
            });
            let hardware = [0, 1, 2].map(|c| curves.apply(c, mixed[c]));
            let table = grade.prepared().apply(color);
            assert!(close(hardware, table, 1e-6), "{hardware:?} {table:?}");
        }
        let vivid = Grade {
            vibrance: 0.3,
            ..Grade::default()
        };
        assert!(vivid.needs_table());
    }

    #[test]
    fn more_saturation_needs_negative_matrix_terms() {
        let matrix = Grade {
            saturation: 0.5,
            ..Grade::default()
        }
        .matrix();
        assert!(matrix[1] < 0.0 && matrix[3] < 0.0);
        // Rows keep grey: each sums to one without white balance.
        for row in 0..3 {
            let sum: f32 = matrix[row * 3..row * 3 + 3].iter().sum();
            assert!((sum - 1.0).abs() < 1e-5);
        }
    }

    #[test]
    fn out_of_range_grades_are_refused() {
        assert!(Grade::default().validate().is_ok());
        let wild = Grade {
            gain: [0.0, 9.0, 0.0],
            ..Grade::default()
        };
        assert!(wild.validate().is_err());
        let broken = Grade {
            tint: f32::NAN,
            ..Grade::default()
        };
        assert!(broken.validate().is_err());
    }

    #[test]
    fn baked_arc_reuses_base_without_cloning_when_neutral() {
        let base = Arc::new(bake(None, &Grade::default()));
        let look = Look {
            base: Some(Arc::clone(&base)),
            grade: Grade::default(),
        };
        assert!(!look.needs_bake(false));
        let baked = look.baked_arc(false).expect("neutral look keeps base");
        assert!(Arc::ptr_eq(&baked, &base));
    }

    fn bake_scalar_reference(base: Option<&Lut>, grade: &Grade) -> Lut {
        let size = base.map_or(GRADE_LUT_SIZE, |base| base.size.max(2));
        let last = (size - 1) as f32;
        let prepared = grade.prepared();
        let mut texels = vec![0.0; size * size * size * 4];
        for (index, texel) in texels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (r, g, b) = (index % size, index / size % size, index / (size * size));
            let color = [r as f32 / last, g as f32 / last, b as f32 / last];
            let color = base.map_or(color, |base| sample(base, color));
            let [ro, go, bo] = prepared.apply(color);
            *texel = [ro, go, bo, 1.0];
        }
        Lut {
            size,
            title: None,
            texels,
        }
    }

    #[test]
    fn simd_pow_matches_scalar_powf() {
        let exponents = [0.353_553_4_f32, 1.0 / 2.2, 0.75, 1.0, 1.5, 2.2, 2.828_427];
        let mut inputs = vec![0.0_f32, -0.1, 1e-20, 1e-6, 1e-4, 1.0, 1.5, 2.5];
        for i in 0..=256 {
            inputs.push(i as f32 / 256.0);
        }
        while inputs.len() % 8 != 0 {
            inputs.push(0.5);
        }

        for &p in &exponents {
            let mut max_err = 0.0_f32;
            #[cfg(target_arch = "x86_64")]
            {
                for &arr in inputs.as_chunks::<4>().0 {
                    // SAFETY: SSE2 is mandatory on x86_64.
                    let got = unsafe { simd::sse2::pow_x4_test(arr, p) };
                    for (x, y) in arr.into_iter().zip(got) {
                        let expected = if x <= 0.0 { 0.0 } else { x.powf(p) };
                        let rel_or_abs = (y - expected).abs() / expected.max(1.0);
                        max_err = max_err.max(rel_or_abs);
                        if x <= 0.0 {
                            assert_eq!(y, 0.0, "sse2 pow({x}, {p}) = {y}");
                        }
                        if x == 1.0 {
                            assert_eq!(y, 1.0, "sse2 pow(1.0, {p}) = {y}");
                        }
                    }
                }
                if std::arch::is_x86_feature_detected!("avx2")
                    && std::arch::is_x86_feature_detected!("fma")
                {
                    for &arr in inputs.as_chunks::<8>().0 {
                        // SAFETY: runtime detection verified AVX2 and FMA.
                        let got = unsafe { simd::avx2_fma::pow_x8_test(arr, p) };
                        for (x, y) in arr.into_iter().zip(got) {
                            let expected = if x <= 0.0 { 0.0 } else { x.powf(p) };
                            let rel_or_abs = (y - expected).abs() / expected.max(1.0);
                            max_err = max_err.max(rel_or_abs);
                            if x <= 0.0 {
                                assert_eq!(y, 0.0, "avx2 pow({x}, {p}) = {y}");
                            }
                            if x == 1.0 {
                                assert_eq!(y, 1.0, "avx2 pow(1.0, {p}) = {y}");
                            }
                        }
                    }
                }
            }
            #[cfg(target_arch = "aarch64")]
            {
                for &arr in inputs.as_chunks::<4>().0 {
                    // SAFETY: NEON is mandatory on aarch64.
                    let got = unsafe { simd::neon::pow_x4_test(arr, p) };
                    for (x, y) in arr.into_iter().zip(got) {
                        let expected = if x <= 0.0 { 0.0 } else { x.powf(p) };
                        let rel_or_abs = (y - expected).abs() / expected.max(1.0);
                        max_err = max_err.max(rel_or_abs);
                        if x <= 0.0 {
                            assert_eq!(y, 0.0, "neon pow({x}, {p}) = {y}");
                        }
                        if x == 1.0 {
                            assert_eq!(y, 1.0, "neon pow(1.0, {p}) = {y}");
                        }
                    }
                }
            }
            assert!(
                max_err < 1e-4,
                "SIMD pow error too high for p={p}: max_err={max_err}"
            );
        }
    }

    #[test]
    fn bake_matches_reference_across_grades_and_bases() {
        let base_33 = bake_scalar_reference(
            None,
            &Grade {
                temperature: 0.45,
                tint: -0.2,
                contrast: 0.35,
                ..Grade::default()
            },
        );
        let grades = [
            ("neutral", Grade::default()),
            (
                "matrix_only",
                Grade {
                    exposure: 0.6,
                    saturation: 0.35,
                    temperature: -0.4,
                    tint: 0.25,
                    ..Grade::default()
                },
            ),
            (
                "curves_only",
                Grade {
                    contrast: 0.8,
                    lift: [0.05, -0.03, 0.02],
                    gamma: [0.4, -0.25, 0.15],
                    gain: [0.2, -0.1, 0.3],
                    ..Grade::default()
                },
            ),
            (
                "vibrance_only",
                Grade {
                    vibrance: 0.75,
                    ..Grade::default()
                },
            ),
            (
                "full_grade",
                Grade {
                    exposure: 0.35,
                    contrast: 0.7,
                    saturation: 0.25,
                    vibrance: 0.6,
                    temperature: 0.4,
                    tint: -0.3,
                    lift: [0.04, -0.02, 0.03],
                    gamma: [0.3, -0.4, 0.2],
                    gain: [0.15, 0.05, -0.2],
                },
            ),
        ];

        for (label, grade) in grades {
            for (kind, base) in [("grid", None), ("base33", Some(&base_33))] {
                let expected = bake_scalar_reference(base, &grade);
                let actual = bake(base, &grade);
                assert_eq!(actual.size, expected.size);
                assert_eq!(actual.texels.len(), expected.texels.len());
                let mut max_err = 0.0_f32;
                for (a, e) in actual.texels.iter().zip(&expected.texels) {
                    max_err = max_err.max((a - e).abs());
                }
                assert!(
                    max_err < 1e-4,
                    "bake mismatch for {label}/{kind}: max_abs_err={max_err}"
                );
            }
        }
    }
}
