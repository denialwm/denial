//! Backdrop samples for the shell: what lies behind a shell surface's glass,
//! as a coarse grid of mean colours, for a plugin that picks its ink by what
//! it sits on (`docs/STAGECRAFT.md`, "Backdrop samples").
//!
//! A request names a rectangle of a view in scene pixels, a grid of at most
//! 8x8 cells and how often it wants a sample. On a frame of that view where
//! a request is due, the glass whose draw covers most of the rectangle is
//! chosen (the smallest of equals, so a bar's own glass wins over a
//! full-screen one below it), and one compute dispatch averages the cells
//! from that glass's frost, which the frame made already. The sample is
//! read once the frame's fence has signalled: nothing waits for the GPU.
//! A rectangle no glass covers gets a sample at once whose cells all have
//! coverage 0. Nothing is sampled without a request, and a still screen
//! draws no frames, so it samples nothing either.

use std::sync::Arc;
use std::time::{Duration, Instant};

use denial_flutter_engine::scene::Matrix3;

use super::device::{Image, SampleJob, SamplePass};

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
/// covered (0: no glass there, the colour means nothing).
#[derive(Clone, Debug, PartialEq)]
pub struct BackdropSample {
    pub id: u32,
    pub columns: u8,
    pub rows: u8,
    pub cells: Vec<[f32; 4]>,
}

/// A frost a request may be sampled from.
#[derive(Clone, Copy)]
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

struct Tracked {
    request: BackdropSampleRequest,
    due: Instant,
    /// A submission writes its sample.
    pending: bool,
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
                },
            });
        }
        self.out
            .retain(|sample| requests.iter().any(|r| r.id == sample.id));
    }

    pub(super) fn is_empty(&self) -> bool {
        self.tracked.is_empty()
    }

    /// Whether a request of `view_id` is due.
    pub(super) fn due(&self, view_id: i64, now: Instant) -> bool {
        self.tracked
            .iter()
            .any(|t| t.request.view_id == view_id && !t.pending && t.due <= now)
    }

    /// The samples a frame of `view_id` records, from `candidates` (the
    /// frame's materials). A due request no candidate covers gets its empty
    /// sample now.
    pub(super) fn jobs<'a>(
        &mut self,
        view_id: i64,
        now: Instant,
        output_from_scene: &Matrix3,
        candidates: impl Iterator<Item = Candidate<&'a Arc<Image>>> + Clone,
    ) -> Vec<SampleJob> {
        let mut jobs = Vec::new();
        if !self.due(view_id, now) {
            return jobs;
        }
        for tracked in &mut self.tracked {
            let request = tracked.request;
            if request.view_id != view_id || tracked.pending || tracked.due > now {
                continue;
            }
            let job = target_rect(output_from_scene, request.rect).and_then(|rect| {
                let best = best_candidate(rect, candidates.clone())?;
                Some(SampleJob {
                    id: request.id,
                    frost: Arc::clone(best.frost),
                    fresh: best.fresh,
                    pass: sample_pass(output_from_scene, &request, &best)?,
                })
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

/// The candidate whose draw covers most of `rect` (target pixels); the
/// smallest of those covering as much.
fn best_candidate<F>(
    rect: [f32; 4],
    candidates: impl Iterator<Item = Candidate<F>>,
) -> Option<Candidate<F>> {
    let mut best: Option<(f32, f32, Candidate<F>)> = None;
    for candidate in candidates {
        let bounds = candidate.bounds.map(|v| v as f32);
        let overlap = area([
            rect[0].max(bounds[0]),
            rect[1].max(bounds[1]),
            rect[2].min(bounds[2]),
            rect[3].min(bounds[3]),
        ]);
        if overlap <= 0.0 {
            continue;
        }
        let size = area(bounds);
        let better = best.as_ref().is_none_or(|&(best_overlap, best_size, _)| {
            // Within a pixel's worth of the same overlap, the smaller wins.
            if (overlap - best_overlap).abs() <= 1.0 {
                size < best_size
            } else {
                overlap > best_overlap
            }
        });
        if better {
            best = Some((overlap, size, candidate));
        }
    }
    best.map(|(_, _, candidate)| candidate)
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
        assert!(sampler.due(-1, now));
        sampler.recorded([1].into_iter());
        assert!(!sampler.due(-1, now));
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
        assert!(!sampler.due(-1, now + Duration::from_millis(200)));
        assert!(sampler.due(-1, now + Duration::from_millis(250)));
        // A moved surface is due at once.
        sampler.set(&[request(1, [0.0, 10.0, 100.0, 30.0])], now);
        assert!(sampler.due(-1, now));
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
        assert!(!sampler.due(-1, now + Duration::from_millis(50)));
        assert!(sampler.due(-1, now + MIN_INTERVAL));
    }

    #[test]
    fn tightest_covering_glass_wins() {
        let bar = Candidate {
            bounds: [0, 0, 1000, 40],
            frost: (),
            fresh: true,
            covered: [0.0, 0.0, 1000.0, 48.0],
            steps: (4, 4),
            size: (250, 12),
        };
        let screen = Candidate {
            bounds: [0, 0, 1000, 2000],
            frost: (),
            fresh: true,
            covered: [0.0, 0.0, 1000.0, 2000.0],
            steps: (8, 8),
            size: (125, 250),
        };
        let popup = Candidate {
            bounds: [800, 20, 1000, 400],
            frost: (),
            fresh: true,
            covered: [800.0, 20.0, 1000.0, 400.0],
            steps: (4, 4),
            size: (50, 95),
        };
        let best = best_candidate([0.0, 0.0, 1000.0, 40.0], [screen, popup, bar].into_iter())
            .expect("covered");
        assert_eq!(best.bounds, [0, 0, 1000, 40]);
    }

    #[test]
    fn uncovered_request_gets_an_empty_sample() {
        let now = Instant::now();
        let mut sampler = Sampler::default();
        sampler.set(&[request(7, [0.0, 0.0, 100.0, 20.0])], now);
        let jobs = sampler.jobs(-1, now, &Matrix3::IDENTITY, std::iter::empty());
        assert!(jobs.is_empty());
        let samples = sampler.take();
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].id, 7);
        assert!(samples[0].cells.iter().all(|cell| cell[3] == 0.0));
        assert!(!sampler.due(-1, now));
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
