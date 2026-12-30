//! Verified Flutter-to-native protocol ingress.

use super::*;

impl WireBridge {
    /// Handles one verified Flutter message and returns an ordered response,
    /// when the payload is a request/reply operation.
    pub fn handle(&mut self, bytes: &[u8]) -> Result<Option<&[u8]>, WireError> {
        if !(MIN_ENVELOPE_BYTES..=MAX_MESSAGE_BYTES).contains(&bytes.len()) {
            return Err(WireError::Size(bytes.len()));
        }
        if !fb::envelope_buffer_has_identifier(bytes) {
            return Err(WireError::Identifier);
        }

        let verifier = flatbuffers::VerifierOptions {
            max_depth: 16,
            max_tables: 16_384,
            max_apparent_size: MAX_MESSAGE_BYTES + 1,
            ignore_missing_null_terminator: false,
        };
        let envelope =
            fb::root_as_envelope_with_opts(&verifier, bytes).map_err(WireError::FlatBuffer)?;
        if envelope.protocol_version() != PROTOCOL_VERSION {
            return Err(WireError::Version(envelope.protocol_version()));
        }
        if envelope.sequence() == 0 {
            return Err(WireError::Sequence);
        }

        match envelope.payload_type() {
            fb::Payload::InputLayout => {
                let layout = envelope
                    .payload_as_input_layout()
                    .ok_or(WireError::Payload)?;
                let mut decoded = std::mem::take(&mut self.input_layout_scratch);
                let mut identities = std::mem::take(&mut self.input_layout_identities_scratch);
                let result = decode_input_layout(layout, &mut decoded, &mut identities);
                self.input_layout_identities_scratch = identities;
                if let Err(error) = result {
                    self.input_layout_scratch = decoded;
                    return Err(error);
                }
                if let Some(displaced) = self.pending_input_layout.replace(decoded) {
                    self.input_layout_scratch = displaced;
                }
                Ok(None)
            }
            fb::Payload::KeyboardCommand => {
                let command = envelope
                    .payload_as_keyboard_command()
                    .ok_or(WireError::Payload)?;
                if self.pending_keyboard_commands.len() >= MAX_PENDING_KEYBOARD_COMMANDS {
                    return Err(WireError::Count);
                }
                let command = decode_keyboard_command(command)?;
                self.pending_keyboard_commands.push_back(command);
                Ok(None)
            }
            fb::Payload::TextPredictionRequest => {
                if envelope.request_id() != 0 {
                    return Err(WireError::RequestId);
                }
                let request = envelope
                    .payload_as_text_prediction_request()
                    .ok_or(WireError::Payload)?;
                self.pending_text_prediction = Some(decode_text_prediction_request(request)?);
                Ok(None)
            }
            fb::Payload::DesktopNotificationCommand => {
                let command = envelope
                    .payload_as_desktop_notification_command()
                    .ok_or(WireError::Payload)?;
                if self.pending_notification_commands.len() >= MAX_PENDING_NOTIFICATION_COMMANDS {
                    return Err(WireError::Count);
                }
                let command = decode_notification_command(command)?;
                self.pending_notification_commands.push_back(command);
                Ok(None)
            }
            fb::Payload::XEmbedTrayCommand => {
                let command = envelope
                    .payload_as_xembed_tray_command()
                    .ok_or(WireError::Payload)?;
                if self.pending_xembed_tray_commands.len() >= MAX_PENDING_XEMBED_TRAY_COMMANDS {
                    return Err(WireError::Count);
                }
                self.pending_xembed_tray_commands
                    .push_back(decode_xembed_tray_command(command)?);
                Ok(None)
            }
            fb::Payload::PluginActionCatalog => {
                if envelope.request_id() != 0 {
                    return Err(WireError::RequestId);
                }
                let catalog = envelope
                    .payload_as_plugin_action_catalog()
                    .ok_or(WireError::Payload)?;
                self.pending_plugin_actions = Some(
                    crate::plugin_actions::ActionCatalog::decode(
                        catalog.generation(),
                        catalog.actions_json().ok_or(WireError::Payload)?,
                    )
                    .map_err(|_| WireError::Payload)?,
                );
                Ok(None)
            }
            fb::Payload::PluginSettingsPages => {
                let json = envelope
                    .payload_as_plugin_settings_pages()
                    .and_then(|pages| pages.pages_json())
                    .ok_or(WireError::Payload)?;
                self.pending_settings_pages =
                    Some(crate::plugin_actions::settings_pages(json).ok_or(WireError::Payload)?);
                Ok(None)
            }
            fb::Payload::PluginWindowRules => {
                let json = envelope
                    .payload_as_plugin_window_rules()
                    .and_then(|rules| rules.rules_json())
                    .ok_or(WireError::Payload)?;
                self.pending_window_rules =
                    Some(serde_json::from_str(json).map_err(|_| WireError::Payload)?);
                Ok(None)
            }
            fb::Payload::ThemeState => {
                if envelope.request_id() != 0 {
                    return Err(WireError::RequestId);
                }
                let theme = envelope
                    .payload_as_theme_state()
                    .ok_or(WireError::Payload)?;
                let accent = theme.accent_srgb();
                if accent & 0xff00_0000 != 0 {
                    return Err(WireError::Payload);
                }
                self.pending_theme_accent = Some(accent);
                Ok(None)
            }
            fb::Payload::SettingsRequest => {
                if envelope.request_id() == 0 {
                    return Err(WireError::RequestId);
                }
                if self.pending_settings_commands.len() >= MAX_PENDING_SETTINGS_COMMANDS {
                    return Err(WireError::Count);
                }
                let request = envelope
                    .payload_as_settings_request()
                    .ok_or(WireError::Payload)?;
                let command = decode_settings_request(envelope.request_id(), request)?;
                self.pending_settings_commands.push_back(command);
                Ok(None)
            }
            fb::Payload::WindowRequest => {
                let request = envelope
                    .payload_as_window_request()
                    .ok_or(WireError::Payload)?;
                self.handle_window_request(envelope.request_id(), request)
            }
            fb::Payload::PetRequest => {
                if envelope.request_id() != 0 {
                    return Err(WireError::RequestId);
                }
                if self.pending_window_commands.len() >= MAX_PENDING_WINDOW_COMMANDS {
                    return Err(WireError::Count);
                }
                let request = envelope
                    .payload_as_pet_request()
                    .ok_or(WireError::Payload)?;
                self.pending_window_commands
                    .push_back(decode_pet_request(request)?);
                Ok(None)
            }
            fb::Payload::WidgetRequest => {
                if envelope.request_id() != 0 {
                    return Err(WireError::RequestId);
                }
                if self.pending_widget_commands.len() >= MAX_PENDING_WIDGET_COMMANDS {
                    return Err(WireError::Count);
                }
                let request = envelope
                    .payload_as_widget_request()
                    .ok_or(WireError::Payload)?;
                self.pending_widget_commands
                    .push_back(decode_widget_request(request)?);
                Ok(None)
            }
            fb::Payload::NONE => Err(WireError::Payload),
            payload => Err(WireError::Direction(payload)),
        }
    }

    fn handle_window_request(
        &mut self,
        request_id: u64,
        request: fb::WindowRequest<'_>,
    ) -> Result<Option<&[u8]>, WireError> {
        match request.kind() {
            fb::WindowRequestKind::ListWindows => {
                if request_id == 0 {
                    return Err(WireError::RequestId);
                }
                let sequence = self.take_sequence();
                self.outbound_builder.reset();
                encode_windows_response(
                    &mut self.outbound_builder,
                    sequence,
                    request_id,
                    &self.windows,
                    &self.widgets,
                    &self.split_dividers,
                    &self.restored_window_ids,
                )?;
                self.window_deltas = request.window_deltas();
                Ok(Some(self.outbound_builder.finished_data()))
            }
            fb::WindowRequestKind::GetDisplayLayout => {
                if request_id == 0 {
                    return Err(WireError::RequestId);
                }
                let sequence = self.take_sequence();
                self.outbound_builder.reset();
                encode_display_layout(
                    &mut self.outbound_builder,
                    sequence,
                    request_id,
                    &self.snapshot,
                    &self.atlas,
                    &self.work_area,
                    &self.active_workspaces,
                )?;
                Ok(Some(self.outbound_builder.finished_data()))
            }
            fb::WindowRequestKind::ConfigureSystemBar => {
                if request_id == 0 {
                    return Err(WireError::RequestId);
                }
                // With a monitor_id the request sets the bar's thickness and
                // the padding on that output only; -1 for both forgets them.
                let output_monitor_id = request.monitor_id();
                if output_monitor_id != -1 {
                    if output_monitor_id < 0 {
                        return Err(WireError::Identity);
                    }
                    let connector = self
                        .snapshot
                        .outputs
                        .iter()
                        .find(|output| monitor_id(output.id) == Some(output_monitor_id))
                        .ok_or(WireError::Topology("system bar monitor is not live"))?
                        .name
                        .clone();
                    let thickness = request.system_bar_thickness();
                    let padding = request.maximize_padding();
                    let reservation_thicknesses = request
                        .reservation_thicknesses()
                        .map(|thicknesses| thicknesses.iter().collect::<Vec<_>>())
                        .unwrap_or_default();
                    if reservation_thicknesses.len() > MAX_WORK_AREA_RESERVATIONS
                        || reservation_thicknesses.iter().any(|thickness| {
                            !thickness.is_finite()
                                || !(0.0..=MAX_SYSTEM_BAR_THICKNESS).contains(thickness)
                        })
                    {
                        return Err(WireError::Payload);
                    }
                    if thickness == -1.0 && padding == -1.0 {
                        self.work_area.outputs.remove(&connector);
                    } else if thickness.is_finite()
                        && (0.0..=MAX_SYSTEM_BAR_THICKNESS).contains(&thickness)
                        && padding.is_finite()
                        && (0.0..=MAX_MAXIMIZE_PADDING).contains(&padding)
                    {
                        self.work_area.outputs.insert(
                            connector,
                            OutputWorkArea {
                                system_bar_thickness: thickness,
                                maximize_padding: padding,
                                reservation_thicknesses,
                            },
                        );
                    } else {
                        return Err(WireError::Payload);
                    }
                    self.pending_work_area = Some(self.work_area.clone());
                    let sequence = self.take_sequence();
                    self.outbound_builder.reset();
                    encode_display_layout(
                        &mut self.outbound_builder,
                        sequence,
                        request_id,
                        &self.snapshot,
                        &self.atlas,
                        &self.work_area,
                        &self.active_workspaces,
                    )?;
                    return Ok(Some(self.outbound_builder.finished_data()));
                }
                let side = match request.system_bar_side() {
                    fb::SystemBarSide::Left => SystemBarSide::Left,
                    fb::SystemBarSide::Right => SystemBarSide::Right,
                    fb::SystemBarSide::Top => SystemBarSide::Top,
                    fb::SystemBarSide::Bottom => SystemBarSide::Bottom,
                    fb::SystemBarSide::Hidden => SystemBarSide::Hidden,
                    _ => return Err(WireError::Enumeration),
                };
                let monitor_ids = request.system_bar_monitor_ids().ok_or(WireError::Payload)?;
                let hidden = side == SystemBarSide::Hidden;
                if (if hidden {
                    !monitor_ids.is_empty()
                } else {
                    monitor_ids.is_empty()
                }) || monitor_ids.len() > self.snapshot.outputs.len()
                {
                    return Err(WireError::Count);
                }
                let thickness = request.system_bar_thickness();
                if thickness != -1.0
                    && (!thickness.is_finite()
                        || (if hidden {
                            thickness != 0.0
                        } else {
                            thickness <= 0.0
                        })
                        || thickness > MAX_SYSTEM_BAR_THICKNESS)
                {
                    return Err(WireError::Payload);
                }
                let maximize_padding = request.maximize_padding();
                if maximize_padding != -1.0
                    && (!maximize_padding.is_finite()
                        || !(0.0..=MAX_MAXIMIZE_PADDING).contains(&maximize_padding))
                {
                    return Err(WireError::Payload);
                }
                let mut unique_ids = set_with_capacity(monitor_ids.len());
                let mut outputs = Vec::with_capacity(monitor_ids.len());
                for requested_monitor_id in monitor_ids {
                    if requested_monitor_id < 0 || !unique_ids.insert(requested_monitor_id) {
                        return Err(WireError::Identity);
                    }
                    let output = self
                        .snapshot
                        .outputs
                        .iter()
                        .find(|output| monitor_id(output.id) == Some(requested_monitor_id))
                        .ok_or(WireError::Topology("system bar monitor is not live"))?;
                    outputs.push(output.name.clone());
                }
                let reservations = self.decode_work_area_reservations(&request)?;
                self.work_area.system_bar.outputs = outputs;
                self.work_area.system_bar.side = side;
                self.work_area.reservations = reservations;
                if thickness >= 0.0 {
                    self.work_area.system_bar.thickness = thickness;
                }
                if maximize_padding >= 0.0 {
                    self.work_area.maximize_padding = maximize_padding;
                }
                self.pending_work_area = Some(self.work_area.clone());

                let sequence = self.take_sequence();
                self.outbound_builder.reset();
                encode_display_layout(
                    &mut self.outbound_builder,
                    sequence,
                    request_id,
                    &self.snapshot,
                    &self.atlas,
                    &self.work_area,
                    &self.active_workspaces,
                )?;
                Ok(Some(self.outbound_builder.finished_data()))
            }
            fb::WindowRequestKind::SwitchWorkspace => {
                if request_id != 0 {
                    return Err(WireError::RequestId);
                }
                if self.pending_window_commands.len() >= MAX_PENDING_WINDOW_COMMANDS {
                    return Err(WireError::Count);
                }
                let monitor_id = request.monitor_id();
                let workspace_id = u8::try_from(request.workspace_id())
                    .ok()
                    .filter(|workspace| (1..=9).contains(workspace))
                    .ok_or(WireError::Identity)?;
                if monitor_id < 0 {
                    return Err(WireError::Identity);
                }
                self.pending_window_commands
                    .push_back(WindowCommand::SwitchWorkspace {
                        monitor_id,
                        workspace_id,
                    });
                Ok(None)
            }
            fb::WindowRequestKind::MoveWindowToWorkspace => {
                if request_id != 0 {
                    return Err(WireError::RequestId);
                }
                if self.pending_window_commands.len() >= MAX_PENDING_WINDOW_COMMANDS {
                    return Err(WireError::Count);
                }
                const FOLLOW: u32 = 1 << 0;
                const LAYOUT_DROP: u32 = 1 << 1;
                const PREVIEW: u32 = 1 << 2;
                let window_id = request.window_id();
                let workspace_id = u8::try_from(request.workspace_id())
                    .ok()
                    .filter(|workspace| (1..=9).contains(workspace))
                    .ok_or(WireError::Identity)?;
                let flags = request.flags();
                if window_id == 0 {
                    return Err(WireError::Identity);
                }
                if flags & !(FOLLOW | LAYOUT_DROP | PREVIEW) != 0
                    || (flags & (FOLLOW | LAYOUT_DROP | PREVIEW)).count_ones() > 1
                {
                    return Err(WireError::Flags);
                }
                let monitor_id = (request.monitor_id() >= 0).then(|| request.monitor_id());
                let geometry = request
                    .geometry()
                    .map(decode_workspace_drop_geometry)
                    .transpose()?;
                let command = if flags & (LAYOUT_DROP | PREVIEW) == 0 {
                    WindowCommand::MoveToWorkspace {
                        window_id,
                        monitor_id,
                        workspace_id,
                        follow: flags & FOLLOW != 0,
                    }
                } else {
                    // A drop resolves against one output's layout space.
                    let monitor_id = monitor_id.ok_or(WireError::Identity)?;
                    if flags & PREVIEW != 0 {
                        WindowCommand::PreviewWorkspaceDrop {
                            window_id,
                            monitor_id,
                            workspace_id,
                            geometry,
                        }
                    } else {
                        WindowCommand::DropOnWorkspace {
                            window_id,
                            monitor_id,
                            workspace_id,
                            geometry: geometry.ok_or(WireError::Geometry)?,
                        }
                    }
                };
                self.pending_window_commands.push_back(command);
                Ok(None)
            }
            fb::WindowRequestKind::MoveWindowToOutput => {
                if request_id != 0 {
                    return Err(WireError::RequestId);
                }
                if self.pending_window_commands.len() >= MAX_PENDING_WINDOW_COMMANDS {
                    return Err(WireError::Count);
                }
                let window_id = request.window_id();
                let monitor_id = request.monitor_id();
                if window_id == 0 || monitor_id < 0 {
                    return Err(WireError::Identity);
                }
                if request.flags() != 0 {
                    return Err(WireError::Flags);
                }
                self.pending_window_commands
                    .push_back(WindowCommand::MoveToOutput {
                        window_id,
                        monitor_id,
                    });
                Ok(None)
            }
            kind @ (fb::WindowRequestKind::CloseWindow
            | fb::WindowRequestKind::FocusWindow
            | fb::WindowRequestKind::MinimizeWindow
            | fb::WindowRequestKind::NavigateBack
            | fb::WindowRequestKind::ConfigureWindow) => {
                if self.pending_window_commands.len() >= MAX_PENDING_WINDOW_COMMANDS {
                    return Err(WireError::Count);
                }
                let window_id = request.window_id();
                if window_id == 0 {
                    return Err(WireError::Identity);
                }
                let command = match kind {
                    fb::WindowRequestKind::CloseWindow => WindowCommand::Close { window_id },
                    fb::WindowRequestKind::FocusWindow => WindowCommand::Focus { window_id },
                    fb::WindowRequestKind::MinimizeWindow => {
                        if request.flags() != 0 {
                            return Err(WireError::Flags);
                        }
                        WindowCommand::Minimize { window_id }
                    }
                    fb::WindowRequestKind::NavigateBack => {
                        if request.flags() != 0 {
                            return Err(WireError::Flags);
                        }
                        WindowCommand::NavigateBack { window_id }
                    }
                    fb::WindowRequestKind::ConfigureWindow => {
                        const EXACT: u32 = 1 << 0;
                        const LAYOUT_DROP: u32 = 1 << 1;
                        const FLAGS_MASK: u32 = EXACT | LAYOUT_DROP;
                        let flags = request.flags();
                        if flags & !FLAGS_MASK != 0 || flags & FLAGS_MASK == FLAGS_MASK {
                            return Err(WireError::Flags);
                        }
                        let geometry =
                            decode_window_geometry(request.geometry().ok_or(WireError::Geometry)?)?;
                        WindowCommand::Configure {
                            window_id,
                            geometry,
                            exact: flags & EXACT != 0,
                            layout_drop: flags & LAYOUT_DROP != 0,
                        }
                    }
                    _ => unreachable!(),
                };
                self.pending_window_commands.push_back(command);
                Ok(None)
            }
            fb::WindowRequestKind::CreateLocalWindow => {
                if request_id != 0 {
                    return Err(WireError::RequestId);
                }
                if self.pending_window_commands.len() >= MAX_PENDING_WINDOW_COMMANDS {
                    return Err(WireError::Count);
                }
                let app_id = request.app_id().ok_or(WireError::Payload)?;
                let title = request.title().ok_or(WireError::Payload)?;
                if app_id.is_empty()
                    || app_id.len() > MAX_LOCAL_APP_ID_BYTES
                    || title.is_empty()
                    || title.len() > MAX_LOCAL_WINDOW_TITLE_BYTES
                    || app_id.contains('\0')
                    || title.contains('\0')
                {
                    return Err(WireError::Payload);
                }
                let geometry =
                    decode_window_geometry(request.geometry().ok_or(WireError::Geometry)?)?;
                self.pending_window_commands
                    .push_back(WindowCommand::CreateLocal {
                        app_id: app_id.to_owned(),
                        title: title.to_owned(),
                        geometry,
                    });
                Ok(None)
            }
            kind @ (fb::WindowRequestKind::PlaceWindow
            | fb::WindowRequestKind::ResolveWindowPlace) => {
                // The answer is sent once the command has run against the
                // window state, so it needs an identity to come back under.
                if request_id == 0 {
                    return Err(WireError::RequestId);
                }
                if self.pending_window_commands.len() >= MAX_PENDING_WINDOW_COMMANDS {
                    return Err(WireError::Count);
                }
                let window_id = request.window_id();
                if window_id == 0 {
                    return Err(WireError::Identity);
                }
                if request.flags() != 0 {
                    return Err(WireError::Flags);
                }
                let place = decode_window_place(&request)?;
                self.pending_window_commands
                    .push_back(WindowCommand::Place {
                        window_id,
                        request_id,
                        place,
                        apply: kind == fb::WindowRequestKind::PlaceWindow,
                    });
                Ok(None)
            }
            kind @ (fb::WindowRequestKind::BeginWindowMove
            | fb::WindowRequestKind::BeginWindowResize) => {
                if request_id != 0 {
                    return Err(WireError::RequestId);
                }
                if self.pending_window_commands.len() >= MAX_PENDING_WINDOW_COMMANDS {
                    return Err(WireError::Count);
                }
                let window_id = request.window_id();
                if window_id == 0 {
                    return Err(WireError::Identity);
                }
                let edges = request.flags();
                let command = if kind == fb::WindowRequestKind::BeginWindowMove {
                    if edges != 0 {
                        return Err(WireError::Flags);
                    }
                    WindowCommand::BeginMove { window_id }
                } else {
                    const VERTICAL: u32 = WINDOW_RESIZE_TOP | WINDOW_RESIZE_BOTTOM;
                    const HORIZONTAL: u32 = WINDOW_RESIZE_LEFT | WINDOW_RESIZE_RIGHT;
                    if edges == 0
                        || edges & !(VERTICAL | HORIZONTAL) != 0
                        || edges & VERTICAL == VERTICAL
                        || edges & HORIZONTAL == HORIZONTAL
                    {
                        return Err(WireError::Flags);
                    }
                    WindowCommand::BeginResize { window_id, edges }
                };
                self.pending_window_commands.push_back(command);
                Ok(None)
            }
            fb::WindowRequestKind::ConfigureWindowFrame => {
                if request_id != 0 {
                    return Err(WireError::RequestId);
                }
                if self.pending_window_commands.len() >= MAX_PENDING_WINDOW_COMMANDS {
                    return Err(WireError::Count);
                }
                let margins = decode_window_frame_margins(
                    request.frame_margins().ok_or(WireError::Geometry)?,
                )?;
                let maximized = request
                    .maximized_frame_margins()
                    .map(decode_window_frame_margins)
                    .transpose()?;
                let monitor_id = match request.monitor_id() {
                    -1 => None,
                    monitor_id if monitor_id >= 0 => Some(monitor_id),
                    _ => return Err(WireError::Identity),
                };
                self.pending_window_commands
                    .push_back(WindowCommand::ConfigureFrame {
                        monitor_id,
                        margins,
                        maximized,
                    });
                Ok(None)
            }
            fb::WindowRequestKind::JoinSplitGroup => {
                if request_id != 0 {
                    return Err(WireError::RequestId);
                }
                if self.pending_window_commands.len() >= MAX_PENDING_WINDOW_COMMANDS {
                    return Err(WireError::Count);
                }
                let window_id = request.window_id();
                let target_window_id = request.target_window_id();
                if window_id == 0 || target_window_id == 0 || window_id == target_window_id {
                    return Err(WireError::Identity);
                }
                let direction = match request.flags() {
                    0 => None,
                    1 => Some(super::super::window_layout::LayoutDirection::Left),
                    2 => Some(super::super::window_layout::LayoutDirection::Right),
                    3 => Some(super::super::window_layout::LayoutDirection::Up),
                    4 => Some(super::super::window_layout::LayoutDirection::Down),
                    _ => return Err(WireError::Flags),
                };
                self.pending_window_commands
                    .push_back(WindowCommand::JoinSplitGroup {
                        window_id,
                        target_window_id,
                        direction,
                    });
                Ok(None)
            }
            fb::WindowRequestKind::LeaveSplitGroup => {
                if request_id != 0 {
                    return Err(WireError::RequestId);
                }
                if self.pending_window_commands.len() >= MAX_PENDING_WINDOW_COMMANDS {
                    return Err(WireError::Count);
                }
                let window_id = request.window_id();
                if window_id == 0 {
                    return Err(WireError::Identity);
                }
                self.pending_window_commands
                    .push_back(WindowCommand::LeaveSplitGroup { window_id });
                Ok(None)
            }
            fb::WindowRequestKind::ResizeSplitDivider => {
                if request_id != 0 {
                    return Err(WireError::RequestId);
                }
                if self.pending_window_commands.len() >= MAX_PENDING_WINDOW_COMMANDS {
                    return Err(WireError::Count);
                }
                let group_id = request.split_group_id();
                let path = request.split_path();
                let ratio = request.split_ratio();
                if group_id == 0 {
                    return Err(WireError::Identity);
                }
                if !ratio.is_finite() || ratio <= 0.0 || ratio >= 1.0 {
                    return Err(WireError::Geometry);
                }
                self.pending_window_commands
                    .push_back(WindowCommand::ResizeSplitDivider {
                        group_id,
                        path,
                        ratio,
                    });
                Ok(None)
            }
            kind => Err(WireError::Request(kind)),
        }
    }
}

/// Overview drops locate one point in a workspace's own coordinates. A
/// scrolling strip extends beyond its output, so the point may be negative;
/// only its centre is used.
/// How many reservations besides the system bar's the shell may make.
const MAX_WORK_AREA_RESERVATIONS: usize = 16;

impl WireBridge {
    /// The shell's reservations besides the system bar's, each on live
    /// outputs, a visible edge and a thickness the bar could have.
    fn decode_work_area_reservations(
        &self,
        request: &fb::WindowRequest<'_>,
    ) -> Result<Vec<EdgeReservation>, WireError> {
        let Some(requested) = request.work_area_reservations() else {
            return Ok(Vec::new());
        };
        if requested.len() > MAX_WORK_AREA_RESERVATIONS {
            return Err(WireError::Count);
        }
        let mut reservations = Vec::with_capacity(requested.len());
        for reservation in requested {
            let side = match reservation.side() {
                fb::SystemBarSide::Left => SystemBarSide::Left,
                fb::SystemBarSide::Right => SystemBarSide::Right,
                fb::SystemBarSide::Top => SystemBarSide::Top,
                fb::SystemBarSide::Bottom => SystemBarSide::Bottom,
                fb::SystemBarSide::Hidden => return Err(WireError::Payload),
                _ => return Err(WireError::Enumeration),
            };
            let thickness = reservation.thickness();
            if !thickness.is_finite() || thickness <= 0.0 || thickness > MAX_SYSTEM_BAR_THICKNESS {
                return Err(WireError::Payload);
            }
            let monitor_ids = reservation.monitor_ids().ok_or(WireError::Payload)?;
            if monitor_ids.is_empty() || monitor_ids.len() > self.snapshot.outputs.len() {
                return Err(WireError::Count);
            }
            let mut unique_ids = set_with_capacity(monitor_ids.len());
            let mut outputs = Vec::with_capacity(monitor_ids.len());
            for requested_monitor_id in monitor_ids {
                if requested_monitor_id < 0 || !unique_ids.insert(requested_monitor_id) {
                    return Err(WireError::Identity);
                }
                let output = self
                    .snapshot
                    .outputs
                    .iter()
                    .find(|output| monitor_id(output.id) == Some(requested_monitor_id))
                    .ok_or(WireError::Topology(
                        "work area reservation monitor is not live",
                    ))?;
                outputs.push(output.name.clone());
            }
            reservations.push(EdgeReservation {
                outputs,
                side,
                thickness,
            });
        }
        Ok(reservations)
    }
}

fn decode_workspace_drop_geometry(rect: &fb::WireRect) -> Result<WindowGeometry, WireError> {
    let geometry = WindowGeometry {
        x: rect.x(),
        y: rect.y(),
        width: rect.width(),
        height: rect.height(),
    };
    let coordinate = |value: f64| value.is_finite() && value.abs() <= 32_768.0;
    let extent = |value: f64| value.is_finite() && value > 0.0 && value <= 16_384.0;
    if !coordinate(geometry.x)
        || !coordinate(geometry.y)
        || !extent(geometry.width)
        || !extent(geometry.height)
    {
        return Err(WireError::Geometry);
    }
    Ok(geometry)
}

/// The largest frame edge a shell may declare, in logical pixels.
const MAX_WINDOW_FRAME_MARGIN: f64 = 256.0;

fn decode_window_frame_margins(margins: &fb::WireInsets) -> Result<WindowFrameMargins, WireError> {
    let margin = |value: f64| {
        (value.is_finite() && (0.0..=MAX_WINDOW_FRAME_MARGIN).contains(&value))
            .then(|| value.round() as i32)
            .ok_or(WireError::Geometry)
    };
    Ok(WindowFrameMargins {
        left: margin(margins.left())?,
        top: margin(margins.top())?,
        right: margin(margins.right())?,
        bottom: margin(margins.bottom())?,
    })
}

fn decode_window_place(request: &fb::WindowRequest<'_>) -> Result<WindowPlace, WireError> {
    let monitor_id = match request.monitor_id() {
        -1 => None,
        monitor_id if monitor_id >= 0 => Some(monitor_id),
        _ => return Err(WireError::Identity),
    };
    match request.place_kind() {
        fb::WindowPlaceKind::Free => Ok(WindowPlace::Free(decode_window_geometry(
            request.geometry().ok_or(WireError::Geometry)?,
        )?)),
        fb::WindowPlaceKind::Area => {
            let share = request.place_share().ok_or(WireError::Geometry)?;
            let share = WindowGeometry {
                x: share.x(),
                y: share.y(),
                width: share.width(),
                height: share.height(),
            };
            // A share names part of the work area and never leaves it. The
            // small slack only absorbs thirds and the like written as doubles.
            const SLACK: f64 = 1e-9;
            let valid = [share.x, share.y, share.width, share.height]
                .iter()
                .all(|value| value.is_finite())
                && share.x >= 0.0
                && share.y >= 0.0
                && share.width > 0.0
                && share.height > 0.0
                && share.x + share.width <= 1.0 + SLACK
                && share.y + share.height <= 1.0 + SLACK;
            if !valid {
                return Err(WireError::Geometry);
            }
            Ok(WindowPlace::Area { monitor_id, share })
        }
        fb::WindowPlaceKind::Fullscreen => Ok(WindowPlace::Fullscreen { monitor_id }),
        fb::WindowPlaceKind::Restore => Ok(WindowPlace::Restore),
        _ => Err(WireError::Enumeration),
    }
}

fn decode_window_geometry(rect: &fb::WireRect) -> Result<WindowGeometry, WireError> {
    let geometry = WindowGeometry {
        x: rect.x(),
        y: rect.y(),
        width: rect.width(),
        height: rect.height(),
    };
    let right = geometry.x + geometry.width;
    let bottom = geometry.y + geometry.height;
    if !geometry.x.is_finite()
        || !geometry.y.is_finite()
        || !geometry.width.is_finite()
        || !geometry.height.is_finite()
        || !right.is_finite()
        || !bottom.is_finite()
        || geometry.x < 0.0
        || geometry.y < 0.0
        || geometry.x > 16_384.0
        || geometry.y > 16_384.0
        || geometry.width < 64.0
        || geometry.height < 64.0
        || geometry.width > 16_384.0
        || geometry.height > 16_384.0
        || right > i32::MAX as f64
        || bottom > i32::MAX as f64
    {
        return Err(WireError::Geometry);
    }
    Ok(geometry)
}

fn validate_required_string(value: Option<&str>) -> Result<(), WireError> {
    match value {
        Some(value) if !value.is_empty() && value.len() <= MAX_STRING_BYTES => Ok(()),
        _ => Err(WireError::String),
    }
}

fn decode_keyboard_command(command: fb::KeyboardCommand<'_>) -> Result<KeyboardCommand, WireError> {
    if command.kind().variant_name().is_none() {
        return Err(WireError::Enumeration);
    }
    if command.flags() & !KEYBOARD_FLAGS_MASK != 0 {
        return Err(WireError::Flags);
    }

    match command.kind() {
        fb::KeyboardCommandKind::DismissPanel => {
            if command.flags() != 0 || command.text().is_some() || command.key().is_some() {
                return Err(WireError::Payload);
            }
            Ok(KeyboardCommand::DismissPanel {
                activation_serial: command.activation_serial(),
            })
        }
        fb::KeyboardCommandKind::PanelMotion => {
            if command.flags() != 0
                || command.text().is_some()
                || command.key().is_some()
                || command.panel_height() > MAX_KEYBOARD_PANEL_HEIGHT
                || command.panel_duration_ms() > MAX_KEYBOARD_PANEL_DURATION_MS
            {
                return Err(WireError::Payload);
            }
            Ok(KeyboardCommand::PanelMotion {
                height: command.panel_height(),
                duration_ms: command.panel_duration_ms(),
            })
        }
        fb::KeyboardCommandKind::NextLayout
        | fb::KeyboardCommandKind::Copy
        | fb::KeyboardCommandKind::Cut
        | fb::KeyboardCommandKind::Paste
        | fb::KeyboardCommandKind::SelectAll => {
            if command.flags() != 0
                || command.text().is_some()
                || command.key().is_some()
                || command.replaced().is_some()
            {
                return Err(WireError::Payload);
            }
            Ok(match command.kind() {
                fb::KeyboardCommandKind::NextLayout => KeyboardCommand::NextLayout,
                fb::KeyboardCommandKind::Copy => KeyboardCommand::Copy,
                fb::KeyboardCommandKind::Cut => KeyboardCommand::Cut,
                fb::KeyboardCommandKind::Paste => KeyboardCommand::Paste,
                fb::KeyboardCommandKind::SelectAll => KeyboardCommand::SelectAll,
                _ => unreachable!(),
            })
        }
        fb::KeyboardCommandKind::Text => {
            if command.flags() != 0 {
                return Err(WireError::Flags);
            }
            let text = command.text();
            validate_required_string(text)?;
            Ok(KeyboardCommand::Text(
                text.expect("validated keyboard text").to_owned(),
            ))
        }
        fb::KeyboardCommandKind::Replace => {
            if command.flags() != 0 || command.key().is_some() {
                return Err(WireError::Payload);
            }
            if let Some(text) = command.text()
                && text.len() > MAX_STRING_BYTES
            {
                return Err(WireError::String);
            }
            validate_required_string(command.replaced())?;
            Ok(KeyboardCommand::Replace {
                replaced: command
                    .replaced()
                    .expect("validated replaced text")
                    .to_owned(),
                text: command.text().unwrap_or("").to_owned(),
            })
        }
        fb::KeyboardCommandKind::Key => {
            let key = command.key();
            validate_required_string(key)?;
            let phase = match command.flags() & KEYBOARD_PHASE_MASK {
                0 => KeyboardKeyPhase::Tap,
                KEYBOARD_PRESSED => KeyboardKeyPhase::Pressed,
                KEYBOARD_RELEASED => KeyboardKeyPhase::Released,
                _ => return Err(WireError::Flags),
            };
            let ctrl = command.flags() & KEYBOARD_CTRL != 0;
            if ctrl && phase != KeyboardKeyPhase::Tap {
                return Err(WireError::Flags);
            }
            Ok(KeyboardCommand::Key {
                key: key.expect("validated keyboard key").to_owned(),
                ctrl,
                phase,
            })
        }
        _ => Err(WireError::Enumeration),
    }
}

fn decode_text_prediction_request(
    request: fb::TextPredictionRequest<'_>,
) -> Result<TextPredictionRequest, WireError> {
    let word = request.word().unwrap_or_default();
    let characters = word.chars().count();
    if characters > MAX_PREDICTION_WORD_CHARS {
        return Err(WireError::String);
    }
    let xs = request
        .touch_x()
        .map(|values| values.iter().collect::<Vec<f32>>())
        .unwrap_or_default();
    let ys = request
        .touch_y()
        .map(|values| values.iter().collect::<Vec<f32>>())
        .unwrap_or_default();
    if xs.len() != ys.len() || !(xs.is_empty() || xs.len() == characters) {
        return Err(WireError::Count);
    }
    let touches = xs
        .into_iter()
        .zip(ys)
        .map(|(x, y)| (x.is_finite() && y.is_finite()).then_some((x, y)))
        .collect();
    let swipe = decode_swipe(request)?;
    if !swipe.is_empty() && characters != 0 {
        return Err(WireError::Count);
    }
    Ok(TextPredictionRequest {
        serial: request.serial(),
        word: word.to_owned(),
        touches,
        manual_capital: request.manual_capital(),
        swipe,
    })
}

fn decode_swipe(request: fb::TextPredictionRequest<'_>) -> Result<Vec<SwipeSample>, WireError> {
    let (Some(xs), Some(ys), Some(times)) =
        (request.swipe_x(), request.swipe_y(), request.swipe_ms())
    else {
        return if request.swipe_x().is_none()
            && request.swipe_y().is_none()
            && request.swipe_ms().is_none()
        {
            Ok(Vec::new())
        } else {
            Err(WireError::Count)
        };
    };
    if xs.len() != ys.len() || xs.len() != times.len() || xs.len() > MAX_SWIPE_SAMPLES {
        return Err(WireError::Count);
    }
    let mut samples = Vec::with_capacity(xs.len());
    let mut last = 0;
    for ((x, y), ms) in xs.iter().zip(ys.iter()).zip(times.iter()) {
        if !x.is_finite() || !y.is_finite() || ms < last {
            return Err(WireError::Geometry);
        }
        last = ms;
        samples.push(SwipeSample { x, y, ms });
    }
    Ok(samples)
}

fn decode_settings_request(
    request_id: u64,
    request: fb::SettingsRequest<'_>,
) -> Result<SettingsCommand, WireError> {
    match request.kind() {
        fb::SettingsRequestKind::ReadDocument => {
            if request.expected_revision() != 0
                || request.document().is_some()
                || request.keyboard().is_some()
                || request.shortcut().is_some()
                || request.existing_shortcut().is_some()
                || request.touchpad().is_some()
                || request.mouse().is_some()
            {
                return Err(WireError::Payload);
            }
            Ok(SettingsCommand::ReadDocument { request_id })
        }
        fb::SettingsRequestKind::WriteDocument => {
            let document = request.document().ok_or(WireError::String)?;
            if request.expected_revision() == 0
                || document.is_empty()
                || document.len() > MAX_SETTINGS_DOCUMENT_BYTES
                || request.keyboard().is_some()
                || request.shortcut().is_some()
                || request.existing_shortcut().is_some()
                || request.touchpad().is_some()
                || request.mouse().is_some()
            {
                return Err(WireError::Payload);
            }
            Ok(SettingsCommand::WriteDocument {
                request_id,
                expected_revision: request.expected_revision(),
                document: document.to_owned(),
            })
        }
        fb::SettingsRequestKind::ReadKeyboard => {
            if request.expected_revision() != 0
                || request.document().is_some()
                || request.keyboard().is_some()
                || request.shortcut().is_some()
                || request.existing_shortcut().is_some()
                || request.touchpad().is_some()
                || request.mouse().is_some()
            {
                return Err(WireError::Payload);
            }
            Ok(SettingsCommand::ReadKeyboard { request_id })
        }
        fb::SettingsRequestKind::ConfigureKeyboard => {
            if request.expected_revision() == 0
                || request.document().is_some()
                || request.shortcut().is_some()
                || request.existing_shortcut().is_some()
                || request.touchpad().is_some()
                || request.mouse().is_some()
            {
                return Err(WireError::Payload);
            }
            let keyboard = decode_keyboard_settings(request.keyboard().ok_or(WireError::Payload)?)?;
            Ok(SettingsCommand::ConfigureKeyboard {
                request_id,
                expected_revision: request.expected_revision(),
                keyboard,
            })
        }
        fb::SettingsRequestKind::ReadShortcuts => {
            if request.expected_revision() != 0
                || request.document().is_some()
                || request.keyboard().is_some()
                || request.shortcut().is_some()
                || request.existing_shortcut().is_some()
                || request.touchpad().is_some()
                || request.mouse().is_some()
            {
                return Err(WireError::Payload);
            }
            Ok(SettingsCommand::ReadShortcuts { request_id })
        }
        fb::SettingsRequestKind::ValidateShortcut => {
            if request.expected_revision() != 0
                || request.document().is_some()
                || request.keyboard().is_some()
                || request.touchpad().is_some()
                || request.mouse().is_some()
            {
                return Err(WireError::Payload);
            }
            let shortcut = decode_shortcut_binding(request.shortcut().ok_or(WireError::Payload)?)?;
            let existing_shortcut = request
                .existing_shortcut()
                .map(|shortcut| {
                    if !valid_shortcut_wire_string(shortcut, false) {
                        Err(WireError::String)
                    } else {
                        Ok(shortcut.to_owned())
                    }
                })
                .transpose()?;
            Ok(SettingsCommand::ValidateShortcut {
                request_id,
                shortcut,
                existing_shortcut,
            })
        }
        fb::SettingsRequestKind::AddShortcut => {
            if request.expected_revision() == 0
                || request.document().is_some()
                || request.keyboard().is_some()
                || request.existing_shortcut().is_some()
                || request.touchpad().is_some()
                || request.mouse().is_some()
            {
                return Err(WireError::Payload);
            }
            Ok(SettingsCommand::AddShortcut {
                request_id,
                expected_revision: request.expected_revision(),
                shortcut: decode_shortcut_binding(request.shortcut().ok_or(WireError::Payload)?)?,
            })
        }
        fb::SettingsRequestKind::UpdateShortcut => {
            if request.expected_revision() == 0
                || request.document().is_some()
                || request.keyboard().is_some()
                || request.touchpad().is_some()
                || request.mouse().is_some()
            {
                return Err(WireError::Payload);
            }
            let existing_shortcut = request
                .existing_shortcut()
                .filter(|shortcut| valid_shortcut_wire_string(shortcut, false))
                .ok_or(WireError::String)?
                .to_owned();
            Ok(SettingsCommand::UpdateShortcut {
                request_id,
                expected_revision: request.expected_revision(),
                existing_shortcut,
                shortcut: decode_shortcut_binding(request.shortcut().ok_or(WireError::Payload)?)?,
            })
        }
        fb::SettingsRequestKind::RemoveShortcut => {
            if request.expected_revision() == 0
                || request.document().is_some()
                || request.keyboard().is_some()
                || request.shortcut().is_some()
                || request.touchpad().is_some()
                || request.mouse().is_some()
            {
                return Err(WireError::Payload);
            }
            let shortcut = request
                .existing_shortcut()
                .filter(|shortcut| valid_shortcut_wire_string(shortcut, false))
                .ok_or(WireError::String)?
                .to_owned();
            Ok(SettingsCommand::RemoveShortcut {
                request_id,
                expected_revision: request.expected_revision(),
                shortcut,
            })
        }
        fb::SettingsRequestKind::RestoreShortcuts => {
            if request.expected_revision() == 0
                || request.document().is_some()
                || request.keyboard().is_some()
                || request.shortcut().is_some()
                || request.existing_shortcut().is_some()
                || request.touchpad().is_some()
                || request.mouse().is_some()
            {
                return Err(WireError::Payload);
            }
            Ok(SettingsCommand::RestoreShortcuts {
                request_id,
                expected_revision: request.expected_revision(),
            })
        }
        fb::SettingsRequestKind::ReadInputDevices => {
            if request.expected_revision() != 0
                || request.document().is_some()
                || request.keyboard().is_some()
                || request.shortcut().is_some()
                || request.existing_shortcut().is_some()
                || request.touchpad().is_some()
                || request.mouse().is_some()
            {
                return Err(WireError::Payload);
            }
            Ok(SettingsCommand::ReadInputDevices { request_id })
        }
        fb::SettingsRequestKind::ConfigureTouchpad => {
            if request.expected_revision() == 0
                || request.document().is_some()
                || request.keyboard().is_some()
                || request.shortcut().is_some()
                || request.existing_shortcut().is_some()
                || request.mouse().is_some()
            {
                return Err(WireError::Payload);
            }
            let touchpad = request.touchpad().ok_or(WireError::Payload)?;
            Ok(SettingsCommand::ConfigureTouchpad {
                request_id,
                expected_revision: request.expected_revision(),
                touchpad: TouchpadSettings {
                    tap_to_click_enabled: touchpad.tap_to_click_enabled(),
                    natural_scroll_enabled: touchpad.natural_scroll_enabled(),
                    scroll_speed_factor: touchpad.scroll_speed_factor(),
                    scrolling_layout_swipe_speed_factor: touchpad
                        .scrolling_layout_swipe_speed_factor(),
                },
            })
        }
        fb::SettingsRequestKind::ConfigureMouse => {
            if request.expected_revision() == 0
                || request.document().is_some()
                || request.keyboard().is_some()
                || request.shortcut().is_some()
                || request.existing_shortcut().is_some()
                || request.touchpad().is_some()
            {
                return Err(WireError::Payload);
            }
            let mouse = request.mouse().ok_or(WireError::Payload)?;
            Ok(SettingsCommand::ConfigureMouse {
                request_id,
                expected_revision: request.expected_revision(),
                mouse: MouseSettings {
                    speed: mouse.speed(),
                    acceleration_enabled: mouse.acceleration_enabled(),
                    natural_scroll_enabled: mouse.natural_scroll_enabled(),
                },
            })
        }
        _ => Err(WireError::Enumeration),
    }
}

fn decode_shortcut_binding(binding: fb::ShortcutBinding<'_>) -> Result<ShortcutBinding, WireError> {
    let shortcut = binding
        .shortcut()
        .filter(|shortcut| valid_shortcut_wire_string(shortcut, true))
        .ok_or(WireError::String)?;
    let target = match binding.target_type() {
        fb::ShortcutTarget::ShortcutDenialActionTarget => {
            let target = binding
                .target_as_shortcut_denial_action_target()
                .ok_or(WireError::Payload)?;
            ShortcutTarget::DenialAction {
                action: shortcut_action_from_wire(target.action())?,
            }
        }
        fb::ShortcutTarget::ShortcutSpawnTarget => {
            let target = binding
                .target_as_shortcut_spawn_target()
                .ok_or(WireError::Payload)?;
            let command = target.command().ok_or(WireError::Payload)?;
            if command.len() > MAX_SPAWN_ARGUMENTS {
                return Err(WireError::Count);
            }
            let mut arguments = Vec::with_capacity(command.len());
            for argument in command {
                if !valid_shortcut_wire_string(argument, true) {
                    return Err(WireError::String);
                }
                arguments.push(argument.to_owned());
            }
            let desktop_file_id = target.desktop_file_id().map(str::to_owned);
            if desktop_file_id.as_deref().is_some_and(|desktop_file_id| {
                crate::settings::validate_desktop_file_id(desktop_file_id).is_err()
            }) {
                return Err(WireError::String);
            }
            ShortcutTarget::Spawn {
                command: arguments,
                desktop_file_id,
            }
        }
        fb::ShortcutTarget::ShortcutPluginActionTarget => {
            let target = binding
                .target_as_shortcut_plugin_action_target()
                .ok_or(WireError::Payload)?;
            let id = target
                .id()
                .filter(|id| crate::plugin_actions::valid_id(id))
                .ok_or(WireError::String)?;
            ShortcutTarget::PluginAction { id: id.to_owned() }
        }
        fb::ShortcutTarget::ShortcutSpawnShTarget => {
            let target = binding
                .target_as_shortcut_spawn_sh_target()
                .ok_or(WireError::Payload)?;
            let command = target
                .command()
                .filter(|command| valid_shortcut_wire_string(command, true))
                .ok_or(WireError::String)?;
            ShortcutTarget::SpawnSh {
                command: command.to_owned(),
            }
        }
        _ => return Err(WireError::Enumeration),
    };
    Ok(ShortcutBinding {
        shortcut: shortcut.to_owned(),
        target,
    })
}

fn valid_shortcut_wire_string(value: &str, empty_allowed: bool) -> bool {
    (empty_allowed || !value.is_empty()) && value.len() <= MAX_STRING_BYTES && !value.contains('\0')
}

fn shortcut_action_from_wire(action: fb::ShortcutActionKind) -> Result<ShortcutAction, WireError> {
    match action {
        fb::ShortcutActionKind::Shutdown => Ok(ShortcutAction::Shutdown),
        fb::ShortcutActionKind::OpenApplications => Ok(ShortcutAction::OpenApplications),
        fb::ShortcutActionKind::OpenDashboard => Ok(ShortcutAction::OpenDashboard),
        fb::ShortcutActionKind::ToggleOverview => Ok(ShortcutAction::ToggleOverview),
        fb::ShortcutActionKind::OpenOverview => Ok(ShortcutAction::OpenOverview),
        fb::ShortcutActionKind::CloseOverview => Ok(ShortcutAction::CloseOverview),
        fb::ShortcutActionKind::ResizeGrowWidth => Ok(ShortcutAction::ResizeGrowWidth),
        fb::ShortcutActionKind::ResizeShrinkWidth => Ok(ShortcutAction::ResizeShrinkWidth),
        fb::ShortcutActionKind::ResizeGrowHeight => Ok(ShortcutAction::ResizeGrowHeight),
        fb::ShortcutActionKind::ResizeShrinkHeight => Ok(ShortcutAction::ResizeShrinkHeight),
        fb::ShortcutActionKind::ResetWindowHeight => Ok(ShortcutAction::ResetWindowHeight),
        fb::ShortcutActionKind::ResetWindowWidth => Ok(ShortcutAction::ResetWindowWidth),
        fb::ShortcutActionKind::CyclePresetWindowWidth => {
            Ok(ShortcutAction::CyclePresetWindowWidth)
        }
        fb::ShortcutActionKind::ToggleVerticalMaximize => {
            Ok(ShortcutAction::ToggleVerticalMaximize)
        }
        fb::ShortcutActionKind::WindowSwitcher => Ok(ShortcutAction::WindowSwitcher),
        fb::ShortcutActionKind::OpenClipboard => Ok(ShortcutAction::OpenClipboard),
        fb::ShortcutActionKind::CaptureRegion => Ok(ShortcutAction::CaptureRegion),
        fb::ShortcutActionKind::CloseWindow => Ok(ShortcutAction::CloseWindow),
        fb::ShortcutActionKind::MinimizeWindow => Ok(ShortcutAction::MinimizeWindow),
        fb::ShortcutActionKind::MinimizeAllWindows => Ok(ShortcutAction::MinimizeAllWindows),
        fb::ShortcutActionKind::ToggleMaximize => Ok(ShortcutAction::ToggleMaximize),
        fb::ShortcutActionKind::ToggleFullscreen => Ok(ShortcutAction::ToggleFullscreen),
        fb::ShortcutActionKind::ToggleWindowAlwaysOnTop => {
            Ok(ShortcutAction::ToggleWindowAlwaysOnTop)
        }
        fb::ShortcutActionKind::ReleasePointer => Ok(ShortcutAction::ReleasePointer),
        fb::ShortcutActionKind::LockScreen => Ok(ShortcutAction::LockScreen),
        fb::ShortcutActionKind::VolumeUp => Ok(ShortcutAction::VolumeUp),
        fb::ShortcutActionKind::VolumeDown => Ok(ShortcutAction::VolumeDown),
        fb::ShortcutActionKind::VolumeMute => Ok(ShortcutAction::VolumeMute),
        fb::ShortcutActionKind::BrightnessUp => Ok(ShortcutAction::BrightnessUp),
        fb::ShortcutActionKind::BrightnessDown => Ok(ShortcutAction::BrightnessDown),
        fb::ShortcutActionKind::NextKeyboardLayout => Ok(ShortcutAction::NextKeyboardLayout),
        fb::ShortcutActionKind::PreviousKeyboardLayout => {
            Ok(ShortcutAction::PreviousKeyboardLayout)
        }
        fb::ShortcutActionKind::OpenSettings => Ok(ShortcutAction::OpenSettings),
        fb::ShortcutActionKind::FocusLeft => Ok(ShortcutAction::FocusLeft),
        fb::ShortcutActionKind::FocusRight => Ok(ShortcutAction::FocusRight),
        fb::ShortcutActionKind::FocusUp => Ok(ShortcutAction::FocusUp),
        fb::ShortcutActionKind::FocusDown => Ok(ShortcutAction::FocusDown),
        fb::ShortcutActionKind::FocusNextMonitor => Ok(ShortcutAction::FocusNextMonitor),
        fb::ShortcutActionKind::FocusPreviousMonitor => Ok(ShortcutAction::FocusPreviousMonitor),
        fb::ShortcutActionKind::SwapLeft => Ok(ShortcutAction::SwapLeft),
        fb::ShortcutActionKind::SwapRight => Ok(ShortcutAction::SwapRight),
        fb::ShortcutActionKind::SwapUp => Ok(ShortcutAction::SwapUp),
        fb::ShortcutActionKind::SwapDown => Ok(ShortcutAction::SwapDown),
        fb::ShortcutActionKind::PreviousWorkspace => Ok(ShortcutAction::PreviousWorkspace),
        fb::ShortcutActionKind::NextWorkspace => Ok(ShortcutAction::NextWorkspace),
        fb::ShortcutActionKind::MoveToPreviousWorkspace => {
            Ok(ShortcutAction::MoveToPreviousWorkspace)
        }
        fb::ShortcutActionKind::MoveToNextWorkspace => Ok(ShortcutAction::MoveToNextWorkspace),
        fb::ShortcutActionKind::SwitchWorkspace1 => Ok(ShortcutAction::SwitchWorkspace1),
        fb::ShortcutActionKind::SwitchWorkspace2 => Ok(ShortcutAction::SwitchWorkspace2),
        fb::ShortcutActionKind::SwitchWorkspace3 => Ok(ShortcutAction::SwitchWorkspace3),
        fb::ShortcutActionKind::SwitchWorkspace4 => Ok(ShortcutAction::SwitchWorkspace4),
        fb::ShortcutActionKind::SwitchWorkspace5 => Ok(ShortcutAction::SwitchWorkspace5),
        fb::ShortcutActionKind::SwitchWorkspace6 => Ok(ShortcutAction::SwitchWorkspace6),
        fb::ShortcutActionKind::SwitchWorkspace7 => Ok(ShortcutAction::SwitchWorkspace7),
        fb::ShortcutActionKind::SwitchWorkspace8 => Ok(ShortcutAction::SwitchWorkspace8),
        fb::ShortcutActionKind::SwitchWorkspace9 => Ok(ShortcutAction::SwitchWorkspace9),
        fb::ShortcutActionKind::MoveToWorkspace1 => Ok(ShortcutAction::MoveToWorkspace1),
        fb::ShortcutActionKind::MoveToWorkspace2 => Ok(ShortcutAction::MoveToWorkspace2),
        fb::ShortcutActionKind::MoveToWorkspace3 => Ok(ShortcutAction::MoveToWorkspace3),
        fb::ShortcutActionKind::MoveToWorkspace4 => Ok(ShortcutAction::MoveToWorkspace4),
        fb::ShortcutActionKind::MoveToWorkspace5 => Ok(ShortcutAction::MoveToWorkspace5),
        fb::ShortcutActionKind::MoveToWorkspace6 => Ok(ShortcutAction::MoveToWorkspace6),
        fb::ShortcutActionKind::MoveToWorkspace7 => Ok(ShortcutAction::MoveToWorkspace7),
        fb::ShortcutActionKind::MoveToWorkspace8 => Ok(ShortcutAction::MoveToWorkspace8),
        fb::ShortcutActionKind::MoveToWorkspace9 => Ok(ShortcutAction::MoveToWorkspace9),
        fb::ShortcutActionKind::ScrollLayoutUp => Ok(ShortcutAction::ScrollLayoutUp),
        fb::ShortcutActionKind::ScrollLayoutDown => Ok(ShortcutAction::ScrollLayoutDown),
        _ => Err(WireError::Enumeration),
    }
}

fn decode_keyboard_settings(
    keyboard: fb::KeyboardConfiguration<'_>,
) -> Result<KeyboardSettings, WireError> {
    let layouts = keyboard.layouts().ok_or(WireError::Payload)?;
    let options = keyboard.options().ok_or(WireError::Payload)?;
    let mut decoded_layouts = Vec::with_capacity(layouts.len());
    for layout in layouts {
        if layout.display_name().is_some_and(|name| !name.is_empty()) {
            return Err(WireError::Payload);
        }
        decoded_layouts.push(KeyboardLayout {
            layout: layout.layout().ok_or(WireError::String)?.to_owned(),
            variant: layout.variant().unwrap_or_default().to_owned(),
        });
    }
    let decoded = KeyboardSettings {
        layouts: decoded_layouts,
        options: options.iter().map(str::to_owned).collect(),
        repeat_delay_ms: keyboard.repeat_delay_ms(),
        repeat_rate_hz: keyboard.repeat_rate_hz(),
    };
    decoded.validate().map_err(|_| WireError::Payload)?;
    Ok(decoded)
}

fn decode_notification_command(
    command: fb::DesktopNotificationCommand<'_>,
) -> Result<NotificationCommand, WireError> {
    if command.kind().variant_name().is_none() {
        return Err(WireError::Enumeration);
    }
    let notification_id = command.notification_id();
    if notification_id == 0 {
        return Err(WireError::Identity);
    }

    match command.kind() {
        fb::DesktopNotificationCommandKind::InvokeAction => {
            validate_required_string(command.action_key())?;
            Ok(NotificationCommand::InvokeAction {
                notification_id,
                action_key: command
                    .action_key()
                    .expect("validated notification action key")
                    .to_owned(),
            })
        }
        fb::DesktopNotificationCommandKind::Dismiss => {
            if command.action_key().is_some_and(|key| !key.is_empty()) {
                Err(WireError::String)
            } else {
                Ok(NotificationCommand::Dismiss { notification_id })
            }
        }
        fb::DesktopNotificationCommandKind::InvokeDefault => {
            if command.action_key().is_some_and(|key| !key.is_empty()) {
                Err(WireError::String)
            } else {
                Ok(NotificationCommand::InvokeDefault { notification_id })
            }
        }
        _ => Err(WireError::Enumeration),
    }
}

fn decode_xembed_tray_command(
    command: fb::XEmbedTrayCommand<'_>,
) -> Result<XEmbedTrayCommand, WireError> {
    if command.kind().variant_name().is_none() || command.window_id() == 0 {
        return Err(WireError::Identity);
    }
    let action = match command.kind() {
        fb::XEmbedTrayCommandKind::Activate => XEmbedTrayAction::Activate,
        fb::XEmbedTrayCommandKind::SecondaryActivate => XEmbedTrayAction::SecondaryActivate,
        fb::XEmbedTrayCommandKind::ContextMenu => XEmbedTrayAction::ContextMenu,
        _ => return Err(WireError::Enumeration),
    };
    Ok(XEmbedTrayCommand {
        action,
        window_id: command.window_id(),
        x: command.x(),
        y: command.y(),
    })
}

pub(super) fn validate_notification_event(event: &NotificationEvent) -> Result<(), WireError> {
    if event.notification_id == 0 {
        return Err(WireError::Identity);
    }
    match event.kind {
        NotificationEventKind::Closed => {
            if event.notification.is_some() || !(1..=4).contains(&event.close_reason) {
                return Err(WireError::Payload);
            }
        }
        NotificationEventKind::Added | NotificationEventKind::Replaced => {
            let notification = event.notification.as_ref().ok_or(WireError::Payload)?;
            if notification.id != event.notification_id || event.close_reason != 0 {
                return Err(WireError::Identity);
            }
            if notification.actions.len() > 16
                || notification.actions.iter().any(|action| {
                    action.key.is_empty()
                        || action.key.len() > MAX_STRING_BYTES
                        || action.label.len() > MAX_STRING_BYTES
                })
                || [
                    &notification.sender,
                    &notification.app_name,
                    &notification.app_icon,
                    &notification.summary,
                    &notification.body,
                    &notification.category,
                    &notification.desktop_entry,
                    &notification.image_path,
                    &notification.sound_name,
                    &notification.sound_file,
                ]
                .into_iter()
                .any(|value| value.len() > MAX_STRING_BYTES)
            {
                return Err(WireError::String);
            }
            if let Some(image) = notification.image_data.as_ref() {
                let expected_channels = if image.has_alpha { 4 } else { 3 };
                let required = (image.row_stride as usize)
                    .checked_mul(image.height as usize)
                    .ok_or(WireError::Count)?;
                if image.width == 0
                    || image.height == 0
                    || image.width > 4096
                    || image.height > 4096
                    || image.bits_per_sample != 8
                    || image.channels != expected_channels
                    || image.row_stride < image.width.saturating_mul(image.channels.into())
                    || required != image.data.len()
                    || required > 512 * 1024
                {
                    return Err(WireError::Count);
                }
            }
        }
    }
    Ok(())
}

fn decode_input_layout(
    layout: fb::InputLayout<'_>,
    decoded: &mut InputLayoutSnapshot,
    identities: &mut HashSet<u64>,
) -> Result<(), WireError> {
    let shell_regions = layout.shell_regions();
    let software_keyboard_regions = layout.software_keyboard_regions();
    let edge_swipe_regions = layout.edge_swipe_regions();
    let windows = layout.windows();
    let visible_surface_ids = layout.visible_surface_ids();
    if shell_regions.is_some_and(|regions| regions.len() > MAX_REGIONS)
        || software_keyboard_regions.is_some_and(|regions| regions.len() > MAX_REGIONS)
        || edge_swipe_regions.is_some_and(|regions| regions.len() > MAX_REGIONS)
        || windows.is_some_and(|regions| regions.len() > MAX_REGIONS)
        || visible_surface_ids.is_some_and(|ids| ids.len() > MAX_SURFACES)
    {
        return Err(WireError::Count);
    }

    decoded.epoch = layout.epoch();
    decoded.flags = layout.flags();
    decoded.shell_regions.clear();
    decoded.software_keyboard_regions.clear();
    decoded.edge_swipe_regions.clear();
    decoded.windows.clear();
    decoded.visible_surface_ids.clear();
    identities.clear();

    if let Some(regions) = shell_regions {
        decoded.shell_regions.reserve(regions.len());
        for index in 0..regions.len() {
            decoded
                .shell_regions
                .push(decode_input_rect(regions.get(index))?);
        }
    }

    if let Some(regions) = software_keyboard_regions {
        decoded.software_keyboard_regions.reserve(regions.len());
        for index in 0..regions.len() {
            decoded
                .software_keyboard_regions
                .push(decode_input_rect(regions.get(index))?);
        }
    }

    if let Some(regions) = edge_swipe_regions {
        decoded.edge_swipe_regions.reserve(regions.len());
        for region in regions.iter() {
            let edge = match region.edge() {
                fb::InputEdge::Left => InputEdge::Left,
                fb::InputEdge::Right => InputEdge::Right,
                fb::InputEdge::Top => InputEdge::Top,
                fb::InputEdge::Bottom => InputEdge::Bottom,
                _ => return Err(WireError::Payload),
            };
            decoded.edge_swipe_regions.push(EdgeSwipeRegion {
                rect: decode_input_rect(region.rect())?,
                edge,
            });
        }
    }

    if let Some(windows) = windows {
        decoded.windows.reserve(windows.len());
        identities.reserve(windows.len());
        let mut previous: Option<(i32, u64)> = None;
        for index in 0..windows.len() {
            let window = windows.get(index);
            if window.object_id() == 0 || window.surface_id() == 0 || window.window_id() == 0 {
                return Err(WireError::Identity);
            }
            if !identities.insert(window.surface_id()) {
                return Err(WireError::Identity);
            }
            if previous.is_some_and(|(z, surface_id)| {
                z < window.z() || (z == window.z() && surface_id < window.surface_id())
            }) {
                return Err(WireError::Ordering);
            }
            let rect = decode_input_rect(window.rect())?;
            let source_rect = decode_input_rect(window.source_rect())?;
            decoded.windows.push(InputWindowRegion {
                object_id: window.object_id(),
                surface_id: window.surface_id(),
                window_id: window.window_id(),
                rect,
                source_rect,
                z: window.z(),
                flags: window.flags(),
            });
            previous = Some((window.z(), window.surface_id()));
        }
    }

    identities.clear();
    if let Some(visible_surface_ids) = visible_surface_ids {
        decoded
            .visible_surface_ids
            .reserve(visible_surface_ids.len());
        identities.reserve(visible_surface_ids.len());
        for index in 0..visible_surface_ids.len() {
            let surface_id = visible_surface_ids.get(index);
            if surface_id == 0 || !identities.insert(surface_id) {
                return Err(WireError::Identity);
            }
            decoded.visible_surface_ids.push(surface_id);
        }
    }

    Ok(())
}

fn decode_input_rect(rect: &fb::WireRect) -> Result<InputRect, WireError> {
    let rect = InputRect {
        x: rect.x(),
        y: rect.y(),
        width: rect.width(),
        height: rect.height(),
    };
    if !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.width.is_finite()
        || !rect.height.is_finite()
        || rect.width <= 0.0
        || rect.height <= 0.0
    {
        return Err(WireError::Geometry);
    }
    Ok(rect)
}

/// A shell decision about a desktop pet. Whether the pet accepts it is
/// native's to check against live state; this checks only its form.
fn decode_pet_request(request: fb::PetRequest<'_>) -> Result<WindowCommand, WireError> {
    let pet_id = request.pet_id();
    if pet_id == 0 {
        return Err(WireError::Identity);
    }
    match request.kind() {
        fb::PetRequestKind::Hold => {
            let hold = match request.window_id() {
                0 => None,
                window_id => {
                    let share = request.share();
                    if !share.is_finite() || !(0.0..=1.0).contains(&share) {
                        return Err(WireError::Geometry);
                    }
                    Some((window_id, request.hold(), share))
                }
            };
            Ok(WindowCommand::HoldPet { pet_id, hold })
        }
        fb::PetRequestKind::Carried => {
            let (velocity_x, velocity_y) = (request.velocity_x(), request.velocity_y());
            if !velocity_x.is_finite() || !velocity_y.is_finite() {
                return Err(WireError::Geometry);
            }
            Ok(WindowCommand::CarryPet {
                pet_id,
                velocity_x,
                velocity_y,
            })
        }
        _ => Err(WireError::Enumeration),
    }
}

fn validate_widget_token(value: Option<&str>, max_bytes: usize) -> Result<String, WireError> {
    let value = value.ok_or(WireError::String)?;
    if value.is_empty() || value.len() > max_bytes || value.contains('\0') {
        return Err(WireError::String);
    }
    Ok(value.to_owned())
}

fn decode_widget_state(state: fb::WidgetState) -> Result<WidgetState, WireError> {
    match state {
        fb::WidgetState::Frozen => Ok(WidgetState::Frozen),
        fb::WidgetState::Live => Ok(WidgetState::Live),
        _ => Err(WireError::Enumeration),
    }
}

fn decode_widget_sizes(
    sizes: Option<flatbuffers::Vector<'_, flatbuffers::ForwardsUOffset<fb::WidgetSize<'_>>>>,
) -> Result<Vec<WidgetSize>, WireError> {
    let Some(sizes) = sizes else {
        return Ok(Vec::new());
    };
    if sizes.len() > MAX_WIDGET_SIZES {
        return Err(WireError::Count);
    }
    let mut out = Vec::with_capacity(sizes.len());
    for size in sizes.iter() {
        let width = size.width();
        let height = size.height();
        if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
            return Err(WireError::Geometry);
        }
        out.push(WidgetSize { width, height });
    }
    Ok(out)
}

fn decode_widget_monitor_id(raw: i64) -> Result<Option<i64>, WireError> {
    if raw == -1 {
        Ok(None)
    } else if raw >= 0 {
        Ok(Some(raw))
    } else {
        Err(WireError::Identity)
    }
}

fn decode_widget_instance_spec(
    spec: fb::WidgetInstanceSpec<'_>,
) -> Result<WidgetInstanceSpec, WireError> {
    let instance_id = validate_widget_token(spec.instance_id(), MAX_WIDGET_ID_BYTES)?;
    let provider_id = validate_widget_token(spec.provider_id(), MAX_WIDGET_ID_BYTES)?;
    let kind = validate_widget_token(spec.kind(), MAX_WIDGET_KIND_BYTES)?;
    let width = spec.width();
    let height = spec.height();
    if width > 16_384 || height > 16_384 {
        return Err(WireError::Geometry);
    }
    let sizes = decode_widget_sizes(spec.sizes())?;
    let state = decode_widget_state(spec.state())?;
    let monitor_id = decode_widget_monitor_id(spec.monitor_id())?;
    if spec.appearance_flags() & !WIDGET_APPEARANCE_ON_LIGHT_BACKGROUND != 0 {
        return Err(WireError::Flags);
    }
    Ok(WidgetInstanceSpec {
        instance_id,
        provider_id,
        kind,
        width,
        height,
        sizes,
        state,
        appearance_flags: spec.appearance_flags(),
        monitor_id,
    })
}

fn decode_widget_request(request: fb::WidgetRequest<'_>) -> Result<WidgetCommand, WireError> {
    match request.kind() {
        fb::WidgetRequestKind::SyncInstances => {
            let mut instances = Vec::new();
            if let Some(list) = request.instances() {
                if list.len() > MAX_WIDGETS {
                    return Err(WireError::Count);
                }
                let mut seen = set_with_capacity(list.len());
                instances.reserve(list.len());
                for item in list.iter() {
                    let spec = decode_widget_instance_spec(item)?;
                    if !seen.insert(spec.instance_id.clone()) {
                        return Err(WireError::Identity);
                    }
                    instances.push(spec);
                }
            }
            Ok(WidgetCommand::SyncInstances {
                authoritative: request.authoritative(),
                instances,
            })
        }
        fb::WidgetRequestKind::CreateInstance => {
            let spec = request.instance().ok_or(WireError::Payload)?;
            Ok(WidgetCommand::CreateInstance {
                instance: decode_widget_instance_spec(spec)?,
            })
        }
        fb::WidgetRequestKind::Configure => {
            let instance_id = validate_widget_token(request.instance_id(), MAX_WIDGET_ID_BYTES)?;
            let width = request.width();
            let height = request.height();
            if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
                return Err(WireError::Geometry);
            }
            let monitor_id = decode_widget_monitor_id(request.monitor_id())?;
            Ok(WidgetCommand::Configure {
                instance_id,
                width,
                height,
                monitor_id,
            })
        }
        fb::WidgetRequestKind::UpdateSizes => {
            let instance_id = validate_widget_token(request.instance_id(), MAX_WIDGET_ID_BYTES)?;
            let sizes = decode_widget_sizes(request.sizes())?;
            Ok(WidgetCommand::UpdateSizes { instance_id, sizes })
        }
        fb::WidgetRequestKind::SetState => {
            let instance_id = validate_widget_token(request.instance_id(), MAX_WIDGET_ID_BYTES)?;
            let state = decode_widget_state(request.state())?;
            let monitor_id = decode_widget_monitor_id(request.monitor_id())?;
            Ok(WidgetCommand::SetState {
                instance_id,
                state,
                monitor_id,
            })
        }
        fb::WidgetRequestKind::SetAppearance => {
            let instance_id = validate_widget_token(request.instance_id(), MAX_WIDGET_ID_BYTES)?;
            let flags = request.appearance_flags();
            if flags & !WIDGET_APPEARANCE_ON_LIGHT_BACKGROUND != 0 {
                return Err(WireError::Flags);
            }
            Ok(WidgetCommand::SetAppearance { instance_id, flags })
        }
        fb::WidgetRequestKind::Reconfigure => {
            let instance_id = validate_widget_token(request.instance_id(), MAX_WIDGET_ID_BYTES)?;
            Ok(WidgetCommand::Reconfigure { instance_id })
        }
        fb::WidgetRequestKind::Remove => {
            let instance_id = validate_widget_token(request.instance_id(), MAX_WIDGET_ID_BYTES)?;
            Ok(WidgetCommand::Remove { instance_id })
        }
        fb::WidgetRequestKind::RequestPreview => {
            let provider_id = validate_widget_token(request.provider_id(), MAX_WIDGET_ID_BYTES)?;
            let widget_kind = validate_widget_token(request.widget_kind(), MAX_WIDGET_KIND_BYTES)?;
            let width = request.width();
            let height = request.height();
            let scale_120 = request.scale_120();
            if width == 0 || height == 0 || width > 2048 || height > 2048 || scale_120 == 0 {
                return Err(WireError::Geometry);
            }
            Ok(WidgetCommand::RequestPreview {
                provider_id,
                widget_kind,
                width,
                height,
                scale_120,
                serial: request.serial(),
            })
        }
        fb::WidgetRequestKind::RefreshCatalog => {
            let provider_id = match request.provider_id() {
                Some(id) if !id.is_empty() => {
                    if id.len() > MAX_WIDGET_ID_BYTES || id.contains('\0') {
                        return Err(WireError::String);
                    }
                    Some(id.to_owned())
                }
                _ => None,
            };
            Ok(WidgetCommand::RefreshCatalog { provider_id })
        }
        fb::WidgetRequestKind::ClaimTouch => {
            let widget_id = request.widget_id();
            if widget_id == 0 {
                return Err(WireError::Identity);
            }
            Ok(WidgetCommand::ClaimTouch { widget_id })
        }
        _ => Err(WireError::Enumeration),
    }
}
