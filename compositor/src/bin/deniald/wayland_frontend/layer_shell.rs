//! Generic wlr-layer-shell lifecycle and output placement.

use super::*;

/// Index of the output that receives a layer surface which names none: the
/// configured primary (the snapshot's `ticker`), else the first connected one.
fn default_output_index(ids: &[OutputId], primary: Option<OutputId>) -> Option<usize> {
    primary
        .and_then(|primary| ids.iter().position(|id| *id == primary))
        .or_else(|| (!ids.is_empty()).then_some(0))
}

#[cfg(test)]
mod default_output_tests {
    use super::*;

    const IDS: [OutputId; 3] = [OutputId(1), OutputId(2), OutputId(3)];

    #[test]
    fn unnamed_layer_surface_goes_to_the_primary_output() {
        assert_eq!(default_output_index(&IDS, Some(OutputId(2))), Some(1));
    }

    #[test]
    fn falls_back_to_first_without_a_connected_primary() {
        assert_eq!(default_output_index(&IDS, None), Some(0));
        assert_eq!(default_output_index(&IDS, Some(OutputId(9))), Some(0));
        assert_eq!(default_output_index(&[], Some(OutputId(2))), None);
    }
}

impl WaylandFrontend {
    pub(super) fn layer_surface_for_surface(
        &self,
        surface: &WlSurface,
    ) -> Option<DesktopLayerSurface> {
        let root = self.toplevel_candidate_surface(surface);
        self.outputs.iter().find_map(|entry| {
            layer_map_for_output(&entry.output)
                .layer_for_surface(&root, WindowSurfaceType::TOPLEVEL)
                .cloned()
        })
    }

    pub(super) fn layer_root_for_candidate(
        &self,
        root: &WlSurface,
    ) -> Option<(WlSurface, OutputId)> {
        self.outputs.iter().find_map(|entry| {
            let map = layer_map_for_output(&entry.output);
            map.layer_for_surface(
                root,
                WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE,
            )
            .map(|layer| (layer.wl_surface().clone(), entry.id))
        })
    }

    /// The layer surface the scene names `id`.
    pub(super) fn layer_surface_for_id(&self, id: u64) -> Option<WlSurface> {
        let surface = self.surfaces_by_id.get(&id)?;
        let (root, _) = self.layer_root_surface(surface)?;
        (root == *surface).then_some(root)
    }

    pub(super) fn layer_root_surface(&self, surface: &WlSurface) -> Option<(WlSurface, OutputId)> {
        let root = self.toplevel_candidate_surface(surface);
        self.layer_root_for_candidate(&root)
    }

    pub(super) fn layer_keyboard_focus_for_surface(
        &self,
        surface: &WlSurface,
    ) -> Option<KeyboardFocusTarget> {
        let layer = self.layer_surface_for_surface(surface)?;
        layer
            .can_receive_keyboard_focus()
            .then(|| KeyboardFocusTarget::Wayland(layer.wl_surface().clone()))
    }

    /// Returns the topmost mapped top/overlay layer which requested exclusive
    /// keyboard focus. Layer-shell requires this focus to remain authoritative
    /// even when the pointer is over another client.
    pub(super) fn exclusive_layer_keyboard_focus(&self) -> Option<KeyboardFocusTarget> {
        for kind in [WlrLayer::Overlay, WlrLayer::Top] {
            for output in &self.outputs {
                let map = layer_map_for_output(&output.output);
                if let Some(layer) = map.layers_on(kind).rev().find(|layer| {
                    layer.cached_state().keyboard_interactivity == KeyboardInteractivity::Exclusive
                }) {
                    return Some(KeyboardFocusTarget::Wayland(layer.wl_surface().clone()));
                }
            }
        }
        None
    }

    pub(super) fn commit_layer_surface(
        &mut self,
        surface: &WlSurface,
        root: &WlSurface,
        output_id: OutputId,
    ) -> bool {
        if root != surface {
            return false;
        }
        let Some(output) = self.outputs.iter().find(|entry| entry.id == output_id) else {
            return false;
        };
        let initial_configure_sent = with_states(root, |states| {
            states
                .data_map
                .get::<LayerSurfaceData>()
                .is_some_and(|data| {
                    data.lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .initial_configure_sent
                })
        });
        let mut map = layer_map_for_output(&output.output);
        let changed = map.arrange();
        if !initial_configure_sent
            && let Some(layer) = map.layer_for_surface(root, WindowSurfaceType::TOPLEVEL)
        {
            layer.layer_surface().send_configure();
        }
        changed
    }

    fn set_layer_surface_scale(&self, surface: &WlSurface, output: &Output) {
        let preferred_scale =
            Self::client_preferred_scale(surface, output.current_scale().fractional_scale());
        with_states(surface, |states| {
            with_fractional_scale(states, |fractional_scale| {
                fractional_scale.set_preferred_scale(preferred_scale);
            });
        });
    }
}

/// Whether a layer surface showed a buffer at its last root commit, so its
/// keyboard follows it appearing and going away (a launcher toggled).
#[derive(Default)]
struct LayerShown(std::sync::atomic::AtomicBool);

/// Which way the keyboard moves when a layer surface appears or goes away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LayerKeyboardMove {
    Take,
    GiveBack,
    Stay,
}

/// A top or overlay surface that takes keys (a launcher, a dialog) takes the
/// keyboard as it appears, as a new window does; one that goes away gives
/// it back. Bottom and background surfaces still take it on a tap.
fn layer_keyboard_move(
    was_shown: bool,
    shown: bool,
    layer: WlrLayer,
    interactivity: KeyboardInteractivity,
) -> LayerKeyboardMove {
    match (was_shown, shown) {
        (false, true)
            if matches!(layer, WlrLayer::Top | WlrLayer::Overlay)
                && interactivity != KeyboardInteractivity::None =>
        {
            LayerKeyboardMove::Take
        }
        (true, false) => LayerKeyboardMove::GiveBack,
        _ => LayerKeyboardMove::Stay,
    }
}

#[cfg(test)]
mod layer_keyboard_tests {
    use super::*;

    #[test]
    fn an_on_demand_launcher_takes_the_keyboard_as_it_appears() {
        for layer in [WlrLayer::Top, WlrLayer::Overlay] {
            for interactivity in [
                KeyboardInteractivity::OnDemand,
                KeyboardInteractivity::Exclusive,
            ] {
                assert_eq!(
                    layer_keyboard_move(false, true, layer, interactivity),
                    LayerKeyboardMove::Take
                );
            }
        }
    }

    #[test]
    fn panels_and_wallpapers_do_not_take_the_keyboard() {
        assert_eq!(
            layer_keyboard_move(false, true, WlrLayer::Top, KeyboardInteractivity::None),
            LayerKeyboardMove::Stay
        );
        for layer in [WlrLayer::Bottom, WlrLayer::Background] {
            assert_eq!(
                layer_keyboard_move(false, true, layer, KeyboardInteractivity::OnDemand),
                LayerKeyboardMove::Stay
            );
        }
    }

    #[test]
    fn a_hidden_surface_gives_the_keyboard_back_and_later_commits_stay() {
        assert_eq!(
            layer_keyboard_move(true, false, WlrLayer::Top, KeyboardInteractivity::OnDemand),
            LayerKeyboardMove::GiveBack
        );
        assert_eq!(
            layer_keyboard_move(true, true, WlrLayer::Top, KeyboardInteractivity::OnDemand),
            LayerKeyboardMove::Stay
        );
    }
}

impl RuntimeState {
    /// Moves the keyboard when the layer surface `root` appears or goes away
    /// with this root commit ([`layer_keyboard_move`]).
    pub(super) fn settle_layer_keyboard(&mut self, root: &WlSurface) {
        let shown =
            with_renderer_surface_state(root, |state| state.buffer().is_some()).unwrap_or(false);
        let was_shown = with_states(root, |states| {
            states
                .data_map
                .get_or_insert_threadsafe(LayerShown::default)
                .0
                .swap(shown, std::sync::atomic::Ordering::Relaxed)
        });
        if was_shown == shown {
            return;
        }
        let Some(layer) = self.frontend().layer_surface_for_surface(root) else {
            return;
        };
        let movement = layer_keyboard_move(
            was_shown,
            shown,
            layer.layer(),
            layer.cached_state().keyboard_interactivity,
        );
        let target = KeyboardFocusTarget::Wayland(root.clone());
        let Some(keyboard) = self.frontend().seat.get_keyboard() else {
            return;
        };
        match movement {
            LayerKeyboardMove::Take if self.client_activation_permitted() => {
                super::focus::request_keyboard_focus(
                    self,
                    &keyboard,
                    Some(target),
                    SERIAL_COUNTER.next_serial(),
                );
            }
            LayerKeyboardMove::GiveBack => {
                let frontend = self.frontend_mut();
                if frontend.shell_keyboard_focus.as_ref() == Some(&target) {
                    frontend.shell_keyboard_focus = None;
                }
                if keyboard.current_focus() == Some(target)
                    && !super::window_management::activate_topmost_window(self)
                {
                    super::focus::clear_keyboard_focus(
                        self,
                        &keyboard,
                        SERIAL_COUNTER.next_serial(),
                    );
                }
            }
            LayerKeyboardMove::Take | LayerKeyboardMove::Stay => {}
        }
    }
}

impl WlrLayerShellHandler for RuntimeState {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.frontend_mut().layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayerSurface,
        requested_output: Option<wl_output::WlOutput>,
        _layer: WlrLayer,
        namespace: String,
    ) {
        super::handlers::install_layer_surface_unmap_compatibility_hooks(surface.wl_surface());
        let frontend = self.frontend_mut();
        if let Some(old_scale) = super::app_scale::leave_apps(surface.wl_surface()) {
            if let Some(client) = surface.wl_surface().client() {
                frontend.rescale_client_surfaces(&client, old_scale, 1.0);
            } else {
                for entry in &frontend.outputs {
                    entry.output.change_current_state(None, None, None, None);
                }
            }
        }
        let output = requested_output
            .as_ref()
            .and_then(Output::from_resource)
            .and_then(|requested| {
                frontend
                    .outputs
                    .iter()
                    .find(|entry| entry.output == requested)
                    .map(|entry| entry.output.clone())
            })
            .or_else(|| {
                let ids = frontend
                    .outputs
                    .iter()
                    .map(|entry| entry.id)
                    .collect::<Vec<_>>();
                default_output_index(&ids, frontend.ticker_output)
                    .map(|index| frontend.outputs[index].output.clone())
            });
        let Some(output) = output else {
            surface.send_close();
            return;
        };

        frontend.set_layer_surface_scale(surface.wl_surface(), &output);
        let layer = DesktopLayerSurface::new(surface, namespace);
        if let Err(error) = layer_map_for_output(&output).map_layer(&layer) {
            warn!(%error, "could not map layer-shell surface");
            layer.layer_surface().send_close();
            return;
        }
        self.scene_sync.mark_dirty();
    }

    fn new_popup(&mut self, parent: WlrLayerSurface, popup: PopupSurface) {
        let frontend = self.frontend_mut();
        let popup_surface = popup.wl_surface().clone();
        // XdgShellHandler::new_popup already tracks every XDG popup. At that
        // point a layer-shell popup is still parentless, so PopupManager keeps
        // it in its pending list until the first surface commit. Tracking it
        // again here, after get_popup assigns the layer parent, inserts it into
        // the popup tree immediately; the first commit then inserts the pending
        // entry a second time and publishes the same surface twice.
        if let Some((_, output_id)) = frontend.layer_root_surface(parent.wl_surface())
            && let Some(output) = frontend.outputs.iter().find(|entry| entry.id == output_id)
        {
            frontend.set_layer_surface_scale(&popup_surface, &output.output);
        }
        self.scene_sync.mark_dirty();
    }

    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        super::input::cancel_touch_for_surface(self, surface.wl_surface());
        // A layer surface that held the keyboard, such as a dialog the user
        // tapped, gives it back to the window under it, as a closed window
        // does; otherwise nothing has the keyboard until the next tap.
        let held_keyboard = {
            let target = KeyboardFocusTarget::Wayland(surface.wl_surface().clone());
            let frontend = self.frontend_mut();
            if frontend.shell_keyboard_focus.as_ref() == Some(&target) {
                frontend.shell_keyboard_focus = None;
            }
            frontend
                .seat
                .get_keyboard()
                .is_some_and(|keyboard| keyboard.current_focus() == Some(target))
        };
        let frontend = self.frontend_mut();
        for output in &frontend.outputs {
            let mut map = layer_map_for_output(&output.output);
            let Some(layer) = map
                .layers()
                .find(|layer| layer.layer_surface() == &surface)
                .cloned()
            else {
                continue;
            };
            map.unmap_layer(&layer);
            break;
        }
        {
            frontend
                .pending_layer_frame_callback_roots
                .remove(&surface.wl_surface().id());
            frontend
                .parked_wallpaper_frame_roots
                .remove(&surface.wl_surface().id());
            frontend
                .surfaces
                .clear_hidden_frame(&surface.wl_surface().id());
        }
        frontend.remove_surface_state(surface.wl_surface(), false);
        if held_keyboard && !super::window_management::activate_topmost_window(self) {
            let keyboard = self.frontend().seat.get_keyboard();
            if let Some(keyboard) = keyboard {
                super::focus::clear_keyboard_focus(self, &keyboard, SERIAL_COUNTER.next_serial());
            }
        }
        self.scene_sync.mark_dirty();
    }
}
