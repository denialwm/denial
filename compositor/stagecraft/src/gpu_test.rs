//! GPU smoke test and submission timing for the composer's Vulkan path.
//! Needs a render node: `DENIAL_COMPOSER_TEST_NODE` (default
//! /dev/dri/renderD128). Run with
//! `cargo test --features flutter --bin deniald composer::gpu_test -- --ignored --nocapture`.

use std::os::fd::{AsFd, OwnedFd};
use std::sync::Arc;
use std::time::{Duration, Instant};

use denial_flutter_engine::scene::{EntryLocal, Material, Matrix3, Rect, Sampling, SliceBlit};
use smithay::backend::allocator::dmabuf::AsDmabuf;
use smithay::backend::allocator::gbm::{GbmBuffer, GbmDevice};
use smithay::backend::allocator::{Fourcc, Modifier};
use smithay::backend::drm::DrmDeviceFd;

use super::device::{
    self, Batch, Frame, Gpu, Image, MaterialStep, Merge, Step, Upload, Usage, WindowDraw, wait_fd,
};
use super::material::Frost;
use super::record::{self, ClipSpan};

const W: u32 = 256;
const H: u32 = 128;

/// Redraws the whole target.
const WHOLE: [i32; 4] = [0, 0, i32::MAX, i32::MAX];

fn node() -> OwnedFd {
    let path =
        std::env::var("DENIAL_COMPOSER_TEST_NODE").unwrap_or_else(|_| "/dev/dri/renderD128".into());
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap_or_else(|error| panic!("{path}: {error}"))
        .into()
}

fn allocate_sized(gbm: &GbmDevice<DrmDeviceFd>, w: u32, h: u32) -> GbmBuffer {
    let bo = gbm
        .create_buffer_object_with_modifiers::<()>(
            w,
            h,
            Fourcc::Abgr8888,
            [Modifier::Linear].into_iter(),
        )
        .expect("linear ABGR8888 buffer");
    GbmBuffer::from_bo(bo, false)
}

fn allocate(gbm: &GbmDevice<DrmDeviceFd>) -> GbmBuffer {
    allocate_sized(gbm, W, H)
}

/// Opaque, distinct per pixel; RGBA bytes.
fn pattern(x: u32, y: u32) -> [u8; 4] {
    [
        (x & 0xff) as u8,
        (y & 0xff) as u8,
        ((x + y) & 0xff) as u8,
        0xff,
    ]
}

fn fill(buffer: &mut GbmBuffer, row_of: impl Fn(u32) -> u32) {
    fill_with(buffer, |x, y| pattern(x, row_of(y)));
}

fn fill_with(buffer: &mut GbmBuffer, color: impl Fn(u32, u32) -> [u8; 4]) {
    buffer
        .map_mut(0, 0, W, H, |mapping| {
            let stride = mapping.stride() as usize;
            let bytes = mapping.buffer_mut();
            for y in 0..H {
                for x in 0..W {
                    let at = y as usize * stride + x as usize * 4;
                    bytes[at..at + 4].copy_from_slice(&color(x, y));
                }
            }
        })
        .expect("map slice");
}

fn mismatches(buffer: &GbmBuffer) -> (usize, Option<(u32, u32, [u8; 4])>) {
    buffer
        .map(0, 0, W, H, |mapping| {
            let stride = mapping.stride() as usize;
            let bytes = mapping.buffer();
            let mut count = 0;
            let mut first = None;
            for y in 0..H {
                for x in 0..W {
                    let at = y as usize * stride + x as usize * 4;
                    let got: [u8; 4] = bytes[at..at + 4].try_into().unwrap();
                    // The output is bottom-up, as the GL FBO Impeller wraps:
                    // target row y is memory row H - 1 - y.
                    if got != pattern(x, H - 1 - y) {
                        count += 1;
                        first.get_or_insert((x, y, got));
                    }
                }
            }
            (count, first)
        })
        .expect("map target")
}

struct Rig {
    gpu: Gpu,
    target_buffer: GbmBuffer,
    target: Arc<Image>,
    slices: Vec<(GbmBuffer, Arc<Image>)>,
    no_look: Arc<Image>,
}

fn rig(slices: usize, bottom_up: bool) -> Rig {
    let fd = node();
    let gpu = Gpu::new(fd.as_fd()).expect("Stagecraft device");
    let gbm = GbmDevice::new(DrmDeviceFd::new(smithay::utils::DeviceFd::from(fd))).expect("GBM");
    let target_buffer = allocate(&gbm);
    let target = gpu
        .import(&target_buffer.export().unwrap(), Usage::Target, None)
        .expect("target import");
    let slices = (0..slices)
        .map(|_| {
            let mut buffer = allocate(&gbm);
            fill(&mut buffer, |y| if bottom_up { H - 1 - y } else { y });
            let image = gpu
                .import(&buffer.export().unwrap(), Usage::Sampled, None)
                .expect("slice import");
            (buffer, image)
        })
        .collect();
    let no_look = gpu
        .look_image(1, &[0.0, 0.0, 0.0, 1.0])
        .expect("look stand-in");
    Rig {
        gpu,
        target_buffer,
        target,
        slices,
        no_look,
    }
}

/// `bands` horizontal bands, each from the next slice in turn.
fn scene(rig: &Rig, bands: u32, bottom_up: bool) -> (Vec<record::Draw>, Vec<Step>) {
    let ndc = record::ndc_from_target(W, H);
    let mut draws = Vec::new();
    let mut batches: Vec<Step> = Vec::new();
    for band in 0..bands {
        let top = f64::from(H * band / bands);
        let bottom = f64::from(H * (band + 1) / bands);
        let rect = [0.0, top, f64::from(W), bottom];
        let blit = SliceBlit {
            source: rect,
            destination: rect,
        };
        let image = &rig.slices[band as usize % rig.slices.len()].1;
        draws.push(record::slice_blit(&blit, image.size, bottom_up, &ndc));
        let index = draws.len() as u32 - 1;
        match batches.last_mut() {
            Some(Step::Draws(last)) if Arc::ptr_eq(&last.image, image) => last.count += 1,
            _ => batches.push(Step::Draws(Batch {
                image: Arc::clone(image),
                look: Arc::clone(&rig.no_look),
                nearest: true,
                first: index,
                count: 1,
                content: 0,
                damage_tracked: false,
                layers: None,
            })),
        }
    }
    (draws, batches)
}

fn check(bottom_up: bool) {
    let rig = rig(1, bottom_up);
    let (draws, batches) = scene(&rig, 1, bottom_up);
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let done = frame
        .submit(
            1,
            &rig.target,
            &draws,
            &[],
            &[],
            &[],
            &[],
            &batches,
            &[],
            WHOLE,
            0,
            None,
            None,
            None,
        )
        .expect("submit");
    if let Some(done) = done {
        assert!(wait_fd(done.as_fd(), 5000), "submission did not complete");
    }
    let (count, first) = mismatches(&rig.target_buffer);
    assert_eq!(count, 0, "first mismatch {first:?}");
}

/// A composer on the test node with one imported output buffer, 1.
fn composer_with_target() -> (super::SceneComposer, GbmBuffer) {
    let device = DrmDeviceFd::new(smithay::utils::DeviceFd::from(node()));
    let composer = super::SceneComposer::new(device, &[Modifier::Linear], &[]).expect("composer");
    let gbm = GbmDevice::new(DrmDeviceFd::new(smithay::utils::DeviceFd::from(node()))).unwrap();
    let target = allocate(&gbm);
    composer.add_target(1, &target.export().unwrap());
    (composer, target)
}

/// A frame of `view_id` that draws nothing.
fn empty_staged(view_id: i64) -> super::Staged {
    super::Staged {
        view_id,
        scene_revision: 1,
        ..super::Staged::default()
    }
}

const NO_DAMAGE: super::FrameDamage<'static> = super::FrameDamage {
    frame: &[],
    buffer: &[],
};

#[test]
#[ignore = "needs a GPU"]
fn a_failed_submission_leaves_the_composer_usable() {
    let (composer, _target) = composer_with_target();
    // An output buffer the composer never imported.
    let failed = composer.submit(&mut empty_staged(-1), 2, NO_DAMAGE, None);
    assert!(failed.is_err());
    assert!(!composer.broken());
    // The view's next frame draws, redrawing and reporting all of it.
    let submitted = composer
        .submit(&mut empty_staged(-1), 1, NO_DAMAGE, None)
        .expect("the next frame draws");
    let added = submitted.added.expect("the whole target is reported");
    assert_eq!(
        (added.left, added.top, added.right, added.bottom),
        (0.0, 0.0, f64::from(W), f64::from(H))
    );
    if let Some(completion) = submitted.completion {
        assert!(wait_fd(completion.as_fd(), 5000));
    }
}

#[test]
#[ignore = "needs a GPU"]
fn a_frame_lost_after_submission_is_redrawn_whole() {
    let (composer, _target) = composer_with_target();
    let whole = (0.0, 0.0, f64::from(W), f64::from(H));
    let rect = |submitted: &super::Submitted| {
        submitted
            .added
            .map(|added| (added.left, added.top, added.right, added.bottom))
    };
    let finish = |submitted: super::Submitted| {
        if let Some(completion) = submitted.completion {
            assert!(wait_fd(completion.as_fd(), 5000));
        }
    };
    // Drawn frames add nothing to the engine's damage.
    for _ in 0..2 {
        let drawn = composer
            .submit(&mut empty_staged(-1), 1, NO_DAMAGE, None)
            .expect("frame");
        assert_eq!(rect(&drawn), None);
        finish(drawn);
    }
    // Drawn, but its copy or handoff failed: the retry, with no new damage,
    // reports the whole target so every buffer slot is repaired.
    composer.frame_lost(-1);
    let retry = composer
        .submit(&mut empty_staged(-1), 1, NO_DAMAGE, None)
        .expect("retry");
    assert_eq!(rect(&retry), Some(whole));
    finish(retry);
}

#[test]
#[ignore = "needs a GPU"]
fn frames_without_a_completion_file_are_tracked_by_their_fence() {
    let (composer, _target) = composer_with_target();
    // Fill every frame, each known complete only by its fence.
    for _ in 0..super::MAX_FRAMES * 2 {
        let submitted = composer
            .submit(&mut empty_staged(-1), 1, NO_DAMAGE, None)
            .expect("frame");
        drop(submitted);
        let mut state = super::lock(&composer.state);
        for frame in &mut state.frames {
            frame.forget_completion();
        }
    }
    // Still usable, and the frames retire.
    let start = Instant::now();
    let submitted = composer
        .submit(&mut empty_staged(-1), 1, NO_DAMAGE, None)
        .expect("a frame completed by its fence");
    assert!(start.elapsed() < super::FRAME_WAIT);
    if let Some(completion) = submitted.completion {
        assert!(wait_fd(completion.as_fd(), 5000));
    }
    assert!(!composer.broken());
}

#[test]
#[ignore = "needs a GPU"]
fn a_stuck_gpu_returns_control_instead_of_hanging() {
    let (composer, _target) = composer_with_target();
    // Every frame in flight on a completion that never signals.
    let mut writers = Vec::new();
    {
        let mut state = super::lock(&composer.state);
        while state.frames.len() < super::MAX_FRAMES {
            let mut frame = Frame::new(&composer.gpu).expect("frame");
            let (read, write) = std::io::pipe().expect("pipe");
            frame.set_stuck(OwnedFd::from(read));
            writers.push(write);
            state.frames.push(frame);
        }
    }
    let start = Instant::now();
    let result = composer.submit(&mut empty_staged(-1), 1, NO_DAMAGE, None);
    let waited = start.elapsed();
    assert!(result.is_err(), "no frame was free");
    assert!(
        waited >= super::FRAME_WAIT && waited < super::FRAME_WAIT * 2,
        "{waited:?}"
    );
    assert!(!composer.broken());
    // The frames complete: the next submits.
    for frame in &mut super::lock(&composer.state).frames {
        frame.unstick();
    }
    drop(writers);
    let submitted = composer
        .submit(&mut empty_staged(-1), 1, NO_DAMAGE, None)
        .expect("a frame completed");
    if let Some(completion) = submitted.completion {
        assert!(wait_fd(completion.as_fd(), 5000));
    }
}

/// Run in its own test process with a second, differently driven GPU.
#[test]
#[ignore = "set DENIAL_COMPOSER_TEST_NODE and DENIAL_COMPOSER_TEST_UNUSED_NODE"]
fn compositor_leaves_the_other_render_node_closed() {
    use smithay::backend::allocator::format::FormatSet;
    use std::os::unix::fs::MetadataExt;

    let selected = std::fs::File::from(node());
    let selected_dev = selected.metadata().unwrap().rdev();
    let unused = std::env::var_os("DENIAL_COMPOSER_TEST_UNUSED_NODE").unwrap();
    let unused_dev = std::fs::metadata(&unused).unwrap().rdev();
    assert_ne!(selected_dev, unused_dev);
    device::sampled_client_formats(selected_dev, &FormatSet::default()).unwrap();
    let gpu = Gpu::new(selected.as_fd()).expect("compositor device");
    let unused_open = std::fs::read_dir("/proc/self/fd").unwrap().any(|fd| {
        fd.ok()
            .and_then(|fd| std::fs::metadata(fd.path()).ok())
            .is_some_and(|stat| stat.rdev() == unused_dev)
    });
    assert!(!unused_open, "compositor holds {unused:?}");

    // A client inheriting this process's environment can use the other GPU
    // while the compositor still owns its device.
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "clients_are_offered_only_layouts_the_composer_samples",
            "--ignored",
        ])
        .env("DENIAL_COMPOSER_TEST_NODE", unused)
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stdout)
    );
    drop(gpu);
}

#[test]
#[ignore = "needs a GPU"]
fn clients_are_offered_only_layouts_the_composer_samples() {
    use smithay::backend::allocator::Format;
    use smithay::backend::allocator::format::FormatSet;
    use std::os::unix::fs::MetadataExt;

    let device_number = std::fs::File::from(node())
        .metadata()
        .expect("render node metadata")
        .rdev();
    // No driver has this modifier: the vendor byte is unassigned.
    let unknown = Modifier::from(0x7f00_0000_0000_0001);
    let format = |code, modifier| Format { code, modifier };
    let offered: FormatSet = [
        format(Fourcc::Abgr8888, Modifier::Linear),
        format(Fourcc::Abgr8888, unknown),
        format(Fourcc::Abgr8888, Modifier::Invalid),
        format(Fourcc::Nv12, unknown),
    ]
    .into_iter()
    .collect();
    let sampled = super::device::sampled_client_formats(device_number, &offered)
        .expect("a Vulkan device behind the render node");
    let kept: Vec<Format> = sampled.iter().copied().collect();
    assert_eq!(
        kept,
        [
            format(Fourcc::Abgr8888, Modifier::Linear),
            format(Fourcc::Abgr8888, Modifier::Invalid),
            format(Fourcc::Nv12, unknown),
        ]
    );
}

#[test]
#[ignore = "needs a GPU"]
fn top_down_slice_copies_exactly() {
    check(false);
}

/// SHM pixels as the snapshot packs them: RGBA rows, top-down.
fn shm_frame(revision: u64, color: impl Fn(u32, u32) -> [u8; 4]) -> crate::ShmTextureFrame {
    let mut rgba = Vec::with_capacity((W * H * 4) as usize);
    for y in 0..H {
        for x in 0..W {
            rgba.extend_from_slice(&color(x, y));
        }
    }
    crate::ShmTextureFrame::new_owned(W, H, revision, rgba).expect("SHM frame")
}

#[test]
#[ignore = "needs a GPU"]
fn shm_upload_draws_exactly_and_is_overwritten() {
    let rig = rig(0, false);
    let image = rig.gpu.upload_image((W, H)).expect("upload image");
    let ndc = record::ndc_from_target(W, H);
    let rect = [0.0, 0.0, f64::from(W), f64::from(H)];
    let draws = [record::slice_blit(
        &SliceBlit {
            source: rect,
            destination: rect,
        },
        image.size,
        false,
        &ndc,
    )];
    let steps = [Step::Draws(Batch {
        image: Arc::clone(&image),
        look: Arc::clone(&rig.no_look),
        nearest: true,
        first: 0,
        count: 1,
        content: 0,
        damage_tracked: false,
        layers: None,
    })];
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    // The first upload goes into undefined contents, the second over what
    // the first left, as a cursor's next image does.
    let uploads = [
        (shm_frame(1, |_, _| [0x40, 0, 0, 0xff]), true),
        (shm_frame(2, pattern), false),
    ];
    for (serial, (pixels, fresh)) in uploads.into_iter().enumerate() {
        while !frame.idle() {
            std::thread::yield_now();
        }
        let upload = Upload {
            image: Arc::clone(&image),
            frame: pixels,
            fresh,
        };
        let done = frame
            .submit(
                serial as u64 + 1,
                &rig.target,
                &draws,
                &[],
                &[],
                &[],
                &[],
                &steps,
                &[upload],
                WHOLE,
                0,
                None,
                None,
                None,
            )
            .expect("submit");
        if let Some(done) = done {
            assert!(wait_fd(done.as_fd(), 5000), "submission did not complete");
        }
    }
    let (count, first) = mismatches(&rig.target_buffer);
    assert_eq!(count, 0, "first mismatch {first:?}");
}

#[test]
#[ignore = "needs a GPU"]
fn bottom_up_slice_copies_exactly() {
    check(true);
}

fn time(label: &str, slices: usize, bands: u32) {
    let rig = rig(slices, false);
    let (draws, batches) = scene(&rig, bands, false);
    let mut frames = vec![Frame::new(&rig.gpu).unwrap(), Frame::new(&rig.gpu).unwrap()];
    let mut cpu = Vec::with_capacity(2000);
    let mut serial = 0;
    for iteration in 0..2100 {
        let frame = &mut frames[iteration % 2];
        while !frame.idle() {
            std::thread::yield_now();
        }
        serial += 1;
        let started = Instant::now();
        let done = frame
            .submit(
                serial,
                &rig.target,
                &draws,
                &[],
                &[],
                &[],
                &[],
                &batches,
                &[],
                WHOLE,
                0,
                None,
                None,
                None,
            )
            .expect("submit");
        let spent = started.elapsed();
        drop(done);
        if iteration >= 100 {
            cpu.push(spent);
        }
    }
    for frame in &mut frames {
        while !frame.idle() {
            std::thread::yield_now();
        }
    }
    cpu.sort();
    let mean = cpu.iter().sum::<Duration>() / cpu.len() as u32;
    println!(
        "{label}: {} draws in {} batches, submit CPU mean {:.1} µs, p50 {:.1} µs, p99 {:.1} µs",
        draws.len(),
        batches.len(),
        mean.as_secs_f64() * 1e6,
        cpu[cpu.len() / 2].as_secs_f64() * 1e6,
        cpu[cpu.len() * 99 / 100].as_secs_f64() * 1e6,
    );
    let (count, first) = mismatches(&rig.target_buffer);
    assert_eq!(count, 0, "first mismatch {first:?}");
}

#[test]
#[ignore = "needs a GPU"]
fn submit_timing() {
    time("one slice", 1, 1);
    time("eight bands, one slice", 1, 8);
    time("eight bands, four slices", 4, 8);
}

/// A blur material over target pixels `rect`.
fn blur_material(rig: &Rig, rect: [f32; 4], sigma: f32) -> record::MaterialDraw {
    let material = Material {
        glass: None,
        sigma: [sigma; 2],
        blend_mode: denial_flutter_engine::scene::BLEND_SRC_OVER,
        bounds: Rect {
            left: rect[0],
            top: rect[1],
            right: rect[2],
            bottom: rect[3],
        },
        content_clip: None,
        backdrop_token: Some(1),
        backdrop_group: None,
        alpha_threshold: 0.0,
        frozen: None,
    };
    let local = EntryLocal {
        scene_from_local: Matrix3::IDENTITY,
        opacity: 1.0,
        clips: 0..0,
        sampling: Sampling::Linear,
        freeze: false,
    };
    record::material(
        &material,
        &local,
        ClipSpan::default(),
        &Matrix3::IDENTITY,
        rig.target.size,
    )
    .expect("supported material")
    .expect("visible material")
}

fn material_step(
    record: u32,
    plan: record::FrostPlan,
    frost: Option<Arc<Frost>>,
    fresh: bool,
    window: Option<WindowDraw>,
) -> Step {
    Step::Material(MaterialStep {
        record,
        plan,
        frost,
        fresh,
        below: 0,
        made: 0,
        frozen: None,
        shared_with_leader: None,
        chain_from: None,
        direct_source: None,
        visible: Vec::new(),
        window,
    })
}

fn window_draw(
    rig: &Rig,
    draw: u32,
    image: &Arc<Image>,
    opaque_surface: Option<[f32; 4]>,
) -> WindowDraw {
    WindowDraw {
        draw,
        image: Arc::clone(image),
        look: Arc::clone(&rig.no_look),
        nearest: true,
        content: 0,
        layers: None,
        opaque_surface,
    }
}

/// One backdrop slice plus a window draw over its material.
fn window_glass_scene(
    rig: &Rig,
    draw: record::Draw,
    plan: record::FrostPlan,
    frost: &Arc<Frost>,
    fresh: bool,
    client: &Arc<Image>,
    opaque_surface: Option<[f32; 4]>,
) -> (Vec<record::Draw>, Vec<Step>) {
    let (mut draws, mut steps) = scene(rig, 1, false);
    let index = draws.len() as u32;
    draws.push(draw);
    steps.push(material_step(
        0,
        plan,
        Some(Arc::clone(frost)),
        fresh,
        Some(window_draw(rig, index, client, opaque_surface)),
    ));
    (draws, steps)
}

/// One slice drawn whole, then a material over `rect`.
fn material_scene(
    rig: &Rig,
    rect: [f32; 4],
    sigma: f32,
    frost: &mut Option<Arc<Frost>>,
    fresh: bool,
) -> (Vec<record::Draw>, Vec<record::Glass>, Vec<Step>) {
    let (draws, mut steps) = scene(rig, 1, false);
    let record::MaterialDraw { glass, plan, .. } = blur_material(rig, rect, sigma);
    let frost = frost.get_or_insert_with(|| Arc::new(Frost::new(&rig.gpu, plan).expect("frost")));
    steps.push(material_step(0, plan, Some(Arc::clone(frost)), fresh, None));
    (draws, vec![glass], steps)
}

fn submit_and_wait(
    rig: &Rig,
    frame: &mut Frame,
    draws: &[record::Draw],
    glasses: &[record::Glass],
    steps: &[Step],
) {
    submit_area_and_wait(rig, frame, draws, glasses, steps, WHOLE);
}

/// Submits a frame that redraws `area` (left, top, right, bottom target
/// pixels, rows counting up from the bottom) and waits for it.
fn submit_area_and_wait(
    rig: &Rig,
    frame: &mut Frame,
    draws: &[record::Draw],
    glasses: &[record::Glass],
    steps: &[Step],
    area: [i32; 4],
) {
    submit_with_clips(rig, frame, 1, draws, glasses, &[], &[], steps, area);
}

#[allow(clippy::too_many_arguments)]
fn submit_with_clips(
    rig: &Rig,
    frame: &mut Frame,
    serial: u64,
    draws: &[record::Draw],
    glasses: &[record::Glass],
    clips: &[record::ClipRecord],
    edges: &[[f32; 4]],
    steps: &[Step],
    area: [i32; 4],
) {
    while !frame.idle() {
        std::thread::yield_now();
    }
    let done = frame
        .submit(
            serial,
            &rig.target,
            draws,
            glasses,
            clips,
            edges,
            &[],
            steps,
            &[],
            area,
            0,
            None,
            None,
            None,
        )
        .expect("submit");
    if let Some(done) = done {
        assert!(wait_fd(done.as_fd(), 5000), "submission did not complete");
    }
    assert!(frame.idle());
}

fn read_target(rig: &Rig) -> Vec<[u8; 4]> {
    snapshot(&rig.target_buffer)
}

/// Full-screen 4-edge path clip (coverage 1.0 everywhere) used to disable
/// flat-interior fast paths for bit-exact reference renders.
fn fullscreen_path_clip() -> ([record::ClipRecord; 1], [[f32; 4]; 4]) {
    let edges = [
        [0.0, 0.0, W as f32, 0.0],
        [W as f32, 0.0, W as f32, H as f32],
        [W as f32, H as f32, 0.0, H as f32],
        [0.0, H as f32, 0.0, 0.0],
    ];
    let clip = record::ClipRecord::path_clip([0.0, 0.0, W as f32, H as f32], 0, 4);
    ([clip], edges)
}

/// A material without blur shows exactly the pixels under it: the copy
/// out of the bottom-up target, its flip and the frost mapping line up.
#[test]
#[ignore = "needs a GPU"]
fn unblurred_material_reproduces_its_backdrop() {
    let rig = rig(1, false);
    assert!(rig.target.copyable, "the test target cannot be copied");
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let mut frost = None;
    for fresh in [true, false] {
        let (draws, glasses, steps) =
            material_scene(&rig, [37.0, 21.0, 201.0, 99.0], 0.0, &mut frost, fresh);
        submit_and_wait(&rig, &mut frame, &draws, &glasses, &steps);
        let (count, first) = mismatches(&rig.target_buffer);
        assert_eq!(count, 0, "fresh {fresh}: first mismatch {first:?}");
    }
}

/// Glass above a cover, drawn into a transparent overlay from the draw
/// above the cover: its frost is made from the backdrop, where the cover is
/// drawn, and the overlay holds the glass alone, the cover's pixels inside
/// it and nothing outside.
#[test]
#[ignore = "needs a GPU"]
fn glass_above_a_cover_reads_the_backdrop_into_a_transparent_overlay() {
    let rig = rig(1, false);
    let fd = node();
    let gbm = GbmDevice::new(DrmDeviceFd::new(smithay::utils::DeviceFd::from(fd))).expect("GBM");
    let overlay_buffer = allocate(&gbm);
    let overlay = rig
        .gpu
        .import(&overlay_buffer.export().unwrap(), Usage::Target, None)
        .expect("overlay import");
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let rect = [37.0, 21.0, 201.0, 99.0];
    let (draws, glasses, steps) = material_scene(&rig, rect, 0.0, &mut None, true);
    let Step::Material(material) = &steps[1] else {
        unreachable!("the scene's second step is its material");
    };
    let reads = material.plan.region;
    let done = frame
        .submit(
            1,
            &overlay,
            &draws,
            &glasses,
            &[],
            &[],
            &[],
            &steps,
            &[],
            WHOLE,
            1,
            Some((&rig.target, reads)),
            None,
            None,
        )
        .expect("submit");
    if let Some(done) = done {
        assert!(wait_fd(done.as_fd(), 5000), "submission did not complete");
    }
    assert!(frame.idle());
    let (glass, wrong) = overlay_buffer
        .map(0, 0, W, H, |mapping| {
            let stride = mapping.stride() as usize;
            let bytes = mapping.buffer();
            let (mut glass, mut wrong) = (0, None);
            for y in 0..H {
                for x in 0..W {
                    let at = y as usize * stride + x as usize * 4;
                    let got: [u8; 4] = bytes[at..at + 4].try_into().unwrap();
                    if got == [0; 4] {
                        continue;
                    }
                    glass += 1;
                    let inside = (37..201).contains(&x);
                    if got != pattern(x, H - 1 - y) || !inside {
                        wrong.get_or_insert((x, y, got));
                    }
                }
            }
            (glass, wrong)
        })
        .expect("map overlay");
    assert_eq!(wrong, None, "a pixel neither clear nor the cover's");
    assert_eq!(glass, 164 * 78, "the glass's pixels");
}

/// A blurred uniform color stays that color: the weights are normalized and
/// the edges clamp.
#[test]
#[ignore = "needs a GPU"]
fn blurred_uniform_color_is_unchanged() {
    let mut rig = rig(1, false);
    let color = [40, 120, 200, 255];
    fill_with(&mut rig.slices[0].0, |_, _| color);
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    for sigma in [6.0, 10.0, 18.0] {
        let mut frost = None;
        let (draws, glasses, steps) =
            material_scene(&rig, [30.0, 20.0, 220.0, 110.0], sigma, &mut frost, true);
        submit_and_wait(&rig, &mut frame, &draws, &glasses, &steps);
        let worst = rig
            .target_buffer
            .map(0, 0, W, H, |mapping| {
                let stride = mapping.stride() as usize;
                let bytes = mapping.buffer();
                let mut worst = 0u8;
                for y in 0..H as usize {
                    for x in 0..W as usize {
                        let at = y * stride + x * 4;
                        for channel in 0..4 {
                            worst = worst.max(bytes[at + channel].abs_diff(color[channel]));
                        }
                    }
                }
                worst
            })
            .expect("map target");
        assert!(worst <= 2, "sigma {sigma}: off by {worst}");
    }
}

#[test]
#[ignore = "needs a GPU"]
fn material_timing() {
    let rig = rig(1, false);
    let mut frames = vec![Frame::new(&rig.gpu).unwrap(), Frame::new(&rig.gpu).unwrap()];
    for (label, fresh) in [
        ("material, frost made", true),
        ("material, frost reused", false),
    ] {
        let mut frost = None;
        let (draws, glasses, steps) =
            material_scene(&rig, [30.0, 20.0, 220.0, 110.0], 10.0, &mut frost, fresh);
        // A reused frost must exist first.
        let (_, _, first) =
            material_scene(&rig, [30.0, 20.0, 220.0, 110.0], 10.0, &mut frost, true);
        submit_and_wait(&rig, &mut frames[0], &draws, &glasses, &first);
        let mut cpu = Vec::with_capacity(2000);
        for iteration in 0..2100 {
            let frame = &mut frames[iteration % 2];
            while !frame.idle() {
                std::thread::yield_now();
            }
            let started = Instant::now();
            let done = frame
                .submit(
                    iteration as u64 + 2,
                    &rig.target,
                    &draws,
                    &glasses,
                    &[],
                    &[],
                    &[],
                    &steps,
                    &[],
                    WHOLE,
                    0,
                    None,
                    None,
                    None,
                )
                .expect("submit");
            let spent = started.elapsed();
            drop(done);
            if iteration >= 100 {
                cpu.push(spent);
            }
        }
        for frame in &mut frames {
            while !frame.idle() {
                std::thread::yield_now();
            }
        }
        cpu.sort();
        let mean = cpu.iter().sum::<Duration>() / cpu.len() as u32;
        println!(
            "{label}: submit CPU mean {:.1} µs, p50 {:.1} µs, p99 {:.1} µs",
            mean.as_secs_f64() * 1e6,
            cpu[cpu.len() / 2].as_secs_f64() * 1e6,
            cpu[cpu.len() * 99 / 100].as_secs_f64() * 1e6,
        );
    }
}

/// The scene drawn whole, then `draw` from `frost`.
fn steps_with(
    rig: &Rig,
    draw: &record::MaterialDraw,
    frost: &Arc<Frost>,
    fresh: bool,
) -> (Vec<record::Draw>, Vec<Step>) {
    let (draws, mut steps) = scene(rig, 1, false);
    steps.push(material_step(
        0,
        draw.plan,
        Some(Arc::clone(frost)),
        fresh,
        None,
    ));
    (draws, steps)
}

/// The target pixel at memory row `row`.
fn pixel(buffer: &GbmBuffer, x: u32, row: u32) -> [u8; 4] {
    buffer
        .map(0, 0, W, H, |mapping| {
            let at = row as usize * mapping.stride() as usize + x as usize * 4;
            mapping.buffer()[at..at + 4].try_into().unwrap()
        })
        .expect("map target")
}

/// Black-tinted glass with one rounded corner, on a gray output buffer
/// whose root flips y as the engine's does: the glass draws, upright (its
/// rounded corner at the scene's top left, which is memory row 0's end of
/// the buffer).
#[test]
#[ignore = "needs a GPU"]
fn glass_on_a_flipped_output_is_upright() {
    let mut rig = rig(1, false);
    let gray = [128, 128, 128, 255];
    fill_with(&mut rig.slices[0].0, |_, _| gray);
    let material = record::tests::glass_material(
        [40.0, 20.0, 216.0, 108.0],
        [[40.0; 2], [0.0; 2], [0.0; 2], [0.0; 2]],
    );
    let draw = record::material(
        &material,
        &record::tests::plain_local(),
        ClipSpan::default(),
        &record::tests::flip(H),
        rig.target.size,
    )
    .expect("supported material")
    .expect("visible material");
    let frost = Arc::new(Frost::new(&rig.gpu, draw.plan).expect("frost"));
    let (draws, steps) = steps_with(&rig, &draw, &frost, true);
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    submit_and_wait(&rig, &mut frame, &draws, &[draw.glass], &steps);
    // Memory rows are scene rows on a flipped output.
    let dark = |color: [u8; 4]| color[..3].iter().all(|&c| c < 8);
    assert_eq!(
        pixel(&rig.target_buffer, 42, 22),
        gray,
        "scene top left is rounded"
    );
    assert!(
        dark(pixel(&rig.target_buffer, 42, 105)),
        "scene bottom left is square"
    );
    assert!(
        dark(pixel(&rig.target_buffer, 213, 22)),
        "scene top right is square"
    );
    assert!(dark(pixel(&rig.target_buffer, 128, 64)), "the glass draws");
    assert_eq!(pixel(&rig.target_buffer, 20, 64), gray, "outside the glass");
}

/// Scene coordinates of local point (x, y) turned by `angle` about the
/// target's centre, as the close animation turns a window.
fn turned(angle: f32, x: f32, y: f32) -> (u32, u32) {
    let (c, s) = (angle.cos(), angle.sin());
    let (cx, cy) = (W as f32 * 0.5, H as f32 * 0.5);
    let (dx, dy) = (x - cx, y - cy);
    (
        (c * dx - s * dy + cx).round() as u32,
        (s * dx + c * dy + cy).round() as u32,
    )
}

fn turned_local(angle: f32) -> EntryLocal {
    let (c, s) = (angle.cos(), angle.sin());
    let (cx, cy) = (W as f32 * 0.5, H as f32 * 0.5);
    EntryLocal {
        scene_from_local: Matrix3([
            c,
            -s,
            cx - c * cx + s * cy,
            s,
            c,
            cy - s * cx - c * cy,
            0.0,
            0.0,
            1.0,
        ]),
        ..record::tests::plain_local()
    }
}

/// Black glass with one rounded corner, turned: it draws in its own frame,
/// so its rounded corner turns with it and the corners of its target bounds
/// keep the scene.
#[test]
#[ignore = "needs a GPU"]
fn turned_glass_draws_in_its_own_frame() {
    let mut rig = rig(1, false);
    let gray = [128, 128, 128, 255];
    fill_with(&mut rig.slices[0].0, |_, _| gray);
    let material = record::tests::glass_material(
        [40.0, 20.0, 216.0, 108.0],
        [[40.0; 2], [0.0; 2], [0.0; 2], [0.0; 2]],
    );
    let angle = 0.3;
    let draw = record::material(
        &material,
        &turned_local(angle),
        ClipSpan::default(),
        &record::tests::flip(H),
        rig.target.size,
    )
    .expect("supported material")
    .expect("visible material");
    let frost = Arc::new(Frost::new(&rig.gpu, draw.plan).expect("frost"));
    let (draws, steps) = steps_with(&rig, &draw, &frost, true);
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    submit_and_wait(&rig, &mut frame, &draws, &[draw.glass], &steps);
    let dark = |color: [u8; 4]| color[..3].iter().all(|&c| c < 8);
    // Memory rows are scene rows on a flipped output.
    let at = |(x, y): (u32, u32)| pixel(&rig.target_buffer, x, y);
    assert!(dark(at(turned(angle, 128.0, 64.0))), "the glass draws");
    assert!(
        dark(at(turned(angle, 208.0, 28.0))),
        "the square corner turned with the glass"
    );
    assert_eq!(
        at(turned(angle, 45.0, 25.0)),
        gray,
        "the rounded corner turned with the glass"
    );
    assert_eq!(
        at(turned(angle, 128.0, 10.0)),
        gray,
        "above the turned top edge, within the target bounds"
    );
}

/// A turned blur covers its own rectangle: the corners of its target
/// bounds keep the scene unblurred.
#[test]
#[ignore = "needs a GPU"]
fn turned_blur_covers_its_own_rectangle() {
    let mut rig = rig(1, false);
    let checker = |x: u32, y: u32| {
        if ((x / 8) + (y / 8)) % 2 == 0 {
            [0, 0, 0, 255]
        } else {
            [255, 255, 255, 255]
        }
    };
    fill_with(&mut rig.slices[0].0, checker);
    let mut material = record::tests::glass_material([40.0, 20.0, 216.0, 108.0], [[0.0; 2]; 4]);
    material.glass = None;
    material.sigma = [8.0; 2];
    let angle = 0.3;
    let draw = record::material(
        &material,
        &turned_local(angle),
        ClipSpan::default(),
        &record::tests::flip(H),
        rig.target.size,
    )
    .expect("supported material")
    .expect("visible material");
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let at = |(x, y): (u32, u32)| pixel(&rig.target_buffer, x, y);
    // The scene alone, for what the blur must leave untouched.
    let (draws, steps) = scene(&rig, 1, false);
    submit_and_wait(&rig, &mut frame, &draws, &[], &steps);
    let outside = turned(angle, 128.0, 10.0);
    let unblurred = at(outside);
    let frost = Arc::new(Frost::new(&rig.gpu, draw.plan).expect("frost"));
    let (draws, steps) = steps_with(&rig, &draw, &frost, true);
    submit_and_wait(&rig, &mut frame, &draws, &[draw.glass], &steps);
    let centre = at(turned(angle, 128.0, 64.0));
    assert!(
        (60..=200).contains(&centre[0]),
        "the blur averages the checker: {centre:?}"
    );
    assert_eq!(at(outside), unblurred, "outside the turned rectangle");
}

/// A blur over a stripe that moves: a reused frost keeps the old stripe,
/// a fresh one shows the new one.
#[test]
#[ignore = "needs a GPU"]
fn frost_is_kept_or_remade_as_asked() {
    let mut rig = rig(1, false);
    let stripe = |at: u32| {
        move |x: u32, _| {
            if (at..at + 12).contains(&x) {
                [255, 255, 255, 255]
            } else {
                [0, 0, 0, 255]
            }
        }
    };
    let draw = blur_material(&rig, [37.0, 21.0, 211.0, 99.0], 6.0);
    let frost = Arc::new(Frost::new(&rig.gpu, draw.plan).expect("frost"));
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let mut brightness = |at: u32, fresh: bool| {
        fill_with(&mut rig.slices[0].0, stripe(at));
        let (draws, steps) = steps_with(&rig, &draw, &frost, fresh);
        submit_and_wait(&rig, &mut frame, &draws, &[draw.glass], &steps);
        (
            pixel(&rig.target_buffer, 86, 60)[0],
            pixel(&rig.target_buffer, 156, 60)[0],
        )
    };
    let (old, new) = brightness(80, true);
    assert!(old > 60 && new < 4, "first frame: {old}, {new}");
    let (old, new) = brightness(150, false);
    assert!(old > 60 && new < 4, "reused frost: {old}, {new}");
    let (old, new) = brightness(150, true);
    assert!(old < 4 && new > 60, "fresh frost: {old}, {new}");
}

/// A frost made in images with room, after a larger white frost filled
/// them, draws as one made in images of its own size: its passes and glass
/// read its texels only. The regions are the materials themselves, as a
/// window's exact frost, so taps at the edges reach past the texels.
#[test]
#[ignore = "needs a GPU"]
fn a_frost_in_roomy_images_matches_an_exact_one() {
    let mut rig = rig(1, false);
    let rect = [37.0, 21.0, 211.0, 99.0];
    // A white stripe across the material's right edge.
    let stripe = |x: u32, _| {
        if (196..204).contains(&x) {
            [255, 255, 255, 255]
        } else {
            [0, 0, 0, 255]
        }
    };
    let exact_region = |rig: &Rig, rect: [f32; 4]| {
        let mut draw = blur_material(rig, rect, 6.0);
        draw.plan.region = rect.map(|value| value as i32);
        draw
    };
    let draw = exact_region(&rig, rect);
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let mut image = |rig: &mut Rig, frost: &Arc<Frost>, draw: &record::MaterialDraw| {
        let mut glass = draw.glass;
        glass.place_frost(&draw.plan, frost.last_storage());
        let (draws, steps) = steps_with(rig, draw, frost, true);
        submit_and_wait(rig, &mut frame, &draws, &[glass], &steps);
        let mut pixels = Vec::new();
        for row in 0..H {
            for x in 0..W {
                pixels.push(pixel(&rig.target_buffer, x, row));
            }
        }
        pixels
    };
    fill_with(&mut rig.slices[0].0, stripe);
    let exact = Arc::new(Frost::new(&rig.gpu, draw.plan).expect("frost"));
    let expected = image(&mut rig, &exact, &draw);
    // Fill the roomy images white past the smaller plan's texels.
    let larger = exact_region(&rig, [30.0, 15.0, 225.0, 110.0]);
    let roomy = Arc::new(Frost::with_room(&rig.gpu, larger.plan).expect("frost"));
    assert!(
        roomy.fits(&draw.plan),
        "the smaller plan fits the larger room"
    );
    assert!(roomy.last_storage() != exact.last_storage());
    fill_with(&mut rig.slices[0].0, |_, _| [255, 255, 255, 255]);
    image(&mut rig, &roomy, &larger);
    fill_with(&mut rig.slices[0].0, stripe);
    let got = image(&mut rig, &roomy, &draw);
    let worst = expected
        .iter()
        .zip(&got)
        .map(|(a, b)| (0..4).map(|c| a[c].abs_diff(b[c])).max().unwrap())
        .max()
        .unwrap();
    assert!(worst <= 1, "largest channel difference {worst}");
}

/// A half-transparent black client over a white scene, with black glass
/// behind it: above the threshold the glass shows through the client
/// (dark); below it the client composites plainly (mid gray).
#[test]
#[ignore = "needs a GPU"]
fn window_shows_its_material_above_the_threshold() {
    use denial_flutter_engine::scene::WindowStyle;
    let mut rig = rig(2, false);
    fill_with(&mut rig.slices[0].0, |_, _| [255, 255, 255, 255]);
    // Premultiplied black at half alpha.
    fill_with(&mut rig.slices[1].0, |_, _| [0, 0, 0, 128]);
    let rect = Rect {
        left: 40.0,
        top: 20.0,
        right: 216.0,
        bottom: 108.0,
    };
    let style = WindowStyle {
        bounds: rect,
        content_bounds: rect,
        material_bounds: None,
        radius: 0.0,
        frame_color: 0,
        direct_texture: true,
    };
    let local = record::tests::plain_local();
    let client = Arc::clone(&rig.slices[1].1);
    let placement = record::Placement::new(rect, client.size, None).expect("placement");
    let draw = record::window(
        &local,
        ClipSpan::default(),
        &record::ndc_from_target(W, H),
        &style,
        &Matrix3::IDENTITY,
        1.0,
        Some((&placement, client.size)),
    )
    .expect("window draw");
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let mut center = |threshold: f32| {
        let mut material = record::tests::glass_material(
            [rect.left, rect.top, rect.right, rect.bottom],
            [[0.0; 2]; 4],
        );
        material.alpha_threshold = threshold;
        let behind = record::window_material(
            &material,
            None,
            &local,
            ClipSpan::default(),
            &Matrix3::IDENTITY,
            rig.target.size,
        )
        .expect("supported material")
        .expect("visible material");
        let frost = Arc::new(Frost::new(&rig.gpu, behind.plan).expect("frost"));
        let (draws, steps) =
            window_glass_scene(&rig, draw.with_glass(0), behind.plan, &frost, true, &client, None);
        submit_and_wait(&rig, &mut frame, &draws, &[behind.glass], &steps);
        // Target row 64 is memory row H - 1 - 64.
        (
            pixel(&rig.target_buffer, 128, H - 1 - 64),
            pixel(&rig.target_buffer, 20, H - 1 - 64),
        )
    };
    let (inside, outside) = center(0.2);
    assert!(
        inside[..3].iter().all(|&c| c < 8),
        "glass behind the client: {inside:?}"
    );
    assert_eq!(outside, [255, 255, 255, 255]);
    let (inside, _) = center(0.6);
    assert!(
        inside[..3].iter().all(|&c| c.abs_diff(127) <= 2),
        "below the threshold the client composites plainly: {inside:?}"
    );
}

/// A half-transparent dark red client over black, through an inverting
/// look: graded in straight color and premultiplied again, as GLES grades
/// its copy.
#[test]
#[ignore = "needs a GPU"]
fn window_client_is_graded_through_its_look() {
    use denial_flutter_engine::scene::WindowStyle;
    let mut rig = rig(2, false);
    fill_with(&mut rig.slices[0].0, |_, _| [0, 0, 0, 255]);
    // Premultiplied: straight (0.5, 0, 0) at half alpha.
    fill_with(&mut rig.slices[1].0, |_, _| [64, 0, 0, 128]);
    // Two entries per axis, red fastest: each entry is its own inverse.
    let mut texels = Vec::new();
    for b in 0..2 {
        for g in 0..2 {
            for r in 0..2 {
                texels.extend([1.0 - r as f32, 1.0 - g as f32, 1.0 - b as f32, 1.0]);
            }
        }
    }
    let invert = rig.gpu.look_image(2, &texels).expect("look");
    let rect = Rect {
        left: 40.0,
        top: 20.0,
        right: 216.0,
        bottom: 108.0,
    };
    let style = WindowStyle {
        bounds: rect,
        content_bounds: rect,
        material_bounds: None,
        radius: 0.0,
        frame_color: 0,
        direct_texture: true,
    };
    let client = Arc::clone(&rig.slices[1].1);
    let placement = record::Placement::new(rect, client.size, None).expect("placement");
    let draw = record::window(
        &record::tests::plain_local(),
        ClipSpan::default(),
        &record::ndc_from_target(W, H),
        &style,
        &Matrix3::IDENTITY,
        1.0,
        Some((&placement, client.size)),
    )
    .expect("window draw");
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let mut center = |look: Option<&Arc<Image>>| {
        let (mut draws, mut steps) = scene(&rig, 1, false);
        let index = draws.len() as u32;
        draws.push(draw.with_look(look.is_some()));
        steps.push(Step::Draws(Batch {
            image: Arc::clone(&client),
            look: Arc::clone(look.unwrap_or(&rig.no_look)),
            nearest: true,
            first: index,
            count: 1,
            content: 0,
            damage_tracked: false,
            layers: None,
        }));
        submit_and_wait(&rig, &mut frame, &draws, &[], &steps);
        pixel(&rig.target_buffer, 128, H - 1 - 64)
    };
    let plain = center(None);
    assert!(
        plain[0].abs_diff(64) <= 1 && plain[1] < 2 && plain[2] < 2,
        "no look: {plain:?}"
    );
    let graded = center(Some(&invert));
    assert!(
        graded[0].abs_diff(64) <= 2 && graded[1].abs_diff(128) <= 2 && graded[2].abs_diff(128) <= 2,
        "inverted at half alpha: {graded:?}"
    );
}

/// A slice drawn through twelve nested clips, which no longer fit in a draw
/// record: the clip buffer holds them after three unrelated clips that
/// would hide everything, so the draw must read its own run.
#[test]
#[ignore = "needs a GPU"]
fn a_draw_reads_any_number_of_clips_from_its_own_run() {
    use denial_flutter_engine::scene::Clip;
    let rig = rig(1, false);
    let (mut draws, batches) = scene(&rig, 1, false);
    let rect = |inset: f32| Clip {
        scene_to_clip: Matrix3::IDENTITY,
        rect: Rect {
            left: inset,
            top: inset,
            right: W as f32 - inset,
            bottom: H as f32 - inset,
        },
        radii: [[0.0; 2]; 4],
        path: None,
    };
    let hidden = [Clip {
        rect: Rect {
            left: 0.0,
            top: 0.0,
            right: 0.0,
            bottom: 0.0,
        },
        ..rect(0.0)
    }; 3];
    let nested: Vec<Clip> = (0..12).map(|inset| rect(inset as f32)).collect();
    let mut clips = Vec::new();
    let first = record::intern_clips(&hidden, ClipSpan::default(), &mut clips);
    let span = record::intern_clips(&nested, first, &mut clips);
    assert_eq!((span.first, span.count, clips.len()), (3, 12, 15));
    record::inside_material(&mut draws[0], span, 1.0, &Matrix3::IDENTITY);
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    submit_with_clips(&rig, &mut frame, 1, &draws, &[], &clips, &[], &batches, WHOLE);
    let inside = |x: u32, row: u32| (11..W - 11).contains(&x) && (11..H - 11).contains(&row);
    let mut wrong = None;
    rig.target_buffer
        .map(0, 0, W, H, |mapping| {
            for row in 0..H {
                for x in 0..W {
                    let at = row as usize * mapping.stride() as usize + x as usize * 4;
                    let got: [u8; 4] = mapping.buffer()[at..at + 4].try_into().unwrap();
                    let shown = got[3] != 0;
                    if shown != inside(x, row) && wrong.is_none() {
                        wrong = Some((x, row, got));
                    }
                }
            }
        })
        .expect("map target");
    assert_eq!(wrong, None, "first pixel on the wrong side of the clips");
}

/// A native window's layers merged into its image before the frame draws,
/// as the GLES pass merges them: an opaque full layer; over it a
/// half-transparent one at half opacity, turned half a turn; and one whose
/// right half reaches past its buffer, which leaves the layer below as it
/// is there. The frame then copies the merged image into the target.
#[test]
#[ignore = "needs a GPU"]
fn native_window_layers_merge_as_the_gles_pass() {
    let rig = rig(0, false);
    let layer = |size: (u32, u32), color: &dyn Fn(u32, u32) -> [u8; 4]| {
        let mut rgba = Vec::with_capacity((size.0 * size.1 * 4) as usize);
        for y in 0..size.1 {
            for x in 0..size.0 {
                rgba.extend_from_slice(&color(x, y));
            }
        }
        let frame = crate::ShmTextureFrame::new_owned(size.0, size.1, 1, rgba).expect("SHM frame");
        let image = rig.gpu.upload_image(size).expect("layer image");
        (image, frame)
    };
    // Premultiplied: color at most alpha.
    let top = |x: u32, y: u32| [(x * 2) as u8, (y * 4) as u8, 0, 128];
    let (below, below_pixels) = layer((W, H), &pattern);
    let (above, above_pixels) = layer((64, 32), &top);
    let limits = |(w, h): (u32, u32)| {
        let (w, h) = (w as f32, h as f32);
        [0.5 / w, 0.5 / h, 1.0 - 0.5 / w, 1.0 - 0.5 / h]
    };
    let merged = rig.gpu.merge_image((W, H)).expect("merge image");
    let ndc = record::ndc_from_target(W, H);
    let rect = [0.0, 0.0, f64::from(W), f64::from(H)];
    let draws = [
        record::merged_layer(
            (W, H),
            [0.0, 0.0, W as f32, H as f32],
            [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            limits((W, H)),
            1.0,
        )
        .expect("lower layer"),
        record::merged_layer(
            (W, H),
            [32.0, 16.0, 96.0, 48.0],
            [[1.0, 1.0], [0.0, 1.0], [1.0, 0.0]],
            limits((64, 32)),
            0.5,
        )
        .expect("upper layer"),
        record::merged_layer(
            (W, H),
            [128.0, 80.0, 256.0, 112.0],
            [[0.0, 0.0], [2.0, 0.0], [0.0, 1.0]],
            limits((64, 32)),
            1.0,
        )
        .expect("layer past its buffer"),
        record::slice_blit(
            &SliceBlit {
                source: rect,
                destination: rect,
            },
            merged.size,
            false,
            &ndc,
        ),
    ];
    let batch = |image: &Arc<Image>, nearest: bool, first: u32| Batch {
        image: Arc::clone(image),
        look: Arc::clone(&rig.no_look),
        nearest,
        first,
        count: 1,
        content: 0,
        damage_tracked: false,
        layers: None,
    };
    let merges = [Merge {
        image: Arc::clone(&merged),
        batches: vec![batch(&below, false, 0), {
            let mut both = batch(&above, false, 1);
            both.count = 2;
            both
        }],
        area: None,
    }];
    let steps = [Step::Draws(batch(&merged, true, 3))];
    let uploads = [
        Upload {
            image: Arc::clone(&below),
            frame: below_pixels,
            fresh: true,
        },
        Upload {
            image: Arc::clone(&above),
            frame: above_pixels,
            fresh: true,
        },
    ];
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let done = frame
        .submit(
            1,
            &rig.target,
            &draws,
            &[],
            &[],
            &[],
            &merges,
            &steps,
            &uploads,
            WHOLE,
            0,
            None,
            None,
            None,
        )
        .expect("submit");
    if let Some(done) = done {
        assert!(wait_fd(done.as_fd(), 5000), "submission did not complete");
    }
    let expected = |x: u32, y: u32| -> [f32; 4] {
        let below = pattern(x, y).map(|c| f32::from(c) / 255.0);
        if (128..192).contains(&x) && (80..112).contains(&y) {
            let above = top(x - 128, y - 80).map(|c| f32::from(c) / 255.0);
            return std::array::from_fn(|c| above[c] + below[c] * (1.0 - above[3]));
        }
        if !((32..96).contains(&x) && (16..48).contains(&y)) {
            return below;
        }
        // Half a turn: the layer's last texel at the quad's first pixel.
        let above = top(63 - (x - 32), 31 - (y - 16)).map(|c| f32::from(c) / 255.0 * 0.5);
        std::array::from_fn(|c| above[c] + below[c] * (1.0 - above[3]))
    };
    let first_wrong = |expected: &dyn Fn(u32, u32) -> [f32; 4]| {
        let mut wrong = None;
        rig.target_buffer
            .map(0, 0, W, H, |mapping| {
                for row in 0..H {
                    for x in 0..W {
                        let at = row as usize * mapping.stride() as usize + x as usize * 4;
                        let got: [u8; 4] = mapping.buffer()[at..at + 4].try_into().unwrap();
                        // A top-down image lands bottom-up in the target.
                        let want = expected(x, H - 1 - row).map(|c| (c * 255.0).round() as i32);
                        let off = (0..4).any(|c| (i32::from(got[c]) - want[c]).abs() > 1);
                        if off && wrong.is_none() {
                            wrong = Some((x, row, got, want));
                        }
                    }
                }
            })
            .expect("map target");
        wrong
    };
    assert_eq!(
        first_wrong(&expected),
        None,
        "first pixel off by more than one"
    );

    // Drawn again within an area, without the upper layer: the area shows
    // the layer below, and the rest of the image stays as it was.
    let area = [40, 20, 30, 20];
    let merges = [Merge {
        image: Arc::clone(&merged),
        batches: vec![batch(&below, false, 0)],
        area: Some(area),
    }];
    assert!(frame.idle());
    let done = frame
        .submit(
            2,
            &rig.target,
            &draws,
            &[],
            &[],
            &[],
            &merges,
            &steps,
            &[],
            WHOLE,
            0,
            None,
            None,
            None,
        )
        .expect("submit");
    if let Some(done) = done {
        assert!(wait_fd(done.as_fd(), 5000), "submission did not complete");
    }
    let in_area = |x: u32, y: u32| {
        (area[0]..area[0] + area[2]).contains(&x) && (area[1]..area[1] + area[3]).contains(&y)
    };
    let expected_after = |x: u32, y: u32| match in_area(x, y) {
        true => pattern(x, y).map(|c| f32::from(c) / 255.0),
        false => expected(x, y),
    };
    assert_eq!(
        first_wrong(&expected_after),
        None,
        "first pixel off by more than one after a partial merge"
    );
}

/// The layers of `native_window_layers_merge_as_the_gles_pass`, drawn from
/// their own images by one draw each time: as a texture, as a window and
/// as a window over its material. The target shows what the merged image
/// would, and nothing is merged.
#[test]
#[ignore = "needs a GPU"]
fn native_window_layers_draw_without_a_merge() {
    use denial_flutter_engine::scene::WindowStyle;
    let rig = rig(1, false);
    assert!(rig.gpu.layered(), "the GPU passes the layered varyings");
    let layer = |size: (u32, u32), color: &dyn Fn(u32, u32) -> [u8; 4]| {
        let mut rgba = Vec::with_capacity((size.0 * size.1 * 4) as usize);
        for y in 0..size.1 {
            for x in 0..size.0 {
                rgba.extend_from_slice(&color(x, y));
            }
        }
        let frame = crate::ShmTextureFrame::new_owned(size.0, size.1, 1, rgba).expect("SHM frame");
        let image = rig.gpu.upload_image(size).expect("layer image");
        (image, frame)
    };
    // Premultiplied: color at most alpha.
    let top = |x: u32, y: u32| [(x * 2) as u8, (y * 4) as u8, 0, 128];
    let (below, below_pixels) = layer((W, H), &pattern);
    let (above, above_pixels) = layer((64, 32), &top);
    let limits = |(w, h): (u32, u32)| {
        let (w, h) = (w as f32, h as f32);
        [0.5 / w, 0.5 / h, 1.0 - 0.5 / w, 1.0 - 0.5 / h]
    };
    let layers = [
        record::Layer {
            quad: [0.0, 0.0, W as f32, H as f32],
            uv: [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            limits: limits((W, H)),
            opacity: 1.0,
        },
        // Half a turn, at half opacity.
        record::Layer {
            quad: [32.0, 16.0, 96.0, 48.0],
            uv: [[1.0, 1.0], [0.0, 1.0], [1.0, 0.0]],
            limits: limits((64, 32)),
            opacity: 0.5,
        },
        // Its right half reaches past its buffer.
        record::Layer {
            quad: [128.0, 80.0, 256.0, 112.0],
            uv: [[0.0, 0.0], [2.0, 0.0], [0.0, 1.0]],
            limits: limits((64, 32)),
            opacity: 1.0,
        },
    ];
    let further: device::Layers =
        Arc::new([Arc::clone(&above), Arc::clone(&above), Arc::clone(&below)]);
    let whole = Rect {
        left: 0.0,
        top: 0.0,
        right: W as f32,
        bottom: H as f32,
    };
    let ndc = record::ndc_from_target(W, H);
    let local = record::tests::plain_local();
    let placement = record::Placement::new(whole, (W, H), None).expect("placement");
    // The records of the further layers first, then the draw that names
    // them.
    let records = |mut draw: record::Draw| {
        let (further, kept) = record::layered(&mut draw, (W, H), &layers, None).expect("layered draw");
        assert_eq!(kept, [true, true, true, false]);
        draw.set_layers(0);
        let mut draws = further.to_vec();
        draws.push(draw);
        draws
    };
    let style = WindowStyle {
        bounds: whole,
        content_bounds: whole,
        material_bounds: None,
        radius: 0.0,
        frame_color: 0,
        direct_texture: true,
    };
    let window = record::window(
        &local,
        ClipSpan::default(),
        &ndc,
        &style,
        &Matrix3::IDENTITY,
        1.0,
        Some((&placement, (W, H))),
    )
    .expect("window draw");
    let expected = |x: u32, y: u32| -> [f32; 4] {
        let below = pattern(x, y).map(|c| f32::from(c) / 255.0);
        if (128..192).contains(&x) && (80..112).contains(&y) {
            let above = top(x - 128, y - 80).map(|c| f32::from(c) / 255.0);
            return std::array::from_fn(|c| above[c] + below[c] * (1.0 - above[3]));
        }
        if !((32..96).contains(&x) && (16..48).contains(&y)) {
            return below;
        }
        // Half a turn: the layer's last texel at the quad's first pixel.
        let above = top(63 - (x - 32), 31 - (y - 16)).map(|c| f32::from(c) / 255.0 * 0.5);
        std::array::from_fn(|c| above[c] + below[c] * (1.0 - above[3]))
    };
    let first_wrong = || {
        let mut wrong = None;
        rig.target_buffer
            .map(0, 0, W, H, |mapping| {
                for row in 0..H {
                    for x in 0..W {
                        let at = row as usize * mapping.stride() as usize + x as usize * 4;
                        let got: [u8; 4] = mapping.buffer()[at..at + 4].try_into().unwrap();
                        // Target row y is memory row H - 1 - y.
                        let want = expected(x, H - 1 - row).map(|c| (c * 255.0).round() as i32);
                        let off = (0..4).any(|c| (i32::from(got[c]) - want[c]).abs() > 1);
                        if off && wrong.is_none() {
                            wrong = Some((x, row, got, want));
                        }
                    }
                }
            })
            .expect("map target");
        wrong
    };
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let mut serial = 0;
    let mut submit =
        |draws: &[record::Draw], glasses: &[record::Glass], steps: &[Step], uploads: &[Upload]| {
            serial += 1;
            assert!(frame.idle());
            let done = frame
                .submit(
                    serial,
                    &rig.target,
                    draws,
                    glasses,
                    &[],
                    &[],
                    &[],
                    steps,
                    uploads,
                    WHOLE,
                    0,
                    None,
                    None,
                    None,
                )
                .expect("submit");
            if let Some(done) = done {
                assert!(wait_fd(done.as_fd(), 5000), "submission did not complete");
            }
        };
    let batch = |first: u32| Batch {
        image: Arc::clone(&below),
        look: Arc::clone(&rig.no_look),
        nearest: false,
        first,
        count: 1,
        content: 0,
        damage_tracked: false,
        layers: Some(Arc::clone(&further)),
    };

    // A texture.
    let texture = record::texture(&local, ClipSpan::default(), &ndc, &placement, (W, H))
        .expect("texture draw");
    let uploads = [
        Upload {
            image: Arc::clone(&below),
            frame: below_pixels,
            fresh: true,
        },
        Upload {
            image: Arc::clone(&above),
            frame: above_pixels,
            fresh: true,
        },
    ];
    submit(&records(texture), &[], &[Step::Draws(batch(3))], &uploads);
    assert_eq!(
        first_wrong(),
        None,
        "texture: first pixel off by more than one"
    );

    // A window. Every frame clears the target first.
    submit(&records(window), &[], &[Step::Draws(batch(3))], &[]);
    assert_eq!(
        first_wrong(),
        None,
        "window: first pixel off by more than one"
    );

    // A window over its material: opaque, so the material stays behind it.
    let material = record::tests::glass_material([0.0, 0.0, W as f32, H as f32], [[0.0; 2]; 4]);
    let behind = record::window_material(
        &material,
        None,
        &local,
        ClipSpan::default(),
        &Matrix3::IDENTITY,
        rig.target.size,
    )
    .expect("supported material")
    .expect("visible material");
    let frost = Arc::new(Frost::new(&rig.gpu, behind.plan).expect("frost"));
    let (mut draws, mut steps) = scene(&rig, 1, false);
    let first = draws.len() as u32;
    draws.extend(records(window.with_glass(0)));
    draws[first as usize + 3].set_layers(first);
    steps.push(material_step(
        0,
        behind.plan,
        Some(frost),
        true,
        Some(WindowDraw {
            nearest: false,
            layers: Some(Arc::clone(&further)),
            ..window_draw(&rig, first + 3, &below, None)
        }),
    ));
    submit(&draws, &[behind.glass], &steps, &[]);
    assert_eq!(
        first_wrong(),
        None,
        "window over its material: first pixel off by more than one"
    );
}

/// A slice drawn through a path clip, a five-pointed star drawn in one
/// stroke whose edges cross, in a space shifted from the scene: under the
/// nonzero rule its centre is in, under even-odd out, and a path without
/// edges hides everything. Each pixel is in when its centre is, as the
/// engine's single-sample stencil fill decides.
#[test]
#[ignore = "needs a GPU"]
fn a_path_clip_fills_by_its_rule_at_pixel_centres() {
    use denial_flutter_engine::scene::{Clip, ClipPath};
    let rig = rig(1, false);
    let shift = [10.0f32, 5.0];
    let star: Vec<[f64; 2]> = (0..5)
        .map(|k| {
            let angle = f64::from(k) * 144f64.to_radians() + 0.05;
            [
                128.37 + f64::from(shift[0]) + 60.0 * angle.sin(),
                64.21 + f64::from(shift[1]) - 60.0 * angle.cos(),
            ]
        })
        .collect();
    let edges: Vec<[f32; 4]> = (0..5)
        .map(|k| {
            let (a, b) = (star[k], star[(k + 1) % 5]);
            [a[0] as f32, a[1] as f32, b[0] as f32, b[1] as f32]
        })
        .collect();
    // The rule at a scene point, in f64.
    let inside = |x: f64, y: f64, even_odd: bool| {
        let (x, y) = (x + f64::from(shift[0]), y + f64::from(shift[1]));
        let mut winding = 0i32;
        for k in 0..5 {
            let (a, b) = (star[k], star[(k + 1) % 5]);
            if (a[1] <= y) != (b[1] <= y) && a[0] + (y - a[1]) * (b[0] - a[0]) / (b[1] - a[1]) > x {
                winding += if b[1] > a[1] { 1 } else { -1 };
            }
        }
        if even_odd {
            winding & 1 != 0
        } else {
            winding != 0
        }
    };
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    for (path, expect) in [
        (
            ClipPath {
                first: 0,
                count: 5,
                even_odd: false,
            },
            Some(false),
        ),
        (
            ClipPath {
                first: 0,
                count: 5,
                even_odd: true,
            },
            Some(true),
        ),
        (
            ClipPath {
                first: 0,
                count: 0,
                even_odd: false,
            },
            None,
        ),
    ] {
        let (mut draws, batches) = scene(&rig, 1, false);
        let clip = Clip {
            scene_to_clip: Matrix3([1.0, 0.0, shift[0], 0.0, 1.0, shift[1], 0.0, 0.0, 1.0]),
            rect: Rect {
                left: 0.0,
                top: 0.0,
                right: 400.0,
                bottom: 200.0,
            },
            radii: [[0.0; 2]; 4],
            path: Some(path),
        };
        let mut clips = Vec::new();
        let span = record::intern_clips(&[clip], ClipSpan::default(), &mut clips);
        record::inside_material(&mut draws[0], span, 1.0, &Matrix3::IDENTITY);
        submit_with_clips(&rig, &mut frame, 1, &draws, &[], &clips, &edges, &batches, WHOLE);
        let mut wrong = None;
        let mut shown_count = 0;
        rig.target_buffer
            .map(0, 0, W, H, |mapping| {
                for row in 0..H {
                    // Targets are bottom-up in memory.
                    let y = H - 1 - row;
                    for x in 0..W {
                        let at = row as usize * mapping.stride() as usize + x as usize * 4;
                        let got: [u8; 4] = mapping.buffer()[at..at + 4].try_into().unwrap();
                        let shown = got[3] != 0;
                        shown_count += usize::from(shown);
                        let wanted = expect.is_some_and(|even_odd| {
                            inside(f64::from(x) + 0.5, f64::from(y) + 0.5, even_odd)
                        });
                        if shown != wanted && wrong.is_none() {
                            wrong = Some((x, y, got));
                        }
                    }
                }
            })
            .expect("map target");
        assert_eq!(wrong, None, "{path:?}: first pixel on the wrong side");
        assert_eq!(
            shown_count == 0,
            expect.is_none(),
            "{path:?}: {shown_count} pixels shown"
        );
    }
}

/// The target's bytes, memory row by memory row.
fn snapshot(buffer: &GbmBuffer) -> Vec<[u8; 4]> {
    buffer
        .map(0, 0, W, H, |mapping| {
            let stride = mapping.stride() as usize;
            let bytes = mapping.buffer();
            (0..H as usize)
                .flat_map(|y| (0..W as usize).map(move |x| (y, x)))
                .map(|(y, x)| bytes[y * stride + x * 4..][..4].try_into().unwrap())
                .collect()
        })
        .expect("map target")
}

/// A frame that redraws part of the target draws the new scene there and
/// leaves every other pixel as the last frame left it; one that redraws
/// nothing leaves the target alone.
#[test]
#[ignore = "needs a GPU"]
fn a_partial_redraw_keeps_the_pixels_outside_it() {
    let mut rig = rig(1, false);
    let (draws, steps) = scene(&rig, 1, false);
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    submit_and_wait(&rig, &mut frame, &draws, &[], &steps);
    assert_eq!(mismatches(&rig.target_buffer).0, 0, "first frame");
    let red = [200, 0, 0, 255];
    fill_with(&mut rig.slices[0].0, |_, _| red);
    let area = [40, 30, 121, 91];
    submit_area_and_wait(&rig, &mut frame, &draws, &[], &steps, area);
    let pixels = snapshot(&rig.target_buffer);
    let mut wrong = 0;
    for (index, &got) in pixels.iter().enumerate() {
        let (x, row) = ((index % W as usize) as i32, (index / W as usize) as i32);
        // Target row y is memory row H - 1 - y.
        let y = H as i32 - 1 - row;
        let inside = (area[0]..area[2]).contains(&x) && (area[1]..area[3]).contains(&y);
        let expected = if inside {
            red
        } else {
            pattern(x as u32, H - 1 - row as u32)
        };
        wrong += usize::from(got != expected);
    }
    assert_eq!(wrong, 0, "pixels wrong after a partial redraw");
    fill_with(&mut rig.slices[0].0, |_, _| [0, 200, 0, 255]);
    submit_area_and_wait(&rig, &mut frame, &draws, &[], &steps, [0; 4]);
    assert_eq!(
        snapshot(&rig.target_buffer),
        pixels,
        "a frame without damage changed the target"
    );
}

/// A frost made again in a partial frame reads the scene below it as a
/// full redraw does, once the frame redraws the frost's whole region (as
/// the composer grows the damage); redrawing less, the copy reads the last
/// frame's material over itself.
#[test]
#[ignore = "needs a GPU"]
fn a_frost_remade_in_a_partial_frame_matches_a_full_redraw() {
    let mut rig = rig(1, false);
    // A high-contrast non-linear pattern so blurring visibly changes the
    // pixels (a pure linear ramp is mathematically invariant under blur).
    fill_with(&mut rig.slices[0].0, |x, y| {
        if ((x / 8) + (y / 8)) % 2 == 0 {
            [240, 20, 40, 255]
        } else {
            [20, 220, 180, 255]
        }
    });
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let mut frost = None;
    // Low in the target, so its region is far from symmetric in rows.
    let (draws, glasses, steps) =
        material_scene(&rig, [37.0, 10.0, 211.0, 40.0], 6.0, &mut frost, true);
    let Some(Step::Material(material)) = steps.last() else {
        unreachable!("material_scene ends with its material");
    };
    let region = material.plan.region;
    assert!(
        region[3] < H as i32 - 20,
        "region {region:?} spans the target"
    );
    submit_and_wait(&rig, &mut frame, &draws, &glasses, &steps);
    let full = snapshot(&rig.target_buffer);
    let damage = [100, 20, 110, 30];
    submit_area_and_wait(&rig, &mut frame, &draws, &glasses, &steps, damage);
    let differing = snapshot(&rig.target_buffer)
        .iter()
        .zip(&full)
        .filter(|(got, full)| got != full)
        .count();
    assert!(differing > 0, "the copy should have read the last frame");
    submit_and_wait(&rig, &mut frame, &draws, &glasses, &steps);
    assert_eq!(snapshot(&rig.target_buffer), full, "full redraw");
    let grown = record::pixels_union(damage, region);
    submit_area_and_wait(&rig, &mut frame, &draws, &glasses, &steps, grown);
    let differing = snapshot(&rig.target_buffer)
        .iter()
        .zip(&full)
        .filter(|(got, full)| got != full)
        .count();
    assert_eq!(
        differing, 0,
        "a grown partial frame differs from a full one"
    );
}

/// Copies every client as `image` (None: GLES cannot read it either).
struct CopyAs {
    image: Option<Arc<Image>>,
    calls: u32,
}

impl super::Resolve for CopyAs {
    fn client(&mut self, _: i64, _: Rect) -> Result<super::Client, super::Decline> {
        unreachable!("the test resolves no scene")
    }

    fn copy(&mut self, _: &super::SampledClient) -> Result<Option<Arc<Image>>, super::Decline> {
        self.calls += 1;
        Ok(self.image.clone())
    }
}

#[test]
#[ignore = "needs a GPU"]
fn a_client_the_composer_cannot_import_is_copied_by_gles() {
    let (composer, _target) = composer_with_target();
    let gbm = GbmDevice::new(DrmDeviceFd::new(smithay::utils::DeviceFd::from(node()))).unwrap();
    // A format the composer does not sample.
    let bo = gbm
        .create_buffer_object_with_modifiers::<()>(W, H, Fourcc::R8, [Modifier::Linear].into_iter())
        .expect("linear R8 buffer");
    let sampled = super::SampledClient {
        texture_id: 7,
        generation: 1,
        source: crate::ExternalTextureSource::Dmabuf {
            dmabuf: GbmBuffer::from_bo(bo, false).export().unwrap(),
            buffer_guard: None,
            revision: 1,
            feedback: None,
            color: None,
            opaque: false,
        },
    };
    let mut state = super::lock(&composer.state);
    let mut uploads = Vec::new();
    let mut copy = CopyAs {
        image: Some(Arc::clone(&composer.placeholder)),
        calls: 0,
    };
    let resolved = composer
        .client_image(&mut state, 0, &mut uploads, &sampled, false, &mut copy)
        .expect("not declined");
    assert!(
        matches!(&resolved, super::Resolved::Copied(image) if Arc::ptr_eq(image, &composer.placeholder))
    );
    assert_eq!(copy.calls, 1);
    // Unreadable by GLES too: left out, as the GLES pass does.
    let mut unreadable = CopyAs {
        image: None,
        calls: 0,
    };
    let resolved = composer
        .client_image(&mut state, 0, &mut uploads, &sampled, false, &mut unreadable)
        .expect("not declined");
    assert!(matches!(resolved, super::Resolved::Unreadable));
}

/// A native window of up to four layers is staged as one draw over its
/// layers' own images, with nothing merged; a window of more is merged
/// into an image first.
#[test]
#[ignore = "needs a GPU"]
fn a_native_window_is_staged_from_its_layers() {
    let (composer, _target) = composer_with_target();
    assert!(
        composer.gpu.layered(),
        "the GPU passes the layered varyings"
    );
    let layer = |texture_id: i64| {
        let pixels = vec![128; (W * H * 4) as usize];
        let frame = crate::ShmTextureFrame::new_owned(W, H, 1, pixels).expect("SHM frame");
        super::MergedLayer {
            sampled: super::SampledClient {
                texture_id,
                generation: 1,
                source: crate::ExternalTextureSource::Shm(frame),
            },
            quad: [0.0, 0.0, W as f32, H as f32],
            uv: [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            limits: [0.0, 0.0, 1.0, 1.0],
            opacity: 0.5,
            history: Default::default(),
        }
    };
    let whole = Rect {
        left: 0.0,
        top: 0.0,
        right: W as f32,
        bottom: H as f32,
    };
    let window = |layers: i64| super::Client::Merged {
        placement: record::Placement::new(whole, (W, H), None).expect("placement"),
        merged: super::MergedClient {
            texture_id: 100,
            app: None,
            size: (W, H),
            layers: (1..=layers).map(layer).collect(),
            unseen: Vec::new(),
        },
        look: None,
    };
    let mut state = super::lock(&composer.state);
    let mut copy = CopyAs {
        image: None,
        calls: 0,
    };
    let mut staged = empty_staged(1);
    let mut merge_keys = Vec::new();
    let mut client = composer
        .resolved_image(
            &mut state,
            &mut staged,
            &mut merge_keys,
            window(4),
            true,
            &mut copy,
        )
        .expect("not declined")
        .expect("a client");
    assert!(staged.merges.is_empty(), "nothing is merged");
    assert_eq!(staged.layered, 1);
    assert_eq!(staged.clients.len(), 4, "every layer's buffer is shown");
    assert!(!client.opaque, "half-transparent layers hide nothing");
    let mut draw = record::texture(
        &record::tests::plain_local(),
        ClipSpan::default(),
        &record::ndc_from_target(W, H),
        &client.placement,
        client.size,
    )
    .expect("texture draw");
    let (layers, _, _) = client
        .layer(&mut draw, &mut staged.draws, &mut staged.grades, None, (W, H))
        .expect("not declined");
    let layers = layers.expect("a layered draw");
    assert_eq!(staged.draws.len(), 3, "the records of the further layers");
    // The draw samples the lowest layer's image, and the others in order.
    let image = |texture_id: i64| &state.uploads[&texture_id].image;
    assert!(Arc::ptr_eq(&client.image, image(1)));
    for (index, layer) in layers.iter().enumerate() {
        assert!(Arc::ptr_eq(layer, image(index as i64 + 2)));
    }

    let mut staged = empty_staged(1);
    let client = composer
        .resolved_image(
            &mut state,
            &mut staged,
            &mut merge_keys,
            window(5),
            true,
            &mut copy,
        )
        .expect("not declined")
        .expect("a client");
    assert!(client.layers.is_none());
    assert_eq!(staged.merges.len(), 1, "five layers are merged");
    assert_eq!(staged.layered, 0);
    assert_eq!(copy.calls, 0);
}

#[test]
#[ignore = "needs a GPU"]
fn conversions_are_waited_for_until_a_submission_succeeds() {
    let (composer, _target) = composer_with_target();
    assert!(matches!(
        composer.producer_wait(),
        super::ProducerWait::None
    ));
    // GLES converted a client.
    composer
        .has_unwaited_conversions
        .store(true, std::sync::atomic::Ordering::Release);
    assert!(matches!(
        composer.producer_wait(),
        super::ProducerWait::Fresh
    ));
    // A failed submission did not wait for it.
    assert!(
        composer
            .submit(&mut empty_staged(-1), 2, NO_DAMAGE, None)
            .is_err()
    );
    assert!(
        composer
            .has_unwaited_conversions
            .load(std::sync::atomic::Ordering::Acquire)
    );
    let submitted = composer
        .submit(&mut empty_staged(-1), 1, NO_DAMAGE, None)
        .expect("frame");
    if let Some(completion) = submitted.completion {
        assert!(wait_fd(completion.as_fd(), 5000));
    }
    assert!(
        !composer
            .has_unwaited_conversions
            .load(std::sync::atomic::Ordering::Acquire)
    );
    assert!(matches!(
        composer.producer_wait(),
        super::ProducerWait::None
    ));
}

#[test]
#[ignore = "needs a GPU"]
fn lent_images_come_back_after_the_engine_read_them() {
    let (composer, _target) = composer_with_target();
    // A frame's completion stands in for the GLES fence after the copies.
    let submitted = composer
        .submit(&mut empty_staged(-1), 1, NO_DAMAGE, None)
        .expect("frame");
    let images = vec![Arc::clone(&composer.placeholder)];
    let lent = composer
        .gpu
        .transfer(images.clone(), true, submitted.completion)
        .expect("lend");
    let returned = composer.gpu.transfer(images, false, None).expect("return");
    let start = std::time::Instant::now();
    while !(lent.done() && returned.done()) {
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        std::thread::yield_now();
    }
    // Neither transfer holds the image once dropped.
    drop((lent, returned));
    assert_eq!(Arc::strong_count(&composer.placeholder), 1);
}

/// A draw or material an opaque draw above holds whole is left out; one
/// that reaches past every cover is drawn. A client is hidden on the target
/// only under a cover: off the target, another output may show it.
#[test]
#[ignore = "needs a GPU"]
fn what_an_opaque_draw_hides_is_left_out() {
    let rig = rig(1, false);
    let (w, h) = (f64::from(W), f64::from(H));
    let staged = |cover: [i32; 4], destination: Option<[f64; 4]>| {
        let (mut draws, mut steps) = scene(&rig, 1, false);
        if let Some(destination) = destination {
            let blit = SliceBlit {
                source: [0.0, 0.0, w, h],
                destination,
            };
            draws[0] = record::slice_blit(
                &blit,
                rig.slices[0].1.size,
                false,
                &record::ndc_from_target(W, H),
            );
        }
        let material = blur_material(&rig, [10.0, 10.0, 50.0, 50.0], 4.0);
        let mut staged = empty_staged(1);
        staged.glasses.push(material.glass);
        staged.outputs.push(material.output);
        staged.backdrop_tokens.push(Some(1));
        staged.engine_tokens.push(Some(1));
        staged.backdrop_groups.push(None);
        steps.push(material_step(0, material.plan, None, false, None));
        // The cover: the slice again, over everything.
        draws.push(draws[0]);
        steps.push(Step::Draws(Batch {
            image: Arc::clone(&rig.slices[0].1),
            look: Arc::clone(&rig.no_look),
            nearest: true,
            first: 1,
            count: 1,
            content: 0,
            damage_tracked: false,
            layers: None,
        }));
        staged.draws = draws;
        staged.steps = steps;
        staged.covers.push((1, cover));
        // Draw 0 shows client texture 7.
        staged.client_draws.push((7, 0));
        super::cull(&mut staged, (W, H));
        staged
    };
    let whole = [0, 0, W as i32, H as i32];
    let hidden = staged(whole, None);
    assert_eq!((hidden.culled_draws, hidden.culled_materials), (1, 1));
    assert_eq!(hidden.hidden_textures, [7]);
    assert!(matches!(hidden.steps.as_slice(), [Step::Draws(batch)] if batch.first == 1));
    // One pixel short of the slice: the slice shows, the material does not.
    let short = staged([1, 0, W as i32, H as i32], None);
    assert_eq!((short.culled_draws, short.culled_materials), (0, 1));
    assert_eq!(short.shown_textures, [7]);
    assert_eq!(short.steps.len(), 2);
    // A cover never hides its own draw.
    assert!(matches!(short.steps.last(), Some(Step::Draws(batch)) if batch.first == 1));
    // What a draw puts past the target needs no cover.
    // The slice reaches past the target on every side.
    let spilled = staged(whole, Some([-20.0, -20.0, w + 20.0, h + 20.0]));
    assert_eq!((spilled.culled_draws, spilled.culled_materials), (1, 1));
    // A client wholly off the target (and its cover, a copy of it) is left
    // out and is not hidden.
    let off = staged(whole, Some([w + 10.0, 0.0, 2.0 * w + 10.0, h]));
    assert_eq!(off.culled_draws, 2);
    assert!(off.hidden_textures.is_empty() && off.shown_textures.is_empty());
}

/// A flat draw partly under an opaque cover is drawn only where it shows,
/// and the target gets exactly the pixels the whole draw gives it.
#[test]
#[ignore = "needs a GPU"]
fn a_draw_split_around_a_cover_draws_the_same_pixels() {
    let mut rig = rig(2, false);
    fill_with(&mut rig.slices[1].0, |_, _| [9, 99, 199, 255]);
    let ndc = record::ndc_from_target(W, H);
    let (w, h) = (f64::from(W), f64::from(H));
    let whole = [0.0, 0.0, w, h];
    // Large enough to be worth splitting (`visible_pieces`).
    let hole = [20.0, 9.0, w - 30.0, h - 10.0];
    let staged = || {
        let mut staged = empty_staged(1);
        for (index, rect) in [whole, hole].into_iter().enumerate() {
            staged.draws.push(record::slice_blit(
                &SliceBlit {
                    source: rect,
                    destination: rect,
                },
                rig.slices[index].1.size,
                false,
                &ndc,
            ));
            staged.steps.push(Step::Draws(Batch {
                image: Arc::clone(&rig.slices[index].1),
                look: Arc::clone(&rig.no_look),
                nearest: true,
                first: index as u32,
                count: 1,
                content: 0,
                damage_tracked: false,
                layers: None,
            }));
        }
        staged.covers.push((1, hole.map(|value| value as i32)));
        staged
    };
    let read = |buffer: &GbmBuffer| {
        buffer
            .map(0, 0, W, H, |mapping| mapping.buffer().to_vec())
            .expect("map target")
    };
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let whole_draw = staged();
    submit_and_wait(&rig, &mut frame, &whole_draw.draws, &[], &whole_draw.steps);
    let expected = read(&rig.target_buffer);
    fill_with(&mut rig.target_buffer, |_, _| [0, 0, 0, 0]);
    let mut split = staged();
    super::cull(&mut split, (W, H));
    assert_eq!((split.split_draws, split.culled_draws), (1, 0));
    // The draw, its three other pieces and the cover.
    let drawn: u32 = split
        .steps
        .iter()
        .map(|step| match step {
            Step::Draws(batch) => batch.count,
            Step::Material(_) | Step::Shapes { .. } | Step::TexQuads { .. } => 0,
        })
        .sum();
    assert_eq!(drawn, 5);
    submit_and_wait(&rig, &mut frame, &split.draws, &[], &split.steps);
    assert!(read(&rig.target_buffer) == expected, "split pixels differ");
}

/// Every pixel an opaque window claims to cover is the client's colour
/// alone, at its antialiased edges too: what the window hides below may go
/// undrawn.
#[test]
#[ignore = "needs a GPU"]
fn an_opaque_window_paints_every_pixel_it_covers() {
    use denial_flutter_engine::scene::WindowStyle;
    let mut rig = rig(2, false);
    fill_with(&mut rig.slices[0].0, |_, _| [0, 0, 255, 255]);
    fill_with(&mut rig.slices[1].0, |_, _| [255, 0, 0, 255]);
    let client = Arc::clone(&rig.slices[1].1);
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    // Whole pixels, then a scale and edges between pixels.
    for (scale, rect) in [
        (1.0, [40.0, 20.0, 216.0, 108.0]),
        (1.5, [27.3, 13.1, 144.2, 72.6]),
    ] {
        let rect = Rect {
            left: rect[0],
            top: rect[1],
            right: rect[2],
            bottom: rect[3],
        };
        let style = WindowStyle {
            bounds: rect,
            content_bounds: rect,
            material_bounds: None,
            radius: 0.0,
            frame_color: 0,
            direct_texture: true,
        };
        let local = EntryLocal {
            scene_from_local: Matrix3([scale, 0.0, 0.0, 0.0, scale, 0.0, 0.0, 0.0, 1.0]),
            ..record::tests::plain_local()
        };
        let placement = record::Placement::new(rect, client.size, None).expect("placement");
        let draw = record::window(
            &local,
            ClipSpan::default(),
            &record::ndc_from_target(W, H),
            &style,
            &Matrix3::IDENTITY,
            1.0,
            Some((&placement, client.size)),
        )
        .expect("window draw");
        let surface = record::window_surface(&Matrix3::IDENTITY, &placement);
        let [Some([left, top, right, bottom]), None] = draw.opaque(surface, None, (W, H)) else {
            panic!("no cover at scale {scale}");
        };
        let (mut draws, mut steps) = scene(&rig, 1, false);
        let index = draws.len() as u32;
        draws.push(draw);
        steps.push(Step::Draws(Batch {
            image: Arc::clone(&client),
            look: Arc::clone(&rig.no_look),
            nearest: true,
            first: index,
            count: 1,
            content: 0,
            damage_tracked: false,
            layers: None,
        }));
        submit_and_wait(&rig, &mut frame, &draws, &[], &steps);
        let inside = pixel(&rig.target_buffer, 128, H - 1 - 50);
        for y in top..bottom {
            for x in left..right {
                let got = pixel(&rig.target_buffer, x as u32, H - 1 - y as u32);
                assert_eq!(got, inside, "pixel ({x}, {y}) at scale {scale}");
            }
        }
        // The cover reaches the window's edges.
        let edge = |v: f32| (v * scale).round() as i32;
        assert!(
            (left - edge(rect.left)).abs() <= 1 && (right - edge(rect.right)).abs() <= 1,
            "cover {left}..{right} at scale {scale}"
        );
        assert!(frame.idle());
    }
}

/// A frame that draws only its own damage and copies what earlier frames
/// changed from the buffer shown last ends up with the pixels a frame
/// drawing everything again would: the shown buffer's.
#[test]
#[ignore = "needs a GPU"]
fn a_frame_copies_earlier_changes_from_the_shown_buffer() {
    let mut rig = rig(2, false);
    fill_with(&mut rig.slices[1].0, |x, y| {
        [255 - (x & 0xff) as u8, 40, (y * 2) as u8, 255]
    });
    // The buffer shown last: a second target, of the same kind.
    let gbm =
        GbmDevice::new(DrmDeviceFd::new(smithay::utils::DeviceFd::from(node()))).expect("GBM");
    let shown_buffer = allocate(&gbm);
    let shown = rig
        .gpu
        .import(&shown_buffer.export().unwrap(), Usage::Target, None)
        .expect("second target import");
    assert!(
        rig.target.copyable && shown.copyable,
        "targets Stagecraft cannot copy"
    );
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let mut serial = 0;
    let mut submit =
        |target: &Arc<Image>, slice: usize, area: [i32; 4], repair: Option<device::Repair<'_>>| {
            let (mut draws, mut steps) = scene(&rig, 1, false);
            if let Some(Step::Draws(batch)) = steps.first_mut() {
                batch.image = Arc::clone(&rig.slices[slice].1);
            }
            draws.truncate(1);
            serial += 1;
            let done = frame
                .submit(
                    serial,
                    target,
                    &draws,
                    &[],
                    &[],
                    &[],
                    &[],
                    &steps,
                    &[],
                    area,
                    0,
                    None,
                    repair,
                    None,
                )
                .expect("submit");
            if let Some(done) = done {
                assert!(wait_fd(done.as_fd(), 5000), "submission did not complete");
            }
            assert!(frame.idle());
        };
    // The target holds an older frame (slice 1); the shown buffer the last
    // one (slice 0), which this frame repeats.
    submit(&rig.target, 1, WHOLE, None);
    submit(&shown, 0, WHOLE, None);
    let own = [40, 20, 100, 60];
    let mut rects = Vec::new();
    record::rect_subtract(
        [0.0, 0.0, W as f32, H as f32],
        own.map(|v| v as f32),
        &mut rects,
    );
    let rects: Vec<[i32; 4]> = rects.iter().map(|rect| rect.map(|v| v as i32)).collect();
    submit(
        &rig.target,
        0,
        own,
        Some(device::Repair {
            source: &shown,
            rects: &rects,
        }),
    );
    let read = |buffer: &GbmBuffer| {
        let mut pixels = Vec::new();
        buffer
            .map(0, 0, W, H, |mapping| {
                for row in 0..H {
                    let at = row as usize * mapping.stride() as usize;
                    pixels.extend_from_slice(&mapping.buffer()[at..at + W as usize * 4]);
                }
            })
            .expect("map target");
        pixels
    };
    let (got, want) = (read(&rig.target_buffer), read(&shown_buffer));
    let first = (0..got.len())
        .step_by(4)
        .find(|&i| got[i..i + 4] != want[i..i + 4]);
    assert_eq!(
        first.map(|i| (
            (i / 4) as u32 % W,
            (i / 4) as u32 / W,
            &got[i..i + 4],
            &want[i..i + 4]
        )),
        None,
        "first pixel that differs from the shown buffer"
    );
}

/// Submitting a repaired frame immediately after a frame with a compute frost
/// pass (as under render-ahead, without waiting for the first frame's fence)
/// must order the repair copy after the first frame's post-frost fragment pass
/// even on drivers with separate hardware compute and fragment subqueues.
#[test]
#[ignore = "needs a GPU"]
fn back_to_back_repair_waits_for_post_frost_fragment_pass() {
    const RW: u32 = 1024;
    const RH: u32 = 768;
    let gbm =
        GbmDevice::new(DrmDeviceFd::new(smithay::utils::DeviceFd::from(node()))).expect("GBM");
    let gpu = Gpu::new(node().as_fd()).expect("Stagecraft device");
    let mut target_buffer = allocate_sized(&gbm, RW, RH);
    let mut shown_buffer = allocate_sized(&gbm, RW, RH);
    let mut bg_buffer = allocate_sized(&gbm, RW, RH);
    let mut fg_buffer = allocate_sized(&gbm, RW, RH);
    let fill_solid = |buf: &mut GbmBuffer, color: [u8; 4]| {
        buf.map_mut(0, 0, RW, RH, |mapping| {
            let stride = mapping.stride() as usize;
            let bytes = mapping.buffer_mut();
            for y in 0..RH {
                for x in 0..RW {
                    let at = y as usize * stride + x as usize * 4;
                    bytes[at..at + 4].copy_from_slice(&color);
                }
            }
        })
        .expect("map buffer");
    };
    fill_solid(&mut bg_buffer, [0, 0, 255, 255]);
    fill_solid(&mut fg_buffer, [0, 255, 0, 255]);
    let target = gpu
        .import(&target_buffer.export().unwrap(), Usage::Target, None)
        .expect("target import");
    let shown = gpu
        .import(&shown_buffer.export().unwrap(), Usage::Target, None)
        .expect("shown import");
    let bg = gpu
        .import(&bg_buffer.export().unwrap(), Usage::Sampled, None)
        .expect("bg import");
    let fg = gpu
        .import(&fg_buffer.export().unwrap(), Usage::Sampled, None)
        .expect("fg import");
    assert!(target.copyable && shown.copyable, "targets not copyable");
    let no_look = gpu
        .look_image(1, &[0.0, 0.0, 0.0, 1.0])
        .expect("look stand-in");

    let ndc = record::ndc_from_target(RW, RH);
    let full = [0.0, 0.0, f64::from(RW), f64::from(RH)];
    let blit = SliceBlit {
        source: full,
        destination: full,
    };
    let d_bg = record::slice_blit(&blit, bg.size, false, &ndc);
    let d_fg = record::slice_blit(&blit, fg.size, false, &ndc);
    let material = record::tests::glass_material(
        [64.0, 64.0, (RW - 64) as f32, (RH - 64) as f32],
        [[0.0; 2]; 4],
    );
    let mat_draw = record::material(
        &material,
        &record::tests::plain_local(),
        ClipSpan::default(),
        &record::tests::flip(RH),
        shown.size,
    )
    .expect("supported material")
    .expect("visible material");
    let frost = Arc::new(Frost::new(&gpu, mat_draw.plan).expect("frost"));

    // Frame A draws bg (Pass 1), computes frost (Pass 2 on COMPUTE), then
    // draws glass + multiple fg passes (Pass 3 on FRAGMENT).
    let mut draws_a = vec![d_bg];
    let mut steps_a = vec![
        Step::Draws(Batch {
            image: Arc::clone(&bg),
            look: Arc::clone(&no_look),
            nearest: true,
            first: 0,
            count: 1,
            content: 0,
            damage_tracked: false,
            layers: None,
        }),
        material_step(0, mat_draw.plan, Some(Arc::clone(&frost)), true, None),
    ];
    for _ in 0..8 {
        let idx = draws_a.len() as u32;
        draws_a.push(d_fg);
        steps_a.push(Step::Draws(Batch {
            image: Arc::clone(&fg),
            look: Arc::clone(&no_look),
            nearest: true,
            first: idx,
            count: 1,
            content: 0,
            damage_tracked: false,
            layers: None,
        }));
    }
    let draws_b = [d_fg];
    let steps_b = [Step::Draws(Batch {
        image: Arc::clone(&fg),
        look: Arc::clone(&no_look),
        nearest: true,
        first: 0,
        count: 1,
        content: 0,
        damage_tracked: false,
        layers: None,
    })];
    let own = [0, 0, 16, 16];
    let mut rects = Vec::new();
    record::rect_subtract(
        [0.0, 0.0, RW as f32, RH as f32],
        own.map(|v| v as f32),
        &mut rects,
    );
    let repair_rects: Vec<[i32; 4]> = rects.iter().map(|r| r.map(|v| v as i32)).collect();

    let mut frame_a = Frame::new(&gpu).expect("frame a");
    let mut frame_b = Frame::new(&gpu).expect("frame b");
    let mut serial = 0u64;
    for iter in 0..16 {
        // Seed both targets with distinct stale red so any premature copy shows up.
        fill_solid(&mut shown_buffer, [255, 0, 0, 255]);
        fill_solid(&mut target_buffer, [255, 0, 0, 255]);
        serial += 1;
        let done_a = frame_a
            .submit(
                serial,
                &shown,
                &draws_a,
                &[mat_draw.glass],
                &[],
                &[],
                &[],
                &steps_a,
                &[],
                WHOLE,
                0,
                None,
                None,
                None,
            )
            .expect("submit frame a");
        // Immediately submit frame b without waiting on frame a.
        serial += 1;
        let done_b = frame_b
            .submit(
                serial,
                &target,
                &draws_b,
                &[],
                &[],
                &[],
                &[],
                &steps_b,
                &[],
                own,
                0,
                None,
                Some(device::Repair {
                    source: &shown,
                    rects: &repair_rects,
                }),
                None,
            )
            .expect("submit frame b");
        if let Some(fd) = done_a {
            assert!(wait_fd(fd.as_fd(), 5000), "frame a did not complete");
        }
        if let Some(fd) = done_b {
            assert!(wait_fd(fd.as_fd(), 5000), "frame b did not complete");
        }
        assert!(frame_a.idle() && frame_b.idle());

        let mut mismatch = None;
        target_buffer
            .map(0, 0, RW, RH, |mapping| {
                let stride = mapping.stride() as usize;
                let bytes = mapping.buffer();
                for y in 0..RH {
                    for x in 0..RW {
                        let at = y as usize * stride + x as usize * 4;
                        let px: [u8; 4] = bytes[at..at + 4].try_into().unwrap();
                        if px != [0, 255, 0, 255] {
                            mismatch = Some((x, y, px));
                            return;
                        }
                    }
                }
            })
            .expect("map target");
        assert_eq!(
            mismatch, None,
            "iteration {iter}: repair raced prior post-frost fragment pass"
        );
    }
}

#[test]
fn memory_fill_lists_blocks_largest_first_in_mib() {
    let mib = 1 << 20;
    let (all, each) = super::memory_fill(&[
        (3 * mib / 2, 32 * mib),
        (0, 128 * mib),
        (40 * mib, 128 * mib),
    ]);
    assert_eq!(all, "41.5/288");
    assert_eq!(each, "40.0/128 0.0/128 1.5/32");
    assert_eq!(super::memory_fill(&[]), ("0.0/0".to_owned(), String::new()));
}

#[test]
fn kinds_fill_lists_kinds_largest_first_and_names_pooled_slices() {
    let mib = 1 << 20;
    let kinds = [
        ("frost".to_owned(), 20 * mib),
        ("slice".to_owned(), 80 * mib),
        ("wl_shm copy".to_owned(), mib / 2),
    ];
    assert_eq!(
        super::kinds_fill(&kinds, 30 * mib),
        "slice 80.0 (pooled 30.0), frost 20.0, wl_shm copy 0.5"
    );
    assert_eq!(super::kinds_fill(&[], 0), "");
}

#[test]
#[ignore = "needs a GPU"]
fn memory_report_counts_a_private_image_by_kind_until_it_is_dropped() {
    let fd = node();
    let gpu = Gpu::new(fd.as_fd()).expect("Stagecraft device");
    let used = |gpu: &Gpu| {
        gpu.memory_report()
            .blocks
            .iter()
            .map(|(used, _)| used)
            .sum::<u64>()
    };
    let before = used(&gpu);
    let image = gpu
        .private_image("test kind", (W, H), 1, ash::vk::ImageUsageFlags::SAMPLED)
        .expect("private image");
    let report = gpu.memory_report();
    assert!(used(&gpu) >= before + u64::from(W * H * 4));
    assert!(report.blocks.iter().all(|(used, size)| used <= size));
    let kind = report
        .kinds
        .iter()
        .find(|(kind, _)| kind == "test kind")
        .map(|(_, bytes)| *bytes);
    assert_eq!(kind, Some(image.allocated_bytes()));
    drop(image);
    assert_eq!(used(&gpu), before);
}

#[test]
#[ignore = "needs a GPU"]
fn a_slice_takes_memory_of_its_own_and_returns_it_when_dropped() {
    let fd = node();
    let gpu = Gpu::new(fd.as_fd()).expect("Stagecraft device");
    let before = gpu.memory_report();
    let slice = gpu
        .slice_image((W, H), ash::vk::ImageUsageFlags::SAMPLED)
        .expect("slice image");
    let during = gpu.memory_report();
    assert_eq!(during.own.0, before.own.0 + 1);
    assert_eq!(during.own.1, before.own.1 + slice.allocated_bytes());
    // No shared block grew or took the slice.
    assert_eq!(during.blocks, before.blocks);
    drop(slice);
    assert_eq!(gpu.memory_report().own, before.own);
}

#[test]
fn slice_steps_are_multiples_of_64_about_a_fifth_apart() {
    assert_eq!(super::slice_step(1), 64);
    assert_eq!(super::slice_step(64), 64);
    assert_eq!(super::slice_step(65), 128);
    assert_eq!(super::slice_step(1440), 1728);
    assert_eq!(super::slice_step(2560), 2560);
    assert_eq!(super::slice_step(16384), 16384);
    let mut step = 64;
    while step < 16384 {
        let next = super::slice_step(step + 1);
        assert_eq!(next % 64, 0);
        assert!(next > step && next <= (step + step / 5).div_ceil(64) * 64);
        step = next;
    }
}

#[test]
fn slice_extent_caps_full_viewport_slices_without_breaking_growth_ladder() {
    // RedMagic 1216x2688 is already a 64px multiple: avoid jumping to 1408x3072.
    assert_eq!(super::slice_extent(1216, 1216), 1216);
    assert_eq!(super::slice_extent(2688, 2688), 2688);
    // Smaller growing slices still step smoothly along the 20% ladder.
    assert_eq!(super::slice_extent(600, 1216), 640);
    assert_eq!(super::slice_extent(1150, 1216), 1152);
    // Growing slice approaching the viewport caps cleanly at the target extent.
    assert_eq!(super::slice_extent(1160, 1216), 1216);
    // Non-64-aligned display rounds its cap up to 64px.
    assert_eq!(super::slice_extent(1080, 1080), 1088);
    assert_eq!(super::slice_extent(1920, 1920), 1920);
    // No imported target or slice larger than target falls back to slice_step.
    assert_eq!(super::slice_extent(1216, 0), 1408);
    assert_eq!(super::slice_extent(1400, 1216), 1408);
    assert_eq!(super::slice_extent(16384, 16384), 16384);

    // Rotated landscape slice on a portrait panel caps cleanly too.
    assert_eq!(
        super::slice_target_cap(1216, 2688, (1216, 2688)),
        (1216, 2688)
    );
    assert_eq!(
        super::slice_target_cap(2688, 1216, (1216, 2688)),
        (2688, 1216)
    );
    assert_eq!(
        super::slice_target_cap(3000, 3000, (1216, 2688)),
        (1216, 2688)
    );
}

#[test]
fn retire_slices_reclaims_dropped_finished_slices_and_respects_lock_order() {
    use denial_flutter_engine::scene::SliceKey;
    use std::sync::Mutex;

    use super::fast_map::FastHashMap;

    let key = |allocation| SliceKey {
        allocation,
        generation: 1,
    };

    let state = Mutex::new(FastHashMap::from_iter([
        // Acquired and dropped without ever being submitted (last_serial == 0).
        (
            1u64,
            super::Slice {
                image: Arc::new(101u32),
                engine_ref: true,
                last_serial: 0,
            },
        ),
        // Submitted in serial 5, dropped, GPU completed serial 5.
        (
            2u64,
            super::Slice {
                image: Arc::new(102u32),
                engine_ref: true,
                last_serial: 5,
            },
        ),
        // Submitted in serial 6, dropped, GPU still only at serial 5.
        (
            3u64,
            super::Slice {
                image: Arc::new(103u32),
                engine_ref: true,
                last_serial: 6,
            },
        ),
        // Dropped, serial 4 <= 5, but referenced by a staged frame.
        (
            4u64,
            super::Slice {
                image: Arc::new(104u32),
                engine_ref: true,
                last_serial: 4,
            },
        ),
        // Dropped, serial 4 <= 5, but held by an extra Arc (e.g. taken Staged).
        (
            5u64,
            super::Slice {
                image: Arc::new(105u32),
                engine_ref: true,
                last_serial: 4,
            },
        ),
        // Still owned by the engine.
        (
            6u64,
            super::Slice {
                image: Arc::new(106u32),
                engine_ref: true,
                last_serial: 1,
            },
        ),
    ]));

    let held_arc = Arc::clone(&state.lock().unwrap().get(&5).unwrap().image);
    let dropped_queue = Mutex::new(vec![key(1), key(2), key(3), key(4), key(5)]);
    let mut scratch = Vec::new();
    let mut pooled = Vec::new();

    // First reap at completed = 5 with slice 4 staged and slice 5 held by held_arc.
    let dropped = std::mem::take(&mut *dropped_queue.lock().unwrap());
    let retired = {
        let mut slices = state.lock().unwrap();
        super::retire_slices(&mut slices, dropped, &[key(4)], 5, &mut scratch)
    };
    // Verify lock ordering: `state` is unlocked before pooling retired images.
    for image in retired {
        assert!(
            state.try_lock().is_ok(),
            "state mutex must be released before slice_pool.put"
        );
        pooled.push(Arc::try_unwrap(image).expect("retired slice has unique Arc"));
    }
    pooled.sort_unstable();
    assert_eq!(pooled, vec![101, 102]);
    assert_eq!(state.lock().unwrap().len(), 4);

    // Abandoning the staged frame, dropping held_arc, and completing serial 6
    // reclaims slices 3, 4, and 5 while keeping engine-owned slice 6.
    drop(held_arc);
    let retired = {
        let mut slices = state.lock().unwrap();
        super::retire_slices(&mut slices, Vec::new(), &[], 6, &mut scratch)
    };
    for image in retired {
        assert!(state.try_lock().is_ok());
        pooled.push(Arc::try_unwrap(image).expect("retired slice has unique Arc"));
    }
    pooled.sort_unstable();
    assert_eq!(pooled, vec![101, 102, 103, 104, 105]);
    assert!(state.lock().unwrap().contains_key(&6));
    assert_eq!(state.lock().unwrap().len(), 1);
}

#[test]
#[ignore = "needs a GPU"]
fn the_slice_pool_serves_a_larger_image_and_gives_idle_ones_back() {
    let fd = node();
    let gpu = Gpu::new(fd.as_fd()).expect("Stagecraft device");
    let pool = super::slice_pool::SlicePool::new();
    let usage = ash::vk::ImageUsageFlags::SAMPLED;
    pool.put(gpu.slice_image((256, 128), usage).unwrap());
    // Too small, then too large for the request.
    assert!(pool.take(320, 128).is_none());
    assert!(pool.take(64, 64).is_none());
    let reused = pool.take(240, 120).expect("a little larger serves");
    assert_eq!(reused.size, (256, 128));
    pool.put(reused);
    pool.expire_all();
    assert_eq!(pool.len(), 0);
    assert_eq!(gpu.memory_report().own, (0, 0));

    // On a still screen nothing reaps: the pool's thread gives it back.
    pool.put(gpu.slice_image((256, 128), usage).unwrap());
    assert_eq!(pool.len(), 1);
    std::thread::sleep(std::time::Duration::from_millis(1300));
    assert_eq!(pool.len(), 0);
    assert_eq!(gpu.memory_report().own, (0, 0));
}

#[test]
#[ignore = "needs a GPU"]
fn reap_vulkan_and_acquire_writer_vk_reuse_pooled_slices_without_gl() {
    let device = DrmDeviceFd::new(smithay::utils::DeviceFd::from(node()));
    let composer = super::SceneComposer::new(device, &[Modifier::Linear], &[])
        .expect("Stagecraft composer");

    // First acquisition allocates a fresh slice.
    let first = composer
        .acquire_writer_vk(600, 800)
        .expect("first slice writer");
    assert_eq!((first.width, first.height), (640, 960));
    assert_eq!(composer.slice_pool.len(), 0);

    // Dropping the engine ref and calling reap_vulkan (no GL context) moves it
    // straight into SlicePool.
    composer.drop_engine_ref(first.key);
    composer.reap_vulkan();
    assert_eq!(composer.slice_pool.len(), 1);

    // Next acquisition reuses the pooled image.
    let second = composer
        .acquire_writer_vk(600, 800)
        .expect("second slice writer");
    assert_eq!((second.width, second.height), (640, 960));
    assert_eq!(composer.slice_pool.len(), 0);

    // Dropping without an explicit reap_vulkan still hits the pool on the next
    // acquire_writer_vk because acquire_writer_vk calls reap_vulkan first.
    composer.drop_engine_ref(second.key);
    let third = composer
        .acquire_writer_vk(600, 800)
        .expect("third slice writer");
    assert_eq!((third.width, third.height), (640, 960));
    let state = super::lock(&composer.state);
    assert_eq!(state.tally.slices_allocated, 1);
    assert_eq!(state.tally.slices_pooled, 2);
}

#[test]
fn the_memory_ledger_sums_live_device_local_memory_by_source() {
    use ash::vk;
    let mut memory = vk::PhysicalDeviceMemoryProperties {
        memory_heap_count: 2,
        ..Default::default()
    };
    memory.memory_heaps[0].flags = vk::MemoryHeapFlags::DEVICE_LOCAL;
    let ledger = super::memory_ledger::MemoryLedger::new(&memory);
    let event = |ty, id, size, object_type, heap| vk::DeviceMemoryReportCallbackDataEXT {
        ty,
        memory_object_id: id,
        size,
        object_type,
        heap_index: heap,
        ..Default::default()
    };
    let mib = 1 << 20;
    use vk::DeviceMemoryReportEventTypeEXT as Ty;
    for data in [
        event(Ty::ALLOCATE, 1, 4 * mib, vk::ObjectType::DEVICE_MEMORY, 0),
        event(Ty::ALLOCATE, 2, 2 * mib, vk::ObjectType::DEVICE_MEMORY, 0),
        event(Ty::IMPORT, 3, 15 * mib, vk::ObjectType::DEVICE_MEMORY, 0),
        event(Ty::ALLOCATE, 4, mib, vk::ObjectType::PIPELINE, 0),
        // Host memory is not counted.
        event(Ty::ALLOCATE, 5, 64 * mib, vk::ObjectType::DEVICE_MEMORY, 1),
        event(Ty::FREE, 2, 0, vk::ObjectType::UNKNOWN, 0),
    ] {
        ledger.record_for_test(&data);
    }
    assert_eq!(
        ledger.device_local(),
        vec![
            ("imported".to_owned(), 15 * mib),
            ("allocated".to_owned(), 4 * mib),
            ("driver pipeline".to_owned(), mib),
        ]
    );
    assert_eq!(
        super::sources_fill(&ledger.device_local()),
        "imported 15.0, allocated 4.0, driver pipeline 1.0"
    );
}

#[test]
#[ignore = "needs a GPU"]
fn the_driver_reports_a_slice_allocation_to_the_ledger() {
    let fd = node();
    let gpu = Gpu::new(fd.as_fd()).expect("Stagecraft device");
    let allocated = |gpu: &Gpu| {
        gpu.device_local_memory()
            .expect("the driver reports memory")
            .iter()
            .find(|(source, _)| source == "allocated")
            .map_or(0, |(_, bytes)| *bytes)
    };
    let before = allocated(&gpu);
    let slice = gpu
        .slice_image((W, H), ash::vk::ImageUsageFlags::SAMPLED)
        .expect("slice image");
    assert_eq!(allocated(&gpu), before + slice.allocated_bytes());
    drop(slice);
    assert_eq!(allocated(&gpu), before);
}

/// A tracked client changes what a frost reads only where its frame damage
/// meets both the client's draw and the frost's region: a window repainting
/// below a bar's glass, or damage beside the window, leaves the frost.
#[test]
fn damage_reaches_only_where_the_draw_meets_the_region() {
    let window = [0, 30, 100, 200];
    let region = [10, 0, 50, 40];
    assert!(!super::damage_reaches(&[], window, region));
    assert!(
        !super::damage_reaches(&[[0, 100, 100, 200]], window, region),
        "repaint far below the region"
    );
    assert!(
        !super::damage_reaches(&[[10, 0, 50, 30]], window, region),
        "damage in the region but beside the window"
    );
    assert!(super::damage_reaches(&[[20, 35, 30, 38]], window, region));
    assert!(
        !super::damage_reaches(&[[20, 35, 30, 38]], window, [200, 0, 300, 40]),
        "a region away from the window"
    );
}

/// How long the compositor thread spends building every pipeline a session's
/// first frames need. Run with MESA_SHADER_CACHE_DISABLE=true for a cold
/// driver cache, as after a Denial update.
#[test]
#[ignore = "needs a GPU"]
fn pipeline_build_times() {
    let fd = node();
    let gpu = Gpu::new(fd.as_fd()).expect("Stagecraft device");
    let formats = [
        ash::vk::Format::A2R10G10B10_UNORM_PACK32,
        ash::vk::Format::B8G8R8A8_UNORM,
        device::FROST_FORMAT,
    ];
    let mut total = Duration::ZERO;
    for format in formats {
        for program in device::Program::ALL {
            let start = Instant::now();
            gpu.0.pipeline(program, format).expect("pipeline");
            let took = start.elapsed();
            total += took;
            println!("{program:?} {format:?}: {:.1} ms", took.as_secs_f64() * 1e3);
        }
    }
    println!("all pipelines: {:.1} ms", total.as_secs_f64() * 1e3);
}

/// Sibling materials in the same `BackdropGroup` with matching blur parameters
/// share one frost built over the union of their read regions: only the leader
/// is fresh, and followers reuse its `Arc<Frost>` without extra frost passes.
#[test]
#[ignore = "needs a GPU"]
fn grouped_materials_share_one_frost() {
    let mut rig = rig(1, false);
    fill_with(&mut rig.slices[0].0, |x, y| {
        if ((x / 8) + (y / 8)) % 2 == 0 {
            [220, 40, 60, 255]
        } else {
            [30, 180, 220, 255]
        }
    });
    let (draws, mut steps) = scene(&rig, 1, false);
    let m0 = blur_material(&rig, [20.0, 20.0, 90.0, 60.0], 6.0);
    let m1 = blur_material(&rig, [96.0, 20.0, 166.0, 60.0], 6.0);
    let m2 = blur_material(&rig, [172.0, 20.0, 236.0, 60.0], 6.0);
    let mut staged = empty_staged(1);
    staged.draws = draws;
    for (record, m) in [m0, m1, m2].into_iter().enumerate() {
        staged.glasses.push(m.glass);
        staged.outputs.push(m.output);
        staged.backdrop_tokens.push(None);
        staged.engine_tokens.push(None);
        staged.backdrop_groups.push(Some(77));
        steps.push(material_step(record as u32, m.plan, None, false, None));
    }
    staged.steps = steps;
    let state = super::State::default();
    super::SceneComposer::resolve_frosts(&state, &rig.gpu, &mut staged, (W, H), 0, &[])
        .expect("resolve grouped frosts");
    let materials: Vec<&MaterialStep> = staged
        .steps
        .iter()
        .filter_map(|step| match step {
            Step::Material(m) => Some(m),
            _ => None,
        })
        .collect();
    assert_eq!(materials.len(), 3);
    assert!(materials[0].fresh, "leader should build the shared frost");
    assert!(!materials[1].fresh, "follower 1 must reuse the shared frost");
    assert!(!materials[2].fresh, "follower 2 must reuse the shared frost");
    assert_eq!(materials[1].shared_with_leader, Some(0));
    assert_eq!(materials[2].shared_with_leader, Some(0));
    assert!(Arc::ptr_eq(
        materials[0].frost.as_ref().unwrap(),
        materials[1].frost.as_ref().unwrap(),
    ));
    assert!(Arc::ptr_eq(
        materials[0].frost.as_ref().unwrap(),
        materials[2].frost.as_ref().unwrap(),
    ));
    assert_eq!(staged.frosts_allocated, 1);
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    submit_and_wait(&rig, &mut frame, &staged.draws, &staged.glasses, &staged.steps);
}

/// Verifies that splitting a standalone glass surface into its flat interior
/// (`GlassFlat`) plus disjoint border strips (`Glass`) produces bit-identical
/// pixels to forcing unsplit `Glass` via a full-screen path clip.
fn assert_glass_matches_unsplit(
    rig: &Rig,
    material: &Material,
    clips_split: &[record::ClipRecord],
    overlay_slice: Option<usize>,
    min_interior_area: u64,
    label: &str,
) {
    let draw_split = record::material(
        material,
        &record::tests::plain_local(),
        ClipSpan {
            first: 0,
            count: clips_split.len() as u32,
        },
        &Matrix3::IDENTITY,
        rig.target.size,
    )
    .expect("supported material")
    .expect("visible material");
    let interior = draw_split
        .glass
        .flat_interior_rect(clips_split)
        .unwrap_or_else(|| panic!("{label}: glass must use the GlassFlat interior fast path"));
    assert!(
        (interior[2] - interior[0]) as u64 * (interior[3] - interior[1]) as u64
            >= min_interior_area,
        "{label}: interior {interior:?} smaller than {min_interior_area}"
    );
    let frost = Arc::new(Frost::new(&rig.gpu, draw_split.plan).expect("frost"));
    let ndc = record::ndc_from_target(W, H);
    let full = [0.0, 0.0, f64::from(W), f64::from(H)];
    let build_scene = |draw: &record::MaterialDraw, fresh: bool| {
        let (mut draws, mut steps) = steps_with(rig, draw, &frost, fresh);
        if let Some(slice_idx) = overlay_slice {
            let idx = draws.len() as u32;
            draws.push(record::slice_blit(
                &SliceBlit {
                    source: full,
                    destination: full,
                },
                rig.slices[slice_idx].1.size,
                false,
                &ndc,
            ));
            steps.push(Step::Draws(Batch {
                first: idx,
                count: 1,
                image: Arc::clone(&rig.slices[slice_idx].1),
                look: Arc::clone(&rig.no_look),
                nearest: true,
                content: 1,
                damage_tracked: false,
                layers: None,
            }));
        }
        (draws, steps)
    };
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let (draws_split, steps_split) = build_scene(&draw_split, true);
    submit_with_clips(
        rig,
        &mut frame,
        1,
        &draws_split,
        &[draw_split.glass],
        clips_split,
        &[],
        &steps_split,
        WHOLE,
    );
    let split_pixels = read_target(rig);

    // Force unsplit `Glass` by appending a full-screen 4-edge path clip
    // (coverage 1.0 everywhere, never eligible for flat-interior split).
    let ([path_clip], edges) = fullscreen_path_clip();
    let mut clips_ref = clips_split.to_vec();
    clips_ref.push(path_clip);
    let draw_ref = record::material(
        material,
        &record::tests::plain_local(),
        ClipSpan {
            first: 0,
            count: clips_ref.len() as u32,
        },
        &Matrix3::IDENTITY,
        rig.target.size,
    )
    .expect("supported ref material")
    .expect("visible ref material");
    assert!(draw_ref.glass.flat_interior_rect(&clips_ref).is_none());
    let (draws_ref, steps_ref) = build_scene(&draw_ref, false);
    submit_with_clips(
        rig,
        &mut frame,
        2,
        &draws_ref,
        &[draw_ref.glass],
        &clips_ref,
        &edges,
        &steps_ref,
        WHOLE,
    );
    let ref_pixels = read_target(rig);
    let diffs: Vec<_> = (0..H)
        .flat_map(|y| (0..W).map(move |x| (x, y)))
        .filter_map(|(x, y)| {
            let idx = (y * W + x) as usize;
            (split_pixels[idx] != ref_pixels[idx])
                .then_some((x, y, split_pixels[idx], ref_pixels[idx]))
        })
        .collect();
    assert!(
        diffs.is_empty(),
        "{label}: {} pixels differ (first 10: {:?}, last 10: {:?})",
        diffs.len(),
        &diffs[..diffs.len().min(10)],
        &diffs[diffs.len().saturating_sub(10)..],
    );
}

/// Verifies that splitting a translucent glass window into its flat interior
/// (`WindowGlassFlat`) plus border strips (`WindowGlass`) matches unsplit
/// `WindowGlass` bit-for-bit, optionally also verifying a partial-area
/// cached-frost redraw. Returns the split flat interior rectangle.
#[allow(clippy::too_many_arguments)]
fn assert_window_glass_matches_unsplit(
    rig: &Rig,
    rect: Rect,
    radius: f32,
    sigma: f32,
    alpha_threshold: f32,
    placement: &record::Placement,
    partial_area: Option<[i32; 4]>,
    label: &str,
) -> [i32; 4] {
    let style = denial_flutter_engine::scene::WindowStyle {
        bounds: rect,
        content_bounds: rect,
        material_bounds: None,
        radius,
        frame_color: 0,
        direct_texture: true,
    };
    let local = record::tests::plain_local();
    let client = Arc::clone(&rig.slices[1].1);
    let mut material = record::tests::glass_material(
        [rect.left, rect.top, rect.right, rect.bottom],
        [[radius; 2]; 4],
    );
    material.sigma = [sigma; 2];
    material.alpha_threshold = alpha_threshold;
    let behind = record::window_material(
        &material,
        None,
        &local,
        ClipSpan::default(),
        &Matrix3::IDENTITY,
        rig.target.size,
    )
    .expect("supported window material")
    .expect("visible window material");
    let make_window = |clips| {
        record::window(
            &local,
            clips,
            &record::ndc_from_target(W, H),
            &style,
            &Matrix3::IDENTITY,
            1.0,
            Some((placement, client.size)),
        )
        .expect("window draw")
        .with_glass(0)
    };
    let draw_split = make_window(ClipSpan::default());
    let interior = draw_split
        .window_glass_flat_interior(&behind.glass, &[], rig.target.size)
        .unwrap_or_else(|| panic!("{label}: window must use WindowGlassFlat"));
    let frost = Arc::new(Frost::new(&rig.gpu, behind.plan).expect("frost"));
    let (draws_split, steps_split) =
        window_glass_scene(rig, draw_split, behind.plan, &frost, true, &client, None);
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    submit_and_wait(rig, &mut frame, &draws_split, &[behind.glass], &steps_split);
    let split_pixels = read_target(rig);

    // Reference: full-screen path clip forces unsplit blended `WindowGlass`.
    let (clips_ref, edges) = fullscreen_path_clip();
    let draw_ref = make_window(ClipSpan { first: 0, count: 1 });
    assert!(
        draw_ref
            .window_glass_flat_interior(&behind.glass, &clips_ref, rig.target.size)
            .is_none()
    );
    let (draws_ref, steps_ref) =
        window_glass_scene(rig, draw_ref, behind.plan, &frost, false, &client, None);
    submit_with_clips(
        rig,
        &mut frame,
        2,
        &draws_ref,
        &[behind.glass],
        &clips_ref,
        &edges,
        &steps_ref,
        WHOLE,
    );
    let ref_pixels = read_target(rig);
    assert_eq!(
        split_pixels, ref_pixels,
        "{label}: WindowGlassFlat split must match unsplit WindowGlass bit-for-bit"
    );

    if let Some(area) = partial_area {
        let steps_partial = vec![material_step(
            0,
            behind.plan,
            Some(Arc::clone(&frost)),
            false,
            Some(window_draw(rig, 0, &client, None)),
        )];
        submit_with_clips(
            rig,
            &mut frame,
            3,
            &[draw_split],
            &[behind.glass],
            &[],
            &[],
            &steps_partial,
            area,
        );
        let partial_pixels = read_target(rig);
        assert_eq!(
            partial_pixels, ref_pixels,
            "{label}: partial-area cached-frost redraw must match reference bit-for-bit"
        );
    }
    interior
}

/// Splitting an unclipped axis-aligned glass surface into its flat interior
/// (`GlassFlat`) plus four disjoint border strips (`Glass`) produces the exact
/// same pixels as drawing the whole glass with `Glass`.
#[test]
#[ignore = "needs a GPU"]
fn split_glass_flat_interior_matches_unsplit_glass() {
    let mut rig = rig(1, false);
    fill_with(&mut rig.slices[0].0, |x, y| {
        if ((x / 8) + (y / 8)) % 2 == 0 {
            [210, 80, 140, 255]
        } else {
            [50, 160, 230, 255]
        }
    });
    let material = record::tests::glass_material([16.0, 12.0, 240.0, 116.0], [[14.0; 2]; 4]);
    assert_glass_matches_unsplit(&rig, &material, &[], None, 0, "GlassFlat split vs Glass");
}

/// Splitting a glass surface clipped by a rounded rectangle (such as the
/// bottom-rounded full-screen Quick Settings shade) produces bit-identical
/// pixels to running the unsplit `Glass` shader over the entire surface.
#[test]
#[ignore = "needs a GPU"]
fn split_clipped_glass_flat_interior_matches_unsplit_glass() {
    let mut rig = rig(1, false);
    fill_with(&mut rig.slices[0].0, |x, y| {
        if ((x / 8) + (y / 8)) % 2 == 0 {
            [180, 95, 220, 255]
        } else {
            [40, 190, 140, 255]
        }
    });
    let material = record::tests::glass_material([0.0, 0.0, W as f32, H as f32], [[0.0; 2]; 4]);
    let rrect_clip = record::ClipRecord::rrect(
        [0.0, 0.0, W as f32, H as f32],
        [0.0, 0.0, 0.0, 0.0],
        [20.0, 20.0, 20.0, 20.0],
    );
    assert_glass_matches_unsplit(
        &rig,
        &material,
        &[rrect_clip],
        None,
        0,
        "clipped GlassFlat split vs Glass",
    );
}

/// Splitting an unclipped translucent glass window into its flat interior
/// (`WindowGlassFlat`) plus four disjoint border strips (`WindowGlass`)
/// produces bit-identical pixels to running unsplit `WindowGlass`.
#[test]
#[ignore = "needs a GPU"]
fn split_window_glass_flat_interior_matches_unsplit_window_glass() {
    let mut rig = rig(2, false);
    fill_with(&mut rig.slices[0].0, |x, y| {
        if ((x / 8) + (y / 8)) % 2 == 0 {
            [200, 75, 165, 255]
        } else {
            [45, 175, 225, 255]
        }
    });
    // Mix translucent and opaque client pixels across the window.
    fill_with(&mut rig.slices[1].0, |x, y| {
        if (x + y) % 3 == 0 {
            [40, 60, 80, 128]
        } else if (x + y) % 3 == 1 {
            [180, 190, 200, 255]
        } else {
            [10, 20, 30, 80]
        }
    });
    let rect = Rect {
        left: 8.0,
        top: 6.0,
        right: 248.0,
        bottom: 122.0,
    };
    let placement = record::Placement::new(rect, rig.slices[1].1.size, None).expect("placement");
    assert_window_glass_matches_unsplit(
        &rig,
        rect,
        10.0,
        6.0,
        0.05,
        &placement,
        None,
        "split window glass",
    );
}

/// A full-screen mobile glass window (`alpha_threshold < 0.0`) with a cached
/// frost overwrites every pixel of the target, so `cull_after_frosts` drops
/// covered draws below it and `WindowGlassFlatOpaque` / `WindowGlassOpaque`
/// draw with `LOAD_OP_DONT_CARE` bit-identically to the unculled blended path.
/// Desktop windows with `alpha_threshold >= 0.0` only cull when the client
/// surface is opaque and `surface_opacity > alpha_threshold`.
#[test]
#[ignore = "needs a GPU"]
fn cached_window_glass_culls_covered_draws_and_matches_blended_reference() {
    use denial_flutter_engine::scene::WindowStyle;
    let mut rig = rig(2, false);
    fill_with(&mut rig.slices[0].0, |x, y| {
        [
            ((x * 7 + y * 3) & 0xff) as u8,
            ((x * 5 + y * 11) & 0xff) as u8,
            ((x * 13 + y * 2) & 0xff) as u8,
            255,
        ]
    });
    // Include fully transparent, semi-transparent, and opaque client pixels.
    fill_with(&mut rig.slices[1].0, |x, y| {
        let a: u8 = if x < 24 && y < 24 {
            0
        } else if ((x / 20) + (y / 20)) % 2 == 0 {
            128
        } else {
            255
        };
        [
            ((x * 3) as u8).min(a),
            ((y * 5) as u8).min(a),
            180u8.min(a),
            a,
        ]
    });
    let full_rect = Rect {
        left: 0.0,
        top: 0.0,
        right: W as f32,
        bottom: H as f32,
    };
    let style = WindowStyle {
        bounds: full_rect,
        content_bounds: full_rect,
        material_bounds: None,
        radius: 0.0,
        frame_color: 0,
        direct_texture: true,
    };
    let local = record::tests::plain_local();
    let client = Arc::clone(&rig.slices[1].1);
    let placement = record::Placement::new(full_rect, client.size, None).expect("placement");
    let win_draw = record::window(
        &local,
        ClipSpan::default(),
        &record::ndc_from_target(W, H),
        &style,
        &Matrix3::IDENTITY,
        1.0,
        Some((&placement, client.size)),
    )
    .expect("window draw")
    .with_glass(0);

    let mut material = record::tests::glass_material([0.0, 0.0, W as f32, H as f32], [[0.0; 2]; 4]);
    material.alpha_threshold = -1.0;
    let behind = record::window_material(
        &material,
        None,
        &local,
        ClipSpan::default(),
        &Matrix3::IDENTITY,
        rig.target.size,
    )
    .expect("window material")
    .expect("in bounds");

    // 1) Produce the cached frost with a fresh frame first.
    let frost = Arc::new(Frost::with_room(&rig.gpu, behind.plan).expect("frost"));
    let mut glass = behind.glass;
    glass.place_frost(&behind.plan, frost.last_storage());
    let (draws, steps) = window_glass_scene(&rig, win_draw, behind.plan, &frost, true, &client, None);
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    submit_and_wait(&rig, &mut frame, &draws, &[glass], &steps);
    let fresh_ref = read_target(&rig);

    // 2) Stage a cached-frost frame (`fresh: false`) and run `cull_after_frosts`.
    // The full-screen background slice must be culled, leaving only the window step.
    let mut staged = empty_staged(1);
    staged.draws = draws;
    staged.glasses = vec![glass];
    staged.outputs = vec![behind.output];
    let mut cached_steps = steps;
    if let Step::Material(m) = cached_steps.last_mut().unwrap() {
        m.fresh = false;
    }
    staged.steps = cached_steps;
    super::cull_after_frosts(&mut staged, rig.target.size);
    assert_eq!(
        staged.culled_draws, 1,
        "wallpaper below cached mobile glass must be culled"
    );
    assert_eq!(
        staged.steps.len(),
        1,
        "only the cached window glass step should remain"
    );
    submit_and_wait(&rig, &mut frame, &staged.draws, &staged.glasses, &staged.steps);
    let culled_pixels = read_target(&rig);
    assert_eq!(
        culled_pixels, fresh_ref,
        "culled DONT_CARE WindowGlassFlatOpaque must be bit-identical to unculled blended WindowGlass"
    );

    // 3) Desktop AR24 window (`alpha_threshold >= 0.0`) without `opaque_surface` must NOT cull below.
    let mut desktop_material = material;
    desktop_material.alpha_threshold = 0.05;
    let desktop_behind = record::window_material(
        &desktop_material,
        None,
        &local,
        ClipSpan::default(),
        &Matrix3::IDENTITY,
        rig.target.size,
    )
    .expect("desktop window material")
    .expect("in bounds");
    let (d_draws, d_steps) = window_glass_scene(
        &rig,
        win_draw,
        desktop_behind.plan,
        &frost,
        false,
        &client,
        None,
    );
    let mut desktop_staged = empty_staged(1);
    desktop_staged.draws = d_draws;
    desktop_staged.glasses = vec![desktop_behind.glass];
    desktop_staged.outputs = vec![desktop_behind.output];
    desktop_staged.steps = d_steps;
    super::cull_after_frosts(&mut desktop_staged, rig.target.size);
    assert_eq!(
        desktop_staged.culled_draws, 0,
        "AR24 desktop window with positive alpha_threshold must not cull draws below"
    );

    // 4) Desktop opaque window (`opaque_surface = Some(...)`, surface_opacity 0.5 > 0.05) DOES cull below.
    let opaque_draw = record::window(
        &local,
        ClipSpan::default(),
        &record::ndc_from_target(W, H),
        &style,
        &Matrix3::IDENTITY,
        0.5,
        Some((&placement, client.size)),
    )
    .expect("opaque window draw")
    .with_glass(0);
    let (o_draws, o_steps) = window_glass_scene(
        &rig,
        opaque_draw,
        desktop_behind.plan,
        &frost,
        false,
        &client,
        Some([0.0, 0.0, W as f32, H as f32]),
    );
    let mut opaque_staged = empty_staged(1);
    opaque_staged.draws = o_draws;
    opaque_staged.glasses = vec![desktop_behind.glass];
    opaque_staged.outputs = vec![desktop_behind.output];
    opaque_staged.steps = o_steps;
    super::cull_after_frosts(&mut opaque_staged, rig.target.size);
    assert_eq!(
        opaque_staged.culled_draws, 1,
        "opaque desktop window with windowOpacity > alpha_threshold and cached frost must cull below"
    );
}

/// An asymmetric standalone glass panel occupying only the upper part of the
/// target (like a partially opened notification shade or top sheet), with a
/// draw over it that triggers the tiled DONT_CARE interior / LOAD border split
/// and draw_standalone_glass border strips, must match an unsplit `Glass`
/// reference bit-for-bit across every pixel.
#[test]
#[ignore = "needs a GPU"]
fn asymmetric_standalone_glass_and_tiled_dont_care_match_unsplit_reference() {
    let mut rig = rig(2, false);
    // Asymmetric colorful background so any vertical mirroring shows up
    // immediately at top vs bottom rows.
    fill_with(&mut rig.slices[0].0, |x, y| {
        if y < H / 2 {
            [230, 50, 40, 255]
        } else if ((x / 8) + (y / 8)) % 2 == 0 {
            [30, 190, 220, 255]
        } else {
            [40, 80, 230, 255]
        }
    });
    // Overlay slice drawn over the panel (translucent badge spanning border + interior).
    fill_with(&mut rig.slices[1].0, |x, y| {
        if (20..236).contains(&x) && (12..116).contains(&y) {
            [240, 220, 60, 160]
        } else {
            [0, 0, 0, 0]
        }
    });
    // Target space is bottom-up: [0, 20, 256, 128] sits in the top 108 rows,
    // leaving the bottom 20 rows uncovered (asymmetric: mirrored would be 0..108).
    // With radius=8 and thickness=2, the flat interior is large enough (>= 128x128
    // after 32x16 tile snapping) to exercise the tiled DONT_CARE split AND all
    // disjoint LOAD border passes.
    let mut material = record::tests::glass_material(
        [0.0, 20.0, W as f32, H as f32],
        [[0.0; 2], [0.0; 2], [8.0; 2], [8.0; 2]],
    );
    material.glass.as_mut().unwrap().thickness = 2.0;
    assert_glass_matches_unsplit(
        &rig,
        &material,
        &[],
        Some(1),
        128 * 128,
        "asymmetric standalone glass + tiled DONT_CARE",
    );
}

/// An asymmetric translucent rounded window placed near the bottom of the
/// target (like a vertically shifted recents card or app above an OSK) must
/// match unsplit blended `WindowGlass` bit-for-bit, both across the whole
/// target (testing border strips and `covers_vk`) and on a partial `area`
/// inside its opaque cover (testing `first_overwrites` DONT_CARE).
#[test]
#[ignore = "needs a GPU"]
fn asymmetric_window_glass_and_opaque_covers_match_unsplit_reference() {
    let mut rig = rig(2, false);
    fill_with(&mut rig.slices[0].0, |x, y| {
        if y < H / 2 {
            [220, 60, 140, 255]
        } else if ((x / 8) + (y / 8)) % 2 == 0 {
            [40, 180, 90, 255]
        } else {
            [35, 95, 225, 255]
        }
    });
    // Translucent client with transparent pixels too (mobile alpha_threshold < 0).
    fill_with(&mut rig.slices[1].0, |x, y| {
        if (x + y) % 4 == 0 {
            [0, 0, 0, 0]
        } else if (x + y) % 4 == 1 {
            [30, 50, 90, 128]
        } else {
            [180, 195, 210, 220]
        }
    });
    // Bottom-aligned asymmetric window in target space: y in [2, 92] (H = 128).
    // Mirroring vertically would shift it to [36, 126], 34 rows off.
    let rect = Rect {
        left: 8.0,
        top: 2.0,
        right: 248.0,
        bottom: 92.0,
    };
    let placement = record::Placement::new(rect, rig.slices[1].1.size, None).expect("placement");
    assert_window_glass_matches_unsplit(
        &rig,
        rect,
        10.0,
        6.0,
        -1.0,
        &placement,
        Some([32, 16, 224, 76]),
        "asymmetric window glass",
    );
}

/// Moving or resizing a non-window glass sheet over a static backdrop expands
/// its frost once to the full target and reuses that superset frost on later
/// positions (top vs bottom, shrunk or shifted) with bit-identical pixels.
#[test]
#[ignore = "needs a GPU"]
fn moving_sheet_expands_and_reuses_superset_frost_bit_identically() {
    let mut rig = rig(1, false);
    fill_with(&mut rig.slices[0].0, |x, y| {
        let top_half = y < H / 2;
        if ((x / 8) + (y / 8)) % 2 == 0 {
            if top_half {
                [230, 50, 60, 255]
            } else {
                [40, 200, 90, 255]
            }
        } else if top_half {
            [35, 110, 235, 255]
        } else {
            [235, 175, 45, 255]
        }
    });
    let build_staged = |rect: [f32; 4]| {
        let mut material = record::tests::glass_material(rect, [[10.0; 2]; 4]);
        material.sigma = [16.0, 16.0];
        let draw = record::material(
            &material,
            &record::tests::plain_local(),
            ClipSpan::default(),
            &Matrix3::IDENTITY,
            rig.target.size,
        )
        .expect("supported material")
        .expect("visible material");
        assert!(draw.plan.halvings >= 2);
        let (draws, mut steps) = scene(&rig, 1, false);
        let mut staged = empty_staged(1);
        staged.draws = draws;
        staged.glasses.push(draw.glass);
        staged.outputs.push(draw.output);
        staged.backdrop_tokens.push(None);
        staged.engine_tokens.push(None);
        staged.backdrop_groups.push(None);
        steps.push(material_step(0, draw.plan, None, false, None));
        staged.steps = steps;
        staged
    };
    let cache_from = |state: &mut super::State, staged: &super::Staged| {
        if let Some(Step::Material(m)) = staged.steps.last() {
            let meta = staged
                .frost_meta
                .get(m.record as usize)
                .and_then(Option::as_ref);
            state.frosts.insert(
                (staged.view_id, super::FrostKey::Record(m.record)),
                super::CachedFrost {
                    frost: Arc::clone(m.frost.as_ref().unwrap()),
                    plan: m.plan,
                    backdrop_token: None,
                    engine_token: None,
                    below: m.below,
                    below_snapshot: meta.map(|f| f.below_snapshot.clone()).unwrap_or_default(),
                    tracked_hash: meta.map(|f| f.tracked_hash).unwrap_or(0),
                    dim: meta.map(|f| f.dim).unwrap_or_default(),
                    glass_hash: meta.map(|f| f.glass_hash).unwrap_or(0),
                    chained_key: meta.and_then(|f| f.chained_key),
                    made: m.made,
                    stale: false,
                    idle_frames: 0,
                },
            );
        }
    };

    let mut state = super::State::default();
    let mut frame = Frame::new(&rig.gpu).expect("frame");

    // Frame 1: sheet near the top.
    let mut s1 = build_staged([16.0, 4.0, 200.0, 48.0]);
    super::SceneComposer::resolve_frosts(&state, &rig.gpu, &mut s1, (W, H), 0, &[])
        .expect("resolve frame 1");
    let m1 = match s1.steps.last().unwrap() {
        Step::Material(m) => m,
        _ => unreachable!(),
    };
    assert!(m1.fresh, "frame 1 builds initial frost");
    submit_and_wait(&rig, &mut frame, &s1.draws, &s1.glasses, &s1.steps);
    state.serial = 1;
    cache_from(&mut state, &s1);

    // Frame 2: sheet grows vertically -> expands once to full target.
    let mut s2 = build_staged([16.0, 4.0, 200.0, 76.0]);
    super::SceneComposer::resolve_frosts(&state, &rig.gpu, &mut s2, (W, H), 0, &[])
        .expect("resolve frame 2");
    let m2 = match s2.steps.last().unwrap() {
        Step::Material(m) => m,
        _ => unreachable!(),
    };
    assert!(m2.fresh, "frame 2 expands to full-target frost");
    assert_eq!(m2.plan.region, [0, 0, W as i32, H as i32]);
    submit_and_wait(&rig, &mut frame, &s2.draws, &s2.glasses, &s2.steps);
    state.serial = 2;
    cache_from(&mut state, &s2);

    // Frame 3: sheet moves asymmetrically to the bottom -> reuses superset frost!
    let bottom_rect = [36.0, 68.0, 228.0, 120.0];
    let mut s3 = build_staged(bottom_rect);
    super::SceneComposer::resolve_frosts(&state, &rig.gpu, &mut s3, (W, H), 0, &[])
        .expect("resolve frame 3");
    let m3 = match s3.steps.last().unwrap() {
        Step::Material(m) => m,
        _ => unreachable!(),
    };
    assert!(!m3.fresh, "frame 3 must reuse expanded superset frost");
    assert_eq!(m3.plan.region, [0, 0, W as i32, H as i32]);
    assert_eq!(s3.remade_why[4], 1, "counted as frost cache reuse");
    submit_and_wait(&rig, &mut frame, &s3.draws, &s3.glasses, &s3.steps);
    let cached_pixels = read_target(&rig);

    // Reference: render Frame 3 cold with no cached frost.
    let mut s_ref = build_staged(bottom_rect);
    super::SceneComposer::resolve_frosts(
        &super::State::default(),
        &rig.gpu,
        &mut s_ref,
        (W, H),
        0,
        &[],
    )
    .expect("resolve reference");
    submit_and_wait(
        &rig,
        &mut frame,
        &s_ref.draws,
        &s_ref.glasses,
        &s_ref.steps,
    );
    let ref_pixels = read_target(&rig);
    assert_eq!(
        cached_pixels, ref_pixels,
        "superset cached frost at asymmetric bottom rect must match cold render bit-for-bit"
    );
}

/// A fullscreen phone window with a top status-bar backing strip still takes
/// `WindowGlassFlat` across its main body while the status-bar strip renders
/// through the top border `WindowGlass` pass, matching unsplit `WindowGlass`
/// bit-for-bit.
#[test]
#[ignore = "needs a GPU"]
fn strip_window_glass_flat_body_matches_unsplit_reference() {
    let mut rig = rig(2, false);
    fill_with(&mut rig.slices[0].0, |x, y| {
        if ((x / 8) + (y / 8)) % 2 == 0 {
            [230, 70, 50, 255]
        } else {
            [40, 150, 225, 255]
        }
    });
    fill_with(&mut rig.slices[1].0, |x, y| {
        if y < 12 {
            // Distinct top edge texels sampled by the status-bar strip.
            [40, 20, 120, 140]
        } else {
            [((x * 3) % 180) as u8, ((y * 5) % 180) as u8, 100, 128]
        }
    });
    let full_rect = Rect {
        left: 0.0,
        top: 0.0,
        right: W as f32,
        bottom: H as f32,
    };
    let presentation = denial_flutter_engine::ExternalTexturePresentation {
        struct_size: std::mem::size_of::<denial_flutter_engine::ExternalTexturePresentation>(),
        width: W as f64,
        height: H as f64,
        source: [0.0, 0.0, W as f64, (H - 16) as f64],
        destination: [0.0, 16.0, W as f64, (H - 16) as f64],
        background: [0.0, 0.0, W as f64, 16.0],
        background_argb: 0,
    };
    let placement =
        record::Placement::new(full_rect, rig.slices[1].1.size, Some(&presentation))
            .expect("strip placement");
    assert!(placement.strip.is_some());
    let interior = assert_window_glass_matches_unsplit(
        &rig,
        full_rect,
        12.0,
        8.0,
        -1.0,
        &placement,
        None,
        "strip window glass",
    );
    assert!(
        interior[1] >= 16,
        "flat interior must stay below the 16px status-bar strip, got {interior:?}"
    );
}

/// A partially-covered background draw beneath an asymmetric cached-frost
/// opaque glass sheet is split by `cull_after_frosts` into its visible pieces
/// (and drawn through `SliceSimpleBatch` when multi-rect), matching the
/// unsplit render bit-for-bit.
#[test]
#[ignore = "needs a GPU"]
fn cull_after_frosts_splits_draw_behind_asymmetric_cached_glass_bit_identically() {
    let mut rig = rig(1, false);
    fill_with(&mut rig.slices[0].0, |x, y| {
        [
            ((x * 3 + y) % 256) as u8,
            ((y * 5 + 40) % 256) as u8,
            ((x + y * 2) % 256) as u8,
            255,
        ]
    });
    // Asymmetric glass sheet covering the top ~84% of the target (flat interior > MIN_SPARED).
    let mut mat = record::tests::glass_material([0.0, 0.0, W as f32, 108.0], [[4.0; 2]; 4]);
    mat.sigma = [8.0, 8.0];
    if let Some(glass) = mat.glass.as_mut() {
        glass.thickness = 4.0;
    }
    let draw = record::material(
        &mat,
        &record::tests::plain_local(),
        ClipSpan::default(),
        &Matrix3::IDENTITY,
        rig.target.size,
    )
    .expect("supported material")
    .expect("visible material");
    let frost = Arc::new(Frost::new(&rig.gpu, draw.plan).expect("frost"));

    // First frame builds the frost cleanly.
    let (draws_init, steps_init) = steps_with(&rig, &draw, &frost, true);
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    submit_and_wait(&rig, &mut frame, &draws_init, &[draw.glass], &steps_init);
    let ref_pixels = read_target(&rig);

    // Second frame reuses the cached frost (fresh = false) and runs
    // `cull_after_frosts`, which must split the background draw around the
    // asymmetric top glass sheet's flat interior.
    let (draws_cached, steps_cached) = steps_with(&rig, &draw, &frost, false);
    let mut staged = empty_staged(1);
    staged.draws = draws_cached;
    staged.glasses.push(draw.glass);
    staged.outputs.push(draw.output);
    staged.steps = steps_cached;
    super::cull_after_frosts(&mut staged, rig.target.size);
    assert!(
        staged.split_draws >= 1,
        "cull_after_frosts must split the full-screen background draw around the asymmetric top glass cover"
    );
    submit_and_wait(
        &rig,
        &mut frame,
        &staged.draws,
        &staged.glasses,
        &staged.steps,
    );
    let split_pixels = read_target(&rig);
    assert_eq!(
        split_pixels, ref_pixels,
        "cull_after_frosts split background draw + SliceSimpleBatch must match unsplit render bit-for-bit"
    );
}

/// A cached-frost translucent `window_glass` underneath an asymmetric cached
/// opaque glass sheet is scissor-clipped (`visible = Some(...)`) when partially
/// covered (both top-covered and bottom-covered) and completely culled when
/// fully covered, matching the unculled render bit-for-bit in every case.
#[test]
#[ignore = "needs a GPU"]
fn cull_after_frosts_culls_and_clips_material_under_asymmetric_cached_glass() {
    let mut rig = rig(2, false);
    // Asymmetric colorful background (top red/green, bottom blue/yellow) so any
    // vertical flip between target and memory coordinates fails immediately.
    fill_with(&mut rig.slices[0].0, |x, y| {
        if y < H / 2 {
            [((x * 3) % 256) as u8, (200 - y) as u8, 20, 255]
        } else {
            [30, ((x + y) % 256) as u8, (120 + y) as u8, 255]
        }
    });
    // Semi-transparent window texture with asymmetric top/bottom bands.
    fill_with(&mut rig.slices[1].0, |x, y| {
        if y < H / 2 {
            [110, 40, ((x * 2) % 128) as u8, 128]
        } else {
            [30, 110, ((y * 2) % 128) as u8, 128]
        }
    });
    let full_rect = Rect {
        left: 0.0,
        top: 0.0,
        right: W as f32,
        bottom: H as f32,
    };
    let style = denial_flutter_engine::scene::WindowStyle {
        bounds: full_rect,
        content_bounds: full_rect,
        material_bounds: None,
        radius: 0.0,
        frame_color: 0,
        direct_texture: true,
    };
    let local = record::tests::plain_local();
    let mut win_mat = record::tests::glass_material([0.0, 0.0, W as f32, H as f32], [[0.0; 2]; 4]);
    win_mat.sigma = [8.0, 8.0];
    win_mat.alpha_threshold = -1.0;
    let win_behind = record::window_material(
        &win_mat,
        None,
        &local,
        ClipSpan::default(),
        &Matrix3::IDENTITY,
        rig.target.size,
    )
    .expect("supported window material")
    .expect("visible window material");
    let client = Arc::clone(&rig.slices[1].1);
    let placement = record::Placement::new(full_rect, client.size, None).expect("placement");
    let win_draw = record::window(
        &local,
        ClipSpan::default(),
        &record::ndc_from_target(W, H),
        &style,
        &Matrix3::IDENTITY,
        1.0,
        Some((&placement, client.size)),
    )
    .expect("window draw")
    .with_glass(0);
    let win_frost = Arc::new(Frost::new(&rig.gpu, win_behind.plan).expect("win frost"));
    let mut frame = Frame::new(&rig.gpu).expect("frame");

    for (label, sheet_rect, expect_culled, expect_pieces) in [
        ("top_cover", [0.0, 0.0, W as f32, 80.0], false, 1usize),
        ("bottom_cover", [0.0, 48.0, W as f32, H as f32], false, 1usize),
        ("bevel_inset_cover", [16.0, 12.0, 240.0, 108.0], false, 4usize),
        ("full_cover", [0.0, 0.0, W as f32, H as f32], true, 0usize),
    ] {
        let sheet = blur_material(&rig, sheet_rect, 8.0);
        let sheet_frost = Arc::new(Frost::new(&rig.gpu, sheet.plan).expect("sheet frost"));

        let build = |fresh: bool| -> super::Staged {
            let mut staged = empty_staged(2);
            let (draws, mut steps) = window_glass_scene(
                &rig,
                win_draw,
                win_behind.plan,
                &win_frost,
                fresh,
                &client,
                None,
            );
            steps.push(material_step(
                1,
                sheet.plan,
                Some(Arc::clone(&sheet_frost)),
                fresh,
                None,
            ));
            staged.draws = draws;
            staged.glasses = vec![win_behind.glass, sheet.glass];
            staged.outputs = vec![win_behind.output, sheet.output];
            staged.steps = steps;
            staged
        };

        // Frame 1: build both frosts and capture unculled reference.
        let ref_staged = build(true);
        submit_and_wait(
            &rig,
            &mut frame,
            &ref_staged.draws,
            &ref_staged.glasses,
            &ref_staged.steps,
        );
        let ref_pixels = read_target(&rig);

        // Frame 2: cached frosts + cull_after_frosts.
        let mut opt_staged = build(false);
        super::cull_after_frosts(&mut opt_staged, rig.target.size);
        if expect_culled {
            assert_eq!(
                opt_staged.culled_materials, 1,
                "{label}: full opaque sheet must cull window_glass completely"
            );
        } else {
            assert_eq!(opt_staged.culled_materials, 0, "{label}: partial cover must keep material");
            let win_step = opt_staged.steps.iter().find_map(|s| match s {
                Step::Material(m) if m.record == 0 => Some(m),
                _ => None,
            });
            assert_eq!(
                win_step.map(|m| m.visible.len()),
                Some(expect_pieces),
                "{label}: window_glass visible scissor count must match exposed strips"
            );
        }
        submit_and_wait(
            &rig,
            &mut frame,
            &opt_staged.draws,
            &opt_staged.glasses,
            &opt_staged.steps,
        );
        let opt_pixels = read_target(&rig);
        assert_eq!(
            opt_pixels, ref_pixels,
            "{label}: culled/clipped window_glass must match unculled reference bit-for-bit"
        );
    }
}

/// Full-resolution (`halvings == 0`) direct horizontal blur from the bottom-up
/// target into `frost.scratch` must produce the exact orientation and Gaussian
/// blur for both asymmetric top-of-target and bottom-of-target glass regions.
#[test]
#[ignore = "needs a GPU"]
fn halvings_zero_direct_blur_matches_asymmetric_top_and_bottom() {
    let mut rig = rig(1, false);
    // Strong top-vs-bottom color contrast: red top half, blue bottom half,
    // with vertical green stripe on the left half so both axes are verified.
    fill_with(&mut rig.slices[0].0, |x, y| {
        let r = if y < H / 2 { 220 } else { 20 };
        let g = if x < W / 2 { 180 } else { 40 };
        let b = if y < H / 2 { 30 } else { 230 };
        [r, g, b, 255]
    });
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    for (label, rect, expect_r_gt_b) in [
        ("top_band", [16.0, 8.0, 240.0, 52.0], true),
        ("bottom_band", [16.0, 76.0, 240.0, 120.0], false),
    ] {
        let draw = blur_material(&rig, rect, 2.5);
        assert_eq!(
            draw.plan.halvings, 0,
            "{label}: sigma=2.5 must exercise the halvings == 0 direct blur path"
        );
        let frost = Arc::new(Frost::new(&rig.gpu, draw.plan).expect("frost"));
        let (draws, steps) = steps_with(&rig, &draw, &frost, true);
        submit_and_wait(&rig, &mut frame, &draws, &[draw.glass], &steps);

        // Sample interior pixels on both left (high green) and right (low green)
        // of the blurred band. `pixel()` indexes target memory rows (bottom-up:
        // target y -> memory row H - 1 - y). Any y-flip would swap red and blue;
        // any x error would break left vs right green.
        let cy = ((rect[1] + rect[3]) * 0.5) as u32;
        let mem_y = H - 1 - cy;
        let left_px = pixel(&rig.target_buffer, 48, mem_y);
        let right_px = pixel(&rig.target_buffer, 208, mem_y);
        if expect_r_gt_b {
            assert!(
                left_px[0] > 180 && left_px[2] < 60 && left_px[1] > 140,
                "{label} left pixel wrong (expected red+green): {left_px:?}"
            );
            assert!(
                right_px[0] > 180 && right_px[2] < 60 && right_px[1] < 80,
                "{label} right pixel wrong (expected red, low green): {right_px:?}"
            );
        } else {
            assert!(
                left_px[2] > 190 && left_px[0] < 60 && left_px[1] > 140,
                "{label} left pixel wrong (expected blue+green): {left_px:?}"
            );
            assert!(
                right_px[2] > 190 && right_px[0] < 60 && right_px[1] < 80,
                "{label} right pixel wrong (expected blue, low green): {right_px:?}"
            );
        }
        // Check the horizontal blur actually smoothed the x = W/2 transition
        // (middle pixel green must sit midway between 180 and 40).
        let mid_px = pixel(&rig.target_buffer, W / 2, mem_y);
        assert!(
            (85..=135).contains(&mid_px[1]),
            "{label} horizontal blur did not smooth x=W/2 edge: {mid_px:?}"
        );
    }
}

/// Sliding a flat glass sheet and a constant-sample solid slice (1x1 clamped
/// texel) vertically keeps their interior fingerprints invariant across target
/// regions wholly inside them.
#[test]
fn sliding_flat_glass_and_solid_backdrop_keeps_interior_fingerprint() {
    use std::hash::{DefaultHasher, Hasher};
    let size = (W, H);
    let region = [20, 20, 236, 70];
    let ndc = record::ndc_from_target(W, H);
    let solid_a = record::slice_blit(
        &SliceBlit {
            source: [31.5, 31.5, 32.5, 32.5],
            destination: [0.0, 0.0, W as f64, 96.0],
        },
        (64, 64),
        false,
        &ndc,
    );
    let solid_b = record::slice_blit(
        &SliceBlit {
            source: [31.5, 31.5, 32.5, 32.5],
            destination: [0.0, -10.0, W as f64, 110.0],
        },
        (64, 64),
        false,
        &ndc,
    );
    let ia = solid_a.constant_sample_interior(size).expect("solid_a interior");
    let ib = solid_b.constant_sample_interior(size).expect("solid_b interior");
    assert!(record::pixels_contain(ia, region));
    assert!(record::pixels_contain(ib, region));
    let mut ha = DefaultHasher::new();
    let mut hb = DefaultHasher::new();
    solid_a.hash_constant_sample(&mut ha);
    solid_b.hash_constant_sample(&mut hb);
    assert_eq!(ha.finish(), hb.finish(), "sliding solid slice must keep interior hash");

    let mut mat_a = record::tests::glass_material([0.0, -20.0, W as f32, 108.0], [[8.0; 2]; 4]);
    let mut mat_b = record::tests::glass_material([0.0, 0.0, W as f32, 128.0], [[8.0; 2]; 4]);
    mat_a.sigma = [8.0, 8.0];
    mat_b.sigma = [8.0, 8.0];
    let mut ga = record::material(&mat_a, &record::tests::plain_local(), ClipSpan::default(), &Matrix3::IDENTITY, size)
        .unwrap()
        .unwrap();
    let mut gb = record::material(&mat_b, &record::tests::plain_local(), ClipSpan::default(), &Matrix3::IDENTITY, size)
        .unwrap()
        .unwrap();
    let whole_plan = ga.plan.with_region([0, 0, W as i32, H as i32], size).unwrap();
    ga.glass.place_frost(&whole_plan, (64, 32));
    gb.glass.place_frost(&whole_plan, (64, 32));
    let fa = ga.glass.flat_interior_rect(&[]).expect("ga flat interior");
    let fb = gb.glass.flat_interior_rect(&[]).expect("gb flat interior");
    assert!(record::pixels_contain(fa, region));
    assert!(record::pixels_contain(fb, region));
    let mut hga = DefaultHasher::new();
    let mut hgb = DefaultHasher::new();
    ga.glass.hash_flat_interior(42, &mut hga);
    gb.glass.hash_flat_interior(42, &mut hgb);
    assert_eq!(hga.finish(), hgb.finish(), "sliding flat glass must keep interior hash");
}

/// Impeller Vulkan vs Stagecraft Vulkan differential pixel & GPU timing
/// validation for direct-draw ops.
///
/// Generate the golden bundle with `denial_dl_golden_bench` (from the Flutter
/// engine build), then run with `DENIAL_OP_GOLDEN_BIN=<path>` (defaults to
/// `/tmp/denial_op_golden.bin`), `DENIAL_COMPOSER_TEST_NODE=/dev/dri/renderD...`,
/// and `DENIAL_COMPOSER_GPU_TIMING=1`:
/// `cargo test -p denial-stagecraft op_golden_differential_and_timing -- --ignored --nocapture`
#[test]
#[ignore]
fn op_golden_differential_and_timing() {
    let path = std::env::var("DENIAL_OP_GOLDEN_BIN")
        .unwrap_or_else(|_| "/tmp/denial_op_golden.bin".to_string());
    let data = std::fs::read(&path).unwrap_or_else(|e| {
        panic!("Cannot read Impeller golden bundle at {path}: {e}");
    });

    struct Reader<'a> {
        buf: &'a [u8],
        pos: usize,
    }
    impl<'a> Reader<'a> {
        fn u32(&mut self) -> u32 {
            let v = u32::from_le_bytes(self.buf[self.pos..self.pos + 4].try_into().unwrap());
            self.pos += 4;
            v
        }
        fn bool(&mut self) -> bool {
            self.u32() != 0
        }
        fn f32(&mut self) -> f32 {
            let v = f32::from_le_bytes(self.buf[self.pos..self.pos + 4].try_into().unwrap());
            self.pos += 4;
            v
        }
        fn f32x4(&mut self) -> [f32; 4] {
            [self.f32(), self.f32(), self.f32(), self.f32()]
        }
        fn f64(&mut self) -> f64 {
            let v = f64::from_le_bytes(self.buf[self.pos..self.pos + 8].try_into().unwrap());
            self.pos += 8;
            v
        }
        fn bytes(&mut self, n: usize) -> &'a [u8] {
            let s = &self.buf[self.pos..self.pos + n];
            self.pos += n;
            s
        }
    }

    let mut r = Reader { buf: &data, pos: 0 };
    assert_eq!(r.u32(), 0x444C_4732u32, "unexpected golden bundle magic (DLG2)");
    let num_cases = r.u32() as usize;

    let fd = node();
    let gpu = Gpu::new(fd.as_fd()).expect("Stagecraft device");
    let gbm = GbmDevice::new(DrmDeviceFd::new(smithay::utils::DeviceFd::from(fd))).expect("GBM");
    let mut frame = Frame::new(&gpu).expect("Stagecraft frame");

    println!();
    println!(
        "{:<34} | {:>5} | {:>7} {:>6} {:>6} {:>6} | {:>8} {:>8} {:>7} | {:>8} {:>8} {:>6}",
        "Case",
        "Ops",
        "IntMax",
        "MaxDf",
        ">2px%",
        "RMSE",
        "ImpCPU",
        "ScCPU",
        "CPUx",
        "ImpSync",
        "ScSync",
        "ScGPU"
    );
    println!("{}", "-".repeat(126));

    let mut failures: Vec<String> = Vec::new();
    let mut total_imp_cpu = 0.0f64;
    let mut total_sc_cpu = 0.0f64;
    let mut total_imp_sync = 0.0f64;
    let mut total_sc_sync = 0.0f64;
    let mut total_sc_gpu = 0.0f64;

    for _ in 0..num_cases {
        let name_len = r.u32() as usize;
        let name = std::str::from_utf8(r.bytes(name_len)).unwrap().to_string();
        let width = r.u32();
        let height = r.u32();
        let imp_cpu_us = r.f64();
        let imp_sync_us = r.f64();

        let n_shapes = r.u32() as usize;
        let mut shapes = Vec::with_capacity(n_shapes);
        let mut pending_grads = Vec::new();
        for shape_idx in 0..n_shapes {
            let kind = r.u32();
            let aa = r.bool();
            let even_odd = r.bool();
            let tile_mode = r.u32();
            let clip_first = r.u32();
            let clip_count = r.u32();
            let grad_first = r.u32();
            let grad_count = r.u32();
            let edge_first = r.u32();
            let edge_count = r.u32();
            let rect = r.f32x4();
            let [rt0, rt1, rt2, rt3] = r.f32x4();
            let [rb0, rb1, rb2, rb3] = r.f32x4();
            let radii = [[rt0, rt1], [rt2, rt3], [rb0, rb1], [rb2, rb3]];
            let rgba = r.f32x4();
            let stroke_width = r.f32();
            let blur_sigma = r.f32();
            let opacity = r.f32();
            let grad_pts = r.f32x4();
            let mut sh = match kind {
                0 => record::Shape::rect(rect, rgba, aa),
                1 => record::Shape::rrect(rect, radii, rgba, stroke_width, aa),
                2 => {
                    let cx = 0.5 * (rect[0] + rect[2]);
                    let cy = 0.5 * (rect[1] + rect[3]);
                    let rad = 0.5 * (rect[2] - rect[0]);
                    record::Shape::circle(cx, cy, rad, rgba, stroke_width, aa)
                }
                3 => record::Shape::oval(rect, rgba, stroke_width, aa),
                4 => record::Shape::rrect_blur(rect, radii[0][0], blur_sigma, rgba),
                _ => record::Shape::path(rect, edge_first, edge_count, even_odd, rgba, aa),
            };
            if clip_count > 0 {
                sh = sh.with_clips(ClipSpan {
                    first: clip_first,
                    count: clip_count,
                });
            }
            if (opacity - 1.0).abs() > 1e-6 {
                sh = sh.with_opacity(opacity);
            }
            shapes.push(sh);
            if grad_count > 0 {
                pending_grads.push((
                    shape_idx,
                    grad_first,
                    grad_count,
                    grad_pts,
                    tile_mode,
                    rgba[3],
                ));
            }
        }

        let n_stops = r.u32() as usize;
        let mut raw_stops = Vec::with_capacity(n_stops);
        for _ in 0..n_stops {
            let rgba = r.f32x4();
            let stop = r.f32();
            raw_stops.push((stop, rgba));
        }
        let mut grad_stops = Vec::new();
        for (shape_idx, grad_first, grad_count, grad_pts, tile_mode, paint_alpha) in pending_grads {
            let slice = &raw_stops[grad_first as usize..(grad_first + grad_count) as usize];
            let (first, count) = record::push_grad_stops(slice.iter().copied(), &mut grad_stops);
            shapes[shape_idx] = shapes[shape_idx].with_linear_gradient(
                [grad_pts[0], grad_pts[1]],
                [grad_pts[2], grad_pts[3]],
                tile_mode,
                paint_alpha,
                first,
                count,
            );
        }

        let n_clips = r.u32() as usize;
        let mut clips = Vec::with_capacity(n_clips);
        for _ in 0..n_clips {
            let kind = r.u32();
            let even_odd = r.bool();
            let edge_first = r.u32();
            let edge_count = r.u32();
            let rect = r.f32x4();
            let rt = r.f32x4();
            let rb = r.f32x4();
            clips.push(match kind {
                0 => record::ClipRecord::rect(rect),
                1 => record::ClipRecord::rrect(rect, rt, rb),
                2 => record::ClipRecord::oval(rect),
                _ => record::ClipRecord::path_clip_fill(rect, edge_first, edge_count, even_odd),
            });
        }

        let n_edges = r.u32() as usize;
        let mut edges = Vec::with_capacity(n_edges);
        for _ in 0..n_edges {
            edges.push(r.f32x4());
        }

        let n_textures = r.u32() as usize;
        let mut tex_images: Vec<(GbmBuffer, Arc<Image>)> = Vec::with_capacity(n_textures);
        for _ in 0..n_textures {
            let tw = r.u32();
            let th = r.u32();
            let rgba = r.bytes((tw as usize) * (th as usize) * 4);
            let mut buf = allocate_sized(&gbm, tw, th);
            buf.map_mut(0, 0, tw, th, |mapping| {
                let stride = mapping.stride() as usize;
                let dst = mapping.buffer_mut();
                let row_bytes = (tw as usize) * 4;
                for y in 0..th as usize {
                    dst[y * stride..y * stride + row_bytes]
                        .copy_from_slice(&rgba[y * row_bytes..(y + 1) * row_bytes]);
                }
            })
            .expect("upload texture");
            let img = gpu
                .import(&buf.export().unwrap(), Usage::Sampled, None)
                .expect("import texture");
            tex_images.push((buf, img));
        }

        let n_tex_quads = r.u32() as usize;
        let mut tex_quads = Vec::with_capacity(n_tex_quads);
        for _ in 0..n_tex_quads {
            let mode = r.u32();
            let tex_idx = r.u32();
            let _nearest = r.u32();
            let strict = r.bool();
            let clip_first = r.u32();
            let clip_count = r.u32();
            let use_alpha = r.bool();
            let gamma = r.bool();
            let dst = r.f32x4();
            let src = r.f32x4();
            let rgba = r.f32x4();
            let blur_sigma = r.f32();
            let tex_size = tex_images[tex_idx as usize].1.size;
            let mut q = match mode {
                0 => record::TexQuad::image(dst, src, tex_size, rgba[3], strict),
                1 => record::TexQuad::glyph(dst, src, tex_size, rgba, false, use_alpha, gamma),
                2 => record::TexQuad::glyph(dst, src, tex_size, rgba, true, use_alpha, false),
                _ => record::TexQuad::glyph_blur(dst, src, tex_size, rgba, blur_sigma, use_alpha),
            };
            if clip_count > 0 {
                q = q.with_clips(ClipSpan {
                    first: clip_first,
                    count: clip_count,
                });
            }
            tex_quads.push(q);
        }

        let n_steps = r.u32() as usize;
        let mut steps: Vec<Step> = Vec::with_capacity(n_steps);
        for _ in 0..n_steps {
            let is_tex = r.bool();
            let tex_idx = r.u32();
            let nearest = r.bool();
            let first = r.u32();
            let count = r.u32();
            if count == 0 {
                continue;
            }
            if is_tex {
                steps.push(Step::TexQuads {
                    image: Arc::clone(&tex_images[tex_idx as usize].1),
                    nearest,
                    first,
                    count,
                    content: u64::from(tex_idx),
                });
            } else {
                steps.push(Step::Shapes { first, count });
            }
        }

        let golden = r.bytes((width as usize) * (height as usize) * 4);

        // Allocate GBM linear target of (width, height).
        let target_buffer = allocate_sized(&gbm, width, height);
        let target = gpu
            .import(&target_buffer.export().unwrap(), Usage::Target, None)
            .expect("import target");

        let mut run_once = |serial: u64| -> (f64, f64, Option<f64>) {
            let t0 = Instant::now();
            let done = frame
                .submit_with_shapes(
                    serial,
                    &target,
                    &[],
                    &[],
                    &[],
                    None,
                    &clips,
                    &edges,
                    &shapes,
                    &grad_stops,
                    &tex_quads,
                    &[],
                    [[0.0; 4]; 2],
                    &[],
                    &steps,
                    &[],
                    &[],
                    WHOLE,
                    0,
                    None,
                    None,
                    None,
                    &[],
                    None,
                )
                .expect("Stagecraft submit_with_shapes");
            let t1 = Instant::now();
            if let Some(done) = done {
                assert!(wait_fd(done.as_fd(), 5000), "Stagecraft fence timeout");
            }
            let gpu_us = frame.wait_and_take_gpu_us();
            let t2 = Instant::now();
            (
                t1.duration_since(t0).as_secs_f64() * 1e6,
                t2.duration_since(t0).as_secs_f64() * 1e6,
                gpu_us,
            )
        };

        let mut serial = 1u64;
        for _ in 0..5 {
            run_once(serial);
            serial += 1;
        }
        let iters = if width > 512 { 30 } else { 40 };
        let mut sum_cpu = 0.0;
        let mut sum_sync = 0.0;
        let mut sum_gpu = 0.0;
        let mut gpu_samples = 0u32;
        for _ in 0..iters {
            let (c, s, g) = run_once(serial);
            serial += 1;
            sum_cpu += c;
            sum_sync += s;
            if let Some(gu) = g {
                sum_gpu += gu;
                gpu_samples += 1;
            }
        }
        let sc_cpu_us = sum_cpu / f64::from(iters);
        let sc_sync_us = sum_sync / f64::from(iters);
        let sc_gpu_us = if gpu_samples > 0 {
            sum_gpu / f64::from(gpu_samples)
        } else {
            0.0
        };

        // Readback Stagecraft pixels (bottom-up memory row H - 1 - y corresponds
        // to top-down Impeller row y).
        let (max_diff, interior_max_diff, gt2_count, rmse, worst) = target_buffer
            .map(0, 0, width, height, |mapping| {
                let stride = mapping.stride() as usize;
                let bytes = mapping.buffer();
                let w = width as usize;
                let h = height as usize;
                let mut max_diff = 0u8;
                let mut interior_max = 0u8;
                let mut gt2 = 0usize;
                let mut sq_sum = 0u64;
                let mut worst: (usize, usize, [u8; 4], [u8; 4]) = (0, 0, [0; 4], [0; 4]);

                let gold_px = |x: usize, y: usize| -> [u8; 4] {
                    let i = (y * w + x) * 4;
                    [golden[i], golden[i + 1], golden[i + 2], golden[i + 3]]
                };

                for y in 0..h {
                    let mem_y = h - 1 - y;
                    for x in 0..w {
                        let at = mem_y * stride + x * 4;
                        let got = [bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]];
                        let exp = gold_px(x, y);
                        let mut px_max = 0u8;
                        for c in 0..4 {
                            let d = got[c].abs_diff(exp[c]);
                            px_max = px_max.max(d);
                            sq_sum += u64::from(d) * u64::from(d);
                        }
                        if px_max > max_diff {
                            max_diff = px_max;
                            worst = (x, y, exp, got);
                        }
                        if px_max > 2 {
                            gt2 += 1;
                        }
                        if x > 0 && x + 1 < w && y > 0 && y + 1 < h {
                            let mut uniform = true;
                            'nbr: for dy in [-1isize, 0, 1] {
                                for dx in [-1isize, 0, 1] {
                                    let nb = gold_px((x as isize + dx) as usize, (y as isize + dy) as usize);
                                    for c in 0..4 {
                                        if nb[c].abs_diff(exp[c]) > 2 {
                                            uniform = false;
                                            break 'nbr;
                                        }
                                    }
                                }
                            }
                            if uniform {
                                interior_max = interior_max.max(px_max);
                            }
                        }
                    }
                }
                let rmse = (sq_sum as f64 / (w * h * 4) as f64).sqrt();
                (max_diff, interior_max, gt2, rmse, worst)
            })
            .expect("map Stagecraft target");

        let pct_gt2 = 100.0 * gt2_count as f64 / (width as f64 * height as f64);
        let cpu_x = if sc_cpu_us > 0.0 {
            imp_cpu_us / sc_cpu_us
        } else {
            0.0
        };

        println!(
            "{:<34} | {:>5} | {:>7} {:>6} {:>5.2}% {:>6.2} | {:>6.1}us {:>6.1}us {:>6.1}x | {:>6.1}us {:>6.1}us {:>5.1}us",
            name,
            shapes.len() + tex_quads.len(),
            interior_max_diff,
            max_diff,
            pct_gt2,
            rmse,
            imp_cpu_us,
            sc_cpu_us,
            cpu_x,
            imp_sync_us,
            sc_sync_us,
            sc_gpu_us,
        );

        total_imp_cpu += imp_cpu_us;
        total_sc_cpu += sc_cpu_us;
        total_imp_sync += imp_sync_us;
        total_sc_sync += sc_sync_us;
        total_sc_gpu += sc_gpu_us;

        let has_glyph_blur = tex_quads
            .iter()
            .any(|q| q.flags[0] == record::TEX_MODE_GLYPH_BLUR);
        let max_interior = if has_glyph_blur { 8 } else { 2 };
        if interior_max_diff > max_interior || rmse > 3.5 || pct_gt2 > 2.5 {
            failures.push(format!(
                "{name}: interior_max={interior_max_diff} max={max_diff} gt2={pct_gt2:.2}% rmse={rmse:.2} worst=@({},{}) exp={:?} got={:?}",
                worst.0, worst.1, worst.2, worst.3
            ));
        }
    }

    println!("{}", "-".repeat(126));
    println!(
        "{:<34} | {:>5} | {:>28} | {:>6.1}us {:>6.1}us {:>6.1}x | {:>6.1}us {:>6.1}us {:>5.1}us",
        "TOTAL ACROSS ALL CASES",
        "",
        "",
        total_imp_cpu,
        total_sc_cpu,
        total_imp_cpu / total_sc_cpu.max(1e-6),
        total_imp_sync,
        total_sc_sync,
        total_sc_gpu,
    );
    println!();

    assert!(
        failures.is_empty(),
        "Differential validation failures:\n{}",
        failures.join("\n")
    );
}

/// Poisoning a cached superset frost snapshot for damage outside the sampled
/// subregion leaves subregion hashes identical while invalidating any region
/// that later overlaps the damaged area (and deduplicates repeated damage).
#[test]
fn poison_damaged_snapshot_isolates_and_invalidates_damaged_subregions() {
    let base: Arc<[super::DrawnSnap]> = Arc::from([super::DrawnSnap {
        bounds: [0, 0, 256, 128],
        fingerprint: 42,
        interior: None,
        dim: None,
        tracked_content: 0,
        tracked: false,
        exterior_corner: 0,
    }]);
    let mut scratch = Vec::new();
    let outside_region = [0, 72, 256, 128];
    let damaged_region = [0, 0, 64, 48];
    let (h_before, _) =
        super::hash_below_region(&base, |s| s, outside_region, false, &mut scratch, |_, _| {});
    let (h_hit_before, _) =
        super::hash_below_region(&base, |s| s, damaged_region, false, &mut scratch, |_, _| {});

    let poisoned = super::poison_damaged_snapshot(&base, &[[8, 8, 40, 32]], [0, 0, 256, 128]);
    assert_eq!(poisoned.len(), 2);
    // Repeated damage inside the same poisoned box must not grow the snapshot.
    let poisoned_again =
        super::poison_damaged_snapshot(&poisoned, &[[12, 12, 36, 28]], [0, 0, 256, 128]);
    assert_eq!(poisoned_again.len(), 2);

    let (h_after, _) =
        super::hash_below_region(&poisoned, |s| s, outside_region, false, &mut scratch, |_, _| {});
    let (h_hit_after, _) =
        super::hash_below_region(&poisoned, |s| s, damaged_region, false, &mut scratch, |_, _| {});
    assert_eq!(
        h_before, h_after,
        "damage outside subregion must keep subregion snapshot hash unchanged"
    );
    assert_ne!(
        h_hit_before, h_hit_after,
        "subregion overlapping earlier damage must invalidate against poisoned snapshot"
    );
}

/// Fused single-dispatch shared-memory compute frost matches the multi-pass
/// graphics fallback (Downsample -> H-Blur -> V-Blur) within 1 LSB across
/// scales (sx = 1, 2, 4, 8) and edge-clamped regions, without allocating
/// `frost.scratch` on the compute path.
#[test]
#[ignore = "needs a GPU"]
fn fused_compute_frost_matches_graphics_fallback_across_scales_and_edges() {
    let mut rig = rig(1, false);
    fill_with(&mut rig.slices[0].0, |x, y| {
        let r = ((x.wrapping_mul(37) ^ y.wrapping_mul(17)) & 0xff) as u8;
        let g = if y < H / 2 { 210 } else { 45 };
        let b = if ((x / 12) + (y / 12)) % 2 == 0 {
            235
        } else {
            30
        };
        [r, g, b, 255]
    });
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let cases = [
        ("sx1_center", [40.0, 20.0, 216.0, 108.0], 2.5f32, 0u32),
        ("sx1_top_left_edge", [0.0, 0.0, 96.0, 52.0], 3.0f32, 0u32),
        ("sx2_bottom_right_edge", [120.0, 56.0, W as f32, H as f32], 4.5f32, 1u32),
        ("sx4_full_edges", [0.0, 0.0, W as f32, H as f32], 10.0f32, 2u32),
        ("sx8_asymmetric_top", [16.0, 4.0, 240.0, 64.0], 24.0f32, 3u32),
        ("sx16_heavy_blur", [0.0, 0.0, W as f32, H as f32], 32.0f32, 4u32),
    ];
    for (label, rect, sigma, expected_halvings) in cases {
        let draw = blur_material(&rig, rect, sigma);
        assert_eq!(
            draw.plan.halvings, expected_halvings,
            "{label}: unexpected halvings for sigma={sigma}"
        );
        assert!(
            super::material::uses_fused_compute(&draw.plan),
            "{label}: expected fused compute path for radius={:?}",
            draw.plan.radius
        );

        let compute_frost = Arc::new(Frost::new(&rig.gpu, draw.plan).expect("compute frost"));
        assert_eq!(
            compute_frost.scratch.is_some(),
            super::material::uses_staged_compute(&draw.plan),
            "{label}: compute frost scratch allocation mismatch"
        );
        let (draws_c, steps_c) = steps_with(&rig, &draw, &compute_frost, true);
        submit_and_wait(&rig, &mut frame, &draws_c, &[draw.glass], &steps_c);
        let compute_pixels = read_target(&rig);

        let graphics_pixels = super::material::with_graphics_frost_fallback(|| {
            let gfx_frost = Arc::new(Frost::new(&rig.gpu, draw.plan).expect("graphics frost"));
            assert!(
                gfx_frost.scratch.is_some(),
                "{label}: graphics fallback frost must allocate scratch"
            );
            let (draws_g, steps_g) = steps_with(&rig, &draw, &gfx_frost, true);
            submit_and_wait(&rig, &mut frame, &draws_g, &[draw.glass], &steps_g);
            read_target(&rig)
        });

        let mut max_diff = 0i32;
        let mut worst = None;
        for (idx, (c, g)) in compute_pixels.iter().zip(graphics_pixels.iter()).enumerate() {
            for ch in 0..4 {
                let d = (i32::from(c[ch]) - i32::from(g[ch])).abs();
                if d > max_diff {
                    max_diff = d;
                    worst = Some((idx as u32 % W, idx as u32 / W, *c, *g));
                }
            }
        }
        // The 3-pass graphics fallback quantizes to 8-bit UNORM after
        // downsample and again after horizontal blur (plus 8-bit hardware
        // bilinear tap interpolation), whereas the fused compute shader keeps
        // intermediate values in f16 LDS and quantizes once on store; allow up
        // to 2 LSB on high-frequency patterns.
        assert!(
            max_diff <= 2,
            "{label}: compute vs graphics frost differed by {max_diff} LSB (worst={worst:?})"
        );
    }
}

/// Subgroup-cooperative zero-LDS downsample (`frost_downsample_subgroup.comp`)
/// matches `frost_downsample.comp` within <= 1 LSB on every pixel for both
/// `h3` (4x4 taps) and `h4` (8x8 taps).
#[test]
#[ignore = "needs a GPU"]
fn subgroup_downsample_matches_scalar_compute_downsample_within_one_lsb() {
    let mut rig = rig(1, false);
    fill_with(&mut rig.slices[0].0, |x, y| {
        let r = ((x.wrapping_mul(41) ^ y.wrapping_mul(23)) & 0xff) as u8;
        let g = ((x.wrapping_add(y.wrapping_mul(3))) & 0xff) as u8;
        let b = if ((x / 7) + (y / 11)) % 2 == 0 {
            240
        } else {
            20
        };
        [r, g, b, 255]
    });
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    for (label, rect, sigma) in [
        ("h3_4x4", [0.0, 0.0, W as f32, H as f32], 24.0f32),
        ("h4_8x8", [0.0, 0.0, W as f32, H as f32], 32.0f32),
    ] {
        let draw = blur_material(&rig, rect, sigma);
        assert!(
            super::material::uses_staged_compute(&draw.plan),
            "{label}: expected staged compute downsample"
        );
        let sub_frost = Arc::new(Frost::new(&rig.gpu, draw.plan).expect("subgroup frost"));
        let (draws_s, steps_s) = steps_with(&rig, &draw, &sub_frost, true);
        submit_and_wait(&rig, &mut frame, &draws_s, &[draw.glass], &steps_s);
        let subgroup_pixels = read_target(&rig);

        let baseline_pixels = super::material::with_subgroup_downsample_disabled(|| {
            let base_frost = Arc::new(Frost::new(&rig.gpu, draw.plan).expect("base frost"));
            let (draws_b, steps_b) = steps_with(&rig, &draw, &base_frost, true);
            submit_and_wait(&rig, &mut frame, &draws_b, &[draw.glass], &steps_b);
            read_target(&rig)
        });

        let mut max_diff = 0i32;
        let mut worst = None;
        for (idx, (s, b)) in subgroup_pixels.iter().zip(baseline_pixels.iter()).enumerate() {
            for ch in 0..4 {
                let d = (i32::from(s[ch]) - i32::from(b[ch])).abs();
                if d > max_diff {
                    max_diff = d;
                    worst = Some((idx as u32 % W, idx as u32 / W, *s, *b));
                }
            }
        }
        assert!(
            max_diff <= 1,
            "{label}: subgroup vs baseline compute downsample differed by {max_diff} LSB (worst={worst:?})"
        );
    }

    // Verify FROST_FLAG_STRIP (mobile status-bar inset backing strip) parity
    // for both 4x4 (h3) and 8x8 (h4) direct-source subgroup downsamples.
    for (label, sigma) in [("h3_strip_4x4", 24.0f32), ("h4_strip_8x8", 32.0f32)] {
        let draw = blur_material(&rig, [0.0, 0.0, W as f32, H as f32], sigma);
        let direct = device::DirectFrostSource {
            image: Arc::clone(&rig.slices[0].1),
            origin: [0.0, 0.0],
            scale: [1.0 / W as f32, 1.0 / H as f32],
            uv_limits: [0.5 / W as f32, 0.5 / H as f32, 1.0 - 0.5 / W as f32, 1.0 - 0.5 / H as f32],
            strip: Some(([0.0, 0.0, 1.0, 24.0 / H as f32], [0.5 / W as f32, 0.5 / H as f32])),
            force_opaque: true,
            swap_axes: false,
            preplanned: true,
        };
        let build_step = |frost: &Arc<Frost>| {
            let mut glass = draw.glass;
            glass.place_frost(&draw.plan, frost.last_storage());
            let step = Step::Material(MaterialStep {
                record: 0,
                plan: draw.plan,
                frost: Some(Arc::clone(frost)),
                fresh: true,
                below: 0,
                made: 1,
                window: None,
                frozen: None,
                shared_with_leader: None,
                chain_from: None,
                direct_source: Some(direct.clone()),
                visible: Vec::new(),
            });
            (glass, vec![step])
        };

        let sub_frost = Arc::new(Frost::new(&rig.gpu, draw.plan).expect("subgroup strip frost"));
        let (glass_s, steps_s) = build_step(&sub_frost);
        submit_and_wait(&rig, &mut frame, &[], &[glass_s], &steps_s);
        let subgroup_pixels = read_target(&rig);

        let baseline_pixels = super::material::with_subgroup_downsample_disabled(|| {
            let base_frost = Arc::new(Frost::new(&rig.gpu, draw.plan).expect("base strip frost"));
            let (glass_b, steps_b) = build_step(&base_frost);
            submit_and_wait(&rig, &mut frame, &[], &[glass_b], &steps_b);
            read_target(&rig)
        });

        let mut max_diff = 0i32;
        let mut worst = None;
        for (idx, (s, b)) in subgroup_pixels.iter().zip(baseline_pixels.iter()).enumerate() {
            for ch in 0..4 {
                let d = (i32::from(s[ch]) - i32::from(b[ch])).abs();
                if d > max_diff {
                    max_diff = d;
                    worst = Some((idx as u32 % W, idx as u32 / W, *s, *b));
                }
            }
        }
        assert!(
            max_diff <= 1,
            "{label}: subgroup vs baseline strip downsample differed by {max_diff} LSB (worst={worst:?})"
        );
    }
}

/// Full-screen superset frost reuse succeeds when tracked client damage lands
/// strictly outside the current material's read region, and rebuilds if the
/// material later moves into that damaged area even after damage clears.
#[test]
#[ignore = "needs a GPU"]
fn superset_frost_reuses_under_outside_tracked_damage_and_invalidates_on_overlap() {
    let mut rig = rig(1, false);
    fill_with(&mut rig.slices[0].0, |_x, y| {
        if y < H / 2 {
            [220, 60, 40, 255]
        } else {
            [40, 120, 230, 255]
        }
    });
    let build_staged = |rect: [f32; 4]| {
        let mut material = record::tests::glass_material(rect, [[8.0; 2]; 4]);
        material.sigma = [8.0, 8.0];
        let draw = record::material(
            &material,
            &record::tests::plain_local(),
            ClipSpan::default(),
            &Matrix3::IDENTITY,
            rig.target.size,
        )
        .expect("supported material")
        .expect("visible material");
        let (draws, mut steps) = scene(&rig, 1, false);
        if let Step::Draws(batch) = &mut steps[0] {
            batch.damage_tracked = true;
        }
        let mut staged = empty_staged(1);
        staged.draws = draws;
        staged.glasses.push(draw.glass);
        staged.outputs.push(draw.output);
        staged.backdrop_tokens.push(None);
        staged.engine_tokens.push(None);
        staged.backdrop_groups.push(None);
        steps.push(material_step(0, draw.plan, None, false, None));
        staged.steps = steps;
        staged
    };
    let cache_from = |state: &mut super::State, staged: &super::Staged| {
        if let Some(Step::Material(m)) = staged.steps.last() {
            let meta = staged
                .frost_meta
                .get(m.record as usize)
                .and_then(Option::as_ref);
            state.frosts.insert(
                (staged.view_id, super::FrostKey::Record(m.record)),
                super::CachedFrost {
                    frost: Arc::clone(m.frost.as_ref().unwrap()),
                    plan: m.plan,
                    backdrop_token: None,
                    engine_token: None,
                    below: m.below,
                    below_snapshot: meta.map(|f| f.below_snapshot.clone()).unwrap_or_default(),
                    tracked_hash: meta.map(|f| f.tracked_hash).unwrap_or(0),
                    dim: meta.map(|f| f.dim).unwrap_or_default(),
                    glass_hash: meta.map(|f| f.glass_hash).unwrap_or(0),
                    chained_key: meta.and_then(|f| f.chained_key),
                    made: m.made,
                    stale: false,
                    idle_frames: 0,
                },
            );
        }
    };

    let mut state = super::State::default();
    let mut frame = Frame::new(&rig.gpu).expect("frame");

    // Frame 1: initial sheet at bottom.
    let bottom_rect = [32.0, 92.0, 224.0, 124.0];
    let mut s1 = build_staged(bottom_rect);
    super::SceneComposer::resolve_frosts(&state, &rig.gpu, &mut s1, (W, H), 0, &[])
        .expect("frame 1");
    submit_and_wait(&rig, &mut frame, &s1.draws, &s1.glasses, &s1.steps);
    state.serial = 1;
    cache_from(&mut state, &s1);

    // Frame 2: grow/shift outside Frame 1's region to trigger full-output superset expansion.
    let mut s2 = build_staged([16.0, 76.0, 232.0, 124.0]);
    super::SceneComposer::resolve_frosts(&state, &rig.gpu, &mut s2, (W, H), 0, &[])
        .expect("frame 2");
    let m2 = match s2.steps.last().unwrap() {
        Step::Material(m) => m,
        _ => unreachable!(),
    };
    assert_eq!(m2.plan.region, [0, 0, W as i32, H as i32]);
    submit_and_wait(&rig, &mut frame, &s2.draws, &s2.glasses, &s2.steps);
    state.serial = 2;
    cache_from(&mut state, &s2);

    // Frame 3: tracked client damage at the very top (outside bottom sheet's
    // read region). Subregion superset reuse must still hit!
    let top_damage = [[0, 0, 64, 16]];
    let mut s3 = build_staged(bottom_rect);
    super::SceneComposer::resolve_frosts(&state, &rig.gpu, &mut s3, (W, H), 0, &top_damage)
        .expect("frame 3");
    let m3 = match s3.steps.last().unwrap() {
        Step::Material(m) => m,
        _ => unreachable!(),
    };
    assert!(
        !m3.fresh,
        "damage strictly outside material.plan.region must reuse superset frost"
    );
    state.serial = 3;
    cache_from(&mut state, &s3);

    // Frame 4: damage is now empty, and the sheet moves into the previously
    // damaged top area. Poisoned snapshot must force a rebuild!
    let mut s4 = build_staged([0.0, 0.0, 96.0, 32.0]);
    super::SceneComposer::resolve_frosts(&state, &rig.gpu, &mut s4, (W, H), 0, &[])
        .expect("frame 4");
    let m4 = match s4.steps.last().unwrap() {
        Step::Material(m) => m,
        _ => unreachable!(),
    };
    assert!(
        m4.fresh,
        "moving into an earlier damaged region after damage clears must rebuild frost"
    );
}

fn shm_solid_client(
    texture_id: i64,
    revision: u64,
    rgba: [u8; 4],
    color: Option<Arc<denial_color::color_space::SurfaceColor>>,
    look: Option<Arc<denial_color::output_color::Lut>>,
) -> super::Client {
    let mut pixels = Vec::with_capacity((W * H * 4) as usize);
    for _ in 0..(W * H) {
        pixels.extend_from_slice(&rgba);
    }
    let mut frame = crate::ShmTextureFrame::new_owned(W, H, revision, pixels).expect("shm frame");
    frame.color = color;
    let whole = Rect {
        left: 0.0,
        top: 0.0,
        right: W as f32,
        bottom: H as f32,
    };
    super::Client::Image {
        placement: record::Placement::new(whole, (W, H), None).expect("placement"),
        sampled: super::SampledClient {
            texture_id,
            generation: revision,
            source: crate::ExternalTextureSource::Shm(frame),
        },
        look,
        unseen: Vec::new(),
    }
}

fn render_graded_client(
    composer: &super::SceneComposer,
    target: &GbmBuffer,
    background: [u8; 4],
    client: super::Client,
) -> ([u8; 4], u32, u32) {
    let mut copy = CopyAs {
        image: None,
        calls: 0,
    };
    let mut staged = empty_staged(-1);
    staged.output_from_scene = Matrix3::IDENTITY;
    let mut merge_keys = Vec::new();
    let ndc_from_scene = record::ndc_from_target(W, H);
    {
        let mut state = super::lock(&composer.state);
        // Background layer (opaque premultiplied).
        let bg_client = shm_solid_client(1, 1, background, None, None);
        let bg_resolved = composer
            .resolved_image(
                &mut state,
                &mut staged,
                &mut merge_keys,
                bg_client,
                true,
                &mut copy,
            )
            .expect("bg resolve")
            .expect("bg client");
        let bg_draw = record::texture(
            &record::tests::plain_local(),
            ClipSpan::default(),
            &ndc_from_scene,
            &bg_resolved.placement,
            bg_resolved.size,
        )
        .expect("bg draw");
        let bg_idx = staged.draws.len() as u32;
        staged.draws.push(bg_draw);
        staged.steps.push(Step::Draws(Batch {
            image: bg_resolved.image,
            look: Arc::clone(&composer.no_look),
            nearest: true,
            first: bg_idx,
            count: 1,
            content: 0,
            damage_tracked: false,
            layers: None,
        }));

        // Foreground graded client.
        let fg_resolved = composer
            .resolved_image(
                &mut state,
                &mut staged,
                &mut merge_keys,
                client,
                true,
                &mut copy,
            )
            .expect("fg resolve")
            .expect("fg client");
        let look_image = composer
            .look_image(&state, &mut staged, fg_resolved.look.as_ref())
            .expect("look image");
        let fg_draw = record::texture(
            &record::tests::plain_local(),
            ClipSpan::default(),
            &ndc_from_scene,
            &fg_resolved.placement,
            fg_resolved.size,
        )
        .expect("fg draw")
        .with_grade(fg_resolved.grade, &mut staged.grades);
        let fg_idx = staged.draws.len() as u32;
        staged.draws.push(fg_draw);
        staged.steps.push(Step::Draws(Batch {
            image: fg_resolved.image,
            look: look_image,
            nearest: true,
            first: fg_idx,
            count: 1,
            content: 0,
            damage_tracked: false,
            layers: None,
        }));
    }
    let converted = staged.converted;
    let whole_damage = [denial_flutter_engine::sys::FlutterRect {
        left: 0.0,
        top: 0.0,
        right: f64::from(W),
        bottom: f64::from(H),
    }];
    let damage = super::FrameDamage {
        frame: &whole_damage,
        buffer: &whole_damage,
    };
    let submitted = composer
        .submit(&mut staged, 1, damage, None)
        .expect("submit graded client");
    if let Some(done) = submitted.completion {
        assert!(wait_fd(done.as_fd(), 5000), "graded submit timeout");
    }
    (pixel(target, W / 2, H / 2), converted, copy.calls)
}

/// A straight-alpha client renders identically to a premultiplied reference
/// natively in Stagecraft Vulkan with zero GLES conversions.
#[test]
#[ignore = "needs a GPU"]
fn straight_alpha_client_matches_premultiplied_reference_without_conversion() {
    use denial_color::color_space::{AlphaMode, SurfaceColor};

    let (composer, target) = composer_with_target();
    let bg = [20, 40, 80, 255];
    let straight_color = Arc::new(SurfaceColor {
        description: None,
        alpha: AlphaMode::Straight,
        ycbcr: None,
    });
    let (straight_px, converted, copy_calls) = render_graded_client(
        &composer,
        &target,
        bg,
        shm_solid_client(2, 1, [200, 100, 40, 128], Some(straight_color), None),
    );
    assert_eq!(converted, 0, "straight alpha must not use GLES conversion");
    assert_eq!(copy_calls, 0, "straight alpha must not invoke Resolve::copy");

    // Premultiplied equivalent of straight [200, 100, 40] at alpha 128/255:
    // round(200 * 128 / 255) = 100, round(100 * 128 / 255) = 50, round(40 * 128 / 255) = 20.
    let (premul_px, ref_converted, _) = render_graded_client(
        &composer,
        &target,
        bg,
        shm_solid_client(3, 1, [100, 50, 20, 128], None, None),
    );
    assert_eq!(ref_converted, 0);
    // Over bg [20, 40, 80, 255] with alpha 128/255 (~0.502):
    // R = 100 + 20 * (1 - 0.502) ~= 110, G = 50 + 40 * 0.498 ~= 70, B = 20 + 80 * 0.498 ~= 60, A = 255.
    assert!(
        straight_px[0].abs_diff(110) <= 2
            && straight_px[1].abs_diff(70) <= 2
            && straight_px[2].abs_diff(60) <= 2
            && straight_px[3] == 255,
        "straight alpha pixel should match expected blend ~[110, 70, 60, 255], got {straight_px:?}"
    );
    for c in 0..4 {
        assert!(
            straight_px[c].abs_diff(premul_px[c]) <= 1,
            "channel {c}: straight={straight_px:?} vs premul={premul_px:?}"
        );
    }
}

/// Native Vulkan evaluation of `SurfaceTransform` (Linear -> gamma 2.2,
/// BT.2020 PQ -> sRGB gamma 2.2, and `PremultipliedOptical` alpha) with zero
/// GLES conversions.
#[test]
#[ignore = "needs a GPU"]
fn surface_transform_renders_accurately_without_conversion() {
    use denial_color::color_space::{
        AlphaMode, DescriptionRecord, ImageDescription, RenderIntent, SurfaceColor,
        TransferFunction, tf,
    };

    let (composer, target) = composer_with_target();
    let black = [0, 0, 0, 255];

    // 1. Extended Linear sRGB -> scene gamma 2.2:
    // linear (64/255, 128/255, 0) -> (0.251^(1/2.2)*255 ~= 136, 0.502^(1/2.2)*255 ~= 186, 0).
    let mut linear_desc = ImageDescription::srgb();
    linear_desc.tf = TransferFunction::Named(tf::EXT_LINEAR);
    let linear_color = Arc::new(SurfaceColor {
        description: Some((
            DescriptionRecord::new(linear_desc, false),
            RenderIntent::Relative,
        )),
        alpha: AlphaMode::PremultipliedElectrical,
        ycbcr: None,
    });
    let (lin_px, converted, copy_calls) = render_graded_client(
        &composer,
        &target,
        black,
        shm_solid_client(10, 1, [64, 128, 0, 255], Some(linear_color), None),
    );
    assert_eq!(converted, 0, "linear SurfaceTransform must not convert via GLES");
    assert_eq!(copy_calls, 0);
    let exp_r = ((64.0f32 / 255.0).powf(1.0 / 2.2) * 255.0).round() as u8;
    let exp_g = ((128.0f32 / 255.0).powf(1.0 / 2.2) * 255.0).round() as u8;
    assert!(
        lin_px[0].abs_diff(exp_r) <= 2 && lin_px[1].abs_diff(exp_g) <= 2 && lin_px[2] <= 1,
        "linear->sRGB got {lin_px:?}, expected ~[{exp_r}, {exp_g}, 0, 255]"
    );

    // 2. BT.2020 PQ -> sRGB SDR (reference white 203 cd/m^2, PQ code 148/255 ~= 0.5804 -> ~1.0).
    let pq_color = Arc::new(SurfaceColor {
        description: Some((
            DescriptionRecord::new(ImageDescription::windows_bt2100(), false),
            RenderIntent::Relative,
        )),
        alpha: AlphaMode::PremultipliedElectrical,
        ycbcr: None,
    });
    let (pq_white, converted, copy_calls) = render_graded_client(
        &composer,
        &target,
        black,
        shm_solid_client(11, 1, [148, 148, 148, 255], Some(Arc::clone(&pq_color)), None),
    );
    assert_eq!(converted, 0, "PQ BT.2020 SurfaceTransform must not convert via GLES");
    assert_eq!(copy_calls, 0);
    assert!(
        pq_white[0] >= 250 && pq_white[1] >= 250 && pq_white[2] >= 250,
        "PQ 203-nit white should map to ~255, got {pq_white:?}"
    );

    // Mid-gray PQ (code 115/255): compare directly against ST 2084 EOTF ->
    // 10000 / 203 reference white -> gamma 2.2 encode.
    let (pq_mid, converted, _) = render_graded_client(
        &composer,
        &target,
        black,
        shm_solid_client(11, 2, [115, 115, 115, 255], Some(pq_color), None),
    );
    assert_eq!(converted, 0);
    let v = 115.0f64 / 255.0;
    let e = v.powf(1.0 / 78.84375);
    let pq_nits = ((e - 0.8359375).max(0.0) / (18.8515625 - 18.6875 * e))
        .powf(1.0 / 0.1593017578125)
        * 10_000.0;
    let exp_pq_mid = ((pq_nits / 203.0).clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0).round() as u8;
    assert!(
        pq_mid[0].abs_diff(exp_pq_mid) <= 2
            && pq_mid[0].abs_diff(pq_mid[1]) <= 1
            && pq_mid[1].abs_diff(pq_mid[2]) <= 1,
        "PQ mid-gray got {pq_mid:?}, expected ~[{exp_pq_mid}, {exp_pq_mid}, {exp_pq_mid}, 255]"
    );

    // 3. PremultipliedOptical (no explicit description, alpha premultiplied in linear light):
    // input [64, 0, 0, 128] -> linear 0.251^2.2 / 0.502 -> gamma 2.2 -> premul * 0.502 ~= 44.
    let optical_color = Arc::new(SurfaceColor {
        description: None,
        alpha: AlphaMode::PremultipliedOptical,
        ycbcr: None,
    });
    let (opt_px, converted, copy_calls) = render_graded_client(
        &composer,
        &target,
        black,
        shm_solid_client(12, 1, [64, 0, 0, 128], Some(optical_color), None),
    );
    assert_eq!(converted, 0, "PremultipliedOptical must not convert via GLES");
    assert_eq!(copy_calls, 0);
    let a = 128.0f32 / 255.0;
    let linear = (64.0f32 / 255.0).powf(2.2) / a;
    let exp_opt = (linear.powf(1.0 / 2.2) * a * 255.0).round() as u8;
    assert!(
        opt_px[0].abs_diff(exp_opt) <= 2 && opt_px[1] <= 1 && opt_px[2] <= 1,
        "PremultipliedOptical got {opt_px:?}, expected ~[{exp_opt}, 0, 0, 255]"
    );
}

/// App 3D look LUT combined with `SurfaceTransform` and `AlphaMode::Straight`
/// evaluates natively in Stagecraft Vulkan with zero GLES conversions.
#[test]
#[ignore = "needs a GPU"]
fn combined_surface_transform_straight_alpha_and_look_without_conversion() {
    use denial_color::color_space::{
        AlphaMode, DescriptionRecord, ImageDescription, RenderIntent, SurfaceColor,
        TransferFunction, tf,
    };
    use denial_color::output_color::Lut;

    let (composer, target) = composer_with_target();
    let black = [0, 0, 0, 255];

    // 2x2x2 inverting look LUT (red fastest).
    let mut texels = Vec::new();
    for b in 0..2 {
        for g in 0..2 {
            for r in 0..2 {
                texels.extend([1.0 - r as f32, 1.0 - g as f32, 1.0 - b as f32, 1.0]);
            }
        }
    }
    let look = Arc::new(Lut {
        title: Some("invert".to_owned()),
        size: 2,
        texels,
    });

    let mut linear_desc = ImageDescription::srgb();
    linear_desc.tf = TransferFunction::Named(tf::EXT_LINEAR);
    let color = Arc::new(SurfaceColor {
        description: Some((
            DescriptionRecord::new(linear_desc, false),
            RenderIntent::Relative,
        )),
        alpha: AlphaMode::Straight,
        ycbcr: None,
    });

    // Straight linear red 64/255 at half alpha 128/255:
    // 1. Straight RGB = (0.251, 0, 0) (not divided by alpha)
    // 2. Linear -> gamma 2.2 = (0.251^(1/2.2), 0, 0) ~= (0.533, 0, 0)
    // 3. Invert look LUT = (1 - 0.533, 1, 1) ~= (0.467, 1, 1)
    // 4. Premultiply by alpha 128/255 ~= 0.502 -> (~60, ~128, ~128) over black.
    let (px, converted, copy_calls) = render_graded_client(
        &composer,
        &target,
        black,
        shm_solid_client(20, 1, [64, 0, 0, 128], Some(color), Some(look)),
    );
    assert_eq!(converted, 0, "combined transform+straight+look must not convert via GLES");
    assert_eq!(copy_calls, 0);

    let a = 128.0f32 / 255.0;
    let encoded_r = (64.0f32 / 255.0).powf(1.0 / 2.2);
    let exp_r = ((1.0 - encoded_r) * a * 255.0).round() as u8;
    let exp_gb = (a * 255.0).round() as u8;
    assert!(
        px[0].abs_diff(exp_r) <= 2 && px[1].abs_diff(exp_gb) <= 2 && px[2].abs_diff(exp_gb) <= 2,
        "combined grade got {px:?}, expected ~[{exp_r}, {exp_gb}, {exp_gb}, 255]"
    );
}

fn read_all_pixels(buffer: &GbmBuffer) -> Vec<[u8; 4]> {
    buffer
        .map(0, 0, W, H, |mapping| {
            let stride = mapping.stride() as usize;
            let bytes = mapping.buffer();
            let mut out = Vec::with_capacity((W * H) as usize);
            for y in 0..H {
                for x in 0..W {
                    let at = y as usize * stride + x as usize * 4;
                    out.push(bytes[at..at + 4].try_into().unwrap());
                }
            }
            out
        })
        .expect("map target")
}

/// Renders 12 distinct textures via `Step::TexQuads` in one contiguous run
/// (mixing nearest and linear sampling) and verifies Vulkan 1.2 bindless
/// collapses the entire run into 1 instanced draw call with 0 push descriptors,
/// producing bit-exact pixels vs the push-descriptor fallback. Also exercises
/// bindless glyph, clipped direct-tex, and blurred text shadow variants.
#[test]
#[ignore = "needs a GPU"]
fn bindless_tex_quads_batch_many_textures_bit_exact() {
    let fd = node();
    let gpu = Gpu::new(fd.as_fd()).expect("Stagecraft device");
    let gbm = GbmDevice::new(DrmDeviceFd::new(smithay::utils::DeviceFd::from(fd))).expect("GBM");
    let target_buffer = allocate(&gbm);
    let target = gpu
        .import(&target_buffer.export().unwrap(), Usage::Target, None)
        .expect("target import");

    const COUNT: usize = 12;
    let mut tile_buffers = Vec::with_capacity(COUNT);
    let mut tile_images = Vec::with_capacity(COUNT);
    let mut tile_colors = Vec::with_capacity(COUNT);
    for i in 0..COUNT {
        let mut buf = allocate_sized(&gbm, 16, 16);
        let rgba = [
            ((i * 21 + 17) & 0xff) as u8,
            ((i * 37 + 63) & 0xff) as u8,
            ((255 - i * 19) & 0xff) as u8,
            255u8,
        ];
        buf.map_mut(0, 0, 16, 16, |mapping| {
            let stride = mapping.stride() as usize;
            let bytes = mapping.buffer_mut();
            for y in 0..16 {
                for x in 0..16 {
                    let at = y * stride + x * 4;
                    // Distinct solid interior with a subtle border check.
                    bytes[at..at + 4].copy_from_slice(&rgba);
                }
            }
        })
        .expect("fill tile");
        let img = gpu
            .import(&buf.export().unwrap(), Usage::Sampled, None)
            .expect("import tile");
        tile_buffers.push(buf);
        tile_images.push(img);
        tile_colors.push(rgba);
    }

    // Part A: 12 contiguous pixel-aligned RGBA image TexQuads from 12 distinct
    // images with alternating nearest/linear filtering.
    let mut tex_quads = Vec::with_capacity(COUNT);
    let mut steps = Vec::with_capacity(COUNT);
    for i in 0..COUNT {
        let col = (i % 6) as f32;
        let row = (i / 6) as f32;
        let dst = [
            col * 32.0 + 8.0,
            row * 48.0 + 8.0,
            col * 32.0 + 24.0,
            row * 48.0 + 24.0,
        ];
        tex_quads.push(record::TexQuad::image(dst, [0.0, 0.0, 16.0, 16.0], (16, 16), 1.0, false));
        steps.push(Step::TexQuads {
            image: Arc::clone(&tile_images[i]),
            nearest: (i & 1) == 0,
            first: i as u32,
            count: 1,
            content: i as u64 + 1,
        });
    }

    let mut frame = Frame::new(&gpu).expect("frame");
    let submit_once = |frame: &mut Frame,
                       serial: u64,
                       quads: &[record::TexQuad],
                       clips: &[record::ClipRecord],
                       steps: &[Step]| {
        let done = frame
            .submit_with_shapes(
                serial,
                &target,
                &[],
                &[],
                &[],
                None,
                clips,
                &[],
                &[],
                &[],
                quads,
                &[],
                [[0.0; 4]; 2],
                &[],
                steps,
                &[],
                &[],
                WHOLE,
                0,
                None,
                None,
                None,
                &[],
                None,
            )
            .expect("submit tex quads");
        if let Some(done) = done {
            assert!(wait_fd(done.as_fd(), 5000), "tex quad submit timeout");
        }
        frame.wait_idle();
        read_all_pixels(&target_buffer)
    };

    let bindless_pixels = submit_once(&mut frame, 1, &tex_quads, &[], &steps);
    let bindless_draws = frame.last_draw_calls();
    let bindless_pushes = frame.last_push_descriptors();
    let fallback_pixels = device::with_bindless_disabled(|| {
        submit_once(&mut frame, 2, &tex_quads, &[], &steps)
    });
    let fallback_draws = frame.last_draw_calls();
    let fallback_pushes = frame.last_push_descriptors();

    assert_eq!(
        bindless_pixels, fallback_pixels,
        "bindless 12-texture TexQuad output must be bit-exact vs push-descriptor fallback"
    );
    if gpu.bindless_slots() > 0 {
        assert_eq!(
            bindless_draws, 1,
            "12 contiguous distinct-texture DirectTexImage steps must collapse into 1 instanced draw"
        );
        assert_eq!(
            bindless_pushes, 0,
            "bindless DirectTexImage batch must emit 0 push descriptors"
        );
        assert_eq!(fallback_draws, COUNT as u32);
        assert_eq!(fallback_pushes, COUNT as u32);
    }

    // Verify every tile center landed with its exact expected color (bottom-up target).
    for (i, expected) in tile_colors.iter().enumerate() {
        let col = (i % 6) as u32;
        let row = (i / 6) as u32;
        let tx = col * 32 + 16;
        let ty = row * 48 + 16;
        let mem_row = H - 1 - ty;
        let got = bindless_pixels[(mem_row * W + tx) as usize];
        assert_eq!(got, *expected, "tile {i} center mismatch");
    }

    // Part B: mixed variants across 8 distinct textures: DirectTexImage,
    // DirectTexGlyph (mask + color), clipped DirectTex, and DirectTexBlur.
    let clips = [record::ClipRecord::rect([4.0, 4.0, 250.0, 124.0])];
    let mut mixed_quads = Vec::new();
    let mut mixed_steps = Vec::new();
    for i in 0..8 {
        let x0 = (i as f32) * 30.0 + 6.0;
        let dst = [x0, 20.0, x0 + 20.0, 40.0];
        let mut q = match i % 4 {
            0 => record::TexQuad::image(dst, [0.0, 0.0, 16.0, 16.0], (16, 16), 0.9, false),
            1 => record::TexQuad::glyph(
                dst,
                [0.0, 0.0, 16.0, 16.0],
                (16, 16),
                [0.8, 0.4, 0.2, 1.0],
                false,
                false,
                true,
            ),
            2 => record::TexQuad::image(
                [x0 + 0.25, 20.25, x0 + 20.25, 40.25],
                [0.0, 0.0, 16.0, 16.0],
                (16, 16),
                0.85,
                false,
            )
            .with_clips(ClipSpan { first: 0, count: 1 }),
            _ => record::TexQuad::glyph_blur(
                dst,
                [0.0, 0.0, 16.0, 16.0],
                (16, 16),
                [0.2, 0.6, 0.9, 0.8],
                1.5,
                false,
            ),
        };
        if i == 7 {
            q = q.with_clips(ClipSpan { first: 0, count: 1 });
        }
        mixed_quads.push(q);
        mixed_steps.push(Step::TexQuads {
            image: Arc::clone(&tile_images[i]),
            nearest: (i & 1) == 1,
            first: i as u32,
            count: 1,
            content: 100 + i as u64,
        });
    }
    let mixed_bindless = submit_once(&mut frame, 3, &mixed_quads, &clips, &mixed_steps);
    let mixed_bindless_pushes = frame.last_push_descriptors();
    let mixed_fallback = device::with_bindless_disabled(|| {
        submit_once(&mut frame, 4, &mixed_quads, &clips, &mixed_steps)
    });
    assert_eq!(
        mixed_bindless, mixed_fallback,
        "mixed bindless DirectTex variants must be bit-exact vs push-descriptor fallback"
    );
    if gpu.bindless_slots() > 0 {
        assert_eq!(mixed_bindless_pushes, 0);
    }
    drop(tile_buffers);
}

/// Consecutive simple-slice `Step::Draws` batches from 8 distinct slice images
/// collapse into 1 instanced bindless draw call with 0 push descriptors and
/// match the push-descriptor fallback bit-for-bit.
#[test]
#[ignore = "needs a GPU"]
fn bindless_simple_slice_batches_collapse_multi_slice_draws_bit_exact() {
    let rig = rig(8, false);
    let (draws, steps) = scene(&rig, 8, false);
    let mut frame = Frame::new(&rig.gpu).expect("frame");

    let run = |frame: &mut Frame, serial: u64| {
        let done = frame
            .submit(
                serial,
                &rig.target,
                &draws,
                &[],
                &[],
                &[],
                &[],
                &steps,
                &[],
                WHOLE,
                0,
                None,
                None,
                None,
            )
            .expect("submit multi-slice");
        if let Some(done) = done {
            assert!(wait_fd(done.as_fd(), 5000), "multi-slice timeout");
        }
        frame.wait_idle();
        read_all_pixels(&rig.target_buffer)
    };

    let bindless_pixels = run(&mut frame, 1);
    let bindless_draws = frame.last_draw_calls();
    let bindless_pushes = frame.last_push_descriptors();
    let fallback_pixels = device::with_bindless_disabled(|| run(&mut frame, 2));
    let fallback_draws = frame.last_draw_calls();
    let fallback_pushes = frame.last_push_descriptors();

    assert_eq!(bindless_pixels, fallback_pixels);
    let (mismatch_count, first) = mismatches(&rig.target_buffer);
    assert_eq!(mismatch_count, 0, "first mismatch {first:?}");
    if rig.gpu.bindless_slots() > 0 {
        assert_eq!(
            bindless_draws, 1,
            "8 contiguous simple-slice Step::Draws must collapse into 1 instanced draw"
        );
        assert_eq!(bindless_pushes, 0);
        assert_eq!(fallback_draws, 8);
        assert_eq!(fallback_pushes, 8);
    }
}

/// Verifies the optional async upload queue + Vulkan 1.2 timeline semaphores
/// across:
/// 1) Fresh SHM upload + newly staged 3D inverting look LUT in the same frame,
/// 2) Full overwrite of a previously sampled SHM image (testing graphics ->
///    upload timeline dependency), and
/// 3) Partial dirty-rect SHM upload preserving untouched pixels.
#[test]
#[ignore = "needs a GPU"]
fn async_upload_queue_shm_and_look_lut_correctness() {
    use super::client_buffer::{ShmPixelFormat, ShmSnapshotPool};

    let fd = node();
    let gpu = Gpu::new(fd.as_fd()).expect("Stagecraft device");
    let gbm = GbmDevice::new(DrmDeviceFd::new(smithay::utils::DeviceFd::from(fd))).expect("GBM");
    let target_buffer = allocate(&gbm);
    let target = gpu
        .import(&target_buffer.export().unwrap(), Usage::Target, None)
        .expect("target import");
    let ndc = record::ndc_from_target(W, H);
    let rect = [0.0, 0.0, f64::from(W), f64::from(H)];
    let blit = SliceBlit {
        source: rect,
        destination: rect,
    };
    let draw = record::slice_blit(&blit, (W, H), false, &ndc).with_look(true);
    let draws = [draw];

    // 2x2x2 inverting 3D LUT (red fastest).
    let mut lut_texels = Vec::with_capacity(2 * 2 * 2 * 4);
    for b in 0..2 {
        for g in 0..2 {
            for r in 0..2 {
                lut_texels.extend([1.0 - r as f32, 1.0 - g as f32, 1.0 - b as f32, 1.0]);
            }
        }
    }

    let make_solid = |rgba: [u8; 4]| -> Vec<u8> {
        let mut px = Vec::with_capacity((W * H * 4) as usize);
        for _ in 0..(W * H) {
            px.extend_from_slice(&rgba);
        }
        px
    };

    let pool = Arc::new(ShmSnapshotPool::new());
    let run_sequence = |use_async: bool| -> (Vec<[u8; 4]>, Vec<[u8; 4]>, Vec<[u8; 4]>, bool) {
        let mut frame = Frame::new(&gpu).expect("frame");
        let shm_image = gpu
            .upload_image_with_format((W, H), ShmPixelFormat::Rgba8)
            .expect("upload image");
        let (look_image, look_upload) = gpu
            .look_image_staged(2, &lut_texels)
            .expect("staged 3D LUT");
        let steps = [Step::Draws(Batch {
            image: Arc::clone(&shm_image),
            look: Arc::clone(&look_image),
            nearest: true,
            first: 0,
            count: 1,
            content: 1,
            damage_tracked: false,
            layers: None,
        })];

        let submit_step = |frame: &mut Frame,
                           serial: u64,
                           uploads: &[Upload],
                           looks: &[device::LookUpload]| {
            let call = || {
                let done = frame
                    .submit_with_shapes(
                        serial,
                        &target,
                        &draws,
                        &[],
                        &[],
                        None,
                        &[],
                        &[],
                        &[],
                        &[],
                        &[],
                        &[],
                        [[0.0; 4]; 2],
                        &[],
                        &steps,
                        uploads,
                        looks,
                        WHOLE,
                        0,
                        None,
                        None,
                        None,
                        &[],
                        None,
                    )
                    .expect("submit async upload");
                if let Some(done) = done {
                    assert!(wait_fd(done.as_fd(), 5000), "upload submit timeout");
                }
                frame.wait_idle();
                read_all_pixels(&target_buffer)
            };
            if use_async {
                let mut call = call;
                call()
            } else {
                device::with_async_upload_disabled(call)
            }
        };

        // Frame 1: fresh SHM [60, 120, 200, 255] + staged inverting 3D LUT
        // -> expected output [195, 135, 55, 255].
        let f1 = crate::ShmTextureFrame::new_owned(W, H, 1, make_solid([60, 120, 200, 255]))
            .expect("f1");
        let p1 = submit_step(
            &mut frame,
            1,
            &[Upload {
                image: Arc::clone(&shm_image),
                frame: f1,
                fresh: true,
            }],
            &[look_upload],
        );
        let used_async_1 = frame.last_used_async_upload();

        // Frame 2: full overwrite of same SHM image -> [20, 240, 100, 255]
        // inverted by LUT -> [235, 15, 155, 255].
        let f2 = crate::ShmTextureFrame::new_owned(W, H, 2, make_solid([20, 240, 100, 255]))
            .expect("f2");
        let p2 = submit_step(
            &mut frame,
            2,
            &[Upload {
                image: Arc::clone(&shm_image),
                frame: f2,
                fresh: false,
            }],
            &[],
        );

        // Frame 3: partial dirty-rect [16, 16, 32, 32] overwritten to
        // [255, 0, 0, 255] (inverted -> [0, 255, 255, 255]); pixels outside
        // must remain [235, 15, 155, 255].
        let mut raw3 = make_solid([20, 240, 100, 255]);
        for y in 16..48 {
            for x in 16..48 {
                let at = ((y * W + x) * 4) as usize;
                raw3[at..at + 4].copy_from_slice(&[255, 0, 0, 255]);
            }
        }
        let f3 = crate::ShmTextureFrame::new_pooled_with_format(
            W,
            H,
            3,
            raw3,
            ShmPixelFormat::Rgba8,
            &pool,
            false,
            Some(2),
            Some(vec![[16, 16, 32, 32]]),
        )
        .expect("f3");
        let p3 = submit_step(
            &mut frame,
            3,
            &[Upload {
                image: Arc::clone(&shm_image),
                frame: f3,
                fresh: false,
            }],
            &[],
        );

        (p1, p2, p3, used_async_1)
    };

    let (a1, a2, a3, used_async) = run_sequence(true);
    let (i1, i2, i3, used_inline) = run_sequence(false);

    assert_eq!(used_async, gpu.has_async_upload_queue());
    assert!(!used_inline);
    assert_eq!(a1, i1, "frame 1 async vs inline mismatch");
    assert_eq!(a2, i2, "frame 2 async vs inline mismatch");
    assert_eq!(a3, i3, "frame 3 async vs inline mismatch");

    // Verify exact expected colors in frame 1, 2, and frame 3 dirty vs clean regions.
    let c1 = a1[(H / 2 * W + W / 2) as usize];
    assert!(
        c1[0].abs_diff(195) <= 2 && c1[1].abs_diff(135) <= 2 && c1[2].abs_diff(55) <= 2,
        "frame 1 inverted SHM got {c1:?}, expected ~[195, 135, 55, 255]"
    );
    let c2 = a2[(H / 2 * W + W / 2) as usize];
    assert!(
        c2[0].abs_diff(235) <= 2 && c2[1].abs_diff(15) <= 2 && c2[2].abs_diff(155) <= 2,
        "frame 2 inverted SHM got {c2:?}, expected ~[235, 15, 155, 255]"
    );
    // Target is bottom-up, client texture is top-down: scene y=32 -> memory row H - 1 - 32.
    let dirty_px = a3[((H - 1 - 32) * W + 32) as usize];
    assert!(
        dirty_px[0] <= 2 && dirty_px[1] >= 253 && dirty_px[2] >= 253,
        "frame 3 dirty rect got {dirty_px:?}, expected ~[0, 255, 255, 255]"
    );
    let clean_px = a3[((H - 1 - 96) * W + 192) as usize];
    assert!(
        clean_px[0].abs_diff(235) <= 2
            && clean_px[1].abs_diff(15) <= 2
            && clean_px[2].abs_diff(155) <= 2,
        "frame 3 clean region got {clean_px:?}, expected ~[235, 15, 155, 255]"
    );
}

/// Renders with the unspecialized compose and glass pipelines, then while
/// the specialized ones compile (the unspecialized ones stand in), then
/// with the specialized ones: the same pixels each time, give or take a
/// rounding step where the driver orders the same arithmetic differently.
fn assert_specialized_draws_the_same(rig: &Rig, mut render: impl FnMut() -> Vec<[u8; 4]>) {
    let pipelines = rig.gpu.pipelines();
    pipelines.set_specialize(false);
    let reference = render();
    pipelines.set_specialize(true);
    let standing_in = render();
    pipelines.wait_idle();
    let built = pipelines.specialized_count();
    let specialized = render();
    assert!(built > 0, "no specialized pipeline was built");
    assert_eq!(reference.len(), specialized.len());
    let differ = |other: &[[u8; 4]]| {
        reference
            .iter()
            .zip(other)
            .enumerate()
            .map(|(at, (a, b))| {
                let most = (0..4).map(|c| a[c].abs_diff(b[c])).max().unwrap_or(0);
                (most, at)
            })
            .max()
            .unwrap_or((0, 0))
    };
    let (most, at) = differ(&standing_in);
    assert!(most <= 1, "standing in: off by {most} at pixel {at}");
    let (most, at) = differ(&specialized);
    assert!(most <= 1, "specialized: off by {most} at pixel {at}");
}

/// A slice through nested rectangle and rounded clips (`ComposeSingle`
/// with clips, several of them and rounded ones).
#[test]
#[ignore = "needs a GPU"]
fn a_specialized_compose_pipeline_draws_the_same() {
    use denial_flutter_engine::scene::Clip;
    let rig = rig(1, false);
    let (mut draws, batches) = scene(&rig, 1, false);
    let clip = |inset: f32, radius: f32| Clip {
        scene_to_clip: Matrix3::IDENTITY,
        rect: Rect {
            left: inset,
            top: inset,
            right: W as f32 - inset,
            bottom: H as f32 - inset,
        },
        radii: [[radius; 2]; 4],
        path: None,
    };
    let nested = [clip(2.0, 0.0), clip(6.0, 12.0), clip(9.0, 0.0)];
    let mut clips = Vec::new();
    let span = record::intern_clips(&nested, ClipSpan::default(), &mut clips);
    record::inside_material(&mut draws[0], span, 0.75, &Matrix3::IDENTITY);
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    assert_specialized_draws_the_same(&rig, || {
        submit_with_clips(
            &rig,
            &mut frame,
            1,
            &draws,
            &[],
            &clips,
            &[],
            &batches,
            WHOLE,
        );
        read_target(&rig)
    });
}

/// A rounded, framed half-transparent window over rounded glass
/// (`WindowGlass`), and the same glass on its own (`Glass`).
#[test]
#[ignore = "needs a GPU"]
fn specialized_glass_pipelines_draw_the_same() {
    use denial_flutter_engine::scene::WindowStyle;
    let mut rig = rig(2, false);
    fill_with(&mut rig.slices[0].0, pattern);
    fill_with(&mut rig.slices[1].0, |x, _| [0, 0, (x & 0x7f) as u8, 128]);
    let rect = Rect {
        left: 40.0,
        top: 20.0,
        right: 216.0,
        bottom: 108.0,
    };
    let content = Rect {
        left: 44.0,
        top: 24.0,
        right: 212.0,
        bottom: 104.0,
    };
    let style = WindowStyle {
        bounds: rect,
        content_bounds: content,
        material_bounds: None,
        radius: 12.0,
        frame_color: 0x8040_2010,
        direct_texture: true,
    };
    let local = record::tests::plain_local();
    let client = Arc::clone(&rig.slices[1].1);
    let placement = record::Placement::new(content, client.size, None).expect("placement");
    let draw = record::window(
        &local,
        ClipSpan::default(),
        &record::ndc_from_target(W, H),
        &style,
        &Matrix3::IDENTITY,
        1.0,
        Some((&placement, client.size)),
    )
    .expect("window draw");
    let mut material = record::tests::glass_material(
        [rect.left, rect.top, rect.right, rect.bottom],
        [[12.0; 2]; 4],
    );
    material.alpha_threshold = 0.2;
    let behind = record::window_material(
        &material,
        None,
        &local,
        ClipSpan::default(),
        &Matrix3::IDENTITY,
        rig.target.size,
    )
    .expect("supported material")
    .expect("visible material");
    let frost = Arc::new(Frost::new(&rig.gpu, behind.plan).expect("frost"));
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    assert_specialized_draws_the_same(&rig, || {
        let (draws, steps) = window_glass_scene(
            &rig,
            draw.with_glass(0),
            behind.plan,
            &frost,
            true,
            &client,
            None,
        );
        submit_and_wait(&rig, &mut frame, &draws, &[behind.glass], &steps);
        read_target(&rig)
    });
    let standalone = record::material(
        &material,
        &local,
        ClipSpan::default(),
        &Matrix3::IDENTITY,
        rig.target.size,
    )
    .expect("supported material")
    .expect("visible material");
    let frost = Arc::new(Frost::new(&rig.gpu, standalone.plan).expect("frost"));
    assert_specialized_draws_the_same(&rig, || {
        let (draws, mut steps) = scene(&rig, 1, false);
        steps.push(material_step(
            0,
            standalone.plan,
            Some(Arc::clone(&frost)),
            true,
            None,
        ));
        submit_and_wait(&rig, &mut frame, &draws, &[standalone.glass], &steps);
        read_target(&rig)
    });
}

/// Cold compile time of the compose and glass pipelines: unspecialized,
/// and specialized for the feature sets frames meet. Run with every cache
/// off (`XDG_CACHE_HOME` an empty folder, `MESA_SHADER_CACHE_DISABLE=true`):
/// each set is then a new pipeline. Here the calling thread compiles them,
/// as the compile thread does.
#[test]
#[ignore = "needs a GPU"]
fn pipeline_compile_times() {
    use super::device::Program;
    use super::pipeline_store::PipelineKey;
    use ash::vk;
    use record::*;
    let fd = node();
    let gpu = Gpu::new(fd.as_fd()).expect("Stagecraft device");
    let format = vk::Format::B8G8R8A8_UNORM;
    // The driver's first pipeline pays its own start-up.
    gpu.0
        .pipeline(Program::SliceSimple, format)
        .expect("warm-up pipeline");
    let compose = [
        FEATURE_SLICE,
        FEATURE_WINDOW,
        FEATURE_WINDOW | FEATURE_CLIP | FEATURE_RRECT,
        FEATURE_SLICE | FEATURE_CLIP,
        FEATURE_SLICE | FEATURE_CLIP | FEATURE_RRECT,
        FEATURE_SLICE | FEATURE_WINDOW,
        FEATURE_WINDOW | FEATURE_FRAME,
        FEATURE_WINDOW | FEATURE_GRADE,
        FEATURE_SLICE | FEATURE_STRIP,
        FEATURE_SLICE
            | FEATURE_WINDOW
            | FEATURE_CLIP
            | FEATURE_CLIPS
            | FEATURE_RRECT
            | FEATURE_GRADE,
    ];
    let glass = [
        0,
        FEATURE_GLASS,
        FEATURE_CLIP | FEATURE_RRECT,
        FEATURE_GLASS | FEATURE_CLIP | FEATURE_RRECT,
        FEATURE_GLASS | FEATURE_DISPERSION,
        FEATURE_GLASS | FEATURE_COLOR,
        FEATURE_GLASS | FEATURE_DISPERSION | FEATURE_COLOR,
        FEATURE_OVERLAY,
        FEATURE_SHAPED,
        FEATURE_GLASS | FEATURE_CLIP | FEATURE_PATH,
    ];
    let window_glass = [
        FEATURE_WINDOW,
        FEATURE_WINDOW | FEATURE_GLASS,
        FEATURE_WINDOW | FEATURE_CLIP | FEATURE_RRECT,
        FEATURE_WINDOW | FEATURE_GLASS | FEATURE_CLIP | FEATURE_RRECT,
        FEATURE_WINDOW | FEATURE_FRAME | FEATURE_GLASS,
        FEATURE_WINDOW | FEATURE_BOUNDS,
        FEATURE_WINDOW | FEATURE_GLASS | FEATURE_COLOR,
        FEATURE_WINDOW | FEATURE_GRADE | FEATURE_GLASS,
        FEATURE_WINDOW | FEATURE_GLASS | FEATURE_DISPERSION,
        FEATURE_WINDOW | FEATURE_STRIP,
    ];
    let programs: [(Program, &[u32]); 6] = [
        (Program::Compose, &compose),
        (Program::ComposeSingle, &compose),
        (Program::ComposeLayered, &compose),
        (Program::Glass, &glass),
        (Program::WindowGlass, &window_glass),
        (Program::WindowGlassLayered, &window_glass),
    ];
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    for (program, sets) in programs {
        let start = Instant::now();
        gpu.0
            .pipeline(program, format)
            .expect("unspecialized pipeline");
        println!("compile {program:?} all {:.3}", ms(start.elapsed()));
        for &features in sets {
            let features = program.feature_set(features);
            let key = PipelineKey {
                program,
                format,
                layout: gpu.0.layout,
                features,
            };
            let start = Instant::now();
            gpu.pipelines().get(key).expect("specialized pipeline");
            println!(
                "compile {program:?} {features:#x} {:.3}",
                ms(start.elapsed())
            );
        }
    }
}

/// Red on the left half, blue on the right, and a white bar (the surface
/// that asks) over the middle without glass: the sample reads what lies
/// below the bar, and the target still shows the bar afterwards.
#[test]
#[ignore = "needs a GPU"]
fn backdrop_sample_redraws_what_lies_below_a_surface() {
    use super::backdrop_sample::{BackdropSampleRequest, Layer, Sampler};

    let mut rig = rig(2, false);
    // A colour per quarter: red and blue in the bottom half of the target,
    // yellow and cyan in its top half. Target pixels count y up from the
    // bottom, memory rows down from the top: the request and the bar lie in
    // the bottom half, and a sample that read memory rows as target y would
    // find yellow and cyan.
    fill_with(&mut rig.slices[0].0, |x, y| match (x < W / 2, y < H / 2) {
        (true, true) => [255, 0, 0, 255],
        (false, true) => [0, 0, 255, 255],
        (true, false) => [255, 255, 0, 255],
        (false, false) => [0, 255, 255, 255],
    });
    fill_with(&mut rig.slices[1].0, |_, _| [255, 255, 255, 255]);
    let ndc = record::ndc_from_target(W, H);
    let bar = [96.0, 16.0, 160.0, 32.0];
    let whole = [0.0, 0.0, f64::from(W), f64::from(H)];
    let draws = vec![
        record::slice_blit(
            &SliceBlit {
                source: whole,
                destination: whole,
            },
            rig.slices[0].1.size,
            false,
            &ndc,
        ),
        record::slice_blit(
            &SliceBlit {
                source: bar,
                destination: bar,
            },
            rig.slices[1].1.size,
            false,
            &ndc,
        ),
    ];
    let steps: Vec<Step> = (0..2)
        .map(|index| {
            Step::Draws(Batch {
                image: Arc::clone(&rig.slices[index].1),
                look: Arc::clone(&rig.no_look),
                nearest: true,
                first: index as u32,
                count: 1,
                content: 0,
                damage_tracked: false,
                layers: None,
            })
        })
        .collect();
    let now = Instant::now();
    let mut sampler = Sampler::default();
    sampler.set(
        &[
            BackdropSampleRequest {
                id: 4,
                view_id: -1,
                rect: [64.0, 8.0, 192.0, 40.0],
                columns: 2,
                rows: 1,
                interval: Duration::from_millis(200),
            },
            // The whole target in one cell: more texels than a cell reads,
            // so it reads a grid of them.
            BackdropSampleRequest {
                id: 5,
                view_id: -1,
                rect: [0.0, 0.0, W as f32, H as f32],
                columns: 1,
                rows: 1,
                interval: Duration::from_millis(200),
            },
        ],
        now,
    );
    let jobs = sampler.jobs(now, &Matrix3::IDENTITY, (W, H), true, || {
        vec![
            Layer::Other {
                bounds: [0, 0, W as i32, H as i32],
            },
            Layer::Shell {
                bounds: bar.map(|v| v as i32),
                step: 1,
                shape: None,
            },
        ]
    });
    assert_eq!(jobs.len(), 2);
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let done = frame
        .submit_with_shapes(
            1,
            &rig.target,
            &draws,
            &[],
            &[],
            None,
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            [[0.0; 4]; 2],
            &[],
            &steps,
            &[],
            &[],
            WHOLE,
            0,
            None,
            None,
            None,
            &jobs,
            None,
        )
        .expect("submit");
    if let Some(done) = done {
        assert!(wait_fd(done.as_fd(), 5000), "submission did not complete");
    }
    assert!(frame.idle());
    sampler.finished(frame.sampled.drain(..), now);
    let samples = sampler.take();
    assert_eq!(samples.len(), 2);
    let [left, right] = samples[0].cells[..] else {
        panic!("two cells: {:?}", samples[0].cells);
    };
    eprintln!("left {left:?} right {right:?}");
    assert!(
        left[0] > 0.99 && left[1] < 0.01 && left[2] < 0.01,
        "left {left:?}"
    );
    assert!(
        right[2] > 0.99 && right[0] < 0.01 && right[1] < 0.01,
        "right {right:?}"
    );
    assert_eq!(left[3], 1.0);
    assert_eq!(right[3], 1.0);
    let [all] = samples[1].cells[..] else {
        panic!("one cell: {:?}", samples[1].cells);
    };
    eprintln!("all {all:?}");
    assert!(
        all[..3].iter().all(|mean| (mean - 0.5).abs() < 0.02),
        "a quarter each of red, blue, yellow and cyan: {all:?}"
    );
    assert_eq!(all[3], 1.0);
    // Memory rows count down from the top: target y 16 to 32 are rows 96
    // to 112.
    let pixels = read_target(&rig);
    let at = |x: u32, y: u32| pixels[(y * W + x) as usize];
    assert_eq!(at(128, 104)[..3], [255, 255, 255], "the bar is drawn again");
    assert_eq!(at(70, 100)[..3], [255, 0, 0]);
    assert_eq!(at(180, 120)[..3], [0, 0, 255]);
    assert_eq!(at(180, 20)[..3], [0, 255, 255]);
}

#[test]
#[ignore = "requires a Vulkan render node"]
fn transparent_overlay_cover_strip_draws_only_the_strip_and_preserves_transparent_body() {
    let mut rig = rig(1, false);
    // Client buffer: distinctive color at texel (5, 5) for the backing strip,
    // different color everywhere else in the app body.
    fill_with(&mut rig.slices[0].0, |x, y| {
        if x == 5 && y == 5 {
            [40, 180, 220, 255]
        } else {
            [200, 30, 30, 255]
        }
    });
    let client = Arc::clone(&rig.slices[0].1);

    // Scene rows run top-down (0 = top of screen, H = bottom), matching mobile:
    // top 32 rows are backing strip, remaining 96 rows are the inset client body.
    let output_from_scene = Matrix3([1.0, 0.0, 0.0, 0.0, -1.0, H as f32, 0.0, 0.0, 1.0]);
    let ndc_from_scene = record::ndc_from_target(W, H).then(&output_from_scene);
    let presentation = denial_flutter_engine::ExternalTexturePresentation {
        struct_size: std::mem::size_of::<denial_flutter_engine::ExternalTexturePresentation>(),
        width: W as f64,
        height: H as f64,
        source: [0.0, 0.0, W as f64, H as f64],
        destination: [0.0, 32.0, W as f64, (H - 32) as f64],
        background: [0.0, 0.0, W as f64, 32.0],
        background_argb: 0xff000000,
    };
    let bounds = Rect {
        left: 0.0,
        top: 0.0,
        right: W as f32,
        bottom: H as f32,
    };
    let placement = record::Placement::new(bounds, (W, H), Some(&presentation)).expect("placement");
    let local = EntryLocal {
        scene_from_local: Matrix3::IDENTITY,
        opacity: 1.0,
        clips: 0..0,
        sampling: Sampling::Nearest,
        freeze: false,
    };
    let cover_draw =
        record::texture(&local, ClipSpan::default(), &ndc_from_scene, &placement, (W, H))
            .expect("cover draw");
    let strip_rect = cover_draw
        .covered([0.0, 0.0, W as f32, 32.0], (W, H))
        .expect("strip target rect");
    // In Stagecraft bottom-up target coords, top 32 display rows are y = H-32..H.
    assert_eq!(strip_rect, [0, (H - 32) as i32, W as i32, H as i32]);

    // Status bar icon inside the strip (scene y = 8..24) and a small toast
    // below the strip (scene y = 48..64, x = 80..176).
    let status_icon = record::Shape::rect([16.0, 8.0, 48.0, 24.0], [1.0, 1.0, 1.0, 1.0], false);
    let toast = record::Shape::rect([80.0, 48.0, 176.0, 64.0], [0.0, 1.0, 0.0, 1.0], false);
    let shapes = vec![status_icon, toast];
    let direct_ndc = [
        [2.0 / W as f32, 0.0, -1.0, 0.0],
        [0.0, 2.0 / H as f32, -1.0, 0.0],
    ];
    let draws = vec![cover_draw];
    let steps = vec![
        Step::Draws(Batch {
            image: client,
            look: Arc::clone(&rig.no_look),
            nearest: true,
            first: 0,
            count: 1,
            content: 1,
            damage_tracked: false,
            layers: None,
        }),
        Step::Shapes { first: 0, count: 2 },
    ];
    // Transparent overlay covers rows 0..80 (target y = H-80..H): both the
    // backing strip (0..32) and the toast (48..64), overlapping the client body
    // region (32..80) which MUST remain alpha=0 outside the toast.
    let overlay_area = [0, (H - 80) as i32, W as i32, H as i32];
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let done = frame
        .submit_with_shapes(
            1,
            &rig.target,
            &draws,
            &[],
            &[],
            None,
            &[],
            &[],
            &shapes,
            &[],
            &[],
            &[],
            direct_ndc,
            &[],
            &steps,
            &[],
            &[],
            overlay_area,
            1,
            Some((0, strip_rect)),
            None,
            None,
            &[],
            None,
        )
        .expect("submit cover_strip");
    if let Some(done) = done {
        assert!(wait_fd(done.as_fd(), 5000), "cover_strip submit timeout");
    }
    frame.wait_idle();
    let pixels = read_target(&rig);
    let at = |x: u32, y: u32| pixels[(y * W + x) as usize];
    // Memory row y=16 (inside top backing strip, away from icon): strip color, opaque.
    assert_eq!(at(128, 16), [40, 180, 220, 255], "backing strip fill");
    // Memory row y=16, x=24 (status bar icon over backing strip): opaque white.
    assert_eq!(at(24, 16), [255, 255, 255, 255], "status icon over strip");
    // Memory row y=40 (inside overlay_area, below strip, outside toast): MUST be transparent!
    assert_eq!(
        at(128, 40),
        [0, 0, 0, 0],
        "client body region must stay transparent in overlay"
    );
    // Memory row y=56, x=128 (toast over client body): opaque green.
    assert_eq!(at(128, 56), [0, 255, 0, 255], "toast over client body");
    // Memory row y=56, x=24 (beside toast, inside overlay_area): transparent!
    assert_eq!(at(24, 56), [0, 0, 0, 0], "beside toast must stay transparent");
}

/// Multi-rect cross decomposition (`flat_interior_rects_with_edges`) splits
/// rounded cards and bottom-rounded sheets into a center flat band plus caps,
/// leaving only the hollow beveled rim and corner arcs for `Program::Glass`,
/// producing bit-identical pixels to unsplit `Program::Glass`.
#[test]
#[ignore = "needs a GPU"]
fn hollow_bevel_multi_rect_glass_matches_unsplit_glass() {
    let mut rig = rig(1, false);
    fill_with(&mut rig.slices[0].0, |x, y| {
        [
            ((x * 7 + y * 3) % 256) as u8,
            ((y * 5 + 80) % 256) as u8,
            ((x * 2 + y * 9) % 256) as u8,
            255,
        ]
    });
    // Rounded-rect card with corner radius > bevel so all 3 cross rects fire.
    let mut card = record::tests::glass_material([8.0, 4.0, 248.0, 124.0], [[24.0; 2]; 4]);
    if let Some(glass) = card.glass.as_mut() {
        glass.thickness = 4.0;
        glass.bevel_width_scale = 1.5;
    }
    let card_draw = record::material(
        &card,
        &record::tests::plain_local(),
        ClipSpan::default(),
        &Matrix3::IDENTITY,
        rig.target.size,
    )
    .expect("supported card")
    .expect("visible card");
    let card_rects: Vec<_> = card_draw
        .glass
        .flat_interior_rects_with_edges(&[], &[])
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(
        card_rects.len(),
        3,
        "rounded card must emit 3 disjoint flat interior rects (center + 2 caps), got {card_rects:?}"
    );
    assert_glass_matches_unsplit(&rig, &card, &[], None, 0, "3-rect hollow bevel card");

    // Bottom-only rounded sheet (sharp top corners): emits 2 disjoint rects.
    let mut sheet = record::tests::glass_material(
        [0.0, 0.0, W as f32, H as f32],
        [[0.0, 0.0], [0.0, 0.0], [28.0, 28.0], [28.0, 28.0]],
    );
    if let Some(glass) = sheet.glass.as_mut() {
        glass.thickness = 4.0;
        glass.bevel_width_scale = 1.5;
    }
    let sheet_draw = record::material(
        &sheet,
        &record::tests::plain_local(),
        ClipSpan::default(),
        &Matrix3::IDENTITY,
        rig.target.size,
    )
    .expect("supported sheet")
    .expect("visible sheet");
    let sheet_rects: Vec<_> = sheet_draw
        .glass
        .flat_interior_rects_with_edges(&[], &[])
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(
        sheet_rects.len(),
        2,
        "bottom-rounded sheet must emit 2 disjoint flat interior rects, got {sheet_rects:?}"
    );
    assert_glass_matches_unsplit(&rig, &sheet, &[], None, 0, "2-rect bottom-rounded sheet");
}

/// An opaque rounded `Shape` card culls and splits both an underlying rounded
/// background `Shape` and a clipped `TexQuad` in `cull_after_frosts`, matching
/// unculled rendering bit-for-bit on real hardware.
#[test]
#[ignore = "needs a GPU"]
fn rounded_opaque_shape_splits_rounded_background_and_clipped_texquad_bit_identically() {
    let mut rig = rig(1, false);
    fill_with(&mut rig.slices[0].0, |x, y| {
        [
            ((x * 5 + y) % 256) as u8,
            ((x + y * 7) % 256) as u8,
            ((x * 3 + y * 2) % 256) as u8,
            255,
        ]
    });
    let clip = record::ClipRecord::rect([4.0, 4.0, (W - 4) as f32, (H - 4) as f32]);
    let bg_rrect = record::Shape::rrect(
        [0.0, 0.0, W as f32, H as f32],
        [[12.0; 2]; 4],
        [0.2, 0.4, 0.7, 1.0],
        0.0,
        true,
    );
    let bg_tex = record::TexQuad::image(
        [0.0, 0.0, W as f32, H as f32],
        [0.0, 0.0, 1.0, 1.0],
        (W, H),
        1.0,
        false,
    )
    .with_clips(ClipSpan { first: 0, count: 1 });
    let fg_card = record::Shape::rrect(
        [24.0, 12.0, 232.0, 116.0],
        [[16.0; 2]; 4],
        [0.85, 0.25, 0.35, 1.0],
        0.0,
        true,
    );
    let direct_ndc = [
        [2.0 / W as f32, 0.0, -1.0, 0.0],
        [0.0, -2.0 / H as f32, 1.0, 0.0],
    ];
    let make_staged = || {
        let mut staged = empty_staged(1);
        staged.clips.push(clip);
        staged.shapes.push(bg_rrect);
        staged.shapes.push(fg_card);
        staged.tex_quads.push(bg_tex);
        staged.direct_ndc = direct_ndc;
        staged.output_from_scene = Matrix3::IDENTITY;
        staged.steps = vec![
            Step::Shapes { first: 0, count: 1 },
            Step::TexQuads {
                image: Arc::clone(&rig.slices[0].1),
                nearest: true,
                first: 0,
                count: 1,
                content: 1,
            },
            Step::Shapes { first: 1, count: 1 },
        ];
        staged
    };
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let run = |staged: &super::Staged, frame: &mut Frame, serial: u64| {
        let done = frame
            .submit_with_shapes(
                serial,
                &rig.target,
                &staged.draws,
                &staged.glasses,
                &staged.flat_overlays,
                None,
                &staged.clips,
                &staged.edges,
                &staged.shapes,
                &staged.grad_stops,
                &staged.tex_quads,
                &staged.grades,
                staged.direct_ndc,
                &staged.merges,
                &staged.steps,
                &staged.uploads,
                &staged.look_uploads,
                WHOLE,
                0,
                None,
                None,
                None,
                &[],
                None,
            )
            .expect("submit");
        if let Some(done) = done {
            assert!(wait_fd(done.as_fd(), 5000));
        }
        frame.wait_idle();
        read_target(&rig)
    };
    let unculled = make_staged();
    let ref_pixels = run(&unculled, &mut frame, 1);

    let mut culled = make_staged();
    super::cull_after_frosts(&mut culled, rig.target.size);
    assert!(
        culled.split_draws >= 2,
        "rounded opaque card must split both underlying rounded Shape and clipped TexQuad, got {}",
        culled.split_draws
    );
    let opt_pixels = run(&culled, &mut frame, 2);
    assert_eq!(
        opt_pixels, ref_pixels,
        "rounded opaque shape occlusion culling must match unculled render bit-for-bit"
    );
}

/// A fresh chained opaque glass (`chain_from.is_some()`) does not read the
/// target, so `cull_after_frosts` clips the underlying parent glass beneath it
/// while keeping `parent_step` remapped and matching unculled output bit-for-bit.
#[test]
#[ignore = "needs a GPU"]
fn chained_fresh_opaque_glass_clips_underlying_parent_bit_identically() {
    let mut rig = rig(1, false);
    fill_with(&mut rig.slices[0].0, |x, y| {
        [
            ((x * 3 + y * 2) % 256) as u8,
            ((y * 4 + 30) % 256) as u8,
            ((x * 5 + 90) % 256) as u8,
            255,
        ]
    });
    let mut parent_mat = record::tests::glass_material([0.0, 0.0, W as f32, H as f32], [[0.0; 2]; 4]);
    parent_mat.glass = None;
    parent_mat.sigma = [10.0, 10.0];
    let parent_draw = record::material(
        &parent_mat,
        &record::tests::plain_local(),
        ClipSpan::default(),
        &Matrix3::IDENTITY,
        rig.target.size,
    )
    .expect("parent mat")
    .expect("parent visible");
    let parent_frost = Arc::new(Frost::new(&rig.gpu, parent_draw.plan).expect("parent frost"));

    let mut child_mat = record::tests::glass_material([8.0, 4.0, 248.0, 96.0], [[0.0; 2]; 4]);
    child_mat.sigma = [14.0, 14.0];
    if let Some(g) = child_mat.glass.as_mut() {
        g.thickness = 2.0;
        g.bevel_width_scale = 1.0;
    }
    let child_draw = record::material(
        &child_mat,
        &record::tests::plain_local(),
        ClipSpan::default(),
        &Matrix3::IDENTITY,
        rig.target.size,
    )
    .expect("child mat")
    .expect("child visible");
    let child_frost = Arc::new(Frost::new(&rig.gpu, child_draw.plan).expect("child frost"));

    let make_staged = || {
        let mut staged = empty_staged(1);
        let (draws, mut steps) = steps_with(&rig, &parent_draw, &parent_frost, true);
        staged.draws = draws;
        staged.glasses.push(parent_draw.glass);
        staged.outputs.push(parent_draw.output);
        staged.glasses.push(child_draw.glass);
        staged.outputs.push(child_draw.output);
        steps.push(Step::Material(MaterialStep {
            record: 1,
            plan: child_draw.plan,
            frost: Some(Arc::clone(&child_frost)),
            fresh: true,
            below: 0,
            made: 0,
            window: None,
            frozen: None,
            shared_with_leader: None,
            chain_from: None,
            direct_source: None,
            visible: Vec::new(),
        }));
        staged.steps = steps;
        staged
    };

    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let mut ref_staged = make_staged();
    super::plan_chained_frosts(&mut ref_staged, rig.target.size);
    assert!(
        matches!(ref_staged.steps.last(), Some(Step::Material(m)) if m.chain_from.is_some()),
        "child must chain from parent"
    );
    submit_and_wait(
        &rig,
        &mut frame,
        &ref_staged.draws,
        &ref_staged.glasses,
        &ref_staged.steps,
    );
    let ref_pixels = read_target(&rig);

    let mut opt_staged = make_staged();
    super::plan_chained_frosts(&mut opt_staged, rig.target.size);
    super::cull_after_frosts(&mut opt_staged, rig.target.size);
    let parent_step = opt_staged
        .steps
        .iter()
        .find_map(|s| match s {
            Step::Material(m) if m.record == 0 => Some(m),
            _ => None,
        })
        .expect("parent step retained for chained child");
    assert!(
        !parent_step.visible.is_empty(),
        "chained fresh opaque child must clip underlying parent material's visible rects"
    );
    submit_and_wait(
        &rig,
        &mut frame,
        &opt_staged.draws,
        &opt_staged.glasses,
        &opt_staged.steps,
    );
    let opt_pixels = read_target(&rig);
    assert_eq!(
        opt_pixels, ref_pixels,
        "chained fresh opaque glass clipping underlying parent must match unculled render bit-for-bit"
    );
}

/// Direct-from-client compute frost (`plan_direct_source_frosts`) samples an
/// inset direct-scanout client's DMA-BUF (including its backing strip fill)
/// directly into a frosted HUD on a transparent overlay (`backdrop = None`,
/// `from = 1`), matching the target-rendered backdrop reference within 1 LSB.
#[test]
#[ignore = "needs a GPU"]
fn direct_from_client_compute_frost_matches_backdrop_pass_over_inset_direct_scanout() {
    let fd = node();
    let gpu = Gpu::new(fd.as_fd()).expect("Stagecraft device");
    let gbm = GbmDevice::new(DrmDeviceFd::new(smithay::utils::DeviceFd::from(fd))).expect("GBM");
    let mut client_buf = allocate_sized(&gbm, W, H - 32);
    client_buf
        .map_mut(0, 0, W, H - 32, |mapping| {
            let stride = mapping.stride() as usize;
            let bytes = mapping.buffer_mut();
            for y in 0..(H - 32) {
                for x in 0..W {
                    let at = y as usize * stride + x as usize * 4;
                    let px = if x == 5 && y == 5 {
                        // Texel sampled for the inset backing strip.
                        [40, 180, 220, 255]
                    } else {
                        [
                            ((x * 3 + y * 5) % 256) as u8,
                            ((y * 4 + 50) % 256) as u8,
                            ((x * 2 + 120) % 256) as u8,
                            255,
                        ]
                    };
                    bytes[at..at + 4].copy_from_slice(&px);
                }
            }
        })
        .expect("map client");
    let client = gpu
        .import(&client_buf.export().unwrap(), Usage::Sampled, None)
        .expect("client import");
    let overlay_buf = allocate(&gbm);
    let overlay = gpu
        .import(&overlay_buf.export().unwrap(), Usage::Target, None)
        .expect("overlay import");
    let backdrop_buf = allocate(&gbm);
    let backdrop = gpu
        .import(&backdrop_buf.export().unwrap(), Usage::Target, None)
        .expect("backdrop import");
    let no_look = gpu
        .look_image(1, &[0.0, 0.0, 0.0, 1.0])
        .expect("no_look");
    let read_buf = |buf: &GbmBuffer| -> Vec<[u8; 4]> {
        buf.map(0, 0, W, H, |mapping| {
            let stride = mapping.stride() as usize;
            let bytes = mapping.buffer();
            let mut out = Vec::with_capacity((W * H) as usize);
            for y in 0..H {
                for x in 0..W {
                    let at = y as usize * stride + x as usize * 4;
                    out.push(bytes[at..at + 4].try_into().unwrap());
                }
            }
            out
        })
        .expect("map buffer")
    };

    let output_from_scene = Matrix3([1.0, 0.0, 0.0, 0.0, -1.0, H as f32, 0.0, 0.0, 1.0]);
    let ndc_from_scene = record::ndc_from_target(W, H).then(&output_from_scene);
    let local_rect = Rect {
        left: 0.0,
        top: 0.0,
        right: W as f32,
        bottom: H as f32,
    };
    let window_style = denial_flutter_engine::scene::WindowStyle {
        bounds: local_rect,
        content_bounds: local_rect,
        material_bounds: None,
        radius: 0.0,
        frame_color: 0,
        direct_texture: true,
    };
    let presentation = denial_flutter_engine::ExternalTexturePresentation {
        struct_size: std::mem::size_of::<denial_flutter_engine::ExternalTexturePresentation>(),
        width: W as f64,
        height: H as f64,
        source: [0.0, 0.0, W as f64, (H - 32) as f64],
        destination: [0.0, 32.0, W as f64, (H - 32) as f64],
        background: [0.0, 0.0, W as f64, 32.0],
        background_argb: 0xff000000,
    };
    let placement =
        record::Placement::new(local_rect, (W, H - 32), Some(&presentation)).expect("placement");
    let local = EntryLocal {
        scene_from_local: Matrix3::IDENTITY,
        opacity: 1.0,
        clips: 0..0,
        sampling: Sampling::Linear,
        freeze: false,
    };
    let cover_draw = record::window(
        &local,
        ClipSpan::default(),
        &ndc_from_scene,
        &window_style,
        &Matrix3::IDENTITY,
        1.0,
        Some((&placement, (W, H - 32))),
    )
    .expect("cover draw")
    .with_opaque_client(true);

    // Test both direct fused compute (sigma=8 -> h2) and staged compute
    // (sigma=30 -> h4), with a HUD overlapping both the top backing strip and
    // the client body below it.
    for (sigma, label) in [(8.0f32, "fused_h2"), (30.0f32, "staged_h4")] {
        let mut hud_mat =
            record::tests::glass_material([16.0, 8.0, 240.0, 96.0], [[16.0; 2]; 4]);
        hud_mat.sigma = [sigma, sigma];
        let hud_draw = record::material(
            &hud_mat,
            &record::tests::plain_local(),
            ClipSpan::default(),
            &output_from_scene,
            (W, H),
        )
        .expect("hud mat")
        .expect("hud visible");
        let frost_ref = Arc::new(Frost::new(&gpu, hud_draw.plan).expect("frost ref"));
        let frost_dir = Arc::new(Frost::new(&gpu, hud_draw.plan).expect("frost dir"));

        let make_staged = |frost: Arc<Frost>| {
            let mut staged = empty_staged(1);
            staged.output_from_scene = output_from_scene;
            staged.draws.push(cover_draw);
            staged.glasses.push(hud_draw.glass);
            staged.outputs.push(hud_draw.output);
            staged.steps = vec![
                Step::Draws(Batch {
                    image: Arc::clone(&client),
                    look: Arc::clone(&no_look),
                    nearest: false,
                    first: 0,
                    count: 1,
                    content: 1,
                    damage_tracked: false,
                    layers: None,
                }),
                Step::Material(MaterialStep {
                    record: 0,
                    plan: hud_draw.plan,
                    frost: Some(frost),
                    fresh: true,
                    below: 0,
                    made: 0,
                    window: None,
                    frozen: None,
                    shared_with_leader: None,
                    chain_from: None,
                    direct_source: None,
                    visible: Vec::new(),
                }),
            ];
            staged
        };

        let mut frame = Frame::new(&gpu).expect("frame");
        let ref_staged = make_staged(frost_ref);
        let done = frame
            .submit_with_shapes(
                1,
                &overlay,
                &ref_staged.draws,
                &ref_staged.glasses,
                &[],
                None,
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                [[0.0; 4]; 2],
                &[],
                &ref_staged.steps,
                &[],
                &[],
                WHOLE,
                1,
                None,
                Some((&backdrop, hud_draw.plan.region)),
                None,
                &[],
                None,
            )
            .expect("submit ref");
        if let Some(done) = done {
            assert!(wait_fd(done.as_fd(), 5000));
        }
        frame.wait_idle();
        let ref_pixels = read_buf(&overlay_buf);

        let mut dir_staged = make_staged(frost_dir);
        super::plan_direct_source_frosts(&mut dir_staged, (W, H));
        let has_strip_src = matches!(
            &dir_staged.steps[1],
            Step::Material(m) if m.direct_source.as_ref().is_some_and(|s| s.strip.is_some())
        );
        assert!(
            has_strip_src,
            "{label}: plan_direct_source_frosts must attach strip-aware DirectFrostSource"
        );
        // Submit with backdrop = None: zero full-screen client copy!
        let done = frame
            .submit_with_shapes(
                2,
                &overlay,
                &dir_staged.draws,
                &dir_staged.glasses,
                &[],
                None,
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                [[0.0; 4]; 2],
                &[],
                &dir_staged.steps,
                &[],
                &[],
                WHOLE,
                1,
                None,
                None,
                None,
                &[],
                None,
            )
            .expect("submit direct_source");
        if let Some(done) = done {
            assert!(wait_fd(done.as_fd(), 5000));
        }
        frame.wait_idle();
        let dir_pixels = read_buf(&overlay_buf);

        let mut max_diff = 0u8;
        for (a, b) in ref_pixels.iter().zip(dir_pixels.iter()) {
            for c in 0..4 {
                max_diff = max_diff.max(a[c].abs_diff(b[c]));
            }
        }
        assert!(
            max_diff <= 2,
            "{label}: direct-from-client compute frost over inset scanout diverged by max_diff={max_diff}"
        );
    }
}

/// On a composed frame (such as the full-screen shade over a live app),
/// `plan_direct_source_frosts` + `cull_after_frosts` samples directly from the
/// client buffer and completely culls the covered client window draw, matching
/// the unculled target-frost render within 1 LSB.
#[test]
#[ignore = "needs a GPU"]
fn direct_from_client_compute_frost_culls_covered_client_on_composed_shade() {
    let mut rig = rig(1, false);
    fill_with(&mut rig.slices[0].0, |x, y| {
        [
            ((x * 5 + y) % 256) as u8,
            ((y * 3 + 40) % 256) as u8,
            ((x * 2 + y * 4) % 256) as u8,
            255,
        ]
    });
    let ndc_from_scene = record::ndc_from_target(W, H);
    let full = Rect {
        left: 0.0,
        top: 0.0,
        right: W as f32,
        bottom: H as f32,
    };
    let style = denial_flutter_engine::scene::WindowStyle {
        bounds: full,
        content_bounds: full,
        material_bounds: None,
        radius: 0.0,
        frame_color: 0,
        direct_texture: true,
    };
    let placement = record::Placement::new(full, (W, H), None).expect("placement");
    let local = EntryLocal {
        scene_from_local: Matrix3::IDENTITY,
        opacity: 1.0,
        clips: 0..0,
        sampling: Sampling::Linear,
        freeze: false,
    };
    let win_draw = record::window(
        &local,
        ClipSpan::default(),
        &ndc_from_scene,
        &style,
        &Matrix3::IDENTITY,
        1.0,
        Some((&placement, (W, H))),
    )
    .expect("win draw")
    .with_opaque_client(true);

    let mut shade_mat =
        record::tests::glass_material([0.0, 0.0, W as f32, H as f32], [[0.0; 2]; 4]);
    shade_mat.glass = None;
    shade_mat.sigma = [14.0, 14.0];
    let shade_draw = record::material(
        &shade_mat,
        &record::tests::plain_local(),
        ClipSpan::default(),
        &Matrix3::IDENTITY,
        (W, H),
    )
    .expect("shade mat")
    .expect("shade visible");
    let frost_ref = Arc::new(Frost::new(&rig.gpu, shade_draw.plan).expect("frost ref"));
    let frost_opt = Arc::new(Frost::new(&rig.gpu, shade_draw.plan).expect("frost opt"));

    let make_staged = |frost: Arc<Frost>| {
        let mut staged = empty_staged(1);
        staged.draws.push(win_draw);
        staged.glasses.push(shade_draw.glass);
        staged.outputs.push(shade_draw.output);
        staged.steps = vec![
            Step::Draws(Batch {
                image: Arc::clone(&rig.slices[0].1),
                look: Arc::clone(&rig.no_look),
                nearest: false,
                first: 0,
                count: 1,
                content: 1,
                damage_tracked: false,
                layers: None,
            }),
            Step::Material(MaterialStep {
                record: 0,
                plan: shade_draw.plan,
                frost: Some(frost),
                fresh: true,
                below: 0,
                made: 0,
                window: None,
                frozen: None,
                shared_with_leader: None,
                chain_from: None,
                direct_source: None,
                visible: Vec::new(),
            }),
        ];
        staged
    };

    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let ref_staged = make_staged(frost_ref);
    submit_and_wait(
        &rig,
        &mut frame,
        &ref_staged.draws,
        &ref_staged.glasses,
        &ref_staged.steps,
    );
    let ref_pixels = read_target(&rig);

    let mut opt_staged = make_staged(frost_opt);
    super::plan_direct_source_frosts(&mut opt_staged, (W, H));
    super::cull_after_frosts(&mut opt_staged, (W, H));
    assert!(
        opt_staged.draws[0].hidden(),
        "covered client draw must be completely culled once shade frosts directly from client"
    );
    assert_eq!(
        opt_staged.steps.len(),
        1,
        "only the shade material step should remain"
    );
    submit_and_wait(
        &rig,
        &mut frame,
        &opt_staged.draws,
        &opt_staged.glasses,
        &opt_staged.steps,
    );
    let opt_pixels = read_target(&rig);
    let mut max_diff = 0u8;
    for (a, b) in ref_pixels.iter().zip(opt_pixels.iter()) {
        for c in 0..4 {
            max_diff = max_diff.max(a[c].abs_diff(b[c]));
        }
    }
    assert!(
        max_diff <= 1,
        "direct-from-client composed shade diverged by max_diff={max_diff}"
    );
}

/// Multi-band transparent overlays (`submit_with_shapes_and_bands`) render two
/// disjoint bands (top status bar + bottom home pill) in one submission while
/// leaving the untouched middle pixels intact, and subsequent band-0-only
/// updates preserve the already-cached bottom band without redrawing it.
#[test]
#[ignore = "needs a GPU"]
fn multi_band_transparent_overlay_draws_disjoint_bands_and_preserves_cached_band() {
    let mut rig = rig(1, false);
    // Sentinel color in the target buffer so we verify untouched middle pixels
    // are never cleared or written by the two disjoint band passes.
    fill_with(&mut rig.target_buffer, |_, _| [11, 22, 33, 44]);

    let direct_ndc = [
        [2.0 / W as f32, 0.0, -1.0, 0.0],
        [0.0, 2.0 / H as f32, -1.0, 0.0],
    ];
    // Scene coords top-down (0 = top, H = bottom), matching mobile.
    let top_icon = record::Shape::rect([16.0, 8.0, 48.0, 24.0], [1.0, 1.0, 1.0, 1.0], false);
    let bottom_pill = record::Shape::rect([96.0, 112.0, 160.0, 120.0], [0.2, 0.8, 0.4, 1.0], false);
    let shapes = vec![top_icon, bottom_pill];
    let steps = vec![Step::Shapes { first: 0, count: 2 }];

    // Bottom-up target bands: top 32 rows = [0, H-32, W, H]; bottom 32 rows = [64, 0, 192, 32].
    let band0 = [0, (H - 32) as i32, W as i32, H as i32];
    let band1 = [64, 0, 192, 32];

    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let done = frame
        .submit_with_shapes_and_bands(
            1,
            &rig.target,
            &[],
            &[],
            &[],
            None,
            &[],
            &[],
            &shapes,
            &[],
            &[],
            &[],
            direct_ndc,
            &[],
            &steps,
            &[],
            &[],
            band0,
            Some(band1),
            0,
            None,
            None,
            None,
            None,
            &[],
            None,
        )
        .expect("submit two bands");
    if let Some(done) = done {
        assert!(wait_fd(done.as_fd(), 5000));
    }
    frame.wait_idle();
    let px = read_target(&rig);
    let at = |x: u32, y: u32| px[(y * W + x) as usize];
    // Band 0 cleared + icon painted.
    assert_eq!(at(24, 16), [255, 255, 255, 255], "top status icon");
    assert_eq!(at(128, 16), [0, 0, 0, 0], "band0 background transparent");
    // Untouched middle preserves sentinel (never cleared!).
    assert_eq!(at(128, 64), [11, 22, 33, 44], "middle untouched");
    // Band 1 cleared + home pill painted, outside band1 left untouched.
    assert_eq!(at(128, 116), [51, 204, 102, 255], "bottom home pill");
    assert_eq!(at(72, 116), [0, 0, 0, 0], "band1 background transparent");
    assert_eq!(at(16, 116), [11, 22, 33, 44], "outside band1 untouched");

    // Frame 2: only band 0 updates (new red top icon); band 1 is skipped
    // (`extra_area = None`) and MUST keep its cached bottom pill intact.
    let updated_top = record::Shape::rect([16.0, 8.0, 48.0, 24.0], [1.0, 0.0, 0.0, 1.0], false);
    let shapes2 = vec![updated_top];
    let steps2 = vec![Step::Shapes { first: 0, count: 1 }];
    let done = frame
        .submit_with_shapes_and_bands(
            2,
            &rig.target,
            &[],
            &[],
            &[],
            None,
            &[],
            &[],
            &shapes2,
            &[],
            &[],
            &[],
            direct_ndc,
            &[],
            &steps2,
            &[],
            &[],
            band0,
            None,
            0,
            None,
            None,
            None,
            None,
            &[],
            None,
        )
        .expect("submit band0 only");
    if let Some(done) = done {
        assert!(wait_fd(done.as_fd(), 5000));
    }
    frame.wait_idle();
    let px2 = read_target(&rig);
    let at2 = |x: u32, y: u32| px2[(y * W + x) as usize];
    assert_eq!(at2(24, 16), [255, 0, 0, 255], "band0 updated to red");
    assert_eq!(
        at2(128, 116),
        [51, 204, 102, 255],
        "cached band1 preserved without redraw"
    );
}

/// Hardware static underlay plane: baking `steps[0..split_step]` (full-screen
/// wallpaper TexQuad + scrim Shape) into a dedicated primary underlay buffer
/// once (`bake = true`) and drawing `steps[split_step..]` (including a live
/// frosted glass card sampling `underlay` via `DirectFrostSource` with
/// `backdrop = None`, a semi-transparent badge, and a moving icon) into a
/// transparent overlay buffer composites identically to normal single-target
/// rendering, and Frame 2 (`bake = false`) reuses the baked underlay with
/// zero underlay GPU work.
#[test]
#[ignore = "needs a GPU"]
fn hardware_underlay_plane_bakes_once_and_composites_identically_with_direct_source_glass() {
    let fd = node();
    let gpu = Gpu::new(fd.as_fd()).expect("gpu");
    let gbm = GbmDevice::new(DrmDeviceFd::new(smithay::utils::DeviceFd::from(fd))).expect("GBM");
    let whole = [0, 0, W as i32, H as i32];
    let direct_ndc = [
        [2.0 / W as f32, 0.0, -1.0, 0.0],
        [0.0, 2.0 / H as f32, -1.0, 0.0],
    ];
    let output_from_scene = Matrix3([1.0, 0.0, 0.0, 0.0, -1.0, H as f32, 0.0, 0.0, 1.0]);

    // Richly patterned wallpaper texture so any UV/Y-flip or bake bug shows immediately.
    let mut wp_buf = allocate(&gbm);
    fill_with(&mut wp_buf, |x, y| {
        let r = ((x * 255) / (W - 1)) as u8;
        let g = ((y * 255) / (H - 1)) as u8;
        let b = ((((x / 8) ^ (y / 8)) & 1) * 180 + 40) as u8;
        [r, g, b, 255]
    });
    let wp_img = gpu
        .import(&wp_buf.export().unwrap(), Usage::Sampled, None)
        .expect("import wallpaper");

    let ref_buf = allocate(&gbm);
    let ref_target = gpu
        .import(&ref_buf.export().unwrap(), Usage::Target, None)
        .expect("import ref target");
    // Dedicated primary-plane underlay target + transparent ARGB overlay target.
    let mut underlay_buf = allocate(&gbm);
    let underlay_img = gpu
        .import(&underlay_buf.export().unwrap(), Usage::Target, None)
        .expect("import underlay target");
    assert!(
        underlay_img.copyable,
        "underlay must be sampleable for direct_source frost"
    );
    let mut overlay_buf = allocate(&gbm);
    let overlay_img = gpu
        .import(&overlay_buf.export().unwrap(), Usage::Target, None)
        .expect("import overlay target");
    fill_with(&mut underlay_buf, |_, _| [0, 0, 0, 255]);
    fill_with(&mut overlay_buf, |_, _| [0, 0, 0, 0]);

    let read_buf = |buf: &GbmBuffer| -> Vec<[u8; 4]> {
        buf.map(0, 0, W, H, |mapping| {
            let stride = mapping.stride() as usize;
            let bytes = mapping.buffer();
            let mut out = Vec::with_capacity((W * H) as usize);
            for y in 0..H {
                for x in 0..W {
                    let at = y as usize * stride + x as usize * 4;
                    out.push(bytes[at..at + 4].try_into().unwrap());
                }
            }
            out
        })
        .expect("map buffer")
    };

    let build_scene = |glass_x: f32, icon_x: f32| -> super::Staged {
        let mut staged = empty_staged(1);
        staged.output_from_scene = output_from_scene;
        staged.direct_ndc = direct_ndc;
        // Step 0: full-screen wallpaper TexQuad (scene coords 0..W, 0..H).
        staged.tex_quads.push(record::TexQuad {
            quad: [0.0, 0.0, W as f32, H as f32],
            uv_rect: [0.0, 0.0, 1.0, 1.0],
            uv_limits: [0.0, 0.0, 1.0, 1.0],
            color: [1.0, 1.0, 1.0, 1.0],
            params: [0.0, 0.0, 0.0, 0.0],
            flags: [record::TEX_MODE_IMAGE, 0, 0, 0],
        });
        staged.steps.push(Step::TexQuads {
            image: Arc::clone(&wp_img),
            nearest: false,
            first: 0,
            count: 1,
            content: 0xAA01,
        });
        // Step 1: translucent full-screen wallpaper scrim (part of underlay).
        staged.shapes.push(record::Shape::rect(
            [0.0, 0.0, W as f32, H as f32],
            [0.05, 0.05, 0.1, 0.25],
            false,
        ));
        staged.steps.push(Step::Shapes { first: 0, count: 1 });

        // Step 2 (first foreground step above split_step = 2): live frosted glass card.
        let mut mat_desc = record::tests::glass_material(
            [glass_x, 20.0, glass_x + 96.0, 84.0],
            [[12.0; 2]; 4],
        );
        mat_desc.sigma = [10.0, 10.0];
        let mut mat = record::material(
            &mat_desc,
            &record::tests::plain_local(),
            ClipSpan::default(),
            &output_from_scene,
            (W, H),
        )
        .expect("material")
        .expect("visible material");
        let frost = Arc::new(Frost::new(&gpu, mat.plan).expect("frost"));
        mat.glass.place_frost(&mat.plan, frost.last_storage());
        staged.push_material(mat, None, None, None, None);
        if let Some(Step::Material(m)) = staged.steps.last_mut() {
            m.frost = Some(frost);
            m.fresh = true;
        }

        // Step 3: semi-transparent badge + opaque moving icon above the glass.
        staged.shapes.push(record::Shape::rect(
            [icon_x, 92.0, icon_x + 44.0, 118.0],
            [0.9, 0.25, 0.15, 0.5],
            false,
        ));
        staged.shapes.push(record::Shape::rect(
            [icon_x + 56.0, 92.0, icon_x + 88.0, 118.0],
            [0.15, 0.85, 0.35, 1.0],
            false,
        ));
        staged.steps.push(Step::Shapes { first: 1, count: 2 });
        staged
    };

    let composite_over = |ul: &[[u8; 4]], ov: &[[u8; 4]]| -> Vec<[u8; 4]> {
        ul.iter()
            .zip(ov)
            .map(|(u, o)| {
                let a = f32::from(o[3]) / 255.0;
                let inv = 1.0 - a;
                let mix = |oc: u8, uc: u8| -> u8 {
                    (f32::from(oc) + f32::from(uc) * inv)
                        .round()
                        .clamp(0.0, 255.0) as u8
                };
                [mix(o[0], u[0]), mix(o[1], u[1]), mix(o[2], u[2]), 255]
            })
            .collect()
    };

    let mut frame = Frame::new(&gpu).expect("frame");

    // --- Frame 1: bake underlay (split_step = 2) + draw overlay with direct_source frost ---
    let mut ref1 = build_scene(24.0, 20.0);
    ref1.ensure_flat_covers((W, H));
    let done = frame
        .submit_with_shapes_and_bands(
            1,
            &ref_target,
            &ref1.draws,
            &ref1.glasses,
            &ref1.flat_overlays,
            Some(&ref1.flat_covers),
            &ref1.clips,
            &ref1.edges,
            &ref1.shapes,
            &ref1.grad_stops,
            &ref1.tex_quads,
            &ref1.grades,
            ref1.direct_ndc,
            &ref1.merges,
            &ref1.steps,
            &[],
            &[],
            whole,
            None,
            0,
            None,
            None,
            None,
            None,
            &[],
            None,
        )
        .expect("ref1 submit");
    if let Some(done) = done {
        assert!(wait_fd(done.as_fd(), 5000));
    }
    frame.wait_idle();
    let ref1_px = read_buf(&ref_buf);

    let mut ul1 = build_scene(24.0, 20.0);
    ul1.ensure_flat_covers((W, H));
    super::plan_direct_source_frosts_from(&mut ul1, (W, H), Some((2, &underlay_img)));
    let Step::Material(m1) = &ul1.steps[2] else {
        panic!("expected material at step 2");
    };
    assert!(
        m1.direct_source.is_some(),
        "live glass directly over underlay must sample underlay via DirectFrostSource"
    );
    let done = frame
        .submit_with_shapes_and_bands(
            2,
            &overlay_img,
            &ul1.draws,
            &ul1.glasses,
            &ul1.flat_overlays,
            Some(&ul1.flat_covers),
            &ul1.clips,
            &ul1.edges,
            &ul1.shapes,
            &ul1.grad_stops,
            &ul1.tex_quads,
            &ul1.grades,
            ul1.direct_ndc,
            &ul1.merges,
            &ul1.steps,
            &[],
            &[],
            whole,
            None,
            0,
            None,
            Some(crate::device::UnderlayPass {
                image: &underlay_img,
                split_step: 2,
                bake: true,
            }),
            None,
            None,
            &[],
            None,
        )
        .expect("underlay bake submit");
    if let Some(done) = done {
        assert!(wait_fd(done.as_fd(), 5000));
    }
    frame.wait_idle();
    let ul1_px = read_buf(&underlay_buf);
    let ov1_px = read_buf(&overlay_buf);
    // Verify transparent background pixels in overlay stayed alpha=0.
    assert_eq!(ov1_px[(4 * W + 4) as usize], [0, 0, 0, 0]);
    let comp1 = composite_over(&ul1_px, &ov1_px);
    let max_diff1 = ref1_px
        .iter()
        .zip(&comp1)
        .flat_map(|(a, b)| (0..3).map(move |c| a[c].abs_diff(b[c])))
        .max()
        .unwrap_or(0);
    assert!(
        max_diff1 <= 1,
        "Frame 1 (bake=true) underlay + direct_source glass overlay must match composed reference (max_diff={max_diff1})"
    );

    // --- Frame 2: reuse already-baked underlay (bake = false), move glass & icons ---
    let mut ref2 = build_scene(116.0, 108.0);
    ref2.ensure_flat_covers((W, H));
    let done = frame
        .submit_with_shapes_and_bands(
            3,
            &ref_target,
            &ref2.draws,
            &ref2.glasses,
            &ref2.flat_overlays,
            Some(&ref2.flat_covers),
            &ref2.clips,
            &ref2.edges,
            &ref2.shapes,
            &ref2.grad_stops,
            &ref2.tex_quads,
            &ref2.grades,
            ref2.direct_ndc,
            &ref2.merges,
            &ref2.steps,
            &[],
            &[],
            whole,
            None,
            0,
            None,
            None,
            None,
            None,
            &[],
            None,
        )
        .expect("ref2 submit");
    if let Some(done) = done {
        assert!(wait_fd(done.as_fd(), 5000));
    }
    frame.wait_idle();
    let ref2_px = read_buf(&ref_buf);

    let mut ul2 = build_scene(116.0, 108.0);
    ul2.ensure_flat_covers((W, H));
    super::plan_direct_source_frosts_from(&mut ul2, (W, H), Some((2, &underlay_img)));
    let Step::Material(m2) = &ul2.steps[2] else {
        panic!("expected material at step 2");
    };
    assert!(m2.direct_source.is_some());
    let done = frame
        .submit_with_shapes_and_bands(
            4,
            &overlay_img,
            &ul2.draws,
            &ul2.glasses,
            &ul2.flat_overlays,
            Some(&ul2.flat_covers),
            &ul2.clips,
            &ul2.edges,
            &ul2.shapes,
            &ul2.grad_stops,
            &ul2.tex_quads,
            &ul2.grades,
            ul2.direct_ndc,
            &ul2.merges,
            &ul2.steps,
            &[],
            &[],
            whole,
            None,
            0,
            None,
            Some(crate::device::UnderlayPass {
                image: &underlay_img,
                split_step: 2,
                bake: false,
            }),
            None,
            None,
            &[],
            None,
        )
        .expect("underlay reuse submit");
    if let Some(done) = done {
        assert!(wait_fd(done.as_fd(), 5000));
    }
    frame.wait_idle();
    let ul2_px = read_buf(&underlay_buf);
    let ov2_px = read_buf(&overlay_buf);
    assert_eq!(ul1_px, ul2_px, "bake=false must leave underlay buffer untouched");
    let comp2 = composite_over(&ul2_px, &ov2_px);
    let max_diff2 = ref2_px
        .iter()
        .zip(&comp2)
        .flat_map(|(a, b)| (0..3).map(move |c| a[c].abs_diff(b[c])))
        .max()
        .unwrap_or(0);
    assert!(
        max_diff2 <= 1,
        "Frame 2 (bake=false) underlay reuse + moved direct_source glass must match composed reference (max_diff={max_diff2})"
    );
}

/// Hardware static underlay plane with a full-screen frosted material inside
/// the underlay prefix (`mat_prefix`, e.g. an open app drawer or shade):
/// baking `[wallpaper, full-screen glass]` into `underlay_img` once and
/// scrolling foreground icons via partial-damage updates on `overlay_img`
/// composites identically to single-target rendering.
#[test]
#[ignore = "needs a GPU"]
fn hardware_underlay_plane_bakes_fullscreen_material_and_updates_overlay_with_partial_damage() {
    let fd = node();
    let gpu = Gpu::new(fd.as_fd()).expect("gpu");
    let gbm = GbmDevice::new(DrmDeviceFd::new(smithay::utils::DeviceFd::from(fd))).expect("GBM");
    let whole = [0, 0, W as i32, H as i32];
    let direct_ndc = [
        [2.0 / W as f32, 0.0, -1.0, 0.0],
        [0.0, 2.0 / H as f32, -1.0, 0.0],
    ];
    let output_from_scene = Matrix3([1.0, 0.0, 0.0, 0.0, -1.0, H as f32, 0.0, 0.0, 1.0]);

    let mut wp_buf = allocate(&gbm);
    fill_with(&mut wp_buf, |x, y| {
        [((x * 3) % 256) as u8, ((y * 5) % 256) as u8, (((x + y) * 2) % 256) as u8, 255]
    });
    let wp_img = gpu
        .import(&wp_buf.export().unwrap(), Usage::Sampled, None)
        .expect("import wallpaper");
    let ref_buf = allocate(&gbm);
    let ref_target = gpu
        .import(&ref_buf.export().unwrap(), Usage::Target, None)
        .expect("import ref target");
    let mut underlay_buf = allocate(&gbm);
    let underlay_img = gpu
        .import(&underlay_buf.export().unwrap(), Usage::Target, None)
        .expect("import underlay");
    let mut overlay_buf = allocate(&gbm);
    let overlay_img = gpu
        .import(&overlay_buf.export().unwrap(), Usage::Target, None)
        .expect("import overlay");
    fill_with(&mut underlay_buf, |_, _| [0, 0, 0, 255]);
    fill_with(&mut overlay_buf, |_, _| [0, 0, 0, 0]);

    let read_buf = |buf: &GbmBuffer| -> Vec<[u8; 4]> {
        buf.map(0, 0, W, H, |mapping| {
            let stride = mapping.stride() as usize;
            let bytes = mapping.buffer();
            let mut out = Vec::with_capacity((W * H) as usize);
            for y in 0..H {
                for x in 0..W {
                    let at = y as usize * stride + x as usize * 4;
                    out.push(bytes[at..at + 4].try_into().unwrap());
                }
            }
            out
        })
        .expect("map buffer")
    };

    let build_scene = |moving_y: f32| -> super::Staged {
        let mut staged = empty_staged(1);
        staged.output_from_scene = output_from_scene;
        staged.direct_ndc = direct_ndc;
        // Step 0: full-screen wallpaper.
        staged.tex_quads.push(record::TexQuad {
            quad: [0.0, 0.0, W as f32, H as f32],
            uv_rect: [0.0, 0.0, 1.0, 1.0],
            uv_limits: [0.0, 0.0, 1.0, 1.0],
            color: [1.0, 1.0, 1.0, 1.0],
            params: [0.0, 0.0, 0.0, 0.0],
            flags: [record::TEX_MODE_IMAGE, 0, 0, 0],
        });
        staged.steps.push(Step::TexQuads {
            image: Arc::clone(&wp_img),
            nearest: false,
            first: 0,
            count: 1,
            content: 0xBB01,
        });
        // Step 1: full-screen frosted drawer sheet (also inside underlay prefix `0..2`).
        let mut mat_desc = record::tests::glass_material(
            [0.0, 0.0, W as f32, H as f32],
            [[0.0; 2]; 4],
        );
        mat_desc.sigma = [12.0, 12.0];
        let mut mat = record::material(
            &mat_desc,
            &record::tests::plain_local(),
            ClipSpan::default(),
            &output_from_scene,
            (W, H),
        )
        .expect("material")
        .expect("visible material");
        let frost = Arc::new(Frost::new(&gpu, mat.plan).expect("frost"));
        mat.glass.place_frost(&mat.plan, frost.last_storage());
        staged.push_material(mat, None, None, None, None);
        if let Some(Step::Material(m)) = staged.steps.last_mut() {
            m.frost = Some(frost);
            m.fresh = true;
        }
        // Step 2: static top-left icon + moving right-side scrolled icon on overlay.
        staged.shapes.push(record::Shape::rect(
            [12.0, 12.0, 56.0, 44.0],
            [0.2, 0.6, 0.9, 1.0],
            false,
        ));
        staged.shapes.push(record::Shape::rect(
            [140.0, moving_y, 220.0, moving_y + 24.0],
            [0.95, 0.4, 0.1, 0.75],
            false,
        ));
        staged.steps.push(Step::Shapes { first: 0, count: 2 });
        staged
    };

    let composite_over = |ul: &[[u8; 4]], ov: &[[u8; 4]]| -> Vec<[u8; 4]> {
        ul.iter()
            .zip(ov)
            .map(|(u, o)| {
                let a = f32::from(o[3]) / 255.0;
                let inv = 1.0 - a;
                let mix = |oc: u8, uc: u8| -> u8 {
                    (f32::from(oc) + f32::from(uc) * inv)
                        .round()
                        .clamp(0.0, 255.0) as u8
                };
                [mix(o[0], u[0]), mix(o[1], u[1]), mix(o[2], u[2]), 255]
            })
            .collect()
    };

    let mut frame = Frame::new(&gpu).expect("frame");

    // Frame 1: bake `[wallpaper, full-screen frosted glass]` into underlay_img, draw overlay whole.
    let mut ul1 = build_scene(20.0);
    ul1.ensure_flat_covers((W, H));
    let done = frame
        .submit_with_shapes_and_bands(
            1,
            &overlay_img,
            &ul1.draws,
            &ul1.glasses,
            &ul1.flat_overlays,
            Some(&ul1.flat_covers),
            &ul1.clips,
            &ul1.edges,
            &ul1.shapes,
            &ul1.grad_stops,
            &ul1.tex_quads,
            &ul1.grades,
            ul1.direct_ndc,
            &ul1.merges,
            &ul1.steps,
            &[],
            &[],
            whole,
            None,
            0,
            None,
            Some(crate::device::UnderlayPass {
                image: &underlay_img,
                split_step: 2,
                bake: true,
            }),
            None,
            None,
            &[],
            None,
        )
        .expect("bake mat_prefix");
    if let Some(done) = done {
        assert!(wait_fd(done.as_fd(), 5000));
    }
    frame.wait_idle();
    let ul1_px = read_buf(&underlay_buf);

    // Frame 2: icon scrolls from scene y=20..44 to y=60..84; partial damage
    // covers only x=136..224 (bottom-up target y=H-88..H-16). Left static icon
    // is outside partial damage and must survive intact!
    let mut ref2 = build_scene(60.0);
    ref2.ensure_flat_covers((W, H));
    let done = frame
        .submit_with_shapes_and_bands(
            2,
            &ref_target,
            &ref2.draws,
            &ref2.glasses,
            &ref2.flat_overlays,
            Some(&ref2.flat_covers),
            &ref2.clips,
            &ref2.edges,
            &ref2.shapes,
            &ref2.grad_stops,
            &ref2.tex_quads,
            &ref2.grades,
            ref2.direct_ndc,
            &ref2.merges,
            &ref2.steps,
            &[],
            &[],
            whole,
            None,
            0,
            None,
            None,
            None,
            None,
            &[],
            None,
        )
        .expect("ref2");
    if let Some(done) = done {
        assert!(wait_fd(done.as_fd(), 5000));
    }
    frame.wait_idle();
    let ref2_px = read_buf(&ref_buf);

    let mut ul2 = build_scene(60.0);
    ul2.ensure_flat_covers((W, H));
    // Notice Step 1's material is below `split_step = 2` and `bake = false`:
    // clear its frost to prove `submit_with_shapes_and_bands` skips steps `< 2`
    // completely without touching or requiring their materials.
    if let Step::Material(m) = &mut ul2.steps[1] {
        m.frost = None;
        m.fresh = false;
    }
    let partial_area = [136, (H - 88) as i32, 224, (H - 16) as i32];
    let done = frame
        .submit_with_shapes_and_bands(
            3,
            &overlay_img,
            &ul2.draws,
            &ul2.glasses,
            &ul2.flat_overlays,
            Some(&ul2.flat_covers),
            &ul2.clips,
            &ul2.edges,
            &ul2.shapes,
            &ul2.grad_stops,
            &ul2.tex_quads,
            &ul2.grades,
            ul2.direct_ndc,
            &ul2.merges,
            &ul2.steps,
            &[],
            &[],
            partial_area,
            None,
            0,
            None,
            Some(crate::device::UnderlayPass {
                image: &underlay_img,
                split_step: 2,
                bake: false,
            }),
            None,
            None,
            &[],
            None,
        )
        .expect("partial overlay over mat_prefix underlay");
    if let Some(done) = done {
        assert!(wait_fd(done.as_fd(), 5000));
    }
    frame.wait_idle();
    let ul2_px = read_buf(&underlay_buf);
    let ov2_px = read_buf(&overlay_buf);
    assert_eq!(ul1_px, ul2_px, "bake=false must leave mat_prefix underlay untouched");
    // Old icon position cleared back to transparent, static left icon preserved!
    assert_eq!(ov2_px[(28 * W + 160) as usize], [0, 0, 0, 0]);
    assert_eq!(ov2_px[(24 * W + 30) as usize][3], 255);
    let comp2 = composite_over(&ul2_px, &ov2_px);
    let max_diff = ref2_px
        .iter()
        .zip(&comp2)
        .flat_map(|(a, b)| (0..3).map(move |c| a[c].abs_diff(b[c])))
        .max()
        .unwrap_or(0);
    assert!(
        max_diff <= 1,
        "mat_prefix underlay + partial-damage overlay must match composed reference (max_diff={max_diff})"
    );
}

/// Regression test for QS shade glass glitches over a hardware underlay plane:
/// 1. When a target-sampling frost (such as a full-screen frosted shade
///    backdrop above a wallpaper underlay) triggers a `backdrop` pass ending at
///    `backdrop_last`, chained frosts at `idx >= backdrop_last` (QS tiles and
///    action buttons) must still be dispatched before drawing into the overlay.
/// 2. When a full-screen frosted shade sits inside the underlay (`split_step`)
///    and a shape overlaps one foreground tile (triggering `backdrop` copied
///    from the baked underlay), both that tile and later `DirectFrostSource`
///    tiles at `idx >= backdrop_last` must match single-pass composition on
///    both `bake = true` and `bake = false` frames.
#[test]
#[ignore = "needs a GPU"]
fn hardware_underlay_backdrop_runs_trailing_chained_and_direct_source_frosts() {
    let fd = node();
    let gpu = Gpu::new(fd.as_fd()).expect("gpu");
    let gbm = GbmDevice::new(DrmDeviceFd::new(smithay::utils::DeviceFd::from(fd))).expect("GBM");
    let whole = [0, 0, W as i32, H as i32];
    let direct_ndc = [
        [2.0 / W as f32, 0.0, -1.0, 0.0],
        [0.0, 2.0 / H as f32, -1.0, 0.0],
    ];
    let output_from_scene = Matrix3([1.0, 0.0, 0.0, 0.0, -1.0, H as f32, 0.0, 0.0, 1.0]);

    let mut wp_buf = allocate(&gbm);
    fill_with(&mut wp_buf, |x, y| {
        let stripe = ((x / 16) + (y / 16)) % 2 == 0;
        [
            if stripe { 220 } else { 35 },
            ((x * 200) / W) as u8,
            ((y * 220) / H) as u8,
            255,
        ]
    });
    let wp_img = gpu
        .import(&wp_buf.export().unwrap(), Usage::Sampled, None)
        .expect("import wallpaper");

    let ref_buf = allocate(&gbm);
    let ref_target = gpu
        .import(&ref_buf.export().unwrap(), Usage::Target, None)
        .expect("import ref target");
    let mut underlay_buf = allocate(&gbm);
    let underlay_img = gpu
        .import(&underlay_buf.export().unwrap(), Usage::Target, None)
        .expect("import underlay target");
    let mut backdrop_buf = allocate(&gbm);
    let backdrop_img = gpu
        .import(&backdrop_buf.export().unwrap(), Usage::Target, None)
        .expect("import backdrop target");
    let mut overlay_buf = allocate(&gbm);
    let overlay_img = gpu
        .import(&overlay_buf.export().unwrap(), Usage::Target, None)
        .expect("import overlay target");
    fill_with(&mut underlay_buf, |_, _| [0, 0, 0, 255]);
    fill_with(&mut backdrop_buf, |_, _| [255, 0, 255, 255]);
    fill_with(&mut overlay_buf, |_, _| [0, 0, 0, 0]);

    let read_buf = |buf: &GbmBuffer| -> Vec<[u8; 4]> {
        buf.map(0, 0, W, H, |mapping| {
            let stride = mapping.stride() as usize;
            let bytes = mapping.buffer();
            let mut out = Vec::with_capacity((W * H) as usize);
            for y in 0..H as usize {
                for x in 0..W as usize {
                    let o = y * stride + x * 4;
                    out.push([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
                }
            }
            out
        })
        .expect("map")
    };
    let composite_over = |ul: &[[u8; 4]], ov: &[[u8; 4]]| -> Vec<[u8; 4]> {
        ul.iter()
            .zip(ov)
            .map(|(u, o)| {
                let a = f32::from(o[3]) / 255.0;
                let inv = 1.0 - a;
                let mix = |oc: u8, uc: u8| -> u8 {
                    (f32::from(oc) + f32::from(uc) * inv)
                        .round()
                        .clamp(0.0, 255.0) as u8
                };
                [mix(o[0], u[0]), mix(o[1], u[1]), mix(o[2], u[2]), 255]
            })
            .collect()
    };

    let make_glass_step = |staged: &mut super::Staged,
                           rect: [f32; 4],
                           sigma: f32,
                           radii: [[f32; 2]; 4],
                           tint: u32,
                           tint_strength: f32| {
        let mut mat_desc = record::tests::glass_material(rect, radii);
        mat_desc.sigma = [sigma, sigma];
        if radii == [[0.0; 2]; 4] {
            mat_desc.glass = None;
        } else if let Some(g) = mat_desc.glass.as_mut() {
            g.tint = tint;
            g.tint_strength = tint_strength;
        }
        let mut mat = record::material(
            &mat_desc,
            &record::tests::plain_local(),
            ClipSpan::default(),
            &output_from_scene,
            (W, H),
        )
        .expect("material")
        .expect("visible material");
        let frost = Arc::new(Frost::new(&gpu, mat.plan).expect("frost"));
        mat.glass.place_frost(&mat.plan, frost.last_storage());
        staged.push_material(mat, None, None, None, None);
        if let Some(Step::Material(m)) = staged.steps.last_mut() {
            m.frost = Some(frost);
            m.fresh = true;
        }
    };

    // Scene A:
    //   step 0: wallpaper TexQuad (underlay split = 1)
    //   step 1: full-screen frosted shade backdrop (target-sampling frost -> triggers `backdrop`, `backdrop_last = 2`)
    //   step 2: QS tile 1 (chained off step 1, idx 2 >= backdrop_last!)
    //   step 3: bottom action button (chained off step 1, idx 3 >= backdrop_last!)
    let build_scene_a = || {
        let mut staged = empty_staged(1);
        staged.direct_ndc = direct_ndc;
        staged.output_from_scene = output_from_scene;
        staged.tex_quads.push(record::TexQuad {
            quad: [0.0, 0.0, W as f32, H as f32],
            uv_rect: [0.0, 0.0, 1.0, 1.0],
            uv_limits: [0.0, 0.0, 1.0, 1.0],
            color: [1.0, 1.0, 1.0, 1.0],
            params: [0.0, 0.0, 0.0, 0.0],
            flags: [record::TEX_MODE_IMAGE, 0, 0, 0],
        });
        staged.steps.push(Step::TexQuads {
            image: Arc::clone(&wp_img),
            nearest: false,
            first: 0,
            count: 1,
            content: 0xCC01,
        });
        make_glass_step(
            &mut staged,
            [0.0, 0.0, W as f32, H as f32],
            12.0,
            [[0.0; 2]; 4],
            0x5810_1824,
            0.35,
        );
        make_glass_step(
            &mut staged,
            [24.0, 20.0, 112.0, 92.0],
            12.0,
            [[12.0, 12.0]; 4],
            0x6624_2838,
            0.4,
        );
        make_glass_step(
            &mut staged,
            [160.0, 44.0, 224.0, 108.0],
            12.0,
            [[32.0, 32.0]; 4],
            0x7230_2428,
            0.45,
        );
        staged
    };

    let mut frame = Frame::new(&gpu).expect("frame");
    let mut ref_a = build_scene_a();
    ref_a.ensure_flat_covers((W, H));
    let done = frame
        .submit_with_shapes_and_bands(
            1,
            &ref_target,
            &ref_a.draws,
            &ref_a.glasses,
            &ref_a.flat_overlays,
            Some(&ref_a.flat_covers),
            &ref_a.clips,
            &ref_a.edges,
            &ref_a.shapes,
            &ref_a.grad_stops,
            &ref_a.tex_quads,
            &ref_a.grades,
            ref_a.direct_ndc,
            &ref_a.merges,
            &ref_a.steps,
            &[],
            &[],
            whole,
            None,
            0,
            None,
            None,
            None,
            None,
            &[],
            None,
        )
        .expect("ref A");
    if let Some(done) = done {
        assert!(wait_fd(done.as_fd(), 5000));
    }
    frame.wait_idle();
    let ref_a_px = read_buf(&ref_buf);

    let mut ul_a = build_scene_a();
    crate::plan_direct_source_frosts_from(&mut ul_a, (W, H), Some((1, &underlay_img)));
    crate::plan_chained_frosts_from(&mut ul_a, (W, H), 1);
    assert!(
        matches!(&ul_a.steps[1], Step::Material(m) if m.direct_source.is_some()),
        "shade backdrop directly over underlay must use direct_source unless blocked"
    );
    // Force step 1 to target-sampling (as happens when home-screen icons sit
    // between wallpaper underlay and the full-screen shade backdrop), keeping
    // steps 2 and 3 chained off step 1 (`idx >= backdrop_last`).
    if let Step::Material(m) = &mut ul_a.steps[1] {
        m.direct_source = None;
    }
    assert!(
        matches!(&ul_a.steps[2], Step::Material(m) if m.chain_from.is_some()),
        "QS tile must chain off shade backdrop"
    );
    assert!(
        matches!(&ul_a.steps[3], Step::Material(m) if m.chain_from.is_some()),
        "bottom button must chain off shade backdrop"
    );
    ul_a.ensure_flat_covers((W, H));
    let done = frame
        .submit_with_shapes_and_bands(
            2,
            &overlay_img,
            &ul_a.draws,
            &ul_a.glasses,
            &ul_a.flat_overlays,
            Some(&ul_a.flat_covers),
            &ul_a.clips,
            &ul_a.edges,
            &ul_a.shapes,
            &ul_a.grad_stops,
            &ul_a.tex_quads,
            &ul_a.grades,
            ul_a.direct_ndc,
            &ul_a.merges,
            &ul_a.steps,
            &[],
            &[],
            whole,
            None,
            0,
            None,
            Some(crate::device::UnderlayPass {
                image: &underlay_img,
                split_step: 1,
                bake: true,
            }),
            Some((&backdrop_img, whole)),
            None,
            &[],
            None,
        )
        .expect("underlay A with backdrop + trailing chained frosts");
    if let Some(done) = done {
        assert!(wait_fd(done.as_fd(), 5000));
    }
    frame.wait_idle();
    let comp_a = composite_over(&read_buf(&underlay_buf), &read_buf(&overlay_buf));
    let max_diff_a = ref_a_px
        .iter()
        .zip(&comp_a)
        .flat_map(|(a, b)| (0..3).map(move |c| a[c].abs_diff(b[c])))
        .max()
        .unwrap_or(0);
    assert!(
        max_diff_a <= 3,
        "trailing chained QS tiles and buttons after backdrop_last must match composed reference (max_diff={max_diff_a})"
    );

    // Scene B:
    //   step 0: wallpaper TexQuad
    //   step 1: full-screen frosted shade backdrop (underlay split = 2!)
    //   step 2: shape overlapping QS tile 1 (forces tile 1 to sample `backdrop` copied from underlay!)
    //   step 3: QS tile 1 (target-sampling via `backdrop`, `backdrop_last = 4`)
    //   step 4: QS tile 2 / bottom button (`DirectFrostSource` on `underlay_img`, idx 4 >= backdrop_last!)
    let build_scene_b = || {
        let mut staged = empty_staged(1);
        staged.direct_ndc = direct_ndc;
        staged.output_from_scene = output_from_scene;
        staged.tex_quads.push(record::TexQuad {
            quad: [0.0, 0.0, W as f32, H as f32],
            uv_rect: [0.0, 0.0, 1.0, 1.0],
            uv_limits: [0.0, 0.0, 1.0, 1.0],
            color: [1.0, 1.0, 1.0, 1.0],
            params: [0.0, 0.0, 0.0, 0.0],
            flags: [record::TEX_MODE_IMAGE, 0, 0, 0],
        });
        staged.steps.push(Step::TexQuads {
            image: Arc::clone(&wp_img),
            nearest: false,
            first: 0,
            count: 1,
            content: 0xCC02,
        });
        make_glass_step(
            &mut staged,
            [0.0, 0.0, W as f32, H as f32],
            12.0,
            [[0.0; 2]; 4],
            0x5810_1824,
            0.35,
        );
        // Translucent accent shape sitting above split=2 and overlapping tile 1.
        staged.shapes.push(record::Shape::rect(
            [16.0, 12.0, 120.0, 48.0],
            [0.85, 0.3, 0.1, 0.5],
            false,
        ));
        staged.steps.push(Step::Shapes { first: 0, count: 1 });
        make_glass_step(
            &mut staged,
            [24.0, 24.0, 112.0, 96.0],
            8.0,
            [[12.0, 12.0]; 4],
            0x6624_2838,
            0.4,
        );
        make_glass_step(
            &mut staged,
            [160.0, 44.0, 224.0, 108.0],
            8.0,
            [[32.0, 32.0]; 4],
            0x7230_2428,
            0.45,
        );
        staged
    };

    let mut ref_b = build_scene_b();
    ref_b.ensure_flat_covers((W, H));
    let done = frame
        .submit_with_shapes_and_bands(
            3,
            &ref_target,
            &ref_b.draws,
            &ref_b.glasses,
            &ref_b.flat_overlays,
            Some(&ref_b.flat_covers),
            &ref_b.clips,
            &ref_b.edges,
            &ref_b.shapes,
            &ref_b.grad_stops,
            &ref_b.tex_quads,
            &ref_b.grades,
            ref_b.direct_ndc,
            &ref_b.merges,
            &ref_b.steps,
            &[],
            &[],
            whole,
            None,
            0,
            None,
            None,
            None,
            None,
            &[],
            None,
        )
        .expect("ref B");
    if let Some(done) = done {
        assert!(wait_fd(done.as_fd(), 5000));
    }
    frame.wait_idle();
    let ref_b_px = read_buf(&ref_buf);

    for (pass_idx, bake) in [(4u64, true), (5u64, false)] {
        let mut ul_b = build_scene_b();
        crate::plan_direct_source_frosts_from(&mut ul_b, (W, H), Some((2, &underlay_img)));
        assert!(
            matches!(&ul_b.steps[3], Step::Material(m) if m.direct_source.is_none()),
            "tile 1 overlapped by shape must use backdrop"
        );
        assert!(
            matches!(&ul_b.steps[4], Step::Material(m) if m.direct_source.is_some()),
            "tile 2 unblocked above underlay must use direct_source at idx >= backdrop_last"
        );
        let tile1_reads = match &ul_b.steps[3] {
            Step::Material(m) => m.plan.region,
            _ => unreachable!(),
        };
        if !bake && let Step::Material(m) = &mut ul_b.steps[1] {
            // Confirm `bake = false` never touches steps below `split_step` even
            // when `backdrop` runs (via underlay copy).
            m.frost = None;
            m.fresh = false;
        }
        ul_b.ensure_flat_covers((W, H));
        let done = frame
            .submit_with_shapes_and_bands(
                pass_idx,
                &overlay_img,
                &ul_b.draws,
                &ul_b.glasses,
                &ul_b.flat_overlays,
                Some(&ul_b.flat_covers),
                &ul_b.clips,
                &ul_b.edges,
                &ul_b.shapes,
                &ul_b.grad_stops,
                &ul_b.tex_quads,
                &ul_b.grades,
                ul_b.direct_ndc,
                &ul_b.merges,
                &ul_b.steps,
                &[],
                &[],
                whole,
                None,
                0,
                None,
                Some(crate::device::UnderlayPass {
                    image: &underlay_img,
                    split_step: 2,
                    bake,
                }),
                Some((&backdrop_img, tile1_reads)),
                None,
                &[],
                None,
            )
            .expect("underlay B with backdrop copy + trailing direct_source");
        if let Some(done) = done {
            assert!(wait_fd(done.as_fd(), 5000));
        }
        frame.wait_idle();
        let comp_b = composite_over(&read_buf(&underlay_buf), &read_buf(&overlay_buf));
        let max_diff_b = ref_b_px
            .iter()
            .zip(&comp_b)
            .flat_map(|(a, b)| (0..3).map(move |c| a[c].abs_diff(b[c])))
            .max()
            .unwrap_or(0);
        assert!(
            max_diff_b <= 1,
            "mat_prefix underlay + backdrop copy + trailing direct_source must match reference (bake={bake}, max_diff={max_diff_b})"
        );
    }
}

/// Regression test for the Quick Settings tiles' glass while the shade's water
/// reveal runs: the tiles' `BackdropGroup` leader is the pager's zero-draw
/// anchor, whose fresh group frost chains off the full-screen shade frost
/// below. The cull after frosts used to drop that anchor step because its
/// frost does not read the target, so the frost was never made while the
/// tiles drew it (and the cache kept it as made) until the underlay bake made
/// the anchor read the target again. The anchor must stay, and the tiles must
/// match a frame where the anchor's frost reads the target.
#[test]
#[ignore = "needs a GPU"]
fn chained_group_anchor_survives_the_cull() {
    let fd = node();
    let gpu = Gpu::new(fd.as_fd()).expect("gpu");
    let gbm = GbmDevice::new(DrmDeviceFd::new(smithay::utils::DeviceFd::from(fd))).expect("GBM");
    let whole = [0, 0, W as i32, H as i32];
    let direct_ndc = [
        [2.0 / W as f32, 0.0, -1.0, 0.0],
        [0.0, 2.0 / H as f32, -1.0, 0.0],
    ];
    let output_from_scene = Matrix3([1.0, 0.0, 0.0, 0.0, -1.0, H as f32, 0.0, 0.0, 1.0]);

    let mut wp_buf = allocate(&gbm);
    fill_with(&mut wp_buf, |x, y| {
        let stripe = ((x / 16) + (y / 16)) % 2 == 0;
        [
            if stripe { 220 } else { 35 },
            ((x * 200) / W) as u8,
            ((y * 220) / H) as u8,
            255,
        ]
    });
    let wp_img = gpu
        .import(&wp_buf.export().unwrap(), Usage::Sampled, None)
        .expect("import wallpaper");
    let ref_buf = allocate(&gbm);
    let ref_target = gpu
        .import(&ref_buf.export().unwrap(), Usage::Target, None)
        .expect("import ref target");
    let out_buf = allocate(&gbm);
    let out_target = gpu
        .import(&out_buf.export().unwrap(), Usage::Target, None)
        .expect("import target");
    let read_buf = |buf: &GbmBuffer| -> Vec<[u8; 4]> {
        buf.map(0, 0, W, H, |mapping| {
            let stride = mapping.stride() as usize;
            let bytes = mapping.buffer();
            let mut out = Vec::with_capacity((W * H) as usize);
            for y in 0..H as usize {
                for x in 0..W as usize {
                    let o = y * stride + x * 4;
                    out.push([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
                }
            }
            out
        })
        .expect("map")
    };

    const GROUP: i64 = 77;
    let push_glass = |staged: &mut super::Staged,
                      rect: [f32; 4],
                      radii: [[f32; 2]; 4],
                      group: Option<i64>,
                      anchor: bool| {
        let mut desc = record::tests::glass_material(rect, radii);
        desc.sigma = [12.0, 12.0];
        if radii == [[0.0; 2]; 4] {
            desc.glass = None;
        } else if let Some(g) = desc.glass.as_mut() {
            g.tint = 0x6624_2838;
            g.tint_strength = 0.4;
        }
        let mut draw = record::material(
            &desc,
            &record::tests::plain_local(),
            ClipSpan::default(),
            &output_from_scene,
            (W, H),
        )
        .expect("material")
        .expect("visible material");
        if anchor {
            draw.glass.set_anchor();
        }
        staged.push_material(draw, None, group, None, None);
    };
    // step 0: wallpaper
    // step 1: full-screen shade frost (r0)
    // step 2: the pager's zero-draw anchor, leader of the tiles' group (r1)
    // steps 3, 4: two tiles sharing the anchor's frost (r2, r3)
    let build = || {
        let mut staged = empty_staged(1);
        staged.direct_ndc = direct_ndc;
        staged.output_from_scene = output_from_scene;
        staged.tex_quads.push(record::TexQuad {
            quad: [0.0, 0.0, W as f32, H as f32],
            uv_rect: [0.0, 0.0, 1.0, 1.0],
            uv_limits: [0.0, 0.0, 1.0, 1.0],
            color: [1.0, 1.0, 1.0, 1.0],
            params: [0.0, 0.0, 0.0, 0.0],
            flags: [record::TEX_MODE_IMAGE, 0, 0, 0],
        });
        staged.steps.push(Step::TexQuads {
            image: Arc::clone(&wp_img),
            nearest: false,
            first: 0,
            count: 1,
            content: 0xCC02,
        });
        push_glass(&mut staged, [0.0, 0.0, W as f32, H as f32], [[0.0; 2]; 4], None, false);
        push_glass(&mut staged, [16.0, 12.0, 240.0, 116.0], [[0.0; 2]; 4], Some(GROUP), true);
        push_glass(&mut staged, [24.0, 20.0, 112.0, 92.0], [[12.0, 12.0]; 4], Some(GROUP), false);
        push_glass(&mut staged, [144.0, 28.0, 232.0, 108.0], [[24.0, 24.0]; 4], Some(GROUP), false);
        let state = super::State::default();
        super::SceneComposer::resolve_frosts(&state, &gpu, &mut staged, (W, H), 0, &[])
            .expect("resolve frosts");
        staged
    };
    let anchor_step = |staged: &super::Staged| -> Option<usize> {
        staged.steps.iter().position(
            |step| matches!(step, Step::Material(m) if staged.glasses[m.record as usize].is_anchor()),
        )
    };
    let submit = |frame: &mut Frame, seq: u64, target: &Arc<Image>, staged: &super::Staged| {
        let done = frame
            .submit_with_shapes_and_bands(
                seq,
                target,
                &staged.draws,
                &staged.glasses,
                &staged.flat_overlays,
                Some(&staged.flat_covers),
                &staged.clips,
                &staged.edges,
                &staged.shapes,
                &staged.grad_stops,
                &staged.tex_quads,
                &staged.grades,
                staged.direct_ndc,
                &staged.merges,
                &staged.steps,
                &[],
                &[],
                whole,
                None,
                0,
                None,
                None,
                None,
                None,
                &[],
                None,
            )
            .expect("submit");
        if let Some(done) = done {
            assert!(wait_fd(done.as_fd(), 5000));
        }
        frame.wait_idle();
    };

    let mut frame = Frame::new(&gpu).expect("frame");
    // Reference: the anchor's frost reads the target.
    let mut reference = build();
    let anchor = anchor_step(&reference).expect("anchor step");
    assert!(
        matches!(&reference.steps[anchor], Step::Material(m) if m.fresh && m.frost.is_some()),
        "the anchor leads the group and makes its frost"
    );
    for step in &reference.steps[anchor + 1..] {
        assert!(
            matches!(step, Step::Material(m) if m.shared_with_leader.is_some() && !m.fresh),
            "the tiles share the anchor's frost"
        );
    }
    reference.ensure_flat_covers((W, H));
    submit(&mut frame, 1, &ref_target, &reference);
    let ref_px = read_buf(&ref_buf);

    // The frame as the composer plans it: the anchor chains off the shade.
    let mut staged = build();
    crate::plan_direct_source_frosts_from(&mut staged, (W, H), None);
    crate::plan_chained_frosts_from(&mut staged, (W, H), 0);
    let anchor = anchor_step(&staged).expect("anchor step");
    assert!(
        matches!(&staged.steps[anchor], Step::Material(m) if m.chain_from.is_some()),
        "the anchor's frost chains off the shade's"
    );
    super::cull_after_frosts(&mut staged, (W, H));
    assert!(
        anchor_step(&staged).is_some(),
        "the cull keeps a fresh chained anchor: the tiles draw its frost"
    );
    staged.ensure_flat_covers((W, H));
    submit(&mut frame, 2, &out_target, &staged);
    let out_px = read_buf(&out_buf);

    // Compare inside the tiles, where their glass samples the group frost.
    let mut max_diff = 0u8;
    for rect in [[24, 20, 112, 92], [144, 28, 232, 108]] {
        for y in rect[1] + 4..rect[3] - 4 {
            for x in rect[0] + 4..rect[2] - 4 {
                let i = (y * W as i32 + x) as usize;
                for c in 0..3 {
                    max_diff = max_diff.max(ref_px[i][c].abs_diff(out_px[i][c]));
                }
            }
        }
    }
    assert!(
        max_diff <= 3,
        "tiles sharing a chained anchor's frost must match the reference (max_diff={max_diff})"
    );
}

/// A linear `W`x`H` YCbCr buffer, NV12 or P010, as a video decoder makes
/// it: `color` gives 8-bit Y, Cb, Cr, the chroma read at every second pixel.
fn video_dmabuf(
    gbm: &GbmDevice<DrmDeviceFd>,
    fourcc: Fourcc,
    filled: bool,
    color: impl Fn(u32, u32) -> [u8; 3],
) -> smithay::backend::allocator::dmabuf::Dmabuf {
    use smithay::backend::allocator::Buffer;
    use smithay::backend::allocator::dmabuf::{Dmabuf, DmabufFlags};
    let bytes = if fourcc == Fourcc::P010 { 2 } else { 1 };
    let rows = H + H / 2;
    let bo = gbm
        .create_buffer_object_with_modifiers::<()>(
            W * bytes,
            rows,
            Fourcc::R8,
            [Modifier::Linear].into_iter(),
        )
        .expect("linear R8 buffer");
    let mut buffer = GbmBuffer::from_bo(bo, false);
    buffer
        .map_mut(0, 0, W * bytes, rows, |mapping| {
            let stride = mapping.stride() as usize;
            let out = mapping.buffer_mut();
            // P010 keeps its samples in the high bits. `filled` repeats them
            // in the low ones: Mesa's conversion reads all 16 bits as the
            // whole range, a thousandth low of what ten bits mean without.
            let mut put = |row: u32, sample: u32, value: u8| {
                let at = row as usize * stride + (sample * bytes + bytes - 1) as usize;
                out[at] = value;
                if bytes == 2 {
                    out[at - 1] = if filled { value >> 2 } else { 0 };
                }
            };
            for y in 0..H {
                for x in 0..W {
                    let [luma, cb, cr] = color(x, y);
                    put(y, x, luma);
                    if x % 2 == 0 && y % 2 == 0 {
                        put(H + y / 2, x, cb);
                        put(H + y / 2, x + 1, cr);
                    }
                }
            }
        })
        .expect("map video");
    let plane = buffer.export().expect("export video");
    let (offset, stride) = (
        plane.offsets().next().unwrap(),
        plane.strides().next().unwrap(),
    );
    let mut builder = Dmabuf::builder(
        (W as i32, H as i32),
        fourcc,
        Modifier::Linear,
        DmabufFlags::empty(),
    );
    for start in [offset, offset + stride * H] {
        let handle = plane.handles().next().unwrap().try_clone_to_owned().unwrap();
        assert!(builder.add_plane(handle, start, stride));
    }
    let video = builder.build().expect("video buffer");
    assert_eq!(video.format().code, fourcc);
    video
}

/// Stages `client` whole over an opaque background, submits it and reads
/// the target: the pixels, how many windows were drawn from their layers and
/// how many clients GLES copied.
fn render_client(
    composer: &super::SceneComposer,
    target: &GbmBuffer,
    client: super::Client,
) -> (Vec<[u8; 4]>, u32, u32) {
    let mut copy = CopyAs {
        image: None,
        calls: 0,
    };
    let mut staged = empty_staged(-1);
    staged.output_from_scene = Matrix3::IDENTITY;
    let mut merge_keys = Vec::new();
    {
        let mut state = super::lock(&composer.state);
        let mut resolved = composer
            .resolved_image(
                &mut state,
                &mut staged,
                &mut merge_keys,
                client,
                true,
                &mut copy,
            )
            .expect("not declined")
            .expect("a client");
        let mut draw = record::texture(
            &record::tests::plain_local(),
            ClipSpan::default(),
            &record::ndc_from_target(W, H),
            &resolved.placement,
            resolved.size,
        )
        .expect("texture draw")
        .with_grade(resolved.grade, &mut staged.grades);
        let (layers, _, _) = resolved
            .layer(&mut draw, &mut staged.draws, &mut staged.grades, None, (W, H))
            .expect("layers");
        let first = staged.draws.len() as u32;
        staged.draws.push(draw);
        staged.steps.push(Step::Draws(Batch {
            image: resolved.image,
            look: Arc::clone(&composer.no_look),
            nearest: false,
            first,
            count: 1,
            content: 0,
            damage_tracked: false,
            layers,
        }));
    }
    let layered = staged.layered as u32;
    let whole = [denial_flutter_engine::sys::FlutterRect {
        left: 0.0,
        top: 0.0,
        right: f64::from(W),
        bottom: f64::from(H),
    }];
    let damage = super::FrameDamage {
        frame: &whole,
        buffer: &whole,
    };
    let submitted = composer
        .submit(&mut staged, 1, damage, None)
        .expect("submit");
    if let Some(done) = submitted.completion {
        assert!(wait_fd(done.as_fd(), 5000), "submission did not complete");
    }
    let pixels = target
        .map(0, 0, W, H, |mapping| {
            let stride = mapping.stride() as usize;
            let bytes = mapping.buffer();
            (0..H as usize)
                .flat_map(|y| (0..W as usize).map(move |x| y * stride + x * 4))
                .map(|at| bytes[at..at + 4].try_into().unwrap())
                .collect()
        })
        .expect("map target");
    (pixels, layered, copy.calls)
}

/// Videos in a native window drawn from its layers sample their decoder's
/// buffers through their conversions and their own HDR grades: SDR, HLG and
/// PQ, under the window's own surface, between two surfaces and beside each
/// other. The pixels are those of the video drawn as a window of its own,
/// nothing is copied, and each stack's second frame, on its specialized
/// pipeline, is the first.
#[test]
#[ignore = "needs a GPU"]
fn video_layers_draw_without_a_copy() {
    use denial_color::color_space::{
        AlphaMode, DescriptionRecord, ImageDescription, RenderIntent, SurfaceColor,
        TransferFunction, tf,
    };
    let (composer, target) = composer_with_target();
    let gbm = GbmDevice::new(DrmDeviceFd::new(smithay::utils::DeviceFd::from(node()))).unwrap();
    let whole = Rect {
        left: 0.0,
        top: 0.0,
        right: W as f32,
        bottom: H as f32,
    };
    let placement = || record::Placement::new(whole, (W, H), None).expect("placement");
    let color = |transfer: Option<u32>, matrix: u32| {
        Some(Arc::new(SurfaceColor {
            description: transfer.map(|transfer| {
                let mut description = ImageDescription::windows_bt2100();
                description.tf = TransferFunction::Named(transfer);
                (
                    DescriptionRecord::new(description, false),
                    RenderIntent::Perceptual,
                )
            }),
            alpha: AlphaMode::PremultipliedElectrical,
            ycbcr: Some((matrix, 2)),
        }))
    };
    let video = |texture_id: i64, fourcc, filled, color| super::SampledClient {
        texture_id,
        generation: 1,
        source: crate::ExternalTextureSource::Dmabuf {
            // Luma and chroma ramps within the limited range.
            dmabuf: video_dmabuf(&gbm, fourcc, filled, |x, y| {
                [(16 + (x + y) / 2) as u8, (64 + y) as u8, (64 + x / 2) as u8]
            }),
            buffer_guard: None,
            revision: 1,
            feedback: None,
            color,
            opaque: false,
        },
    };
    let surface = |texture_id: i64, color: &dyn Fn(u32, u32) -> [u8; 4]| super::SampledClient {
        texture_id,
        generation: 1,
        source: crate::ExternalTextureSource::Shm(shm_frame(1, color)),
    };
    // Each layer covers the window, or only its right half.
    let layer = |sampled: &super::SampledClient, left: f32| super::MergedLayer {
        sampled: super::SampledClient {
            texture_id: sampled.texture_id,
            generation: sampled.generation,
            source: sampled.source.clone(),
        },
        quad: [left, 0.0, W as f32, H as f32],
        uv: [[left / W as f32, 0.0], [1.0, 0.0], [left / W as f32, 1.0]],
        limits: [
            0.5 / W as f32,
            0.5 / H as f32,
            1.0 - 0.5 / W as f32,
            1.0 - 0.5 / H as f32,
        ],
        opacity: 1.0,
        history: Default::default(),
    };
    let window = |layers: Vec<super::MergedLayer>| super::Client::Merged {
        placement: placement(),
        merged: super::MergedClient {
            texture_id: 100,
            app: None,
            size: (W, H),
            layers,
            unseen: Vec::new(),
        },
        look: None,
    };
    let alone = |sampled: &super::SampledClient| {
        let (pixels, layered, copies) = render_client(
            &composer,
            &target,
            super::Client::Image {
                placement: placement(),
                sampled: super::SampledClient {
                    texture_id: sampled.texture_id,
                    generation: sampled.generation,
                    source: sampled.source.clone(),
                },
                look: None,
                unseen: Vec::new(),
            },
        );
        assert_eq!((layered, copies), (0, 0));
        pixels
    };
    // A bar, half of it translucent, over a clear surface.
    let bar = |x: u32, y: u32| match (y < H / 4, x < W / 4) {
        (true, true) => [40, 80, 120, 255],
        (true, false) => [20, 40, 60, 128],
        (false, _) => [0; 4],
    };
    let ui = surface(1, &bar);
    let page = surface(2, &|x, y| pattern(x, y));
    let clear = surface(6, &|_, _| [0; 4]);
    let videos = [
        ("SDR", video(3, Fourcc::Nv12, false, color(None, 2))),
        ("HLG", video(4, Fourcc::P010, true, color(Some(tf::HLG), 6))),
        ("PQ", video(5, Fourcc::P010, true, color(Some(tf::ST2084_PQ), 6))),
    ];
    let references: Vec<_> = videos.iter().map(|(_, video)| alone(video)).collect();
    assert_ne!(references[1], references[2], "the grades differ");

    let blend = |above: [u8; 4], below: [u8; 4]| -> [i32; 4] {
        let clear = 1.0 - f32::from(above[3]) / 255.0;
        std::array::from_fn(|c| {
            (f32::from(above[c]) + f32::from(below[c]) * clear).round() as i32
        })
    };
    let check = |name: &str, layers: &dyn Fn() -> Vec<super::MergedLayer>, below: &dyn Fn(u32, u32) -> [u8; 4]| {
        for pass in ["first", "specialized"] {
            let (pixels, layered, copies) = render_client(&composer, &target, window(layers()));
            let one_draw = layers().len() <= record::DRAW_LAYERS;
            assert_eq!(
                (layered, copies),
                (u32::from(one_draw), 0),
                "{name}, {pass}: layered, copied"
            );
            for row in 0..H {
                for x in 0..W {
                    // Target row y is memory row H - 1 - y.
                    let y = H - 1 - row;
                    let want = blend(bar(x, y), below(x, row));
                    let got = pixels[(row * W + x) as usize];
                    assert!(
                        (0..4).all(|c| (i32::from(got[c]) - want[c]).abs() <= 2),
                        "{name}, {pass}: ({x}, {y}) is {got:?}, not {want:?}"
                    );
                }
            }
            composer.gpu.pipelines().wait_idle();
        }
    };
    let at = |reference: &[[u8; 4]], x: u32, row: u32| reference[(row * W + x) as usize];
    for ((name, video), reference) in videos.iter().zip(&references) {
        check(
            &format!("{name} under the window"),
            &|| vec![layer(video, 0.0), layer(&ui, 0.0)],
            &|x, row| at(reference, x, row),
        );
        check(
            &format!("{name} between two surfaces"),
            &|| vec![layer(&page, 0.0), layer(video, W as f32 / 2.0), layer(&ui, 0.0)],
            &|x, row| match x < W / 2 {
                true => pattern(x, H - 1 - row),
                false => at(reference, x, row),
            },
        );
    }
    // A GPU without a conversion for P010 samples its planes: the same
    // pixels, in one draw. Chroma that jumps between texels shows where it
    // is sampled; without a grade nothing hides a wrong matrix.
    let sharp = |texture_id: i64, filled: bool, matrix: (u32, u32)| super::SampledClient {
        texture_id,
        generation: 1,
        source: crate::ExternalTextureSource::Dmabuf {
            dmabuf: video_dmabuf(&gbm, Fourcc::P010, filled, |x, y| {
                let chroma = |by: u32| (88 + (x / 2 * by + y / 2 * 29) % 80) as u8;
                [(60 + (x * 7 + y * 3) % 120) as u8, chroma(37), chroma(53)]
            }),
            buffer_guard: None,
            revision: 1,
            feedback: None,
            color: Some(Arc::new(SurfaceColor {
                description: None,
                alpha: AlphaMode::PremultipliedElectrical,
                ycbcr: Some(matrix),
            })),
            opaque: false,
        },
    };
    let matrices = [(4, 2), (2, 2), (6, 2), (2, 1)];
    let sharp_references = matrices.map(|matrix| alone(&sharp(9, true, matrix)));
    composer.gpu.0.force_planes.store(true, std::sync::atomic::Ordering::Relaxed);
    let planes = [
        ("HLG planes", video(7, Fourcc::P010, false, color(Some(tf::HLG), 6))),
        ("PQ planes", video(8, Fourcc::P010, false, color(Some(tf::ST2084_PQ), 6))),
    ];
    for ((name, video), reference) in planes.iter().zip(&references[1..]) {
        check(
            &format!("{name} under the window"),
            &|| vec![layer(video, 0.0), layer(&ui, 0.0)],
            &|x, row| at(reference, x, row),
        );
        check(
            &format!("{name} between two surfaces"),
            &|| vec![layer(&page, 0.0), layer(video, W as f32 / 2.0), layer(&ui, 0.0)],
            &|x, row| match x < W / 2 {
                true => pattern(x, H - 1 - row),
                false => at(reference, x, row),
            },
        );
    }
    for (index, (matrix, reference)) in matrices.iter().zip(&sharp_references).enumerate() {
        let video = sharp(10 + index as i64, false, *matrix);
        check(
            &format!("sharp planes, matrix {matrix:?}"),
            &|| vec![layer(&video, 0.0), layer(&ui, 0.0)],
            &|x, row| at(reference, x, row),
        );
    }
    composer.gpu.0.force_planes.store(false, std::sync::atomic::Ordering::Relaxed);
    let [sdr, hlg, pq] = &videos;
    check(
        "three videos",
        &|| {
            vec![
                layer(&sdr.1, 0.0),
                layer(&pq.1, W as f32 / 4.0),
                layer(&hlg.1, W as f32 / 2.0),
                layer(&ui, 0.0),
            ]
        },
        &|x, row| {
            let shown = match x {
                x if x < W / 4 => 0,
                x if x < W / 2 => 2,
                _ => 1,
            };
            at(&references[shown], x, row)
        },
    );
    // Too many layers for one draw: merged, the video still not copied.
    check(
        "SDR in a merged window",
        &|| {
            let mut layers = vec![layer(&page, 0.0), layer(&sdr.1, W as f32 / 2.0)];
            layers.extend((0..3).map(|_| layer(&clear, 0.0)));
            layers.push(layer(&ui, 0.0));
            layers
        },
        &|x, row| match x < W / 2 {
            true => pattern(x, H - 1 - row),
            false => at(&references[0], x, row),
        },
    );
}

/// A rounded translucent glass window with a 1-pixel frame border must fill
/// right up to its inner rounded boundary without a 2-pixel unblurred gap or
/// alpha-threshold dropout on antialiased corner pixels.
#[test]
#[ignore = "needs a GPU"]
fn rounded_window_glass_meets_its_border_without_an_unblurred_gap() {
    let mut rig = rig(2, false);
    // Bright blue backdrop behind the window; dark gray 40%-alpha client.
    fill_with(&mut rig.slices[0].0, |_, _| [20, 60, 240, 255]);
    fill_with(&mut rig.slices[1].0, |_, _| [40, 40, 40, 102]);
    let window_rect = Rect {
        left: 20.0,
        top: 16.0,
        right: 236.0,
        bottom: 112.0,
    };
    let content_rect = Rect {
        left: 21.0,
        top: 17.0,
        right: 235.0,
        bottom: 111.0,
    };
    let style = denial_flutter_engine::scene::WindowStyle {
        bounds: window_rect,
        content_bounds: content_rect,
        material_bounds: None,
        radius: 14.0,
        frame_color: 0xff43464b,
        direct_texture: true,
    };
    let local = record::tests::plain_local();
    let client = Arc::clone(&rig.slices[1].1);
    let placement = record::Placement::new(content_rect, client.size, None).expect("placement");
    let draw = record::window(
        &local,
        ClipSpan::default(),
        &record::ndc_from_target(W, H),
        &style,
        &Matrix3::IDENTITY,
        1.0,
        Some((&placement, client.size)),
    )
    .expect("window draw")
    .with_glass(0);
    // Dark-tinted glass with thick bevel (30px > 13px corner radius) and the
    // default 0.2 alpha threshold (0.4 client alpha * 0.4 inner AA < 0.2).
    let mut material = record::tests::glass_material(
        [
            content_rect.left,
            content_rect.top,
            content_rect.right,
            content_rect.bottom,
        ],
        [[13.0; 2]; 4],
    );
    material.alpha_threshold = 0.2;
    if let Some(glass) = material.glass.as_mut() {
        glass.thickness = 30.0;
        glass.refraction = 0.4;
        glass.tint = 0xff000000;
        glass.tint_strength = 1.0;
        glass.light_intensity = 0.0;
        glass.edge_strength = 0.0;
    }
    let behind = record::window_material(
        &material,
        None,
        &local,
        ClipSpan::default(),
        &Matrix3::IDENTITY,
        rig.target.size,
    )
    .expect("supported window material")
    .expect("visible window material");
    let frost = Arc::new(Frost::new(&rig.gpu, behind.plan).expect("frost"));
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let (draws, steps) = window_glass_scene(&rig, draw, behind.plan, &frost, true, &client, None);
    submit_and_wait(&rig, &mut frame, &draws, &[behind.glass], &steps);

    let at = |x: u32, y: u32| pixel(&rig.target_buffer, x, H - 1 - y);
    // Outside the window: raw bright blue backdrop.
    assert_eq!(at(10, 64), [20, 60, 240, 255], "outside stays raw backdrop");
    // Straight border pixel at x=20, y=64: solid frame border.
    assert_eq!(at(20, 64), [67, 70, 75, 255], "left border pixel is solid");
    // First pixel inside the left border (x=21, y=64) and top border (x=128, y=17):
    // must be covered by the dark glass + client (blue channel <= 50), not raw blue (240).
    let left_in = at(21, 64);
    let top_in = at(128, 17);
    assert!(
        left_in[2] <= 50,
        "first pixel inside left border must not leak raw backdrop: {left_in:?}"
    );
    assert!(
        top_in[2] <= 50,
        "first pixel inside top border must not leak raw backdrop: {top_in:?}"
    );
    // Every pixel inside the rounded top-left corner (border + content) must stay
    // free of unblurred bright-blue leaks along the inner border seam.
    let cx = 34.0_f32;
    let cy = 30.0_f32;
    for y in 16..31 {
        for x in 20..35 {
            let d = ((x as f32 + 0.5 - cx).hypot(y as f32 + 0.5 - cy)) - 13.0;
            if d <= 0.25 {
                let px = at(x, y);
                assert!(
                    px[2] <= 80,
                    "rounded corner pixel ({x},{y}, d={d:.2}) leaked raw backdrop: {px:?}"
                );
            }
        }
    }
}

/// When the glass bevel is wider than the corner radius (e.g. 30px bevel on a
/// 13px rounded corner), refracted pixels must transition smoothly across the
/// corner diagonal without a 45-degree crease or a pinch at the corner center,
/// and narrow square bars must stay continuous across their center line.
#[test]
#[ignore = "needs a GPU"]
fn thick_bevel_rounded_glass_corner_has_no_diagonal_crease_or_center_pinch() {
    let mut rig = rig(1, false);
    // Smooth horizontal/vertical gradient backdrop (distinct R vs B axes) so
    // any sudden normal jump or zero-pinch shows up immediately as a color jump.
    fill_with(&mut rig.slices[0].0, |x, y| {
        [
            ((x * 255) / (W - 1)) as u8,
            40,
            ((y * 255) / (H - 1)) as u8,
            255,
        ]
    });
    let mut material =
        record::tests::glass_material([0.0, 0.0, W as f32, H as f32], [[13.0; 2]; 4]);
    material.sigma = [0.0, 0.0];
    if let Some(glass) = material.glass.as_mut() {
        glass.thickness = 30.0;
        glass.refraction = 0.4;
        glass.bevel_width_scale = 1.0;
        glass.refraction_depth_scale = 1.1;
        glass.tint = 0x00000000;
        glass.tint_strength = 0.0;
        glass.light_intensity = 0.0;
        glass.edge_strength = 0.0;
    }
    let draw = record::material(
        &material,
        &record::tests::plain_local(),
        ClipSpan::default(),
        &Matrix3::IDENTITY,
        rig.target.size,
    )
    .expect("supported material")
    .expect("visible material");
    let frost = Arc::new(Frost::new(&rig.gpu, draw.plan).expect("frost"));
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let (draws, steps) = steps_with(&rig, &draw, &frost, true);
    submit_and_wait(&rig, &mut frame, &draws, &[draw.glass], &steps);

    let at = |x: u32, y: u32| pixel(&rig.target_buffer, x, H - 1 - y);
    let max_diff = |a: [u8; 4], b: [u8; 4]| {
        a[0].abs_diff(b[0])
            .max(a[1].abs_diff(b[1]))
            .max(a[2].abs_diff(b[2]))
    };
    // Check anti-diagonal across the old corner-center singularity (13, 13)
    // and deeper inside the corner core (18, 18).
    for (cx, cy) in [(13_i32, 13_i32), (18_i32, 18_i32)] {
        for i in -5..5 {
            let p0 = at((cx + i) as u32, (cy - i) as u32);
            let p1 = at((cx + i + 1) as u32, (cy - i - 1) as u32);
            let jump = max_diff(p0, p1);
            assert!(
                jump <= 12,
                "diagonal crease near ({cx},{cy}) at step {i}: {p0:?} -> {p1:?} (jump {jump})"
            );
        }
    }
    // Check along the main diagonal (8, 8)..(26, 26): no pinch back to unrefracted
    // backdrop at (13, 13).
    for d in 8..26 {
        let p0 = at(d, d);
        let p1 = at(d + 1, d + 1);
        let jump = max_diff(p0, p1);
        assert!(
            jump <= 12,
            "pinch along main diagonal at ({d},{d}): {p0:?} -> {p1:?} (jump {jump})"
        );
    }

    // Narrow 48px square bar (R = 0, thickness = 24): continuous across y=23/24.
    let mut bar = record::tests::glass_material([0.0, 0.0, W as f32, 48.0], [[0.0; 2]; 4]);
    bar.sigma = [0.0, 0.0];
    if let Some(glass) = bar.glass.as_mut() {
        glass.thickness = 24.0;
        glass.refraction = 0.4;
        glass.bevel_width_scale = 1.0;
        glass.refraction_depth_scale = 1.1;
        glass.tint = 0x00000000;
        glass.tint_strength = 0.0;
        glass.light_intensity = 0.0;
        glass.edge_strength = 0.0;
    }
    let bar_draw = record::material(
        &bar,
        &record::tests::plain_local(),
        ClipSpan::default(),
        &Matrix3::IDENTITY,
        rig.target.size,
    )
    .expect("supported bar")
    .expect("visible bar");
    let bar_frost = Arc::new(Frost::new(&rig.gpu, bar_draw.plan).expect("bar frost"));
    let (bar_draws, bar_steps) = steps_with(&rig, &bar_draw, &bar_frost, true);
    submit_and_wait(&rig, &mut frame, &bar_draws, &[bar_draw.glass], &bar_steps);
    for x in 2..40 {
        let above = at(x, 23);
        let below = at(x, 24);
        let jump = max_diff(above, below);
        assert!(
            jump <= 10,
            "center-line seam on narrow square bar at x={x}: {above:?} -> {below:?} (jump {jump})"
        );
    }
}

/// Folding a matching translucent AA filled RRect (such as a tile or slider
/// track) directly into a thick-bevel `MODE_GLASS`'s `overlay` must match
/// drawing the glass and translucent RRect separately within 1 LSB everywhere,
/// including across the bevel and 1px rounded edge.
#[test]
#[ignore = "needs a GPU"]
fn full_glass_rrect_overlay_fold_matches_unfolded_draw() {
    let mut rig = rig(1, false);
    fill_with(&mut rig.slices[0].0, |x, y| {
        [
            ((x * 3 + y * 2) % 256) as u8,
            ((y * 4 + 40) % 256) as u8,
            ((x * 2 + 120) % 256) as u8,
            255,
        ]
    });
    let tile_rect = [32.0, 16.0, 224.0, 112.0];
    let tile_radii = [[24.0, 24.0]; 4];
    let mut mat = record::tests::glass_material(tile_rect, tile_radii);
    mat.sigma = [8.0, 8.0];
    if let Some(g) = mat.glass.as_mut() {
        g.thickness = 30.0;
        g.bevel_width_scale = 1.0;
        g.refraction = 0.4;
        g.refraction_depth_scale = 1.1;
        g.tint_strength = 0.0;
    }
    let draw = record::material(
        &mat,
        &record::tests::plain_local(),
        ClipSpan::default(),
        &Matrix3::IDENTITY,
        rig.target.size,
    )
    .expect("glass")
    .expect("visible");
    assert!(
        draw.glass.flat_cover(&[], &[], rig.target.size).is_none()
            || draw.glass.opaque_inscribed_rects(&[], &[], rig.target.size)[0].is_some(),
        "thick-bevel rounded tile must provide opaque inscribed rects"
    );
    let frost = Arc::new(Frost::new(&rig.gpu, draw.plan).expect("frost"));
    let overlay_shape = record::Shape::rrect(tile_rect, tile_radii, [0.05, 0.08, 0.12, 0.25], 0.0, true);

    let make = || {
        let mut staged = empty_staged(1);
        let (draws, mut steps) = steps_with(&rig, &draw, &frost, true);
        staged.draws = draws;
        staged.glasses.push(draw.glass);
        staged.outputs.push(draw.output);
        staged.shapes.push(overlay_shape);
        steps.push(Step::Shapes { first: 0, count: 1 });
        staged.steps = steps;
        staged
    };
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let run = |staged: &super::Staged, frame: &mut Frame, serial: u64| {
        let done = frame
            .submit_with_shapes(
                serial,
                &rig.target,
                &staged.draws,
                &staged.glasses,
                &staged.flat_overlays,
                None,
                &staged.clips,
                &staged.edges,
                &staged.shapes,
                &staged.grad_stops,
                &staged.tex_quads,
                &staged.grades,
                staged.direct_ndc,
                &staged.merges,
                &staged.steps,
                &staged.uploads,
                &staged.look_uploads,
                WHOLE,
                0,
                None,
                None,
                None,
                &[],
                None,
            )
            .expect("submit");
        if let Some(done) = done {
            assert!(wait_fd(done.as_fd(), 5000));
        }
        frame.wait_idle();
        read_target(&rig)
    };

    let reference = make();
    let ref_pixels = run(&reference, &mut frame, 1);

    let mut folded = make();
    let mut scratch = super::SubmitScratch::default();
    super::fold_glass_flat_overlays_from_with_scratch(&mut folded, rig.target.size, 0, &mut scratch);
    assert!(folded.glasses[0].has_overlay(), "matching RRect must fold into Glass.overlay");
    assert_eq!(folded.shapes[0].quad, [0.0; 4], "folded RRect draw must be elided");
    let folded_pixels = run(&folded, &mut frame, 2);

    let mut max_diff = 0u8;
    for (a, b) in ref_pixels.iter().zip(folded_pixels.iter()) {
        for c in 0..4 {
            max_diff = max_diff.max(a[c].abs_diff(b[c]));
        }
    }
    assert!(
        max_diff <= 1,
        "full-glass RRect overlay fold differed from unfolded draw by {max_diff} LSB"
    );
}

/// An opaque thick-bevel `MODE_GLASS` tile whose `flat_cover` is `None` still
/// supplies corner-free `opaque_inscribed_rects`, letting `cull_after_frosts`
/// split the underlying draw bit-identically.
#[test]
#[ignore = "needs a GPU"]
fn thick_bevel_glass_culls_covered_draws_bit_identically() {
    let mut rig = rig(1, false);
    fill_with(&mut rig.slices[0].0, |x, y| {
        [
            ((x * 5 + y) % 256) as u8,
            ((y * 3 + 50) % 256) as u8,
            ((x + y * 4) % 256) as u8,
            255,
        ]
    });
    let mut mat = record::tests::glass_material([16.0, 8.0, 240.0, 120.0], [[18.0, 18.0]; 4]);
    mat.sigma = [8.0, 8.0];
    if let Some(g) = mat.glass.as_mut() {
        // Thick bevel wider than half-height so `flat_cover` is None.
        g.thickness = 56.0;
        g.bevel_width_scale = 1.0;
    }
    let draw = record::material(
        &mat,
        &record::tests::plain_local(),
        ClipSpan::default(),
        &Matrix3::IDENTITY,
        rig.target.size,
    )
    .expect("glass")
    .expect("visible");
    assert!(
        draw.glass.flat_cover(&[], &[], rig.target.size).is_none(),
        "test requires thick bevel with no flat_cover"
    );
    let frost = Arc::new(Frost::new(&rig.gpu, draw.plan).expect("frost"));
    let mut frame = Frame::new(&rig.gpu).expect("frame");

    let (draws_init, steps_init) = steps_with(&rig, &draw, &frost, true);
    submit_and_wait(&rig, &mut frame, &draws_init, &[draw.glass], &steps_init);
    let ref_pixels = read_target(&rig);

    let (draws_cached, steps_cached) = steps_with(&rig, &draw, &frost, false);
    let mut staged = empty_staged(1);
    staged.draws = draws_cached;
    staged.glasses.push(draw.glass);
    staged.outputs.push(draw.output);
    staged.steps = steps_cached;
    super::cull_after_frosts(&mut staged, rig.target.size);
    assert!(
        staged.split_draws >= 1,
        "thick-bevel opaque glass must split underlying draw via opaque_inscribed_rects"
    );
    submit_and_wait(&rig, &mut frame, &staged.draws, &staged.glasses, &staged.steps);
    let culled_pixels = read_target(&rig);
    assert_eq!(
        culled_pixels, ref_pixels,
        "thick-bevel glass occlusion culling must match unculled render bit-for-bit"
    );
}

/// `plan_direct_source_frosts_with` peels a uniform translucent dim scrim over
/// an opaque hardware underlay into `Glass`'s frost affine, avoiding a target
/// render pass + copy while matching the target-rendered backdrop within 1 LSB.
#[test]
#[ignore = "needs a GPU"]
fn direct_source_frost_peels_dim_scrim_within_one_lsb() {
    let fd = node();
    let gpu = Gpu::new(fd.as_fd()).expect("Stagecraft device");
    let gbm = GbmDevice::new(DrmDeviceFd::new(smithay::utils::DeviceFd::from(fd))).expect("GBM");
    let mut ul_buf = allocate(&gbm);
    fill_with(&mut ul_buf, |x, y| {
        [
            ((x * 3 + 20) % 256) as u8,
            ((y * 4 + 30) % 256) as u8,
            (((x + y) * 2) % 256) as u8,
            255,
        ]
    });
    let ul_img = gpu
        .import(&ul_buf.export().unwrap(), Usage::Target, None)
        .expect("underlay import");
    let target_buf = allocate(&gbm);
    let target_img = gpu
        .import(&target_buf.export().unwrap(), Usage::Target, None)
        .expect("target import");
    let output_from_scene = Matrix3([1.0, 0.0, 0.0, 0.0, -1.0, H as f32, 0.0, 0.0, 1.0]);
    let direct_ndc = [
        [2.0 / W as f32, 0.0, -1.0, 0.0],
        [0.0, 2.0 / H as f32, -1.0, 0.0],
    ];
    let mut mat = record::tests::glass_material([0.0, 0.0, W as f32, H as f32], [[0.0; 2]; 4]);
    mat.sigma = [12.0, 12.0];
    if let Some(g) = mat.glass.as_mut() {
        g.thickness = 8.0;
    }
    let draw = record::material(
        &mat,
        &record::tests::plain_local(),
        ClipSpan::default(),
        &output_from_scene,
        (W, H),
    )
    .expect("glass")
    .expect("visible");
    let frost_ref = Arc::new(Frost::new(&gpu, draw.plan).expect("frost ref"));
    let frost_opt = Arc::new(Frost::new(&gpu, draw.plan).expect("frost opt"));
    let dim_shape = record::Shape::rect([0.0, 0.0, W as f32, H as f32], [0.0, 0.0, 0.0, 0.2], false);

    let make = |frost: &Arc<Frost>| {
        let mut staged = empty_staged(1);
        staged.output_from_scene = output_from_scene;
        staged.direct_ndc = direct_ndc;
        staged.tex_quads.push(record::TexQuad {
            quad: [0.0, 0.0, W as f32, H as f32],
            uv_rect: [0.0, 0.0, 1.0, 1.0],
            uv_limits: [0.0, 0.0, 1.0, 1.0],
            color: [1.0, 1.0, 1.0, 1.0],
            params: [0.0, 0.0, 0.0, 0.0],
            flags: [record::TEX_MODE_IMAGE, 0, 0, 0],
        });
        staged.steps.push(Step::TexQuads {
            image: Arc::clone(&ul_img),
            nearest: false,
            first: 0,
            count: 1,
            content: 1,
        });
        staged.shapes.push(dim_shape);
        staged.steps.push(Step::Shapes { first: 0, count: 1 });
        staged.glasses.push(draw.glass);
        staged.outputs.push(draw.output);
        staged.backdrop_tokens.push(None);
        staged.steps.push(Step::Material(MaterialStep {
            record: 0,
            plan: draw.plan,
            frost: Some(Arc::clone(frost)),
            fresh: true,
            below: 0,
            made: 1,
            window: None,
            frozen: None,
            shared_with_leader: None,
            chain_from: None,
            direct_source: None,
            visible: Vec::new(),
        }));
        staged
    };
    let read_pixels = |buf: &GbmBuffer| -> Vec<[u8; 4]> {
        buf.map(0, 0, W, H, |mapping| {
            let stride = mapping.stride() as usize;
            let bytes = mapping.buffer();
            let mut out = Vec::with_capacity((W * H) as usize);
            for y in 0..H {
                for x in 0..W {
                    let at = y as usize * stride + x as usize * 4;
                    out.push(bytes[at..at + 4].try_into().unwrap());
                }
            }
            out
        })
        .expect("map target")
    };
    let mut frame = Frame::new(&gpu).expect("frame");
    let run = |staged: &super::Staged, frame: &mut Frame, serial: u64| {
        let done = frame
            .submit_with_shapes(
                serial,
                &target_img,
                &staged.draws,
                &staged.glasses,
                &staged.flat_overlays,
                None,
                &staged.clips,
                &staged.edges,
                &staged.shapes,
                &staged.grad_stops,
                &staged.tex_quads,
                &staged.grades,
                staged.direct_ndc,
                &staged.merges,
                &staged.steps,
                &staged.uploads,
                &staged.look_uploads,
                WHOLE,
                0,
                None,
                None,
                None,
                &[],
                None,
            )
            .expect("submit");
        if let Some(done) = done {
            assert!(wait_fd(done.as_fd(), 5000));
        }
        frame.wait_idle();
        read_pixels(&target_buf)
    };

    let reference = make(&frost_ref);
    let ref_pixels = run(&reference, &mut frame, 1);

    let mut direct = make(&frost_opt);
    super::plan_direct_source_frosts_from(&mut direct, (W, H), Some((1, &ul_img)));
    assert!(
        matches!(direct.steps.last(), Some(Step::Material(m)) if m.direct_source.is_some()),
        "glass over opaque underlay + dim scrim must use DirectFrostSource"
    );
    let direct_pixels = run(&direct, &mut frame, 2);

    let mut max_diff = 0u8;
    for (a, b) in ref_pixels.iter().zip(direct_pixels.iter()) {
        for c in 0..4 {
            max_diff = max_diff.max(a[c].abs_diff(b[c]));
        }
    }
    assert!(
        max_diff <= 1,
        "direct-source frost peeling dim scrim differed from target backdrop by {max_diff} LSB"
    );
}

/// `Program::ShapeLinear` and `Program::ShapeLinearClipped` render 2-stop
/// clamped linear-gradient RRects bit-identically (within 1 LSB) to the general
/// `Program::Shape` shader across normal, inset-stop, and step-stop gradients.
#[test]
#[ignore = "needs a GPU"]
fn shape_linear_fast_paths_match_general_shape_within_one_lsb() {
    let fd = node();
    let gpu = Gpu::new(fd.as_fd()).expect("Stagecraft device");
    let gbm = GbmDevice::new(DrmDeviceFd::new(smithay::utils::DeviceFd::from(fd))).expect("GBM");
    let target_buf = allocate(&gbm);
    let target_img = gpu
        .import(&target_buf.export().unwrap(), Usage::Target, None)
        .expect("target import");
    let direct_ndc = [
        [2.0 / W as f32, 0.0, -1.0, 0.0],
        [0.0, 2.0 / H as f32, -1.0, 0.0],
    ];
    let read_pixels = |buf: &GbmBuffer| -> Vec<[u8; 4]> {
        buf.map(0, 0, W, H, |mapping| {
            let stride = mapping.stride() as usize;
            let bytes = mapping.buffer();
            let mut out = Vec::with_capacity((W * H) as usize);
            for y in 0..H {
                for x in 0..W {
                    let at = y as usize * stride + x as usize * 4;
                    out.push(bytes[at..at + 4].try_into().unwrap());
                }
            }
            out
        })
        .expect("map target")
    };
    let mut frame = Frame::new(&gpu).expect("frame");
    let render_case = |frame: &mut Frame,
                       serial: u64,
                       stops: &[(f32, [f32; 4])],
                       clipped: bool,
                       aa: bool| {
        let mut grad_stops = Vec::new();
        let (first, count) = record::push_grad_stops(stops.iter().copied(), &mut grad_stops);
        let rect = [8.0, 6.0, (W - 8) as f32, (H - 6) as f32];
        let radii = [[14.0, 14.0]; 4];
        let mut sh = record::Shape::rrect(rect, radii, [1.0, 1.0, 1.0, 0.85], 0.0, aa)
            .with_linear_gradient([rect[0], rect[1]], [rect[0], rect[3]], 0, 0.85, first, count);
        let mut clips = Vec::new();
        if clipped {
            let cspan = record::intern_clip_records(
                &[record::ClipRecord::rrect(rect, [14.0; 4], [14.0; 4])],
                ClipSpan::default(),
                &mut clips,
            );
            sh = sh.with_clips(cspan);
        }
        let steps = [Step::Shapes { first: 0, count: 1 }];
        let done = frame
            .submit_with_shapes(
                serial,
                &target_img,
                &[],
                &[],
                &[],
                None,
                &clips,
                &[],
                &[sh],
                &grad_stops,
                &[],
                &[],
                direct_ndc,
                &[],
                &steps,
                &[],
                &[],
                WHOLE,
                0,
                None,
                None,
                None,
                &[],
                None,
            )
            .expect("submit");
        if let Some(done) = done {
            assert!(wait_fd(done.as_fd(), 5000));
        }
        frame.wait_idle();
        read_pixels(&target_buf)
    };

    let c0 = [0.08, 0.10, 0.14, 0.42];
    let c1 = [0.22, 0.30, 0.46, 0.68];
    let mid = [
        0.5 * (c0[0] + c1[0]),
        0.5 * (c0[1] + c1[1]),
        0.5 * (c0[2] + c1[2]),
        0.5 * (c0[3] + c1[3]),
    ];
    let cases: [(&str, &[(f32, [f32; 4])], &[(f32, [f32; 4])], bool, bool); 4] = [
        (
            "unclipped_aa",
            &[(0.0, c0), (1.0, c1)],
            &[(0.0, c0), (0.5, mid), (1.0, c1)],
            false,
            true,
        ),
        (
            "clipped_non_aa_card",
            &[(0.0, c0), (1.0, c1)],
            &[(0.0, c0), (0.5, mid), (1.0, c1)],
            true,
            false,
        ),
        (
            "inset_stops",
            &[(0.2, c0), (0.8, c1)],
            &[(0.2, c0), (0.5, mid), (0.8, c1)],
            true,
            true,
        ),
        (
            "step_stops",
            &[(0.5, c0), (0.5, c1)],
            &[(0.5, c0), (0.5, c1), (0.5, c1)],
            false,
            true,
        ),
    ];
    let mut serial = 1u64;
    for (name, fast_stops, ref_stops, clipped, aa) in cases {
        let fast = render_case(&mut frame, serial, fast_stops, clipped, aa);
        serial += 1;
        let reference = render_case(&mut frame, serial, ref_stops, clipped, aa);
        serial += 1;
        let mut max_diff = 0u8;
        for (a, b) in fast.iter().zip(reference.iter()) {
            for c in 0..4 {
                max_diff = max_diff.max(a[c].abs_diff(b[c]));
            }
        }
        assert!(
            max_diff <= 1,
            "ShapeLinear case {name} differed from general Program::Shape by {max_diff} LSB"
        );
    }
}

/// Specialized `Program::Glass` bevel (`FEATURE_WIDE_BEVEL`,
/// `FEATURE_SQUARE_BEVEL`), `FEATURE_FROST_AFFINE`, and color/rim fast paths
/// must match the general color-enabled `Program::Glass` shader within 1 LSB.
#[test]
#[ignore = "needs a GPU"]
fn specialized_glass_bevel_and_rim_paths_match_general_within_one_lsb() {
    let fd = node();
    let gpu = Gpu::new(fd.as_fd()).expect("Stagecraft device");
    let gbm = GbmDevice::new(DrmDeviceFd::new(smithay::utils::DeviceFd::from(fd))).expect("GBM");
    let mut bg_buf = allocate(&gbm);
    fill_with(&mut bg_buf, |x, y| {
        [
            ((x * 5 + 17) % 256) as u8,
            ((y * 7 + 43) % 256) as u8,
            (((x + y) * 3 + 91) % 256) as u8,
            255,
        ]
    });
    let bg_img = gpu
        .import(&bg_buf.export().unwrap(), Usage::Target, None)
        .expect("bg import");
    let target_buf = allocate(&gbm);
    let target_img = gpu
        .import(&target_buf.export().unwrap(), Usage::Target, None)
        .expect("target import");
    let output_from_scene = Matrix3([1.0, 0.0, 0.0, 0.0, -1.0, H as f32, 0.0, 0.0, 1.0]);
    let direct_ndc = [
        [2.0 / W as f32, 0.0, -1.0, 0.0],
        [0.0, 2.0 / H as f32, -1.0, 0.0],
    ];
    let read_pixels = |buf: &GbmBuffer| -> Vec<[u8; 4]> {
        buf.map(0, 0, W, H, |mapping| {
            let stride = mapping.stride() as usize;
            let bytes = mapping.buffer();
            let mut out = Vec::with_capacity((W * H) as usize);
            for y in 0..H {
                for x in 0..W {
                    let at = y as usize * stride + x as usize * 4;
                    out.push(bytes[at..at + 4].try_into().unwrap());
                }
            }
            out
        })
        .expect("map target")
    };
    let mut frame = Frame::new(&gpu).expect("frame");
    let render_glass = |frame: &mut Frame,
                        serial: u64,
                        radii: [[f32; 2]; 4],
                        thickness: f32,
                        force_general_color: bool,
                        frost_scale: f32| {
        let mut mat = record::tests::glass_material(
            [6.0, 6.0, (W - 6) as f32, (H - 6) as f32],
            radii,
        );
        mat.sigma = [8.0, 8.0];
        if let Some(g) = mat.glass.as_mut() {
            g.thickness = thickness;
            g.refraction = 1.5;
            g.light_angle = 0.7;
            g.light_intensity = 0.85;
            g.edge_strength = 0.9;
            g.rim_width = 12.0;
            g.rim_falloff = 1.0;
            g.opposite_light_strength = 0.4;
            g.tint = 0x0000_0000;
            g.tint_strength = 0.0;
            if force_general_color {
                // Non-zero tint_strength below the shader's 0.0001 threshold
                // enables FEATURE_COLOR so the general branch executes while
                // keeping the exact same math.
                g.tint_strength = 0.00005;
                g.tint = 0xffff_ffff;
            }
        }
        let mut draw = record::material(
            &mat,
            &record::tests::plain_local(),
            ClipSpan::default(),
            &output_from_scene,
            (W, H),
        )
        .expect("glass")
        .expect("visible");
        if (frost_scale - 1.0).abs() > 1e-6 {
            draw.glass.set_frost_affine(frost_scale, [0.02, 0.01, 0.03]);
        }
        let frost = Arc::new(Frost::new(&gpu, draw.plan).expect("frost"));
        let tq = record::TexQuad {
            quad: [0.0, 0.0, W as f32, H as f32],
            uv_rect: [0.0, 0.0, 1.0, 1.0],
            uv_limits: [0.0, 0.0, 1.0, 1.0],
            color: [1.0, 1.0, 1.0, 1.0],
            params: [0.0, 0.0, 0.0, 0.0],
            flags: [record::TEX_MODE_IMAGE, 0, 0, 0],
        };
        let steps = [
            Step::TexQuads {
                image: Arc::clone(&bg_img),
                nearest: false,
                first: 0,
                count: 1,
                content: 1,
            },
            Step::Material(MaterialStep {
                record: 0,
                plan: draw.plan,
                frost: Some(frost),
                fresh: true,
                below: 0,
                made: serial,
                window: None,
                frozen: None,
                shared_with_leader: None,
                chain_from: None,
                direct_source: None,
                visible: Vec::new(),
            }),
        ];
        let done = frame
            .submit_with_shapes(
                serial,
                &target_img,
                &[],
                &[draw.glass],
                &[],
                None,
                &[],
                &[],
                &[],
                &[],
                &[tq],
                &[],
                direct_ndc,
                &[],
                &steps,
                &[],
                &[],
                WHOLE,
                0,
                None,
                None,
                None,
                &[],
                None,
            )
            .expect("submit");
        if let Some(done) = done {
            assert!(wait_fd(done.as_fd(), 5000));
        }
        frame.wait_idle();
        read_pixels(&target_buf)
    };

    let cases: [(&str, [[f32; 2]; 4], f32, f32); 4] = [
        ("pill_simple_bevel", [[24.0, 24.0]; 4], 12.0, 1.0),
        ("card_wide_bevel", [[14.0, 14.0]; 4], 22.0, 1.0),
        (
            "sheet_square_bevel",
            [[0.0, 0.0], [0.0, 0.0], [16.0, 16.0], [16.0, 16.0]],
            22.0,
            1.0,
        ),
        ("card_wide_bevel_affine", [[14.0, 14.0]; 4], 22.0, 0.8),
    ];
    let mut serial = 1u64;
    for (name, radii, thickness, frost_scale) in cases {
        let specialized = render_glass(&mut frame, serial, radii, thickness, false, frost_scale);
        serial += 1;
        let general = render_glass(&mut frame, serial, radii, thickness, true, frost_scale);
        serial += 1;
        let mut max_diff = 0u8;
        for (a, b) in specialized.iter().zip(general.iter()) {
            for c in 0..4 {
                max_diff = max_diff.max(a[c].abs_diff(b[c]));
            }
        }
        assert!(
            max_diff <= 1,
            "specialized Glass case {name} differed from general path by {max_diff} LSB"
        );
    }
}

/// End-to-end Vulkan test of hardware underlay retained scene capture, replay,
/// partial-damage overlay swapchain rotation, zero-Vulkan `kept` fast path,
/// and fallback invalidation when underlay state or plane eligibility changes.
#[test]
#[ignore = "needs a GPU"]
fn hardware_underlay_retained_replay_bakes_replays_and_invalidates() {
    use crate::plane_candidates::{self, Cover, Observed, PlaneBuffer};
    use crate::{
        Backing, Client, Decline, ExternalTextureSource, FrameDamage, Placement, ReplayOutcome,
        Resolve, SampledClient, SceneComposer, ShmTextureFrame, Staged, SubmitOutcome,
        TrackedClientKind, TrackedClientSpec,
    };

    let view_id = 0x554E_4447_5055_i64;
    let client_tex_id = 777_i64;
    let whole = [0, 0, W as i32, H as i32];
    let size = (W, H);
    let device = DrmDeviceFd::new(smithay::utils::DeviceFd::from(node()));
    let composer =
        SceneComposer::new(device, &[Modifier::Linear], &[]).expect("Stagecraft composer");
    let gbm = GbmDevice::new(DrmDeviceFd::new(smithay::utils::DeviceFd::from(node()))).unwrap();

    let target1 = allocate(&gbm);
    let target2 = allocate(&gbm);
    let overlay1 = allocate(&gbm);
    let overlay2 = allocate(&gbm);
    let underlay_buf = allocate(&gbm);

    composer.add_target(1, &target1.export().unwrap());
    composer.add_target(2, &target2.export().unwrap());
    assert!(composer.add_overlay(1, &overlay1.export().unwrap()));
    assert!(composer.add_overlay(2, &overlay2.export().unwrap()));
    let underlay_dmabuf = underlay_buf.export().unwrap();
    assert!(composer.add_underlay(view_id, &underlay_dmabuf));

    plane_candidates::transparent(view_id, true);
    plane_candidates::allow_overlay(view_id, true);
    plane_candidates::set_max_overlay_planes(view_id, 1);
    plane_candidates::set_underlay(view_id, Some(underlay_dmabuf.clone()));

    let read_px = |buf: &GbmBuffer, x: u32, y_top_down: u32| -> [u8; 4] {
        buf.map(0, 0, W, H, |mapping| {
            let stride = mapping.stride() as usize;
            let at = y_top_down as usize * stride + x as usize * 4;
            mapping.buffer()[at..at + 4].try_into().unwrap()
        })
        .expect("map buffer")
    };

    let make_shm_frame = |rgba: [u8; 4], generation: u64| -> ShmTextureFrame {
        let mut pixels = Vec::with_capacity((64 * 64 * 4) as usize);
        for _ in 0..(64 * 64) {
            pixels.extend_from_slice(&rgba);
        }
        ShmTextureFrame::new_owned(64, 64, generation, pixels).expect("shm frame")
    };

    let make_sampled = |frame: &ShmTextureFrame, generation: u64| -> SampledClient {
        SampledClient {
            texture_id: client_tex_id,
            generation,
            source: ExternalTextureSource::Shm(frame.clone()),
        }
    };

    // Coordinate setup matching Stagecraft's bottom-up target convention:
    // scene y=0 at top maps to target y=H; client sits at [32..96, 24..88].
    let output_from_scene = Matrix3([1.0, 0.0, 0.0, 0.0, -1.0, H as f32, 0.0, 0.0, 1.0]);
    let ndc_from_target = record::ndc_from_target(W, H);
    let ndc_from_scene = ndc_from_target.then(&output_from_scene);
    let [direct_ndc0, direct_ndc1, _] = record::rows(&ndc_from_scene);
    let direct_ndc = [direct_ndc0, direct_ndc1];

    let client_bounds = Rect {
        left: 32.0,
        top: 24.0,
        right: 96.0,
        bottom: 88.0,
    };
    let client_placement = Placement::new(client_bounds, (64, 64), None).expect("placement");
    let client_local = EntryLocal {
        scene_from_local: Matrix3::IDENTITY,
        opacity: 1.0,
        clips: 0..0,
        sampling: Sampling::Nearest,
        freeze: false,
    };
    let client_draw = record::texture(
        &client_local,
        ClipSpan::default(),
        &ndc_from_scene,
        &client_placement,
        (64, 64),
    )
    .expect("client draw");
    let client_target_bounds = client_draw.bounds(size);

    let wallpaper_color = [0.2f32, 0.4, 0.8, 1.0];
    let wallpaper_shape = record::Shape::rect([0.0, 0.0, W as f32, H as f32], wallpaper_color, false);

    // Frame 1: red client over blue wallpaper.
    let frame1 = make_shm_frame([240, 20, 30, 255], 1);
    let img1 = {
        let mut state = crate::lock(&composer.state);
        let mut uploads = Vec::new();
        composer
            .shm_image(&mut state.uploads, 1, &mut uploads, client_tex_id, &frame1)
            .expect("shm image")
    };
    let mut staged = Staged::default();
    staged.view_id = view_id;
    staged.scene_revision = 1;
    staged.output_from_scene = output_from_scene;
    staged.direct_ndc = direct_ndc;
    staged.shapes.push(wallpaper_shape);
    staged.draws.push(client_draw);
    let client1 = Client::Image {
        look: None,
        placement: client_placement,
        sampled: make_sampled(&frame1, 1),
        unseen: Vec::new(),
    };
    let content1 = client1.content();
    staged.steps.push(Step::Shapes { first: 0, count: 1 });
    staged.steps.push(Step::Draws(Batch {
        image: Arc::clone(&img1),
        look: Arc::clone(&composer.no_look),
        nearest: true,
        first: 0,
        count: 1,
        content: content1,
        damage_tracked: true,
        layers: None,
    }));
    staged.uploads.push(Upload {
        image: Arc::clone(&img1),
        frame: frame1.clone(),
        fresh: true,
    });
    staged.shown_textures.push(client_tex_id);
    let sampled1 = make_sampled(&frame1, 1);
    let backing1 = Backing::of(&sampled1.source);
    staged.clients.push(sampled1);
    staged.tracked_clients.push(TrackedClientSpec {
        scene_texture_id: client_tex_id,
        bounds: client_bounds,
        scene_from_texture: Matrix3::IDENTITY,
        target_bounds: client_target_bounds,
        draw_index: 0,
        size: (64, 64),
        placement: client_placement,
        grade: record::ClientGrade::None,
        look: None,
        unseen_textures: Vec::new(),
        kind: TrackedClientKind::Single {
            sampled_texture_id: client_tex_id,
            image_ptr: Arc::as_ptr(&img1) as usize,
            opaque: false,
            ycbcr: false,
            generation: 1,
            backing: backing1,
        },
    });

    // Establish an accepted, settled underlay arrangement in `plane_candidates`.
    let underlay_key = 0x0047_5055_0001u64;
    let underlay_plane = PlaneBuffer {
        dmabuf: underlay_dmabuf.clone(),
        guard: None,
        source: [0.0, 0.0, W as f32, H as f32],
        target: whole,
        ycbcr: None,
    };
    let observed = Observed {
        cover: Cover::Buffer {
            buffer: underlay_plane,
            above: 1,
            overlay: Some(whole),
            overlay_extra: None,
            strip: None,
            cover_layer: None,
            cover_over_material: false,
            underlay: Some((1, underlay_key)),
            glass: 0,
            reads: [0; 4],
            cursor: false,
            held: false,
        },
        videos: Vec::new(),
    };
    let ov_key1 = plane_candidates::overlay_key_from_step(&staged, 1, whole, size);
    let direct1 =
        plane_candidates::publish_settled_underlay_for_test(view_id, observed, ov_key1, size)
            .expect("settled accepted underlay returns Direct");
    assert_eq!(direct1.underlay, Some((1, underlay_key)));
    staged.direct = Some(direct1);

    let whole_scene = [denial_flutter_engine::sys::FlutterRect {
        left: 0.0,
        top: 0.0,
        right: f64::from(W),
        bottom: f64::from(H),
    }];
    let SubmitOutcome::Submitted(sub1) = composer
        .submit_or_skip(
            &mut staged,
            1,
            FrameDamage {
                frame: &whole_scene,
                buffer: &whole_scene,
            },
            true,
            |_| Ok(None),
        )
        .expect("frame 1 underlay submit")
    else {
        panic!("must_present submit must return Submitted");
    };
    assert!(
        staged.direct.as_ref().is_some_and(|d| d.underlay_baked),
        "first underlay frame must report underlay_baked=true"
    );
    if let Some(done) = sub1.completion {
        assert!(wait_fd(done.as_fd(), 5000), "frame 1 did not complete");
    }
    composer.reap_vulkan();

    // Verify Frame 1 baked the wallpaper into `underlay_buf` and drew red client into `overlay1`.
    let wp_px = read_px(&underlay_buf, 8, 8);
    assert!(wp_px[0].abs_diff(51) <= 2 && wp_px[1].abs_diff(102) <= 2 && wp_px[2].abs_diff(204) <= 2);
    assert_eq!(read_px(&overlay1, 8, 8), [0, 0, 0, 0]);
    assert_eq!(read_px(&overlay1, 64, 56), [240, 20, 30, 255]);

    // Retained underlay scene must now be active and replayable.
    assert_eq!(
        composer.retained_debug_status(view_id, &[client_tex_id]),
        "sc_ok"
    );
    assert!(composer.has_retained_for_textures(view_id, &[client_tex_id]));

    struct TestResolver {
        client_tex_id: i64,
        placement: Placement,
        frame: ShmTextureFrame,
        generation: u64,
    }
    impl Resolve for TestResolver {
        fn client(&mut self, texture_id: i64, _bounds: Rect) -> Result<Client, Decline> {
            assert_eq!(texture_id, self.client_tex_id);
            Ok(Client::Image {
                look: None,
                placement: self.placement,
                sampled: SampledClient {
                    texture_id: self.client_tex_id,
                    generation: self.generation,
                    source: ExternalTextureSource::Shm(self.frame.clone()),
                },
                unseen: Vec::new(),
            })
        }
        fn copy(&mut self, _sampled: &SampledClient) -> Result<Option<Arc<Image>>, Decline> {
            Err("no GLES copy in replay")
        }
    }

    // Frame 2: zero-Flutter replay on `fb 2` with a green client.
    let mut resolver = TestResolver {
        client_tex_id,
        placement: client_placement,
        frame: make_shm_frame([20, 230, 40, 255], 2),
        generation: 2,
    };
    let ReplayOutcome::Submitted {
        submitted: sub2,
        direct: direct2,
        frame_damage: fd2,
        ..
    } = composer
        .replay_retained(view_id, 2, &whole_scene, true, &mut resolver, |w, _| w)
        .expect("frame 2 replay")
    else {
        panic!("expected Submitted on frame 2 replay");
    };
    let direct2 = direct2.expect("replayed underlay returns Direct");
    assert_eq!(direct2.underlay, Some((1, underlay_key)));
    assert!(!direct2.kept);
    assert!(!direct2.underlay_baked);
    assert!(!fd2.is_empty());
    if let Some(done) = sub2.completion {
        assert!(wait_fd(done.as_fd(), 5000), "frame 2 did not complete");
    }
    composer.reap_vulkan();
    assert_eq!(read_px(&underlay_buf, 8, 8), wp_px);
    assert_eq!(read_px(&overlay2, 8, 8), [0, 0, 0, 0]);
    assert_eq!(read_px(&overlay2, 64, 56), [20, 230, 40, 255]);

    // Frame 3: partial-damage replay back onto `fb 1` (already initialized for this epoch) with blue client.
    resolver.frame = make_shm_frame([30, 50, 245, 255], 3);
    resolver.generation = 3;
    let ReplayOutcome::Submitted {
        submitted: sub3,
        direct: direct3,
        ..
    } = composer
        .replay_retained(view_id, 1, &fd2, true, &mut resolver, |w, _| w)
        .expect("frame 3 partial-damage replay")
    else {
        panic!("expected Submitted on frame 3 replay");
    };
    let direct3 = direct3.expect("frame 3 direct");
    assert_eq!(direct3.underlay, Some((1, underlay_key)));
    assert!(!direct3.kept);
    assert!(!direct3.underlay_baked);
    if let Some(done) = sub3.completion {
        assert!(wait_fd(done.as_fd(), 5000), "frame 3 did not complete");
    }
    composer.reap_vulkan();
    assert_eq!(read_px(&overlay1, 8, 8), [0, 0, 0, 0]);
    assert_eq!(read_px(&overlay1, 64, 56), [30, 50, 245, 255]);

    // Frame 4: identical client content hits the zero-Vulkan `kept` underlay fast path.
    let ReplayOutcome::Submitted {
        submitted: sub4,
        direct: direct4,
        ..
    } = composer
        .replay_retained(view_id, 2, &[], true, &mut resolver, |w, _| w)
        .expect("frame 4 kept replay")
    else {
        panic!("expected Submitted on frame 4 kept replay");
    };
    assert!(
        sub4.completion.is_none(),
        "kept underlay replay must skip Vulkan submission"
    );
    let direct4 = direct4.expect("frame 4 direct");
    assert_eq!(direct4.underlay, Some((1, underlay_key)));
    assert!(direct4.kept);

    // Frame 5: updating client after `kept` cleanly redraws `overlay1` (yellow).
    resolver.frame = make_shm_frame([240, 220, 20, 255], 4);
    resolver.generation = 4;
    let ReplayOutcome::Submitted {
        submitted: sub5,
        direct: direct5,
        ..
    } = composer
        .replay_retained(view_id, 1, &[], true, &mut resolver, |w, _| w)
        .expect("frame 5 post-kept replay")
    else {
        panic!("expected Submitted on frame 5 replay");
    };
    assert!(!direct5.expect("frame 5 direct").kept);
    if let Some(done) = sub5.completion {
        assert!(wait_fd(done.as_fd(), 5000), "frame 5 did not complete");
    }
    composer.reap_vulkan();
    assert_eq!(read_px(&overlay1, 8, 8), [0, 0, 0, 0]);
    assert_eq!(read_px(&overlay1, 64, 56), [240, 220, 20, 255]);

    // Invalidation 1: mismatched `underlay_baked` key forces fallback.
    let saved_baked = {
        let mut state = crate::lock(&composer.state);
        state.underlay_baked.insert(view_id, (underlay_key ^ 1, 99))
    };
    assert!(!composer.has_retained_for_textures(view_id, &[client_tex_id]));
    assert_eq!(
        composer.retained_debug_status(view_id, &[client_tex_id]),
        "sc_underlay_stale"
    );
    assert!(matches!(
        composer.replay_retained(view_id, 2, &[], true, &mut resolver, |w, _| w),
        Ok(ReplayOutcome::Fallback)
    ));
    if let Some(baked) = saved_baked {
        crate::lock(&composer.state)
            .underlay_baked
            .insert(view_id, baked);
    }
    assert!(composer.has_retained_for_textures(view_id, &[client_tex_id]));

    // Invalidation 2: mismatched `underlay_active_epoch` split_step forces fallback.
    let saved_epoch = {
        let mut state = crate::lock(&composer.state);
        state.underlay_active_epoch.insert(view_id, (2, underlay_key, 1))
    };
    assert!(!composer.has_retained_for_textures(view_id, &[client_tex_id]));
    assert_eq!(
        composer.retained_debug_status(view_id, &[client_tex_id]),
        "sc_underlay_stale"
    );
    if let Some(epoch) = saved_epoch {
        crate::lock(&composer.state)
            .underlay_active_epoch
            .insert(view_id, epoch);
    }
    assert!(composer.has_retained_for_textures(view_id, &[client_tex_id]));

    // Invalidation 3: disabling overlay planes forces fallback (`sc_direct_stale`).
    plane_candidates::allow_overlay(view_id, false);
    assert!(!composer.has_retained_for_textures(view_id, &[client_tex_id]));
    assert_eq!(
        composer.retained_debug_status(view_id, &[client_tex_id]),
        "sc_direct_stale"
    );
    assert!(matches!(
        composer.replay_retained(view_id, 2, &[], true, &mut resolver, |w, _| w),
        Ok(ReplayOutcome::Fallback)
    ));
    plane_candidates::allow_overlay(view_id, true);
    assert!(composer.has_retained_for_textures(view_id, &[client_tex_id]));

    // Invalidation 4: clearing underlay in `plane_candidates` forces fallback.
    plane_candidates::clear_underlay(view_id);
    assert!(!composer.has_retained_for_textures(view_id, &[client_tex_id]));
    assert!(matches!(
        composer.replay_retained(view_id, 2, &[], true, &mut resolver, |w, _| w),
        Ok(ReplayOutcome::Fallback)
    ));
    plane_candidates::set_underlay(view_id, Some(underlay_dmabuf));
    assert!(composer.has_retained_for_textures(view_id, &[client_tex_id]));

    // Invalidation 5: `clear_underlay` on composer drops retained scene and underlay state.
    composer.clear_underlay(view_id);
    assert!(!composer.has_retained_for_textures(view_id, &[client_tex_id]));
    assert!(matches!(
        composer.replay_retained(view_id, 2, &[], true, &mut resolver, |w, _| w),
        Ok(ReplayOutcome::Fallback)
    ));
}

#[test]
#[ignore = "needs a GPU"]
fn gpu_direct_tex_quad_orthogonal_rotations() {
    let fd = node();
    let gpu = Gpu::new(fd.as_fd()).expect("Stagecraft device");
    let gbm = GbmDevice::new(DrmDeviceFd::new(smithay::utils::DeviceFd::from(fd))).expect("GBM");
    // 4-quadrant source texture (W x H, Y-down in GBM linear memory; ABGR/BGRA
    // matches `fill_with` and `read_pixels` directly):
    //   TL = red, TR = green, BL = blue, BR = yellow.
    let mut src_buf = allocate(&gbm);
    fill_with(&mut src_buf, |x, y| match (x >= W / 2, y >= H / 2) {
        (false, false) => [255, 0, 0, 255],
        (true, false) => [0, 255, 0, 255],
        (false, true) => [0, 0, 255, 255],
        (true, true) => [255, 255, 0, 255],
    });
    let src_img = gpu
        .import(&src_buf.export().unwrap(), Usage::Target, None)
        .expect("import src");
    let target_buf = allocate(&gbm);
    let target_img = gpu
        .import(&target_buf.export().unwrap(), Usage::Target, None)
        .expect("import target");
    let mut frame = Frame::new(&gpu).expect("frame");
    let direct_ndc = [
        [2.0 / W as f32, 0.0, -1.0, 0.0],
        [0.0, 2.0 / H as f32, -1.0, 0.0],
    ];
    let wf = W as f32;
    let hf = H as f32;
    let dst = [0.0, 0.0, wf, hf];
    let sample_quadrants = |buf: &GbmBuffer| -> [[u8; 4]; 4] {
        buf.map(0, 0, W, H, |mapping| {
            let stride = mapping.stride() as usize;
            let bytes = mapping.buffer();
            let at = |x: u32, y: u32| -> [u8; 4] {
                let off = y as usize * stride + x as usize * 4;
                bytes[off..off + 4].try_into().unwrap()
            };
            [
                at(W / 4, H / 4),
                at(3 * W / 4, H / 4),
                at(W / 4, 3 * H / 4),
                at(3 * W / 4, 3 * H / 4),
            ]
        })
        .expect("map target")
    };

    // Expected (TL, TR, BL, BR) colors in scene Y-down coordinates for each rotation:
    //   0 deg:   TL=R, TR=G, BL=B, BR=Y
    //   90 CCW:  local TR->TL(G), BR->TR(Y), TL->BL(R), BL->BR(B)
    //   180 deg: local BR->TL(Y), BL->TR(B), TR->BL(G), TL->BR(R)
    //   270 CCW: local BL->TL(B), TL->TR(R), BR->BL(Y), TR->BR(G)
    let cases: [(&str, [f32; 4], bool, [[u8; 4]; 4]); 4] = [
        (
            "rot0",
            [0.0, 0.0, wf, hf],
            false,
            [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255], [255, 255, 0, 255]],
        ),
        (
            "rot90_ccw",
            [wf, 0.0, 0.0, hf],
            true,
            [[0, 255, 0, 255], [255, 255, 0, 255], [255, 0, 0, 255], [0, 0, 255, 255]],
        ),
        (
            "rot180",
            [wf, hf, 0.0, 0.0],
            false,
            [[255, 255, 0, 255], [0, 0, 255, 255], [0, 255, 0, 255], [255, 0, 0, 255]],
        ),
        (
            "rot270_ccw",
            [0.0, hf, wf, 0.0],
            true,
            [[0, 0, 255, 255], [255, 0, 0, 255], [255, 255, 0, 255], [0, 255, 0, 255]],
        ),
    ];

    for (idx, (label, src_rect, swap_uv, expected)) in cases.iter().enumerate() {
        let serial = (idx + 1) as u64;
        let tq = record::TexQuad::image(dst, *src_rect, (W, H), 1.0, true)
            .with_opaque(true)
            .with_swap_uv(*swap_uv);
        let steps = [Step::TexQuads {
            image: Arc::clone(&src_img),
            nearest: true,
            first: 0,
            count: 1,
            content: serial,
        }];
        let done = frame
            .submit_with_shapes(
                serial,
                &target_img,
                &[],
                &[],
                &[],
                None,
                &[],
                &[],
                &[],
                &[],
                &[tq],
                &[],
                direct_ndc,
                &[],
                &steps,
                &[],
                &[],
                WHOLE,
                0,
                None,
                None,
                None,
                &[],
                None,
            )
            .expect("submit");
        if let Some(done) = done {
            assert!(wait_fd(done.as_fd(), 5000));
        }
        frame.wait_idle();
        let got = sample_quadrants(&target_buf);
        assert_eq!(got, *expected, "{label} quadrants mismatch");
    }

    // Also verify the general `DirectTex` (clipped, non-fast-path) shader path
    // with `TEX_FLAG_SWAP_UV` so `direct_tex.frag` masks `flags.x & 3u`.
    let clip = record::ClipRecord::rrect(dst, [2.0, 2.0, 2.0, 2.0], [2.0, 2.0, 2.0, 2.0]);
    let tq_clipped = record::TexQuad::image(dst, [wf, 0.0, 0.0, hf], (W, H), 1.0, true)
        .with_swap_uv(true)
        .with_clips(ClipSpan { first: 0, count: 1 });
    let steps = [Step::TexQuads {
        image: Arc::clone(&src_img),
        nearest: true,
        first: 0,
        count: 1,
        content: 99,
    }];
    let done = frame
        .submit_with_shapes(
            99,
            &target_img,
            &[],
            &[],
            &[],
            None,
            &[clip],
            &[],
            &[],
            &[],
            &[tq_clipped],
            &[],
            direct_ndc,
            &[],
            &steps,
            &[],
            &[],
            WHOLE,
            0,
            None,
            None,
            None,
            &[],
            None,
        )
        .expect("submit clipped");
    if let Some(done) = done {
        assert!(wait_fd(done.as_fd(), 5000));
    }
    frame.wait_idle();
    assert_eq!(
        sample_quadrants(&target_buf),
        [[0, 255, 0, 255], [255, 255, 0, 255], [255, 0, 0, 255], [0, 0, 255, 255]],
        "clipped rot90_ccw quadrants mismatch"
    );
}

/// Verifies on a real Vulkan GPU that quarter-turn rotated `MODE_GLASS`
/// split (`GlassFlat` interior + hollow `Program::Glass` bevel rim) produces
/// pixel-identical output to unsplit `Program::Glass`, and that static
/// `damage_tracked` client draws below a material do not trigger frost
/// rebuilds when unrelated full-screen frame damage arrives from animations
/// above the material.
#[test]
#[ignore = "needs a GPU"]
fn gpu_rotated_glass_flat_split_and_static_tracked_client_reuse() {
    let mut rig = rig(1, false);
    fill_with(&mut rig.slices[0].0, |x, y| {
        if ((x / 8) + (y / 8)) % 2 == 0 {
            [210, 80, 140, 255]
        } else {
            [50, 160, 230, 255]
        }
    });
    let size = rig.target.size;
    // Quarter-turn CCW output: scene [0..H, 0..W] -> target [0..W, 0..H].
    let output_from_scene = Matrix3([
        0.0, 1.0, 0.0, //
        -1.0, 0.0, H as f32, //
        0.0, 0.0, 1.0,
    ]);
    let mat_spec = record::tests::glass_material(
        [12.0, 16.0, H as f32 - 12.0, W as f32 - 16.0],
        [[14.0, 14.0], [8.0, 8.0], [20.0, 20.0], [0.0, 0.0]],
    );
    let draw_split = record::material(
        &mat_spec,
        &record::tests::plain_local(),
        ClipSpan::default(),
        &output_from_scene,
        size,
    )
    .expect("supported rotated glass")
    .expect("visible rotated glass");
    assert!(
        draw_split.glass.flat_interior_rect(&[]).is_some(),
        "rotated glass must expose flat interior for GlassFlat split"
    );

    let frost = Arc::new(Frost::new(&rig.gpu, draw_split.plan).expect("frost"));
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let (draws_split, steps_split) = steps_with(&rig, &draw_split, &frost, true);
    submit_with_clips(
        &rig,
        &mut frame,
        1,
        &draws_split,
        &[draw_split.glass],
        &[],
        &[],
        &steps_split,
        WHOLE,
    );
    let split_px = read_target(&rig);

    // Full-screen 4-edge path clip in scene space ([0..H, 0..W]) which maps
    // through `output_from_scene` to the entire target [0..W, 0..H].
    let (sw, sh) = (H as f32, W as f32);
    let path_clip = record::ClipRecord::path_clip_fill([0.0, 0.0, sw, sh], 0, 4, false);
    let edges = [
        [0.0, 0.0, sw, 0.0],
        [sw, 0.0, sw, sh],
        [sw, sh, 0.0, sh],
        [0.0, sh, 0.0, 0.0],
    ];
    let draw_ref = record::material(
        &mat_spec,
        &record::tests::plain_local(),
        ClipSpan { first: 0, count: 1 },
        &output_from_scene,
        size,
    )
    .expect("supported ref rotated glass")
    .expect("visible ref rotated glass");
    assert!(
        draw_ref.glass.flat_interior_rect(&[path_clip]).is_none(),
        "reference glass must take unsplit Program::Glass path"
    );
    let (draws_ref, steps_ref) = steps_with(&rig, &draw_ref, &frost, false);
    submit_with_clips(
        &rig,
        &mut frame,
        2,
        &draws_ref,
        &[draw_ref.glass],
        &[path_clip],
        &edges,
        &steps_ref,
        WHOLE,
    );
    let ref_px = read_target(&rig);
    let max_diff = split_px
        .iter()
        .zip(ref_px.iter())
        .map(|(a, b)| (0..4).map(|c| a[c].abs_diff(b[c])).max().unwrap_or(0))
        .max()
        .unwrap_or(0);
    assert!(
        max_diff <= 1,
        "rotated GlassFlat split must match unsplit Program::Glass (max channel diff={max_diff})"
    );

    // Part 2: static damage_tracked client below a material must NOT invalidate
    // the cached frost when full-screen frame damage comes from UI above it,
    // while an actual new client buffer (content change) + overlapping damage
    // must invalidate it.
    let ndc = record::ndc_from_target(W, H);
    let full = [0.0, 0.0, f64::from(W), f64::from(H)];
    let bg_draw = record::slice_blit(
        &SliceBlit {
            source: full,
            destination: full,
        },
        rig.slices[0].1.size,
        false,
        &ndc,
    );
    let build_tracked = |client_content: u64| {
        let mut s = super::Staged::default();
        s.view_id = 77;
        s.output_from_scene = output_from_scene;
        s.draws.push(bg_draw);
        s.glasses.push(draw_split.glass);
        s.outputs.push(WHOLE);
        s.backdrop_tokens.push(None);
        s.engine_tokens.push(None);
        s.backdrop_groups.push(None);
        s.steps.push(Step::Draws(Batch {
            image: Arc::clone(&rig.slices[0].1),
            look: Arc::clone(&rig.no_look),
            nearest: false,
            first: 0,
            count: 1,
            content: client_content,
            damage_tracked: true,
            layers: None,
        }));
        s.steps.push(Step::Material(MaterialStep {
            record: 0,
            plan: draw_split.plan,
            frost: None,
            fresh: false,
            frozen: None,
            below: 0,
            made: 0,
            window: None,
            visible: Vec::new(),
            shared_with_leader: None,
            direct_source: None,
            chain_from: None,
        }));
        s
    };
    let mut state = super::State::default();
    let store_cache = |state: &mut super::State, staged: &super::Staged| {
        if let Some(Step::Material(m)) = staged.steps.last() {
            let meta = staged.frost_meta[0].as_ref().unwrap();
            state.frosts.insert(
                (staged.view_id, super::FrostKey::Record(0)),
                super::CachedFrost {
                    frost: Arc::clone(m.frost.as_ref().unwrap()),
                    plan: m.plan,
                    backdrop_token: None,
                    engine_token: None,
                    below: m.below,
                    below_snapshot: meta.below_snapshot.clone(),
                    tracked_hash: meta.tracked_hash,
                    dim: meta.dim,
                    glass_hash: meta.glass_hash,
                    chained_key: meta.chained_key,
                    made: m.made,
                    stale: false,
                    idle_frames: 0,
                },
            );
        }
    };
    let mut s1 = build_tracked(100);
    super::SceneComposer::resolve_frosts(&state, &rig.gpu, &mut s1, size, 0, &[WHOLE])
        .expect("resolve 1");
    assert!(matches!(&s1.steps[1], Step::Material(m) if m.fresh));
    store_cache(&mut state, &s1);
    state.serial += 1;

    // Frame 2: full-screen damage from UI above the material, but tracked
    // client buffer content is STILL 100 -> must reuse frost (fresh == false)!
    let mut s2 = build_tracked(100);
    super::SceneComposer::resolve_frosts(&state, &rig.gpu, &mut s2, size, 0, &[WHOLE])
        .expect("resolve 2");
    assert!(
        matches!(&s2.steps[1], Step::Material(m) if !m.fresh),
        "static tracked client must not invalidate frost on unrelated frame damage"
    );
    store_cache(&mut state, &s2);
    state.serial += 1;

    // Frame 3: tracked client commits a new buffer (content = 101) AND damage
    // touches the region -> must rebuild frost (fresh == true)!
    let mut s3 = build_tracked(101);
    super::SceneComposer::resolve_frosts(&state, &rig.gpu, &mut s3, size, 0, &[WHOLE])
        .expect("resolve 3");
    assert!(
        matches!(&s3.steps[1], Step::Material(m) if m.fresh),
        "changed tracked client buffer with overlapping damage must rebuild frost"
    );
}

/// Quarter-turn rotated (`transform=90` and `transform=270`) opaque `TexQuad`
/// must qualify for `DirectFrostSource` (`swap_axes = true`) and match the
/// target-composed reference across both fused (`sigma = 8`) and staged
/// downsampled (`sigma = 30`, exercising `frost_downsample` /
/// `frost_downsample_subgroup`) compute frost paths.
#[test]
#[ignore = "needs a GPU"]
fn gpu_rotated_direct_source_frost_matches_composed() {
    let mut rig = rig(1, false);
    fill_with(&mut rig.slices[0].0, |x, y| {
        // Strongly asymmetric 2D color field so any axis swap or flip
        // produces a large pixel diff.
        let r = ((x * 255) / W) as u8;
        let g = ((y * 255) / H) as u8;
        let b = (((x + y * 2) * 3) & 0xff) as u8;
        [r, g, b, 255]
    });
    let size = rig.target.size;
    let scene_full = [0.0, 0.0, H as f32, W as f32];
    let bg_quad =
        record::TexQuad::image(scene_full, scene_full, rig.slices[0].1.size, 1.0, false)
            .with_opaque(true);
    let mut frame = Frame::new(&rig.gpu).expect("frame");
    let mut serial = 1u64;

    let rotations = [
        (
            "ccw90",
            Matrix3([0.0, 1.0, 0.0, -1.0, 0.0, H as f32, 0.0, 0.0, 1.0]),
        ),
        (
            "cw90",
            Matrix3([0.0, -1.0, W as f32, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0]),
        ),
    ];

    for (rot_name, output_from_scene) in rotations {
        let [d0, d1, _] = record::rows(&record::ndc_from_target(W, H).then(&output_from_scene));
        let direct_ndc = [d0, d1];
        for sigma in [8.0f32, 30.0f32] {
            let mut mat = record::tests::glass_material(
                [12.0, 16.0, H as f32 - 12.0, W as f32 - 16.0],
                [[14.0, 14.0]; 4],
            );
            mat.sigma = [sigma, sigma];
            let glass_draw = record::material(
                &mat,
                &record::tests::plain_local(),
                ClipSpan::default(),
                &output_from_scene,
                size,
            )
            .expect("rotated glass")
            .expect("rotated glass visible");

            let build = |frost: Arc<Frost>| {
                let mut s = super::Staged::default();
                s.output_from_scene = output_from_scene;
                s.tex_quads.push(bg_quad);
                s.glasses.push(glass_draw.glass);
                s.outputs.push(glass_draw.output);
                s.backdrop_tokens.push(None);
                s.engine_tokens.push(None);
                s.backdrop_groups.push(None);
                s.steps.push(Step::TexQuads {
                    image: Arc::clone(&rig.slices[0].1),
                    nearest: false,
                    first: 0,
                    count: 1,
                    content: 42,
                });
                s.steps.push(Step::Material(MaterialStep {
                    record: 0,
                    plan: glass_draw.plan,
                    frost: Some(frost),
                    fresh: true,
                    frozen: None,
                    below: 0,
                    made: 0,
                    window: None,
                    visible: Vec::new(),
                    shared_with_leader: None,
                    direct_source: None,
                    chain_from: None,
                }));
                s
            };

            let frost_ref = Arc::new(Frost::new(&rig.gpu, glass_draw.plan).expect("frost ref"));
            let frost_opt = Arc::new(Frost::new(&rig.gpu, glass_draw.plan).expect("frost opt"));

            let mut submit_tex = |s: &super::Staged| {
                let done = frame
                    .submit_with_shapes(
                        serial,
                        &rig.target,
                        &s.draws,
                        &s.glasses,
                        &[],
                        None,
                        &s.clips,
                        &s.edges,
                        &s.shapes,
                        &[],
                        &s.tex_quads,
                        &[],
                        direct_ndc,
                        &[],
                        &s.steps,
                        &[],
                        &[],
                        WHOLE,
                        0,
                        None,
                        None,
                        None,
                        &[],
                        None,
                    )
                    .expect("submit");
                serial += 1;
                if let Some(done) = done {
                    assert!(wait_fd(done.as_fd(), 5000), "fence timeout");
                }
                let _ = frame.wait_and_take_gpu_us();
            };

            let s_ref = build(frost_ref);
            submit_tex(&s_ref);
            let ref_px = read_target(&rig);

            let mut s_opt = build(frost_opt);
            super::plan_direct_source_frosts(&mut s_opt, size);
            assert!(
                matches!(&s_opt.steps[1], Step::Material(m) if m.direct_source.as_ref().is_some_and(|d| d.swap_axes)),
                "{rot_name} sigma={sigma}: rotated opaque TexQuad must attach swap_axes DirectFrostSource"
            );
            submit_tex(&s_opt);
            let opt_px = read_target(&rig);

            let max_diff = ref_px
                .iter()
                .zip(opt_px.iter())
                .map(|(a, b)| (0..4).map(|c| a[c].abs_diff(b[c])).max().unwrap_or(0))
                .max()
                .unwrap_or(0);
            assert!(
                max_diff <= 1,
                "{rot_name} sigma={sigma}: rotated DirectFrostSource diverged from target-composed reference (max_diff={max_diff})"
            );
        }
    }
}

/// TBDR tiled `DONT_CARE` resume for a rounded `WindowGlass` with a trailing
/// translucent overlay (both `WindowGlassFlatOpaque` and `SliceSimpleOpaque`
/// interior paths) must match unsplit `LOAD` rendering bit-for-bit.
#[test]
#[ignore = "needs a GPU"]
fn window_glass_tiled_dont_care_resume_matches_unsplit() {
    let mut rig = rig(3, false);
    // Asymmetric colorful background behind the window.
    fill_with(&mut rig.slices[0].0, |x, y| {
        if y < H / 2 {
            [215, 65, 95, 255]
        } else if ((x / 8) + (y / 8)) % 2 == 0 {
            [35, 185, 210, 255]
        } else {
            [45, 85, 225, 255]
        }
    });
    // Client surface: translucent with some transparent pixels for case 1,
    // and opaque inside an inner subrect for case 2 (`opaque_surface`).
    fill_with(&mut rig.slices[1].0, |x, y| {
        if (x + y) % 5 == 0 {
            [0, 0, 0, 0]
        } else if (x + y) % 3 == 0 {
            [40, 65, 115, 140]
        } else {
            [175, 195, 220, 215]
        }
    });
    // Trailing translucent overlay spanning both DONT_CARE interior and LOAD borders.
    fill_with(&mut rig.slices[2].0, |x, y| {
        if (12..244).contains(&x) && (6..122).contains(&y) {
            [245, 210, 55, 150]
        } else {
            [0, 0, 0, 0]
        }
    });

    // Window [8, 8, 248, 120] with radius 6: flat interior is ~[16, 16, 240, 112],
    // snapping to 32x16 tiles gives [32, 16, 224, 112] = 192x96 = 18432 px (>= 128*128
    // and >= 50% of 256x128 = 32768 px), triggering `run_tiled_resume`.
    let rect = Rect {
        left: 8.0,
        top: 8.0,
        right: 248.0,
        bottom: 120.0,
    };
    let style = denial_flutter_engine::scene::WindowStyle {
        bounds: rect,
        content_bounds: rect,
        material_bounds: None,
        radius: 6.0,
        frame_color: 0,
        direct_texture: true,
    };
    let local = record::tests::plain_local();
    let client = Arc::clone(&rig.slices[1].1);
    let placement = record::Placement::new(rect, client.size, None).expect("placement");
    let mut material = record::tests::glass_material(
        [rect.left, rect.top, rect.right, rect.bottom],
        [[6.0; 2]; 4],
    );
    material.sigma = [6.0, 6.0];
    material.alpha_threshold = -1.0;
    let behind = record::window_material(
        &material,
        None,
        &local,
        ClipSpan::default(),
        &Matrix3::IDENTITY,
        rig.target.size,
    )
    .expect("supported window material")
    .expect("visible window material");
    let draw_win = record::window(
        &local,
        ClipSpan::default(),
        &record::ndc_from_target(W, H),
        &style,
        &Matrix3::IDENTITY,
        1.0,
        Some((&placement, client.size)),
    )
    .expect("window draw")
    .with_glass(0);
    let frost = Arc::new(Frost::new(&rig.gpu, behind.plan).expect("frost"));
    let mut frame = Frame::new(&rig.gpu).expect("frame");

    // Case 1: translucent client (`WindowGlassFlatOpaque` interior in tiled resume).
    // Case 2: opaque client (`SliceSimpleOpaque` interior in tiled resume).
    for (case_idx, opaque_surface) in [None, Some([rect.left, rect.top, rect.right, rect.bottom])]
        .into_iter()
        .enumerate()
    {
        if opaque_surface.is_some() {
            fill_with(&mut rig.slices[1].0, |x, y| {
                [
                    ((x * 3 + 30) % 256) as u8,
                    ((y * 5 + 40) % 256) as u8,
                    ((x + y * 2) % 256) as u8,
                    255,
                ]
            });
        }
        let (mut draws, mut steps) = window_glass_scene(
            &rig,
            draw_win,
            behind.plan,
            &frost,
            true,
            &client,
            opaque_surface,
        );
        // Append trailing overlay slice over the window.
        let ov_idx = draws.len() as u32;
        let full_f64 = [0.0, 0.0, f64::from(W), f64::from(H)];
        draws.push(record::slice_blit(
            &SliceBlit {
                source: full_f64,
                destination: full_f64,
            },
            rig.slices[2].1.size,
            false,
            &record::ndc_from_target(W, H),
        ));
        steps.push(Step::Draws(Batch {
            image: Arc::clone(&rig.slices[2].1),
            look: Arc::clone(&rig.no_look),
            nearest: true,
            first: ov_idx,
            count: 1,
            content: 0,
            damage_tracked: false,
            layers: None,
        }));

        rig.gpu.set_tbdr_for_test(false);
        submit_with_clips(
            &rig,
            &mut frame,
            (case_idx as u64) * 2 + 1,
            &draws,
            &[behind.glass],
            &[],
            &[],
            &steps,
            WHOLE,
        );
        let ref_px = read_target(&rig);

        rig.gpu.set_tbdr_for_test(true);
        submit_with_clips(
            &rig,
            &mut frame,
            (case_idx as u64) * 2 + 2,
            &draws,
            &[behind.glass],
            &[],
            &[],
            &steps,
            WHOLE,
        );
        let tiled_px = read_target(&rig);
        assert_eq!(
            tiled_px, ref_px,
            "case {case_idx}: WindowGlass tiled DONT_CARE resume must match unsplit LOAD bit-for-bit"
        );
    }
}

/// Zoomed off-viewport opaque `TexQuad` stays on `DirectTexImageOpaque` +
/// `DONT_CARE` without background bleed, and full-screen square `MODE_GLASS`
/// over an inset-strip opaque `KIND_WINDOW` produces zero 1-px rim in
/// `opaque_inscribed_rects`, culls the window cleanly, and matches unculled
/// rendering.
#[test]
#[ignore = "needs a GPU"]
fn zoomed_opaque_tex_quad_and_fullscreen_glass_cull_match_reference() {
    let mut rig = rig(1, false);
    fill_with(&mut rig.slices[0].0, |x, y| {
        [
            ((x * 7 + 13) % 256) as u8,
            ((y * 5 + 29) % 256) as u8,
            (((x + y) * 3) % 256) as u8,
            255,
        ]
    });
    let output_from_scene = Matrix3([1.0, 0.0, 0.0, 0.0, -1.0, H as f32, 0.0, 0.0, 1.0]);
    let direct_ndc = [
        [2.0 / W as f32, 0.0, -1.0, 0.0],
        [0.0, 2.0 / H as f32, -1.0, 0.0],
    ];
    let mut frame = Frame::new(&rig.gpu).expect("frame");

    // Part A: zoomed opaque TexQuad with fractional edges outside [0, W] x [0, H].
    let zoomed_tq = record::TexQuad::image(
        [-6.3, -4.7, W as f32 + 6.3, H as f32 + 4.7],
        [0.0, 0.0, W as f32, H as f32],
        (W, H),
        1.0,
        false,
    )
    .with_opaque(true);
    let blended_tq = zoomed_tq.with_opaque(false); // force DirectTex (non-opaque) reference

    let mut submit_tq = |serial: u64, tq: record::TexQuad| {
        let steps = [Step::TexQuads {
            image: Arc::clone(&rig.slices[0].1),
            nearest: false,
            first: 0,
            count: 1,
            content: 99,
        }];
        let done = frame
            .submit_with_shapes(
                serial,
                &rig.target,
                &[],
                &[],
                &[],
                None,
                &[],
                &[],
                &[],
                &[],
                &[tq],
                &[],
                direct_ndc,
                &[],
                &steps,
                &[],
                &[],
                WHOLE,
                0,
                None,
                None,
                None,
                &[],
                None,
            )
            .expect("submit");
        if let Some(done) = done {
            assert!(wait_fd(done.as_fd(), 5000), "fence timeout");
        }
        let _ = frame.wait_and_take_gpu_us();
    };
    submit_tq(1, blended_tq);
    let ref_zoom = read_target(&rig);
    submit_tq(2, zoomed_tq);
    let opt_zoom = read_target(&rig);
    assert_eq!(
        opt_zoom, ref_zoom,
        "zoomed off-viewport opaque TexQuad must match blended DirectTex bit-for-bit"
    );

    // Part B: full-screen square MODE_GLASS over an inset-strip opaque KIND_WINDOW.
    let full = Rect {
        left: 0.0,
        top: 0.0,
        right: W as f32,
        bottom: H as f32,
    };
    let pres = denial_flutter_engine::ExternalTexturePresentation {
        struct_size: 0,
        width: f64::from(W),
        height: f64::from(H),
        source: [0.0, 0.0, f64::from(W), f64::from(H - 16)],
        destination: [0.0, 16.0, f64::from(W), f64::from(H - 16)],
        background: [0.0, 0.0, f64::from(W), 16.0],
        background_argb: 0,
    };
    let placement = record::Placement::new(full, rig.slices[0].1.size, Some(&pres))
        .expect("inset placement");
    let style = denial_flutter_engine::scene::WindowStyle {
        bounds: full,
        content_bounds: full,
        material_bounds: None,
        radius: 0.0,
        frame_color: 0,
        direct_texture: true,
    };
    let ndc_from_scene = Matrix3([
        2.0 / W as f32,
        0.0,
        -1.0,
        0.0,
        2.0 / H as f32,
        -1.0,
        0.0,
        0.0,
        1.0,
    ]);
    let win_draw = record::window(
        &record::tests::plain_local(),
        ClipSpan::default(),
        &ndc_from_scene,
        &style,
        &Matrix3::IDENTITY,
        1.0,
        Some((&placement, rig.slices[0].1.size)),
    )
    .expect("inset window draw")
    .with_opaque_client(true);
    let full_px = [0, 0, W as i32, H as i32];
    assert!(
        win_draw.opaque_window_covers(true, (W, H), full_px),
        "full-screen inset-strip opaque window must satisfy opaque_window_covers"
    );

    let mut mat = record::tests::glass_material([0.0, 0.0, W as f32, H as f32], [[0.0; 2]; 4]);
    mat.sigma = [10.0, 10.0];
    let glass_draw = record::material(
        &mat,
        &record::tests::plain_local(),
        ClipSpan::default(),
        &output_from_scene,
        (W, H),
    )
    .expect("glass")
    .expect("visible");
    assert_eq!(
        glass_draw.glass.opaque_inscribed_rects(&[], &[], (W, H)),
        [Some(full_px), None],
        "full-screen square MODE_GLASS must cover whole target with zero 1-px rim"
    );

    let frost_ref = Arc::new(Frost::new(&rig.gpu, glass_draw.plan).expect("frost ref"));
    let frost_opt = Arc::new(Frost::new(&rig.gpu, glass_draw.plan).expect("frost opt"));
    let make_staged = |frost: Arc<Frost>| {
        let mut s = super::Staged::default();
        s.output_from_scene = output_from_scene;
        s.draws.push(win_draw);
        s.glasses.push(glass_draw.glass);
        s.outputs.push(glass_draw.output);
        s.backdrop_tokens.push(None);
        s.engine_tokens.push(None);
        s.backdrop_groups.push(None);
        s.steps.push(Step::Draws(Batch {
            image: Arc::clone(&rig.slices[0].1),
            look: Arc::clone(&rig.no_look),
            nearest: false,
            first: 0,
            count: 1,
            content: 0,
            damage_tracked: false,
            layers: None,
        }));
        s.steps.push(Step::Material(MaterialStep {
            record: 0,
            plan: glass_draw.plan,
            frost: Some(frost),
            fresh: true,
            frozen: None,
            below: 0,
            made: 0,
            window: None,
            visible: Vec::new(),
            shared_with_leader: None,
            direct_source: None,
            chain_from: None,
        }));
        s
    };

    let s_ref = make_staged(frost_ref);
    submit_with_clips(
        &rig,
        &mut frame,
        3,
        &s_ref.draws,
        &s_ref.glasses,
        &[],
        &[],
        &s_ref.steps,
        WHOLE,
    );
    let ref_glass = read_target(&rig);

    let mut s_opt = make_staged(frost_opt);
    super::plan_direct_source_frosts(&mut s_opt, (W, H));
    super::cull_after_frosts(&mut s_opt, (W, H));
    assert_eq!(
        s_opt.culled_draws, 1,
        "full-screen square MODE_GLASS with direct_source must cull underlying inset window"
    );
    submit_with_clips(
        &rig,
        &mut frame,
        4,
        &s_opt.draws,
        &s_opt.glasses,
        &[],
        &[],
        &s_opt.steps,
        WHOLE,
    );
    let opt_glass = read_target(&rig);
    let max_diff = ref_glass
        .iter()
        .zip(opt_glass.iter())
        .map(|(a, b)| (0..4).map(|c| a[c].abs_diff(b[c])).max().unwrap_or(0))
        .max()
        .unwrap_or(0);
    assert!(
        max_diff <= 1,
        "culled full-screen square MODE_GLASS + DONT_CARE diverged from reference (max_diff={max_diff})"
    );
}

/// TBDR disjoint-band `LOAD` resume (e.g. a top sliding shade plus a distant
/// bottom gesture pill) must match an unsplit `LOAD` pass bit-for-bit, and
/// `first_overwrites` on an underlay overlay pass (`from_step > 0`) with a
/// full-screen opaque frozen glass must produce exact pixels with `DONT_CARE`.
#[test]
#[ignore = "needs a GPU"]
fn disjoint_resume_bands_and_underlay_overlay_dont_care_match_reference() {
    let mut rig = rig(2, false);
    fill_with(&mut rig.slices[0].0, |x, y| {
        [
            ((x * 3 + 25) % 256) as u8,
            ((y * 5 + 45) % 256) as u8,
            (((x + y) * 2 + 15) % 256) as u8,
            255,
        ]
    });
    fill_with(&mut rig.slices[1].0, |x, y| {
        [
            ((x * 7 + 80) % 256) as u8,
            ((y * 3 + 120) % 256) as u8,
            ((x + y * 4) % 256) as u8,
            255,
        ]
    });
    let output_from_scene = Matrix3([1.0, 0.0, 0.0, 0.0, -1.0, H as f32, 0.0, 0.0, 1.0]);
    let direct_ndc = [
        [2.0 / W as f32, 0.0, -1.0, 0.0],
        [0.0, 2.0 / H as f32, -1.0, 0.0],
    ];
    let mut frame = Frame::new(&rig.gpu).expect("frame");

    // Part A: fresh glass in top 24 rows (scene y in [0, 24]) + shape in same
    // batch at bottom 12 rows (scene y in [H-16, H-4]), leaving >70% empty gap.
    let mut top_mat = record::tests::glass_material([0.0, 0.0, W as f32, 24.0], [[0.0; 2]; 4]);
    top_mat.sigma = [8.0, 8.0];
    let top_glass = record::material(
        &top_mat,
        &record::tests::plain_local(),
        ClipSpan::default(),
        &output_from_scene,
        (W, H),
    )
    .expect("top glass")
    .expect("visible");
    let frost = Arc::new(Frost::new(&rig.gpu, top_glass.plan).expect("frost"));
    let (draws, mut steps) = scene(&rig, 1, false);
    steps.push(material_step(0, top_glass.plan, Some(Arc::clone(&frost)), true, None));
    let shapes = [
        record::Shape::rrect([16.0, 4.0, 80.0, 18.0], [[4.0; 2]; 4], [0.9, 0.9, 0.9, 0.85], 0.0, true),
        record::Shape::rrect(
            [88.0, H as f32 - 14.0, 168.0, H as f32 - 6.0],
            [[4.0; 2]; 4],
            [1.0, 1.0, 1.0, 0.9],
            0.0,
            true,
        ),
    ];
    steps.push(Step::Shapes { first: 0, count: 2 });

    let mut run_part_a = |serial: u64, tbdr: bool| {
        rig.gpu.set_tbdr_for_test(tbdr);
        let done = frame
            .submit_with_shapes(
                serial,
                &rig.target,
                &draws,
                &[top_glass.glass],
                &[],
                None,
                &[],
                &[],
                &shapes,
                &[],
                &[],
                &[],
                direct_ndc,
                &[],
                &steps,
                &[],
                &[],
                WHOLE,
                0,
                None,
                None,
                None,
                &[],
                None,
            )
            .expect("submit");
        if let Some(done) = done {
            assert!(wait_fd(done.as_fd(), 5000), "fence timeout");
        }
        let _ = frame.wait_and_take_gpu_us();
        read_target(&rig)
    };
    let ref_a = run_part_a(1, false);
    let split_a = run_part_a(2, true);
    assert_eq!(
        split_a, ref_a,
        "TBDR disjoint-band LOAD resume must match unsplit LOAD bit-for-bit"
    );

    // Part B: underlay overlay pass (`from_step = 1`) starting with a
    // full-screen opaque frozen glass (`DONT_CARE`) matches `from_step = 0`
    // bit-for-bit with zero bleed from a pre-filled target.
    let mut full_mat =
        record::tests::glass_material([0.0, 0.0, W as f32, H as f32], [[0.0; 2]; 4]);
    full_mat.sigma = [8.0, 8.0];
    let full_glass = record::material(
        &full_mat,
        &record::tests::plain_local(),
        ClipSpan::default(),
        &output_from_scene,
        (W, H),
    )
    .expect("full glass")
    .expect("visible");
    let make_frozen = || {
        Step::Material(MaterialStep {
            record: 0,
            plan: full_glass.plan,
            frost: None,
            fresh: false,
            frozen: Some((Arc::clone(&rig.slices[1].1), 77)),
            below: 0,
            made: 0,
            window: None,
            visible: Vec::new(),
            shared_with_leader: None,
            direct_source: None,
            chain_from: None,
        })
    };
    let dummy_underlay = Step::Shapes { first: 0, count: 1 };
    let overlay_steps = [dummy_underlay, make_frozen()];
    let mut run_part_b = |serial: u64, steps_b: &[Step], split_step: usize| {
        let underlay = (split_step > 0).then(|| device::UnderlayPass {
            image: &rig.slices[0].1,
            split_step,
            bake: false,
        });
        let done = frame
            .submit_with_shapes_and_bands(
                serial,
                &rig.target,
                &[],
                &[full_glass.glass],
                &[],
                None,
                &[],
                &[],
                &[record::Shape::rect(
                    [0.0, 0.0, W as f32, H as f32],
                    [1.0, 0.0, 1.0, 1.0],
                    false,
                )],
                &[],
                &[],
                &[],
                direct_ndc,
                &[],
                steps_b,
                &[],
                &[],
                WHOLE,
                None,
                0,
                None,
                underlay,
                None,
                None,
                &[],
                None,
            )
            .expect("submit");
        if let Some(done) = done {
            assert!(wait_fd(done.as_fd(), 5000), "fence timeout");
        }
        let _ = frame.wait_and_take_gpu_us();
        read_target(&rig)
    };
    let ref_b = run_part_b(3, &[make_frozen()], 0);
    let opt_b = run_part_b(4, &overlay_steps, 1);
    assert_eq!(
        opt_b, ref_b,
        "underlay overlay pass (from_step > 0) with opaque frozen glass DONT_CARE must match reference bit-for-bit"
    );
}
