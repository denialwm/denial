//! Native client-tree composition, independent of shell placement/effects.
//!
//! Plans retain Wayland's client-local geometry. Desktop movement, overview
//! transforms and workspace animations do not invalidate the client image.
//! Popup trees remain independent scene siblings. GPU storage, input revisions
//! and fence ownership are supplied by the external-texture renderer.

use std::collections::BTreeSet;

use denial_stagecraft::fast_map::FastHashMap as HashMap;
use std::sync::Arc;

use denial_flutter_engine::ExternalTexturePresentation;

use crate::options::{MAX_OUTPUT_SCALE, MIN_OUTPUT_SCALE};
use crate::wayland_frontend::canvas_rect_to_buffer;
use crate::wire::SurfaceLayerDescription;
pub(in crate::flutter_runtime) use denial_stagecraft::native_window::{
    NATIVE_WINDOW_TEXTURE_NAMESPACE, is_native_window_texture, warn_window_copied,
};

const MAX_NATIVE_WINDOW_PLANS: usize = 32;
const MAX_NATIVE_WINDOW_LAYERS: usize = 32;
const MAX_NATIVE_WINDOW_DIMENSION: u32 = 8192;
const MAX_NATIVE_WINDOW_PIXELS: u64 = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::flutter_runtime) struct ClientRect {
    pub(in crate::flutter_runtime) x: f64,
    pub(in crate::flutter_runtime) y: f64,
    pub(in crate::flutter_runtime) width: f64,
    pub(in crate::flutter_runtime) height: f64,
}

impl ClientRect {
    pub(in crate::flutter_runtime) fn new(x: f64, y: f64, width: f64, height: f64) -> Option<Self> {
        let rect = Self {
            x,
            y,
            width,
            height,
        };
        (x.is_finite()
            && y.is_finite()
            && width.is_finite()
            && height.is_finite()
            && width > 0.0
            && height > 0.0
            && (x + width).is_finite()
            && (y + height).is_finite())
        .then_some(rect)
    }

    fn right(self) -> f64 {
        self.x + self.width
    }
    fn bottom(self) -> f64 {
        self.y + self.height
    }

    fn intersection(self, other: Self) -> Option<Self> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        Self::new(
            x,
            y,
            self.right().min(other.right()) - x,
            self.bottom().min(other.bottom()) - y,
        )
    }

    fn contains(self, other: Self) -> bool {
        self.x <= other.x
            && self.y <= other.y
            && self.right() >= other.right()
            && self.bottom() >= other.bottom()
    }
}

/// Whether the merge pass reproduces an input's presentation: none, or a
/// virtual canvas that only crops its buffer. Canvases that place the image
/// or paint a background, such as mobile inset strips, keep the surface tree.
pub(super) fn reproduces_presentation(presentation: &ExternalTexturePresentation) -> bool {
    // The engine applies only presentations with a canvas width.
    let presented = presentation.width > 0.0;
    if !presented {
        return true;
    }
    let [x, y, width, height] = presentation.source;
    let canvas = [0.0, 0.0, presentation.width, presentation.height];
    let paints_background = presentation.background[2] > 0.0 && presentation.background[3] > 0.0;
    presentation.width.is_finite()
        && presentation.height.is_finite()
        && presentation.height > 0.0
        && presentation.destination == canvas
        && !paints_background
        && ClientRect::new(x, y, width, height).is_some()
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct NativeWindowLayer {
    pub(super) texture_id: i64,
    pub(super) destination: ClientRect,
    pub(super) source: ClientRect,
    pub(super) transform: u32,
    pub(super) opacity: f32,
    pub(super) opaque: bool,
    /// Destination clipped to the canvas.
    pub(super) visible: ClientRect,
}

/// How one buffer of a layer shows, as committed with that buffer. A plan
/// follows the newest commit at once, while buffers reach the screen a frame
/// tick or two later: a buffer drawn before its successor keeps its own
/// placement, so a hidden layer's pixel is never stretched over the window
/// and never covers what its successor will.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::flutter_runtime) struct LayerPlacement {
    destination: ClientRect,
    source: ClientRect,
    transform: u32,
    opacity: f32,
    opaque: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ClientVertex {
    pub(super) position: [f32; 2],
    pub(super) uv: [f32; 2],
}

impl NativeWindowLayer {
    pub(super) fn placement(&self) -> LayerPlacement {
        LayerPlacement {
            destination: self.destination,
            source: self.source,
            transform: self.transform,
            opacity: self.opacity,
            opaque: self.opaque,
        }
    }

    /// Inverse of RotatedBox followed by the optional horizontal reflection,
    /// matching the existing Wayland buffer-transform contract. Crops remain
    /// in buffer coordinates even when the destination axes are swapped.
    pub(super) fn uv_at(&self, point: [f64; 2], buffer_size: [u32; 2]) -> Option<[f32; 2]> {
        self.uv_in_rect(self.destination, point, buffer_size)
    }

    fn uv_in_rect(
        &self,
        rect: ClientRect,
        point: [f64; 2],
        buffer_size: [u32; 2],
    ) -> Option<[f32; 2]> {
        if buffer_size.contains(&0) {
            return None;
        }
        let mut u = (point[0] - rect.x) / rect.width;
        let v = (point[1] - rect.y) / rect.height;
        if self.transform & 4 != 0 {
            u = 1.0 - u;
        }
        let [u, v] = match self.transform & 3 {
            0 => [u, v],
            1 => [v, 1.0 - u],
            2 => [1.0 - u, 1.0 - v],
            _ => [1.0 - v, u],
        };
        Some([
            ((self.source.x + u * self.source.width) / f64::from(buffer_size[0])) as f32,
            ((self.source.y + v * self.source.height) / f64::from(buffer_size[1])) as f32,
        ])
    }

    /// Strict crop texel limits used by the native sampler, including crops
    /// narrower than one texel. The input may be an older accepted mailbox
    /// buffer during resize; never sample beyond its actual backing.
    pub(super) fn sample_limits(&self, buffer_size: [u32; 2]) -> Option<[f32; 4]> {
        let source = self.source.intersection(ClientRect::new(
            0.0,
            0.0,
            f64::from(buffer_size[0]),
            f64::from(buffer_size[1]),
        )?)?;
        let half_x = (source.width * 0.5).min(0.5);
        let half_y = (source.height * 0.5).min(0.5);
        Some([
            ((source.x + half_x) / f64::from(buffer_size[0])) as f32,
            ((source.y + half_y) / f64::from(buffer_size[1])) as f32,
            ((source.right() - half_x) / f64::from(buffer_size[0])) as f32,
            ((source.bottom() - half_y) / f64::from(buffer_size[1])) as f32,
        ])
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::flutter_runtime) struct NativeWindowPlan {
    pub(super) window_id: u64,
    pub(super) texture_id: i64,
    pub(in crate::flutter_runtime) canvas: ClientRect,
    pub(in crate::flutter_runtime) scale: f64,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) layers: Vec<NativeWindowLayer>,
    /// Window-level presentation applied to the composed content image, such
    /// as a mobile status-bar inset backing strip.
    pub(super) presentation: Option<ExternalTexturePresentation>,
}

impl NativeWindowPlan {
    pub(in crate::flutter_runtime) fn new(
        window_id: u64,
        canvas: ClientRect,
        scale: f64,
        surfaces: &[SurfaceLayerDescription],
    ) -> Option<Self> {
        Self::build(window_id, canvas, scale, surfaces, None)
    }

    /// Builds a plan for a window whose presented frame `frame` may extend
    /// above its client `content` rectangle (a mobile status-bar inset).
    pub(in crate::flutter_runtime) fn new_with_inset(
        window_id: u64,
        frame: ClientRect,
        content: Option<ClientRect>,
        scale: f64,
        surfaces: &[SurfaceLayerDescription],
    ) -> Option<Self> {
        let top_inset = content.filter(|content| {
            (frame.x - content.x).abs() < 0.01
                && (frame.width - content.width).abs() < 0.01
                && frame.y < content.y - 0.01
                && (frame.bottom() - content.bottom()).abs() < 0.01
        });
        let Some(content) = top_inset else {
            return Self::build(window_id, frame, scale, surfaces, None);
        };
        let top = content.y - frame.y;
        let frame_width = (frame.width * scale).round();
        let frame_height = (frame.height * scale).round();
        if !frame_width.is_finite()
            || !frame_height.is_finite()
            || frame_width < 1.0
            || frame_height < 1.0
            || frame_width > f64::from(MAX_NATIVE_WINDOW_DIMENSION)
            || frame_height > f64::from(MAX_NATIVE_WINDOW_DIMENSION)
        {
            return None;
        }
        let content_width = (content.width * scale).ceil();
        let content_height = (content.height * scale).ceil();
        let sy = frame_height / frame.height;
        let bg_h = (top * sy).clamp(0.0, frame_height);
        let dest_h = (frame_height - bg_h).max(0.0);
        if bg_h <= 0.0 || dest_h <= 0.0 {
            return Self::build(window_id, frame, scale, surfaces, None);
        }
        let presentation = ExternalTexturePresentation {
            struct_size: std::mem::size_of::<ExternalTexturePresentation>(),
            width: frame_width,
            height: frame_height,
            source: [0.0, 0.0, content_width, content_height],
            destination: [0.0, bg_h, frame_width, dest_h],
            background: [0.0, 0.0, frame_width, bg_h],
            background_argb: 0xff000000,
        };
        Self::build(window_id, content, scale, surfaces, Some(presentation))
    }

    fn build(
        window_id: u64,
        canvas: ClientRect,
        scale: f64,
        surfaces: &[SurfaceLayerDescription],
        presentation: Option<ExternalTexturePresentation>,
    ) -> Option<Self> {
        if window_id == 0
            || window_id >= NATIVE_WINDOW_TEXTURE_NAMESPACE
            || !scale.is_finite()
            || !(MIN_OUTPUT_SCALE..=MAX_OUTPUT_SCALE).contains(&scale)
            || ClientRect::new(canvas.x, canvas.y, canvas.width, canvas.height).is_none()
        {
            return None;
        }
        let width = (canvas.width * scale).ceil();
        let height = (canvas.height * scale).ceil();
        if width < 1.0
            || height < 1.0
            || width > f64::from(MAX_NATIVE_WINDOW_DIMENSION)
            || height > f64::from(MAX_NATIVE_WINDOW_DIMENSION)
        {
            return None;
        }
        let width = width as u32;
        let height = height as u32;
        if u64::from(width) * u64::from(height) > MAX_NATIVE_WINDOW_PIXELS {
            return None;
        }
        let mut layers = Vec::new();
        let mut opaque_covers = Vec::<ClientRect>::new();
        let mut contributing = 0;
        for surface in surfaces.iter().rev() {
            if surface.popup_root_surface_id != 0
                || surface.texture_id == 0
                || surface.opacity == 0.0
            {
                continue;
            }
            // Synthetic sources must not depend on other synthetic sources.
            if surface.texture_id >= NATIVE_WINDOW_TEXTURE_NAMESPACE
                || surface.transform > 7
                || !surface.opacity.is_finite()
                || !(0.0..=1.0).contains(&surface.opacity)
                || surface.width == 0
                || surface.height == 0
            {
                return None;
            }
            let destination = ClientRect::new(
                surface.surface_x,
                surface.surface_y,
                surface.surface_width,
                surface.surface_height,
            )?;
            let Some(visible) = destination.intersection(canvas) else {
                continue;
            };
            // Covered layers stay in the plan: a cover without a current
            // buffer is not drawn, and what it covers shows instead.
            if !opaque_covers.iter().any(|cover| cover.contains(visible)) {
                contributing += 1;
            }
            let source = ClientRect::new(
                surface.texture_source_x,
                surface.texture_source_y,
                surface.texture_source_width,
                surface.texture_source_height,
            )?;
            if source.x < 0.0
                || source.y < 0.0
                || source.right() > f64::from(surface.width)
                || source.bottom() > f64::from(surface.height)
            {
                return None;
            }
            if surface.opaque && surface.opacity == 1.0 {
                opaque_covers.push(visible);
            }
            layers.push(NativeWindowLayer {
                texture_id: i64::try_from(surface.texture_id).ok()?,
                destination,
                source,
                transform: surface.transform,
                opacity: surface.opacity,
                opaque: surface.opaque,
                visible,
            });
            if layers.len() > MAX_NATIVE_WINDOW_LAYERS {
                return None;
            }
        }
        // Preserve the existing zero-copy route for a single contributing image,
        // unless a multi-surface window carries a window-level inset strip.
        let min_contributing = if window_id == crate::flutter_runtime::cursor_scene::WINDOW
            || (presentation.is_some() && layers.len() >= 2)
        {
            1
        } else {
            2
        };
        if contributing < min_contributing {
            return None;
        }
        layers.reverse();
        Some(Self {
            window_id,
            texture_id: (NATIVE_WINDOW_TEXTURE_NAMESPACE | window_id) as i64,
            canvas,
            scale,
            width,
            height,
            layers,
            presentation,
        })
    }

    /// Window presentation adapted for a direct single-layer buffer whose pixel
    /// size may differ slightly from `(self.width, self.height)`.
    pub(super) fn presentation_for_buffer(
        &self,
        buffer: [u32; 2],
    ) -> Option<ExternalTexturePresentation> {
        let mut presentation = self.presentation?;
        presentation.source = [0.0, 0.0, f64::from(buffer[0]), f64::from(buffer[1])];
        Some(presentation)
    }

    /// Presented texture dimensions (`width`, `height`, `source_width`,
    /// `source_height`) published to Flutter in `ClientTextureDescription`.
    pub(super) fn presented_dimensions(&self) -> (u32, u32, f64, f64) {
        match self.presentation {
            Some(presentation) => (
                presentation.width.round().max(1.0) as u32,
                presentation.height.round().max(1.0) as u32,
                presentation.width,
                presentation.height,
            ),
            None => (
                self.width,
                self.height,
                self.canvas.width * self.scale,
                self.canvas.height * self.scale,
            ),
        }
    }

    /// Places layer `index` as its current buffer was committed. False when
    /// that leaves it outside the window: the buffer is not drawn.
    pub(super) fn place(&mut self, index: usize, placement: LayerPlacement) -> bool {
        let Some(visible) = placement.destination.intersection(self.canvas) else {
            return false;
        };
        let layer = &mut self.layers[index];
        layer.destination = placement.destination;
        layer.source = placement.source;
        layer.transform = placement.transform;
        layer.opacity = placement.opacity;
        layer.opaque = placement.opaque;
        layer.visible = visible;
        true
    }

    /// Whether layer `index` alone is the window's picture when no other
    /// layer is drawn: upright and solid, all of its `buffer` over all of
    /// the window. Sampling that buffer then shows what a merge would.
    pub(super) fn fills_window(
        &self,
        index: usize,
        presentation: &ExternalTexturePresentation,
        buffer: [u32; 2],
    ) -> bool {
        let layer = &self.layers[index];
        let source = layer.source;
        layer.transform == 0
            && layer.opacity == 1.0
            && layer.destination == self.canvas
            && reproduces_presentation(presentation)
            && canvas_rect_to_buffer(
                Some(presentation),
                [source.x, source.y, source.width, source.height],
            ) == [0.0, 0.0, f64::from(buffer[0]), f64::from(buffer[1])]
    }

    /// Per layer, whether this frame draws it: it has a current buffer and
    /// no drawn opaque layer above covers it.
    pub(super) fn drawn(&self, current: &[bool]) -> Vec<bool> {
        let mut covers = Vec::<ClientRect>::new();
        let mut drawn = vec![false; self.layers.len()];
        for (index, layer) in self.layers.iter().enumerate().rev() {
            if !current.get(index).copied().unwrap_or(false)
                || covers.iter().any(|cover| cover.contains(layer.visible))
            {
                continue;
            }
            drawn[index] = true;
            if layer.opaque && layer.opacity == 1.0 {
                covers.push(layer.visible);
            }
        }
        drawn
    }

    /// Cropped inputs are published as virtual canvases, so layer sources
    /// address those canvases. Map them into the buffers the pass samples,
    /// using the presentation current with each input buffer, in layer order.
    /// `None` marks a layer without a current buffer; it is not drawn.
    pub(super) fn presented(
        &self,
        presentations: &[Option<ExternalTexturePresentation>],
    ) -> Option<Self> {
        if presentations.len() != self.layers.len() {
            return None;
        }
        let mut layers = Vec::with_capacity(self.layers.len());
        for (layer, presentation) in self.layers.iter().zip(presentations) {
            let Some(presentation) = presentation else {
                continue;
            };
            if !reproduces_presentation(presentation) {
                return None;
            }
            let source = layer.source;
            let [x, y, width, height] = canvas_rect_to_buffer(
                Some(presentation),
                [source.x, source.y, source.width, source.height],
            );
            layers.push(NativeWindowLayer {
                source: ClientRect::new(x, y, width, height)?,
                ..layer.clone()
            });
        }
        Some(Self {
            window_id: self.window_id,
            texture_id: self.texture_id,
            canvas: self.canvas,
            scale: self.scale,
            width: self.width,
            height: self.height,
            layers,
            presentation: self.presentation,
        })
    }

    /// Where `rect` of `layer`'s input canvas (`[x, y, width, height]`, or
    /// all of it when None) shows in the presented window, as unit rects of the
    /// window's presented canvas (including the backing strip when top-edge
    /// pixels sampled by the strip change).
    pub(super) fn window_damage(
        &self,
        layer: &NativeWindowLayer,
        rect: Option<[f64; 4]>,
    ) -> Option<([f64; 4], Option<[f64; 4]>)> {
        let shown = match rect {
            // Rotated layers change where they show as a whole.
            Some([x, y, width, height]) if layer.transform == 0 => {
                let changed = layer
                    .source
                    .intersection(ClientRect::new(x, y, width, height)?)?;
                let scale_x = layer.destination.width / layer.source.width;
                let scale_y = layer.destination.height / layer.source.height;
                ClientRect::new(
                    layer.destination.x + (changed.x - layer.source.x) * scale_x,
                    layer.destination.y + (changed.y - layer.source.y) * scale_y,
                    changed.width * scale_x,
                    changed.height * scale_y,
                )?
            }
            _ => layer.destination,
        };
        // A texel of the merged image beside a change can blend into it.
        let margin = 1.0 / self.scale;
        let shown = ClientRect::new(
            shown.x - margin,
            shown.y - margin,
            shown.width + 2.0 * margin,
            shown.height + 2.0 * margin,
        )?
        .intersection(layer.visible)?;
        let content_unit = [
            (shown.x - self.canvas.x) / self.canvas.width,
            (shown.y - self.canvas.y) / self.canvas.height,
            shown.width / self.canvas.width,
            shown.height / self.canvas.height,
        ];
        let Some(presentation) = self.presentation else {
            return Some((content_unit, None));
        };
        let dest = presentation.destination;
        let mapped = [
            (dest[0] + content_unit[0] * dest[2]) / presentation.width,
            (dest[1] + content_unit[1] * dest[3]) / presentation.height,
            content_unit[2] * dest[2] / presentation.width,
            content_unit[3] * dest[3] / presentation.height,
        ];
        let bg = presentation.background;
        let sample_x = 5.0 / f64::from(self.width).max(1.0);
        let sample_y = 5.0 / f64::from(self.height).max(1.0);
        let touches_strip_sample = bg[2] > 0.0
            && bg[3] > 0.0
            && content_unit[0] <= sample_x + (1.0 / f64::from(self.width).max(1.0))
            && content_unit[1] <= sample_y + (1.0 / f64::from(self.height).max(1.0))
            && content_unit[0] + content_unit[2] >= sample_x
            && content_unit[1] + content_unit[3] >= sample_y;
        let strip_unit = touches_strip_sample.then_some([
            bg[0] / presentation.width,
            bg[1] / presentation.height,
            bg[2] / presentation.width,
            bg[3] / presentation.height,
        ]);
        Some((mapped, strip_unit))
    }

    pub(super) fn vertices(
        &self,
        layer: &NativeWindowLayer,
        buffer_size: [u32; 2],
    ) -> Option<[ClientVertex; 4]> {
        let visible = layer.destination.intersection(self.canvas)?;
        let canvas_px = ClientRect::new(
            0.0,
            0.0,
            self.canvas.width * self.scale,
            self.canvas.height * self.scale,
        )?;
        let raw = [
            (layer.destination.x - self.canvas.x) * self.scale,
            (layer.destination.y - self.canvas.y) * self.scale,
            layer.destination.width * self.scale,
            layer.destination.height * self.scale,
        ];
        if let Some(dest_px) =
            snapped_unit_pixel_rect(layer, buffer_size, raw, [canvas_px.width, canvas_px.height])
        {
            let visible_px = dest_px.intersection(canvas_px)?;
            let points = [
                [visible_px.x, visible_px.y],
                [visible_px.right(), visible_px.y],
                [visible_px.x, visible_px.bottom()],
                [visible_px.right(), visible_px.bottom()],
            ];
            let mut vertices = [ClientVertex {
                position: [0.0; 2],
                uv: [0.0; 2],
            }; 4];
            for (vertex, point) in vertices.iter_mut().zip(points) {
                vertex.position = [point[0] as f32, point[1] as f32];
                vertex.uv = layer.uv_in_rect(dest_px, point, buffer_size)?;
            }
            return Some(vertices);
        }
        let points = [
            [visible.x, visible.y],
            [visible.right(), visible.y],
            [visible.x, visible.bottom()],
            [visible.right(), visible.bottom()],
        ];
        let mut vertices = [ClientVertex {
            position: [0.0; 2],
            uv: [0.0; 2],
        }; 4];
        for (vertex, point) in vertices.iter_mut().zip(points) {
            vertex.position = [
                ((point[0] - self.canvas.x) * self.scale) as f32,
                ((point[1] - self.canvas.y) * self.scale) as f32,
            ];
            vertex.uv = layer.uv_at(point, buffer_size)?;
        }
        Some(vertices)
    }
}

fn is_integral_texel(value: f64) -> bool {
    value.is_finite() && (value - value.round()).abs() <= 1e-4
}

/// True when a layer's physical extent matches an integral source texel count
/// within the <= 1 px rounding window of fractional-scale Wayland buffers.
fn is_unit_pixel_extent(raw_extent: f64, source_extent: f64) -> bool {
    is_integral_texel(source_extent)
        && source_extent >= 2.0
        && raw_extent > 0.0
        && (raw_extent - source_extent).abs() <= 1.0 + 1e-3
        && (source_extent / raw_extent - 1.0).abs() <= 0.02
}

/// Snaps a 1:1 layer's physical origin along one axis to a whole output pixel
/// without pulling away from a canvas edge the unsnapped layer covered.
fn snap_unit_axis_origin(
    raw_origin: f64,
    raw_extent: f64,
    source_extent: f64,
    canvas_extent: f64,
) -> Option<f64> {
    let nearest = raw_origin.round();
    let covers_start = raw_origin <= 1e-3;
    let covers_end = raw_origin + raw_extent >= canvas_extent - 1e-3;
    let target_end = canvas_extent.round();
    let accepts = |origin: f64| {
        (!covers_start || origin <= 1e-3)
            && (!covers_end || origin + source_extent >= target_end - 1e-3)
    };
    if (raw_origin - nearest).abs() <= 1e-6 {
        return accepts(nearest).then_some(nearest);
    }
    let floor = raw_origin.floor();
    let ceil = raw_origin.ceil();
    let other = if nearest == ceil { floor } else { ceil };
    [nearest, other].into_iter().find(|&origin| accepts(origin))
}

/// When `layer` maps 1:1 texels to physical pixels (within fractional-scale
/// rounding), returns its canvas-relative physical rectangle snapped to whole
/// pixels with its exact integer source extent. This keeps texel centers on
/// output pixel centers even when linear sampling is active (for example, an
/// RGB page layer composited beside a YCbCr video layer or in a merge pass).
fn snapped_unit_pixel_rect(
    layer: &NativeWindowLayer,
    buffer_size: [u32; 2],
    raw: [f64; 4],
    canvas: [f64; 2],
) -> Option<ClientRect> {
    if buffer_size.contains(&0)
        || !is_integral_texel(layer.source.x)
        || !is_integral_texel(layer.source.y)
        || layer.source.x < -1e-4
        || layer.source.y < -1e-4
        || layer.source.right() > f64::from(buffer_size[0]) + 1e-4
        || layer.source.bottom() > f64::from(buffer_size[1]) + 1e-4
    {
        return None;
    }
    let rotated = (layer.transform & 1) != 0;
    let (src_w, src_h) = if rotated {
        (layer.source.height, layer.source.width)
    } else {
        (layer.source.width, layer.source.height)
    };
    if !is_unit_pixel_extent(raw[2], src_w) || !is_unit_pixel_extent(raw[3], src_h) {
        return None;
    }
    let width = src_w.round();
    let height = src_h.round();
    let x = snap_unit_axis_origin(raw[0], raw[2], width, canvas[0])?;
    let y = snap_unit_axis_origin(raw[1], raw[3], height, canvas[1])?;
    ClientRect::new(x, y, width, height)
}

#[derive(Debug)]
pub(super) struct VersionedWindowPlan {
    pub(super) revision: u64,
    pub(super) plan: NativeWindowPlan,
}

/// Geometry revision is separate from input buffer revisions. Replacing a
/// child buffer invalidates the merged image without rebuilding its geometry.
#[derive(Default)]
pub(super) struct NativeWindowRegistry {
    plans: HashMap<i64, Arc<VersionedWindowPlan>>,
    dependents: HashMap<i64, BTreeSet<i64>>,
    next_revision: u64,
}

impl NativeWindowRegistry {
    pub(super) fn upsert(&mut self, plan: NativeWindowPlan) -> Option<Arc<VersionedWindowPlan>> {
        if let Some(previous) = self.plans.get(&plan.texture_id)
            && previous.plan == plan
        {
            return Some(Arc::clone(previous));
        }
        if !self.plans.contains_key(&plan.texture_id)
            && plan.texture_id != crate::flutter_runtime::cursor_scene::TEXTURE
            && self.plans.len() >= MAX_NATIVE_WINDOW_PLANS
        {
            return None;
        }
        let revision = self.next_revision.checked_add(1)?;
        self.next_revision = revision;
        self.remove(plan.texture_id);
        for layer in &plan.layers {
            self.dependents
                .entry(layer.texture_id)
                .or_default()
                .insert(plan.texture_id);
        }
        let versioned = Arc::new(VersionedWindowPlan { revision, plan });
        self.plans
            .insert(versioned.plan.texture_id, Arc::clone(&versioned));
        Some(versioned)
    }

    /// System images also use high IDs (allocated down from i64::MAX).
    /// Namespace magnitude alone does not establish a native client image.
    pub(super) fn handles_texture(&self, texture_id: i64) -> bool {
        self.plans.contains_key(&texture_id)
    }

    pub(super) fn get(&self, texture_id: i64) -> Option<Arc<VersionedWindowPlan>> {
        self.plans.get(&texture_id).map(Arc::clone)
    }

    /// Forgets the window of `texture_id`; true when it was one.
    pub(super) fn remove(&mut self, texture_id: i64) -> bool {
        let Some(previous) = self.plans.remove(&texture_id) else {
            return false;
        };
        for layer in &previous.plan.layers {
            if let Some(dependents) = self.dependents.get_mut(&layer.texture_id) {
                dependents.remove(&texture_id);
                if dependents.is_empty() {
                    self.dependents.remove(&layer.texture_id);
                }
            }
        }
        true
    }

    pub(super) fn include_dependents(&self, changed: &mut Vec<i64>) {
        let mut additional = BTreeSet::new();
        for input in changed.iter() {
            if let Some(dependents) = self.dependents.get(input) {
                additional.extend(dependents.iter().copied());
            }
        }
        for texture_id in additional {
            if !changed.contains(&texture_id) {
                changed.push(texture_id);
            }
        }
    }
}

#[cfg(test)]
#[path = "native_window/tests.rs"]
mod tests;
