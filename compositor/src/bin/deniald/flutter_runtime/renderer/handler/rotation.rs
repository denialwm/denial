//! Output rotations on the raster thread. While an output turns, every
//! frame drawn for it gets the frame it showed before the turn (the
//! snapshot) and its own content drawn over it, each turned and faded
//! (rotation_layers.rs), by whichever renderer holds the snapshot: the
//! composer (Stagecraft) or the raster context (GLES).

use super::*;
use rotation_layers::{
    ROTATION_HOLD_FRAMES, RotationLayer, RotationSample, RotationTurn, layer_uv,
};

/// Where a turning output's snapshot is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Snapshot {
    /// Taken on the output's first frame after the turn began.
    Pending,
    /// The composer keeps it.
    Composer,
    /// The raster context keeps it; `copy_from` is the output buffer it is
    /// copied from on the next GLES pass.
    Gles { copy_from: Option<u32> },
}

#[derive(Debug)]
struct ViewRotation {
    turn: RotationTurn,
    snapshot: Snapshot,
    /// Frames drawn under the snapshot alone.
    held: u32,
    /// The platform thread let the layers turn.
    released: bool,
    /// The frame clock (CLOCK_MONOTONIC nanoseconds) of the first frame
    /// that turned.
    started_at: Option<u64>,
    /// The frame after the last turned frame was drawn: the output shows its
    /// frames as they are again.
    finished: bool,
}

/// What a turning output's frame draws over itself.
pub(super) struct RotationFrame {
    snapshot: Snapshot,
    /// `None` on the frame that ends the turn: nothing is drawn over it,
    /// but it repaints whole like every frame of the turn.
    sample: Option<RotationSample>,
}

impl RotationFrame {
    pub(super) fn draws(&self) -> bool {
        self.sample.is_some()
    }
}

/// The raster context's layers of one output.
struct GlLayers {
    size: PixelSize,
    format: u32,
    snapshot: (u32, u32),
    live: Option<(u32, u32)>,
}

struct GlProgram {
    program: u32,
    layers_uniform: i32,
}

#[derive(Default)]
pub(super) struct Rotations {
    views: HashMap<i64, ViewRotation>,
    program: Option<GlProgram>,
    gl_layers: HashMap<i64, GlLayers>,
}

/// How far the outputs that turn have come, for the platform thread.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::flutter_runtime) struct RotationProgress {
    /// An output still shows its snapshot alone.
    pub(in crate::flutter_runtime) holding: bool,
    /// Every output that holds drew its snapshot for long enough.
    pub(in crate::flutter_runtime) held: bool,
    /// Every output turned.
    pub(in crate::flutter_runtime) finished: bool,
}

const ROTATION_VERTEX_SHADER: &[u8] = b"#version 300 es\n\
precision highp float;\n\
void main() {\n\
    vec2 position = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));\n\
    gl_Position = vec4(position * 2.0 - 1.0, 0.0, 1.0);\n\
}\n\0";

/// Stagecraft's `rotation_layers.frag` for the raster context.
const ROTATION_FRAGMENT_SHADER: &[u8] = b"#version 300 es\n\
precision highp float;\n\
uniform sampler2D live_layer;\n\
uniform sampler2D snapshot_layer;\n\
// live u row + opacity, live v row + width, snapshot u row + opacity,\n\
// snapshot v row + height.\n\
uniform vec4 layers[4];\n\
out vec4 color;\n\
float coverage(vec2 uv, vec2 size) {\n\
    vec2 px = uv * size;\n\
    vec2 inside = min(px, size - px);\n\
    return clamp(min(inside.x, inside.y) + 0.5, 0.0, 1.0);\n\
}\n\
void main() {\n\
    vec2 size = vec2(layers[1].w, layers[3].w);\n\
    vec3 at = vec3(gl_FragCoord.xy, 1.0);\n\
    vec2 live = vec2(dot(layers[0].xyz, at), dot(layers[1].xyz, at));\n\
    vec2 snapshot = vec2(dot(layers[2].xyz, at), dot(layers[3].xyz, at));\n\
    vec3 rgb = textureLod(live_layer, live, 0.0).rgb * (layers[0].w * coverage(live, size));\n\
    rgb = mix(rgb, textureLod(snapshot_layer, snapshot, 0.0).rgb,\n\
              layers[2].w * coverage(snapshot, size));\n\
    color = vec4(rgb, 1.0);\n\
}\n\0";

fn layer(layer: RotationLayer, size: PixelSize) -> stagecraft::RotationLayer {
    stagecraft::RotationLayer {
        uv: layer_uv(layer.angle, f64::from(size.width), f64::from(size.height)),
        opacity: layer.opacity as f32,
    }
}

/// `layers` of the fragment shader, as Stagecraft packs its push constants.
fn pack(
    live: stagecraft::RotationLayer,
    snapshot: stagecraft::RotationLayer,
    size: PixelSize,
) -> [[f32; 4]; 4] {
    let [live_u, live_v] = live.uv;
    let [snapshot_u, snapshot_v] = snapshot.uv;
    [
        [live_u[0], live_u[1], live_u[2], live.opacity],
        [live_v[0], live_v[1], live_v[2], size.width as f32],
        [
            snapshot_u[0],
            snapshot_u[1],
            snapshot_u[2],
            snapshot.opacity,
        ],
        [
            snapshot_v[0],
            snapshot_v[1],
            snapshot_v[2],
            size.height as f32,
        ],
    ]
}

/// The live layer's map, `None` while it does not show.
fn live_layer(sample: &RotationSample, size: PixelSize) -> Option<stagecraft::RotationLayer> {
    (sample.new.opacity > 0.0).then(|| layer(sample.new, size))
}

impl FlutterGlHandler {
    /// The outputs `turns` name (render view, quarter turns) begin to turn:
    /// each shows its last frame until `release_output_rotation`. An output
    /// still turning starts over from what it shows now.
    pub(in crate::flutter_runtime) fn begin_output_rotation(&self, turns: &[(i64, i8)]) {
        let mut rotations = lock(&self.rotations);
        for &(view_id, delta) in turns {
            let Some(turn) = RotationTurn::new(delta) else {
                continue;
            };
            rotations.views.insert(
                view_id,
                ViewRotation {
                    turn,
                    snapshot: Snapshot::Pending,
                    held: 0,
                    released: false,
                    started_at: None,
                    finished: false,
                },
            );
        }
        if !rotations.views.is_empty() {
            self.rotating.store(true, Ordering::Release);
        }
    }

    pub(in crate::flutter_runtime) fn output_rotation_progress(&self) -> RotationProgress {
        let rotations = lock(&self.rotations);
        let mut progress = RotationProgress {
            holding: false,
            held: true,
            finished: true,
        };
        for view in rotations.views.values() {
            progress.finished &= view.finished;
            if !view.released && !view.finished {
                progress.holding = true;
                progress.held &= view.held >= ROTATION_HOLD_FRAMES;
            }
        }
        progress
    }

    /// The outputs that hold their snapshot turn from their next frame.
    pub(in crate::flutter_runtime) fn release_output_rotation(&self) {
        for view in lock(&self.rotations).views.values_mut() {
            view.released = true;
        }
    }

    /// Every output shows its frames as they are again. What the turn drew
    /// with goes with the next frame (GLES) or its last draw (composer).
    pub(in crate::flutter_runtime) fn end_output_rotation(&self) {
        let views = std::mem::take(&mut lock(&self.rotations).views);
        for (view_id, view) in views {
            if !view.finished {
                // Its buffers may still hold the turn: every one repaints
                // whole, and the composer repairs from none of them.
                lock(&self.broker).damage_all(view_id);
                self.composer_frame_lost(view_id);
            }
        }
        if let Some(composer) = &self.scene_composer {
            composer.end_rotation(None);
        }
    }

    /// What `view_id`'s frame at `frame_time` (CLOCK_MONOTONIC nanoseconds)
    /// draws over itself while the output turns. Before the frame draws:
    /// it takes the snapshot on the turn's first frame. Raster thread.
    pub(super) fn rotation_frame(&self, view_id: i64, frame_time: u64) -> Option<RotationFrame> {
        let mut rotations = lock(&self.rotations);
        if rotations.views.is_empty() {
            // The turn ended: its GLES layers go while the raster context
            // is bound.
            if rotations.program.is_some() || !rotations.gl_layers.is_empty() {
                if !self.ensure_render_context_current() {
                    return None;
                }
                if let Ok(gl) = self.ensure_gl() {
                    destroy_rotation_gl(gl, &mut rotations);
                }
            }
            self.rotating.store(false, Ordering::Release);
            return None;
        }
        let view = rotations.views.get(&view_id)?;
        if view.finished {
            return None;
        }
        if view.snapshot == Snapshot::Pending {
            // Chosen without the lock: the composer and the targets lock
            // their own state.
            drop(rotations);
            let snapshot = self.take_rotation_snapshot(view_id);
            rotations = lock(&self.rotations);
            let view = rotations.views.get_mut(&view_id)?;
            match snapshot {
                Some(snapshot) => view.snapshot = snapshot,
                None => {
                    // Nothing to turn out: the output shows its new frames
                    // at once.
                    warn!(
                        view_id,
                        "output rotation without a snapshot; showing the new layout"
                    );
                    view.finished = true;
                    return None;
                }
            }
        }
        let view = rotations.views.get_mut(&view_id)?;
        let sample = if view.released {
            let started_at = *view.started_at.get_or_insert(frame_time);
            let elapsed = Duration::from_nanos(frame_time.saturating_sub(started_at));
            let sample = view.turn.sample(elapsed);
            if sample.complete {
                view.finished = true;
                None
            } else {
                Some(sample)
            }
        } else {
            view.held += 1;
            Some(view.turn.held())
        };
        Some(RotationFrame {
            snapshot: view.snapshot,
            sample,
        })
    }

    /// Where `view_id`'s snapshot is kept: the composer when it drew the
    /// view's last frame whole, else the raster context when the last frame
    /// is in a GLES buffer, else nowhere.
    fn take_rotation_snapshot(&self, view_id: i64) -> Option<Snapshot> {
        if self
            .scene_composer
            .as_ref()
            .is_some_and(|composer| composer.keep_rotation_snapshot(view_id))
        {
            return Some(Snapshot::Composer);
        }
        let shown = lock(&self.broker).shown_framebuffer(view_id)?;
        lock(&self.targets)
            .iter()
            .any(|target| target.render_framebuffer == shown && target.gl_backed)
            .then_some(Snapshot::Gles {
                copy_from: Some(shown),
            })
    }

    /// `view_id`'s turn draws nothing more: its frames show as they are.
    fn abandon_rotation(&self, view_id: i64) {
        if let Some(view) = lock(&self.rotations).views.get_mut(&view_id) {
            view.finished = true;
        }
        if let Some(composer) = &self.scene_composer {
            composer.end_rotation(Some(view_id));
        }
    }

    /// Draws the turn into `framebuffer` after its frame. `drawn_by_composer`
    /// says which renderer drew the frame. Returns the completion that
    /// replaces the frame's when the composer drew the turn (`Some`), or
    /// `None` when GLES drew it or nothing was drawn (`gles_drew` says).
    pub(super) fn draw_rotation(
        &self,
        view_id: i64,
        framebuffer: u32,
        size: PixelSize,
        frame: &RotationFrame,
        drawn_by_composer: bool,
        gles_drew: &mut bool,
    ) -> Option<Option<OwnedFd>> {
        let sample = frame.sample.as_ref()?;
        match frame.snapshot {
            Snapshot::Pending => None,
            Snapshot::Composer => {
                let composer = self.scene_composer.as_ref()?;
                // A frame GLES drew: the composer draws over it once GLES did.
                let wait = if drawn_by_composer {
                    None
                } else {
                    match self.rotation_gles_fence() {
                        Some(fence) => Some(fence),
                        None => {
                            self.abandon_rotation(view_id);
                            return None;
                        }
                    }
                };
                match composer.draw_rotation(
                    view_id,
                    framebuffer,
                    live_layer(sample, size),
                    layer(sample.old, size),
                    wait,
                ) {
                    Ok(completion) => {
                        if let Some(completion) = &completion {
                            self.composer_gles_owe(completion);
                        }
                        Some(completion)
                    }
                    Err(error) => {
                        warn!(view_id, %error, "output rotation not drawn; showing the new layout");
                        self.abandon_rotation(view_id);
                        None
                    }
                }
            }
            Snapshot::Gles { copy_from } => {
                match self.draw_rotation_gles(view_id, framebuffer, size, sample, copy_from) {
                    Ok(()) => {
                        *gles_drew = true;
                        if copy_from.is_some()
                            && let Some(view) = lock(&self.rotations).views.get_mut(&view_id)
                        {
                            view.snapshot = Snapshot::Gles { copy_from: None };
                        }
                    }
                    Err(error) => {
                        // What the pass drew is drawn over by nothing: the
                        // frame repaints whole on GLES's fence all the same.
                        *gles_drew = true;
                        warn!(view_id, %error, "output rotation not drawn; showing the new layout");
                        self.abandon_rotation(view_id);
                    }
                }
                None
            }
        }
    }

    /// A fence for the raster context's work so far.
    fn rotation_gles_fence(&self) -> Option<OwnedFd> {
        let context = lock(&self.render_context);
        if !context.is_current() {
            return None;
        }
        let gl = self.ensure_gl().ok()?;
        self.gles_catch_up_on(context.display());
        let fence = EGLFence::create(context.display()).ok()?;
        // SAFETY: the raster context is current.
        unsafe { (gl.flush)() };
        fence.export().ok()
    }

    fn draw_rotation_gles(
        &self,
        view_id: i64,
        framebuffer: u32,
        size: PixelSize,
        sample: &RotationSample,
        copy_from: Option<u32>,
    ) -> Result<(), String> {
        if !self.ensure_render_context_current() {
            return Err("no raster context".into());
        }
        // The layers read what the composer drew.
        self.gles_catch_up();
        let gl = self.ensure_gl().map_err(|error| error.to_string())?;
        let (target, source) = {
            let targets = lock(&self.targets);
            let find = |framebuffer: u32| {
                targets
                    .iter()
                    .find(|target| target.render_framebuffer == framebuffer && target.gl_backed)
                    .copied()
            };
            (
                find(framebuffer).ok_or("output buffer without GLES texture")?,
                copy_from.map(|shown| find(shown).ok_or("snapshot buffer without GLES texture")),
            )
        };
        let source = source.transpose()?;
        if target.size != size || source.is_some_and(|source| source.size != size) {
            return Err("output buffers of another size".into());
        }
        let shader_blit = self
            .ensure_shader_blit()
            .map_err(|error| format!("copy program: {error:#x}"))?;
        let mut rotations = lock(&self.rotations);
        let program = match &rotations.program {
            Some(program) => program.program,
            None => {
                let program = create_rotation_program(gl)?;
                rotations.program.insert(program).program
            }
        };
        let layers_uniform = rotations
            .program
            .as_ref()
            .map_or(-1, |program| program.layers_uniform);
        let live = live_layer(sample, size);
        let layers = match rotations.gl_layers.remove(&view_id) {
            Some(layers) if layers.size == size && layers.format == target.gl_format => layers,
            stale => {
                if let Some(stale) = stale {
                    destroy_gl_layers(gl, stale);
                }
                if source.is_none() {
                    return Err("no snapshot of this shape".into());
                }
                GlLayers {
                    size,
                    format: target.gl_format,
                    snapshot: create_layer(gl, size, target.gl_format)?,
                    live: None,
                }
            }
        };
        let layers = rotations.gl_layers.entry(view_id).or_insert(layers);
        if live.is_some() && layers.live.is_none() {
            layers.live = Some(create_layer(gl, size, target.gl_format)?);
        }
        if let Some(source) = source {
            copy_to_scanout(
                gl,
                source.frame_texture(),
                layers.snapshot.1,
                size,
                shader_blit,
                CopyColor::default(),
                None,
            )
            .map_err(|error| format!("snapshot copy: {error:#x}"))?;
        }
        let live_texture = match (live, layers.live) {
            (Some(_), Some((texture, live_framebuffer))) => {
                copy_to_scanout(
                    gl,
                    target.frame_texture(),
                    live_framebuffer,
                    size,
                    shader_blit,
                    CopyColor::default(),
                    None,
                )
                .map_err(|error| format!("live copy: {error:#x}"))?;
                texture
            }
            _ => layers.snapshot.0,
        };
        let map = pack(live.unwrap_or_default(), layer(sample.old, size), size);
        draw_layers(
            gl,
            program,
            layers_uniform,
            target.render_framebuffer,
            size,
            (live_texture, layers.snapshot.0),
            &map,
        )
        .map_err(|error| format!("rotation draw: {error:#x}"))
    }

    /// The raster context's rotation objects go. Raster context current.
    pub(super) fn destroy_rotation_gl(&self, gl: GlApi) {
        destroy_rotation_gl(gl, &mut lock(&self.rotations));
    }
}

fn destroy_rotation_gl(gl: GlApi, rotations: &mut Rotations) {
    for (_, layers) in rotations.gl_layers.drain() {
        destroy_gl_layers(gl, layers);
    }
    if let Some(program) = rotations.program.take() {
        // SAFETY: the program was made in the current raster context.
        unsafe { (gl.delete_program)(program.program) };
    }
}

fn destroy_gl_layers(gl: GlApi, layers: GlLayers) {
    for (texture, framebuffer) in std::iter::once(layers.snapshot).chain(layers.live) {
        // SAFETY: both were made in the current raster context.
        unsafe {
            (gl.delete_framebuffers)(1, &framebuffer);
            (gl.delete_textures)(1, &texture);
        }
    }
}

/// An output-sized texture in `format` and a framebuffer that draws into it.
fn create_layer(gl: GlApi, size: PixelSize, format: u32) -> Result<(u32, u32), String> {
    let (internal_format, kind) = match format {
        gl::RGBA16F => (gl::RGBA16F, gl::HALF_FLOAT),
        gl::RGB10_A2 => (gl::RGB10_A2, gl::UNSIGNED_INT_2_10_10_10_REV),
        _ => (gl::RGBA8, gl::UNSIGNED_BYTE),
    };
    let mut texture = 0;
    let mut framebuffer = 0;
    // SAFETY: the raster context is current; no pixels are read, and the
    // previous bindings are restored.
    let (error, status) = unsafe {
        let mut previous_texture = 0;
        let mut previous_framebuffer = 0;
        (gl.get_integer_v)(gl::TEXTURE_BINDING_2D, &mut previous_texture);
        (gl.get_integer_v)(gl::DRAW_FRAMEBUFFER_BINDING, &mut previous_framebuffer);
        (gl.gen_textures)(1, &mut texture);
        (gl.bind_texture)(gl::TEXTURE_2D, texture);
        for (name, value) in [
            (gl::TEXTURE_MIN_FILTER, gl::LINEAR),
            (gl::TEXTURE_MAG_FILTER, gl::LINEAR),
            (gl::TEXTURE_WRAP_S, gl::CLAMP_TO_EDGE),
            (gl::TEXTURE_WRAP_T, gl::CLAMP_TO_EDGE),
        ] {
            (gl.tex_parameter_i)(gl::TEXTURE_2D, name, value as i32);
        }
        (gl.tex_image_2d)(
            gl::TEXTURE_2D,
            0,
            internal_format as i32,
            size.width as i32,
            size.height as i32,
            0,
            gl::RGBA,
            kind,
            ptr::null(),
        );
        (gl.gen_framebuffers)(1, &mut framebuffer);
        (gl.bind_framebuffer)(gl::DRAW_FRAMEBUFFER, framebuffer);
        (gl.framebuffer_texture_2d)(
            gl::DRAW_FRAMEBUFFER,
            gl::COLOR_ATTACHMENT0,
            gl::TEXTURE_2D,
            texture,
            0,
        );
        let status = (gl.check_framebuffer_status)(gl::DRAW_FRAMEBUFFER);
        let error = (gl.get_error)();
        (gl.bind_framebuffer)(gl::DRAW_FRAMEBUFFER, previous_framebuffer as u32);
        (gl.bind_texture)(gl::TEXTURE_2D, previous_texture as u32);
        (error, status)
    };
    if texture == 0
        || framebuffer == 0
        || error != gl::NO_ERROR
        || status != gl::FRAMEBUFFER_COMPLETE
    {
        destroy_gl_layers(
            gl,
            GlLayers {
                size,
                format,
                snapshot: (texture, framebuffer),
                live: None,
            },
        );
        return Err(format!(
            "rotation layer: error {error:#x}, framebuffer status {status:#x}"
        ));
    }
    Ok((texture, framebuffer))
}

fn compile(gl: GlApi, kind: u32, source: &[u8]) -> Result<u32, String> {
    // SAFETY: the raster context is current and `source` is NUL-terminated.
    unsafe {
        let shader = (gl.create_shader)(kind);
        if shader == 0 {
            return Err("could not make a rotation shader".into());
        }
        let source = source.as_ptr().cast::<c_char>();
        (gl.shader_source)(shader, 1, &source, ptr::null());
        (gl.compile_shader)(shader);
        let mut compiled = 0;
        (gl.get_shader_iv)(shader, gl::COMPILE_STATUS, &mut compiled);
        if compiled == 0 {
            let mut log = [0u8; 1024];
            let mut written = 0;
            (gl.get_shader_info_log)(
                shader,
                log.len() as i32,
                &mut written,
                log.as_mut_ptr().cast(),
            );
            (gl.delete_shader)(shader);
            let written = usize::try_from(written).unwrap_or(0).min(log.len());
            return Err(format!(
                "rotation shader: {}",
                String::from_utf8_lossy(&log[..written])
            ));
        }
        Ok(shader)
    }
}

fn create_rotation_program(gl: GlApi) -> Result<GlProgram, String> {
    let vertex = compile(gl, gl::VERTEX_SHADER, ROTATION_VERTEX_SHADER)?;
    let fragment = match compile(gl, gl::FRAGMENT_SHADER, ROTATION_FRAGMENT_SHADER) {
        Ok(fragment) => fragment,
        Err(error) => {
            // SAFETY: made in the current context above.
            unsafe { (gl.delete_shader)(vertex) };
            return Err(error);
        }
    };
    // SAFETY: the raster context is current; both shaders are live until
    // deleted after the link, and the caller's program is restored.
    unsafe {
        let program = (gl.create_program)();
        if program != 0 {
            (gl.attach_shader)(program, vertex);
            (gl.attach_shader)(program, fragment);
            (gl.link_program)(program);
        }
        (gl.delete_shader)(vertex);
        (gl.delete_shader)(fragment);
        if program == 0 {
            return Err("could not make the rotation program".into());
        }
        let mut linked = 0;
        (gl.get_program_iv)(program, gl::LINK_STATUS, &mut linked);
        let live = (gl.get_uniform_location)(program, c"live_layer".as_ptr());
        let snapshot = (gl.get_uniform_location)(program, c"snapshot_layer".as_ptr());
        let layers = (gl.get_uniform_location)(program, c"layers".as_ptr());
        if linked == 0 || live < 0 || snapshot < 0 || layers < 0 {
            (gl.delete_program)(program);
            return Err("could not link the rotation program".into());
        }
        let mut previous_program = 0;
        (gl.get_integer_v)(gl::CURRENT_PROGRAM, &mut previous_program);
        (gl.use_program)(program);
        (gl.uniform_1i)(live, 0);
        (gl.uniform_1i)(snapshot, 1);
        (gl.use_program)(previous_program as u32);
        Ok(GlProgram {
            program,
            layers_uniform: layers,
        })
    }
}

/// One draw over all of `framebuffer`: the layers over black, no blending.
/// Every GLES state it touches is put back: Skia shares the context.
fn draw_layers(
    gl: GlApi,
    program: u32,
    layers_uniform: i32,
    framebuffer: u32,
    size: PixelSize,
    (live, snapshot): (u32, u32),
    map: &[[f32; 4]; 4],
) -> Result<(), u32> {
    const CAPABILITIES: [u32; 5] = [
        gl::BLEND,
        gl::CULL_FACE,
        gl::DEPTH_TEST,
        gl::SCISSOR_TEST,
        gl::STENCIL_TEST,
    ];
    // SAFETY: the raster context is current and every object is live in it;
    // the saved values come from the same context.
    unsafe {
        for _ in 0..8 {
            if (gl.get_error)() == gl::NO_ERROR {
                break;
            }
        }
        let mut previous_framebuffer = 0;
        let mut previous_program = 0;
        let mut previous_active_texture = 0;
        let mut previous_textures = [0; 2];
        let mut previous_viewport = [0; 4];
        let mut previous_color_mask = [gl::FALSE; 4];
        (gl.get_integer_v)(gl::DRAW_FRAMEBUFFER_BINDING, &mut previous_framebuffer);
        (gl.get_integer_v)(gl::CURRENT_PROGRAM, &mut previous_program);
        (gl.get_integer_v)(gl::ACTIVE_TEXTURE, &mut previous_active_texture);
        (gl.get_integer_v)(gl::VIEWPORT, previous_viewport.as_mut_ptr());
        (gl.get_boolean_v)(gl::COLOR_WRITEMASK, previous_color_mask.as_mut_ptr());
        let previous_capabilities =
            CAPABILITIES.map(|capability| (gl.is_enabled)(capability) == gl::TRUE);
        for (unit, previous) in previous_textures.iter_mut().enumerate() {
            (gl.active_texture)(gl::TEXTURE0 + unit as u32);
            (gl.get_integer_v)(gl::TEXTURE_BINDING_2D, previous);
        }

        (gl.bind_framebuffer)(gl::DRAW_FRAMEBUFFER, framebuffer);
        (gl.viewport)(0, 0, size.width as i32, size.height as i32);
        for capability in CAPABILITIES {
            (gl.disable)(capability);
        }
        (gl.color_mask)(gl::TRUE, gl::TRUE, gl::TRUE, gl::TRUE);
        (gl.use_program)(program);
        (gl.uniform_4fv)(layers_uniform, 4, map.as_ptr().cast());
        (gl.active_texture)(gl::TEXTURE0);
        (gl.bind_texture)(gl::TEXTURE_2D, live);
        (gl.active_texture)(gl::TEXTURE1);
        (gl.bind_texture)(gl::TEXTURE_2D, snapshot);
        (gl.draw_arrays)(gl::TRIANGLES, 0, 3);
        let error = (gl.get_error)();

        for (unit, previous) in previous_textures.into_iter().enumerate() {
            (gl.active_texture)(gl::TEXTURE0 + unit as u32);
            (gl.bind_texture)(gl::TEXTURE_2D, previous as u32);
        }
        (gl.active_texture)(previous_active_texture as u32);
        (gl.use_program)(previous_program as u32);
        (gl.bind_framebuffer)(gl::DRAW_FRAMEBUFFER, previous_framebuffer as u32);
        (gl.viewport)(
            previous_viewport[0],
            previous_viewport[1],
            previous_viewport[2],
            previous_viewport[3],
        );
        (gl.color_mask)(
            previous_color_mask[0],
            previous_color_mask[1],
            previous_color_mask[2],
            previous_color_mask[3],
        );
        for (enabled, capability) in previous_capabilities.into_iter().zip(CAPABILITIES) {
            if enabled {
                (gl.enable)(capability);
            }
        }
        if error == gl::NO_ERROR {
            Ok(())
        } else {
            Err(error)
        }
    }
}
