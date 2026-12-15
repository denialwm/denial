#![allow(clippy::too_many_arguments, clippy::needless_range_loop)]

//! Layout-agnostic neural swipe decoder and CTC trie beam search.
//!
//! A tiny dilated 1D temporal convolutional network (TCN) maps a resampled
//! touch trajectory to per-frame 2D discrete cosine transform (DCT) spatial
//! coefficients and an intention gate (letter vs blank). At runtime those
//! coefficients are projected onto any [`KeyboardLayout`]'s key centers, so
//! one weight file works across QWERTY, QWERTZ, AZERTY, Dvorak, Colemak, and
//! any language dictionary loaded in [`Lexicon`].
//!
//! Inference is 100% pure Rust with no ML framework dependencies: weights are
//! stored INT8-quantized and gzipped, dequantized once on load into contiguous
//! f32 buffers (~700 KiB, cache-resident on mobile SoCs), and decoded with a
//! CTC prefix beam search directly over [`Lexicon`]'s trie.

use std::cmp::Ordering;
use std::f32::consts::PI;
use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;

use crate::layout::KeyboardLayout;
use crate::lexicon::{Lexicon, NONE, ROOT};

/// One sample along a swiped path, in the coordinates `ShellOskSwipe` sends:
/// `x` in key widths right of the top row's first letter center, `y` in row
/// heights below it, `ms` monotonic milliseconds since touch down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SwipeSample {
    pub x: f32,
    pub y: f32,
    pub ms: u32,
}

/// Number of resampled input trajectory points.
pub const SEQ_IN: usize = 64;
/// Number of kinematic features per resampled point.
pub const IN_CH: usize = 10;
/// Downsampled CTC frame count (`SEQ_IN / 2`).
pub const SEQ_OUT: usize = 32;
/// Maximum number of distinct letter keys supported on one layout.
pub const MAX_KEYS: usize = 48;
/// Horizontal DCT modes (resolves up to 12-key rows cleanly).
pub const DCT_X: usize = 16;
/// Vertical DCT modes (covers 3-4 keyboard rows).
pub const DCT_Y: usize = 4;
/// Spectral head width (`DCT_X * DCT_Y`).
pub const SPECTRAL_DIM: usize = DCT_X * DCT_Y;
/// Kernel width for 1D convolutions.
pub const KERNEL: usize = 5;
/// Physical height-to-width ratio used for isotropic arc-length and angles.
pub const ISO_Y_SCALE: f32 = 0.4;

const MODEL_MAGIC: &[u8; 4] = b"DSWM";
const MODEL_VERSION: u32 = 1;

/// Model architecture hyperparameters stored in the weight header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwipeConfig {
    pub stem_ch: usize,
    pub hidden: usize,
    pub expand: usize,
    pub num_blocks: usize,
    pub dilations: [usize; 8],
}

impl Default for SwipeConfig {
    fn default() -> Self {
        Self {
            stem_ch: 64,
            hidden: 96,
            expand: 160,
            num_blocks: 5,
            dilations: [1, 2, 3, 5, 8, 0, 0, 0],
        }
    }
}

impl SwipeConfig {
    pub fn param_count(&self) -> usize {
        let stem = (KERNEL * IN_CH) * self.stem_ch + self.stem_ch + 2 * self.stem_ch;
        let ds = KERNEL * self.stem_ch
            + self.stem_ch
            + self.stem_ch * self.hidden
            + self.hidden
            + 2 * self.hidden;
        let block = KERNEL * self.hidden
            + self.hidden
            + 2 * self.hidden
            + self.hidden * self.expand
            + self.expand
            + self.expand * self.hidden
            + self.hidden;
        let head = 2 * self.hidden + self.hidden * SPECTRAL_DIM + SPECTRAL_DIM + self.hidden + 1;
        stem + ds + self.num_blocks * block + head
    }
}

/// Precomputed normalized key centers and 2D-DCT basis for a keyboard layout.
#[derive(Clone, Debug)]
pub struct SwipeLayout {
    /// Key bytes in index order (`0..key_count`).
    pub keys: Vec<u8>,
    /// Normalized `(u, v)` center in `[0, 1]^2` for each key.
    pub centers: Vec<(f32, f32)>,
    /// Flat `[key_count * SPECTRAL_DIM]` DCT basis matrix `Phi`.
    pub phi: Vec<f32>,
    /// Maps ASCII byte -> key index (`0..key_count`), or `u8::MAX` if absent.
    pub byte_to_key: [u8; 128],
    /// Top-row column count and row count for converting `SwipeSample` pitches
    /// into `[0, 1]^2`.
    pub top_cols: f32,
    pub row_count: f32,
}

impl SwipeLayout {
    pub fn from_keyboard(layout: &KeyboardLayout) -> Self {
        let norm = layout.normalized_keys();
        let mut keys = Vec::with_capacity(norm.len().min(MAX_KEYS));
        let mut centers = Vec::with_capacity(norm.len().min(MAX_KEYS));
        for (byte, u, v) in norm.into_iter().take(MAX_KEYS) {
            keys.push(byte);
            centers.push((u, v));
        }
        Self::from_normalized_keys(
            keys,
            centers,
            layout.top_cols() as f32,
            layout.row_count() as f32,
        )
    }

    pub fn from_normalized_keys(
        keys: Vec<u8>,
        centers: Vec<(f32, f32)>,
        top_cols: f32,
        row_count: f32,
    ) -> Self {
        let count = keys.len().min(MAX_KEYS);
        let keys = keys[..count].to_vec();
        let centers = centers[..count].to_vec();
        let mut byte_to_key = [u8::MAX; 128];
        for (index, &byte) in keys.iter().enumerate() {
            if usize::from(byte) < 128 {
                byte_to_key[usize::from(byte)] = index as u8;
            }
        }
        let phi = build_dct_basis(&centers);
        Self {
            keys,
            centers,
            phi,
            byte_to_key,
            top_cols: top_cols.max(1.0),
            row_count: row_count.max(1.0),
        }
    }

    #[inline]
    pub fn key_count(&self) -> usize {
        self.keys.len()
    }

    #[inline]
    pub fn normalize(&self, swipe_x: f32, swipe_y: f32) -> (f32, f32) {
        (
            (swipe_x + 0.5) / self.top_cols,
            (swipe_y + 0.5) / self.row_count,
        )
    }
}

/// Evaluates the `DCT_X x DCT_Y` 2D cosine basis at each `(u, v)` key center.
pub fn build_dct_basis(centers: &[(f32, f32)]) -> Vec<f32> {
    let mut phi = vec![0.0f32; centers.len() * SPECTRAL_DIM];
    let scale = (1.0 / SPECTRAL_DIM as f32).sqrt();
    for (k, &(u, v)) in centers.iter().enumerate() {
        let mut cx = [0.0f32; DCT_X];
        let mut cy = [0.0f32; DCT_Y];
        for m in 0..DCT_X {
            cx[m] = (PI * m as f32 * u).cos();
        }
        for n in 0..DCT_Y {
            cy[n] = (PI * n as f32 * v).cos();
        }
        let row = &mut phi[k * SPECTRAL_DIM..(k + 1) * SPECTRAL_DIM];
        for n in 0..DCT_Y {
            let yn = cy[n] * scale;
            for m in 0..DCT_X {
                row[n * DCT_X + m] = cx[m] * yn;
            }
        }
    }
    phi
}

/// Extracts `[SEQ_IN * IN_CH]` kinematic features from a trajectory already in
/// normalized `[0, 1]^2` keyboard coordinates with monotonic `ms`.
pub fn extract_features_uv(u: &[f32], v: &[f32], ms: &[u32], out: &mut [f32; SEQ_IN * IN_CH]) {
    let mut cum = Vec::new();
    extract_features_uv_with_scratch(u, v, ms, &mut cum, out);
}

fn extract_features_uv_with_scratch(
    u: &[f32],
    v: &[f32],
    ms: &[u32],
    cum: &mut Vec<f32>,
    out: &mut [f32; SEQ_IN * IN_CH],
) {
    let n = u.len().min(v.len()).min(ms.len());
    if n == 0 {
        out.fill(0.0);
        return;
    }

    // 1. Cumulative isotropic arc length.
    cum.clear();
    cum.reserve(n);
    cum.push(0.0f32);
    let mut total_len = 0.0f32;
    for i in 1..n {
        let du = u[i] - u[i - 1];
        let dv = (v[i] - v[i - 1]) * ISO_Y_SCALE;
        total_len += du.hypot(dv);
        cum.push(total_len);
    }
    let t0 = ms[0];
    let total_dur_ms = ms[n - 1].saturating_sub(t0) as f32;

    // 2. Uniform arc-length resampling to SEQ_IN points (falls back to uniform
    //    index spacing if total_len is near zero).
    let mut ru = [0.0f32; SEQ_IN];
    let mut rv = [0.0f32; SEQ_IN];
    let mut rt = [0.0f32; SEQ_IN];
    if total_len < 1e-5 || n == 1 {
        for i in 0..SEQ_IN {
            let pos = if n == 1 {
                0.0
            } else {
                i as f32 * (n - 1) as f32 / (SEQ_IN - 1) as f32
            };
            let idx = (pos as usize).min(n - 1);
            let next = (idx + 1).min(n - 1);
            let frac = pos - idx as f32;
            ru[i] = u[idx] + (u[next] - u[idx]) * frac;
            rv[i] = v[idx] + (v[next] - v[idx]) * frac;
            let ta = ms[idx].saturating_sub(t0) as f32;
            let tb = ms[next].saturating_sub(t0) as f32;
            rt[i] = ta + (tb - ta) * frac;
        }
    } else {
        let mut seg = 0usize;
        for i in 0..SEQ_IN {
            let target = total_len * (i as f32) / (SEQ_IN - 1) as f32;
            while seg + 1 < n - 1 && cum[seg + 1] < target {
                seg += 1;
            }
            let s0 = cum[seg];
            let s1 = cum[seg + 1];
            let denom = s1 - s0;
            let frac = if denom > 1e-7 {
                ((target - s0) / denom).clamp(0.0, 1.0)
            } else {
                0.0
            };
            ru[i] = u[seg] + (u[seg + 1] - u[seg]) * frac;
            rv[i] = v[seg] + (v[seg + 1] - v[seg]) * frac;
            let ta = ms[seg].saturating_sub(t0) as f32;
            let tb = ms[seg + 1].saturating_sub(t0) as f32;
            rt[i] = ta + (tb - ta) * frac;
        }
    }

    // 3. Per-step kinematic features.
    let log_len = (1.0 + total_len * 4.0).ln() - 1.0;
    let log_dur = (1.0 + total_dur_ms / 200.0).ln() - 1.0;

    for i in 0..SEQ_IN {
        let prev = i.saturating_sub(1);
        let next = (i + 1).min(SEQ_IN - 1);
        let du = (ru[next] - ru[prev]) * 5.0;
        let dv = (rv[next] - rv[prev]) * 5.0;

        let (cos_t, sin_t) = if i > 0 && i + 1 < SEQ_IN {
            let ax = ru[i] - ru[i - 1];
            let ay = (rv[i] - rv[i - 1]) * ISO_Y_SCALE;
            let bx = ru[i + 1] - ru[i];
            let by = (rv[i + 1] - rv[i]) * ISO_Y_SCALE;
            let na = ax.hypot(ay);
            let nb = bx.hypot(by);
            if na > 1e-6 && nb > 1e-6 {
                let inv = 1.0 / (na * nb);
                (
                    ((ax * bx + ay * by) * inv).clamp(-1.0, 1.0),
                    ((ax * by - ay * bx) * inv).clamp(-1.0, 1.0),
                )
            } else {
                (1.0, 0.0)
            }
        } else {
            (0.0, 0.0)
        };

        let dt_ms = if i == 0 {
            0.0
        } else {
            (rt[i] - rt[i - 1]).max(0.0)
        };
        let dt_feat = (1.0 + dt_ms / 10.0).ln() - 0.5;
        let progress = 2.0 * (i as f32 / (SEQ_IN - 1) as f32) - 1.0;

        let base = i * IN_CH;
        out[base] = 2.0 * ru[i] - 1.0;
        out[base + 1] = 2.0 * rv[i] - 1.0;
        out[base + 2] = du;
        out[base + 3] = dv;
        out[base + 4] = cos_t;
        out[base + 5] = sin_t;
        out[base + 6] = dt_feat;
        out[base + 7] = progress;
        out[base + 8] = log_len;
        out[base + 9] = log_dur;
    }
}

fn extract_features_with_scratch(
    samples: &[SwipeSample],
    layout: &SwipeLayout,
    u: &mut Vec<f32>,
    v: &mut Vec<f32>,
    ms: &mut Vec<u32>,
    cum: &mut Vec<f32>,
    out: &mut [f32; SEQ_IN * IN_CH],
) {
    u.clear();
    v.clear();
    ms.clear();
    u.reserve(samples.len());
    v.reserve(samples.len());
    ms.reserve(samples.len());
    for s in samples {
        let (nu, nv) = layout.normalize(s.x, s.y);
        u.push(nu);
        v.push(nv);
        ms.push(s.ms);
    }
    extract_features_uv_with_scratch(u, v, ms, cum, out);
}

/// Extracts features from `SwipeSample` pitch coordinates using `layout`.
pub fn extract_features(
    samples: &[SwipeSample],
    layout: &SwipeLayout,
    out: &mut [f32; SEQ_IN * IN_CH],
) {
    let mut u = Vec::new();
    let mut v = Vec::new();
    let mut ms = Vec::new();
    let mut cum = Vec::new();
    extract_features_with_scratch(samples, layout, &mut u, &mut v, &mut ms, &mut cum, out);
}

/// One dilated depthwise-separable residual TCN block's weights.
#[derive(Clone, Debug)]
pub struct TcnBlock {
    pub dilation: usize,
    /// `[KERNEL * hidden]`
    pub dw_w: Vec<f32>,
    /// `[hidden]`
    pub dw_b: Vec<f32>,
    /// `[hidden]`
    pub ln_g: Vec<f32>,
    pub ln_b: Vec<f32>,
    /// `[hidden * expand]` row-major `[in, out]`
    pub pw1_w: Vec<f32>,
    /// `[expand]`
    pub pw1_b: Vec<f32>,
    /// `[expand * hidden]` row-major `[in, out]`
    pub pw2_w: Vec<f32>,
    /// `[hidden]`
    pub pw2_b: Vec<f32>,
}

/// Complete f32 weight set for the swipe encoder (dequantized once on load).
#[derive(Clone, Debug)]
pub struct SwipeModel {
    pub config: SwipeConfig,
    /// `[KERNEL * IN_CH * stem_ch]` row-major `[50, stem_ch]`
    pub stem_w: Vec<f32>,
    pub stem_b: Vec<f32>,
    pub stem_ln_g: Vec<f32>,
    pub stem_ln_b: Vec<f32>,
    /// Downsample depthwise `[KERNEL * stem_ch]` + pointwise `[stem_ch * hidden]`
    pub ds_dw_w: Vec<f32>,
    pub ds_dw_b: Vec<f32>,
    pub ds_pw_w: Vec<f32>,
    pub ds_pw_b: Vec<f32>,
    pub ds_ln_g: Vec<f32>,
    pub ds_ln_b: Vec<f32>,
    pub blocks: Vec<TcnBlock>,
    pub head_ln_g: Vec<f32>,
    pub head_ln_b: Vec<f32>,
    /// `[hidden * SPECTRAL_DIM]`
    pub head_spec_w: Vec<f32>,
    pub head_spec_b: Vec<f32>,
    /// `[hidden]`
    pub head_gate_w: Vec<f32>,
    pub head_gate_b: f32,
}

/// Reusable scratch buffers for allocation-free swipe inference.
pub struct SwipeWorkspace {
    pub features: [f32; SEQ_IN * IN_CH],
    pub im2col: Vec<f32>,
    pub stem_out: Vec<f32>,
    pub ds_dw_out: Vec<f32>,
    pub x: Vec<f32>,
    pub dw_out: Vec<f32>,
    pub pw1_out: Vec<f32>,
    pub pw2_out: Vec<f32>,
    pub spec: [f32; SEQ_OUT * SPECTRAL_DIM],
    pub gate: [f32; SEQ_OUT],
    /// `[SEQ_OUT][MAX_KEYS + 1]`: index 0 is blank, `1..=key_count` are keys.
    pub log_probs: [[f32; MAX_KEYS + 1]; SEQ_OUT],
    u: Vec<f32>,
    v: Vec<f32>,
    ms: Vec<u32>,
    cum: Vec<f32>,
    beam: Vec<BeamState>,
    pool: BeamPool,
}

impl SwipeWorkspace {
    pub fn new(config: SwipeConfig) -> Self {
        Self {
            features: [0.0; SEQ_IN * IN_CH],
            im2col: vec![0.0; SEQ_IN * KERNEL * IN_CH],
            stem_out: vec![0.0; SEQ_IN * config.stem_ch],
            ds_dw_out: vec![0.0; SEQ_OUT * config.stem_ch],
            x: vec![0.0; SEQ_OUT * config.hidden],
            dw_out: vec![0.0; SEQ_OUT * config.hidden],
            pw1_out: vec![0.0; SEQ_OUT * config.expand],
            pw2_out: vec![0.0; SEQ_OUT * config.hidden],
            spec: [0.0; SEQ_OUT * SPECTRAL_DIM],
            gate: [0.0; SEQ_OUT],
            log_probs: [[0.0; MAX_KEYS + 1]; SEQ_OUT],
            u: Vec::with_capacity(128),
            v: Vec::with_capacity(128),
            ms: Vec::with_capacity(128),
            cum: Vec::with_capacity(128),
            beam: Vec::with_capacity(128),
            pool: BeamPool::new(),
        }
    }
}

/// Panel-packed `[N / 8][K][8]` f32 weights built once per decoder so the
/// inference matmul reads weights strictly sequentially (ideal for ARM64
/// Cortex-A55 / A78 L1D caches and NEON FMA).
#[derive(Clone)]
struct PackedWeights {
    stem_w: Vec<f32>,
    ds_pw_w: Vec<f32>,
    blocks: Vec<(Vec<f32>, Vec<f32>)>,
    head_spec_w: Vec<f32>,
}

fn pack_matrix_n8(w: &[f32], k_dim: usize, n: usize) -> Vec<f32> {
    let panels = n.div_ceil(8);
    let mut out = vec![0.0f32; panels * k_dim * 8];
    for p in 0..panels {
        let j0 = p * 8;
        let dst_panel = &mut out[p * k_dim * 8..(p + 1) * k_dim * 8];
        for k in 0..k_dim {
            let src_row = &w[k * n..];
            let dst = &mut dst_panel[k * 8..(k + 1) * 8];
            let avail = n.saturating_sub(j0).min(8);
            dst[..avail].copy_from_slice(&src_row[j0..j0 + avail]);
        }
    }
    out
}

impl PackedWeights {
    fn from_model(model: &SwipeModel) -> Self {
        let cfg = model.config;
        Self {
            stem_w: pack_matrix_n8(&model.stem_w, KERNEL * IN_CH, cfg.stem_ch),
            ds_pw_w: pack_matrix_n8(&model.ds_pw_w, cfg.stem_ch, cfg.hidden),
            blocks: model
                .blocks
                .iter()
                .map(|b| {
                    (
                        pack_matrix_n8(&b.pw1_w, cfg.hidden, cfg.expand),
                        pack_matrix_n8(&b.pw2_w, cfg.expand, cfg.hidden),
                    )
                })
                .collect(),
            head_spec_w: pack_matrix_n8(&model.head_spec_w, cfg.hidden, SPECTRAL_DIM),
        }
    }
}

#[inline(always)]
fn fma(a: f32, b: f32, c: f32) -> f32 {
    #[cfg(any(target_arch = "aarch64", target_feature = "fma"))]
    {
        a.mul_add(b, c)
    }
    #[cfg(not(any(target_arch = "aarch64", target_feature = "fma")))]
    {
        a * b + c
    }
}

/// Fast pure-Rust `C[M, N] = A[M, K] * B_packed[N/8, K, 8] + bias[N]`.
fn matmul_packed_bias(
    a: &[f32],
    b_packed: &[f32],
    bias: &[f32],
    out: &mut [f32],
    m: usize,
    k_dim: usize,
    n: usize,
) {
    debug_assert_eq!(m % 4, 0);
    debug_assert_eq!(n % 8, 0);
    let panels = n / 8;
    for p in 0..panels {
        let j = p * 8;
        let b_panel = &b_packed[p * k_dim * 8..(p + 1) * k_dim * 8];
        let bias_v: [f32; 8] = bias[j..j + 8].try_into().unwrap();
        for i in (0..m).step_by(4) {
            let a0 = &a[i * k_dim..(i + 1) * k_dim];
            let a1 = &a[(i + 1) * k_dim..(i + 2) * k_dim];
            let a2 = &a[(i + 2) * k_dim..(i + 3) * k_dim];
            let a3 = &a[(i + 3) * k_dim..(i + 4) * k_dim];
            let mut acc0 = bias_v;
            let mut acc1 = bias_v;
            let mut acc2 = bias_v;
            let mut acc3 = bias_v;
            for (k, w) in b_panel.chunks_exact(8).enumerate() {
                let v0 = a0[k];
                let v1 = a1[k];
                let v2 = a2[k];
                let v3 = a3[k];
                for u in 0..8 {
                    let wu = w[u];
                    acc0[u] = fma(v0, wu, acc0[u]);
                    acc1[u] = fma(v1, wu, acc1[u]);
                    acc2[u] = fma(v2, wu, acc2[u]);
                    acc3[u] = fma(v3, wu, acc3[u]);
                }
            }
            out[i * n + j..i * n + j + 8].copy_from_slice(&acc0);
            out[(i + 1) * n + j..(i + 1) * n + j + 8].copy_from_slice(&acc1);
            out[(i + 2) * n + j..(i + 2) * n + j + 8].copy_from_slice(&acc2);
            out[(i + 3) * n + j..(i + 3) * n + j + 8].copy_from_slice(&acc3);
        }
    }
}

#[inline(always)]
fn silu(x: f32) -> f32 {
    x / (1.0 + (-x).exp())
}

#[inline(always)]
fn softplus(x: f32) -> f32 {
    if x > 20.0 {
        x
    } else if x < -20.0 {
        x.exp()
    } else {
        x.max(0.0) + (1.0 + (-x.abs()).exp()).ln()
    }
}

/// Fast pure-Rust `C[M, N] = A[M, K] * B[K, N] + bias[N]` (all row-major).
///
/// Uses a 4x8 register-tiled microkernel when `M % 4 == 0` and `N % 8 == 0`,
/// which LLVM auto-vectorizes cleanly to NEON `fmla` on ARM64 and AVX2 `vfmadd`
/// on x86_64.
pub fn matmul_bias(
    a: &[f32],
    b: &[f32],
    bias: &[f32],
    out: &mut [f32],
    m: usize,
    k_dim: usize,
    n: usize,
) {
    debug_assert_eq!(a.len(), m * k_dim);
    debug_assert_eq!(b.len(), k_dim * n);
    debug_assert_eq!(bias.len(), n);
    debug_assert_eq!(out.len(), m * n);

    let m4 = (m / 4) * 4;
    let n8 = (n / 8) * 8;

    for i in (0..m4).step_by(4) {
        let a0 = &a[i * k_dim..(i + 1) * k_dim];
        let a1 = &a[(i + 1) * k_dim..(i + 2) * k_dim];
        let a2 = &a[(i + 2) * k_dim..(i + 3) * k_dim];
        let a3 = &a[(i + 3) * k_dim..(i + 4) * k_dim];
        for j in (0..n8).step_by(8) {
            let mut acc0 = [0.0f32; 8];
            let mut acc1 = [0.0f32; 8];
            let mut acc2 = [0.0f32; 8];
            let mut acc3 = [0.0f32; 8];
            let b_slice = &bias[j..j + 8];
            acc0.copy_from_slice(b_slice);
            acc1.copy_from_slice(b_slice);
            acc2.copy_from_slice(b_slice);
            acc3.copy_from_slice(b_slice);
            for k in 0..k_dim {
                let w = &b[k * n + j..k * n + j + 8];
                let v0 = a0[k];
                let v1 = a1[k];
                let v2 = a2[k];
                let v3 = a3[k];
                for u in 0..8 {
                    let wu = w[u];
                    acc0[u] += v0 * wu;
                    acc1[u] += v1 * wu;
                    acc2[u] += v2 * wu;
                    acc3[u] += v3 * wu;
                }
            }
            out[i * n + j..i * n + j + 8].copy_from_slice(&acc0);
            out[(i + 1) * n + j..(i + 1) * n + j + 8].copy_from_slice(&acc1);
            out[(i + 2) * n + j..(i + 2) * n + j + 8].copy_from_slice(&acc2);
            out[(i + 3) * n + j..(i + 3) * n + j + 8].copy_from_slice(&acc3);
        }
        for j in n8..n {
            let mut s0 = bias[j];
            let mut s1 = bias[j];
            let mut s2 = bias[j];
            let mut s3 = bias[j];
            for k in 0..k_dim {
                let w = b[k * n + j];
                s0 += a0[k] * w;
                s1 += a1[k] * w;
                s2 += a2[k] * w;
                s3 += a3[k] * w;
            }
            out[i * n + j] = s0;
            out[(i + 1) * n + j] = s1;
            out[(i + 2) * n + j] = s2;
            out[(i + 3) * n + j] = s3;
        }
    }

    for i in m4..m {
        let ai = &a[i * k_dim..(i + 1) * k_dim];
        let oi = &mut out[i * n..(i + 1) * n];
        oi.copy_from_slice(bias);
        for k in 0..k_dim {
            let v = ai[k];
            let w = &b[k * n..(k + 1) * n];
            for j in 0..n {
                oi[j] += v * w[j];
            }
        }
    }
}

pub fn layer_norm_inplace(x: &mut [f32], gamma: &[f32], beta: &[f32], t_len: usize, ch: usize) {
    const EPS: f32 = 1e-5;
    let inv_c = 1.0 / ch as f32;
    for t in 0..t_len {
        let row = &mut x[t * ch..(t + 1) * ch];
        let mut mean = 0.0f32;
        for &v in row.iter() {
            mean += v;
        }
        mean *= inv_c;
        let mut var = 0.0f32;
        for &v in row.iter() {
            let d = v - mean;
            var += d * d;
        }
        let inv_std = 1.0 / (var * inv_c + EPS).sqrt();
        for c in 0..ch {
            row[c] = (row[c] - mean) * inv_std * gamma[c] + beta[c];
        }
    }
}

pub fn depthwise_conv1d(
    x: &[f32],
    w: &[f32],
    b: &[f32],
    out: &mut [f32],
    t_in: usize,
    t_out: usize,
    ch: usize,
    stride: usize,
    dilation: usize,
) {
    let half = (KERNEL / 2) as isize;
    for t in 0..t_out {
        let dst = &mut out[t * ch..(t + 1) * ch];
        dst.copy_from_slice(b);
        let center = (t * stride) as isize;
        for ki in 0..KERNEL {
            let src_t = center + (ki as isize - half) * dilation as isize;
            if src_t >= 0 && (src_t as usize) < t_in {
                let src = &x[src_t as usize * ch..(src_t as usize + 1) * ch];
                let wk = &w[ki * ch..(ki + 1) * ch];
                for c in 0..ch {
                    dst[c] += src[c] * wk[c];
                }
            }
        }
    }
}

/// View over linear-layer weights for unpacked (`&SwipeModel`) and panel-packed
/// (`(&SwipeModel, &PackedWeights)`) inference so both paths share one
/// monomorphized forward pass with static dispatch.
trait WeightView {
    fn model(&self) -> &SwipeModel;
    fn stem_w(&self) -> &[f32];
    fn ds_pw_w(&self) -> &[f32];
    fn block_pw1_w(&self, index: usize) -> &[f32];
    fn block_pw2_w(&self, index: usize) -> &[f32];
    fn head_spec_w(&self) -> &[f32];
    fn matmul(
        a: &[f32],
        w: &[f32],
        bias: &[f32],
        out: &mut [f32],
        m: usize,
        k_dim: usize,
        n: usize,
    );
}

impl WeightView for &SwipeModel {
    #[inline(always)]
    fn model(&self) -> &SwipeModel {
        self
    }

    #[inline(always)]
    fn stem_w(&self) -> &[f32] {
        &self.stem_w
    }

    #[inline(always)]
    fn ds_pw_w(&self) -> &[f32] {
        &self.ds_pw_w
    }

    #[inline(always)]
    fn block_pw1_w(&self, index: usize) -> &[f32] {
        &self.blocks[index].pw1_w
    }

    #[inline(always)]
    fn block_pw2_w(&self, index: usize) -> &[f32] {
        &self.blocks[index].pw2_w
    }

    #[inline(always)]
    fn head_spec_w(&self) -> &[f32] {
        &self.head_spec_w
    }

    #[inline(always)]
    fn matmul(
        a: &[f32],
        w: &[f32],
        bias: &[f32],
        out: &mut [f32],
        m: usize,
        k_dim: usize,
        n: usize,
    ) {
        matmul_bias(a, w, bias, out, m, k_dim, n);
    }
}

impl WeightView for (&SwipeModel, &PackedWeights) {
    #[inline(always)]
    fn model(&self) -> &SwipeModel {
        self.0
    }

    #[inline(always)]
    fn stem_w(&self) -> &[f32] {
        &self.1.stem_w
    }

    #[inline(always)]
    fn ds_pw_w(&self) -> &[f32] {
        &self.1.ds_pw_w
    }

    #[inline(always)]
    fn block_pw1_w(&self, index: usize) -> &[f32] {
        &self.1.blocks[index].0
    }

    #[inline(always)]
    fn block_pw2_w(&self, index: usize) -> &[f32] {
        &self.1.blocks[index].1
    }

    #[inline(always)]
    fn head_spec_w(&self) -> &[f32] {
        &self.1.head_spec_w
    }

    #[inline(always)]
    fn matmul(
        a: &[f32],
        w: &[f32],
        bias: &[f32],
        out: &mut [f32],
        m: usize,
        k_dim: usize,
        n: usize,
    ) {
        matmul_packed_bias(a, w, bias, out, m, k_dim, n);
    }
}

impl SwipeModel {
    /// Runs the encoder on pre-extracted `[SEQ_IN * IN_CH]` features and fills
    /// `ws.log_probs[0..SEQ_OUT][0..=layout.key_count()]`.
    pub fn encode_features(&self, layout: &SwipeLayout, ws: &mut SwipeWorkspace) {
        Self::encode_features_with(self, layout, ws);
    }

    /// Same forward pass as [`Self::encode_features`], using panel-packed
    /// `[N/8][K][8]` weights for sequential cache-friendly loads on mobile CPUs.
    fn encode_features_packed(
        &self,
        packed: &PackedWeights,
        layout: &SwipeLayout,
        ws: &mut SwipeWorkspace,
    ) {
        debug_assert_eq!(self.blocks.len(), packed.blocks.len());
        Self::encode_features_with((self, packed), layout, ws);
    }

    fn encode_features_with<W: WeightView>(
        weights: W,
        layout: &SwipeLayout,
        ws: &mut SwipeWorkspace,
    ) {
        let model = weights.model();
        let cfg = model.config;
        let stem_k = KERNEL * IN_CH;

        // 1. Stem im2col + GEMM + LN + SiLU.
        ws.im2col.fill(0.0);
        let half = (KERNEL / 2) as isize;
        for t in 0..SEQ_IN {
            let dst = &mut ws.im2col[t * stem_k..(t + 1) * stem_k];
            for ki in 0..KERNEL {
                let st = t as isize + ki as isize - half;
                if st >= 0 && (st as usize) < SEQ_IN {
                    let src = &ws.features[st as usize * IN_CH..(st as usize + 1) * IN_CH];
                    dst[ki * IN_CH..(ki + 1) * IN_CH].copy_from_slice(src);
                }
            }
        }
        W::matmul(
            &ws.im2col,
            weights.stem_w(),
            &model.stem_b,
            &mut ws.stem_out,
            SEQ_IN,
            stem_k,
            cfg.stem_ch,
        );
        layer_norm_inplace(
            &mut ws.stem_out,
            &model.stem_ln_g,
            &model.stem_ln_b,
            SEQ_IN,
            cfg.stem_ch,
        );
        for v in &mut ws.stem_out {
            *v = silu(*v);
        }

        // 2. Downsample DWConv(s=2) + PW + LN + SiLU (SEQ_IN -> SEQ_OUT).
        depthwise_conv1d(
            &ws.stem_out,
            &model.ds_dw_w,
            &model.ds_dw_b,
            &mut ws.ds_dw_out,
            SEQ_IN,
            SEQ_OUT,
            cfg.stem_ch,
            2,
            1,
        );
        W::matmul(
            &ws.ds_dw_out,
            weights.ds_pw_w(),
            &model.ds_pw_b,
            &mut ws.x,
            SEQ_OUT,
            cfg.stem_ch,
            cfg.hidden,
        );
        layer_norm_inplace(
            &mut ws.x,
            &model.ds_ln_g,
            &model.ds_ln_b,
            SEQ_OUT,
            cfg.hidden,
        );
        for v in &mut ws.x {
            *v = silu(*v);
        }

        // 3. Dilated residual TCN blocks.
        for (index, block) in model.blocks.iter().enumerate() {
            depthwise_conv1d(
                &ws.x,
                &block.dw_w,
                &block.dw_b,
                &mut ws.dw_out,
                SEQ_OUT,
                SEQ_OUT,
                cfg.hidden,
                1,
                block.dilation,
            );
            layer_norm_inplace(
                &mut ws.dw_out,
                &block.ln_g,
                &block.ln_b,
                SEQ_OUT,
                cfg.hidden,
            );
            W::matmul(
                &ws.dw_out,
                weights.block_pw1_w(index),
                &block.pw1_b,
                &mut ws.pw1_out,
                SEQ_OUT,
                cfg.hidden,
                cfg.expand,
            );
            for v in &mut ws.pw1_out {
                *v = silu(*v);
            }
            W::matmul(
                &ws.pw1_out,
                weights.block_pw2_w(index),
                &block.pw2_b,
                &mut ws.pw2_out,
                SEQ_OUT,
                cfg.expand,
                cfg.hidden,
            );
            for (dst, &add) in ws.x.iter_mut().zip(&ws.pw2_out) {
                *dst += add;
            }
        }

        // 4. Final LN + spectral & gate projections (in-place on `ws.x`).
        layer_norm_inplace(
            &mut ws.x,
            &model.head_ln_g,
            &model.head_ln_b,
            SEQ_OUT,
            cfg.hidden,
        );
        W::matmul(
            &ws.x,
            weights.head_spec_w(),
            &model.head_spec_b,
            &mut ws.spec,
            SEQ_OUT,
            cfg.hidden,
            SPECTRAL_DIM,
        );
        for t in 0..SEQ_OUT {
            let h = &ws.x[t * cfg.hidden..(t + 1) * cfg.hidden];
            let mut g = model.head_gate_b;
            for c in 0..cfg.hidden {
                g += h[c] * model.head_gate_w[c];
            }
            ws.gate[t] = g;
        }

        // 5. Project spectral coefficients onto active layout keys and combine
        //    with intention gate into CTC log-probabilities.
        let k_count = layout.key_count();
        for t in 0..SEQ_OUT {
            let c_t = &ws.spec[t * SPECTRAL_DIM..(t + 1) * SPECTRAL_DIM];
            let mut logits = [0.0f32; MAX_KEYS];
            let mut max_z = f32::NEG_INFINITY;
            for k in 0..k_count {
                let phi_k = &layout.phi[k * SPECTRAL_DIM..(k + 1) * SPECTRAL_DIM];
                let mut z = 0.0f32;
                for d in 0..SPECTRAL_DIM {
                    z += c_t[d] * phi_k[d];
                }
                logits[k] = z;
                if z > max_z {
                    max_z = z;
                }
            }
            let mut sum_exp = 0.0f32;
            for k in 0..k_count {
                sum_exp += (logits[k] - max_z).exp();
            }
            let lse = max_z + sum_exp.ln();
            let g = ws.gate[t];
            let lp_blank = -softplus(g);
            let lp_emit = -softplus(-g);
            let lp = &mut ws.log_probs[t];
            lp[0] = lp_blank;
            for k in 0..k_count {
                lp[k + 1] = lp_emit + (logits[k] - lse);
            }
        }
    }

    /// Serializes the model with per-column symmetric INT8 quantization for
    /// all 2D weight matrices, compressed with gzip.
    pub fn to_gzip_bytes(&self) -> Result<Vec<u8>, std::io::Error> {
        let mut raw = Vec::new();
        raw.extend_from_slice(MODEL_MAGIC);
        write_u32(&mut raw, MODEL_VERSION);
        write_u32(&mut raw, self.config.stem_ch as u32);
        write_u32(&mut raw, self.config.hidden as u32);
        write_u32(&mut raw, self.config.expand as u32);
        write_u32(&mut raw, self.config.num_blocks as u32);
        for d in self.config.dilations {
            write_u32(&mut raw, d as u32);
        }

        let cfg = self.config;
        write_qmat(&mut raw, &self.stem_w, KERNEL * IN_CH, cfg.stem_ch);
        write_f32s(&mut raw, &self.stem_b);
        write_f32s(&mut raw, &self.stem_ln_g);
        write_f32s(&mut raw, &self.stem_ln_b);

        write_f32s(&mut raw, &self.ds_dw_w);
        write_f32s(&mut raw, &self.ds_dw_b);
        write_qmat(&mut raw, &self.ds_pw_w, cfg.stem_ch, cfg.hidden);
        write_f32s(&mut raw, &self.ds_pw_b);
        write_f32s(&mut raw, &self.ds_ln_g);
        write_f32s(&mut raw, &self.ds_ln_b);

        for block in &self.blocks {
            write_f32s(&mut raw, &block.dw_w);
            write_f32s(&mut raw, &block.dw_b);
            write_f32s(&mut raw, &block.ln_g);
            write_f32s(&mut raw, &block.ln_b);
            write_qmat(&mut raw, &block.pw1_w, cfg.hidden, cfg.expand);
            write_f32s(&mut raw, &block.pw1_b);
            write_qmat(&mut raw, &block.pw2_w, cfg.expand, cfg.hidden);
            write_f32s(&mut raw, &block.pw2_b);
        }

        write_f32s(&mut raw, &self.head_ln_g);
        write_f32s(&mut raw, &self.head_ln_b);
        write_qmat(&mut raw, &self.head_spec_w, cfg.hidden, SPECTRAL_DIM);
        write_f32s(&mut raw, &self.head_spec_b);
        write_f32s(&mut raw, &self.head_gate_w);
        raw.extend_from_slice(&self.head_gate_b.to_le_bytes());

        let mut enc = GzEncoder::new(Vec::new(), Compression::best());
        enc.write_all(&raw)?;
        enc.finish()
    }

    /// Loads a model from gzipped or raw `DSWM` bytes, dequantizing INT8
    /// weights once into contiguous f32 buffers.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let raw = if bytes.starts_with(&[0x1f, 0x8b]) {
            let mut out = Vec::new();
            GzDecoder::new(bytes)
                .read_to_end(&mut out)
                .map_err(|e| format!("gzip decode failed: {e}"))?;
            out
        } else {
            bytes.to_vec()
        };
        let mut cursor = &raw[..];
        let magic = read_bytes(&mut cursor, 4)?;
        if magic != MODEL_MAGIC {
            return Err("not a DSWM swipe model".into());
        }
        let version = read_u32(&mut cursor)?;
        if version != MODEL_VERSION {
            return Err(format!("unsupported swipe model version {version}"));
        }
        let stem_ch = read_u32(&mut cursor)? as usize;
        let hidden = read_u32(&mut cursor)? as usize;
        let expand = read_u32(&mut cursor)? as usize;
        let num_blocks = read_u32(&mut cursor)? as usize;
        let mut dilations = [0usize; 8];
        for slot in &mut dilations {
            *slot = read_u32(&mut cursor)? as usize;
        }
        if num_blocks > 8 || stem_ch == 0 || hidden == 0 || expand == 0 {
            return Err("invalid swipe model dimensions".into());
        }
        let config = SwipeConfig {
            stem_ch,
            hidden,
            expand,
            num_blocks,
            dilations,
        };

        let stem_w = read_qmat(&mut cursor, KERNEL * IN_CH, stem_ch)?;
        let stem_b = read_f32s(&mut cursor, stem_ch)?;
        let stem_ln_g = read_f32s(&mut cursor, stem_ch)?;
        let stem_ln_b = read_f32s(&mut cursor, stem_ch)?;

        let ds_dw_w = read_f32s(&mut cursor, KERNEL * stem_ch)?;
        let ds_dw_b = read_f32s(&mut cursor, stem_ch)?;
        let ds_pw_w = read_qmat(&mut cursor, stem_ch, hidden)?;
        let ds_pw_b = read_f32s(&mut cursor, hidden)?;
        let ds_ln_g = read_f32s(&mut cursor, hidden)?;
        let ds_ln_b = read_f32s(&mut cursor, hidden)?;

        let mut blocks = Vec::with_capacity(num_blocks);
        for index in 0..num_blocks {
            blocks.push(TcnBlock {
                dilation: dilations[index].max(1),
                dw_w: read_f32s(&mut cursor, KERNEL * hidden)?,
                dw_b: read_f32s(&mut cursor, hidden)?,
                ln_g: read_f32s(&mut cursor, hidden)?,
                ln_b: read_f32s(&mut cursor, hidden)?,
                pw1_w: read_qmat(&mut cursor, hidden, expand)?,
                pw1_b: read_f32s(&mut cursor, expand)?,
                pw2_w: read_qmat(&mut cursor, expand, hidden)?,
                pw2_b: read_f32s(&mut cursor, hidden)?,
            });
        }

        let head_ln_g = read_f32s(&mut cursor, hidden)?;
        let head_ln_b = read_f32s(&mut cursor, hidden)?;
        let head_spec_w = read_qmat(&mut cursor, hidden, SPECTRAL_DIM)?;
        let head_spec_b = read_f32s(&mut cursor, SPECTRAL_DIM)?;
        let head_gate_w = read_f32s(&mut cursor, hidden)?;
        let head_gate_b = read_f32s(&mut cursor, 1)?[0];

        Ok(Self {
            config,
            stem_w,
            stem_b,
            stem_ln_g,
            stem_ln_b,
            ds_dw_w,
            ds_dw_b,
            ds_pw_w,
            ds_pw_b,
            ds_ln_g,
            ds_ln_b,
            blocks,
            head_ln_g,
            head_ln_b,
            head_spec_w,
            head_spec_b,
            head_gate_w,
            head_gate_b,
        })
    }
}

fn write_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn write_f32s(buf: &mut Vec<u8>, vals: &[f32]) {
    for &v in vals {
        buf.extend_from_slice(&v.to_le_bytes());
    }
}

/// Per-column symmetric INT8 quantization: stores `cols` f32 scales followed
/// by `rows * cols` i8 values.
fn write_qmat(buf: &mut Vec<u8>, vals: &[f32], rows: usize, cols: usize) {
    debug_assert_eq!(vals.len(), rows * cols);
    let mut scales = vec![0.0f32; cols];
    for c in 0..cols {
        let mut max_abs = 0.0f32;
        for r in 0..rows {
            let a = vals[r * cols + c].abs();
            if a > max_abs {
                max_abs = a;
            }
        }
        scales[c] = if max_abs > 1e-12 { max_abs / 127.0 } else { 1.0 };
    }
    write_f32s(buf, &scales);
    for r in 0..rows {
        for c in 0..cols {
            let q = (vals[r * cols + c] / scales[c]).round().clamp(-127.0, 127.0) as i8;
            buf.push(q as u8);
        }
    }
}

fn read_bytes<'a>(cursor: &mut &'a [u8], len: usize) -> Result<&'a [u8], String> {
    if cursor.len() < len {
        return Err("unexpected end of swipe model".into());
    }
    let (head, tail) = cursor.split_at(len);
    *cursor = tail;
    Ok(head)
}

fn read_u32(cursor: &mut &[u8]) -> Result<u32, String> {
    let b = read_bytes(cursor, 4)?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_f32s(cursor: &mut &[u8], count: usize) -> Result<Vec<f32>, String> {
    let b = read_bytes(cursor, count * 4)?;
    let mut out = Vec::with_capacity(count);
    for chunk in b.chunks_exact(4) {
        out.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Ok(out)
}

fn read_qmat(cursor: &mut &[u8], rows: usize, cols: usize) -> Result<Vec<f32>, String> {
    let scales = read_f32s(cursor, cols)?;
    let qbytes = read_bytes(cursor, rows * cols)?;
    let mut out = vec![0.0f32; rows * cols];
    for r in 0..rows {
        let row_q = &qbytes[r * cols..(r + 1) * cols];
        let row_out = &mut out[r * cols..(r + 1) * cols];
        for c in 0..cols {
            row_out[c] = (row_q[c] as i8) as f32 * scales[c];
        }
    }
    Ok(out)
}

/// Tuning parameters for CTC trie beam search over [`Lexicon`].
#[derive(Clone, Copy, Debug)]
pub struct SwipeDecodeConfig {
    /// Active trie states kept after each frame.
    pub beam_width: usize,
    /// Top non-blank keys explored per frame.
    pub top_keys: usize,
    /// Weight on `frequency / 255.0` added to final word log-score.
    pub freq_weight: f32,
    /// Smaller weight on `node.best / 255.0` used only during beam pruning.
    pub lookahead_weight: f32,
    /// Log-penalty when crossing an apostrophe node not typed on the letters layer.
    pub apostrophe_penalty: f32,
    /// Maximum number of suggestions returned (including top-1).
    pub max_results: usize,
}

impl Default for SwipeDecodeConfig {
    fn default() -> Self {
        Self {
            beam_width: 40,
            top_keys: 8,
            freq_weight: 5.0,
            lookahead_weight: 1.0,
            apostrophe_penalty: 0.25,
            max_results: 5,
        }
    }
}

/// Ranked word candidates decoded from one swipe gesture.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SwipePrediction {
    /// Best candidate word (empty if nothing valid could be decoded).
    pub best: Option<String>,
    /// Alternative candidates, best first (never repeating `best`).
    pub suggestions: Vec<String>,
}

impl SwipePrediction {
    /// Up to `slots` candidates for the suggestion strip (`best` first).
    pub fn strip(&self, slots: usize) -> impl Iterator<Item = &str> {
        self.best
            .as_deref()
            .into_iter()
            .chain(self.suggestions.iter().map(String::as_str))
            .take(slots)
    }
}

#[inline(always)]
fn log_add_exp(a: f32, b: f32) -> f32 {
    if a == f32::NEG_INFINITY {
        return b;
    }
    if b == f32::NEG_INFINITY {
        return a;
    }
    let (hi, lo) = if a >= b { (a, b) } else { (b, a) };
    let diff = lo - hi;
    if diff < -16.0 {
        hi
    } else {
        hi + diff.exp().ln_1p()
    }
}

#[derive(Clone, Copy, Debug)]
struct BeamState {
    node: u32,
    pb: f32,
    pnb: f32,
}

impl BeamState {
    #[inline(always)]
    fn total(self) -> f32 {
        log_add_exp(self.pb, self.pnb)
    }
}

const POOL_BUCKETS: usize = 2048;
const POOL_MASK: usize = POOL_BUCKETS - 1;

/// Open-addressed, generation-stamped hash table for zero-allocation CTC beam
/// merging (replaces SipHash `HashMap` on the hot per-frame loop).
struct BeamPool {
    keys: Vec<u32>,
    vals: Vec<u16>,
    gens: Vec<u32>,
    cur_gen: u32,
    states: Vec<BeamState>,
}

impl BeamPool {
    fn new() -> Self {
        Self {
            keys: vec![0; POOL_BUCKETS],
            vals: vec![0; POOL_BUCKETS],
            gens: vec![0; POOL_BUCKETS],
            cur_gen: 1,
            states: Vec::with_capacity(512),
        }
    }

    #[inline]
    fn clear(&mut self) {
        self.states.clear();
        self.cur_gen = self.cur_gen.wrapping_add(1);
        if self.cur_gen == 0 {
            self.gens.fill(0);
            self.cur_gen = 1;
        }
    }

    #[inline(always)]
    fn slot(&mut self, node: u32) -> usize {
        let mut idx = (node.wrapping_mul(0x9e37_79b1) >> 21) as usize & POOL_MASK;
        let g = self.cur_gen;
        loop {
            if self.gens[idx] != g {
                let state_idx = self.states.len();
                self.gens[idx] = g;
                self.keys[idx] = node;
                self.vals[idx] = state_idx as u16;
                self.states.push(BeamState {
                    node,
                    pb: f32::NEG_INFINITY,
                    pnb: f32::NEG_INFINITY,
                });
                return state_idx;
            }
            if self.keys[idx] == node {
                return usize::from(self.vals[idx]);
            }
            idx = (idx + 1) & POOL_MASK;
        }
    }

    #[inline(always)]
    fn add_pb(&mut self, node: u32, val: f32) {
        let idx = self.slot(node);
        self.states[idx].pb = log_add_exp(self.states[idx].pb, val);
    }

    #[inline(always)]
    fn add_pnb(&mut self, node: u32, val: f32) {
        let idx = self.slot(node);
        self.states[idx].pnb = log_add_exp(self.states[idx].pnb, val);
    }
}

/// Runs CTC prefix beam search over `lexicon` using per-frame `log_probs`
/// (`log_probs[t][0]` = blank, `log_probs[t][k + 1]` = `layout.keys[k]`).
pub fn decode_trie(
    log_probs: &[[f32; MAX_KEYS + 1]; SEQ_OUT],
    lexicon: &Lexicon,
    layout: &SwipeLayout,
    cfg: SwipeDecodeConfig,
) -> SwipePrediction {
    let mut beam = Vec::with_capacity(cfg.beam_width);
    let mut pool = BeamPool::new();
    decode_trie_with_buffers(log_probs, lexicon, layout, cfg, &mut beam, &mut pool)
}

fn decode_trie_with_buffers(
    log_probs: &[[f32; MAX_KEYS + 1]; SEQ_OUT],
    lexicon: &Lexicon,
    layout: &SwipeLayout,
    cfg: SwipeDecodeConfig,
    beam: &mut Vec<BeamState>,
    next_pool: &mut BeamPool,
) -> SwipePrediction {
    let k_count = layout.key_count();
    if k_count == 0 || lexicon.is_empty() {
        return SwipePrediction::default();
    }

    beam.clear();
    beam.push(BeamState {
        node: ROOT,
        pb: 0.0,
        pnb: f32::NEG_INFINITY,
    });

    let mut key_rank: [(f32, usize); MAX_KEYS] = [(f32::NEG_INFINITY, 0); MAX_KEYS];
    let mut active_key = [false; MAX_KEYS];

    for t in 0..SEQ_OUT {
        let lp = &log_probs[t];
        let lp_blank = lp[0];

        // Keep only the top-M keys at this frame, skipping dead keys (< -11).
        for k in 0..k_count {
            key_rank[k] = (lp[k + 1], k);
            active_key[k] = false;
        }
        let m = cfg.top_keys.min(k_count);
        key_rank[..k_count]
            .select_nth_unstable_by(m.saturating_sub(1), |a, b| {
                b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal)
            });
        let mut any_active = false;
        for &(score, k) in &key_rank[..m] {
            if score > -11.0 {
                active_key[k] = true;
                any_active = true;
            }
        }

        next_pool.clear();

        for &state in beam.iter() {
            let total = state.total();

            // 1. Blank: stay on the same trie node.
            next_pool.add_pb(state.node, total + lp_blank);

            // 2. Same-label continuation (no new letter emitted).
            let cur_byte = if state.node == ROOT {
                0
            } else {
                lexicon.node(state.node).byte
            };
            if state.node != ROOT && state.pnb > f32::NEG_INFINITY {
                let k_idx = layout.byte_to_key[usize::from(cur_byte)];
                if k_idx != u8::MAX {
                    let k_lp = lp[usize::from(k_idx) + 1];
                    if k_lp > -14.0 {
                        next_pool.add_pnb(state.node, state.pnb + k_lp);
                    }
                }
            }

            if !any_active {
                continue;
            }

            // 3. Emit a child letter (also stepping freely over apostrophe
            //    children since the letters layer has no apostrophe key).
            let mut expand_children =
                |parent: u32, prev_byte: u8, pb: f32, pnb: f32, pen: f32| -> Option<u32> {
                    let mut apostrophe = None;
                    let mut child = lexicon.node(parent).first_child;
                    while child != NONE {
                        let cnode = *lexicon.node(child);
                        let byte = cnode.byte;
                        if byte == b'\'' && apostrophe.is_none() {
                            apostrophe = Some(child);
                        }
                        if usize::from(byte) < 128 {
                            let k_idx = layout.byte_to_key[usize::from(byte)];
                            if k_idx != u8::MAX && active_key[usize::from(k_idx)] {
                                let emit_lp = lp[usize::from(k_idx) + 1] - pen;
                                let base = if byte == prev_byte {
                                    pb
                                } else {
                                    log_add_exp(pb, pnb)
                                };
                                if base > f32::NEG_INFINITY {
                                    next_pool.add_pnb(child, base + emit_lp);
                                }
                            }
                        }
                        child = cnode.next_sibling;
                    }
                    apostrophe
                };

            // Apostrophe epsilon step: e.g. `don` -> `don'` -> `don't`.
            // Strictly single-step even if `cfg.apostrophe_penalty == 0.0`.
            if let Some(apostrophe) =
                expand_children(state.node, cur_byte, state.pb, state.pnb, 0.0)
            {
                let _ = expand_children(
                    apostrophe,
                    cur_byte,
                    state.pb,
                    state.pnb,
                    cfg.apostrophe_penalty,
                );
            }
        }

        // Prune to top `beam_width` using CTC score + subtree frequency lookahead.
        if next_pool.states.len() > cfg.beam_width {
            let la = cfg.lookahead_weight;
            next_pool
                .states
                .select_nth_unstable_by(cfg.beam_width - 1, |a, b| {
                    let sa = a.total() + la * (f32::from(lexicon.node(a.node).best) / 255.0);
                    let sb = b.total() + la * (f32::from(lexicon.node(b.node).best) / 255.0);
                    sb.partial_cmp(&sa).unwrap_or(Ordering::Equal)
                });
            next_pool.states.truncate(cfg.beam_width);
        }
        beam.clear();
        beam.extend_from_slice(&next_pool.states);
    }

    // Score complete words in the final beam.
    let mut scored: Vec<(f32, u32)> = Vec::new();
    for state in beam.iter() {
        if state.node == ROOT {
            continue;
        }
        let ctc = state.total();
        let node = lexicon.node(state.node);
        for entry in node.entry_start..node.entry_start + u32::from(node.entry_count) {
            if lexicon.is_offensive(entry) {
                continue;
            }
            let freq = f32::from(lexicon.frequency(entry)) / 255.0;
            let score = ctc + cfg.freq_weight * freq;
            scored.push((score, entry));
        }
    }
    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(Ordering::Equal)
            .then(a.1.cmp(&b.1))
    });

    let mut out = SwipePrediction::default();
    let mut seen: Vec<&str> = Vec::with_capacity(cfg.max_results);
    for (_, entry) in scored {
        let word = lexicon.word(entry);
        if seen.contains(&word) {
            continue;
        }
        seen.push(word);
        if out.best.is_none() {
            out.best = Some(word.to_owned());
        } else {
            out.suggestions.push(word.to_owned());
        }
        if seen.len() >= cfg.max_results {
            break;
        }
    }
    out
}

/// Ready-to-run swipe decoder pairing a loaded [`SwipeModel`] with pre-packed
/// cache-friendly weights and a cached [`SwipeLayout`].
pub struct SwipeDecoder {
    pub model: SwipeModel,
    packed: Option<PackedWeights>,
    pub layout: SwipeLayout,
    pub decode: SwipeDecodeConfig,
}

impl SwipeDecoder {
    pub fn new(model: SwipeModel, keyboard: &KeyboardLayout) -> Self {
        let cfg = model.config;
        let packed = (cfg.stem_ch.is_multiple_of(8)
            && cfg.hidden.is_multiple_of(8)
            && cfg.expand.is_multiple_of(8))
        .then(|| PackedWeights::from_model(&model));
        Self {
            layout: SwipeLayout::from_keyboard(keyboard),
            model,
            packed,
            decode: SwipeDecodeConfig::default(),
        }
    }

    /// Loads the built-in INT8 swipe model embedded in the library.
    pub fn bundled(keyboard: &KeyboardLayout) -> Result<Self, String> {
        let model = SwipeModel::from_bytes(crate::SWIPE_MODEL)?;
        Ok(Self::new(model, keyboard))
    }

    pub fn workspace(&self) -> SwipeWorkspace {
        SwipeWorkspace::new(self.model.config)
    }

    fn encode(&self, ws: &mut SwipeWorkspace) {
        if let Some(packed) = &self.packed {
            self.model.encode_features_packed(packed, &self.layout, ws);
        } else {
            self.model.encode_features(&self.layout, ws);
        }
    }

    /// Encodes and decodes `ws.features` directly (reusing packed weights
    /// and workspace beam buffers).
    pub fn decode_prepared_features(
        &self,
        lexicon: &Lexicon,
        ws: &mut SwipeWorkspace,
    ) -> SwipePrediction {
        self.encode(ws);
        decode_trie_with_buffers(
            &ws.log_probs,
            lexicon,
            &self.layout,
            self.decode,
            &mut ws.beam,
            &mut ws.pool,
        )
    }

    pub fn predict(
        &self,
        samples: &[SwipeSample],
        lexicon: &Lexicon,
        ws: &mut SwipeWorkspace,
    ) -> SwipePrediction {
        if samples.len() < 2 {
            return SwipePrediction::default();
        }
        extract_features_with_scratch(
            samples,
            &self.layout,
            &mut ws.u,
            &mut ws.v,
            &mut ws.ms,
            &mut ws.cum,
            &mut ws.features,
        );
        self.decode_prepared_features(lexicon, ws)
    }

    /// Predicts from normalized `[0, 1]^2` coordinates directly (e.g. FUTO
    /// dataset evaluation).
    pub fn predict_uv(
        &self,
        u: &[f32],
        v: &[f32],
        ms: &[u32],
        lexicon: &Lexicon,
        ws: &mut SwipeWorkspace,
    ) -> SwipePrediction {
        if u.len() < 2 {
            return SwipePrediction::default();
        }
        extract_features_uv_with_scratch(u, v, ms, &mut ws.cum, &mut ws.features);
        self.decode_prepared_features(lexicon, ws)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matmul_bias_matches_reference() {
        let m = 32;
        let k = 64;
        let n = 96;
        let a: Vec<f32> = (0..m * k).map(|i| ((i * 17) % 29) as f32 * 0.03 - 0.4).collect();
        let b: Vec<f32> = (0..k * n).map(|i| ((i * 31) % 23) as f32 * 0.04 - 0.5).collect();
        let bias: Vec<f32> = (0..n).map(|i| i as f32 * 0.01 - 0.2).collect();
        let mut out = vec![0.0f32; m * n];
        matmul_bias(&a, &b, &bias, &mut out, m, k, n);
        let packed = pack_matrix_n8(&b, k, n);
        let mut out_p = vec![0.0f32; m * n];
        matmul_packed_bias(&a, &packed, &bias, &mut out_p, m, k, n);
        for i in 0..m {
            for j in 0..n {
                let mut expected = bias[j];
                for p in 0..k {
                    expected += a[i * k + p] * b[p * n + j];
                }
                assert!(
                    (out[i * n + j] - expected).abs() < 1e-4,
                    "mismatch at ({i},{j}): {} vs {expected}",
                    out[i * n + j]
                );
                assert!(
                    (out_p[i * n + j] - expected).abs() < 1e-4,
                    "packed mismatch at ({i},{j}): {} vs {expected}",
                    out_p[i * n + j]
                );
            }
        }
    }

    #[test]
    fn encode_features_packed_matches_unpacked() {
        let model = SwipeModel::from_bytes(crate::SWIPE_MODEL).expect("bundled swipe model");
        let packed = PackedWeights::from_model(&model);
        let kb = KeyboardLayout::phone(632.0, 70.0);
        let sl = SwipeLayout::from_keyboard(&kb);
        let mut ws_unpacked = SwipeWorkspace::new(model.config);
        let mut ws_packed = SwipeWorkspace::new(model.config);

        // Run two trajectories sequentially on the same workspaces to confirm
        // packed/unpacked parity and safe in-place reuse of `ws.x`.
        let trajectories = [
            [
                SwipeSample { x: 5.2, y: 1.0, ms: 0 },
                SwipeSample { x: 2.0, y: 0.0, ms: 80 },
                SwipeSample { x: 8.2, y: 1.0, ms: 160 },
                SwipeSample { x: 8.0, y: 0.0, ms: 240 },
            ],
            [
                SwipeSample { x: 2.2, y: 1.0, ms: 0 },
                SwipeSample { x: 8.0, y: 0.0, ms: 90 },
                SwipeSample { x: 5.5, y: 2.0, ms: 170 },
                SwipeSample { x: 4.0, y: 0.0, ms: 260 },
            ],
        ];

        for samples in &trajectories {
            extract_features(samples, &sl, &mut ws_unpacked.features);
            ws_packed.features = ws_unpacked.features;

            model.encode_features(&sl, &mut ws_unpacked);
            model.encode_features_packed(&packed, &sl, &mut ws_packed);

            for (i, (&u, &p)) in ws_unpacked.spec.iter().zip(&ws_packed.spec).enumerate() {
                assert!(
                    u.is_finite() && p.is_finite() && (u - p).abs() < 1e-3,
                    "spec mismatch at {i}: unpacked={u} packed={p}"
                );
                #[cfg(not(any(target_arch = "aarch64", target_feature = "fma")))]
                assert_eq!(
                    u.to_bits(),
                    p.to_bits(),
                    "spec bit mismatch at {i}: unpacked={u} packed={p}"
                );
            }
            for (t, (&u, &p)) in ws_unpacked.gate.iter().zip(&ws_packed.gate).enumerate() {
                assert!(
                    u.is_finite() && p.is_finite() && (u - p).abs() < 1e-3,
                    "gate mismatch at {t}: unpacked={u} packed={p}"
                );
                #[cfg(not(any(target_arch = "aarch64", target_feature = "fma")))]
                assert_eq!(
                    u.to_bits(),
                    p.to_bits(),
                    "gate bit mismatch at {t}: unpacked={u} packed={p}"
                );
            }
            let classes = sl.key_count() + 1;
            for t in 0..SEQ_OUT {
                for c in 0..classes {
                    let u = ws_unpacked.log_probs[t][c];
                    let p = ws_packed.log_probs[t][c];
                    assert!(
                        u.is_finite() && p.is_finite() && (u - p).abs() < 1e-3,
                        "log_probs[{t}][{c}] mismatch: unpacked={u} packed={p}"
                    );
                    #[cfg(not(any(target_arch = "aarch64", target_feature = "fma")))]
                    assert_eq!(
                        u.to_bits(),
                        p.to_bits(),
                        "log_probs[{t}][{c}] bit mismatch: unpacked={u} packed={p}"
                    );
                }
            }
        }
    }

    #[test]
    fn predict_and_predict_uv_reuse_workspace_scratch_buffers() {
        let kb = KeyboardLayout::phone(632.0, 70.0);
        let decoder = SwipeDecoder::bundled(&kb).expect("bundled swipe model");
        let lexicon = Lexicon::parse("hello\t180\nworld\t180\ndon't\t190\n").unwrap();
        let mut ws = decoder.workspace();

        let make_samples = |count: usize| -> Vec<SwipeSample> {
            (0..count)
                .map(|i| {
                    let frac = i as f32 / (count - 1) as f32;
                    SwipeSample {
                        x: 1.0 + frac * 7.0,
                        y: 0.2 + (frac * PI).sin() * 1.6,
                        ms: (i as u32) * 5,
                    }
                })
                .collect()
        };

        let long_samples = make_samples(200);
        let short_samples = make_samples(12);
        let mut expected = [0.0f32; SEQ_IN * IN_CH];

        decoder.predict(&long_samples, &lexicon, &mut ws);
        extract_features(&long_samples, &decoder.layout, &mut expected);
        for (i, (&got, &want)) in ws.features.iter().zip(&expected).enumerate() {
            assert_eq!(got.to_bits(), want.to_bits(), "long predict feature {i}");
        }
        let cap_u = ws.u.capacity();
        let cap_v = ws.v.capacity();
        let cap_ms = ws.ms.capacity();
        let cap_cum = ws.cum.capacity();
        assert!(cap_u >= 200 && cap_v >= 200 && cap_ms >= 200 && cap_cum >= 200);

        decoder.predict(&short_samples, &lexicon, &mut ws);
        extract_features(&short_samples, &decoder.layout, &mut expected);
        for (i, (&got, &want)) in ws.features.iter().zip(&expected).enumerate() {
            assert_eq!(got.to_bits(), want.to_bits(), "short predict feature {i}");
        }
        assert_eq!(ws.u.len(), short_samples.len());
        assert_eq!(ws.u.capacity(), cap_u);
        assert_eq!(ws.v.capacity(), cap_v);
        assert_eq!(ws.ms.capacity(), cap_ms);
        assert_eq!(ws.cum.capacity(), cap_cum);

        let u_uv: Vec<f32> = (0..18).map(|i| 0.1 + (i as f32) * 0.04).collect();
        let v_uv: Vec<f32> = (0..18).map(|i| 0.2 + (i as f32) * 0.03).collect();
        let ms_uv: Vec<u32> = (0..18).map(|i| (i as u32) * 12).collect();
        decoder.predict_uv(&u_uv, &v_uv, &ms_uv, &lexicon, &mut ws);
        extract_features_uv(&u_uv, &v_uv, &ms_uv, &mut expected);
        for (i, (&got, &want)) in ws.features.iter().zip(&expected).enumerate() {
            assert_eq!(got.to_bits(), want.to_bits(), "predict_uv feature {i}");
        }
        assert_eq!(ws.cum.len(), u_uv.len());
        assert_eq!(ws.cum.capacity(), cap_cum);
    }

    #[test]
    fn qwerty_layout_matches_futo_normalized_coords() {
        let kb = KeyboardLayout::phone(632.0, 70.0);
        let sl = SwipeLayout::from_keyboard(&kb);
        let find = |b: u8| -> (f32, f32) {
            let idx = sl.byte_to_key[usize::from(b)] as usize;
            sl.centers[idx]
        };
        let (qu, qv) = find(b'q');
        let (pu, pv) = find(b'p');
        let (au, av) = find(b'a');
        let (zu, zv) = find(b'z');
        assert!((qu - 0.05).abs() < 1e-3 && (qv - 1.0 / 6.0).abs() < 1e-3);
        assert!((pu - 0.95).abs() < 1e-3 && (pv - 1.0 / 6.0).abs() < 1e-3);
        assert!((au - 0.10).abs() < 1e-2 && (av - 0.5).abs() < 1e-3);
        assert!((zu - 0.20).abs() < 1e-2 && (zv - 5.0 / 6.0).abs() < 1e-3);
    }

    #[test]
    fn ctc_trie_decoder_handles_doubles_and_apostrophes() {
        let lexicon = Lexicon::parse("hello\t180\nhelp\t160\ndon't\t190\ndont\t10\n").unwrap();
        let kb = KeyboardLayout::phone(632.0, 70.0);
        let sl = SwipeLayout::from_keyboard(&kb);

        let make_probs = |seq: &[Option<u8>]| -> [[f32; MAX_KEYS + 1]; SEQ_OUT] {
            let mut lp = [[-12.0f32; MAX_KEYS + 1]; SEQ_OUT];
            for t in 0..SEQ_OUT {
                let target = seq.get(t).copied().flatten();
                let cls = match target {
                    None => 0,
                    Some(b) => usize::from(sl.byte_to_key[usize::from(b)]) + 1,
                };
                lp[t][cls] = -0.05;
            }
            lp
        };

        // "hello" needs a blank between the two 'l's.
        let hello_lp = make_probs(&[
            Some(b'h'),
            None,
            Some(b'e'),
            None,
            Some(b'l'),
            None,
            Some(b'l'),
            None,
            Some(b'o'),
        ]);
        let pred = decode_trie(&hello_lp, &lexicon, &sl, SwipeDecodeConfig::default());
        assert_eq!(pred.best.as_deref(), Some("hello"));

        // "don't" swiped as d-o-n-t (no apostrophe key).
        let dont_lp = make_probs(&[Some(b'd'), None, Some(b'o'), None, Some(b'n'), None, Some(b't')]);
        let pred = decode_trie(&dont_lp, &lexicon, &sl, SwipeDecodeConfig::default());
        assert_eq!(pred.best.as_deref(), Some("don't"));
    }

    #[test]
    fn ctc_trie_decoder_single_step_apostrophe_with_zero_penalty() {
        let lexicon = Lexicon::parse(
            "don\t100\ndone\t180\ndon't\t190\ndon''t\t255\ndont\t10\n'cause\t200\n''cause\t255\ncause\t10\n",
        )
        .unwrap();
        let kb = KeyboardLayout::phone(632.0, 70.0);
        let sl = SwipeLayout::from_keyboard(&kb);

        let make_probs = |seq: &[Option<u8>]| -> [[f32; MAX_KEYS + 1]; SEQ_OUT] {
            let mut lp = [[-12.0f32; MAX_KEYS + 1]; SEQ_OUT];
            for t in 0..SEQ_OUT {
                let target = seq.get(t).copied().flatten();
                let cls = match target {
                    None => 0,
                    Some(b) => usize::from(sl.byte_to_key[usize::from(b)]) + 1,
                };
                lp[t][cls] = -0.05;
            }
            lp
        };

        let cfg = SwipeDecodeConfig {
            apostrophe_penalty: 0.0,
            ..SwipeDecodeConfig::default()
        };

        // Single apostrophe expands with zero penalty, while double apostrophe
        // ("don''t") stays unreachable.
        let dont_lp = make_probs(&[
            Some(b'd'),
            None,
            Some(b'o'),
            None,
            Some(b'n'),
            None,
            Some(b't'),
        ]);
        let pred = decode_trie(&dont_lp, &lexicon, &sl, cfg);
        assert_eq!(pred.best.as_deref(), Some("don't"));
        assert!(pred.suggestions.iter().any(|w| w == "dont"));
        assert!(pred.strip(cfg.max_results).all(|w| w != "don''t"));

        // Sibling letters alongside an apostrophe child still decode normally.
        let done_lp = make_probs(&[
            Some(b'd'),
            None,
            Some(b'o'),
            None,
            Some(b'n'),
            None,
            Some(b'e'),
        ]);
        let pred = decode_trie(&done_lp, &lexicon, &sl, cfg);
        assert_eq!(pred.best.as_deref(), Some("done"));

        // Leading apostrophe at ROOT is also strictly single-step.
        let cause_lp = make_probs(&[
            Some(b'c'),
            None,
            Some(b'a'),
            None,
            Some(b'u'),
            None,
            Some(b's'),
            None,
            Some(b'e'),
        ]);
        let pred = decode_trie(&cause_lp, &lexicon, &sl, cfg);
        assert_eq!(pred.best.as_deref(), Some("'cause"));
        assert!(pred.suggestions.iter().any(|w| w == "cause"));
        assert!(pred.strip(cfg.max_results).all(|w| w != "''cause"));
    }
}
