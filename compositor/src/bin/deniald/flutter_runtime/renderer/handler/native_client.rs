//! Cached native client images on Flutter's existing raster GL context.
use super::super::super::native_window::{
    ClientRect, NativeWindowLayer, NativeWindowPlan, NativeWindowRegistry, VersionedWindowPlan,
    reproduces_presentation,
};
use super::super::super::native_window_gl::{NativeWindowGl, NativeWindowInput};
use super::*;
use denial_stagecraft::native_window_pool::{NativeWindowPool, NativeWindowStorage};

/// Matches `MAX_NATIVE_WINDOW_LAYERS` in `native_window.rs` so ordinary
/// snapshots avoid heap allocations for temporary layer arrays.
const MAX_STACK_LAYERS: usize = 32;
/// Matches `stagecraft`'s `record::DRAW_LAYERS`: native windows with at most
/// this many drawn layers draw directly in Vulkan without `merged_image`.
const LAYERED_DRAW_LIMIT: usize = 4;

fn rect_contains(outer: ClientRect, inner: ClientRect) -> bool {
    outer.x <= inner.x
        && outer.y <= inner.y
        && outer.x + outer.width >= inner.x + inner.width
        && outer.y + outer.height >= inner.y + inner.height
}

/// Computes per-layer visibility into `drawn[..layers.len()]` on the stack,
/// returning `(drawn_count, last_drawn_index)`.
fn compute_drawn_stack(
    layers: &[NativeWindowLayer],
    current: &[bool],
    drawn: &mut [bool],
) -> (usize, usize) {
    let mut covers = [ClientRect {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    }; MAX_STACK_LAYERS];
    let mut cover_count = 0usize;
    let mut drawn_count = 0usize;
    let mut drawn_index = 0usize;
    for (index, layer) in layers.iter().enumerate().rev() {
        if !current[index]
            || covers[..cover_count]
                .iter()
                .any(|&cover| rect_contains(cover, layer.visible))
        {
            continue;
        }
        drawn[index] = true;
        drawn_count += 1;
        drawn_index = index;
        if layer.opaque && layer.opacity == 1.0 && cover_count < MAX_STACK_LAYERS {
            covers[cover_count] = layer.visible;
            cover_count += 1;
        }
    }
    (drawn_count, drawn_index)
}

#[derive(Clone)]
enum PixelIdentity {
    Dmabuf(Dmabuf, u64),
    Shm(Arc<ShmPixelStorage>, u64),
}
impl PixelIdentity {
    fn new(source: &ExternalTextureSource) -> Self {
        match source {
            ExternalTextureSource::Dmabuf {
                dmabuf, revision, ..
            } => Self::Dmabuf(dmabuf.clone(), *revision),
            ExternalTextureSource::Shm(frame) => Self::Shm(Arc::clone(&frame.rgba), frame.revision),
        }
    }
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Dmabuf(a, ar), Self::Dmabuf(b, br)) => ar == br && a == b,
            (Self::Shm(a, ar), Self::Shm(b, br)) => ar == br && Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}
struct ClientImage {
    plan_revision: u64,
    /// The layers as placed by older buffers, where the plan was not drawn
    /// as it is.
    placed: Option<Vec<NativeWindowLayer>>,
    inputs: Vec<PixelIdentity>,
    presentations: Vec<Option<denial_flutter_engine::ExternalTexturePresentation>>,
    binding: Arc<CachedTextureBinding>,
    storage: Arc<NativeWindowStorage>,
    width: usize,
    height: usize,
}
impl ClientImage {
    fn matches(&self, snapshot: &NativeSnapshot, inputs: &[PixelIdentity]) -> bool {
        self.plan_revision == snapshot.plan.revision
            && self.placed.as_deref() == snapshot.placed.as_ref().map(|plan| &*plan.layers)
            && self.inputs.len() == inputs.len()
            && self.inputs.iter().zip(inputs).all(|(a, b)| a.same(b))
            && self.presentations == snapshot.presentations
    }
}
/// The latest plan with the buffers its layers currently show.
#[derive(Clone)]
pub(in crate::flutter_runtime) struct NativeSnapshot {
    plan: Arc<VersionedWindowPlan>,
    /// The plan with its layers placed as their current buffers were
    /// committed, when a buffer is older than the plan and shows otherwise.
    placed: Option<NativeWindowPlan>,
    /// Current buffers in layer order, for the layers this frame draws.
    inputs: Vec<(i64, ExternalTextureSource)>,
    /// Current buffers of the layers it does not draw: covered, or outside
    /// the window. They are shown as far as they can be.
    covered: Vec<(i64, ExternalTextureSource)>,
    /// Per plan layer: the presentation that advanced with its buffer, or
    /// `None` while the layer has no current buffer.
    presentations: Vec<Option<denial_flutter_engine::ExternalTexturePresentation>>,
    /// What changed between recent buffers, beside `inputs`.
    histories: Vec<DamageHistory>,
}
impl NativeSnapshot {
    /// The plan this frame draws.
    fn shown(&self) -> &NativeWindowPlan {
        self.placed.as_ref().unwrap_or(&self.plan.plan)
    }

    /// The one buffer that is the window's whole picture: a single layer is
    /// drawn, upright and solid, and all of its buffer fills the window. It
    /// is sampled as it is, without a merged copy.
    fn direct(&self) -> Option<(i64, &ExternalTextureSource)> {
        let [(texture_id, source)] = self.inputs.as_slice() else {
            return None;
        };
        let index = self.presentations.iter().position(Option::is_some)?;
        let presentation = self.presentations[index].as_ref()?;
        let (width, height) = source.pixel_size();
        let shown = self.shown();
        if shown.presentation.is_some() && [width, height] != [shown.width, shown.height] {
            return None;
        }
        shown
            .fills_window(index, presentation, [width, height])
            .then_some((*texture_id, source))
    }
}
#[derive(Default)]
enum GlesPassInit {
    #[default]
    Unavailable,
    /// Stagecraft Vulkan owns native window composition; the GLES merge pass
    /// and its render-node pool initialize lazily only on a GLES fallback.
    Deferred,
    Ready,
    /// Lazy GLES fallback initialization failed while Stagecraft remains active.
    Failed,
}

#[derive(Default)]
pub(super) struct NativeClientState {
    registry: NativeWindowRegistry,
    cursor_placement: Option<denial_flutter_engine::ExternalTexturePresentation>,
    cursor_snapshot: Option<Arc<NativeSnapshot>>,
    pending_cursor_inputs: Option<Arc<NativeSnapshot>>,
    cursor_update: Option<Instant>,
    cursor_submits: u64,
    images: HashMap<i64, ClientImage>,
    pool: Option<Arc<NativeWindowPool>>,
    pass: Option<NativeWindowGl>,
    gles_init: GlesPassInit,
    disabled: HashSet<i64>,
    hits: u64,
    misses: u64,
    draws: u64,
    probe_modifier: Option<Modifier>,
    /// The plan revision each native window's damage was last given for.
    damage_revisions: HashMap<i64, u64>,
}
pub(in crate::flutter_runtime) struct NativeInputSample {
    texture_id: i64,
    generation: u64,
    feedback: Option<crate::surface_feedback::SurfaceFeedback>,
}

fn init_native_gles_pass(
    egl_display: &smithay::backend::egl::EGLDisplay,
    gl: GlApi,
    display: &Arc<EGLDisplayHandle>,
) -> Result<(Arc<NativeWindowPool>, NativeWindowGl, Modifier), Box<dyn Error>> {
    let mut pass = None;
    let setup = (|| -> Result<(Arc<NativeWindowPool>, Modifier), Box<dyn Error>> {
        let device = smithay::backend::egl::EGLDevice::device_for_display(egl_display)?;
        let node = device
            .try_get_render_node()?
            .ok_or("native client EGL device has no render node")?;
        let path = node
            .dev_path()
            .ok_or("native client render node has no path")?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)?;
        let device = smithay::backend::drm::DrmDeviceFd::new(smithay::utils::DeviceFd::from(
            OwnedFd::from(file),
        ));
        let mut modifiers = egl_display
            .dmabuf_render_formats()
            .iter()
            .filter(|format| format.code == Fourcc::Abgr8888)
            .map(|format| format.modifier)
            .collect::<Vec<_>>();
        modifiers.sort_unstable_by_key(|modifier| u64::from(*modifier));
        let pool = NativeWindowPool::new(device, modifiers)?;
        // SAFETY: the caller holds the raster GLES context current; drain any
        // stale error so `NativeWindowGl::new` checks only its own objects.
        unsafe {
            for _ in 0..16 {
                if (gl.get_error)() == gl::NO_ERROR {
                    break;
                }
            }
        }
        pass = Some(NativeWindowGl::new(|name| unsafe {
            get_proc_address(name.to_str().expect("static GLES symbol"))
        })?);
        let storage = pool
            .acquire([64, 64])?
            .ok_or("native target probe budget")?;
        let image = egl_display.create_image_from_dmabuf(storage.dmabuf())?;
        let mut previous_texture = 0;
        let mut name = 0;
        // SAFETY: the raster GLES context is current; `previous_texture` and
        // `name` are writable locals and `image` was just created on `display`.
        unsafe {
            (gl.get_integer_v)(gl::TEXTURE_BINDING_2D, &mut previous_texture);
            (gl.gen_textures)(1, &mut name);
            (gl.bind_texture)(gl::TEXTURE_2D, name);
            (gl.image_target_texture)(gl::TEXTURE_2D, image.cast());
        }
        let result = pass.as_mut().unwrap().validate_target(name);
        // SAFETY: the raster GLES context remains current and owns `name`.
        unsafe {
            (gl.bind_texture)(gl::TEXTURE_2D, previous_texture as u32);
            (gl.delete_textures)(1, &name);
            egl_ffi::egl::DestroyImageKHR(display.handle, image);
        }
        result?;
        let probe_modifier = storage.dmabuf().format().modifier;
        info!(
            node = %path.display(),
            modifier = ?probe_modifier,
            max_live_bytes = 512 * 1024 * 1024,
            "native client composition available: explicit GBM layout, EGL import and FBO probe"
        );
        Ok((pool, probe_modifier))
    })();
    match setup {
        Ok((pool, probe_modifier)) => Ok((pool, pass.unwrap(), probe_modifier)),
        Err(error) => {
            if let Some(pass) = &mut pass {
                pass.destroy();
            }
            Err(error)
        }
    }
}

impl NativeClientState {
    pub(super) fn deferred() -> Self {
        Self {
            gles_init: GlesPassInit::Deferred,
            ..Self::default()
        }
    }

    pub(super) fn new(
        context: &egl_context::SharedEglContext,
        gl: GlApi,
        display: &Arc<EGLDisplayHandle>,
    ) -> Self {
        match init_native_gles_pass(context.display(), gl, display) {
            Ok((pool, pass, probe_modifier)) => Self {
                pool: Some(pool),
                pass: Some(pass),
                gles_init: GlesPassInit::Ready,
                probe_modifier: Some(probe_modifier),
                ..Self::default()
            },
            Err(error) => {
                warn!(%error, "native client composition unavailable; keeping surface trees");
                Self::default()
            }
        }
    }

    fn is_enabled(&self) -> bool {
        !matches!(self.gles_init, GlesPassInit::Unavailable)
    }

    pub(super) fn destroy(&mut self) {
        self.images.clear();
        if let Some(pass) = &mut self.pass {
            pass.destroy();
        }
        self.pass = None;
        self.gles_init = GlesPassInit::Unavailable;
        if let Some(pool) = &self.pool {
            pool.clear_free();
        }
        info!(
            hits = self.hits,
            misses = self.misses,
            draws = self.draws,
            live_bytes = self.pool.as_ref().map_or(0, |p| p.live_bytes()),
            "native client composition totals"
        );
    }
}

impl FlutterGlHandler {
    pub(in crate::flutter_runtime) fn native_client_composition_stats(&self) -> serde_json::Value {
        let state = lock(&self.native_clients);
        let mut disabled = state.disabled.iter().copied().collect::<Vec<_>>();
        disabled.sort_unstable();
        let mut images = state
            .images
            .iter()
            .map(|(id, image)| {
                let modifier = image.storage.dmabuf().format().modifier;
                serde_json::json!({"texture_id":id,"width":image.width,"height":image.height,
                "modifier":format!("{modifier:?}"),"modifier_code":u64::from(modifier)})
            })
            .collect::<Vec<_>>();
        images.sort_unstable_by_key(|image| image["texture_id"].as_i64());
        // Client buffers the GLES pass holds imported, and those of them
        // whose buffer is gone: the latter only wait for a prune.
        let (dmabuf_bindings, gone_bindings) =
            lock(&self.dmabuf_texture_cache).count(WeakDmabuf::is_gone);
        serde_json::json!({"dmabuf_bindings":dmabuf_bindings,"gone_dmabuf_bindings":gone_bindings,
            "live_external_resources":self.external_texture_resource_budget.live(),"enabled":state.is_enabled(), "cache_hits":state.hits,
            "compositions":state.misses,"layer_draws":state.draws,"cached_windows":state.images.len(),
            "cached_images":images,"probe_modifier":state.probe_modifier.map(|m|format!("{m:?}")),
            "disabled_texture_ids":disabled,"live_allocation_bytes":state.pool.as_ref().map_or(0,|pool|pool.live_bytes())})
    }

    /// `scale` is the engine's device pixel ratio: the merged image replaces
    /// the surface tree at the resolution Flutter draws it. A root's buffer
    /// scale says nothing about its subsurfaces, and is 1 for clients that
    /// size buffers through wp_viewporter.
    pub(in crate::flutter_runtime) fn update_native_window_plans(
        &self,
        windows: &mut [wire::WindowDescription],
        frames: &mut [ExternalTextureFrame],
        scale: f64,
        changed: &mut Vec<i64>,
    ) {
        let scene = crate::output_color::scene_encoding();
        let mut frame_indices: Option<HashMap<i64, usize>> = None;
        // Incremental and frozen windows omit `frame.presentation` (retaining
        // the slot's last presentation). Snapshot the retained layers with a
        // non-crop presentation, and those with converted colors, before
        // locking `native_clients` so lock ordering stays strictly flat.
        let (retained_non_crop, retained_converted) = {
            let mut need_retained = false;
            for window in windows.iter() {
                if window.content_kind != wire::WindowContentKind::SurfaceTree {
                    continue;
                }
                let indices = frame_indices.get_or_insert_with(|| {
                    let mut map = map_with_capacity(frames.len());
                    for (index, frame) in frames.iter().enumerate() {
                        map.entry(frame.texture_id).or_insert(index);
                    }
                    map
                });
                if window.surfaces.iter().any(|surface| {
                    surface.popup_root_surface_id == 0
                        && surface.texture_id > 0
                        && indices
                            .get(&(surface.texture_id as i64))
                            .is_none_or(|&idx| frames[idx].presentation.is_none())
                }) {
                    need_retained = true;
                    break;
                }
            }
            if need_retained {
                let sources = lock(&self.external_texture_sources);
                let mut non_crop = HashSet::default();
                let mut converted = HashSet::default();
                for (&id, slot) in sources.iter() {
                    if !reproduces_presentation(slot.desired_presentation()) {
                        non_crop.insert(id);
                    }
                    if slot
                        .current
                        .as_ref()
                        .and_then(ExternalTextureSource::color)
                        .is_some_and(|color| color.needs_pass(scene))
                    {
                        converted.insert(id);
                    }
                }
                (non_crop, converted)
            } else {
                (HashSet::default(), HashSet::default())
            }
        };
        let mut state = lock(&self.native_clients);
        for window in windows {
            window.client_texture = None;
            if !state.is_enabled()
                || state.disabled.len() >= 32
                || window.content_kind != wire::WindowContentKind::SurfaceTree
            {
                continue;
            }
            let Some(frame_rect) = ClientRect::new(
                window.surface_x,
                window.surface_y,
                window.surface_width,
                window.surface_height,
            ) else {
                continue;
            };
            let content_rect = ClientRect::new(
                window.content_x,
                window.content_y,
                window.content_width,
                window.content_height,
            );
            let Some(plan) = NativeWindowPlan::new_with_inset(
                window.window_id,
                frame_rect,
                content_rect,
                scale,
                &window.surfaces,
            ) else {
                continue;
            };
            if state.disabled.contains(&plan.texture_id) {
                continue;
            }
            let frame_indices = frame_indices.get_or_insert_with(|| {
                let mut map = map_with_capacity(frames.len());
                for (index, frame) in frames.iter().enumerate() {
                    map.entry(frame.texture_id).or_insert(index);
                }
                map
            });
            // Stagecraft converts each layer as it draws the window from them;
            // a merged image holds pixels as they are.
            let converts = self.composer_layered && plan.layers.len() <= LAYERED_DRAW_LIMIT;
            // Both map crops only: the engine draws other canvases, and the
            // converted pixels a merge cannot.
            if plan.layers.iter().any(|layer| {
                match frame_indices
                    .get(&layer.texture_id)
                    .map(|&index| &frames[index])
                {
                    Some(frame) => {
                        let bad_presentation = match frame.presentation.as_ref() {
                            Some(presentation) => !reproduces_presentation(presentation),
                            None => retained_non_crop.contains(&layer.texture_id),
                        };
                        bad_presentation
                            || !converts
                                && frame.color().is_some_and(|color| color.needs_pass(scene))
                    }
                    None => {
                        retained_non_crop.contains(&layer.texture_id)
                            || !converts && retained_converted.contains(&layer.texture_id)
                    }
                }
            }) {
                continue;
            }
            let previous = state.registry.get(plan.texture_id).map(|p| p.revision);
            let Some(versioned) = state.registry.upsert(plan) else {
                continue;
            };
            let plan = &versioned.plan;
            // Each buffer keeps the placement of its own commit until the
            // next one is drawn.
            let mut undrawn = !plan.layers.is_empty();
            for layer in &plan.layers {
                if let Some(&index) = frame_indices.get(&layer.texture_id) {
                    frames[index].layer = Some(layer.placement());
                    undrawn &= frames[index].visibility == FrameVisibility::Undrawn;
                } else {
                    undrawn = false;
                }
            }
            let (width, height, source_width, source_height) = plan.presented_dimensions();
            window.client_texture = Some(wire::ClientTextureDescription {
                texture_id: plan.texture_id as u64,
                width,
                height,
                source_width,
                source_height,
            });
            if !undrawn
                && previous != Some(versioned.revision)
                && !changed.contains(&plan.texture_id)
            {
                changed.push(plan.texture_id);
            }
        }
    }

    pub(super) fn native_window_presentation(
        &self,
        texture_id: i64,
    ) -> Option<denial_flutter_engine::ExternalTexturePresentation> {
        lock(&self.native_clients)
            .registry
            .get(texture_id)?
            .plan
            .presentation
    }
    pub(in crate::flutter_runtime) fn stage_cursor_plan(&self, plan: Option<NativeWindowPlan>) {
        let mut state = lock(&self.native_clients);
        state.pending_cursor_inputs = None;
        if let Some(plan) = plan {
            state.registry.upsert(plan);
        } else {
            state
                .registry
                .remove(crate::flutter_runtime::cursor_scene::TEXTURE);
        }
    }

    /// Motion and unrelated shell frames share the immutable source buffers.
    /// Only the platform thread prepares these. Raster holds its own Arc.
    pub(in crate::flutter_runtime) fn cursor_inputs(
        &self,
        refresh: bool,
    ) -> Option<Arc<NativeSnapshot>> {
        let mut state = lock(&self.native_clients);
        if !refresh && let Some(snapshot) = &state.pending_cursor_inputs {
            return Some(snapshot.clone());
        }
        let include_histories = state
            .registry
            .get(crate::flutter_runtime::cursor_scene::TEXTURE)
            .is_some_and(|plan| {
                !matches!(
                    plan.plan.layers.as_slice(),
                    [layer]
                        if layer.transform == 0
                            && layer.opacity == 1.0
                            && layer.destination == plan.plan.canvas
                )
            });
        drop(state);
        let snapshot = self
            .snapshot_inputs(
                crate::flutter_runtime::cursor_scene::TEXTURE,
                include_histories,
            )
            .map(Arc::new);
        state = lock(&self.native_clients);
        state.pending_cursor_inputs = snapshot.clone();
        snapshot
    }

    pub(in crate::flutter_runtime) fn place_cursor(
        &self,
        placement: Option<denial_flutter_engine::ExternalTexturePresentation>,
        snapshot: Option<Arc<NativeSnapshot>>,
        update: Option<Instant>,
    ) {
        let has_cursor = placement.is_some() || snapshot.is_some() || update.is_some();
        if !has_cursor && !self.cursor_placed.load(Ordering::Acquire) {
            return;
        }
        let mut state = lock(&self.native_clients);
        state.cursor_placement = placement;
        state.cursor_snapshot = snapshot;
        state.cursor_update = update;
        self.cursor_placed.store(has_cursor, Ordering::Release);
    }

    pub(super) fn record_cursor_submit(&self) {
        let mut state = lock(&self.native_clients);
        let Some(update) = state.cursor_update.take() else {
            return;
        };
        state.cursor_submits += 1;
        if state.cursor_submits <= 4 || state.cursor_submits.is_multiple_of(128) {
            info!(
                submissions = state.cursor_submits,
                update_to_submit_us = update.elapsed().as_micros() as u64,
                "Stagecraft submitted the visible cursor with Vulkan"
            );
        }
    }

    pub(super) fn cursor_placement(
        &self,
    ) -> Option<denial_flutter_engine::ExternalTexturePresentation> {
        lock(&self.native_clients).cursor_placement
    }

    /// A single unrotated cursor image can be sampled directly, including
    /// when only part of it is visible at the atlas edge. Keep the tree
    /// merge for rotated, translucent or multi-surface cursors.
    pub(super) fn direct_cursor(
        &self,
    ) -> Option<(
        i64,
        ExternalTextureSource,
        denial_flutter_engine::ExternalTexturePresentation,
    )> {
        let (snapshot, mut placement) = {
            let state = lock(&self.native_clients);
            (state.cursor_snapshot.clone()?, state.cursor_placement?)
        };
        let [(id, source)] = snapshot.inputs.as_slice() else {
            return None;
        };
        let [layer] = snapshot.plan.plan.layers.as_slice() else {
            return None;
        };
        if layer.transform != 0
            || layer.opacity != 1.
            || layer.destination != snapshot.plan.plan.canvas
        {
            return None;
        }
        let input = snapshot.presentations.first()?.as_ref()?;
        if !reproduces_presentation(input) {
            return None;
        }
        let rect = layer.source;
        let [sx, sy, sw, sh] = crate::wayland_frontend::canvas_rect_to_buffer(
            Some(input),
            [rect.x, rect.y, rect.width, rect.height],
        );
        let [x, y, w, h] = placement.source;
        let width = snapshot.plan.plan.canvas.width * snapshot.plan.plan.scale;
        let height = snapshot.plan.plan.canvas.height * snapshot.plan.plan.scale;
        placement.source = [
            sx + x / width * sw,
            sy + y / height * sh,
            w / width * sw,
            h / height * sh,
        ];
        Some((*id, source.clone(), placement))
    }

    pub(super) fn cursor_image_placement(
        &self,
    ) -> Option<denial_flutter_engine::ExternalTexturePresentation> {
        self.direct_cursor()
            .map(|(_, _, p)| p)
            .or_else(|| self.cursor_placement())
    }

    pub(in crate::flutter_runtime) fn expand_native_texture_changes(&self, changed: &mut Vec<i64>) {
        lock(&self.native_clients)
            .registry
            .include_dependents(changed);
    }
    pub(in crate::flutter_runtime) fn remove_native_window(&self, texture_id: i64) {
        let mut state = lock(&self.native_clients);
        let window = state.registry.remove(texture_id);
        state.images.remove(&texture_id);
        state.damage_revisions.remove(&texture_id);
        // Free merge targets were sized for the windows of their time: a
        // window that goes would leave its own resident until Denial stops.
        // The others allocate again when they next merge.
        if window && let Some(pool) = &state.pool {
            pool.clear_free();
        }
        drop(state);
        if let Some(composer) = &self.scene_composer {
            composer.forget_texture(texture_id);
        }
    }
    pub(in crate::flutter_runtime) fn take_native_window_fallback(&self) -> bool {
        self.native_fallback_pending.swap(false, Ordering::AcqRel)
    }
    /// The plans of the native windows among `texture_ids`: None for one
    /// whose plan changed since its damage was last given, which changed
    /// whole. When `consume` is false, `damage_revisions` is inspected without
    /// advancing it so a declined retained replay leaves state intact for the
    /// immediate Flutter fallback.
    pub(super) fn native_window_plans(
        &self,
        texture_ids: &[i64],
        consume: bool,
    ) -> Vec<(i64, Option<Arc<VersionedWindowPlan>>)> {
        if !texture_ids.iter().any(|&id| id >= (1_i64 << 62)) {
            return Vec::new();
        }
        let mut state = lock(&self.native_clients);
        let state = &mut *state;
        texture_ids
            .iter()
            .filter_map(|texture_id| {
                let plan = state.registry.get(*texture_id)?;
                let previous = if consume {
                    state.damage_revisions.insert(*texture_id, plan.revision)
                } else {
                    state.damage_revisions.get(texture_id).copied()
                };
                Some((
                    *texture_id,
                    (previous == Some(plan.revision)).then_some(plan),
                ))
            })
            .collect()
    }
    /// What changed in a native window's merged image: where its layers'
    /// inputs changed. None when that is not known, so it changed whole: an
    /// input changed outside this frame's textures or has no image.
    pub(super) fn native_window_damage(
        plan: &VersionedWindowPlan,
        taken: &HashMap<i64, Option<(Vec<[f64; 4]>, [f64; 2])>>,
        moved: &[i64],
        sources: &HashMap<i64, ExternalTextureSlot>,
    ) -> Option<Vec<[f64; 4]>> {
        let plan = &plan.plan;
        let mut rects = Vec::new();
        for layer in &plan.layers {
            // A buffer the plan does not place, or one placed anew, shows
            // elsewhere than the plan says.
            if moved.contains(&layer.texture_id)
                || sources.get(&layer.texture_id).is_some_and(|slot| {
                    slot.layer_changed()
                        || slot
                            .layer
                            .is_some_and(|placement| placement != layer.placement())
                })
            {
                return None;
            }
            match taken.get(&layer.texture_id) {
                Some(Some((changed, [width, height]))) => {
                    for [x, y, w, h] in changed {
                        if let Some((content_rect, strip_rect)) = plan.window_damage(
                            layer,
                            Some([x * width, y * height, w * width, h * height]),
                        ) {
                            rects.push(content_rect);
                            if let Some(strip_rect) = strip_rect {
                                rects.push(strip_rect);
                            }
                        }
                    }
                }
                Some(None) => {
                    if let Some((content_rect, strip_rect)) = plan.window_damage(layer, None) {
                        rects.push(content_rect);
                        if let Some(strip_rect) = strip_rect {
                            rects.push(strip_rect);
                        }
                    }
                }
                None => {
                    let slot = sources.get(&layer.texture_id)?;
                    if slot.current.is_none() || slot.has_unreported_damage() {
                        return None;
                    }
                }
            }
        }
        Some(rects)
    }
    pub(super) fn uses_native_window_texture(&self, texture_id: i64) -> bool {
        texture_id == crate::flutter_runtime::cursor_scene::TEXTURE
            || texture_id >= (1_i64 << 62)
                && lock(&self.native_clients)
                    .registry
                    .handles_texture(texture_id)
    }
    /// Plans follow each scene commit at once, while buffers become current
    /// a frame tick or two later. A newly mapped subsurface has none until
    /// then and is not drawn, as in the surface tree. A buffer older than
    /// the plan is drawn as its own commit placed it. Either way the layers
    /// it does not cover are drawn.
    fn native_snapshot(&self, texture_id: i64, include_histories: bool) -> Option<NativeSnapshot> {
        if texture_id == crate::flutter_runtime::cursor_scene::TEXTURE {
            return lock(&self.native_clients)
                .cursor_snapshot
                .as_deref()
                .cloned();
        }
        self.snapshot_inputs(texture_id, include_histories)
    }

    fn snapshot_inputs(&self, texture_id: i64, include_histories: bool) -> Option<NativeSnapshot> {
        let plan = lock(&self.native_clients).registry.get(texture_id)?;
        let sources = lock(&self.external_texture_sources);
        if let [layer] = plan.plan.layers.as_slice() {
            let slot = sources
                .get(&layer.texture_id)
                .filter(|slot| slot.current.is_some());
            let mut placed = None;
            let drawn = match slot {
                None => false,
                // A hidden surface's transparent pixel: nothing to draw.
                Some(slot)
                    if slot
                        .current
                        .as_ref()
                        .is_some_and(ExternalTextureSource::shows_nothing) =>
                {
                    false
                }
                Some(slot) => match slot
                    .layer
                    .filter(|placement| *placement != layer.placement())
                {
                    None => true,
                    Some(placement) => placed
                        .get_or_insert_with(|| plan.plan.clone())
                        .place(0, placement),
                },
            };
            let source = slot.and_then(|slot| slot.current.clone());
            let drawn_slot = slot.filter(|_| drawn);
            let presentations = vec![drawn_slot.map(|slot| slot.presentation)];
            let mut inputs = Vec::new();
            let mut covered = Vec::new();
            let mut histories = Vec::new();
            match (drawn_slot, source) {
                (Some(slot), Some(source)) => {
                    inputs.push((layer.texture_id, source));
                    if include_histories {
                        histories.push(slot.history.clone());
                    }
                }
                (None, Some(source)) => covered.push((layer.texture_id, source)),
                _ => {}
            }
            return Some(NativeSnapshot {
                plan,
                placed,
                inputs,
                covered,
                presentations,
                histories,
            });
        }
        let count = plan.plan.layers.len();
        if count <= MAX_STACK_LAYERS {
            let mut slots: [Option<&ExternalTextureSlot>; MAX_STACK_LAYERS] =
                [None; MAX_STACK_LAYERS];
            let mut placed = None;
            let mut current = [false; MAX_STACK_LAYERS];
            for (index, layer) in plan.plan.layers.iter().enumerate() {
                let slot = sources
                    .get(&layer.texture_id)
                    .filter(|slot| slot.current.is_some());
                slots[index] = slot;
                current[index] = match slot {
                    None => false,
                    // A hidden surface's transparent pixel: nothing to draw.
                    Some(slot)
                        if slot
                            .current
                            .as_ref()
                            .is_some_and(ExternalTextureSource::shows_nothing) =>
                    {
                        false
                    }
                    Some(slot) => match slot
                        .layer
                        .filter(|placement| *placement != layer.placement())
                    {
                        None => true,
                        Some(placement) => placed
                            .get_or_insert_with(|| plan.plan.clone())
                            .place(index, placement),
                    },
                };
            }
            let mut drawn = [false; MAX_STACK_LAYERS];
            let shown_layers = &placed.as_ref().unwrap_or(&plan.plan).layers;
            let (drawn_count, _) =
                compute_drawn_stack(shown_layers, &current[..count], &mut drawn[..count]);
            let mut inputs = Vec::with_capacity(drawn_count);
            let mut covered = Vec::new();
            let mut presentations = Vec::with_capacity(count);
            let mut histories = if include_histories {
                Vec::with_capacity(drawn_count)
            } else {
                Vec::new()
            };
            for index in 0..count {
                let layer = &plan.plan.layers[index];
                let slot = slots[index];
                let source = slot.and_then(|slot| slot.current.clone());
                let drawn_slot = slot.filter(|_| drawn[index]);
                presentations.push(drawn_slot.map(|slot| slot.presentation));
                match (drawn_slot, source) {
                    (Some(slot), Some(source)) => {
                        inputs.push((layer.texture_id, source));
                        if include_histories {
                            histories.push(slot.history.clone());
                        }
                    }
                    (None, Some(source)) => covered.push((layer.texture_id, source)),
                    _ => {}
                }
            }
            return Some(NativeSnapshot {
                plan,
                placed,
                inputs,
                covered,
                presentations,
                histories,
            });
        }
        let slots = plan
            .plan
            .layers
            .iter()
            .map(|layer| {
                sources
                    .get(&layer.texture_id)
                    .filter(|slot| slot.current.is_some())
            })
            .collect::<Vec<_>>();
        let mut placed = None;
        let mut current = Vec::with_capacity(slots.len());
        for (index, (layer, slot)) in plan.plan.layers.iter().zip(&slots).enumerate() {
            current.push(match slot {
                None => false,
                // A hidden surface's transparent pixel: nothing to draw.
                Some(slot)
                    if slot
                        .current
                        .as_ref()
                        .is_some_and(ExternalTextureSource::shows_nothing) =>
                {
                    false
                }
                Some(slot) => match slot
                    .layer
                    .filter(|placement| *placement != layer.placement())
                {
                    None => true,
                    Some(placement) => placed
                        .get_or_insert_with(|| plan.plan.clone())
                        .place(index, placement),
                },
            });
        }
        let drawn = placed.as_ref().unwrap_or(&plan.plan).drawn(&current);
        let mut inputs = Vec::with_capacity(plan.plan.layers.len());
        let mut covered = Vec::new();
        let mut presentations = Vec::with_capacity(plan.plan.layers.len());
        let mut histories = if include_histories {
            Vec::with_capacity(plan.plan.layers.len())
        } else {
            Vec::new()
        };
        for ((layer, slot), drawn) in plan.plan.layers.iter().zip(slots).zip(drawn) {
            let source = slot.and_then(|slot| slot.current.clone());
            let slot = slot.filter(|_| drawn);
            presentations.push(slot.map(|slot| slot.presentation));
            match (slot, source) {
                (Some(slot), Some(source)) => {
                    inputs.push((layer.texture_id, source));
                    if include_histories {
                        histories.push(slot.history.clone());
                    }
                }
                (None, Some(source)) => covered.push((layer.texture_id, source)),
                _ => {}
            }
        }
        Some(NativeSnapshot {
            plan,
            placed,
            inputs,
            covered,
            presentations,
            histories,
        })
    }
    /// A native window for the Vulkan composer: the layers the GLES pass
    /// would draw from the same snapshot, mapped into the window's image.
    pub(super) fn composer_merged_client(
        &self,
        texture_id: i64,
        bounds: denial_flutter_engine::scene::Rect,
    ) -> Result<super::stagecraft::Client, super::stagecraft::Decline> {
        use super::stagecraft::{Client, Placement, SampledClient};
        let cursor = texture_id == crate::flutter_runtime::cursor_scene::TEXTURE;
        if cursor && let Some((id, source, presentation)) = self.direct_cursor() {
            let size = match &source {
                ExternalTextureSource::Dmabuf { dmabuf, .. } => {
                    (dmabuf.width() as u32, dmabuf.height() as u32)
                }
                ExternalTextureSource::Shm(frame) => (frame.width(), frame.height()),
            };
            let Some(placement) = Placement::new(bounds, size, Some(&presentation)) else {
                // The first few say which numbers the check refused.
                static LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                if LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 8 {
                    warn!(
                        ?bounds,
                        image = ?size,
                        ?presentation,
                        "cursor placement refused"
                    );
                }
                return Err("cursor placement");
            };
            let sampled = SampledClient {
                texture_id: id,
                generation: source.generation(),
                source,
            };
            let owned_native = matches!(
                &sampled.source,
                ExternalTextureSource::Dmabuf {
                    buffer_guard: Some(guard),
                    ..
                } if guard.owned_native().is_some()
            );
            // Stagecraft evaluates SurfaceTransform and AlphaMode natively in
            // Vulkan; only GLES-written compositor buffers (`owned_native`)
            // need the GLES conversion pass.
            if !owned_native {
                return Ok(Client::Image {
                    placement,
                    sampled,
                    look: None,
                    unseen: Vec::new(),
                });
            }
            let color = sampled.source.color();
            let grade = color.as_deref().map(|c| Grade {
                transform: c.transform(crate::output_color::scene_encoding()),
                alpha: c.alpha,
                look: None,
            });
            return Ok(match self.composer_convert(&sampled, grade)? {
                Some(image) => Client::Converted {
                    placement,
                    sampled,
                    image,
                },
                None => Client::Omitted(sampled),
            });
        }
        if !cursor {
            return self.composer_merged_window(texture_id, bounds);
        }
        let placement = self.cursor_placement();
        if placement.is_none() {
            return Ok(Client::Missing);
        }
        let snapshot = self
            .native_snapshot(texture_id, true)
            .ok_or("native window plan")?;
        self.composer_merged_from_snapshot(texture_id, bounds, placement, snapshot)
    }

    /// Pure-Vulkan, zero-GLES client resolution for retained scene replay on
    /// the compositor thread. Accepts direct single-layer native windows and
    /// direct cursors without mutating raster-thread feedback/sample queues.
    pub(super) fn composer_merged_client_for_replay(
        &self,
        texture_id: i64,
        bounds: denial_flutter_engine::scene::Rect,
    ) -> Result<super::stagecraft::Client, super::stagecraft::Decline> {
        use super::stagecraft::{Client, Placement, SampledClient};
        if texture_id == crate::flutter_runtime::cursor_scene::TEXTURE {
            if self.cursor_placement().is_none() {
                return Ok(Client::Missing);
            }
            let Some((id, source, presentation)) = self.direct_cursor() else {
                return Err("replay cursor unavailable");
            };
            let size = source.pixel_size();
            let placement = Placement::new(bounds, size, Some(&presentation))
                .ok_or("replay cursor placement")?;
            let owned_native = matches!(
                &source,
                ExternalTextureSource::Dmabuf {
                    buffer_guard: Some(guard),
                    ..
                } if guard.owned_native().is_some()
            );
            if owned_native {
                return Err("replay cursor requires GLES conversion");
            }
            let sampled = SampledClient {
                texture_id: id,
                generation: source.generation(),
                source,
            };
            return Ok(Client::Image {
                placement,
                sampled,
                look: None,
                unseen: Vec::new(),
            });
        }
        let plan = lock(&self.native_clients)
            .registry
            .get(texture_id)
            .ok_or("replay native window plan")?;
        let count = plan.plan.layers.len();
        if count > MAX_STACK_LAYERS {
            return Err("replay native window layer count");
        }
        let sources = lock(&self.external_texture_sources);
        let mut slots: [Option<&ExternalTextureSlot>; MAX_STACK_LAYERS] = [None; MAX_STACK_LAYERS];
        let mut placed = None;
        let mut current = [false; MAX_STACK_LAYERS];
        for (index, layer) in plan.plan.layers.iter().enumerate() {
            let slot = sources
                .get(&layer.texture_id)
                .filter(|slot| slot.current.is_some());
            slots[index] = slot;
            current[index] = match slot {
                None => false,
                Some(slot)
                    if slot
                        .current
                        .as_ref()
                        .is_some_and(ExternalTextureSource::shows_nothing) =>
                {
                    false
                }
                Some(slot) => match slot
                    .layer
                    .filter(|placement| *placement != layer.placement())
                {
                    None => true,
                    Some(placement) => placed
                        .get_or_insert_with(|| plan.plan.clone())
                        .place(index, placement),
                },
            };
        }
        let shown = placed.as_ref().unwrap_or(&plan.plan);
        let mut drawn = [false; MAX_STACK_LAYERS];
        let (drawn_count, drawn_index) =
            compute_drawn_stack(&shown.layers, &current[..count], &mut drawn[..count]);
        if drawn_count == 0 {
            return Err("replay native window has no layers");
        }
        let mut unseen = Vec::new();
        for index in 0..count {
            if !drawn[index]
                && let Some(slot) = slots[index]
                && let Some(source) = slot.current.clone()
            {
                // A covered or transparent-placeholder subsurface waits for no
                // sample: credit its buffer once the replayed frame presents.
                unseen.push(SampledClient {
                    texture_id: shown.layers[index].texture_id,
                    generation: source.generation(),
                    source,
                });
            }
        }
        if drawn_count == 1
            && let Some(slot) = slots[drawn_index]
            && let Some(source) = slot.current.as_ref()
            && {
                let (width, height) = source.pixel_size();
                shown.fills_window(drawn_index, &slot.presentation, [width, height])
            }
        {
            let owned_native = matches!(
                source,
                ExternalTextureSource::Dmabuf {
                    buffer_guard: Some(guard),
                    ..
                } if guard.owned_native().is_some()
            );
            if owned_native {
                return Err("replay native window requires GLES conversion");
            }
            let (width, height) = source.pixel_size();
            let input = shown.layers[drawn_index].texture_id;
            let source = source.clone();
            let presentation = shown.presentation_for_buffer([width, height]);
            drop(sources);
            let placement = Placement::new(bounds, (width, height), presentation.as_ref())
                .ok_or("replay native window placement")?;
            let grade = self.composer_grade(texture_id, &source);
            return Ok(Client::Image {
                look: grade.and_then(|grade| grade.look),
                placement,
                sampled: SampledClient {
                    texture_id: input,
                    generation: source.generation(),
                    source,
                },
                unseen,
            });
        }
        if !self.composer_layered || drawn_count > LAYERED_DRAW_LIMIT {
            return Err("replay native window requires multiple layers");
        }
        let size = (shown.width, shown.height);
        let mut layers = Vec::with_capacity(drawn_count);
        for index in 0..count {
            if !drawn[index] {
                continue;
            }
            let slot = slots[index].ok_or("replay native window missing slot")?;
            let source = slot
                .current
                .as_ref()
                .ok_or("replay native window missing source")?;
            let owned_native = matches!(
                source,
                ExternalTextureSource::Dmabuf {
                    buffer_guard: Some(guard),
                    ..
                } if guard.owned_native().is_some()
            );
            if owned_native {
                return Err("replay native window requires GLES conversion");
            }
            if !reproduces_presentation(&slot.presentation) {
                return Err("replay native window presentation");
            }
            let layer = &shown.layers[index];
            let source_rect = layer.source;
            let [x, y, width, height] = crate::wayland_frontend::canvas_rect_to_buffer(
                Some(&slot.presentation),
                [
                    source_rect.x,
                    source_rect.y,
                    source_rect.width,
                    source_rect.height,
                ],
            );
            let presented_layer = NativeWindowLayer {
                source: ClientRect::new(x, y, width, height)
                    .ok_or("replay native window presentation")?,
                ..layer.clone()
            };
            let (bw, bh) = source.pixel_size();
            let buffer = [bw, bh];
            let (Some(vertices), Some(limits)) = (
                shown.vertices(&presented_layer, buffer),
                presented_layer.sample_limits(buffer),
            ) else {
                return Err("replay native window layer placement");
            };
            let [upper_left, upper_right, lower_left, lower_right] = vertices;
            let source = source.clone();
            layers.push(super::stagecraft::MergedLayer {
                sampled: SampledClient {
                    texture_id: layer.texture_id,
                    generation: source.generation(),
                    source,
                },
                quad: [
                    upper_left.position[0],
                    upper_left.position[1],
                    lower_right.position[0],
                    lower_right.position[1],
                ],
                uv: [upper_left.uv, upper_right.uv, lower_left.uv],
                limits,
                opacity: presented_layer.opacity,
                history: DamageHistory::default(),
            });
        }
        let presentation = shown.presentation;
        drop(sources);
        let placement = Placement::new(bounds, size, presentation.as_ref())
            .ok_or("replay native window placement")?;
        Ok(Client::Merged {
            placement,
            merged: super::stagecraft::MergedClient {
                texture_id,
                app: self.texture_app(texture_id),
                size,
                layers,
                unseen,
            },
            look: self.app_look(texture_id),
        })
    }

    fn composer_merged_window(
        &self,
        texture_id: i64,
        bounds: denial_flutter_engine::scene::Rect,
    ) -> Result<super::stagecraft::Client, super::stagecraft::Decline> {
        use super::stagecraft::{Client, MergedClient, MergedLayer, Placement, SampledClient};
        let plan = lock(&self.native_clients)
            .registry
            .get(texture_id)
            .ok_or("native window plan")?;
        let count = plan.plan.layers.len();
        if count <= MAX_STACK_LAYERS {
            let sources = lock(&self.external_texture_sources);
            let mut slots: [Option<&ExternalTextureSlot>; MAX_STACK_LAYERS] =
                [None; MAX_STACK_LAYERS];
            let mut placed = None;
            let mut current = [false; MAX_STACK_LAYERS];
            for (index, layer) in plan.plan.layers.iter().enumerate() {
                let slot = sources
                    .get(&layer.texture_id)
                    .filter(|slot| slot.current.is_some());
                slots[index] = slot;
                current[index] = match slot {
                    None => false,
                    // A hidden surface's transparent pixel: nothing to draw.
                    Some(slot)
                        if slot
                            .current
                            .as_ref()
                            .is_some_and(ExternalTextureSource::shows_nothing) =>
                    {
                        false
                    }
                    Some(slot) => match slot
                        .layer
                        .filter(|placement| *placement != layer.placement())
                    {
                        None => true,
                        Some(placement) => placed
                            .get_or_insert_with(|| plan.plan.clone())
                            .place(index, placement),
                    },
                };
            }
            let shown = placed.as_ref().unwrap_or(&plan.plan);
            let mut drawn = [false; MAX_STACK_LAYERS];
            let (drawn_count, drawn_index) =
                compute_drawn_stack(&shown.layers, &current[..count], &mut drawn[..count]);
            if drawn_count == 1
                && let Some(slot) = slots[drawn_index]
                && let Some(source) = slot.current.as_ref()
                && {
                    let (width, height) = source.pixel_size();
                    shown.fills_window(drawn_index, &slot.presentation, [width, height])
                }
            {
                let input = shown.layers[drawn_index].texture_id;
                let source = source.clone();
                let (width, height) = source.pixel_size();
                let presentation = shown.presentation_for_buffer([width, height]);
                let mut unseen = Vec::new();
                for index in 0..count {
                    if !drawn[index]
                        && let Some(slot) = slots[index]
                        && let Some(covered_source) = slot.current.clone()
                    {
                        unseen.push(SampledClient {
                            texture_id: shown.layers[index].texture_id,
                            generation: covered_source.generation(),
                            source: covered_source,
                        });
                    }
                }
                drop(sources);
                let grade = self.composer_grade(texture_id, &source);
                let mut client =
                    self.composer_sampled(input, source, presentation.as_ref(), grade, bounds)?;
                if let Client::Image {
                    unseen: ref mut slot_unseen,
                    ..
                } = client
                {
                    *slot_unseen = unseen;
                } else {
                    let covered = unseen
                        .into_iter()
                        .map(|sample| NativeInputSample {
                            texture_id: sample.texture_id,
                            generation: sample.generation,
                            feedback: sample.source.feedback(),
                        })
                        .collect();
                    // Nothing reads the buffers it covers: they are shown as far as
                    // they can be.
                    self.finish_native_samples(covered);
                }
                return Ok(client);
            }
            let size = (shown.width, shown.height);
            let needs_history = !self.composer_layered || drawn_count > LAYERED_DRAW_LIMIT;
            let mut layers = Vec::with_capacity(drawn_count);
            let mut unseen = Vec::new();
            for index in 0..count {
                let Some(slot) = slots[index] else {
                    continue;
                };
                let Some(source) = slot.current.clone() else {
                    continue;
                };
                let layer = &shown.layers[index];
                if !drawn[index] {
                    // A covered layer waits for no sample: its buffer counts as shown.
                    unseen.push(SampledClient {
                        texture_id: layer.texture_id,
                        generation: source.generation(),
                        source,
                    });
                    continue;
                }
                if !reproduces_presentation(&slot.presentation) {
                    return Err("native window presentation");
                }
                let source_rect = layer.source;
                let [x, y, width, height] = crate::wayland_frontend::canvas_rect_to_buffer(
                    Some(&slot.presentation),
                    [
                        source_rect.x,
                        source_rect.y,
                        source_rect.width,
                        source_rect.height,
                    ],
                );
                let presented_layer = NativeWindowLayer {
                    source: ClientRect::new(x, y, width, height)
                        .ok_or("native window presentation")?,
                    ..layer.clone()
                };
                let buffer = match &source {
                    ExternalTextureSource::Dmabuf { dmabuf, .. } => {
                        [dmabuf.width() as u32, dmabuf.height() as u32]
                    }
                    ExternalTextureSource::Shm(frame) => [frame.width(), frame.height()],
                };
                let sampled = SampledClient {
                    texture_id: layer.texture_id,
                    generation: source.generation(),
                    source,
                };
                // As the GLES pass: a layer it cannot place is not drawn, and
                // its buffer still counts as shown.
                let (Some(vertices), Some(limits)) = (
                    shown.vertices(&presented_layer, buffer),
                    presented_layer.sample_limits(buffer),
                ) else {
                    unseen.push(sampled);
                    continue;
                };
                let [upper_left, upper_right, lower_left, lower_right] = vertices;
                layers.push(MergedLayer {
                    sampled,
                    quad: [
                        upper_left.position[0],
                        upper_left.position[1],
                        lower_right.position[0],
                        lower_right.position[1],
                    ],
                    uv: [upper_left.uv, upper_right.uv, lower_left.uv],
                    limits,
                    opacity: presented_layer.opacity,
                    history: if needs_history {
                        slot.history.clone()
                    } else {
                        DamageHistory::default()
                    },
                });
            }
            let presentation = shown.presentation;
            drop(sources);
            return Ok(Client::Merged {
                placement: Placement::new(bounds, size, presentation.as_ref())
                    .ok_or("native window placement")?,
                merged: MergedClient {
                    texture_id,
                    app: self.texture_app(texture_id),
                    size,
                    layers,
                    unseen,
                },
                look: self.app_look(texture_id),
            });
        }
        let snapshot = self
            .snapshot_inputs(texture_id, true)
            .ok_or("native window plan")?;
        if let Some((input, source)) = snapshot.direct() {
            let source = source.clone();
            let (width, height) = source.pixel_size();
            let presentation = snapshot.shown().presentation_for_buffer([width, height]);
            // Nothing reads the buffers it covers: they are shown as far as
            // they can be.
            self.finish_native_samples(Self::native_samples(&snapshot.covered));
            let grade = self.composer_grade(texture_id, &source);
            return self.composer_sampled(input, source, presentation.as_ref(), grade, bounds);
        }
        let presentation = snapshot.shown().presentation;
        self.composer_merged_from_snapshot(texture_id, bounds, presentation, snapshot)
    }

    fn composer_merged_from_snapshot(
        &self,
        texture_id: i64,
        bounds: denial_flutter_engine::scene::Rect,
        placement: Option<denial_flutter_engine::ExternalTexturePresentation>,
        snapshot: NativeSnapshot,
    ) -> Result<super::stagecraft::Client, super::stagecraft::Decline> {
        use super::stagecraft::{Client, MergedClient, MergedLayer, Placement, SampledClient};
        // Layers that are not drawn are left out of both.
        let presented = snapshot
            .shown()
            .presented(&snapshot.presentations)
            .ok_or("native window presentation")?;
        let NativeSnapshot {
            inputs,
            covered,
            histories,
            ..
        } = snapshot;
        if presented.layers.len() != inputs.len() {
            return Err("native window inputs");
        }
        let size = (presented.width, presented.height);
        let mut layers = Vec::with_capacity(inputs.len());
        // A covered layer waits for no sample: its buffer counts as shown.
        let mut unseen = covered
            .into_iter()
            .map(|(texture_id, source)| SampledClient {
                texture_id,
                generation: source.generation(),
                source,
            })
            .collect::<Vec<_>>();
        let mut histories = histories.into_iter();
        for (layer, (input_id, source)) in presented.layers.iter().zip(inputs) {
            let history = histories.next().unwrap_or_default();
            let buffer = match &source {
                ExternalTextureSource::Dmabuf { dmabuf, .. } => {
                    [dmabuf.width() as u32, dmabuf.height() as u32]
                }
                ExternalTextureSource::Shm(frame) => [frame.width(), frame.height()],
            };
            let sampled = SampledClient {
                texture_id: input_id,
                generation: source.generation(),
                source,
            };
            // As the GLES pass: a layer it cannot place is not drawn, and
            // its buffer still counts as shown.
            let (Some(vertices), Some(limits)) = (
                presented.vertices(layer, buffer),
                layer.sample_limits(buffer),
            ) else {
                unseen.push(sampled);
                continue;
            };
            let [upper_left, upper_right, lower_left, lower_right] = vertices;
            layers.push(MergedLayer {
                sampled,
                quad: [
                    upper_left.position[0],
                    upper_left.position[1],
                    lower_right.position[0],
                    lower_right.position[1],
                ],
                uv: [upper_left.uv, upper_right.uv, lower_left.uv],
                limits,
                opacity: layer.opacity,
                history,
            });
        }
        Ok(Client::Merged {
            placement: Placement::new(bounds, size, placement.as_ref())
                .ok_or("native window placement")?,
            merged: MergedClient {
                texture_id,
                app: self.texture_app(texture_id),
                size,
                layers,
                unseen,
            },
            look: self.app_look(texture_id),
        })
    }
    /// What a merged image owes the buffers it shows: those drawn into it
    /// and those its opaque layers cover, which wait for no sample of
    /// their own.
    fn native_samples(buffers: &[(i64, ExternalTextureSource)]) -> Vec<NativeInputSample> {
        buffers
            .iter()
            .map(|(texture_id, source)| NativeInputSample {
                texture_id: *texture_id,
                generation: source.generation(),
                feedback: source.feedback(),
            })
            .collect()
    }
    pub(super) fn prepare_native_without_gl(
        &self,
        texture_id: i64,
    ) -> Option<PreparedExternalTexture> {
        if texture_id == crate::flutter_runtime::cursor_scene::TEXTURE
            && self.direct_cursor().is_some()
        {
            return None;
        }
        let snapshot = self.native_snapshot(texture_id, false)?;
        // A buffer sampled as it is takes the GL path, as the cursor's.
        if snapshot.direct().is_some() {
            return None;
        }
        self.cached_native(texture_id, &snapshot)
    }
    /// The merged image of `snapshot`, when the last merge drew exactly it.
    fn cached_native(
        &self,
        texture_id: i64,
        snapshot: &NativeSnapshot,
    ) -> Option<PreparedExternalTexture> {
        let keys = snapshot
            .inputs
            .iter()
            .map(|(_, source)| PixelIdentity::new(source))
            .collect::<Vec<_>>();
        let mut state = lock(&self.native_clients);
        let image = state.images.get(&texture_id)?;
        if !image.matches(snapshot, &keys) {
            return None;
        }
        let permit = self.external_texture_resource_budget.try_acquire()?;
        let buffer = ExternalBufferGuard::OwnedNative {
            storage: Arc::clone(&image.storage),
        };
        let prepared = PreparedExternalTexture {
            texture_id,
            source_generation: image.storage.allocation_id,
            feedback: None,
            color: None,
            width: image.width,
            height: image.height,
            name: image.binding.texture(),
            external: false,
            resource: ExternalTextureLeaseResource::Dmabuf {
                _binding: Arc::clone(&image.binding),
                _buffer_guard: Some(buffer.clone()),
                _resource_permit: permit,
            },
            sampled_buffer: Some(buffer),
            native_samples: Self::native_samples(&snapshot.inputs)
                .into_iter()
                .chain(Self::native_samples(&snapshot.covered))
                .collect(),
        };
        state.hits = state.hits.saturating_add(1);
        if state.hits == 1 {
            info!(
                texture_id,
                "native client merged image reused without GLES work"
            );
        }
        Some(prepared)
    }
    /// Lazily initializes `NativeWindowPool` and `NativeWindowGl` on the raster
    /// thread with the raster GLES context current when a GLES fallback merge is
    /// first needed under Stagecraft Vulkan.
    fn ensure_native_gles_pass(&self) -> Result<Arc<NativeWindowPool>, String> {
        {
            let state = lock(&self.native_clients);
            match state.gles_init {
                GlesPassInit::Ready => {
                    return state
                        .pool
                        .clone()
                        .ok_or_else(|| "native pool unavailable".to_owned());
                }
                GlesPassInit::Unavailable | GlesPassInit::Failed => {
                    return Err("native pool unavailable".into());
                }
                GlesPassInit::Deferred => {}
            }
        }
        let egl_display = {
            let context = lock(&self.render_context);
            if !context.is_current() {
                return Err("native GLES pass requires the raster context".into());
            }
            context.display().clone()
        };
        let gl = self
            .ensure_gl()
            .map_err(|error| format!("native GLES pass procs unavailable: {error}"))?;
        let initialized = init_native_gles_pass(&egl_display, gl, &self.display);
        let mut state = lock(&self.native_clients);
        match initialized {
            Ok((pool, mut pass, probe_modifier)) => {
                if matches!(state.gles_init, GlesPassInit::Deferred) {
                    state.pool = Some(Arc::clone(&pool));
                    state.pass = Some(pass);
                    state.probe_modifier = Some(probe_modifier);
                    state.gles_init = GlesPassInit::Ready;
                    Ok(pool)
                } else {
                    pass.destroy();
                    state
                        .pool
                        .clone()
                        .ok_or_else(|| "native pool unavailable".to_owned())
                }
            }
            Err(error) => {
                warn!(%error, "native client GLES composition unavailable; keeping surface trees");
                if matches!(state.gles_init, GlesPassInit::Deferred) {
                    state.gles_init = GlesPassInit::Failed;
                }
                Err(error.to_string())
            }
        }
    }

    pub(super) fn prepare_native_with_gl(
        &self,
        texture_id: i64,
    ) -> Option<PreparedExternalTexture> {
        if texture_id == crate::flutter_runtime::cursor_scene::TEXTURE
            && let Some((id, source, _)) = self.direct_cursor()
        {
            let mut prepared = self.prepare_source_with_gl(id, source)?;
            prepared.native_samples.push(NativeInputSample {
                texture_id: id,
                generation: prepared.source_generation,
                feedback: prepared.feedback.take(),
            });
            prepared.texture_id = texture_id;
            return Some(prepared);
        }
        // None: the window left native composition after this frame was
        // scheduled.
        let snapshot = self.native_snapshot(texture_id, false)?;
        if let Some((input, source)) = snapshot.direct()
            && let Some(mut prepared) = self.prepare_source_with_gl(input, source.clone())
        {
            prepared.native_samples.push(NativeInputSample {
                texture_id: input,
                generation: prepared.source_generation,
                feedback: prepared.feedback.take(),
            });
            prepared
                .native_samples
                .extend(Self::native_samples(&snapshot.covered));
            prepared.texture_id = texture_id;
            // The merged image this replaces goes back to the pool.
            lock(&self.native_clients).images.remove(&texture_id);
            return Some(prepared);
        }
        if let Some(prepared) = self.cached_native(texture_id, &snapshot) {
            return Some(prepared);
        }
        let covered = Self::native_samples(&snapshot.covered);
        let presented = snapshot.shown().presented(&snapshot.presentations);
        let NativeSnapshot {
            plan,
            placed,
            inputs,
            presentations,
            ..
        } = snapshot;
        let result = (|| -> Result<PreparedExternalTexture, String> {
            let presented = presented.ok_or("native client input presentation is not a crop")?;
            if lock(&self.native_clients).disabled.contains(&texture_id) {
                return Err("native window already disabled".into());
            }
            let pool = self.ensure_native_gles_pass()?;
            // Reclaim retired output BOs only after their final EGL/image
            // owner, then retain their storage through the next reader fence.
            self.destroy_retired_external_bindings();
            let storage = pool
                .acquire([plan.plan.width, plan.plan.height])
                .map_err(|e| e.to_string())?
                .ok_or("native target byte budget exhausted")?;
            let source = ExternalTextureSource::Dmabuf {
                dmabuf: storage.dmabuf().clone(),
                buffer_guard: Some(ExternalBufferGuard::OwnedNative {
                    storage: Arc::clone(&storage),
                }),
                revision: storage.allocation_id,
                feedback: None,
                color: None,
                opaque: false,
            };
            let mut output = self
                .prepare_source_with_gl(texture_id, source)
                .ok_or("native output EGL import failed")?;
            let keys = inputs
                .iter()
                .map(|(_, source)| PixelIdentity::new(source))
                .collect::<Vec<_>>();
            let scene = crate::output_color::scene_encoding();
            if inputs
                .iter()
                .any(|(_, source)| source.color().is_some_and(|color| color.needs_pass(scene)))
            {
                return Err("a native client input needs color conversion".into());
            }
            let mut prepared_inputs = Vec::with_capacity(inputs.len());
            let mut draw_inputs = Vec::with_capacity(inputs.len());
            for (input_texture_id, source) in inputs {
                let input = self
                    .prepare_source_with_gl(input_texture_id, source)
                    .ok_or("native client input import failed")?;
                // The merge samples 2D textures; the engine draws an
                // external one itself, as its own layer.
                if input.external {
                    return Err("a native client input is an external texture".into());
                }
                draw_inputs.push(NativeWindowInput {
                    texture_id: input_texture_id,
                    name: input.name,
                    size: [input.width as u32, input.height as u32],
                });
                prepared_inputs.push(input);
            }
            // A failing pass may have submitted partial GPU reads/writes.
            // Pin all sources and the destination before any drawing starts.
            for input in prepared_inputs.iter().chain(std::iter::once(&output)) {
                if let Some(buffer) = &input.sampled_buffer {
                    self.record_sampled_buffer(
                        input.texture_id,
                        input.source_generation,
                        buffer.clone(),
                    );
                }
            }
            let draws = {
                let mut state = lock(&self.native_clients);
                state
                    .pass
                    .as_mut()
                    .ok_or("native GLES pass unavailable")?
                    .render(&presented, &draw_inputs, output.name)?
            };
            let binding = output.resource.binding();
            output.native_samples = prepared_inputs
                .iter()
                .map(|input| NativeInputSample {
                    texture_id: input.texture_id,
                    generation: input.source_generation,
                    feedback: input.feedback.clone(),
                })
                .chain(covered)
                .collect();
            let modifier = storage.dmabuf().format().modifier;
            let mut state = lock(&self.native_clients);
            state.images.insert(
                texture_id,
                ClientImage {
                    plan_revision: plan.revision,
                    placed: placed.map(|plan| plan.layers),
                    inputs: keys,
                    presentations,
                    binding,
                    storage,
                    width: output.width,
                    height: output.height,
                },
            );
            state.misses = state.misses.saturating_add(1);
            state.draws = state.draws.saturating_add(draws as u64);
            if state.misses == 1 {
                info!(
                    texture_id,
                    width = output.width,
                    height = output.height,
                    draws,
                    ?modifier,
                    live_bytes = pool.live_bytes(),
                    "native client surface tree merged on raster context"
                );
            }
            super::super::super::native_window::warn_window_copied(
                texture_id,
                self.texture_app(texture_id).as_deref(),
                output.native_samples.len(),
                (plan.plan.width, plan.plan.height),
                "GLES",
            );
            Ok(output)
        })();
        match result {
            Ok(output) => Some(output),
            Err(reason) => {
                let mut state = lock(&self.native_clients);
                if state.disabled.insert(texture_id) {
                    warn!(texture_id,%reason,"native client composition disabled for window; republishing original surface tree");
                    self.native_fallback_pending.store(true, Ordering::Release);
                    drop(state);
                    self.notify_frame_ready();
                }
                None
            }
        }
    }
    pub(super) fn finish_native_samples(&self, mut samples: Vec<NativeInputSample>) {
        if samples.is_empty() {
            return;
        }
        {
            let mut sampled_feedback = None;
            for sample in &mut samples {
                if let Some(feedback) = sample.feedback.take().filter(|token| token.pending()) {
                    let sampled =
                        sampled_feedback.get_or_insert_with(|| lock(&self.raster_sampled_feedback));
                    if !sampled.iter().any(|token| token.same(&feedback)) {
                        sampled.push(feedback);
                    }
                }
            }
        }
        let mut sampled_queued = Vec::new();
        {
            let mut sources = lock(&self.external_texture_sources);
            for sample in samples {
                if let Some(slot) = sources.get_mut(&sample.texture_id)
                    && slot.mark_sampled(sample.generation)
                {
                    sampled_queued.push(sample.texture_id);
                }
            }
        }
        if !sampled_queued.is_empty() {
            self.note_sampled_queued_textures(sampled_queued);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn equal_revision_on_different_shm_storage_does_not_reuse_pixels() {
        let a = ShmTextureFrame::new_owned(1, 1, 7, vec![1, 2, 3, 4]).unwrap();
        let b = ShmTextureFrame::new_owned(1, 1, 7, vec![4, 3, 2, 1]).unwrap();
        let key = PixelIdentity::new(&ExternalTextureSource::Shm(a.clone()));
        assert!(key.same(&PixelIdentity::new(&ExternalTextureSource::Shm(a.clone()))));
        assert!(!key.same(&PixelIdentity::new(&ExternalTextureSource::Shm(b))));
        let mut revised = a;
        revised.revision += 1;
        assert!(!key.same(&PixelIdentity::new(&ExternalTextureSource::Shm(revised))));
    }
}
