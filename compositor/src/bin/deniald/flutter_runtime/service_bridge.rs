//! Typed shell service commands and outbound platform messages.

use super::*;

impl FlutterRuntime {
    pub fn send_platform_brightness(
        &mut self,
        brightness: denial_core::portal_protocol::DesktopThemeBrightness,
    ) -> Result<(), Box<dyn Error>> {
        let message = serde_json::to_vec(&serde_json::json!({
            "textScaleFactor": 1.0,
            "alwaysUse24HourFormat": false,
            "platformBrightness": brightness.flutter_name(),
        }))?;
        self.host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine()
            .send_platform_message(FLUTTER_SETTINGS_CHANNEL, &message)?;
        Ok(())
    }

    pub fn take_input_layout_update(&mut self) -> Option<wire::InputLayoutSnapshot> {
        self.wire.take_input_layout_update()
    }

    pub fn recycle_input_layout(&mut self, layout: wire::InputLayoutSnapshot) {
        self.wire.recycle_input_layout(layout);
    }

    pub fn drain_window_commands(&mut self) -> impl Iterator<Item = wire::WindowCommand> + '_ {
        self.wire.drain_window_commands()
    }

    pub fn drain_keyboard_commands(&mut self) -> impl Iterator<Item = wire::KeyboardCommand> + '_ {
        self.wire.drain_keyboard_commands()
    }

    pub fn take_text_prediction_request(&mut self) -> Option<wire::TextPredictionRequest> {
        self.wire.take_text_prediction_request()
    }

    pub fn send_text_prediction(
        &mut self,
        prediction: &wire::TextPrediction,
    ) -> Result<(), Box<dyn Error>> {
        let engine = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine();
        let update = self.wire.encode_text_prediction(prediction)?;
        engine.send_platform_message(wire::TO_FLUTTER_CHANNEL, update)?;
        Ok(())
    }

    pub fn take_text_input_state(&mut self) -> Option<(u64, TextInputSnapshot)> {
        self.text_input
            .take_state_change()
            .map(|snapshot| (self.generation, snapshot))
    }

    pub fn dispatch_input_method_to_flutter(
        &mut self,
        generation: u64,
        client_id: i64,
        transaction: &InputMethodTransaction,
    ) -> Result<bool, Box<dyn Error>> {
        if generation != self.generation {
            return Ok(false);
        }
        let engine = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine();
        let messages = self.text_input.apply_input_method(client_id, transaction);
        let delivered = !messages.is_empty();
        for message in messages {
            engine.send_platform_message(text_input::CHANNEL, message)?;
        }
        Ok(delivered)
    }

    pub fn flutter_copy_selection(&self) -> Option<String> {
        self.text_input.selected_text()
    }

    pub fn flutter_cut_selection(&mut self) -> Result<Option<String>, Box<dyn Error>> {
        let engine = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine();
        let (selected, messages) = self.text_input.cut_selected();
        for message in messages {
            engine.send_platform_message(text_input::CHANNEL, message)?;
        }
        Ok(selected)
    }

    pub fn flutter_paste_text(&mut self, text: &str) -> Result<bool, Box<dyn Error>> {
        let engine = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine();
        let messages = self.text_input.paste_text(text);
        let delivered = !messages.is_empty();
        for message in messages {
            engine.send_platform_message(text_input::CHANNEL, message)?;
        }
        Ok(delivered)
    }

    pub fn flutter_select_all(&mut self) -> Result<bool, Box<dyn Error>> {
        let engine = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine();
        let messages = self.text_input.select_all();
        let delivered = !messages.is_empty();
        for message in messages {
            engine.send_platform_message(text_input::CHANNEL, message)?;
        }
        Ok(delivered)
    }

    pub fn drain_notification_commands(
        &mut self,
    ) -> impl Iterator<Item = wire::NotificationCommand> + '_ {
        self.wire.drain_notification_commands()
    }

    pub fn drain_xembed_tray_commands(
        &mut self,
    ) -> impl Iterator<Item = crate::xembed_tray_protocol::XEmbedTrayCommand> + '_ {
        self.wire.drain_xembed_tray_commands()
    }

    pub fn drain_settings_commands(&mut self) -> impl Iterator<Item = wire::SettingsCommand> + '_ {
        self.wire.drain_settings_commands()
    }

    pub fn drain_widget_commands(&mut self) -> impl Iterator<Item = wire::WidgetCommand> + '_ {
        self.wire.drain_widget_commands()
    }

    pub fn send_widget_event(&mut self, event: &wire::WidgetEvent) -> Result<(), Box<dyn Error>> {
        let engine = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine();
        let encoded = self.wire.encode_widget_event(event)?;
        engine.send_platform_message(wire::TO_FLUTTER_CHANNEL, encoded)?;
        Ok(())
    }

    pub fn take_plugin_actions(&mut self) -> Option<crate::plugin_actions::ActionCatalog> {
        self.wire.take_plugin_actions()
    }

    pub fn take_settings_pages(&mut self) -> Option<Vec<serde_json::Value>> {
        self.wire.take_settings_pages()
    }

    pub fn take_window_rules(&mut self) -> Option<Vec<crate::wayland_frontend::WindowRule>> {
        self.wire.take_window_rules()
    }

    pub fn send_plugin_action(
        &mut self,
        generation: u64,
        id: &str,
        monitor: Option<i64>,
    ) -> Result<(), Box<dyn Error>> {
        let response = self.wire.encode_plugin_action(generation, id, monitor)?;
        self.host
            .as_ref()
            .expect("active runtime")
            .engine()
            .send_platform_message(wire::TO_FLUTTER_CHANNEL, response)?;
        self.note_shell_hint_monitor(monitor);
        Ok(())
    }

    pub fn take_theme_accent(&mut self) -> Option<u32> {
        self.wire.take_theme_accent()
    }

    pub fn take_work_area_update(&mut self) -> Option<crate::options::WorkAreaOptions> {
        self.wire.take_work_area_update()
    }

    pub fn take_logout_requested(&mut self) -> bool {
        self.system_commands.take_logout_requested()
    }

    pub fn take_restart_requested(&mut self) -> bool {
        self.system_commands.take_restart_requested()
    }

    pub fn take_application_launch(&mut self) -> Option<system_command::PendingApplicationLaunch> {
        self.system_commands.take_application_launch()
    }

    pub fn start_application(
        &mut self,
        launch: system_command::PendingApplicationLaunch,
        activation_token: Option<&str>,
    ) -> Result<(), system_command::DispatchError> {
        self.system_commands
            .start_application(launch, activation_token)
    }

    /// Tells the shell which of its launches ended before their window came.
    pub fn send_launch_ends(&self) -> Result<(), Box<dyn Error>> {
        while let Some(end) = self.system_commands.take_launch_end() {
            self.host()
                .engine()
                .send_platform_message(system_command::LAUNCH_END_CHANNEL, &end.packet())?;
        }
        Ok(())
    }

    /// Starts the camera for the lock screen; `report` hears how it went.
    pub(crate) fn start_lock_camera(
        &self,
        app: String,
        report: crate::lock_camera::StartReport,
    ) -> Result<(), system_command::DispatchError> {
        self.system_commands.start_lock_camera(app, report)
    }

    pub fn start_startup_application(
        &self,
        arguments: Vec<String>,
        desktop_file_id: &'static str,
    ) -> std::io::Result<()> {
        self.system_commands
            .start_startup_application(arguments, desktop_file_id)
    }

    pub fn start_shortcut_application(
        &mut self,
        arguments: Vec<String>,
        shell: bool,
        desktop_file_id: Option<&str>,
        activation_token: Option<&str>,
    ) -> Result<(), system_command::DispatchError> {
        self.system_commands.start_shortcut_application(
            arguments,
            shell,
            desktop_file_id,
            activation_token,
        )
    }

    pub fn take_screenshot_requested(&mut self) -> Option<system_command::ScreenshotRequest> {
        self.system_commands.take_screenshot_requested()
    }

    pub fn take_screenshot_cancelled(&mut self) -> Option<std::num::NonZeroU64> {
        self.system_commands.take_screenshot_cancelled()
    }

    pub fn take_idle_policy(&mut self) -> Option<idle_policy::IdlePolicyConfiguration> {
        self.pending_idle_policy.take()
    }

    pub fn take_display_power_request(&mut self) -> Option<idle_policy::DisplayPowerRequest> {
        self.pending_display_power.take()
    }

    pub fn take_ambient_display_ready(&mut self) -> bool {
        std::mem::take(&mut self.pending_ambient_display_ready)
    }

    /// The shell's backdrop sample requests changed since the last call, or
    /// a sample the last frames of a motion went past is due.
    pub fn take_backdrop_sample_redraw(&mut self, now: Instant) -> bool {
        let changed = std::mem::take(&mut self.pending_backdrop_redraw);
        let catch_up = self.backdrop_sampling && self.handler.take_backdrop_sample_catch_up(now);
        changed || catch_up
    }

    /// When a still screen wants a frame for a backdrop sample.
    pub(super) fn backdrop_sample_catch_up_at(&self) -> Option<Instant> {
        self.backdrop_sampling
            .then(|| self.handler.backdrop_sample_catch_up_at())
            .flatten()
    }

    /// Sends the backdrop samples Stagecraft took since the last call.
    pub fn forward_backdrop_samples(&mut self) -> Result<(), Box<dyn Error>> {
        if !self.backdrop_sampling {
            return Ok(());
        }
        let samples = self.handler.take_backdrop_samples();
        if samples.is_empty() {
            return Ok(());
        }
        let packet = crate::backdrop_sample::encode_samples(&samples);
        self.host()
            .engine()
            .send_platform_message(crate::backdrop_sample::STATE_CHANNEL, &packet)?;
        Ok(())
    }

    pub fn take_ambient_display_redraw(&mut self) -> bool {
        std::mem::take(&mut self.pending_ambient_display_redraw)
    }

    /// The shell said READY or REDRAW and the always-on display has not read
    /// it yet.
    pub fn ambient_display_message_pending(&self) -> bool {
        self.pending_ambient_display_ready || self.pending_ambient_display_redraw
    }

    pub fn send_ambient_display(&mut self, command: u8) -> Result<(), Box<dyn Error>> {
        self.host()
            .engine()
            .send_platform_message(ambient_display::CHANNEL, &[command])?;
        Ok(())
    }

    /// Asks the shell for its power menu, as a held power button does.
    pub fn send_power_menu(&mut self) -> Result<(), Box<dyn Error>> {
        self.host().engine().send_platform_message(
            idle_policy::DISPLAY_POWER_CHANNEL,
            &[idle_policy::DISPLAY_POWER_MENU],
        )?;
        Ok(())
    }

    /// Tells the shell the session is ending: it covers every output with a
    /// black screen and a spinner while the apps quit.
    pub fn send_session_ending(&mut self) -> Result<(), Box<dyn Error>> {
        self.host().engine().send_platform_message(
            idle_policy::DISPLAY_POWER_CHANNEL,
            &[idle_policy::DISPLAY_POWER_SESSION_ENDING],
        )?;
        Ok(())
    }

    pub fn take_user_verification_records(&mut self) -> VecDeque<Vec<u8>> {
        std::mem::take(&mut self.pending_user_verification)
    }

    pub fn send_user_verification(&mut self, record: &[u8]) -> Result<(), Box<dyn Error>> {
        self.host()
            .engine()
            .send_platform_message(crate::user_verify::CHANNEL, record)?;
        Ok(())
    }

    pub fn take_mouse_cursor_request(&mut self) -> Option<&'static str> {
        self.mouse_cursor.take_request()
    }

    pub fn send_window_action(
        &mut self,
        window_id: u64,
        action: wire::WindowAction,
    ) -> Result<(), Box<dyn Error>> {
        let engine = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine();
        let event = self.wire.encode_window_action(window_id, action)?;
        engine.send_platform_message(wire::TO_FLUTTER_CHANNEL, event)?;
        Ok(())
    }

    pub fn send_window_activated(&mut self, window_id: u64) -> Result<(), Box<dyn Error>> {
        let engine = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine();
        let event = self.wire.encode_window_activated(window_id)?;
        engine.send_platform_message(wire::TO_FLUTTER_CHANNEL, event)?;
        Ok(())
    }

    pub fn send_window_place_result(
        &mut self,
        result: wire::WindowPlaceResult,
    ) -> Result<(), Box<dyn Error>> {
        let engine = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine();
        let response = self.wire.encode_window_place_result(result)?;
        engine.send_platform_message(wire::TO_FLUTTER_CHANNEL, response)?;
        Ok(())
    }

    pub fn send_window_placement(
        &mut self,
        placement: wire::WindowPlacement,
    ) -> Result<(), Box<dyn Error>> {
        let event = self.wire.encode_window_placement(placement)?;
        self.host()
            .engine()
            .send_platform_message(wire::TO_FLUTTER_CHANNEL, &event)?;
        Ok(())
    }

    pub fn send_shell_action(
        &mut self,
        action: wire::ShellAction,
        monitor_id: Option<i64>,
        workspace_id: Option<u8>,
    ) -> Result<(), Box<dyn Error>> {
        let engine = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine();
        if action == wire::ShellAction::WorkspaceChanged {
            let monitor_id = monitor_id.ok_or("workspace action has no monitor")?;
            let workspace_id = workspace_id.ok_or("workspace action has no workspace")?;
            let layout = self
                .wire
                .update_active_workspace(monitor_id, workspace_id)?;
            engine.send_platform_message(wire::TO_FLUTTER_CHANNEL, layout)?;
        }
        let event = self
            .wire
            .encode_shell_action(action, monitor_id, workspace_id)?;
        engine.send_platform_message(wire::TO_FLUTTER_CHANNEL, event)?;
        self.note_shell_hint_monitor(monitor_id);
        Ok(())
    }

    pub fn set_active_workspaces(
        &mut self,
        workspaces: impl IntoIterator<Item = (i64, u8)>,
    ) -> Result<(), Box<dyn Error>> {
        self.wire.set_active_workspaces(workspaces)?;
        Ok(())
    }

    pub fn register_screenshot_texture(
        &mut self,
        dmabuf: Dmabuf,
        revision: u64,
    ) -> Result<i64, Box<dyn Error>> {
        if self.screenshot_texture_id.is_some() {
            return Err("a screenshot texture is already registered".into());
        }
        let texture_id = (1..=i64::MAX)
            .rev()
            .find(|texture_id| !self.registered_external_textures.contains(texture_id))
            .ok_or("Flutter external texture identifiers are exhausted")?;
        self.host().engine().register_external_texture(texture_id)?;
        self.registered_external_textures.insert(texture_id);
        self.changed_texture_scratch.clear();
        self.handler.set_external_texture_sources(
            [ExternalTextureFrame::from_owned_dmabuf(
                texture_id, dmabuf, revision,
            )],
            &mut self.changed_texture_scratch,
        );
        self.stage_changed_textures();
        self.screenshot_texture_id = Some(texture_id);
        Ok(texture_id)
    }

    pub fn unregister_screenshot_texture(&mut self, texture_id: i64) -> Result<(), Box<dyn Error>> {
        if self.screenshot_texture_id != Some(texture_id) {
            return Err("screenshot texture identity does not match the active texture".into());
        }
        self.unregister_external_texture(texture_id)?;
        self.pending_frame_texture_ids
            .retain(|pending| *pending != texture_id);
        self.registered_external_textures.remove(&texture_id);
        self.screenshot_texture_id = None;
        Ok(())
    }

    pub fn send_screenshot_action(
        &mut self,
        action: wire::ShellAction,
        request_id: u64,
        texture_id: Option<i64>,
    ) -> Result<(), Box<dyn Error>> {
        let engine = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine();
        let event = self
            .wire
            .encode_screenshot_action(action, request_id, texture_id)?;
        engine.send_platform_message(wire::TO_FLUTTER_CHANNEL, event)?;
        Ok(())
    }

    pub fn send_cursor_position(&mut self, x: f64, y: f64) -> Result<(), Box<dyn Error>> {
        let engine = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine();
        let update = self.wire.encode_cursor_position(x, y)?;
        engine.send_platform_message(wire::TO_FLUTTER_CHANNEL, update)?;
        Ok(())
    }

    pub fn publish_text_input_state(
        &mut self,
        state: crate::wayland_frontend::SoftwareKeyboardState,
    ) -> Result<(), Box<dyn Error>> {
        if self.published_text_input_state.as_ref() == Some(&state) {
            return Ok(());
        }
        let engine = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine();
        let update = self.wire.encode_text_input_state(&state)?;
        engine.send_platform_message(wire::TO_FLUTTER_CHANNEL, update)?;
        self.published_text_input_state = Some(state);
        Ok(())
    }

    pub fn send_notification_event(
        &mut self,
        event: &crate::notification_server::NotificationEvent,
    ) -> Result<(), Box<dyn Error>> {
        let engine = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine();
        let update = self.wire.encode_notification_event(event)?;
        engine.send_platform_message(wire::TO_FLUTTER_CHANNEL, update)?;
        Ok(())
    }

    pub fn send_xembed_tray_event(
        &mut self,
        event: &crate::xembed_tray_protocol::XEmbedTrayEvent,
    ) -> Result<(), Box<dyn Error>> {
        let engine = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine();
        let update = self.wire.encode_xembed_tray_event(event)?;
        engine.send_platform_message(wire::TO_FLUTTER_CHANNEL, update)?;
        Ok(())
    }

    pub fn send_settings_document_response(
        &mut self,
        request_id: u64,
        revision: u64,
        document: Option<&str>,
        error: Option<&str>,
    ) -> Result<(), Box<dyn Error>> {
        let engine = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine();
        let response = self
            .wire
            .encode_settings_document_response(request_id, revision, document, error)?;
        engine.send_platform_message(wire::TO_FLUTTER_CHANNEL, response)?;
        Ok(())
    }

    pub fn send_input_device_capabilities_response(
        &mut self,
        request_id: u64,
        revision: u64,
        devices: wire::InputDeviceSettings<'_>,
        error: Option<&str>,
    ) -> Result<(), Box<dyn Error>> {
        let engine = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine();
        let response = self
            .wire
            .encode_input_device_capabilities_response(request_id, revision, devices, error)?;
        engine.send_platform_message(wire::TO_FLUTTER_CHANNEL, response)?;
        Ok(())
    }

    pub fn send_keyboard_settings_response(
        &mut self,
        request_id: u64,
        revision: u64,
        keyboard: &crate::settings::KeyboardSettings,
        display_names: &[String],
        active_layout: usize,
        error: Option<&str>,
    ) -> Result<(), Box<dyn Error>> {
        let engine = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine();
        let response = self.wire.encode_keyboard_settings_response(
            request_id,
            revision,
            keyboard,
            display_names,
            active_layout,
            error,
        )?;
        engine.send_platform_message(wire::TO_FLUTTER_CHANNEL, response)?;
        Ok(())
    }

    pub fn send_shortcut_configuration_response(
        &mut self,
        request_id: u64,
        revision: u64,
        shortcuts: &[crate::native_shortcut::ShortcutBinding],
        supported_inputs: &[crate::native_shortcut::ShortcutInputDefinition],
        plugin_actions: &crate::plugin_actions::ActionCatalog,
        error: Option<&str>,
    ) -> Result<(), Box<dyn Error>> {
        let engine = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine();
        let response = self.wire.encode_shortcut_configuration_response(
            request_id,
            revision,
            shortcuts,
            supported_inputs,
            plugin_actions,
            error,
        )?;
        engine.send_platform_message(wire::TO_FLUTTER_CHANNEL, response)?;
        Ok(())
    }

    pub fn send_shortcut_validation_response(
        &mut self,
        request_id: u64,
        revision: u64,
        validation: &crate::native_shortcut::ShortcutValidation,
    ) -> Result<(), Box<dyn Error>> {
        let engine = self
            .host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine();
        let response = self
            .wire
            .encode_shortcut_validation_response(request_id, revision, validation)?;
        engine.send_platform_message(wire::TO_FLUTTER_CHANNEL, response)?;
        Ok(())
    }

    pub fn send_system_control_event(
        &mut self,
        event: &crate::system_controls::SystemControlEvent,
    ) -> Result<(), Box<dyn Error>> {
        match event {
            crate::system_controls::SystemControlEvent::AudioLevel {
                level,
                muted,
                limit_reached,
                request_serial,
                from_key,
                starting_point,
            } => {
                let mut packet = [0u8; 9];
                packet[0] = (level.clamp(0.0, 1.0) * 100.0).round() as u8;
                packet[1..5].copy_from_slice(&request_serial.to_le_bytes());
                packet[5] = u8::from(*muted);
                packet[6] = u8::from(*limit_reached);
                packet[7] = u8::from(*from_key);
                packet[8] = u8::from(*starting_point);
                self.host()
                    .engine()
                    .send_platform_message(AUDIO_STATE_CHANNEL, &packet)?;
            }
            crate::system_controls::SystemControlEvent::CallVolume {
                previous,
                step,
                maximum,
            } => {
                let mut packet = [0u8; 12];
                packet[..4].copy_from_slice(&previous.to_le_bytes());
                packet[4..8].copy_from_slice(&step.to_le_bytes());
                packet[8..].copy_from_slice(&maximum.to_le_bytes());
                self.host()
                    .engine()
                    .send_platform_message(c"denial/call_volume_state", &packet)?;
            }
            crate::system_controls::SystemControlEvent::CallVolumeSnapshot {
                available,
                step,
                maximum,
            } => {
                let mut packet = [0u8; 9];
                packet[0] = u8::from(*available);
                packet[1..5].copy_from_slice(&step.to_le_bytes());
                packet[5..9].copy_from_slice(&maximum.to_le_bytes());
                self.host()
                    .engine()
                    .send_platform_message(c"denial/call_volume_snapshot", &packet)?;
            }
            crate::system_controls::SystemControlEvent::RingVolume {
                ringing,
                previous,
                percent,
            } => {
                let packet = [(*previous).min(100), (*percent).min(100)];
                let channel = match ringing {
                    crate::system_controls::Ringing::Call => c"denial/ring_volume_state",
                    crate::system_controls::Ringing::Alarm => c"denial/alarm_volume_state",
                };
                self.host()
                    .engine()
                    .send_platform_message(channel, &packet)?;
            }
            crate::system_controls::SystemControlEvent::AudioStreams(streams) => {
                let mut packet = Vec::new();
                push_audio_streams(&mut packet, streams)?;
                self.host()
                    .engine()
                    .send_platform_message(AUDIO_STREAMS_STATE_CHANNEL, &packet)?;
            }
            crate::system_controls::SystemControlEvent::AudioDevices(devices) => {
                let mut packet = Vec::new();
                push_audio_devices(&mut packet, devices)?;
                self.host()
                    .engine()
                    .send_platform_message(AUDIO_DEVICES_STATE_CHANNEL, &packet)?;
            }
            // Only the idle policy follows it.
            crate::system_controls::SystemControlEvent::AudioActivity(_) => {}
            crate::system_controls::SystemControlEvent::AudioInputs(inputs) => {
                let mut packet = vec![inputs.level_percent.min(100), u8::from(inputs.muted)];
                push_audio_devices(&mut packet, &inputs.devices)?;
                push_audio_streams(&mut packet, &inputs.streams)?;
                self.host()
                    .engine()
                    .send_platform_message(c"denial/audio_inputs_state", &packet)?;
            }
            crate::system_controls::SystemControlEvent::BrightnessLevel {
                monitor_id,
                level,
                automatic,
            } => {
                let mut packet = [0u8; 10];
                packet[..8].copy_from_slice(&monitor_id.to_le_bytes());
                packet[8] = (level.clamp(0.0, 1.0) * 100.0).round() as u8;
                packet[9] = u8::from(*automatic);
                self.host()
                    .engine()
                    .send_platform_message(BRIGHTNESS_STATE_CHANNEL, &packet)?;
            }
            crate::system_controls::SystemControlEvent::FlashlightState {
                available,
                on,
                level,
            } => {
                let packet = [
                    u8::from(*available),
                    u8::from(*on),
                    (level.clamp(0.0, 1.0) * 100.0).round() as u8,
                ];
                self.host()
                    .engine()
                    .send_platform_message(FLASHLIGHT_STATE_CHANNEL, &packet)?;
            }
        }
        Ok(())
    }

    pub fn drain_activation_token_requests(&mut self) -> impl Iterator<Item = u64> + '_ {
        self.pending_activation_tokens.drain(..)
    }

    /// Answers the shell's activation token request `id`.
    pub fn send_activation_token(&mut self, id: u64, token: &str) -> Result<(), Box<dyn Error>> {
        let mut packet = Vec::with_capacity(8 + token.len());
        packet.extend_from_slice(&id.to_le_bytes());
        packet.extend_from_slice(token.as_bytes());
        self.host
            .as_ref()
            .expect("Flutter runtime is shutting down")
            .engine()
            .send_platform_message(ACTIVATION_TOKEN_STATE_CHANNEL, &packet)?;
        Ok(())
    }

    pub fn drain_audio_requests(
        &mut self,
    ) -> impl Iterator<Item = crate::system_controls::AudioRequest> + '_ {
        self.pending_audio_requests.drain(..)
    }

    pub fn drain_brightness_requests(
        &mut self,
    ) -> impl Iterator<Item = crate::system_controls::BrightnessRequest> + '_ {
        self.pending_brightness_requests.drain(..)
    }

    pub fn drain_flashlight_requests(
        &mut self,
    ) -> impl Iterator<Item = crate::system_controls::FlashlightRequest> + '_ {
        self.pending_flashlight_requests.drain(..)
    }

    pub fn drain_software_dimming_requests(
        &mut self,
    ) -> impl Iterator<Item = crate::gamma_control::SoftwareDimmingRequest> + '_ {
        self.pending_software_dimming_requests.drain(..)
    }

    pub fn send_software_dimming_state(
        &mut self,
        state: crate::gamma_control::SoftwareDimmingState,
    ) -> Result<(), Box<dyn Error>> {
        let monitor_id = i64::try_from(state.output.0)
            .map_err(|_| "software-dimming output id exceeds the platform packet range")?;
        let mut packet = [0u8; 10];
        packet[..8].copy_from_slice(&monitor_id.to_le_bytes());
        packet[8] = (state.level.clamp(0.0, 1.0) * 100.0).round() as u8;
        packet[9] = u8::from(state.supported);
        self.host()
            .engine()
            .send_platform_message(SOFTWARE_DIMMING_STATE_CHANNEL, &packet)?;
        Ok(())
    }

    pub fn drain_ui_development_commands(
        &mut self,
    ) -> impl Iterator<Item = crate::ui_development::UiDevelopmentCommand> + '_ {
        self.pending_ui_development_commands.drain(..)
    }

    pub fn take_vm_service_uri(&mut self) -> Option<String> {
        self.pending_vm_service_uri.take()
    }

    pub fn publish_ui_development_state(&mut self, packet: &[u8]) -> Result<(), Box<dyn Error>> {
        self.host()
            .engine()
            .send_platform_message(crate::ui_development::STATE_CHANNEL, packet)?;
        Ok(())
    }

    pub fn authentication(&self) -> Arc<crate::authentication::AuthenticationController> {
        Arc::clone(&self.authentication)
    }

    pub fn clipboard(&self) -> crate::clipboard::ClipboardManager {
        self.clipboard.clone()
    }

    pub fn publish_clipboard_state(&mut self) -> Result<(), Box<dyn Error>> {
        let revision = self.clipboard.revision();
        if revision == self.published_clipboard_revision {
            return Ok(());
        }
        let packet = self.clipboard.state_packet();
        self.host()
            .engine()
            .send_platform_message(crate::clipboard::STATE_CHANNEL, &packet)?;
        self.published_clipboard_revision = revision;
        Ok(())
    }
}

impl FlutterRuntime {
    pub(crate) fn publish_power_supply_changed(&self) -> Result<(), Box<dyn Error>> {
        self.host()
            .engine()
            .send_platform_message(crate::charge_hold::CHANGED_CHANNEL, &[])?;
        Ok(())
    }

    pub(crate) fn send_shell_drop_event(
        &self,
        channel: &CStr,
        event: &[u8],
    ) -> Result<(), Box<dyn Error>> {
        self.host().engine().send_platform_message(channel, event)?;
        Ok(())
    }

    pub(crate) fn publish_input_deck(
        &self,
        snapshot: &crate::input_deck::Snapshot,
    ) -> Result<(), Box<dyn Error>> {
        self.host().engine().send_platform_message(
            crate::input_deck::STATE_CHANNEL,
            &serde_json::to_vec(snapshot)?,
        )?;
        Ok(())
    }

    pub(crate) fn send_input_method_panel(&mut self, payload: &[u8]) -> Result<(), Box<dyn Error>> {
        self.host()
            .engine()
            .send_platform_message(crate::fcitx_keyboard::STATE_CHANNEL, payload)?;
        Ok(())
    }

    /// Tells the shell which turn the rotation lock keeps back, when it
    /// changed. The shell counts from none.
    pub(crate) fn publish_rotation_offer(&mut self, turns: u8) -> Result<(), Box<dyn Error>> {
        if turns != self.published_rotation_offer {
            self.host()
                .engine()
                .send_platform_message(crate::orientation_sensor::OFFER_CHANNEL, &[turns])?;
            self.published_rotation_offer = turns;
        }
        Ok(())
    }

    pub(crate) fn take_accepted_rotation_offer(&mut self) -> Option<u8> {
        self.accepted_rotation_offer.take()
    }

    pub(crate) fn take_lock_camera_request(&mut self) -> Option<crate::lock_camera::Request> {
        self.lock_camera_request.take()
    }

    /// Tells the shell what became of the lock screen's camera, when it
    /// changed. The shell counts from closed.
    pub(crate) fn publish_lock_camera(&mut self, packet: [u8; 10]) -> Result<(), Box<dyn Error>> {
        if packet != self.published_lock_camera {
            self.host()
                .engine()
                .send_platform_message(crate::lock_camera::STATE_CHANNEL, &packet)?;
            self.published_lock_camera = packet;
        }
        Ok(())
    }

    pub(crate) fn take_stay_awake_request(&mut self) -> Option<bool> {
        self.pending_stay_awake.take()
    }

    /// Tells the shell whether the user's "stay awake" holds, when it
    /// changed. The shell counts from off.
    pub(crate) fn publish_stay_awake(&mut self, holds: bool) -> Result<(), Box<dyn Error>> {
        if holds != self.published_stay_awake {
            self.host()
                .engine()
                .send_platform_message(idle_policy::STAY_AWAKE_CHANNEL, &[u8::from(holds)])?;
            self.published_stay_awake = holds;
        }
        Ok(())
    }

    pub(crate) fn publish_weather(
        &mut self,
        revision: u64,
        snapshot: &crate::weather::WeatherSnapshot,
    ) -> Result<(), Box<dyn Error>> {
        if revision == self.published_weather_revision {
            return Ok(());
        }
        let payload = serde_json::to_vec(snapshot)?;
        self.host()
            .engine()
            .send_platform_message(crate::weather::STATE_CHANNEL, &payload)?;
        self.published_weather_revision = revision;
        Ok(())
    }
}

fn push_audio_count(packet: &mut Vec<u8>, count: usize) -> Result<(), Box<dyn Error>> {
    let count = u32::try_from(count).map_err(|_| "too many audio entries for a packet")?;
    packet.extend_from_slice(&count.to_le_bytes());
    Ok(())
}

fn push_audio_text(packet: &mut Vec<u8>, text: &str) -> Result<(), Box<dyn Error>> {
    let length = u16::try_from(text.len()).map_err(|_| "audio text exceeds the packet limit")?;
    packet.extend_from_slice(&length.to_le_bytes());
    packet.extend_from_slice(text.as_bytes());
    Ok(())
}

fn push_audio_streams(
    packet: &mut Vec<u8>,
    streams: &[crate::system_controls::AudioStreamState],
) -> Result<(), Box<dyn Error>> {
    push_audio_count(packet, streams.len())?;
    for stream in streams {
        packet.extend_from_slice(&stream.id.to_le_bytes());
        packet.extend_from_slice(&stream.device.to_le_bytes());
        packet.push(stream.level_percent.min(100));
        packet.push(u8::from(stream.muted));
        push_audio_text(packet, &stream.name)?;
        push_audio_text(packet, &stream.app_id)?;
    }
    Ok(())
}

fn push_audio_devices(
    packet: &mut Vec<u8>,
    devices: &[crate::system_controls::AudioDeviceState],
) -> Result<(), Box<dyn Error>> {
    push_audio_count(packet, devices.len())?;
    for device in devices {
        packet.extend_from_slice(&device.id.to_le_bytes());
        packet.push(u8::from(device.active));
        packet.push(u8::from(device.available));
        push_audio_text(packet, &device.name)?;
        push_audio_text(packet, &device.description)?;
    }
    Ok(())
}
