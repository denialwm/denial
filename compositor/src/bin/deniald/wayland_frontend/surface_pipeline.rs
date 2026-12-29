//! Surface commit ingestion, snapshot publication, and Flutter scene projection.

use super::managed_window::ManagedWindow;
use super::*;
use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[derive(Default)]
struct PublishedSurfaceAlpha(Option<u32>);

const PUBLISHED_ALPHA_NONE: u64 = u64::MAX;

const fn encode_published_alpha(alpha: Option<u32>) -> u64 {
    match alpha {
        Some(value) => value as u64,
        None => PUBLISHED_ALPHA_NONE,
    }
}

struct PublishedSingleSurface {
    valid: AtomicBool,
    alpha: AtomicU64,
}

impl Default for PublishedSingleSurface {
    fn default() -> Self {
        Self {
            valid: AtomicBool::new(false),
            alpha: AtomicU64::new(PUBLISHED_ALPHA_NONE),
        }
    }
}

/// Buffer identities/revisions deliberately do not participate: only changes
/// to the ordered sampling description require rebuilding Flutter's layers.
#[derive(Clone, Debug, PartialEq)]
struct SurfaceTreeEntry {
    surface: ObjectId,
    parent: Option<ObjectId>,
    view: Option<smithay::backend::renderer::utils::SurfaceView>,
    buffer_size: Option<Size<i32, smithay::utils::Buffer>>,
    scale: i32,
    transform: Transform,
    alpha: Option<u32>,
    opaque: Vec<Rectangle<i32, Logical>>,
}

#[derive(Default)]
struct PublishedSurfaceTree {
    entries: Vec<SurfaceTreeEntry>,
}

impl PublishedSurfaceTree {
    #[allow(clippy::too_many_arguments)]
    fn visit(
        &mut self,
        index: usize,
        changed: &mut bool,
        surface: ObjectId,
        parent: &Option<ObjectId>,
        view: Option<smithay::backend::renderer::utils::SurfaceView>,
        buffer_size: Option<Size<i32, smithay::utils::Buffer>>,
        scale: i32,
        transform: Transform,
        alpha: Option<u32>,
        opaque: &[Rectangle<i32, Logical>],
    ) {
        if !*changed
            && let Some(existing) = self.entries.get(index)
            && existing.surface == surface
            && &existing.parent == parent
            && existing.view == view
            && existing.buffer_size == buffer_size
            && existing.scale == scale
            && existing.transform == transform
            && existing.alpha == alpha
            && existing.opaque.as_slice() == opaque
        {
            return;
        }
        *changed = true;
        if let Some(existing) = self.entries.get_mut(index) {
            existing.surface = surface;
            existing.parent = parent.clone();
            existing.view = view;
            existing.buffer_size = buffer_size;
            existing.scale = scale;
            existing.transform = transform;
            existing.alpha = alpha;
            existing.opaque.clear();
            existing.opaque.extend_from_slice(opaque);
        } else {
            self.entries.push(SurfaceTreeEntry {
                surface,
                parent: parent.clone(),
                view,
                buffer_size,
                scale,
                transform,
                alpha,
                opaque: opaque.to_vec(),
            });
        }
    }

    fn finish(&mut self, count: usize, changed: bool) -> bool {
        if count < self.entries.len() {
            self.entries.truncate(count);
            true
        } else {
            changed
        }
    }

    #[cfg(test)]
    fn update(&mut self, entries: Vec<SurfaceTreeEntry>) -> bool {
        let mut changed = false;
        let mut index = 0;
        for entry in entries {
            self.visit(
                index,
                &mut changed,
                entry.surface,
                &entry.parent,
                entry.view,
                entry.buffer_size,
                entry.scale,
                entry.transform,
                entry.alpha,
                &entry.opaque,
            );
            index += 1;
        }
        self.finish(index, changed)
    }
}

pub(super) fn surface_tree_metadata_changed(surface: &WlSurface) -> bool {
    // A desynchronized child can commit independently. Inspect its entire
    // root so sibling reorders (which have no Smithay callback) are observed.
    let mut root = surface.clone();
    while let Some(parent) = get_parent(&root) {
        root = parent;
    }
    let (tree, single_surface) = with_states(&root, |states| {
        states
            .data_map
            .insert_if_missing_threadsafe(|| {
                Arc::new(Mutex::new(PublishedSurfaceTree::default()))
            });
        states
            .data_map
            .insert_if_missing_threadsafe(|| Arc::new(PublishedSingleSurface::default()));
        (
            Arc::clone(
                states
                    .data_map
                    .get::<Arc<Mutex<PublishedSurfaceTree>>>()
                    .expect("inserted above"),
            ),
            Arc::clone(
                states
                    .data_map
                    .get::<Arc<PublishedSingleSurface>>()
                    .expect("inserted above"),
            ),
        )
    });
    let mut previous = tree.lock().unwrap_or_else(|p| p.into_inner());
    let mut index = 0;
    let mut changed = false;
    with_surface_tree_upward(
        &root,
        None::<ObjectId>,
        |surface, _, _| TraversalAction::DoChildren(Some(surface.id())),
        |surface, states, parent| {
            // Smithay holds the surface-tree lock during this callback.
            // Read the provided state and traversal parent directly; calling
            // with_states/get_parent here would recursively acquire that lock.
            let alpha = states
                .cached_state
                .get::<AlphaModifierSurfaceCachedState>()
                .current()
                .multiplier();
            let surface_id = surface.id();
            if let Some(state) = states.data_map.get::<RendererSurfaceStateUserData>() {
                let state = state.lock().unwrap_or_else(|p| p.into_inner());
                previous.visit(
                    index,
                    &mut changed,
                    surface_id,
                    parent,
                    state.view(),
                    state
                        .buffer()
                        .and_then(|buffer| smithay::backend::renderer::buffer_dimensions(buffer)),
                    state.buffer_scale(),
                    state.buffer_transform(),
                    alpha,
                    state.opaque_regions().unwrap_or_default(),
                );
            } else {
                previous.visit(
                    index,
                    &mut changed,
                    surface_id,
                    parent,
                    None,
                    None,
                    1,
                    Transform::Normal,
                    alpha,
                    &[],
                );
            }
            index += 1;
        },
        |_, _, _| true,
    );
    let changed = previous.finish(index, changed);
    if previous.entries.len() == 1 && previous.entries[0].surface == root.id() {
        single_surface.alpha.store(
            encode_published_alpha(previous.entries[0].alpha),
            Ordering::Release,
        );
        single_surface.valid.store(true, Ordering::Release);
    } else {
        single_surface.valid.store(false, Ordering::Release);
    }
    changed
}

const fn layer_shell_content_kind(layer: WlrLayer) -> WindowContentKind {
    match layer {
        WlrLayer::Background => WindowContentKind::LayerShellBackground,
        WlrLayer::Bottom => WindowContentKind::LayerShellBottom,
        WlrLayer::Top => WindowContentKind::LayerShellTop,
        WlrLayer::Overlay => WindowContentKind::LayerShellOverlay,
    }
}

const fn client_surface_content_kind(x11_override_redirect: bool) -> WindowContentKind {
    if x11_override_redirect {
        WindowContentKind::PopupSurface
    } else {
        WindowContentKind::SurfaceTree
    }
}

#[cfg(test)]
mod client_surface_content_kind_tests {
    use super::*;

    #[test]
    fn x11_override_redirect_normalizes_to_popup_surface() {
        assert_eq!(
            client_surface_content_kind(true),
            WindowContentKind::PopupSurface
        );
        assert_eq!(
            client_surface_content_kind(false),
            WindowContentKind::SurfaceTree
        );
    }
}

fn surface_crop_to_buffer(
    source: Rectangle<f64, Logical>,
    scale: f64,
    transform: Transform,
    logical_size: Size<f64, Logical>,
) -> Rectangle<f64, smithay::utils::Buffer> {
    // Flutter displays the inverse Wayland buffer transform. Smithay's
    // rectangle conversion rotates in the opposite direction to that mapping;
    // invert it when recovering raw texture coordinates from the viewport.
    source.to_buffer(scale, transform.invert(), &logical_size)
}

/// Dart lays a texture out from its published buffer size and source crop,
/// while the engine samples whichever buffer is current when it rasterizes.
/// A surface's rectangle in its tree, unrounded: a subsurface with an exact
/// placement takes its rectangle on the parent's grid, any other surface its
/// whole-pixel offset from the parent's unrounded origin.
fn exact_rect(
    surface: &WlSurface,
    root: &WlSurface,
    states: &smithay::wayland::compositor::SurfaceData,
    view: &smithay::backend::renderer::utils::SurfaceView,
    parent: &SurfaceTreeContext,
) -> (Point<f64, Logical>, Size<f64, Logical>) {
    let (origin, size) = parent.exact;
    if surface != root
        && size.w > 0.0
        && size.h > 0.0
        && let Some(rect) = super::exact_placement::current(states)
    {
        return rect.place(origin, size);
    }
    let factor = super::app_scale::factor(surface);
    if factor > 1.0 {
        let offset = if surface == root {
            view.offset.to_f64()
        } else {
            super::app_scale::exact_logical_point(view.offset, factor)
        };
        return (
            origin + offset,
            super::app_scale::exact_logical_size(view.dst, factor),
        );
    }
    (origin + view.offset.to_f64(), view.dst.to_f64())
}

/// Clients that crop an over-allocated buffer through wp_viewport (Chromium
/// does during and after interactive resizes) reallocate without changing the
/// visible size, so one buffer could be stretched into another's layout.
/// Publish such a texture as a virtual canvas of its crop instead: the engine
/// reads the crop together with the buffer it samples, and the published
/// layout no longer depends on the allocation size.
fn cropped_buffer_canvas(
    source: Rectangle<f64, smithay::utils::Buffer>,
    transform: Transform,
    buffer_width: u32,
    buffer_height: u32,
) -> Option<denial_flutter_engine::ExternalTexturePresentation> {
    let [x, y, width, height] = [source.loc.x, source.loc.y, source.size.w, source.size.h];
    // Fractional and transformed crops keep the established sampling path.
    let integral = [x, y, width, height]
        .iter()
        .all(|value| value.is_finite() && (value - value.round()).abs() < 1e-6);
    let buffer_width = f64::from(buffer_width);
    let buffer_height = f64::from(buffer_height);
    let cropped = integral
        && transform == Transform::Normal
        && width > 0.0
        && height > 0.0
        && x >= 0.0
        && y >= 0.0
        && x + width <= buffer_width
        && y + height <= buffer_height
        && (x, y, width, height) != (0.0, 0.0, buffer_width, buffer_height);
    cropped.then(|| denial_flutter_engine::ExternalTexturePresentation {
        struct_size: std::mem::size_of::<denial_flutter_engine::ExternalTexturePresentation>(),
        width,
        height,
        source: [x, y, width, height],
        destination: [0.0, 0.0, width, height],
        // An empty background adds no draw to the engine's canvas.
        ..Default::default()
    })
}

/// The visible part of a popup root surface, from its xdg window geometry.
/// Clients such as Chromium draw menu shadows inside the popup surface and
/// declare the menu itself as window geometry; Flutter confines translucent
/// materials to it. xdg-shell clamps the geometry to the surface, and a
/// geometry covering the complete surface carries no information.
fn popup_visible_geometry(
    declared: Option<Rectangle<i32, Logical>>,
    surface_size: Size<i32, Logical>,
) -> Option<WindowGeometry> {
    let surface = Rectangle::from_size(surface_size);
    let visible = declared?.intersection(surface)?;
    (!visible.is_empty() && visible != surface).then(|| WindowGeometry {
        x: f64::from(visible.loc.x),
        y: f64::from(visible.loc.y),
        width: f64::from(visible.size.w),
        height: f64::from(visible.size.h),
    })
}

#[cfg(test)]
mod popup_visible_geometry_tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn shadow_margins_publish_the_declared_menu() {
        assert_eq!(
            popup_visible_geometry(Some(rect(12, 8, 200, 300)), (224, 324).into()),
            Some(WindowGeometry {
                x: 12.0,
                y: 8.0,
                width: 200.0,
                height: 300.0,
            })
        );
    }

    #[test]
    fn undeclared_or_complete_geometry_publishes_nothing() {
        assert_eq!(popup_visible_geometry(None, (224, 324).into()), None);
        assert_eq!(
            popup_visible_geometry(Some(rect(0, 0, 224, 324)), (224, 324).into()),
            None
        );
        assert_eq!(
            popup_visible_geometry(Some(rect(0, 0, 0, 0)), (224, 324).into()),
            None
        );
    }

    #[test]
    fn geometry_is_clamped_to_the_surface() {
        assert_eq!(
            popup_visible_geometry(Some(rect(-4, 10, 100, 400)), (224, 324).into()),
            Some(WindowGeometry {
                x: 0.0,
                y: 10.0,
                width: 96.0,
                height: 314.0,
            })
        );
        assert_eq!(
            popup_visible_geometry(Some(rect(300, 10, 100, 100)), (224, 324).into()),
            None
        );
    }
}

/// Whether a surface hides what lies under it: shown at full opacity, with an
/// opaque region (`wl_surface.set_opaque_region`) that covers all it shows.
/// The Vulkan composer then leaves out what it covers even when the buffer's
/// format carries alpha.
fn surface_opaque(
    states: &smithay::wayland::compositor::SurfaceData,
    renderer_state: &smithay::backend::renderer::utils::RendererSurfaceState,
) -> bool {
    let opacity = states
        .cached_state
        .get::<AlphaModifierSurfaceCachedState>()
        .current()
        .multiplier_f32()
        .unwrap_or(1.0);
    opacity == 1.0
        && renderer_state.view().is_some_and(|view| {
            renderer_state.opaque_regions().is_some_and(|regions| {
                Rectangle::from_size(view.dst)
                    .subtract_rects(regions.iter().copied())
                    .is_empty()
            })
        })
}

/// Maps a rectangle in a [`cropped_buffer_canvas`] back to buffer pixels.
pub(crate) fn canvas_rect_to_buffer(
    canvas: Option<&denial_flutter_engine::ExternalTexturePresentation>,
    rect: [f64; 4],
) -> [f64; 4] {
    let Some(canvas) = canvas.filter(|canvas| canvas.width > 0.0 && canvas.height > 0.0) else {
        return rect;
    };
    let sx = canvas.source[2] / canvas.width;
    let sy = canvas.source[3] / canvas.height;
    [
        canvas.source[0] + rect[0] * sx,
        canvas.source[1] + rect[1] * sy,
        rect[2] * sx,
        rect[3] * sy,
    ]
}

#[cfg(test)]
mod cropped_canvas_tests {
    use super::*;

    fn crop(x: f64, y: f64, w: f64, h: f64) -> Rectangle<f64, smithay::utils::Buffer> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn uncropped_buffers_keep_the_direct_image_path() {
        assert!(
            cropped_buffer_canvas(
                crop(0.0, 0.0, 1454.0, 1282.0),
                Transform::Normal,
                1454,
                1282
            )
            .is_none()
        );
    }

    #[test]
    fn over_allocated_buffer_publishes_its_crop_as_the_canvas() {
        // Chromium during an interactive resize: a 1792-row allocation shows 1283 rows.
        let canvas = cropped_buffer_canvas(
            crop(0.0, 0.0, 1454.0, 1283.0),
            Transform::Normal,
            1454,
            1792,
        )
        .expect("cropped buffer");
        assert_eq!((canvas.width, canvas.height), (1454.0, 1283.0));
        assert_eq!(canvas.source, [0.0, 0.0, 1454.0, 1283.0]);
        assert_eq!(canvas.destination, [0.0, 0.0, 1454.0, 1283.0]);
        assert_eq!(canvas.background, [0.0; 4]);
    }

    #[test]
    fn reallocation_without_a_visible_change_keeps_the_published_extent() {
        // Before: cropped 1792-row allocation. After: an exact 1318-row buffer.
        let before = cropped_buffer_canvas(
            crop(0.0, 0.0, 1454.0, 1318.0),
            Transform::Normal,
            1454,
            1792,
        )
        .expect("cropped buffer");
        assert!(
            cropped_buffer_canvas(
                crop(0.0, 0.0, 1454.0, 1318.0),
                Transform::Normal,
                1454,
                1318
            )
            .is_none()
        );
        // The exact buffer is published at its own size, which is the old canvas.
        assert_eq!((before.width, before.height), (1454.0, 1318.0));
    }

    #[test]
    fn offset_crops_map_back_to_buffer_pixels() {
        let canvas =
            cropped_buffer_canvas(crop(12.0, 30.0, 400.0, 26.0), Transform::Normal, 512, 64)
                .expect("cropped buffer");
        assert_eq!(
            canvas_rect_to_buffer(Some(&canvas), [0.0, 0.0, 400.0, 26.0]),
            [12.0, 30.0, 400.0, 26.0]
        );
        assert_eq!(
            canvas_rect_to_buffer(Some(&canvas), [10.0, 2.0, 100.0, 20.0]),
            [22.0, 32.0, 100.0, 20.0]
        );
        assert_eq!(
            canvas_rect_to_buffer(None, [10.0, 2.0, 100.0, 20.0]),
            [10.0, 2.0, 100.0, 20.0]
        );
    }

    #[test]
    fn fractional_transformed_and_out_of_bounds_crops_are_left_alone() {
        for (source, transform) in [
            (crop(0.0, 0.0, 100.5, 50.0), Transform::Normal),
            (crop(0.0, 0.0, 100.0, 50.0), Transform::_90),
            (crop(0.0, 0.0, 300.0, 50.0), Transform::Normal),
            (crop(-1.0, 0.0, 100.0, 50.0), Transform::Normal),
        ] {
            assert!(cropped_buffer_canvas(source, transform, 200, 100).is_none());
        }
    }
}

#[cfg(test)]
mod surface_crop_tests {
    use super::*;

    #[test]
    fn cropped_scaled_sources_round_trip_all_wayland_orientations() {
        let cases = [
            (Transform::Normal, (10.0, 7.0, 30.0, 20.0)),
            (Transform::_90, (53.0, 10.0, 20.0, 30.0)),
            (Transform::_180, (60.0, 53.0, 30.0, 20.0)),
            (Transform::_270, (7.0, 60.0, 20.0, 30.0)),
            (Transform::Flipped, (60.0, 7.0, 30.0, 20.0)),
            (Transform::Flipped90, (7.0, 10.0, 20.0, 30.0)),
            (Transform::Flipped180, (10.0, 53.0, 30.0, 20.0)),
            (Transform::Flipped270, (53.0, 60.0, 20.0, 30.0)),
        ];
        for (transform, (x, y, w, h)) in cases {
            let source = Rectangle::new((x / 2.0, y / 2.0).into(), (w / 2.0, h / 2.0).into());
            let area = transform.transform_size(Size::from((50.0, 40.0)));
            assert_eq!(
                surface_crop_to_buffer(source, 2.0, transform, area),
                Rectangle::new((10.0, 7.0).into(), (30.0, 20.0).into()),
                "{transform:?}",
            );
        }
    }
}

/// The top of a surface tree: a window's own surface, or a popup above it.
#[derive(Clone, Copy)]
pub(super) enum SurfaceTreeRoot {
    Window,
    Popup {
        parent_surface_id: u64,
        popup_surface_id: u64,
    },
}

/// Computes opaque rectangles of child subsurfaces stacked above `parent` in
/// `parent`'s buffer pixel coordinates (`[x, y, width, height]`).
///
/// Only applies when `parent` has `Transform::Normal` and an uncropped 1:1
/// viewport (`src == dst`), so logical offsets scale directly by
/// `parent.buffer_scale()`. Child subsurfaces placed below `parent`, unmapped
/// children, non-opaque children (`alpha < 1.0`), or exact-placed fractional
/// children are excluded conservatively.
fn opaque_child_occluders_in_buffer_coords(parent: &WlSurface) -> Vec<[i32; 4]> {
    if smithay::wayland::compositor::get_children(parent).is_empty() {
        return Vec::new();
    }
    let Some(parent_scale) = with_renderer_surface_state(parent, |state| {
        if state.buffer_transform() != Transform::Normal {
            return None;
        }
        let view = state.view()?;
        let uncropped = view.src.loc.x.abs() < 1e-6
            && view.src.loc.y.abs() < 1e-6
            && (view.src.size.w - f64::from(view.dst.w)).abs() < 1e-6
            && (view.src.size.h - f64::from(view.dst.h)).abs() < 1e-6;
        uncropped.then_some(state.buffer_scale().max(1))
    })
    .flatten() else {
        return Vec::new();
    };

    let parent_id = parent.id();
    let mut seen_parent = false;
    let mut occluders = Vec::new();
    with_surface_tree_upward(
        parent,
        (0i32, 0i32),
        |surface, states, &origin| {
            if surface.id() == parent_id {
                return TraversalAction::DoChildren((0, 0));
            }
            if super::exact_placement::current(states).is_some() {
                return TraversalAction::SkipChildren;
            }
            let Some(renderer_state) = states.data_map.get::<RendererSurfaceStateUserData>() else {
                return TraversalAction::SkipChildren;
            };
            let state = renderer_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.buffer().is_none() {
                return TraversalAction::SkipChildren;
            }
            let Some(view) = state.view() else {
                return TraversalAction::SkipChildren;
            };
            TraversalAction::DoChildren((
                origin.0.saturating_add(view.offset.x),
                origin.1.saturating_add(view.offset.y),
            ))
        },
        |surface, states, &origin| {
            if surface.id() == parent_id {
                seen_parent = true;
                return;
            }
            if !seen_parent || super::exact_placement::current(states).is_some() {
                return;
            }
            let opacity = states
                .cached_state
                .get::<AlphaModifierSurfaceCachedState>()
                .current()
                .multiplier_f32()
                .unwrap_or(1.0);
            if opacity != 1.0 {
                return;
            }
            let Some(renderer_state) = states.data_map.get::<RendererSurfaceStateUserData>() else {
                return;
            };
            let state = renderer_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.buffer().is_none() {
                return;
            }
            let Some(view) = state.view() else {
                return;
            };
            if view.dst.w <= 0 || view.dst.h <= 0 {
                return;
            }
            let Some(opaque_regions) = state.opaque_regions() else {
                return;
            };
            let child_origin = (
                origin.0.saturating_add(view.offset.x),
                origin.1.saturating_add(view.offset.y),
            );
            let child_bounds = Rectangle::from_size(view.dst);
            for &opaque in opaque_regions {
                if let Some(clipped) = opaque.intersection(child_bounds)
                    && !clipped.is_empty()
                {
                    let bx = child_origin
                        .0
                        .saturating_add(clipped.loc.x)
                        .saturating_mul(parent_scale);
                    let by = child_origin
                        .1
                        .saturating_add(clipped.loc.y)
                        .saturating_mul(parent_scale);
                    let bw = clipped.size.w.saturating_mul(parent_scale);
                    let bh = clipped.size.h.saturating_mul(parent_scale);
                    if bw > 0 && bh > 0 {
                        occluders.push([bx, by, bw, bh]);
                    }
                }
            }
        },
        |_, _, _| true,
    );
    occluders
}

impl WaylandFrontend {
    pub(super) fn surface_id(&self, surface: &WlSurface) -> Option<u64> {
        self.surfaces.stable_id(&surface.id())
    }

    pub(crate) fn live_toplevel_ids(&self) -> HashSet<u64> {
        self.space
            .elements()
            .filter_map(|window| self.window_root_surface(window))
            .filter_map(|surface| self.surface_id(&surface))
            .collect()
    }

    pub(super) fn toplevel_candidate_for_tree_root(&self, tree_root: &WlSurface) -> WlSurface {
        self.popups
            .find_popup(tree_root)
            .and_then(|popup| find_popup_root_surface(&popup).ok())
            .unwrap_or_else(|| tree_root.clone())
    }

    pub(super) fn toplevel_candidate_surface(&self, surface: &WlSurface) -> WlSurface {
        let mut tree_root = surface.clone();
        while let Some(parent) = get_parent(&tree_root) {
            tree_root = parent;
        }

        self.toplevel_candidate_for_tree_root(&tree_root)
    }

    /// The output a surface is shown on: its window's or its layer's.
    pub(super) fn surface_output_id(&self, surface: &WlSurface) -> Option<OutputId> {
        let root = self.toplevel_candidate_surface(surface);
        self.window_for_root_surface(&root)
            .and_then(|window| {
                self.output_for_geometry(self.window_geometry_target(&window))
                    .map(|output| output.id)
            })
            .or_else(|| self.layer_root_surface(surface).map(|(_, output)| output))
            .or_else(|| self.widget_surface_output_id(surface))
    }

    pub(super) fn update_surface_fractional_scale(&self, surface: &WlSurface) {
        let root = self.toplevel_candidate_surface(surface);
        let preferred_scale = self
            .window_for_root_surface(&root)
            .and_then(|window| {
                self.output_for_geometry(self.window_geometry_target(&window))
                    .map(|output| output.output.current_scale().fractional_scale())
            })
            .or_else(|| {
                self.layer_root_surface(surface)
                    .and_then(|(_, output_id)| {
                        self.outputs.iter().find(|output| output.id == output_id)
                    })
                    .map(|output| output.output.current_scale().fractional_scale())
            })
            .or_else(|| {
                self.widget_surface_output_id(surface)
                    .and_then(|output_id| self.outputs.iter().find(|output| output.id == output_id))
                    .map(|output| output.output.current_scale().fractional_scale())
            })
            .or_else(|| {
                self.outputs
                    .first()
                    .map(|output| output.output.current_scale().fractional_scale())
            })
            .unwrap_or(1.0);
        let preferred_scale = Self::client_preferred_scale(surface, preferred_scale);
        with_states(surface, |states| {
            with_fractional_scale(states, |fractional_scale| {
                fractional_scale.set_preferred_scale(preferred_scale);
            });
        });
    }

    pub(super) fn client_preferred_scale(surface: &WlSurface, output_scale: f64) -> f64 {
        let client_scale = xwayland::surface_client_scale(surface)
            .unwrap_or_else(|| super::app_scale::factor(surface).recip())
            .max(f64::EPSILON);
        (output_scale / client_scale).max(1.0)
    }

    pub(super) fn owning_toplevel_surface(&self, surface: &WlSurface) -> Option<WlSurface> {
        let candidate = self.toplevel_candidate_surface(surface);
        self.window_for_root_surface(&candidate)
            .map(|_| candidate)
    }

    pub(super) fn remove_surface_shm_frame(&mut self, surface_id: &ObjectId) {
        let Some(shm) = self.surfaces.take_shm_state(surface_id) else {
            return;
        };
        let bytes = shm.tracked_bytes();
        debug_assert!(bytes <= self.shm_snapshot_bytes);
        self.shm_snapshot_bytes = self.shm_snapshot_bytes.saturating_sub(bytes);
    }

    /// Snapshots an SHM buffer for Flutter. Returns whether the surface now
    /// presents that snapshot, so the buffer itself is no longer read.
    pub(super) fn update_surface_shm_frame(
        &mut self,
        surface: &WlSurface,
        buffer: &wl_buffer::WlBuffer,
        track_transparency: bool,
    ) -> bool {
        let surface_id = surface.id();
        // Detach the previous SHM state while snapshotting so damage-only
        // updates can reclaim its backing Vec<u8> directly when unique, and
        // keep `shm_snapshot_bytes` exact across both success and failure.
        let mut previous = self.surfaces.take_shm_state(&surface_id);
        let previous_bytes = previous.as_ref().map_or(0, |shm| shm.tracked_bytes());
        debug_assert!(previous_bytes <= self.shm_snapshot_bytes);
        self.shm_snapshot_bytes = self.shm_snapshot_bytes.saturating_sub(previous_bytes);
        let available_cache_bytes = self
            .shm_snapshot_budget_bytes
            .saturating_sub(self.shm_snapshot_bytes);
        let previous_commit = previous.as_ref().and_then(|shm| shm.snapshot_commit);
        let (snapshot_commit, damage_rects) = with_renderer_surface_state(surface, |state| {
            let commit = state.current_commit();
            let rects = (state.buffer_transform() == Transform::Normal)
                .then_some(previous_commit)
                .flatten()
                .map(|since| {
                    state
                        .damage_since(Some(since))
                        .into_iter()
                        .map(|rect| [rect.loc.x, rect.loc.y, rect.size.w, rect.size.h])
                        .collect::<Vec<_>>()
                });
            (Some(commit), rects)
        })
        .unwrap_or((None, None));
        let occluded_rects = if track_transparency {
            Vec::new()
        } else {
            opaque_child_occluders_in_buffer_coords(surface)
        };
        let revision = self.next_shm_revision;
        match snapshot_shm_buffer(
            buffer,
            revision,
            available_cache_bytes,
            &self.shm_snapshot_pool,
            track_transparency,
            damage_rects.as_deref(),
            &occluded_rects,
            snapshot_commit,
            &mut previous,
        ) {
            Ok(Some(outcome)) => {
                let frame_bytes = outcome.state.tracked_bytes();
                debug_assert!(frame_bytes <= available_cache_bytes);
                self.shm_snapshot_bytes = self
                    .shm_snapshot_bytes
                    .checked_add(frame_bytes)
                    .expect("bounded SHM snapshot accounting must not overflow");
                if outcome.revision_advanced {
                    self.next_shm_revision = revision.wrapping_add(1).max(1);
                }
                if !outcome.state.uncopied.is_empty()
                    && !self.covered_shm_surfaces.contains(surface)
                {
                    self.covered_shm_surfaces.push(surface.clone());
                }
                self.surfaces.set_shm_state(surface_id, outcome.state);
                true
            }
            Ok(None) => false,
            Err(error) => {
                if let Some(retained) = previous {
                    let retained_bytes = retained.tracked_bytes();
                    self.shm_snapshot_bytes = self
                        .shm_snapshot_bytes
                        .checked_add(retained_bytes)
                        .expect("bounded SHM snapshot accounting must not overflow");
                    self.surfaces.set_shm_state(surface_id.clone(), retained);
                }
                warn!(
                    %error,
                    surface_id = ?surface_id,
                    buffer_id = ?buffer.id(),
                    cached_bytes = self.shm_snapshot_bytes,
                    cache_budget_bytes = self.shm_snapshot_budget_bytes,
                    "could not snapshot Wayland SHM buffer for Flutter"
                );
                false
            }
        }
    }

    /// Copies the parts of SHM snapshots that were skipped under an opaque
    /// child and that nothing opaque covers any more. A child can shrink,
    /// move, turn transparent or go away without a commit of its parent, and
    /// each of those rebuilds the scene, so this runs before every rebuild.
    fn copy_uncovered_shm(&mut self) {
        if self.covered_shm_surfaces.is_empty() {
            return;
        }
        let mut surfaces = std::mem::take(&mut self.covered_shm_surfaces);
        surfaces.retain(|surface| {
            surface.is_alive() && self.surfaces.has_uncopied_shm(&surface.id())
        });
        for surface in surfaces {
            // An unpublished buffer brings its own snapshot when it is
            // published, and that one copies these parts too.
            if self.surfaces.has_pending_shm_snapshot(&surface.id()) {
                self.covered_shm_surfaces.push(surface);
                continue;
            }
            // The buffer was released after its snapshot, so the client may be
            // drawing the next frame into it. Those pixels are in the damage
            // of the commit that follows, which copies them again. A destroyed
            // buffer may have lost its memory and is not read: the surface's
            // next buffer brings these parts.
            let buffer = with_renderer_surface_state(&surface, |state| {
                state.buffer().map(|buffer| (**buffer).clone())
            })
            .flatten()
            .filter(|buffer| buffer.is_alive());
            if let Some(buffer) = buffer {
                // Lists the surface again while parts stay covered.
                self.update_surface_shm_frame(&surface, &buffer, false);
            }
        }
    }

    pub(super) fn queue_surface_commit(&mut self, surface: &WlSurface, kind: SurfaceCommitKind) {
        self.surfaces.queue_commit(surface.id(), kind);
    }

    pub(super) fn publish_surface_commits(&mut self, root: &WlSurface) -> PublishedSurfaceCommits {
        self.publish_surface_commits_inner(root, false, None)
    }

    pub(super) fn publish_surface_commits_for_toplevel(
        &mut self,
        root: &WlSurface,
        owning_toplevel: Option<&WlSurface>,
    ) -> PublishedSurfaceCommits {
        self.publish_surface_commits_inner(root, false, Some(owning_toplevel))
    }

    pub(super) fn publish_cursor_surface_commits(
        &mut self,
        root: &WlSurface,
    ) -> PublishedSurfaceCommits {
        self.publish_surface_commits_inner(root, true, Some(None))
    }

    fn publish_surface_commits_inner(
        &mut self,
        root: &WlSurface,
        cursor_fast_path: bool,
        known_toplevel: Option<Option<&WlSurface>>,
    ) -> PublishedSurfaceCommits {
        // A frozen window's commits wait, unpublished, for it to thaw: its
        // buffers are neither snapshotted nor released early meanwhile.
        if !cursor_fast_path && self.has_potentially_frozen_windows() {
            let resolved;
            let toplevel = match known_toplevel {
                Some(toplevel) => toplevel,
                None => {
                    resolved = self.owning_toplevel_surface(root);
                    resolved.as_ref()
                }
            };
            if let Some(toplevel) = toplevel
                && self.window_frozen(&toplevel.id())
            {
                let toplevel_id = toplevel.id();
                self.note_held_publish(&toplevel_id);
                return PublishedSurfaceCommits {
                    metadata_changed: false,
                    buffer_surface_ids: std::mem::take(&mut self.published_surface_ids_scratch),
                };
            }
        }
        let mut committed_surfaces = std::mem::take(&mut self.committed_surfaces_scratch);
        committed_surfaces.clear();
        let mut buffer_surface_ids = std::mem::take(&mut self.published_surface_ids_scratch);
        buffer_surface_ids.clear();
        let is_leaf_root = get_parent(root).is_none()
            && smithay::wayland::compositor::get_children(root).is_empty();
        let mut metadata_changed = if is_leaf_root {
            committed_surfaces.push(root.clone());
            if cursor_fast_path {
                false
            } else {
                let single_surface_unchanged = self.surfaces.pending_commit(&root.id())
                    != Some(SurfaceCommitKind::Metadata)
                    && with_states(root, |states| {
                        states
                            .data_map
                            .get::<Arc<PublishedSingleSurface>>()
                            .is_some_and(|marker| {
                                marker.valid.load(Ordering::Acquire)
                                    && marker.alpha.load(Ordering::Acquire)
                                        == encode_published_alpha(
                                            states
                                                .cached_state
                                                .get::<AlphaModifierSurfaceCachedState>()
                                                .current()
                                                .multiplier(),
                                        )
                            })
                    });
                !single_surface_unchanged && surface_tree_metadata_changed(root)
            }
        } else {
            with_surface_tree_upward(
                root,
                (),
                |_, _, _| TraversalAction::DoChildren(()),
                |surface, _, _| committed_surfaces.push(surface.clone()),
                |_, _, _| true,
            );
            !cursor_fast_path && surface_tree_metadata_changed(root)
        };
        let has_toplevel = known_toplevel.is_some_and(|toplevel| toplevel.is_some());
        for surface in committed_surfaces.drain(..) {
            if cursor_fast_path {
                // Alpha is synchronized surface state. Inspect it when the root
                // transaction publishes, including children without a new buffer.
                // Non-cursor trees already check every surface's alpha inside
                // `surface_tree_metadata_changed`.
                metadata_changed |= with_states(&surface, |states| {
                    states
                        .data_map
                        .insert_if_missing_threadsafe(|| Mutex::new(PublishedSurfaceAlpha::default()));
                    let alpha = states
                        .cached_state
                        .get::<AlphaModifierSurfaceCachedState>()
                        .current()
                        .multiplier();
                    let mut published = states
                        .data_map
                        .get::<Mutex<PublishedSurfaceAlpha>>()
                        .expect("inserted above")
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    let changed = published.0 != alpha;
                    published.0 = alpha;
                    changed
                });
            }
            let Some(kind) = self.surfaces.take_pending_commit(&surface.id()) else {
                continue;
            };
            self.note_published(&surface);
            super::presentation::capture_surface_feedback(&surface);
            let current_buffer = with_renderer_surface_state(&surface, |state| {
                state.buffer().map(|buffer| (**buffer).clone())
            })
            .flatten();
            if current_buffer
                .as_ref()
                .is_some_and(|buffer| get_dmabuf(buffer).is_ok())
            {
                let revision = self.next_buffer_revision.max(1);
                self.next_buffer_revision = revision.wrapping_add(1).max(1);
                self.surfaces.set_buffer_revision(surface.id(), revision);
                self.surfaces.clear_pending_shm_snapshot(&surface.id());
                self.remove_surface_shm_frame(&surface.id());
            } else if let Some(buffer) = current_buffer {
                self.surfaces.clear_buffer_revision(&surface.id());
                let track_transparency = cursor_fast_path
                    || (!has_toplevel
                        && (self.cursor_root_for(&surface).is_some()
                            || smithay::wayland::compositor::get_role(&surface)
                                .is_none_or(|role| role == "cursor")));
                if (self.surfaces.take_pending_shm_snapshot(&surface.id())
                    || !self.surfaces.has_shm_frame(&surface.id()))
                    && self.update_surface_shm_frame(&surface, &buffer, track_transparency)
                {
                    // Flutter composes the snapshot, so release the buffer
                    // now rather than when the client attaches another one.
                    // Toolkits such as GTK 3 draw the next frame into the
                    // buffer once it is released; while it is held they
                    // allocate and map a new window-sized pool every frame,
                    // and deniald then unmaps the old one. Smithay still
                    // sends its own release when the buffer is replaced;
                    // a second release of a free buffer is harmless.
                    buffer.release();
                }
            } else {
                self.surfaces.clear_buffer_revision(&surface.id());
                self.surfaces.clear_pending_shm_snapshot(&surface.id());
                self.remove_surface_shm_frame(&surface.id());
            }

            // SurfaceAttributes aggregates damage across commits until the
            // compositor consumes it. The renderer helper drains damage when
            // a new buffer is attached, but deliberately leaves damage-only
            // commits untouched. Consume that remainder only after this
            // surface's transaction is published: clearing it in the commit
            // handler would discard synchronized-subsurface damage before the
            // parent transaction can process it, while leaving it here makes
            // later callback-only commits look like fresh visual updates.
            with_states(&surface, |states| {
                let mut attributes = states.cached_state.get::<SurfaceAttributes>();
                attributes.current().damage.clear();
            });

            match kind {
                SurfaceCommitKind::BufferOnly => {
                    let Some(surface_id) = self.surface_id(&surface) else {
                        metadata_changed = true;
                        continue;
                    };
                    // A buffer can take the fast path only after its surface
                    // has appeared in an accepted full scene. This also
                    // excludes pre-map and zero-geometry commits.
                    let owner = self.scene_surface_windows.get(&surface_id).copied();
                    if cursor_fast_path || (owner.is_some() && !metadata_changed) {
                        buffer_surface_ids.push(surface_id);
                    } else {
                        metadata_changed = true;
                    }
                }
                SurfaceCommitKind::Metadata => metadata_changed = true,
            }
        }
        self.committed_surfaces_scratch = committed_surfaces;
        PublishedSurfaceCommits {
            metadata_changed,
            buffer_surface_ids,
        }
    }

    pub(super) fn recycle_published_surface_ids(&mut self, mut surface_ids: Vec<u64>) {
        surface_ids.clear();
        debug_assert!(self.published_surface_ids_scratch.is_empty());
        self.published_surface_ids_scratch = surface_ids;
    }

    pub fn init_renderer(&mut self, renderer: &mut GlesRenderer) -> Result<(), Box<dyn Error>> {
        if self.dmabuf_global.is_some() {
            return Ok(());
        }

        self.init_screencopy_worker(renderer)?;

        let render_node = match EGLDevice::device_for_display(renderer.egl_context().display())
            .and_then(|device| device.try_get_render_node())
        {
            Ok(node) => node,
            Err(error) => {
                warn!(%error, "could not identify the EGL render node; advertising linux-dmabuf v3");
                None
            }
        };
        let render_formats =
            <GlesRenderer as Bind<Dmabuf>>::supported_formats(renderer).unwrap_or_default();
        self.set_screencopy_dmabuf_formats(render_formats, render_node);
        let formats = renderer.dmabuf_formats();
        // Buffers the Vulkan composer cannot sample would keep frames on
        // GLES; clients choose among layouts both can read.
        let formats = match render_node {
            Some(node) => crate::flutter_runtime::client_formats(node.dev_id(), formats),
            None => formats,
        };
        let global = if let Some(node) = render_node {
            let feedback = DmabufFeedbackBuilder::new(node.dev_id(), formats).build()?;
            self.dmabuf_render_node = Some(node);
            info!(?node, "advertising linux-dmabuf v4 with renderer feedback");
            self.dmabuf_state
                .create_global_with_default_feedback::<RuntimeState>(
                    &self.display_handle,
                    &feedback,
                )
        } else {
            info!("advertising linux-dmabuf v3 without renderer feedback");
            self.dmabuf_state
                .create_global::<RuntimeState>(&self.display_handle, formats)
        };
        self.dmabuf_global = Some(global);
        Ok(())
    }

    pub fn process_pending_dmabufs(
        &mut self,
        renderer: &mut GlesRenderer,
    ) -> Result<(), Box<dyn Error>> {
        if self.pending_dmabuf_imports.is_empty() && !self.destroyed_buffers_unpruned {
            return Ok(());
        }
        for (dmabuf, notifier) in self.pending_dmabuf_imports.drain(..) {
            if renderer.import_dmabuf(&dmabuf, None).is_ok() {
                if let Some(node) = self.dmabuf_render_node {
                    dmabuf.set_node(node);
                }
                if notifier.successful::<RuntimeState>().is_err() {
                    warn!("linux-dmabuf client disappeared before import completed");
                }
            } else {
                warn!(
                    planes = dmabuf.num_planes(),
                    "rejected client linux-dmabuf import"
                );
                notifier.failed();
            }
        }
        // Flutter owns steady-state composition, so this Smithay renderer
        // never reaches the render-frame cleanup which normally prunes dead
        // WeakDmabuf cache keys and destroys their EGLImages. Without an
        // explicit cleanup here, every client buffer ever validated remains
        // resident through the renderer's dma-buf cache for the lifetime of
        // the compositor.
        // A destroyed buffer prunes too: the next import may be long after.
        renderer.cleanup_texture_cache()?;
        self.destroyed_buffers_unpruned = false;
        self.dmabuf_import_queue_saturated = false;
        self.display_handle.flush_clients()?;
        Ok(())
    }

    /// A client destroyed a buffer: the next loop pass prunes the test
    /// imports of destroyed buffers, and for dma-bufs marks the Flutter
    /// renderer's cached dma-buf bindings for pruning.
    pub fn buffer_destroyed(&mut self, is_dmabuf: bool) {
        self.destroyed_buffers_unpruned = true;
        if is_dmabuf {
            self.dmabuf_bindings_dirty = true;
        }
    }

    pub(crate) fn take_dmabuf_bindings_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dmabuf_bindings_dirty)
    }

    /// Queues a client buffer for a test import on the next loop pass.
    ///
    /// A refused import is fatal to a client that created its buffer with
    /// `create_immed`, as Xwayland does, so a full queue never refuses: past
    /// the bound, a buffer is accepted without the test import. One that then
    /// fails to import shows nothing and is logged once, like any buffer whose
    /// import fails later (#254).
    pub(super) fn queue_dmabuf_import(&mut self, dmabuf: Dmabuf, notifier: ImportNotifier) {
        if dmabuf_import_queue_has_capacity(self.pending_dmabuf_imports.len()) {
            self.pending_dmabuf_imports.push((dmabuf, notifier));
            return;
        }
        if !self.dmabuf_import_queue_saturated {
            warn!(
                limit = MAX_PENDING_DMABUF_IMPORTS,
                "accepting client linux-dmabuf buffers without a test import until the queue drains"
            );
            self.dmabuf_import_queue_saturated = true;
        }
        if let Some(node) = self.dmabuf_render_node {
            dmabuf.set_node(node);
        }
        if notifier.successful::<RuntimeState>().is_err() {
            warn!("linux-dmabuf client disappeared before import completed");
        }
    }

    /// Appends `root` and its subsurfaces. A layer's composition order is its
    /// index in `layers`, which starts empty for each window or cursor.
    pub(super) fn append_surface_tree(
        &self,
        root: &WlSurface,
        origin: Point<i32, Logical>,
        tree: SurfaceTreeRoot,
        expects_sample: bool,
        layers: &mut Vec<SurfaceLayerDescription>,
        textures: &mut Vec<ExternalTextureFrame>,
    ) {
        let (root_role, root_parent_surface_id, popup_root_surface_id) = match tree {
            SurfaceTreeRoot::Window => (SurfaceRoleDescription::Root, 0, 0),
            SurfaceTreeRoot::Popup {
                parent_surface_id,
                popup_surface_id,
            } => (
                SurfaceRoleDescription::Popup,
                parent_surface_id,
                popup_surface_id,
            ),
        };
        struct PreparedSurfaceLayer {
            surface_id: u64,
            dst: Size<i32, Logical>,
            location: Point<f64, Logical>,
            size: Size<f64, Logical>,
            transform: Transform,
            scale: i32,
            source: Rectangle<f64, smithay::utils::Buffer>,
            opaque: bool,
            dmabuf: Option<Dmabuf>,
            buffer_guard: Option<smithay::backend::renderer::utils::Buffer>,
            damage: Option<BufferDamage>,
        }
        struct InlineStack<T, const N: usize> {
            inline: [Option<T>; N],
            len: usize,
            overflow: Vec<T>,
        }
        impl<T, const N: usize> InlineStack<T, N> {
            fn new() -> Self {
                Self {
                    inline: [const { None }; N],
                    len: 0,
                    overflow: Vec::new(),
                }
            }
            fn push(&mut self, value: T) {
                if self.overflow.is_empty() && self.len < N {
                    self.inline[self.len] = Some(value);
                    self.len += 1;
                } else {
                    self.overflow.push(value);
                }
            }
            fn last_mut(&mut self) -> Option<&mut T> {
                if !self.overflow.is_empty() {
                    self.overflow.last_mut()
                } else if self.len > 0 {
                    self.inline[self.len - 1].as_mut()
                } else {
                    None
                }
            }
            fn pop(&mut self) -> Option<T> {
                if !self.overflow.is_empty() {
                    self.overflow.pop()
                } else if self.len > 0 {
                    self.len -= 1;
                    self.inline[self.len].take()
                } else {
                    None
                }
            }
        }
        let prepared_stack: RefCell<InlineStack<(ObjectId, Option<PreparedSurfaceLayer>), 8>> =
            RefCell::new(InlineStack::new());
        with_surface_tree_upward(
            root,
            SurfaceTreeContext {
                location: origin,
                exact: (origin.to_f64(), Size::default()),
                parent_surface_id: root_parent_surface_id,
            },
            |surface, states, context| {
                let Some(renderer_state) = states.data_map.get::<RendererSurfaceStateUserData>()
                else {
                    return TraversalAction::SkipChildren;
                };
                let renderer_state = renderer_state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some(view) = renderer_state.view() else {
                    return TraversalAction::SkipChildren;
                };
                let Some(surface_id) = self.surface_id(surface) else {
                    return TraversalAction::SkipChildren;
                };
                let exact = exact_rect(surface, root, states, &view, context);
                let prepared = if view.dst.w > 0 && view.dst.h > 0 {
                    let transform = renderer_state.buffer_transform();
                    let scale = renderer_state.buffer_scale().max(1);
                    let source = renderer_state
                        .buffer_size()
                        .map(|buffer_size| {
                            surface_crop_to_buffer(
                                view.src,
                                f64::from(scale),
                                transform,
                                buffer_size.to_f64(),
                            )
                        })
                        .unwrap_or_default();
                    let opaque = surface_opaque(states, &renderer_state);
                    let renderer_buffer = renderer_state.buffer();
                    let dmabuf = renderer_buffer
                        .and_then(|buffer| get_dmabuf(buffer).ok())
                        .cloned();
                    let buffer_guard = dmabuf.as_ref().and_then(|_| renderer_buffer.cloned());
                    let damage = if dmabuf.is_some()
                        && buffer_guard.is_some()
                        && i64::try_from(surface_id).is_ok()
                    {
                        self.buffer_damage(surface, &renderer_state)
                    } else {
                        None
                    };
                    Some(PreparedSurfaceLayer {
                        surface_id,
                        dst: view.dst,
                        location: exact.0,
                        size: exact.1,
                        transform,
                        scale,
                        source,
                        opaque,
                        dmabuf,
                        buffer_guard,
                        damage,
                    })
                } else {
                    None
                };
                prepared_stack.borrow_mut().push((surface.id(), prepared));
                TraversalAction::DoChildren(SurfaceTreeContext {
                    location: saturating_point_add(context.location, view.offset),
                    exact,
                    parent_surface_id: surface_id,
                })
            },
            |surface, states, context| {
                let prepared = {
                    let mut stack = prepared_stack.borrow_mut();
                    match stack.last_mut() {
                        Some((id, entry)) if *id == surface.id() => entry.take(),
                        _ => return,
                    }
                };
                let Some(PreparedSurfaceLayer {
                    surface_id,
                    dst,
                    location,
                    size,
                    transform,
                    scale,
                    source,
                    opaque,
                    dmabuf,
                    buffer_guard,
                    damage,
                }) = prepared
                else {
                    return;
                };
                let opacity = states
                    .cached_state
                    .get::<AlphaModifierSurfaceCachedState>()
                    .current()
                    .multiplier_f32()
                    .unwrap_or(1.0);
                // A zero-alpha layer is omitted by Flutter. Its mailbox must
                // still advance so producers are not waiting for an impossible sample.
                let expects_sample =
                    expects_sample && opacity > 0.0 && self.surface_expects_sample(surface_id);
                let release = crate::client_release::current(states);
                let latched = crate::client_release::latched(states);
                let (texture_id, width, height) = if let (Some(dmabuf), Some(buffer_guard)) =
                    (dmabuf, buffer_guard)
                {
                    let width = dmabuf.width();
                    let height = dmabuf.height();
                    let Ok(texture_id) = i64::try_from(surface_id) else {
                        return;
                    };
                    let revision = self
                        .surfaces
                        .buffer_revision(&surface.id())
                        .unwrap_or_default();
                    let mut frame = ExternalTextureFrame::from_dmabuf(
                        texture_id,
                        dmabuf,
                        buffer_guard,
                        release,
                        latched,
                        revision,
                        expects_sample,
                    );
                    if let Some(damage) = damage {
                        frame.set_damage(damage);
                    }
                    textures.push(frame);
                    (surface_id, width, height)
                } else if let Some(frame) = self.surfaces.shm_frame(&surface.id()).cloned() {
                    let width = frame.width();
                    let height = frame.height();
                    let Ok(texture_id) = i64::try_from(surface_id) else {
                        return;
                    };
                    textures.push(ExternalTextureFrame::from_shm(
                        texture_id,
                        frame,
                        expects_sample,
                    ));
                    (surface_id, width, height)
                } else {
                    (0, 0, 0)
                };
                let canvas = (texture_id > 0)
                    .then(|| cropped_buffer_canvas(source, transform, width, height))
                    .flatten();
                if let Some(frame) = textures
                    .last_mut()
                    .filter(|frame| frame.texture_id == surface_id as i64)
                {
                    frame.set_feedback(super::presentation::surface_feedback(states));
                    frame.set_color(super::color_management::surface_color(states));
                    frame.set_opaque(opaque);
                    frame.presentation = Some(canvas.unwrap_or_default());
                }
                let (width, height, source) = match canvas {
                    Some(canvas) => (
                        canvas.width as u32,
                        canvas.height as u32,
                        Rectangle::from_size((canvas.width, canvas.height).into()),
                    ),
                    None => (width, height, source),
                };
                let role = if surface == root {
                    root_role
                } else {
                    SurfaceRoleDescription::Subsurface
                };
                let window_geometry = if role == SurfaceRoleDescription::Popup {
                    let declared = states
                        .cached_state
                        .get::<SurfaceCachedState>()
                        .current()
                        .geometry;
                    popup_visible_geometry(declared, dst)
                } else {
                    None
                };
                layers.push(SurfaceLayerDescription {
                    surface_id,
                    parent_surface_id: context.parent_surface_id,
                    popup_root_surface_id,
                    role,
                    texture_id,
                    width,
                    height,
                    surface_x: location.x,
                    surface_y: location.y,
                    surface_width: size.w,
                    surface_height: size.h,
                    texture_source_x: source.loc.x,
                    texture_source_y: source.loc.y,
                    texture_source_width: source.size.w,
                    texture_source_height: source.size.h,
                    transform: transform_to_wire(transform),
                    scale_120: u32::try_from(scale).unwrap_or(1).saturating_mul(120),
                    composition_order: u32::try_from(layers.len()).unwrap_or(u32::MAX),
                    opacity,
                    opaque,
                    window_geometry,
                });
            },
            |_, _, _| {
                prepared_stack.borrow_mut().pop();
                true
            },
        );
    }

    /// What changed in a dmabuf surface's buffer since its last built
    /// frame. Damage is given only where the engine paints the buffer as
    /// is, or through the integral crop of its presentation; anything else
    /// changes whole. Shm snapshots change whole too: a snapshot need not
    /// hold the commit the surface is at.
    fn buffer_damage(
        &self,
        surface: &WlSurface,
        state: &smithay::backend::renderer::utils::RendererSurfaceState,
    ) -> Option<BufferDamage> {
        let commit = state.current_commit();
        let since = self.surfaces.replace_damage_commit(&surface.id(), commit);
        // Transformed buffers keep the whole-texture damage.
        let transform = state.buffer_transform();
        if transform != Transform::Normal {
            return None;
        }
        let scale = state.buffer_scale().max(1);
        let logical_size = state.buffer_size()?;
        let dmabuf = get_dmabuf(state.buffer()?).ok()?;
        let (width, height) = (dmabuf.width(), dmabuf.height());
        let source = surface_crop_to_buffer(
            state.view()?.src,
            f64::from(scale),
            transform,
            logical_size.to_f64(),
        );
        let whole = Rectangle::from_size((f64::from(width), f64::from(height)).into());
        if source != whole && cropped_buffer_canvas(source, transform, width, height).is_none() {
            return None;
        }
        let rects = state
            .damage_since(since)
            .iter()
            .map(|rect| [rect.loc.x, rect.loc.y, rect.size.w, rect.size.h])
            .collect();
        Some(BufferDamage {
            since,
            commit,
            rects,
        })
    }

    pub(super) fn external_texture_frame(
        &self,
        surface_id: u64,
        expects_sample: bool,
    ) -> Option<ExternalTextureFrame> {
        let texture_id = i64::try_from(surface_id).ok().filter(|id| *id > 0)?;
        let surface = self.surfaces_by_id.get(&surface_id)?;
        let surface_object_id = surface.id();
        let expects_sample_base = expects_sample && self.surface_expects_sample(surface_id);
        with_states(surface, |states| {
            let renderer_state = states.data_map.get::<RendererSurfaceStateUserData>()?;
            let renderer_state = renderer_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let renderable = renderer_state
                .view()
                .is_some_and(|view| view.dst.w > 0 && view.dst.h > 0);
            if !renderable {
                return None;
            }
            let renderer_buffer = renderer_state.buffer();
            let dmabuf = renderer_buffer
                .and_then(|buffer| get_dmabuf(buffer).ok())
                .cloned();
            let buffer_guard = dmabuf.as_ref().and_then(|_| renderer_buffer.cloned());
            let damage = dmabuf
                .is_some()
                .then(|| self.buffer_damage(surface, &renderer_state))
                .flatten();
            let opaque = surface_opaque(states, &renderer_state);
            drop(renderer_state);

            let expects_sample = expects_sample_base
                && states
                    .cached_state
                    .get::<AlphaModifierSurfaceCachedState>()
                    .current()
                    .multiplier()
                    .unwrap_or(u32::MAX)
                    > 0;
            if let (Some(dmabuf), Some(buffer_guard)) = (dmabuf, buffer_guard) {
                let release = crate::client_release::current(states);
                let latched = crate::client_release::latched(states);
                let feedback = super::presentation::surface_feedback(states);
                let color = super::color_management::surface_color(states);
                let revision = self
                    .surfaces
                    .buffer_revision(&surface_object_id)
                    .unwrap_or_default();
                let mut frame = ExternalTextureFrame::from_dmabuf(
                    texture_id,
                    dmabuf,
                    buffer_guard,
                    release,
                    latched,
                    revision,
                    expects_sample,
                )
                .with_feedback(feedback)
                .with_color(color)
                .with_opaque(opaque);
                if let Some(damage) = damage {
                    frame.set_damage(damage);
                }
                return Some(frame);
            }
            let shm_frame = self.surfaces.shm_frame(&surface_object_id).cloned()?;
            let feedback = super::presentation::surface_feedback(states);
            let color = super::color_management::surface_color(states);
            Some(
                ExternalTextureFrame::from_shm(texture_id, shm_frame, expects_sample)
                    .with_feedback(feedback)
                    .with_color(color)
                    .with_opaque(opaque),
            )
        })
    }

    /// Whether `surface_id` (belonging to `window_id`) is currently off screen
    /// and should mailbox its newest buffer without dirtying any output.
    fn window_texture_hidden(&self, window_id: u64, surface_id: u64) -> bool {
        if !self.window_expects_sample(window_id) {
            return true;
        }
        let minimized = self.window_is_minimized(window_id);
        let covered = self.window_id_covered(window_id);
        if !minimized && !covered {
            return false;
        }
        crate::client_visibility::with_views(|views| {
            !views.is_empty()
                && !views.is_shown(surface_id as i64)
                && !views.is_shown(window_id as i64)
        })
    }

    /// Build source updates only for surfaces whose already-published layout
    /// is unchanged. `None` requests a conservative full scene rebuild.
    pub fn flutter_dirty_textures(
        &mut self,
        surface_ids: impl IntoIterator<Item = u64>,
    ) -> Option<Vec<ExternalTextureFrame>> {
        let mut textures = std::mem::take(&mut self.scene_textures_scratch);
        textures.clear();
        for surface_id in surface_ids {
            let Some(window_id) = self.scene_surface_windows.get(&surface_id).copied() else {
                self.scene_textures_scratch = textures;
                return None;
            };
            let hidden = if self.scene_surface_widgets.contains(&surface_id) {
                !self.surface_expects_sample(surface_id)
            } else if self.scene_layer_surface_roots.contains(&window_id) {
                false
            } else {
                self.window_texture_hidden(window_id, surface_id)
            };
            let Some(mut frame) = self.external_texture_frame(surface_id, !hidden) else {
                self.scene_textures_scratch = textures;
                return None;
            };
            frame.hidden = hidden;
            textures.push(frame);
        }
        Some(textures)
    }

    pub fn recycle_flutter_dirty_textures(&mut self, mut textures: Vec<ExternalTextureFrame>) {
        textures.clear();
        debug_assert!(self.scene_textures_scratch.is_empty());
        self.scene_textures_scratch = textures;
    }

    pub(super) fn surface_tree_offset(
        &self,
        root: &WlSurface,
        target: &WlSurface,
    ) -> Option<Point<i32, Logical>> {
        let mut target_offset = None;
        with_surface_tree_upward(
            root,
            Point::from((0, 0)),
            |surface, states, location| {
                let Some(renderer_state) = states.data_map.get::<RendererSurfaceStateUserData>()
                else {
                    return TraversalAction::SkipChildren;
                };
                let renderer_state = renderer_state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some(view) = renderer_state.view() else {
                    return TraversalAction::SkipChildren;
                };
                let location = saturating_point_add(*location, view.offset);
                if surface == target {
                    target_offset = Some(location);
                }
                TraversalAction::DoChildren(location)
            },
            |_, _, _| {},
            |_, _, _| true,
        );
        target_offset
    }

    fn wayland_surface_origin_global(&self, surface: &WlSurface) -> Option<Point<i32, Logical>> {
        let (root, root_origin) = match self.owning_toplevel_surface(surface) {
            Some(root) => {
                let window = self.window_for_root_surface(&root)?;
                let origin = saturating_point_sub(
                    self.window_geometry_target(&window).loc,
                    window.geometry().loc,
                );
                (root, origin)
            }
            // An editor in a layer surface, such as a launcher.
            None => self.layer_surface_origin(surface)?,
        };
        let surface_offset = self.surface_tree_offset(&root, surface)?;
        Some(saturating_point_add(root_origin, surface_offset))
    }

    pub(super) fn wayland_selection_rectangle_flutter(&self) -> Option<[i32; 4]> {
        let (surface, rect) = self.text_input.wayland_cursor_rectangle()?;
        let origin = self.wayland_surface_origin_global(&surface)?;
        let global = saturating_point_add(origin, rect.loc);
        let atlas_x = self
            .atlas_origin
            .x
            .round()
            .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
        let atlas_y = self
            .atlas_origin
            .y
            .round()
            .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
        Some([
            global.x.saturating_sub(atlas_x),
            global.y.saturating_sub(atlas_y),
            rect.size.w,
            rect.size.h,
        ])
    }

    pub(super) fn input_method_editor_rectangle_global(&self) -> Option<Rectangle<i32, Logical>> {
        let editor = self.input_method.active_editor()?;
        let rectangle = editor.cursor_rectangle.unwrap_or_default();
        let origin = match editor.endpoint {
            EditorEndpoint::Flutter { .. } => Point::from((
                self.atlas_origin
                    .x
                    .round()
                    .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32,
                self.atlas_origin
                    .y
                    .round()
                    .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32,
            )),
            EditorEndpoint::Wayland { surface, .. } => {
                self.wayland_surface_origin_global(&surface)?
            }
        };
        Some(Rectangle::new(
            saturating_point_add(origin, rectangle.loc),
            rectangle.size,
        ))
    }

    /// The layer surface holding `surface`, and where its top left sits on
    /// the desktop, as the scene arranges it.
    fn layer_surface_origin(
        &self,
        surface: &WlSurface,
    ) -> Option<(WlSurface, Point<i32, Logical>)> {
        let root = self.toplevel_candidate_surface(surface);
        self.outputs.iter().find_map(|entry| {
            let map = layer_map_for_output(&entry.output);
            let layer = map.layer_for_surface(&root, WindowSurfaceType::TOPLEVEL)?;
            let geometry = map.layer_geometry(layer)?;
            Some((
                layer.wl_surface().clone(),
                saturating_point_add(entry.logical_geometry.loc, geometry.loc),
            ))
        })
    }

    pub(super) fn place_input_method_popup(
        &self,
        cursor: Rectangle<i32, Logical>,
        size: Size<i32, Logical>,
    ) -> Rectangle<i32, Logical> {
        let anchor = Rectangle::new(
            Point::from((cursor.loc.x, cursor.loc.y.saturating_add(cursor.size.h))),
            (1, 1).into(),
        );
        let bounds = self
            .output_for_geometry(anchor)
            .map(|output| output.logical_geometry)
            .unwrap_or(self.desktop_bounds);
        let width = size.w.max(1).min(bounds.size.w.max(1));
        let height = size.h.max(1).min(bounds.size.h.max(1));
        let right = bounds
            .loc
            .x
            .saturating_add(bounds.size.w)
            .saturating_sub(width);
        let bottom = bounds
            .loc
            .y
            .saturating_add(bounds.size.h)
            .saturating_sub(height);
        let x = cursor.loc.x.clamp(bounds.loc.x, right.max(bounds.loc.x));
        let below = cursor.loc.y.saturating_add(cursor.size.h);
        let above = cursor.loc.y.saturating_sub(height);
        let y = if below <= bottom { below } else { above }
            .clamp(bounds.loc.y, bottom.max(bounds.loc.y));
        Rectangle::new((x, y).into(), (width, height).into())
    }

    pub fn flutter_scene(
        &mut self,
        dirty_windows: Option<&denial_stagecraft::fast_map::FastHashSet<u64>>,
        previous_windows: &[WindowDescription],
    ) -> Result<
        (
            Vec<WindowDescription>,
            Vec<crate::wire::WidgetDescription>,
            Vec<crate::wire::SplitDividerDescription>,
            Vec<ExternalTextureFrame>,
        ),
        Box<dyn Error>,
    > {
        self.copy_uncovered_shm();
        let has_potentially_frozen = self.has_potentially_frozen_windows();
        let use_previous_index = dirty_windows.is_some() || has_potentially_frozen;
        let mut previous_index = std::mem::take(&mut self.scene_previous_index_scratch);
        previous_index.clear();
        if use_previous_index {
            previous_index.reserve(previous_windows.len());
            for (index, window) in previous_windows.iter().enumerate() {
                previous_index.insert(window.window_id, index);
            }
        }
        self.clear_kept_textures();
        // Pets whose windows went go back to their own place first.
        self.settle_pets();
        let mut windows = std::mem::take(&mut self.scene_windows_scratch);
        let mut textures = std::mem::take(&mut self.scene_textures_scratch);
        textures.clear();
        let mut popups = std::mem::take(&mut self.scene_popups_scratch);
        popups.clear();
        let mut surface_windows = std::mem::take(&mut self.scene_surface_windows_scratch);
        surface_windows.clear();
        let mut layer_surface_roots = std::mem::take(&mut self.scene_layer_surface_roots_scratch);
        layer_surface_roots.clear();
        let mut widget_surfaces = std::mem::take(&mut self.scene_surface_widgets_scratch);
        widget_surfaces.clear();
        let input_method_editor_rectangle = self.input_method_editor_rectangle_global();
        let input_method_popups = self.input_method.visible_popups();
        let mut window_count = 0;
        let mut scene_windows = std::mem::take(&mut self.scene_elements_scratch);
        scene_windows.clear();
        scene_windows.extend(self.space.elements().cloned());
        for window in &scene_windows {
            let Some(surface) = self.window_root_surface(window) else {
                continue;
            };
            let Some(managed_window) = ManagedWindow::new(window) else {
                continue;
            };
            let protocol_facts = managed_window.facts();
            let Some(stable_id) = self.surface_id(&surface) else {
                warn!(
                    surface = ?surface.id(),
                    surface_alive = surface.is_alive(),
                    backend = if protocol_facts.x11 { "x11" } else { "wayland" },
                    x11_window = ?protocol_facts.protocol_window_id,
                    x11_override_redirect = protocol_facts.override_redirect,
                    "omitting desktop window without a stable surface identifier"
                );
                // TODO: Make surface destruction and desktop-window eviction
                // atomic and idempotent. A wl_surface destruction callback can
                // remove the stable identity before the XDG/Xwayland teardown
                // callback removes its Window from Space, especially during
                // Xwayland override-redirect remaps.
                continue;
            };
            if has_potentially_frozen
                && self.window_frozen(&surface.id())
                && let Some(previous) = previous_index
                    .get(&stable_id)
                    .map(|&index| &previous_windows[index])
            {
                // A frozen window keeps its last frame: the same layers and
                // textures, with no new texture frames. Its placement and
                // shell metadata still follow the window.
                for layer in &previous.surfaces {
                    if layer.texture_id > 0 {
                        surface_windows.insert(layer.surface_id, stable_id);
                        self.keep_texture(layer.texture_id);
                    }
                }
                if let Some(description) = windows.get_mut(window_count) {
                    description.clone_from(previous);
                } else {
                    windows.push(previous.clone());
                }
                let minimized = self.surface_is_minimized(&surface.id());
                let split_group_id = self.mobile_split_group_id_for_surface(&surface.id());
                let on_phone = self.root_on_phone(&surface.id());
                let geometry = self.window_geometry_target(window);
                let (monitor_id, workspace_id) = if !on_phone {
                    let layout_space = self.managed_layout_space(window);
                    let (output_id, workspace_id) = if let Some(space) = layout_space {
                        (Some(space.output), i64::from(space.workspace))
                    } else {
                        let output = self.output_for_geometry(geometry).map(|entry| entry.id);
                        let workspace = output
                            .and_then(|output| {
                                self.reconcile_workspace_assignment(stable_id, output, minimized)
                            })
                            .map_or(-1, |location| i64::from(location.workspace));
                        (output, workspace)
                    };
                    let monitor_id = output_id
                        .and_then(|output| i64::try_from(output.0).ok())
                        .unwrap_or(-1);
                    (monitor_id, workspace_id)
                } else {
                    (
                        windows[window_count].monitor_id,
                        windows[window_count].workspace_id,
                    )
                };
                let presentation = (!on_phone).then(|| self.managed_window_presentation(window));
                let pinned = (!on_phone).then(|| self.window_is_pinned(window));
                let wants_attention = (!on_phone).then(|| self.wants_attention(window));
                let description = &mut windows[window_count];
                description.minimized = minimized;
                description.split_group_id = split_group_id;
                if (!on_phone || split_group_id != 0) && geometry.size.w > 0 && geometry.size.h > 0
                {
                    description.geometry_x = f64::from(geometry.loc.x) - self.atlas_origin.x;
                    description.geometry_y = f64::from(geometry.loc.y) - self.atlas_origin.y;
                    description.geometry_width = f64::from(geometry.size.w);
                    description.geometry_height = f64::from(geometry.size.h);
                }
                if !on_phone {
                    description.monitor_id = monitor_id;
                    description.workspace_id = workspace_id;
                    if let Some(presentation) = presentation {
                        description.fullscreen = presentation.fullscreen;
                        description.maximized = presentation.maximized;
                    }
                    if let Some(pinned) = pinned {
                        description.pinned = pinned;
                    }
                    if let Some(wants_attention) = wants_attention {
                        description.wants_attention = wants_attention;
                    }
                }
                window_count += 1;
                continue;
            }
            // Frozen mobile windows were handled above. Every global mobile
            // state change (insets, lock cover, output geometry) marks the full
            // scene dirty (`dirty_windows == None`), and buffer-only updates
            // retain each root texture's projected mobile presentation.
            if dirty_windows.is_some_and(|dirty| !dirty.contains(&stable_id))
                && let Some(previous) = previous_index
                    .get(&stable_id)
                    .map(|&index| &previous_windows[index])
            {
                // Geometry, metadata and popup trees of unrelated windows
                // retain their accepted descriptions. Refresh only buffer
                // sources; their generations are independently deduplicated.
                for layer in &previous.surfaces {
                    if layer.texture_id > 0 {
                        surface_windows.insert(layer.surface_id, stable_id);
                        let hidden = self.window_texture_hidden(stable_id, layer.surface_id);
                        if let Some(mut frame) =
                            self.external_texture_frame(layer.surface_id, !hidden)
                        {
                            frame.hidden = hidden;
                            textures.push(frame);
                        }
                    }
                }
                if let Some(description) = windows.get_mut(window_count) {
                    description.clone_from(previous);
                } else {
                    windows.push(previous.clone());
                }
                window_count += 1;
                continue;
            }
            let geometry = self.window_geometry_target(window);
            if geometry.size.w <= 0 || geometry.size.h <= 0 {
                continue;
            }
            let content = window.geometry();
            if content.size.w <= 0 || content.size.h <= 0 {
                continue;
            }
            let (mut title, mut app_id, mut layers) = windows
                .get_mut(window_count)
                .map(|previous| {
                    (
                        std::mem::take(&mut previous.title),
                        std::mem::take(&mut previous.app_id),
                        std::mem::take(&mut previous.surfaces),
                    )
                })
                .unwrap_or_default();
            title.clear();
            app_id.clear();
            layers.clear();
            managed_window.write_metadata(&mut title, &mut app_id);
            // Flutter does not sample a texture after its window leaves the
            // visible scene (for example, once a minimize animation reaches
            // zero opacity). Mailbox those buffers without waiting for a
            // sample so restore begins with the client's latest generation.
            // Until Dart publishes its first visibility snapshot, preserve
            // the conservative sampled-texture lifetime contract.
            let hidden = self.window_texture_hidden(stable_id, stable_id);
            let expects_sample = !hidden;
            let first_texture = textures.len();
            self.append_surface_tree(
                &surface,
                (0, 0).into(),
                SurfaceTreeRoot::Window,
                expects_sample,
                &mut layers,
                &mut textures,
            );

            popups.extend(PopupManager::popups_for_surface(&surface));
            popups.reverse();
            for (popup, popup_location) in popups.drain(..) {
                let popup_surface = popup.wl_surface();
                let Some(popup_surface_id) = self.surface_id(popup_surface) else {
                    continue;
                };
                let parent_surface_id = match &popup {
                    PopupKind::Xdg(popup) => popup
                        .get_parent_surface()
                        .and_then(|parent| self.surface_id(&parent))
                        .unwrap_or(0),
                    PopupKind::InputMethod(_) => 0,
                };
                let popup_origin = saturating_point_sub(
                    saturating_point_add(
                        content.loc,
                        super::app_scale::logical_point(&surface, popup_location),
                    ),
                    popup.geometry().loc,
                );
                self.append_surface_tree(
                    popup_surface,
                    popup_origin,
                    SurfaceTreeRoot::Popup {
                        parent_surface_id: parent_surface_id,
                        popup_surface_id: popup_surface_id,
                    },
                    expects_sample,
                    &mut layers,
                    &mut textures,
                );
            }
            for texture in &mut textures[first_texture..] {
                texture.hidden = hidden;
            }

            let window_opacity = protocol_facts.opacity;
            let tree_opacity_class = if layers.len() > 1
                && window_opacity == 1.0
                && content.size.w > 0
                && content.size.h > 0
            {
                let mut combined_opaque = Vec::new();
                for layer in &layers {
                    if layer.popup_root_surface_id != 0
                        || layer.texture_id == 0
                        || layer.opacity != 1.0
                    {
                        continue;
                    }
                    let left = layer.surface_x.ceil() as i32;
                    let top = layer.surface_y.ceil() as i32;
                    let right = (layer.surface_x + layer.surface_width).floor() as i32;
                    let bottom = (layer.surface_y + layer.surface_height).floor() as i32;
                    if right <= left || bottom <= top {
                        continue;
                    }
                    let layer_rect = Rectangle::new(
                        (left, top).into(),
                        (right.saturating_sub(left), bottom.saturating_sub(top)).into(),
                    );
                    if layer.opaque {
                        combined_opaque.push(layer_rect);
                        continue;
                    }
                    let origin = Point::from((
                        layer.surface_x.round() as i32,
                        layer.surface_y.round() as i32,
                    ));
                    if let Some(child_surface) = self.surfaces_by_id.get(&layer.surface_id) {
                        with_renderer_surface_state(child_surface, |state| {
                            if let Some(regions) = state.opaque_regions() {
                                for rect in regions {
                                    let translated = Rectangle::new(
                                        saturating_point_add(origin, rect.loc),
                                        rect.size,
                                    );
                                    if let Some(clipped) = translated.intersection(layer_rect) {
                                        combined_opaque.push(clipped);
                                    }
                                }
                            }
                        });
                    }
                }
                if combined_opaque.is_empty() {
                    WindowOpacityClass::ContentTranslucent
                } else {
                    classify_window_opacity(content, content, Some(&combined_opaque), 1.0)
                }
            } else {
                WindowOpacityClass::ContentTranslucent
            };

            let frame = self.project_mobile_inset(window, content, &mut layers, &mut textures);

            for layer in &layers {
                if layer.texture_id > 0 {
                    surface_windows.insert(layer.surface_id, stable_id);
                }
            }

            let root_layer = layers.iter().find(|layer| layer.surface_id == stable_id);
            let fallback_width = u32::try_from(content.size.w)?;
            let fallback_height = u32::try_from(content.size.h)?;
            let (
                texture_id,
                root_width,
                root_height,
                texture_source_x,
                texture_source_y,
                texture_source_width,
                texture_source_height,
                transform,
                scale_120,
                opacity,
            ) = root_layer.map_or((0, 0, 0, 0.0, 0.0, 0.0, 0.0, 0, 120, 1.0), |layer| {
                (
                    layer.texture_id,
                    layer.width,
                    layer.height,
                    layer.texture_source_x,
                    layer.texture_source_y,
                    layer.texture_source_width,
                    layer.texture_source_height,
                    layer.transform,
                    layer.scale_120,
                    layer.opacity,
                )
            });
            let width = if root_width > 0 {
                root_width
            } else {
                fallback_width
            };
            let height = if root_height > 0 {
                root_height
            } else {
                fallback_height
            };
            let minimized = self.surface_is_minimized(&surface.id());
            let transient_parent_id = self.transient_parent_stable_id(&window);
            if !minimized
                && let Some(parent_id) = transient_parent_id
                && let Some(parent_location) = self.workspace_location(parent_id)
            {
                let record = self.window_registry.ensure(WindowId::new(stable_id));
                let changed = record.workspace != Some(parent_location);
                record.workspace = Some(parent_location);
                if changed {
                    self.sync_window_suspended(window);
                }
            }
            // A managed leaf's layout space owns output and workspace as one
            // value. In particular, a scrolling column may intentionally be
            // geometrically inside another monitor while it is clipped by its
            // own row; geometry must never become a second ownership path.
            let layout_space = self.managed_layout_space(window);
            let (output_id, workspace_id) = if let Some(space) = layout_space {
                (Some(space.output), i64::from(space.workspace))
            } else {
                let output = self.output_for_geometry(geometry).map(|entry| entry.id);
                let workspace = output
                    .and_then(|output| {
                        self.reconcile_workspace_assignment(stable_id, output, minimized)
                    })
                    .map_or(-1, |location| i64::from(location.workspace));
                (output, workspace)
            };
            let monitor_id = output_id
                .and_then(|output| i64::try_from(output.0).ok())
                .unwrap_or(-1);
            let presentation = self.managed_window_presentation(window);
            let suppress_animations = protocol_facts.x11 && !presentation.server_side_decorated;
            let server_side_decorated = presentation.server_side_decorated;
            if window_opacity < 1.0 {
                for layer in &mut layers {
                    layer.opacity *= window_opacity;
                    layer.opaque = false;
                }
            }
            let mut opacity_class = with_renderer_surface_state(&surface, |state| {
                let Some(view) = state.view() else {
                    return WindowOpacityClass::ContentTranslucent;
                };
                classify_window_opacity(
                    Rectangle::from_size(view.dst),
                    content,
                    state.opaque_regions(),
                    opacity * window_opacity,
                )
            })
            .unwrap_or(WindowOpacityClass::ContentTranslucent);
            // An invisible carrier root can have opaque child content (or
            // child content with rounded-corner border alpha only). Combine
            // the tree's declared opaque regions so multi-surface apps do not
            // request backdrop blur merely because the root is transparent.
            opacity_class = match (opacity_class, tree_opacity_class) {
                (WindowOpacityClass::FullyOpaque, _) | (_, WindowOpacityClass::FullyOpaque) => {
                    WindowOpacityClass::FullyOpaque
                }
                (WindowOpacityClass::BorderAlphaOnly, _)
                | (_, WindowOpacityClass::BorderAlphaOnly) => WindowOpacityClass::BorderAlphaOnly,
                _ => WindowOpacityClass::ContentTranslucent,
            };
            // App-specific: Chromium browsers that declare no opaque region
            // and Gecko/Firefox browsers with GTK3 CSD chrome are opaque all
            // the same (`app_specific`).
            if opacity_class != WindowOpacityClass::FullyOpaque
                && opacity * window_opacity == 1.0
                && let Some((chromium_browser, gecko_browser)) = surface.client().and_then(|client| {
                    client
                        .get_data::<handlers::DenialClientState>()
                        .map(|state| (state.chromium_browser, state.gecko_browser))
                })
                && (gecko_browser
                    || (chromium_browser
                        && with_renderer_surface_state(&surface, |state| {
                            state.opaque_regions().is_none()
                        })
                        .unwrap_or(false)))
            {
                opacity_class = WindowOpacityClass::FullyOpaque;
            }
            let description = WindowDescription {
                object_id: stable_id,
                surface_id: stable_id,
                client_texture: None,
                window_id: stable_id,
                texture_id,
                title,
                app_id,
                width,
                height,
                surface_x: f64::from(frame.loc.x),
                surface_y: f64::from(frame.loc.y),
                surface_width: f64::from(frame.size.w),
                surface_height: f64::from(frame.size.h),
                texture_source_x,
                texture_source_y,
                texture_source_width,
                texture_source_height,
                geometry_x: f64::from(geometry.loc.x) - self.atlas_origin.x,
                geometry_y: f64::from(geometry.loc.y) - self.atlas_origin.y,
                geometry_width: f64::from(geometry.size.w),
                geometry_height: f64::from(geometry.size.h),
                monitor_id,
                workspace_id,
                transient_parent_id: transient_parent_id.unwrap_or(0),
                minimized,
                fullscreen: presentation.fullscreen,
                maximized: presentation.maximized,
                pinned: self.window_is_pinned(&window),
                transform,
                scale_120,
                content_x: f64::from(content.loc.x),
                content_y: f64::from(content.loc.y),
                content_width: f64::from(content.size.w),
                content_height: f64::from(content.size.h),
                suppress_animations,
                server_side_decorated,
                opacity: if opacity_class == WindowOpacityClass::FullyOpaque {
                    window_opacity
                } else {
                    opacity * window_opacity
                },
                surfaces: layers,
                content_kind: client_surface_content_kind(protocol_facts.override_redirect),
                opacity_class,
                pet: None,
                ambient: None,
                keyboard_inset: self.keyboard_inset_surface(&surface)
                    || self.resizes_above_keyboard(&surface),
                client_title_bar: presentation.client_title_bar,
                wants_attention: self.wants_attention(window),
                split_group_id: self.mobile_split_group_id_for_surface(&surface.id()),
            };
            if let Some(previous) = windows.get_mut(window_count) {
                *previous = description;
            } else {
                windows.push(description);
            }
            window_count += 1;
        }
        scene_windows.clear();
        self.scene_elements_scratch = scene_windows;
        previous_index.clear();
        self.scene_previous_index_scratch = previous_index;
        let local_scene_windows = self.local_windows.iter().cloned().collect::<Vec<_>>();
        for local_window in &local_scene_windows {
            let width = local_window
                .geometry
                .width
                .round()
                .clamp(1.0, f64::from(u32::MAX)) as u32;
            let height = local_window
                .geometry
                .height
                .round()
                .clamp(1.0, f64::from(u32::MAX)) as u32;
            let global_geometry = Rectangle::<i32, Logical>::new(
                Point::from((
                    local_window
                        .geometry
                        .x
                        .round()
                        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32,
                    local_window
                        .geometry
                        .y
                        .round()
                        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32,
                )),
                Size::from((
                    i32::try_from(width).unwrap_or(i32::MAX),
                    i32::try_from(height).unwrap_or(i32::MAX),
                )),
            );
            let monitor_id = self
                .output_for_geometry(global_geometry)
                .and_then(|entry| i64::try_from(entry.id.0).ok())
                .unwrap_or(-1);
            let minimized = self.window_is_minimized(local_window.id);
            let output_id = self
                .output_for_geometry(global_geometry)
                .map(|entry| entry.id);
            let workspace_id = output_id
                .and_then(|output| {
                    self.reconcile_workspace_assignment(local_window.id, output, minimized)
                })
                .map_or(-1, |location| i64::from(location.workspace));
            let (mut title, mut app_id, mut surfaces) = windows
                .get_mut(window_count)
                .map(|previous| {
                    (
                        std::mem::take(&mut previous.title),
                        std::mem::take(&mut previous.app_id),
                        std::mem::take(&mut previous.surfaces),
                    )
                })
                .unwrap_or_default();
            title.clear();
            title.push_str(&local_window.title);
            app_id.clear();
            app_id.push_str(&local_window.app_id);
            surfaces.clear();
            let description = WindowDescription {
                object_id: local_window.id,
                surface_id: local_window.id,
                client_texture: None,
                window_id: local_window.id,
                texture_id: 0,
                title,
                app_id,
                width,
                height,
                surface_x: 0.0,
                surface_y: 0.0,
                surface_width: local_window.geometry.width,
                surface_height: local_window.geometry.height,
                texture_source_x: 0.0,
                texture_source_y: 0.0,
                texture_source_width: 0.0,
                texture_source_height: 0.0,
                geometry_x: local_window.geometry.x - self.atlas_origin.x,
                geometry_y: local_window.geometry.y - self.atlas_origin.y,
                geometry_width: local_window.geometry.width,
                geometry_height: local_window.geometry.height,
                monitor_id,
                workspace_id,
                transient_parent_id: 0,
                minimized,
                fullscreen: false,
                maximized: false,
                pinned: self.window_id_is_pinned(local_window.id),
                transform: 0,
                scale_120: 120,
                content_x: 0.0,
                content_y: 0.0,
                content_width: local_window.geometry.width,
                content_height: local_window.geometry.height,
                suppress_animations: false,
                server_side_decorated: true,
                opacity: 1.0,
                surfaces,
                content_kind: WindowContentKind::LocalFlutter,
                opacity_class: WindowOpacityClass::FullyOpaque,
                pet: None,
                ambient: None,
                keyboard_inset: false,
                client_title_bar: false,
                wants_attention: false,
                split_group_id: 0,
            };
            if let Some(previous) = windows.get_mut(window_count) {
                *previous = description;
            } else {
                windows.push(description);
            }
            window_count += 1;
        }
        for output in &self.outputs {
            let mapped_layers = {
                let map = layer_map_for_output(&output.output);
                map.layers()
                    .filter_map(|layer| {
                        map.layer_geometry(layer)
                            .map(|geometry| (layer.clone(), geometry))
                    })
                    .collect::<Vec<_>>()
            };
            for (layer, layer_geometry) in mapped_layers {
                if layer_geometry.size.w <= 0 || layer_geometry.size.h <= 0 {
                    continue;
                }
                let surface = layer.wl_surface();
                let Some(stable_id) = self.surface_id(surface) else {
                    continue;
                };
                // An always-on picture shows only on the always-on display,
                // and only the newest one.
                let ambient = self.ambient_presentation(surface);
                if ambient.is_none() && WaylandFrontend::is_ambient(surface) {
                    continue;
                }
                let (mut title, mut app_id, mut layers) = windows
                    .get_mut(window_count)
                    .map(|previous| {
                        (
                            std::mem::take(&mut previous.title),
                            std::mem::take(&mut previous.app_id),
                            std::mem::take(&mut previous.surfaces),
                        )
                    })
                    .unwrap_or_default();
                title.clear();
                title.push_str(layer.namespace());
                app_id.clear();
                app_id.push_str(layer.namespace());
                layers.clear();
                self.append_surface_tree(
                    surface,
                    (0, 0).into(),
                    SurfaceTreeRoot::Window,
                    true,
                    &mut layers,
                    &mut textures,
                );
                popups.extend(PopupManager::popups_for_surface(surface));
                popups.reverse();
                for (popup, popup_location) in popups.drain(..) {
                    let popup_surface = popup.wl_surface();
                    let Some(popup_surface_id) = self.surface_id(popup_surface) else {
                        continue;
                    };
                    let parent_surface_id = match &popup {
                        PopupKind::Xdg(popup) => popup
                            .get_parent_surface()
                            .and_then(|parent| self.surface_id(&parent))
                            .unwrap_or(0),
                        PopupKind::InputMethod(_) => 0,
                    };
                    self.append_surface_tree(
                        popup_surface,
                        saturating_point_sub(popup_location, popup.geometry().loc),
                        SurfaceTreeRoot::Popup {
                            parent_surface_id: parent_surface_id,
                            popup_surface_id: popup_surface_id,
                        },
                        true,
                        &mut layers,
                        &mut textures,
                    );
                }
                if layers.is_empty() {
                    continue;
                }
                for surface_layer in &layers {
                    if surface_layer.texture_id > 0 {
                        surface_windows.insert(surface_layer.surface_id, stable_id);
                    }
                }
                layer_surface_roots.insert(stable_id);

                let root_layer = layers.iter().find(|layer| layer.surface_id == stable_id);
                let fallback_width = u32::try_from(layer_geometry.size.w)?;
                let fallback_height = u32::try_from(layer_geometry.size.h)?;
                let (
                    texture_id,
                    width,
                    height,
                    texture_source_x,
                    texture_source_y,
                    texture_source_width,
                    texture_source_height,
                    transform,
                    scale_120,
                ) = root_layer.map_or(
                    (
                        0,
                        fallback_width,
                        fallback_height,
                        0.0,
                        0.0,
                        0.0,
                        0.0,
                        0,
                        120,
                    ),
                    |root| {
                        (
                            root.texture_id,
                            if root.width > 0 {
                                root.width
                            } else {
                                fallback_width
                            },
                            if root.height > 0 {
                                root.height
                            } else {
                                fallback_height
                            },
                            root.texture_source_x,
                            root.texture_source_y,
                            root.texture_source_width,
                            root.texture_source_height,
                            root.transform,
                            root.scale_120,
                        )
                    },
                );
                let local_geometry = layer.geometry();
                let arranged = Rectangle::new(
                    saturating_point_add(output.logical_geometry.loc, layer_geometry.loc),
                    layer_geometry.size,
                );
                // A pet may be dragged, dropped or held away from its margins.
                let (global_location, pet) = self.pet_presentation(&layer, arranged);
                let description = WindowDescription {
                    object_id: stable_id,
                    surface_id: stable_id,
                    client_texture: None,
                    window_id: stable_id,
                    texture_id,
                    title,
                    app_id,
                    width,
                    height,
                    surface_x: f64::from(local_geometry.loc.x),
                    surface_y: f64::from(local_geometry.loc.y),
                    surface_width: f64::from(layer_geometry.size.w),
                    surface_height: f64::from(layer_geometry.size.h),
                    texture_source_x,
                    texture_source_y,
                    texture_source_width,
                    texture_source_height,
                    geometry_x: global_location.x - self.atlas_origin.x,
                    geometry_y: global_location.y - self.atlas_origin.y,
                    geometry_width: f64::from(layer_geometry.size.w),
                    geometry_height: f64::from(layer_geometry.size.h),
                    monitor_id: i64::try_from(output.id.0).unwrap_or(-1),
                    workspace_id: -1,
                    split_group_id: 0,
                    transient_parent_id: 0,
                    minimized: false,
                    fullscreen: false,
                    maximized: false,
                    pinned: true,
                    transform,
                    scale_120,
                    content_x: f64::from(local_geometry.loc.x),
                    content_y: f64::from(local_geometry.loc.y),
                    content_width: f64::from(layer_geometry.size.w),
                    content_height: f64::from(layer_geometry.size.h),
                    suppress_animations: true,
                    server_side_decorated: false,
                    opacity: 1.0,
                    surfaces: layers,
                    content_kind: layer_shell_content_kind(layer.layer()),
                    opacity_class: WindowOpacityClass::ContentTranslucent,
                    pet,
                    ambient,
                    keyboard_inset: false,
                    client_title_bar: false,
                    wants_attention: false,
                };
                if let Some(previous) = windows.get_mut(window_count) {
                    *previous = description;
                } else {
                    windows.push(description);
                }
                window_count += 1;
            }
        }
        if let Some(cursor_rectangle) = input_method_editor_rectangle {
            for popup in input_method_popups {
                let surface = popup.surface();
                let Some(stable_id) = self.surface_id(surface) else {
                    continue;
                };
                let (mut title, mut app_id, mut layers) = windows
                    .get_mut(window_count)
                    .map(|previous| {
                        (
                            std::mem::take(&mut previous.title),
                            std::mem::take(&mut previous.app_id),
                            std::mem::take(&mut previous.surfaces),
                        )
                    })
                    .unwrap_or_default();
                title.clear();
                title.push_str("Input method");
                app_id.clear();
                app_id.push_str("denia-systemui-input-method");
                layers.clear();
                let expects_sample = self.window_expects_sample(stable_id);
                let first_texture = textures.len();
                self.append_surface_tree(
                    surface,
                    (0, 0).into(),
                    SurfaceTreeRoot::Window,
                    expects_sample,
                    &mut layers,
                    &mut textures,
                );
                for texture in &mut textures[first_texture..] {
                    texture.hidden = !expects_sample;
                }
                if layers.is_empty() {
                    continue;
                }
                let min_x = layers
                    .iter()
                    .map(|layer| layer.surface_x)
                    .fold(f64::INFINITY, f64::min);
                let min_y = layers
                    .iter()
                    .map(|layer| layer.surface_y)
                    .fold(f64::INFINITY, f64::min);
                let max_x = layers
                    .iter()
                    .map(|layer| layer.surface_x + layer.surface_width)
                    .fold(f64::NEG_INFINITY, f64::max);
                let max_y = layers
                    .iter()
                    .map(|layer| layer.surface_y + layer.surface_height)
                    .fold(f64::NEG_INFINITY, f64::max);
                let logical_width = (max_x - min_x).ceil().clamp(1.0, f64::from(i32::MAX)) as i32;
                let logical_height = (max_y - min_y).ceil().clamp(1.0, f64::from(i32::MAX)) as i32;
                let geometry = self.place_input_method_popup(
                    cursor_rectangle,
                    (logical_width, logical_height).into(),
                );
                for layer in &layers {
                    if layer.texture_id > 0 {
                        surface_windows.insert(layer.surface_id, stable_id);
                    }
                }
                let root_layer = layers.iter().find(|layer| layer.surface_id == stable_id);
                let (
                    texture_id,
                    root_width,
                    root_height,
                    texture_source_x,
                    texture_source_y,
                    texture_source_width,
                    texture_source_height,
                    transform,
                    scale_120,
                ) = root_layer.map_or((0, 0, 0, 0.0, 0.0, 0.0, 0.0, 0, 120), |layer| {
                    (
                        layer.texture_id,
                        layer.width,
                        layer.height,
                        layer.texture_source_x,
                        layer.texture_source_y,
                        layer.texture_source_width,
                        layer.texture_source_height,
                        layer.transform,
                        layer.scale_120,
                    )
                });
                // A root without a frame (its buffer could not be snapshot)
                // keeps its logical size: a zero size is invalid on the wire.
                let width = if root_width > 0 {
                    root_width
                } else {
                    u32::try_from(logical_width)?
                };
                let height = if root_height > 0 {
                    root_height
                } else {
                    u32::try_from(logical_height)?
                };
                let monitor_id = self
                    .output_for_geometry(geometry)
                    .and_then(|output| i64::try_from(output.id.0).ok())
                    .unwrap_or(-1);
                let description = WindowDescription {
                    object_id: stable_id,
                    surface_id: stable_id,
                    client_texture: None,
                    window_id: stable_id,
                    texture_id,
                    title,
                    app_id,
                    width,
                    height,
                    surface_x: min_x,
                    surface_y: min_y,
                    surface_width: f64::from(logical_width),
                    surface_height: f64::from(logical_height),
                    texture_source_x,
                    texture_source_y,
                    texture_source_width,
                    texture_source_height,
                    geometry_x: f64::from(geometry.loc.x) - self.atlas_origin.x,
                    geometry_y: f64::from(geometry.loc.y) - self.atlas_origin.y,
                    geometry_width: f64::from(geometry.size.w),
                    geometry_height: f64::from(geometry.size.h),
                    monitor_id,
                    workspace_id: 1,
                    split_group_id: 0,
                    transient_parent_id: 0,
                    minimized: false,
                    fullscreen: false,
                    maximized: false,
                    pinned: false,
                    transform,
                    scale_120,
                    content_x: min_x,
                    content_y: min_y,
                    content_width: f64::from(logical_width),
                    content_height: f64::from(logical_height),
                    suppress_animations: true,
                    server_side_decorated: false,
                    opacity: 1.0,
                    surfaces: layers,
                    content_kind: WindowContentKind::PopupSurface,
                    opacity_class: WindowOpacityClass::ContentTranslucent,
                    pet: None,
                    ambient: None,
                    keyboard_inset: false,
                    client_title_bar: false,
                    wants_attention: false,
                };
                if let Some(previous) = windows.get_mut(window_count) {
                    *previous = description;
                } else {
                    windows.push(description);
                }
                window_count += 1;
            }
        }
        windows.truncate(window_count);
        let widgets = self.build_scene_widgets(
            &mut surface_windows,
            &mut widget_surfaces,
            &mut textures,
        );
        let split_dividers = self.mobile_split_dividers();
        self.scene_popups_scratch = popups;
        std::mem::swap(&mut self.scene_surface_windows, &mut surface_windows);
        self.scene_surface_windows_scratch = surface_windows;
        std::mem::swap(
            &mut self.scene_layer_surface_roots,
            &mut layer_surface_roots,
        );
        self.scene_layer_surface_roots_scratch = layer_surface_roots;
        std::mem::swap(&mut self.scene_surface_widgets, &mut widget_surfaces);
        self.scene_surface_widgets_scratch = widget_surfaces;
        Ok((windows, widgets, split_dividers, textures))
    }

    pub fn recycle_flutter_scene(
        &mut self,
        windows: Vec<WindowDescription>,
        textures: Vec<ExternalTextureFrame>,
    ) {
        debug_assert!(self.scene_windows_scratch.is_empty());
        debug_assert!(self.scene_textures_scratch.is_empty());
        self.scene_windows_scratch = windows;
        self.scene_textures_scratch = textures;
    }

    pub fn install_input_layout(
        &mut self,
        layout: InputLayoutSnapshot,
    ) -> (Option<InputLayoutSnapshot>, bool, bool) {
        let presentation_changed = layout
            .mobile_presentation()
            .is_some_and(|mobile| self.set_mobile_presentation(mobile));
        self.text_input
            .set_shell_capture(layout.keyboard_capture() || layout.exclusive_shell());
        let input_method_changed = self.synchronize_input_method();
        let first_generation_layout = self.input_layout.is_none();
        let routing_changed = input_routing_changed(self.input_layout.as_ref(), &layout);
        let visibility_changed = input_visibility_changed(self.input_layout.as_ref(), &layout);
        if visibility_changed {
            self.sampled_surface_ids.clear();
            self.sampled_surface_ids
                .extend(layout.visible_surface_ids.iter().copied());
            self.clear_visible_windows();
            for surface_id in &layout.visible_surface_ids {
                let Some(surface) = self.surfaces_by_id.get(surface_id) else {
                    continue;
                };
                let root = self.toplevel_candidate_surface(surface);
                if let Some(window_id) = self.surfaces.input_root_id(&root.id()) {
                    self.window_registry
                        .ensure(WindowId::new(window_id))
                        .visible = true;
                }
            }
            self.invalidate_idle_inhibition();
        }
        self.input_visibility_known = true;
        let previous = self.input_layout.replace(layout);
        if routing_changed {
            self.client_input_route_cache = None;
        }
        if first_generation_layout {
            // InputLayout is published from the live widget tree, after the
            // replacement Dart bridge has subscribed to cursor updates.
            self.queue_cursor_state_for_flutter_generation();
        }
        (
            previous,
            visibility_changed || input_method_changed || presentation_changed,
            routing_changed,
        )
    }
}

#[cfg(test)]
mod surface_tree_metadata_tests {
    use super::*;
    use smithay::backend::renderer::utils::SurfaceView;

    fn layer(x: i32) -> SurfaceTreeEntry {
        SurfaceTreeEntry {
            surface: ObjectId::null(),
            parent: None,
            view: Some(SurfaceView {
                src: Rectangle::from_size((100.0, 80.0).into()),
                dst: (100, 80).into(),
                offset: (x, 0).into(),
            }),
            buffer_size: Some((100, 80).into()),
            scale: 1,
            transform: Transform::Normal,
            alpha: None,
            opaque: vec![],
        }
    }

    #[test]
    fn unchanged_child_buffers_keep_metadata_while_reorders_do_not() {
        let mut tree = PublishedSurfaceTree::default();
        assert!(tree.update(vec![layer(0), layer(10)]));
        for _ in 0..120 {
            assert!(!tree.update(vec![layer(0), layer(10)]));
        }
        assert!(tree.update(vec![layer(10), layer(0)]));
        assert!(!tree.update(vec![layer(10), layer(0)]));
        assert!(tree.update(vec![layer(10)]));
        assert!(tree.update(vec![]));
    }

    #[test]
    fn sampling_and_parent_changes_invalidate_without_new_buffers() {
        let original = layer(0);
        let mut edits = vec![original.clone(); 7];
        edits[0].view.as_mut().unwrap().offset.x = 5;
        edits[1].view.as_mut().unwrap().src.size.w = 50.0;
        edits[2].scale = 2;
        edits[3].transform = Transform::_90;
        edits[4].alpha = Some(123);
        edits[5].opaque.push(Rectangle::from_size((100, 80).into()));
        edits[6].parent = Some(ObjectId::null());
        for edit in edits {
            let mut tree = PublishedSurfaceTree::default();
            tree.update(vec![original.clone()]);
            assert!(tree.update(vec![edit.clone()]));
            assert!(!tree.update(vec![edit]));
        }
    }
}
