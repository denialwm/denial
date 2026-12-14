//! Resident-output geometry and the turn between output transforms.

use super::*;

#[derive(Clone, Copy, Debug)]
pub(crate) struct RuntimeRenderOutput {
    pub(crate) output_id: OutputId,
    pub(crate) render_view_id: RenderViewId,
    pub(crate) configuration_generation: u64,
    pub(crate) target_size: PixelSize,
    pub(crate) transform: OutputTransform,
    pub(crate) logical_x: f64,
    pub(crate) logical_y: f64,
    pub(crate) logical_width: f64,
    pub(crate) logical_height: f64,
}

impl RuntimeRenderOutput {
    pub(crate) fn contains(self, x: f64, y: f64) -> bool {
        x >= self.logical_x
            && y >= self.logical_y
            && x < self.logical_x + self.logical_width
            && y < self.logical_y + self.logical_height
    }

    pub(crate) fn contains_inclusive(self, x: f64, y: f64) -> bool {
        x >= self.logical_x
            && y >= self.logical_y
            && x <= self.logical_x + self.logical_width
            && y <= self.logical_y + self.logical_height
    }

    /// The logical corner of the panel pixel that contains `(x, y)`, the
    /// pixel hit testing gives the point to. A point just inside the far
    /// edge belongs to the last pixel, not to the one past it.
    pub(crate) fn pixel_corner(self, x: f64, y: f64) -> (f64, f64) {
        let (width, height) = if self.transform.swaps_axes() {
            (self.target_size.height, self.target_size.width)
        } else {
            (self.target_size.width, self.target_size.height)
        };
        let snap = |value: f64, origin: f64, extent: f64, pixels: u32| {
            let scale = f64::from(pixels) / extent;
            if !scale.is_finite() || scale <= 0.0 {
                return value;
            }
            let pixel = ((value - origin) * scale)
                .floor()
                .clamp(0.0, f64::from(pixels.max(1) - 1));
            origin + pixel / scale
        };
        (
            snap(x, self.logical_x, self.logical_width, width),
            snap(y, self.logical_y, self.logical_height, height),
        )
    }

    pub(crate) fn intersects(self, x: f64, y: f64, width: f64, height: f64) -> bool {
        width > 0.0
            && height > 0.0
            && x < self.logical_x + self.logical_width
            && y < self.logical_y + self.logical_height
            && x + width > self.logical_x
            && y + height > self.logical_y
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OutputGeometryTransition {
    Immediate,
    AnimatedRotation,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct OutputRotationAdvance {
    pub(crate) advanced: bool,
}

fn transform_turns(transform: OutputTransform) -> i8 {
    match transform {
        OutputTransform::Normal | OutputTransform::Flipped => 0,
        // Flutter's affine coordinates have a downward-positive Y axis, so
        // Wayland's counter-clockwise transform names have negative visual
        // quarter turns here.
        OutputTransform::Rotate90 | OutputTransform::Flipped90 => -1,
        OutputTransform::Rotate180 | OutputTransform::Flipped180 => 2,
        OutputTransform::Rotate270 | OutputTransform::Flipped270 => 1,
    }
}

pub(crate) fn shortest_rotation_delta(previous: OutputTransform, current: OutputTransform) -> i8 {
    match (transform_turns(current) - transform_turns(previous)).rem_euclid(4) {
        0 => 0,
        1 => 1,
        2 => 2,
        3 => -1,
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_animation_follows_wayland_counter_clockwise_names() {
        assert_eq!(
            shortest_rotation_delta(OutputTransform::Normal, OutputTransform::Rotate90),
            -1
        );
        assert_eq!(
            shortest_rotation_delta(OutputTransform::Normal, OutputTransform::Rotate270),
            1
        );
        assert_eq!(
            shortest_rotation_delta(OutputTransform::Rotate90, OutputTransform::Rotate180),
            -1
        );
        assert_eq!(
            shortest_rotation_delta(OutputTransform::Rotate270, OutputTransform::Normal),
            -1
        );
        assert_eq!(
            shortest_rotation_delta(OutputTransform::Flipped, OutputTransform::Flipped90),
            -1
        );
    }
}
