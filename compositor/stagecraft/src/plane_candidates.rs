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

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::{Duration, Instant};

use smithay::backend::allocator::Buffer as _;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::{Format, Fourcc, Modifier};
use tracing::info;

use crate::client_buffer::ExternalBufferGuard;
use crate::record::Draw;
use crate::{Client, ExternalTextureSource, Staged};

/// How long an arrangement holds before it goes direct.
const SETTLE: Duration = Duration::from_millis(500);
/// Overlay regions round out to this grid, so a handle that moves by a
/// pixel keeps its arrangement.
const OVERLAY_GRID: i32 = 32;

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
        self.dmabuf.format() == other.dmabuf.format()
            && (self.dmabuf.width(), self.dmabuf.height())
                == (other.dmabuf.width(), other.dmabuf.height())
            && self.source == other.source
            && self.target == other.target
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
        )
    }
}

/// The topmost client over the whole output.
#[derive(Clone)]
pub enum Cover {
    /// No client reaches over the whole output.
    Absent,
    /// One does, and why it could not go on a plane.
    Refused(&'static str),
    /// One could, under `above` draws that change pixels (the cursor not
    /// counted) within `overlay` (output pixels, on `OVERLAY_GRID`),
    /// `glass` materials and the cursor when `cursor`.
    Buffer {
        buffer: PlaneBuffer,
        above: u32,
        overlay: Option<[i32; 4]>,
        glass: u32,
        cursor: bool,
    },
}

/// A frame that goes direct: `buffer` on the primary plane, and the output
/// buffer's `overlay` region (output pixels), which the composer draws
/// alone, on an overlay plane.
#[derive(Clone)]
pub struct Direct {
    pub buffer: PlaneBuffer,
    pub overlay: Option<[i32; 4]>,
}

impl std::fmt::Debug for Direct {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Direct({}, overlay {:?})", self.buffer, self.overlay)
    }
}

impl Cover {
    /// The direct frame this cover allows: a buffer exactly the output's
    /// size on it, nothing but flat draws above, no cursor.
    pub fn direct(&self, output: (u32, u32)) -> Option<Direct> {
        let Self::Buffer {
            buffer,
            overlay,
            glass: 0,
            cursor: false,
            ..
        } = self
        else {
            return None;
        };
        let size = (buffer.dmabuf.width(), buffer.dmabuf.height());
        (size == output
            && buffer.guard.is_some()
            && buffer.source == [0.0, 0.0, size.0 as f32, size.1 as f32]
            && buffer.target == [0, 0, size.0 as i32, size.1 as i32])
        .then(|| Direct {
            buffer: buffer.clone(),
            overlay: *overlay,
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
    /// Same arrangement, whatever buffers it holds. Of what lies above,
    /// only whether anything does counts: the shell's draw count changes
    /// with every animation.
    fn same(&self, other: &Self) -> bool {
        let cover = match (&self.cover, &other.cover) {
            (Cover::Absent, Cover::Absent) => true,
            (Cover::Refused(a), Cover::Refused(b)) => a == b,
            (
                Cover::Buffer {
                    buffer: a,
                    overlay: a_overlay,
                    glass: a_glass,
                    cursor: a_cursor,
                    ..
                },
                Cover::Buffer {
                    buffer: b,
                    overlay: b_overlay,
                    glass: b_glass,
                    cursor: b_cursor,
                    ..
                },
            ) => {
                // Under glass the frame composes whatever lies above, so a
                // moving overlay (the volume slider sliding in) is no change.
                a.same_shape(b)
                    && (*a_glass > 0, a_cursor) == (*b_glass > 0, b_cursor)
                    && (*a_glass > 0 || a_overlay == b_overlay)
            }
            _ => false,
        };
        cover
            && self.videos.len() == other.videos.len()
            && self.videos.iter().zip(&other.videos).all(|(a, b)| {
                a.buffer.same_shape(&b.buffer)
                    && (a.layers > 0, a.above > 0) == (b.layers > 0, b.above > 0)
            })
    }
}

impl std::fmt::Display for Observed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.cover {
            Cover::Absent => write!(f, "no cover")?,
            Cover::Refused(why) => write!(f, "cover refused: {why}")?,
            Cover::Buffer {
                buffer,
                above,
                overlay,
                glass,
                cursor,
            } => {
                write!(
                    f,
                    "cover {buffer}{}, {above} draws and {glass} glass above{}",
                    if buffer.unscaled() { "" } else { " scaled" },
                    if *cursor { ", cursor above" } else { "" }
                )?;
                if let Some([l, t, r, b]) = overlay {
                    write!(f, " within [{l},{t} {r},{b}]")?;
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
    }
}

/// What wants composed frames for a while.
#[derive(Clone, Copy, Debug)]
pub enum Block {
    /// A Wayland capture waits, or an output wakes: they read or commit
    /// the output buffer.
    Output = 1,
    /// Denial's screenshot waits for its frame.
    Screenshot = 2,
}

/// While any `reason` is `blocked`, every frame is composed.
pub fn block(reason: Block, blocked: bool) {
    if blocked {
        BLOCKED.fetch_or(reason as u8, Ordering::Relaxed);
    } else {
        BLOCKED.fetch_and(!(reason as u8), Ordering::Relaxed);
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
    let mut refused = REFUSED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !refused.contains(&shape) {
        tracing::warn!(why, "planes: {buffer} composes for this session");
        refused.push(shape);
    }
}

fn is_refused(buffer: &PlaneBuffer) -> bool {
    let shape = refused_shape(buffer);
    REFUSED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains(&shape)
}

/// Composes every frame for the rest of the session.
pub fn disable(why: &str) {
    if !DISABLED.swap(true, Ordering::Relaxed) {
        tracing::warn!(why, "planes: direct frames are off for this session");
    }
}

static VIEWS: Mutex<Vec<View>> = Mutex::new(Vec::new());

fn views() -> std::sync::MutexGuard<'static, Vec<View>> {
    VIEWS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What `view_id`'s composed frame showed. The serial moves on, and the
/// arrangement is logged, only when the arrangement changes. The frame goes
/// direct when its arrangement allows it, was accepted and held.
fn publish(view_id: i64, observed: Observed, output: (u32, u32)) -> Option<Direct> {
    let mut views = views();
    let now = Instant::now();
    let view = match views.iter_mut().position(|view| view.view_id == view_id) {
        Some(index) => {
            let view = &mut views[index];
            if !view.observed.same(&observed) {
                info!(view = view_id, "planes: {observed}");
                view.serial += 1;
                view.since = now;
            }
            view.observed = observed;
            view
        }
        None => {
            info!(view = view_id, "planes: {observed}");
            views.push(View {
                view_id,
                serial: 1,
                observed,
                since: now,
                accepted: 0,
            });
            views.last_mut().expect("pushed")
        }
    };
    (direct_mode()
        && view.accepted == view.serial
        && now.saturating_duration_since(view.since) >= SETTLE
        && BLOCKED.load(Ordering::Relaxed) == 0
        && !DISABLED.load(Ordering::Relaxed))
    .then(|| view.observed.cover.direct(output))
    .flatten()
    .filter(|direct| !is_refused(&direct.buffer))
}

/// `view_id`'s arrangement, when it changed since `seen` (0 at first).
pub fn changed(view_id: i64, seen: u64) -> Option<(u64, Observed)> {
    views()
        .iter()
        .find(|view| view.view_id == view_id && view.serial != seen)
        .map(|view| (view.serial, view.observed.clone()))
}

fn yuv(fourcc: Fourcc) -> bool {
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

/// What a client could put on a plane, taken before the composer resolves
/// it: the image pixels its draw shows (`shown`), the buffer behind all of
/// them, else why none, and its videos.
pub(crate) struct Source {
    shown: [f32; 4],
    whole: Result<(Dmabuf, [f32; 4], Option<ExternalBufferGuard>), &'static str>,
    /// Buffer, its pixels shown, the image pixels they fill and the layers
    /// of the window above it.
    videos: Vec<(Dmabuf, [f32; 4], [f32; 4], u32)>,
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
                    let videos = if yuv(dmabuf.format().code) {
                        vec![(dmabuf.clone(), shown, shown, 0)]
                    } else {
                        Vec::new()
                    };
                    let whole = if placement.strip.is_some() {
                        Err("backing strip")
                    } else if dmabuf.y_inverted() {
                        Err("buffer stored bottom up")
                    } else {
                        Ok((dmabuf.clone(), shown, buffer_guard.clone()))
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
                .filter(|layer| layer.opacity > 0.0 && !layer.sampled.source.shows_nothing())
                .collect();
            let mut videos = Vec::new();
            for (index, layer) in visible.iter().enumerate() {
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
                    ));
                }
            }
            let whole = match visible.as_slice() {
                [] => Err("no app layer shows"),
                [layer] => {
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
                        } => match layer_crop(&layer.uv, (dmabuf.width(), dmabuf.height())) {
                            Some(crop) => Ok((dmabuf.clone(), crop, buffer_guard.clone())),
                            None => Err("app layer turned or flipped"),
                        },
                    }
                }
                [_, _] => Err("two app layers show"),
                _ => Err("three or more app layers show"),
            };
            Some(Source {
                shown: placement.source,
                whole,
                videos,
            })
        }
    }
}

/// `crop` of a buffer filling `rect` (image pixels) of a client whose draw
/// shows image pixels `shown` at `local` in its frame: the buffer pixels on
/// the output and where they land, clipped to it. None when none land.
fn place(
    dmabuf: &Dmabuf,
    crop: [f32; 4],
    rect: [f32; 4],
    shown: [f32; 4],
    local: [f32; 4],
    draw: &Draw,
    (width, height): (u32, u32),
) -> Option<PlaneBuffer> {
    let scale =
        |a: [f32; 4], b: [f32; 4]| ((b[2] - b[0]) / (a[2] - a[0]), (b[3] - b[1]) / (a[3] - a[1]));
    let (lx, ly) = scale(shown, local);
    let in_local = [
        local[0] + (rect[0] - shown[0]) * lx,
        local[1] + (rect[1] - shown[1]) * ly,
        local[0] + (rect[2] - shown[0]) * lx,
        local[1] + (rect[3] - shown[1]) * ly,
    ];
    let target = draw.target_of(in_local, (width, height))?;
    let clipped = [
        target[0].max(0.0),
        target[1].max(0.0),
        target[2].min(width as f32),
        target[3].min(height as f32),
    ];
    if clipped[0] >= clipped[2] || clipped[1] >= clipped[3] {
        return None;
    }
    let (sx, sy) = scale(target, crop);
    Some(PlaneBuffer {
        dmabuf: dmabuf.clone(),
        guard: None,
        source: [
            crop[0] + (clipped[0] - target[0]) * sx,
            crop[1] + (clipped[1] - target[1]) * sy,
            crop[2] - (target[2] - clipped[2]) * sx,
            crop[3] - (target[3] - clipped[3]) * sy,
        ],
        target: clipped.map(|value| value.round() as i32),
    })
}

/// One staged frame's candidates, in draw order.
#[derive(Default)]
pub(crate) struct Observer {
    /// The topmost client over the whole output: its draw, the glass
    /// records before it, and its buffer or why none.
    cover: Option<(u32, u32, Result<PlaneBuffer, &'static str>)>,
    videos: Vec<(u32, PlaneBuffer, u32)>,
}

impl Observer {
    /// A client drawn by `draw`, the frame's draw number `index`, its image
    /// at `local` in the draw's frame (None when turned or projected), shown
    /// upright or not. `cover` is `Staged::note_cover`'s finding for this
    /// draw.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn client(
        &mut self,
        source: Source,
        draw: &Draw,
        local: Option<[f32; 4]>,
        upright: bool,
        cover: Option<Option<&'static str>>,
        index: u32,
        glasses: u32,
        size: (u32, u32),
    ) {
        if let Some(why) = cover {
            let buffer = match (why, &source.whole, local) {
                (Some(why), _, _) => Err(why),
                (None, Err(why), _) => Err(*why),
                (None, Ok(_), None) => Err("client turned or projected"),
                (None, Ok(_), Some(_)) if !upright => Err("client turned or flipped"),
                (None, Ok((dmabuf, crop, guard)), Some(local)) => {
                    place(dmabuf, *crop, source.shown, source.shown, local, draw, size)
                        .map(|buffer| PlaneBuffer {
                            guard: guard.clone(),
                            ..buffer
                        })
                        .ok_or("client off the output")
                }
            };
            self.cover = Some((index, glasses, buffer));
        }
        let Some(local) = local else {
            return;
        };
        for (dmabuf, crop, rect, layers) in source.videos {
            if let Some(buffer) = place(&dmabuf, crop, rect, source.shown, local, draw, size) {
                self.videos.push((index, buffer, layers));
            }
        }
    }

    /// Publishes the frame's candidates once culling settled which draws
    /// show, and returns the direct frame they allow.
    pub(crate) fn finish(self, staged: &Staged, size: (u32, u32)) -> Option<Direct> {
        let cursor = staged
            .client_draws
            .iter()
            .find(|(texture, _)| *texture == crate::cursor::WINDOW as i64)
            .map(|&(_, index)| index)
            .filter(|&index| !staged.draws[index as usize].hidden());
        let above = |index: u32| {
            let count = staged.draws[index as usize + 1..]
                .iter()
                .filter(|draw| !draw.hidden())
                .count() as u32;
            let cursor = cursor.is_some_and(|cursor| cursor > index);
            (count - u32::from(cursor), cursor)
        };
        let cover = match self.cover {
            None => Cover::Absent,
            Some((_, _, Err(why))) => Cover::Refused(why),
            Some((index, glasses, Ok(buffer))) => {
                let (above, cursor) = above(index);
                Cover::Buffer {
                    buffer,
                    above,
                    overlay: overlay(staged, index, cursor_index(staged), size),
                    glass: staged.glasses.len() as u32 - glasses,
                    cursor,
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
        publish(staged.view_id, Observed { cover, videos }, size)
    }
}

fn cursor_index(staged: &Staged) -> Option<u32> {
    staged
        .client_draws
        .iter()
        .find(|(texture, _)| *texture == crate::cursor::WINDOW as i64)
        .map(|&(_, index)| index)
}

/// Where the draws above draw `index` (the cursor's left out) change
/// pixels: output pixels rounded out to `OVERLAY_GRID`, within the output.
/// None when nothing does.
fn overlay(staged: &Staged, index: u32, cursor: Option<u32>, size: (u32, u32)) -> Option<[i32; 4]> {
    let output = [0, 0, size.0 as i32, size.1 as i32];
    let mut region: Option<[i32; 4]> = None;
    for (at, draw) in staged.draws.iter().enumerate().skip(index as usize + 1) {
        if draw.hidden() || Some(at as u32) == cursor {
            continue;
        }
        let bounds = crate::record::pixels_intersect(draw.bounds(size), output);
        if crate::record::pixels_empty(bounds) {
            continue;
        }
        region = Some(region.map_or(bounds, |region| crate::record::pixels_union(region, bounds)));
    }
    let [l, t, r, b] = region?;
    let down = |value: i32| value.div_euclid(OVERLAY_GRID) * OVERLAY_GRID;
    let up = |value: i32| (value + OVERLAY_GRID - 1).div_euclid(OVERLAY_GRID) * OVERLAY_GRID;
    Some(crate::record::pixels_intersect(
        [down(l), down(t), up(r), up(b)],
        output,
    ))
}
