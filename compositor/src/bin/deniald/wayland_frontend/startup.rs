//! Wayland protocol globals, seat construction, and listener startup.

use super::*;

/// Largest outgoing buffer per client: several seconds of 1000 Hz input.
const CLIENT_MAX_BUFFER_BYTES: usize = 1024 * 1024;

/// The session configuration a frontend starts with.
pub(crate) struct FrontendConfig {
    pub(crate) xwayland_enabled: bool,
    pub(crate) work_area: crate::options::WorkAreaOptions,
    pub(crate) scrolling_layout_axes: BTreeMap<String, ScrollingLayoutAxis>,
    pub(crate) settings: SettingsManager,
    pub(crate) shortcuts: ShortcutManager,
}

impl WaylandFrontend {
    pub fn new(
        event_loop: &mut EventLoop<'static, RuntimeState>,
        snapshot: &TopologySnapshot,
        session: LibSeatSession,
        seat_name: &str,
        display_device: DrmDeviceFd,
        render_device: DrmDeviceFd,
        config: FrontendConfig,
    ) -> Result<Self, Box<dyn Error>> {
        let FrontendConfig {
            xwayland_enabled,
            work_area,
            scrolling_layout_axes,
            settings,
            shortcuts,
        } = config;
        let display = Display::<RuntimeState>::new()?;
        let display_handle = display.handle();
        // A 1000 Hz mouse sends about 16 KiB of motion events a second. The
        // 4 KiB default disconnects a client that stops reading for a moment;
        // the buffer grows only while a client lags, so others pay nothing.
        display_handle.set_default_max_buffer_size(CLIENT_MAX_BUFFER_BYTES);
        let loop_handle = event_loop.handle();
        let compositor_state = CompositorState::new_v6::<RuntimeState>(&display_handle);
        let xdg_shell_state = XdgShellState::new::<RuntimeState>(&display_handle);
        let xdg_foreign_state = XdgForeignState::new::<RuntimeState>(&display_handle);
        let layer_shell_state = WlrLayerShellState::new::<RuntimeState>(&display_handle);
        let xdg_activation_state = XdgActivationState::new::<RuntimeState>(&display_handle);
        let relative_pointer_manager_state =
            RelativePointerManagerState::new::<RuntimeState>(&display_handle);
        let pointer_constraints_state =
            PointerConstraintsState::new::<RuntimeState>(&display_handle);
        let viewporter_state = ViewporterState::new::<RuntimeState>(&display_handle);
        let single_pixel_buffer_state =
            SinglePixelBufferState::new::<RuntimeState>(&display_handle);
        let alpha_modifier_state = AlphaModifierState::new::<RuntimeState>(&display_handle);
        let fractional_scale_manager_state =
            FractionalScaleManagerState::new::<RuntimeState>(&display_handle);
        let xdg_decoration_state = XdgDecorationState::new::<RuntimeState>(&display_handle);
        let cursor_shape_state = CursorShapeManagerState::new::<RuntimeState>(&display_handle);
        let tablet_manager_state = TabletManagerState::new::<RuntimeState>(&display_handle);
        let presentation = presentation::PresentationTracker::new(&display_handle);
        #[cfg(feature = "flutter")]
        let frame_timeline = frame_timeline::FrameTimelineManager::new(&display_handle);
        #[cfg(feature = "flutter")]
        insets::init(&display_handle);
        #[cfg(feature = "flutter")]
        exact_placement::init(&display_handle);
        #[cfg(feature = "flutter")]
        pet::init(&display_handle);
        #[cfg(feature = "flutter")]
        crate::fingerprint_presentation::init(&display_handle);
        #[cfg(feature = "flutter")]
        crate::fingerprint_verify::init(&display_handle);
        #[cfg(feature = "flutter")]
        crate::user_verify::init(&display_handle);
        #[cfg(feature = "flutter")]
        let idle_inhibitors = IdleInhibitors::new(&display_handle);
        #[cfg(feature = "flutter")]
        let idle_notifier = idle_notify::new(&display_handle, loop_handle.clone());
        let output_power = OutputPowerManager::new(&display_handle);
        let shortcuts_inhibit =
            shortcuts_inhibit::ShortcutsInhibit::new(&display_handle, &loop_handle)?;
        let input_timestamps = input_timestamps::InputTimestamps::new(&display_handle);
        let gamma_control = gamma_control::GammaControlManager::new(&display_handle);
        let color_management = color_management::ColorManagement::new(&display_handle);
        let screencopy = screencopy::ScreencopyManager::new(&display_handle);
        let text_input = TextInputManager::new(&display_handle);
        let input_method = InputMethodManager::new(&display_handle);
        let shm_state = ShmState::new::<RuntimeState>(&display_handle, vec![]);
        let dmabuf_state = DmabufState::new();
        // Syncobjs belong on a capable render device, which can be separate
        // from the KMS device. Keep the display device as a fallback only.
        let syncobj_device =
            select_syncobj_device(&render_device, &display_device, supports_syncobj_eventfd);
        let drm_syncobj_state = if let Some(syncobj_device) = syncobj_device {
            info!("advertising linux-drm-syncobj-v1 explicit synchronization");
            Some(DrmSyncobjState::new::<RuntimeState>(
                &display_handle,
                syncobj_device.clone(),
            ))
        } else {
            warn!("DRM syncobj eventfd is unavailable; retaining implicit DMA-BUF synchronization");
            None
        };
        let output_manager_state =
            OutputManagerState::new_with_xdg_output::<RuntimeState>(&display_handle);
        let data_device_state = DataDeviceState::new::<RuntimeState>(&display_handle);
        // Clipboard owners such as wl-copy must be able to publish without
        // manufacturing a focused helper surface just to obtain an input
        // serial. Advertise both the standardized protocol and its widely
        // deployed wlroots predecessor so current and older tools work.
        let ext_data_control_state =
            ExtDataControlState::new::<RuntimeState, _>(&display_handle, None, |_| true);
        let wlr_data_control_state =
            WlrDataControlState::new::<RuntimeState, _>(&display_handle, None, |_| true);
        let mut seat_state = SeatState::new();
        let mut seat = seat_state.new_wl_seat(&display_handle, "seat0");
        let window_layout_kind = settings.window_layout_kind();
        let default_column_width = settings.scrolling_layout_default_column_width();
        #[cfg(feature = "flutter")]
        let workspace_settings = settings.workspace_settings();
        let keyboard = settings.keyboard();
        let keyboard_layout_names = keyboard.compiled_layout_names()?;
        let xkb_names = keyboard.xkb_names();
        #[cfg(feature = "flutter")]
        let flutter_compose = flutter_compose_state();
        // Supplying every field explicitly makes the compositor configuration
        // independent of XKB_DEFAULT_* inherited from a display manager.
        seat.add_keyboard(
            XkbConfig {
                rules: "evdev",
                model: "pc105",
                layout: &xkb_names.layout,
                variant: &xkb_names.variant,
                options: Some(xkb_names.options),
            },
            i32::try_from(keyboard.repeat_delay_ms)?,
            i32::try_from(keyboard.repeat_rate_hz)?,
        )?;
        seat.add_pointer();
        seat.add_touch_with_default_grab(|| Box::new(denial_core::touch_grab::DefaultTouchGrab));
        let popups = PopupManager::default();
        let mut space = Space::default();

        let logical_bounds = snapshot.logical_bounds.ok_or("Wayland topology is empty")?;
        let desktop_bounds = smithay::utils::Rectangle::new(
            (
                logical_bounds.x.round() as i32,
                logical_bounds.y.round() as i32,
            )
                .into(),
            (
                logical_bounds.width.round().max(1.0) as i32,
                logical_bounds.height.round().max(1.0) as i32,
            )
                .into(),
        );
        let initial_pointer_location = Point::from((
            f64::from(desktop_bounds.loc.x) + f64::from(desktop_bounds.size.w) / 2.0,
            f64::from(desktop_bounds.loc.y) + f64::from(desktop_bounds.size.h) / 2.0,
        ));
        let touch_bounds = snapshot
            .outputs
            .first()
            .map(|output| {
                let rect = output.logical_rect();
                Rectangle::new(
                    (rect.x.round() as i32, rect.y.round() as i32).into(),
                    (
                        rect.width.round().max(1.0) as i32,
                        rect.height.round().max(1.0) as i32,
                    )
                        .into(),
                )
            })
            .unwrap_or(desktop_bounds);
        let touch_transform = snapshot
            .outputs
            .first()
            .map(|output| output.transform)
            .unwrap_or(OutputTransform::Normal);

        let atlas = AtlasPlan::for_snapshot(snapshot).ok_or("Wayland topology has no atlas")?;
        let mut outputs = Vec::with_capacity(snapshot.outputs.len());
        for spec in &snapshot.outputs {
            let capture = atlas
                .outputs
                .iter()
                .find(|output| output.id == spec.id)
                .ok_or("Wayland output is missing from the atlas plan")?;
            let output = Output::new(
                spec.name.clone(),
                output_metadata::resolve(
                    output_metadata::read(&display_device, spec.id, &spec.name),
                    None,
                    &spec.name,
                ),
            );
            configure_output(&output, spec)?;
            let global = output.create_global::<RuntimeState>(&display_handle);
            space.map_output(&output, (spec.position.x, spec.position.y));
            outputs.push(WaylandOutput {
                id: spec.id,
                connector: spec.name.clone(),
                transform: spec.transform,
                output,
                global,
                logical_geometry: output_logical_bounds(spec),
                capture_source: Rectangle::from_size(
                    (
                        i32::try_from(capture.pixel_size.width)?,
                        i32::try_from(capture.pixel_size.height)?,
                    )
                        .into(),
                ),
                capture_size: (
                    i32::try_from(capture.pixel_size.width)?,
                    i32::try_from(capture.pixel_size.height)?,
                )
                    .into(),
                powered: true,
            });
        }
        let pointer_location = super::scene_input::constrain_pointer_to_outputs(
            initial_pointer_location,
            outputs.iter().map(|output| output.logical_geometry),
        )
        .ok_or("Wayland topology has no pointer-accessible output")?;

        #[cfg(feature = "flutter")]
        let shm_snapshot_budget_bytes =
            shm_cache_budget_for_atlas(atlas.pixel_size.width, atlas.pixel_size.height);
        let atlas_mode = Mode {
            size: (
                i32::try_from(atlas.pixel_size.width)?,
                i32::try_from(atlas.pixel_size.height)?,
            )
                .into(),
            refresh: snapshot
                .outputs
                .iter()
                .map(|output| output.refresh_millihz)
                .max()
                .map(i32::try_from)
                .transpose()?
                .unwrap_or(60_000),
        };
        let atlas_output = Output::new(
            "denial-atlas".into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Denial".into(),
                model: "Shared scene atlas".into(),
                serial_number: "internal".into(),
            },
        );
        atlas_output.change_current_state(
            Some(atlas_mode),
            Some(Transform::Normal),
            Some(Scale::Fractional(
                atlas.engine_scale_120 as f64 / denial_core::topology::SCALE_BASE as f64,
            )),
            Some(
                (
                    atlas.logical_origin.0.round() as i32,
                    atlas.logical_origin.1.round() as i32,
                )
                    .into(),
            ),
        );
        atlas_output.set_preferred(atlas_mode);
        space.map_output(
            &atlas_output,
            (
                atlas.logical_origin.0.round() as i32,
                atlas.logical_origin.1.round() as i32,
            ),
        );
        let damage_tracker = OutputDamageTracker::from_output(&atlas_output);
        let atlas_origin = Point::from(atlas.logical_origin);
        let atlas_scale = atlas.engine_scale_120 as f64 / denial_core::topology::SCALE_BASE as f64;
        let atlas_size = Size::from((
            i32::try_from(atlas.pixel_size.width)?,
            i32::try_from(atlas.pixel_size.height)?,
        ));

        let client_budget = Arc::new(WaylandClientBudget::default());
        let socket_name = init_listener(display, event_loop, client_budget)?;
        let xwayland = xwayland::XWaylandState::start(
            xwayland_enabled,
            event_loop,
            &display_handle,
            atlas.engine_scale_120,
            &settings,
        )?;
        let window_placement_path = default_state_path();
        let window_placements = match WindowPlacementStore::load(window_placement_path.clone()) {
            Ok(store) => store,
            Err(error) => {
                warn!(
                    %error,
                    path = ?window_placement_path,
                    "could not load saved window placements; starting with an empty store"
                );
                WindowPlacementStore::empty(window_placement_path)
            }
        };
        if window_placements.len() > 0 {
            info!(
                placements = window_placements.len(),
                "loaded saved window placements"
            );
        }
        let libinput = init_libinput(event_loop, session.clone(), seat_name)?;
        #[cfg(feature = "flutter")]
        let input_rescan = super::input_hotplug::init(event_loop, &session)?;
        let mut frontend = Self {
            output_metadata_device: display_device,
            start_time: Instant::now(),
            socket_name,
            loop_handle,
            display_handle,
            space,
            compositor_state,
            xdg_shell_state,
            xdg_foreign_state,
            xdg_activation_state,
            attention: Vec::new(),
            xwayland,
            _relative_pointer_manager_state: relative_pointer_manager_state,
            _pointer_constraints_state: pointer_constraints_state,
            _viewporter_state: viewporter_state,
            _single_pixel_buffer_state: single_pixel_buffer_state,
            _alpha_modifier_state: alpha_modifier_state,
            _fractional_scale_manager_state: fractional_scale_manager_state,
            _xdg_decoration_state: xdg_decoration_state,
            _cursor_shape_state: cursor_shape_state,
            _tablet_manager_state: tablet_manager_state,
            shm_state,
            dmabuf_state,
            drm_syncobj_state,
            dmabuf_global: None,
            dmabuf_render_node: None,
            pending_dmabuf_imports: Vec::new(),
            dmabuf_import_queue_saturated: false,
            destroyed_buffers_unpruned: false,
            buffered_surfaces: HashSet::new(),
            #[cfg(feature = "flutter")]
            surface_shm_frames: HashMap::new(),
            #[cfg(feature = "flutter")]
            shm_snapshot_pool: Arc::new(ShmSnapshotPool::new_for_device(render_device.clone())),
            #[cfg(feature = "flutter")]
            shm_snapshot_bytes: 0,
            #[cfg(feature = "flutter")]
            shm_snapshot_budget_bytes,
            #[cfg(feature = "flutter")]
            next_shm_revision: 1,
            #[cfg(feature = "flutter")]
            pending_surface_commits: HashMap::new(),
            #[cfg(feature = "flutter")]
            committed_surfaces_scratch: Vec::new(),
            #[cfg(feature = "flutter")]
            published_surface_ids_scratch: Vec::new(),
            #[cfg(feature = "flutter")]
            scene_windows_scratch: Vec::new(),
            #[cfg(feature = "flutter")]
            scene_textures_scratch: Vec::new(),
            #[cfg(feature = "flutter")]
            scene_popups_scratch: Vec::new(),
            #[cfg(feature = "flutter")]
            scene_surface_windows: HashMap::new(),
            #[cfg(feature = "flutter")]
            scene_surface_windows_scratch: HashMap::new(),
            #[cfg(feature = "flutter")]
            scene_layer_surface_roots: HashSet::new(),
            #[cfg(feature = "flutter")]
            scene_layer_surface_roots_scratch: HashSet::new(),
            window_membership_scratch: Vec::new(),
            #[cfg(feature = "flutter")]
            output_window_membership: OutputWindowMembership::default(),
            #[cfg(feature = "flutter")]
            pending_frame_callback_windows: HashSet::new(),
            #[cfg(feature = "flutter")]
            hidden_surface_frames: HashMap::new(),
            #[cfg(feature = "flutter")]
            minimized_windows: Default::default(),
            #[cfg(feature = "flutter")]
            pending_layer_frame_callback_roots: HashSet::new(),
            #[cfg(feature = "flutter")]
            parked_wallpaper_frame_roots: HashSet::new(),
            #[cfg(feature = "flutter")]
            pending_input_method_frame_callbacks: HashSet::new(),
            #[cfg(feature = "flutter")]
            local_windows: LocalFlutterWindows::default(),
            #[cfg(feature = "flutter")]
            pending_shm_snapshots: HashSet::new(),
            #[cfg(feature = "flutter")]
            surface_buffer_revisions: HashMap::new(),
            #[cfg(feature = "flutter")]
            surface_damage_commits: std::sync::Mutex::default(),
            #[cfg(feature = "flutter")]
            next_buffer_revision: 1,
            surface_ids: HashMap::new(),
            surfaces_by_id: HashMap::new(),
            next_surface_id: 1,
            window_registry: WindowRegistry::default(),
            window_layout: {
                let mut layout = create_window_layout(window_layout_kind);
                layout.set_default_column_fraction(default_column_width);
                layout
            },
            #[cfg(feature = "flutter")]
            workspace_drop_preview: None,
            #[cfg(feature = "flutter")]
            input_layout: None,
            #[cfg(feature = "flutter")]
            shell_keyboard_focus: None,
            #[cfg(feature = "flutter")]
            input_root_ids: HashMap::new(),
            #[cfg(feature = "flutter")]
            input_visibility_known: false,
            #[cfg(feature = "flutter")]
            sampled_surface_ids: HashSet::new(),
            #[cfg(feature = "flutter")]
            client_input_route_cache: None,
            #[cfg(feature = "flutter")]
            client_pointer_capture: None,
            #[cfg(feature = "flutter")]
            pointer_constraint_escape: input::PointerConstraintEscape::default(),
            #[cfg(feature = "flutter")]
            client_pointer_buttons: HashSet::new(),
            #[cfg(feature = "flutter")]
            retired_pointer_buttons: HashSet::new(),
            #[cfg(feature = "flutter")]
            client_pointer_presses: Vec::new(),
            #[cfg(feature = "flutter")]
            client_popup_grab: None,
            #[cfg(feature = "flutter")]
            flutter_pointer_press: None,
            #[cfg(feature = "flutter")]
            shell_window_grab_active: false,
            #[cfg(feature = "flutter")]
            flutter_touch_press: None,
            #[cfg(feature = "flutter")]
            shell_touch_grab_slot: None,
            shell_frames: ShellFrames::default(),
            output_shell_frames: std::collections::HashMap::new(),
            #[cfg(feature = "flutter")]
            shell_frames_declared: false,
            #[cfg(feature = "flutter")]
            clipboard_drag_active: false,
            #[cfg(feature = "flutter")]
            client_drag_active: false,
            #[cfg(feature = "flutter")]
            shell_drops: Default::default(),
            #[cfg(feature = "flutter")]
            drag_icon: None,
            #[cfg(feature = "flutter")]
            drag_icon_offset: Point::from((0, 0)),
            #[cfg(feature = "flutter")]
            pending_drag_icon: false,
            #[cfg(feature = "flutter")]
            pending_drag_frame_callback_roots: HashSet::new(),
            #[cfg(feature = "flutter")]
            compositor_pointer_grab_active: false,
            wayland_pointer_buttons: HashSet::new(),
            #[cfg(feature = "flutter")]
            routed_pointer_target: RoutedPointerTarget::Flutter,
            #[cfg(feature = "flutter")]
            pointer_cursor_visible: false,
            #[cfg(feature = "flutter")]
            pending_cursor_state: Some(CursorPublication::Hidden),
            #[cfg(feature = "flutter")]
            published_cursor_state: None,
            #[cfg(feature = "flutter")]
            pending_cursor_metadata: false,
            #[cfg(feature = "flutter")]
            pending_cursor_buffer_surface_ids: HashSet::new(),
            #[cfg(feature = "flutter")]
            cursor_state_layers_scratch: Vec::new(),
            #[cfg(feature = "flutter")]
            cursor_state_textures_scratch: Vec::new(),
            #[cfg(feature = "flutter")]
            pending_cursor_frame_callback_roots: HashSet::new(),
            #[cfg(feature = "flutter")]
            cursor_output: None,
            #[cfg(feature = "flutter")]
            cursor_output_scale: None,
            #[cfg(feature = "flutter")]
            pending_cursor_position: None,
            #[cfg(feature = "flutter")]
            flutter_touch_slots: HashSet::new(),
            #[cfg(feature = "flutter")]
            client_touch_routes: HashMap::new(),
            #[cfg(feature = "flutter")]
            edge_swipe_candidates: HashMap::new(),
            #[cfg(feature = "flutter")]
            client_touch_frame_pending: false,
            #[cfg(feature = "flutter")]
            touch_gestures: touch_gestures::TouchGestureState::default(),
            #[cfg(feature = "flutter")]
            flutter_keyboard_keys: HashSet::new(),
            #[cfg(feature = "flutter")]
            shell_keyboard_keys: HashSet::new(),
            #[cfg(feature = "flutter")]
            flutter_compose,
            #[cfg(feature = "flutter")]
            flutter_repeat_key: None,
            #[cfg(feature = "flutter")]
            cursor_entered_window: None,
            #[cfg(feature = "flutter")]
            eis_connections: Vec::new(),
            #[cfg(feature = "flutter")]
            flutter_repeat_generation: 0,
            #[cfg(feature = "flutter")]
            flutter_repeat_token: None,
            retired_keyboard_keys: HashSet::new(),
            #[cfg(feature = "flutter")]
            workspaces_enabled: workspace_settings.enabled,
            #[cfg(feature = "flutter")]
            workspace_count: workspace_settings.count,
            #[cfg(feature = "flutter")]
            active_workspaces: snapshot
                .outputs
                .iter()
                .map(|output| (output.id, 1))
                .collect(),
            #[cfg(feature = "flutter")]
            workspace_focus_history: HashMap::new(),
            window_placements,
            #[cfg(feature = "flutter")]
            window_rules: Vec::new(),
            _output_manager_state: output_manager_state,
            seat_state,
            data_device_state,
            ext_data_control_state,
            wlr_data_control_state,
            popups,
            seat,
            session,
            layer_shell_state,
            libinput,
            #[cfg(feature = "flutter")]
            input_rescan,
            settings,
            shortcuts,
            keyboard_layout_names,
            active_keyboard_layout: 0,
            keyboard_configuration_changed: false,
            presentation,
            #[cfg(feature = "flutter")]
            frame_timeline,
            #[cfg(feature = "flutter")]
            pets: Default::default(),
            #[cfg(feature = "flutter")]
            mobile_shell: denial_core::environment::var("DENIAL_SHELL_PROFILE").as_deref()
                == Ok("mobile"),
            #[cfg(feature = "flutter")]
            last_press_output: None,
            #[cfg(feature = "flutter")]
            idle_inhibitors,
            #[cfg(feature = "flutter")]
            idle_inhibition_dirty: true,
            #[cfg(feature = "flutter")]
            charge_hold_dirty: true,
            #[cfg(feature = "flutter")]
            idle_inhibition_cached: false,
            #[cfg(feature = "flutter")]
            idle_notifier,
            output_power,
            shortcuts_inhibit,
            input_timestamps,
            gamma_control,
            color_management,
            screencopy,
            text_input,
            #[cfg(feature = "flutter")]
            keyboard_insets: Default::default(),
            input_method,
            outputs,
            scrolling_layout_axes,
            work_area,
            ticker_output: snapshot.ticker,
            atlas_output,
            damage_tracker,
            next_window_offset: 48,
            desktop_bounds,
            #[cfg(feature = "flutter")]
            input_deck_output: None,
            touch_bounds,
            touch_transform,
            tablet_output_mappings: HashMap::new(),
            pointer_location,
            pointer_frame_has_relative: false,
            cursor_status: CursorImageStatus::default_named(),
            atlas_origin,
            atlas_scale,
            atlas_size,
        };
        frontend.refresh_color_outputs();
        Ok(frontend)
    }
}

fn select_syncobj_device<'a, T>(
    render_device: &'a T,
    display_device: &'a T,
    mut supports: impl FnMut(&T) -> bool,
) -> Option<&'a T> {
    if supports(render_device) {
        Some(render_device)
    } else if supports(display_device) {
        Some(display_device)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::select_syncobj_device;

    #[test]
    fn syncobj_device_prefers_capable_render_then_capable_display() {
        for (render_capable, display_capable, expected) in [
            (true, true, Some("render")),
            (true, false, Some("render")),
            (false, true, Some("display")),
            (false, false, None),
        ] {
            let render = ("render", render_capable);
            let display = ("display", display_capable);
            let mut probes = Vec::new();
            let selected = select_syncobj_device(&render, &display, |device| {
                probes.push(device.0);
                device.1
            });
            assert_eq!(selected.map(|device| device.0), expected);
            // A capable render device needs no display-device probe.
            assert_eq!(
                probes,
                if render_capable {
                    vec!["render"]
                } else {
                    vec!["render", "display"]
                }
            );
        }
    }

    #[test]
    fn syncobj_device_preserves_same_device_selection_and_implicit_fallback() {
        for capable in [true, false] {
            let selected = select_syncobj_device(&capable, &capable, |device| *device);
            assert_eq!(selected, capable.then_some(&capable));
        }
    }
}
