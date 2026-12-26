//! Draw records for the composer's shaders (`shaders/draw.glsl`): what each
//! scene entry samples, where it lands and how it is clipped. Pure math, no
//! Vulkan. Coordinates follow the engine's composition exactly:
//!
//! - Target pixels are Impeller's for the output's wrapped FBO, which renders
//!   without the GLES offscreen flip: target row `y` is memory row `H - y`.
//!   Vulkan addresses memory rows directly, so every record maps through
//!   `ndc_from_target`, which carries that flip.
//! - Slice storage is in Impeller slice coordinates; `bottom_up` storage was
//!   rendered like the output (row `y` at memory row `Hs - y`), other storage
//!   top-down.
//! - Client buffers are top-down.

use denial_flutter_engine::scene::{
    Clip, EntryLocal, FrozenFrost, Material, Matrix3, Rect, SliceBlit, WindowStyle,
};

pub(super) const KIND_SLICE: u32 = 0;
pub(super) const KIND_TEXTURE: u32 = 1;
pub(super) const KIND_WINDOW: u32 = 2;

// The cases a compose or glass pipeline draws: `shaders/features.glsl`, bit
// for bit. A batch's pipeline is specialized for the union of its draws'.
/// Slices and client textures.
pub(super) const FEATURE_SLICE: u32 = 0x1;
/// Windows.
pub(super) const FEATURE_WINDOW: u32 = 0x2;
/// Clipped; by more than one clip; by a path; by a rounded rectangle.
pub(super) const FEATURE_CLIP: u32 = 0x4;
pub(super) const FEATURE_CLIPS: u32 = 0x8;
pub(super) const FEATURE_PATH: u32 = 0x10;
pub(super) const FEATURE_RRECT: u32 = 0x20;
/// A colour grade or app look.
pub(super) const FEATURE_GRADE: u32 = 0x40;
/// A presentation's backing strip.
pub(super) const FEATURE_STRIP: u32 = 0x80;
/// A window frame around its content.
pub(super) const FEATURE_FRAME: u32 = 0x100;
/// Glass rather than plain frost; its dispersion; a colour transform that
/// is not the identity; a blur turned off the target's axes; frozen glass's
/// overlay; a window material's own bounds.
pub(super) const FEATURE_GLASS: u32 = 0x200;
pub(super) const FEATURE_DISPERSION: u32 = 0x400;
pub(super) const FEATURE_COLOR: u32 = 0x800;
pub(super) const FEATURE_SHAPED: u32 = 0x1000;
pub(super) const FEATURE_OVERLAY: u32 = 0x2000;
pub(super) const FEATURE_BOUNDS: u32 = 0x4000;
/// A colour grade of a layered window's own layer.
pub(super) const FEATURE_LAYER_GRADE: u32 = 0x8000;
pub(super) const FEATURE_LAYER_PLANES: u32 = 0x1_0000;
/// A non-identity scrim affine (`frost_scale != 1` or `frost_bias != 0`) on `sampleFrost`.
pub(super) const FEATURE_FROST_AFFINE: u32 = 0x2_0000;
/// Glass bevel wider than at least one corner radius (`bevel > radius`).
pub(super) const FEATURE_WIDE_BEVEL: u32 = 0x4_0000;
/// Glass wide bevel with sharp or small corners (`radius < 0.25 * bevel`).
pub(super) const FEATURE_SQUARE_BEVEL: u32 = 0x8_0000;
/// Every case: the program as built, without specialization.
pub(super) const FEATURES_ALL: u32 = u32::MAX;

/// The clip cases of the `count` clips from `first` in the frame's `clips`.
fn clip_features(clips: &[ClipRecord], first: u32, count: u32) -> u32 {
    if count == 0 {
        return 0;
    }
    let mut features = FEATURE_CLIP;
    if count > 1 {
        features |= FEATURE_CLIPS;
    }
    let first = first as usize;
    match clips.get(first..first + count as usize) {
        Some(run) => {
            for clip in run {
                if clip.path[3] != 0 {
                    features |= FEATURE_PATH;
                }
                if clip.radii_top != [0.0; 4] || clip.radii_bottom != [0.0; 4] {
                    features |= FEATURE_RRECT;
                }
            }
            features
        }
        // A run past the frame's clips: assume every kind.
        None => features | FEATURE_PATH | FEATURE_RRECT,
    }
}

/// Exact ray-crossing point-in-polygon test matching `clip_coverage.glsl`'s
/// `pathCoverage` (half-open vertical span, nonzero or even-odd fill rule).
#[cfg(test)]
fn point_in_path(edges: &[[f32; 4]], even_odd: bool, px: f32, py: f32) -> bool {
    crate::path_simd::point_in_path_scalar(edges, even_odd, px, py)
}

/// Computes a provably sound axis-aligned rectangle strictly inside a polygon
/// (`edges`) with at least `pad` clearance from every polygon edge, using the
/// Jordan Curve Theorem: no edge intersects the padded box and its center is
/// inside the polygon, so every pixel inside the returned rectangle has
/// `pathCoverage == 1.0` and `evalPathCoverage(aa=true) == 1.0`.
///
/// Requires `edges.len() >= 5` so trivial 4-edge box paths used by reference
/// tests are left untouched while wavy reveal/liquid polygons (15-64 edges)
/// expose their large flat interiors to zero-SSBO fast paths.
#[inline(always)]
pub(super) fn path_inscribed_interior(
    bounds: [f32; 4],
    edges: &[[f32; 4]],
    even_odd: bool,
    pad: f32,
) -> Option<[f32; 4]> {
    crate::path_simd::path_inscribed_interior(bounds, edges, even_odd, pad)
}

/// One clip; std430 layout of `Clip` in `shaders/clip.glsl`. A frame's
/// clips live in their own buffer, and each draw or glass record names its
/// run of them with a `ClipSpan`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ClipRecord {
    pub(super) m0: [f32; 4],
    pub(super) m1: [f32; 4],
    pub(super) m2: [f32; 4],
    pub(super) rect: [f32; 4],
    pub(super) radii_top: [f32; 4],
    pub(super) radii_bottom: [f32; 4],
    /// A path clip: its first edge, edge count, 1 for even-odd, 1 for a
    /// path. Zeros for a rectangle.
    pub(super) path: [u32; 4],
}

impl PartialEq for ClipRecord {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        crate::quad_clip_simd::clip_record_eq(self, other)
    }
}

/// Inverts an axis-aligned upright or quarter-turn 2x3 affine transform
/// (`[r0, r1]`) over `rect`, returning the preimage rectangle.
pub(super) fn invert_axis_aligned_rect(
    r0: [f32; 3],
    r1: [f32; 3],
    rect: [f32; 4],
) -> Option<[f32; 4]> {
    let (x0, x1, y0, y1) = if r0[1] == 0.0 && r1[0] == 0.0 {
        if r0[0] == 0.0 || r1[1] == 0.0 {
            return None;
        }
        (
            (rect[0] - r0[2]) / r0[0],
            (rect[2] - r0[2]) / r0[0],
            (rect[1] - r1[2]) / r1[1],
            (rect[3] - r1[2]) / r1[1],
        )
    } else if r0[0] == 0.0 && r1[1] == 0.0 {
        if r0[1] == 0.0 || r1[0] == 0.0 {
            return None;
        }
        (
            (rect[1] - r1[2]) / r1[0],
            (rect[3] - r1[2]) / r1[0],
            (rect[0] - r0[2]) / r0[1],
            (rect[2] - r0[2]) / r0[1],
        )
    } else {
        return None;
    };
    Some([x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)])
}

/// Linearly remaps `uv` from `quad` onto `sub`, leaving `uv` unchanged if
/// `quad` is degenerate.
pub(super) fn remap_uv_oriented(
    quad: [f32; 4],
    uv: [f32; 4],
    sub: [f32; 4],
    swap_uv: bool,
) -> [f32; 4] {
    let qw = quad[2] - quad[0];
    let qh = quad[3] - quad[1];
    if qw > 0.0 && qh > 0.0 {
        if swap_uv {
            let du = (uv[2] - uv[0]) / qh;
            let dv = (uv[3] - uv[1]) / qw;
            [
                uv[0] + (sub[1] - quad[1]) * du,
                uv[1] + (sub[0] - quad[0]) * dv,
                uv[0] + (sub[3] - quad[1]) * du,
                uv[1] + (sub[2] - quad[0]) * dv,
            ]
        } else {
            let du = (uv[2] - uv[0]) / qw;
            let dv = (uv[3] - uv[1]) / qh;
            [
                uv[0] + (sub[0] - quad[0]) * du,
                uv[1] + (sub[1] - quad[1]) * dv,
                uv[0] + (sub[2] - quad[0]) * du,
                uv[1] + (sub[3] - quad[1]) * dv,
            ]
        }
    } else {
        uv
    }
}

/// Target-pixel to clip-space transform for an affine upright or quarter-turn
/// clip (`ClipRecord::target_transform`).
struct TargetClipTransform {
    r0: [f32; 3],
    r1: [f32; 3],
}

impl TargetClipTransform {
    /// Maps clip-space rectangle `rect` to target-pixel bounds.
    fn to_target(&self, rect: [f32; 4]) -> Option<[f32; 4]> {
        if rect[2] <= rect[0] || rect[3] <= rect[1] {
            return None;
        }
        invert_axis_aligned_rect(self.r0, self.r1, rect)
    }

    fn scale(&self) -> (f32, f32) {
        (
            self.r0[0].abs() + self.r0[1].abs(),
            self.r1[0].abs() + self.r1[1].abs(),
        )
    }
}

impl ClipRecord {
    pub(super) fn rect(rect: [f32; 4]) -> Self {
        Self {
            m0: [1.0, 0.0, 0.0, 0.0],
            m1: [0.0, 1.0, 0.0, 0.0],
            m2: [0.0, 0.0, 1.0, 0.0],
            rect,
            radii_top: [0.0; 4],
            radii_bottom: [0.0; 4],
            path: [0; 4],
        }
    }

    pub(super) fn rrect(rect: [f32; 4], radii_top: [f32; 4], radii_bottom: [f32; 4]) -> Self {
        let r = Rect {
            left: rect[0],
            top: rect[1],
            right: rect[2],
            bottom: rect[3],
        };
        let [ul, ur, lr, ll] = fitted_radii(
            &r,
            [
                [radii_top[0], radii_top[1]],
                [radii_top[2], radii_top[3]],
                [radii_bottom[0], radii_bottom[1]],
                [radii_bottom[2], radii_bottom[3]],
            ],
        );
        Self {
            radii_top: [ul[0], ul[1], ur[0], ur[1]],
            radii_bottom: [lr[0], lr[1], ll[0], ll[1]],
            ..Self::rect(rect)
        }
    }

    pub(super) fn oval(rect: [f32; 4]) -> Self {
        let rx = (rect[2] - rect[0]).abs() * 0.5;
        let ry = (rect[3] - rect[1]).abs() * 0.5;
        Self::rrect(rect, [rx, ry, rx, ry], [rx, ry, rx, ry])
    }

    #[cfg(test)]
    pub(super) fn path_clip(bounds: [f32; 4], first: u32, count: u32) -> Self {
        Self {
            path: [first, count, 0, 1],
            ..Self::rect(bounds)
        }
    }

    pub(super) fn path_clip_fill(
        bounds: [f32; 4],
        first: u32,
        count: u32,
        even_odd: bool,
    ) -> Self {
        Self {
            path: [first, count, u32::from(even_odd), 1],
            ..Self::rect(bounds)
        }
    }

    /// Returns a copy with buffer-offset indices zeroed for stable frost
    /// fingerprinting.
    pub(super) fn normalized_for_hash(&self) -> Self {
        let mut copy = *self;
        copy.path[0] = 0;
        copy
    }

    /// Feeds every field except the buffer-offset `path[0]` into `state`
    /// without copying the 112-byte record.
    #[inline(always)]
    pub(super) fn hash_fields(&self, state: &mut impl std::hash::Hasher) {
        const PATH_OFF: usize = std::mem::offset_of!(ClipRecord, path);
        const _: () = assert!(PATH_OFF == 96);
        let bytes = as_bytes(self);
        state.write(&bytes[..PATH_OFF]);
        state.write_u64(u64::from(self.path[1]) | (u64::from(self.path[2]) << 32));
        state.write_u32(self.path[3]);
    }

    /// When this clip's transform is axis-aligned with positive scale, returns
    /// `(scene_rect, inv_sx, inv_sy)` mapping clip-space bounds to scene space.
    #[inline(always)]
    fn axis_aligned_scene_space(&self) -> Option<([f32; 4], f32, f32)> {
        crate::quad_clip_simd::clip_axis_aligned_scene_space(self)
    }

    /// Composes `self` with `scene_from_target` when the result is an affine
    /// upright or quarter-turn transform from target pixels to clip space.
    fn target_transform(&self, scene_from_target: &[[f32; 4]; 3]) -> Option<TargetClipTransform> {
        let m = [self.m0, self.m1, self.m2];
        let mul = |row: usize, col: usize| {
            m[row][0] * scene_from_target[0][col]
                + m[row][1] * scene_from_target[1][col]
                + m[row][2] * scene_from_target[2][col]
        };
        let (t20, t21, t22) = (mul(2, 0), mul(2, 1), mul(2, 2));
        if t20.abs() > 1e-6 || t21.abs() > 1e-6 || t22 <= 1e-6 {
            return None;
        }
        let inv_w = 1.0 / t22;
        let (t00, t01, t02) = (mul(0, 0) * inv_w, mul(0, 1) * inv_w, mul(0, 2) * inv_w);
        let (t10, t11, t12) = (mul(1, 0) * inv_w, mul(1, 1) * inv_w, mul(1, 2) * inv_w);
        let upright =
            t01.abs() <= 1e-6 && t10.abs() <= 1e-6 && t00.abs() > 1e-6 && t11.abs() > 1e-6;
        let turned =
            t00.abs() <= 1e-6 && t11.abs() <= 1e-6 && t01.abs() > 1e-6 && t10.abs() > 1e-6;
        let (r0, r1) = if upright {
            ([t00, 0.0, t02], [0.0, t11, t12])
        } else if turned {
            ([0.0, t01, t02], [t10, 0.0, t12])
        } else {
            return None;
        };
        Some(TargetClipTransform { r0, r1 })
    }

    #[inline(always)]
    fn is_hard(&self) -> bool {
        crate::quad_clip_simd::clip_radii_zero(&self.radii_top, &self.radii_bottom)
    }

    /// Maximum corner radius along each side: `[left, top, right, bottom]`.
    fn side_radii(&self) -> [f32; 4] {
        [
            self.radii_top[0].max(self.radii_bottom[2]),
            self.radii_top[1].max(self.radii_top[3]),
            self.radii_top[2].max(self.radii_bottom[0]),
            self.radii_bottom[1].max(self.radii_bottom[3]),
        ]
    }

    /// The two corner-free interior cross bars (horizontal, vertical) of `r`,
    /// inset by `margin` and side radii scaled by `(sx, sy)`.
    /// Axis-aligned rectangles guaranteed to lie strictly inside this rounded
    /// rectangle (clearing every corner arc plus `margin`): the horizontal bar,
    /// the vertical bar, and the 45-degree corner-arc inscribed rectangle
    /// (which remains non-empty even for full circles where both cross bars
    /// collapse to zero area).
    fn inscribed_bars(&self, r: [f32; 4], sx: f32, sy: f32, margin: f32) -> [[f32; 4]; 3] {
        let [left_r, top_r, right_r, bot_r] = self.side_radii();
        // 1 - 1/sqrt(2) = 0.29289322; 0.293 is strictly conservative on every
        // quarter-ellipse corner arc.
        const DIAG_INSET: f32 = 0.293;
        [
            [
                r[0] + margin,
                r[1] + top_r * sy + margin,
                r[2] - margin,
                r[3] - bot_r * sy - margin,
            ],
            [
                r[0] + left_r * sx + margin,
                r[1] + margin,
                r[2] - right_r * sx - margin,
                r[3] - margin,
            ],
            [
                r[0] + left_r * sx * DIAG_INSET + margin,
                r[1] + top_r * sy * DIAG_INSET + margin,
                r[2] - right_r * sx * DIAG_INSET - margin,
                r[3] - bot_r * sy * DIAG_INSET - margin,
            ],
        ]
    }

    /// Whether this clip is an axis-aligned positive-scale rect or rrect (not
    /// a path) that `shape_simple_clipped.vert` can pass in flat varyings.
    pub(super) fn is_axis_aligned_rrect(&self) -> bool {
        self.path[3] == 0 && self.axis_aligned_scene_space().is_some()
    }

    /// Short-circuiting check whether `quad` lies strictly inside any of the
    /// three corner-free inscribed bars of this rounded rectangle.
    #[inline]
    fn quad_inside_inscribed_bars(
        &self,
        quad: [f32; 4],
        r: [f32; 4],
        sx: f32,
        sy: f32,
        margin: f32,
    ) -> bool {
        let [left_r, top_r, right_r, bot_r] = self.side_radii();
        let [ql, qt, qr, qb] = quad;
        let contains = |l: f32, t: f32, ri: f32, b: f32| {
            ri > l && b > t && ql >= l && qt >= t && qr <= ri && qb <= b
        };
        if contains(
            r[0] + margin,
            r[1] + top_r * sy + margin,
            r[2] - margin,
            r[3] - bot_r * sy - margin,
        ) {
            return true;
        }
        if contains(
            r[0] + left_r * sx + margin,
            r[1] + margin,
            r[2] - right_r * sx - margin,
            r[3] - margin,
        ) {
            return true;
        }
        const DIAG_INSET: f32 = 0.293;
        contains(
            r[0] + left_r * sx * DIAG_INSET + margin,
            r[1] + top_r * sy * DIAG_INSET + margin,
            r[2] - right_r * sx * DIAG_INSET - margin,
            r[3] - bot_r * sy * DIAG_INSET - margin,
        )
    }

    /// True when this axis-aligned rect or rounded-rect clip strictly contains
    /// `scene_quad` (with a 2-unit AA/derivative margin), making the clip a
    /// guaranteed no-op (`clipCoverage == 1.0`) across the entire quad.
    pub(super) fn contains_scene_quad(&self, scene_quad: [f32; 4]) -> bool {
        if self.path[3] != 0 {
            return false;
        }
        let Some((sr, inv_sx, inv_sy)) = self.axis_aligned_scene_space() else {
            return false;
        };
        let pad = 2.0 * inv_sx.max(inv_sy).max(1.0);
        self.quad_inside_inscribed_bars(scene_quad, sr, inv_sx, inv_sy, pad)
    }

    /// True when this hard axis-aligned rectangular clip covers the entire
    /// render target `[0, 0, width, height]`, making it a guaranteed no-op for
    /// every fragment on screen.
    pub(super) fn covers_target(
        &self,
        scene_from_target: &[[f32; 4]; 3],
        size: (u32, u32),
    ) -> bool {
        if self.path[3] != 0 || !self.is_hard() {
            return false;
        }
        let Some(xform) = self.target_transform(scene_from_target) else {
            return false;
        };
        let Some(tr) = xform.to_target(self.rect) else {
            return false;
        };
        const EPS: f32 = 1e-3;
        tr[0] <= EPS
            && tr[1] <= EPS
            && tr[2] >= size.0 as f32 - EPS
            && tr[3] >= size.1 as f32 - EPS
    }

    /// True when this axis-aligned antialiased `ClipRRect` encloses the given
    /// scene-space rounded rectangle `(rect, [ul, ur, lr, ll])` so its own
    /// 1px analytic rounded-box AA already enforces every edge and corner.
    /// Hard clips are excluded because they clip sharply at the boundary where
    /// analytic AA reaches 0.5 px outside.
    pub(super) fn encloses_scene_rrect(&self, rect: [f32; 4], radii: [[f32; 2]; 4]) -> bool {
        if self.path[3] != 0 || self.is_hard() {
            return false;
        }
        let Some((sr, inv_sx, inv_sy)) = self.axis_aligned_scene_space() else {
            return false;
        };
        const EPS: f32 = 0.05;
        if sr[0] > rect[0] + EPS
            || sr[1] > rect[1] + EPS
            || sr[2] < rect[2] - EPS
            || sr[3] < rect[3] - EPS
        {
            return false;
        }
        let clip_radii = [
            [self.radii_top[0] * inv_sx, self.radii_top[1] * inv_sy],
            [self.radii_top[2] * inv_sx, self.radii_top[3] * inv_sy],
            [self.radii_bottom[0] * inv_sx, self.radii_bottom[1] * inv_sy],
            [self.radii_bottom[2] * inv_sx, self.radii_bottom[3] * inv_sy],
        ];
        let pad = 2.0 * inv_sx.max(inv_sy).max(1.0);
        // Check each corner: ul (0), ur (1), lr (2), ll (3).
        for (idx, ([crx, cry], [rx, ry])) in clip_radii.into_iter().zip(radii).enumerate() {
            if crx <= 0.0 && cry <= 0.0 {
                continue;
            }
            // If the shape's corner sits strictly inside the clip's corner-free
            // cross bars, this clip corner never touches the shape.
            let outside_corner = match idx {
                0 => rect[0] >= sr[0] + crx + pad || rect[1] >= sr[1] + cry + pad,
                1 => rect[2] <= sr[2] - crx - pad || rect[1] >= sr[1] + cry + pad,
                2 => rect[2] <= sr[2] - crx - pad || rect[3] <= sr[3] - cry - pad,
                _ => rect[0] >= sr[0] + crx + pad || rect[3] <= sr[3] - cry - pad,
            };
            if outside_corner {
                continue;
            }
            // Exact elliptical match when the two corners share the same edges.
            let flush = match idx {
                0 => (sr[0] - rect[0]).abs() <= EPS && (sr[1] - rect[1]).abs() <= EPS,
                1 => (sr[2] - rect[2]).abs() <= EPS && (sr[1] - rect[1]).abs() <= EPS,
                2 => (sr[2] - rect[2]).abs() <= EPS && (sr[3] - rect[3]).abs() <= EPS,
                _ => (sr[0] - rect[0]).abs() <= EPS && (sr[3] - rect[3]).abs() <= EPS,
            };
            if flush && (crx - rx).abs() <= EPS && (cry - ry).abs() <= EPS {
                continue;
            }
            // General circular corner containment: when sr encloses rect and
            // both corners are circular with c <= r, the shape's arc lies
            // wholly inside the clip's arc.
            if (crx - cry).abs() <= EPS
                && (rx - ry).abs() <= EPS
                && crx <= rx + EPS
                && cry <= ry + EPS
            {
                continue;
            }
            return false;
        }
        true
    }

    /// Splits a large unrotated zero-radii solid `rect` clipped by this single
    /// axis-aligned `ClipRRect` into an unclipped corner-free interior rect
    /// (eligible for `ShapeRect` and `cull_after_frosts` splitting) plus up to
    /// two thin rounded corner strips that keep the clip.
    pub(super) fn split_rect_rrect(
        &self,
        rect: [f32; 4],
    ) -> Option<([f32; 4], [Option<[f32; 4]>; 2])> {
        if self.path[3] != 0 || self.is_hard() {
            return None;
        }
        let (sr, inv_sx, inv_sy) = self.axis_aligned_scene_space()?;
        let [cl, ct, cr, cb] = intersect(rect, sr)?;
        let int_edge = |v: f32| (v - v.round()).abs() <= 1e-3;
        let pad = 2.0 * inv_sx.max(inv_sy).max(1.0);
        // Safe horizontal band: left/right must either be strictly inside the
        // clip (with AA margin) or land on integer-aligned clip edges where
        // the straight edge coverage is 1.0 across all interior pixels.
        let lr_safe = (cl >= sr[0] + pad || int_edge(sr[0]))
            && (cr <= sr[2] - pad || int_edge(sr[2]));
        if !lr_safe {
            return None;
        }
        let [_, top_r, _, bot_r] = self.side_radii();
        let (top_r, bot_r) = (top_r * inv_sy, bot_r * inv_sy);
        let inner_t = if top_r > 0.0 {
            (sr[1] + top_r + pad).ceil().max(ct)
        } else {
            ct
        };
        let inner_b = if bot_r > 0.0 {
            (sr[3] - bot_r - pad).floor().min(cb)
        } else {
            cb
        };
        if inner_b <= inner_t {
            return None;
        }
        let body = [cl, inner_t, cr, inner_b];
        let body_area = (cr - cl) * (inner_b - inner_t);
        let full_area = (cr - cl) * (cb - ct);
        if body_area < 65536.0 || body_area < full_area * 0.5 {
            return None;
        }
        let strips = [
            (inner_t > ct).then_some([cl, ct, cr, inner_t]),
            (inner_b < cb).then_some([cl, inner_b, cr, cb]),
        ];
        Some((body, strips))
    }

    pub(super) fn path_inscribed_scene_rect(
        &self,
        edges: &[[f32; 4]],
        pad_scale: f32,
    ) -> Option<[f32; 4]> {
        if self.path[3] == 0 {
            return None;
        }
        let (_, inv_sx, inv_sy) = self.axis_aligned_scene_space()?;
        let first = self.path[0] as usize;
        let count = self.path[1] as usize;
        let slice = edges.get(first..first.checked_add(count)?)?;
        let pad = pad_scale * self.m0[0].max(self.m1[1]).max(1.0);
        let inner = path_inscribed_interior(self.rect, slice, self.path[2] != 0, pad)?;
        Some([
            (inner[0] - self.m0[2]) * inv_sx,
            (inner[1] - self.m1[2]) * inv_sy,
            (inner[2] - self.m0[2]) * inv_sx,
            (inner[3] - self.m1[2]) * inv_sy,
        ])
    }

    /// Evaluates whether an axis-aligned clip can be folded into `quad` (and
    /// optional linear `uv_rect`, with `swap_uv` for quarter-turn quads) on
    /// the CPU, culls `quad` completely, or must stay on the GPU.
    pub(super) fn fold_quad_with_edges(
        &self,
        quad: &mut [f32; 4],
        uv_rect: Option<(&mut [f32; 4], bool)>,
        edges: &[[f32; 4]],
    ) -> ClipFold {
        self.fold_quad_with_inscribed(quad, uv_rect, edges, None)
    }

    /// Like `fold_quad_with_edges`, reusing a precomputed
    /// `path_inscribed_scene_rect(edges, 1.5)` result when provided.
    pub(super) fn fold_quad_with_inscribed(
        &self,
        quad: &mut [f32; 4],
        uv_rect: Option<(&mut [f32; 4], bool)>,
        edges: &[[f32; 4]],
        precomputed_inscribed: Option<Option<[f32; 4]>>,
    ) -> ClipFold {
        // Only handle axis-aligned positive-scale affine clip transforms.
        let Some((sr, inv_sx, inv_sy)) = self.axis_aligned_scene_space() else {
            return ClipFold::Keep;
        };
        let clamp_to =
            |quad: &mut [f32; 4], uv: Option<(&mut [f32; 4], bool)>, box_r: [f32; 4]| -> bool {
                let Some(next) = intersect(*quad, box_r) else {
                    return false;
                };
                if let Some((uv, swap_uv)) = uv {
                    *uv = remap_uv_oriented(*quad, *uv, next, swap_uv);
                }
                *quad = next;
                true
            };
        if self.path[3] != 0 {
            let pad = inv_sx.max(inv_sy);
            let padded = [sr[0] - pad, sr[1] - pad, sr[2] + pad, sr[3] + pad];
            if !clamp_to(quad, uv_rect, padded) {
                return ClipFold::Culled;
            }
            let inner = match precomputed_inscribed {
                Some(cached) => cached,
                None => self.path_inscribed_scene_rect(edges, 1.5),
            };
            if let Some(inner) = inner
                && quad[0] >= inner[0]
                && quad[1] >= inner[1]
                && quad[2] <= inner[2]
                && quad[3] <= inner[3]
            {
                return ClipFold::Drop;
            }
            return ClipFold::Keep;
        }
        if self.is_hard() {
            if !clamp_to(quad, uv_rect, sr) {
                return ClipFold::Culled;
            }
            return ClipFold::Drop;
        }
        // Rounded rectangle clip: cull if disjoint, drop if strictly inside
        // either corner-free cross bar, else tighten quad bounds and keep.
        let eps = 2.0 * inv_sx.max(inv_sy);
        let padded = [sr[0] - eps, sr[1] - eps, sr[2] + eps, sr[3] + eps];
        let Some(next) = intersect(*quad, padded) else {
            return ClipFold::Culled;
        };
        if self.quad_inside_inscribed_bars(*quad, sr, inv_sx, inv_sy, eps) {
            return ClipFold::Drop;
        }
        if let Some((uv, swap_uv)) = uv_rect {
            *uv = remap_uv_oriented(*quad, *uv, next, swap_uv);
        }
        *quad = next;
        ClipFold::Keep
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ClipFold {
    Culled,
    Drop,
    Keep,
}

/// One draw; std430 layout of `Draw` in `shaders/draw.glsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Draw {
    ndc: [[f32; 4]; 3],
    scene: [[f32; 4]; 3],
    quad: [f32; 4],
    uv_x: [f32; 4],
    uv_y: [f32; 4],
    limits: [f32; 4],
    coverage: [f32; 4],
    window: [f32; 4],
    content: [f32; 4],
    frame: [f32; 4],
    params: [f32; 4],
    flags: [u32; 4],
    /// A presentation's backing strip, in texture coordinates; empty
    /// without one (`Strip`).
    strip: [f32; 4],
    /// The first of the draw's `flags[1]` clips in the frame's clip buffer.
    clip_first: u32,
    /// The texel centre that fills the strip, in texture coordinates.
    strip_texel: [f32; 2],
    /// A layered draw: the first of the records of its further layers
    /// (`layered`).
    layers_first: u32,
}

const _: () = assert!(std::mem::size_of::<Draw>() == 288);

/// A run of a frame's clip records: `count` from `first`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ClipSpan {
    pub(super) first: u32,
    pub(super) count: u32,
}

impl ClipSpan {
    pub(super) fn is_empty(self) -> bool {
        self.count == 0
    }
}

/// Appends `clips` to `records`, or reuses `last` when it already holds the
/// exact same run.
pub(super) fn intern_clip_records(
    clips: &[ClipRecord],
    last: ClipSpan,
    records: &mut Vec<ClipRecord>,
) -> ClipSpan {
    if clips.is_empty() {
        return ClipSpan::default();
    }
    let previous = last.first as usize..(last.first + last.count) as usize;
    if last.count as usize == clips.len()
        && records
            .get(previous)
            .is_some_and(|prev| crate::quad_clip_simd::clip_records_eq(prev, clips))
    {
        return last;
    }
    let first = records.len() as u32;
    records.extend_from_slice(clips);
    ClipSpan {
        first,
        count: clips.len() as u32,
    }
}

/// Appends `clips` to a frame's clip records, or reuses the run `last`
/// names when it holds the same records (consecutive draws of one subtree
/// share their clips).
pub(super) fn intern_clips(
    clips: &[Clip],
    last: ClipSpan,
    records: &mut Vec<ClipRecord>,
) -> ClipSpan {
    if clips.is_empty() {
        return ClipSpan::default();
    }
    let first = records.len();
    records.extend(clips.iter().map(clip_record));
    let previous = last.first as usize..(last.first + last.count) as usize;
    if last.count as usize == clips.len()
        && crate::quad_clip_simd::clip_records_eq(&records[previous], &records[first..])
    {
        records.truncate(first);
        return last;
    }
    ClipSpan {
        first: first as u32,
        count: clips.len() as u32,
    }
}

pub(super) const GRADE_NONE: f32 = 0.0;
pub(super) const GRADE_STRAIGHT: f32 = -1.0;
pub(super) const GRADE_LOOK: f32 = -2.0;

/// One client color grade; std430 layout of `ColorGrade` in `shaders/window.glsl`.
/// Reproduces `SCANOUT_FRAGMENT_SHADER` (alpha unpremultiplication, transfer
/// decode, gamut/scale matrix, tone map, gamma 2.2 re-encode, and app 3D look).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct ColorGrade {
    /// Transfer function decode parameters (`decode_params`).
    pub(super) params: [f32; 4],
    /// Column 0 of `to_scene` in `.xyz`, `luma.x` in `.w`.
    pub(super) col0: [f32; 4],
    /// Column 1 of `to_scene` in `.xyz`, `luma.y` in `.w`.
    pub(super) col1: [f32; 4],
    /// Column 2 of `to_scene` in `.xyz`, `luma.z` in `.w`.
    pub(super) col2: [f32; 4],
    /// Content peak, knee, headroom, extended flag.
    pub(super) tone: [f32; 4],
    /// x: alpha_mode (1 premul electrical, 2 premul optical, 3 straight),
    /// y: convert (0 or 1),
    /// z: decode code (0..=8),
    /// w: has_look (0 or 1).
    pub(super) meta: [u32; 4],
}

const _: () = assert!(std::mem::size_of::<ColorGrade>() == 96);

/// Native Vulkan client color grade attached to a draw.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum ClientGrade {
    #[default]
    None,
    /// `AlphaMode::Straight` only (no transform, no look): zero SSBO reads.
    Straight,
    /// App 3D look LUT only (`AlphaMode::PremultipliedElectrical`, no transform):
    /// zero SSBO reads.
    LookOnly,
    /// Full `ColorGrade` record in the frame's binding-7 storage buffer.
    Full(ColorGrade),
}

impl ClientGrade {
    pub(super) fn from_parts(
        transform: Option<denial_color::color_space::SurfaceTransform>,
        alpha: denial_color::color_space::AlphaMode,
        has_look: bool,
    ) -> Self {
        use denial_color::color_space::AlphaMode;
        match (transform, alpha, has_look) {
            (None, AlphaMode::PremultipliedElectrical, false) => Self::None,
            (None, AlphaMode::Straight, false) => Self::Straight,
            (None, AlphaMode::PremultipliedElectrical, true) => Self::LookOnly,
            (transform, alpha, has_look) => {
                let alpha_mode = alpha as u32 + 1;
                let conv = match transform {
                    Some(t) => Some((t.decode as u32, t.params, t.matrix, t.luma, t.tone)),
                    // Alpha premultiplied in linear light needs the gamma 2.2
                    // decode even when the pixels already match the scene.
                    None if alpha == AlphaMode::PremultipliedOptical => Some((
                        0,
                        [2.2, 0.0, 0.0, 0.0],
                        [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                        [0.2126, 0.7152, 0.0722],
                        [1.0, 1.0, 1.0, 0.0],
                    )),
                    None => None,
                };
                let grade = match conv {
                    Some((decode, params, m, luma, tone)) => ColorGrade {
                        params,
                        col0: [m[0], m[1], m[2], luma[0]],
                        col1: [m[3], m[4], m[5], luma[1]],
                        col2: [m[6], m[7], m[8], luma[2]],
                        tone,
                        meta: [alpha_mode, 1, decode, u32::from(has_look)],
                    },
                    None => ColorGrade {
                        params: [0.0; 4],
                        col0: [1.0, 0.0, 0.0, 0.0],
                        col1: [0.0, 1.0, 0.0, 0.0],
                        col2: [0.0, 0.0, 1.0, 0.0],
                        tone: [0.0; 4],
                        meta: [alpha_mode, 0, 0, u32::from(has_look)],
                    },
                };
                Self::Full(grade)
            }
        }
    }

    /// How a draw record names the grade (`window.glsl`), with its
    /// `ColorGrade` record, if any, interned into `grades`.
    fn mode(self, grades: &mut Vec<ColorGrade>) -> f32 {
        match self {
            Self::None => GRADE_NONE,
            Self::Straight => GRADE_STRAIGHT,
            Self::LookOnly => GRADE_LOOK,
            Self::Full(record) => {
                let index = match grades.iter().position(|existing| existing == &record) {
                    Some(index) => index,
                    None => {
                        let index = grades.len();
                        grades.push(record);
                        index
                    }
                };
                (index + 1) as f32
            }
        }
    }

    pub(super) fn is_none(self) -> bool {
        matches!(self, Self::None)
    }

    pub(super) fn hash_into(self, state: &mut impl std::hash::Hasher) {
        match self {
            Self::None => state.write_u8(0),
            Self::Straight => state.write_u8(1),
            Self::LookOnly => state.write_u8(2),
            Self::Full(grade) => {
                state.write_u8(3);
                hash_words(&grade, state);
            }
        }
    }
}

impl Draw {
    /// Applies a native Vulkan color grade (`window.glsl`), interning any
    /// `ColorGrade` record into `grades`.
    pub(super) fn with_grade(mut self, grade: ClientGrade, grades: &mut Vec<ColorGrade>) -> Self {
        self.params[3] = grade.mode(grades);
        self
    }

    pub(super) fn is_graded(&self) -> bool {
        self.params[3] != GRADE_NONE
    }

    /// Its client is graded through an app look (window.glsl), without surface
    /// color-space conversion or straight alpha.
    #[cfg(test)]
    pub(super) fn with_look(mut self, look: bool) -> Self {
        self.params[3] = if look { GRADE_LOOK } else { GRADE_NONE };
        self
    }

    /// A window drawn over its material: `glass` indexes the material's
    /// record (window_glass.frag).
    pub(super) fn with_glass(mut self, glass: u32) -> Self {
        self.flags[3] = glass;
        self
    }

    /// Marks a standalone (`Step::Draws`) draw whose client buffer is opaque
    /// (`alpha == 1.0` inside its sampled source rect), allowing hardware
    /// blending to be disabled when drawn at full opacity.
    pub(super) fn with_opaque_client(mut self, opaque: bool) -> Self {
        self.flags[3] = u32::from(opaque);
        self
    }

    pub(super) fn is_opaque_client(&self) -> bool {
        self.flags[3] != 0
    }

    pub(super) fn opacity(&self) -> f32 {
        self.params[1]
    }

    /// True when this window's opaque client surface covers every pixel of
    /// `target_rect` at full `surface_opacity`, so `window_glass_flat` never
    /// samples `frost_texture` and reduces to `SliceSimple` / `SliceSimpleOpaque`.
    pub(super) fn opaque_surface_covers(
        &self,
        surface: [f32; 4],
        target_rect: [i32; 4],
        target: (u32, u32),
    ) -> bool {
        self.params[2] >= 1.0 - 1e-4
            && self
                .covered(surface, target)
                .is_some_and(|cov| pixels_contain(cov, target_rect))
    }

    /// True when this window's opaque client surface (together with any
    /// opaque backing strip) covers its entire content rectangle
    /// (`window ∩ content`) at full `surface_opacity`, so `window_glass.frag`
    /// can never enter its backdrop-frost branch at any pixel
    /// (`surface.a >= 1 - 1/1024` wherever `inner > 0`).
    pub(super) fn opaque_covers_window_content(
        &self,
        surface: [f32; 4],
        strip: Option<[f32; 4]>,
    ) -> bool {
        if self.flags[0] != KIND_WINDOW
            || self.flags[2] == 0
            || self.params[2] < 1.0 - 1.0 / 1024.0
        {
            return false;
        }
        let Some(cw) = intersect(self.window, self.content) else {
            return true;
        };
        const EPS: f32 = 1e-3;
        let single = surface[0] <= cw[0] + EPS
            && surface[1] <= cw[1] + EPS
            && surface[2] >= cw[2] - EPS
            && surface[3] >= cw[3] - EPS;
        if single {
            return true;
        }
        let Some(st) = strip else {
            return false;
        };
        let horiz = surface[0] <= cw[0] + EPS
            && surface[2] >= cw[2] - EPS
            && st[0] <= cw[0] + EPS
            && st[2] >= cw[2] - EPS
            && ((surface[1] <= cw[1] + EPS
                && st[3] >= cw[3] - EPS
                && surface[3] + EPS >= st[1])
                || (st[1] <= cw[1] + EPS
                    && surface[3] >= cw[3] - EPS
                    && st[3] + EPS >= surface[1]));
        let vert = surface[1] <= cw[1] + EPS
            && surface[3] >= cw[3] - EPS
            && st[1] <= cw[1] + EPS
            && st[3] >= cw[3] - EPS
            && ((surface[0] <= cw[0] + EPS
                && st[2] >= cw[2] - EPS
                && surface[2] + EPS >= st[0])
                || (st[0] <= cw[0] + EPS
                    && surface[2] >= cw[2] - EPS
                    && st[2] + EPS >= surface[0]));
        horiz || vert
    }

    /// Target pixels of `rect` (the draw's local frame), as the corners
    /// the vertex shader places; None when the draw projects them.
    fn target_rect(&self, rect: [f32; 4], size: (u32, u32)) -> Option<[f32; 4]> {
        let (x0, y0) = self.target_point([rect[0], rect[1]], size)?;
        let (x1, y1) = self.target_point([rect[2], rect[3]], size)?;
        Some([x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)])
    }

    /// Target pixel of `point` (the draw's local frame), as the vertex
    /// shader places it; None when the draw projects it.
    fn target_point(&self, [cx, cy]: [f32; 2], (width, height): (u32, u32)) -> Option<(f32, f32)> {
        let [x, y, w] = self.ndc;
        if w[0] != 0.0 || w[1] != 0.0 || w[2] <= 0.0 {
            return None;
        }
        let ndc = |row: [f32; 4]| (row[0] * cx + row[1] * cy + row[2]) / w[2];
        Some((
            (ndc(x) + 1.0) * width as f32 * 0.5,
            (1.0 - ndc(y)) * height as f32 * 0.5,
        ))
    }

    /// Where `point` (the draw's local frame) lands in the output's memory,
    /// column and row, as a display plane's rectangle counts them: target
    /// row `y` is memory row `H - y`. None when the draw projects it.
    pub(super) fn output_point(&self, point: [f32; 2], size: (u32, u32)) -> Option<(f32, f32)> {
        let (x, y) = self.target_point(point, size)?;
        Some((x, size.1 as f32 - y))
    }

    /// Whether `uv_x`/`uv_y` over `image_size` texels maps one source texel to
    /// one target pixel along screen axes (upright, flipped, or quarter-turned,
    /// without scaling, oblique rotation, shear, or perspective).
    ///
    /// A 1x1 single-pixel buffer samples identically under nearest and linear
    /// filtering, so it never disqualifies a layered draw from 1:1 nearest
    /// sampling.
    pub(super) fn uv_unit_texel_scale(
        &self,
        uv_x: [f32; 4],
        uv_y: [f32; 4],
        image_size: (u32, u32),
        target_size: (u32, u32),
    ) -> bool {
        if image_size == (1, 1) {
            return true;
        }
        if image_size.0 == 0 || image_size.1 == 0 || target_size.0 == 0 || target_size.1 == 0 {
            return false;
        }
        let [x, y, w] = self.ndc;
        if w[0] != 0.0 || w[1] != 0.0 || w[2] <= 0.0 {
            return false;
        }
        let inv_w = 1.0 / w[2];
        let hx = target_size.0 as f32 * 0.5 * inv_w;
        let hy = target_size.1 as f32 * 0.5 * inv_w;
        let (t00, t01) = (x[0] * hx, x[1] * hx);
        let (t10, t11) = (-y[0] * hy, -y[1] * hy);
        let det = t00 * t11 - t01 * t10;
        if !det.is_finite() || det.abs() < 1e-6 {
            return false;
        }
        let (iw, ih) = (image_size.0 as f32, image_size.1 as f32);
        let (b00, b01) = (uv_x[0] * iw, uv_x[1] * iw);
        let (b10, b11) = (uv_y[0] * ih, uv_y[1] * ih);
        let j00 = (b00 * t11 - b01 * t10) / det;
        let j01 = (b01 * t00 - b00 * t01) / det;
        let j10 = (b10 * t11 - b11 * t10) / det;
        let j11 = (b11 * t00 - b10 * t01) / det;
        const EPS: f32 = 1e-3;
        let unit = |v: f32| (v.abs() - 1.0).abs() <= EPS;
        let zero = |v: f32| v.abs() <= EPS;
        (unit(j00) && zero(j01) && zero(j10) && unit(j11))
            || (zero(j00) && unit(j01) && unit(j10) && zero(j11))
    }

    /// Whether this draw's primary image maps 1:1 texel-to-pixel on `target_size`.
    pub(super) fn unit_texel_scale(&self, image_size: (u32, u32), target_size: (u32, u32)) -> bool {
        self.uv_unit_texel_scale(self.uv_x, self.uv_y, image_size, target_size)
    }

    /// Whether every active RGB layer of this layered draw maps 1:1
    /// texel-to-pixel on `target_size`. `layer_sizes[i]` is `None` for YCbCr
    /// layers (whose immutable samplers filter independently).
    pub(super) fn layered_unit_texel_scale(
        &self,
        draws: &[Self],
        layer_sizes: [Option<(u32, u32)>; DRAW_LAYERS],
        target_size: (u32, u32),
    ) -> bool {
        let first = self.layers_first as usize;
        let Some(further) = draws.get(first..first + DRAW_LAYERS - 1) else {
            return false;
        };
        if further[0].params[3] > 0.0
            && let Some(size) = layer_sizes[0]
            && !self.uv_unit_texel_scale(self.uv_x, self.uv_y, size, target_size)
        {
            return false;
        }
        for (record, size) in further.iter().zip(layer_sizes[1..].iter()) {
            if record.params[2] > 0.0
                && let Some(size) = *size
                && !self.uv_unit_texel_scale(record.uv_x, record.uv_y, size, target_size)
            {
                return false;
            }
        }
        true
    }

    /// Target pixels the draw can change, rounded out; the whole target
    /// when it projects its quad.
    pub(super) fn bounds(&self, size: (u32, u32)) -> [i32; 4] {
        const SLACK: f32 = 1e-3;
        match self.target_rect(self.quad, size) {
            Some([l, t, r, b]) => [
                (l + SLACK).floor() as i32,
                (t + SLACK).floor() as i32,
                (r - SLACK).ceil() as i32,
                (b - SLACK).ceil() as i32,
            ],
            None => [i32::MIN, i32::MIN, i32::MAX, i32::MAX],
        }
    }

    /// Whole target pixels `rect` (local) covers when the draw maps it
    /// without rotation or projection.
    pub(super) fn covered(&self, rect: [f32; 4], size: (u32, u32)) -> Option<[i32; 4]> {
        const SLACK: f32 = 1e-3;
        let [x, y, _] = self.ndc;
        let aligned = (x[1] == 0.0 && y[0] == 0.0) || (x[0] == 0.0 && y[1] == 0.0);
        if !aligned {
            return None;
        }
        let [l, t, r, b] = self.target_rect(rect, size)?;
        let covered = [
            (l - SLACK).ceil() as i32,
            (t - SLACK).ceil() as i32,
            (r + SLACK).floor() as i32,
            (b + SLACK).floor() as i32,
        ];
        (!pixels_empty(covered)).then_some(covered)
    }

    /// Whole target pixels inside local `rect` after clearing the window's
    /// rounded corners (`self.params[0]`): one rectangle when square, or the
    /// horizontal and vertical cross bars when rounded.
    fn covered_rounded(&self, [l, t, r, b]: [f32; 4], size: (u32, u32)) -> [Option<[i32; 4]>; 2] {
        if r <= l || b <= t {
            return [None, None];
        }
        let radius = self.params[0].max(0.0);
        if radius == 0.0 {
            return [self.covered([l, t, r, b], size), None];
        }
        let bar = |x0: f32, y0: f32, x1: f32, y1: f32| {
            (x1 > x0 && y1 > y0)
                .then(|| self.covered([x0, y0, x1, y1], size))
                .flatten()
        };
        [
            bar(l + radius, t, r - radius, b),
            bar(l, t + radius, r, b - radius),
        ]
    }

    /// Target pixels this draw paints opaque, for a client image whose
    /// alpha is one: a texture or window drawn whole, without clips.
    /// `surface` is where the client lies in its local frame; `strip` is where
    /// an optional backing strip lies in the same frame. A window's rounded
    /// corners leave two rectangles. Its antialiased edges cover a pixel whole
    /// once its centre is half a pixel inside (`edge` in clip_coverage.glsl),
    /// so whole pixels inside are covered.
    pub(super) fn opaque(
        &self,
        surface: Option<[f32; 4]>,
        strip: Option<[f32; 4]>,
        size: (u32, u32),
    ) -> [Option<[i32; 4]>; 2] {
        let whole = self.flags[1] == 0 && self.params[1] == 1.0;
        match self.flags[0] {
            KIND_TEXTURE if whole && self.flags[2] == 0 && self.strip[2] <= self.strip[0] => {
                [self.covered(self.quad, size), None]
            }
            KIND_TEXTURE if whole && self.flags[2] == 0 => {
                let surf = surface.and_then(|s| self.covered(s, size));
                let st = strip.and_then(|s| self.covered(s, size));
                [surf, st]
            }
            KIND_WINDOW if whole && self.params[2] == 1.0 && self.flags[2] == 1 => {
                let Some(rect) = surface
                    .and_then(|s| intersect(self.window, s))
                    .and_then(|r| intersect(r, self.content))
                else {
                    return [None, None];
                };
                if self.strip[2] > self.strip[0] && self.params[0] <= 0.0 {
                    let st = strip
                        .and_then(|s| intersect(self.window, s))
                        .and_then(|r| intersect(r, self.content))
                        .and_then(|r| self.covered(r, size));
                    return [self.covered(rect, size), st];
                }
                self.covered_rounded(rect, size)
            }
            _ => [None, None],
        }
    }

    /// Diagnostic: why the draw makes no cover over the target, in the
    /// order `opaque` checks; None when it covers.
    pub(super) fn why_no_cover(
        &self,
        opaque_client: bool,
        surface: Option<[f32; 4]>,
        strip: Option<[f32; 4]>,
        size: (u32, u32),
    ) -> Option<&'static str> {
        if !opaque_client {
            return Some("client image has alpha and no opaque region, or is not imported");
        }
        if self.flags[1] != 0 {
            return Some("clipped");
        }
        if self.params[1] != 1.0 {
            return Some("drawn with opacity");
        }
        if self.is_graded() {
            return Some("client is color graded");
        }
        match self.flags[0] {
            KIND_TEXTURE if self.flags[2] != 0 => return Some("merged layer"),
            KIND_TEXTURE => {}
            KIND_WINDOW if self.params[2] != 1.0 => return Some("surface opacity"),
            KIND_WINDOW if self.flags[2] != 1 => return Some("window without surface"),
            KIND_WINDOW if surface.is_none() => return Some("surface turned or projected"),
            KIND_WINDOW => {}
            _ => return Some("slice"),
        }
        let whole = [0, 0, size.0 as i32, size.1 as i32];
        match self.opaque(surface, strip, size) {
            [None, None] => Some("turned or projected"),
            covers if covers.iter().flatten().any(|&c| pixels_contain(c, whole)) => None,
            [Some(a), Some(b)] if self.strip[2] > self.strip[0] && rects_cover_whole(a, b, whole) => {
                None
            }
            _ => Some("opaque part short of the target"),
        }
    }

    /// Draws nothing: a quad without area.
    pub(super) fn hide(&mut self) {
        self.quad = [0.0; 4];
    }

    /// Stagecraft bottom-up target pixel bounds of one layer (`quad` in window
    /// image pixels) of this draw, called before `layered` overwrites `uv_x`
    /// and `uv_y`. When `strip` is `Some((strip_local, [sx, sy]))` and the
    /// layer covers `[sx, sy]`, unions the backing strip's target bounds too.
    pub(super) fn layer_target_bounds(
        &self,
        target: (u32, u32),
        image_size: (u32, u32),
        quad: [f32; 4],
        strip: Option<([f32; 4], [f32; 2])>,
    ) -> [i32; 4] {
        const SLACK: f32 = 1e-3;
        let round_out = |[l, t, r, b]: [f32; 4]| {
            [
                (l + SLACK).floor() as i32,
                (t + SLACK).floor() as i32,
                (r - SLACK).ceil() as i32,
                (b - SLACK).ceil() as i32,
            ]
        };
        let (w, h) = (image_size.0 as f32, image_size.1 as f32);
        let x0 = quad[0].max(0.0);
        let y0 = quad[1].max(0.0);
        let x1 = quad[2].min(w);
        let y1 = quad[3].min(h);
        if !(x1 > x0 && y1 > y0 && w > 0.0 && h > 0.0) {
            return [0; 4];
        }
        let norm = [x0 / w, y0 / h, x1 / w, y1 / h];
        let Some(local) = invert_axis_aligned_rect(
            [self.uv_x[0], self.uv_x[1], self.uv_x[2]],
            [self.uv_y[0], self.uv_y[1], self.uv_y[2]],
            norm,
        ) else {
            return self.bounds(target);
        };
        let Some(rect) = self.target_rect(local, target) else {
            return self.bounds(target);
        };
        let mut bounds = round_out(rect);
        if let Some((strip_local, [sx, sy])) = strip
            && sx >= x0
            && sx <= x1
            && sy >= y0
            && sy <= y1
        {
            match self.target_rect(strip_local, target) {
                Some(srect) => bounds = pixels_union(bounds, round_out(srect)),
                None => return self.bounds(target),
            }
        }
        bounds
    }

    /// What the draw shows: `KIND_SLICE`, `KIND_TEXTURE` or `KIND_WINDOW`.
    pub(super) fn kind(&self) -> u32 {
        self.flags[0]
    }

    /// The cases of `shaders/features.glsl` this draw needs (`FEATURE_*`),
    /// with `clips` the frame's clips. Each bit stands for a condition the
    /// compose programs test, so a pipeline without it draws this the same.
    pub(super) fn features(&self, clips: &[ClipRecord]) -> u32 {
        let mut features = clip_features(clips, self.clip_first, self.flags[1]);
        features |= if self.flags[0] == KIND_WINDOW {
            FEATURE_WINDOW
        } else {
            FEATURE_SLICE
        };
        if self.params[3] != 0.0 {
            features |= FEATURE_GRADE;
        }
        if self.strip[2] > self.strip[0] {
            features |= FEATURE_STRIP;
        }
        if self.window != self.content {
            features |= FEATURE_FRAME;
        }
        features
    }

    /// True when this draw is an unclipped, ungraded slice or texture without
    /// a backing strip or merged-window bounds test, eligible for `SliceSimple`.
    pub(super) fn is_simple_slice(&self) -> bool {
        (self.flags[0] == KIND_SLICE || self.flags[0] == KIND_TEXTURE)
            && self.flags[1] == 0
            && self.flags[2] == 0
            && self.params[3] == 0.0
            && self.strip[2] <= self.strip[0]
    }

    /// Push constants for `slice_simple.frag` (zero SSBO traffic in fragment).
    pub(super) fn slice_simple_pass(&self) -> SliceSimplePass {
        SliceSimplePass {
            limits: self.limits,
            opacity: self.params[1],
        }
    }

    /// Window content bounds clamped to the local-space region where `v_uv`
    /// lies inside `self.coverage` (excluding any status-bar / resize backing
    /// strip, which stays on the border-strip path).
    fn window_coverage_local_rect(&self) -> Option<[f32; 4]> {
        let cov = invert_axis_aligned_rect(
            [self.uv_x[0], self.uv_x[1], self.uv_x[2]],
            [self.uv_y[0], self.uv_y[1], self.uv_y[2]],
            self.coverage,
        )?;
        intersect(intersect(self.window, self.content)?, cov)
    }

    /// Largest target-pixel rectangle inscribed inside local `rect` after
    /// clearing rounded corners of `self.params[0]`, inset by 2 target pixels
    /// so 1-pixel AA bands never touch the interior scissor rectangle.
    fn inset_window_target_rect(
        &self,
        rect: [f32; 4],
        target: (u32, u32),
    ) -> Option<[f32; 4]> {
        let area = |[x0, y0, x1, y1]: [i32; 4]| (x1 - x0) as i64 * (y1 - y0) as i64;
        let win_rect = self
            .covered_rounded(rect, target)
            .into_iter()
            .flatten()
            .max_by_key(|&r| area(r))?;
        let l = (win_rect[0] + 2).max(0) as f32;
        let t = (win_rect[1] + 2).max(0) as f32;
        let r = (win_rect[2] - 2).min(target.0 as i32) as f32;
        let b = (win_rect[3] - 2).min(target.1 as i32) as f32;
        (r > l && b > t).then_some([l, t, r, b])
    }

    /// Verifies that all four pixel-center corners of target rectangle
    /// `[left, top, right, bottom]` sample inside `self.coverage`, so flat
    /// interior shaders can omit per-pixel coverage and backing-strip branches.
    fn corners_inside_coverage(&self, [left, top, right, bottom]: [i32; 4], target: (u32, u32)) -> bool {
        let (tw, th) = (target.0 as f32, target.1 as f32);
        let [nx, ny, nw] = self.ndc;
        let to_local = |tx: f32, ty: f32| -> Option<(f32, f32)> {
            let ndc_x = (2.0 * tx / tw - 1.0) * nw[2];
            let ndc_y = (1.0 - 2.0 * ty / th) * nw[2];
            if nx[1] == 0.0 && ny[0] == 0.0 {
                if nx[0] == 0.0 || ny[1] == 0.0 {
                    return None;
                }
                Some(((ndc_x - nx[2]) / nx[0], (ndc_y - ny[2]) / ny[1]))
            } else if nx[0] == 0.0 && ny[1] == 0.0 {
                if nx[1] == 0.0 || ny[0] == 0.0 {
                    return None;
                }
                Some(((ndc_y - ny[2]) / ny[0], (ndc_x - nx[2]) / nx[1]))
            } else {
                None
            }
        };
        let corners = [
            (left as f32 + 0.5, top as f32 + 0.5),
            (right as f32 - 0.5, top as f32 + 0.5),
            (left as f32 + 0.5, bottom as f32 - 0.5),
            (right as f32 - 0.5, bottom as f32 - 0.5),
        ];
        corners.into_iter().all(|(tx, ty)| {
            let Some((lx, ly)) = to_local(tx, ty) else {
                return false;
            };
            let u = self.uv_x[0] * lx + self.uv_x[1] * ly + self.uv_x[2];
            let v = self.uv_y[0] * lx + self.uv_y[1] * ly + self.uv_y[2];
            u >= self.coverage[0]
                && u <= self.coverage[2]
                && v >= self.coverage[1]
                && v <= self.coverage[3]
        })
    }

    /// Computes a direct target-pixel -> normalized-source-UV linear map for
    /// compute frosting directly from this draw's backing image without
    /// rendering the draw to the target buffer first.
    ///
    /// Returns `(origin, scale, uv_limits, optional_strip, force_opaque, swap_axes)`
    /// where `u = origin[0] + tx * scale[0]` and `v = origin[1] + ty * scale[1]`
    /// when `!swap_axes`, or `u = origin[0] + ty * scale[0]` and
    /// `v = origin[1] + tx * scale[1]` when `swap_axes`, in Stagecraft bottom-up
    /// target pixels `(tx, ty)`, when every pixel in `region` is guaranteed
    /// opaque and identically produced by direct sampling (including optional
    /// inset backing strip fill).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn direct_frost_source_map(
        &self,
        clips: &[ClipRecord],
        edges: &[[f32; 4]],
        scene_from_target: Option<&[[f32; 4]; 3]>,
        region: [i32; 4],
        target: (u32, u32),
        image_size: (u32, u32),
        image_opaque: bool,
    ) -> Option<(
        [f32; 2],
        [f32; 2],
        [f32; 4],
        Option<([f32; 4], [f32; 2])>,
        bool,
        bool,
    )> {
        if self.hidden()
            || pixels_empty(region)
            || self.params[3] != 0.0
            || self.params[1] < 1.0 - 1e-4
            || self.params[2] < 1.0 - 1e-4
            || self.ndc[2][0] != 0.0
            || self.ndc[2][1] != 0.0
            || self.ndc[2][2] <= 0.0
        {
            return None;
        }
        let (tw, th) = (target.0 as f32, target.1 as f32);
        let [nx, ny, nw] = self.ndc;
        let (lx0, dlx_dtx, dlx_dty, ly0, dly_dtx, dly_dty) =
            if nx[1] == 0.0 && ny[0] == 0.0 && nx[0] != 0.0 && ny[1] != 0.0 {
                (
                    (-nw[2] - nx[2]) / nx[0],
                    2.0 * nw[2] / (tw * nx[0]),
                    0.0,
                    (nw[2] - ny[2]) / ny[1],
                    0.0,
                    -2.0 * nw[2] / (th * ny[1]),
                )
            } else if nx[0] == 0.0 && ny[1] == 0.0 && nx[1] != 0.0 && ny[0] != 0.0 {
                (
                    (nw[2] - ny[2]) / ny[0],
                    0.0,
                    -2.0 * nw[2] / (th * ny[0]),
                    (-nw[2] - nx[2]) / nx[1],
                    2.0 * nw[2] / (tw * nx[1]),
                    0.0,
                )
            } else {
                return None;
            };
        let u0 = self.uv_x[0] * lx0 + self.uv_x[1] * ly0 + self.uv_x[2];
        let v0 = self.uv_y[0] * lx0 + self.uv_y[1] * ly0 + self.uv_y[2];
        let du_dtx = self.uv_x[0] * dlx_dtx + self.uv_x[1] * dly_dtx;
        let du_dty = self.uv_x[0] * dlx_dty + self.uv_x[1] * dly_dty;
        let dv_dtx = self.uv_y[0] * dlx_dtx + self.uv_y[1] * dly_dtx;
        let dv_dty = self.uv_y[0] * dlx_dty + self.uv_y[1] * dly_dty;
        let (scale, swap_axes) = if du_dty == 0.0 && dv_dtx == 0.0 && du_dtx != 0.0 && dv_dty != 0.0
        {
            ([du_dtx, dv_dty], false)
        } else if du_dtx == 0.0 && dv_dty == 0.0 && du_dty != 0.0 && dv_dtx != 0.0 {
            ([du_dty, dv_dtx], true)
        } else {
            return None;
        };
        if self.flags[1] > 0 {
            let sft = scene_from_target?;
            let clipped = shrink_rect_by_clips(
                region.map(|v| v as f32),
                sft,
                ClipSpan {
                    first: self.clip_first,
                    count: self.flags[1],
                },
                clips,
                edges,
            )?;
            let px = inscribed_pixels(clipped, 1)?;
            if !pixels_contain(px, region) {
                return None;
            }
        }
        // Avoid aliasing when a high-res source is significantly downscaled onto
        // the target (bilinear 2-target-px taps would skip source texels).
        if scale[0].abs() * image_size.0 as f32 > 1.1 || scale[1].abs() * image_size.1 as f32 > 1.1
        {
            return None;
        }
        let has_strip = self.strip[2] > self.strip[0] && self.strip[3] > self.strip[1];
        let mut uses_strip = false;
        let force_opaque;
        match self.flags[0] {
            KIND_WINDOW => {
                if self.flags[2] != 1 || !(image_opaque || self.is_opaque_client()) {
                    return None;
                }
                let local = intersect(self.window, self.content)?;
                let covers = self.covered_rounded(local, target);
                if !covers
                    .into_iter()
                    .flatten()
                    .any(|c| pixels_contain(c, region))
                {
                    return None;
                }
                // Every pixel center in `region` must land inside either
                // `coverage` or the inset `strip` so `windowSurface` never
                // returns transparent outside the client.
                let corners = [
                    (region[0] as f32 + 0.5, region[1] as f32 + 0.5),
                    (region[2] as f32 - 0.5, region[1] as f32 + 0.5),
                    (region[0] as f32 + 0.5, region[3] as f32 - 0.5),
                    (region[2] as f32 - 0.5, region[3] as f32 - 0.5),
                ];
                let mut u_min = f32::INFINITY;
                let mut u_max = f32::NEG_INFINITY;
                let mut v_min = f32::INFINITY;
                let mut v_max = f32::NEG_INFINITY;
                for (tx, ty) in corners {
                    let u = u0 + if swap_axes { ty } else { tx } * scale[0];
                    let v = v0 + if swap_axes { tx } else { ty } * scale[1];
                    u_min = u_min.min(u);
                    u_max = u_max.max(u);
                    v_min = v_min.min(v);
                    v_max = v_max.max(v);
                    let in_cov = u >= self.coverage[0]
                        && u <= self.coverage[2]
                        && v >= self.coverage[1]
                        && v <= self.coverage[3];
                    let in_strip = has_strip
                        && u >= self.strip[0]
                        && u < self.strip[2]
                        && v >= self.strip[1]
                        && v < self.strip[3];
                    if !in_cov && !in_strip {
                        return None;
                    }
                    if in_strip {
                        uses_strip = true;
                    }
                }
                // Check that the UV bbox has no gap between strip and coverage.
                if uses_strip {
                    let union_x = [
                        self.coverage[0].min(self.strip[0]),
                        self.coverage[2].max(self.strip[2]),
                    ];
                    let union_y = [
                        self.coverage[1].min(self.strip[1]),
                        self.coverage[3].max(self.strip[3]),
                    ];
                    // Strip and coverage must touch or overlap without a hole.
                    let x_touches = self.strip[2] >= self.coverage[0] - 1e-4
                        && self.coverage[2] >= self.strip[0] - 1e-4;
                    let y_touches = self.strip[3] >= self.coverage[1] - 1e-4
                        && self.coverage[3] >= self.strip[1] - 1e-4;
                    if !x_touches
                        || !y_touches
                        || u_min < union_x[0]
                        || u_max > union_x[1]
                        || v_min < union_y[0]
                        || v_max > union_y[1]
                    {
                        return None;
                    }
                }
                force_opaque = !image_opaque;
            }
            KIND_TEXTURE | KIND_SLICE => {
                if self.flags[2] != 0 || !image_opaque {
                    return None;
                }
                let covered = self.covered(self.quad, target)?;
                if !pixels_contain(covered, region) {
                    return None;
                }
                uses_strip = has_strip;
                force_opaque = false;
            }
            _ => return None,
        }
        let strip = uses_strip.then_some((self.strip, self.strip_texel));
        Some(([u0, v0], scale, self.limits, strip, force_opaque, swap_axes))
    }

    /// True when this standalone `KIND_WINDOW` draw covers every pixel in
    /// `region` with full opacity (`frag_color.a == 1.0`), including any
    /// inset backing strip adjacent to `self.coverage`.
    pub(super) fn opaque_window_covers(
        &self,
        image_opaque: bool,
        target: (u32, u32),
        region: [i32; 4],
    ) -> bool {
        if self.flags[0] != KIND_WINDOW
            || self.hidden()
            || pixels_empty(region)
            || self.flags[1] != 0
            || self.flags[2] != 1
            || self.params[1] < 1.0 - 1e-4
            || self.params[2] < 1.0 - 1e-4
            || self.params[3] != 0.0
            || !(image_opaque || self.is_opaque_client())
            || self.ndc[2][0] != 0.0
            || self.ndc[2][1] != 0.0
            || self.ndc[2][2] <= 0.0
        {
            return false;
        }
        let Some(local) = intersect(self.window, self.content).and_then(|r| intersect(r, self.quad))
        else {
            return false;
        };
        if !self
            .covered_rounded(local, target)
            .into_iter()
            .flatten()
            .any(|c| pixels_contain(c, region))
        {
            return false;
        }
        let (tw, th) = (target.0 as f32, target.1 as f32);
        let [nx, ny, nw] = self.ndc;
        let (lx0, dlx_dtx, dlx_dty, ly0, dly_dtx, dly_dty) =
            if nx[1] == 0.0 && ny[0] == 0.0 && nx[0] != 0.0 && ny[1] != 0.0 {
                (
                    (-nw[2] - nx[2]) / nx[0],
                    2.0 * nw[2] / (tw * nx[0]),
                    0.0,
                    (nw[2] - ny[2]) / ny[1],
                    0.0,
                    -2.0 * nw[2] / (th * ny[1]),
                )
            } else if nx[0] == 0.0 && ny[1] == 0.0 && nx[1] != 0.0 && ny[0] != 0.0 {
                (
                    (nw[2] - ny[2]) / ny[0],
                    0.0,
                    -2.0 * nw[2] / (th * ny[0]),
                    (-nw[2] - nx[2]) / nx[1],
                    2.0 * nw[2] / (tw * nx[1]),
                    0.0,
                )
            } else {
                return false;
            };
        let u0 = self.uv_x[0] * lx0 + self.uv_x[1] * ly0 + self.uv_x[2];
        let v0 = self.uv_y[0] * lx0 + self.uv_y[1] * ly0 + self.uv_y[2];
        let du_dtx = self.uv_x[0] * dlx_dtx + self.uv_x[1] * dly_dtx;
        let du_dty = self.uv_x[0] * dlx_dty + self.uv_x[1] * dly_dty;
        let dv_dtx = self.uv_y[0] * dlx_dtx + self.uv_y[1] * dly_dtx;
        let dv_dty = self.uv_y[0] * dlx_dty + self.uv_y[1] * dly_dty;
        let (scale, swap_axes) = if du_dty == 0.0 && dv_dtx == 0.0 && du_dtx != 0.0 && dv_dty != 0.0
        {
            ([du_dtx, dv_dty], false)
        } else if du_dtx == 0.0 && dv_dty == 0.0 && du_dty != 0.0 && dv_dtx != 0.0 {
            ([du_dty, dv_dtx], true)
        } else {
            return false;
        };
        let has_strip = self.strip[2] > self.strip[0] && self.strip[3] > self.strip[1];
        let corners = [
            (region[0] as f32 + 0.5, region[1] as f32 + 0.5),
            (region[2] as f32 - 0.5, region[1] as f32 + 0.5),
            (region[0] as f32 + 0.5, region[3] as f32 - 0.5),
            (region[2] as f32 - 0.5, region[3] as f32 - 0.5),
        ];
        let mut uses_strip = false;
        let mut u_min = f32::INFINITY;
        let mut u_max = f32::NEG_INFINITY;
        let mut v_min = f32::INFINITY;
        let mut v_max = f32::NEG_INFINITY;
        for (tx, ty) in corners {
            let u = u0 + if swap_axes { ty } else { tx } * scale[0];
            let v = v0 + if swap_axes { tx } else { ty } * scale[1];
            u_min = u_min.min(u);
            u_max = u_max.max(u);
            v_min = v_min.min(v);
            v_max = v_max.max(v);
            let in_cov = u >= self.coverage[0]
                && u <= self.coverage[2]
                && v >= self.coverage[1]
                && v <= self.coverage[3];
            let in_strip = has_strip
                && u >= self.strip[0]
                && u < self.strip[2]
                && v >= self.strip[1]
                && v < self.strip[3];
            if !in_cov && !in_strip {
                return false;
            }
            if in_strip {
                uses_strip = true;
            }
        }
        if uses_strip {
            let union_x = [
                self.coverage[0].min(self.strip[0]),
                self.coverage[2].max(self.strip[2]),
            ];
            let union_y = [
                self.coverage[1].min(self.strip[1]),
                self.coverage[3].max(self.strip[3]),
            ];
            let x_touches = self.strip[2] >= self.coverage[0] - 1e-4
                && self.coverage[2] >= self.strip[0] - 1e-4;
            let y_touches = self.strip[3] >= self.coverage[1] - 1e-4
                && self.coverage[3] >= self.strip[1] - 1e-4;
            if !x_touches
                || !y_touches
                || u_min < union_x[0]
                || u_max > union_x[1]
                || v_min < union_y[0]
                || v_max > union_y[1]
            {
                return false;
            }
        }
        true
    }

    /// Integer target-pixel rectangle strictly inside an ungraded, axis-aligned
    /// standalone `KIND_WINDOW` (e.g. Recents app cards, rounded windows) or
    /// clipped `KIND_TEXTURE` / `KIND_SLICE` draw, where `compose_single.frag`
    /// reduces identically to `slice_simple.frag` (one textureLod, zero SSBO,
    /// zero SDF, zero clip loops, and blending disabled when opaque). Returns
    /// `(interior_target_rect, pass)` so up to four thin border strips can run
    /// `compose_single`.
    pub(super) fn simple_interior_rect(
        &self,
        clips: &[ClipRecord],
        scene_from_target: Option<&[[f32; 4]; 3]>,
        target: (u32, u32),
    ) -> Option<([i32; 4], SliceSimplePass)> {
        if self.params[3] != 0.0
            || self.ndc[2][0] != 0.0
            || self.ndc[2][1] != 0.0
            || self.ndc[2][2] <= 0.0
        {
            return None;
        }
        let (mut rect, pass, check_coverage) = match self.flags[0] {
            KIND_WINDOW => {
                if self.flags[2] != 1 {
                    return None;
                }
                let local = intersect(self.window_coverage_local_rect()?, self.quad)?;
                let target_rect = self.inset_window_target_rect(local, target)?;
                (
                    target_rect,
                    SliceSimplePass {
                        limits: self.limits,
                        opacity: self.params[2] * self.params[1],
                    },
                    true,
                )
            }
            KIND_TEXTURE | KIND_SLICE => {
                if self.flags[1] == 0 || self.flags[2] != 0 || self.strip[2] > self.strip[0] {
                    return None;
                }
                let cov = self.covered(self.quad, target)?;
                let l = cov[0].max(0) as f32;
                let t = cov[1].max(0) as f32;
                let r = cov[2].min(target.0 as i32) as f32;
                let b = cov[3].min(target.1 as i32) as f32;
                if r <= l || b <= t {
                    return None;
                }
                ([l, t, r, b], self.slice_simple_pass(), false)
            }
            _ => return None,
        };
        if self.flags[1] > 0 {
            let sft = scene_from_target?;
            rect = shrink_rect_by_clips(
                rect,
                sft,
                ClipSpan {
                    first: self.clip_first,
                    count: self.flags[1],
                },
                clips,
                &[],
            )?;
        }
        let interior = inscribed_pixels(rect, 32 * 32)?;
        if check_coverage && !self.corners_inside_coverage(interior, target) {
            return None;
        }
        Some((interior, pass))
    }

    /// Target-pixel rectangle strictly inside an axis-aligned simple slice that
    /// clamps every sample to a single texel (a solid fill from
    /// `DenialSolidCapture`). Inside this rectangle, every pixel has the exact
    /// same color regardless of the quad's moving outer edges.
    pub(super) fn constant_sample_interior(&self, size: (u32, u32)) -> Option<[i32; 4]> {
        if !self.is_simple_slice()
            || (self.limits[0] - self.limits[2]).abs() > 1e-6
            || (self.limits[1] - self.limits[3]).abs() > 1e-6
            || self.ndc[0][1] != 0.0
            || self.ndc[1][0] != 0.0
        {
            return None;
        }
        let rect = pixels_intersect(
            inscribed_pixels(self.target_rect(self.quad, size)?, 1)?,
            [0, 0, size.0 as i32, size.1 as i32],
        );
        (!pixels_empty(rect)).then_some(rect)
    }

    /// Feeds everything that decides a constant-sample slice's interior color
    /// into `state` (independent of its outer quad bounds).
    pub(super) fn hash_constant_sample(&self, state: &mut impl std::hash::Hasher) {
        state.write_u64(u64::from(self.flags[0]) | (u64::from(self.flags[2]) << 32));
        state.write_u64(
            u64::from(self.limits[0].to_bits()) | (u64::from(self.limits[1].to_bits()) << 32),
        );
        state.write_u32(self.params[1].to_bits());
    }

    /// Push constants for `window_glass_flat.vert` / `window_glass_flat.frag`
    /// (zero SSBO traffic in fragment).
    pub(super) fn window_glass_flat_pass(
        &self,
        glass: &Glass,
        target: (u32, u32),
    ) -> WindowGlassFlatPass {
        let ([color_r, color_g, color_b], apply_color) = glass.flat_color_rows();
        WindowGlassFlatPass {
            limits: self.limits,
            frost_limits: glass.frost_limits,
            color_r,
            color_g,
            color_b,
            frost: glass.frost,
            target_size: [target.0 as f32, target.1 as f32],
            surface_opacity: self.params[2],
            layer_opacity: self.params[1],
            alpha_threshold: glass.alpha_threshold,
            apply_color,
        }
    }

    /// Integer target-pixel rectangle strictly inside an ungraded, axis-aligned
    /// translucent window's flat interior (inside its rounded content bounds,
    /// optional material bounds, axis-aligned clips, and backdrop glass's flat
    /// interior), eligible for `WindowGlassFlat` while up to four disjoint
    /// border strips use full `WindowGlass`.
    pub(super) fn window_glass_flat_interior(
        &self,
        glass: &Glass,
        clips: &[ClipRecord],
        target: (u32, u32),
    ) -> Option<[i32; 4]> {
        if self.flags[0] != KIND_WINDOW
            || self.flags[2] != 1
            || self.params[3] != 0.0
            || self.ndc[2][0] != 0.0
            || self.ndc[2][1] != 0.0
            || self.ndc[2][2] <= 0.0
            || glass.shaped_blur != 0
            || !glass.is_opaque_flat()
        {
            return None;
        }
        let mut local = self.window_coverage_local_rect()?;
        if glass.has_material_bounds != 0 {
            local = intersect(local, glass.quad)?;
        }
        let mut rect = self.inset_window_target_rect(local, target)?;
        if glass.mode == MODE_GLASS {
            rect = intersect(rect, glass.glass_shape_flat_interior()?)?;
        }
        if self.flags[1] > 0 {
            // Draw clips operate in scene space; glass.scene maps target pixels
            // to scene coordinates identically for this output.
            rect = shrink_rect_by_clips(
                rect,
                &glass.scene,
                ClipSpan {
                    first: self.clip_first,
                    count: self.flags[1],
                },
                clips,
                &[],
            )?;
        }
        let interior = inscribed_pixels(rect, 64 * 64)?;
        self.corners_inside_coverage(interior, target)
            .then_some(interior)
    }

    /// Integer target-pixel rectangles where this window-over-material draw
    /// writes opaque pixels (`frag_color.a == 1.0`) when composited onto an
    /// opaque target (`from == 0`, so the frost's alpha is 1.0).
    ///
    /// True inside the unclipped window content rectangle when either:
    /// - `glass.alpha_threshold < 0.0` (mobile stage: frosts every pixel inside
    ///   the window regardless of client alpha), or
    /// - `opaque_surface` is `Some(rect)` (the client surface is opaque inside
    ///   `rect`) and `surface_opacity > glass.alpha_threshold.max(0.0)`.
    pub(super) fn window_glass_opaque_covers(
        &self,
        glass: &Glass,
        opaque_surface: Option<[f32; 4]>,
        size: (u32, u32),
    ) -> [Option<[i32; 4]>; 2] {
        if self.flags[0] != KIND_WINDOW
            || self.flags[1] != 0
            || self.flags[2] != 1
            || self.params[1] != 1.0
            || glass.shaped_blur != 0
            || glass.has_material_bounds != 0
            || !glass.is_opaque_flat()
        {
            return [None, None];
        }
        let Some(mut rect) = intersect(self.window, self.content) else {
            return [None, None];
        };
        if glass.alpha_threshold >= 0.0 {
            let Some(surface) = opaque_surface else {
                return [None, None];
            };
            if !(self.params[2] > 0.0 && self.params[2] > glass.alpha_threshold) {
                return [None, None];
            }
            let Some(clipped) = intersect(rect, surface) else {
                return [None, None];
            };
            rect = clipped;
        }
        self.covered_rounded(rect, size)
    }

    /// Target-pixel bounding boxes for the four rounded corners
    /// (`[TL, TR, BL, BR]`) of a rounded `KIND_WINDOW` draw, with a 2-pixel
    /// slack for pixel-line rounding. Returns `None` for square or projected
    /// windows.
    pub(super) fn rounded_corner_boxes(&self, target: (u32, u32)) -> Option<[[i32; 4]; 4]> {
        if self.flags[0] != KIND_WINDOW || self.params[0] <= 0.0 {
            return None;
        }
        let [wl, wt, wr, wb] = self.target_rect(self.window, target)?;
        let r = self.params[0];
        let [rl, rt, rr, rb] = self.target_rect(
            [
                self.window[0],
                self.window[1],
                self.window[0] + r,
                self.window[1] + r,
            ],
            target,
        )?;
        let rx = (rr - rl).ceil() as i32 + 2;
        let ry = (rb - rt).ceil() as i32 + 2;
        let li = wl.floor() as i32;
        let ti = wt.floor() as i32;
        let ri = wr.ceil() as i32;
        let bi = wb.ceil() as i32;
        if rx <= 2 || ry <= 2 || rx * 2 >= ri - li || ry * 2 >= bi - ti {
            return None;
        }
        Some([
            [li - 2, ti - 2, li + rx, ti + ry],
            [ri - rx, ti - 2, ri + 2, ti + ry],
            [li - 2, bi - ry, li + rx, bi + 2],
            [ri - rx, bi - ry, ri + 2, bi + 2],
        ])
    }

    /// Whether `hide` left it out.
    pub(super) fn hidden(&self) -> bool {
        self.quad == [0.0; 4]
    }

    /// The slice or client texture's quad in target pixels, when it maps
    /// onto the target by scale and translation alone; None for windows and
    /// turned or projected draws.
    pub(super) fn flat_rect(&self, size: (u32, u32)) -> Option<[f32; 4]> {
        let [x, y, _] = self.ndc;
        let flat = self.flags[0] != KIND_WINDOW
            && !self.hidden()
            && x[1] == 0.0
            && y[0] == 0.0
            && x[0] != 0.0
            && y[1] != 0.0;
        flat.then(|| self.target_rect(self.quad, size)).flatten()
    }

    /// This draw limited to `rect`, target pixels within `flat_rect`: the
    /// same pixels there, nothing elsewhere. Every per-pixel value follows
    /// the local position, so pieces of one draw sharing an edge meet
    /// exactly.
    pub(super) fn piece(&self, rect: [f32; 4], (width, height): (u32, u32)) -> Self {
        let [x, y, w] = self.ndc;
        let local_x = |px: f32| ((px / width as f32 * 2.0 - 1.0) * w[2] - x[2]) / x[0];
        let local_y = |py: f32| ((1.0 - py / height as f32 * 2.0) * w[2] - y[2]) / y[1];
        let (x0, x1) = (local_x(rect[0]), local_x(rect[2]));
        let (y0, y1) = (local_y(rect[1]), local_y(rect[3]));
        let mut piece = *self;
        piece.quad = [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)];
        piece
    }
}

/// Where a window's client lies in the window's local frame: its
/// placement through `texture_transform`, when that keeps it a rectangle.
pub(super) fn window_surface(
    texture_transform: &Matrix3,
    placement: &Placement,
) -> Option<[f32; 4]> {
    transform_aligned_rect(texture_transform, &placement.destination)
}

/// Where a window's backing strip lies in the window's local frame, when it
/// has one and `texture_transform` keeps it a rectangle.
pub(super) fn window_strip(
    texture_transform: &Matrix3,
    placement: &Placement,
) -> Option<[f32; 4]> {
    transform_aligned_rect(texture_transform, &placement.strip.as_ref()?.destination)
}

fn transform_aligned_rect(texture_transform: &Matrix3, rect: &Rect) -> Option<[f32; 4]> {
    let [a, b, c, d, e, f, g, h, i] = texture_transform.0;
    let aligned = (b == 0.0 && d == 0.0) || (a == 0.0 && e == 0.0);
    if g != 0.0 || h != 0.0 || i <= 0.0 || !aligned {
        return None;
    }
    let map = |x: f32, y: f32| ((a * x + b * y + c) / i, (d * x + e * y + f) / i);
    let (x0, y0) = map(rect.left, rect.top);
    let (x1, y1) = map(rect.right, rect.bottom);
    Some([x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)])
}

/// True when two axis-aligned pixel rectangles `a` and `b` together cover all
/// of `whole` with no uncovered gap (for example a client body plus a top,
/// bottom, left, or right backing strip).
pub(super) fn rects_cover_whole(a: [i32; 4], b: [i32; 4], whole: [i32; 4]) -> bool {
    let horiz = a[0] <= whole[0]
        && a[2] >= whole[2]
        && b[0] <= whole[0]
        && b[2] >= whole[2]
        && ((a[1] <= whole[1] && b[3] >= whole[3] && a[3] >= b[1])
            || (b[1] <= whole[1] && a[3] >= whole[3] && b[3] >= a[1]));
    let vert = a[1] <= whole[1]
        && a[3] >= whole[3]
        && b[1] <= whole[1]
        && b[3] >= whole[3]
        && ((a[0] <= whole[0] && b[2] >= whole[2] && a[2] >= b[0])
            || (b[0] <= whole[0] && a[2] >= whole[2] && b[2] >= a[0]));
    horiz || vert
}

/// What of `rect` lies outside `hole`: up to four rectangles.
pub(super) fn rect_subtract(rect: [f32; 4], hole: [f32; 4], out: &mut Vec<[f32; 4]>) {
    let [l, t, r, b] = rect;
    if hole[0] >= r || hole[2] <= l || hole[1] >= b || hole[3] <= t {
        out.push(rect);
        return;
    }
    if hole[1] > t {
        out.push([l, t, r, hole[1]]);
    }
    if hole[3] < b {
        out.push([l, hole[3], r, b]);
    }
    let (top, bottom) = (t.max(hole[1]), b.min(hole[3]));
    if hole[0] > l {
        out.push([l, top, hole[0], bottom]);
    }
    if hole[2] < r {
        out.push([hole[2], top, r, bottom]);
    }
}

/// The pixels both hold; empty when they share none.
pub(super) fn pixels_intersect(a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
    [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ]
}

/// Whether `outer` holds every pixel of `inner`.
pub(super) fn pixels_contain(outer: [i32; 4], inner: [i32; 4]) -> bool {
    outer[0] <= inner[0] && outer[1] <= inner[1] && outer[2] >= inner[2] && outer[3] >= inner[3]
}

/// Whole pixels strictly inside `rect` (`ceil` left/top, `floor` right/bottom)
/// when its area is at least `min_area` pixels.
fn inscribed_pixels(rect: [f32; 4], min_area: i64) -> Option<[i32; 4]> {
    let r = [
        rect[0].ceil() as i32,
        rect[1].ceil() as i32,
        rect[2].floor() as i32,
        rect[3].floor() as i32,
    ];
    let w = r[2] - r[0];
    let h = r[3] - r[1];
    (w > 0 && h > 0 && i64::from(w) * i64::from(h) >= min_area).then_some(r)
}

/// Target pixels `rect` touches, expanded by `pad` px and clamped to `target`.
fn target_bounds_padded(rect: [f32; 4], pad: i32, target: (u32, u32)) -> [i32; 4] {
    [
        (rect[0].floor() as i32 - pad).max(0),
        (rect[1].floor() as i32 - pad).max(0),
        (rect[2].ceil() as i32 + pad).min(target.0 as i32),
        (rect[3].ceil() as i32 + pad).min(target.1 as i32),
    ]
}

pub(super) fn rows(m: &Matrix3) -> [[f32; 4]; 3] {
    let m = &m.0;
    [
        [m[0], m[1], m[2], 0.0],
        [m[3], m[4], m[5], 0.0],
        [m[6], m[7], m[8], 0.0],
    ]
}

fn ltrb(rect: &Rect) -> [f32; 4] {
    [rect.left, rect.top, rect.right, rect.bottom]
}

/// Target pixels to Vulkan normalized device coordinates.
pub(super) fn ndc_from_target(width: u32, height: u32) -> Matrix3 {
    let (w, h) = (width as f32, height as f32);
    // x' = 2x/W - 1; Vulkan row H - y, so y' = 2(H - y)/H - 1 = 1 - 2y/H.
    Matrix3([2.0 / w, 0.0, -1.0, 0.0, -2.0 / h, 1.0, 0.0, 0.0, 1.0])
}

/// Normalized coordinates of a texel rectangle, inset by half a texel (at
/// most half its extent) when sampling is strict, as Impeller's SourceLimits.
fn texel_limits(source: [f32; 4], size: (f32, f32), strict: bool) -> [f32; 4] {
    let [mut l, mut t, mut r, mut b] = source;
    if strict {
        let hx = (0.5f32).min((r - l) * 0.5);
        let hy = (0.5f32).min((b - t) * 0.5);
        (l, t, r, b) = (l + hx, t + hy, r - hx, b - hy);
    }
    [l / size.0, t / size.1, r / size.0, b / size.1]
}

/// One rectangle of a slice: `blit.destination` in target pixels sampling
/// `blit.source` in slice coordinates, strict, as the engine's slice blit.
/// Same-size blits copy pixel for pixel (nearest); a placed slice's blit
/// scales its source onto the destination (linear).
pub(super) fn slice_blit(
    blit: &SliceBlit,
    storage: (u32, u32),
    bottom_up: bool,
    ndc_from_target: &Matrix3,
) -> Draw {
    let (ws, hs) = (storage.0 as f32, storage.1 as f32);
    let [dl, dt, dr, db] = blit.destination.map(|value| value as f32);
    let [sl, st, sr, sb] = blit.source.map(|value| value as f32);
    // Source pixels per target pixel.
    let ratio = |source: f32, destination: f32| {
        if destination > 0.0 {
            source / destination
        } else {
            1.0
        }
    };
    let (kx, ky) = (ratio(sr - sl, dr - dl), ratio(sb - st, db - dt));
    // u = (sl + (x - dl)·kx) / Ws; row = st + (y - dt)·ky, flipped in
    // bottom-up storage.
    let uv_x = [kx / ws, 0.0, (sl - dl * kx) / ws, 0.0];
    let (uv_y, row_top, row_bottom) = if bottom_up {
        (
            [0.0, -ky / hs, (hs - st + dt * ky) / hs, 0.0],
            hs - sb,
            hs - st,
        )
    } else {
        ([0.0, ky / hs, (st - dt * ky) / hs, 0.0], st, sb)
    };
    let limits = texel_limits([sl, row_top, sr, row_bottom], (ws, hs), true);
    Draw {
        ndc: rows(ndc_from_target),
        scene: rows(&Matrix3::IDENTITY),
        quad: [dl, dt, dr, db],
        uv_x,
        uv_y,
        limits,
        params: [0.0, 1.0, 0.0, 0.0],
        flags: [KIND_SLICE, 0, 0, 0],
        ..Draw::default()
    }
}

/// Draws a slice at a group opacity: a placed slice's.
pub(super) fn fade(draw: &mut Draw, opacity: f32) {
    draw.params[1] *= opacity;
}

/// Puts a slice draw inside a material: the material's clips (scene
/// coordinates, which `scene_from_target` maps target pixels to) and opacity,
/// over the slice's own.
pub(super) fn inside_material(
    draw: &mut Draw,
    clips: ClipSpan,
    opacity: f32,
    scene_from_target: &Matrix3,
) {
    draw.scene = rows(scene_from_target);
    draw.flags[1] = clips.count;
    draw.clip_first = clips.first;
    draw.params[1] *= opacity;
}

/// Where a client image lands: its source texels, the local destination,
/// whether sampling is strict (a crop-only presentation), and the backing
/// strip of a content-inset presentation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub(super) source: [f32; 4],
    pub(super) destination: Rect,
    pub(super) strict: bool,
    pub(super) strip: Option<Strip>,
}

/// A presentation's backing strip, as DenialTexturePresentation paints it:
/// `destination` (local, beside the image) filled with the image's `texel`
/// (its left and top, in pixels), sampled at the texel's centre.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Strip {
    pub(super) destination: Rect,
    pub(super) texel: [f32; 2],
}

impl Placement {
    /// The image drawn into `bounds`, or a presentation projected into them
    /// (DenialTexturePresentation::Paint): crop-only, or the image beside a
    /// backing strip. None for a presentation the composer cannot draw
    /// exactly: a strip without a texel of the image to fill it, or
    /// rectangles outside the image or the canvas.
    pub fn new(
        bounds: Rect,
        image: (u32, u32),
        presentation: Option<&denial_flutter_engine::ExternalTexturePresentation>,
    ) -> Option<Self> {
        let full = [0.0, 0.0, image.0 as f32, image.1 as f32];
        let Some(presentation) = presentation.filter(|p| p.width > 0.0) else {
            return Some(Self {
                source: full,
                destination: bounds,
                strict: false,
                strip: None,
            });
        };
        let finite = |rect: &[f64; 4]| {
            rect.iter().all(|value| value.is_finite()) && rect[2] >= 0.0 && rect[3] >= 0.0
        };
        let (source, destination, background) = (
            &presentation.source,
            &presentation.destination,
            &presentation.background,
        );
        if !finite(source) || !finite(destination) {
            return None;
        }
        // Tolerate sub-micropixel floating-point ULP drift from fractional
        // scale/inset projections while rejecting genuinely out-of-bounds rects.
        const BOUND_EPS: f64 = 1e-6;
        let snap_inside = |rect: &[f64; 4], width: f64, height: f64| -> Option<[f64; 4]> {
            if !finite(rect)
                || rect[2] <= 0.0
                || rect[3] <= 0.0
                || rect[0] < -BOUND_EPS
                || rect[1] < -BOUND_EPS
                || rect[0] + rect[2] > width + BOUND_EPS
                || rect[1] + rect[3] > height + BOUND_EPS
            {
                return None;
            }
            let x = rect[0].clamp(0.0, width);
            let y = rect[1].clamp(0.0, height);
            let w = rect[2].min(width - x).max(0.0);
            let h = rect[3].min(height - y).max(0.0);
            (w > 0.0 && h > 0.0).then_some([x, y, w, h])
        };
        let Some(source) = snap_inside(source, f64::from(image.0), f64::from(image.1)) else {
            return None;
        };
        let (canvas_width, canvas_height) = (presentation.width, presentation.height);
        let Some(destination) = snap_inside(destination, canvas_width, canvas_height) else {
            return None;
        };
        let crop_only = background[2] <= 0.0 || background[3] <= 0.0;
        let sx = f64::from(bounds.right - bounds.left) / canvas_width;
        let sy = f64::from(bounds.bottom - bounds.top) / canvas_height;
        let project = |rect: &[f64; 4]| {
            let left = f64::from(bounds.left) + rect[0] * sx;
            let top = f64::from(bounds.top) + rect[1] * sy;
            Rect {
                left: left as f32,
                top: top as f32,
                right: (left + rect[2] * sx) as f32,
                bottom: (top + rect[3] * sy) as f32,
            }
        };
        let source_rect = [
            source[0] as f32,
            source[1] as f32,
            (source[0] + source[2]) as f32,
            (source[1] + source[3]) as f32,
        ];
        if crop_only {
            return Some(Self {
                source: source_rect,
                destination: project(&destination),
                strict: true,
                strip: None,
            });
        }
        // A backing strip. The engine clips both draws to the bounds; here
        // both lie inside them, and the image inside its buffer, so no clip
        // is needed. Its fill is the visible source's texel five in from
        // the corner (clamped into the source), never a solid colour.
        let Some(background) = snap_inside(background, canvas_width, canvas_height) else {
            return None;
        };
        let axis = |start: f64, end: f64| {
            (start + 5.0)
                .floor()
                .clamp(start.floor(), (end.ceil() - 1.0).max(start.floor())) as f32
        };
        Some(Self {
            source: source_rect,
            destination: project(&destination),
            strict: false,
            strip: Some(Strip {
                destination: project(&background),
                texel: [
                    axis(source[0], source[0] + source[2]),
                    axis(source[1], source[1] + source[3]),
                ],
            }),
        })
    }

    /// The strip in texture coordinates, through the same mapping as the
    /// image (destination to source), and its texel's centre.
    fn strip_uv(&self, image: (u32, u32)) -> Option<([f32; 4], [f32; 2])> {
        let strip = self.strip.as_ref()?;
        let (wt, ht) = (image.0 as f32, image.1 as f32);
        let d = &self.destination;
        let (dw, dh) = (d.right - d.left, d.bottom - d.top);
        if dw <= 0.0 || dh <= 0.0 {
            return None;
        }
        let kx = (self.source[2] - self.source[0]) / dw;
        let ky = (self.source[3] - self.source[1]) / dh;
        let u = |x: f32| (self.source[0] + (x - d.left) * kx) / wt;
        let v = |y: f32| (self.source[1] + (y - d.top) * ky) / ht;
        let s = &strip.destination;
        let (u0, u1, v0, v1) = (u(s.left), u(s.right), v(s.top), v(s.bottom));
        Some((
            [u0.min(u1), v0.min(v1), u0.max(u1), v0.max(v1)],
            [(strip.texel[0] + 0.5) / wt, (strip.texel[1] + 0.5) / ht],
        ))
    }

    /// The local rectangle the image and its strip draw into together.
    fn drawn(&self) -> Rect {
        let d = self.destination;
        match &self.strip {
            Some(strip) => Rect {
                left: d.left.min(strip.destination.left),
                top: d.top.min(strip.destination.top),
                right: d.right.max(strip.destination.right),
                bottom: d.bottom.max(strip.destination.bottom),
            },
            None => d,
        }
    }

    /// Local (after `local_to_input`) to normalized texture coordinates.
    fn uv(&self, image: (u32, u32), input_from_local: &Matrix3) -> Option<([f32; 4], [f32; 4])> {
        let m = &input_from_local.0;
        if m[6] != 0.0 || m[7] != 0.0 || m[8] != 1.0 {
            return None;
        }
        let (wt, ht) = (image.0 as f32, image.1 as f32);
        let d = &self.destination;
        let (dw, dh) = (d.right - d.left, d.bottom - d.top);
        if dw <= 0.0 || dh <= 0.0 {
            return None;
        }
        let kx = (self.source[2] - self.source[0]) / (dw * wt);
        let ky = (self.source[3] - self.source[1]) / (dh * ht);
        // u = kx (q.x - d.left) + source.left / W, q = input_from_local * p.
        let uv_x = [
            kx * m[0],
            kx * m[1],
            kx * (m[2] - d.left) + self.source[0] / wt,
            0.0,
        ];
        let uv_y = [
            ky * m[3],
            ky * m[4],
            ky * (m[5] - d.top) + self.source[1] / ht,
            0.0,
        ];
        Some((uv_x, uv_y))
    }
}

/// `clips` as few as the shaders need, into `out`: hard-edged rectangles
/// whose space is scale and translation of the scene intersect exactly into
/// one, dropped when it holds all of `screen` (scene coordinates) to within
/// `slack` scene units. Rounded and rotated clips are kept as they are.
///
/// Clips come in the shell's logical units and reach the scene through its
/// scale in single precision: a clip of the whole screen at 1.5 ends at
/// 3391.9998 of 3392 pixels. Kept, it would leave the outermost pixels a
/// hair of coverage short, and every window it holds would be no cover.
pub(super) fn reduce_clips(
    clips: &[Clip],
    screen: Option<[f32; 4]>,
    slack: f32,
    out: &mut Vec<Clip>,
) {
    out.clear();
    let mut merged: Option<[f32; 4]> = None;
    for clip in clips {
        let m = &clip.scene_to_clip.0;
        let hard = clip.path.is_none() && clip.radii.iter().all(|[x, y]| *x <= 0.0 || *y <= 0.0);
        let affine = m[6] == 0.0 && m[7] == 0.0 && m[8] == 1.0;
        let Some(rect) = (hard && affine)
            .then(|| {
                invert_axis_aligned_rect([m[0], m[1], m[2]], [m[3], m[4], m[5]], ltrb(&clip.rect))
            })
            .flatten()
        else {
            out.push(*clip);
            continue;
        };
        merged = Some(match merged {
            None => rect,
            Some(m) => [
                m[0].max(rect[0]),
                m[1].max(rect[1]),
                m[2].min(rect[2]),
                m[3].min(rect[3]),
            ],
        });
    }
    let Some(rect) = merged else {
        return;
    };
    let covers_screen = screen.is_some_and(|screen| {
        rect[0] <= screen[0] + slack
            && rect[1] <= screen[1] + slack
            && rect[2] >= screen[2] - slack
            && rect[3] >= screen[3] - slack
    });
    if !covers_screen {
        out.push(Clip {
            scene_to_clip: Matrix3::IDENTITY,
            rect: Rect {
                left: rect[0],
                top: rect[1],
                right: rect[2],
                bottom: rect[3],
            },
            radii: [[0.0; 2]; 4],
            path: None,
        });
    }
}

/// The scene rectangle `output_from_scene` shows in a `target`-sized output,
/// when it is a scale and translation.
pub(super) fn screen_in_scene(output_from_scene: &Matrix3, target: (u32, u32)) -> Option<[f32; 4]> {
    let m = &output_from_scene.inverse()?.0;
    if m[1] != 0.0 || m[3] != 0.0 || m[6] != 0.0 || m[7] != 0.0 || m[8] != 1.0 {
        return None;
    }
    let (x0, x1) = (m[2], m[0] * target.0 as f32 + m[2]);
    let (y0, y1) = (m[5], m[4] * target.1 as f32 + m[5]);
    Some([x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)])
}

/// The target pixels a scene rectangle (left, top, right, bottom) touches,
/// clamped to the target, in the same form. Empty when right <= left or
/// bottom <= top. A transform that sends a corner behind the eye covers the
/// whole target.
pub(super) fn target_pixels(
    output_from_scene: &Matrix3,
    rect: [f64; 4],
    target: (u32, u32),
) -> [i32; 4] {
    let whole = [0, 0, target.0 as i32, target.1 as i32];
    let Some(bounds) = map_bounds(output_from_scene, rect) else {
        return whole;
    };
    let clamp = |value: f64, limit: i32| value.clamp(0.0, f64::from(limit)) as i32;
    [
        clamp(bounds[0].floor(), whole[2]),
        clamp(bounds[1].floor(), whole[3]),
        clamp(bounds[2].ceil(), whole[2]),
        clamp(bounds[3].ceil(), whole[3]),
    ]
}

/// The bounds of `rect` (left, top, right, bottom) mapped through `m`; None
/// when a corner lands behind the eye or at infinity.
#[inline(always)]
pub(super) fn map_bounds(m: &Matrix3, rect: [f64; 4]) -> Option<[f64; 4]> {
    crate::quad_clip_simd::map_bounds(m, rect)
}

/// Whether a pixel rectangle (left, top, right, bottom) holds no pixel.
pub(super) fn pixels_empty(rect: [i32; 4]) -> bool {
    rect[2] <= rect[0] || rect[3] <= rect[1]
}

/// Whether two pixel rectangles share a pixel.
pub(super) fn pixels_overlap(a: [i32; 4], b: [i32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

/// The smallest pixel rectangle holding both.
pub(super) fn pixels_union(a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
    if pixels_empty(a) {
        return b;
    }
    if pixels_empty(b) {
        return a;
    }
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

/// `radii` (upper-left, upper-right, lower-right, lower-left) scaled so no
/// two adjacent corners overlap, as Impeller's RoundingRadii::Scaled.
fn fitted_radii(rect: &Rect, radii: [[f32; 2]; 4]) -> [[f32; 2]; 4] {
    let mut radii = radii.map(|[x, y]| {
        // A flat or negative corner is square.
        if x > 0.0 && y > 0.0 {
            [x, y]
        } else {
            [0.0, 0.0]
        }
    });
    let [ul, ur, lr, ll] = radii;
    let (width, height) = (
        (rect.right - rect.left).abs(),
        (rect.bottom - rect.top).abs(),
    );
    let mut scale = 1.0f32;
    for (first, second, side) in [
        (ul[0], ur[0], width),
        (ll[0], lr[0], width),
        (ul[1], ll[1], height),
        (ur[1], lr[1], height),
    ] {
        if first + second > side {
            scale = scale.min(side / (first + second));
        }
    }
    if scale < 1.0 {
        for corner in &mut radii {
            *corner = corner.map(|value| value * scale);
        }
    }
    radii
}

fn clip_record(clip: &Clip) -> ClipRecord {
    let [m0, m1, m2] = rows(&clip.scene_to_clip);
    let [ul, ur, lr, ll] = fitted_radii(&clip.rect, clip.radii);
    ClipRecord {
        m0,
        m1,
        m2,
        rect: ltrb(&clip.rect),
        radii_top: [ul[0], ul[1], ur[0], ur[1]],
        radii_bottom: [lr[0], lr[1], ll[0], ll[1]],
        path: clip.path.map_or([0; 4], |path| {
            [path.first, path.count, u32::from(path.even_odd), 1]
        }),
    }
}

fn local_draw(
    local: &EntryLocal,
    clips: ClipSpan,
    ndc_from_scene: &Matrix3,
    quad: [f32; 4],
    kind: u32,
) -> Draw {
    Draw {
        ndc: rows(&ndc_from_scene.then(&local.scene_from_local)),
        scene: rows(&local.scene_from_local),
        quad,
        flags: [kind, clips.count, 0, 0],
        clip_first: clips.first,
        ..Draw::default()
    }
}

/// A client image drawn into its bounds (a texture cut).
pub(super) fn texture(
    local: &EntryLocal,
    clips: ClipSpan,
    ndc_from_scene: &Matrix3,
    placement: &Placement,
    image: (u32, u32),
) -> Option<Draw> {
    let mut draw = local_draw(
        local,
        clips,
        ndc_from_scene,
        ltrb(&placement.drawn()),
        KIND_TEXTURE,
    );
    (draw.uv_x, draw.uv_y) = placement.uv(image, &Matrix3::IDENTITY)?;
    let size = (image.0 as f32, image.1 as f32);
    draw.limits = if placement.strict {
        texel_limits(placement.source, size, true)
    } else {
        [0.0, 0.0, 1.0, 1.0]
    };
    if placement.strip.is_some() {
        // Beside its strip, the image covers only its destination.
        (draw.strip, draw.strip_texel) = placement.strip_uv(image)?;
        draw.coverage = texel_limits(placement.source, size, false);
    }
    draw.params = [0.0, local.opacity, 1.0, 0.0];
    Some(draw)
}

/// One layer of a merged native window, drawn into the window's own
/// top-down image of `size` pixels: `quad` there, sampling the layer's
/// image at `uv` (one per quad corner: upper left, upper right, lower
/// left) clamped to `limits`, times `opacity`, as the GLES merge pass.
pub(super) fn merged_layer(
    size: (u32, u32),
    quad: [f32; 4],
    uv: [[f32; 2]; 3],
    limits: [f32; 4],
    opacity: f32,
) -> Option<Draw> {
    let [left, top, right, bottom] = quad;
    let (width, height) = (right - left, bottom - top);
    if !(width > 0.0 && height > 0.0) {
        return None;
    }
    // Affine in the layer: a quarter turn makes u follow y, so each
    // coordinate gets both slopes.
    let row = |axis: usize| {
        let along_x = (uv[1][axis] - uv[0][axis]) / width;
        let along_y = (uv[2][axis] - uv[0][axis]) / height;
        [
            along_x,
            along_y,
            uv[0][axis] - along_x * left - along_y * top,
            0.0,
        ]
    };
    // Top-down image: row y is memory row y.
    let (w, h) = (size.0 as f32, size.1 as f32);
    let ndc = Matrix3([2.0 / w, 0.0, -1.0, 0.0, 2.0 / h, -1.0, 0.0, 0.0, 1.0]);
    Some(Draw {
        ndc: rows(&ndc),
        scene: rows(&Matrix3::IDENTITY),
        quad,
        uv_x: row(0),
        uv_y: row(1),
        limits,
        params: [0.0, opacity, 1.0, 0.0],
        // Nothing past the buffer's edge (compose.frag).
        flags: [KIND_TEXTURE, 0, 1, 0],
        ..Draw::default()
    })
}

/// One layer of a native window drawn from its layers: where it lies in
/// the window's image (`quad`, pixels), its normalized texture coordinates
/// at the quad's upper left, upper right and lower left corners, the texel
/// limits it samples within and its opacity. As `merged_layer` takes them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Layer {
    pub(super) quad: [f32; 4],
    pub(super) uv: [[f32; 2]; 3],
    pub(super) limits: [f32; 4],
    pub(super) opacity: f32,
}

impl Layer {
    /// Image pixels to one of the layer's texture coordinates: its slopes
    /// along x and y and its value at the origin, as `merged_layer`.
    fn slopes(&self, axis: usize) -> (f32, f32, f32) {
        let [left, top, right, bottom] = self.quad;
        let along_x = (self.uv[1][axis] - self.uv[0][axis]) / (right - left);
        let along_y = (self.uv[2][axis] - self.uv[0][axis]) / (bottom - top);
        (
            along_x,
            along_y,
            self.uv[0][axis] - along_x * left - along_y * top,
        )
    }

    /// Where the 4:2:0 chroma of this layer, whose luma has `luma` texels,
    /// is sampled: chroma sited left and between rows, as `ycbcr_key` sites
    /// it.
    pub(super) fn chroma(&self, luma: (u32, u32)) -> Self {
        // Luma coordinates to chroma ones, per axis: half the texels, and
        // the first column's centre on the luma's.
        let [x, y] = [(luma.0, 0.25), (luma.1, 0.0)].map(|(texels, site)| {
            let chroma = texels.div_ceil(2) as f32;
            (texels as f32 / 2.0 / chroma, site / chroma, 0.5 / chroma)
        });
        // The limits lie half a luma texel within the crop; the chroma's
        // half a chroma texel.
        let limits = |(scale, _, half): (f32, f32, f32), low: f32, high: f32| {
            let (low, high) = (low * scale + half / 2.0, high * scale - half / 2.0);
            if low <= high { (low, high) } else { ((low + high) / 2.0, (low + high) / 2.0) }
        };
        let [left, top, right, bottom] = self.limits;
        let ((left, right), (top, bottom)) = (limits(x, left, right), limits(y, top, bottom));
        Self {
            uv: self.uv.map(|[u, v]| [u * x.0 + x.1, v * y.0 + y.1]),
            limits: [left, top, right, bottom],
            ..*self
        }
    }

    fn area(&self) -> bool {
        let [left, top, right, bottom] = self.quad;
        right - left > 0.0 && bottom - top > 0.0
    }

    /// A rectangle of texture coordinates bounds what the layer shows: its
    /// buffer is upright or turned by quarter turns. Also so for a layer
    /// without area, which shows nothing.
    pub(super) fn bounded(&self) -> bool {
        if !self.area() {
            return true;
        }
        let (u, v) = (self.slopes(0), self.slopes(1));
        (u.1 == 0.0 && v.0 == 0.0) || (u.0 == 0.0 && v.1 == 0.0)
    }

    /// The layer covers a whole image of `size` pixels with its buffer, at
    /// full opacity.
    pub(super) fn fills(&self, size: (u32, u32)) -> bool {
        let [left, top, right, bottom] = self.quad;
        let [a, b, c] = self.uv;
        let d = [b[0] + c[0] - a[0], b[1] + c[1] - a[1]];
        self.opacity == 1.0
            && left <= 0.0
            && top <= 0.0
            && right >= size.0 as f32
            && bottom >= size.1 as f32
            && [a, b, c, d]
                .iter()
                .flatten()
                .all(|value| (0.0..=1.0).contains(value))
    }
}

/// The layers one draw samples: its own image and the further ones the
/// layered programs bind beside it.
pub(super) const DRAW_LAYERS: usize = 4;

/// Turns `draw`, a texture or window record that samples a native window's
/// image of `size` pixels whole, into one that samples the window's
/// `layers` (lowest first) where that image would hold them: each layer's
/// own buffer at the point the merged image's texel was drawn from, over
/// the layers below it. The draw takes the lowest layer; the records
/// returned hold the further ones, to be stored together and named with
/// `set_layers`. `kept[i]` says whether layer `i` is drawn: one without
/// area in the image is left out.
///
/// When `strip` is `Some((strip_local, sample_pixel))`, `draw.strip` holds the
/// backing strip rectangle in `v_local` coordinates and each layer record holds
/// that layer's normalized UV at `sample_pixel` (or `[-1.0, -1.0]` when the
/// layer does not cover `sample_pixel`), so the layered shader composites the
/// backing strip fill directly without an intermediate merge target.
///
/// None when a layer's buffer is turned other than by quarter turns, which
/// a rectangle of texture coordinates cannot bound, or `layers` are more
/// than `DRAW_LAYERS`.
pub(super) fn layered(
    draw: &mut Draw,
    size: (u32, u32),
    layers: &[Layer],
    strip: Option<([f32; 4], [f32; 2])>,
) -> Option<([Draw; DRAW_LAYERS - 1], [bool; DRAW_LAYERS])> {
    if layers.len() > DRAW_LAYERS {
        return None;
    }
    let (width, height) = (size.0 as f32, size.1 as f32);
    // The draw's rows give a point's place in the image, normalized.
    let (image_x, image_y) = (draw.uv_x, draw.uv_y);
    let mut records = [Draw::default(); DRAW_LAYERS];
    let mut opacities = [0.0f32; DRAW_LAYERS];
    let mut kept = [false; DRAW_LAYERS];
    let mut used = 0;
    for (index, layer) in layers.iter().enumerate() {
        if !layer.bounded() {
            return None;
        }
        if !(layer.area() && layer.opacity > 0.0) {
            continue;
        }
        let [left, top, right, bottom] = layer.quad;
        let (u, v) = (layer.slopes(0), layer.slopes(1));
        // What the image holds of the layer: its quad within the image,
        // and nothing past its buffer's edge.
        let (x0, y0) = (left.max(0.0), top.max(0.0));
        let (x1, y1) = (right.min(width), bottom.min(height));
        if !(x1 > x0 && y1 > y0) {
            continue;
        }
        let at = |(along_x, along_y, offset): (f32, f32, f32), x: f32, y: f32| {
            along_x * x + along_y * y + offset
        };
        let (ua, ub) = (at(u, x0, y0), at(u, x1, y1));
        let (va, vb) = (at(v, x0, y0), at(v, x1, y1));
        let coverage = [
            ua.min(ub).max(0.0),
            va.min(vb).max(0.0),
            ua.max(ub).min(1.0),
            va.max(vb).min(1.0),
        ];
        if !(coverage[2] > coverage[0] && coverage[3] > coverage[1]) {
            continue;
        }
        // Local to image pixels to the layer.
        let row = |(along_x, along_y, offset): (f32, f32, f32)| {
            let term = |at: usize| along_x * width * image_x[at] + along_y * height * image_y[at];
            [term(0), term(1), term(2) + offset, 0.0]
        };
        let strip_texel = match strip {
            Some((_, [sx, sy])) if sx >= x0 && sx <= x1 && sy >= y0 && sy <= y1 => {
                [at(u, sx, sy), at(v, sx, sy)]
            }
            _ => [-1.0, -1.0],
        };
        records[used] = Draw {
            uv_x: row(u),
            uv_y: row(v),
            limits: layer.limits,
            coverage,
            strip_texel,
            ..Draw::default()
        };
        opacities[used] = layer.opacity;
        kept[index] = true;
        used += 1;
    }
    let [lowest, mut further @ ..] = records;
    draw.uv_x = lowest.uv_x;
    draw.uv_y = lowest.uv_y;
    draw.limits = lowest.limits;
    draw.coverage = lowest.coverage;
    if let Some((strip_local, _)) = strip {
        draw.strip = strip_local;
        draw.strip_texel = lowest.strip_texel;
    } else {
        draw.strip = [0.0; 4];
        draw.strip_texel = [0.0; 2];
    }
    for (record, opacity) in further.iter_mut().zip(&opacities[1..]) {
        record.params[2] = *opacity;
    }
    further[0].params[3] = opacities[0];
    Some((further, kept))
}

impl Draw {
    /// Names where the records `layered` returned for this draw are stored.
    pub(super) fn set_layers(&mut self, first: u32) {
        self.layers_first = first;
    }

    /// `features` of a layered draw stored among `draws`: also what its
    /// layers' own grades need.
    pub(super) fn layered_features(&self, draws: &[Self], clips: &[ClipRecord]) -> u32 {
        let first = self.layers_first as usize;
        let further = &draws[first..first + DRAW_LAYERS - 1];
        let chroma = |record: &Self| record.params[2] == OPACITY_CHROMA;
        let graded = further[0].params[1] != GRADE_NONE
            || further
                .iter()
                .any(|r| r.params[0] != GRADE_NONE && !chroma(r));
        self.features(clips)
            | if graded { FEATURE_LAYER_GRADE } else { 0 }
            | if further.iter().any(chroma) {
                FEATURE_LAYER_PLANES
            } else {
                0
            }
    }
}

/// The opacity of a slot that holds the chroma of the layer in the slot
/// below it, which is drawn from both (window.glsl).
const OPACITY_CHROMA: f32 = -1.0;

/// Makes `slot`, above 0, the chroma of the layer below it, which `matrix`
/// (`device::Chroma`) converts, in the `further` records `layered` returned
/// for the draw.
pub(super) fn chroma_layer(further: &mut [Draw; DRAW_LAYERS - 1], slot: usize, matrix: u32) {
    let record = &mut further[slot - 1];
    record.params[0] = matrix as f32;
    record.params[2] = OPACITY_CHROMA;
}

/// Grades the layer a layered draw samples in `slot`, 0 the lowest, in the
/// `further` records `layered` returned for the draw.
pub(super) fn grade_layer(
    further: &mut [Draw; DRAW_LAYERS - 1],
    slot: usize,
    grade: ClientGrade,
    grades: &mut Vec<ColorGrade>,
) {
    let mode = grade.mode(grades);
    match slot {
        0 => further[0].params[1] = mode,
        _ => further[slot - 1].params[0] = mode,
    }
}

/// Premultiplied components of a non-premultiplied 0xAARRGGBB color.
fn premultiplied(argb: u32) -> [f32; 4] {
    let channel = |shift: u32| ((argb >> shift) & 0xff) as f32 / 255.0;
    let alpha = channel(24);
    [
        channel(16) * alpha,
        channel(8) * alpha,
        channel(0) * alpha,
        alpha,
    ]
}

/// A window without a backdrop: its frame and the client image the direct
/// window plan samples (Canvas's direct WindowSurfaceContents). `surface` is
/// None when the texture is gone; the frame is still drawn.
pub(super) fn window(
    local: &EntryLocal,
    clips: ClipSpan,
    ndc_from_scene: &Matrix3,
    style: &WindowStyle,
    texture_transform: &Matrix3,
    surface_opacity: f32,
    surface: Option<(&Placement, (u32, u32))>,
) -> Option<Draw> {
    let b = &style.bounds;
    // Window bounds expanded by one, as WindowSurfaceContents' geometry.
    let quad = [b.left - 1.0, b.top - 1.0, b.right + 1.0, b.bottom + 1.0];
    let mut draw = local_draw(local, clips, ndc_from_scene, quad, KIND_WINDOW);
    draw.window = ltrb(&style.bounds);
    draw.content = ltrb(&style.content_bounds);
    draw.frame = premultiplied(style.frame_color);
    draw.params = [style.radius, local.opacity, surface_opacity, 0.0];
    if let Some((placement, image)) = surface {
        let input_from_window = texture_transform.inverse()?;
        (draw.uv_x, draw.uv_y) = placement.uv(image, &input_from_window)?;
        let size = (image.0 as f32, image.1 as f32);
        draw.coverage = texel_limits(placement.source, size, false);
        draw.limits = texel_limits(placement.source, size, placement.strict);
        draw.flags[2] = 1;
        if placement.strip.is_some() {
            (draw.strip, draw.strip_texel) = placement.strip_uv(image)?;
        }
    }
    Some(draw)
}

pub(super) const MODE_BLUR: u32 = 0;
pub(super) const MODE_GLASS: u32 = 1;
/// Frost-only `BackdropGroup` anchor (`BLEND_DST`): captures and shares the
/// group's frost at its paint position without drawing any glass quad.
pub(super) const MODE_ANCHOR: u32 = 2;

/// One material; std430 layout of `Glass` in `shaders/glass.glsl`. Lengths
/// are target pixels; `shape` and `radii` are in the material's own frame
/// (`to_material`), physical pixels along its axes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Glass {
    ndc: [[f32; 4]; 3],
    scene: [[f32; 4]; 3],
    quad: [f32; 4],
    shape: [f32; 4],
    radii: [f32; 4],
    frost: [f32; 4],
    frost_limits: [f32; 4],
    tint: [f32; 4],
    /// Target pixels to the frame `shape` and `radii` are in, rows of a
    /// 2x3 affine (`Affine::to_material`), and material normals back to
    /// target pixels (`Affine::normal_transform`).
    to_material0: [f32; 4],
    to_material1: [f32; 4],
    normal_transform: [f32; 4],
    thickness: f32,
    refractive_index: f32,
    dispersion: f32,
    bevel_width_scale: f32,
    refraction_depth_scale: f32,
    light_angle: f32,
    light_intensity: f32,
    edge_strength: f32,
    rim_width: f32,
    rim_falloff: f32,
    opposite_light_strength: f32,
    saturation: f32,
    tint_strength: f32,
    brightness: f32,
    opacity: f32,
    mode: u32,
    clip_count: u32,
    /// Window materials: the target's height (fragment rows to target
    /// pixels), the client alpha the material needs, and whether `quad`
    /// holds material bounds (window-local) that confine it.
    target_height: f32,
    alpha_threshold: f32,
    has_material_bounds: u32,
    /// The first of the `clip_count` clips in the frame's clip buffer.
    clip_first: u32,
    /// A blur turned off the target's axes: it covers `shape` in its own
    /// frame, not all of `quad`.
    shaped_blur: u32,
    /// Premultiplied additive RGB bias applied with `frost_scale` when reusing
    /// a cached frost across an animating uniform translucent scrim.
    frost_bias_r: f32,
    frost_bias_g: f32,
    /// Frozen glass: drawn over the material within its shape,
    /// premultiplied; zero otherwise.
    overlay: [f32; 4],
    /// Fades the material under the overlay; 1 for every other material.
    material_opacity: f32,
    /// Non-zero when tint, saturation and brightness leave interior pixels unchanged.
    color_identity: u32,
    /// Linear RGB multiplier applied to sampled frost RGB when reusing a cached
    /// frost across an animating uniform translucent scrim (1.0 otherwise).
    frost_scale: f32,
    frost_bias_b: f32,
    /// Flat-interior half-extents: xy = half_size - max(bevel, 2),
    /// zw = half_size - max_clamped_radius.
    interior: [f32; 4],
    /// Precomputed 3x4 affine color transform (tint -> saturation -> brightness)
    /// for flat interior pixels.
    color_r: [f32; 4],
    color_g: [f32; 4],
    color_b: [f32; 4],
    /// xy = half_size, zw = (cos(light_angle), sin(light_angle)).
    half_size_light: [f32; 4],
}

const _: () = assert!(std::mem::size_of::<Glass>() == 448);

/// Push constants for `slice_simple.frag` (20 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct SliceSimplePass {
    limits: [f32; 4],
    pub(super) opacity: f32,
}

const _: () = assert!(std::mem::size_of::<SliceSimplePass>() == 20);

/// Push constants for `glass_flat.frag` (96 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct GlassFlatPass {
    pub(super) frost_limits: [f32; 4],
    pub(super) color_r: [f32; 4],
    pub(super) color_g: [f32; 4],
    pub(super) color_b: [f32; 4],
    pub(super) overlay: [f32; 4],
    pub(super) mat_op: f32,
    pub(super) op: f32,
    pub(super) apply_color: u32,
    _pad: u32,
}

const _: () = assert!(std::mem::size_of::<GlassFlatPass>() == 96);

/// Push constants for `glass.frag` (128 bytes, the push range every driver
/// has): the record, then the fields the program reads most. Read from the
/// record, Turnip loads them all in the preamble, and on an Adreno 610 that
/// load alone held glass at half its waves.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct GlassPass {
    record: u32,
    thickness: f32,
    bevel_width_scale: f32,
    opacity: f32,
    frost: [f32; 4],
    frost_limits: [f32; 4],
    to_material0: [f32; 4],
    radii: [f32; 4],
    interior: [f32; 4],
    normal_transform: [f32; 4],
    half_size_light: [f32; 4],
}

const _: () = assert!(std::mem::size_of::<GlassPass>() == 128);

/// Push constants for `window_glass_flat.vert` / `window_glass_flat.frag` (120 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct WindowGlassFlatPass {
    limits: [f32; 4],
    frost_limits: [f32; 4],
    color_r: [f32; 4],
    color_g: [f32; 4],
    color_b: [f32; 4],
    frost: [f32; 4],
    target_size: [f32; 2],
    surface_opacity: f32,
    layer_opacity: f32,
    alpha_threshold: f32,
    apply_color: u32,
}

const _: () = assert!(std::mem::size_of::<WindowGlassFlatPass>() == 120);

impl Glass {
    /// Push constants for `glass.frag` drawing this material, record `record`.
    pub(super) fn pass(&self, record: u32) -> GlassPass {
        GlassPass {
            record,
            thickness: self.thickness,
            bevel_width_scale: self.bevel_width_scale,
            opacity: self.opacity,
            frost: self.frost,
            frost_limits: self.frost_limits,
            to_material0: self.to_material0,
            radii: self.radii,
            interior: self.interior,
            normal_transform: self.normal_transform,
            half_size_light: self.half_size_light,
        }
    }

    /// Flat-interior 3x4 color rows and `apply_color` flag with the frost
    /// scrim affine `(frost_scale, frost_bias)` pre-composed on the input.
    pub(super) fn flat_color_rows(&self) -> ([[f32; 4]; 3], u32) {
        let is_glass = self.mode == MODE_GLASS;
        let s = self.frost_scale;
        let b = [self.frost_bias_r, self.frost_bias_g, self.frost_bias_b];
        let has_affine = (s - 1.0).abs() > 1e-6
            || b[0].abs() > 1e-6
            || b[1].abs() > 1e-6
            || b[2].abs() > 1e-6;
        let mut rows = if is_glass {
            [self.color_r, self.color_g, self.color_b]
        } else {
            [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
            ]
        };
        if has_affine {
            for row in &mut rows {
                row[3] += row[0] * b[0] + row[1] * b[1] + row[2] * b[2];
                row[0] *= s;
                row[1] *= s;
                row[2] *= s;
            }
        }
        let apply_color = u32::from((is_glass && self.color_identity == 0) || has_affine);
        (rows, apply_color)
    }

    /// Push constants for `glass_flat.frag` (zero SSBO traffic in fragment).
    pub(super) fn flat_pass(&self) -> GlassFlatPass {
        let is_glass = self.mode == MODE_GLASS;
        let ([color_r, color_g, color_b], apply_color) = self.flat_color_rows();
        GlassFlatPass {
            frost_limits: self.frost_limits,
            color_r,
            color_g,
            color_b,
            overlay: if is_glass { self.overlay } else { [0.0; 4] },
            mat_op: self.material_opacity,
            op: self.opacity,
            apply_color,
            _pad: 0,
        }
    }

    pub(super) fn set_frost_affine(&mut self, scale: f32, bias: [f32; 3]) {
        self.frost_scale = scale;
        self.frost_bias_r = bias[0];
        self.frost_bias_g = bias[1];
        self.frost_bias_b = bias[2];
    }

    pub(super) fn has_overlay(&self) -> bool {
        self.overlay[3] > 0.0
    }

    pub(super) fn set_overlay(&mut self, premul: [f32; 4]) {
        self.overlay = premul;
    }

    pub(super) fn is_mode_glass(&self) -> bool {
        self.mode == MODE_GLASS
    }

    pub(super) fn clip_span(&self) -> ClipSpan {
        ClipSpan {
            first: self.clip_first,
            count: self.clip_count,
        }
    }

    pub(super) fn quad_bounds(&self) -> [f32; 4] {
        self.quad
    }

    /// Feeds everything that decides a flat glass interior's pixels at any
    /// target coordinate (independent of outer shape, radii, bevels, or clips).
    pub(super) fn hash_flat_interior(&self, made: u64, state: &mut impl std::hash::Hasher) {
        state.write_u64(made);
        hash_f32_slice(&self.frost, state);
        hash_words(&self.flat_pass(), state);
    }
}

pub(super) use crate::fast_hasher::FastHasher;

/// 1-entry cache mapping an interned `ClipSpan` to its content hash across
/// consecutive draws, shapes, or text quads within a single frame.
#[derive(Clone, Copy, Default)]
pub(super) struct ClipHashCache {
    last: Option<(ClipSpan, u64)>,
}

impl ClipHashCache {
    #[inline(always)]
    pub(super) fn hash_span(
        &mut self,
        span: ClipSpan,
        clips: &[ClipRecord],
        edges: &[[f32; 4]],
        state: &mut impl std::hash::Hasher,
    ) {
        if span.is_empty() {
            return;
        }
        let digest = match self.last {
            Some((prev, cached)) if prev == span => cached,
            _ => {
                let mut ch = FastHasher::new();
                hash_clips(span, clips, edges, &mut ch);
                let h = std::hash::Hasher::finish(&ch);
                self.last = Some((span, h));
                h
            }
        };
        state.write_u64(digest);
    }
}

/// A record the composer fingerprints whole: `repr(C)` and only 4-byte
/// fields, so every byte is a field and none is padding.
trait Words: Copy {}
impl Words for ClipRecord {}
impl Words for Draw {}
impl Words for Glass {}
impl Words for GlassFlatPass {}
impl Words for Shape {}
impl Words for GradStop {}
impl Words for TexQuad {}
impl Words for ColorGrade {}

const _: () = assert!(std::mem::size_of::<ClipRecord>() == 112);

fn as_bytes<T: Words>(record: &T) -> &[u8] {
    // SAFETY: `Words` records are `repr(C)` structs of `f32` and `u32`
    // fields: sized in whole 4-byte words with no uninitialized padding.
    unsafe {
        std::slice::from_raw_parts(
            (record as *const T).cast::<u8>(),
            std::mem::size_of::<T>(),
        )
    }
}

#[inline(always)]
fn hash_words<T: Words>(record: &T, state: &mut impl std::hash::Hasher) {
    state.write(as_bytes(record));
}

#[inline(always)]
pub(super) fn hash_u32_slice(slice: &[u32], state: &mut impl std::hash::Hasher) {
    if slice.is_empty() {
        return;
    }
    // SAFETY: `u32` has no uninitialized padding bytes and `u8` has alignment 1.
    let bytes = unsafe {
        std::slice::from_raw_parts(slice.as_ptr().cast::<u8>(), std::mem::size_of_val(slice))
    };
    state.write(bytes);
}

#[inline(always)]
pub(super) fn hash_f32_slice(slice: &[f32], state: &mut impl std::hash::Hasher) {
    if slice.is_empty() {
        return;
    }
    // SAFETY: `f32` has no uninitialized padding bytes and `u8` has alignment 1.
    let bytes = unsafe {
        std::slice::from_raw_parts(slice.as_ptr().cast::<u8>(), std::mem::size_of_val(slice))
    };
    state.write(bytes);
}

#[inline(always)]
pub(super) fn hash_i32_slice(slice: &[i32], state: &mut impl std::hash::Hasher) {
    if slice.is_empty() {
        return;
    }
    // SAFETY: `i32` has no uninitialized padding bytes and `u8` has alignment 1.
    let bytes = unsafe {
        std::slice::from_raw_parts(slice.as_ptr().cast::<u8>(), std::mem::size_of_val(slice))
    };
    state.write(bytes);
}

#[inline(always)]
pub(super) fn hash_f32_4_slice(slice: &[[f32; 4]], state: &mut impl std::hash::Hasher) {
    if slice.is_empty() {
        return;
    }
    // SAFETY: `[f32; 4]` has no uninitialized padding bytes and `u8` has alignment 1.
    let bytes = unsafe {
        std::slice::from_raw_parts(slice.as_ptr().cast::<u8>(), std::mem::size_of_val(slice))
    };
    state.write(bytes);
}

fn hash_words_slice<T: Words>(slice: &[T], state: &mut impl std::hash::Hasher) {
    if slice.is_empty() {
        return;
    }
    // SAFETY: `Words` records are `repr(C)` structs of `f32` and `u32`
    // fields with no uninitialized padding, and `u8` has alignment 1.
    let bytes = unsafe {
        std::slice::from_raw_parts(slice.as_ptr().cast::<u8>(), std::mem::size_of_val(slice))
    };
    state.write(bytes);
}

fn hash_edges(edges: &[[f32; 4]], first: u32, count: u32, state: &mut impl std::hash::Hasher) {
    let start = first as usize;
    if let Some(slice) = edges.get(start..start.saturating_add(count as usize))
        && !slice.is_empty()
    {
        // SAFETY: `[f32; 4]` has no uninitialized padding bytes and `u8`
        // has alignment 1.
        let bytes = unsafe {
            std::slice::from_raw_parts(slice.as_ptr().cast::<u8>(), std::mem::size_of_val(slice))
        };
        state.write(bytes);
    }
}

/// Feeds `clips[span]` into `state`, with the edges of their paths.
#[inline(always)]
fn hash_clips(
    span: ClipSpan,
    clips: &[ClipRecord],
    edges: &[[f32; 4]],
    state: &mut impl std::hash::Hasher,
) {
    let start = span.first as usize;
    for clip in clips.get(start..start + span.count as usize).unwrap_or(&[]) {
        // Where the edges sit in the frame's buffer is not what they are.
        let [first, count, _, path] = clip.path;
        clip.hash_fields(state);
        if path != 0 {
            hash_edges(edges, first, count, state);
        }
    }
}

impl Draw {
    /// Feeds everything that decides the draw's pixels but its image into
    /// `state`: the record and its clips.
    pub(super) fn hash_into(
        &self,
        clips: &[ClipRecord],
        edges: &[[f32; 4]],
        state: &mut impl std::hash::Hasher,
    ) {
        self.hash_into_cached(clips, edges, state, &mut ClipHashCache::default());
    }

    /// Like `hash_into`, reusing `clip_cache` across consecutive records
    /// sharing the same interned `ClipSpan`.
    #[inline(always)]
    pub(super) fn hash_into_cached(
        &self,
        clips: &[ClipRecord],
        edges: &[[f32; 4]],
        state: &mut impl std::hash::Hasher,
        clip_cache: &mut ClipHashCache,
    ) {
        // Where its clips sit in the frame's buffer is not what they are,
        // nor where the records of its further layers do: what those hold
        // follows from the draw and its client's content. Hash the unchanged
        // byte ranges directly without copying the 288-byte `Draw` record.
        const PARAMS_OFF: usize = std::mem::offset_of!(Draw, params);
        const FLAGS_OFF: usize = std::mem::offset_of!(Draw, flags);
        const CLIP_FIRST_OFF: usize = std::mem::offset_of!(Draw, clip_first);
        const STRIP_TEXEL_OFF: usize = std::mem::offset_of!(Draw, strip_texel);
        const LAYERS_FIRST_OFF: usize = std::mem::offset_of!(Draw, layers_first);
        const _: () = assert!(PARAMS_OFF == 224);
        const _: () = assert!(FLAGS_OFF == 240);
        const _: () = assert!(CLIP_FIRST_OFF == 272);
        const _: () = assert!(STRIP_TEXEL_OFF == 276);
        const _: () = assert!(LAYERS_FIRST_OFF == 284);

        let bytes = as_bytes(self);
        // Where a ColorGrade sits in the frame's grade buffer is not what it
        // is: its actual parameters are hashed into the client's content hash.
        if self.params[3] >= 1.0 {
            state.write(&bytes[..PARAMS_OFF]);
            let clamped = [
                self.params[0].to_bits(),
                self.params[1].to_bits(),
                self.params[2].to_bits(),
                1.0f32.to_bits(),
            ];
            hash_u32_slice(&clamped, state);
            state.write(&bytes[FLAGS_OFF..CLIP_FIRST_OFF]);
        } else {
            state.write(&bytes[..CLIP_FIRST_OFF]);
        }
        // Hash `strip_texel` directly in a register, omitting `clip_first` and `layers_first`.
        let strip_texel_bits = u64::from(self.strip_texel[0].to_bits())
            | (u64::from(self.strip_texel[1].to_bits()) << 32);
        state.write_u64(strip_texel_bits);
        let span = ClipSpan {
            first: self.clip_first,
            count: self.flags[1],
        };
        clip_cache.hash_span(span, clips, edges, state);
    }
}

/// Shrinks a target-pixel rectangle `rect` to lie strictly inside every
/// axis-aligned rectangle or rounded-rectangle clip in `span` (where
/// `clipCoverage` is guaranteed 1.0 across all 2x2 pixel quads). Returns
/// `None` if any clip is a path, rotated/projective, or leaves an empty box.
pub(super) fn shrink_rect_by_clips(
    mut rect: [f32; 4],
    scene_from_target: &[[f32; 4]; 3],
    span: ClipSpan,
    clips: &[ClipRecord],
    edges: &[[f32; 4]],
) -> Option<[f32; 4]> {
    let start = span.first as usize;
    let end = start.checked_add(span.count as usize)?;
    let run = clips.get(start..end)?;
    for clip in run {
        let xform = clip.target_transform(scene_from_target)?;
        let intersect_clip = |q: [f32; 4]| intersect(rect, xform.to_target(q)?);
        let (sx, sy) = xform.scale();
        if clip.path[3] != 0 {
            let first = clip.path[0] as usize;
            let count = clip.path[1] as usize;
            let slice = edges.get(first..first.checked_add(count)?)?;
            let pad = 1.5 * sx.max(sy).max(1.0);
            let inner = path_inscribed_interior(clip.rect, slice, clip.path[2] != 0, pad)?;
            rect = intersect_clip(inner)?;
            continue;
        }
        let [cl, ct, cr, cb] = clip.rect;
        rect = if clip.is_hard() {
            intersect_clip([cl + sx, ct + sy, cr - sx, cb - sy])?
        } else {
            let area = |[x0, y0, x1, y1]: [f32; 4]| (x1 - x0) * (y1 - y0);
            clip.inscribed_bars(clip.rect, 1.0, 1.0, 2.0 * (sx + sy))
                .into_iter()
                .filter_map(intersect_clip)
                .max_by(|a, b| area(*a).total_cmp(&area(*b)))?
        };
    }
    Some(rect)
}

impl Glass {
    /// Stores the target-to-frost map: `uv = (target - frost.xy) * frost.zw`.
    fn set_frost_rect(&mut self, left: f32, top: f32, right: f32, bottom: f32) {
        let inv_w = if right != left {
            1.0 / (right - left)
        } else {
            0.0
        };
        let inv_h = if bottom != top {
            1.0 / (bottom - top)
        } else {
            0.0
        };
        self.frost = [left, top, inv_w, inv_h];
    }

    /// Maps the glass onto its frost, `plan`'s last level at the top left of
    /// `storage` texels (the frost images' last level).
    pub(super) fn place_frost(&mut self, plan: &FrostPlan, storage: (u32, u32)) {
        let (width, height) = plan.level_size(plan.levels() - 1);
        let [left, top, right, bottom] = plan.covered();
        let (sw, sh) = (storage.0 as f32, storage.1 as f32);
        self.set_frost_rect(
            left,
            top,
            left + (right - left) * sw / width as f32,
            top + (bottom - top) * sh / height as f32,
        );
        self.frost_limits = [
            0.5 / sw,
            0.5 / sh,
            (width as f32 - 0.5) / sw,
            (height as f32 - 0.5) / sh,
        ];
    }

    /// Target pixel bounds this standalone material can write (left, top,
    /// right, bottom, rounded out by 1 px for antialiasing).
    pub(super) fn output_bounds(&self, target: (u32, u32)) -> [i32; 4] {
        target_bounds_padded(self.quad, 1, target)
    }

    /// `output_bounds` further intersected with the conservative target-pixel
    /// bounding boxes of all axis-aligned clips (including path clips' outer
    /// rects, padded by 2 px so 2x2 derivative quads near clip edges remain
    /// intact).
    pub(super) fn clipped_output_bounds(
        &self,
        clips: &[ClipRecord],
        target: (u32, u32),
    ) -> [i32; 4] {
        let mut bounds = self.output_bounds(target);
        if self.clip_count == 0 {
            return bounds;
        }
        let start = self.clip_first as usize;
        let Some(end) = start.checked_add(self.clip_count as usize) else {
            return bounds;
        };
        let Some(run) = clips.get(start..end) else {
            return bounds;
        };
        for clip in run {
            let Some(xform) = clip.target_transform(&self.scene) else {
                continue;
            };
            let Some(clip_rect) = xform.to_target(clip.rect) else {
                return [0, 0, 0, 0];
            };
            bounds = pixels_intersect(bounds, target_bounds_padded(clip_rect, 2, target));
            if pixels_empty(bounds) {
                return [0, 0, 0, 0];
            }
        }
        bounds
    }

    /// True when this material is an unclipped, unshaped plain blur eligible
    /// for a single `GlassFlat` draw.
    /// The cases of `shaders/features.glsl` this material needs drawn on
    /// its own (`FEATURE_*`), with `clips` the frame's clips.
    pub(super) fn features(&self, clips: &[ClipRecord]) -> u32 {
        clip_features(clips, self.clip_first, self.clip_count) | self.shading_features()
    }

    /// `features` but the clips: behind a window, the window's clips cut
    /// the material.
    pub(super) fn shading_features(&self) -> u32 {
        let mut features = 0;
        if self.mode == MODE_GLASS {
            features |= FEATURE_GLASS;
            let half_min = self.half_size_light[0].min(self.half_size_light[1]);
            let bevel = (self.thickness.max(0.0001) * self.bevel_width_scale).max(0.0001);
            let min_radius = self
                .radii
                .into_iter()
                .fold(f32::INFINITY, |acc, r| acc.min(r.clamp(0.0, half_min)));
            if bevel > min_radius - 1e-4 {
                features |= FEATURE_WIDE_BEVEL;
                if min_radius <= 0.26 * bevel || min_radius <= 0.002 {
                    features |= FEATURE_SQUARE_BEVEL;
                }
            }
        }
        if self.dispersion > 0.0 {
            features |= FEATURE_DISPERSION;
        }
        if self.color_identity == 0 {
            features |= FEATURE_COLOR;
        }
        if (self.frost_scale - 1.0).abs() > 1e-6
            || self.frost_bias_r.abs() > 1e-6
            || self.frost_bias_g.abs() > 1e-6
            || self.frost_bias_b.abs() > 1e-6
        {
            features |= FEATURE_FROST_AFFINE;
        }
        if self.shaped_blur != 0 {
            features |= FEATURE_SHAPED;
        }
        if self.overlay != [0.0; 4] || self.material_opacity != 1.0 {
            features |= FEATURE_OVERLAY;
        }
        if self.has_material_bounds != 0 {
            features |= FEATURE_BOUNDS;
        }
        features
    }

    pub(super) fn is_anchor(&self) -> bool {
        self.mode == MODE_ANCHOR
    }

    /// Target-pixels-to-scene matrix recorded for this material.
    pub(super) fn scene_from_target(&self) -> &[[f32; 4]; 3] {
        &self.scene
    }

    pub(super) fn set_anchor(&mut self) {
        self.mode = MODE_ANCHOR;
    }

    pub(super) fn is_plain_flat(&self) -> bool {
        self.mode == MODE_BLUR && self.clip_count == 0 && self.shaped_blur == 0
    }

    /// Target-pixel rectangle guaranteed to be wholly covered by a plain flat
    /// blur's quad (`ceil` inside left/top, `floor` inside right/bottom).
    pub(super) fn plain_flat_cover(&self, target: (u32, u32)) -> Option<[i32; 4]> {
        let rect = pixels_intersect(
            inscribed_pixels(self.quad, 1)?,
            [0, 0, target.0 as i32, target.1 as i32],
        );
        (!pixels_empty(rect)).then_some(rect)
    }

    /// Target-to-frost UV mapping `[ox, oy, sx, sy]` such that
    /// `uv = (target - [ox, oy]) * [sx, sy]`.
    pub(super) fn frost_map(&self) -> [f32; 4] {
        self.frost
    }

    pub(super) fn is_shaped_blur(&self) -> bool {
        self.shaped_blur != 0
    }

    /// Target-pixel rectangle fully covered by this opaque material's quad
    /// inside its clip's corner-free interior (without subtracting a glass's
    /// narrow edge bevel). Used to verify that a stacked heavy blur derives
    /// 100% of its input from this material rather than underlying background.
    pub(super) fn opaque_quad_cover(
        &self,
        clips: &[ClipRecord],
        edges: &[[f32; 4]],
        size: (u32, u32),
    ) -> Option<[i32; 4]> {
        if self.shaped_blur != 0 || !self.is_opaque_flat() {
            return None;
        }
        let target_f = [0.0, 0.0, size.0 as f32, size.1 as f32];
        let mut rect = intersect(self.quad, target_f)?;
        let area = |[x0, y0, x1, y1]: [f32; 4]| (x1 - x0) * (y1 - y0);
        if self.mode == MODE_GLASS {
            let (shape_rect, [r_tl, r_tr, r_br, r_bl]) = self.target_glass_shape()?;
            let left_r = r_tl.max(r_bl);
            let top_r = r_tl.max(r_tr);
            let right_r = r_tr.max(r_br);
            let bot_r = r_bl.max(r_br);
            let h_bar = [
                shape_rect[0],
                shape_rect[1] + top_r,
                shape_rect[2],
                shape_rect[3] - bot_r,
            ];
            let v_bar = [
                shape_rect[0] + left_r,
                shape_rect[1],
                shape_rect[2] - right_r,
                shape_rect[3],
            ];
            rect = [h_bar, v_bar]
                .into_iter()
                .filter_map(|bar| intersect(rect, bar))
                .max_by(|a, b| area(*a).total_cmp(&area(*b)))?;
        }
        if self.clip_count > 0 {
            let start = self.clip_first as usize;
            let end = start.checked_add(self.clip_count as usize)?;
            let run = clips.get(start..end)?;
            for clip in run {
                let xform = clip.target_transform(&self.scene)?;
                let intersect_clip = |q: [f32; 4]| intersect(rect, xform.to_target(q)?);
                if clip.path[3] != 0 {
                    let first = clip.path[0] as usize;
                    let count = clip.path[1] as usize;
                    let slice = edges.get(first..first.checked_add(count)?)?;
                    let (sx, sy) = xform.scale();
                    let pad = 1.5 * sx.max(sy).max(1.0);
                    let inner =
                        path_inscribed_interior(clip.rect, slice, clip.path[2] != 0, pad)?;
                    rect = intersect_clip(inner)?;
                } else if clip.is_hard() {
                    rect = intersect_clip(clip.rect)?;
                } else {
                    rect = clip
                        .inscribed_bars(clip.rect, 1.0, 1.0, 0.0)
                        .into_iter()
                        .filter_map(intersect_clip)
                        .max_by(|a, b| area(*a).total_cmp(&area(*b)))?;
                }
            }
        }
        inscribed_pixels(rect, 32 * 32)
    }

    /// Target-pixel outer rectangle covered by this opaque material's quad
    /// intersected with every clip's bounding box (preserving rounded-rect
    /// corner regions). Paired with `opaque_contains_rect` so a heavy stacked
    /// blur can chain when its blur margin grazes the parent's rounded corners
    /// while every visible child output remains strictly inside the parent's
    /// corner-free interior.
    pub(super) fn quad_clip_bounds(
        &self,
        clips: &[ClipRecord],
        edges: &[[f32; 4]],
        size: (u32, u32),
    ) -> Option<[i32; 4]> {
        if self.shaped_blur != 0 || !self.is_opaque_flat() {
            return None;
        }
        let target_f = [0.0, 0.0, size.0 as f32, size.1 as f32];
        let mut rect = intersect(self.quad, target_f)?;
        if self.clip_count > 0 {
            let start = self.clip_first as usize;
            let end = start.checked_add(self.clip_count as usize)?;
            let run = clips.get(start..end)?;
            for clip in run {
                let xform = clip.target_transform(&self.scene)?;
                let intersect_clip = |q: [f32; 4]| intersect(rect, xform.to_target(q)?);
                if clip.path[3] != 0 {
                    let first = clip.path[0] as usize;
                    let count = clip.path[1] as usize;
                    let slice = edges.get(first..first.checked_add(count)?)?;
                    let (sx, sy) = xform.scale();
                    let pad = 1.5 * sx.max(sy).max(1.0);
                    let inner =
                        path_inscribed_interior(clip.rect, slice, clip.path[2] != 0, pad)?;
                    rect = intersect_clip(inner)?;
                } else {
                    rect = intersect_clip(clip.rect)?;
                }
            }
        }
        inscribed_pixels(rect, 32 * 32)
    }

    /// True when `query` lies strictly inside this opaque material's quad and
    /// every clip's corner-free interior (for a rounded-rect clip, inside
    /// either its horizontal or vertical corner-free bar).
    pub(super) fn opaque_contains_rect(
        &self,
        clips: &[ClipRecord],
        edges: &[[f32; 4]],
        query: [i32; 4],
        size: (u32, u32),
    ) -> bool {
        if self.shaped_blur != 0 || !self.is_opaque_flat() || pixels_empty(query) {
            return false;
        }
        let target_f = [0.0, 0.0, size.0 as f32, size.1 as f32];
        let Some(quad) = intersect(self.quad, target_f) else {
            return false;
        };
        let Some(quad_px) = inscribed_pixels(quad, 1) else {
            return false;
        };
        if !pixels_contain(quad_px, query) {
            return false;
        }
        if self.mode == MODE_GLASS {
            let Some((shape_rect, [r_tl, r_tr, r_br, r_bl])) = self.target_glass_shape() else {
                return false;
            };
            let Some(shape_px) = intersect(shape_rect, target_f).and_then(|r| inscribed_pixels(r, 1))
            else {
                return false;
            };
            if !pixels_contain(shape_px, query) {
                return false;
            }
            // A rounded rectangle is convex, so `query` lies strictly inside
            // it iff all four vertices clear every rounded corner arc (with a
            // 1 px conservative edge-AA margin).
            let [sl, st, sr, sb] = shape_rect;
            let [ql, qt, qr, qb] = query.map(|v| v as f32);
            let corner_ok = |dx: f32, dy: f32, r: f32| -> bool {
                if r <= 0.0 || dx <= 0.0 || dy <= 0.0 {
                    true
                } else {
                    let eff = r - 1.0;
                    eff > 0.0 && dx * dx + dy * dy <= eff * eff
                }
            };
            if !corner_ok(sl + r_tl - ql, st + r_tl - qt, r_tl)
                || !corner_ok(qr - (sr - r_tr), st + r_tr - qt, r_tr)
                || !corner_ok(qr - (sr - r_br), qb - (sb - r_br), r_br)
                || !corner_ok(sl + r_bl - ql, qb - (sb - r_bl), r_bl)
            {
                return false;
            }
        }
        if self.clip_count == 0 {
            return true;
        }
        let start = self.clip_first as usize;
        let Some(end) = start.checked_add(self.clip_count as usize) else {
            return false;
        };
        let Some(run) = clips.get(start..end) else {
            return false;
        };
        for clip in run {
            let Some(xform) = clip.target_transform(&self.scene) else {
                return false;
            };
            let contains = |q: [f32; 4]| {
                xform
                    .to_target(q)
                    .and_then(|r| intersect(r, target_f))
                    .and_then(|r| inscribed_pixels(r, 1))
                    .is_some_and(|r| pixels_contain(r, query))
            };
            if clip.path[3] != 0 {
                let first = clip.path[0] as usize;
                let count = clip.path[1] as usize;
                let Some(slice) = first
                    .checked_add(count)
                    .and_then(|e| edges.get(first..e))
                else {
                    return false;
                };
                let (sx, sy) = xform.scale();
                let pad = 1.5 * sx.max(sy).max(1.0);
                let Some(inner) =
                    path_inscribed_interior(clip.rect, slice, clip.path[2] != 0, pad)
                else {
                    return false;
                };
                if !contains(inner) {
                    return false;
                }
            } else if clip.is_hard() {
                if !contains(clip.rect) {
                    return false;
                }
            } else if !clip
                .inscribed_bars(clip.rect, 1.0, 1.0, 0.0)
                .into_iter()
                .any(contains)
            {
                return false;
            }
        }
        true
    }

    /// Target-pixel rectangle covered by this material's flat fast path
    /// (`GlassFlat`): `plain_flat_cover` for an unclipped plain blur, else
    /// `flat_interior_rect_with_edges`.
    pub(super) fn flat_cover(
        &self,
        clips: &[ClipRecord],
        edges: &[[f32; 4]],
        size: (u32, u32),
    ) -> Option<[i32; 4]> {
        if self.is_plain_flat() {
            self.plain_flat_cover(size)
        } else {
            self.flat_interior_rect_with_edges(clips, edges)
        }
    }

    /// Decomposes an axis-aligned upright or quarter-turn `to_material` affine
    /// transform (`mx = a*tx + b*ty + bx`, `my = c*tx + d*ty + by`).
    /// Returns `(swapped, x_coeff, y_coeff)` where:
    /// - `!swapped`: `mx = x_coeff * tx + bx`, `my = y_coeff * ty + by`
    /// - `swapped`:  `mx = y_coeff * ty + bx`, `my = x_coeff * tx + by`
    /// In both cases `x_coeff` maps target X and `y_coeff` maps target Y.
    fn to_material_ortho(&self) -> Option<(bool, f32, f32)> {
        let m00 = self.to_material0[0];
        let m01 = self.to_material0[1];
        let m10 = self.to_material1[0];
        let m11 = self.to_material1[1];
        if m01.abs() <= 1e-6 && m10.abs() <= 1e-6 && m00.abs() > 1e-6 && m11.abs() > 1e-6 {
            Some((false, m00, m11))
        } else if m00.abs() <= 1e-6 && m11.abs() <= 1e-6 && m01.abs() > 1e-6 && m10.abs() > 1e-6 {
            Some((true, m10, m01))
        } else {
            None
        }
    }

    /// Target-pixel outer rectangle of this axis-aligned `MODE_GLASS` shape
    /// (before clamping to `self.quad` or clips), together with its circular
    /// corner radii `[ul, ur, lr, ll]` mapped into target pixels.
    pub(super) fn target_glass_shape(&self) -> Option<([f32; 4], [f32; 4])> {
        if self.mode != MODE_GLASS || self.shaped_blur != 0 {
            return None;
        }
        let (swapped, cx_coeff, cy_coeff) = self.to_material_ortho()?;
        let ax = cx_coeff.abs();
        let ay = cy_coeff.abs();
        if (ax - ay).abs() > 1e-4 * ax.max(ay) {
            return None;
        }
        let cx = self.half_size_light[0];
        let cy = self.half_size_light[1];
        let rect = self.material_centered_rect_to_target([-cx, -cy, cx, cy])?;
        let limit = cx.min(cy);
        let inv = 1.0 / ax;
        // Permute radii from material corners [tl, tr, br, bl] into target-space
        // corners [tl, tr, br, bl] for flips and quarter-turn rotations.
        let scaled = self.radii.map(|v| v.clamp(0.0, limit) * inv);
        let mat_corner = |mr: bool, mb: bool| match (mr, mb) {
            (false, false) => scaled[0],
            (true, false) => scaled[1],
            (true, true) => scaled[2],
            (false, true) => scaled[3],
        };
        let flip_x = cx_coeff < 0.0;
        let flip_y = cy_coeff < 0.0;
        let r = if !swapped {
            [
                mat_corner(flip_x, flip_y),
                mat_corner(!flip_x, flip_y),
                mat_corner(!flip_x, !flip_y),
                mat_corner(flip_x, !flip_y),
            ]
        } else {
            // mx = cy_coeff * ty + bx (target Y -> material X),
            // my = cx_coeff * tx + by (target X -> material Y).
            [
                mat_corner(flip_y, flip_x),
                mat_corner(flip_y, !flip_x),
                mat_corner(!flip_y, !flip_x),
                mat_corner(!flip_y, flip_x),
            ]
        };
        Some((rect, r))
    }

    /// Up to two target-pixel rectangles (horizontal and vertical corner-free
    /// inscribed bars) strictly inside this opaque glass surface's rounded
    /// boundary (inset by 1 px for edge AA, independent of bevel width) and
    /// any axis-aligned clips. `glass_shading.glsl` writes `alpha == 1.0`
    /// across the bevel as well as the flat interior when `is_opaque_flat()`
    /// holds over an opaque frost.
    pub(super) fn opaque_inscribed_rects(
        &self,
        clips: &[ClipRecord],
        edges: &[[f32; 4]],
        size: (u32, u32),
    ) -> [Option<[i32; 4]>; 2] {
        if !self.is_opaque_flat() || self.shaped_blur != 0 {
            return [None, None];
        }
        if self.mode != MODE_GLASS {
            return [self.opaque_quad_cover(clips, edges, size), None];
        }
        let Some((shape_rect, [r_tl, r_tr, r_br, r_bl])) = self.target_glass_shape() else {
            return [None, None];
        };
        let target_f = [0.0, 0.0, size.0 as f32, size.1 as f32];
        let Some(base) = intersect(shape_rect, self.quad).and_then(|r| intersect(r, target_f))
        else {
            return [None, None];
        };
        let Some((_, cx_coeff, _)) = self.to_material_ortho() else {
            return [None, None];
        };
        let ax = cx_coeff.abs();
        let left_r = r_tl.max(r_bl);
        let top_r = r_tl.max(r_tr);
        let right_r = r_tr.max(r_br);
        let bot_r = r_bl.max(r_br);
        // `glass_shading.glsl` evaluates `clamp(0.5 - signed_distance, 0, 1)`
        // at pixel centers (`ix + 0.5`). `inscribed_pixels` (`ceil..floor`)
        // already keeps every pixel center at least 0.5 target px inside the
        // straight edges, which is >= 0.5 material units whenever `ax >= 1.0`.
        // Only zoomed-up materials (`ax < 1.0`) need extra target-px padding.
        let aa_pad = if ax >= 1.0 - 1e-4 {
            0.0
        } else {
            0.5 / ax - 0.5 + 1e-3
        };
        let raw_bars: [Option<[f32; 4]>; 2] = if left_r <= 0.0
            && top_r <= 0.0
            && right_r <= 0.0
            && bot_r <= 0.0
        {
            [
                intersect(
                    base,
                    [
                        shape_rect[0] + aa_pad,
                        shape_rect[1] + aa_pad,
                        shape_rect[2] - aa_pad,
                        shape_rect[3] - aa_pad,
                    ],
                ),
                None,
            ]
        } else {
            let h_bar = intersect(
                base,
                [
                    shape_rect[0] + aa_pad,
                    shape_rect[1] + if top_r > 0.0 { top_r + aa_pad } else { aa_pad },
                    shape_rect[2] - aa_pad,
                    shape_rect[3] - if bot_r > 0.0 { bot_r + aa_pad } else { aa_pad },
                ],
            );
            let v_bar = intersect(
                base,
                [
                    shape_rect[0] + if left_r > 0.0 { left_r + aa_pad } else { aa_pad },
                    shape_rect[1] + aa_pad,
                    shape_rect[2] - if right_r > 0.0 { right_r + aa_pad } else { aa_pad },
                    shape_rect[3] - aa_pad,
                ],
            );
            [h_bar, v_bar]
        };
        let to_px = |mut r: [f32; 4]| -> Option<[i32; 4]> {
            if self.clip_count > 0 {
                r = shrink_rect_by_clips(
                    r,
                    &self.scene,
                    ClipSpan {
                        first: self.clip_first,
                        count: self.clip_count,
                    },
                    clips,
                    edges,
                )?;
            }
            inscribed_pixels(r, 32 * 32)
        };
        let mut out = [None, None];
        let mut n = 0usize;
        for bar in raw_bars.into_iter().flatten() {
            if let Some(px) = to_px(bar) {
                if n == 0 || out[0] != Some(px) {
                    out[n] = Some(px);
                    n += 1;
                }
            }
        }
        out
    }

    /// True when `GlassFlat` writes full opacity (`alpha == 1.0`) for an
    /// opaque frost, so hardware blending can be disabled on the main target.
    pub(super) fn is_opaque_flat(&self) -> bool {
        !self.is_anchor()
            && self.opacity >= 1.0
            && (self.mode != MODE_GLASS || self.material_opacity >= 1.0)
    }

    /// Maps a centered material-space rectangle `[x0, y0, x1, y1]` (relative
    /// to `(cx, cy)`) into target pixels when `self.to_material` is axis-aligned
    /// (upright or quarter-turn).
    fn material_centered_rect_to_target(
        &self,
        [x0, y0, x1, y1]: [f32; 4],
    ) -> Option<[f32; 4]> {
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let (swapped, cx_coeff, cy_coeff) = self.to_material_ortho()?;
        let cx = self.half_size_light[0];
        let cy = self.half_size_light[1];
        let bx = self.to_material0[2];
        let by = self.to_material1[2];
        let (tx0, tx1, ty0, ty1) = if !swapped {
            (
                (cx + x0 - bx) / cx_coeff,
                (cx + x1 - bx) / cx_coeff,
                (cy + y0 - by) / cy_coeff,
                (cy + y1 - by) / cy_coeff,
            )
        } else {
            (
                (cy + y0 - by) / cx_coeff,
                (cy + y1 - by) / cx_coeff,
                (cx + x0 - bx) / cy_coeff,
                (cx + x1 - bx) / cy_coeff,
            )
        };
        Some([tx0.min(tx1), ty0.min(ty1), tx0.max(tx1), ty0.max(ty1)])
    }

    /// Up to three disjoint unclipped target-pixel rectangles strictly inside
    /// a glass surface's flat interior (signed_distance <= -inset, coverage ==
    /// 1.0). For rounded rectangles and partially-rounded sheets (such as top-
    /// or bottom-rounded drawers and shades), decomposing the flat interior
    /// into a center band plus up to two corner-free caps lets `GlassFlat`
    /// cover the cross interior while `Program::Glass` shades only the hollow
    /// beveled rim and corner arcs. Circles and narrow pills fall back to the
    /// largest corner-arc inscribed rectangle.
    fn glass_shape_flat_rects(&self) -> [Option<[f32; 4]>; 3] {
        if self.to_material_ortho().is_none() {
            return [None, None, None];
        }
        let [ix, iy, rx, ry] = self.interior;
        if ix <= 0.0 || iy <= 0.0 {
            return [None, None, None];
        }
        let cx = self.half_size_light[0];
        let cy = self.half_size_light[1];
        let limit = cx.min(cy);
        let r_tl = self.radii[0].clamp(0.0, limit);
        let r_tr = self.radii[1].clamp(0.0, limit);
        let r_br = self.radii[2].clamp(0.0, limit);
        let r_bl = self.radii[3].clamp(0.0, limit);
        let rect_area = |[x0, y0, x1, y1]: [f32; 4]| {
            if x1 > x0 && y1 > y0 {
                (x1 - x0) * (y1 - y0)
            } else {
                0.0
            }
        };
        let pack = |raw: [[f32; 4]; 3]| -> ([Option<[f32; 4]>; 3], f32) {
            let mut out = [None; 3];
            let mut count = 0usize;
            let mut total = 0.0f32;
            for r in raw {
                let a = rect_area(r);
                if a > 0.0 {
                    out[count] = Some(r);
                    count += 1;
                    total += a;
                }
            }
            (out, total)
        };
        // Horizontal-major 3-rect cross decomposition using exact per-corner
        // radii: center full-width band between top/bottom corner arcs, plus
        // top and bottom corner-free caps.
        let y_top = (-iy).max(-(cy - r_tl.max(r_tr)));
        let y_bot = iy.min(cy - r_bl.max(r_br));
        let (h_rects, h_area) = if y_bot > y_top {
            pack([
                [-ix, y_top, ix, y_bot],
                [(-ix).max(-(cx - r_tl)), -iy, ix.min(cx - r_tr), y_top],
                [(-ix).max(-(cx - r_bl)), y_bot, ix.min(cx - r_br), iy],
            ])
        } else {
            ([None; 3], 0.0)
        };
        // Vertical-major 3-rect cross decomposition: center full-height band
        // between left/right corner arcs, plus left and right corner-free caps.
        let x_left = (-ix).max(-(cx - r_tl.max(r_bl)));
        let x_right = ix.min(cx - r_tr.max(r_br));
        let (v_rects, v_area) = if x_right > x_left {
            pack([
                [x_left, -iy, x_right, iy],
                [-ix, (-iy).max(-(cy - r_tl)), x_left, iy.min(cy - r_bl)],
                [x_right, (-iy).max(-(cy - r_tr)), ix, iy.min(cy - r_br)],
            ])
        } else {
            ([None; 3], 0.0)
        };
        // Single inscribed corner-arc candidate for circles and narrow pills
        // where corner arcs meet before the bevel inset ends.
        let bevel_inset = (cx - ix).max(cy - iy);
        let max_r = (cx - rx).max(cy - ry).max(0.0);
        let rf = (max_r - bevel_inset).max(0.0);
        const COS_45: f32 = 0.707;
        const COS_30: f32 = 0.865;
        const SIN_30: f32 = 0.499;
        let arc_candidates = [
            ((rx + rf * COS_45).min(ix), (ry + rf * COS_45).min(iy)),
            ((rx + rf * COS_30).min(ix), (ry + rf * SIN_30).min(iy)),
            ((rx + rf * SIN_30).min(ix), (ry + rf * COS_30).min(iy)),
        ];
        let mut best_arc = None;
        let mut best_arc_area = 0.0f32;
        for (hw, hh) in arc_candidates {
            if hw > 0.0 && hh > 0.0 {
                let a = 4.0 * hw * hh;
                if a > best_arc_area {
                    best_arc_area = a;
                    best_arc = Some([-hw, -hh, hw, hh]);
                }
            }
        }
        let chosen = if best_arc_area >= h_area && best_arc_area >= v_area {
            [best_arc, None, None]
        } else if h_area >= v_area {
            h_rects
        } else {
            v_rects
        };
        [
            chosen[0].and_then(|r| self.material_centered_rect_to_target(r)),
            chosen[1].and_then(|r| self.material_centered_rect_to_target(r)),
            chosen[2].and_then(|r| self.material_centered_rect_to_target(r)),
        ]
    }

    /// Largest single unclipped target-pixel flat interior rectangle of a glass
    /// surface's own shape (without clamping to `self.quad`, which window
    /// materials leave empty).
    fn glass_shape_flat_interior(&self) -> Option<[f32; 4]> {
        self.to_material_ortho()?;
        let [ix, iy, rx, ry] = self.interior;
        if ix <= 0.0 || iy <= 0.0 {
            return None;
        }
        let cx = self.half_size_light[0];
        let cy = self.half_size_light[1];
        let limit = cx.min(cy);
        let r_tl = self.radii[0].clamp(0.0, limit);
        let r_tr = self.radii[1].clamp(0.0, limit);
        let r_br = self.radii[2].clamp(0.0, limit);
        let r_bl = self.radii[3].clamp(0.0, limit);
        let bevel_inset = (cx - ix).max(cy - iy);
        let max_r = (cx - rx).max(cy - ry).max(0.0);
        let rf = (max_r - bevel_inset).max(0.0);
        // Slightly conservative trig constants (< true cos/sin) ensure every
        // corner pixel sits strictly inside the flat interior disk.
        const COS_45: f32 = 0.707;
        const COS_30: f32 = 0.865;
        const SIN_30: f32 = 0.499;
        let y_top = (-iy).max(-(cy - r_tl.max(r_tr)));
        let y_bot = iy.min(cy - r_bl.max(r_br));
        let x_left = (-ix).max(-(cx - r_tl.max(r_bl)));
        let x_right = ix.min(cx - r_tr.max(r_br));
        let candidates = [
            [-ix, y_top, ix, y_bot],
            [x_left, -iy, x_right, iy],
            [
                -((rx + rf * COS_45).min(ix)),
                -((ry + rf * COS_45).min(iy)),
                (rx + rf * COS_45).min(ix),
                (ry + rf * COS_45).min(iy),
            ],
            [
                -((rx + rf * COS_30).min(ix)),
                -((ry + rf * SIN_30).min(iy)),
                (rx + rf * COS_30).min(ix),
                (ry + rf * SIN_30).min(iy),
            ],
            [
                -((rx + rf * SIN_30).min(ix)),
                -((ry + rf * COS_30).min(iy)),
                (rx + rf * SIN_30).min(ix),
                (ry + rf * COS_30).min(iy),
            ],
        ];
        let mut best: Option<[f32; 4]> = None;
        let mut best_area = 0.0f32;
        for r in candidates {
            if r[2] > r[0] && r[3] > r[1] {
                let area = (r[2] - r[0]) * (r[3] - r[1]);
                if area > best_area {
                    best_area = area;
                    best = Some(r);
                }
            }
        }
        self.material_centered_rect_to_target(best?)
    }

    /// Up to three disjoint integer target-pixel rectangles strictly inside an
    /// axis-aligned material's flat interior (eligible for `GlassFlat` while
    /// only the hollow bevel rim and corner squares use full `Program::Glass`).
    pub(super) fn flat_interior_rects_with_edges(
        &self,
        clips: &[ClipRecord],
        edges: &[[f32; 4]],
    ) -> [Option<[i32; 4]>; 3] {
        if self.shaped_blur != 0 {
            return [None; 3];
        }
        if self.mode != MODE_GLASS {
            return [self.flat_interior_rect_with_edges(clips, edges), None, None];
        }
        let raw = self.glass_shape_flat_rects();
        let mut out = [None; 3];
        let mut count = 0usize;
        for candidate in raw.into_iter().flatten() {
            let Some(mut rect) = intersect(candidate, self.quad) else {
                continue;
            };
            if self.clip_count > 0 {
                let Some(clipped) = shrink_rect_by_clips(
                    rect,
                    &self.scene,
                    ClipSpan {
                        first: self.clip_first,
                        count: self.clip_count,
                    },
                    clips,
                    edges,
                ) else {
                    continue;
                };
                rect = clipped;
            }
            if let Some(px) = inscribed_pixels(rect, 32 * 32) {
                out[count] = Some(px);
                count += 1;
            }
        }
        out
    }

    /// Integer target-pixel rectangle strictly inside an axis-aligned material's
    /// flat interior (no refraction, rim light, edge AA, or partial clip
    /// coverage), eligible for `GlassFlat` while up to four disjoint border
    /// strips use full `Glass`. Supports unclipped glass as well as glass or
    /// plain blurs clipped by axis-aligned rectangles or rounded rectangles
    /// (such as rounded bottom shade panels). Returns `None` when the safe
    /// interior is too small to amortize the extra border draws or any clip is
    /// a path/rotated/projective transform.
    #[cfg(test)]
    pub(super) fn flat_interior_rect(&self, clips: &[ClipRecord]) -> Option<[i32; 4]> {
        self.flat_interior_rect_with_edges(clips, &[])
    }

    pub(super) fn flat_interior_rect_with_edges(
        &self,
        clips: &[ClipRecord],
        edges: &[[f32; 4]],
    ) -> Option<[i32; 4]> {
        if self.shaped_blur != 0 {
            return None;
        }
        let mut rect = if self.mode == MODE_GLASS {
            intersect(self.glass_shape_flat_interior()?, self.quad)?
        } else {
            self.quad
        };
        if self.clip_count > 0 {
            rect = shrink_rect_by_clips(
                rect,
                &self.scene,
                ClipSpan {
                    first: self.clip_first,
                    count: self.clip_count,
                },
                clips,
                edges,
            )?;
        }
        inscribed_pixels(rect, 32 * 32)
    }

    /// Feeds everything that decides the glass's pixels but its frost into
    /// `state`: the record and its clips.
    #[inline(always)]
    pub(super) fn hash_into(
        &self,
        clips: &[ClipRecord],
        edges: &[[f32; 4]],
        state: &mut impl std::hash::Hasher,
    ) {
        // Where its clips sit in the frame's buffer is not what they are.
        // Hash the two unchanged ranges directly without copying 448 bytes.
        const CLIP_FIRST_OFF: usize = std::mem::offset_of!(Glass, clip_first);
        const _: () = assert!(CLIP_FIRST_OFF == 320);
        let bytes = as_bytes(self);
        state.write(&bytes[..CLIP_FIRST_OFF]);
        state.write(&bytes[CLIP_FIRST_OFF + 4..]);
        let span = ClipSpan {
            first: self.clip_first,
            count: self.clip_count,
        };
        hash_clips(span, clips, edges, state);
    }
}

/// How a material's frost is made: `region` of the target is copied and
/// halved `halvings` times (each a 2x2 box), then blurred along each axis
/// with a Gaussian of `sigma` texels of the result, cut at `radius` texels.
///
/// The strength is the engine's (Impeller's Gaussian blur): the same scaled
/// sigma, kernel reach and downscale, so a frame the engine composes frosts
/// alike. The grid is the target's: a moving material samples the same
/// texels and does not shimmer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct FrostPlan {
    /// Target pixels: left, top, right, bottom.
    pub(super) region: [i32; 4],
    pub(super) halvings: u32,
    pub(super) sigma: [f32; 2],
    pub(super) radius: [f32; 2],
    /// Pre-downscale target-pixel blur sigma, used for `BackdropGroup`
    /// compatibility even when a sliver near a screen edge clamps `levels()`.
    pub(super) raw_sigma: [f32; 2],
}

impl FrostPlan {
    /// Frozen glass: no frost to make, and nothing read below.
    pub(super) const NONE: Self = Self {
        region: [0; 4],
        halvings: 0,
        sigma: [0.0; 2],
        radius: [0.0; 2],
        raw_sigma: [0.0; 2],
    };
}

/// Impeller's ScaleSigma: a requested sigma as the engine blurs it (Skia's
/// apparent strength).
pub(super) fn scale_sigma(sigma: f32) -> f32 {
    let clamped = sigma.min(500.0);
    clamped * (1.0 - 3.4e-3 * clamped + 3.4e-6 * clamped * clamped)
}

/// Impeller's kernel reach for `sigma`, in the same pixels.
fn blur_radius(sigma: f32) -> f32 {
    if sigma > 0.5 {
        (sigma - 0.5) * 1.732_050_8
    } else {
        0.0
    }
}

/// Halvings for a Gaussian blur of `sigma` target pixels: none up to sigma 4,
/// then the power of two (up to 1/16, `h4`) that leaves roughly two texels per
/// sigma. At `h4` (sigma > 22.63), `sigma_texels >= 1.414` gives >86 dB
/// Nyquist attenuation while cutting compute pixels 4x and blur taps 2x.
fn frost_halvings(sigma: f32) -> u32 {
    if sigma <= 4.0 {
        return 0;
    }
    let exponent = (2.0 / sigma).log2().round().max(-4.0);
    (-exponent).max(0.0) as u32
}

impl FrostPlan {
    /// The frost of `source` (target pixels) blurred by `sigma` target
    /// pixels (already scaled as the engine scales it) and sampled up to
    /// `reach` pixels beyond it, within a `target`-sized output. None when
    /// nothing of it is inside the output.
    ///
    /// An `exact` frost covers `source` only, clamped at its edges, as a
    /// window's backdrop: the scene beyond the window is not its input.
    fn new(
        source: [f32; 4],
        sigma: [f32; 2],
        reach: [f32; 2],
        exact_grid: bool,
        add_margin: bool,
        target: (u32, u32),
    ) -> Option<Self> {
        let halvings = frost_halvings(sigma[0].max(sigma[1]));
        let kernel = sigma.map(blur_radius);
        let cell = if exact_grid { 1 } else { 1i32 << halvings };
        // What the blurred texel nearest the edge reads: the kernel's taps
        // on the last level, one more texel the glass's linear read reaches,
        // and half a texel to its centre, in target pixels; then two pixels
        // for the antialiased edge, as the engine's input bounds. The
        // region starts on the halvings' grid, so a moving material samples
        // the same texels and does not shimmer.
        let margin = |axis: usize| {
            if !add_margin {
                return 0.0;
            }
            let taps = (kernel[axis] / cell as f32).round();
            ((taps + 1.5) * cell as f32 + reach[axis]).ceil() + 2.0
        };
        let down = |value: f32| (value.floor() as i32).div_euclid(cell) * cell;
        let up = |value: f32| -(-(value.ceil() as i32)).div_euclid(cell) * cell;
        let region = [
            down(source[0] - margin(0)).max(0),
            down(source[1] - margin(1)).max(0),
            up(source[2] + margin(0)).min(target.0 as i32),
            up(source[3] + margin(1)).min(target.1 as i32),
        ];
        if region[2] <= region[0] || region[3] <= region[1] {
            return None;
        }
        let mut plan = Self {
            region,
            halvings,
            sigma: [0.0; 2],
            radius: [0.0; 2],
            raw_sigma: sigma,
        };
        let [left, top, right, bottom] = plan.covered();
        let (last_width, last_height) = plan.level_size(plan.levels() - 1);
        let scale = [
            last_width as f32 / (right - left),
            last_height as f32 / (bottom - top),
        ];
        for axis in 0..2 {
            plan.sigma[axis] = sigma[axis] * scale[axis];
            // The engine drops the outermost pair of a long kernel, where it
            // carries under 1.6% of the weight.
            let radius = (kernel[axis] * scale[axis]).round();
            plan.radius[axis] = if radius >= 16.0 { radius - 1.0 } else { radius };
        }
        Some(plan)
    }

    pub(super) fn region_size(&self) -> (u32, u32) {
        (
            (self.region[2] - self.region[0]) as u32,
            (self.region[3] - self.region[1]) as u32,
        )
    }

    /// Mip levels of the frost tile; the last one is blurred and sampled.
    /// A tile too small to halve that often stops at one texel.
    pub(super) fn levels(&self) -> u32 {
        let (width, height) = self.base_size();
        self.halvings.max(1).min(width.max(height).ilog2() + 1)
    }

    /// Level 0 is the region halved once (or as is, without halvings);
    /// further levels are sized as Vulkan sizes mips: halved, rounded down.
    /// Every halving is an exact 2x2 box of the texels it covers: an odd
    /// last row or column is left out, never stretched across the level.
    pub(super) fn level_size(&self, level: u32) -> (u32, u32) {
        let (width, height) = self.base_size();
        ((width >> level).max(1), (height >> level).max(1))
    }

    fn base_size(&self) -> (u32, u32) {
        let (width, height) = self.region_size();
        if self.halvings == 0 {
            (width, height)
        } else {
            ((width / 2).max(1), (height / 2).max(1))
        }
    }

    /// Pixels of the region one level covers, as `level_size` texels:
    /// `extent` of the level before, halved exactly where it can be.
    pub(super) fn covered_extent(from: (u32, u32), to: (u32, u32)) -> (u32, u32) {
        ((to.0 * 2).min(from.0), (to.1 * 2).min(from.1))
    }

    /// Target pixels the finished frost covers (left, top, right, bottom):
    /// the region less the rows and columns no halving reached. The glass
    /// clamps past it to the frost's edge texels.
    pub(super) fn covered(&self) -> [f32; 4] {
        let mut extent = self.region_size();
        if self.halvings > 0 {
            let mut from = extent;
            for level in 0..self.levels() {
                let size = self.level_size(level);
                // What this level covers of the one before, in its pixels.
                let (width, height) = Self::covered_extent(from, size);
                extent = (extent.0.min(width << level), extent.1.min(height << level));
                from = size;
            }
        }
        let [left, top, ..] = self.region.map(|value| value as f32);
        [left, top, left + extent.0 as f32, top + extent.1 as f32]
    }

    /// Whether `self` and `other` share the same blur kernel so their frosts
    /// can be computed once over the union of their regions or reused across
    /// subtle scale animations. Full-res blurs (`halvings == 0`) stay exact;
    /// downscaled blurs (`halvings >= 1`, 1/2..1/16 scale) tolerate up to 0.15
    /// downscaled texels of sigma drift (< 1 LSB in 8-bit frosts) so scaled
    /// cards do not re-blur full-screen backdrops every frame.
    pub(super) fn same_blur(&self, other: &Self) -> bool {
        if self.halvings != other.halvings {
            return false;
        }
        if self.halvings == 0 {
            return (self.sigma[0] - other.sigma[0]).abs() < 1e-4
                && (self.sigma[1] - other.sigma[1]).abs() < 1e-4
                && self.radius == other.radius;
        }
        (self.sigma[0] - other.sigma[0]).abs() <= 0.15
            && (self.sigma[1] - other.sigma[1]).abs() <= 0.15
            && (self.radius[0] - other.radius[0]).abs() <= 1.0
            && (self.radius[1] - other.radius[1]).abs() <= 1.0
    }

    /// Whether `self` and `other` requested the same target-pixel blur
    /// strength, independent of edge-clamped tile dimensions.
    pub(super) fn same_raw_blur(&self, other: &Self) -> bool {
        if self.halvings != other.halvings {
            return false;
        }
        let tol = if self.halvings == 0 { 1e-3 } else { 1.0 };
        (self.raw_sigma[0] - other.raw_sigma[0]).abs() <= tol
            && (self.raw_sigma[1] - other.raw_sigma[1]).abs() <= tol
    }

    /// Whether a non-exact frost rendered for `self` produces identical blurred
    /// texels across every pixel `needed` samples, so `self` can serve `needed`
    /// without re-rendering when nothing under `self.region` changed.
    pub(super) fn covers(&self, needed: &Self) -> bool {
        if *self == *needed {
            return true;
        }
        if !self.same_blur(needed)
            || self.levels() != needed.levels()
            || !pixels_contain(self.region, needed.region)
        {
            return false;
        }
        let cell = 1i32 << self.halvings;
        if (self.region[0] - needed.region[0]).rem_euclid(cell) != 0
            || (self.region[1] - needed.region[1]).rem_euclid(cell) != 0
        {
            return false;
        }
        let a = self.covered();
        let b = needed.covered();
        a[0] <= b[0] && a[1] <= b[1] && a[2] >= b[2] && a[3] >= b[3]
    }

    /// Whether a downscaled cell-aligned frost (`halvings >= 2`) covers every
    /// pixel of an exact-grid moving window frost (`needed`) with the same blur
    /// strength, without requiring `needed.region` to align to `1 << halvings`.
    /// At `halvings >= 2` (sigma >= 8 target px), sampling a fixed screen-grid
    /// superset stays within < 1 LSB while eliminating grid shimmer as the
    /// window moves.
    pub(super) fn covers_unaligned(&self, needed: &Self) -> bool {
        if self.covers(needed) {
            return true;
        }
        if self.halvings < 2
            || !self.same_blur(needed)
            || self.levels() != needed.levels()
            || !pixels_contain(self.region, needed.region)
        {
            return false;
        }
        let a = self.covered();
        let b = needed.region.map(|v| v as f32);
        a[0] <= b[0] && a[1] <= b[1] && a[2] >= b[2] && a[3] >= b[3]
    }

    /// A plan covering `region` (clamped to `target`) with `self`'s blur
    /// strength, when `region` keeps the same halving level count and scale.
    pub(super) fn with_region(&self, region: [i32; 4], target: (u32, u32)) -> Option<Self> {
        let cell = 1i32 << self.halvings;
        let region = [
            region[0].div_euclid(cell).max(0) * cell,
            region[1].div_euclid(cell).max(0) * cell,
            (-(-region[2]).div_euclid(cell) * cell).min(target.0 as i32),
            (-(-region[3]).div_euclid(cell) * cell).min(target.1 as i32),
        ];
        if region[2] <= region[0] || region[3] <= region[1] {
            return None;
        }
        let plan = Self {
            region,
            halvings: self.halvings,
            sigma: self.sigma,
            radius: self.radius,
            raw_sigma: self.raw_sigma,
        };
        if plan.levels() != self.levels() {
            return None;
        }
        Some(plan)
    }
}

/// How far refraction can move a sample, target pixels: the engine's
/// MaximumGlassDisplacement for a `thickness`-pixel surface.
fn maximum_displacement(glass: &denial_flutter_engine::scene::Glass, thickness: f32) -> f32 {
    let index = 1.0 + glass.refraction * 0.2;
    let depth = if glass.bevel_width_scale == 1.0 {
        8.0
    } else {
        9.0
    };
    thickness
        * depth
        * glass.refraction_depth_scale
        * (index * index - 1.0).max(0.0).sqrt()
        * (1.0 + glass.dispersion * 0.5)
}

fn straight(argb: u32) -> [f32; 4] {
    let channel = |shift: u32| ((argb >> shift) & 0xff) as f32 / 255.0;
    [channel(16), channel(8), channel(0), channel(24)]
}

/// The glass shader's tint, saturation and brightness as a 3x4 affine matrix
/// over straight RGB, plus whether it is the identity transform.
fn glass_color_matrix(
    tint: [f32; 4],
    tint_strength: f32,
    saturation: f32,
    brightness: f32,
) -> ([f32; 4], [f32; 4], [f32; 4], bool) {
    let strength = (tint_strength * tint[3]).clamp(0.0, 1.0);
    if strength == 0.0 && saturation == 1.0 && brightness == 0.0 {
        return (
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            true,
        );
    }
    let tint_luma = 0.299 * tint[0] + 0.587 * tint[1] + 0.114 * tint[2];
    let multiply = tint_luma < 0.5;
    let m = [
        if multiply {
            1.0 - strength + 2.0 * strength * tint[0]
        } else {
            1.0 - strength * tint[0]
        },
        if multiply {
            1.0 - strength + 2.0 * strength * tint[1]
        } else {
            1.0 - strength * tint[1]
        },
        if multiply {
            1.0 - strength + 2.0 * strength * tint[2]
        } else {
            1.0 - strength * tint[2]
        },
    ];
    let o = if multiply {
        [0.0; 3]
    } else {
        [strength * tint[0], strength * tint[1], strength * tint[2]]
    };
    const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];
    let a = if brightness >= 0.0 {
        1.0 - brightness
    } else {
        1.0 + brightness
    };
    let d = if brightness >= 0.0 { brightness } else { 0.0 };
    let row = |r: usize| -> [f32; 4] {
        let s = |c: usize| (if r == c { saturation } else { 0.0 }) + (1.0 - saturation) * LUMA[c];
        [
            a * s(0) * m[0],
            a * s(1) * m[1],
            a * s(2) * m[2],
            a * (s(0) * o[0] + s(1) * o[1] + s(2) * o[2]) + d,
        ]
    };
    (row(0), row(1), row(2), false)
}

pub(super) fn intersect(a: [f32; 4], b: [f32; 4]) -> Option<[f32; 4]> {
    let rect = [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ];
    (rect[2] > rect[0] && rect[3] > rect[1]).then_some(rect)
}

/// Local coordinates to target pixels without perspective: the frame
/// Impeller's glass resolves a material in (`ResolveGlassMaterialDraw`).
/// Rotation, flips, skew and non-uniform scale all keep the surface exact:
/// it is evaluated in the material's own frame and its normals are mapped
/// back to target pixels.
struct Affine {
    /// Rows of the 2x3 transform: `[a, b, tx, c, d, ty]`.
    m: [f32; 6],
    /// Target pixels per local unit along local x and y (Impeller's
    /// `GetBasisScaleXY`).
    sx: f32,
    sy: f32,
    /// The inverse's linear part, rows.
    inverse: [f32; 4],
}

impl Affine {
    fn new(m: &Matrix3) -> Option<Self> {
        let m = m.0;
        if m[6] != 0.0 || m[7] != 0.0 || m[8] == 0.0 || !m[8].is_finite() {
            return None;
        }
        let w = m[8];
        let m = [m[0] / w, m[1] / w, m[2] / w, m[3] / w, m[4] / w, m[5] / w];
        let determinant = m[0] * m[4] - m[1] * m[3];
        if !determinant.is_finite() || determinant == 0.0 {
            return None;
        }
        let inverse = [
            m[4] / determinant,
            -m[1] / determinant,
            -m[3] / determinant,
            m[0] / determinant,
        ];
        let sx = m[0].hypot(m[3]);
        let sy = m[1].hypot(m[4]);
        (sx > 0.0 && sy > 0.0 && inverse.iter().all(|v| v.is_finite())).then_some(Self {
            m,
            sx,
            sy,
            inverse,
        })
    }

    fn point(&self, x: f32, y: f32) -> [f32; 2] {
        let m = &self.m;
        [m[0] * x + m[1] * y + m[2], m[3] * x + m[4] * y + m[5]]
    }

    /// `rect`'s target bounds: left, top, right, bottom.
    fn map(&self, rect: &Rect) -> [f32; 4] {
        let corners = [
            self.point(rect.left, rect.top),
            self.point(rect.right, rect.top),
            self.point(rect.right, rect.bottom),
            self.point(rect.left, rect.bottom),
        ];
        corners.iter().fold(
            [f32::MAX, f32::MAX, f32::MIN, f32::MIN],
            |[l, t, r, b], [x, y]| [l.min(*x), t.min(*y), r.max(*x), b.max(*y)],
        )
    }

    /// `rect`'s size in the material frame: local lengths scaled by the
    /// basis lengths.
    fn material_size(&self, rect: &Rect) -> [f32; 2] {
        [
            (rect.right - rect.left) * self.sx,
            (rect.bottom - rect.top) * self.sy,
        ]
    }

    /// Target pixels to the material frame of `rect`: its upper left
    /// corner at the origin, local axes scaled by the basis lengths. Rows
    /// `[a, b, c, 0]`: material = (a, b) · target + c.
    fn to_material(&self, rect: &Rect) -> [[f32; 4]; 2] {
        let i = &self.inverse;
        let (sx, sy) = (self.sx, self.sy);
        let basis = [sx * i[0], sx * i[1], sy * i[2], sy * i[3]];
        let (tx, ty) = (self.m[2], self.m[5]);
        [
            [
                basis[0],
                basis[1],
                -(basis[0] * tx + basis[1] * ty) - sx * rect.left,
                0.0,
            ],
            [
                basis[2],
                basis[3],
                -(basis[2] * tx + basis[3] * ty) - sy * rect.top,
                0.0,
            ],
        ]
    }

    /// A material-frame direction to target pixels as a distance-field
    /// gradient moves: the transpose of `to_material`'s linear part, as
    /// Impeller's `normal_transform` (`xy` multiplies normal x, `zw` y).
    fn normal_transform(&self) -> [f32; 4] {
        let i = &self.inverse;
        let (sx, sy) = (self.sx, self.sy);
        [sx * i[0], sx * i[1], sy * i[2], sy * i[3]]
    }

    /// Material-frame lengths along its x and y as target extents: the
    /// bounds of those lengths turned into target pixels.
    fn target_extents(&self, [x, y]: [f32; 2]) -> [f32; 2] {
        let m = &self.m;
        let (ux, uy) = (x / self.sx, y / self.sy);
        [
            (m[0] * ux).abs() + (m[1] * uy).abs(),
            (m[3] * ux).abs() + (m[4] * uy).abs(),
        ]
    }

    /// A Gaussian of local standard deviations `sigma` as target pixels
    /// along target x and y: exact for scale, flips and quarter turns and
    /// for an even blur under any rotation; an uneven blur under rotation
    /// takes the axis-aligned deviations of its turned ellipse.
    fn target_sigma(&self, [x, y]: [f32; 2]) -> [f32; 2] {
        let m = &self.m;
        [(m[0] * x).hypot(m[1] * y), (m[3] * x).hypot(m[4] * y)]
    }
}

/// A material as the composer draws it.
pub(super) struct MaterialDraw {
    pub(super) glass: Glass,
    pub(super) plan: FrostPlan,
    /// Whether the frost covers no more than the engine reads back for the
    /// material, so its backdrop token says when the frost is stale. A
    /// clipped or cropped material refracts and blurs from beyond what the
    /// engine tracks.
    pub(super) tracked: bool,
    /// Target pixels its draw can change (left, top, right, bottom): what
    /// changes when its frost is made again.
    pub(super) output: [i32; 4],
}

/// A material's record and frost plan. Err when the composer cannot draw it
/// (a perspective or singular transform); Ok(None) when nothing of it is
/// visible. The surface is evaluated in the material's own frame, as
/// Impeller's glass: a target that flips y (an output buffer, bottom-up) or
/// a turned window keeps its corners, and the light stays in target
/// pixels.
pub(super) fn material(
    material: &Material,
    local: &EntryLocal,
    clips: ClipSpan,
    output_from_scene: &Matrix3,
    target: (u32, u32),
) -> Result<Option<MaterialDraw>, &'static str> {
    material_over(material, local, clips, output_from_scene, target, false)
}

/// The material behind a window: its frost covers the material's bounds
/// only, as Impeller clamps a window backdrop's input to the window. The
/// window draw (window_glass.frag) applies the clips and opacity.
pub(super) fn window_material(
    material: &Material,
    material_bounds: Option<&Rect>,
    local: &EntryLocal,
    clips: ClipSpan,
    output_from_scene: &Matrix3,
    target: (u32, u32),
) -> Result<Option<MaterialDraw>, &'static str> {
    let Some(mut draw) = material_over(material, local, clips, output_from_scene, target, true)?
    else {
        return Ok(None);
    };
    let glass = &mut draw.glass;
    glass.quad = material_bounds.map_or([0.0; 4], ltrb);
    glass.has_material_bounds = u32::from(material_bounds.is_some());
    glass.alpha_threshold = material.alpha_threshold;
    glass.target_height = target.1 as f32;
    glass.opacity = 1.0;
    glass.clip_count = 0;
    Ok(Some(draw))
}

fn material_over(
    material: &Material,
    local: &EntryLocal,
    clips: ClipSpan,
    output_from_scene: &Matrix3,
    target: (u32, u32),
    window: bool,
) -> Result<Option<MaterialDraw>, &'static str> {
    let target_from_local = output_from_scene.then(&local.scene_from_local);
    let affine = Affine::new(&target_from_local).ok_or("material transform")?;
    let (sx, sy) = (affine.sx, affine.sy);
    let map = |rect: &Rect| affine.map(rect);
    let scene_from_target = output_from_scene.inverse().ok_or("output transform")?;
    let ndc_from_target = ndc_from_target(target.0, target.1);
    let screen = [0.0, 0.0, target.0 as f32, target.1 as f32];
    let whole = map(&material.bounds);
    let Some(bounds) = intersect(whole, screen) else {
        return Ok(None);
    };
    // Turned off the target's axes, the material's rectangle no longer
    // fills its target bounds: draws cover it in its own frame.
    let axis_aligned = {
        let m = &affine.m;
        (m[1] == 0.0 && m[3] == 0.0) || (m[0] == 0.0 && m[4] == 0.0)
    };
    let [bounds_width, bounds_height] = affine.material_size(&material.bounds);
    let [to_material0, to_material1] = affine.to_material(&material.bounds);
    let mut record = Glass {
        ndc: rows(&ndc_from_target),
        scene: rows(&scene_from_target),
        opacity: local.opacity,
        clip_count: clips.count,
        clip_first: clips.first,
        mode: MODE_BLUR,
        shape: [0.0, 0.0, bounds_width, bounds_height],
        to_material0,
        to_material1,
        normal_transform: affine.normal_transform(),
        shaped_blur: u32::from(!window && !axis_aligned),
        material_opacity: 1.0,
        color_identity: 1,
        frost_scale: 1.0,
        ..Glass::default()
    };
    // Refraction looks inward across the whole surface, so glass frosts its
    // full shape even where a clip hides part of it.
    // The frost covers `source`, plus `reach` where refraction looks
    // farther than the shape's own half extent.
    let (quad, source, reach) = match &material.glass {
        None => (bounds, bounds, [0.0; 2]),
        Some(glass) => {
            let shape = map(&glass.shape);
            let Some(quad) = intersect(shape, bounds) else {
                return Ok(None);
            };
            let [width, height] = affine.material_size(&glass.shape);
            let half_extent = width.min(height) * 0.5;
            // Physical sizes, as GlassFilterContents resolves them.
            let thickness = (glass.thickness * (sx + sy) * 0.5).min(half_extent);
            record.mode = MODE_GLASS;
            // The surface in its own frame: corners keep their identities
            // under any flip or turn, and the normals map back to target
            // pixels (`normal_transform`).
            record.shape = [0.0, 0.0, width, height];
            [record.to_material0, record.to_material1] = affine.to_material(&glass.shape);
            record.radii = glass.radii.map(|[rx, ry]| (rx * sx).min(ry * sy));
            record.tint = straight(glass.tint);
            record.thickness = thickness;
            record.refractive_index = 1.0 + glass.refraction.clamp(0.0, 1.0) * 0.2;
            record.dispersion = glass.dispersion;
            record.bevel_width_scale = glass
                .bevel_width_scale
                .min(half_extent / thickness.max(0.0001));
            record.refraction_depth_scale = glass.refraction_depth_scale;
            // The light stays in target pixels, as Impeller keeps it: on a
            // flipped or rotated output GLES lights the same target edge,
            // and so does this.
            record.light_angle = glass.light_angle;
            record.light_intensity = glass.light_intensity;
            record.edge_strength = glass.edge_strength;
            record.rim_width = glass.rim_width;
            record.rim_falloff = glass.rim_falloff;
            record.opposite_light_strength = glass.opposite_light_strength;
            record.saturation = glass.saturation;
            record.tint_strength = glass.tint_strength;
            record.brightness = glass.brightness;
            // Precompute interior fast-path bounds, light vector and affine
            // color transform (tint -> saturation -> brightness) once per draw.
            let half_x = (width * 0.5).max(0.0001);
            let half_y = (height * 0.5).max(0.0001);
            let bevel = thickness.max(0.0001) * record.bevel_width_scale;
            let inset = bevel.max(2.0);
            let max_radius = record
                .radii
                .into_iter()
                .fold(0.0f32, f32::max)
                .clamp(0.0, half_x.min(half_y));
            record.interior = [
                half_x - inset,
                half_y - inset,
                half_x - max_radius,
                half_y - max_radius,
            ];
            let (sin_l, cos_l) = glass.light_angle.sin_cos();
            record.half_size_light = [half_x, half_y, cos_l, sin_l];
            let (color_r, color_g, color_b, identity) = glass_color_matrix(
                record.tint,
                record.tint_strength,
                record.saturation,
                record.brightness,
            );
            record.color_r = color_r;
            record.color_g = color_g;
            record.color_b = color_b;
            record.color_identity = u32::from(identity);
            // Refraction moves samples inward, at most `ray` from where they
            // start: past the opposite edge only when the shape is thinner
            // than that (DlGlassImageFilter's inward input bounds).
            let ray = maximum_displacement(glass, thickness) * 9.0 / 8.0;
            let reach = affine
                .target_extents([(ray - width * 0.5).max(0.0), (ray - height * 0.5).max(0.0)]);
            // A window's frost is its bounds' scene.
            (quad, if window { bounds } else { shape }, reach)
        }
    };
    record.quad = quad;
    if let Some(frozen) = &material.frozen {
        return frozen_material(record, frozen, &affine, quad, window, target).map(Some);
    }
    // Only an exact window frost reads no more than the engine's input
    // (its content bounds): a blur's region adds padding and rounds out to
    // its halving grid. Allow 0.05 target px slack for fractional scale
    // rounding (e.g. 1.75x on 1080x2400) without accepting real crops.
    let tracked = window
        && clips.is_empty()
        && (bounds[0] - whole[0]).abs() <= 0.05
        && (bounds[1] - whole[1]).abs() <= 0.05
        && (bounds[2] - whole[2]).abs() <= 0.05
        && (bounds[3] - whole[3]).abs() <= 0.05;
    let sigma = affine.target_sigma(material.sigma.map(scale_sigma));
    let Some(plan) = FrostPlan::new(source, sigma, reach, tracked, !window, target) else {
        return Ok(None);
    };
    record.place_frost(&plan, plan.level_size(plan.levels() - 1));
    // A window draws over its bounds (its quad may be window-local material
    // bounds); a blur or glass within its quad, antialiased.
    let drawn = if window { bounds } else { quad };
    let output = target_bounds_padded(drawn, 1, target);
    Ok(Some(MaterialDraw {
        glass: record,
        plan,
        tracked,
        output,
    }))
}

/// Glass over a frost made once for the scene: the frost is the slice
/// version `frozen` names, not a copy of what is drawn below, so the
/// material reads nothing of the target. The frost keeps its texels on the
/// target's axes: it may scale or flip with the material, not turn.
fn frozen_material(
    mut record: Glass,
    frozen: &FrozenFrost,
    affine: &Affine,
    quad: [f32; 4],
    window: bool,
    target: (u32, u32),
) -> Result<MaterialDraw, &'static str> {
    if window {
        return Err("frozen frost behind a window");
    }
    if affine.m[1] != 0.0 || affine.m[3] != 0.0 {
        return Err("turned frozen frost");
    }
    if frozen.bottom_up {
        return Err("bottom-up frozen frost");
    }
    let (width, height) = frozen.size;
    let (storage_width, storage_height) = frozen.storage_size;
    if width == 0 || height == 0 || storage_width < width || storage_height < height {
        return Err("frozen frost size");
    }
    // The frost's top-left texel corner and the storage's far corner, in
    // target pixels: sampleFrost maps the target between them to 0..1.
    let rect = &frozen.rect;
    let [x0, y0] = affine.point(rect.left, rect.top);
    let [x1, y1] = affine.point(rect.right, rect.bottom);
    let (across, down) = (
        storage_width as f32 / width as f32,
        storage_height as f32 / height as f32,
    );
    record.set_frost_rect(x0, y0, x0 + (x1 - x0) * across, y0 + (y1 - y0) * down);
    let (sw, sh) = (storage_width as f32, storage_height as f32);
    record.frost_limits = [
        0.5 / sw,
        0.5 / sh,
        (width as f32 - 0.5) / sw,
        (height as f32 - 0.5) / sh,
    ];
    record.overlay = frozen.overlay;
    record.material_opacity = frozen.opacity;
    Ok(MaterialDraw {
        glass: record,
        plan: FrostPlan::NONE,
        tracked: false,
        output: target_bounds_padded(quad, 1, target),
    })
}

/// Direct-draw shape record; std430 layout of `Shape` in `shaders/shape.vert`
/// and `shaders/shape.frag`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Shape {
    pub(super) quad: [f32; 4],
    pub(super) rect: [f32; 4],
    pub(super) radii_top: [f32; 4],
    pub(super) radii_bottom: [f32; 4],
    pub(super) color: [f32; 4],
    pub(super) params0: [f32; 4],
    pub(super) params1: [f32; 4],
    pub(super) params2: [f32; 4],
    pub(super) flags: [u32; 4],
    pub(super) aux: [u32; 4],
}

const _: () = assert!(std::mem::size_of::<Shape>() == 160);

/// Linear gradient color stop; std430 layout of `GradStop` in `shaders/shape.frag`.
/// Color is stored straight (unpremultiplied) RGBA to match Impeller's gradient
/// interpolation.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct GradStop {
    pub(super) color: [f32; 4],
    pub(super) stop: f32,
    pub(super) inv_delta: f32,
    pub(super) _pad: [f32; 2],
}

const _: () = assert!(std::mem::size_of::<GradStop>() == 32);

pub(super) const SHAPE_KIND_RRECT: u32 = 0;
pub(super) const SHAPE_KIND_RRECT_BLUR: u32 = 1;
pub(super) const SHAPE_KIND_PATH: u32 = 2;

fn premultiply_rgba(rgba: [f32; 4]) -> [f32; 4] {
    [rgba[0] * rgba[3], rgba[1] * rgba[3], rgba[2] * rgba[3], rgba[3]]
}

fn compute_erf7(mut x: f32) -> f32 {
    const TWO_OVER_SQRT_PI: f32 = 1.1283791670955126;
    x *= TWO_OVER_SQRT_PI;
    let xx = x * x;
    x += (0.24295 + (0.03395 + 0.0104 * xx) * xx) * (x * xx);
    x / (1.0 + x * x).sqrt()
}

impl Shape {
    /// Axis-aligned solid filled rectangle. `rgba` is straight (unpremultiplied).
    pub(super) fn rect(rect: [f32; 4], rgba: [f32; 4], aa: bool) -> Self {
        Self::rrect(rect, [[0.0; 2]; 4], rgba, 0.0, aa)
    }

    /// Rounded rectangle (fill or centered stroke when `stroke_width > 0`).
    /// `radii` is `[ul, ur, lr, ll]` where each corner is `[rx, ry]`.
    pub(super) fn rrect(
        rect: [f32; 4],
        radii: [[f32; 2]; 4],
        rgba: [f32; 4],
        stroke_width: f32,
        aa: bool,
    ) -> Self {
        let r = Rect {
            left: rect[0],
            top: rect[1],
            right: rect[2],
            bottom: rect[3],
        };
        let [ul, ur, lr, ll] = fitted_radii(&r, radii);
        let pad = (stroke_width * 0.5).max(0.0) + if aa { 1.0 } else { 0.0 };
        Self {
            quad: [rect[0] - pad, rect[1] - pad, rect[2] + pad, rect[3] + pad],
            rect,
            radii_top: [ul[0], ul[1], ur[0], ur[1]],
            radii_bottom: [lr[0], lr[1], ll[0], ll[1]],
            color: premultiply_rgba(rgba),
            params0: [stroke_width.max(0.0), if aa { 1.0 } else { 0.0 }, 0.0, 1.0],
            flags: [SHAPE_KIND_RRECT, 0, 0, 0],
            ..Self::default()
        }
    }

    /// Circle (fill or stroke).
    pub(super) fn circle(
        cx: f32,
        cy: f32,
        radius: f32,
        rgba: [f32; 4],
        stroke_width: f32,
        aa: bool,
    ) -> Self {
        let rect = [cx - radius, cy - radius, cx + radius, cy + radius];
        Self::rrect(rect, [[radius, radius]; 4], rgba, stroke_width, aa)
    }

    /// Oval (fill or stroke).
    pub(super) fn oval(rect: [f32; 4], rgba: [f32; 4], stroke_width: f32, aa: bool) -> Self {
        let rx = (rect[2] - rect[0]).abs() * 0.5;
        let ry = (rect[3] - rect[1]).abs() * 0.5;
        Self::rrect(rect, [[rx, ry]; 4], rgba, stroke_width, aa)
    }

    /// Rounded rectangle filled (or stroked) with a linear gradient whose stops
    /// live in `grad_stops[stop_first..stop_first + stop_count]`.
    /// `tile_mode`: 0=clamp, 1=repeat, 2=mirror, 3=decal.
    pub(super) fn with_linear_gradient(
        mut self,
        start: [f32; 2],
        end: [f32; 2],
        tile_mode: u32,
        paint_alpha: f32,
        stop_first: u32,
        stop_count: u32,
    ) -> Self {
        let dx = end[0] - start[0];
        let dy = end[1] - start[1];
        let denom = dx * dx + dy * dy;
        let (dir_x, dir_y) = if denom > 1e-12 {
            (dx / denom, dy / denom)
        } else {
            (0.0, 0.0)
        };
        self.color = [0.0, 0.0, 0.0, paint_alpha];
        self.params0[2] = tile_mode as f32;
        self.params1 = [start[0], start[1], dir_x, dir_y];
        self.flags[2] = stop_count;
        self.aux[1] = stop_first;
        self
    }

    /// Analytical blurred rounded rectangle shadow (`drawRoundRect[blur_mask]`),
    /// matching Impeller's `SolidRRectLikeBlurContents::PopulateFragContext`.
    pub(super) fn rrect_blur(rect: [f32; 4], radius: f32, blur_sigma: f32, rgba: [f32; 4]) -> Self {
        let w = (rect[2] - rect[0]).abs();
        let h = (rect[3] - rect[1]).abs();
        let sigma_clamped = blur_sigma.max(1e-4);
        let pad_scalar = ((1.0 / 47.6) * sigma_clamped + 2.5).min(3.5);
        let pad = sigma_clamped * pad_scalar;
        let rad = radius.clamp(1e-4, (w * 0.5).min(h * 0.5).max(1e-4));

        let sigma = (sigma_clamped * std::f32::consts::SQRT_2).max(1.0);
        let center = [w * 0.5, h * 0.5];
        let min_edge = w.min(h);
        let r_max = 0.5 * f64::from(min_edge);
        let r0 = f64::from(rad).hypot(f64::from(sigma) * 1.15).min(r_max);
        let r1 = f64::from(rad).hypot(f64::from(sigma) * 2.0).min(r_max);
        let exponent = (2.0 * r1 / r0) as f32;
        let s_inv = 1.0 / sigma;

        let vx = f64::from(w) * f64::from(s_inv) * 0.5;
        let vy = f64::from(h) * f64::from(s_inv) * 0.5;
        let ecc_x = (-(vx * vx)).exp();
        let ecc_y = (-(vy * vy)).exp();
        let delta = 1.25 * f64::from(sigma) * (ecc_x - ecc_y);
        let adj_w = w + (delta.min(0.0) as f32);
        let adj_h = h + (delta.max(0.0) as f32);
        let adjust = [adj_w * 0.5 - r1 as f32, adj_h * 0.5 - r1 as f32];
        let exponent_inv = 1.0 / exponent;
        let scale = 0.5 * compute_erf7(s_inv * 0.5 * (adj_w.max(adj_h) - 0.5 * rad));

        Self {
            quad: [rect[0] - pad, rect[1] - pad, rect[2] + pad, rect[3] + pad],
            rect,
            color: premultiply_rgba(rgba),
            params0: [center[0], center[1], adjust[0], adjust[1]],
            params1: [r1 as f32, exponent, exponent_inv, 0.0],
            params2: [s_inv, min_edge, scale, 1.0],
            flags: [SHAPE_KIND_RRECT_BLUR, 0, 0, 0],
            ..Self::default()
        }
    }

    /// Solid filled polygon path backed by `edges[edge_first..edge_first + edge_count]`.
    pub(super) fn path(
        bounds: [f32; 4],
        edge_first: u32,
        edge_count: u32,
        even_odd: bool,
        rgba: [f32; 4],
        aa: bool,
    ) -> Self {
        let pad = if aa { 1.0 } else { 0.0 };
        Self {
            quad: [bounds[0] - pad, bounds[1] - pad, bounds[2] + pad, bounds[3] + pad],
            rect: bounds,
            color: premultiply_rgba(rgba),
            params0: [if aa { 1.0 } else { 0.0 }, 0.0, 0.0, 1.0],
            flags: [SHAPE_KIND_PATH, 0, edge_count, u32::from(even_odd)],
            aux: [0, edge_first, 0, 0],
            ..Self::default()
        }
    }

    pub(super) fn with_clips(mut self, clips: ClipSpan) -> Self {
        self.flags[1] = clips.count;
        self.aux[0] = clips.first;
        self
    }

    pub(super) fn with_opacity(mut self, opacity: f32) -> Self {
        if self.flags[0] == SHAPE_KIND_RRECT_BLUR {
            self.params2[3] = opacity;
        } else {
            self.params0[3] = opacity;
        }
        self
    }

    /// Maximum `(rx, ry)` corner radius across all four corners.
    pub(super) fn max_radii(&self) -> (f32, f32) {
        (
            self.radii_top[0]
                .max(self.radii_top[2])
                .max(self.radii_bottom[0])
                .max(self.radii_bottom[2]),
            self.radii_top[1]
                .max(self.radii_top[3])
                .max(self.radii_bottom[1])
                .max(self.radii_bottom[3]),
        )
    }

    /// Identifies a small even-odd-path-clipped `SHAPE_KIND_RRECT_BLUR` shadow
    /// corner square whose clip keeps strictly one outer corner spandrel and
    /// excludes the other three corners (e.g. `DesktopWindowShadowPainter`'s
    /// rounded-corner exterior shadow bands). Returns `1..=4` for
    /// `TL`/`TR`/`BL`/`BR`, or `0` otherwise.
    pub(super) fn exterior_corner_spandrel(
        &self,
        target_bounds: [i32; 4],
        scene_from_target: &[[f32; 4]; 3],
        clips: &[ClipRecord],
        edges: &[[f32; 4]],
    ) -> u8 {
        if self.flags[0] != SHAPE_KIND_RRECT_BLUR || self.flags[1] == 0 {
            return 0;
        }
        let [x0, y0, x1, y1] = target_bounds;
        let w = x1 - x0;
        let h = y1 - y0;
        if !(2..=256).contains(&w) || !(2..=256).contains(&h) {
            return 0;
        }
        let first_clip = self.aux[0] as usize;
        let Some(run) = clips.get(first_clip..first_clip + self.flags[1] as usize) else {
            return 0;
        };
        let Some(clip) = run.iter().find(|c| c.path[3] != 0 && c.path[2] != 0) else {
            return 0;
        };
        let e_first = clip.path[0] as usize;
        let e_count = clip.path[1] as usize;
        let Some(clip_edges) = edges.get(e_first..e_first.checked_add(e_count).unwrap_or(usize::MAX))
        else {
            return 0;
        };
        let in_clip = |tx: f32, ty: f32| -> bool {
            let sw = scene_from_target[2][0] * tx
                + scene_from_target[2][1] * ty
                + scene_from_target[2][2];
            if sw == 0.0 {
                return false;
            }
            let sx = (scene_from_target[0][0] * tx
                + scene_from_target[0][1] * ty
                + scene_from_target[0][2])
                / sw;
            let sy = (scene_from_target[1][0] * tx
                + scene_from_target[1][1] * ty
                + scene_from_target[1][2])
                / sw;
            let cw = clip.m2[0] * sx + clip.m2[1] * sy + clip.m2[2];
            if cw == 0.0 {
                return false;
            }
            let qx = (clip.m0[0] * sx + clip.m0[1] * sy + clip.m0[2]) / cw;
            let qy = (clip.m1[0] * sx + clip.m1[1] * sy + clip.m1[2]) / cw;
            qx >= clip.rect[0]
                && qx < clip.rect[2]
                && qy >= clip.rect[1]
                && qy < clip.rect[3]
                && crate::path_simd::point_in_path_scalar(clip_edges, true, qx, qy)
        };
        let xf0 = x0 as f32 + w as f32 * 0.15;
        let xf1 = x0 as f32 + w as f32 * 0.85;
        let yf0 = y0 as f32 + h as f32 * 0.15;
        let yf1 = y0 as f32 + h as f32 * 0.85;
        let tl = in_clip(xf0, yf0);
        let tr = in_clip(xf1, yf0);
        let bl = in_clip(xf0, yf1);
        let br = in_clip(xf1, yf1);
        match (tl, tr, bl, br) {
            (true, false, false, false) => 1,
            (false, true, false, false) => 2,
            (false, false, true, false) => 3,
            (false, false, false, true) => 4,
            _ => 0,
        }
    }

    /// Premultiplied color alpha scaled by this shape's layer opacity.
    pub(super) fn effective_alpha(&self) -> f32 {
        let opacity = if self.flags[0] == SHAPE_KIND_RRECT_BLUR {
            self.params2[3]
        } else {
            self.params0[3]
        };
        self.color[3] * opacity
    }

    /// True when this shape is an unclipped, zero-radii, solid filled rectangle
    /// (not stroked, not gradient-filled, not blurred, not a path).
    /// A flat solid rectangle a render pass's clear can stand for where it
    /// covers the pass: unclipped, unrounded, unblurred, no gradient
    /// (`fold_leading_clear`).
    pub(super) fn is_clear_fill(&self) -> bool {
        self.flags == [SHAPE_KIND_RRECT, 0, 0, 0]
            && self.params0[0] <= 0.0
            && self.radii_top == [0.0; 4]
            && self.radii_bottom == [0.0; 4]
    }

    pub(super) fn is_flat_solid_rect(&self) -> bool {
        self.flags[0] == SHAPE_KIND_RRECT
            && self.flags[1] == 0
            && self.flags[2] == 0
            && self.params0[0] <= 0.0
            && self.radii_top == [0.0; 4]
            && self.radii_bottom == [0.0; 4]
    }

    /// True when this shape is an opaque filled solid rect/rrect (possibly
    /// rounded or clipped) that can occlude pixels strictly inside its corner-
    /// and clip-free interior.
    pub(super) fn is_opaque_filled_rrect(&self) -> bool {
        self.flags[0] == SHAPE_KIND_RRECT
            && self.flags[2] == 0
            && self.params0[0] <= 0.0
            && self.effective_alpha() >= 1.0 - 1e-4
    }

    /// Up to two target-pixel rectangles (horizontal and vertical corner-free
    /// inscribed bars) strictly inside this opaque filled rect/rrect and any
    /// axis-aligned clips, guaranteed to write alpha == 1.0 with full coverage.
    pub(super) fn opaque_inscribed_rects(
        &self,
        clips: &[ClipRecord],
        edges: &[[f32; 4]],
        output_from_scene: &Matrix3,
        size: (u32, u32),
    ) -> [Option<[i32; 4]>; 2] {
        if !self.is_opaque_filled_rrect() || self.quad == [0.0; 4] {
            return [None, None];
        }
        let m = output_from_scene.0;
        let upright = m[1] == 0.0 && m[3] == 0.0 && m[0] != 0.0 && m[4] != 0.0;
        let turned = m[0] == 0.0 && m[4] == 0.0 && m[1] != 0.0 && m[3] != 0.0;
        if m[6] != 0.0 || m[7] != 0.0 || m[8] != 1.0 || (!upright && !turned) {
            return [None, None];
        }
        let Some(base) = intersect(self.rect, self.quad) else {
            return [None, None];
        };
        let target = [0, 0, size.0 as i32, size.1 as i32];
        let scene_from_target = if self.flags[1] > 0 {
            let Some(inv) = output_from_scene.inverse() else {
                return [None, None];
            };
            Some(rows(&inv))
        } else {
            None
        };
        let aa = self.params0[1] > 0.5;
        let left_r = self.radii_top[0].max(self.radii_bottom[2]);
        let top_r = self.radii_top[1].max(self.radii_top[3]);
        let right_r = self.radii_top[2].max(self.radii_bottom[0]);
        let bot_r = self.radii_bottom[1].max(self.radii_bottom[3]);
        let rounded = left_r > 0.0 || top_r > 0.0 || right_r > 0.0 || bot_r > 0.0;
        // Inset corner-bounded sides by 1 scene unit when AA is active so no
        // pixel center enters a corner arc quadrant (rrectCoverage == 1.0).
        let aa_pad = if aa { 1.0 } else { 0.0 };
        let scene_bars: [Option<[f32; 4]>; 2] = if !rounded {
            [Some(base), None]
        } else {
            let h_bar = intersect(
                base,
                [
                    self.rect[0] + aa_pad,
                    self.rect[1] + if top_r > 0.0 { top_r + aa_pad } else { aa_pad },
                    self.rect[2] - aa_pad,
                    self.rect[3] - if bot_r > 0.0 { bot_r + aa_pad } else { aa_pad },
                ],
            );
            let v_bar = intersect(
                base,
                [
                    self.rect[0] + if left_r > 0.0 { left_r + aa_pad } else { aa_pad },
                    self.rect[1] + aa_pad,
                    self.rect[2] - if right_r > 0.0 { right_r + aa_pad } else { aa_pad },
                    self.rect[3] - aa_pad,
                ],
            );
            [h_bar, v_bar]
        };
        let to_target = |r: [f32; 4]| -> Option<[i32; 4]> {
            let r0 = (m[0] * r[0] + m[1] * r[1] + m[2], m[3] * r[0] + m[4] * r[1] + m[5]);
            let r1 = (m[0] * r[2] + m[1] * r[3] + m[2], m[3] * r[2] + m[4] * r[3] + m[5]);
            let mut tr = [
                r0.0.min(r1.0),
                r0.1.min(r1.1),
                r0.0.max(r1.0),
                r0.1.max(r1.1),
            ];
            if let Some(sft) = &scene_from_target {
                tr = shrink_rect_by_clips(
                    tr,
                    sft,
                    ClipSpan {
                        first: self.aux[0],
                        count: self.flags[1],
                    },
                    clips,
                    edges,
                )?;
            }
            let px = pixels_intersect(
                [
                    tr[0].ceil() as i32,
                    tr[1].ceil() as i32,
                    tr[2].floor() as i32,
                    tr[3].floor() as i32,
                ],
                target,
            );
            (!pixels_empty(px)).then_some(px)
        };
        let mut out = [None, None];
        let mut count = 0usize;
        for bar in scene_bars.into_iter().flatten() {
            if let Some(px) = to_target(bar) {
                if count == 1 && out[0] == Some(px) {
                    continue;
                }
                out[count] = Some(px);
                count += 1;
            }
        }
        out
    }

    /// Feeds everything that decides the shape's pixels into `state`: the
    /// record (with buffer-offset indices zeroed), its clips (including path
    /// clip edges, reused via `clip_cache`), and its gradient stops or polygon
    /// edges.
    #[inline(always)]
    pub(super) fn hash_into_cached(
        &self,
        clips: &[ClipRecord],
        grad_stops: &[GradStop],
        edges: &[[f32; 4]],
        state: &mut impl std::hash::Hasher,
        clip_cache: &mut ClipHashCache,
    ) {
        // Hash `quad..flags` (144 bytes) directly and omit `aux[0..2]`
        // (buffer offsets) without copying the 160-byte `Shape` record.
        const AUX_OFF: usize = std::mem::offset_of!(Shape, aux);
        const _: () = assert!(AUX_OFF == 144);
        let bytes = as_bytes(self);
        state.write(&bytes[..AUX_OFF]);
        state.write_u64(u64::from(self.aux[2]) | (u64::from(self.aux[3]) << 32));
        if self.flags[1] > 0 {
            clip_cache.hash_span(
                ClipSpan {
                    first: self.aux[0],
                    count: self.flags[1],
                },
                clips,
                edges,
                state,
            );
        }
        if self.flags[0] == SHAPE_KIND_RRECT && self.flags[2] > 0 {
            let g0 = self.aux[1] as usize;
            let g1 = (g0 + self.flags[2] as usize).min(grad_stops.len());
            if let Some(slice) = grad_stops.get(g0..g1) {
                hash_words_slice(slice, state);
            }
        } else if self.flags[0] == SHAPE_KIND_PATH && self.flags[2] > 0 {
            hash_edges(edges, self.aux[1], self.flags[2], state);
        }
    }
}

/// Builds `GradStop` entries from `(stop_t, straight_rgba)` pairs, computing
/// `inv_delta` to match Impeller's linear gradient SSBO shader.
pub(super) fn push_grad_stops(
    stops: impl ExactSizeIterator<Item = (f32, [f32; 4])>,
    out: &mut Vec<GradStop>,
) -> (u32, u32) {
    let first = out.len() as u32;
    let count = stops.len() as u32;
    out.reserve(stops.len());
    let mut prev_t = 0.0f32;
    for (i, (t, color)) in stops.enumerate() {
        let delta = if i == 0 { 1.0 } else { t - prev_t };
        let inv_delta = if delta.abs() < 1e-4 {
            2000.0
        } else {
            1.0 / delta
        };
        out.push(GradStop {
            color,
            stop: t,
            inv_delta,
            _pad: [0.0; 2],
        });
        prev_t = t;
    }
    (first, count)
}

/// Direct-draw textured quad record (96 bytes, std430 layout matching
/// `shaders/direct_tex.vert` and `shaders/direct_tex.frag`).
/// Covers `drawImageRect`, `drawText` (alpha & color glyphs), and
/// `drawText[blur_mask]`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct TexQuad {
    pub(super) quad: [f32; 4],
    pub(super) uv_rect: [f32; 4],
    pub(super) uv_limits: [f32; 4],
    pub(super) color: [f32; 4],
    pub(super) params: [f32; 4],
    pub(super) flags: [u32; 4],
}

const _: () = assert!(std::mem::size_of::<TexQuad>() == 96);

pub(super) const TEX_MODE_IMAGE: u32 = 0;
pub(super) const TEX_MODE_GLYPH_MASK: u32 = 1;
pub(super) const TEX_MODE_GLYPH_COLOR: u32 = 2;
pub(super) const TEX_MODE_GLYPH_BLUR: u32 = 3;
pub(super) const TEX_MODE_MASK: u32 = 3;
/// Flag bit in `flags[0]` indicating quarter-turn UV axis swap (u varies along
/// scene Y, v varies along scene X).
pub(super) const TEX_FLAG_SWAP_UV: u32 = 4;

fn ordered_rect(r: [f32; 4]) -> [f32; 4] {
    [r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])]
}

impl TexQuad {
    #[inline]
    pub(super) fn mode(&self) -> u32 {
        self.flags[0] & TEX_MODE_MASK
    }

    #[inline]
    pub(super) fn swap_uv(&self) -> bool {
        (self.flags[0] & TEX_FLAG_SWAP_UV) != 0
    }

    #[inline]
    pub(super) fn with_swap_uv(mut self, swap_uv: bool) -> Self {
        if swap_uv {
            self.flags[0] |= TEX_FLAG_SWAP_UV;
        } else {
            self.flags[0] &= !TEX_FLAG_SWAP_UV;
        }
        self
    }

    /// `drawImageRect`: draws `src` (texel coords, possibly reversed per axis
    /// for 180/90/270 rotations) of a `tex_size` RGBA image into `dst` (scene
    /// coords) with `opacity` and strict half-texel clamping.
    pub(super) fn image(
        dst: [f32; 4],
        src: [f32; 4],
        tex_size: (u32, u32),
        opacity: f32,
        strict: bool,
    ) -> Self {
        let tw = (tex_size.0.max(1)) as f32;
        let th = (tex_size.1.max(1)) as f32;
        let uv_rect = [src[0] / tw, src[1] / th, src[2] / tw, src[3] / th];
        let uv_limits = texel_limits(ordered_rect(src), (tw, th), strict);
        Self {
            quad: dst,
            uv_rect,
            uv_limits,
            color: [1.0, 1.0, 1.0, opacity],
            params: [1.0, 0.0, 1.0 / tw, 1.0 / th],
            flags: [TEX_MODE_IMAGE, 0, 0, 0],
        }
    }

    /// Marks a `TEX_MODE_IMAGE` quad whose source texture is guaranteed opaque
    /// (`alpha == 1.0` for every texel), allowing blend-free rendering,
    /// `DONT_CARE` render-pass loads, occlusion culling, and direct-source
    /// compute frost sampling without a mid-frame render-pass split.
    pub(super) fn with_opaque(mut self, opaque: bool) -> Self {
        if self.mode() == TEX_MODE_IMAGE {
            self.flags[3] = u32::from(opaque);
        }
        self
    }

    /// True when this quad is an unclipped, full-opacity image guaranteed to
    /// overwrite every pixel it covers with `alpha == 1.0`.
    pub(super) fn is_opaque_image(&self) -> bool {
        self.mode() == TEX_MODE_IMAGE
            && self.flags[1] == 0
            && self.flags[3] != 0
            && self.color[3] >= 1.0 - 1e-4
    }

    /// Maps Stagecraft bottom-up target pixels `(tx, ty)` directly to
    /// normalized source UVs for a covering opaque `TEX_MODE_IMAGE` quad so
    /// compute frosts can sample the texture before `begin_rendering`.
    /// Returns `(origin, scale, uv_limits, force_opaque, swap_axes)`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn direct_frost_source_map(
        &self,
        output_from_scene: &Matrix3,
        clips: &[ClipRecord],
        edges: &[[f32; 4]],
        scene_from_target: Option<&[[f32; 4]; 3]>,
        region: [i32; 4],
        target: (u32, u32),
        image_size: (u32, u32),
    ) -> Option<([f32; 2], [f32; 2], [f32; 4], bool, bool)> {
        if self.quad == [0.0; 4]
            || pixels_empty(region)
            || self.flags[0] != TEX_MODE_IMAGE
            || self.flags[3] == 0
            || self.color[3] < 1.0 - 1e-4
        {
            return None;
        }
        let sft = scene_from_target?;
        if sft[2][0].abs() > 1e-6 || sft[2][1].abs() > 1e-6 || (sft[2][2] - 1.0).abs() > 1e-6 {
            return None;
        }
        let upright = sft[0][1].abs() <= 1e-6
            && sft[1][0].abs() <= 1e-6
            && sft[0][0].abs() > 1e-6
            && sft[1][1].abs() > 1e-6;
        let quarter_turn = sft[0][0].abs() <= 1e-6
            && sft[1][1].abs() <= 1e-6
            && sft[0][1].abs() > 1e-6
            && sft[1][0].abs() > 1e-6;
        if !upright && !quarter_turn {
            return None;
        }
        let target_rect = [0, 0, target.0 as i32, target.1 as i32];
        let covered = super::scene_rect_inner_cover(output_from_scene, self.quad, target_rect);
        if !pixels_contain(covered, region) {
            return None;
        }
        if self.flags[1] > 0 {
            let clipped = shrink_rect_by_clips(
                region.map(|v| v as f32),
                sft,
                ClipSpan {
                    first: self.flags[2],
                    count: self.flags[1],
                },
                clips,
                edges,
            )?;
            let px = inscribed_pixels(clipped, 1)?;
            if !pixels_contain(px, region) {
                return None;
            }
        }
        let qw = self.quad[2] - self.quad[0];
        let qh = self.quad[3] - self.quad[1];
        if !(qw > 0.0 && qh > 0.0) {
            return None;
        }
        let du_dsx = (self.uv_rect[2] - self.uv_rect[0]) / qw;
        let dv_dsy = (self.uv_rect[3] - self.uv_rect[1]) / qh;
        let u0 = self.uv_rect[0] + (sft[0][2] - self.quad[0]) * du_dsx;
        let v0 = self.uv_rect[1] + (sft[1][2] - self.quad[1]) * dv_dsy;
        let (scale, swap_axes) = if upright {
            ([du_dsx * sft[0][0], dv_dsy * sft[1][1]], false)
        } else {
            ([du_dsx * sft[0][1], dv_dsy * sft[1][0]], true)
        };
        // Avoid aliasing when a high-res source is significantly downscaled onto
        // the target (bilinear 2-target-px taps would skip source texels).
        if scale[0].abs() * image_size.0 as f32 > 1.1 || scale[1].abs() * image_size.1 as f32 > 1.1
        {
            return None;
        }
        Some(([u0, v0], scale, self.uv_limits, true, swap_axes))
    }

    /// `drawText` alpha-mask or color glyph from Impeller's glyph atlas.
    /// `rgba` is straight (unpremultiplied) text color.
    pub(super) fn glyph(
        dst: [f32; 4],
        atlas_bounds: [f32; 4],
        atlas_size: (u32, u32),
        rgba: [f32; 4],
        is_color: bool,
        use_alpha_channel: bool,
        gamma_correct: bool,
    ) -> Self {
        let tw = (atlas_size.0.max(1)) as f32;
        let th = (atlas_size.1.max(1)) as f32;
        let uv_rect = [
            atlas_bounds[0] / tw,
            atlas_bounds[1] / th,
            atlas_bounds[2] / tw,
            atlas_bounds[3] / th,
        ];
        let uv_limits = texel_limits(ordered_rect(atlas_bounds), (tw, th), true);
        let contrast = if !is_color && gamma_correct {
            let luma = rgba[0] * 0.2126 + rgba[1] * 0.7152 + rgba[2] * 0.0722;
            1.0 + luma * 1.2
        } else {
            1.0
        };
        Self {
            quad: dst,
            uv_rect,
            uv_limits,
            color: premultiply_rgba(rgba),
            params: [contrast, 0.0, 1.0 / tw, 1.0 / th],
            flags: [
                if is_color {
                    TEX_MODE_GLYPH_COLOR
                } else {
                    TEX_MODE_GLYPH_MASK
                },
                0,
                0,
                u32::from(use_alpha_channel),
            ],
        }
    }

    /// `drawText[blur_mask]`: expands destination quad and UV mapping to the
    /// exact kernel reach of `direct_tex_blur.vert` (`3 * clamp(sigma * 0.62,
    /// 0.75, 3.0) + 0.5` atlas texels, capped at `3 * sigma`), while clamping
    /// atlas sampling to `atlas_bounds` so neighboring glyphs never bleed.
    pub(super) fn glyph_blur(
        dst: [f32; 4],
        atlas_bounds: [f32; 4],
        atlas_size: (u32, u32),
        rgba: [f32; 4],
        blur_sigma: f32,
        use_alpha_channel: bool,
    ) -> Self {
        Self::glyph_blur_oriented(
            dst,
            atlas_bounds,
            atlas_size,
            rgba,
            blur_sigma,
            use_alpha_channel,
            false,
        )
    }

    pub(super) fn glyph_blur_oriented(
        dst: [f32; 4],
        atlas_bounds: [f32; 4],
        atlas_size: (u32, u32),
        rgba: [f32; 4],
        blur_sigma: f32,
        use_alpha_channel: bool,
        swap_uv: bool,
    ) -> Self {
        let tw = (atlas_size.0.max(1)) as f32;
        let th = (atlas_size.1.max(1)) as f32;
        let step_px = (blur_sigma.max(0.25) * 0.62).clamp(0.75, 3.0);
        let reach_texels = (3.0 * step_px + 0.5).min((blur_sigma * 3.0).max(1.0));
        let dw = (dst[2] - dst[0]).max(1e-4);
        let dh = (dst[3] - dst[1]).max(1e-4);
        let sw = (atlas_bounds[2] - atlas_bounds[0]).abs().max(1e-4);
        let sh = (atlas_bounds[3] - atlas_bounds[1]).abs().max(1e-4);
        let (pad_x, pad_y, pad_u, pad_v) = if swap_uv {
            let px = (reach_texels * (dw / sh)).ceil().max(1.0);
            let py = (reach_texels * (dh / sw)).ceil().max(1.0);
            (px, py, py * (sw / dh) / tw, px * (sh / dw) / th)
        } else {
            let px = (reach_texels * (dw / sw)).ceil().max(1.0);
            let py = (reach_texels * (dh / sh)).ceil().max(1.0);
            (px, py, px * (sw / dw) / tw, py * (sh / dh) / th)
        };
        let su = if atlas_bounds[2] >= atlas_bounds[0] { 1.0 } else { -1.0 };
        let sv = if atlas_bounds[3] >= atlas_bounds[1] { 1.0 } else { -1.0 };
        let uv_rect = [
            atlas_bounds[0] / tw - su * pad_u,
            atlas_bounds[1] / th - sv * pad_v,
            atlas_bounds[2] / tw + su * pad_u,
            atlas_bounds[3] / th + sv * pad_v,
        ];
        // Tight cell boundaries (not half-texel inset) so outer blur samples
        // drop cleanly to 0 outside the glyph cell.
        let ordered = ordered_rect(atlas_bounds);
        let uv_limits = [
            ordered[0] / tw,
            ordered[1] / th,
            ordered[2] / tw,
            ordered[3] / th,
        ];
        Self {
            quad: [dst[0] - pad_x, dst[1] - pad_y, dst[2] + pad_x, dst[3] + pad_y],
            uv_rect,
            uv_limits,
            color: premultiply_rgba(rgba),
            params: [1.0, blur_sigma, 1.0 / tw, 1.0 / th],
            flags: [
                TEX_MODE_GLYPH_BLUR | if swap_uv { TEX_FLAG_SWAP_UV } else { 0 },
                0,
                0,
                u32::from(use_alpha_channel),
            ],
        }
    }

    pub(super) fn with_clips(mut self, clips: ClipSpan) -> Self {
        self.flags[1] = clips.count;
        self.flags[2] = clips.first;
        self
    }

    /// Feeds everything that decides the quad's pixels (aside from its texture
    /// content and sampler) into `state`: the record (with clip offset zeroed)
    /// and its clips (including path clip edges, reused via `clip_cache`).
    #[inline(always)]
    pub(super) fn hash_into_cached(
        &self,
        clips: &[ClipRecord],
        edges: &[[f32; 4]],
        state: &mut impl std::hash::Hasher,
        clip_cache: &mut ClipHashCache,
    ) {
        // Hash `quad..params` (80 bytes) plus `flags[0..2]` (8 bytes) directly,
        // skipping `flags[2]` (clip buffer offset), without copying 96 bytes.
        const FLAGS_OFF: usize = std::mem::offset_of!(TexQuad, flags);
        const _: () = assert!(FLAGS_OFF == 80);
        let bytes = as_bytes(self);
        state.write(&bytes[..FLAGS_OFF + 8]);
        state.write_u32(self.flags[3]);
        if self.flags[1] > 0 {
            clip_cache.hash_span(
                ClipSpan {
                    first: self.flags[2],
                    count: self.flags[1],
                },
                clips,
                edges,
                state,
            );
        }
    }
}

/// Internal benchmarking helpers exposed to `examples/bench_fasthasher.rs`
/// so benchmarks measure the exact Stagecraft records and hashing paths.
#[doc(hidden)]
pub mod bench_support {
    use std::hash::Hasher;

    use denial_flutter_engine::scene::{
        BLEND_SRC_OVER, EntryLocal, Glass as SceneGlass, Material, Matrix3, Rect, Sampling,
        SliceBlit,
    };

    pub use crate::fast_hasher::{FastHasher, LegacyWymixHasher};
    pub use crate::path_simd::{
        path_inscribed_interior, path_inscribed_interior_scalar, point_in_path_scalar,
        segment_intersects_aabb_scalar, simd_backend_name,
    };

    use super::{
        ClipHashCache, ClipRecord, ClipSpan, Draw, Glass, GradStop, SHAPE_KIND_PATH,
        SHAPE_KIND_RRECT, Shape, TexQuad, hash_edges, hash_words, hash_words_slice,
        inside_material, material, ndc_from_target, push_grad_stops, slice_blit,
    };

    /// Byte sizes of the core Stagecraft GPU records hashed per frame.
    #[derive(Clone, Copy, Debug)]
    pub struct RecordSizes {
        pub draw: usize,
        pub clip_record: usize,
        pub glass: usize,
        pub shape: usize,
        pub tex_quad: usize,
        pub grad_stop: usize,
    }

    pub const fn record_sizes() -> RecordSizes {
        RecordSizes {
            draw: std::mem::size_of::<Draw>(),
            clip_record: std::mem::size_of::<ClipRecord>(),
            glass: std::mem::size_of::<Glass>(),
            shape: std::mem::size_of::<Shape>(),
            tex_quad: std::mem::size_of::<TexQuad>(),
            grad_stop: std::mem::size_of::<GradStop>(),
        }
    }

    /// Legacy clip cache using the original serial `wymix` hasher and
    /// `*clip` struct copy (`normalized_for_hash`).
    #[derive(Clone, Copy, Default)]
    struct LegacyClipHashCache {
        last: Option<(ClipSpan, u64)>,
    }

    fn legacy_hash_clips(
        span: ClipSpan,
        clips: &[ClipRecord],
        edges: &[[f32; 4]],
        state: &mut impl Hasher,
    ) {
        let start = span.first as usize;
        for clip in clips.get(start..start + span.count as usize).unwrap_or(&[]) {
            let [first, count, _, path] = clip.path;
            hash_words(&clip.normalized_for_hash(), state);
            if path != 0 {
                hash_edges(edges, first, count, state);
            }
        }
    }

    impl LegacyClipHashCache {
        #[inline]
        fn hash_span(
            &mut self,
            span: ClipSpan,
            clips: &[ClipRecord],
            edges: &[[f32; 4]],
            state: &mut impl Hasher,
        ) {
            if span.is_empty() {
                return;
            }
            let digest = match self.last {
                Some((prev, cached)) if prev == span => cached,
                _ => {
                    let mut ch = LegacyWymixHasher::new();
                    legacy_hash_clips(span, clips, edges, &mut ch);
                    let h = ch.finish();
                    self.last = Some((span, h));
                    h
                }
            };
            state.write_u64(digest);
        }
    }

    fn legacy_draw_hash_into(
        draw: &Draw,
        clips: &[ClipRecord],
        edges: &[[f32; 4]],
        state: &mut impl Hasher,
        clip_cache: &mut LegacyClipHashCache,
    ) {
        let mut record = *draw;
        record.clip_first = 0;
        record.layers_first = 0;
        if record.params[3] >= 1.0 {
            record.params[3] = 1.0;
        }
        hash_words(&record, state);
        let span = ClipSpan {
            first: draw.clip_first,
            count: draw.flags[1],
        };
        clip_cache.hash_span(span, clips, edges, state);
    }

    fn legacy_glass_hash_into(
        glass: &Glass,
        clips: &[ClipRecord],
        edges: &[[f32; 4]],
        state: &mut impl Hasher,
    ) {
        let mut record = *glass;
        record.clip_first = 0;
        hash_words(&record, state);
        let span = ClipSpan {
            first: glass.clip_first,
            count: glass.clip_count,
        };
        legacy_hash_clips(span, clips, edges, state);
    }

    fn legacy_shape_hash_into(
        shape: &Shape,
        clips: &[ClipRecord],
        grad_stops: &[GradStop],
        edges: &[[f32; 4]],
        state: &mut impl Hasher,
        clip_cache: &mut LegacyClipHashCache,
    ) {
        let mut record = *shape;
        record.aux[0] = 0;
        record.aux[1] = 0;
        hash_words(&record, state);
        if shape.flags[1] > 0 {
            clip_cache.hash_span(
                ClipSpan {
                    first: shape.aux[0],
                    count: shape.flags[1],
                },
                clips,
                edges,
                state,
            );
        }
        if shape.flags[0] == SHAPE_KIND_RRECT && shape.flags[2] > 0 {
            let g0 = shape.aux[1] as usize;
            let g1 = (g0 + shape.flags[2] as usize).min(grad_stops.len());
            if let Some(slice) = grad_stops.get(g0..g1) {
                hash_words_slice(slice, state);
            }
        } else if shape.flags[0] == SHAPE_KIND_PATH && shape.flags[2] > 0 {
            hash_edges(edges, shape.aux[1], shape.flags[2], state);
        }
    }

    fn legacy_tex_quad_hash_into(
        tq: &TexQuad,
        clips: &[ClipRecord],
        edges: &[[f32; 4]],
        state: &mut impl Hasher,
        clip_cache: &mut LegacyClipHashCache,
    ) {
        let mut record = *tq;
        record.flags[2] = 0;
        hash_words(&record, state);
        if tq.flags[1] > 0 {
            clip_cache.hash_span(
                ClipSpan {
                    first: tq.flags[2],
                    count: tq.flags[1],
                },
                clips,
                edges,
                state,
            );
        }
    }

    /// Realistic mobile Stagecraft frame fixture (1220x2712 portrait shell:
    /// 32 Draws, 96 ClipRecords, 64 path edges, 16 Glass materials, 192 Shapes,
    /// 384 TexQuads, plus gradient stops).
    pub struct MobileSceneFixture {
        draws: Vec<Draw>,
        clips: Vec<ClipRecord>,
        edges: Vec<[f32; 4]>,
        glasses: Vec<Glass>,
        shapes: Vec<Shape>,
        grad_stops: Vec<GradStop>,
        tex_quads: Vec<TexQuad>,
    }

    impl MobileSceneFixture {
        pub fn realistic_mobile() -> Self {
            let size = (1220u32, 2712u32);
            let ndc = ndc_from_target(size.0, size.1);

            // 64 polygon edges (4 wavy 16-edge reveal/liquid paths).
            let mut edges = Vec::with_capacity(64);
            for p in 0..4usize {
                let cx = 200.0 + p as f32 * 240.0;
                let cy = 600.0 + p as f32 * 380.0;
                for e in 0..16usize {
                    let a0 = (e as f32) * std::f32::consts::TAU / 16.0;
                    let a1 = ((e + 1) as f32) * std::f32::consts::TAU / 16.0;
                    let r0 = 140.0 + 12.0 * (a0 * 3.0).sin();
                    let r1 = 140.0 + 12.0 * (a1 * 3.0).sin();
                    edges.push([
                        cx + r0 * a0.cos(),
                        cy + r0 * a0.sin(),
                        cx + r1 * a1.cos(),
                        cy + r1 * a1.sin(),
                    ]);
                }
            }

            // 96 ClipRecords: mix of rounded rects, hard rects, and path clips.
            let mut clips = Vec::with_capacity(96);
            for i in 0..96u32 {
                let x = (i % 6) as f32 * 180.0 + 24.0;
                let y = (i / 6) as f32 * 150.0 + 48.0;
                let rect = [x, y, x + 260.0, y + 180.0];
                if i % 8 == 7 {
                    let path_idx = ((i / 8) % 4) * 16;
                    clips.push(ClipRecord::path_clip_fill(rect, path_idx, 16, i % 16 == 7));
                } else if i % 3 == 0 {
                    clips.push(ClipRecord::rect(rect));
                } else {
                    let r = 16.0 + (i % 5) as f32 * 8.0;
                    clips.push(ClipRecord::rrect(rect, [r; 4], [r; 4]));
                }
            }

            // 32 Draws: slices and windows with realistic clip spans & grades.
            let mut draws = Vec::with_capacity(32);
            for i in 0..32u32 {
                let y = f64::from(i) * 72.0;
                let blit = SliceBlit {
                    source: [0.0, 0.0, 1080.0, 480.0],
                    destination: [24.0, y, 1196.0, y + 480.0],
                };
                let mut draw = slice_blit(&blit, (1080, 480), false, &ndc);
                let clip_span = ClipSpan {
                    first: (i * 2) % 90,
                    count: if i % 4 == 0 { 0 } else { 1 + (i % 3) },
                };
                inside_material(&mut draw, clip_span, 0.95, &Matrix3::IDENTITY);
                if i % 5 == 0 {
                    draw.params[3] = (1 + (i % 4)) as f32;
                }
                draw.set_layers(i * 3);
                draws.push(draw);
            }

            // 16 Glass materials (quick settings tiles, dock, notifications, sheets).
            let mut glasses = Vec::with_capacity(16);
            let local = EntryLocal {
                scene_from_local: Matrix3::IDENTITY,
                opacity: 1.0,
                clips: 0..0,
                sampling: Sampling::Linear,
                freeze: false,
            };
            for i in 0..16u32 {
                let x = (i % 2) as f32 * 560.0 + 40.0;
                let y = (i / 2) as f32 * 280.0 + 120.0;
                let rect = Rect {
                    left: x,
                    top: y,
                    right: x + 520.0,
                    bottom: y + 220.0,
                };
                let mat = Material {
                    glass: Some(SceneGlass {
                        shape: rect,
                        radii: [[28.0; 2]; 4],
                        thickness: 12.0,
                        refraction: 0.35,
                        dispersion: 0.1,
                        saturation: 1.15,
                        tint: 0x33ff_ffff,
                        tint_strength: 0.25,
                        brightness: 0.04,
                        light_angle: 0.65,
                        light_intensity: 0.8,
                        edge_strength: 0.5,
                        bevel_width_scale: 1.0,
                        refraction_depth_scale: 1.0,
                        rim_width: 1.5,
                        rim_falloff: 1.0,
                        opposite_light_strength: 0.2,
                    }),
                    sigma: [18.0, 18.0],
                    blend_mode: BLEND_SRC_OVER,
                    bounds: rect,
                    content_clip: None,
                    backdrop_token: Some(i64::from(i) + 1),
                    backdrop_group: None,
                    alpha_threshold: 0.0,
                    frozen: None,
                };
                let span = ClipSpan {
                    first: (i * 5) % 92,
                    count: 1 + (i % 3),
                };
                let built = material(&mat, &local, span, &Matrix3::IDENTITY, size)
                    .unwrap()
                    .unwrap();
                glasses.push(built.glass);
            }

            // Gradient stops + 192 Shapes (rrects, gradients, blurred shadows, paths).
            let mut grad_stops = Vec::with_capacity(64);
            let mut shapes = Vec::with_capacity(192);
            for i in 0..192u32 {
                let x = (i % 8) as f32 * 144.0 + 16.0;
                let y = (i / 8) as f32 * 96.0 + 32.0;
                let rect = [x, y, x + 128.0, y + 72.0];
                let rgba = [0.2 + (i % 5) as f32 * 0.15, 0.4, 0.8, 0.95];
                // Group consecutive shapes into shared clip spans (like Flutter subtrees).
                let group = i / 6;
                let span = ClipSpan {
                    first: (group * 2) % 92,
                    count: if group % 5 == 0 { 0 } else { 1 + (group % 2) },
                };
                let shape = match i % 6 {
                    0 => {
                        let (g_first, g_count) = push_grad_stops(
                            [
                                (0.0, [0.1, 0.2, 0.9, 1.0]),
                                (0.5, [0.4, 0.5, 0.95, 1.0]),
                                (1.0, [0.9, 0.3, 0.6, 1.0]),
                            ]
                            .into_iter(),
                            &mut grad_stops,
                        );
                        Shape::rrect(rect, [[16.0; 2]; 4], rgba, 0.0, true)
                            .with_linear_gradient(
                                [rect[0], rect[1]],
                                [rect[2], rect[3]],
                                0,
                                1.0,
                                g_first,
                                g_count,
                            )
                            .with_clips(span)
                    }
                    1 => Shape::rrect_blur(rect, 20.0, 12.0, [0.0, 0.0, 0.0, 0.35])
                        .with_clips(span),
                    2 => {
                        let e_first = ((i / 6) % 4) * 16;
                        Shape::path(rect, e_first, 16, false, rgba, true).with_clips(span)
                    }
                    _ => Shape::rrect(rect, [[12.0; 2]; 4], rgba, 0.0, true).with_clips(span),
                };
                shapes.push(shape);
            }

            // 384 TexQuads (glyph runs + icons + blurred text shadows).
            let mut tex_quads = Vec::with_capacity(384);
            for i in 0..384u32 {
                let x = (i % 24) as f32 * 48.0 + 24.0;
                let y = (i / 24) as f32 * 120.0 + 64.0;
                let dst = [x, y, x + 28.0, y + 36.0];
                let src = [
                    (i % 16) as f32 * 32.0,
                    ((i / 16) % 16) as f32 * 32.0,
                    (i % 16) as f32 * 32.0 + 28.0,
                    ((i / 16) % 16) as f32 * 32.0 + 32.0,
                ];
                let run = i / 12;
                let span = ClipSpan {
                    first: (run * 3) % 92,
                    count: if run % 4 == 0 { 0 } else { 1 + (run % 2) },
                };
                let tq = match i % 16 {
                    0 => TexQuad::image(dst, src, (1024, 1024), 1.0, true).with_clips(span),
                    1 => TexQuad::glyph_blur(dst, src, (2048, 2048), [1.0; 4], 4.0, true)
                        .with_clips(span),
                    _ => TexQuad::glyph(
                        dst,
                        src,
                        (2048, 2048),
                        [0.95, 0.96, 0.98, 1.0],
                        false,
                        true,
                        true,
                    )
                    .with_clips(span),
                };
                tex_quads.push(tq);
            }

            Self {
                draws,
                clips,
                edges,
                glasses,
                shapes,
                grad_stops,
                tex_quads,
            }
        }

        pub fn counts(&self) -> (usize, usize, usize, usize, usize, usize) {
            (
                self.draws.len(),
                self.clips.len(),
                self.edges.len(),
                self.glasses.len(),
                self.shapes.len(),
                self.tex_quads.len(),
            )
        }

        /// Full-frame fingerprinting using the new 4-lane AES `FastHasher` and
        /// zero-copy record hashing (exact production path).
        #[inline(never)]
        pub fn fingerprint_frame_current(&self) -> u64 {
            if FastHasher::hw_aes_active() {
                #[cfg(target_arch = "aarch64")]
                {
                    // SAFETY: `FastHasher::hw_aes_active()` verified AArch64 `aes`.
                    return unsafe { self.fingerprint_frame_current_aarch64_aes() };
                }
                #[cfg(target_arch = "x86_64")]
                {
                    // SAFETY: `FastHasher::hw_aes_active()` verified x86-64 `aes` + `sse4.1`.
                    return unsafe { self.fingerprint_frame_current_x86_aes() };
                }
            }
            self.fingerprint_frame_current_inner()
        }

        #[cfg(target_arch = "aarch64")]
        #[target_feature(enable = "aes")]
        unsafe fn fingerprint_frame_current_aarch64_aes(&self) -> u64 {
            self.fingerprint_frame_current_inner()
        }

        #[cfg(target_arch = "x86_64")]
        #[target_feature(enable = "aes,sse4.1")]
        unsafe fn fingerprint_frame_current_x86_aes(&self) -> u64 {
            self.fingerprint_frame_current_inner()
        }

        #[inline(always)]
        fn fingerprint_frame_current_inner(&self) -> u64 {
            let mut acc = 0u64;
            let mut clip_cache = ClipHashCache::default();

            for (idx, draw) in self.draws.iter().enumerate() {
                let mut h = FastHasher::new();
                h.write_u64(0x1000_0000 + idx as u64);
                h.write_usize(0x7fff_0000 + idx * 64);
                h.write_u8(0);
                draw.hash_into_cached(&self.clips, &self.edges, &mut h, &mut clip_cache);
                acc ^= h.finish();
            }

            for (idx, glass) in self.glasses.iter().enumerate() {
                let mut h = FastHasher::new();
                glass.hash_into(&self.clips, &self.edges, &mut h);
                acc ^= h.finish();

                let mut inner = FastHasher::new();
                glass.hash_flat_interior(idx as u64 + 1, &mut inner);
                acc ^= inner.finish();
            }

            for sh in &self.shapes {
                let mut h = FastHasher::new();
                h.write_u8(2);
                sh.hash_into_cached(
                    &self.clips,
                    &self.grad_stops,
                    &self.edges,
                    &mut h,
                    &mut clip_cache,
                );
                acc ^= h.finish();
            }

            for (idx, tq) in self.tex_quads.iter().enumerate() {
                let mut h = FastHasher::new();
                h.write_u8(3);
                h.write_u64(0x2000_0000 + (idx as u64 / 32));
                h.write_u8(0);
                tq.hash_into_cached(&self.clips, &self.edges, &mut h, &mut clip_cache);
                acc ^= h.finish();
            }

            // Standalone clip-table sweep (exercises all 96 ClipRecords + path edges directly).
            let mut ch = FastHasher::new();
            super::hash_clips(
                ClipSpan {
                    first: 0,
                    count: self.clips.len() as u32,
                },
                &self.clips,
                &self.edges,
                &mut ch,
            );
            acc ^ ch.finish()
        }

        /// Full-frame fingerprinting using the legacy serial `wymix` hasher and
        /// legacy `*self`-copying record hashing (pre-optimization baseline).
        #[inline(never)]
        pub fn fingerprint_frame_legacy(&self) -> u64 {
            let mut acc = 0u64;
            let mut clip_cache = LegacyClipHashCache::default();

            for (idx, draw) in self.draws.iter().enumerate() {
                let mut h = LegacyWymixHasher::new();
                h.write_u64(0x1000_0000 + idx as u64);
                h.write_usize(0x7fff_0000 + idx * 64);
                h.write_u8(0);
                legacy_draw_hash_into(draw, &self.clips, &self.edges, &mut h, &mut clip_cache);
                acc ^= h.finish();
            }

            for (idx, glass) in self.glasses.iter().enumerate() {
                let mut h = LegacyWymixHasher::new();
                legacy_glass_hash_into(glass, &self.clips, &self.edges, &mut h);
                acc ^= h.finish();

                let mut inner = LegacyWymixHasher::new();
                inner.write_u64(idx as u64 + 1);
                for value in glass.frost {
                    inner.write_u32(value.to_bits());
                }
                hash_words(&glass.flat_pass(), &mut inner);
                acc ^= inner.finish();
            }

            for sh in &self.shapes {
                let mut h = LegacyWymixHasher::new();
                h.write_u8(2);
                legacy_shape_hash_into(
                    sh,
                    &self.clips,
                    &self.grad_stops,
                    &self.edges,
                    &mut h,
                    &mut clip_cache,
                );
                acc ^= h.finish();
            }

            for (idx, tq) in self.tex_quads.iter().enumerate() {
                let mut h = LegacyWymixHasher::new();
                h.write_u8(3);
                h.write_u64(0x2000_0000 + (idx as u64 / 32));
                h.write_u8(0);
                legacy_tex_quad_hash_into(tq, &self.clips, &self.edges, &mut h, &mut clip_cache);
                acc ^= h.finish();
            }

            let mut ch = LegacyWymixHasher::new();
            legacy_hash_clips(
                ClipSpan {
                    first: 0,
                    count: self.clips.len() as u32,
                },
                &self.clips,
                &self.edges,
                &mut ch,
            );
            acc ^ ch.finish()
        }

        /// Full-frame fingerprinting using the legacy serial `wymix` hasher with
        /// the new zero-copy record hashing (isolates copy-elimination speedup).
        #[inline(never)]
        pub fn fingerprint_frame_legacy_hasher_zerocopy(&self) -> u64 {
            let mut acc = 0u64;
            let mut last_clip: Option<(ClipSpan, u64)> = None;
            let mut hash_clip_span = |span: ClipSpan, state: &mut LegacyWymixHasher| {
                if span.is_empty() {
                    return;
                }
                let digest = match last_clip {
                    Some((prev, cached)) if prev == span => cached,
                    _ => {
                        let mut ch = LegacyWymixHasher::new();
                        super::hash_clips(span, &self.clips, &self.edges, &mut ch);
                        let h = ch.finish();
                        last_clip = Some((span, h));
                        h
                    }
                };
                state.write_u64(digest);
            };

            for (idx, draw) in self.draws.iter().enumerate() {
                let mut h = LegacyWymixHasher::new();
                h.write_u64(0x1000_0000 + idx as u64);
                h.write_usize(0x7fff_0000 + idx * 64);
                h.write_u8(0);
                // Zero-copy Draw body + legacy-hasher clip cache.
                let mut no_clips = *draw;
                no_clips.flags[1] = 0;
                no_clips.hash_into_cached(
                    &self.clips,
                    &self.edges,
                    &mut h,
                    &mut ClipHashCache::default(),
                );
                hash_clip_span(
                    ClipSpan {
                        first: draw.clip_first,
                        count: draw.flags[1],
                    },
                    &mut h,
                );
                acc ^= h.finish();
            }

            for (idx, glass) in self.glasses.iter().enumerate() {
                let mut h = LegacyWymixHasher::new();
                glass.hash_into(&self.clips, &self.edges, &mut h);
                acc ^= h.finish();

                let mut inner = LegacyWymixHasher::new();
                glass.hash_flat_interior(idx as u64 + 1, &mut inner);
                acc ^= inner.finish();
            }

            for sh in &self.shapes {
                let mut h = LegacyWymixHasher::new();
                h.write_u8(2);
                let bytes = super::as_bytes(sh);
                h.write(&bytes[..144]);
                h.write_u64(u64::from(sh.aux[2]) | (u64::from(sh.aux[3]) << 32));
                if sh.flags[1] > 0 {
                    hash_clip_span(
                        ClipSpan {
                            first: sh.aux[0],
                            count: sh.flags[1],
                        },
                        &mut h,
                    );
                }
                if sh.flags[0] == SHAPE_KIND_RRECT && sh.flags[2] > 0 {
                    let g0 = sh.aux[1] as usize;
                    let g1 = (g0 + sh.flags[2] as usize).min(self.grad_stops.len());
                    if let Some(slice) = self.grad_stops.get(g0..g1) {
                        hash_words_slice(slice, &mut h);
                    }
                } else if sh.flags[0] == SHAPE_KIND_PATH && sh.flags[2] > 0 {
                    hash_edges(&self.edges, sh.aux[1], sh.flags[2], &mut h);
                }
                acc ^= h.finish();
            }

            for (idx, tq) in self.tex_quads.iter().enumerate() {
                let mut h = LegacyWymixHasher::new();
                h.write_u8(3);
                h.write_u64(0x2000_0000 + (idx as u64 / 32));
                h.write_u8(0);
                let bytes = super::as_bytes(tq);
                h.write(&bytes[..88]);
                h.write_u32(tq.flags[3]);
                if tq.flags[1] > 0 {
                    hash_clip_span(
                        ClipSpan {
                            first: tq.flags[2],
                            count: tq.flags[1],
                        },
                        &mut h,
                    );
                }
                acc ^= h.finish();
            }

            let mut ch = LegacyWymixHasher::new();
            super::hash_clips(
                ClipSpan {
                    first: 0,
                    count: self.clips.len() as u32,
                },
                &self.clips,
                &self.edges,
                &mut ch,
            );
            acc ^ ch.finish()
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn features_name_the_cases_a_draw_and_a_material_need() {
        let ndc = ndc_from_target(256, 128);
        let whole = [0.0, 0.0, 256.0, 128.0];
        let blit = SliceBlit {
            source: whole,
            destination: whole,
        };
        let mut draw = slice_blit(&blit, (256, 128), false, &ndc);
        assert_eq!(draw.features(&[]), FEATURE_SLICE);
        let clip = |radius: f32| Clip {
            scene_to_clip: Matrix3::IDENTITY,
            rect: Rect {
                left: 4.0,
                top: 4.0,
                right: 200.0,
                bottom: 100.0,
            },
            radii: [[radius; 2]; 4],
            path: None,
        };
        let mut clips = Vec::new();
        let square = intern_clips(&[clip(0.0)], ClipSpan::default(), &mut clips);
        let both = intern_clips(&[clip(0.0), clip(8.0)], square, &mut clips);
        inside_material(&mut draw, square, 1.0, &Matrix3::IDENTITY);
        assert_eq!(draw.features(&clips), FEATURE_SLICE | FEATURE_CLIP);
        inside_material(&mut draw, both, 1.0, &Matrix3::IDENTITY);
        assert_eq!(
            draw.features(&clips),
            FEATURE_SLICE | FEATURE_CLIP | FEATURE_CLIPS | FEATURE_RRECT
        );
        // A run the frame does not hold: every clip kind.
        assert_eq!(
            draw.features(&[]),
            FEATURE_SLICE | FEATURE_CLIP | FEATURE_CLIPS | FEATURE_PATH | FEATURE_RRECT
        );
        let material = glass_material([10.0, 10.0, 100.0, 60.0], [[6.0; 2]; 4]);
        let glass = super::material(
            &material,
            &plain_local(),
            ClipSpan::default(),
            &Matrix3::IDENTITY,
            (256, 128),
        )
        .expect("supported material")
        .expect("visible material")
        .glass;
        assert_eq!(glass.features(&clips) & FEATURE_GLASS, FEATURE_GLASS);
        assert_eq!(glass.features(&clips) & (FEATURE_CLIP | FEATURE_OVERLAY), 0);
        assert_eq!(glass.shading_features(), glass.features(&clips));
    }

    #[test]
    fn consecutive_equal_clips_share_one_run() {
        let clip = |left: f32| Clip {
            scene_to_clip: Matrix3::IDENTITY,
            rect: Rect {
                left,
                top: 0.0,
                right: 10.0,
                bottom: 10.0,
            },
            radii: [[2.0; 2]; 4],
            path: None,
        };
        let mut records = Vec::new();
        assert_eq!(
            intern_clips(&[], ClipSpan::default(), &mut records),
            ClipSpan::default()
        );
        let a = intern_clips(&[clip(0.0), clip(1.0)], ClipSpan::default(), &mut records);
        assert_eq!(a, ClipSpan { first: 0, count: 2 });
        assert_eq!(intern_clips(&[clip(0.0), clip(1.0)], a, &mut records), a);
        assert_eq!(records.len(), 2);
        let b = intern_clips(&[clip(0.0)], a, &mut records);
        assert_eq!((b, records.len()), (ClipSpan { first: 2, count: 1 }, 3));
        let c = intern_clips(&[clip(5.0)], b, &mut records);
        assert_eq!((c, records.len()), (ClipSpan { first: 3, count: 1 }, 4));
    }

    #[test]
    fn a_logical_clip_of_the_whole_screen_is_dropped() {
        // As Endfield's window came: the screen in logical units of a 1.5
        // scale, which single precision brings back to 3391.9998 pixels.
        let scale = 2.0 / 3.0;
        let logical = Clip {
            scene_to_clip: Matrix3([scale, 0.0, 0.0, 0.0, scale, 0.0, 0.0, 0.0, 1.0]),
            rect: Rect {
                left: 0.0,
                top: 0.0,
                right: 3392.0 / 1.5,
                bottom: 2400.0 / 1.5,
            },
            radii: [[0.0; 2]; 4],
            path: None,
        };
        let screen = Some([-0.0, 0.0, 3392.0, 2400.0]);
        let mut out = Vec::new();
        reduce_clips(&[logical], screen, 1.0 / 64.0, &mut out);
        assert!(out.is_empty());
        // A clip that does leave pixels out is kept.
        let short = Clip {
            rect: Rect {
                right: 3391.0 / 1.5,
                ..logical.rect
            },
            ..logical
        };
        reduce_clips(&[short], screen, 1.0 / 64.0, &mut out);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn turned_clips_of_the_whole_screen_are_dropped() {
        // Endfield in landscape on the RedMagic's portrait panel: the
        // output's own clip, the turned window's, and its contents' at a
        // logical scale of 2.
        let clip = |m: [f32; 9], right: f32, bottom: f32| Clip {
            scene_to_clip: Matrix3(m),
            rect: Rect {
                left: 0.0,
                top: 0.0,
                right,
                bottom,
            },
            radii: [[0.0; 2]; 4],
            path: None,
        };
        let output = clip(
            [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            1216.0,
            2688.0,
        );
        let window = clip(
            [0.0, 1.0, 0.0, -1.0, 0.0, 1216.0, 0.0, 0.0, 1.0],
            2688.0,
            1216.0,
        );
        let content = clip(
            [0.0, 0.5, 0.0, -0.5, 0.0, 608.0, 0.0, 0.0, 1.0],
            1344.0,
            608.0,
        );
        let screen = Some([-0.0, 0.0, 1216.0, 2688.0]);
        let mut out = Vec::new();
        reduce_clips(
            &[output, window, content, content],
            screen,
            1.0 / 64.0,
            &mut out,
        );
        assert!(out.is_empty());
        // A turned clip one logical pixel short keeps cutting.
        let short = clip(
            [0.0, 0.5, 0.0, -0.5, 0.0, 608.0, 0.0, 0.0, 1.0],
            1343.0,
            608.0,
        );
        reduce_clips(&[output, short], screen, 1.0 / 64.0, &mut out);
        assert_eq!(out.len(), 1);
        let [x0, y0, x1, y1] = [
            out[0].rect.left,
            out[0].rect.top,
            out[0].rect.right,
            out[0].rect.bottom,
        ];
        assert_eq!([x0, y0, x1, y1], [0.0, 0.0, 1216.0, 2686.0]);
    }

    fn apply(m: &Matrix3, x: f32, y: f32) -> (f32, f32) {
        let m = &m.0;
        let w = m[6] * x + m[7] * y + m[8];
        (
            (m[0] * x + m[1] * y + m[2]) / w,
            (m[3] * x + m[4] * y + m[5]) / w,
        )
    }

    fn uv(draw: &Draw, x: f32, y: f32) -> (f32, f32) {
        (
            draw.uv_x[0] * x + draw.uv_x[1] * y + draw.uv_x[2],
            draw.uv_y[0] * x + draw.uv_y[1] * y + draw.uv_y[2],
        )
    }

    #[test]
    fn target_top_is_the_first_memory_row() {
        let ndc = ndc_from_target(100, 50);
        // Target y = H is memory row 0, Vulkan's top (y' = -1).
        assert_eq!(apply(&ndc, 0.0, 50.0), (-1.0, -1.0));
        assert_eq!(apply(&ndc, 100.0, 0.0), (1.0, 1.0));
    }

    #[test]
    fn bottom_up_slice_maps_rows_upside_down() {
        let blit = SliceBlit {
            source: [0.0, 0.0, 10.0, 4.0],
            destination: [20.0, 30.0, 30.0, 34.0],
        };
        let draw = slice_blit(&blit, (64, 64), true, &ndc_from_target(100, 100));
        // Target row 30 (slice row 0) sits at storage memory row 64 - 0.
        let (u, v) = uv(&draw, 20.0, 30.0);
        assert!((u - 0.0).abs() < 1e-6 && (v - 1.0).abs() < 1e-6);
        let (_, v) = uv(&draw, 20.0, 34.0);
        assert!((v - 60.0 / 64.0).abs() < 1e-6);
        // Strict limits: half a texel inside rows 60..64.
        assert!((draw.limits[1] - 60.5 / 64.0).abs() < 1e-6);
        assert!((draw.limits[3] - 63.5 / 64.0).abs() < 1e-6);
    }

    #[test]
    fn top_down_slice_keeps_row_order() {
        let blit = SliceBlit {
            source: [5.0, 2.0, 15.0, 6.0],
            destination: [20.0, 30.0, 30.0, 34.0],
        };
        let draw = slice_blit(&blit, (64, 32), false, &ndc_from_target(100, 100));
        let (u, v) = uv(&draw, 20.0, 30.0);
        assert!((u - 5.0 / 64.0).abs() < 1e-6 && (v - 2.0 / 32.0).abs() < 1e-6);
    }

    #[test]
    fn placed_slice_scales_its_source_onto_the_destination() {
        // A placed slice shown at half its raster's size, at fractional
        // target edges.
        let blit = SliceBlit {
            source: [2.0, 4.0, 42.0, 24.0],
            destination: [10.25, 20.5, 30.25, 30.5],
        };
        for bottom_up in [false, true] {
            let draw = slice_blit(&blit, (64, 32), bottom_up, &ndc_from_target(100, 100));
            let row = |v: f32| {
                if bottom_up {
                    32.0 * (1.0 - v)
                } else {
                    32.0 * v
                }
            };
            let (u, v) = uv(&draw, 10.25, 20.5);
            assert!((u * 64.0 - 2.0).abs() < 1e-4 && (row(v) - 4.0).abs() < 1e-4);
            let (u, v) = uv(&draw, 30.25, 30.5);
            assert!((u * 64.0 - 42.0).abs() < 1e-4 && (row(v) - 24.0).abs() < 1e-4);
            // A target pixel centre halfway across reads source x 22.
            let (u, _) = uv(&draw, 20.25, 25.5);
            assert!((u * 64.0 - 22.0).abs() < 1e-4);
        }
    }

    #[test]
    fn faded_slice_inside_a_material_takes_both_opacities() {
        let blit = SliceBlit {
            source: [0.0, 0.0, 8.0, 8.0],
            destination: [0.0, 0.0, 8.0, 8.0],
        };
        let mut draw = slice_blit(&blit, (8, 8), false, &ndc_from_target(8, 8));
        assert_eq!(draw.params[1], 1.0);
        fade(&mut draw, 0.5);
        let clips = ClipSpan { first: 0, count: 0 };
        inside_material(&mut draw, clips, 0.5, &Matrix3::IDENTITY);
        assert_eq!(draw.params[1], 0.25);
    }

    #[test]
    fn crop_presentation_projects_into_bounds() {
        let presentation = denial_flutter_engine::ExternalTexturePresentation {
            struct_size: 0,
            width: 200.0,
            height: 100.0,
            source: [10.0, 0.0, 100.0, 50.0],
            destination: [0.0, 0.0, 200.0, 100.0],
            background: [0.0; 4],
            background_argb: 0,
        };
        let bounds = Rect {
            left: 0.0,
            top: 0.0,
            right: 400.0,
            bottom: 200.0,
        };
        let placement = Placement::new(bounds, (128, 64), Some(&presentation)).unwrap();
        assert!(placement.strict);
        assert_eq!(placement.destination, bounds);
    }

    #[test]
    fn inset_presentation_fills_its_strip_with_a_texel() {
        // Mobile inset canvas: the image below a 20-unit strip, at scale 2.
        let presentation = denial_flutter_engine::ExternalTexturePresentation {
            struct_size: 0,
            width: 200.0,
            height: 120.0,
            source: [10.0, 4.0, 100.0, 50.0],
            destination: [0.0, 20.0, 200.0, 100.0],
            background: [0.0, 0.0, 200.0, 20.0],
            background_argb: 0,
        };
        let bounds = rect(0.0, 0.0, 400.0, 240.0);
        let placement = Placement::new(bounds, (128, 64), Some(&presentation)).unwrap();
        assert!(!placement.strict);
        assert_eq!(placement.destination, rect(0.0, 40.0, 400.0, 240.0));
        let strip = placement.strip.unwrap();
        assert_eq!(strip.destination, rect(0.0, 0.0, 400.0, 40.0));
        // Five texels in from the visible source's corner.
        assert_eq!(strip.texel, [15.0, 9.0]);
        let draw = texture(
            &whole(1.0),
            ClipSpan::default(),
            &ndc_from_target(400, 240),
            &placement,
            (128, 64),
        )
        .unwrap();
        // The quad holds the strip and the image; the strip lies just above
        // the image's texture coordinates.
        assert_eq!(draw.quad, [0.0, 0.0, 400.0, 240.0]);
        let (u0, v0) = (10.0 / 128.0, 4.0 / 64.0);
        let close = |a: f32, b: f32| (a - b).abs() < 1e-6;
        assert!(close(draw.strip[0], u0) && close(draw.strip[3], v0));
        assert!(close(draw.strip[1], v0 - 10.0 / 64.0));
        assert!(close(draw.strip_texel[0], 15.5 / 128.0) && close(draw.strip_texel[1], 9.5 / 64.0));
        assert_eq!(draw.opaque(None, None, (400, 240)), [None, None]);
        let surf = Some(ltrb(&placement.destination));
        let st = Some(ltrb(&strip.destination));
        assert_eq!(
            draw.opaque(surf, st, (400, 240)),
            [Some([0, 40, 400, 240]), Some([0, 0, 400, 40])]
        );
        assert_eq!(draw.why_no_cover(true, surf, st, (400, 240)), None);
        // A gap between the strip and client surface must not claim full cover.
        let gapped = Some([0.0, 0.0, 400.0, 38.0]);
        assert_eq!(
            draw.why_no_cover(true, surf, gapped, (400, 240)),
            Some("opaque part short of the target")
        );
        // A strip outside the canvas is not drawn exactly: declined.
        let outside = denial_flutter_engine::ExternalTexturePresentation {
            background: [0.0, -10.0, 200.0, 20.0],
            ..presentation
        };
        assert!(Placement::new(bounds, (128, 64), Some(&outside)).is_none());
    }

    #[test]
    fn window_samples_through_the_inverse_texture_transform() {
        let local = EntryLocal {
            scene_from_local: Matrix3::IDENTITY,
            opacity: 1.0,
            clips: 0..0,
            sampling: denial_flutter_engine::scene::Sampling::Linear,
            freeze: false,
        };
        let style = WindowStyle {
            bounds: Rect {
                left: 0.0,
                top: 0.0,
                right: 100.0,
                bottom: 100.0,
            },
            content_bounds: Rect {
                left: 0.0,
                top: 0.0,
                right: 100.0,
                bottom: 100.0,
            },
            material_bounds: None,
            radius: 8.0,
            frame_color: 0x80ff0000,
            direct_texture: true,
        };
        // The texture is drawn at half scale, offset by 10.
        let transform = Matrix3([0.5, 0.0, 10.0, 0.0, 0.5, 10.0, 0.0, 0.0, 1.0]);
        let placement = Placement {
            source: [0.0, 0.0, 200.0, 200.0],
            destination: Rect {
                left: 0.0,
                top: 0.0,
                right: 200.0,
                bottom: 200.0,
            },
            strict: false,
            strip: None,
        };
        let draw = window(
            &local,
            ClipSpan::default(),
            &Matrix3::IDENTITY,
            &style,
            &transform,
            1.0,
            Some((&placement, (200, 200))),
        )
        .unwrap();
        // Window (10, 10) is texture-local (0, 0); window (60, 60) its middle.
        let (u, v) = uv(&draw, 10.0, 10.0);
        assert!(u.abs() < 1e-6 && v.abs() < 1e-6);
        let (u, v) = uv(&draw, 60.0, 60.0);
        assert!((u - 0.5).abs() < 1e-6 && (v - 0.5).abs() < 1e-6);
        assert_eq!(draw.frame[3], 128.0 / 255.0);
        assert!((draw.frame[0] - 128.0 / 255.0).abs() < 1e-6);
    }

    fn layer(quad: [f32; 4], uv: [[f32; 2]; 3], opacity: f32) -> Layer {
        Layer {
            quad,
            uv,
            limits: [0.0, 0.0, 1.0, 1.0],
            opacity,
        }
    }

    /// A layer's texture coordinates at a local point of a layered draw.
    fn layer_uv(record: &Draw, x: f32, y: f32) -> (f32, f32) {
        (
            record.uv_x[0] * x + record.uv_x[1] * y + record.uv_x[2],
            record.uv_y[0] * x + record.uv_y[1] * y + record.uv_y[2],
        )
    }

    /// A 200x100 window shown at twice its size from (10, 20): each layer
    /// is sampled where the window's merged image would hold it.
    #[test]
    fn a_layered_draw_samples_each_layer_where_the_merge_holds_it() {
        let bounds = rect(10.0, 20.0, 410.0, 220.0);
        let size = (200, 100);
        let placement = Placement::new(bounds, size, None).unwrap();
        let mut draw = texture(
            &whole(1.0),
            ClipSpan::default(),
            &Matrix3::IDENTITY,
            &placement,
            size,
        )
        .unwrap();
        let layers = [
            // The whole window.
            layer(
                [0.0, 0.0, 200.0, 100.0],
                [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
                1.0,
            ),
            // A quarter turn at image pixels (50, 10)..(90, 90): u follows y.
            layer(
                [50.0, 10.0, 90.0, 90.0],
                [[0.0, 1.0], [0.0, 0.0], [1.0, 1.0]],
                0.5,
            ),
            // Nothing of it lies in the image.
            layer(
                [200.0, 0.0, 300.0, 100.0],
                [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
                1.0,
            ),
            // Half of it lies past the image's right edge, and its source
            // is the middle of its buffer.
            layer(
                [150.0, 0.0, 250.0, 100.0],
                [[0.25, 0.25], [0.75, 0.25], [0.25, 0.75]],
                0.25,
            ),
        ];
        let (further, kept) = layered(&mut draw, size, &layers, None).unwrap();
        assert_eq!(kept, [true, true, false, true]);
        // Local (10 + 2x, 20 + 2y) shows image pixel (x, y).
        let close = |got: (f32, f32), want: (f32, f32)| {
            assert!(
                (got.0 - want.0).abs() < 1e-5 && (got.1 - want.1).abs() < 1e-5,
                "{got:?} is not {want:?}"
            );
        };
        let covers = |record: &Draw, want: [f32; 4]| {
            let got = record.coverage;
            assert!(
                got.iter().zip(&want).all(|(a, b)| (a - b).abs() < 1e-5),
                "{got:?} is not {want:?}"
            );
            // Never past the buffer's edge.
            assert!(got.iter().all(|value| (0.0..=1.0).contains(value)));
        };
        close(layer_uv(&draw, 10.0, 20.0), (0.0, 0.0));
        close(layer_uv(&draw, 410.0, 220.0), (1.0, 1.0));
        covers(&draw, [0.0, 0.0, 1.0, 1.0]);
        // The turned layer: image (50, 10) is its lower left texel corner,
        // image (90, 90) its upper right.
        close(layer_uv(&further[0], 110.0, 40.0), (0.0, 1.0));
        close(layer_uv(&further[0], 190.0, 200.0), (1.0, 0.0));
        close(layer_uv(&further[0], 190.0, 40.0), (0.0, 0.0));
        covers(&further[0], [0.0, 0.0, 1.0, 1.0]);
        // The layer cut by the image's edge covers its left half only.
        close(layer_uv(&further[1], 310.0, 20.0), (0.25, 0.25));
        close(layer_uv(&further[1], 410.0, 220.0), (0.5, 0.75));
        covers(&further[1], [0.25, 0.25, 0.5, 0.75]);
        // Opacities: the lowest layer's beside the first further one's.
        assert_eq!(further[0].params[3], 1.0);
        assert_eq!(further[0].params[2], 0.5);
        assert_eq!(further[1].params[2], 0.25);
        // The slot no layer took shows nothing.
        assert_eq!(further[2].params[2], 0.0);
        assert!(further.iter().all(Draw::hidden));
    }

    #[test]
    fn a_layered_draw_declines_what_it_cannot_bound() {
        let size = (200, 100);
        let placement = Placement::new(rect(0.0, 0.0, 200.0, 100.0), size, None).unwrap();
        let fresh = || {
            texture(
                &whole(1.0),
                ClipSpan::default(),
                &Matrix3::IDENTITY,
                &placement,
                size,
            )
            .unwrap()
        };
        let full = layer(
            [0.0, 0.0, 200.0, 100.0],
            [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            1.0,
        );
        // A sheared buffer: u follows both axes.
        let sheared = layer(
            [0.0, 0.0, 200.0, 100.0],
            [[0.0, 0.0], [1.0, 0.0], [0.5, 1.0]],
            1.0,
        );
        assert!(full.bounded() && !sheared.bounded());
        assert!(layered(&mut fresh(), size, &[full, sheared], None).is_none());
        assert!(layered(&mut fresh(), size, &[full; DRAW_LAYERS + 1], None).is_none());
        assert!(layered(&mut fresh(), size, &[full; DRAW_LAYERS], None).is_some());
        // A backing strip records local strip bounds and per-layer sample UVs.
        let mut with_strip = fresh();
        let partial = layer(
            [40.0, 40.0, 200.0, 100.0],
            [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            1.0,
        );
        let strip_local = [0.0, 0.0, 200.0, 48.0];
        let (further, kept) =
            layered(&mut with_strip, size, &[full, partial, full], Some((strip_local, [5.5, 5.5])))
                .unwrap();
        assert_eq!(kept, [true, true, true, false]);
        assert_eq!(with_strip.strip, strip_local);
        assert!((with_strip.strip_texel[0] - 5.5 / 200.0).abs() < 1e-6);
        assert!((with_strip.strip_texel[1] - 5.5 / 100.0).abs() < 1e-6);
        assert_eq!(further[0].strip_texel, [-1.0, -1.0]);
        assert!((further[1].strip_texel[0] - 5.5 / 200.0).abs() < 1e-6);
        assert!((further[1].strip_texel[1] - 5.5 / 100.0).abs() < 1e-6);
        assert_ne!(with_strip.features(&[]) & FEATURE_STRIP, 0);
        // Whole and opaque only with its buffer over every pixel.
        assert!(full.fills(size));
        assert!(!layer(full.quad, full.uv, 0.5).fills(size));
        assert!(!layer([0.0, 0.0, 199.0, 100.0], full.uv, 1.0).fills(size));
        assert!(!layer(full.quad, [[0.0, 0.0], [2.0, 0.0], [0.0, 1.0]], 1.0).fills(size));
    }

    /// A layer's own grade lies in the record its slot names, and only a
    /// draw with one asks for the program that grades layers.
    #[test]
    fn a_layered_draw_names_its_layers_grades() {
        let size = (200, 100);
        let full = layer(
            [0.0, 0.0, 200.0, 100.0],
            [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            0.5,
        );
        for slot in 0..DRAW_LAYERS {
            let mut draw = Draw::default();
            let mut grades = vec![ColorGrade::default()];
            let (mut further, _) = layered(&mut draw, size, &[full; DRAW_LAYERS], None).unwrap();
            grade_layer(&mut further, slot, ClientGrade::None, &mut grades);
            let plain = [vec![draw], further.to_vec()].concat();
            draw.set_layers(1);
            assert_eq!(
                draw.layered_features(&plain, &[]) & FEATURE_LAYER_GRADE,
                0
            );
            let grade = ColorGrade {
                params: [1.0; 4],
                ..ColorGrade::default()
            };
            grade_layer(&mut further, slot, ClientGrade::Full(grade), &mut grades);
            // As window.glsl's WIN_LAYER_GRADES and WIN_LAYER_OPACITY read them.
            let modes = [
                further[0].params[1],
                further[0].params[0],
                further[1].params[0],
                further[2].params[0],
            ];
            let mut expected = [GRADE_NONE; DRAW_LAYERS];
            expected[slot] = 2.0;
            assert_eq!(modes, expected);
            assert_eq!(further[0].params[3], 0.5);
            assert!(further.iter().all(|record| record.params[2] == 0.5));
            let graded = [vec![draw], further.to_vec()].concat();
            assert_ne!(
                draw.layered_features(&graded, &[]) & FEATURE_LAYER_GRADE,
                0
            );
        }
    }

    /// The chroma of a layer sampled as its planes: its first column lies on
    /// the luma's, its rows between two of the luma's, and it is no grade.
    #[test]
    fn a_layers_chroma_is_sited_left_and_between_rows() {
        let luma = (200u32, 100u32);
        let video = Layer {
            limits: [0.5 / 200.0, 0.5 / 100.0, 1.0 - 0.5 / 200.0, 1.0 - 0.5 / 100.0],
            ..layer(
                [0.0, 0.0, 200.0, 100.0],
                [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
                1.0,
            )
        };
        let chroma = video.chroma(luma);
        // Texel coordinates in the 100x50 chroma of a point of the luma.
        let at = |x: f32, y: f32| {
            [
                (chroma.uv[0][0] + x / 200.0 * (chroma.uv[1][0] - chroma.uv[0][0])) * 100.0,
                (chroma.uv[0][1] + y / 100.0 * (chroma.uv[2][1] - chroma.uv[0][1])) * 50.0,
            ]
        };
        let near = |a: [f32; 2], b: [f32; 2]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3);
        assert!(near(at(0.5, 1.0), [0.5, 0.5]));
        assert!(near(at(2.5, 3.0), [1.5, 1.5]));
        let [left, top, right, bottom] = chroma.limits;
        assert!(near([left * 100.0, top * 50.0], [0.5, 0.5]));
        assert!(near([right * 100.0, bottom * 50.0], [99.5, 49.5]));

        let mut draw = Draw::default();
        let (mut further, kept) = layered(&mut draw, luma, &[video, chroma], None).unwrap();
        assert_eq!(kept, [true, true, false, false]);
        chroma_layer(&mut further, 1, 4);
        assert_eq!((further[0].params[0], further[0].params[2]), (4.0, OPACITY_CHROMA));
        draw.set_layers(1);
        let features = draw.layered_features(&[vec![draw], further.to_vec()].concat(), &[]);
        assert_eq!(
            features & (FEATURE_LAYER_GRADE | FEATURE_LAYER_PLANES),
            FEATURE_LAYER_PLANES
        );
    }

    /// Where the records of its further layers sit in the frame is not
    /// what a layered draw shows.
    #[test]
    fn a_layered_draws_fingerprint_ignores_where_its_layers_are_stored() {
        use std::hash::Hasher;
        let hash = |draw: &Draw| {
            let mut state = std::collections::hash_map::DefaultHasher::new();
            draw.hash_into(&[], &[], &mut state);
            state.finish()
        };
        let mut draw = Draw::default();
        let plain = hash(&draw);
        draw.set_layers(7);
        assert_eq!(hash(&draw), plain);
    }

    pub fn glass_material(shape: [f32; 4], radii: [[f32; 2]; 4]) -> Material {
        let rect = Rect {
            left: shape[0],
            top: shape[1],
            right: shape[2],
            bottom: shape[3],
        };
        Material {
            glass: Some(denial_flutter_engine::scene::Glass {
                shape: rect,
                radii,
                thickness: 10.0,
                refraction: 0.0,
                dispersion: 0.0,
                saturation: 1.0,
                tint: 0xff00_0000,
                tint_strength: 1.0,
                brightness: 0.0,
                light_angle: 0.5,
                light_intensity: 0.0,
                edge_strength: 0.0,
                bevel_width_scale: 1.0,
                refraction_depth_scale: 1.0,
                rim_width: 1.0,
                rim_falloff: 1.0,
                opposite_light_strength: 0.0,
            }),
            sigma: [6.0; 2],
            blend_mode: denial_flutter_engine::scene::BLEND_SRC_OVER,
            bounds: rect,
            content_clip: None,
            backdrop_token: Some(1),
            backdrop_group: None,
            alpha_threshold: 0.0,
            frozen: None,
        }
    }

    pub fn plain_local() -> EntryLocal {
        EntryLocal {
            scene_from_local: Matrix3::IDENTITY,
            opacity: 1.0,
            clips: 0..0,
            sampling: denial_flutter_engine::scene::Sampling::Linear,
            freeze: false,
        }
    }

    /// The output buffer's root flip: target y = height - scene y.
    pub fn flip(height: u32) -> Matrix3 {
        Matrix3([1.0, 0.0, 0.0, 0.0, -1.0, height as f32, 0.0, 0.0, 1.0])
    }

    /// Where target pixel `target` lies in the record's material frame.
    fn material_at(glass: &Glass, [x, y]: [f32; 2]) -> [f32; 2] {
        let [r0, r1] = [glass.to_material0, glass.to_material1];
        [r0[0] * x + r0[1] * y + r0[2], r1[0] * x + r1[1] * y + r1[2]]
    }

    fn close(a: [f32; 2], b: [f32; 2]) -> bool {
        (a[0] - b[0]).abs() < 1e-3 && (a[1] - b[1]).abs() < 1e-3
    }

    #[test]
    fn flipped_glass_keeps_its_corners_and_light() {
        let radii = [[30.0; 2], [20.0; 2], [10.0; 2], [0.0; 2]];
        let material = glass_material([40.0, 20.0, 216.0, 108.0], radii);
        let upright = super::material(
            &material,
            &plain_local(),
            ClipSpan::default(),
            &Matrix3::IDENTITY,
            (256, 128),
        )
        .unwrap()
        .unwrap();
        let flipped = super::material(
            &material,
            &plain_local(),
            ClipSpan::default(),
            &flip(128),
            (256, 128),
        )
        .unwrap()
        .unwrap();
        // The surface in its own frame, corners in scene order either way.
        assert_eq!(upright.glass.shape, [0.0, 0.0, 176.0, 88.0]);
        assert_eq!(flipped.glass.shape, [0.0, 0.0, 176.0, 88.0]);
        assert_eq!(upright.glass.radii, [30.0, 20.0, 10.0, 0.0]);
        assert_eq!(flipped.glass.radii, [30.0, 20.0, 10.0, 0.0]);
        assert_eq!(upright.glass.quad, [40.0, 20.0, 216.0, 108.0]);
        assert_eq!(flipped.glass.quad, [40.0, 20.0, 216.0, 108.0]);
        // The scene's upper left: target row 20 upright, 108 flipped.
        assert!(close(material_at(&upright.glass, [40.0, 20.0]), [0.0, 0.0]));
        assert!(close(
            material_at(&flipped.glass, [40.0, 108.0]),
            [0.0, 0.0]
        ));
        // Normals turn with the flip.
        assert_eq!(upright.glass.normal_transform, [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(flipped.glass.normal_transform, [1.0, 0.0, 0.0, -1.0]);
        assert_eq!(flipped.glass.light_angle, 0.5);
        assert_eq!(flipped.glass.thickness, upright.glass.thickness);
        assert_eq!(flipped.plan.sigma, upright.plan.sigma);
        // A blur's frost reads past what the engine tracks.
        assert!(!upright.tracked && !flipped.tracked);
    }

    #[test]
    fn strong_refraction_widens_a_thin_bars_frost() {
        let mut material = glass_material([0.0, 40.0, 256.0, 80.0], [[0.0; 2]; 4]);
        let glass = material.glass.as_mut().unwrap();
        glass.thickness = 20.0;
        glass.refraction = 1.0;
        material.sigma = [0.0; 2];
        let draw = super::material(
            &material,
            &plain_local(),
            ClipSpan::default(),
            &Matrix3::IDENTITY,
            (256, 128),
        )
        .unwrap()
        .unwrap();
        // 20 * 8 * sqrt(1.2² - 1) * 9/8 ≈ 119 px of ray against a 20 px half
        // height: about 99 px more above and below, within the target.
        assert_eq!(draw.plan.region[1], 0);
        assert_eq!(draw.plan.region[3], 128);
        assert!(!draw.tracked);
    }

    #[test]
    fn quarter_turn_keeps_corners_and_swaps_blur_axes() {
        let radii = [[30.0; 2], [20.0; 2], [10.0; 2], [0.0; 2]];
        let mut material = glass_material([40.0, 20.0, 216.0, 108.0], radii);
        material.sigma = [6.0, 12.0];
        // A 90° clockwise output: scene (x, y) lands on target (H - y, x).
        let turn = Matrix3([0.0, -1.0, 128.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0]);
        let draw = super::material(
            &material,
            &plain_local(),
            ClipSpan::default(),
            &turn,
            (128, 256),
        )
        .unwrap()
        .unwrap();
        assert_eq!(draw.glass.quad, [20.0, 40.0, 108.0, 216.0]);
        assert_eq!(draw.glass.shape, [0.0, 0.0, 176.0, 88.0]);
        assert_eq!(draw.glass.radii, [30.0, 20.0, 10.0, 0.0]);
        // The scene's upper left lands at the target's upper right.
        assert!(close(material_at(&draw.glass, [108.0, 40.0]), [0.0, 0.0]));
        assert!(close(
            material_at(&draw.glass, [20.0, 216.0]),
            [176.0, 88.0]
        ));
        let upright = super::material(
            &material,
            &plain_local(),
            ClipSpan::default(),
            &Matrix3::IDENTITY,
            (256, 128),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            draw.plan.sigma,
            [upright.plan.sigma[1], upright.plan.sigma[0]]
        );
        assert_eq!(draw.glass.shaped_blur, 0);
    }

    /// A window turned and shrunk as the close animation does: its glass is
    /// drawn in its own frame, scaled, within the turned shape's bounds.
    #[test]
    fn turned_glass_is_drawn_in_its_own_frame() {
        let radii = [[30.0; 2], [20.0; 2], [10.0; 2], [0.0; 2]];
        let mut material = glass_material([40.0, 20.0, 216.0, 108.0], radii);
        material.sigma = [6.0, 6.0];
        let (angle, scale) = (0.035f32, 0.8f32);
        let (c, s) = (angle.cos() * scale, angle.sin() * scale);
        let local = EntryLocal {
            scene_from_local: Matrix3([c, -s, 30.0, s, c, 10.0, 0.0, 0.0, 1.0]),
            ..plain_local()
        };
        let draw = super::material(
            &material,
            &local,
            ClipSpan::default(),
            &Matrix3::IDENTITY,
            (256, 128),
        )
        .expect("a turned material is drawn")
        .expect("visible");
        let glass = &draw.glass;
        assert_eq!(glass.mode, MODE_GLASS);
        assert!(close(
            [glass.shape[2], glass.shape[3]],
            [176.0 * scale, 88.0 * scale]
        ));
        assert!(close(
            [glass.radii[0], glass.radii[1]],
            [30.0 * scale, 20.0 * scale]
        ));
        // Each local corner lands on its material corner.
        let target = |x: f32, y: f32| [c * x - s * y + 30.0, s * x + c * y + 10.0];
        for ((x, y), expected) in [
            ((40.0, 20.0), [0.0, 0.0]),
            ((216.0, 20.0), [176.0 * scale, 0.0]),
            ((216.0, 108.0), [176.0 * scale, 88.0 * scale]),
            ((40.0, 108.0), [0.0, 88.0 * scale]),
        ] {
            assert!(close(material_at(glass, target(x, y)), expected));
        }
        // The quad bounds the turned corners.
        let corners =
            [(40.0, 20.0), (216.0, 20.0), (216.0, 108.0), (40.0, 108.0)].map(|(x, y)| target(x, y));
        let left = corners.iter().map(|p| p[0]).fold(f32::MAX, f32::min);
        let bottom = corners.iter().map(|p| p[1]).fold(f32::MIN, f32::max);
        assert!((glass.quad[0] - left).abs() < 1e-3);
        assert!((glass.quad[3] - bottom).abs() < 1e-3);
        // Normals map as the inverse transpose: under a rotation, the
        // material's x normal points along the turned x axis, its y normal
        // along the turned y axis.
        let unit = |v: [f32; 2]| {
            let length = v[0].hypot(v[1]);
            [v[0] / length, v[1] / length]
        };
        let nt = glass.normal_transform;
        assert!(close(unit([nt[0], nt[1]]), [angle.cos(), angle.sin()]));
        assert!(close(unit([nt[2], nt[3]]), [-angle.sin(), angle.cos()]));
        // An even blur keeps its scale under the turn: the same frost as the
        // window shrunk without turning.
        let shrunk = EntryLocal {
            scene_from_local: Matrix3([scale, 0.0, 30.0, 0.0, scale, 10.0, 0.0, 0.0, 1.0]),
            ..plain_local()
        };
        let unturned = super::material(
            &material,
            &shrunk,
            ClipSpan::default(),
            &Matrix3::IDENTITY,
            (256, 128),
        )
        .unwrap()
        .unwrap();
        assert!(close(draw.plan.sigma, unturned.plan.sigma));
        assert_eq!(draw.plan.halvings, unturned.plan.halvings);
    }

    #[test]
    fn a_turned_blur_covers_its_own_rectangle() {
        let mut material = glass_material([40.0, 20.0, 216.0, 108.0], [[0.0; 2]; 4]);
        material.glass = None;
        let turned = EntryLocal {
            scene_from_local: Matrix3([
                0.035f32.cos(),
                -0.035f32.sin(),
                0.0,
                0.035f32.sin(),
                0.035f32.cos(),
                0.0,
                0.0,
                0.0,
                1.0,
            ]),
            ..plain_local()
        };
        let draw = |local: &EntryLocal| {
            super::material(
                &material,
                local,
                ClipSpan::default(),
                &Matrix3::IDENTITY,
                (256, 128),
            )
            .unwrap()
            .unwrap()
        };
        assert_eq!(draw(&plain_local()).glass.shaped_blur, 0);
        let turned = draw(&turned);
        assert_eq!(turned.glass.shaped_blur, 1);
        assert!(close(
            [turned.glass.shape[2], turned.glass.shape[3]],
            [176.0, 88.0]
        ));
    }

    #[test]
    fn perspective_is_declined() {
        let material = glass_material([40.0, 20.0, 216.0, 108.0], [[0.0; 2]; 4]);
        let perspective = Matrix3([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.001, 0.0, 1.0]);
        assert!(
            super::material(
                &material,
                &plain_local(),
                ClipSpan::default(),
                &perspective,
                (256, 128)
            )
            .is_err()
        );
    }

    #[test]
    fn cropped_glass_is_untracked() {
        let mut material = glass_material([40.0, 20.0, 216.0, 108.0], [[0.0; 2]; 4]);
        material.bounds.right = 100.0;
        let draw = super::material(
            &material,
            &plain_local(),
            ClipSpan::default(),
            &Matrix3::IDENTITY,
            (256, 128),
        )
        .unwrap()
        .unwrap();
        assert!(!draw.tracked);
        assert_eq!(draw.glass.quad, [40.0, 20.0, 100.0, 108.0]);
        // Partly off screen counts as cropped too.
        let material = glass_material([200.0, 20.0, 300.0, 108.0], [[0.0; 2]; 4]);
        let draw = super::material(
            &material,
            &plain_local(),
            ClipSpan::default(),
            &Matrix3::IDENTITY,
            (256, 128),
        )
        .unwrap()
        .unwrap();
        assert!(!draw.tracked);
    }

    #[test]
    fn fractional_scale_window_glass_remains_tracked() {
        // 1080x2400 at 1.75x logical scale produces tiny rounding overshoot
        // past the target bounds; the window frost must remain token-tracked.
        let scale = 1.75f32;
        let logical_w = (1080.0f64 / 1.75) as f32;
        let logical_h = (2400.0f64 / 1.75) as f32;
        let material = glass_material([0.0, 0.0, logical_w + 0.01, logical_h + 0.01], [[0.0; 2]; 4]);
        let local = EntryLocal {
            scene_from_local: Matrix3([scale, 0.0, 0.0, 0.0, scale, 0.0, 0.0, 0.0, 1.0]),
            ..plain_local()
        };
        let draw = super::window_material(
            &material,
            None,
            &local,
            ClipSpan::default(),
            &Matrix3::IDENTITY,
            (1080, 2400),
        )
        .unwrap()
        .unwrap();
        assert!(draw.tracked);
        // A real crop past the edge (1+ target px) remains untracked.
        let cropped = glass_material([0.0, 0.0, logical_w + 2.0, logical_h], [[0.0; 2]; 4]);
        let draw = super::window_material(
            &cropped,
            None,
            &local,
            ClipSpan::default(),
            &Matrix3::IDENTITY,
            (1080, 2400),
        )
        .unwrap()
        .unwrap();
        assert!(!draw.tracked);
    }

    #[test]
    fn frost_strength_is_the_engines() {
        // The shell's glass: sigma 18 blurs as 16.92, at 1/8 with a
        // four-texel kernel; sigma 10 as 9.66 at 1/4.
        let plan = |sigma: f32| {
            let sigma = scale_sigma(sigma);
            FrostPlan::new(
                [800.0, 400.0, 1000.0, 440.0],
                [sigma; 2],
                [0.0; 2],
                false,
                true,
                (1920, 1200),
            )
            .unwrap()
        };
        let glass = plan(18.0);
        assert!((scale_sigma(18.0) - 16.918).abs() < 1e-2);
        assert_eq!(glass.halvings, 3);
        assert_eq!(glass.radius, [4.0; 2]);
        assert_eq!(glass.region[0] % 8, 0);
        let pill = plan(10.0);
        assert_eq!((pill.halvings, pill.radius), (2, [4.0; 2]));
        // Small blurs stay at full size; heavy blurs (scaled sigma > 22.63)
        // step down to 1/16 (h4) where sigma_texels >= 1.414 keeps Nyquist
        // aliasing below -86 dB while cutting blur work ~7-8x.
        assert_eq!(plan(4.0).halvings, 0);
        assert_eq!(plan(32.0).halvings, 4);
        assert!(plan(32.0).radius[0] <= 12.0);
        assert_eq!(plan(45.0).halvings, 4);
        assert!(plan(45.0).radius[0] <= 12.0);
        assert_eq!(plan(500.0).halvings, 4);
        assert_eq!(frost_halvings(120.0), 4);
    }

    #[test]
    fn frost_mips_are_sized_as_vulkan_sizes_them() {
        let plan = FrostPlan {
            region: [0, 0, 1366, 9],
            halvings: 3,
            sigma: [0.0; 2],
            radius: [0.0; 2],
            raw_sigma: [0.0; 2],
        };
        assert_eq!(plan.levels(), 3);
        assert_eq!(plan.level_size(0), (683, 4));
        // 170 texels of 8x8 pixels; the ninth row is left out.
        assert_eq!(plan.covered(), [0.0, 0.0, 1360.0, 8.0]);
        assert_eq!(plan.level_size(1), (341, 2));
        assert_eq!(plan.level_size(2), (170, 1));
        // Too small to halve three times: one texel is the last level.
        let tiny = FrostPlan {
            region: [0, 0, 4, 2],
            halvings: 3,
            sigma: [0.0; 2],
            radius: [0.0; 2],
            raw_sigma: [0.0; 2],
        };
        assert_eq!(tiny.levels(), 2);
        assert_eq!(tiny.level_size(1), (1, 1));
        let plain = FrostPlan {
            region: [0, 0, 7, 3],
            halvings: 0,
            sigma: [0.0; 2],
            radius: [0.0; 2],
            raw_sigma: [0.0; 2],
        };
        assert_eq!((plain.levels(), plain.level_size(0)), (1, (7, 3)));
    }

    #[test]
    fn radii_fit_as_impeller_scales_them() {
        let rect = Rect {
            left: 0.0,
            top: 0.0,
            right: 300.0,
            bottom: 40.0,
        };
        // A pill asked for with a huge radius: every corner becomes 20.
        let pill = fitted_radii(&rect, [[999.0; 2]; 4]);
        for corner in pill {
            assert!((corner[0] - 20.0).abs() < 1e-3 && (corner[1] - 20.0).abs() < 1e-3);
        }
        // Radii that fit are kept, uneven ones included.
        let uneven = [[70.0, 10.0], [10.0, 10.0], [0.0, 0.0], [5.0, 5.0]];
        assert_eq!(fitted_radii(&rect, uneven), uneven);
    }

    fn rect(left: f32, top: f32, right: f32, bottom: f32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    fn whole(opacity: f32) -> EntryLocal {
        EntryLocal {
            scene_from_local: Matrix3::IDENTITY,
            opacity,
            clips: 0..0,
            sampling: denial_flutter_engine::scene::Sampling::Linear,
            freeze: false,
        }
    }

    #[test]
    fn opaque_draws_cover_whole_pixels_and_bounds_round_out() {
        // Scene to target at scale 2.
        let ndc =
            ndc_from_target(200, 100).then(&Matrix3([2.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 1.0]));
        let placement = Placement {
            source: [0.0, 0.0, 64.0, 64.0],
            destination: rect(10.25, 5.0, 60.0, 30.5),
            strict: false,
            strip: None,
        };
        let draw = texture(&whole(1.0), ClipSpan::default(), &ndc, &placement, (64, 64)).unwrap();
        assert_eq!(draw.bounds((200, 100)), [20, 10, 120, 61]);
        assert_eq!(
            draw.opaque(None, None, (200, 100)),
            [Some([21, 10, 120, 61]), None]
        );
        let faded = texture(&whole(0.5), ClipSpan::default(), &ndc, &placement, (64, 64)).unwrap();
        assert_eq!(faded.opaque(None, None, (200, 100)), [None, None]);
        let clipped = texture(
            &whole(1.0),
            ClipSpan { first: 0, count: 1 },
            &ndc,
            &placement,
            (64, 64),
        )
        .unwrap();
        assert_eq!(clipped.opaque(None, None, (200, 100)), [None, None]);
        // Turned a quarter: still a rectangle.
        let quarter = ndc_from_target(200, 100)
            .then(&Matrix3([0.0, -1.0, 100.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0]));
        let turned = texture(
            &whole(1.0),
            ClipSpan::default(),
            &quarter,
            &placement,
            (64, 64),
        )
        .unwrap();
        assert_eq!(
            turned.opaque(None, None, (200, 100)),
            [Some([70, 11, 95, 60]), None]
        );
        // Turned by another angle: no cover.
        let (sin, cos) = 0.3f32.sin_cos();
        let tilted = ndc_from_target(200, 100)
            .then(&Matrix3([cos, -sin, 50.0, sin, cos, 0.0, 0.0, 0.0, 1.0]));
        let tilted = texture(
            &whole(1.0),
            ClipSpan::default(),
            &tilted,
            &placement,
            (64, 64),
        )
        .unwrap();
        assert_eq!(tilted.opaque(None, None, (200, 100)), [None, None]);
    }

    #[test]
    fn an_upright_window_lands_on_the_same_memory_rows() {
        let style = WindowStyle {
            bounds: rect(0.0, 0.0, 100.0, 100.0),
            content_bounds: rect(0.0, 0.0, 100.0, 100.0),
            material_bounds: None,
            radius: 0.0,
            frame_color: 0xff000000,
            direct_texture: true,
        };
        // The scene's rows run down the screen; the target's count up.
        let output_from_scene = Matrix3([1.0, 0.0, 0.0, 0.0, -1.0, 100.0, 0.0, 0.0, 1.0]);
        let ndc = ndc_from_target(100, 100).then(&output_from_scene);
        let draw = window(
            &whole(1.0),
            ClipSpan::default(),
            &ndc,
            &style,
            &Matrix3::IDENTITY,
            1.0,
            None,
        )
        .unwrap();
        let (x, y) = draw.output_point([10.0, 20.0], (100, 100)).unwrap();
        assert!(
            (x - 10.0).abs() < 1e-4 && (y - 20.0).abs() < 1e-4,
            "({x}, {y})"
        );
    }

    #[test]
    fn an_opaque_window_covers_its_client_inside_its_corners() {
        let style = WindowStyle {
            bounds: rect(0.0, 0.0, 100.0, 100.0),
            content_bounds: rect(0.0, 0.0, 100.0, 100.0),
            material_bounds: None,
            radius: 8.0,
            frame_color: 0xff000000,
            direct_texture: true,
        };
        let placement = Placement {
            source: [0.0, 0.0, 100.0, 90.0],
            destination: rect(0.0, 0.0, 100.0, 90.0),
            strict: false,
            strip: None,
        };
        let ndc = ndc_from_target(100, 100);
        let draw = |surface_opacity: f32| {
            window(
                &whole(1.0),
                ClipSpan::default(),
                &ndc,
                &style,
                &Matrix3::IDENTITY,
                surface_opacity,
                Some((&placement, (100, 90))),
            )
            .unwrap()
        };
        let surface = window_surface(&Matrix3::IDENTITY, &placement);
        assert_eq!(surface, Some([0.0, 0.0, 100.0, 90.0]));
        // The quad reaches one past the window for its antialiased edge.
        assert_eq!(draw(1.0).bounds((100, 100)), [-1, -1, 101, 101]);
        assert_eq!(
            draw(1.0).opaque(surface, None, (100, 100)),
            [Some([8, 0, 92, 90]), Some([0, 8, 100, 82])]
        );
        assert_eq!(draw(0.5).opaque(surface, None, (100, 100)), [None, None]);
        assert_eq!(draw(1.0).opaque(None, None, (100, 100)), [None, None]);
    }

    #[test]
    fn glass_color_matrix_matches_shader_pipeline() {
        let reference = |premul: [f32; 4],
                         tint: [f32; 4],
                         tint_strength: f32,
                         saturation: f32,
                         brightness: f32| {
            let a = premul[3];
            let inv_a = 1.0 / a.max(0.00001);
            let mut rgb = [premul[0] * inv_a, premul[1] * inv_a, premul[2] * inv_a];
            let s = (tint_strength * tint[3]).clamp(0.0, 1.0);
            let tint_luma = 0.299 * tint[0] + 0.587 * tint[1] + 0.114 * tint[2];
            for c in 0..3 {
                rgb[c] = if tint_luma < 0.5 {
                    rgb[c] * (1.0 - s) + (rgb[c] * tint[c] * 2.0) * s
                } else {
                    rgb[c] * (1.0 - s) + (1.0 - (1.0 - rgb[c]) * (1.0 - tint[c])) * s
                };
            }
            let luma = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
            for c in 0..3 {
                rgb[c] = luma + (rgb[c] - luma) * saturation;
                rgb[c] += if brightness >= 0.0 {
                    brightness * (1.0 - rgb[c])
                } else {
                    brightness * rgb[c]
                };
                rgb[c] = rgb[c].clamp(0.0, 1.0) * a;
            }
            [rgb[0], rgb[1], rgb[2], a]
        };
        let cases = [
            ([1.0, 1.0, 1.0, 1.0], 0.0, 1.0, 0.0, true),
            ([0.8, 0.6, 1.0, 1.0], 0.1, 1.0, 0.0, false),
            ([0.2, 0.1, 0.3, 0.8], 0.35, 1.4, 0.12, false),
            ([0.9, 0.8, 0.7, 1.0], 0.25, 0.6, -0.15, false),
        ];
        let samples = [
            [0.2, 0.5, 0.8, 1.0],
            [0.15, 0.3, 0.45, 0.5],
            [0.0, 0.0, 0.0, 0.0],
        ];
        for (tint, strength, sat, bright, expected_identity) in cases {
            let (r, g, b, identity) = glass_color_matrix(tint, strength, sat, bright);
            assert_eq!(identity, expected_identity);
            for sample in samples {
                let want = reference(sample, tint, strength, sat, bright);
                let got = if identity {
                    sample
                } else {
                    let dot = |row: [f32; 4]| {
                        (row[0] * sample[0]
                            + row[1] * sample[1]
                            + row[2] * sample[2]
                            + row[3] * sample[3])
                            .clamp(0.0, sample[3])
                    };
                    [dot(r), dot(g), dot(b), sample[3]]
                };
                for c in 0..4 {
                    assert!(
                        (got[c] - want[c]).abs() < 1e-5,
                        "mismatch channel {c}: got {got:?}, want {want:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn path_inscribed_interior_finds_safe_band_for_wavy_polygons() {
        // Wavy WaterReveal-style opening polygon: flat top at y=0, wavy bottom
        // oscillating between y=110 and y=130 across x in [0, 300].
        let mut water_edges = vec![[0.0, 0.0, 300.0, 0.0], [300.0, 0.0, 300.0, 120.0]];
        let steps = 12;
        let mut prev = (300.0f32, 120.0f32);
        for i in (0..steps).rev() {
            let t = i as f32 / steps as f32;
            let x = 300.0 * t;
            let y = 120.0 + 10.0 * (t * std::f32::consts::TAU).sin();
            water_edges.push([prev.0, prev.1, x, y]);
            prev = (x, y);
        }
        water_edges.push([0.0, prev.1, 0.0, 0.0]);
        let inner = path_inscribed_interior([0.0, 0.0, 300.0, 130.0], &water_edges, false, 1.5)
            .expect("water reveal interior");
        assert!(inner[0] >= 1.5 && inner[1] >= 1.5);
        assert!(inner[2] <= 298.5 && inner[3] <= 109.0);
        assert!((inner[2] - inner[0]) > 290.0 && (inner[3] - inner[1]) > 100.0);
        for y in (inner[1].ceil() as i32)..(inner[3].floor() as i32) {
            for x in (inner[0].ceil() as i32)..(inner[2].floor() as i32) {
                assert!(point_in_path(&water_edges, false, x as f32 + 0.5, y as f32 + 0.5));
            }
        }

        // LiquidRangeBar-style polygon: wavy top in [50, 70], flat bottom at y=300.
        let mut bar_edges = Vec::new();
        let mut prev = (0.0f32, 60.0f32);
        for i in 1..=steps {
            let t = i as f32 / steps as f32;
            let x = 120.0 * t;
            let y = 60.0 - 10.0 * (t * std::f32::consts::PI).sin();
            bar_edges.push([prev.0, prev.1, x, y]);
            prev = (x, y);
        }
        bar_edges.push([120.0, prev.1, 120.0, 300.0]);
        bar_edges.push([120.0, 300.0, 0.0, 300.0]);
        bar_edges.push([0.0, 300.0, 0.0, 60.0]);
        let bar_inner = path_inscribed_interior([0.0, 50.0, 120.0, 300.0], &bar_edges, false, 1.5)
            .expect("liquid bar interior");
        assert!(bar_inner[1] >= 61.0 && bar_inner[3] <= 298.5);
        assert!((bar_inner[3] - bar_inner[1]) > 220.0);

        // 4-edge box path stays untouched (returns None).
        let box_edges = [
            [0.0, 0.0, 200.0, 0.0],
            [200.0, 0.0, 200.0, 200.0],
            [200.0, 200.0, 0.0, 200.0],
            [0.0, 200.0, 0.0, 0.0],
        ];
        assert!(path_inscribed_interior([0.0, 0.0, 200.0, 200.0], &box_edges, false, 1.5).is_none());
    }

    #[test]
    fn split_rect_rrect_partitions_interior_and_corner_strips() {
        let clip = ClipRecord {
            m0: [1.0, 0.0, 0.0, 0.0],
            m1: [0.0, 1.0, 0.0, 0.0],
            m2: [0.0, 0.0, 1.0, 0.0],
            rect: [0.0, 0.0, 400.0, 400.0],
            radii_top: [24.0, 24.0, 24.0, 24.0],
            radii_bottom: [16.0, 16.0, 16.0, 16.0],
            path: [0; 4],
        };
        let (body, strips) = clip
            .split_rect_rrect([0.0, 0.0, 400.0, 400.0])
            .expect("large rounded clip splits");
        assert_eq!(body, [0.0, 26.0, 400.0, 382.0]);
        assert_eq!(
            strips,
            [
                Some([0.0, 0.0, 400.0, 26.0]),
                Some([0.0, 382.0, 400.0, 400.0]),
            ]
        );

        // Top-only rounded clip produces a single top strip and None for bottom.
        let top_only = ClipRecord {
            radii_bottom: [0.0; 4],
            ..clip
        };
        let (body, strips) = top_only
            .split_rect_rrect([0.0, 0.0, 400.0, 400.0])
            .expect("top-only rounded clip splits");
        assert_eq!(body, [0.0, 26.0, 400.0, 400.0]);
        assert_eq!(strips, [Some([0.0, 0.0, 400.0, 26.0]), None]);

        // Hard rect clip returns None.
        let hard = ClipRecord {
            radii_top: [0.0; 4],
            radii_bottom: [0.0; 4],
            ..clip
        };
        assert!(hard.split_rect_rrect([0.0, 0.0, 400.0, 400.0]).is_none());
    }

    #[test]
    fn client_grade_fast_paths_and_full_record_deduplication() {
        use denial_color::color_space::{AlphaMode, ImageDescription, RenderIntent, SceneEncoding};

        assert_eq!(
            ClientGrade::from_parts(None, AlphaMode::PremultipliedElectrical, false),
            ClientGrade::None
        );
        assert_eq!(
            ClientGrade::from_parts(None, AlphaMode::Straight, false),
            ClientGrade::Straight
        );
        assert_eq!(
            ClientGrade::from_parts(None, AlphaMode::PremultipliedElectrical, true),
            ClientGrade::LookOnly
        );

        let optical = ClientGrade::from_parts(None, AlphaMode::PremultipliedOptical, false);
        let ClientGrade::Full(optical_rec) = optical else {
            panic!("PremultipliedOptical needs full ColorGrade decode");
        };
        assert_eq!(optical_rec.meta, [2, 1, 0, 0]);
        assert_eq!(optical_rec.params[0], 2.2);

        let pq = ImageDescription::windows_bt2100()
            .transform(RenderIntent::Perceptual, SceneEncoding::SDR)
            .expect("BT.2100 PQ transform");
        let combined = ClientGrade::from_parts(Some(pq), AlphaMode::Straight, true);
        let ClientGrade::Full(pq_rec) = combined else {
            panic!("PQ + Straight + look needs full ColorGrade");
        };
        assert_eq!(pq_rec.meta, [3, 1, pq.decode as u32, 1]);
        assert_eq!(pq_rec.col0, [pq.matrix[0], pq.matrix[1], pq.matrix[2], pq.luma[0]]);
        assert_eq!(pq_rec.col1, [pq.matrix[3], pq.matrix[4], pq.matrix[5], pq.luma[1]]);
        assert_eq!(pq_rec.col2, [pq.matrix[6], pq.matrix[7], pq.matrix[8], pq.luma[2]]);
        assert_eq!(pq_rec.tone, pq.tone);

        let mut grades = Vec::new();
        let base = Draw {
            flags: [KIND_TEXTURE, 0, 0, 0],
            params: [0.0, 1.0, 1.0, 0.0],
            ..Draw::default()
        };
        assert!(base.is_simple_slice());
        assert!(!base.is_graded());

        let straight_draw = base.with_grade(ClientGrade::Straight, &mut grades);
        assert!(grades.is_empty());
        assert_eq!(straight_draw.params[3], GRADE_STRAIGHT);
        assert!(straight_draw.is_graded());
        assert!(!straight_draw.is_simple_slice());
        assert_eq!(
            straight_draw.why_no_cover(true, None, None, (256, 256)),
            Some("client is color graded")
        );

        let look_draw = base.with_grade(ClientGrade::LookOnly, &mut grades);
        assert!(grades.is_empty());
        assert_eq!(look_draw.params[3], GRADE_LOOK);
        assert!(!look_draw.is_simple_slice());

        let pq_draw_a = base.with_grade(combined, &mut grades);
        let pq_draw_b = base.with_grade(combined, &mut grades);
        let optical_draw = base.with_grade(optical, &mut grades);
        assert_eq!(grades.len(), 2);
        assert_eq!(pq_draw_a.params[3], 1.0);
        assert_eq!(pq_draw_b.params[3], 1.0);
        assert_eq!(optical_draw.params[3], 2.0);
    }

    #[test]
    fn placement_snaps_submicropixel_ulp_overshoot_and_rejects_real_overflow() {
        let ulp_source_w = 611.0 * (814.0_f64 / 611.0);
        assert!(ulp_source_w > 814.0);
        let presentation = denial_flutter_engine::ExternalTexturePresentation {
            width: 1222.0,
            height: 2712.0,
            source: [0.0, 0.0, ulp_source_w, 1744.0],
            destination: [0.0, 96.0, 1222.0, 2616.0],
            background: [0.0, 0.0, 1222.0, 96.0],
            ..Default::default()
        };
        let placement = Placement::new(rect(0.0, 0.0, 610.0, 1356.0), (814, 1744), Some(&presentation))
            .expect("1-ULP overshoot must snap into buffer bounds");
        assert_eq!(placement.source, [0.0, 0.0, 814.0, 1744.0]);
        assert!(placement.strip.is_some());

        // Real overflow past 1e-6 px is still declined.
        let bad = denial_flutter_engine::ExternalTexturePresentation {
            source: [0.0, 0.0, 814.01, 1744.0],
            ..presentation
        };
        assert!(Placement::new(rect(0.0, 0.0, 610.0, 1356.0), (814, 1744), Some(&bad)).is_none());
    }

    #[test]
    fn circular_glass_and_rrect_clip_find_inscribed_flat_interior() {
        // 144x144 circular quick-settings button (r=72) with bevel=12.
        let half = 72.0f32;
        let bevel = 12.0f32;
        let mut glass = Glass::default();
        glass.mode = MODE_GLASS;
        glass.opacity = 1.0;
        glass.material_opacity = 1.0;
        glass.quad = [100.0, 200.0, 244.0, 344.0];
        glass.to_material0 = [1.0, 0.0, -100.0, 0.0];
        glass.to_material1 = [0.0, 1.0, -200.0, 0.0];
        glass.scene = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
        glass.half_size_light = [half, half, 1.0, 0.0];
        glass.interior = [half - bevel, half - bevel, 0.0, 0.0];
        glass.radii = [half; 4];

        let clip = ClipRecord::rrect([100.0, 200.0, 244.0, 344.0], [half; 4], [half; 4]);
        glass.clip_first = 0;
        glass.clip_count = 1;

        let flat = glass
            .flat_cover(&[clip], &[], (1220, 2712))
            .expect("circular button should expose an inscribed flat interior");
        let w = flat[2] - flat[0];
        let h = flat[3] - flat[1];
        assert!(w >= 72 && h >= 72, "expected >=72x72 flat box, got {w}x{h}");
        // Every corner of the flat box must lie strictly inside the flat disk (r <= 60).
        let cx = 172.0f32;
        let cy = 272.0f32;
        for (px, py) in [
            (flat[0] as f32, flat[1] as f32),
            (flat[2] as f32, flat[1] as f32),
            (flat[0] as f32, flat[3] as f32),
            (flat[2] as f32, flat[3] as f32),
        ] {
            let d = (px - cx).hypot(py - cy);
            assert!(
                d <= half - bevel + 0.01,
                "flat corner ({px},{py}) distance {d} exceeds flat disk {}",
                half - bevel
            );
        }
        // An icon centered inside the circle is strictly contained by the clip.
        assert!(clip.contains_scene_quad([144.0, 244.0, 200.0, 300.0]));
    }

    #[test]
    fn zero_copy_record_hashing_ignores_buffer_offsets_and_detects_field_edits() {
        use std::hash::Hasher;

        // 1. Draw: ignores clip_first and layers_first, clamps params[3] >= 1.0,
        //    and reflects changes in strip_texel, params, flags, and ndc.
        let hash_draw = |d: &Draw| {
            let mut h = FastHasher::new();
            d.hash_into(&[], &[], &mut h);
            h.finish()
        };
        let mut draw = Draw {
            quad: [1.0, 2.0, 100.0, 200.0],
            strip_texel: [0.25, 0.75],
            ..Default::default()
        };
        let base_draw = hash_draw(&draw);
        draw.clip_first = 17;
        draw.layers_first = 42;
        assert_eq!(hash_draw(&draw), base_draw);

        draw.params[3] = 1.0;
        let graded_one = hash_draw(&draw);
        assert_ne!(graded_one, base_draw);
        draw.params[3] = 7.0;
        assert_eq!(hash_draw(&draw), graded_one);

        draw.strip_texel[1] = 0.5;
        assert_ne!(hash_draw(&draw), graded_one);

        // 2. ClipRecord: ignores path[0], reflects path[1..4] and geometry.
        let hash_clip = |c: &ClipRecord| {
            let mut h = FastHasher::new();
            c.hash_fields(&mut h);
            h.finish()
        };
        let mut clip = ClipRecord::path_clip_fill([0.0, 0.0, 100.0, 100.0], 0, 8, false);
        let base_clip = hash_clip(&clip);
        clip.path[0] = 123;
        assert_eq!(hash_clip(&clip), base_clip);
        clip.path[2] = 1;
        assert_ne!(hash_clip(&clip), base_clip);

        // 3. Glass: ignores clip_first, reflects fields before and after clip_first.
        let hash_glass = |g: &Glass| {
            let mut h = FastHasher::new();
            g.hash_into(&[], &[], &mut h);
            h.finish()
        };
        let mut glass = Glass {
            opacity: 0.8,
            material_opacity: 0.9,
            ..Default::default()
        };
        let base_glass = hash_glass(&glass);
        glass.clip_first = 55;
        assert_eq!(hash_glass(&glass), base_glass);
        glass.material_opacity = 0.5;
        assert_ne!(hash_glass(&glass), base_glass);
        glass.material_opacity = 0.9;
        glass.opacity = 0.4;
        assert_ne!(hash_glass(&glass), base_glass);

        // 4. Shape: ignores aux[0..2], reflects aux[2..4] and geometry.
        let hash_shape = |s: &Shape| {
            let mut h = FastHasher::new();
            let mut cc = ClipHashCache::default();
            s.hash_into_cached(&[], &[], &[], &mut h, &mut cc);
            h.finish()
        };
        let mut shape = Shape::rrect([0.0, 0.0, 50.0, 50.0], [[4.0; 2]; 4], [1.0; 4], 0.0, true);
        let base_shape = hash_shape(&shape);
        shape.aux[0] = 9;
        shape.aux[1] = 14;
        assert_eq!(hash_shape(&shape), base_shape);
        shape.aux[3] = 1;
        assert_ne!(hash_shape(&shape), base_shape);

        // 5. TexQuad: ignores flags[2], reflects flags[0,1,3] and quad.
        let hash_tq = |t: &TexQuad| {
            let mut h = FastHasher::new();
            let mut cc = ClipHashCache::default();
            t.hash_into_cached(&[], &[], &mut h, &mut cc);
            h.finish()
        };
        let mut tq = TexQuad::image([0.0, 0.0, 32.0, 32.0], [0.0, 0.0, 32.0, 32.0], (64, 64), 1.0, true);
        let base_tq = hash_tq(&tq);
        tq.flags[2] = 77;
        assert_eq!(hash_tq(&tq), base_tq);
        tq.flags[3] = 1;
        assert_ne!(hash_tq(&tq), base_tq);
    }

    #[test]
    fn encloses_scene_rrect_drops_matching_and_keeps_tighter_or_hard() {
        let rect = [20.0, 40.0, 220.0, 240.0];
        let r24 = [[24.0, 24.0]; 4];
        let matching_soft = ClipRecord::rrect(rect, [24.0, 24.0, 24.0, 24.0], [24.0, 24.0, 24.0, 24.0]);
        assert!(matching_soft.encloses_scene_rrect(rect, r24));

        // Less rounded outer clip still encloses the inner rrect.
        let wider_soft = ClipRecord::rrect(
            [10.0, 30.0, 230.0, 250.0],
            [16.0, 16.0, 16.0, 16.0],
            [16.0, 16.0, 16.0, 16.0],
        );
        assert!(wider_soft.encloses_scene_rrect(rect, r24));

        // More rounded clip cuts corners that the shape does not round.
        let tighter_corners = ClipRecord::rrect(rect, [36.0, 36.0, 36.0, 36.0], [36.0, 36.0, 36.0, 36.0]);
        assert!(!tighter_corners.encloses_scene_rrect(rect, r24));

        // Hard rect clip flush with the shape must stay because analytic AA
        // reaches 0.5 px past the hard edge.
        let hard_flush = ClipRecord::rect(rect);
        assert!(!hard_flush.encloses_scene_rrect(rect, r24));
    }

    #[test]
    fn glass_shading_features_specialize_bevel_and_frost_affine() {
        let make = |rect: [f32; 4], radii: [[f32; 2]; 4], thickness: f32| {
            let mut m = glass_material(rect, radii);
            m.glass.as_mut().unwrap().thickness = thickness;
            material(
                &m,
                &plain_local(),
                ClipSpan::default(),
                &Matrix3::IDENTITY,
                (1220, 2712),
            )
            .expect("valid")
            .expect("visible")
            .glass
        };
        // Pill/capsule where bevel <= min_radius: neither wide nor square bevel.
        let pill = make([40.0, 40.0, 440.0, 240.0], [[100.0, 100.0]; 4], 30.0);
        let f_pill = pill.shading_features();
        assert_ne!(f_pill & FEATURE_GLASS, 0);
        assert_eq!(f_pill & (FEATURE_WIDE_BEVEL | FEATURE_SQUARE_BEVEL | FEATURE_FROST_AFFINE), 0);

        // Rounded notification card where bevel > min_radius and rn >= 0.26.
        let card = make([40.0, 40.0, 1180.0, 320.0], [[60.0, 60.0]; 4], 90.0);
        let f_card = card.shading_features();
        assert_ne!(f_card & FEATURE_WIDE_BEVEL, 0);
        assert_eq!(f_card & FEATURE_SQUARE_BEVEL, 0);

        // Partially rounded sheet with square top corners needs square bevel too.
        let sheet = make(
            [0.0, 0.0, 1220.0, 1200.0],
            [[0.0, 0.0], [0.0, 0.0], [60.0, 60.0], [60.0, 60.0]],
            90.0,
        );
        let f_sheet = sheet.shading_features();
        assert_ne!(f_sheet & FEATURE_WIDE_BEVEL, 0);
        assert_ne!(f_sheet & FEATURE_SQUARE_BEVEL, 0);

        // Non-identity frost affine turns on FEATURE_FROST_AFFINE.
        let mut dimmed = pill;
        dimmed.set_frost_affine(0.8, [0.0, 0.0, 0.0]);
        assert_ne!(dimmed.shading_features() & FEATURE_FROST_AFFINE, 0);
    }

    #[test]
    fn covers_unaligned_and_exterior_corner_spandrel_match_rounded_windows() {
        let sigma = scale_sigma(18.0);
        // Unaligned exact-grid window frost plan (h3, cell=8).
        let win_plan = FrostPlan::new(
            [10.0, 62.0, 1463.0, 1837.0],
            [sigma; 2],
            [0.0; 2],
            true,
            false,
            (2944, 1840),
        )
        .unwrap();
        assert_eq!(win_plan.halvings, 3);
        let whole_plan = win_plan.with_region([0, 0, 2944, 1840], (2944, 1840)).unwrap();
        assert!(!whole_plan.covers(&win_plan));
        assert!(whole_plan.covers_unaligned(&win_plan));

        // Light 1/2-scale blur (halvings == 1, cell=2) with odd offset must
        // stay phase-exact because covers_unaligned requires halvings >= 2.
        let h1 = FrostPlan::new(
            [11.0, 11.0, 111.0, 111.0],
            [scale_sigma(5.0); 2],
            [0.0; 2],
            true,
            false,
            (256, 256),
        )
        .unwrap();
        assert_eq!(h1.halvings, 1);
        let h1_whole = h1.with_region([0, 0, 256, 256], (256, 256)).unwrap();
        assert!(!h1_whole.covers(&h1));
        assert!(!h1_whole.covers_unaligned(&h1));

        // Even-odd outside-frame path around a 200x200 window at (100, 100)
        // with a 20px corner chamfer: TL corner square keeps only TL outer corner.
        let mut edges = Vec::new();
        let add_poly = |edges: &mut Vec<[f32; 4]>, pts: &[(f32, f32)]| {
            for i in 0..pts.len() {
                let (x0, y0) = pts[i];
                let (x1, y1) = pts[(i + 1) % pts.len()];
                edges.push([x0, y0, x1, y1]);
            }
        };
        // Outer rect [50, 50, 350, 350]
        add_poly(
            &mut edges,
            &[(50.0, 50.0), (350.0, 50.0), (350.0, 350.0), (50.0, 350.0)],
        );
        // Inner rounded frame [100, 100, 300, 300] with 20px circular corners
        // (4 segments per quadrant, matching Flutter's flattened RRect path).
        let mut rrect_pts = Vec::new();
        let corners = [
            (280.0f32, 120.0f32, -std::f32::consts::FRAC_PI_2, 0.0f32),
            (280.0, 280.0, 0.0, std::f32::consts::FRAC_PI_2),
            (120.0, 280.0, std::f32::consts::FRAC_PI_2, std::f32::consts::PI),
            (120.0, 120.0, std::f32::consts::PI, 1.5 * std::f32::consts::PI),
        ];
        for (cx, cy, a0, a1) in corners {
            for s in 0..=4 {
                let a = a0 + (a1 - a0) * (s as f32 / 4.0);
                rrect_pts.push((cx + 20.0 * a.cos(), cy + 20.0 * a.sin()));
            }
        }
        add_poly(&mut edges, &rrect_pts);
        let clip = ClipRecord::path_clip_fill([50.0, 50.0, 350.0, 350.0], 0, edges.len() as u32, true);
        let clips = [clip];
        let sft = rows(&Matrix3::IDENTITY);
        let mut sh = Shape::default();
        sh.flags = [SHAPE_KIND_RRECT_BLUR, 1, 0, 0];
        sh.aux[0] = 0;

        assert_eq!(sh.exterior_corner_spandrel([100, 100, 120, 120], &sft, &clips, &edges), 1);
        assert_eq!(sh.exterior_corner_spandrel([280, 100, 300, 120], &sft, &clips, &edges), 2);
        assert_eq!(sh.exterior_corner_spandrel([100, 280, 120, 300], &sft, &clips, &edges), 3);
        assert_eq!(sh.exterior_corner_spandrel([280, 280, 300, 300], &sft, &clips, &edges), 4);
        // Full-width top band has 2 outer corners inside -> rejected (0).
        assert_eq!(sh.exterior_corner_spandrel([50, 50, 350, 120], &sft, &clips, &edges), 0);
        // Pure outer strip has all 4 corners inside -> rejected (0).
        assert_eq!(sh.exterior_corner_spandrel([50, 50, 350, 100], &sft, &clips, &edges), 0);
    }

    #[test]
    fn unit_texel_scale_accepts_one_to_one_and_rejects_scaled_or_rotated() {
        let target = (1216u32, 2688u32);
        let ndc_from_target = ndc_from_target(target.0, target.1);
        let bounds = Rect {
            left: 0.0,
            top: 0.0,
            right: 608.0,
            bottom: 1344.0,
        };
        let placement = Placement::new(bounds, target, None).unwrap();
        let make = |scene_from_local: Matrix3| {
            let local = EntryLocal {
                scene_from_local,
                opacity: 1.0,
                clips: 0..0,
                sampling: denial_flutter_engine::scene::Sampling::Nearest,
                freeze: false,
            };
            let output_from_scene = Matrix3([2.0, 0.0, 0.0, 0.0, -2.0, 2688.0, 0.0, 0.0, 1.0]);
            let ndc_from_scene = ndc_from_target.then(&output_from_scene);
            texture(&local, ClipSpan::default(), &ndc_from_scene, &placement, target).unwrap()
        };

        // At rest (scale 1.0) and pure translation (including fractional).
        assert!(make(Matrix3::IDENTITY).unit_texel_scale(target, target));
        assert!(
            make(Matrix3([1.0, 0.0, 12.4, 0.0, 1.0, -3.7, 0.0, 0.0, 1.0]))
                .unit_texel_scale(target, target)
        );
        // Quarter turn keeps 1:1 axis-aligned texel mapping.
        assert!(
            make(Matrix3([0.0, -1.0, 608.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0]))
                .unit_texel_scale(target, target)
        );
        // Scaled recents card (0.7x), press shrink (0.965x), animation tail (0.995x), upscale (1.2x).
        for scale in [0.7f32, 0.965, 0.995, 1.2] {
            let scaled = Matrix3([scale, 0.0, 40.0, 0.0, scale, 80.0, 0.0, 0.0, 1.0]);
            assert!(!make(scaled).unit_texel_scale(target, target), "scale {scale}");
        }
        // Oblique rotation (15 deg) and perspective projection must use linear.
        let angle = 15.0f32.to_radians();
        let rotated = Matrix3([
            angle.cos(),
            -angle.sin(),
            0.0,
            angle.sin(),
            angle.cos(),
            0.0,
            0.0,
            0.0,
            1.0,
        ]);
        assert!(!make(rotated).unit_texel_scale(target, target));
        let mut projected = make(Matrix3::IDENTITY);
        projected.ndc[2][0] = 0.001;
        assert!(!projected.unit_texel_scale(target, target));
        // A 1x1 single-pixel buffer always passes regardless of scale.
        assert!(
            make(Matrix3([0.5, 0.0, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0, 1.0]))
                .unit_texel_scale((1, 1), target)
        );

        // Layered draw (e.g. Vector5 GPUI root + Firefox subsurface): 1:1
        // layers stay nearest, any scaled active RGB layer drops to linear,
        // and an inactive or YCbCr or 1x1 layer does not block nearest.
        let mut base = make(Matrix3::IDENTITY);
        let layers = [
            Layer {
                quad: [0.0, 0.0, 1216.0, 2688.0],
                uv: [[0.0, 0.0], [1216.0 / 1218.0, 0.0], [0.0, 1.0]],
                limits: [0.0, 0.0, 1.0, 1.0],
                opacity: 1.0,
            },
            Layer {
                quad: [0.0, 279.0, 1216.0, 2688.0],
                uv: [[0.0, 0.0], [1216.0 / 1218.0, 0.0], [0.0, 1.0]],
                limits: [0.0, 0.0, 1.0, 1.0],
                opacity: 1.0,
            },
        ];
        let (further, _) = layered(&mut base, target, &layers, None).unwrap();
        let mut draws = Vec::new();
        base.set_layers(0);
        draws.extend(further);
        assert!(base.layered_unit_texel_scale(
            &draws,
            [Some((1218, 2688)), Some((1218, 2409)), None, None],
            target,
        ));
        // If the subsurface buffer is half-resolution RGB (609x1205), it must filter linearly.
        assert!(!base.layered_unit_texel_scale(
            &draws,
            [Some((1218, 2688)), Some((609, 1205)), None, None],
            target,
        ));
        // Under a 0.7x recents transform, layered draw must filter linearly.
        let mut scaled = make(Matrix3([0.7, 0.0, 40.0, 0.0, 0.7, 80.0, 0.0, 0.0, 1.0]));
        let (further_scaled, _) = layered(&mut scaled, target, &layers, None).unwrap();
        let scaled_first = draws.len() as u32;
        scaled.set_layers(scaled_first);
        draws.extend(further_scaled);
        assert!(!scaled.layered_unit_texel_scale(
            &draws,
            [Some((1218, 2688)), Some((1218, 2409)), None, None],
            target,
        ));
    }
}
