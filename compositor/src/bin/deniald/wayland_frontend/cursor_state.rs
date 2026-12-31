//! Cursor publication and frontend identity.

use super::*;

fn finish_cursor_state(
    mut state: CursorStateDescription,
    mut unused_layers: Vec<SurfaceLayerDescription>,
) -> CursorStateDescription {
    if state.kind != CursorStateKind::Surface {
        // Named and hidden cursors borrow this allocation only as scratch. A
        // surface cursor may have been reclassified after traversal, so never
        // let its discarded layers become a named-cursor payload.
        unused_layers.clear();
        state.surfaces = unused_layers;
    }
    state
}

/// The cursor of a pen over a window that takes pens. An app chooses it once,
/// when the pen comes near, so it is kept until the pen leaves.
pub(super) struct PenCursor {
    client: ClientId,
    image: CursorImageStatus,
    /// The pen was the last to move: a mouse or a finger takes the cursor, and
    /// the next move of the pen takes it back.
    leads: bool,
}

fn image_surface(image: &CursorImageStatus) -> Option<&WlSurface> {
    match image {
        CursorImageStatus::Surface(surface) => Some(surface),
        _ => None,
    }
}

/// What a pen shows until the app under it chooses a cursor: on a screen its
/// tip already marks the place, on a tablet without one the arrow does.
fn unchosen_pen_image(on_screen: bool) -> CursorImageStatus {
    if on_screen {
        CursorImageStatus::Hidden
    } else {
        CursorImageStatus::default_named()
    }
}

impl WaylandFrontend {
    pub(super) fn start_client_drag(&mut self, icon: Option<WlSurface>) {
        self.client_drag_active = true;
        self.drag_icon = icon;
        self.drag_icon_offset = self
            .drag_icon
            .as_ref()
            .and_then(|icon| {
                with_states(icon, |states| {
                    states
                        .cached_state
                        .get::<SurfaceAttributes>()
                        .current()
                        .buffer_delta
                        .take()
                })
            })
            .unwrap_or_default();
        if let Some(icon) = self.drag_icon.as_ref() {
            self.pending_frame_callback_windows.remove(&icon.id());
            self.pending_drag_frame_callback_roots.insert(icon.id());
        }
        if self.cursor_output.is_some()
            && let Some(surface) = image_surface(self.cursor_image())
        {
            self.leave_cursor_surface(surface);
        }
        self.cursor_output = None;
        self.cursor_output_scale = None;
        self.pending_cursor_state = Some(self.resolved_client_cursor_publication());
        self.pending_drag_icon = true;
        self.release_pointer_capture_for_drag();
        self.queue_cursor_position();
    }

    /// The press that began a drag stops holding the pointer on the window it
    /// began in: a drag goes to whatever is under the pointer.
    pub(super) fn release_pointer_capture_for_drag(&mut self) {
        self.client_pointer_capture = None;
    }

    pub(super) fn finish_drag(&mut self) {
        if let Some(icon) = self.drag_icon.take() {
            self.leave_cursor_surface(&icon);
        }
        self.cursor_output = None;
        self.cursor_output_scale = None;
        self.client_drag_active = false;
        self.pending_drag_icon = true;
        self.set_clipboard_drag_active(false);
        self.pending_cursor_state = Some(self.resolved_client_cursor_publication());
        self.queue_cursor_position();
    }

    pub(super) fn drag_icon_root_for(&self, surface: &WlSurface) -> Option<WlSurface> {
        let icon = self.drag_icon.as_ref()?;
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        (root == *icon).then_some(root)
    }

    pub(super) fn record_drag_icon_commits(&mut self, commits: PublishedSurfaceCommits) {
        self.pending_drag_icon |=
            commits.metadata_changed || !commits.buffer_surface_ids.is_empty();
        self.recycle_published_surface_ids(commits.buffer_surface_ids);
        self.cursor_output = None;
        self.cursor_output_scale = None;
        self.update_cursor_output_membership();
    }

    /// The cursor asked for by the app under the pen or pointer, whichever
    /// moved last.
    fn cursor_image(&self) -> &CursorImageStatus {
        self.pen_cursor
            .as_ref()
            .filter(|pen| pen.leads)
            .map_or(&self.cursor_status, |pen| &pen.image)
    }

    fn pen_leads(&self) -> bool {
        self.pen_cursor.as_ref().is_some_and(|pen| pen.leads)
    }

    /// Whether an app, not the shell, chooses the cursor now.
    pub(super) fn cursor_belongs_to_client(&self) -> bool {
        self.pen_leads() || matches!(self.routed_pointer_target, RoutedPointerTarget::Client(_))
    }

    /// Whether `surface` is the cursor of the pointer or of the pen.
    pub(super) fn is_cursor_surface(&self, surface: &WlSurface) -> bool {
        self.pen_cursor
            .iter()
            .map(|pen| &pen.image)
            .chain([&self.cursor_status])
            .any(|image| image_surface(image) == Some(surface))
    }

    /// `previous` was the cursor before a change. Unless it still is, it is on
    /// no output any more, and what replaces it enters one.
    fn retire_cursor_surface(&mut self, previous: Option<WlSurface>) {
        if let Some(previous) = previous
            && image_surface(self.cursor_image()) != Some(&previous)
        {
            self.leave_cursor_surface(&previous);
            self.cursor_output = None;
            self.cursor_output_scale = None;
        }
    }

    /// The app under the pointer chose its cursor. It shows once the pointer
    /// has the cursor and is over an app.
    pub(super) fn update_cursor_image(&mut self, image: CursorImageStatus) {
        let previous = image_surface(self.cursor_image()).cloned();
        self.cursor_status = image;
        self.retire_cursor_surface(previous);
        if self.pointer_cursor_visible
            && !self.pen_leads()
            && (self.client_drag_active
                || matches!(self.routed_pointer_target, RoutedPointerTarget::Client(_)))
        {
            self.queue_cursor_image_publication();
            self.update_cursor_output_membership();
        }
    }

    /// A pen moved over a window of `client`, which takes pens. `on_screen`
    /// says whether its tablet is a screen.
    pub(super) fn move_pen_cursor(&mut self, client: ClientId, on_screen: impl FnOnce() -> bool) {
        let known = self
            .pen_cursor
            .as_ref()
            .is_some_and(|pen| pen.client == client);
        if !known || !self.pen_leads() {
            let previous = image_surface(self.cursor_image()).cloned();
            let image = match self.pen_cursor.take() {
                Some(pen) if known => pen.image,
                _ => unchosen_pen_image(on_screen()),
            };
            self.pen_cursor = Some(PenCursor {
                client,
                image,
                leads: true,
            });
            self.retire_cursor_surface(previous);
            self.show_pen_cursor();
        }
        self.queue_cursor_position();
    }

    /// The app under the pen chose its cursor.
    pub(super) fn update_pen_cursor_image(&mut self, image: CursorImageStatus) {
        let previous = image_surface(self.cursor_image()).cloned();
        let Some(pen) = self.pen_cursor.as_mut() else {
            return;
        };
        pen.image = image;
        if pen.leads {
            self.retire_cursor_surface(previous);
            self.show_pen_cursor();
            self.queue_cursor_position();
        }
    }

    fn show_pen_cursor(&mut self) {
        let visible = !matches!(self.cursor_image(), CursorImageStatus::Hidden);
        self.show_cursor(visible);
    }

    /// The pen left the windows that take pens, or the screen.
    pub(super) fn end_pen_cursor(&mut self) {
        if self.pen_leads() {
            self.set_pointer_cursor_visible(false);
        }
        self.pen_cursor = None;
    }

    /// A cursor surface is destroyed.
    pub(super) fn forget_cursor_surface(&mut self, surface: &WlSurface) {
        if image_surface(&self.cursor_status) == Some(surface) {
            self.update_cursor_image(CursorImageStatus::default_named());
        }
        if self
            .pen_cursor
            .as_ref()
            .is_some_and(|pen| image_surface(&pen.image) == Some(surface))
        {
            self.update_pen_cursor_image(CursorImageStatus::Hidden);
        }
    }

    fn queue_cursor_image_publication(&mut self) {
        let publication = self.resolved_client_cursor_publication();
        if matches!(publication, CursorPublication::Surface(_)) {
            // Xwayland reuses one wl_surface for successive X cursors. Its
            // wl_pointer.set_cursor requests can therefore change the role's
            // hotspot without changing surface identity. Force the complete
            // description across the bridge so Dart never anchors a new
            // cursor buffer with the preceding cursor's hotspot.
            self.published_cursor_state = None;
            self.pending_cursor_state = Some(publication);
        } else {
            self.queue_cursor_publication(publication);
        }
    }

    pub(super) fn queue_cursor_publication(&mut self, publication: CursorPublication) {
        if self.pending_cursor_state.as_ref() == Some(&publication)
            || (self.pending_cursor_state.is_none()
                && self.published_cursor_state.as_ref() == Some(&publication))
        {
            return;
        }
        self.pending_cursor_state = Some(publication);
    }

    pub(crate) fn request_flutter_cursor_shape(&mut self, shape: &'static str) {
        if !self.pointer_cursor_visible || self.pen_leads() {
            return;
        }
        if self.clipboard_drag_active || self.client_drag_active {
            self.queue_cursor_publication(CursorPublication::Named("default"));
            return;
        }
        if let Some(shape) = accepted_flutter_cursor_shape(self.routed_pointer_target, shape) {
            self.queue_cursor_publication(CursorPublication::Named(shape));
        }
    }

    pub(super) fn set_clipboard_drag_active(&mut self, active: bool) {
        if self.clipboard_drag_active == active {
            if active && self.pointer_cursor_visible {
                self.queue_cursor_publication(CursorPublication::Named("default"));
            }
            return;
        }
        self.clipboard_drag_active = active;
        self.published_cursor_state = None;
        self.pending_cursor_state = if !self.pointer_cursor_visible {
            Some(CursorPublication::Hidden)
        } else if active {
            Some(CursorPublication::Named("default"))
        } else if self.cursor_belongs_to_client() {
            Some(self.resolved_client_cursor_publication())
        } else {
            None
        };
        self.update_cursor_output_membership();
    }

    pub(crate) fn set_compositor_pointer_grab_active(&mut self, active: bool) {
        if self.compositor_pointer_grab_active == active {
            return;
        }
        self.compositor_pointer_grab_active = active;
        if !self.pointer_cursor_visible || !self.cursor_belongs_to_client() {
            return;
        }
        self.published_cursor_state = None;
        self.pending_cursor_state = Some(self.resolved_client_cursor_publication());
        self.update_cursor_output_membership();
    }

    pub(super) fn set_routed_pointer_target(&mut self, target: RoutedPointerTarget) {
        if self.routed_pointer_target == target {
            return;
        }
        self.routed_pointer_target = target;
        if self.pen_leads() {
            return;
        }
        self.published_cursor_state = None;
        if !self.pointer_cursor_visible {
            self.pending_cursor_state = Some(CursorPublication::Hidden);
            self.pending_cursor_position = None;
            self.update_cursor_output_membership();
            return;
        }
        if self.clipboard_drag_active || self.client_drag_active {
            self.pending_cursor_state = Some(CursorPublication::Named("default"));
            self.update_cursor_output_membership();
            return;
        }
        match target {
            // Dart's MouseRegion owns cursor selection again.  Discard a
            // client update which has not crossed the bridge yet so it cannot
            // overwrite the newer Flutter shape after the route switch.
            RoutedPointerTarget::Flutter => self.pending_cursor_state = None,
            // Do not retain the previous client (or Flutter) shape while the
            // newly entered client is waiting to call wl_pointer.set_cursor.
            RoutedPointerTarget::Client(_) => {
                self.pending_cursor_state = Some(CursorPublication::Named("default"));
            }
        }
        self.update_cursor_output_membership();
    }

    pub(crate) fn take_cursor_state_update(&mut self) -> Option<CursorPublication> {
        let state = if std::mem::take(&mut self.pending_drag_icon) {
            self.pending_cursor_state
                .take()
                .unwrap_or_else(|| self.resolved_client_cursor_publication())
        } else {
            self.pending_cursor_state.take()?
        };
        self.published_cursor_state = Some(state.clone());
        Some(state)
    }

    pub(crate) fn flutter_cursor_state(
        &mut self,
        publication: CursorPublication,
    ) -> (CursorStateDescription, Vec<ExternalTextureFrame>) {
        let mut layers = std::mem::take(&mut self.cursor_state_layers_scratch);
        layers.clear();
        let mut textures = std::mem::take(&mut self.cursor_state_textures_scratch);
        textures.clear();
        let mut state = match publication {
            CursorPublication::Hidden => CursorStateDescription::hidden(),
            CursorPublication::Named(shape) => CursorStateDescription::named(shape),
            CursorPublication::Surface(surface) => {
                let hotspot = with_states(&surface, |states| {
                    states
                        .data_map
                        .get::<CursorImageSurfaceData>()
                        .map(|attributes| {
                            attributes
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                .hotspot
                        })
                        .unwrap_or_default()
                });
                self.append_surface_tree(
                    &surface,
                    Point::from((0, 0)),
                    SurfaceTreeRoot::Window,
                    true,
                    &mut layers,
                    &mut textures,
                );
                if let Some(cursor_override) = self.sentinel_cursor_override(&surface) {
                    // Xwayland calls wl_pointer.set_cursor before attaching
                    // and committing the replacement buffer, and other
                    // clients may too. Xwayland also reuses this surface for
                    // later application cursors, so the final composed layer
                    // is the first authoritative place to classify the
                    // buffer selected by that request.
                    textures.clear();
                    let publication = match cursor_override {
                        crate::xcursor_sentinel::CursorOverride::Hidden => {
                            CursorPublication::Hidden
                        }
                        crate::xcursor_sentinel::CursorOverride::Named(shape) => {
                            CursorPublication::Named(shape)
                        }
                    };
                    self.published_cursor_state = Some(publication.clone());
                    match publication {
                        CursorPublication::Hidden => CursorStateDescription::hidden(),
                        CursorPublication::Named(shape) => CursorStateDescription::named(shape),
                        CursorPublication::Surface(_) => {
                            unreachable!("cursor override is semantic")
                        }
                    }
                } else {
                    CursorStateDescription {
                        epoch: 0,
                        kind: CursorStateKind::Surface,
                        shape: String::new(),
                        hotspot_x: f64::from(hotspot.x),
                        hotspot_y: f64::from(hotspot.y),
                        surfaces: std::mem::take(&mut layers),
                        drag_active: false,
                        drag_surfaces: Vec::new(),
                    }
                }
            }
        };
        self.pending_cursor_metadata = false;
        self.pending_cursor_buffer_surface_ids.clear();
        state = finish_cursor_state(state, layers);
        state.drag_active = self.client_drag_active;
        if let Some(icon) = self.drag_icon.as_ref() {
            self.append_surface_tree(
                icon,
                self.drag_icon_offset,
                SurfaceTreeRoot::Window,
                true,
                &mut state.drag_surfaces,
                &mut textures,
            );
        }
        (state, textures)
    }

    pub(crate) fn recycle_flutter_cursor_state(
        &mut self,
        mut state: CursorStateDescription,
        mut textures: Vec<ExternalTextureFrame>,
    ) {
        state.surfaces.clear();
        textures.clear();
        debug_assert!(self.cursor_state_layers_scratch.is_empty());
        debug_assert!(self.cursor_state_textures_scratch.is_empty());
        self.cursor_state_layers_scratch = state.surfaces;
        self.cursor_state_textures_scratch = textures;
    }

    pub(crate) fn take_cursor_buffer_updates(&mut self) -> Option<Vec<ExternalTextureFrame>> {
        if self.pending_cursor_metadata || self.pending_cursor_buffer_surface_ids.is_empty() {
            return None;
        }
        let surface_ids = std::mem::take(&mut self.pending_cursor_buffer_surface_ids);
        let mut textures = std::mem::take(&mut self.cursor_state_textures_scratch);
        textures.clear();
        for surface_id in &surface_ids {
            let Some(frame) = self.external_texture_frame(*surface_id, true) else {
                let publication = self.resolved_client_cursor_publication();
                self.pending_cursor_metadata = matches!(publication, CursorPublication::Surface(_));
                self.published_cursor_state = None;
                self.pending_cursor_state = Some(publication);
                if self.pending_cursor_metadata {
                    self.pending_cursor_buffer_surface_ids = surface_ids;
                } else {
                    self.pending_cursor_buffer_surface_ids.clear();
                }
                self.cursor_state_textures_scratch = textures;
                return None;
            };
            textures.push(frame);
        }
        self.pending_cursor_buffer_surface_ids = surface_ids;
        self.pending_cursor_buffer_surface_ids.clear();
        Some(textures)
    }

    pub(crate) fn recycle_cursor_buffer_updates(
        &mut self,
        mut textures: Vec<ExternalTextureFrame>,
    ) {
        textures.clear();
        debug_assert!(self.cursor_state_textures_scratch.is_empty());
        self.cursor_state_textures_scratch = textures;
    }

    pub(super) fn record_cursor_surface_commits(
        &mut self,
        _root: &WlSurface,
        commits: PublishedSurfaceCommits,
    ) {
        let PublishedSurfaceCommits {
            metadata_changed,
            mut buffer_surface_ids,
        } = commits;
        let publication = self.resolved_client_cursor_publication();
        let publication_changed = self.published_cursor_state.as_ref() != Some(&publication);
        if metadata_changed
            || publication_changed
            || !matches!(publication, CursorPublication::Surface(_))
        {
            self.pending_cursor_metadata = matches!(publication, CursorPublication::Surface(_));
            self.pending_cursor_buffer_surface_ids.clear();
            self.published_cursor_state = None;
            self.pending_cursor_state = Some(publication);
            if !self.pending_cursor_metadata
                && self.cursor_output.is_some()
                && let Some(surface) = image_surface(self.cursor_image())
            {
                self.leave_cursor_surface(surface);
            }
            self.cursor_output = None;
            self.cursor_output_scale = None;
            self.update_cursor_output_membership();
        } else {
            self.pending_cursor_buffer_surface_ids
                .extend(buffer_surface_ids.iter().copied());
        }
        buffer_surface_ids.clear();
        debug_assert!(self.published_surface_ids_scratch.is_empty());
        self.published_surface_ids_scratch = buffer_surface_ids;
    }

    pub(super) fn queue_cursor_position(&mut self) {
        self.update_cursor_output_membership();
        self.pending_cursor_position = cursor_position_for_modality(
            self.pointer_cursor_visible,
            self.flutter_scene_pointer_position(),
        );
    }

    /// Shows the pointer's cursor or hides it, and takes it from the pen.
    pub(super) fn set_pointer_cursor_visible(&mut self, visible: bool) {
        if self.pen_leads() {
            let previous = image_surface(self.cursor_image()).cloned();
            if let Some(pen) = self.pen_cursor.as_mut() {
                pen.leads = false;
            }
            self.retire_cursor_surface(previous);
        } else if self.pointer_cursor_visible == visible {
            return;
        }
        self.show_cursor(visible);
    }

    fn show_cursor(&mut self, visible: bool) {
        self.pointer_cursor_visible = visible;
        self.published_cursor_state = None;
        if !visible {
            self.pending_cursor_state = Some(CursorPublication::Hidden);
            self.pending_cursor_position = None;
            self.update_cursor_output_membership();
            return;
        }

        let active_state = if self.clipboard_drag_active || self.client_drag_active {
            CursorPublication::Named("default")
        } else if self.cursor_belongs_to_client() {
            self.resolved_client_cursor_publication()
        } else {
            CursorPublication::Named("default")
        };
        self.pending_cursor_state = Some(active_state);
        self.pending_cursor_position =
            cursor_position_for_modality(visible, self.flutter_scene_pointer_position());
        self.update_cursor_output_membership();
    }

    pub(crate) fn clipboard_drag_needs_position(&self) -> bool {
        self.clipboard_drag_active
    }

    pub(crate) fn take_cursor_position_update(&mut self) -> Option<(f64, f64)> {
        self.pending_cursor_position.take()
    }

    pub(crate) fn queue_drag_position(&mut self, location: Point<f64, Logical>) {
        if location.x.is_finite() && location.y.is_finite() {
            self.pending_drag_position = Some((
                location.x - self.atlas_origin.x,
                location.y - self.atlas_origin.y,
            ));
        }
    }

    pub(crate) fn take_drag_position_update(&mut self) -> Option<(f64, f64)> {
        self.pending_drag_position.take()
    }

    pub(crate) fn queue_cursor_policy_update(&mut self) {
        if self.pointer_cursor_visible
            && matches!(self.routed_pointer_target, RoutedPointerTarget::Client(_))
        {
            self.published_cursor_state = None;
            self.pending_cursor_state = Some(self.resolved_client_cursor_publication());
            self.update_cursor_output_membership();
        }
    }

    pub(super) fn resolved_client_cursor_publication(&self) -> CursorPublication {
        let intent = match self.cursor_image() {
            CursorImageStatus::Hidden => ClientCursorIntent::Hidden,
            CursorImageStatus::Named(icon) => ClientCursorIntent::Named(icon.name()),
            CursorImageStatus::Surface(_) => ClientCursorIntent::Surface,
        };
        match resolved_client_cursor_intent(
            intent,
            self.settings.allow_client_cursor_surfaces(),
            self.clipboard_drag_active
                || self.client_drag_active
                || self.compositor_pointer_grab_active,
        ) {
            ClientCursorIntent::Hidden => CursorPublication::Hidden,
            ClientCursorIntent::Named(shape) => CursorPublication::Named(shape),
            ClientCursorIntent::Surface => {
                let CursorImageStatus::Surface(surface) = self.cursor_image() else {
                    unreachable!("surface cursor intent must retain its wl_surface")
                };
                if let Some(cursor_override) = self.sentinel_cursor_override(surface) {
                    match cursor_override {
                        crate::xcursor_sentinel::CursorOverride::Hidden => {
                            CursorPublication::Hidden
                        }
                        crate::xcursor_sentinel::CursorOverride::Named(shape) => {
                            CursorPublication::Named(shape)
                        }
                    }
                } else {
                    CursorPublication::Surface(surface.clone())
                }
            }
        }
    }

    /// The cursor a sentinel-theme marker stands for. Every launched app
    /// gets the sentinel theme: X11 apps load it through Xwayland, and
    /// Wayland apps without the cursor-shape protocol (Qt before 6.5, older
    /// foot) load it themselves, so a marker can come from either.
    fn sentinel_cursor_override(
        &self,
        surface: &WlSurface,
    ) -> Option<crate::xcursor_sentinel::CursorOverride> {
        let frame = self.surfaces.shm_frame(&surface.id())?;
        if frame.is_fully_transparent() {
            return Some(crate::xcursor_sentinel::CursorOverride::Hidden);
        }
        if !crate::xcursor_sentinel::is_active() {
            return None;
        }
        let pixel = frame.pixels_if_single()?;
        crate::xcursor_sentinel::override_for_marker(frame.width(), frame.height(), &pixel)
    }

    pub(super) fn active_cursor_root_for(&self, surface: &WlSurface) -> Option<WlSurface> {
        if !self.pointer_cursor_visible
            || self.clipboard_drag_active
            || self.compositor_pointer_grab_active
            || !self.settings.allow_client_cursor_surfaces()
            || !self.cursor_belongs_to_client()
        {
            return None;
        }
        self.cursor_root_for(surface)
            .filter(|root| image_surface(self.cursor_image()) == Some(root))
    }

    pub(super) fn cursor_root_for(&self, surface: &WlSurface) -> Option<WlSurface> {
        if image_surface(&self.cursor_status).is_none()
            && image_surface(self.cursor_image()).is_none()
        {
            return None;
        }
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        self.is_cursor_surface(&root).then_some(root)
    }

    pub(crate) fn cursor_output_id(&self) -> Option<OutputId> {
        self.cursor_output
    }

    pub(super) fn update_cursor_output_membership(&mut self) {
        let cursor_surface = if self.pointer_cursor_visible && self.cursor_belongs_to_client() {
            match self.resolved_client_cursor_publication() {
                CursorPublication::Surface(surface) => Some(surface),
                _ => None,
            }
        } else {
            None
        };
        let pointer = Point::from((
            self.pointer_location.x.floor() as i32,
            self.pointer_location.y.floor() as i32,
        ));
        let next_output_entry = (cursor_surface.is_some() || self.drag_icon.is_some())
            .then(|| {
                self.outputs
                    .iter()
                    .find(|entry| entry.logical_geometry.contains(pointer))
            })
            .flatten();
        let next_output = next_output_entry.map(|entry| entry.id);
        let next_output_scale =
            next_output_entry.map(|entry| entry.output.current_scale().fractional_scale());
        if self.cursor_output == next_output && self.cursor_output_scale == next_output_scale {
            return;
        }
        self.cursor_output = next_output;
        self.cursor_output_scale = next_output_scale;
        if cursor_surface.is_none() {
            if let Some(surface) = image_surface(self.cursor_image()) {
                self.leave_cursor_surface(surface);
            }
        }
        let surfaces = cursor_surface.iter().chain(self.drag_icon.iter());
        let output_scale = next_output_scale.unwrap_or(1.0);
        for surface in surfaces {
            for entry in &self.outputs {
                let entered = Some(entry.id) == next_output;
                with_surface_tree_downward(
                    surface,
                    (),
                    |_, _, &()| TraversalAction::DoChildren(()),
                    |child, states, &()| {
                        if entered {
                            entry.output.enter(child);
                        } else {
                            entry.output.leave(child);
                        }
                        let preferred_scale = Self::client_preferred_scale(child, output_scale);
                        with_fractional_scale(states, |fractional_scale| {
                            fractional_scale.set_preferred_scale(preferred_scale);
                        });
                    },
                    |_, _, &()| true,
                );
            }
        }
    }

    fn leave_cursor_surface(&self, surface: &WlSurface) {
        with_surface_tree_downward(
            surface,
            (),
            |_, _, &()| TraversalAction::DoChildren(()),
            |child, _, &()| {
                for output in &self.outputs {
                    output.output.leave(child);
                }
            },
            |_, _, &()| true,
        );
    }

    pub fn socket_name(&self) -> &OsStr {
        &self.socket_name
    }

    pub fn xdisplay_name(&self) -> Option<OsString> {
        self.xwayland.display_name()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire;

    #[test]
    fn reclassified_named_cursor_drops_traversed_surface_layers() {
        let layer = SurfaceLayerDescription {
            surface_id: 1,
            parent_surface_id: 0,
            popup_root_surface_id: 0,
            role: SurfaceRoleDescription::Root,
            texture_id: 1,
            width: 1,
            height: 1,
            surface_x: 0.0,
            surface_y: 0.0,
            surface_width: 1.0,
            surface_height: 1.0,
            texture_source_x: 0.0,
            texture_source_y: 0.0,
            texture_source_width: 1.0,
            texture_source_height: 1.0,
            transform: 0,
            scale_120: 120,
            composition_order: 0,
            opacity: 1.0,
            opaque: false,
            window_geometry: None,
        };

        let state = finish_cursor_state(CursorStateDescription::named("pointer"), vec![layer]);

        assert_eq!(state.kind, CursorStateKind::Named);
        assert!(state.surfaces.is_empty());
        assert!(wire::validate_cursor_state(&CursorStateDescription { epoch: 1, ..state }).is_ok());
    }
}
