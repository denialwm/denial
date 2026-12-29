//! Direct scanout (`docs/direct_scanout_plan.md`): which client buffer each
//! output's composed frame could show on a hardware plane, and why not when
//! none could. deniald reads what each view last observed and tries it with
//! `TEST_ONLY` (block 2).
//!
//! Two arrangements are watched:
//! - a cover: the topmost client over the whole output, opaque, from one
//!   DMA-BUF (the primary plane, blocks 3 and 4);
//! - videos: YUV buffers a frame shows (an overlay or underlay, block 8).
//!
//! With `DENIAL_PLANES=on`, a cover exactly the output's size with only flat
//! draws above it goes direct (block 3) once deniald's `TEST_ONLY` accepted
//! the arrangement and it held for `SETTLE`: the frame's `Staged::direct`
//! names the buffer for the primary plane and the region of the output
//! buffer, where the composer draws only that region, for an overlay.
//!
//! A YCbCr cover goes direct the same way, cropped and scaled by the plane,
//! which converts it as the composer would. While the overlay's pixels stay
//! the same (its `Direct::key`), a frame keeps the overlay buffer already on
//! screen and draws nothing at all.
//!
//! A view whose output buffers each have a transparent overlay buffer beside
//! them (`transparent`) draws only what lies above the cover into it, and the
//! cover shows through: the overlay's pixels do not follow the cover, and a
//! video under a still shell draws nothing. Otherwise the overlay region of
//! the output buffer is drawn opaque, the cover within it included, so the
//! key follows the cover too, and only an overlay under half the output
//! goes direct.

use std::hash::Hasher;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use smithay::backend::allocator::Buffer as _;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::{Format, Fourcc, Modifier};
use tracing::info;

use crate::client_buffer::ExternalBufferGuard;
use crate::device::Step;
use crate::record::Draw;
use crate::{Client, ExternalTextureSource, Staged};

/// How long an arrangement holds before it goes direct.
pub const SETTLE: Duration = Duration::from_millis(500);
/// How long a full-screen static material underlay (such as an open frosted
/// drawer or shade) must stay steady before upgrading over a wallpaper underlay.
const MAT_UNDERLAY_STEADY: Duration = Duration::from_millis(350);
/// Maximum disjoint hardware overlay bands claimed simultaneously for one
/// direct-scanout output (fits inside Volition's 4-plane budget alongside
/// primary + hardware cursor).
pub const MAX_OVERLAY_BANDS: usize = 2;
/// Overlay regions round out to this grid, so a handle that moves by a
/// pixel keeps its arrangement.
const OVERLAY_GRID: i32 = 32;

/// A YCbCr matrix, as `COLOR_ENCODING` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Bt601,
    Bt709,
    Bt2020,
}

/// How a YCbCr buffer's samples become RGB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ycbcr {
    pub encoding: Encoding,
    /// Full range, else limited (`COLOR_RANGE`).
    pub full_range: bool,
}

impl Ycbcr {
    /// A `size` buffer's conversion, from its surface's matrix and range
    /// (`wp_color_representation_surface_v1` codes) when it names them.
    /// Without them this guesses as players do: BT.709 from HD up, BT.601
    /// below, limited range. The composer and planes both convert by it.
    pub fn of((width, height): (u32, u32), matrix: Option<(u32, u32)>) -> Self {
        let hd = width.min(height) >= 720 || width.max(height) >= 1280;
        let encoding = match matrix.map(|(coefficients, _)| coefficients) {
            Some(2) => Encoding::Bt709,
            Some(4) => Encoding::Bt601,
            Some(6) => Encoding::Bt2020,
            _ if hd => Encoding::Bt709,
            _ => Encoding::Bt601,
        };
        Self {
            encoding,
            full_range: matches!(matrix, Some((_, 1))),
        }
    }
}

/// A client buffer as a plane would show it.
#[derive(Clone)]
pub struct PlaneBuffer {
    pub dmabuf: Dmabuf,
    /// Holds the client's buffer: a plane shows it until a flip replaces it.
    pub guard: Option<ExternalBufferGuard>,
    /// Buffer pixels shown: left, top, right, bottom.
    pub source: [f32; 4],
    /// Output pixels they land on: left, top, right, bottom.
    pub target: [i32; 4],
    /// A YCbCr buffer's conversion; None for RGB.
    pub ycbcr: Option<Ycbcr>,
}

impl PlaneBuffer {
    pub fn fourcc(&self) -> Fourcc {
        self.dmabuf.format().code
    }

    pub fn modifier(&self) -> Modifier {
        self.dmabuf.format().modifier
    }

    /// Same format, layout, size and placement: what `TEST_ONLY` judges.
    pub fn same_shape(&self, other: &Self) -> bool {
        self.same_kind(other) && self.source == other.source && self.target == other.target
    }

    /// Same format, layout, size and conversion, wherever it is shown.
    fn same_kind(&self, other: &Self) -> bool {
        self.dmabuf.format() == other.dmabuf.format()
            && (self.dmabuf.width(), self.dmabuf.height())
                == (other.dmabuf.width(), other.dmabuf.height())
            && self.ycbcr == other.ycbcr
    }

    /// The output pixels match the buffer pixels one to one.
    pub fn unscaled(&self) -> bool {
        let [l, t, r, b] = self.source;
        let [x0, y0, x1, y1] = self.target;
        (r - l - (x1 - x0) as f32).abs() < 0.5 && (b - t - (y1 - y0) as f32).abs() < 0.5
    }
}

impl std::fmt::Display for PlaneBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [l, t, r, b] = self.source;
        let [x0, y0, x1, y1] = self.target;
        write!(
            f,
            "{:?} {:?} {}x{} [{l},{t} {r},{b}] onto [{x0},{y0} {x1},{y1}]",
            self.fourcc(),
            self.modifier(),
            self.dmabuf.width(),
            self.dmabuf.height(),
        )?;
        if let Some(ycbcr) = self.ycbcr {
            let range = if ycbcr.full_range { "full" } else { "limited" };
            write!(f, " {:?} {range}", ycbcr.encoding)?;
        }
        Ok(())
    }
}

/// `source` on whole even pixels of a `size` buffer, each edge on the
/// nearest: a display takes a YCbCr source in whole pixels, and its chroma
/// in pairs of them (the DPU refuses odd ones). None when nothing is left.
fn even_source(source: [f32; 4], (width, height): (u32, u32)) -> Option<[f32; 4]> {
    let even =
        |value: f32, limit: u32| ((value / 2.0).round() * 2.0).clamp(0.0, (limit & !1) as f32);
    let [l, t, r, b] = source;
    let even = [
        even(l, width),
        even(t, height),
        even(r, width),
        even(b, height),
    ];
    (even[0] < even[2] && even[1] < even[3]).then_some(even)
}

/// The topmost client over the whole output.
#[derive(Clone)]
pub enum Cover {
    /// No client reaches over the whole output.
    Absent,
    /// One does, and why it could not go on a plane.
    Refused(&'static str),
    /// No client covers the output, but a static opaque full-screen background
    /// prefix can be parked on a dedicated hardware underlay plane once the
    /// output lazily allocates its underlay and transparent overlay buffers.
    UnderlayPending {
        underlay_key: u64,
        overlay: [i32; 4],
    },
    /// One could, under `above` draws that change pixels (the cursor not
    /// counted) within `overlay` (output pixels, on `OVERLAY_GRID`, glass
    /// included), `glass` materials whose frosts read `reads` (output
    /// pixels) and the cursor when `cursor`. `held`: the frame held the
    /// client's buffer (only a held buffer goes direct); a view's last
    /// arrangement keeps this, not the guard (`Observed::unheld`).
    Buffer {
        buffer: PlaneBuffer,
        above: u32,
        overlay: Option<[i32; 4]>,
        /// Optional second disjoint hardware overlay band (Stagecraft target
        /// pixels, on `OVERLAY_GRID`) when `transparent` and 2+ KMS overlay
        /// planes are available.
        overlay_extra: Option<[i32; 4]>,
        /// Target pixels (Stagecraft bottom-up coordinates) of the cover's
        /// backing strip, when the client uses a content-inset strip.
        strip: Option<[i32; 4]>,
        /// When the primary plane scans out one layer of a layered client
        /// (`Client::Merged`), that layer's index in `merged.layers`; `None`
        /// for single-surface clients.
        cover_layer: Option<usize>,
        /// True when the cover window draws over a backdrop material (such as
        /// a frosted glass browser address bar above an opaque WebRender page);
        /// the transparent overlay draws steps `0..=cover` scissored to `strip`.
        cover_over_material: bool,
        /// When `Some((split_step, underlay_key))`, this cover is the output's
        /// dedicated static underlay buffer holding `staged.steps[0..split_step]`
        /// rather than a Wayland client buffer.
        underlay: Option<(usize, u64)>,
        glass: u32,
        reads: [i32; 4],
        cursor: bool,
        held: bool,
    },
}

/// A frame that goes direct: `buffer` on the primary plane, and the output
/// buffer's `overlay` region (output pixels), which the composer draws
/// alone, on an overlay plane.
#[derive(Clone)]
pub struct Direct {
    pub buffer: PlaneBuffer,
    pub overlay: Option<[i32; 4]>,
    /// Optional second disjoint hardware overlay band (Stagecraft target
    /// pixels, on `OVERLAY_GRID`), scanning a separate crop of the same
    /// transparent overlay framebuffer on a second KMS overlay plane.
    pub overlay_extra: Option<[i32; 4]>,
    /// Target pixels (Stagecraft bottom-up coordinates) of the cover's backing
    /// strip, when the primary plane covers only the inset body and the
    /// overlay plane fills the backing strip beside it.
    pub strip: Option<[i32; 4]>,
    /// Full output height in pixels, used to convert Stagecraft bottom-up
    /// overlay rects into display/memory coordinates even when the primary
    /// plane is inset from the bottom edge.
    pub output_height: u32,
    /// The overlay is drawn into the transparent buffer beside the output
    /// buffer, the draws above the cover alone (plus `strip`, if present).
    pub transparent: bool,
    /// The cover's draw.
    pub(crate) cover: u32,
    /// When the primary plane scans out one layer of a layered client
    /// (`Client::Merged`), that layer's index in `merged.layers`.
    pub(crate) cover_layer: Option<usize>,
    /// True when `cover` is a `Step::Material` window draw over a backdrop
    /// material; the transparent overlay draws `0..=cover` scissored to `strip`.
    pub(crate) cover_over_material: bool,
    /// What the overlay holds (`overlay_key`); None when what lies above
    /// cannot be followed, and the overlay is drawn every frame.
    pub key: Option<u64>,
    /// Per-band content keys (`[band0, band1]`) for transparent overlays so a
    /// static band (such as the bottom home indicator pill) stays cached in
    /// each swapchain buffer while only dirty bands are redrawn.
    pub band_keys: [Option<u64>; MAX_OVERLAY_BANDS],
    /// The overlay buffer on screen already holds `key`: the composer draws
    /// nothing, and the overlay plane keeps that buffer.
    pub kept: bool,
    /// When `Some((split_step, underlay_key))`, the primary plane shows the
    /// output's dedicated static underlay buffer (`staged.steps[0..split_step]`)
    /// and the transparent overlay plane draws only `staged.steps[split_step..]`.
    pub underlay: Option<(usize, u64)>,
    /// True when the underlay buffer was freshly baked in this frame (or its
    /// baking submission is still in flight), so KMS must wait for this frame's
    /// Vulkan render fence before scanning out the primary plane.
    pub underlay_baked: bool,
    /// Under glass, what the overlay holds but the glass's frosts, which
    /// change with the cover (`overlay_key`, the glass records counted),
    /// and where that glass draws (output pixels, on `OVERLAY_GRID`): an
    /// overlay buffer that holds the key already is drawn again there
    /// alone.
    pub(crate) held: Option<(u64, [i32; 4])>,
}

impl Direct {
    /// Active overlay bands in slot order (`[band0, band1]`).
    pub fn overlay_rects(&self) -> [Option<[i32; 4]>; MAX_OVERLAY_BANDS] {
        [self.overlay, self.overlay_extra]
    }

    /// Number of hardware overlay planes this direct frame needs (0, 1, or 2).
    pub fn overlay_count(&self) -> usize {
        usize::from(self.overlay.is_some()) + usize::from(self.overlay_extra.is_some())
    }
}

impl std::fmt::Debug for Direct {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Direct({}, overlay {:?}{}{}{}{}{})",
            self.buffer,
            self.overlay,
            match self.overlay_extra {
                Some(extra) => format!(" + {extra:?}"),
                None => String::new(),
            },
            if self.strip.is_some() { ", strip" } else { "" },
            match self.underlay {
                Some((split, key)) => format!(
                    ", underlay(step={split}, key={key:#x}{})",
                    if self.underlay_baked { ", baked" } else { "" }
                ),
                None => String::new(),
            },
            if self.transparent {
                ", transparent"
            } else {
                ""
            },
            if self.kept { ", kept" } else { "" }
        )
    }
}

impl Cover {
    /// The direct frame this cover allows: no cursor above, and a buffer
    /// the plane crops and scales over the whole output (or over the inset
    /// client region while an overlay plane fills the backing strip beside it;
    /// YCbCr on even source pixels). Without a `transparent` overlay
    /// buffer, only flat draws lie above, within under half the output (the
    /// composer draws it opaque, the cover below included: a larger one
    /// saves little). With one, glass may lie above too, its frosts reading
    /// under half the output (they draw what lies there twice: once for the
    /// frosts, once for the overlay). When `allow_overlay` is false, anything
    /// above the cover composes instead of claiming an overlay plane.
    pub fn direct(
        &self,
        output: (u32, u32),
        transparent: bool,
        allow_overlay: bool,
    ) -> Option<Direct> {
        let Self::Buffer {
            buffer,
            overlay,
            overlay_extra,
            strip,
            cover_layer,
            cover_over_material,
            underlay,
            glass,
            reads,
            cursor: false,
            held,
            ..
        } = self
        else {
            return None;
        };
        if underlay.is_none() && !*held {
            return None;
        }
        if underlay.is_some() && (!transparent || !allow_overlay || overlay.is_none() || strip.is_some()) {
            return None;
        }
        if *cover_over_material && (!transparent || !allow_overlay || strip.is_none() || underlay.is_some()) {
            return None;
        }
        if !allow_overlay
            && (overlay.is_some() || overlay_extra.is_some() || strip.is_some() || *glass > 0)
        {
            return None;
        }
        if !transparent && overlay_extra.is_some() {
            return None;
        }
        let size = (buffer.dmabuf.width(), buffer.dmabuf.height());
        let whole_rect = [0, 0, output.0 as i32, output.1 as i32];
        let whole = buffer.target == whole_rect;
        let half = |[l, t, r, b]: [i32; 4]| {
            2 * i64::from(r - l).max(0) * i64::from(b - t).max(0)
                >= i64::from(output.0) * i64::from(output.1)
        };
        if underlay.is_none() && *glass > 0 && (!transparent || half(*reads)) {
            return None;
        }
        if let Some(overlay) = *overlay
            && !transparent
            && half(overlay)
        {
            return None;
        }
        match *strip {
            None => {
                // Over the whole output, the plane crops and scales the buffer
                // (block 4: a game rendering below the screen's size);
                // `TEST_ONLY` judges whether the display engine can.
                if !whole {
                    return None;
                }
            }
            Some(strip_target) => {
                // An inset client puts its body on the primary plane and its
                // backing strip (plus any shell chrome above) on an overlay
                // plane. Verify that one overlay band covers the strip, the
                // primary target is a valid sub-rect inside the output, and
                // the two tile the whole output with no uncovered gap.
                let strip_covered = overlay
                    .is_some_and(|ov| crate::record::pixels_contain(ov, strip_target))
                    || overlay_extra
                        .is_some_and(|ov| crate::record::pixels_contain(ov, strip_target));
                if !strip_covered {
                    return None;
                }
                let [tx0, ty0, tx1, ty1] = buffer.target;
                if tx0 < 0
                    || ty0 < 0
                    || tx1 > whole_rect[2]
                    || ty1 > whole_rect[3]
                    || tx0 >= tx1
                    || ty0 >= ty1
                {
                    return None;
                }
                let h = output.1 as i32;
                let strip_mem = [
                    strip_target[0],
                    h - strip_target[3],
                    strip_target[2],
                    h - strip_target[1],
                ];
                if !crate::record::rects_cover_whole(buffer.target, strip_mem, whole_rect) {
                    return None;
                }
            }
        }
        let source = if buffer.ycbcr.is_some() {
            even_source(buffer.source, size)?
        } else {
            buffer.source
        };
        Some(Direct {
            buffer: PlaneBuffer {
                source,
                ..buffer.clone()
            },
            overlay: *overlay,
            overlay_extra: *overlay_extra,
            strip: *strip,
            output_height: output.1,
            transparent,
            cover: 0,
            cover_layer: *cover_layer,
            cover_over_material: *cover_over_material,
            key: None,
            band_keys: [None; MAX_OVERLAY_BANDS],
            kept: false,
            underlay: *underlay,
            underlay_baked: false,
            held: None,
        })
    }
}

/// A YUV buffer a frame shows, under `layers` of its own window and `above`
/// draws over that window.
#[derive(Clone)]
pub struct Video {
    pub buffer: PlaneBuffer,
    pub layers: u32,
    pub above: u32,
}

#[derive(Clone)]
pub struct Observed {
    pub cover: Cover,
    pub videos: Vec<Video>,
}

impl Observed {
    /// The arrangement without the guards of its buffers, as a view keeps
    /// it for deniald's probe, which judges only their shapes. A guard kept
    /// here would hold the client's buffer past the frame that showed it:
    /// while direct frames bypass the composer, until the next composed
    /// one, and the client stalls for a buffer to draw into (#400).
    fn unheld(&self) -> Self {
        let unheld = |buffer: &PlaneBuffer| PlaneBuffer {
            guard: None,
            ..buffer.clone()
        };
        Self {
            cover: match &self.cover {
                Cover::Buffer {
                    buffer,
                    above,
                    overlay,
                    overlay_extra,
                    strip,
                    cover_layer,
                    cover_over_material,
                    underlay,
                    glass,
                    reads,
                    cursor,
                    held,
                } => Cover::Buffer {
                    buffer: unheld(buffer),
                    above: *above,
                    overlay: *overlay,
                    overlay_extra: *overlay_extra,
                    strip: *strip,
                    cover_layer: *cover_layer,
                    cover_over_material: *cover_over_material,
                    underlay: *underlay,
                    glass: *glass,
                    reads: *reads,
                    cursor: *cursor,
                    held: *held,
                },
                other => other.clone(),
            },
            videos: self
                .videos
                .iter()
                .map(|video| Video {
                    buffer: unheld(&video.buffer),
                    ..video.clone()
                })
                .collect(),
        }
    }

    /// Same arrangement, whatever buffers it holds. Of what lies above,
    /// only whether anything does counts: the shell's draw count changes
    /// with every animation.
    fn same(&self, other: &Self, allow_overlay: bool) -> bool {
        self.same_cover(other, allow_overlay) && self.same_videos(other, PlaneBuffer::same_shape)
    }

    /// Nothing new to log: the same arrangement, except that its videos may
    /// have moved. A sliding or dragged video moves in every frame.
    fn reads_the_same(&self, other: &Self, allow_overlay: bool) -> bool {
        self.same_cover(other, allow_overlay) && self.same_videos(other, PlaneBuffer::same_kind)
    }

    fn same_videos(&self, other: &Self, same: fn(&PlaneBuffer, &PlaneBuffer) -> bool) -> bool {
        self.videos.len() == other.videos.len()
            && self.videos.iter().zip(&other.videos).all(|(a, b)| {
                same(&a.buffer, &b.buffer)
                    && (a.layers > 0, a.above > 0) == (b.layers > 0, b.above > 0)
            })
    }

    fn same_cover(&self, other: &Self, allow_overlay: bool) -> bool {
        match (&self.cover, &other.cover) {
            (Cover::Absent, Cover::Absent) => true,
            (Cover::Refused(a), Cover::Refused(b)) => a == b,
            (
                Cover::UnderlayPending {
                    underlay_key: a,
                    overlay: ao,
                },
                Cover::UnderlayPending {
                    underlay_key: b,
                    overlay: bo,
                },
            ) => a == b && ao == bo,
            (
                Cover::Buffer {
                    buffer: a,
                    overlay: a_overlay,
                    overlay_extra: a_overlay_extra,
                    strip: a_strip,
                    cover_layer: a_cover_layer,
                    cover_over_material: a_cover_over_material,
                    underlay: a_underlay,
                    glass: a_glass,
                    cursor: a_cursor,
                    ..
                },
                Cover::Buffer {
                    buffer: b,
                    overlay: b_overlay,
                    overlay_extra: b_overlay_extra,
                    strip: b_strip,
                    cover_layer: b_cover_layer,
                    cover_over_material: b_cover_over_material,
                    underlay: b_underlay,
                    glass: b_glass,
                    cursor: b_cursor,
                    ..
                },
            ) => {
                if a_underlay.is_some() || b_underlay.is_some() {
                    // Underlay primary + full-screen transparent overlay never
                    // resizes planes when glass appears or disappears above a
                    // static wallpaper, so keep stability across glass transitions.
                    a_underlay == b_underlay
                        && a.same_shape(b)
                        && a_cursor == b_cursor
                        && a_overlay == b_overlay
                        && a_overlay_extra == b_overlay_extra
                } else if allow_overlay {
                    // When hardware overlay planes are allowed (including glass
                    // on a transparent overlay), any change in the overlay
                    // bands must break stability so an animating overlay
                    // composes instead of resizing a live hardware plane.
                    a.same_shape(b)
                        && a_strip == b_strip
                        && a_cover_layer == b_cover_layer
                        && a_cover_over_material == b_cover_over_material
                        && (*a_glass > 0, a_cursor) == (*b_glass > 0, b_cursor)
                        && a_overlay == b_overlay
                        && a_overlay_extra == b_overlay_extra
                } else {
                    // Without hardware overlays, anything above the cover
                    // composes, so a moving overlay only matters when it
                    // appears or disappears.
                    a.same_shape(b)
                        && a_cover_layer == b_cover_layer
                        && a_cover_over_material == b_cover_over_material
                        && (
                            a_overlay.is_some()
                                || a_overlay_extra.is_some()
                                || a_strip.is_some()
                                || *a_glass > 0,
                            a_cursor,
                        ) == (
                            b_overlay.is_some()
                                || b_overlay_extra.is_some()
                                || b_strip.is_some()
                                || *b_glass > 0,
                            b_cursor,
                        )
                }
            }
            _ => false,
        }
    }
}

impl std::fmt::Display for Observed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.cover {
            Cover::Absent => write!(f, "no cover")?,
            Cover::Refused(why) => write!(f, "cover refused: {why}")?,
            Cover::UnderlayPending {
                underlay_key,
                overlay: [l, t, r, b],
            } => write!(
                f,
                "underlay pending (key={underlay_key:#x}) overlay [{l},{t} {r},{b}]"
            )?,
            Cover::Buffer {
                buffer,
                above,
                overlay,
                overlay_extra,
                strip,
                underlay,
                glass,
                cursor,
                ..
            } => {
                if let Some((split, key)) = underlay {
                    write!(
                        f,
                        "underlay (step={split}, key={key:#x}) {buffer}, {above} draws and {glass} glass above{}",
                        if *cursor { ", cursor above" } else { "" }
                    )?;
                } else {
                    write!(
                        f,
                        "cover {buffer}{}{}, {above} draws and {glass} glass above{}",
                        if buffer.unscaled() { "" } else { " scaled" },
                        if strip.is_some() { " +strip" } else { "" },
                        if *cursor { ", cursor above" } else { "" }
                    )?;
                }
                if let Some([l, t, r, b]) = overlay {
                    write!(f, " within [{l},{t} {r},{b}]")?;
                }
                if let Some([l, t, r, b]) = overlay_extra {
                    write!(f, " + [{l},{t} {r},{b}]")?;
                }
            }
        }
        for video in &self.videos {
            write!(
                f,
                "; video {} under {} app layers and {} draws",
                video.buffer, video.layers, video.above
            )?;
        }
        Ok(())
    }
}

struct View {
    view_id: i64,
    serial: u64,
    observed: Observed,
    /// When the arrangement last changed.
    since: Instant,
    /// The arrangement deniald's `TEST_ONLY` accepted, by serial.
    accepted: u64,
    /// Bare cover shape (no overlay) that `TEST_ONLY` already accepted for this
    /// view, allowing an active direct+overlay frame to drop its overlay
    /// straight back to direct primary scanout without a composed bounce.
    accepted_bare: Option<RefusedShape>,
    /// True when the most recently published frame on this view went direct.
    was_direct: bool,
    /// The key of the overlay the composer last drew for a direct frame,
    /// while nothing else was drawn or lost since.
    overlay: Option<u64>,
    /// Tracks when a full-screen static material underlay candidate first
    /// appeared unchanged, so it only upgrades over a wallpaper underlay once
    /// stationary (never interrupting active drags).
    mat_underlay_steady: Option<(u64, Instant)>,
    /// Tracks consecutive frames with the same leading wallpaper/scrim prefix
    /// key so animating full-screen scrims do not churn or spam underlay logs.
    wp_underlay_steady: Option<(u64, u32)>,
}

/// Why direct frames wait: [`Block`] bits.
static BLOCKED: AtomicU8 = AtomicU8::new(0);
/// Direct frames are off for the session (`TEST_ONLY` refusing them in a row).
static DISABLED: AtomicBool = AtomicBool::new(false);

fn direct_mode() -> bool {
    denial_core::environment::planes() == denial_core::environment::Planes::On
}

/// deniald's `TEST_ONLY` accepted `view_id`'s arrangement `serial`.
pub fn accept(view_id: i64, serial: u64) {
    if let Some(view) = views().iter_mut().find(|view| view.view_id == view_id) {
        view.accepted = serial;
        if view.serial == serial
            && let Cover::Buffer {
                buffer,
                overlay: None,
                strip: None,
                underlay: None,
                glass: 0,
                cursor: false,
                ..
            } = &view.observed.cover
        {
            view.accepted_bare = Some(refused_shape(buffer));
        }
    }
}

/// `view_id`'s output was rebuilt or woke: its arrangements compose until
/// the new output's probe accepts one, and its output buffers keep no overlay.
pub fn forget(view_id: i64) {
    if let Some(view) = views().iter_mut().find(|view| view.view_id == view_id) {
        view.accepted = 0;
        view.accepted_bare = None;
        view.was_direct = false;
        view.overlay = None;
        view.mat_underlay_steady = None;
        view.wp_underlay_steady = None;
    }
}

/// What wants composed frames for a while.
#[derive(Clone, Copy, Debug)]
pub enum Block {
    /// A Wayland capture waits or just ran, or an output wakes: they read or
    /// commit the output buffer.
    Output = 1,
    /// Denial's screenshot waits for its frame.
    Screenshot = 2,
    /// An output rotation draws its layers over every composed frame.
    Rotation = 4,
}

/// While any `reason` is `blocked`, every frame is composed.
pub fn block(reason: Block, blocked: bool) {
    if blocked {
        BLOCKED.fetch_or(reason as u8, Ordering::Relaxed);
    } else {
        BLOCKED.fetch_and(!(reason as u8), Ordering::Relaxed);
    }
}

/// The composer drew `view_id`'s overlay holding `key` (None: a key it
/// cannot tell).
pub(crate) fn overlay_drawn(view_id: i64, key: Option<u64>) {
    if let Some(view) = views().iter_mut().find(|view| view.view_id == view_id) {
        view.overlay = key;
    }
}

/// `view_id`'s output buffers hold no overlay a frame may keep: the
/// composer drew a whole frame, or a frame was lost, or deniald does not
/// show the overlay a frame would keep.
pub fn overlay_lost(view_id: i64) {
    if let Some(view) = views().iter_mut().find(|view| view.view_id == view_id) {
        view.overlay = None;
    }
}

/// Views whose output buffers each have a transparent overlay buffer.
static TRANSPARENT: Mutex<Vec<i64>> = Mutex::new(Vec::new());
/// Views whose outputs avoid hardware overlay planes (e.g. drivers where
/// enabling or disabling an overlay stalls all CRTCs).
static OVERLAY_DISABLED: Mutex<Vec<i64>> = Mutex::new(Vec::new());
/// Maximum simultaneous hardware overlay planes available per view (1..=MAX_OVERLAY_BANDS).
static OVERLAY_PLANE_LIMITS: Mutex<Vec<(i64, usize)>> = Mutex::new(Vec::new());
/// Dedicated primary-plane underlay DMA-BUF registered per view once lazily
/// allocated by KMS and imported into Stagecraft.
static UNDERLAYS: Mutex<Vec<(i64, Dmabuf)>> = Mutex::new(Vec::new());

/// Whether `view_id`'s output buffers each have a transparent overlay
/// buffer the composer can draw into.
pub fn transparent(view_id: i64, has: bool) {
    let mut views = crate::lock(&TRANSPARENT);
    views.retain(|&view| view != view_id);
    if has {
        views.push(view_id);
    }
    info!(view = view_id, transparent = has, "planes: overlay buffers");
}

pub fn is_transparent(view_id: i64) -> bool {
    crate::lock(&TRANSPARENT).contains(&view_id)
}

/// Whether `view_id` may combine a primary direct-scanout buffer with a
/// hardware overlay plane. Defaults to true when unset.
pub fn allow_overlay(view_id: i64, allow: bool) {
    let mut disabled = crate::lock(&OVERLAY_DISABLED);
    disabled.retain(|&view| view != view_id);
    if !allow {
        disabled.push(view_id);
    }
    info!(view = view_id, overlay = allow, "planes: overlay planes");
}

pub fn is_overlay_allowed(view_id: i64) -> bool {
    !crate::lock(&OVERLAY_DISABLED).contains(&view_id)
}

/// Sets the maximum number of simultaneous hardware overlay planes `view_id`
/// may use (`0..=MAX_OVERLAY_BANDS`). Defaults to 1 until reported by KMS.
pub fn set_max_overlay_planes(view_id: i64, limit: usize) {
    let clamped = limit.min(MAX_OVERLAY_BANDS);
    let mut limits = crate::lock(&OVERLAY_PLANE_LIMITS);
    if let Some((_, entry)) = limits.iter_mut().find(|(v, _)| *v == view_id) {
        if *entry == clamped {
            return;
        }
        *entry = clamped;
    } else {
        limits.push((view_id, clamped));
    }
    info!(view = view_id, max_overlay_planes = clamped, "planes: overlay plane limit");
}

pub fn max_overlay_planes(view_id: i64) -> usize {
    crate::lock(&OVERLAY_PLANE_LIMITS)
        .iter()
        .find(|(v, _)| *v == view_id)
        .map_or(1, |&(_, limit)| limit)
}

/// Registers (or clears when `None`) the dedicated primary-plane underlay
/// DMA-BUF for `view_id`.
pub fn set_underlay(view_id: i64, dmabuf: Option<Dmabuf>) {
    let mut underlays = crate::lock(&UNDERLAYS);
    underlays.retain(|(v, _)| *v != view_id);
    if let Some(dmabuf) = dmabuf {
        info!(
            view = view_id,
            size = ?(dmabuf.width(), dmabuf.height()),
            format = ?dmabuf.format(),
            "planes: registered hardware underlay buffer"
        );
        underlays.push((view_id, dmabuf));
    }
}

pub fn clear_underlay(view_id: i64) {
    set_underlay(view_id, None);
}

pub fn underlay_dmabuf(view_id: i64) -> Option<Dmabuf> {
    crate::lock(&UNDERLAYS)
        .iter()
        .find(|(v, _)| *v == view_id)
        .map(|(_, dmabuf)| dmabuf.clone())
}

/// Tracks whether a full-screen static material underlay candidate (`mat_key`)
/// has stayed unchanged for at least `MAT_UNDERLAY_STEADY`.
fn update_mat_underlay_steady(view_id: i64, mat_key: Option<u64>) -> bool {
    let now = Instant::now();
    let mut list = views();
    let Some(view) = list.iter_mut().find(|v| v.view_id == view_id) else {
        return false;
    };
    match (mat_key, view.mat_underlay_steady) {
        (Some(key), Some((prev, since))) if prev == key => {
            now.saturating_duration_since(since) >= MAT_UNDERLAY_STEADY
        }
        (Some(key), _) => {
            view.mat_underlay_steady = Some((key, now));
            false
        }
        (None, _) => {
            view.mat_underlay_steady = None;
            false
        }
    }
}

/// Returns true once `wp_key` has stayed identical for at least two consecutive
/// frames, preventing animating full-screen scrims from churning underlay state.
fn update_wp_underlay_steady(view_id: i64, wp_key: Option<u64>) -> bool {
    let mut list = views();
    let Some(view) = list.iter_mut().find(|v| v.view_id == view_id) else {
        return false;
    };
    match (wp_key, view.wp_underlay_steady) {
        (Some(key), Some((prev, count))) if prev == key => {
            let next = count.saturating_add(1);
            view.wp_underlay_steady = Some((key, next));
            next >= 2
        }
        (Some(key), _) => {
            view.wp_underlay_steady = Some((key, 1));
            false
        }
        (None, _) => {
            view.wp_underlay_steady = None;
            false
        }
    }
}

/// What a buffer shape refused on a plane is known by: its format, size and
/// placement.
type RefusedShape = (Format, (u32, u32), [f32; 4], [i32; 4]);

/// Buffer shapes a direct frame could not show, or whose flip the display
/// refused: they compose for the rest of the session, others still go direct.
static REFUSED: Mutex<Vec<RefusedShape>> = Mutex::new(Vec::new());

fn refused_shape(buffer: &PlaneBuffer) -> RefusedShape {
    (
        buffer.dmabuf.format(),
        (buffer.dmabuf.width(), buffer.dmabuf.height()),
        buffer.source,
        buffer.target,
    )
}

/// Composes every frame whose cover has `buffer`'s shape, for the rest of
/// the session.
pub fn refuse(buffer: &PlaneBuffer, why: &str) {
    let shape = refused_shape(buffer);
    {
        let mut refused = crate::lock(&REFUSED);
        if !refused.contains(&shape) {
            tracing::warn!(why, "planes: {buffer} composes for this session");
            refused.push(shape);
        }
    }
    for view in views().iter_mut() {
        if view.accepted_bare == Some(shape) {
            view.accepted_bare = None;
        }
    }
}

fn is_refused(buffer: &PlaneBuffer) -> bool {
    let shape = refused_shape(buffer);
    crate::lock(&REFUSED).contains(&shape)
}

/// Composes every frame for the rest of the session.
pub fn disable(why: &str) {
    if !DISABLED.swap(true, Ordering::Relaxed) {
        tracing::warn!(why, "planes: direct frames are off for this session");
    }
}

static VIEWS: Mutex<Vec<View>> = Mutex::new(Vec::new());

fn views() -> std::sync::MutexGuard<'static, Vec<View>> {
    crate::lock(&VIEWS)
}

/// What `view_id`'s composed frame showed. The serial moves on only when the
/// arrangement changes; it is logged then, unless only a video moved. The frame goes
/// direct when its arrangement allows it, was accepted and held; it keeps
/// the overlay on screen when that holds its overlay's `key`. The view keeps
/// the arrangement without its guards: only the frame holds the buffer.
#[allow(clippy::too_many_arguments)]
fn publish(
    view_id: i64,
    observed: Observed,
    glass_drawn: Option<[i32; 4]>,
    compute_band_keys: impl FnOnce() -> [Option<u64>; MAX_OVERLAY_BANDS],
    cover: u32,
    transparent: bool,
    allow_overlay: bool,
    output: (u32, u32),
) -> Option<Direct> {
    let refused = match &observed.cover {
        Cover::Buffer { buffer, .. } => is_refused(buffer),
        _ => false,
    };
    let mut views = views();
    let now = Instant::now();
    let view = match views.iter_mut().position(|view| view.view_id == view_id) {
        Some(index) => {
            let view = &mut views[index];
            if !view.observed.same(&observed, allow_overlay) {
                if !view.observed.reads_the_same(&observed, allow_overlay) {
                    info!(view = view_id, "planes: {observed}");
                }
                let bare_direct_keep = view.was_direct
                    && matches!(
                        (&view.observed.cover, &observed.cover),
                        (
                            Cover::Buffer {
                                buffer: prev,
                                overlay: Some(_),
                                underlay: None,
                                ..
                            },
                            Cover::Buffer {
                                buffer: next,
                                overlay: None,
                                strip: None,
                                underlay: None,
                                glass: 0,
                                cursor: false,
                                ..
                            },
                        ) if prev.same_shape(next)
                            && view.accepted_bare == Some(refused_shape(next))
                    );
                let underlay_ready_keep_since = matches!(
                    (&view.observed.cover, &observed.cover),
                    (
                        Cover::UnderlayPending {
                            underlay_key: prev_key,
                            overlay: prev_overlay,
                        },
                        Cover::Buffer {
                            underlay: Some((_, next_key)),
                            overlay: Some(next_overlay),
                            ..
                        },
                    ) if prev_key == next_key && prev_overlay == next_overlay
                );
                view.serial += 1;
                if bare_direct_keep {
                    view.accepted = view.serial;
                } else if !underlay_ready_keep_since {
                    view.since = now;
                }
            }
            view.observed = observed.unheld();
            view
        }
        None => {
            info!(view = view_id, "planes: {observed}");
            views.push(View {
                view_id,
                serial: 1,
                observed: observed.unheld(),
                since: now,
                accepted: 0,
                accepted_bare: None,
                was_direct: false,
                overlay: None,
                mat_underlay_steady: None,
                wp_underlay_steady: None,
            });
            views.last_mut().expect("pushed")
        }
    };
    let direct = (!refused
        && direct_mode()
        && view.accepted == view.serial
        && now.saturating_duration_since(view.since) >= SETTLE
        && BLOCKED.load(Ordering::Relaxed) == 0
        && !DISABLED.load(Ordering::Relaxed))
    .then(|| observed.cover.direct(output, transparent, allow_overlay))
    .flatten();
    view.was_direct = direct.is_some();
    let last_overlay = view.overlay;
    drop(views);
    let direct = direct?;
    let band_keys = if direct.overlay.is_some() {
        compute_band_keys()
    } else {
        [None; MAX_OVERLAY_BANDS]
    };
    let combined = combine_band_keys(direct.overlay_rects(), band_keys);
    let (key, held) = if direct.overlay.is_some() {
        match glass_drawn {
            None => (combined, None),
            Some(drawn) => (
                None,
                (transparent && direct.strip.is_none())
                    .then(|| {
                        on_grid(drawn, output).and_then(|grid| combined.map(|k| (k, grid)))
                    })
                    .flatten(),
            ),
        }
    } else {
        (None, None)
    };
    Some(Direct {
        cover,
        key,
        band_keys,
        kept: direct.overlay.is_some() && key.is_some() && last_overlay == key,
        held,
        ..direct
    })
}

/// True when `view_id` has an accepted, settled direct arrangement that is not
/// yet active (`!was_direct`), signalling a composed `RetainedScene` to fall
/// back to one full frame so the view promotes immediately into direct scanout.
pub(crate) fn direct_ready_to_promote(view_id: i64, output: (u32, u32)) -> bool {
    if !direct_mode() || BLOCKED.load(Ordering::Relaxed) != 0 || DISABLED.load(Ordering::Relaxed) {
        return false;
    }
    let transparent = is_transparent(view_id);
    let allow_overlay = is_overlay_allowed(view_id) && max_overlay_planes(view_id) >= 1;
    let underlay_ready = transparent
        && allow_overlay
        && underlay_dmabuf(view_id)
            .is_some_and(|dmabuf| (dmabuf.width(), dmabuf.height()) == output);
    let now = Instant::now();
    let views = views();
    let Some(view) = views.iter().find(|view| view.view_id == view_id) else {
        return false;
    };
    if view.was_direct || now.saturating_duration_since(view.since) < SETTLE {
        return false;
    }
    if matches!(view.observed.cover, Cover::UnderlayPending { .. }) {
        return underlay_ready;
    }
    if view.accepted == 0 || view.accepted != view.serial {
        return false;
    }
    let Cover::Buffer { buffer, .. } = &view.observed.cover else {
        return false;
    };
    !is_refused(buffer)
        && view
            .observed
            .cover
            .direct(output, transparent, allow_overlay)
            .is_some()
}

/// True when a retained direct-scanout scene captured at `serial` may keep
/// replaying natively without waking Flutter.
pub(crate) fn can_replay_direct(view_id: i64, serial: u64, direct: &Direct) -> bool {
    can_replay_direct_with(
        view_id,
        serial,
        direct,
        direct_mode(),
        BLOCKED.load(Ordering::Relaxed),
        DISABLED.load(Ordering::Relaxed),
    )
}

fn can_replay_direct_with(
    view_id: i64,
    serial: u64,
    direct: &Direct,
    direct_on: bool,
    blocked: u8,
    disabled: bool,
) -> bool {
    if serial == 0
        || !direct_on
        || blocked != 0
        || disabled
        || is_refused(&direct.buffer)
        || is_transparent(view_id) != direct.transparent
        || (direct.overlay.is_some()
            && (!is_overlay_allowed(view_id)
                || max_overlay_planes(view_id) < direct.overlay_count()))
    {
        return false;
    }
    if let Some((split_step, underlay_key)) = direct.underlay {
        if !direct.transparent
            || direct.overlay.is_none()
            || direct.overlay_extra.is_some()
            || direct.strip.is_some()
            || underlay_dmabuf(view_id).as_ref() != Some(&direct.buffer.dmabuf)
        {
            return false;
        }
        return views().iter().any(|view| {
            view.view_id == view_id
                && view.serial == serial
                && view.accepted == serial
                && view.was_direct
                && matches!(
                    &view.observed.cover,
                    Cover::Buffer {
                        buffer,
                        overlay,
                        overlay_extra,
                        strip: None,
                        underlay: Some((obs_split, obs_key)),
                        cursor: false,
                        ..
                    } if *obs_split == split_step
                        && *obs_key == underlay_key
                        && *overlay == direct.overlay
                        && *overlay_extra == direct.overlay_extra
                        && buffer.same_shape(&direct.buffer)
                )
        });
    }
    views().iter().any(|view| {
        view.view_id == view_id
            && view.serial == serial
            && view.accepted == serial
            && view.was_direct
            && matches!(&view.observed.cover, Cover::Buffer { underlay: None, .. })
    })
}

/// Test-only helper that observes, accepts, settles, and publishes an active
/// hardware underlay `Direct` arrangement for `view_id`.
#[cfg(test)]
pub(crate) fn publish_settled_underlay_for_test(
    view_id: i64,
    observed: Observed,
    overlay_key: Option<u64>,
    size: (u32, u32),
) -> Option<Direct> {
    let _ = publish(
        view_id,
        observed.clone(),
        None,
        || [overlay_key, None],
        0,
        true,
        true,
        size,
    );
    let s = serial(view_id);
    accept(view_id, s);
    {
        let mut list = views();
        let view = list
            .iter_mut()
            .find(|v| v.view_id == view_id)
            .expect("view registered");
        view.since = Instant::now() - SETTLE - Duration::from_millis(50);
    }
    publish(
        view_id,
        observed,
        None,
        || [overlay_key, None],
        0,
        true,
        true,
        size,
    )
}

/// True when `view_id`'s on-screen direct overlay buffer already holds `key`.
pub(crate) fn overlay_matches(view_id: i64, key: Option<u64>) -> bool {
    let Some(key) = key else {
        return false;
    };
    views()
        .iter()
        .any(|view| view.view_id == view_id && view.overlay == Some(key))
}

/// Current arrangement serial of `view_id`, or 0 when none was observed yet.
pub fn serial(view_id: i64) -> u64 {
    views()
        .iter()
        .find(|view| view.view_id == view_id)
        .map_or(0, |view| view.serial)
}

/// `view_id`'s arrangement, when it changed since `seen` (0 at first).
pub fn changed(view_id: i64, seen: u64) -> Option<(u64, Observed)> {
    views()
        .iter()
        .find(|view| view.view_id == view_id && view.serial != seen)
        .map(|view| (view.serial, view.observed.clone()))
}

/// `view_id`'s arrangement and when it became steady, when its serial moved
/// past `seen`.
pub fn changed_with_since(view_id: i64, seen: u64) -> Option<(u64, Instant, Observed)> {
    views()
        .iter()
        .find(|view| view.view_id == view_id && view.serial != seen)
        .map(|view| (view.serial, view.since, view.observed.clone()))
}

/// Whether `fourcc` stores YCbCr, which only a conversion shows as RGB.
pub fn yuv(fourcc: Fourcc) -> bool {
    matches!(
        fourcc,
        Fourcc::Nv12
            | Fourcc::Nv21
            | Fourcc::Nv16
            | Fourcc::Nv61
            | Fourcc::P010
            | Fourcc::P012
            | Fourcc::P016
            | Fourcc::Yuv420
            | Fourcc::Yvu420
    )
}

/// Whether `fourcc` carries no alpha channel and is always opaque.
fn fourcc_opaque(fourcc: Fourcc) -> bool {
    matches!(
        fourcc,
        Fourcc::Xrgb8888
            | Fourcc::Xbgr8888
            | Fourcc::Xrgb2101010
            | Fourcc::Xbgr2101010
            | Fourcc::Rgb565
            | Fourcc::Bgr565
    ) || yuv(fourcc)
}

/// Computes the single uncovered edge strip (in Stagecraft bottom-up target
/// coordinates) when a dominant opaque sub-layer `target` (in display/memory
/// top-down coordinates) covers full output width and at least half of output
/// height, anchored to either the top or bottom screen edge.
fn sub_cover_strip(target: [i32; 4], (width, height): (u32, u32)) -> Option<[i32; 4]> {
    let (w, h) = (width as i32, height as i32);
    let [tx0, ty0, tx1, ty1] = target;
    if tx0 != 0 || tx1 != w || ty0 < 0 || ty1 > h || ty0 >= ty1 {
        return None;
    }
    if 2 * i64::from(ty1 - ty0) < i64::from(h) {
        return None;
    }
    if ty0 > 0 && ty1 == h {
        // Bottom-anchored primary [0, ty0, w, h]; uncovered top strip is
        // [0, 0, w, ty0] in display coords = [0, h - ty0, w, h] bottom-up.
        Some([0, h - ty0, w, h])
    } else if ty0 == 0 && ty1 < h {
        // Top-anchored primary [0, 0, w, ty1]; uncovered bottom strip is
        // [0, ty1, w, h] in display coords = [0, 0, w, h - ty1] bottom-up.
        Some([0, 0, w, h - ty1])
    } else {
        None
    }
}

/// One candidate primary-plane buffer extracted from a client before staging.
struct WholeSource {
    dmabuf: Dmabuf,
    corners: Corners,
    /// Image-pixel rectangle this buffer covers within `Source::shown`.
    rect: [f32; 4],
    guard: Option<ExternalBufferGuard>,
    matrix: Matrix,
    /// When taken from a layer of `Client::Merged`, that layer's index in
    /// `merged.layers`; `None` for single-surface clients.
    layer_idx: Option<usize>,
}

/// What a client could put on a plane, taken before the composer resolves
/// it: the image pixels its draw shows (`shown`), the buffer behind all of
/// them (or behind its dominant opaque topmost layer), else why none, and
/// its videos.
pub(crate) struct Source {
    shown: [f32; 4],
    whole: Result<WholeSource, &'static str>,
    /// Buffer, its pixels shown, the image pixels they fill, the layers of
    /// the window above it and its matrix.
    videos: Vec<(Dmabuf, [f32; 4], [f32; 4], u32, Matrix)>,
}

impl Source {
    /// True when `whole` holds an opaque DMA-BUF sub-layer from a layered
    /// client (`Client::Merged`), eligible to scan out directly even when the
    /// surrounding window chrome draws over a backdrop material.
    pub(crate) fn has_sub_cover(&self) -> bool {
        matches!(self.whole, Ok(ref whole) if whole.layer_idx.is_some())
    }
}

/// A surface's YCbCr matrix and range (`SurfaceColor::ycbcr`).
type Matrix = Option<(u32, u32)>;

fn matrix(source: &ExternalTextureSource) -> Matrix {
    source.color().and_then(|color| color.ycbcr)
}

/// Buffer pixels at a rect's upper left, upper right and lower left
/// corners: a turned or mirrored buffer puts them anywhere.
type Corners = [[f32; 2]; 3];

/// The corners of an upright `crop` of buffer pixels.
fn upright_corners(crop: [f32; 4]) -> Corners {
    [[crop[0], crop[1]], [crop[2], crop[1]], [crop[0], crop[3]]]
}

/// A layer's buffer pixels at the corners of `rect` (image pixels), from
/// its quad and texture coordinates; None when the quad is degenerate.
fn layer_corners(
    [left, top, right, bottom]: [f32; 4],
    [upper_left, upper_right, lower_left]: [[f32; 2]; 3],
    rect: [f32; 4],
    (width, height): (u32, u32),
) -> Option<Corners> {
    if right <= left || bottom <= top {
        return None;
    }
    let at = |x: f32, y: f32| {
        let (u, v) = ((x - left) / (right - left), (y - top) / (bottom - top));
        [
            (upper_left[0]
                + u * (upper_right[0] - upper_left[0])
                + v * (lower_left[0] - upper_left[0]))
                * width as f32,
            (upper_left[1]
                + u * (upper_right[1] - upper_left[1])
                + v * (lower_left[1] - upper_left[1]))
                * height as f32,
        ]
    };
    Some([
        at(rect[0], rect[1]),
        at(rect[2], rect[1]),
        at(rect[0], rect[3]),
    ])
}

/// A layer's buffer pixels, when its texture coordinates keep it upright.
fn layer_crop(uv: &[[f32; 2]; 3], (width, height): (u32, u32)) -> Option<[f32; 4]> {
    let [upper_left, upper_right, lower_left] = *uv;
    (upper_left[1] == upper_right[1]
        && upper_left[0] == lower_left[0]
        && upper_right[0] > upper_left[0]
        && lower_left[1] > upper_left[1])
        .then(|| {
            [
                upper_left[0] * width as f32,
                upper_left[1] * height as f32,
                upper_right[0] * width as f32,
                lower_left[1] * height as f32,
            ]
        })
}

pub(crate) fn source(client: &Client) -> Option<Source> {
    match client {
        Client::Missing => None,
        Client::Omitted(sampled) => {
            let (width, height) = sampled.source.pixel_size();
            Some(Source {
                shown: [0.0, 0.0, width as f32, height as f32],
                whole: Err("a buffer the composer cannot read"),
                videos: Vec::new(),
            })
        }
        Client::Converted { placement, .. } => Some(Source {
            shown: placement.source,
            whole: Err("converted by GLES"),
            videos: Vec::new(),
        }),
        Client::Image {
            placement, sampled, ..
        } => {
            let shown = placement.source;
            let (whole, videos) = match &sampled.source {
                ExternalTextureSource::Shm(_) => (Err("shared memory buffer"), Vec::new()),
                ExternalTextureSource::Dmabuf {
                    dmabuf,
                    buffer_guard,
                    ..
                } => {
                    let matrix = matrix(&sampled.source);
                    let videos = if yuv(dmabuf.format().code) {
                        vec![(dmabuf.clone(), shown, shown, 0, matrix)]
                    } else {
                        Vec::new()
                    };
                    let whole = if dmabuf.y_inverted() {
                        Err("buffer stored bottom up")
                    } else {
                        Ok(WholeSource {
                            dmabuf: dmabuf.clone(),
                            corners: upright_corners(shown),
                            rect: shown,
                            guard: buffer_guard.clone(),
                            matrix,
                            layer_idx: None,
                        })
                    };
                    (whole, videos)
                }
            };
            Some(Source {
                shown,
                whole,
                videos,
            })
        }
        Client::Merged {
            placement, merged, ..
        } => {
            let visible: Vec<_> = merged
                .layers
                .iter()
                .enumerate()
                .filter(|(_, layer)| layer.opacity > 0.0 && !layer.sampled.source.shows_nothing())
                .collect();
            let mut videos = Vec::new();
            for (index, &(_, layer)) in visible.iter().enumerate() {
                let ExternalTextureSource::Dmabuf { dmabuf, .. } = &layer.sampled.source else {
                    continue;
                };
                if !yuv(dmabuf.format().code) {
                    continue;
                }
                if let Some(crop) = layer_crop(&layer.uv, (dmabuf.width(), dmabuf.height())) {
                    videos.push((
                        dmabuf.clone(),
                        crop,
                        layer.quad,
                        (visible.len() - index - 1) as u32,
                        matrix(&layer.sampled.source),
                    ));
                }
            }
            let whole = match visible.as_slice() {
                [] => Err("no app layer shows"),
                &[(layer_idx, layer)] => {
                    let [width, height] = [merged.size.0 as f32, merged.size.1 as f32];
                    let fills = layer.quad[0] <= 0.0
                        && layer.quad[1] <= 0.0
                        && layer.quad[2] >= width
                        && layer.quad[3] >= height;
                    match &layer.sampled.source {
                        _ if layer.opacity < 1.0 => Err("app layer with opacity"),
                        _ if !fills => Err("app layer short of its window"),
                        ExternalTextureSource::Shm(_) => Err("shared memory buffer"),
                        ExternalTextureSource::Dmabuf { dmabuf, .. } if dmabuf.y_inverted() => {
                            Err("buffer stored bottom up")
                        }
                        ExternalTextureSource::Dmabuf {
                            dmabuf,
                            buffer_guard,
                            ..
                        } => match layer_corners(
                            layer.quad,
                            layer.uv,
                            placement.source,
                            (dmabuf.width(), dmabuf.height()),
                        ) {
                            Some(corners) => Ok(WholeSource {
                                dmabuf: dmabuf.clone(),
                                corners,
                                rect: placement.source,
                                guard: buffer_guard.clone(),
                                matrix: matrix(&layer.sampled.source),
                                layer_idx: Some(layer_idx),
                            }),
                            None => Err("app layer of no size"),
                        },
                    }
                }
                many => {
                    let default_err = if many.len() == 2 {
                        "two app layers show"
                    } else {
                        "three or more app layers show"
                    };
                    let &(layer_idx, top) = many.last().expect("non-empty visible");
                    let shown = placement.source;
                    let cover_rect = [
                        top.quad[0].max(shown[0]),
                        top.quad[1].max(shown[1]),
                        top.quad[2].min(shown[2]),
                        top.quad[3].min(shown[3]),
                    ];
                    match &top.sampled.source {
                        _ if top.opacity < 1.0 => Err(default_err),
                        _ if cover_rect[2] <= cover_rect[0] || cover_rect[3] <= cover_rect[1] => {
                            Err(default_err)
                        }
                        ExternalTextureSource::Shm(_) => Err(default_err),
                        ExternalTextureSource::Dmabuf { dmabuf, .. }
                            if dmabuf.y_inverted()
                                || !(top.sampled.source.opaque()
                                    || fourcc_opaque(dmabuf.format().code)) =>
                        {
                            Err(default_err)
                        }
                        ExternalTextureSource::Dmabuf {
                            dmabuf,
                            buffer_guard,
                            ..
                        } => match layer_corners(
                            top.quad,
                            top.uv,
                            cover_rect,
                            (dmabuf.width(), dmabuf.height()),
                        ) {
                            Some(corners) => Ok(WholeSource {
                                dmabuf: dmabuf.clone(),
                                corners,
                                rect: cover_rect,
                                guard: buffer_guard.clone(),
                                matrix: matrix(&top.sampled.source),
                                layer_idx: Some(layer_idx),
                            }),
                            None => Err(default_err),
                        },
                    }
                }
            };
            Some(Source {
                shown: placement.source,
                whole,
                videos,
            })
        }
    }
}

/// A buffer filling `rect` (image pixels), `corners` its pixels at the
/// rect's corners, of a client whose draw shows image pixels `shown` at
/// `local` in its frame: the buffer pixels on the output and where they
/// land, clipped to it. The draw and the buffer may each turn or mirror;
/// together they must not, as a plane only crops and scales.
#[allow(clippy::too_many_arguments)]
fn place(
    dmabuf: &Dmabuf,
    matrix: Matrix,
    corners: Corners,
    rect: [f32; 4],
    shown: [f32; 4],
    local: [f32; 4],
    draw: &Draw,
    (width, height): (u32, u32),
) -> Result<PlaneBuffer, &'static str> {
    let (lx, ly) = (
        (local[2] - local[0]) / (shown[2] - shown[0]),
        (local[3] - local[1]) / (shown[3] - shown[1]),
    );
    let target = |x: f32, y: f32| {
        draw.output_point(
            [
                local[0] + (x - shown[0]) * lx,
                local[1] + (y - shown[1]) * ly,
            ],
            (width, height),
        )
    };
    let projected = "client projected";
    let origin = target(rect[0], rect[1]).ok_or(projected)?;
    let across = target(rect[2], rect[1]).ok_or(projected)?;
    let down = target(rect[0], rect[3]).ok_or(projected)?;
    let buffer = buffer_from_target(
        [[origin.0, origin.1], [across.0, across.1], [down.0, down.1]],
        corners,
    )
    .ok_or("client and buffer turned or flipped together")?;
    // Upright on the target: the opposite corner bounds it with `origin`.
    let opposite = (across.0 + down.0 - origin.0, across.1 + down.1 - origin.1);
    let clipped = [
        origin.0.min(opposite.0).max(0.0),
        origin.1.min(opposite.1).max(0.0),
        origin.0.max(opposite.0).min(width as f32),
        origin.1.max(opposite.1).min(height as f32),
    ];
    if clipped[0] >= clipped[2] || clipped[1] >= clipped[3] {
        return Err("client off the output");
    }
    let [left, top] = buffer([clipped[0], clipped[1]]);
    let [right, bottom] = buffer([clipped[2], clipped[3]]);
    Ok(PlaneBuffer {
        dmabuf: dmabuf.clone(),
        guard: None,
        source: [left, top, right, bottom].map(whole_pixel),
        target: clipped.map(|value| value.round() as i32),
        ycbcr: yuv(dmabuf.format().code)
            .then(|| Ycbcr::of((dmabuf.width(), dmabuf.height()), matrix)),
    })
}

/// `edge`, in buffer pixels, on the whole pixel it misses by floating-point
/// error only. A plane counts whole pixels and drops the rest: 2399.99976
/// rows become 2399, scaled up to the 2400 they cover (#564). The error stays
/// under a thousandth of a pixel on an 8K output; the smallest crop a client
/// can ask for is `wl_fixed`'s 1/256.
fn whole_pixel(edge: f32) -> f32 {
    let whole = edge.round();
    if (edge - whole).abs() < 1.0 / 512.0 {
        whole
    } else {
        edge
    }
}

/// The map from target pixels to buffer pixels that takes the target
/// corners `target` to the buffer corners `buffer` (upper left, upper
/// right, lower left of one rect), when it only scales and translates:
/// buffer columns grow with target columns, rows with rows, and the rect
/// lands upright. None when it turns, mirrors, shears or collapses.
fn buffer_from_target(target: Corners, buffer: Corners) -> Option<impl Fn([f32; 2]) -> [f32; 2]> {
    let edge = |corners: Corners, to: usize| {
        [
            corners[to][0] - corners[0][0],
            corners[to][1] - corners[0][1],
        ]
    };
    let (e1, e2) = (edge(target, 1), edge(target, 2));
    let (f1, f2) = (edge(buffer, 1), edge(buffer, 2));
    let det = e1[0] * e2[1] - e2[0] * e1[1];
    if det.abs() < 1e-6 {
        return None;
    }
    // [f1 f2] · [e1 e2]⁻¹
    let m = [
        (f1[0] * e2[1] - f2[0] * e1[1]) / det,
        (f2[0] * e1[0] - f1[0] * e2[0]) / det,
        (f1[1] * e2[1] - f2[1] * e1[1]) / det,
        (f2[1] * e1[0] - f1[1] * e2[0]) / det,
    ];
    // Float turns leave crumbs where a zero belongs.
    let crumb = |value: f32, scale: f32| value.abs() <= scale * 1e-4;
    let axis = |e: [f32; 2]| crumb(e[0].abs().min(e[1].abs()), e[0].abs().max(e[1].abs()));
    let diagonal = m[0].abs() + m[3].abs();
    (m[0] > 0.0
        && m[3] > 0.0
        && crumb(m[1], diagonal)
        && crumb(m[2], diagonal)
        && axis(e1)
        && axis(e2))
    .then(|| {
        let origin = (target[0], buffer[0]);
        move |p: [f32; 2]| {
            [
                origin.1[0] + m[0] * (p[0] - origin.0[0]),
                origin.1[1] + m[3] * (p[1] - origin.0[1]),
            ]
        }
    })
}

/// One staged frame's candidates, in draw order.
#[derive(Default)]
pub(crate) struct Observer {
    /// The topmost client over the whole output: its draw, the glass
    /// records before it, its optional backing strip in target pixels, its
    /// optional layer index for layered clients, whether it draws over a
    /// backdrop material, and its buffer or why none.
    cover: Option<(
        u32,
        u32,
        Option<[i32; 4]>,
        Option<usize>,
        bool,
        Result<PlaneBuffer, &'static str>,
    )>,
    videos: Vec<(u32, PlaneBuffer, u32)>,
}

impl Observer {
    /// A client drawn by `draw`, the frame's draw number `index`, its image
    /// at `local` in the draw's frame (None when turned or projected),
    /// `strip_local` where its optional backing strip lies in the same frame,
    /// `upright` when the image lands on `local` without a turn or mirror
    /// (the draw may still turn it onto the output: `place` checks the
    /// draw and the buffer together). `cover` is `Staged::note_cover`'s
    /// finding for this draw.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn client(
        &mut self,
        source: Source,
        draw: &Draw,
        local: Option<[f32; 4]>,
        strip_local: Option<[f32; 4]>,
        upright: bool,
        over_material: bool,
        cover: Option<Option<&'static str>>,
        index: u32,
        glasses: u32,
        size: (u32, u32),
    ) {
        if let Some(why) = cover {
            let mut strip_target = None;
            let mut cover_layer = None;
            let mut cover_over_material = false;
            let buffer = match (why, &source.whole, local) {
                (Some(why), _, _) => Err(why),
                (None, Err(why), _) => Err(*why),
                (None, Ok(_), None) => Err("client turned or projected"),
                (None, Ok(_), Some(_)) if !upright => Err("client image turned in its draw"),
                (None, Ok(whole), Some(local)) => {
                    cover_layer = whole.layer_idx;
                    let strip_ok = match strip_local {
                        Some(s) => match draw.covered(s, size) {
                            Some(covered) => {
                                strip_target = Some(covered);
                                Ok(())
                            }
                            None => Err("backing strip off target"),
                        },
                        None => Ok(()),
                    };
                    strip_ok.and_then(|()| {
                        let placed = place(
                            &whole.dmabuf,
                            whole.matrix,
                            whole.corners,
                            whole.rect,
                            source.shown,
                            local,
                            draw,
                            size,
                        )?;
                        let whole_rect = [0, 0, size.0 as i32, size.1 as i32];
                        if whole.layer_idx.is_some() && placed.target != whole_rect {
                            let Some(edge_strip) = sub_cover_strip(placed.target, size) else {
                                return Err(if over_material {
                                    "window over a material"
                                } else {
                                    "two app layers show"
                                });
                            };
                            strip_target = Some(match strip_target {
                                Some(existing) => crate::record::pixels_union(existing, edge_strip),
                                None => edge_strip,
                            });
                            cover_over_material = over_material;
                        } else if over_material && strip_target.is_some() {
                            cover_over_material = true;
                        }
                        Ok(PlaneBuffer {
                            guard: whole.guard.clone(),
                            ..placed
                        })
                    })
                }
            };
            self.cover = Some((
                index,
                glasses,
                strip_target,
                cover_layer,
                cover_over_material,
                buffer,
            ));
        }
        let Some(local) = local.filter(|_| upright) else {
            return;
        };
        for (dmabuf, crop, rect, layers, matrix) in source.videos {
            if let Ok(buffer) = place(
                &dmabuf,
                matrix,
                upright_corners(crop),
                rect,
                source.shown,
                local,
                draw,
                size,
            ) {
                self.videos.push((index, buffer, layers));
            }
        }
    }

    /// Publishes the frame's candidates once culling settled which draws
    /// show, and returns the direct frame they allow.
    pub(crate) fn finish(self, staged: &Staged, size: (u32, u32)) -> Option<Direct> {
        let cursor = cursor_index(staged).filter(|&index| !staged.draws[index as usize].hidden());
        let above = |index: u32| {
            let mut count = staged.draws[index as usize + 1..]
                .iter()
                .filter(|draw| !draw.hidden())
                .count() as u32;
            let mut past = false;
            for step in &staged.steps {
                match step {
                    Step::Draws(batch) => {
                        if batch.first + batch.count > index {
                            past = true;
                        }
                    }
                    Step::Material(m) => {
                        if m.window.as_ref().is_some_and(|w| w.draw >= index) {
                            past = true;
                        }
                    }
                    Step::Shapes { first, count: n } if past => {
                        count += staged.shapes[*first as usize..(*first + *n) as usize]
                            .iter()
                            .filter(|s| s.quad != [0.0; 4])
                            .count() as u32;
                    }
                    Step::TexQuads {
                        first, count: n, ..
                    } if past => {
                        count += staged.tex_quads[*first as usize..(*first + *n) as usize]
                            .iter()
                            .filter(|q| q.quad != [0.0; 4])
                            .count() as u32;
                    }
                    _ => {}
                }
            }
            let cursor = cursor.is_some_and(|cursor| cursor > index);
            (count - u32::from(cursor), cursor)
        };
        enum BandKeyMode {
            Client {
                bands: [Option<[i32; 4]>; MAX_OVERLAY_BANDS],
                cover_index: u32,
                strip: Option<[i32; 4]>,
                cover_over_material: bool,
            },
            Underlay {
                split_step: usize,
                overlay: [i32; 4],
            },
        }
        let mut glass_drawn = None;
        let mut band_key_mode = None;
        let transparent = is_transparent(staged.view_id);
        let max_overlays = max_overlay_planes(staged.view_id);
        let allow_overlay = is_overlay_allowed(staged.view_id) && max_overlays >= 1;
        let allow_split = transparent && allow_overlay && max_overlays >= 2;
        let cover_index = self.cover.as_ref().map_or(0, |&(index, _, _, _, _, _)| index);
        let cover = match self.cover {
            None => {
                if allow_overlay
                    && let Some(candidate) = find_underlay_prefix(staged, size, cursor)
                {
                    let whole = [0, 0, size.0 as i32, size.1 as i32];
                    if transparent
                        && let Some(dmabuf) = underlay_dmabuf(staged.view_id)
                        && (dmabuf.width(), dmabuf.height()) == size
                    {
                        band_key_mode = Some(BandKeyMode::Underlay {
                            split_step: candidate.split_step,
                            overlay: whole,
                        });
                        Cover::Buffer {
                            buffer: PlaneBuffer {
                                dmabuf,
                                guard: None,
                                source: [0.0, 0.0, size.0 as f32, size.1 as f32],
                                target: whole,
                                ycbcr: None,
                            },
                            above: candidate.above,
                            overlay: Some(whole),
                            overlay_extra: None,
                            strip: None,
                            cover_layer: None,
                            cover_over_material: false,
                            underlay: Some((candidate.split_step, candidate.underlay_key)),
                            glass: candidate.glass,
                            reads: candidate.reads,
                            cursor: false,
                            held: false,
                        }
                    } else {
                        Cover::UnderlayPending {
                            underlay_key: candidate.underlay_key,
                            overlay: whole,
                        }
                    }
                } else {
                    Cover::Absent
                }
            }
            Some((_, _, _, _, _, Err(why))) => Cover::Refused(why),
            Some((index, glasses, strip, cover_layer, cover_over_material, Ok(buffer))) => {
                let (above, has_cursor) = above(index);
                // The materials above the cover: where they draw, and where
                // their frosts read. Exclude the cover's own window material
                // when `cover_over_material` is active (drawn scissored to `strip`).
                let output = [0, 0, size.0 as i32, size.1 as i32];
                let mut glass = 0;
                let (mut drawn, mut reads) = (None, [0; 4]);
                for step in &staged.steps {
                    let Step::Material(material) = step else {
                        continue;
                    };
                    if material.record < glasses
                        || material.window.as_ref().is_some_and(|w| w.draw == index)
                    {
                        continue;
                    }
                    glass += 1;
                    let bounds = staged.outputs[material.record as usize];
                    drawn = Some(
                        drawn.map_or(bounds, |drawn| crate::record::pixels_union(drawn, bounds)),
                    );
                    if material.frozen.is_none() {
                        reads = crate::record::pixels_union(reads, material.plan.region);
                    }
                }
                let reads = crate::record::pixels_intersect(reads, output);
                let (overlay, overlay_extra) =
                    overlay_bands(staged, index, cursor, drawn, strip, size, allow_split);
                glass_drawn = drawn.filter(|_| glass > 0);
                band_key_mode = overlay.map(|b0| BandKeyMode::Client {
                    bands: [Some(b0), overlay_extra],
                    cover_index: index,
                    strip,
                    cover_over_material,
                });
                Cover::Buffer {
                    held: buffer.guard.is_some(),
                    buffer,
                    above,
                    overlay,
                    overlay_extra,
                    strip,
                    cover_layer,
                    cover_over_material,
                    underlay: None,
                    glass,
                    reads,
                    cursor: has_cursor,
                }
            }
        };
        let videos = self
            .videos
            .into_iter()
            .map(|(index, buffer, layers)| Video {
                buffer,
                layers,
                above: above(index).0,
            })
            .collect();
        publish(
            staged.view_id,
            Observed { cover, videos },
            glass_drawn,
            || match band_key_mode {
                None => [None; MAX_OVERLAY_BANDS],
                Some(BandKeyMode::Client {
                    bands,
                    cover_index,
                    strip,
                    cover_over_material,
                }) => compute_direct_band_keys(
                    staged,
                    cover_index,
                    strip,
                    cover_over_material,
                    bands,
                    transparent,
                    size,
                ),
                Some(BandKeyMode::Underlay {
                    split_step,
                    overlay,
                }) => [
                    overlay_key_from_step(staged, split_step, overlay, size),
                    None,
                ],
            },
            cover_index,
            transparent,
            allow_overlay,
            size,
        )
    }
}

/// Combines per-band keys into one whole-overlay key for `kept` tracking.
pub(crate) fn combine_band_keys(
    bands: [Option<[i32; 4]>; MAX_OVERLAY_BANDS],
    keys: [Option<u64>; MAX_OVERLAY_BANDS],
) -> Option<u64> {
    let mut active = 0usize;
    let mut hasher = crate::record::FastHasher::new();
    for (band, key) in bands.into_iter().zip(keys) {
        let Some(rect) = band else {
            continue;
        };
        let key = key?;
        active += 1;
        crate::record::hash_i32_slice(&rect, &mut hasher);
        hasher.write_u64(key);
    }
    (active > 0).then(|| hasher.finish())
}

/// Computes per-band content keys for a direct frame's active overlay bands.
///
/// Each band hashes only draws/shapes/quads/materials overlapping that band's
/// rectangle, and includes the cover's draw only when the overlay is opaque or
/// an inset `strip` overlaps that band. As a result, a static bottom home pill
/// band stays completely decoupled from a 120 Hz inset client app updating the
/// top backing strip.
pub(crate) fn compute_direct_band_keys(
    staged: &Staged,
    cover: u32,
    strip: Option<[i32; 4]>,
    cover_over_material: bool,
    bands: [Option<[i32; 4]>; MAX_OVERLAY_BANDS],
    transparent: bool,
    size: (u32, u32),
) -> [Option<u64>; MAX_OVERLAY_BANDS] {
    let mut out = [None; MAX_OVERLAY_BANDS];
    let cover_strip = transparent.then_some(strip).flatten().map(|s| (cover, s));
    for (slot, band) in bands.into_iter().enumerate() {
        let Some(rect) = band else {
            continue;
        };
        let strip_overlaps = strip.is_some_and(|s| crate::record::pixels_overlap(s, rect));
        let from = if cover_over_material && strip_overlaps {
            0
        } else if !transparent || strip_overlaps {
            cover
        } else {
            cover + 1
        };
        out[slot] = overlay_key_in_band(staged, from, cover_strip, rect, size);
    }
    out
}

/// What a direct frame's overlay `region` holds when it is drawn from draw
/// `from` up, filtering to items whose target bounds overlap `region`.
pub(crate) fn overlay_key_in_band(
    staged: &Staged,
    from: u32,
    cover_strip: Option<(u32, [i32; 4])>,
    region: [i32; 4],
    size: (u32, u32),
) -> Option<u64> {
    if crate::fast_hasher::hw_aes_enabled() {
        #[cfg(target_arch = "aarch64")]
        {
            #[target_feature(enable = "aes")]
            unsafe fn run_aes(
                staged: &Staged,
                from: u32,
                cover_strip: Option<(u32, [i32; 4])>,
                region: [i32; 4],
                size: (u32, u32),
            ) -> Option<u64> {
                overlay_key_in_band_inner(staged, from, cover_strip, region, size)
            }
            // SAFETY: `hw_aes_enabled()` verified AArch64 `aes`.
            return unsafe { run_aes(staged, from, cover_strip, region, size) };
        }
        #[cfg(target_arch = "x86_64")]
        {
            #[target_feature(enable = "aes,sse4.1")]
            unsafe fn run_aes(
                staged: &Staged,
                from: u32,
                cover_strip: Option<(u32, [i32; 4])>,
                region: [i32; 4],
                size: (u32, u32),
            ) -> Option<u64> {
                overlay_key_in_band_inner(staged, from, cover_strip, region, size)
            }
            // SAFETY: `hw_aes_enabled()` verified x86-64 `aes` + `sse4.1`.
            return unsafe { run_aes(staged, from, cover_strip, region, size) };
        }
    }
    overlay_key_in_band_inner(staged, from, cover_strip, region, size)
}

#[inline(always)]
fn overlay_key_in_band_inner(
    staged: &Staged,
    from: u32,
    cover_strip: Option<(u32, [i32; 4])>,
    region: [i32; 4],
    size: (u32, u32),
) -> Option<u64> {
    let output = [0, 0, size.0 as i32, size.1 as i32];
    let mut key = crate::record::FastHasher::new();
    let mut clip_cache = crate::record::ClipHashCache::default();
    crate::record::hash_i32_slice(&region, &mut key);
    let mut reached = from == 0;
    for step in &staged.steps {
        let batch = match step {
            Step::Draws(batch) => batch,
            Step::Material(material) => {
                if let Some(window) = &material.window
                    && window.draw + 1 >= from
                {
                    reached = true;
                }
                if !reached || material.window.as_ref().is_some_and(|w| w.draw < from) {
                    continue;
                }
                let bounds = staged.outputs[material.record as usize];
                if !crate::record::pixels_overlap(bounds, region) {
                    continue;
                }
                if let Some(window) = &material.window {
                    if let Some((cover_idx, strip_rect)) = cover_strip
                        && window.draw == cover_idx
                    {
                        let layer_region = crate::record::pixels_intersect(region, strip_rect);
                        if !crate::record::pixels_empty(layer_region) {
                            let Some(&(_, regions)) = staged
                                .layer_regions
                                .iter()
                                .find(|&&(draw_idx, _)| draw_idx == window.draw)
                            else {
                                return None;
                            };
                            if regions.count == 0 {
                                return None;
                            }
                            key.write_u8(0x57);
                            if let Some((_, content)) = &material.frozen {
                                key.write_u64(*content);
                            }
                            key.write_u32(material.record);
                            staged.glasses[material.record as usize].hash_into(
                                &staged.clips,
                                &staged.edges,
                                &mut key,
                            );
                            key.write_usize(Arc::as_ptr(&window.look) as usize);
                            key.write_u8(u8::from(window.nearest));
                            staged.draws[window.draw as usize].hash_into_cached(
                                &staged.clips,
                                &staged.edges,
                                &mut key,
                                &mut clip_cache,
                            );
                            for (slot, layer) in
                                regions.items[..regions.count as usize].iter().enumerate()
                            {
                                if !crate::record::pixels_overlap(layer.bounds, layer_region) {
                                    continue;
                                }
                                key.write_u8(slot as u8);
                                key.write_u64(layer.content);
                            }
                        }
                        continue;
                    }
                    return None;
                }
                if let Some((_, content)) = &material.frozen {
                    key.write_u64(*content);
                }
                key.write_u32(material.record);
                staged.glasses[material.record as usize].hash_into(
                    &staged.clips,
                    &staged.edges,
                    &mut key,
                );
                continue;
            }
            Step::Shapes { first, count } if reached => {
                let mut wrote_tag = false;
                for sh in &staged.shapes[*first as usize..(*first + *count) as usize] {
                    if sh.quad == [0.0; 4] {
                        continue;
                    }
                    let (_, bi) = crate::scene_quad_to_target(&staged.output_from_scene, sh.quad);
                    if !crate::record::pixels_overlap(crate::record::pixels_intersect(bi, output), region) {
                        continue;
                    }
                    if !wrote_tag {
                        key.write_u8(0x53);
                        wrote_tag = true;
                    }
                    sh.hash_into_cached(
                        &staged.clips,
                        &staged.grad_stops,
                        &staged.edges,
                        &mut key,
                        &mut clip_cache,
                    );
                }
                continue;
            }
            Step::TexQuads {
                nearest,
                first,
                count,
                content,
                ..
            } if reached => {
                let mut wrote_tag = false;
                for tq in &staged.tex_quads[*first as usize..(*first + *count) as usize] {
                    if tq.quad == [0.0; 4] {
                        continue;
                    }
                    let (_, bi) = crate::scene_quad_to_target(&staged.output_from_scene, tq.quad);
                    if !crate::record::pixels_overlap(crate::record::pixels_intersect(bi, output), region) {
                        continue;
                    }
                    if !wrote_tag {
                        key.write_u8(0x54);
                        key.write_u64(*content);
                        key.write_u8(u8::from(*nearest));
                        wrote_tag = true;
                    }
                    tq.hash_into_cached(&staged.clips, &staged.edges, &mut key, &mut clip_cache);
                }
                continue;
            }
            Step::Shapes { .. } | Step::TexQuads { .. } => continue,
        };
        let end = batch.first + batch.count;
        reached |= end >= from;
        if end <= from {
            continue;
        }
        let mut any_overlap = false;
        for draw in &staged.draws[batch.first.max(from) as usize..end as usize] {
            if !draw.hidden() && crate::record::pixels_overlap(draw.bounds(size), region) {
                any_overlap = true;
                break;
            }
        }
        if !any_overlap {
            continue;
        }
        if batch.layers.is_some() {
            if batch.count != 1 {
                return None;
            }
            let Some(&(_, regions)) = staged
                .layer_regions
                .iter()
                .find(|&&(draw_idx, _)| draw_idx == batch.first)
            else {
                return None;
            };
            if regions.count == 0 {
                return None;
            }
            let layer_region = match cover_strip {
                Some((cover_idx, strip_rect)) if cover_idx == batch.first => {
                    crate::record::pixels_intersect(region, strip_rect)
                }
                _ => region,
            };
            if crate::record::pixels_empty(layer_region) {
                continue;
            }
            key.write_u8(0x4C);
            key.write_usize(Arc::as_ptr(&batch.look) as usize);
            key.write_u8(u8::from(batch.nearest));
            staged.draws[batch.first as usize].hash_into_cached(
                &staged.clips,
                &staged.edges,
                &mut key,
                &mut clip_cache,
            );
            for (slot, layer) in regions.items[..regions.count as usize].iter().enumerate() {
                if !crate::record::pixels_overlap(layer.bounds, layer_region) {
                    continue;
                }
                key.write_u8(slot as u8);
                key.write_u64(layer.content);
            }
            continue;
        }
        key.write_u64(batch.content);
        key.write_usize(Arc::as_ptr(&batch.look) as usize);
        key.write_u8(u8::from(batch.nearest));
        for draw in &staged.draws[batch.first.max(from) as usize..end as usize] {
            if draw.hidden() || !crate::record::pixels_overlap(draw.bounds(size), region) {
                continue;
            }
            draw.hash_into_cached(&staged.clips, &staged.edges, &mut key, &mut clip_cache);
        }
    }
    Some(key.finish())
}

fn cursor_index(staged: &Staged) -> Option<u32> {
    staged
        .client_draws
        .iter()
        .find(|(texture, _)| *texture == crate::cursor::WINDOW as i64)
        .map(|&(_, index)| index)
}

/// Splits `rects` (non-empty, clamped to `size`) into one or two disjoint
/// grid-aligned hardware overlay bands. Splitting into two bands is chosen
/// when `allow_split` is true, the single union exceeds 25% of the output,
/// and a strictly separated vertical or horizontal cut reduces total overlay
/// pixels by at least 40% (for example, mobile status bar + bottom home pill
/// cuts 100% down to ~3.8%).
fn split_overlay_rects(
    rects: &[[i32; 4]],
    strip: Option<[i32; 4]>,
    size: (u32, u32),
    allow_split: bool,
) -> (Option<[i32; 4]>, Option<[i32; 4]>) {
    if rects.is_empty() {
        return (None, None);
    }
    let union_all = rects
        .iter()
        .copied()
        .reduce(crate::record::pixels_union)
        .expect("non-empty rects");
    let Some(union_grid) = on_grid(union_all, size) else {
        return (None, None);
    };
    let area = |[l, t, r, b]: [i32; 4]| -> i64 {
        i64::from((r - l).max(0)) * i64::from((b - t).max(0))
    };
    let u_area = area(union_grid);
    let out_area = i64::from(size.0) * i64::from(size.1);
    if !allow_split || rects.len() < 2 || u_area * 4 < out_area {
        return (Some(union_grid), None);
    }
    let mut best: Option<([i32; 4], [i32; 4], i64)> = None;
    let mut sorted = rects.to_vec();
    let mut suffix = vec![[0i32; 4]; rects.len()];
    for axis in [1usize, 0usize] {
        sorted.sort_by_key(|r| (r[axis], r[axis + 2]));
        suffix[sorted.len() - 1] = sorted[sorted.len() - 1];
        for i in (0..sorted.len() - 1).rev() {
            suffix[i] = crate::record::pixels_union(sorted[i], suffix[i + 1]);
        }
        let mut prefix = sorted[0];
        for cut in 1..sorted.len() {
            if cut > 1 {
                prefix = crate::record::pixels_union(prefix, sorted[cut - 1]);
            }
            let right = suffix[cut];
            if prefix[axis + 2] > right[axis] {
                continue;
            }
            let (Some(a), Some(b)) = (on_grid(prefix, size), on_grid(right, size)) else {
                continue;
            };
            if crate::record::pixels_overlap(a, b) {
                continue;
            }
            if let Some(s) = strip
                && !crate::record::pixels_contain(a, s)
                && !crate::record::pixels_contain(b, s)
            {
                continue;
            }
            let combined = area(a) + area(b);
            if best.is_none_or(|(_, _, prev)| combined < prev) {
                best = Some((a, b, combined));
            }
        }
    }
    if let Some((a, b, combined)) = best
        && combined * 100 <= u_area * 60
    {
        // Canonical band order: higher y1 (top of screen in bottom-up target
        // coords) first, tie-breaking by lower x0 (leftmost first).
        let (first, second) = if (a[3], -a[0]) >= (b[3], -b[0]) {
            (a, b)
        } else {
            (b, a)
        };
        return (Some(first), Some(second));
    }
    (Some(union_grid), None)
}

/// Where the draws above draw `index` (the cursor's left out) and `glass`
/// change pixels: one or two disjoint grid-aligned overlay bands within the
/// output. `(None, None)` when nothing does.
fn overlay_bands(
    staged: &Staged,
    index: u32,
    cursor: Option<u32>,
    glass: Option<[i32; 4]>,
    strip: Option<[i32; 4]>,
    size: (u32, u32),
    allow_split: bool,
) -> (Option<[i32; 4]>, Option<[i32; 4]>) {
    let output = [0, 0, size.0 as i32, size.1 as i32];
    let mut rects = Vec::new();
    let mut include = |rect: [i32; 4]| {
        let bounds = crate::record::pixels_intersect(rect, output);
        if !crate::record::pixels_empty(bounds) {
            rects.push(bounds);
        }
    };
    if let Some(strip) = strip {
        include(strip);
    }
    if let Some(glass) = glass {
        include(glass);
    }
    for (at, draw) in staged.draws.iter().enumerate().skip(index as usize + 1) {
        if !draw.hidden() && Some(at as u32) != cursor {
            include(draw.bounds(size));
        }
    }
    let mut above_index = false;
    for step in &staged.steps {
        match step {
            Step::Draws(batch) => {
                if batch.first + batch.count > index {
                    above_index = true;
                }
            }
            Step::Material(m) => {
                if m.window.as_ref().is_some_and(|w| w.draw >= index) {
                    above_index = true;
                }
            }
            Step::Shapes { first, count } if above_index => {
                for sh in &staged.shapes[*first as usize..(*first + *count) as usize] {
                    if sh.quad != [0.0; 4] {
                        include(crate::scene_quad_to_target(&staged.output_from_scene, sh.quad).1);
                    }
                }
            }
            Step::TexQuads { first, count, .. } if above_index => {
                for tq in &staged.tex_quads[*first as usize..(*first + *count) as usize] {
                    if tq.quad != [0.0; 4] {
                        include(crate::scene_quad_to_target(&staged.output_from_scene, tq.quad).1);
                    }
                }
            }
            _ => {}
        }
    }
    split_overlay_rects(&rects, strip, size, allow_split)
}

/// Output pixels `region` rounded out to `OVERLAY_GRID`, within the output;
/// None when that is empty.
fn on_grid([l, t, r, b]: [i32; 4], size: (u32, u32)) -> Option<[i32; 4]> {
    let output = [0, 0, size.0 as i32, size.1 as i32];
    let down = |value: i32| value.div_euclid(OVERLAY_GRID) * OVERLAY_GRID;
    let up = |value: i32| (value + OVERLAY_GRID - 1).div_euclid(OVERLAY_GRID) * OVERLAY_GRID;
    Some(crate::record::pixels_intersect(
        [down(l), down(t), up(r), up(b)],
        output,
    ))
    .filter(|region| !crate::record::pixels_empty(*region))
}

fn covers_whole(rect: [i32; 4], size: (u32, u32)) -> bool {
    rect[0] <= 0 && rect[1] <= 0 && rect[2] >= size.0 as i32 && rect[3] >= size.1 as i32
}

/// Splits a leading `Step::Shapes` or `Step::TexQuads` when it begins with
/// full-screen background items followed by smaller foreground items in the
/// same step, exposing a clean step boundary for static underlay detection.
pub(crate) fn split_leading_fullscreen_steps(staged: &mut Staged, size: (u32, u32)) {
    let mut idx = 0usize;
    while idx < staged.steps.len() {
        match &staged.steps[idx] {
            Step::Shapes { first, count } => {
                let first = *first;
                let count = *count;
                let mut fs_end = 0u32;
                let mut any_fs = false;
                let mut saw_non_fs = false;
                for offset in 0..count {
                    let sh = &staged.shapes[(first + offset) as usize];
                    if sh.quad == [0.0; 4] {
                        if !saw_non_fs {
                            fs_end = offset + 1;
                        }
                        continue;
                    }
                    let (_, bi) = crate::scene_quad_to_target(&staged.output_from_scene, sh.quad);
                    if covers_whole(bi, size) {
                        any_fs = true;
                        fs_end = offset + 1;
                    } else {
                        saw_non_fs = true;
                        break;
                    }
                }
                if saw_non_fs {
                    if any_fs && fs_end > 0 && fs_end < count {
                        staged.steps[idx] = Step::Shapes {
                            first,
                            count: fs_end,
                        };
                        staged.steps.insert(
                            idx + 1,
                            Step::Shapes {
                                first: first + fs_end,
                                count: count - fs_end,
                            },
                        );
                    }
                    break;
                }
                idx += 1;
            }
            Step::TexQuads {
                image,
                nearest,
                first,
                count,
                content,
            } => {
                let first = *first;
                let count = *count;
                let mut fs_end = 0u32;
                let mut any_fs = false;
                let mut saw_non_fs = false;
                for offset in 0..count {
                    let tq = &staged.tex_quads[(first + offset) as usize];
                    if tq.quad == [0.0; 4] {
                        if !saw_non_fs {
                            fs_end = offset + 1;
                        }
                        continue;
                    }
                    let (_, bi) = crate::scene_quad_to_target(&staged.output_from_scene, tq.quad);
                    if covers_whole(bi, size) {
                        any_fs = true;
                        fs_end = offset + 1;
                    } else {
                        saw_non_fs = true;
                        break;
                    }
                }
                if saw_non_fs {
                    if any_fs && fs_end > 0 && fs_end < count {
                        let image = Arc::clone(image);
                        let nearest = *nearest;
                        let content = *content;
                        staged.steps[idx] = Step::TexQuads {
                            image: Arc::clone(&image),
                            nearest,
                            first,
                            count: fs_end,
                            content,
                        };
                        staged.steps.insert(
                            idx + 1,
                            Step::TexQuads {
                                image,
                                nearest,
                                first: first + fs_end,
                                count: count - fs_end,
                                content,
                            },
                        );
                    }
                    break;
                }
                idx += 1;
            }
            Step::Draws(batch)
                if batch.image.impeller_written && batch.layers.is_none() =>
            {
                let all_fs = (batch.first..batch.first + batch.count).all(|di| {
                    let draw = &staged.draws[di as usize];
                    draw.hidden() || covers_whole(draw.bounds(size), size)
                });
                if !all_fs {
                    break;
                }
                idx += 1;
            }
            _ => break,
        }
    }
}

struct UnderlayCandidate {
    split_step: usize,
    underlay_key: u64,
    above: u32,
    glass: u32,
    reads: [i32; 4],
}

fn hash_frost_plan(plan: &crate::record::FrostPlan, key: &mut crate::record::FastHasher) {
    let words = [
        plan.region[0] as u32,
        plan.region[1] as u32,
        plan.region[2] as u32,
        plan.region[3] as u32,
        plan.halvings,
        plan.sigma[0].to_bits(),
        plan.sigma[1].to_bits(),
        plan.radius[0].to_bits(),
        plan.radius[1].to_bits(),
    ];
    crate::record::hash_u32_slice(&words, key);
}

/// Deterministic content hash of `staged.steps[0..end_step]`, returning `None`
/// if any step in the prefix is not self-contained (for example a Wayland
/// client surface, a merged multi-layer window, or a window glass material).
fn hash_steps_prefix(staged: &Staged, end_step: usize, size: (u32, u32)) -> Option<u64> {
    if crate::fast_hasher::hw_aes_enabled() {
        #[cfg(target_arch = "aarch64")]
        {
            #[target_feature(enable = "aes")]
            unsafe fn run_aes(staged: &Staged, end_step: usize, size: (u32, u32)) -> Option<u64> {
                hash_steps_prefix_inner(staged, end_step, size)
            }
            // SAFETY: `hw_aes_enabled()` verified AArch64 `aes`.
            return unsafe { run_aes(staged, end_step, size) };
        }
        #[cfg(target_arch = "x86_64")]
        {
            #[target_feature(enable = "aes,sse4.1")]
            unsafe fn run_aes(staged: &Staged, end_step: usize, size: (u32, u32)) -> Option<u64> {
                hash_steps_prefix_inner(staged, end_step, size)
            }
            // SAFETY: `hw_aes_enabled()` verified x86-64 `aes` + `sse4.1`.
            return unsafe { run_aes(staged, end_step, size) };
        }
    }
    hash_steps_prefix_inner(staged, end_step, size)
}

#[inline(always)]
fn hash_steps_prefix_inner(staged: &Staged, end_step: usize, size: (u32, u32)) -> Option<u64> {
    if end_step == 0 || end_step > staged.steps.len() {
        return None;
    }
    let mut key = crate::record::FastHasher::new();
    let mut clip_cache = crate::record::ClipHashCache::default();
    key.write_u64(u64::from(size.0) | (u64::from(size.1) << 32));
    key.write_usize(end_step);
    crate::record::hash_f32_slice(&staged.output_from_scene.0, &mut key);
    crate::record::hash_f32_4_slice(&staged.direct_ndc, &mut key);
    for step in &staged.steps[..end_step] {
        match step {
            Step::Shapes { first, count } => {
                key.write_u8(0x53);
                for sh in &staged.shapes[*first as usize..(*first + *count) as usize] {
                    if sh.quad == [0.0; 4] {
                        continue;
                    }
                    sh.hash_into_cached(
                        &staged.clips,
                        &staged.grad_stops,
                        &staged.edges,
                        &mut key,
                        &mut clip_cache,
                    );
                }
            }
            Step::TexQuads {
                nearest,
                first,
                count,
                content,
                ..
            } => {
                key.write_u8(0x54);
                key.write_u64(*content);
                key.write_u8(u8::from(*nearest));
                for tq in &staged.tex_quads[*first as usize..(*first + *count) as usize] {
                    if tq.quad == [0.0; 4] {
                        continue;
                    }
                    tq.hash_into_cached(&staged.clips, &staged.edges, &mut key, &mut clip_cache);
                }
            }
            Step::Draws(batch) => {
                if !batch.image.impeller_written || batch.layers.is_some() {
                    return None;
                }
                key.write_u8(0x44);
                key.write_u64(batch.content);
                key.write_usize(Arc::as_ptr(&batch.look) as usize);
                key.write_u8(u8::from(batch.nearest));
                for draw in &staged.draws[batch.first as usize..(batch.first + batch.count) as usize]
                {
                    if draw.hidden() {
                        continue;
                    }
                    draw.hash_into_cached(&staged.clips, &staged.edges, &mut key, &mut clip_cache);
                }
            }
            Step::Material(material) => {
                if material.window.is_some() {
                    return None;
                }
                key.write_u8(0x4D);
                if let Some((_, content)) = &material.frozen {
                    key.write_u8(1);
                    key.write_u64(*content);
                } else {
                    key.write_u8(0);
                    hash_frost_plan(&material.plan, &mut key);
                }
                staged.glasses[material.record as usize].hash_into(
                    &staged.clips,
                    &staged.edges,
                    &mut key,
                );
            }
        }
    }
    Some(key.finish())
}

/// Content key for everything drawn in `staged.steps[split_step..]` overlapping
/// `region`. Used for `kept` detection on hardware underlay frames.
pub(crate) fn overlay_key_from_step(
    staged: &Staged,
    split_step: usize,
    region: [i32; 4],
    size: (u32, u32),
) -> Option<u64> {
    if crate::fast_hasher::hw_aes_enabled() {
        #[cfg(target_arch = "aarch64")]
        {
            #[target_feature(enable = "aes")]
            unsafe fn run_aes(
                staged: &Staged,
                split_step: usize,
                region: [i32; 4],
                size: (u32, u32),
            ) -> Option<u64> {
                overlay_key_from_step_inner(staged, split_step, region, size)
            }
            // SAFETY: `hw_aes_enabled()` verified AArch64 `aes`.
            return unsafe { run_aes(staged, split_step, region, size) };
        }
        #[cfg(target_arch = "x86_64")]
        {
            #[target_feature(enable = "aes,sse4.1")]
            unsafe fn run_aes(
                staged: &Staged,
                split_step: usize,
                region: [i32; 4],
                size: (u32, u32),
            ) -> Option<u64> {
                overlay_key_from_step_inner(staged, split_step, region, size)
            }
            // SAFETY: `hw_aes_enabled()` verified x86-64 `aes` + `sse4.1`.
            return unsafe { run_aes(staged, split_step, region, size) };
        }
    }
    overlay_key_from_step_inner(staged, split_step, region, size)
}

#[inline(always)]
fn overlay_key_from_step_inner(
    staged: &Staged,
    split_step: usize,
    region: [i32; 4],
    size: (u32, u32),
) -> Option<u64> {
    let output = [0, 0, size.0 as i32, size.1 as i32];
    let mut key = crate::record::FastHasher::new();
    let mut clip_cache = crate::record::ClipHashCache::default();
    key.write_usize(split_step);
    crate::record::hash_i32_slice(&region, &mut key);
    for step in staged.steps.get(split_step..)? {
        match step {
            Step::Material(material) => {
                let bounds = staged.outputs[material.record as usize];
                if !crate::record::pixels_overlap(bounds, region) {
                    continue;
                }
                if material.window.is_some() {
                    return None;
                }
                key.write_u8(0x4D);
                if let Some((_, content)) = &material.frozen {
                    key.write_u64(*content);
                } else {
                    hash_frost_plan(&material.plan, &mut key);
                }
                key.write_u32(material.record);
                staged.glasses[material.record as usize].hash_into(
                    &staged.clips,
                    &staged.edges,
                    &mut key,
                );
            }
            Step::Shapes { first, count } => {
                let mut wrote_tag = false;
                for sh in &staged.shapes[*first as usize..(*first + *count) as usize] {
                    if sh.quad == [0.0; 4] {
                        continue;
                    }
                    let (_, bi) = crate::scene_quad_to_target(&staged.output_from_scene, sh.quad);
                    if !crate::record::pixels_overlap(
                        crate::record::pixels_intersect(bi, output),
                        region,
                    ) {
                        continue;
                    }
                    if !wrote_tag {
                        key.write_u8(0x53);
                        wrote_tag = true;
                    }
                    sh.hash_into_cached(
                        &staged.clips,
                        &staged.grad_stops,
                        &staged.edges,
                        &mut key,
                        &mut clip_cache,
                    );
                }
            }
            Step::TexQuads {
                nearest,
                first,
                count,
                content,
                ..
            } => {
                let mut wrote_tag = false;
                for tq in &staged.tex_quads[*first as usize..(*first + *count) as usize] {
                    if tq.quad == [0.0; 4] {
                        continue;
                    }
                    let (_, bi) = crate::scene_quad_to_target(&staged.output_from_scene, tq.quad);
                    if !crate::record::pixels_overlap(
                        crate::record::pixels_intersect(bi, output),
                        region,
                    ) {
                        continue;
                    }
                    if !wrote_tag {
                        key.write_u8(0x54);
                        key.write_u64(*content);
                        key.write_u8(u8::from(*nearest));
                        wrote_tag = true;
                    }
                    tq.hash_into_cached(&staged.clips, &staged.edges, &mut key, &mut clip_cache);
                }
            }
            Step::Draws(batch) => {
                let end = batch.first + batch.count;
                let mut any_overlap = false;
                for draw in &staged.draws[batch.first as usize..end as usize] {
                    if !draw.hidden() && crate::record::pixels_overlap(draw.bounds(size), region) {
                        any_overlap = true;
                        break;
                    }
                }
                if !any_overlap {
                    continue;
                }
                if batch.layers.is_some() {
                    return None;
                }
                key.write_u8(0x44);
                key.write_u64(batch.content);
                key.write_usize(Arc::as_ptr(&batch.look) as usize);
                key.write_u8(u8::from(batch.nearest));
                for draw in &staged.draws[batch.first as usize..end as usize] {
                    if draw.hidden() || !crate::record::pixels_overlap(draw.bounds(size), region) {
                        continue;
                    }
                    draw.hash_into_cached(&staged.clips, &staged.edges, &mut key, &mut clip_cache);
                }
            }
        }
    }
    Some(key.finish())
}

/// Detects a heavy static full-screen background prefix (such as a wallpaper
/// stack or a settled full-screen frosted drawer/shade sheet) suitable for
/// parking on a dedicated KMS primary underlay plane while `steps[split_step..]`
/// renders onto the transparent overlay plane.
fn find_underlay_prefix(
    staged: &Staged,
    size: (u32, u32),
    cursor: Option<u32>,
) -> Option<UnderlayCandidate> {
    if staged.steps.len() < 2 {
        return None;
    }
    // Candidate 1: leading full-screen wallpaper/background steps (TexQuads,
    // full-screen scrim Shapes, or full-screen impeller_written slices), with
    // at least one heavy texture/slice step.
    let mut wp_end = 0usize;
    let mut wp_heavy = false;
    for (idx, step) in staged.steps.iter().enumerate() {
        let (all_fs, heavy) = match step {
            Step::Shapes { first, count } => {
                let all_fs = staged.shapes[*first as usize..(*first + *count) as usize]
                    .iter()
                    .all(|sh| {
                        sh.quad == [0.0; 4]
                            || covers_whole(
                                crate::scene_quad_to_target(&staged.output_from_scene, sh.quad).1,
                                size,
                            )
                    });
                (all_fs, false)
            }
            Step::TexQuads { first, count, .. } => {
                let mut any = false;
                let mut all_fs = true;
                for tq in &staged.tex_quads[*first as usize..(*first + *count) as usize] {
                    if tq.quad == [0.0; 4] {
                        continue;
                    }
                    any = true;
                    if !covers_whole(
                        crate::scene_quad_to_target(&staged.output_from_scene, tq.quad).1,
                        size,
                    ) {
                        all_fs = false;
                        break;
                    }
                }
                (all_fs, any)
            }
            Step::Draws(batch) if batch.image.impeller_written && batch.layers.is_none() => {
                let mut any = false;
                let mut all_fs = true;
                for draw in &staged.draws[batch.first as usize..(batch.first + batch.count) as usize]
                {
                    if draw.hidden() {
                        continue;
                    }
                    any = true;
                    if !covers_whole(draw.bounds(size), size) {
                        all_fs = false;
                        break;
                    }
                }
                (all_fs, any)
            }
            _ => (false, false),
        };
        if !all_fs {
            break;
        }
        wp_heavy |= heavy;
        wp_end = idx + 1;
    }
    let wp_prefix = (wp_heavy && wp_end > 0 && wp_end < staged.steps.len())
        .then(|| hash_steps_prefix(staged, wp_end, size).map(|key| (wp_end, key)))
        .flatten();

    // Candidate 2: topmost full-screen non-anchor, non-window material (such as
    // a fully open frosted app drawer or notification shade) with at least one
    // foreground step above it and no Wayland client draws below it.
    let mat_prefix = staged
        .steps
        .iter()
        .enumerate()
        .rev()
        .find_map(|(idx, step)| {
            if idx + 1 >= staged.steps.len() {
                return None;
            }
            let Step::Material(material) = step else {
                return None;
            };
            if material.window.is_some()
                || staged.glasses[material.record as usize].is_anchor()
                || !covers_whole(staged.outputs[material.record as usize], size)
            {
                return None;
            }
            hash_steps_prefix(staged, idx + 1, size).map(|key| (idx + 1, key))
        });

    let wp_steady = update_wp_underlay_steady(staged.view_id, wp_prefix.map(|(_, k)| k));
    let mat_steady = update_mat_underlay_steady(staged.view_id, mat_prefix.map(|(_, k)| k));
    let (split_step, underlay_key) = match (wp_prefix.filter(|_| wp_steady), mat_prefix) {
        (_, Some(mp)) if mat_steady => mp,
        (Some(wp), _) => wp,
        (None, _) => return None,
    };

    // Inspect everything above `split_step`: software cursor disqualifies
    // underlay (same as client covers); count visible foreground draws/materials.
    let output = [0, 0, size.0 as i32, size.1 as i32];
    let mut above = 0u32;
    let mut glass = 0u32;
    let mut reads = [0i32; 4];
    for step in &staged.steps[split_step..] {
        match step {
            Step::Draws(batch) => {
                for di in batch.first..batch.first + batch.count {
                    if staged.draws[di as usize].hidden() {
                        continue;
                    }
                    if cursor == Some(di) {
                        return None;
                    }
                    above += 1;
                }
            }
            Step::Shapes { first, count } => {
                above += staged.shapes[*first as usize..(*first + *count) as usize]
                    .iter()
                    .filter(|s| s.quad != [0.0; 4])
                    .count() as u32;
            }
            Step::TexQuads { first, count, .. } => {
                above += staged.tex_quads[*first as usize..(*first + *count) as usize]
                    .iter()
                    .filter(|q| q.quad != [0.0; 4])
                    .count() as u32;
            }
            Step::Material(material) => {
                if staged.glasses[material.record as usize].is_anchor() {
                    continue;
                }
                glass += 1;
                if material.frozen.is_none() {
                    reads = crate::record::pixels_union(reads, material.plan.region);
                }
            }
        }
    }
    if above == 0 && glass == 0 {
        return None;
    }
    let reads = crate::record::pixels_intersect(reads, output);
    Some(UnderlayCandidate {
        split_step,
        underlay_key,
        above,
        glass,
        reads,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ycbcr_follows_the_surface_else_guesses_from_the_size() {
        let named = |coefficients, range| Ycbcr::of((720, 1280), Some((coefficients, range)));
        assert_eq!(named(4, 1).encoding, Encoding::Bt601);
        assert!(named(4, 1).full_range);
        assert_eq!(named(2, 2).encoding, Encoding::Bt709);
        assert!(!named(2, 2).full_range);
        assert_eq!(named(6, 2).encoding, Encoding::Bt2020);
        // The video wallpaper names nothing: HD, so BT.709, limited range.
        let hd = Ycbcr::of((720, 1280), None);
        assert_eq!((hd.encoding, hd.full_range), (Encoding::Bt709, false));
        let sd = Ycbcr::of((640, 480), None);
        assert_eq!(sd.encoding, Encoding::Bt601);
        // A matrix planes cannot take falls back to the guess, as the
        // composer's does.
        assert_eq!(named(5, 2).encoding, Encoding::Bt709);
    }

    #[test]
    fn a_video_source_lands_on_the_nearest_even_pixels() {
        // The video wallpaper's crop of its 720x1280 buffer.
        assert_eq!(
            even_source([70.47266, 0.0, 649.51953, 1280.0], (720, 1280)),
            Some([70.0, 0.0, 650.0, 1280.0])
        );
        assert_eq!(
            even_source([0.0, 0.0, 721.0, 1281.0], (721, 1281)),
            Some([0.0, 0.0, 720.0, 1280.0])
        );
        assert_eq!(even_source([3.2, 0.0, 4.4, 8.0], (720, 1280)), None);
    }

    #[test]
    fn a_source_edge_drops_float_error_but_keeps_a_crop() {
        // A 3392x2400 game over a 3392x2400 output at 160%: one step of an
        // f32 short, which cost a row.
        assert_eq!(whole_pixel(2399.999_8), 2400.0);
        assert_eq!(whole_pixel(3392.000_2), 3392.0);
        assert_eq!(whole_pixel(-0.000_1), 0.0);
        // A 24.8 fixed-point crop, and one a layout made.
        assert_eq!(whole_pixel(2400.0 - 1.0 / 256.0), 2400.0 - 1.0 / 256.0);
        assert_eq!(whole_pixel(1.0 / 256.0), 1.0 / 256.0);
        assert_eq!(whole_pixel(2399.646_5), 2399.646_5);
        assert_eq!(whole_pixel(70.47266), 70.47266);
    }

    #[test]
    fn a_pre_turned_buffer_on_a_turned_output_crops_and_scales() {
        // Endfield on the RedMagic: a 2688x1216 window drawn a quarter turn
        // onto the 1216x2688 panel, its game buffer 1080x2386, turned the
        // same way by the transform hint. Window upper left, upper right and
        // lower left on the panel:
        let target = [[1216.0, 0.0], [1216.0, 2688.0], [0.0, 0.0]];
        let buffer = [[1080.0, 0.0], [1080.0, 2386.0], [0.0, 0.0]];
        let map = buffer_from_target(target, buffer).expect("upright together");
        assert_eq!(map([0.0, 0.0]), [0.0, 0.0]);
        assert_eq!(map([1216.0, 2688.0]), [1080.0, 2386.0]);
        // Turned the other way, the buffer would need the plane to turn it.
        let against = [[0.0, 2386.0], [0.0, 0.0], [1080.0, 2386.0]];
        assert!(buffer_from_target(target, against).is_none());
        // Mirrored, likewise.
        let mirrored = [[1080.0, 2386.0], [1080.0, 0.0], [0.0, 2386.0]];
        assert!(buffer_from_target(target, mirrored).is_none());
        // Upright both, scaled: a 1080p game in a 1440p window.
        let upright = buffer_from_target(
            [[0.0, 0.0], [2560.0, 0.0], [0.0, 1440.0]],
            [[0.0, 0.0], [1920.0, 0.0], [0.0, 1080.0]],
        )
        .expect("upright");
        assert_eq!(upright([1280.0, 720.0]), [960.0, 540.0]);
    }

    #[test]
    fn layer_corners_follow_turned_texture_coordinates() {
        // A buffer turned a quarter in its layer: texture x runs down the
        // quad, texture y left to right.
        let quad = [0.0, 0.0, 2688.0, 1216.0];
        let uv = [[1.0, 0.0], [1.0, 1.0], [0.0, 0.0]];
        assert_eq!(
            layer_corners(quad, uv, quad, (1080, 2386)),
            Some([[1080.0, 0.0], [1080.0, 2386.0], [0.0, 0.0]])
        );
        assert_eq!(
            layer_corners(quad, uv, [1344.0, 0.0, 2688.0, 608.0], (1080, 2386)),
            Some([[1080.0, 1193.0], [1080.0, 2386.0], [540.0, 1193.0]])
        );
        assert_eq!(
            layer_corners([0.0, 0.0, 0.0, 1.0], uv, quad, (1080, 2386)),
            None
        );
    }

    #[test]
    fn a_forgotten_view_waits_for_its_next_acceptance() {
        let view_id = 0x464f_5247_4554;
        views().push(View {
            view_id,
            serial: 7,
            observed: Observed {
                cover: Cover::Absent,
                videos: Vec::new(),
            },
            since: Instant::now(),
            accepted: 7,
            accepted_bare: None,
            was_direct: true,
            overlay: Some(1),
            mat_underlay_steady: None,
            wp_underlay_steady: None,
        });
        forget(view_id);
        let views = views();
        let view = views
            .iter()
            .find(|view| view.view_id == view_id)
            .expect("view kept");
        assert_eq!((view.accepted, view.overlay, view.was_direct), (0, None, false));
    }

    /// A client's buffer, held as a frame holds it, and what tells when the
    /// last hold let go.
    fn held_buffer(
        size: u32,
    ) -> (
        PlaneBuffer,
        std::sync::Weak<crate::client_buffer::ShmPixelStorage>,
    ) {
        use smithay::backend::allocator::dmabuf::DmabufFlags;
        let mut builder = Dmabuf::builder(
            (size as i32, size as i32),
            Fourcc::Xrgb8888,
            Modifier::Linear,
            DmabufFlags::empty(),
        );
        // Identity only: nothing reads or scans out this buffer.
        let fd: std::os::fd::OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
        assert!(builder.add_plane(fd, 0, size * 4));
        let frame =
            crate::ShmTextureFrame::new_owned(size, size, 1, vec![0; (size * size * 4) as usize])
                .expect("SHM frame");
        let alive = Arc::downgrade(&frame.rgba);
        let buffer = PlaneBuffer {
            dmabuf: builder.build().unwrap(),
            guard: Some(ExternalBufferGuard::OwnedShm { frame }),
            source: [0.0, 0.0, size as f32, size as f32],
            target: [0, 0, size as i32, size as i32],
            ycbcr: None,
        };
        (buffer, alive)
    }

    fn covered_by(buffer: PlaneBuffer) -> Observed {
        Observed {
            cover: Cover::Buffer {
                held: buffer.guard.is_some(),
                buffer,
                above: 0,
                overlay: None,
                overlay_extra: None,
                strip: None,
                cover_layer: None,
                cover_over_material: false,
                underlay: None,
                glass: 0,
                reads: [0; 4],
                cursor: false,
            },
            videos: Vec::new(),
        }
    }

    /// #400: while direct frames bypass the composer, the view's last
    /// arrangement must not hold the buffer a composed frame showed. Three
    /// buffers rotate through the cover; each goes back to the client as
    /// soon as its frame lets go, while the one on screen stays held.
    #[test]
    fn a_view_keeps_its_arrangement_but_not_the_clients_buffer() {
        let view_id = 0x0400_4755_4152;
        let size = 64;
        let mut on_screen: Option<PlaneBuffer> = None;
        let mut replaced: Option<std::sync::Weak<_>> = None;
        for _ in 0..3 {
            let (buffer, alive) = held_buffer(size);
            let _ = publish(
                view_id,
                covered_by(buffer.clone()),
                None,
                || [None; MAX_OVERLAY_BANDS],
                0,
                false,
                true,
                (size, size),
            );
            // The new frame takes the screen; the one it replaces lets go.
            on_screen = Some(buffer);
            if let Some(old) = replaced.replace(alive) {
                assert!(old.upgrade().is_none(), "a replaced buffer is still held");
            }
            assert!(
                replaced.as_ref().unwrap().upgrade().is_some(),
                "the buffer on screen was let go"
            );
        }
        drop(on_screen);
        assert!(
            replaced.unwrap().upgrade().is_none(),
            "the view's arrangement holds the last buffer"
        );
        // The probe still reads the arrangement, and judges it as a held
        // buffer, without its guard.
        let (_, observed) = changed(view_id, 0).expect("arrangement kept");
        let direct = observed
            .cover
            .direct((size, size), false, true)
            .expect("goes direct");
        assert!(direct.buffer.guard.is_none());
    }

    /// A video sliding under a refused cover is a new arrangement for the
    /// probe in every frame, and one line in the log.
    #[test]
    fn a_moving_video_is_judged_again_but_not_logged_again() {
        let (buffer, _) = held_buffer(64);
        let showing = |buffer: PlaneBuffer, above: u32| Observed {
            cover: Cover::Refused("client image has alpha"),
            videos: vec![Video {
                buffer,
                layers: 1,
                above,
            }],
        };
        let resting = showing(buffer.clone(), 0);
        let moved = showing(
            PlaneBuffer {
                source: [8.5, 0.0, 64.0, 64.0],
                target: [0, 0, 55, 64],
                ..buffer.clone()
            },
            0,
        );
        assert!(!resting.same(&moved, false));
        assert!(resting.reads_the_same(&moved, false));
        // Something drawn over it, another video or none is worth a line.
        assert!(!resting.reads_the_same(&showing(buffer, 1), false));
        let (larger, _) = held_buffer(128);
        assert!(!resting.reads_the_same(&showing(larger, 0), false));
        let none = Observed {
            cover: Cover::Refused("client image has alpha"),
            videos: Vec::new(),
        };
        assert!(!resting.reads_the_same(&none, false));
    }

    #[test]
    fn resizing_a_glass_overlay_breaks_stability_when_overlays_are_allowed() {
        let size = 256;
        let (buffer, _) = held_buffer(size);
        let with_glass = |overlay: [i32; 4]| Observed {
            cover: Cover::Buffer {
                held: true,
                buffer: buffer.clone(),
                above: 10,
                overlay: Some(overlay),
                overlay_extra: None,
                strip: None,
                cover_layer: None,
                cover_over_material: false,
                underlay: None,
                glass: 1,
                reads: overlay,
                cursor: false,
            },
            videos: Vec::new(),
        };
        let tall = with_glass([128, 0, 256, 128]);
        let shorter = with_glass([128, 0, 256, 64]);

        // With overlay planes allowed (phones/msm), shrinking the glass overlay
        // must break `same` so sliding animations compose instead of resizing a
        // live hardware overlay plane.
        assert!(!tall.same(&shorter, true));
        // Without overlay planes (amdgpu), any overlay composes, so moving or
        // resizing the overlay does not churn serials until it disappears.
        assert!(tall.same(&shorter, false));
        assert!(tall.cover.direct((size, size), true, false).is_none());
        assert!(tall.cover.direct((size, size), true, true).is_some());
    }

    #[test]
    fn dropping_an_overlay_from_direct_stays_direct_when_bare_cover_was_accepted() {
        let view_id = 0x4449_5245_4354;
        let size = 256;
        let (buffer, _) = held_buffer(size);
        let bare = covered_by(buffer.clone());
        let with_overlay = Observed {
            cover: Cover::Buffer {
                held: true,
                buffer: buffer.clone(),
                above: 2,
                overlay: Some([0, 0, 128, 32]),
                overlay_extra: None,
                strip: None,
                cover_layer: None,
                cover_over_material: false,
                underlay: None,
                glass: 0,
                reads: [0; 4],
                cursor: false,
            },
            videos: Vec::new(),
        };

        // First accept the bare cover and let it settle.
        let _ = publish(
            view_id,
            bare.clone(),
            None,
            || [None; MAX_OVERLAY_BANDS],
            0,
            true,
            true,
            (size, size),
        );
        let bare_serial = serial(view_id);
        accept(view_id, bare_serial);
        // Move to direct+overlay, accept it, and mark it settled + direct.
        let _ = publish(
            view_id,
            with_overlay.clone(),
            None,
            || [None; MAX_OVERLAY_BANDS],
            0,
            true,
            true,
            (size, size),
        );
        let overlay_serial = serial(view_id);
        accept(view_id, overlay_serial);
        {
            let mut list = views();
            let view = list
                .iter_mut()
                .find(|v| v.view_id == view_id)
                .expect("view exists");
            view.since = Instant::now() - SETTLE - Duration::from_millis(50);
            view.was_direct = true;
        }
        // Dropping the overlay returns to the already-accepted bare cover
        // without resetting `since` or needing another `TEST_ONLY`.
        let direct = publish(
            view_id,
            bare,
            None,
            || [None; MAX_OVERLAY_BANDS],
            0,
            true,
            true,
            (size, size),
        );
        if direct_mode() {
            let direct = direct.expect("stays direct when overlay drops");
            assert!(direct.overlay.is_none());
        }
        let list = views();
        let view = list.iter().find(|v| v.view_id == view_id).expect("view exists");
        assert_eq!(view.accepted, view.serial);
        assert!(view.since.elapsed() >= SETTLE);
    }

    #[test]
    fn inset_backing_strip_cover_goes_direct_with_overlay_covering_the_strip() {
        let output = (1220u32, 2712u32);
        let (mut buffer, _) = held_buffer(256);
        // Primary covers [0, 96, 1220, 2712] in display/memory coordinates;
        // backing strip covers [0, 0, 1220, 96] in display/memory coordinates,
        // which is [0, 2616, 1220, 2712] in Stagecraft bottom-up target coords.
        buffer.target = [0, 96, 1220, 2712];
        let strip_target = [0, 2616, 1220, 2712];
        let cover = Cover::Buffer {
            held: true,
            buffer: buffer.clone(),
            above: 4,
            overlay: Some(strip_target),
            overlay_extra: None,
            strip: Some(strip_target),
            cover_layer: None,
            cover_over_material: false,
            underlay: None,
            glass: 0,
            reads: [0; 4],
            cursor: false,
        };
        let direct = cover
            .direct(output, true, true)
            .expect("inset strip cover goes direct when overlay is allowed");
        assert_eq!(direct.buffer.target, [0, 96, 1220, 2712]);
        assert_eq!(direct.overlay, Some(strip_target));
        assert_eq!(direct.strip, Some(strip_target));
        assert_eq!(direct.output_height, 2712);

        // Disabling overlay planes rejects the strip cover cleanly.
        assert!(cover.direct(output, true, false).is_none());

        // An overlay that does not cover the strip is rejected.
        let short_overlay = Cover::Buffer {
            held: true,
            buffer: buffer.clone(),
            above: 1,
            overlay: Some([0, 2648, 1220, 2712]),
            overlay_extra: None,
            strip: Some(strip_target),
            cover_layer: None,
            cover_over_material: false,
            underlay: None,
            glass: 0,
            reads: [0; 4],
            cursor: false,
        };
        assert!(short_overlay.direct(output, true, true).is_none());

        // A gap between the primary body and the backing strip is rejected.
        let mut gapped = buffer;
        gapped.target = [0, 100, 1220, 2712];
        let gapped_cover = Cover::Buffer {
            held: true,
            buffer: gapped,
            above: 1,
            overlay: Some(strip_target),
            overlay_extra: None,
            strip: Some(strip_target),
            cover_layer: None,
            cover_over_material: false,
            underlay: None,
            glass: 0,
            reads: [0; 4],
            cursor: false,
        };
        assert!(gapped_cover.direct(output, true, true).is_none());
    }

    #[test]
    fn disconnected_top_status_bar_and_bottom_pill_split_into_two_bands() {
        let output = (1220u32, 2712u32);
        let strip = [0, 2616, 1220, 2712];
        let clock = [48, 2630, 180, 2690];
        let battery = [1080, 2630, 1180, 2690];
        let pill = [460, 10, 760, 22];
        let rects = [strip, clock, battery, pill];

        // With 2 overlay planes available, splits cleanly into top bar + bottom pill.
        let (b0, b1) = split_overlay_rects(&rects, Some(strip), output, true);
        assert_eq!(b0, Some([0, 2592, 1220, 2712]));
        assert_eq!(b1, Some([448, 0, 768, 32]));
        assert!(!crate::record::pixels_overlap(b0.unwrap(), b1.unwrap()));

        // Without multi-overlay support, falls back to single union.
        let (u0, u1) = split_overlay_rects(&rects, Some(strip), output, false);
        assert_eq!(u0, Some([0, 0, 1220, 2712]));
        assert_eq!(u1, None);
    }

    #[test]
    fn underlay_pending_to_buffer_preserves_settle_and_stays_stable_across_glass() {
        let view_id = 0x554E_4445_524C;
        let size = (256u32, 256u32);
        let whole = [0, 0, 256, 256];
        let (mut buffer, _) = held_buffer(256);
        buffer.guard = None;
        let key = 0xDEAD_BEEF_CAFE_BABEu64;

        let pending = Observed {
            cover: Cover::UnderlayPending {
                underlay_key: key,
                overlay: whole,
            },
            videos: Vec::new(),
        };
        let _ = publish(
            view_id,
            pending,
            None,
            || [None; MAX_OVERLAY_BANDS],
            0,
            false,
            true,
            size,
        );
        // Backdate `since` to simulate settling while pending.
        {
            let mut list = views();
            let view = list
                .iter_mut()
                .find(|v| v.view_id == view_id)
                .expect("view exists");
            view.since = Instant::now() - SETTLE - Duration::from_millis(50);
        }

        let ready_no_glass = Observed {
            cover: Cover::Buffer {
                buffer: buffer.clone(),
                above: 5,
                overlay: Some(whole),
                overlay_extra: None,
                strip: None,
                cover_layer: None,
                cover_over_material: false,
                underlay: Some((2, key)),
                glass: 0,
                reads: [0; 4],
                cursor: false,
                held: false,
            },
            videos: Vec::new(),
        };
        let _ = publish(
            view_id,
            ready_no_glass.clone(),
            None,
            || [Some(0x1111), None],
            0,
            true,
            true,
            size,
        );
        let ready_serial = serial(view_id);
        // Settling time must have been preserved across UnderlayPending -> Buffer.
        {
            let list = views();
            let view = list.iter().find(|v| v.view_id == view_id).expect("view exists");
            assert!(view.since.elapsed() >= SETTLE);
        }
        accept(view_id, ready_serial);

        // Opening full-screen glass over the same static wallpaper underlay
        // must keep `Observed::same` true (no serial bump, no settle reset)
        // and still qualify for `Cover::direct` even with full-screen `reads`.
        let ready_with_glass = Observed {
            cover: Cover::Buffer {
                buffer,
                above: 6,
                overlay: Some(whole),
                overlay_extra: None,
                strip: None,
                cover_layer: None,
                cover_over_material: false,
                underlay: Some((2, key)),
                glass: 1,
                reads: whole,
                cursor: false,
                held: false,
            },
            videos: Vec::new(),
        };
        assert!(ready_no_glass.same(&ready_with_glass, true));
        assert!(ready_with_glass.cover.direct(size, true, true).is_some());
        assert!(ready_with_glass.cover.direct(size, false, true).is_none());
        assert!(ready_with_glass.cover.direct(size, true, false).is_none());
    }

    #[test]
    fn sub_cover_strip_accepts_dominant_top_or_bottom_anchored_primary() {
        let output = (1220u32, 2712u32);
        // Bottom-anchored WebRender page under 250 px top bar -> top strip [0, 2462, 1220, 2712].
        assert_eq!(
            sub_cover_strip([0, 250, 1220, 2712], output),
            Some([0, 2462, 1220, 2712])
        );
        // Top-anchored WebRender page above 180 px bottom bar -> bottom strip [0, 0, 1220, 180].
        assert_eq!(
            sub_cover_strip([0, 0, 1220, 2532], output),
            Some([0, 0, 1220, 180])
        );
        // Inset on both top and bottom cannot be covered by one strip.
        assert_eq!(sub_cover_strip([0, 112, 1220, 2550], output), None);
        // Less than half the output height is rejected.
        assert_eq!(sub_cover_strip([0, 1500, 1220, 2712], output), None);
        // Narrower than full width is rejected.
        assert_eq!(sub_cover_strip([10, 250, 1220, 2712], output), None);
    }

    #[test]
    fn can_replay_direct_underlay_accepts_active_and_rejects_invalid_state() {
        let view_id = 0x554E_4452_504C;
        let size = (257u32, 257u32);
        let whole = [0, 0, 257, 257];
        let (mut buffer, _) = held_buffer(257);
        buffer.guard = None;
        let dmabuf = buffer.dmabuf.clone();
        let key = 0x1234_5678_9ABC_DEF0u64;

        transparent(view_id, true);
        allow_overlay(view_id, true);
        set_max_overlay_planes(view_id, 1);
        set_underlay(view_id, Some(dmabuf.clone()));

        let observed = Observed {
            cover: Cover::Buffer {
                buffer: buffer.clone(),
                above: 3,
                overlay: Some(whole),
                overlay_extra: None,
                strip: None,
                cover_layer: None,
                cover_over_material: false,
                underlay: Some((2, key)),
                glass: 0,
                reads: [0; 4],
                cursor: false,
                held: false,
            },
            videos: Vec::new(),
        };
        let _ = publish(
            view_id,
            observed.clone(),
            None,
            || [Some(0x2222), None],
            0,
            true,
            true,
            size,
        );
        let s = serial(view_id);
        accept(view_id, s);
        {
            let mut list = views();
            let view = list
                .iter_mut()
                .find(|v| v.view_id == view_id)
                .expect("view exists");
            view.since = Instant::now() - SETTLE - Duration::from_millis(50);
        }
        let direct = publish(
            view_id,
            observed,
            None,
            || [Some(0x2222), None],
            0,
            true,
            true,
            size,
        )
        .expect("settled accepted underlay publishes Direct");
        assert_eq!(direct.underlay, Some((2, key)));

        // Active, accepted, settled underlay is eligible for native retained replay.
        assert!(can_replay_direct_with(view_id, s, &direct, true, 0, false));
        assert!(can_replay_direct(view_id, s, &direct));

        // Planes off, blocked (Output/Screenshot/Rotation), or disabled reject replay.
        assert!(!can_replay_direct_with(view_id, s, &direct, false, 0, false));
        assert!(!can_replay_direct_with(
            view_id,
            s,
            &direct,
            true,
            Block::Output as u8,
            false
        ));
        assert!(!can_replay_direct_with(
            view_id,
            s,
            &direct,
            true,
            Block::Screenshot as u8,
            false
        ));
        assert!(!can_replay_direct_with(
            view_id,
            s,
            &direct,
            true,
            Block::Rotation as u8,
            false
        ));
        assert!(!can_replay_direct_with(view_id, s, &direct, true, 0, true));

        // Zero or stale serial rejects replay.
        assert!(!can_replay_direct_with(view_id, 0, &direct, true, 0, false));
        assert!(!can_replay_direct_with(
            view_id,
            s + 1,
            &direct,
            true,
            0,
            false
        ));

        // Mismatched split_step or underlay_key rejects replay.
        let mut wrong_split = direct.clone();
        wrong_split.underlay = Some((3, key));
        assert!(!can_replay_direct_with(
            view_id,
            s,
            &wrong_split,
            true,
            0,
            false
        ));
        let mut wrong_key = direct.clone();
        wrong_key.underlay = Some((2, key ^ 1));
        assert!(!can_replay_direct_with(
            view_id,
            s,
            &wrong_key,
            true,
            0,
            false
        ));

        // Malformed underlay templates (missing overlay, non-transparent, strip, extra band) reject.
        let mut no_overlay = direct.clone();
        no_overlay.overlay = None;
        assert!(!can_replay_direct_with(
            view_id,
            s,
            &no_overlay,
            true,
            0,
            false
        ));
        let mut opaque_overlay = direct.clone();
        opaque_overlay.transparent = false;
        assert!(!can_replay_direct_with(
            view_id,
            s,
            &opaque_overlay,
            true,
            0,
            false
        ));
        let mut with_strip = direct.clone();
        with_strip.strip = Some([0, 0, 257, 32]);
        assert!(!can_replay_direct_with(
            view_id,
            s,
            &with_strip,
            true,
            0,
            false
        ));
        let mut with_extra = direct.clone();
        with_extra.overlay_extra = Some([0, 0, 64, 32]);
        assert!(!can_replay_direct_with(
            view_id,
            s,
            &with_extra,
            true,
            0,
            false
        ));

        // Overlay eligibility / transparency / underlay DMA-BUF changes reject replay.
        allow_overlay(view_id, false);
        assert!(!can_replay_direct_with(view_id, s, &direct, true, 0, false));
        allow_overlay(view_id, true);

        set_max_overlay_planes(view_id, 0);
        assert!(!can_replay_direct_with(view_id, s, &direct, true, 0, false));
        set_max_overlay_planes(view_id, 1);

        transparent(view_id, false);
        assert!(!can_replay_direct_with(view_id, s, &direct, true, 0, false));
        transparent(view_id, true);

        let (other_buffer, _) = held_buffer(257);
        set_underlay(view_id, Some(other_buffer.dmabuf));
        assert!(!can_replay_direct_with(view_id, s, &direct, true, 0, false));
        clear_underlay(view_id);
        assert!(!can_replay_direct_with(view_id, s, &direct, true, 0, false));
        set_underlay(view_id, Some(dmabuf));
        assert!(can_replay_direct_with(view_id, s, &direct, true, 0, false));

        // `forget` clears acceptance and `was_direct`, blocking replay until re-accepted.
        forget(view_id);
        assert!(!can_replay_direct_with(view_id, s, &direct, true, 0, false));
        accept(view_id, s);
        {
            let mut list = views();
            let view = list
                .iter_mut()
                .find(|v| v.view_id == view_id)
                .expect("view exists");
            view.was_direct = true;
        }
        assert!(can_replay_direct_with(view_id, s, &direct, true, 0, false));

        // Refusing the underlay buffer shape rejects replay permanently for the session.
        refuse(&direct.buffer, "underlay test refusal");
        assert!(!can_replay_direct_with(view_id, s, &direct, true, 0, false));
    }

    #[test]
    fn direct_ready_to_promote_wakes_for_underlay_pending_once_buffer_registered() {
        let view_id = 0x554E_4450_524D;
        let size = (259u32, 259u32);
        let whole = [0, 0, 259, 259];
        let key = 0xAABB_CCDD_1122_3344u64;

        transparent(view_id, false);
        allow_overlay(view_id, true);
        set_max_overlay_planes(view_id, 1);
        clear_underlay(view_id);

        let pending = Observed {
            cover: Cover::UnderlayPending {
                underlay_key: key,
                overlay: whole,
            },
            videos: Vec::new(),
        };
        let _ = publish(
            view_id,
            pending,
            None,
            || [None; MAX_OVERLAY_BANDS],
            0,
            false,
            true,
            size,
        );
        {
            let mut list = views();
            let view = list
                .iter_mut()
                .find(|v| v.view_id == view_id)
                .expect("view exists");
            view.since = Instant::now() - SETTLE - Duration::from_millis(50);
        }

        // Not ready before transparent overlay + matching underlay DMA-BUF exist.
        assert!(!direct_ready_to_promote(view_id, size));
        transparent(view_id, true);
        assert!(!direct_ready_to_promote(view_id, size));

        let (wrong_size, _) = held_buffer(128);
        set_underlay(view_id, Some(wrong_size.dmabuf));
        assert!(!direct_ready_to_promote(view_id, size));

        let (matching, _) = held_buffer(259);
        set_underlay(view_id, Some(matching.dmabuf));
        assert!(direct_ready_to_promote(view_id, size));

        allow_overlay(view_id, false);
        assert!(!direct_ready_to_promote(view_id, size));
    }
}
