//! Output rotations: deniald turns an output's old frame out and its new
//! layout in, Android's way. While an output turns, every frame the
//! composer draws for it is copied into a layer, and one more draw puts the
//! frame shown before the rotation (the snapshot) and that layer back into
//! the output buffer, each turned and faded, over black.

use super::*;
use device::{RotationDraw, RotationPass};

pub use device::LayerMap as RotationLayer;

#[derive(Default)]
struct View {
    /// The buffer the output showed when the rotation began, until the
    /// rotation's first draw copies it.
    shown: Option<Arc<Image>>,
    snapshot: Option<Arc<Image>>,
    live: Option<Arc<Image>>,
}

#[derive(Default)]
pub(crate) struct Rotations {
    /// Made on the first rotation and kept.
    pass: Option<RotationPass>,
    views: HashMap<i64, View>,
}

impl SceneComposer {
    /// Keeps what `view_id` shows now as the snapshot its rotation turns
    /// out. False when the composer did not draw it whole or cannot copy
    /// it: the rotation then has no snapshot.
    pub fn keep_rotation_snapshot(&self, view_id: i64) -> bool {
        let shown = lock(&self.state)
            .shown
            .get(&view_id)
            .filter(|image| image.copyable)
            .cloned();
        let kept = shown.is_some();
        let mut rotations = lock(&self.rotations);
        let view = rotations.views.entry(view_id).or_default();
        view.shown = shown;
        if !kept {
            view.snapshot = None;
        }
        kept
    }

    /// Draws `view_id`'s rotation into `framebuffer` after the frame the
    /// composer just drew there: the live layer (that frame, `None` while
    /// it is not shown) and the snapshot over it, over black. The completion
    /// of the draw, which replaces the frame's. `wait` is what drew the
    /// frame when the composer did not (a GLES fence).
    pub fn draw_rotation(
        &self,
        view_id: i64,
        framebuffer: u32,
        live: Option<RotationLayer>,
        snapshot: RotationLayer,
        wait: Option<OwnedFd>,
    ) -> Result<Option<OwnedFd>, String> {
        let target = lock(&self.state)
            .targets
            .get(&framebuffer)
            .cloned()
            .ok_or("Stagecraft: a rotation on an output buffer it did not import")?;
        if !target.copyable {
            return Err("Stagecraft: a rotation on an output buffer it cannot copy".into());
        }
        let mut rotations = lock(&self.rotations);
        let Rotations { pass, views } = &mut *rotations;
        let view = views
            .get_mut(&view_id)
            .ok_or("Stagecraft: a rotation without a snapshot")?;
        let fits = |image: &Option<Arc<Image>>| {
            image
                .as_ref()
                .is_some_and(|image| image.size == target.size && image.format == target.format)
        };
        let shown = view.shown.take();
        if let Some(shown) = &shown {
            if shown.size != target.size || shown.format != target.format {
                view.snapshot = None;
                return Err("Stagecraft: the rotation's snapshot has another shape".into());
            }
            if !fits(&view.snapshot) {
                view.snapshot = Some(self.gpu.rotation_layer_image(&target)?);
            }
        }
        let snapshot_image = match &view.snapshot {
            Some(snapshot) if fits(&view.snapshot) => Arc::clone(snapshot),
            _ => return Err("Stagecraft: a rotation without a snapshot".into()),
        };
        if live.is_some() && !fits(&view.live) {
            view.live = Some(self.gpu.rotation_layer_image(&target)?);
        }
        let live_image = live.and(view.live.clone());
        let pass = match pass {
            Some(pass) => pass,
            None => pass.insert(RotationPass::new(&self.gpu)?),
        };
        pass.draw(RotationDraw {
            target: &target,
            snapshot_copy: shown.as_ref().map(|shown| (shown, &snapshot_image)),
            snapshot: &snapshot_image,
            live: live_image.as_ref(),
            live_map: live.unwrap_or_default(),
            snapshot_map: snapshot,
            wait,
        })
    }

    /// `view_id`'s rotation ended, or every view's with `None`: its layer
    /// images go once the draws that use them complete.
    pub fn end_rotation(&self, view_id: Option<i64>) {
        let mut rotations = lock(&self.rotations);
        match view_id {
            Some(view_id) => {
                rotations.views.remove(&view_id);
            }
            None => rotations.views.clear(),
        }
    }
}
