//! Ordered native-to-Flutter protocol egress.

use super::*;

impl WireBridge {
    /// Replaces display geometry in place and emits an unsolicited layout
    /// response (`request_id == 0`). The Dart bridge treats that form as a
    /// state update, allowing transform-only changes to keep the engine and
    /// physical render-target pools resident.
    pub fn update_topology(
        &mut self,
        snapshot: &TopologySnapshot,
        atlas: &AtlasPlan,
    ) -> Result<&[u8], WireError> {
        validate_topology(snapshot, atlas)?;
        self.snapshot = snapshot.clone();
        self.atlas = atlas.clone();
        let live_monitors = self
            .snapshot
            .outputs
            .iter()
            .map(|output| {
                monitor_id(output.id).ok_or(WireError::Topology("monitor id exceeds i64"))
            })
            .collect::<Result<BTreeSet<_>, _>>()?;
        self.active_workspaces
            .retain(|monitor_id, _| live_monitors.contains(monitor_id));
        for monitor_id in live_monitors {
            self.active_workspaces.entry(monitor_id).or_insert(1);
        }
        let sequence = self.take_sequence();
        self.outbound_builder.reset();
        encode_display_layout(
            &mut self.outbound_builder,
            sequence,
            0,
            &self.snapshot,
            &self.atlas,
            &self.work_area,
            &self.active_workspaces,
        )?;
        Ok(self.outbound_builder.finished_data())
    }

    /// Replaces the monitor-local workspace snapshot without emitting an
    /// event. Replacement Flutter runtimes install this before they process
    /// their first display-layout request.
    pub fn set_active_workspaces(
        &mut self,
        workspaces: impl IntoIterator<Item = (i64, u8)>,
    ) -> Result<(), WireError> {
        let live_monitors = self
            .snapshot
            .outputs
            .iter()
            .map(|output| {
                monitor_id(output.id).ok_or(WireError::Topology("monitor id exceeds i64"))
            })
            .collect::<Result<BTreeSet<_>, _>>()?;
        let mut next = BTreeMap::new();
        for (monitor_id, workspace_id) in workspaces {
            if !live_monitors.contains(&monitor_id)
                || !(1..=9).contains(&workspace_id)
                || next.insert(monitor_id, workspace_id).is_some()
            {
                return Err(WireError::Topology("invalid active workspace snapshot"));
            }
        }
        for monitor_id in live_monitors {
            next.entry(monitor_id).or_insert(1);
        }
        self.active_workspaces = next;
        Ok(())
    }

    /// Updates one workspace and emits the complete display-layout snapshot.
    /// Workspace ownership is state, while the following ShellAction remains
    /// only the transition/animation notification.
    pub fn update_active_workspace(
        &mut self,
        monitor_id: i64,
        workspace_id: u8,
    ) -> Result<&[u8], WireError> {
        if !(1..=9).contains(&workspace_id) || !self.active_workspaces.contains_key(&monitor_id) {
            return Err(WireError::Topology("workspace output is not live"));
        }
        self.active_workspaces.insert(monitor_id, workspace_id);
        let sequence = self.take_sequence();
        self.outbound_builder.reset();
        encode_display_layout(
            &mut self.outbound_builder,
            sequence,
            0,
            &self.snapshot,
            &self.atlas,
            &self.work_area,
            &self.active_workspaces,
        )?;
        Ok(self.outbound_builder.finished_data())
    }

    /// Leaves out each window that is invalid on its own, so one client's
    /// bad surface cannot stop the session, and checks whole-list invariants
    /// (counts, surfaces shared between windows) in the same pass.
    fn drop_invalid_and_validate_windows(
        &mut self,
        windows: &mut Vec<WindowDescription>,
    ) -> Result<(), WireError> {
        self.snapshot_surface_ids_scratch.clear();
        let mut surface_count = 0usize;
        let mut whole_list_error = None;
        let mut rejected: Option<Vec<u64>> = None;
        let window_surface_ids = &mut self.window_surface_ids_scratch;
        let snapshot_surface_ids = &mut self.snapshot_surface_ids_scratch;
        let previously_rejected = &self.rejected_window_ids;
        windows.retain(|window| match validate_window(window, window_surface_ids) {
            Ok(()) => {
                if whole_list_error.is_none() {
                    match surface_count.checked_add(window.surfaces.len()) {
                        Some(next) if next <= MAX_SURFACES => {
                            surface_count = next;
                            snapshot_surface_ids.reserve(window.surfaces.len());
                            if window
                                .surfaces
                                .iter()
                                .any(|surface| !snapshot_surface_ids.insert(surface.surface_id))
                            {
                                whole_list_error = Some(WireError::Identity);
                            }
                        }
                        _ => {
                            whole_list_error = Some(WireError::Count);
                        }
                    }
                }
                true
            }
            Err(error) => {
                if !previously_rejected.contains(&window.window_id) {
                    tracing::warn!(
                        %error,
                        window_id = window.window_id,
                        app_id = window.app_id.as_str(),
                        width = window.width,
                        height = window.height,
                        "left an invalid window out of the shell snapshot"
                    );
                }
                rejected.get_or_insert_with(Vec::new).push(window.window_id);
                false
            }
        });
        match rejected {
            Some(rejected) => self.rejected_window_ids = rejected,
            None => self.rejected_window_ids.clear(),
        }
        if windows.len() > MAX_WINDOWS {
            return Err(WireError::Count);
        }
        if let Some(error) = whole_list_error {
            return Err(error);
        }
        Ok(())
    }

    /// Updates the authoritative snapshot and returns the displaced storage.
    /// The compositor scene builder uses that vector as its next scratch
    /// generation, keeping application-frame-rate metadata off the allocator.
    #[cfg(test)]
    pub fn update_windows(
        &mut self,
        revision: u64,
        windows: Vec<WindowDescription>,
        restored_window_ids: &BTreeSet<u64>,
    ) -> Result<(Option<&[u8]>, Vec<WindowDescription>), WireError> {
        let (encoded, displaced_windows, _) =
            self.update_windows_and_widgets(revision, windows, Vec::new(), restored_window_ids)?;
        Ok((encoded, displaced_windows))
    }

    pub fn update_windows_and_widgets(
        &mut self,
        revision: u64,
        windows: Vec<WindowDescription>,
        widgets: Vec<WidgetDescription>,
        restored_window_ids: &BTreeSet<u64>,
    ) -> Result<(Option<&[u8]>, Vec<WindowDescription>, Vec<WidgetDescription>), WireError> {
        self.update_windows_widgets_and_dividers(
            revision,
            windows,
            widgets,
            Vec::new(),
            restored_window_ids,
        )
    }

    pub fn update_windows_widgets_and_dividers(
        &mut self,
        revision: u64,
        mut windows: Vec<WindowDescription>,
        mut widgets: Vec<WidgetDescription>,
        mut split_dividers: Vec<SplitDividerDescription>,
        restored_window_ids: &BTreeSet<u64>,
    ) -> Result<(Option<&[u8]>, Vec<WindowDescription>, Vec<WidgetDescription>), WireError> {
        // SceneSyncState guarantees that any serialized window-metadata
        // change advances this revision. Repeated work for an already
        // accepted revision is therefore an O(1) check instead of a deep
        // comparison of owned strings and nested surface vectors.
        if self.windows_revision == Some(revision) {
            return Ok((None, windows, widgets));
        }
        self.drop_invalid_and_validate_windows(&mut windows)?;
        validate_widgets(&widgets)?;
        let widgets_changed = self.widgets != widgets;
        let split_dividers_changed = self.split_dividers != split_dividers;
        self.restored_window_ids_scratch.clear();
        if !restored_window_ids.is_empty() {
            for window in windows
                .iter()
                .filter(|window| !window.content_kind.is_layer_shell())
            {
                if restored_window_ids.contains(&window.window_id) {
                    self.restored_window_ids_scratch.push(window.window_id);
                }
            }
        }
        // Metadata invalidation is conservative (e.g. surface-tree commits).
        // Do not wake Dart for a snapshot that is byte-for-byte equivalent in
        // meaning. Texture generations travel independently of this stream.
        let delta = self.window_deltas && self.windows_revision.is_some();
        self.changed_window_indices_scratch.clear();
        if delta {
            let restored_differs = self.restored_window_ids != self.restored_window_ids_scratch;
            if restored_differs {
                self.window_surface_ids_scratch.clear();
                self.window_surface_ids_scratch
                    .extend(self.restored_window_ids.iter().copied());
                self.snapshot_surface_ids_scratch.clear();
                self.snapshot_surface_ids_scratch
                    .extend(self.restored_window_ids_scratch.iter().copied());
            }
            let prev_restored = &self.window_surface_ids_scratch;
            let next_restored = &self.snapshot_surface_ids_scratch;
            let same_order = self.windows.len() == windows.len()
                && self
                    .windows
                    .iter()
                    .zip(windows.iter())
                    .all(|(previous, current)| previous.window_id == current.window_id);
            if same_order {
                for (index, (previous, current)) in
                    self.windows.iter().zip(windows.iter()).enumerate()
                {
                    let changed = previous != current
                        || (restored_differs
                            && prev_restored.contains(&current.window_id)
                                != next_restored.contains(&current.window_id));
                    if changed {
                        self.changed_window_indices_scratch.push(index);
                    }
                }
                if self.changed_window_indices_scratch.is_empty()
                    && !restored_differs
                    && !widgets_changed
                    && !split_dividers_changed
                {
                    self.windows_revision = Some(revision);
                    return Ok((None, windows, widgets));
                }
            } else {
                self.previous_window_index_scratch.clear();
                self.previous_window_index_scratch
                    .reserve(self.windows.len());
                for (index, window) in self.windows.iter().enumerate() {
                    self.previous_window_index_scratch
                        .insert(window.window_id, index);
                }
                for (index, window) in windows.iter().enumerate() {
                    let changed = self
                        .previous_window_index_scratch
                        .get(&window.window_id)
                        .is_none_or(|&old_index| self.windows[old_index] != *window)
                        || (restored_differs
                            && prev_restored.contains(&window.window_id)
                                != next_restored.contains(&window.window_id));
                    if changed {
                        self.changed_window_indices_scratch.push(index);
                    }
                }
            }
        } else {
            if self.windows_revision.is_some()
                && self.windows == windows
                && self.restored_window_ids == self.restored_window_ids_scratch
                && !widgets_changed
                && !split_dividers_changed
            {
                self.windows_revision = Some(revision);
                return Ok((None, windows, widgets));
            }
            self.changed_window_indices_scratch.extend(0..windows.len());
        }
        std::mem::swap(&mut self.windows, &mut windows);
        std::mem::swap(&mut self.widgets, &mut widgets);
        std::mem::swap(&mut self.split_dividers, &mut split_dividers);
        self.windows_revision = Some(revision);
        std::mem::swap(
            &mut self.restored_window_ids,
            &mut self.restored_window_ids_scratch,
        );
        let sequence = self.take_sequence();
        self.outbound_builder.reset();
        let order = if delta {
            self.window_order_scratch.clear();
            self.window_order_scratch
                .extend(self.windows.iter().map(|window| window.window_id));
            Some(self.window_order_scratch.as_slice())
        } else {
            None
        };
        let widgets_payload = (!delta || widgets_changed).then_some(self.widgets.as_slice());
        let split_dividers_payload =
            (!delta || split_dividers_changed).then_some(self.split_dividers.as_slice());
        encode_windows_update(
            &mut self.outbound_builder,
            sequence,
            self.changed_window_indices_scratch
                .iter()
                .map(|&index| &self.windows[index]),
            &self.restored_window_ids,
            order,
            widgets_payload,
            split_dividers_payload,
            &mut self.snapshot_windows_scratch,
            &mut self.snapshot_surface_layers_scratch,
        )?;
        Ok((Some(self.outbound_builder.finished_data()), windows, widgets))
    }

    pub fn encode_widget_event(&mut self, event: &WidgetEvent) -> Result<&[u8], WireError> {
        let (kind, provider_id, generation, serial, widget_kind) = match event {
            WidgetEvent::SourceConnected { provider_id } => (
                fb::WidgetEventKind::SourceConnected,
                provider_id.as_str(),
                0,
                0,
                None,
            ),
            WidgetEvent::SourceDisconnected { provider_id } => (
                fb::WidgetEventKind::SourceDisconnected,
                provider_id.as_str(),
                0,
                0,
                None,
            ),
            WidgetEvent::CatalogChanged {
                provider_id,
                generation,
            } => (
                fb::WidgetEventKind::CatalogChanged,
                provider_id.as_str(),
                *generation,
                0,
                None,
            ),
            WidgetEvent::PreviewReady {
                provider_id,
                serial,
                widget_kind,
            } => (
                fb::WidgetEventKind::PreviewReady,
                provider_id.as_str(),
                0,
                *serial,
                Some(widget_kind.as_str()),
            ),
            WidgetEvent::PreviewFailed {
                provider_id,
                serial,
                widget_kind,
            } => (
                fb::WidgetEventKind::PreviewFailed,
                provider_id.as_str(),
                0,
                *serial,
                Some(widget_kind.as_str()),
            ),
        };
        if provider_id.is_empty()
            || provider_id.len() > MAX_WIDGET_ID_BYTES
            || widget_kind.is_some_and(|kind| kind.is_empty() || kind.len() > MAX_WIDGET_KIND_BYTES)
        {
            return Err(WireError::String);
        }
        let sequence = self.take_sequence();
        self.outbound_builder.reset();
        let builder = &mut self.outbound_builder;
        let provider_id = builder.create_string(provider_id);
        let widget_kind = widget_kind.map(|kind| builder.create_string(kind));
        let payload = fb::WidgetEvent::create(
            builder,
            &fb::WidgetEventArgs {
                kind,
                provider_id: Some(provider_id),
                generation,
                serial,
                widget_kind,
            },
        );
        let envelope = fb::Envelope::create(
            builder,
            &fb::EnvelopeArgs {
                protocol_version: PROTOCOL_VERSION,
                sequence,
                request_id: 0,
                payload_type: fb::Payload::WidgetEvent,
                payload: Some(payload.as_union_value()),
            },
        );
        fb::finish_envelope_buffer(builder, envelope);
        validate_finished_message(builder)?;
        Ok(builder.finished_data())
    }
    pub fn encode_window_action(
        &mut self,
        window_id: u64,
        action: WindowAction,
    ) -> Result<&[u8], WireError> {
        if window_id == 0 {
            return Err(WireError::Identity);
        }
        let sequence = self.take_sequence();
        self.outbound_builder.reset();
        encode_window_action(&mut self.outbound_builder, sequence, window_id, action)?;
        Ok(self.outbound_builder.finished_data())
    }

    /// Answers one place request. A refused request for a window that no
    /// longer exists still answers, so its sender never waits on a timeout.
    pub fn encode_window_place_result(
        &mut self,
        result: WindowPlaceResult,
    ) -> Result<&[u8], WireError> {
        if result.request_id == 0 {
            return Err(WireError::RequestId);
        }
        if result.window_id == 0 {
            return Err(WireError::Identity);
        }
        let sequence = self.take_sequence();
        self.outbound_builder.reset();
        let rect = |geometry: WindowGeometry| {
            fb::WireRect::new(geometry.x, geometry.y, geometry.width, geometry.height)
        };
        let frame = rect(result.frame);
        let geometry = rect(result.geometry);
        let response = fb::WindowResponse::create(
            &mut self.outbound_builder,
            &fb::WindowResponseArgs {
                kind: fb::WindowResponseKind::Place,
                success: result.status != WindowPlaceStatus::Refused,
                window_id: result.window_id,
                place_status: match result.status {
                    WindowPlaceStatus::Applied => fb::WindowPlaceStatus::Applied,
                    WindowPlaceStatus::Adjusted => fb::WindowPlaceStatus::Adjusted,
                    WindowPlaceStatus::Refused => fb::WindowPlaceStatus::Refused,
                },
                frame: Some(&frame),
                geometry: Some(&geometry),
                monitor_id: result.monitor_id,
                ..Default::default()
            },
        );
        finish_response(
            &mut self.outbound_builder,
            sequence,
            result.request_id,
            response,
        )?;
        Ok(self.outbound_builder.finished_data())
    }

    pub fn encode_window_activated(&mut self, window_id: u64) -> Result<&[u8], WireError> {
        if window_id == 0 {
            return Err(WireError::Identity);
        }
        let sequence = self.take_sequence();
        self.outbound_builder.reset();
        encode_window_event(
            &mut self.outbound_builder,
            sequence,
            fb::WindowEventKind::Activated,
            window_id,
            fb::WindowActionKind::Minimize,
        )?;
        Ok(self.outbound_builder.finished_data())
    }

    pub fn encode_window_placement(
        &mut self,
        placement: WindowPlacement,
    ) -> Result<[u8; WINDOW_PLACEMENT_PACKET_BYTES], WireError> {
        if placement.window_id == 0 {
            return Err(WireError::Identity);
        }
        if placement.monitor_id < 0 || placement.workspace_id == -1 {
            return Err(WireError::Topology("invalid window placement ownership"));
        }
        let geometry = placement.geometry;
        if !geometry.x.is_finite()
            || !geometry.y.is_finite()
            || !geometry.width.is_finite()
            || !geometry.height.is_finite()
            || geometry.width < 1.0
            || geometry.height < 1.0
        {
            return Err(WireError::Geometry);
        }
        let sequence = self.take_sequence();
        Ok(encode_window_placement(sequence, placement))
    }

    pub fn encode_shell_action(
        &mut self,
        action: ShellAction,
        monitor_id: Option<i64>,
        workspace_id: Option<u8>,
    ) -> Result<&[u8], WireError> {
        if monitor_id.is_some_and(|monitor_id| monitor_id < 0) {
            return Err(WireError::Topology("invalid shell action monitor"));
        }
        if (action == ShellAction::WorkspaceChanged)
            != (monitor_id.is_some() && workspace_id.is_some_and(|workspace| workspace > 0))
        {
            return Err(WireError::Identity);
        }
        let sequence = self.take_sequence();
        self.outbound_builder.reset();
        encode_shell_action(
            &mut self.outbound_builder,
            sequence,
            action,
            monitor_id,
            workspace_id,
            0,
            None,
        )?;
        Ok(self.outbound_builder.finished_data())
    }

    pub fn encode_screenshot_action(
        &mut self,
        action: ShellAction,
        request_id: u64,
        texture_id: Option<i64>,
    ) -> Result<&[u8], WireError> {
        let valid_action = matches!(
            action,
            ShellAction::ScreenshotRegion
                | ShellAction::ScreenshotTextureReady
                | ShellAction::ScreenshotDone
        );
        if !valid_action
            || request_id == 0
            || texture_id.is_some_and(|texture_id| texture_id <= 0)
            || (action == ShellAction::ScreenshotTextureReady) != texture_id.is_some()
        {
            return Err(WireError::Identity);
        }
        let sequence = self.take_sequence();
        self.outbound_builder.reset();
        encode_shell_action(
            &mut self.outbound_builder,
            sequence,
            action,
            None,
            None,
            request_id,
            texture_id,
        )?;
        Ok(self.outbound_builder.finished_data())
    }

    pub fn encode_cursor_state(
        &mut self,
        state: &CursorStateDescription,
    ) -> Result<&[u8], WireError> {
        validate_cursor_state(state)?;
        let sequence = self.take_sequence();
        self.outbound_builder.reset();
        encode_cursor_state(&mut self.outbound_builder, sequence, state)?;
        Ok(self.outbound_builder.finished_data())
    }

    pub fn encode_cursor_position(&mut self, x: f64, y: f64) -> Result<&[u8], WireError> {
        if !x.is_finite() || !y.is_finite() {
            return Err(WireError::Geometry);
        }
        let sequence = self.take_sequence();
        self.outbound_builder.reset();
        encode_cursor_position(&mut self.outbound_builder, sequence, x, y)?;
        Ok(self.outbound_builder.finished_data())
    }

    pub fn encode_text_prediction(
        &mut self,
        prediction: &TextPrediction,
    ) -> Result<&[u8], WireError> {
        let strings = std::iter::once(&prediction.word)
            .chain(&prediction.correction)
            .chain(&prediction.suggestions)
            .chain(&prediction.languages);
        if prediction.suggestions.len() > MAX_PREDICTION_SUGGESTIONS
            || prediction.languages.len() > 8
            || strings
                .into_iter()
                .any(|value| value.len() > MAX_STRING_BYTES)
        {
            return Err(WireError::Payload);
        }
        let sequence = self.take_sequence();
        let builder = &mut self.outbound_builder;
        builder.reset();
        let word = builder.create_string(&prediction.word);
        let correction = prediction
            .correction
            .as_deref()
            .map(|value| builder.create_string(value));
        let suggestions: Vec<_> = prediction
            .suggestions
            .iter()
            .map(|value| builder.create_string(value))
            .collect();
        let suggestions = builder.create_vector(&suggestions);
        let languages: Vec<_> = prediction
            .languages
            .iter()
            .map(|value| builder.create_string(value))
            .collect();
        let languages = builder.create_vector(&languages);
        let payload = fb::TextPrediction::create(
            builder,
            &fb::TextPredictionArgs {
                serial: prediction.serial,
                word: Some(word),
                correction,
                suggestions: Some(suggestions),
                languages: Some(languages),
            },
        );
        let envelope = fb::Envelope::create(
            builder,
            &fb::EnvelopeArgs {
                protocol_version: PROTOCOL_VERSION,
                sequence,
                request_id: 0,
                payload_type: fb::Payload::TextPrediction,
                payload: Some(payload.as_union_value()),
            },
        );
        fb::finish_envelope_buffer(builder, envelope);
        validate_finished_message(builder)?;
        Ok(self.outbound_builder.finished_data())
    }

    pub fn encode_text_input_state(
        &mut self,
        state: &SoftwareKeyboardState,
    ) -> Result<&[u8], WireError> {
        if state.input_panel_visible && !state.active {
            return Err(WireError::Payload);
        }
        let sequence = self.take_sequence();
        self.outbound_builder.reset();
        encode_text_input_state(&mut self.outbound_builder, sequence, state)?;
        Ok(self.outbound_builder.finished_data())
    }

    pub fn encode_notification_event(
        &mut self,
        event: &NotificationEvent,
    ) -> Result<&[u8], WireError> {
        validate_notification_event(event)?;
        let sequence = self.take_sequence();
        self.outbound_builder.reset();
        encode_notification_event(&mut self.outbound_builder, sequence, event)?;
        Ok(self.outbound_builder.finished_data())
    }

    pub fn encode_xembed_tray_event(
        &mut self,
        event: &XEmbedTrayEvent,
    ) -> Result<&[u8], WireError> {
        if event.window_id == 0
            || event.icon.as_ref().is_some_and(|icon| {
                icon.window_id != event.window_id
                    || icon.title.len() > MAX_STRING_BYTES
                    || icon.width == 0
                    || icon.height == 0
                    || icon.width > 512
                    || icon.height > 512
                    || icon.rgba.len()
                        != (icon.width as usize)
                            .saturating_mul(icon.height as usize)
                            .saturating_mul(4)
                    || icon.rgba.len() > 512 * 1024
            })
            || (event.kind == XEmbedTrayEventKind::Removed) != event.icon.is_none()
        {
            return Err(WireError::Payload);
        }
        let sequence = self.take_sequence();
        self.outbound_builder.reset();
        encode_xembed_tray_event(&mut self.outbound_builder, sequence, event)?;
        Ok(self.outbound_builder.finished_data())
    }

    pub fn encode_settings_document_response(
        &mut self,
        request_id: u64,
        revision: u64,
        document: Option<&str>,
        error: Option<&str>,
    ) -> Result<&[u8], WireError> {
        // A zero request id is the native-to-Flutter settings notification,
        // matching the unsolicited display, keyboard, and input updates.
        // Requested responses still carry their original non-zero id.
        if revision == 0 {
            return Err(WireError::RequestId);
        }
        if document.is_some_and(|document| document.len() > MAX_SETTINGS_DOCUMENT_BYTES)
            || error.is_some_and(|error| error.len() > MAX_STRING_BYTES)
        {
            return Err(WireError::Size(
                document.map_or_else(|| error.map_or(0, str::len), str::len),
            ));
        }
        let sequence = self.take_sequence();
        self.outbound_builder.reset();
        encode_settings_response(
            &mut self.outbound_builder,
            sequence,
            request_id,
            revision,
            SettingsPayload::Document(document),
            error,
        )?;
        Ok(self.outbound_builder.finished_data())
    }

    pub fn encode_input_device_capabilities_response(
        &mut self,
        request_id: u64,
        revision: u64,
        devices: InputDeviceSettings<'_>,
        error: Option<&str>,
    ) -> Result<&[u8], WireError> {
        let InputDeviceSettings {
            has_touchpad,
            touchpad,
            has_mouse,
            mouse,
        } = devices;
        if revision == 0 || error.is_some_and(|error| error.len() > MAX_STRING_BYTES) {
            return Err(WireError::Identity);
        }
        let sequence = self.take_sequence();
        self.outbound_builder.reset();
        let touchpad = fb::TouchpadConfiguration::create(
            &mut self.outbound_builder,
            &fb::TouchpadConfigurationArgs {
                tap_to_click_enabled: touchpad.tap_to_click_enabled,
                natural_scroll_enabled: touchpad.natural_scroll_enabled,
                scroll_speed_factor: touchpad.scroll_speed_factor,
                scrolling_layout_swipe_speed_factor: touchpad.scrolling_layout_swipe_speed_factor,
            },
        );
        let mouse = fb::MouseConfiguration::create(
            &mut self.outbound_builder,
            &fb::MouseConfigurationArgs {
                speed: mouse.speed,
                acceleration_enabled: mouse.acceleration_enabled,
                natural_scroll_enabled: mouse.natural_scroll_enabled,
            },
        );
        let input_devices = fb::InputDeviceCapabilities::create(
            &mut self.outbound_builder,
            &fb::InputDeviceCapabilitiesArgs {
                has_touchpad,
                touchpad: Some(touchpad),
                has_mouse,
                mouse: Some(mouse),
            },
        );
        let error = error.map(|error| self.outbound_builder.create_string(error));
        let response = fb::SettingsResponse::create(
            &mut self.outbound_builder,
            &fb::SettingsResponseArgs {
                kind: fb::SettingsResponseKind::InputDevices,
                success: error.is_none(),
                revision,
                error,
                input_devices: Some(input_devices),
                ..Default::default()
            },
        );
        let envelope = fb::Envelope::create(
            &mut self.outbound_builder,
            &fb::EnvelopeArgs {
                protocol_version: PROTOCOL_VERSION,
                sequence,
                request_id,
                payload_type: fb::Payload::SettingsResponse,
                payload: Some(response.as_union_value()),
            },
        );
        fb::finish_envelope_buffer(&mut self.outbound_builder, envelope);
        validate_finished_message(&self.outbound_builder)?;
        Ok(self.outbound_builder.finished_data())
    }

    pub fn encode_keyboard_settings_response(
        &mut self,
        request_id: u64,
        revision: u64,
        keyboard: &KeyboardSettings,
        display_names: &[String],
        active_layout: usize,
        error: Option<&str>,
    ) -> Result<&[u8], WireError> {
        if revision == 0 || active_layout >= keyboard.layouts.len() {
            return Err(WireError::Identity);
        }
        if display_names.len() != keyboard.layouts.len()
            || error.is_some_and(|error| error.len() > MAX_STRING_BYTES)
        {
            return Err(WireError::Count);
        }
        let sequence = self.take_sequence();
        self.outbound_builder.reset();
        encode_settings_response(
            &mut self.outbound_builder,
            sequence,
            request_id,
            revision,
            SettingsPayload::Keyboard {
                keyboard,
                display_names,
                active_layout,
            },
            error,
        )?;
        Ok(self.outbound_builder.finished_data())
    }

    pub fn encode_plugin_action(
        &mut self,
        generation: u64,
        id: &str,
        monitor: Option<i64>,
    ) -> Result<&[u8], WireError> {
        let sequence = self.take_sequence();
        self.outbound_builder.reset();
        let builder = &mut self.outbound_builder;
        let id = builder.create_string(id);
        let action = fb::PluginActionInvocation::create(
            builder,
            &fb::PluginActionInvocationArgs {
                generation,
                id: Some(id),
                monitor_id: monitor.unwrap_or(-1),
            },
        );
        let envelope = fb::Envelope::create(
            builder,
            &fb::EnvelopeArgs {
                protocol_version: PROTOCOL_VERSION,
                sequence,
                request_id: 0,
                payload_type: fb::Payload::PluginActionInvocation,
                payload: Some(action.as_union_value()),
            },
        );
        fb::finish_envelope_buffer(builder, envelope);
        Ok(builder.finished_data())
    }

    pub fn encode_shortcut_configuration_response(
        &mut self,
        request_id: u64,
        revision: u64,
        shortcuts: &[ShortcutBinding],
        supported_inputs: &[ShortcutInputDefinition],
        plugin_actions: &crate::plugin_actions::ActionCatalog,
        error: Option<&str>,
    ) -> Result<&[u8], WireError> {
        if request_id == 0 || revision == 0 || shortcuts.len() > MAX_SHORTCUTS {
            return Err(WireError::Identity);
        }
        if supported_inputs.len() > MAX_SHORTCUT_INPUTS
            || error.is_some_and(|error| error.len() > MAX_STRING_BYTES)
        {
            return Err(WireError::Count);
        }
        let sequence = self.take_sequence();
        self.outbound_builder.reset();
        encode_settings_response(
            &mut self.outbound_builder,
            sequence,
            request_id,
            revision,
            SettingsPayload::Shortcuts {
                bindings: shortcuts,
                inputs: supported_inputs,
                plugin_actions,
            },
            error,
        )?;
        Ok(self.outbound_builder.finished_data())
    }

    pub fn encode_shortcut_validation_response(
        &mut self,
        request_id: u64,
        revision: u64,
        validation: &ShortcutValidation,
    ) -> Result<&[u8], WireError> {
        if request_id == 0 || revision == 0 {
            return Err(WireError::RequestId);
        }
        let sequence = self.take_sequence();
        self.outbound_builder.reset();
        encode_settings_response(
            &mut self.outbound_builder,
            sequence,
            request_id,
            revision,
            SettingsPayload::ShortcutValidation(validation),
            None,
        )?;
        Ok(self.outbound_builder.finished_data())
    }
}

fn validate_widgets(widgets: &[WidgetDescription]) -> Result<(), WireError> {
    if widgets.len() > MAX_WIDGETS {
        return Err(WireError::Count);
    }
    let mut widget_ids = set_with_capacity(widgets.len());
    for widget in widgets {
        if widget.widget_id == 0 || !widget_ids.insert(widget.widget_id) {
            return Err(WireError::Identity);
        }
        if widget.instance_id.is_empty()
            || widget.instance_id.len() > MAX_WIDGET_ID_BYTES
            || widget.provider_id.is_empty()
            || widget.provider_id.len() > MAX_WIDGET_ID_BYTES
            || widget.kind.is_empty()
            || widget.kind.len() > MAX_WIDGET_KIND_BYTES
            || widget
                .snapshot_path
                .as_ref()
                .is_some_and(|path| path.len() > MAX_STRING_BYTES)
        {
            return Err(WireError::String);
        }
        if widget.scale_120 == 0
            || widget.transform > 7
            || widget.gesture_regions.len() > MAX_WIDGET_GESTURE_REGIONS
            || ![
                widget.surface_width,
                widget.surface_height,
                widget.texture_source_x,
                widget.texture_source_y,
                widget.texture_source_width,
                widget.texture_source_height,
            ]
            .iter()
            .all(|value| value.is_finite())
        {
            return Err(WireError::Payload);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn create_window_snapshot<'a, 'b>(
    builder: &mut FlatBufferBuilder<'a>,
    descriptions: impl ExactSizeIterator<Item = &'b WindowDescription>,
    restored_window_ids: &[u64],
    window_order: Option<&[u64]>,
    widgets: Option<&[WidgetDescription]>,
    split_dividers: Option<&[SplitDividerDescription]>,
    windows_scratch: &mut Vec<WIPOffset<fb::Window<'a>>>,
    surface_layers_scratch: &mut Vec<WIPOffset<fb::SurfaceLayer<'a>>>,
) -> WIPOffset<fb::WindowSnapshot<'a>> {
    windows_scratch.clear();
    windows_scratch.reserve(descriptions.len());
    for description in descriptions {
        surface_layers_scratch.clear();
        surface_layers_scratch.reserve(description.surfaces.len());
        for surface in &description.surfaces {
            let window_geometry = wire_window_geometry(surface);
            surface_layers_scratch.push(fb::SurfaceLayer::create(
                builder,
                &fb::SurfaceLayerArgs {
                    surface_id: surface.surface_id,
                    parent_surface_id: surface.parent_surface_id,
                    popup_root_surface_id: surface.popup_root_surface_id,
                    role: surface.role.wire(),
                    texture_id: surface.texture_id,
                    width: surface.width,
                    height: surface.height,
                    surface_x: surface.surface_x,
                    surface_y: surface.surface_y,
                    surface_width: surface.surface_width,
                    surface_height: surface.surface_height,
                    texture_source_x: surface.texture_source_x,
                    texture_source_y: surface.texture_source_y,
                    texture_source_width: surface.texture_source_width,
                    texture_source_height: surface.texture_source_height,
                    transform: surface.transform,
                    scale_120: surface.scale_120,
                    composition_order: surface.composition_order,
                    opacity: surface.opacity,
                    opaque: surface.opaque,
                    window_geometry: window_geometry.as_ref(),
                },
            ));
        }
        let surface_layers = builder.create_vector(surface_layers_scratch.as_slice());
        let title = builder.create_string(&description.title);
        let app_id = builder.create_string(&description.app_id);
        let held = description.pet.and_then(|pet| pet.held);
        let client_texture = description.client_texture.map(|texture| {
            fb::ClientTexture::create(
                builder,
                &fb::ClientTextureArgs {
                    texture_id: texture.texture_id,
                    width: texture.width,
                    height: texture.height,
                    source_width: texture.source_width,
                    source_height: texture.source_height,
                },
            )
        });
        windows_scratch.push(fb::Window::create(
            builder,
            &fb::WindowArgs {
                object_id: description.object_id,
                object_kind: fb::ObjectKind::RootSurface,
                surface_id: description.surface_id,
                window_id: description.window_id,
                texture_id: description.texture_id,
                client_texture,
                title: Some(title),
                app_id: Some(app_id),
                width: description.width,
                height: description.height,
                surface_x: description.surface_x,
                surface_y: description.surface_y,
                surface_width: description.surface_width,
                surface_height: description.surface_height,
                texture_source_x: description.texture_source_x,
                texture_source_y: description.texture_source_y,
                texture_source_width: description.texture_source_width,
                texture_source_height: description.texture_source_height,
                geometry_x: description.geometry_x,
                geometry_y: description.geometry_y,
                geometry_width: description.geometry_width,
                geometry_height: description.geometry_height,
                monitor_id: description.monitor_id,
                workspace_id: description.workspace_id,
                transient_parent_id: description.transient_parent_id,
                minimized: description.minimized,
                fullscreen: description.fullscreen,
                maximized: description.maximized,
                pinned: description.pinned,
                transform: description.transform,
                scale_120: description.scale_120,
                content_x: description.content_x,
                content_y: description.content_y,
                content_width: description.content_width,
                content_height: description.content_height,
                surfaces: Some(surface_layers),
                suppress_animations: description.suppress_animations,
                server_side_decorated: description.server_side_decorated,
                opacity: description.opacity,
                content_kind: description.content_kind.wire(),
                opacity_class: description.opacity_class.wire(),
                held_by_window_id: held.map_or(0, |(window_id, _, _)| window_id),
                held_hold: held.map_or(0, |(_, hold, _)| hold),
                held_share: held.map_or(0.0, |(_, _, share)| share),
                pet_anchor_x: description.pet.map_or(0.0, |pet| pet.anchor_x),
                pet_anchor_y: description.pet.map_or(0.0, |pet| pet.anchor_y),
                pet_below: description.pet.is_some_and(|pet| pet.below),
                pet: description.pet.is_some(),
                pet_holds: description.pet.map_or(0, |pet| pet.holds),
                pet_dragged: description.pet.is_some_and(|pet| pet.dragged),
                ambient: description.ambient.is_some(),
                ambient_frame: description.ambient.unwrap_or(0),
                keyboard_inset: description.keyboard_inset,
                client_title_bar: description.client_title_bar,
                wants_attention: description.wants_attention,
                split_group_id: description.split_group_id,
                scroll_axis: match description.scroll_axis {
                    None => 0,
                    Some(super::super::window_layout::LayoutAxis::Horizontal) => 1,
                    Some(super::super::window_layout::LayoutAxis::Vertical) => 2,
                },
                ..Default::default()
            },
        ));
    }
    let windows = builder.create_vector(windows_scratch.as_slice());
    let restored_window_ids = builder.create_vector(restored_window_ids);
    let order = window_order.map(|order| builder.create_vector(order));
    let widgets_included = widgets.is_some();
    let widgets_vec = widgets.map(|items| {
        let mut encoded_widgets = Vec::with_capacity(items.len());
        for widget in items {
            surface_layers_scratch.clear();
            surface_layers_scratch.reserve(widget.surfaces.len());
            for surface in &widget.surfaces {
                let window_geometry = wire_window_geometry(surface);
                surface_layers_scratch.push(fb::SurfaceLayer::create(
                    builder,
                    &fb::SurfaceLayerArgs {
                        surface_id: surface.surface_id,
                        parent_surface_id: surface.parent_surface_id,
                        popup_root_surface_id: surface.popup_root_surface_id,
                        role: surface.role.wire(),
                        texture_id: surface.texture_id,
                        width: surface.width,
                        height: surface.height,
                        surface_x: surface.surface_x,
                        surface_y: surface.surface_y,
                        surface_width: surface.surface_width,
                        surface_height: surface.surface_height,
                        texture_source_x: surface.texture_source_x,
                        texture_source_y: surface.texture_source_y,
                        texture_source_width: surface.texture_source_width,
                        texture_source_height: surface.texture_source_height,
                        transform: surface.transform,
                        scale_120: surface.scale_120,
                        composition_order: surface.composition_order,
                        opacity: surface.opacity,
                        opaque: surface.opaque,
                        window_geometry: window_geometry.as_ref(),
                    },
                ));
            }
            let surfaces = builder.create_vector(surface_layers_scratch.as_slice());
            let mut regions_scratch = Vec::with_capacity(widget.gesture_regions.len());
            for region in &widget.gesture_regions {
                let rect = fb::WireRect::new(
                    region.rect.x,
                    region.rect.y,
                    region.rect.width,
                    region.rect.height,
                );
                regions_scratch.push(fb::WidgetGestureRegion::create(
                    builder,
                    &fb::WidgetGestureRegionArgs {
                        axis: region.axis.wire(),
                        rect: Some(&rect),
                    },
                ));
            }
            let gesture_regions = builder.create_vector(regions_scratch.as_slice());
            let instance_id = builder.create_string(&widget.instance_id);
            let provider_id = builder.create_string(&widget.provider_id);
            let kind = builder.create_string(&widget.kind);
            let snapshot_path = widget
                .snapshot_path
                .as_deref()
                .map(|path| builder.create_string(path));
            encoded_widgets.push(fb::WidgetDescription::create(
                builder,
                &fb::WidgetDescriptionArgs {
                    widget_id: widget.widget_id,
                    instance_id: Some(instance_id),
                    provider_id: Some(provider_id),
                    kind: Some(kind),
                    surface_id: widget.surface_id,
                    texture_id: widget.texture_id,
                    width: widget.width,
                    height: widget.height,
                    surface_width: widget.surface_width,
                    surface_height: widget.surface_height,
                    texture_source_x: widget.texture_source_x,
                    texture_source_y: widget.texture_source_y,
                    texture_source_width: widget.texture_source_width,
                    texture_source_height: widget.texture_source_height,
                    transform: widget.transform,
                    scale_120: widget.scale_120,
                    surfaces: Some(surfaces),
                    status: widget.status.wire(),
                    status_flags: widget.status_flags,
                    live_surface: widget.live_surface,
                    source_connected: widget.source_connected,
                    gesture_regions: Some(gesture_regions),
                    snapshot_path,
                    snapshot_generation: widget.snapshot_generation,
                },
            ));
        }
        builder.create_vector(encoded_widgets.as_slice())
    });
    let split_dividers_included = split_dividers.is_some();
    let split_dividers_vec = split_dividers.map(|items| {
        let mut encoded_dividers = Vec::with_capacity(items.len());
        for divider in items {
            let rect = fb::WireRect::new(
                divider.rect.x,
                divider.rect.y,
                divider.rect.width,
                divider.rect.height,
            );
            let bounds = fb::WireRect::new(
                divider.bounds.x,
                divider.bounds.y,
                divider.bounds.width,
                divider.bounds.height,
            );
            encoded_dividers.push(fb::SplitDivider::create(
                builder,
                &fb::SplitDividerArgs {
                    group_id: divider.group_id,
                    path: divider.path,
                    axis: divider.axis,
                    ratio: divider.ratio,
                    rect: Some(&rect),
                    bounds: Some(&bounds),
                    first_window_id: divider.first_window_id,
                    second_window_id: divider.second_window_id,
                },
            ));
        }
        builder.create_vector(encoded_dividers.as_slice())
    });
    fb::WindowSnapshot::create(
        builder,
        &fb::WindowSnapshotArgs {
            windows: Some(windows),
            restored_window_ids: Some(restored_window_ids),
            delta: window_order.is_some(),
            window_order: order,
            widgets: widgets_vec,
            widgets_included,
            split_dividers: split_dividers_vec,
            split_dividers_included,
        },
    )
}

pub(super) fn encode_windows_response(
    builder: &mut FlatBufferBuilder<'_>,
    sequence: u64,
    request_id: u64,
    descriptions: &[WindowDescription],
    widgets: &[WidgetDescription],
    split_dividers: &[SplitDividerDescription],
    restored_window_ids: &[u64],
) -> Result<(), WireError> {
    let mut windows_scratch = Vec::new();
    let mut surface_layers_scratch = Vec::new();
    let snapshot = create_window_snapshot(
        builder,
        descriptions.iter(),
        restored_window_ids,
        None,
        Some(widgets),
        Some(split_dividers),
        &mut windows_scratch,
        &mut surface_layers_scratch,
    );
    let response = fb::WindowResponse::create(
        builder,
        &fb::WindowResponseArgs {
            kind: fb::WindowResponseKind::Windows,
            success: true,
            windows: Some(snapshot),
            ..Default::default()
        },
    );
    finish_response(builder, sequence, request_id, response)
}

#[allow(clippy::too_many_arguments)]
fn encode_windows_update<'a, 'b>(
    builder: &mut FlatBufferBuilder<'a>,
    sequence: u64,
    descriptions: impl ExactSizeIterator<Item = &'b WindowDescription>,
    restored_window_ids: &[u64],
    window_order: Option<&[u64]>,
    widgets: Option<&[WidgetDescription]>,
    split_dividers: Option<&[SplitDividerDescription]>,
    windows_scratch: &mut Vec<WIPOffset<fb::Window<'a>>>,
    surface_layers_scratch: &mut Vec<WIPOffset<fb::SurfaceLayer<'a>>>,
) -> Result<(), WireError> {
    let snapshot = create_window_snapshot(
        builder,
        descriptions,
        restored_window_ids,
        window_order,
        widgets,
        split_dividers,
        windows_scratch,
        surface_layers_scratch,
    );
    let envelope = fb::Envelope::create(
        builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence,
            request_id: 0,
            payload_type: fb::Payload::WindowSnapshot,
            payload: Some(snapshot.as_union_value()),
        },
    );
    fb::finish_envelope_buffer(builder, envelope);
    validate_finished_message(builder)
}

fn encode_window_action(
    builder: &mut FlatBufferBuilder<'_>,
    sequence: u64,
    window_id: u64,
    action: WindowAction,
) -> Result<(), WireError> {
    encode_window_event(
        builder,
        sequence,
        fb::WindowEventKind::Action,
        window_id,
        action.wire(),
    )
}

fn encode_window_placement(
    sequence: u64,
    placement: WindowPlacement,
) -> [u8; WINDOW_PLACEMENT_PACKET_BYTES] {
    let mut bytes = [0; WINDOW_PLACEMENT_PACKET_BYTES];
    bytes[0..4].copy_from_slice(b"DENP");
    bytes[4..6].copy_from_slice(&PROTOCOL_VERSION.to_le_bytes());
    bytes[6..8].copy_from_slice(&2u16.to_le_bytes());
    bytes[8..12].copy_from_slice(&(WINDOW_PLACEMENT_PACKET_BYTES as u32).to_le_bytes());
    bytes[12..20].copy_from_slice(&sequence.to_le_bytes());
    bytes[20..28].copy_from_slice(&placement.window_id.to_le_bytes());
    bytes[28..36].copy_from_slice(&placement.monitor_id.to_le_bytes());
    bytes[36..44].copy_from_slice(&placement.workspace_id.to_le_bytes());
    bytes[44] = placement.phase as u8;
    bytes[45] = placement.change as u8;
    bytes[48..56].copy_from_slice(&placement.geometry.x.to_le_bytes());
    bytes[56..64].copy_from_slice(&placement.geometry.y.to_le_bytes());
    bytes[64..72].copy_from_slice(&placement.geometry.width.to_le_bytes());
    bytes[72..80].copy_from_slice(&placement.geometry.height.to_le_bytes());
    bytes
}

fn encode_window_event(
    builder: &mut FlatBufferBuilder<'_>,
    sequence: u64,
    kind: fb::WindowEventKind,
    window_id: u64,
    action: fb::WindowActionKind,
) -> Result<(), WireError> {
    let event = fb::WindowEvent::create(
        builder,
        &fb::WindowEventArgs {
            kind,
            window_id,
            action,
        },
    );
    let envelope = fb::Envelope::create(
        builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence,
            request_id: 0,
            payload_type: fb::Payload::WindowEvent,
            payload: Some(event.as_union_value()),
        },
    );
    fb::finish_envelope_buffer(builder, envelope);
    validate_finished_message(builder)
}

fn encode_shell_action(
    builder: &mut FlatBufferBuilder<'_>,
    sequence: u64,
    action: ShellAction,
    monitor_id: Option<i64>,
    workspace_id: Option<u8>,
    request_id: u64,
    texture_id: Option<i64>,
) -> Result<(), WireError> {
    let action = fb::ShellAction::create(
        builder,
        &fb::ShellActionArgs {
            action: action.wire(),
            monitor_id: monitor_id.unwrap_or(-1),
            has_monitor_id: monitor_id.is_some(),
            texture_id: texture_id.unwrap_or(0),
            workspace_id: u32::from(workspace_id.unwrap_or(1)),
        },
    );
    let envelope = fb::Envelope::create(
        builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence,
            request_id,
            payload_type: fb::Payload::ShellAction,
            payload: Some(action.as_union_value()),
        },
    );
    fb::finish_envelope_buffer(builder, envelope);
    validate_finished_message(builder)
}

pub(super) fn validate_cursor_state(state: &CursorStateDescription) -> Result<(), WireError> {
    validate_cursor_state_payload(state)?;
    if state.epoch == 0 {
        return Err(WireError::Geometry);
    }
    Ok(())
}

pub(super) fn validate_cursor_state_payload(
    state: &CursorStateDescription,
) -> Result<(), WireError> {
    if !state.hotspot_x.is_finite() || !state.hotspot_y.is_finite() {
        return Err(WireError::Geometry);
    }
    let shape = state.shape.trim();
    match state.kind {
        CursorStateKind::Hidden => {
            if !shape.is_empty() || !state.surfaces.is_empty() {
                return Err(WireError::Payload);
            }
        }
        CursorStateKind::Named => {
            if shape.is_empty() || shape.len() > MAX_STRING_BYTES || !state.surfaces.is_empty() {
                return Err(WireError::Payload);
            }
        }
        CursorStateKind::Surface => {
            if !shape.is_empty() || state.surfaces.len() > MAX_SURFACES {
                return Err(WireError::Payload);
            }
        }
    }

    if (!state.drag_active && !state.drag_surfaces.is_empty())
        || state.drag_surfaces.len() > MAX_SURFACES
        || state.drag_surfaces.iter().any(|drag| {
            state
                .surfaces
                .iter()
                .any(|cursor| cursor.surface_id == drag.surface_id)
        })
    {
        return Err(WireError::Payload);
    }
    validate_cursor_surface_tree(&state.surfaces)?;
    validate_cursor_surface_tree(&state.drag_surfaces)
}

fn validate_cursor_surface_tree(surfaces: &[SurfaceLayerDescription]) -> Result<(), WireError> {
    let mut identities = set_with_capacity(surfaces.len());
    let mut previous_order = None;
    for (index, surface) in surfaces.iter().enumerate() {
        if surface.surface_id == 0
            || !identities.insert(surface.surface_id)
            || surface.transform > 7
            || surface.scale_120 == 0
            || !valid_opacity(surface.opacity)
            || [
                surface.surface_x,
                surface.surface_y,
                surface.surface_width,
                surface.surface_height,
                surface.texture_source_x,
                surface.texture_source_y,
                surface.texture_source_width,
                surface.texture_source_height,
            ]
            .iter()
            .any(|value| !value.is_finite())
            || surface.surface_width <= 0.0
            || surface.surface_height <= 0.0
            || (surface.texture_id > 0
                && (surface.width == 0
                    || surface.height == 0
                    || surface.texture_source_width <= 0.0
                    || surface.texture_source_height <= 0.0))
            || previous_order.is_some_and(|order| surface.composition_order < order)
        {
            return Err(WireError::Payload);
        }
        if index == 0 {
            if surface.role != SurfaceRoleDescription::Root || surface.parent_surface_id != 0 {
                return Err(WireError::Payload);
            }
        } else if surface.role != SurfaceRoleDescription::Subsurface
            || surface.parent_surface_id == 0
            || !identities.contains(&surface.parent_surface_id)
        {
            return Err(WireError::Payload);
        }
        if surface.popup_root_surface_id != 0 {
            return Err(WireError::Payload);
        }
        previous_order = Some(surface.composition_order);
    }
    Ok(())
}

fn wire_window_geometry(surface: &SurfaceLayerDescription) -> Option<fb::WireRect> {
    surface
        .window_geometry
        .map(|geometry| fb::WireRect::new(geometry.x, geometry.y, geometry.width, geometry.height))
}

fn create_surface_layer<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    surface: &SurfaceLayerDescription,
) -> WIPOffset<fb::SurfaceLayer<'a>> {
    let window_geometry = wire_window_geometry(surface);
    fb::SurfaceLayer::create(
        builder,
        &fb::SurfaceLayerArgs {
            surface_id: surface.surface_id,
            parent_surface_id: surface.parent_surface_id,
            popup_root_surface_id: surface.popup_root_surface_id,
            role: surface.role.wire(),
            texture_id: surface.texture_id,
            width: surface.width,
            height: surface.height,
            surface_x: surface.surface_x,
            surface_y: surface.surface_y,
            surface_width: surface.surface_width,
            surface_height: surface.surface_height,
            texture_source_x: surface.texture_source_x,
            texture_source_y: surface.texture_source_y,
            texture_source_width: surface.texture_source_width,
            texture_source_height: surface.texture_source_height,
            transform: surface.transform,
            scale_120: surface.scale_120,
            composition_order: surface.composition_order,
            opacity: surface.opacity,
            opaque: surface.opaque,
            window_geometry: window_geometry.as_ref(),
        },
    )
}

fn encode_cursor_state(
    builder: &mut FlatBufferBuilder<'_>,
    sequence: u64,
    state: &CursorStateDescription,
) -> Result<(), WireError> {
    let shape = (!state.shape.is_empty()).then(|| builder.create_string(state.shape.trim()));
    let surfaces = state
        .surfaces
        .iter()
        .map(|surface| create_surface_layer(builder, surface))
        .collect::<Vec<_>>();
    let surfaces = builder.create_vector(&surfaces);
    let drag_surfaces = state
        .drag_surfaces
        .iter()
        .map(|surface| create_surface_layer(builder, surface))
        .collect::<Vec<_>>();
    let drag_surfaces = builder.create_vector(&drag_surfaces);
    let hotspot = fb::WirePoint::new(state.hotspot_x, state.hotspot_y);
    let cursor = fb::CursorState::create(
        builder,
        &fb::CursorStateArgs {
            epoch: state.epoch,
            kind: match state.kind {
                CursorStateKind::Hidden => fb::CursorStateKind::Hidden,
                CursorStateKind::Named => fb::CursorStateKind::Named,
                CursorStateKind::Surface => fb::CursorStateKind::Surface,
            },
            shape,
            hotspot: Some(&hotspot),
            surfaces: Some(surfaces),
            drag_active: state.drag_active,
            drag_surfaces: Some(drag_surfaces),
        },
    );
    let envelope = fb::Envelope::create(
        builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence,
            request_id: 0,
            payload_type: fb::Payload::CursorState,
            payload: Some(cursor.as_union_value()),
        },
    );
    fb::finish_envelope_buffer(builder, envelope);
    validate_finished_message(builder)
}

fn encode_cursor_position(
    builder: &mut FlatBufferBuilder<'_>,
    sequence: u64,
    x: f64,
    y: f64,
) -> Result<(), WireError> {
    let cursor = fb::CursorPosition::create(builder, &fb::CursorPositionArgs { x, y });
    let envelope = fb::Envelope::create(
        builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence,
            request_id: 0,
            payload_type: fb::Payload::CursorPosition,
            payload: Some(cursor.as_union_value()),
        },
    );
    fb::finish_envelope_buffer(builder, envelope);
    validate_finished_message(builder)
}

fn encode_text_input_state(
    builder: &mut FlatBufferBuilder<'_>,
    sequence: u64,
    state: &SoftwareKeyboardState,
) -> Result<(), WireError> {
    let SoftwareKeyboardState {
        active,
        input_panel_visible,
        legacy,
        content_hint,
        content_purpose,
        activation_serial,
        input_method,
        ref text_before_cursor,
        text_before_cursor_at_start,
        enter_action,
        selection_serial,
        selection_editable,
        selection_rect,
    } = *state;
    let (has_selection_rect, selection_x, selection_y, selection_width, selection_height) =
        match selection_rect {
            Some([x, y, width, height]) => (true, x, y, width, height),
            None => (false, 0, 0, 0, 0),
        };
    let enter_action = match enter_action {
        crate::wayland_frontend::TextInputEnterAction::Default => {
            fb::TextInputEnterAction::Default
        }
        crate::wayland_frontend::TextInputEnterAction::Newline => {
            fb::TextInputEnterAction::Newline
        }
        crate::wayland_frontend::TextInputEnterAction::Go => fb::TextInputEnterAction::Go,
        crate::wayland_frontend::TextInputEnterAction::Search => fb::TextInputEnterAction::Search,
        crate::wayland_frontend::TextInputEnterAction::Send => fb::TextInputEnterAction::Send,
        crate::wayland_frontend::TextInputEnterAction::Next => fb::TextInputEnterAction::Next,
        crate::wayland_frontend::TextInputEnterAction::Done => fb::TextInputEnterAction::Done,
        crate::wayland_frontend::TextInputEnterAction::Previous => {
            fb::TextInputEnterAction::Previous
        }
    };
    let text_before_cursor = text_before_cursor
        .as_deref()
        .map(|text| builder.create_string(text));
    let state = fb::TextInputState::create(
        builder,
        &fb::TextInputStateArgs {
            active,
            input_panel_visible,
            legacy,
            content_hint,
            content_purpose,
            activation_serial,
            input_method,
            text_before_cursor,
            text_before_cursor_at_start,
            enter_action,
            selection_serial,
            selection_editable,
            has_selection_rect,
            selection_x,
            selection_y,
            selection_width,
            selection_height,
        },
    );
    let envelope = fb::Envelope::create(
        builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence,
            request_id: 0,
            payload_type: fb::Payload::TextInputState,
            payload: Some(state.as_union_value()),
        },
    );
    fb::finish_envelope_buffer(builder, envelope);
    validate_finished_message(builder)
}

/// The one section a settings response carries; it also names the kind.
enum SettingsPayload<'a> {
    Document(Option<&'a str>),
    Keyboard {
        keyboard: &'a KeyboardSettings,
        display_names: &'a [String],
        active_layout: usize,
    },
    Shortcuts {
        bindings: &'a [ShortcutBinding],
        inputs: &'a [ShortcutInputDefinition],
        plugin_actions: &'a crate::plugin_actions::ActionCatalog,
    },
    ShortcutValidation(&'a ShortcutValidation),
}

fn encode_settings_response(
    builder: &mut FlatBufferBuilder<'_>,
    sequence: u64,
    request_id: u64,
    revision: u64,
    payload: SettingsPayload<'_>,
    error: Option<&str>,
) -> Result<(), WireError> {
    let (kind, document, keyboard, shortcut_configuration, shortcut_validation) = match payload {
        SettingsPayload::Document(document) => (
            fb::SettingsResponseKind::Document,
            document,
            None,
            None,
            None,
        ),
        SettingsPayload::Keyboard {
            keyboard,
            display_names,
            active_layout,
        } => (
            fb::SettingsResponseKind::Keyboard,
            None,
            Some((keyboard, display_names, active_layout)),
            None,
            None,
        ),
        SettingsPayload::Shortcuts {
            bindings,
            inputs,
            plugin_actions,
        } => (
            fb::SettingsResponseKind::Shortcuts,
            None,
            None,
            Some((bindings, inputs, plugin_actions)),
            None,
        ),
        SettingsPayload::ShortcutValidation(validation) => (
            fb::SettingsResponseKind::ShortcutValidation,
            None,
            None,
            None,
            Some(validation),
        ),
    };
    let document = document.map(|document| builder.create_string(document));
    let error = error.map(|error| builder.create_string(error));
    let keyboard = keyboard.map(|(keyboard, display_names, active_layout)| {
        let mut layouts = Vec::with_capacity(keyboard.layouts.len());
        for (layout, display_name) in keyboard.layouts.iter().zip(display_names) {
            let name = builder.create_string(&layout.layout);
            let variant = builder.create_string(&layout.variant);
            let display_name = builder.create_string(display_name);
            layouts.push(fb::KeyboardLayout::create(
                builder,
                &fb::KeyboardLayoutArgs {
                    layout: Some(name),
                    variant: Some(variant),
                    display_name: Some(display_name),
                },
            ));
        }
        let layouts = builder.create_vector(&layouts);
        let options = keyboard
            .options
            .iter()
            .map(|option| builder.create_string(option))
            .collect::<Vec<_>>();
        let options = builder.create_vector(&options);
        fb::KeyboardConfiguration::create(
            builder,
            &fb::KeyboardConfigurationArgs {
                layouts: Some(layouts),
                options: Some(options),
                repeat_delay_ms: keyboard.repeat_delay_ms,
                repeat_rate_hz: keyboard.repeat_rate_hz,
                active_layout: u32::try_from(active_layout).unwrap_or(u32::MAX),
            },
        )
    });
    let shortcuts = shortcut_configuration.map(|(bindings, inputs, plugin_actions)| {
        let bindings = bindings
            .iter()
            .map(|binding| encode_shortcut_binding(builder, binding))
            .collect::<Vec<_>>();
        let bindings = builder.create_vector(&bindings);
        let actions = ShortcutAction::ALL
            .into_iter()
            .filter(|a| *a != ShortcutAction::OpenApplications)
            .map(shortcut_action_to_wire)
            .collect::<Vec<_>>();
        let actions = builder.create_vector(&actions);
        let inputs = inputs
            .iter()
            .map(|input| {
                let canonical = builder.create_string(&input.canonical);
                let aliases = input
                    .aliases
                    .iter()
                    .map(|alias| builder.create_string(alias))
                    .collect::<Vec<_>>();
                let aliases = builder.create_vector(&aliases);
                fb::ShortcutInput::create(
                    builder,
                    &fb::ShortcutInputArgs {
                        canonical: Some(canonical),
                        kind: shortcut_input_kind_to_wire(input.kind),
                        category: shortcut_input_category_to_wire(input.category),
                        aliases: Some(aliases),
                    },
                )
            })
            .collect::<Vec<_>>();
        let inputs = builder.create_vector(&inputs);
        let plugin_actions_json = builder.create_string(
            &serde_json::to_string(&plugin_actions.actions).expect("action descriptors"),
        );
        fb::ShortcutConfiguration::create(
            builder,
            &fb::ShortcutConfigurationArgs {
                shortcuts: Some(bindings),
                supported_actions: Some(actions),
                supported_inputs: Some(inputs),
                plugin_actions_json: Some(plugin_actions_json),
                action_generation: plugin_actions.generation,
            },
        )
    });
    let shortcut_validation = shortcut_validation.map(|validation| {
        let (kind, canonical, conflict, validation_error) = match validation {
            ShortcutValidation::Valid { canonical } => (
                fb::ShortcutValidationKind::Valid,
                Some(canonical.as_str()),
                None,
                None,
            ),
            ShortcutValidation::Conflict { canonical, binding } => (
                fb::ShortcutValidationKind::Conflict,
                Some(canonical.as_str()),
                Some(binding),
                None,
            ),
            ShortcutValidation::Invalid { error } => (
                fb::ShortcutValidationKind::Invalid,
                None,
                None,
                Some(error.as_str()),
            ),
        };
        let canonical = canonical.map(|canonical| builder.create_string(canonical));
        let conflict = conflict.map(|binding| encode_shortcut_binding(builder, binding));
        let validation_error = validation_error.map(|error| builder.create_string(error));
        fb::ShortcutValidation::create(
            builder,
            &fb::ShortcutValidationArgs {
                kind,
                canonical,
                conflict,
                error: validation_error,
            },
        )
    });
    let response = fb::SettingsResponse::create(
        builder,
        &fb::SettingsResponseArgs {
            kind,
            success: error.is_none(),
            revision,
            document,
            keyboard,
            error,
            shortcuts,
            shortcut_validation,
            input_devices: None,
        },
    );
    let envelope = fb::Envelope::create(
        builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence,
            request_id,
            payload_type: fb::Payload::SettingsResponse,
            payload: Some(response.as_union_value()),
        },
    );
    fb::finish_envelope_buffer(builder, envelope);
    validate_finished_message(builder)
}

fn encode_shortcut_binding<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    binding: &ShortcutBinding,
) -> WIPOffset<fb::ShortcutBinding<'a>> {
    let shortcut = builder.create_string(&binding.shortcut);
    let (target_type, target) = match &binding.target {
        ShortcutTarget::PluginAction { id } => {
            let id = builder.create_string(id);
            let target = fb::ShortcutPluginActionTarget::create(
                builder,
                &fb::ShortcutPluginActionTargetArgs { id: Some(id) },
            );
            (
                fb::ShortcutTarget::ShortcutPluginActionTarget,
                target.as_union_value(),
            )
        }
        ShortcutTarget::DenialAction { action } => {
            let target = fb::ShortcutDenialActionTarget::create(
                builder,
                &fb::ShortcutDenialActionTargetArgs {
                    action: shortcut_action_to_wire(*action),
                },
            );
            (
                fb::ShortcutTarget::ShortcutDenialActionTarget,
                target.as_union_value(),
            )
        }
        ShortcutTarget::Spawn {
            command,
            desktop_file_id,
        } => {
            let command = command
                .iter()
                .map(|argument| builder.create_string(argument))
                .collect::<Vec<_>>();
            let command = builder.create_vector(&command);
            let desktop_file_id = desktop_file_id
                .as_deref()
                .map(|desktop_file_id| builder.create_string(desktop_file_id));
            let target = fb::ShortcutSpawnTarget::create(
                builder,
                &fb::ShortcutSpawnTargetArgs {
                    command: Some(command),
                    desktop_file_id,
                },
            );
            (
                fb::ShortcutTarget::ShortcutSpawnTarget,
                target.as_union_value(),
            )
        }
        ShortcutTarget::SpawnSh { command } => {
            let command = builder.create_string(command);
            let target = fb::ShortcutSpawnShTarget::create(
                builder,
                &fb::ShortcutSpawnShTargetArgs {
                    command: Some(command),
                },
            );
            (
                fb::ShortcutTarget::ShortcutSpawnShTarget,
                target.as_union_value(),
            )
        }
    };
    fb::ShortcutBinding::create(
        builder,
        &fb::ShortcutBindingArgs {
            shortcut: Some(shortcut),
            target_type,
            target: Some(target),
        },
    )
}

fn shortcut_action_to_wire(action: ShortcutAction) -> fb::ShortcutActionKind {
    match action {
        ShortcutAction::Shutdown => fb::ShortcutActionKind::Shutdown,
        ShortcutAction::OpenApplications => fb::ShortcutActionKind::OpenApplications,
        ShortcutAction::OpenDashboard => fb::ShortcutActionKind::OpenDashboard,
        ShortcutAction::ToggleOverview => fb::ShortcutActionKind::ToggleOverview,
        ShortcutAction::OpenOverview => fb::ShortcutActionKind::OpenOverview,
        ShortcutAction::CloseOverview => fb::ShortcutActionKind::CloseOverview,
        ShortcutAction::ToggleVerticalMaximize => fb::ShortcutActionKind::ToggleVerticalMaximize,
        ShortcutAction::ResizeGrowWidth => fb::ShortcutActionKind::ResizeGrowWidth,
        ShortcutAction::ResizeShrinkWidth => fb::ShortcutActionKind::ResizeShrinkWidth,
        ShortcutAction::ResizeGrowHeight => fb::ShortcutActionKind::ResizeGrowHeight,
        ShortcutAction::ResizeShrinkHeight => fb::ShortcutActionKind::ResizeShrinkHeight,
        ShortcutAction::ResetWindowHeight => fb::ShortcutActionKind::ResetWindowHeight,
        ShortcutAction::ResetWindowWidth => fb::ShortcutActionKind::ResetWindowWidth,
        ShortcutAction::CyclePresetWindowWidth => fb::ShortcutActionKind::CyclePresetWindowWidth,
        ShortcutAction::WindowSwitcher => fb::ShortcutActionKind::WindowSwitcher,
        ShortcutAction::OpenClipboard => fb::ShortcutActionKind::OpenClipboard,
        ShortcutAction::CaptureRegion => fb::ShortcutActionKind::CaptureRegion,
        ShortcutAction::CloseWindow => fb::ShortcutActionKind::CloseWindow,
        ShortcutAction::MinimizeWindow => fb::ShortcutActionKind::MinimizeWindow,
        ShortcutAction::MinimizeAllWindows => fb::ShortcutActionKind::MinimizeAllWindows,
        ShortcutAction::ToggleMaximize => fb::ShortcutActionKind::ToggleMaximize,
        ShortcutAction::ToggleFullscreen => fb::ShortcutActionKind::ToggleFullscreen,
        ShortcutAction::ToggleWindowAlwaysOnTop => fb::ShortcutActionKind::ToggleWindowAlwaysOnTop,
        ShortcutAction::ReleasePointer => fb::ShortcutActionKind::ReleasePointer,
        ShortcutAction::LockScreen => fb::ShortcutActionKind::LockScreen,
        ShortcutAction::VolumeUp => fb::ShortcutActionKind::VolumeUp,
        ShortcutAction::VolumeDown => fb::ShortcutActionKind::VolumeDown,
        ShortcutAction::VolumeMute => fb::ShortcutActionKind::VolumeMute,
        ShortcutAction::BrightnessUp => fb::ShortcutActionKind::BrightnessUp,
        ShortcutAction::BrightnessDown => fb::ShortcutActionKind::BrightnessDown,
        ShortcutAction::NextKeyboardLayout => fb::ShortcutActionKind::NextKeyboardLayout,
        ShortcutAction::PreviousKeyboardLayout => fb::ShortcutActionKind::PreviousKeyboardLayout,
        ShortcutAction::OpenSettings => fb::ShortcutActionKind::OpenSettings,
        ShortcutAction::FocusLeft => fb::ShortcutActionKind::FocusLeft,
        ShortcutAction::FocusRight => fb::ShortcutActionKind::FocusRight,
        ShortcutAction::FocusUp => fb::ShortcutActionKind::FocusUp,
        ShortcutAction::FocusDown => fb::ShortcutActionKind::FocusDown,
        ShortcutAction::FocusNextMonitor => fb::ShortcutActionKind::FocusNextMonitor,
        ShortcutAction::FocusPreviousMonitor => fb::ShortcutActionKind::FocusPreviousMonitor,
        ShortcutAction::SwapLeft => fb::ShortcutActionKind::SwapLeft,
        ShortcutAction::SwapRight => fb::ShortcutActionKind::SwapRight,
        ShortcutAction::SwapUp => fb::ShortcutActionKind::SwapUp,
        ShortcutAction::SwapDown => fb::ShortcutActionKind::SwapDown,
        ShortcutAction::PreviousWorkspace => fb::ShortcutActionKind::PreviousWorkspace,
        ShortcutAction::NextWorkspace => fb::ShortcutActionKind::NextWorkspace,
        ShortcutAction::MoveToPreviousWorkspace => fb::ShortcutActionKind::MoveToPreviousWorkspace,
        ShortcutAction::MoveToNextWorkspace => fb::ShortcutActionKind::MoveToNextWorkspace,
        ShortcutAction::SwitchWorkspace1 => fb::ShortcutActionKind::SwitchWorkspace1,
        ShortcutAction::SwitchWorkspace2 => fb::ShortcutActionKind::SwitchWorkspace2,
        ShortcutAction::SwitchWorkspace3 => fb::ShortcutActionKind::SwitchWorkspace3,
        ShortcutAction::SwitchWorkspace4 => fb::ShortcutActionKind::SwitchWorkspace4,
        ShortcutAction::SwitchWorkspace5 => fb::ShortcutActionKind::SwitchWorkspace5,
        ShortcutAction::SwitchWorkspace6 => fb::ShortcutActionKind::SwitchWorkspace6,
        ShortcutAction::SwitchWorkspace7 => fb::ShortcutActionKind::SwitchWorkspace7,
        ShortcutAction::SwitchWorkspace8 => fb::ShortcutActionKind::SwitchWorkspace8,
        ShortcutAction::SwitchWorkspace9 => fb::ShortcutActionKind::SwitchWorkspace9,
        ShortcutAction::MoveToWorkspace1 => fb::ShortcutActionKind::MoveToWorkspace1,
        ShortcutAction::MoveToWorkspace2 => fb::ShortcutActionKind::MoveToWorkspace2,
        ShortcutAction::MoveToWorkspace3 => fb::ShortcutActionKind::MoveToWorkspace3,
        ShortcutAction::MoveToWorkspace4 => fb::ShortcutActionKind::MoveToWorkspace4,
        ShortcutAction::MoveToWorkspace5 => fb::ShortcutActionKind::MoveToWorkspace5,
        ShortcutAction::MoveToWorkspace6 => fb::ShortcutActionKind::MoveToWorkspace6,
        ShortcutAction::MoveToWorkspace7 => fb::ShortcutActionKind::MoveToWorkspace7,
        ShortcutAction::MoveToWorkspace8 => fb::ShortcutActionKind::MoveToWorkspace8,
        ShortcutAction::MoveToWorkspace9 => fb::ShortcutActionKind::MoveToWorkspace9,
        ShortcutAction::ScrollLayoutUp => fb::ShortcutActionKind::ScrollLayoutUp,
        ShortcutAction::ScrollLayoutDown => fb::ShortcutActionKind::ScrollLayoutDown,
    }
}

fn shortcut_input_kind_to_wire(kind: ShortcutInputKind) -> fb::ShortcutInputKind {
    match kind {
        ShortcutInputKind::Key => fb::ShortcutInputKind::Key,
        ShortcutInputKind::Gesture => fb::ShortcutInputKind::Gesture,
        ShortcutInputKind::Pointer => fb::ShortcutInputKind::Pointer,
    }
}

fn shortcut_input_category_to_wire(category: ShortcutInputCategory) -> fb::ShortcutInputCategory {
    match category {
        ShortcutInputCategory::Modifier => fb::ShortcutInputCategory::Modifier,
        ShortcutInputCategory::Navigation => fb::ShortcutInputCategory::Navigation,
        ShortcutInputCategory::Editing => fb::ShortcutInputCategory::Editing,
        ShortcutInputCategory::Punctuation => fb::ShortcutInputCategory::Punctuation,
        ShortcutInputCategory::Function => fb::ShortcutInputCategory::Function,
        ShortcutInputCategory::Media => fb::ShortcutInputCategory::Media,
        ShortcutInputCategory::Hardware => fb::ShortcutInputCategory::Hardware,
        ShortcutInputCategory::Special => fb::ShortcutInputCategory::Special,
        ShortcutInputCategory::Gesture => fb::ShortcutInputCategory::Gesture,
        ShortcutInputCategory::Pointer => fb::ShortcutInputCategory::Pointer,
    }
}

fn encode_notification_event(
    builder: &mut FlatBufferBuilder<'_>,
    sequence: u64,
    event: &NotificationEvent,
) -> Result<(), WireError> {
    let notification = event
        .notification
        .as_ref()
        .map(|notification| encode_notification(builder, notification));
    let kind = match event.kind {
        NotificationEventKind::Added => fb::DesktopNotificationEventKind::Added,
        NotificationEventKind::Replaced => fb::DesktopNotificationEventKind::Replaced,
        NotificationEventKind::Closed => fb::DesktopNotificationEventKind::Closed,
    };
    let event = fb::DesktopNotificationEvent::create(
        builder,
        &fb::DesktopNotificationEventArgs {
            kind,
            notification,
            notification_id: event.notification_id,
            close_reason: event.close_reason,
        },
    );
    let envelope = fb::Envelope::create(
        builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence,
            request_id: 0,
            payload_type: fb::Payload::DesktopNotificationEvent,
            payload: Some(event.as_union_value()),
        },
    );
    fb::finish_envelope_buffer(builder, envelope);
    validate_finished_message(builder)
}

fn encode_xembed_tray_event(
    builder: &mut FlatBufferBuilder<'_>,
    sequence: u64,
    event: &XEmbedTrayEvent,
) -> Result<(), WireError> {
    let icon = event.icon.as_ref().map(|source| {
        let title = builder.create_string(&source.title);
        let rgba = builder.create_vector(&source.rgba);
        fb::XEmbedTrayIcon::create(
            builder,
            &fb::XEmbedTrayIconArgs {
                window_id: source.window_id,
                title: Some(title),
                width: source.width,
                height: source.height,
                rgba: Some(rgba),
            },
        )
    });
    let kind = match event.kind {
        XEmbedTrayEventKind::Added => fb::XEmbedTrayEventKind::Added,
        XEmbedTrayEventKind::Updated => fb::XEmbedTrayEventKind::Updated,
        XEmbedTrayEventKind::Removed => fb::XEmbedTrayEventKind::Removed,
    };
    let event = fb::XEmbedTrayEvent::create(
        builder,
        &fb::XEmbedTrayEventArgs {
            kind,
            window_id: event.window_id,
            icon,
        },
    );
    let envelope = fb::Envelope::create(
        builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence,
            request_id: 0,
            payload_type: fb::Payload::XEmbedTrayEvent,
            payload: Some(event.as_union_value()),
        },
    );
    fb::finish_envelope_buffer(builder, envelope);
    validate_finished_message(builder)
}

fn encode_notification<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    notification: &Notification,
) -> WIPOffset<fb::DesktopNotification<'a>> {
    let mut action_offsets = Vec::with_capacity(notification.actions.len());
    for action in &notification.actions {
        let key = builder.create_string(&action.key);
        let label = builder.create_string(&action.label);
        action_offsets.push(fb::DesktopNotificationAction::create(
            builder,
            &fb::DesktopNotificationActionArgs {
                key: Some(key),
                label: Some(label),
            },
        ));
    }
    let actions = builder.create_vector(&action_offsets);
    let image_data = notification.image_data.as_ref().map(|image| {
        let data = builder.create_vector(&image.data);
        fb::DesktopNotificationImageData::create(
            builder,
            &fb::DesktopNotificationImageDataArgs {
                width: image.width,
                height: image.height,
                row_stride: image.row_stride,
                has_alpha: image.has_alpha,
                bits_per_sample: image.bits_per_sample,
                channels: image.channels,
                data: Some(data),
            },
        )
    });
    let sender = builder.create_string(&notification.sender);
    let app_name = builder.create_string(&notification.app_name);
    let app_icon = builder.create_string(&notification.app_icon);
    let summary = builder.create_string(&notification.summary);
    let body = builder.create_string(&notification.body);
    let category = builder.create_string(&notification.category);
    let desktop_entry = builder.create_string(&notification.desktop_entry);
    let image_path = builder.create_string(&notification.image_path);
    let sound_name = builder.create_string(&notification.sound_name);
    let sound_file = builder.create_string(&notification.sound_file);
    let group_key = builder.create_string(&notification.group_key);
    let message_offsets = notification
        .messages
        .iter()
        .map(|message| {
            let sender = builder.create_string(&message.sender);
            let text = builder.create_string(&message.text);
            fb::DesktopNotificationMessage::create(
                builder,
                &fb::DesktopNotificationMessageArgs {
                    sender: Some(sender),
                    text: Some(text),
                },
            )
        })
        .collect::<Vec<_>>();
    let messages = builder.create_vector(&message_offsets);
    let urgency = match notification.urgency {
        NotificationUrgency::Low => fb::DesktopNotificationUrgency::Low,
        NotificationUrgency::Normal => fb::DesktopNotificationUrgency::Normal,
        NotificationUrgency::Critical => fb::DesktopNotificationUrgency::Critical,
    };
    fb::DesktopNotification::create(
        builder,
        &fb::DesktopNotificationArgs {
            id: notification.id,
            sender: Some(sender),
            app_name: Some(app_name),
            app_icon: Some(app_icon),
            summary: Some(summary),
            body: Some(body),
            actions: Some(actions),
            urgency,
            category: Some(category),
            desktop_entry: Some(desktop_entry),
            image_path: Some(image_path),
            image_data,
            resident: notification.resident,
            transient: notification.transient,
            suppress_sound: notification.suppress_sound,
            action_icons: notification.action_icons,
            sound_name: Some(sound_name),
            sound_file: Some(sound_file),
            x: notification.x,
            y: notification.y,
            has_position: notification.has_position,
            progress: notification.progress,
            has_progress: notification.has_progress,
            expire_timeout_ms: notification.expire_timeout_ms,
            alert: notification.alert,
            group_key: Some(group_key),
            group_summary: notification.group_summary,
            time_ms: notification.time_ms,
            messages: Some(messages),
            clearable: notification.clearable,
        },
    )
}

/// The reservations besides the system bar's, each on the outputs of it that
/// are live; none without any.
fn encode_work_area_reservations<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    snapshot: &TopologySnapshot,
    work_area: &WorkAreaOptions,
) -> Option<
    WIPOffset<flatbuffers::Vector<'a, flatbuffers::ForwardsUOffset<fb::WorkAreaReservation<'a>>>>,
> {
    let mut reservations = Vec::new();
    for reservation in &work_area.reservations {
        let monitor_ids = snapshot
            .outputs
            .iter()
            .filter(|output| reservation.outputs.contains(&output.name))
            .filter_map(|output| monitor_id(output.id))
            .collect::<Vec<_>>();
        if monitor_ids.is_empty() {
            continue;
        }
        let side = match reservation.side {
            SystemBarSide::Left => fb::SystemBarSide::Left,
            SystemBarSide::Right => fb::SystemBarSide::Right,
            SystemBarSide::Top => fb::SystemBarSide::Top,
            SystemBarSide::Bottom => fb::SystemBarSide::Bottom,
            SystemBarSide::Hidden => continue,
        };
        let monitor_ids = builder.create_vector(&monitor_ids);
        reservations.push(fb::WorkAreaReservation::create(
            builder,
            &fb::WorkAreaReservationArgs {
                side,
                thickness: reservation.thickness,
                monitor_ids: Some(monitor_ids),
            },
        ));
    }
    (!reservations.is_empty()).then(|| builder.create_vector(&reservations))
}

pub(super) fn encode_display_layout(
    builder: &mut FlatBufferBuilder<'_>,
    sequence: u64,
    request_id: u64,
    snapshot: &TopologySnapshot,
    atlas: &AtlasPlan,
    work_area: &WorkAreaOptions,
    active_workspaces: &BTreeMap<i64, u8>,
) -> Result<(), WireError> {
    let mut ordered = snapshot.outputs.iter().collect::<Vec<_>>();
    ordered.sort_by(|left, right| {
        (left.position.x, left.position.y, left.name.as_str()).cmp(&(
            right.position.x,
            right.position.y,
            right.name.as_str(),
        ))
    });

    let mut outputs = Vec::with_capacity(ordered.len());
    for output in ordered {
        let planned = atlas
            .outputs
            .iter()
            .find(|planned| planned.id == output.id)
            .ok_or(WireError::Topology("output is absent from atlas"))?;
        let name = builder.create_string(&output.name);
        let logical = fb::WireRect::new(
            planned.logical_rect.x - atlas.logical_origin.0,
            planned.logical_rect.y - atlas.logical_origin.1,
            planned.logical_rect.width,
            planned.logical_rect.height,
        );
        let pixels = fb::WireSize::new(
            f64::from(planned.pixel_size.width),
            f64::from(planned.pixel_size.height),
        );
        let source = fb::WireRect::new(
            f64::from(planned.source_rect.x),
            f64::from(planned.source_rect.y),
            f64::from(planned.source_rect.width),
            f64::from(planned.source_rect.height),
        );
        let monitor_id =
            monitor_id(output.id).ok_or(WireError::Topology("monitor id exceeds i64"))?;
        outputs.push(fb::DisplayOutput::create(
            builder,
            &fb::DisplayOutputArgs {
                monitor_id,
                name: Some(name),
                logical_rect: Some(&logical),
                pixel_size: Some(&pixels),
                source_rect: Some(&source),
                scale: f64::from(output.scale_120) / f64::from(SCALE_BASE),
                refresh_rate: f64::from(output.refresh_millihz) / 1_000.0,
                active_workspace: u32::from(
                    active_workspaces.get(&monitor_id).copied().unwrap_or(1),
                ),
                transform: output.transform as u32,
            },
        ));
    }

    let outputs = builder.create_vector(&outputs);
    let origin = fb::WirePoint::new(atlas.logical_origin.0, atlas.logical_origin.1);
    let logical_size = fb::WireSize::new(atlas.logical_size.0, atlas.logical_size.1);
    let pixel_size = fb::WireSize::new(
        f64::from(atlas.pixel_size.width),
        f64::from(atlas.pixel_size.height),
    );
    let ticker = snapshot.ticker.and_then(monitor_id).unwrap_or(-1);
    let (system_bar_monitor_ids, system_bar_side, system_bar_thickness) =
        resolve_system_bar(snapshot, &work_area.system_bar, ticker);
    let system_bar_monitor_id = if system_bar_monitor_ids.contains(&ticker) {
        ticker
    } else {
        system_bar_monitor_ids.first().copied().unwrap_or(-1)
    };
    let system_bar_monitor_ids = builder.create_vector(&system_bar_monitor_ids);
    let work_area_reservations = encode_work_area_reservations(builder, snapshot, work_area);
    let maximize_padding = if work_area.maximize_padding.is_finite() {
        work_area.maximize_padding.max(0.0)
    } else {
        0.0
    };
    let layout = fb::DisplayLayout::create(
        builder,
        &fb::DisplayLayoutArgs {
            epoch: snapshot.epoch,
            global_origin: Some(&origin),
            logical_size: Some(&logical_size),
            pixel_size: Some(&pixel_size),
            engine_scale: f64::from(atlas.engine_scale_120) / f64::from(SCALE_BASE),
            ticker_monitor_id: ticker,
            system_bar_monitor_id,
            system_bar_side,
            system_bar_thickness,
            maximize_padding,
            system_bar_monitor_ids: Some(system_bar_monitor_ids),
            work_area_reservations,
            outputs: Some(outputs),
        },
    );
    let response = fb::WindowResponse::create(
        builder,
        &fb::WindowResponseArgs {
            kind: fb::WindowResponseKind::DisplayLayout,
            success: true,
            display_layout: Some(layout),
            ..Default::default()
        },
    );
    finish_response(builder, sequence, request_id, response)
}

fn finish_response<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    sequence: u64,
    request_id: u64,
    response: WIPOffset<fb::WindowResponse<'a>>,
) -> Result<(), WireError> {
    let envelope = fb::Envelope::create(
        builder,
        &fb::EnvelopeArgs {
            protocol_version: PROTOCOL_VERSION,
            sequence,
            request_id,
            payload_type: fb::Payload::WindowResponse,
            payload: Some(response.as_union_value()),
        },
    );
    fb::finish_envelope_buffer(builder, envelope);
    validate_finished_message(builder)
}
