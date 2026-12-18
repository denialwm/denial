//! Backdrop samples for the shell: what lies behind a shell surface, as a
//! coarse grid of mean colours, for a plugin that picks its ink by what it
//! sits on (`docs/STAGECRAFT.md`, "Backdrop samples").
//!
//! A request names a rectangle of a view in scene pixels, a grid of at most
//! 8x8 cells and how often it wants a sample. On a frame of that view where
//! a request is due, the topmost shell content meeting the rectangle (a
//! slice's draw, a direct-drawn shape or textured quad) is taken as the
//! surface that asked, and what lies below it is sampled. When the first
//! thing below meeting the rectangle is glass covering all of it, one
//! compute dispatch averages the cells from that glass's frost, which the
//! frame made already. Otherwise the frame, once drawn, draws the steps
//! below that surface again over the rectangle, the dispatch averages them
//! there, and the rectangle is drawn again as the frame shows it. The sample
//! is read once the frame's fence has signalled: nothing waits for the GPU.
//! Nothing is sampled without a request, and a still screen draws no
//! frames, so it samples nothing either.

use std::sync::Arc;
use std::time::{Duration, Instant};

use denial_flutter_engine::scene::Matrix3;

use super::device::{Image, SampleJob, SamplePass, SampleSource};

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

/// A frost a request may be sampled from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Candidate<F> {
    /// Target pixels the material's draw covers.
    pub(super) bounds: [i32; 4],
    pub(super) frost: F,
    /// Made in this frame: a frame that draws nothing has not made it.
    pub(super) fresh: bool,
    /// Target pixels the frost covers (`FrostPlan::covered`).
    pub(super) covered: [f32; 4],
    /// Target pixels per frost texel.
    pub(super) steps: (u32, u32),
    /// Frost texels the plan fills.
    pub(super) size: (u32, u32),
}

/// What a frame draws, in paint order, as far as a sample needs it.
pub(super) enum Layer<F> {
    /// Shell content: a slice's draw, a direct-drawn textured quad, or the
    /// direct-drawn shape `shape` of step `step`.
    Shell {
        bounds: [i32; 4],
        step: usize,
        shape: Option<u32>,
    },
    /// Glass whose frost a sample may read.
    Glass(Candidate<F>),
    /// Anything else: a client window, glass without a frost.
    Other { bounds: [i32; 4] },
}

/// What a request is sampled from.
#[derive(Debug, PartialEq)]
pub(super) enum Source<F> {
    /// The frost of the glass right below the surface that asked.
    Frost(Candidate<F>),
    /// The frame's first `below` steps drawn again; with `shapes_end`, the
    /// last of them draws only its shapes before that one.
    Redraw {
        below: usize,
        shapes_end: Option<u32>,
    },
}

struct Tracked {
    request: BackdropSampleRequest,
    due: Instant,
    /// A submission writes its sample.
    pending: bool,
    // DIAGNOSTIC (pill): the source logged last and the luminance logged last.
    logged: Option<String>,
    logged_luminance: f32,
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
                    logged: None,
                    logged_luminance: -1.0,
                },
            });
        }
        self.out
            .retain(|sample| requests.iter().any(|r| r.id == sample.id));
    }

    pub(super) fn is_empty(&self) -> bool {
        self.tracked.is_empty()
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
    pub(super) fn jobs<'a>(
        &mut self,
        now: Instant,
        output_from_scene: &Matrix3,
        size: (u32, u32),
        readable: bool,
        layers: impl FnOnce() -> Vec<Layer<&'a Arc<Image>>>,
    ) -> Vec<SampleJob> {
        let mut jobs = Vec::new();
        if !self.due(now, output_from_scene, size) {
            return jobs;
        }
        let layers = layers();
        let target = [0.0, 0.0, size.0 as f32, size.1 as f32];
        for tracked in &mut self.tracked {
            let request = tracked.request;
            if tracked.pending || tracked.due > now {
                continue;
            }
            // Another output's, or none's.
            let Some((rect, area)) = target_rect(output_from_scene, request.rect)
                .and_then(|rect| Some((rect, pixel_area(rect, size)?)))
            else {
                continue;
            };
            let job = (|| {
                let chosen = source(&layers, rect);
                // DIAGNOSTIC (pill): what the request is sampled from.
                let surface = layers.iter().rposition(
                    |layer| matches!(layer, Layer::Shell { bounds, .. } if meets(*bounds, rect)),
                );
                let described = format!(
                    "{} rect={rect:?} area={area:?} layers={} surface={:?} readable={readable}",
                    match &chosen {
                        Source::Frost(candidate) => format!("frost bounds={:?}", candidate.bounds),
                        Source::Redraw { below, shapes_end } => {
                            format!("redraw below={below} shapes_end={shapes_end:?}")
                        }
                    },
                    layers.len(),
                    surface.map(|index| match &layers[index] {
                        Layer::Shell {
                            bounds,
                            step,
                            shape,
                        } => (*bounds, *step, *shape),
                        _ => unreachable!(),
                    }),
                );
                if tracked.logged.as_deref() != Some(described.as_str()) {
                    tracing::info!(id = request.id, "backdrop sample source: {described}");
                    tracked.logged = Some(described);
                }
                match chosen {
                    Source::Frost(best) => Some(SampleJob {
                        id: request.id,
                        source: SampleSource::Frost {
                            image: Arc::clone(best.frost),
                            fresh: best.fresh,
                        },
                        pass: sample_pass(output_from_scene, &request, &best)?,
                    }),
                    Source::Redraw { below, shapes_end } if readable => {
                        let whole = Candidate {
                            bounds: target.map(|v| v as i32),
                            frost: (),
                            fresh: true,
                            covered: target,
                            steps: (1, 1),
                            size,
                        };
                        Some(SampleJob {
                            id: request.id,
                            source: SampleSource::Redraw {
                                below,
                                shapes_end,
                                area,
                            },
                            pass: sample_pass(output_from_scene, &request, &whole)?,
                        })
                    }
                    Source::Redraw { .. } => None,
                }
            })();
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
            // DIAGNOSTIC (pill): each cell's luminance and coverage when the
            // mean moves.
            let luminance = |c: &[f32; 4]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
            let mean =
                sample.cells.iter().map(luminance).sum::<f32>() / sample.cells.len().max(1) as f32;
            if (mean - tracked.logged_luminance).abs() > 0.05 {
                tracked.logged_luminance = mean;
                let cells: Vec<String> = sample
                    .cells
                    .iter()
                    .map(|c| format!("{:.3}/{:.2}", luminance(c), c[3]))
                    .collect();
                tracing::info!(
                    id = sample.id,
                    "backdrop sample luminance/coverage: {}",
                    cells.join(" ")
                );
            }
            self.out.retain(|old| old.id != sample.id);
            self.out.push(sample);
        }
    }

    pub(super) fn take(&mut self) -> Vec<BackdropSample> {
        std::mem::take(&mut self.out)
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

/// Where `rect` (target pixels) is sampled from. The topmost shell content
/// meeting it is the surface that asked; what lies below that is its
/// backdrop. Glass that is the first thing below and covers all of `rect`
/// lends its frost; anything else is drawn again. With no shell content
/// there, everything the frame draws is the backdrop.
pub(super) fn source<F: Copy>(layers: &[Layer<F>], rect: [f32; 4]) -> Source<F> {
    let surface = layers
        .iter()
        .rposition(|layer| matches!(layer, Layer::Shell { bounds, .. } if meets(*bounds, rect)));
    let (below, redraw) = match surface.map(|index| (index, &layers[index])) {
        Some((index, &Layer::Shell { step, shape, .. })) => (
            &layers[..index],
            Source::Redraw {
                below: step + usize::from(shape.is_some()),
                shapes_end: shape,
            },
        ),
        _ => (
            layers,
            Source::Redraw {
                below: usize::MAX,
                shapes_end: None,
            },
        ),
    };
    let first = below.iter().rev().find(|layer| match layer {
        Layer::Shell { bounds, .. } | Layer::Other { bounds } => meets(*bounds, rect),
        Layer::Glass(candidate) => meets(candidate.bounds, rect),
    });
    match first {
        Some(Layer::Glass(candidate))
            if (candidate.bounds[0] as f32) <= rect[0] + 0.5
                && (candidate.bounds[1] as f32) <= rect[1] + 0.5
                && (candidate.bounds[2] as f32) >= rect[2] - 0.5
                && (candidate.bounds[3] as f32) >= rect[3] - 0.5 =>
        {
            Source::Frost(*candidate)
        }
        _ => redraw,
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

/// The shader pass sampling `request`'s grid from `candidate`'s frost: cell
/// corners mapped from scene pixels through the target into frost texels.
fn sample_pass<F>(
    output_from_scene: &Matrix3,
    request: &BackdropSampleRequest,
    candidate: &Candidate<F>,
) -> Option<SamplePass> {
    let [l, t, r, b] = request.rect;
    let cell = [
        (r - l) / f32::from(request.columns),
        (b - t) / f32::from(request.rows),
    ];
    let (sx, sy) = candidate.steps;
    let texel = |scene: [f32; 2]| -> Option<[f32; 2]> {
        let [x, y] = target_point(output_from_scene, scene)?;
        Some([
            (x - candidate.covered[0]) / sx.max(1) as f32,
            (y - candidate.covered[1]) / sy.max(1) as f32,
        ])
    };
    let origin = texel([l, t])?;
    let across = texel([l + cell[0], t])?;
    let down = texel([l, t + cell[1]])?;
    Some(SamplePass {
        origin,
        column: [across[0] - origin[0], across[1] - origin[1]],
        row: [down[0] - origin[0], down[1] - origin[1]],
        grid: [u32::from(request.columns), u32::from(request.rows)],
        size: [candidate.size.0, candidate.size.1],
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

    fn glass(bounds: [i32; 4]) -> Candidate<()> {
        Candidate {
            bounds,
            frost: (),
            fresh: true,
            covered: bounds.map(|v| v as f32),
            steps: (4, 4),
            size: (
                (bounds[2] - bounds[0]) as u32 / 4,
                (bounds[3] - bounds[1]) as u32 / 4,
            ),
        }
    }

    fn shell(bounds: [i32; 4], step: usize, shape: Option<u32>) -> Layer<()> {
        Layer::Shell {
            bounds,
            step,
            shape,
        }
    }

    #[test]
    fn a_bar_samples_its_own_glass() {
        let bar = glass([0, 0, 1000, 40]);
        let layers = [
            Layer::Other {
                bounds: [0, 0, 1000, 2000],
            },
            Layer::Glass(glass([0, 0, 1000, 2000])),
            shell([0, 0, 1000, 2000], 2, None),
            Layer::Glass(bar),
            shell([0, 0, 1000, 40], 4, None),
        ];
        assert_eq!(
            source(&layers, [0.0, 0.0, 1000.0, 40.0]),
            Source::Frost(bar)
        );
    }

    #[test]
    fn a_pill_without_glass_redraws_what_lies_below_it() {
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
            source(&layers, [380.0, 1950.0, 620.0, 1980.0]),
            Source::Redraw {
                below: 3,
                shapes_end: Some(8),
            }
        );
        // Glass under the pill that does not cover all of it is drawn
        // again with the rest.
        let layers = [
            Layer::Glass(glass([0, 1955, 1000, 2000])),
            shell([400, 1960, 600, 1970], 1, None),
        ];
        assert_eq!(
            source(&layers, [380.0, 1950.0, 620.0, 1980.0]),
            Source::Redraw {
                below: 1,
                shapes_end: None,
            }
        );
    }

    #[test]
    fn without_shell_content_everything_is_the_backdrop() {
        let layers: [Layer<()>; 1] = [Layer::Other {
            bounds: [0, 0, 1000, 2000],
        }];
        assert_eq!(
            source(&layers, [0.0, 0.0, 10.0, 10.0]),
            Source::Redraw {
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
        assert!(matches!(
            jobs[0].source,
            SampleSource::Redraw {
                area: [100, 0, 200, 20],
                ..
            }
        ));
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
    fn pass_maps_cells_into_frost_texels() {
        let candidate = Candidate {
            bounds: [0, 0, 1000, 40],
            frost: (),
            fresh: true,
            covered: [0.0, 0.0, 1000.0, 48.0],
            steps: (4, 4),
            size: (250, 12),
        };
        let pass = sample_pass(
            &Matrix3::IDENTITY,
            &request(1, [0.0, 0.0, 1000.0, 40.0]),
            &candidate,
        )
        .expect("pass");
        assert_eq!(pass.origin, [0.0, 0.0]);
        assert_eq!(pass.column, [62.5, 0.0]);
        assert_eq!(pass.row, [0.0, 10.0]);
        assert_eq!(pass.grid, [4, 1]);
        // A quarter turn: scene x runs down the target.
        let turned = Matrix3([0.0, -1.0, 40.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0]);
        let candidate = Candidate {
            bounds: [0, 0, 40, 1000],
            frost: (),
            fresh: true,
            covered: [0.0, 0.0, 48.0, 1000.0],
            steps: (4, 4),
            size: (12, 250),
        };
        let pass =
            sample_pass(&turned, &request(1, [0.0, 0.0, 1000.0, 40.0]), &candidate).expect("pass");
        assert_eq!(pass.origin, [10.0, 0.0]);
        assert_eq!(pass.column, [0.0, 62.5]);
        assert_eq!(pass.row, [-10.0, 0.0]);
    }
}
