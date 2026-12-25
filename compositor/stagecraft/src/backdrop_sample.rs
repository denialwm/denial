//! Backdrop samples for the shell: what lies behind a shell surface, as a
//! coarse grid of mean colours, for a plugin that picks its ink by what it
//! sits on (`docs/STAGECRAFT.md`, "Backdrop samples").
//!
//! A request names a rectangle of a view in scene pixels, a grid of at most
//! 8x8 cells and how often it wants a sample. On a frame where a request is
//! due and its rectangle reaches the target, the topmost shell content
//! meeting the rectangle (a slice's draw, a direct-drawn shape or textured
//! quad) is taken as the surface that asked. Once the frame is drawn, the
//! steps below that surface are drawn again over the rectangle, glass and
//! all, so the sample is what shows behind the surface; one compute dispatch
//! averages the cells there, and the rectangle is drawn again as the frame
//! shows it. The sample is read once the frame's fence has signalled:
//! nothing waits for the GPU. Nothing is sampled without a request, and a
//! still screen draws no frames, so it samples nothing either.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use denial_flutter_engine::scene::Matrix3;

use super::device::{SampleJob, SamplePass};

/// Requests at most.
pub const MAX_REQUESTS: usize = 16;
/// Columns or rows of one request at most.
pub const MAX_GRID: u8 = 8;
/// Cells one frame's sample buffer holds.
pub(crate) const MAX_FRAME_CELLS: u32 = MAX_REQUESTS as u32 * (MAX_GRID as u32 * MAX_GRID as u32);
/// The shortest interval between two samples of one request.
pub const MIN_INTERVAL: Duration = Duration::from_millis(100);

/// What a shell surface wants sampled.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BackdropSampleRequest {
    /// Chosen by the shell; samples carry it back.
    pub id: u32,
    /// The Flutter view the rectangle lies in. Denial draws the implicit
    /// view alone, and every output's scene is in its physical pixels, so a
    /// request is sampled on the output its rectangle reaches.
    pub view_id: i64,
    /// Scene pixels (the view's physical pixels): left, top, right, bottom.
    pub rect: [f32; 4],
    pub columns: u8,
    pub rows: u8,
    pub interval: Duration,
}

impl BackdropSampleRequest {
    /// Whether the request can be sampled: a rectangle with area, a grid
    /// within `MAX_GRID`.
    pub fn valid(&self) -> bool {
        let [l, t, r, b] = self.rect;
        [l, t, r, b].iter().all(|v| v.is_finite())
            && r > l
            && b > t
            && (1..=MAX_GRID).contains(&self.columns)
            && (1..=MAX_GRID).contains(&self.rows)
    }
}

/// One sample: the request's cells row by row, each the mean linear-light
/// RGB of the backdrop under it and the part of the cell the backdrop
/// covered (0: nothing there, the colour means nothing).
#[derive(Clone, Debug, PartialEq)]
pub struct BackdropSample {
    pub id: u32,
    pub columns: u8,
    pub rows: u8,
    pub cells: Vec<[f32; 4]>,
}

/// What a frame draws, in paint order, as far as a sample needs it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Layer {
    /// Shell content: a slice's draw, a direct-drawn textured quad, or the
    /// direct-drawn shape `shape` of step `step`.
    Shell {
        bounds: [i32; 4],
        step: usize,
        shape: Option<u32>,
    },
    /// Anything else: a client window, glass.
    Other { bounds: [i32; 4] },
}

/// Where a request's backdrop ends: the frame's first `below` steps; with
/// `shapes_end`, the last of them draws only its shapes before that one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Cut {
    pub(super) below: usize,
    pub(super) shapes_end: Option<u32>,
}

struct Tracked {
    request: BackdropSampleRequest,
    due: Instant,
    /// A submission writes its sample.
    pending: bool,
    /// A frame drew past the last sample: the next one is due even on a
    /// still screen.
    stale: bool,
}

/// The shell's requests and the samples it has not taken yet.
#[derive(Default)]
pub(super) struct Sampler {
    tracked: Vec<Tracked>,
    out: Vec<BackdropSample>,
}

impl Sampler {
    /// Replaces the requests. One that keeps its id, view, rectangle and
    /// grid keeps its schedule; a changed or new one is due at once.
    pub(super) fn set(&mut self, requests: &[BackdropSampleRequest], now: Instant) {
        let mut old = std::mem::take(&mut self.tracked);
        for request in requests.iter().filter(|r| r.valid()).take(MAX_REQUESTS) {
            let request = BackdropSampleRequest {
                interval: request.interval.max(MIN_INTERVAL),
                ..*request
            };
            let kept = old
                .iter()
                .position(|t| {
                    t.request.id == request.id
                        && t.request.view_id == request.view_id
                        && t.request.rect == request.rect
                        && t.request.columns == request.columns
                        && t.request.rows == request.rows
                })
                .map(|index| old.swap_remove(index));
            self.tracked.push(match kept {
                Some(tracked) => Tracked { request, ..tracked },
                None => Tracked {
                    request,
                    due: now,
                    pending: false,
                    stale: false,
                },
            });
        }
        self.out
            .retain(|sample| requests.iter().any(|r| r.id == sample.id));
    }

    pub(super) fn is_empty(&self) -> bool {
        self.tracked.is_empty()
    }

    pub(super) fn has_ready(&self) -> bool {
        !self.out.is_empty()
    }

    /// Whether a request whose rectangle reaches a target of `size` through
    /// `output_from_scene` is due.
    pub(super) fn due(&self, now: Instant, output_from_scene: &Matrix3, size: (u32, u32)) -> bool {
        self.tracked
            .iter()
            .any(|t| !t.pending && t.due <= now && reaches(output_from_scene, t.request.rect, size))
    }

    /// The samples a frame records into a `target` of `size`, for the due
    /// requests whose rectangles reach it. `layers` lists what the frame
    /// draws, in paint order; it is called only when such a request is due.
    /// A request on a target the frame cannot read back gets its empty
    /// sample now.
    pub(super) fn jobs(
        &mut self,
        now: Instant,
        output_from_scene: &Matrix3,
        size: (u32, u32),
        readable: bool,
        layers: impl FnOnce() -> Vec<Layer>,
    ) -> Vec<SampleJob> {
        let mut jobs = Vec::new();
        if !self.due(now, output_from_scene, size) {
            self.drawn_past(output_from_scene, size);
            return jobs;
        }
        let layers = layers();
        for tracked in &mut self.tracked {
            let request = tracked.request;
            if tracked.pending || tracked.due > now {
                tracked.stale |= reaches(output_from_scene, request.rect, size);
                continue;
            }
            // Another output's, or none's.
            let Some((rect, area)) = target_rect(output_from_scene, request.rect)
                .and_then(|rect| Some((rect, pixel_area(rect, size)?)))
            else {
                continue;
            };
            tracked.stale = false;
            let cut = backdrop_cut(&layers, rect);
            let job = readable
                .then(|| sample_pass(output_from_scene, &request, size))
                .flatten()
                .map(|pass| SampleJob {
                    id: request.id,
                    below: cut.below,
                    shapes_end: cut.shapes_end,
                    area,
                    pass,
                });
            match job {
                Some(job) => jobs.push(job),
                None => {
                    tracked.due = now + request.interval;
                    self.out.retain(|sample| sample.id != request.id);
                    self.out.push(BackdropSample {
                        id: request.id,
                        columns: request.columns,
                        rows: request.rows,
                        cells: vec![
                            [0.0; 4];
                            usize::from(request.columns) * usize::from(request.rows)
                        ],
                    });
                }
            }
        }
        jobs
    }

    /// A frame into a target of `size` samples nothing: what lies behind the
    /// requests it reaches may have changed since their last samples.
    fn drawn_past(&mut self, output_from_scene: &Matrix3, size: (u32, u32)) {
        for tracked in &mut self.tracked {
            tracked.stale |= reaches(output_from_scene, tracked.request.rect, size);
        }
    }

    /// When a request a frame drew past is due: a still screen draws no
    /// frames, and the last of a motion may come before a request is due
    /// again, so one frame is drawn then to sample what the motion left.
    pub(super) fn catch_up_at(&self) -> Option<Instant> {
        self.tracked
            .iter()
            .filter(|t| t.stale && !t.pending)
            .map(|t| t.due)
            .min()
    }

    /// Whether a frame is wanted now for such a request. Asks once: the
    /// frame samples it, and a frame that never comes asks nothing more.
    pub(super) fn catch_up(&mut self, now: Instant) -> bool {
        let mut wanted = false;
        for tracked in &mut self.tracked {
            if tracked.stale && !tracked.pending && tracked.due <= now {
                tracked.stale = false;
                wanted = true;
            }
        }
        wanted
    }

    /// A submission writes the samples of `ids`.
    pub(super) fn recorded(&mut self, ids: impl Iterator<Item = u32>) {
        for id in ids {
            if let Some(tracked) = self.tracked.iter_mut().find(|t| t.request.id == id) {
                tracked.pending = true;
            }
        }
    }

    /// Samples whose submissions completed. A sample of a request that
    /// changed meanwhile is dropped; the new one is due already.
    pub(super) fn finished(&mut self, samples: impl Iterator<Item = BackdropSample>, now: Instant) {
        for sample in samples {
            let Some(tracked) = self.tracked.iter_mut().find(|t| t.request.id == sample.id) else {
                continue;
            };
            tracked.pending = false;
            if tracked.request.columns != sample.columns || tracked.request.rows != sample.rows {
                continue;
            }
            tracked.due = now + tracked.request.interval;
            self.out.retain(|old| old.id != sample.id);
            self.out.push(sample);
        }
    }

    pub(super) fn take(&mut self) -> Vec<BackdropSample> {
        std::mem::take(&mut self.out)
    }
}

/// Sentinel value in `BackdropFastState::catch_up_ns` when no catch-up frame
/// is scheduled (`Sampler::catch_up_at() == None`).
const NO_CATCH_UP: u64 = u64::MAX;
/// Sentinel value in `BackdropFastState::catch_up_ns` when a catch-up deadline
/// cannot be encoded as an exact nanosecond offset from `epoch` and callers
/// must fall back to locking `State`.
const CATCH_UP_SLOW_PATH: u64 = u64::MAX - 1;

/// Lock-free lookup result for `Sampler::catch_up_at()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FastCatchUp {
    /// Exact cached catch-up deadline (or `None` when no catch-up is active).
    Exact(Option<Instant>),
    /// Deadline could not be represented relative to `epoch`; lock `State`.
    SlowPath,
}

/// Lock-free mirror of `Sampler` and per-frame pending backdrop readbacks.
///
/// Writers always call `sync` while holding Stagecraft's `state` mutex so
/// updates are serialized and published with `Release` ordering; main-thread
/// readers inspect it with `Acquire` ordering and skip locking `state` when
/// nothing is due or pending.
pub(super) struct BackdropFastState {
    epoch: Instant,
    catch_up_ns: AtomicU64,
    samples_pending: AtomicBool,
}

impl Default for BackdropFastState {
    fn default() -> Self {
        Self::new()
    }
}

impl BackdropFastState {
    pub(super) fn new() -> Self {
        Self::with_epoch(Instant::now())
    }

    fn with_epoch(epoch: Instant) -> Self {
        Self {
            epoch,
            catch_up_ns: AtomicU64::new(NO_CATCH_UP),
            samples_pending: AtomicBool::new(false),
        }
    }

    /// Publishes the current sampler and per-frame pending backdrop work.
    /// Must be called while holding Stagecraft's `state` mutex.
    pub(super) fn sync(&self, sampler: &Sampler, frames_have_samples: bool) {
        let encoded_catch_up = match sampler.catch_up_at() {
            None => NO_CATCH_UP,
            Some(deadline) => match deadline.checked_duration_since(self.epoch) {
                Some(offset) => {
                    let nanos = offset.as_nanos();
                    if nanos < u128::from(CATCH_UP_SLOW_PATH)
                        && self.epoch + Duration::from_nanos(nanos as u64) == deadline
                    {
                        nanos as u64
                    } else {
                        CATCH_UP_SLOW_PATH
                    }
                }
                None => CATCH_UP_SLOW_PATH,
            },
        };
        let pending = !sampler.is_empty() && (sampler.has_ready() || frames_have_samples);
        self.catch_up_ns.store(encoded_catch_up, Ordering::Release);
        self.samples_pending.store(pending, Ordering::Release);
    }

    /// Lock-free read of the cached catch-up deadline.
    pub(super) fn catch_up_at(&self) -> FastCatchUp {
        match self.catch_up_ns.load(Ordering::Acquire) {
            NO_CATCH_UP => FastCatchUp::Exact(None),
            CATCH_UP_SLOW_PATH => FastCatchUp::SlowPath,
            ns => FastCatchUp::Exact(Some(self.epoch + Duration::from_nanos(ns))),
        }
    }

    /// Whether `take_backdrop_sample_catch_up(now)` needs to lock `State`.
    /// Returns `false` lock-free when no catch-up is active or `now` is still
    /// before the cached deadline.
    pub(super) fn catch_up_due_or_slow(&self, now: Instant) -> bool {
        match self.catch_up_ns.load(Ordering::Acquire) {
            NO_CATCH_UP => false,
            CATCH_UP_SLOW_PATH => true,
            ns => now >= self.epoch + Duration::from_nanos(ns),
        }
    }

    /// Whether `take_backdrop_samples()` might have ready or in-flight samples
    /// to poll or collect.
    pub(super) fn samples_pending(&self) -> bool {
        self.samples_pending.load(Ordering::Acquire)
    }
}

/// `point` (scene) in target pixels; None when the transform projects it.
fn target_point(m: &Matrix3, [x, y]: [f32; 2]) -> Option<[f32; 2]> {
    let m = m.0;
    let w = m[6] * x + m[7] * y + m[8];
    (w > 0.0).then(|| {
        [
            (m[0] * x + m[1] * y + m[2]) / w,
            (m[3] * x + m[4] * y + m[5]) / w,
        ]
    })
}

/// `rect` (scene) in target pixels, as the bounds of its corners.
fn target_rect(m: &Matrix3, [l, t, r, b]: [f32; 4]) -> Option<[f32; 4]> {
    let mut out = [
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    ];
    for corner in [[l, t], [r, t], [r, b], [l, b]] {
        let [x, y] = target_point(m, corner)?;
        out = [out[0].min(x), out[1].min(y), out[2].max(x), out[3].max(y)];
    }
    Some(out)
}

fn area([l, t, r, b]: [f32; 4]) -> f32 {
    (r - l).max(0.0) * (b - t).max(0.0)
}

/// Whether `rect` (scene pixels) reaches a target of `size`.
fn reaches(output_from_scene: &Matrix3, rect: [f32; 4], size: (u32, u32)) -> bool {
    target_rect(output_from_scene, rect)
        .and_then(|rect| pixel_area(rect, size))
        .is_some()
}

/// Whole target pixels `rect` (target pixels) reaches, within a target of
/// `size`; None when it reaches none.
fn pixel_area(rect: [f32; 4], size: (u32, u32)) -> Option<[i32; 4]> {
    let area = [
        rect[0].floor().max(0.0) as i32,
        rect[1].floor().max(0.0) as i32,
        rect[2].ceil().min(size.0 as f32) as i32,
        rect[3].ceil().min(size.1 as f32) as i32,
    ];
    (area[2] > area[0] && area[3] > area[1]).then_some(area)
}

fn meets(bounds: [i32; 4], rect: [f32; 4]) -> bool {
    let bounds = bounds.map(|v| v as f32);
    area([
        rect[0].max(bounds[0]),
        rect[1].max(bounds[1]),
        rect[2].min(bounds[2]),
        rect[3].min(bounds[3]),
    ]) > 0.0
}

/// Where the backdrop of `rect` (target pixels) ends. The topmost shell
/// content meeting it is the surface that asked; everything the frame draws
/// below that is its backdrop, glass included. With no shell content there,
/// everything the frame draws is.
pub(super) fn backdrop_cut(layers: &[Layer], rect: [f32; 4]) -> Cut {
    let surface = layers.iter().rev().find_map(|layer| match *layer {
        Layer::Shell {
            bounds,
            step,
            shape,
        } if meets(bounds, rect) => Some((step, shape)),
        _ => None,
    });
    match surface {
        Some((step, shape)) => Cut {
            below: step + usize::from(shape.is_some()),
            shapes_end: shape,
        },
        None => Cut {
            below: usize::MAX,
            shapes_end: None,
        },
    }
}

/// Target pixels a direct-drawn `quad` (scene pixels) can change, through
/// the scene's NDC rows (`Staged::direct_ndc`; zero: scene is target).
pub(super) fn direct_bounds(
    direct_ndc: [[f32; 4]; 2],
    size: (u32, u32),
    quad: [f32; 4],
) -> [i32; 4] {
    let (w, h) = (size.0 as f32, size.1 as f32);
    let [r0, r1] = if direct_ndc[0] == [0.0; 4] {
        [[2.0 / w, 0.0, -1.0, 0.0], [0.0, -2.0 / h, 1.0, 0.0]]
    } else {
        direct_ndc
    };
    let mut out = [
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    ];
    let [l, t, r, b] = quad;
    for [x, y] in [[l, t], [r, t], [l, b], [r, b]] {
        let nx = r0[0] * x + r0[1] * y + r0[2];
        let ny = r1[0] * x + r1[1] * y + r1[2];
        let (px, py) = ((nx + 1.0) * w * 0.5, (1.0 - ny) * h * 0.5);
        out = [
            out[0].min(px),
            out[1].min(py),
            out[2].max(px),
            out[3].max(py),
        ];
    }
    // Rounded out, as `Draw::bounds`, past what the NDC round trip loses.
    const SLACK: f32 = 1e-3;
    [
        (out[0] + SLACK).floor() as i32,
        (out[1] + SLACK).floor() as i32,
        (out[2] - SLACK).ceil() as i32,
        (out[3] - SLACK).ceil() as i32,
    ]
}

/// The shader pass sampling `request`'s grid from a target of `size`: cell
/// corners mapped from scene pixels into target pixels.
fn sample_pass(
    output_from_scene: &Matrix3,
    request: &BackdropSampleRequest,
    size: (u32, u32),
) -> Option<SamplePass> {
    let [l, t, r, b] = request.rect;
    let cell = [
        (r - l) / f32::from(request.columns),
        (b - t) / f32::from(request.rows),
    ];
    // Target pixels count y up from the bottom (`target_to_vk_rect`); the
    // pass reads texels, whose rows count down from the top.
    let texel = |point| {
        let [x, y] = target_point(output_from_scene, point)?;
        Some([x, size.1 as f32 - y])
    };
    let origin = texel([l, t])?;
    let across = texel([l + cell[0], t])?;
    let down = texel([l, t + cell[1]])?;
    Some(SamplePass {
        origin,
        column: [across[0] - origin[0], across[1] - origin[1]],
        row: [down[0] - origin[0], down[1] - origin[1]],
        grid: [u32::from(request.columns), u32::from(request.rows)],
        size: [size.0, size.1],
        first: 0,
        _pad: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (u32, u32) = (1000, 2000);

    fn request(id: u32, rect: [f32; 4]) -> BackdropSampleRequest {
        BackdropSampleRequest {
            id,
            view_id: -1,
            rect,
            columns: 4,
            rows: 1,
            interval: Duration::from_millis(250),
        }
    }

    #[test]
    fn invalid_requests_are_dropped() {
        let mut sampler = Sampler::default();
        let mut bad = request(1, [0.0, 0.0, 0.0, 10.0]);
        sampler.set(&[bad], Instant::now());
        assert!(sampler.is_empty());
        bad = BackdropSampleRequest {
            columns: MAX_GRID + 1,
            ..request(1, [0.0, 0.0, 10.0, 10.0])
        };
        sampler.set(&[bad], Instant::now());
        assert!(sampler.is_empty());
    }

    #[test]
    fn unchanged_request_keeps_its_schedule() {
        let now = Instant::now();
        let mut sampler = Sampler::default();
        sampler.set(&[request(1, [0.0, 0.0, 100.0, 20.0])], now);
        assert!(sampler.due(now, &Matrix3::IDENTITY, SIZE));
        sampler.recorded([1].into_iter());
        assert!(!sampler.due(now, &Matrix3::IDENTITY, SIZE));
        sampler.finished(
            [BackdropSample {
                id: 1,
                columns: 4,
                rows: 1,
                cells: vec![[0.5, 0.5, 0.5, 1.0]; 4],
            }]
            .into_iter(),
            now,
        );
        sampler.set(&[request(1, [0.0, 0.0, 100.0, 20.0])], now);
        assert!(!sampler.due(now + Duration::from_millis(200), &Matrix3::IDENTITY, SIZE));
        assert!(sampler.due(now + Duration::from_millis(250), &Matrix3::IDENTITY, SIZE));
        // A moved surface is due at once.
        sampler.set(&[request(1, [0.0, 10.0, 100.0, 30.0])], now);
        assert!(sampler.due(now, &Matrix3::IDENTITY, SIZE));
    }

    #[test]
    fn short_intervals_are_raised() {
        let now = Instant::now();
        let mut sampler = Sampler::default();
        let fast = BackdropSampleRequest {
            interval: Duration::from_millis(1),
            ..request(1, [0.0, 0.0, 100.0, 20.0])
        };
        sampler.set(&[fast], now);
        sampler.recorded([1].into_iter());
        sampler.finished(
            [BackdropSample {
                id: 1,
                columns: 4,
                rows: 1,
                cells: vec![[0.0; 4]; 4],
            }]
            .into_iter(),
            now,
        );
        assert!(!sampler.due(now + Duration::from_millis(50), &Matrix3::IDENTITY, SIZE));
        assert!(sampler.due(now + MIN_INTERVAL, &Matrix3::IDENTITY, SIZE));
    }

    #[test]
    fn a_frame_after_the_last_sample_asks_for_one_once_due() {
        let now = Instant::now();
        let mut sampler = Sampler::default();
        sampler.set(&[request(1, [0.0, 0.0, 100.0, 20.0])], now);
        let sample = || BackdropSample {
            id: 1,
            columns: 4,
            rows: 1,
            cells: vec![[0.5, 0.5, 0.5, 1.0]; 4],
        };
        let frame = |sampler: &mut Sampler, at| {
            sampler
                .jobs(at, &Matrix3::IDENTITY, SIZE, true, Vec::new)
                .len()
        };
        assert_eq!(frame(&mut sampler, now), 1);
        sampler.recorded([1].into_iter());
        // The motion goes on while its sample is taken, then stops.
        assert_eq!(frame(&mut sampler, now + Duration::from_millis(10)), 0);
        sampler.finished([sample()].into_iter(), now + Duration::from_millis(20));
        assert_eq!(frame(&mut sampler, now + Duration::from_millis(30)), 0);
        let due = now + Duration::from_millis(270);
        assert_eq!(sampler.catch_up_at(), Some(due));
        assert!(!sampler.catch_up(due - Duration::from_millis(1)));
        assert!(sampler.catch_up(due));
        assert!(!sampler.catch_up(due), "asks once");
        assert_eq!(sampler.catch_up_at(), None);
        // The frame it asked for samples what the motion left.
        assert_eq!(frame(&mut sampler, due), 1);
        sampler.recorded([1].into_iter());
        sampler.finished([sample()].into_iter(), due);
        // A still screen after that sample wants nothing.
        assert_eq!(sampler.catch_up_at(), None);
    }

    #[test]
    fn a_frame_elsewhere_asks_for_nothing() {
        let now = Instant::now();
        let mut sampler = Sampler::default();
        sampler.set(&[request(1, [0.0, 0.0, 100.0, 20.0])], now);
        sampler.recorded([1].into_iter());
        sampler.finished(
            [BackdropSample {
                id: 1,
                columns: 4,
                rows: 1,
                cells: vec![[0.0; 4]; 4],
            }]
            .into_iter(),
            now,
        );
        // Another output's frame.
        let second = Matrix3([1.0, 0.0, -1000.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
        sampler.jobs(now, &second, SIZE, true, Vec::new);
        assert_eq!(sampler.catch_up_at(), None);
    }

    fn shell(bounds: [i32; 4], step: usize, shape: Option<u32>) -> Layer {
        Layer::Shell {
            bounds,
            step,
            shape,
        }
    }

    #[test]
    fn a_bar_over_glass_has_the_glass_in_its_backdrop() {
        let layers = [
            Layer::Other {
                bounds: [0, 0, 1000, 2000],
            },
            shell([0, 0, 1000, 2000], 1, None),
            // The bar's glass, then its content.
            Layer::Other {
                bounds: [0, 0, 1000, 40],
            },
            shell([0, 0, 1000, 40], 3, None),
        ];
        assert_eq!(
            backdrop_cut(&layers, [0.0, 0.0, 1000.0, 40.0]),
            Cut {
                below: 3,
                shapes_end: None,
            }
        );
    }

    #[test]
    fn a_pill_without_glass_draws_what_lies_below_it() {
        let layers = [
            Layer::Other {
                bounds: [0, 0, 1000, 2000],
            },
            shell([0, 0, 1000, 2000], 1, None),
            shell([0, 1900, 1000, 2000], 2, Some(7)),
            shell([400, 1960, 600, 1970], 2, Some(8)),
            // A toast elsewhere above it.
            shell([0, 0, 1000, 100], 3, None),
        ];
        assert_eq!(
            backdrop_cut(&layers, [380.0, 1950.0, 620.0, 1980.0]),
            Cut {
                below: 3,
                shapes_end: Some(8),
            }
        );
    }

    #[test]
    fn without_shell_content_everything_is_the_backdrop() {
        let layers = [Layer::Other {
            bounds: [0, 0, 1000, 2000],
        }];
        assert_eq!(
            backdrop_cut(&layers, [0.0, 0.0, 10.0, 10.0]),
            Cut {
                below: usize::MAX,
                shapes_end: None,
            }
        );
    }

    #[test]
    fn a_request_is_sampled_on_the_output_it_reaches() {
        let now = Instant::now();
        let mut sampler = Sampler::default();
        // The implicit view's id: every output's scene is in its pixels.
        sampler.set(&[request(7, [1100.0, 0.0, 1200.0, 20.0])], now);
        // The first output shows scene pixels 0 to 1000 across.
        assert!(!sampler.due(now, &Matrix3::IDENTITY, SIZE));
        let jobs = sampler.jobs(now, &Matrix3::IDENTITY, SIZE, true, Vec::new);
        assert!(jobs.is_empty());
        assert!(sampler.take().is_empty());
        // The second, scene pixels 1000 to 2000.
        let second = Matrix3([1.0, 0.0, -1000.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
        assert!(sampler.due(now, &second, SIZE));
        let jobs = sampler.jobs(now, &second, SIZE, true, Vec::new);
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].area, [100, 0, 200, 20]);
    }

    #[test]
    fn an_unreadable_target_gives_an_empty_sample() {
        let now = Instant::now();
        let mut sampler = Sampler::default();
        sampler.set(&[request(7, [0.0, 0.0, 100.0, 20.0])], now);
        let jobs = sampler.jobs(now, &Matrix3::IDENTITY, SIZE, false, Vec::new);
        assert!(jobs.is_empty());
        let samples = sampler.take();
        assert_eq!(samples.len(), 1);
        assert!(samples[0].cells.iter().all(|cell| cell[3] == 0.0));
        assert!(!sampler.due(now, &Matrix3::IDENTITY, SIZE));
    }

    #[test]
    fn direct_bounds_follow_the_ndc_rows() {
        assert_eq!(
            direct_bounds([[0.0; 4]; 2], (100, 200), [10.0, 20.5, 30.0, 40.0]),
            [10, 20, 30, 40]
        );
    }

    #[test]
    fn pass_maps_cells_into_texels() {
        // Target pixels count y up from the bottom, texel rows down from the
        // top: a request at the target's bottom reads its last rows.
        let pass = sample_pass(
            &Matrix3::IDENTITY,
            &request(1, [0.0, 0.0, 1000.0, 40.0]),
            SIZE,
        )
        .expect("pass");
        assert_eq!(pass.origin, [0.0, 2000.0]);
        assert_eq!(pass.column, [250.0, 0.0]);
        assert_eq!(pass.row, [0.0, -40.0]);
        assert_eq!(pass.grid, [4, 1]);
        assert_eq!(pass.size, [1000, 2000]);
        // A quarter turn: scene x runs up the target.
        let turned = Matrix3([0.0, -1.0, 40.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0]);
        let pass = sample_pass(&turned, &request(1, [0.0, 0.0, 1000.0, 40.0]), SIZE).expect("pass");
        assert_eq!(pass.origin, [40.0, 2000.0]);
        assert_eq!(pass.column, [0.0, -250.0]);
        assert_eq!(pass.row, [-40.0, 0.0]);
    }

    #[test]
    fn fast_state_tracks_sample_lifecycle_from_empty_to_drain() {
        let now = Instant::now();
        let fast = BackdropFastState::with_epoch(now);
        let mut sampler = Sampler::default();
        let sample = || BackdropSample {
            id: 1,
            columns: 4,
            rows: 1,
            cells: vec![[0.25, 0.5, 0.75, 1.0]; 4],
        };

        // Initially empty: no samples pending, no catch-up.
        assert!(!fast.samples_pending());
        assert_eq!(fast.catch_up_at(), FastCatchUp::Exact(None));
        assert!(!fast.catch_up_due_or_slow(now));

        // Adding a request without an in-flight or ready sample keeps fast-path idle.
        sampler.set(&[request(1, [0.0, 0.0, 100.0, 20.0])], now);
        fast.sync(&sampler, false);
        assert!(!fast.samples_pending());
        assert_eq!(fast.catch_up_at(), FastCatchUp::Exact(None));

        // Recording a frame's sample job activates samples_pending.
        let jobs = sampler.jobs(now, &Matrix3::IDENTITY, SIZE, true, Vec::new);
        assert_eq!(jobs.len(), 1);
        sampler.recorded([1].into_iter());
        fast.sync(&sampler, true);
        assert!(fast.samples_pending());

        // Frame finishes and collect_samples moves the sample into sampler.out.
        sampler.finished([sample()].into_iter(), now + Duration::from_millis(5));
        fast.sync(&sampler, false);
        assert!(sampler.has_ready());
        assert!(fast.samples_pending());

        // Draining sampler.out clears samples_pending back to false while request stays active.
        let taken = sampler.take();
        assert_eq!(taken.len(), 1);
        fast.sync(&sampler, false);
        assert!(!sampler.is_empty());
        assert!(!fast.samples_pending());

        // Unreadable target pushes an immediate sample into out without any frame job.
        let later = now + Duration::from_millis(300);
        let jobs = sampler.jobs(later, &Matrix3::IDENTITY, SIZE, false, Vec::new);
        assert!(jobs.is_empty());
        fast.sync(&sampler, false);
        assert!(fast.samples_pending());
        assert_eq!(sampler.take().len(), 1);
        fast.sync(&sampler, false);
        assert!(!fast.samples_pending());

        // Clearing requests disables samples_pending even if an old frame still has readbacks,
        // and re-adding a request while that frame is still pending re-arms it.
        sampler.set(&[], later);
        fast.sync(&sampler, true);
        assert!(!fast.samples_pending());
        sampler.set(&[request(2, [0.0, 0.0, 100.0, 20.0])], later);
        fast.sync(&sampler, true);
        assert!(fast.samples_pending());
    }

    #[test]
    fn fast_state_tracks_catch_up_deadline_set_clear_take_and_pre_epoch_fallback() {
        let epoch = Instant::now();
        let fast = BackdropFastState::with_epoch(epoch);
        let mut sampler = Sampler::default();
        let sample = || BackdropSample {
            id: 1,
            columns: 4,
            rows: 1,
            cells: vec![[0.5; 4]; 4],
        };

        sampler.set(&[request(1, [0.0, 0.0, 100.0, 20.0])], epoch);
        assert_eq!(
            sampler
                .jobs(epoch, &Matrix3::IDENTITY, SIZE, true, Vec::new)
                .len(),
            1
        );
        sampler.recorded([1].into_iter());
        // Frame drawn while sample is pending marks request stale, but catch_up_at stays None
        // until the in-flight sample finishes.
        assert!(
            sampler
                .jobs(
                    epoch + Duration::from_millis(10),
                    &Matrix3::IDENTITY,
                    SIZE,
                    true,
                    Vec::new,
                )
                .is_empty()
        );
        fast.sync(&sampler, true);
        assert_eq!(fast.catch_up_at(), FastCatchUp::Exact(None));
        assert!(!fast.catch_up_due_or_slow(epoch + Duration::from_secs(1)));

        // Once the in-flight sample finishes at +20ms, due = +270ms becomes the exact catch-up.
        sampler.finished([sample()].into_iter(), epoch + Duration::from_millis(20));
        let _ = sampler.take();
        fast.sync(&sampler, false);
        let due = epoch + Duration::from_millis(270);
        assert_eq!(fast.catch_up_at(), FastCatchUp::Exact(Some(due)));
        assert!(!fast.catch_up_due_or_slow(due - Duration::from_nanos(1)));
        assert!(fast.catch_up_due_or_slow(due));
        assert!(fast.catch_up_due_or_slow(due + Duration::from_millis(5)));

        // Taking catch-up at `due` clears the deadline back to None.
        assert!(sampler.catch_up(due));
        fast.sync(&sampler, false);
        assert_eq!(fast.catch_up_at(), FastCatchUp::Exact(None));
        assert!(!fast.catch_up_due_or_slow(due));

        // Pre-epoch deadline safely degrades to SlowPath so callers fall back to locking.
        let future_epoch = due + Duration::from_secs(10);
        let pre_epoch_fast = BackdropFastState::with_epoch(future_epoch);
        assert!(
            sampler
                .jobs(
                    epoch + Duration::from_millis(30),
                    &Matrix3::IDENTITY,
                    SIZE,
                    true,
                    Vec::new,
                )
                .is_empty()
        );
        assert_eq!(sampler.catch_up_at(), Some(due));
        pre_epoch_fast.sync(&sampler, false);
        assert_eq!(pre_epoch_fast.catch_up_at(), FastCatchUp::SlowPath);
        assert!(pre_epoch_fast.catch_up_due_or_slow(epoch));
    }
}
