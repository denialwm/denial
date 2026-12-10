//! Flutter owns fingerprint pixels; native only authorizes their presentation.
use super::*;

pub(super) const CHANNEL: &CStr = c"denial/fingerprint_scene";

/// One fingerprint layout for the shell to draw on an output.
pub(crate) struct FingerprintLayout {
    pub(crate) epoch: u64,
    pub(crate) black: bool,
    /// Translucent black scrim opacity (0.0..=1.0) drawn behind the target
    /// while awake on panels whose HBM brightens the whole display.
    pub(crate) dim_alpha: f64,
    pub(crate) image: bool,
    pub(crate) reveal: bool,
    pub(crate) fade: bool,
    /// The sensor's x, y, width and height, in panel pixels.
    pub(crate) rectangle: [f64; 4],
    /// The panel's width and height in pixels.
    pub(crate) panel: [f64; 2],
}

#[derive(Default)]
pub(super) struct FingerprintScene {
    pub(super) output: Option<OutputId>,
    pub(super) epoch: u64,
    pub(super) acknowledged: bool,
    message: Vec<u8>,
    pub(super) texture: Option<i64>,
}

impl FingerprintScene {
    fn acknowledge(&mut self, epoch: u64) {
        if epoch != 0 && epoch == self.epoch {
            self.acknowledged = true;
        }
    }
    pub(super) fn render_epoch(&self, output: OutputId) -> u64 {
        if self.acknowledged && self.output == Some(output) {
            self.epoch
        } else {
            0
        }
    }
}

impl FlutterRuntime {
    pub(crate) fn fingerprint_scene_epoch(&self) -> u64 {
        self.fingerprint_scene.epoch
    }

    // One compositor-owned presentation image is cached across cleanup and
    // authentication. Replacing it uses the normal Flutter texture leases;
    // neither scanout memory nor a released client DMA-BUF is retained here.
    pub(crate) fn register_fingerprint_texture(
        &mut self,
        image: ShmTextureFrame,
    ) -> Result<i64, Box<dyn Error>> {
        let id = if let Some(id) = self.fingerprint_scene.texture {
            id
        } else {
            let id = (1..=i64::MAX)
                .rev()
                .find(|id| !self.registered_external_textures.contains(id))
                .ok_or("external texture identifiers exhausted")?;
            self.host().engine().register_external_texture(id)?;
            self.registered_external_textures.insert(id);
            self.fingerprint_scene.texture = Some(id);
            id
        };
        self.changed_texture_scratch.clear();
        self.handler.set_external_texture_sources(
            [ExternalTextureFrame::from_shm(id, image, false)],
            &mut self.changed_texture_scratch,
        );
        self.stage_changed_textures();
        Ok(id)
    }

    pub(crate) fn set_fingerprint_scene(
        &mut self,
        output: OutputId,
        layout: FingerprintLayout,
    ) -> Result<(), Box<dyn Error>> {
        let FingerprintLayout {
            epoch,
            black,
            dim_alpha,
            image,
            reveal,
            fade,
            rectangle,
            panel,
        } = layout;
        let geometry = self
            .render_outputs
            .iter()
            .find(|o| o.output_id == output)
            .ok_or("fingerprint render output disappeared")?;
        let (target, image_transform) = logical_target(geometry.transform, rectangle, panel);
        let message = serde_json::to_vec(&serde_json::json!({
            "epoch": epoch, "black": black, "dimAlpha": dim_alpha, "reveal": reveal, "fade": fade,
            "texture": if image { self.fingerprint_scene.texture } else { None },
            "x": geometry.logical_x + target[0] * geometry.logical_width,
            "y": geometry.logical_y + target[1] * geometry.logical_height,
            "width": target[2] * geometry.logical_width,
            "height": target[3] * geometry.logical_height,
            "imageTransform": image_transform,
            "outputX": geometry.logical_x, "outputY": geometry.logical_y,
            "outputWidth": geometry.logical_width, "outputHeight": geometry.logical_height,
        }))?;
        self.fingerprint_scene.output = Some(output);
        self.fingerprint_scene.epoch = epoch;
        self.fingerprint_scene.acknowledged = false;
        self.fingerprint_scene.message = message;
        self.host()
            .engine()
            .send_platform_message(CHANNEL, &self.fingerprint_scene.message)?;
        Ok(())
    }

    pub(super) fn handle_fingerprint_scene(&mut self, data: &[u8]) -> Vec<u8> {
        if data == b"sync" {
            return self.fingerprint_scene.message.clone();
        }
        if data.len() <= 20
            && let Ok(text) = std::str::from_utf8(data)
            && let Ok(epoch) = text.parse::<u64>()
        {
            self.fingerprint_scene.acknowledge(epoch);
        }
        Vec::new()
    }
}

/// The sensor rectangle (panel pixels, native orientation) as fractions of
/// the output in its current orientation, and the 2x2 matrix that turns the
/// image's native axes into logical ones: the columns are where native +x and
/// +y point on screen. The client draws the image for the unrotated panel, so
/// Flutter turns it with the output and scanout turns it back.
fn logical_target(
    transform: OutputTransform,
    rectangle: [f64; 4],
    panel: [f64; 2],
) -> ([f64; 4], [f64; 4]) {
    let (left, top) = transform.native_to_logical(rectangle[0] / panel[0], rectangle[1] / panel[1]);
    let (right, bottom) = transform.native_to_logical(
        (rectangle[0] + rectangle[2]) / panel[0],
        (rectangle[1] + rectangle[3]) / panel[1],
    );
    let (origin_x, origin_y) = transform.native_to_logical(0.0, 0.0);
    let (x_axis_x, x_axis_y) = transform.native_to_logical(1.0, 0.0);
    let (y_axis_x, y_axis_y) = transform.native_to_logical(0.0, 1.0);
    (
        [
            left.min(right),
            top.min(bottom),
            (right - left).abs(),
            (bottom - top).abs(),
        ],
        [
            x_axis_x - origin_x,
            x_axis_y - origin_y,
            y_axis_x - origin_x,
            y_axis_y - origin_y,
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotated_target_stays_on_the_physical_sensor() {
        // Roadstr: a 204 px sensor near the bottom of a 1220x2712 panel.
        let rectangle = [508.0, 2338.0, 204.0, 204.0];
        let panel = [1220.0, 2712.0];
        let (normal, identity) = logical_target(OutputTransform::Normal, rectangle, panel);
        assert_eq!(identity, [1.0, 0.0, 0.0, 1.0]);
        assert!((normal[0] - 508.0 / 1220.0).abs() < 1e-12);
        assert!((normal[1] - 2338.0 / 2712.0).abs() < 1e-12);
        for transform in [
            OutputTransform::Rotate90,
            OutputTransform::Rotate180,
            OutputTransform::Rotate270,
            OutputTransform::Flipped,
            OutputTransform::Flipped90,
            OutputTransform::Flipped180,
            OutputTransform::Flipped270,
        ] {
            let (target, _) = logical_target(transform, rectangle, panel);
            // Scanout maps the logical rectangle back onto the sensor.
            let (x0, y0) = transform.logical_to_native(target[0], target[1]);
            let (x1, y1) =
                transform.logical_to_native(target[0] + target[2], target[1] + target[3]);
            let native = [x0.min(x1) * panel[0], y0.min(y1) * panel[1]];
            assert!((native[0] - rectangle[0]).abs() < 1e-9, "{transform:?}");
            assert!((native[1] - rectangle[1]).abs() < 1e-9, "{transform:?}");
            assert!(((x1 - x0).abs() * panel[0] - rectangle[2]).abs() < 1e-9);
            assert!(((y1 - y0).abs() * panel[1] - rectangle[3]).abs() < 1e-9);
        }
        // Turned a quarter clockwise, native +x points down the screen.
        let (_, quarter) = logical_target(OutputTransform::Rotate90, rectangle, panel);
        assert_eq!(quarter, [0.0, 1.0, -1.0, 0.0]);
    }
    #[test]
    fn stale_layout_acknowledgement_cannot_authorize_capture_or_cleanup() {
        let mut scene = FingerprintScene::default();
        scene.epoch = 7;
        scene.acknowledge(6);
        assert!(!scene.acknowledged);
        scene.acknowledge(7);
        assert!(scene.acknowledged);
        scene.epoch = 8;
        scene.acknowledged = false;
        scene.acknowledge(7);
        assert!(!scene.acknowledged);
        scene.acknowledge(0);
        assert!(!scene.acknowledged);
        scene.acknowledge(8);
        assert!(scene.acknowledged);
    }
}
