//! Shared calloop state and bounded cross-stage event queues.

use super::*;
use denial_stagecraft::fast_map::{FastHashMap as HashMap, FastHashSet as HashSet};

/// Requests from the control socket, each waiting for its stage of the loop.
#[derive(Default)]
pub(super) struct ControlRequests {
    pub(super) output_applies: VecDeque<PendingOutputApply>,
    pub(super) output_confirmations: VecDeque<PendingOutputConfirmation>,
    pub(super) settings: VecDeque<PendingSettingsControl>,
    pub(super) system: VecDeque<PendingSystemControl>,
    /// System controls that answer once the state they set is observed.
    pub(super) system_waits: VecDeque<PendingSystemControlWait>,
    pub(super) software_dimming: VecDeque<PendingSoftwareDimming>,
    pub(super) ui_development: VecDeque<PendingUiDevelopment>,
    /// Every output draws a new frame on the next pass.
    pub(super) repaint_outputs: bool,
    /// Apps whose windows are sampled again on the next pass.
    pub(super) repaint_apps: Vec<String>,
    /// Refresh rates held on the built-in panels, oldest first
    /// (`refresh.hold`).
    pub(super) refresh_holds: Vec<RefreshHold>,
}

/// A rate (mHz) `holder` holds the built-in panels at, for as long as the
/// process that asked runs.
#[derive(Debug)]
pub(super) struct RefreshHold {
    pub(super) holder: String,
    pub(super) millihertz: u32,
    owner: Option<std::os::fd::OwnedFd>,
}

impl RefreshHold {
    /// Whether the process that asked still runs: its pidfd turns readable
    /// when it exits. A hold whose process is unknown stays.
    pub(super) fn alive(&self) -> bool {
        use std::os::fd::AsRawFd;
        let Some(owner) = &self.owner else {
            return true;
        };
        let mut poll = libc::pollfd {
            fd: owner.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd, no wait.
        unsafe { libc::poll(&raw mut poll, 1, 0) == 0 }
    }
}

/// Window events on their way to Flutter, and the windows its scene knows.
#[derive(Default)]
pub(super) struct WindowEventState {
    pub(super) pending: PendingWindowEventQueue,
    /// Events held until their window reaches Flutter's scene.
    pub(super) unpublished: PendingWindowEventQueue,
    pub(super) published_ids: HashSet<u64>,
    /// Windows a replacement Flutter generation receives as already mapped.
    pub(super) restored_ids: BTreeSet<u64>,
    /// Answers to place requests. They name a request, not a scene window,
    /// so they never wait for a window to be published.
    pub(super) place_results: VecDeque<wire::WindowPlaceResult>,
}

/// libinput devices by sysname, for each kind deniald configures or reads.
#[derive(Default)]
pub(super) struct InputDevices {
    pub(super) touchscreens: BTreeMap<String, smithay::reexports::input::Device>,
    pub(super) keyboards: BTreeMap<String, smithay::reexports::input::Device>,
    pub(super) mice: BTreeMap<String, smithay::reexports::input::Device>,
    pub(super) touchpads: BTreeMap<String, smithay::reexports::input::Device>,
}

impl InputDevices {
    /// Whether a touchpad and a mouse are present; the shell's pointer
    /// settings depend on both.
    pub(super) fn pointer_kinds(&self) -> (bool, bool) {
        (!self.touchpads.is_empty(), !self.mice.is_empty())
    }

    pub(super) fn remove(&mut self, sysname: &str) {
        self.keyboards.remove(sysname);
        {
            self.touchscreens.remove(sysname);
            self.mice.remove(sysname);
            self.touchpads.remove(sysname);
        }
    }
}

#[derive(Default)]
pub(super) struct RuntimeState {
    pub(super) fingerprint: fingerprint_presentation::Controller,
    pub(super) fingerprint_verifications: fingerprint_verify::Verifications,
    pub(super) user_verifications: user_verify::Verifications,
    pub(super) screen_off_touch: screen_off_touch::Filter,
    pub(super) wifi_power_save: wifi_power_save::WifiPowerSave,
    pub(super) charge_hold: charge_hold::ChargeHold,
    pub(super) weather: weather::Weather,
    pub(super) fcitx_keyboard: fcitx_keyboard::FcitxKeyboard,
    pub(super) lights: lights::Lights,
    pub(super) pending: HashSet<crtc::Handle>,
    pub(super) completed_page_flips: VecDeque<PageFlipCompletion>,
    pub(super) presentation_timings: HashMap<crtc::Handle, presentation_clock::ModeTiming>,
    pub(super) scanout_rebased: bool,
    pub(super) error: Option<String>,
    pub(super) lifecycle: LifecycleState,
    pub(super) session_end: session_end::SessionEnd,
    pub(super) native_escape_shortcut: NativeEscapeShortcut,
    pub(super) topology_dirty: bool,
    pub(super) output_power_requests: BTreeMap<OutputId, bool>,
    pub(super) kms_reconfigure_requested: bool,
    pub(super) kms_presentation_recovery_requested: bool,
    pub(super) resident_geometry_reconfigure_requested: bool,
    pub(super) device_removed: bool,
    pub(super) wayland: Option<wayland_frontend::WaylandFrontend>,
    pub(super) clipboard: clipboard::ClipboardManager,
    pub(super) clipboard_capture_tokens: Vec<RegistrationToken>,
    pub(super) clipboard_deferred_capture: Option<wayland_frontend::DeferredClipboardCapture>,
    pub(super) primary_copy_tokens: Vec<RegistrationToken>,
    pub(super) pending_flutter_paste: Option<String>,
    pub(super) scene_sync: SceneSyncState,
    pub(super) system_controls: Option<SystemControls>,
    /// An app asked through the inhibit portal to keep the system awake.
    pub(super) portal_suspend_hold: bool,
    /// What plays to the user or records from them. It keeps the system
    /// awake; the screen still goes dark and locks on time.
    pub(super) audio_activity: crate::system_controls::AudioActivity,
    pub(super) gamma_control: Arc<Mutex<gamma_control::GammaController>>,
    pub(super) gamma_reapply_requested: bool,
    pub(super) night_light: night_light::NightLight,
    pub(super) vblank_events: u64,
    pub(super) flutter_events: Vec<flutter_runtime::RuntimeEvent>,
    pub(super) sampled_buffer_releases:
        Vec<(Option<OwnedFd>, flutter_runtime::SampledBufferHoldBatch)>,
    pub(super) ready_fence_signals: Vec<output_scheduler::ReadyFenceSignal>,
    pub(super) volition_events: Vec<denial_core::volition::Event>,
    pub(super) flutter_channel_closed: bool,
    pub(super) flutter_reload_requested: bool,
    pub(super) authentication: Option<Arc<authentication::AuthenticationController>>,
    pub(super) session_lock_applied: bool,
    pub(super) flutter_input: flutter_runtime::InputQueue,
    pub(super) touchpad_gestures: touchpad_gestures::TouchpadGestureRecognizer,
    pub(super) input_deck: input_deck::Controller,
    pub(super) input_devices: InputDevices,
    pub(super) input_device_capabilities_changed: bool,
    pub(super) settings_external_change_pending: bool,
    /// Pending `(what rings, previous_percent, applied_percent)` HUD updates.
    pub(super) pending_ring_volume_events: VecDeque<(system_controls::Ringing, u8, u8)>,
    /// Native updated `sound.ringVolume` or `sound.alarmVolume`; push the new settings document to Flutter.
    pub(super) ring_settings_sync_pending: bool,
    /// The PIN unlocked the encrypted home that was locked when Denial
    /// started: its files are read at the next Flutter event batch.
    pub(super) home_unlock_pending: bool,
    /// The plugins chosen in the home just unlocked wait for the main loop.
    pub(super) unlocked_plugins_pending: bool,
    /// So do its displays, and the file that keeps changes to them.
    pub(super) unlocked_outputs: Option<(PathBuf, RuntimeOutputConfiguration)>,
    pub(super) window_events: WindowEventState,
    pub(super) pending_shell_actions: VecDeque<PendingShellAction>,
    pub(super) plugin_actions: plugin_actions::ActionCatalog,
    /// The running plugins' settings pages.
    pub(super) plugin_settings_pages: Vec<serde_json::Value>,
    /// The color tuning editor shows again once the restarted shell
    /// publishes its actions.
    pub(super) reopen_color_tuning: bool,
    pub(super) pending_shortcut_launches: VecDeque<native_shortcut::ShortcutTarget>,
    pub(super) pending_screenshot_selection: Option<OutputId>,
    pub(super) replacement_flutter_rehydration_pending: bool,
    pub(super) notification_server: Option<NotificationServer>,
    pub(super) portal_ipc: Option<portal_ipc::PortalIpcPublisher>,
    pub(super) published_theme_snapshot: Option<DesktopThemeSnapshot>,
    pub(super) published_settings_document_revision: Option<u64>,
    pub(super) resolved_theme_accent: DesktopAccentColor,
    pub(super) pending_notification_events: VecDeque<notification_server::NotificationEvent>,
    pub(super) notification_sounds: notification_sound::NotificationSounds,
    /// The call notifications that stand: the calls app's window shows over
    /// the lock screen while one does.
    pub(super) call_notifications: HashMap<u32, CallNotification>,
    /// Active ringing alarm notifications (`category == "alarm.ringing"`): the
    /// clock app's window shows over the lock screen while one stands.
    pub(super) alarm_notifications: HashMap<u32, String>,
    /// The camera over the lock screen, while it is let there.
    pub(super) lock_camera: lock_camera::LockCamera,
    pub(super) control: ControlRequests,
    pub(super) pending_orientation: Option<orientation_sensor::Orientation>,
    pub(super) wake_orientation: orientation_sensor::WakeOrientation,
    pub(super) automatic_brightness: automatic_brightness::AutomaticBrightness,
    pub(super) call_proximity: call_proximity::CallProximity,
    /// Power plus Volume Down asked for a full-screen screenshot.
    pub(super) screenshot_requested: bool,
    /// The power button was held: the shell opens its power menu.
    pub(super) power_menu_requested: bool,
    pub(super) text_prediction: Option<text_prediction::TextPredictionService>,
    pub(super) pending_text_prediction: Option<wire::TextPrediction>,
    pub(super) lid: lid_switch::LidSwitch,
    pub(super) output_control_dirty: bool,
    pub(super) output_control: Option<output_control::OutputControlPublisher>,
    pub(super) dpms_topology: dpms::DpmsTopologyGuard,
    pub(super) ambient_display: ambient_display::AmbientDisplay,
    pub(super) sleep_transition: sleep_transition::SleepTransitionState,
    pub(super) idle_policy: idle_policy::IdlePolicy,
    pub(super) last_user_activity: Option<Instant>,
    pub(super) power_button: idle_policy::PowerButton,
    /// KEY_WAKEUP was pressed since the last frame.
    pub(super) wake_key_pressed: bool,
}

impl RuntimeState {
    /// Takes one control-socket request. Shell commands are answered at
    /// once; the rest wait for the loop stage that serves them.
    pub(super) fn receive_control(&mut self, event: ControlEvent) {
        let control = &mut self.control;
        match event {
            ControlEvent::OutputApply(request) => control.output_applies.push_back(request),
            ControlEvent::OutputConfirmation(request) => {
                control.output_confirmations.push_back(request);
            }
            ControlEvent::Settings(request) => control.settings.push_back(request),
            // Without a frontend the request drops, and its worker says so.
            ControlEvent::RecordShortcut(request) => {
                if let Some(frontend) = self.wayland.as_mut() {
                    frontend.start_shortcut_recording(request);
                }
            }
            ControlEvent::SystemControl(request) => control.system.push_back(request),
            ControlEvent::SoftwareDimming(request) => control.software_dimming.push_back(request),
            ControlEvent::UiDevelopment(request) => control.ui_development.push_back(request),
            ControlEvent::RepaintOutputs => control.repaint_outputs = true,
            ControlEvent::RepaintApp(app_id) => control.repaint_apps.push(app_id),
            ControlEvent::RefreshHold {
                holder,
                millihertz,
                owner,
            } => {
                control.refresh_holds.retain(|hold| hold.holder != holder);
                match millihertz {
                    Some(rate) => {
                        info!(holder, millihertz = rate, "refresh: hold");
                        control.refresh_holds.push(RefreshHold {
                            holder,
                            millihertz: rate,
                            owner,
                        });
                    }
                    None => info!(holder, "refresh: hold released"),
                }
            }
            ControlEvent::RebuildOutputs => {
                info!("rebuilding output pools for a display color change");
                self.kms_reconfigure_requested = true;
                self.topology_dirty = true;
            }
            ControlEvent::ReapplyGamma => self.gamma_reapply_requested = true,
            ControlEvent::OpenColorTuning => {
                if !self
                    .plugin_actions
                    .queue(crate::plugin_actions::COLOR_TUNING_ACTION.to_owned(), None)
                {
                    warn!("the shell has no color tuning editor");
                }
            }
            ControlEvent::ReopenColorTuning => self.reopen_color_tuning = true,
            ControlEvent::SaveColor(change) => {
                let settings = &mut self.frontend_mut().settings;
                let color = settings.color().clone().with(change);
                if color != *settings.color()
                    && let Err(error) = settings
                        .prepare_color_update(settings.revision(), color)
                        .and_then(|prepared| settings.commit(prepared))
                {
                    warn!(%error, "could not save the display color settings");
                }
            }
            ControlEvent::Windows(reply) => {
                let mut report = self
                    .wayland
                    .as_ref()
                    .map(wayland_frontend::WaylandFrontend::windows_report)
                    .unwrap_or_default();
                report.sleep_holds = self.sleep_hold_report();
                let _ = reply.try_send(report);
            }
            ControlEvent::Shell(request) => {
                let result = if self.secure_session_locked() {
                    Err(OutputControlFailure::new(
                        "locked",
                        "shell commands are unavailable while the secure session is locked",
                    ))
                } else {
                    match request.command {
                        ShellControlCommand::OpenWallpaper => {
                            self.queue_shell_action(wire::ShellAction::Wallpaper, None)
                        }
                        ShellControlCommand::EditLockScreen => {
                            self.queue_shell_action(wire::ShellAction::LockScreenEditor, None)
                        }
                    }
                    Ok(())
                };
                request.reply(result);
            }
        }
    }

    pub(super) fn secure_session_locked(&self) -> bool {
        self.session_lock_applied
            || self
                .authentication
                .as_ref()
                .is_some_and(|authentication| authentication.locked())
    }

    /// Follows the call and ringing alarm notifications in `events`:
    /// `call.incoming` while a call rings, `call` while one goes on, and
    /// `alarm.ringing` while an alarm or timer rings.
    pub(super) fn note_call_notifications<'a>(
        &mut self,
        events: impl IntoIterator<Item = &'a notification_server::NotificationEvent>,
    ) {
        for event in events {
            match event.notification.as_ref() {
                Some(notification)
                    if matches!(notification.category.as_str(), "call.incoming" | "call") =>
                {
                    self.alarm_notifications.remove(&event.notification_id);
                    self.call_notifications.insert(
                        event.notification_id,
                        CallNotification {
                            app: notification.desktop_entry.clone(),
                            ringing: notification.category == "call.incoming",
                        },
                    );
                }
                Some(notification) if notification.category == "alarm.ringing" => {
                    self.call_notifications.remove(&event.notification_id);
                    self.alarm_notifications
                        .insert(event.notification_id, notification.desktop_entry.clone());
                }
                _ => {
                    self.call_notifications.remove(&event.notification_id);
                    self.alarm_notifications.remove(&event.notification_id);
                }
            }
        }
    }

    /// Plays what the notifications in `events` sound like, once
    /// [`Self::note_call_notifications`] followed them. In silent mode each
    /// that would sound vibrates instead, whatever the volume.
    pub(super) fn play_notification_sounds<'a>(
        &self,
        events: impl IntoIterator<Item = &'a notification_server::NotificationEvent>,
    ) {
        let Some(frontend) = &self.wayland else {
            return;
        };
        let settings = &frontend.settings;
        let policy = notification_sound::Policy {
            tone: settings.notification_tone(),
            phone: frontend.mobile_shell(),
            do_not_disturb: settings.do_not_disturb(),
            on_call: self.phone_call_ringing() || self.phone_call_under_way(),
        };
        for event in events {
            let sounds = notification_sound::sounds_for(event, policy);
            if !settings.silent() {
                self.notification_sounds
                    .play(sounds, settings.notification_volume());
            } else if let Some(authentication) = &self.authentication
                && !sounds.is_empty()
            {
                authentication.vibrate_for_notification(settings.notification_vibration());
            }
        }
    }

    /// The app whose window shows over the lock screen: the calls app while one
    /// of its calls stands, otherwise the clock app while one of its ringing
    /// alarms stands.
    pub(super) fn over_lock_app(&self) -> Option<String> {
        if !self.secure_session_locked() {
            return None;
        }
        let frontend = self.wayland.as_ref()?;
        let calls_app = frontend.settings.calls_app();
        if self
            .call_notifications
            .values()
            .any(|call| call.app == calls_app)
        {
            return Some(calls_app.to_owned());
        }
        let clock_app = frontend.settings.clock_app();
        self.alarm_notifications
            .values()
            .any(|app| app == clock_app)
            .then(|| clock_app.to_owned())
    }

    /// Whether the lock screen's camera may start now; `lock_camera` has the
    /// terms. What the app itself has to meet is checked as it starts.
    pub(super) fn lock_camera_allowed(&self) -> bool {
        self.secure_session_locked()
            && wayland_frontend::phone_screen_on(self)
            && self.over_lock_app().is_none()
            // What the app goes by to keep older photos to itself.
            && self
                .authentication
                .as_ref()
                .is_some_and(|authentication| authentication.locked_hint_published())
            // Its photos and settings are in the encrypted home.
            && !authentication::home_key::locked()
            && self
                .wayland
                .as_ref()
                .is_some_and(|frontend| frontend.mobile_shell())
    }

    /// Brings the camera's grant up to date; `outranked` while a call or a
    /// ringing alarm has the lock screen.
    pub(super) fn lock_camera_turn(&mut self, outranked: bool) -> lock_camera::Turn {
        if !self.lock_camera.active() {
            return lock_camera::Turn::default();
        }
        let window = if self.lock_camera.granted() {
            self.wayland
                .as_ref()
                .and_then(|frontend| frontend.lock_camera_window(&self.lock_camera))
        } else {
            None
        };
        let around = lock_camera::Surroundings {
            locked: self.secure_session_locked(),
            screen_on: wayland_frontend::phone_screen_on(self),
            outranked,
            window,
        };
        self.lock_camera.turn(Instant::now(), around)
    }

    /// Whether a call of the calls app is currently ringing (`call.incoming`).
    pub(super) fn phone_call_ringing(&self) -> bool {
        if self.call_notifications.is_empty() {
            return false;
        }
        self.wayland.as_ref().is_some_and(|frontend| {
            let calls_app = frontend.settings.calls_app();
            self.call_notifications
                .values()
                .any(|call| call.ringing && call.app == calls_app)
        })
    }

    /// What rings now, whose volume the volume keys change. An alarm counts
    /// on a phone, where denial-sounds plays it at the alarm volume, and not
    /// over a call, whose voice the keys change.
    pub(super) fn ringing(&self) -> Option<system_controls::Ringing> {
        if self.phone_call_ringing() {
            return Some(system_controls::Ringing::Call);
        }
        let frontend = self.wayland.as_ref()?;
        let clock_app = frontend.settings.clock_app();
        (frontend.mobile_shell()
            && self
                .alarm_notifications
                .values()
                .any(|app| app == clock_app)
            && !self.phone_call_under_way())
        .then_some(system_controls::Ringing::Alarm)
    }

    /// Whether a call of the calls app goes on, past its ringing, on a phone.
    pub(super) fn phone_call_under_way(&self) -> bool {
        if self.call_notifications.is_empty() {
            return false;
        }
        self.wayland.as_ref().is_some_and(|frontend| {
            let calls_app = frontend.settings.calls_app();
            frontend.mobile_shell()
                && self
                    .call_notifications
                    .values()
                    .any(|call| !call.ringing && call.app == calls_app)
        })
    }

    pub(super) fn queue_shell_action(
        &mut self,
        action: wire::ShellAction,
        monitor_id: Option<i64>,
    ) {
        const MAX_PENDING_SHELL_ACTIONS: usize = 64;
        if self.pending_shell_actions.len() < MAX_PENDING_SHELL_ACTIONS {
            self.pending_shell_actions.push_back(PendingShellAction {
                action,
                monitor_id,
                workspace_id: None,
            });
        } else {
            warn!(
                limit = MAX_PENDING_SHELL_ACTIONS,
                "dropping excess native shell shortcut"
            );
        }
    }

    pub(super) fn queue_workspace_action(&mut self, monitor_id: i64, workspace_id: u8) {
        const MAX_PENDING_SHELL_ACTIONS: usize = 64;
        if self.pending_shell_actions.len() < MAX_PENDING_SHELL_ACTIONS {
            self.pending_shell_actions.push_back(PendingShellAction {
                action: wire::ShellAction::WorkspaceChanged,
                monitor_id: Some(monitor_id),
                workspace_id: Some(workspace_id),
            });
        } else {
            warn!(
                limit = MAX_PENDING_SHELL_ACTIONS,
                "dropping excess workspace state update"
            );
        }
    }

    pub(super) fn install_workspace_snapshot(
        &self,
        runtime: &mut flutter_runtime::FlutterRuntime,
    ) -> Result<(), Box<dyn Error>> {
        runtime.set_active_workspaces(
            self.wayland
                .as_ref()
                .map(wayland_frontend::WaylandFrontend::workspace_state_snapshot)
                .unwrap_or_default(),
        )
    }

    pub(super) fn request_screenshot_selection(&mut self, monitor_id: Option<i64>) {
        let output = monitor_id
            .and_then(|monitor_id| u64::try_from(monitor_id).ok())
            .map(OutputId);
        if let Some(output) = output {
            self.pending_screenshot_selection = Some(output);
        } else {
            warn!("screenshot shortcut has no output under the pointer");
        }
    }

    pub(super) fn compositor_pointer_in_flutter_pixels(&self) -> Option<(f64, f64)> {
        self.wayland
            .as_ref()
            .map(wayland_frontend::WaylandFrontend::flutter_pointer_position_physical)
    }

    /// Makes the Flutter engine's mouse state a projection of the compositor
    /// pointer instead of an independently integrated libinput position.
    pub(super) fn synchronize_flutter_pointer_position(&mut self) {
        let Some((x, y)) = self.compositor_pointer_in_flutter_pixels() else {
            return;
        };
        self.flutter_input.synchronize_pointer_position(x, y);
    }

    /// Starts a new Flutter generation without making the existing Wayland
    /// scene look newly mapped. The replacement runtime receives this exact
    /// set with its first window snapshot and can suppress entrance effects
    /// without changing lasting animation policy for those windows.
    pub(super) fn begin_replacement_flutter_generation(&mut self, size: PixelSize) {
        let windows = &mut self.window_events;
        windows.restored_ids.clear();
        windows.restored_ids.extend(windows.published_ids.drain());
        self.flutter_input.resize(size);
        let restore_shell_focus = self
            .wayland
            .as_mut()
            .is_some_and(|frontend| frontend.reset_flutter_input_generation());
        if restore_shell_focus {
            wayland_frontend::restore_shell_keyboard_focus(self);
        }
        self.synchronize_flutter_pointer_position();
        self.flutter_channel_closed = false;
        self.scene_sync.invalidate_runtime();
        self.window_events.pending.clear();
        self.window_events.unpublished.clear();
        // The replacement engine can accept platform messages before its
        // widget tree has subscribed to broadcast event streams. The first
        // fresh InputLayout is the generation-ready acknowledgement: it is
        // published after the shell and its event coordinators have mounted.
        self.replacement_flutter_rehydration_pending = true;
    }

    pub(super) fn queue_replacement_flutter_rehydration_if_ready(
        &mut self,
        first_generation_layout: bool,
    ) {
        if !first_generation_layout
            || !std::mem::take(&mut self.replacement_flutter_rehydration_pending)
        {
            return;
        }
        if self
            .wayland
            .as_mut()
            .is_some_and(|frontend| frontend.settle_shell_frames())
        {
            self.scene_sync.mark_dirty();
        }
        let (window_focus, workspace_states) = self.wayland.as_ref().map_or_else(
            || (None, Vec::new()),
            |frontend| {
                frontend.xwayland.request_xembed_replay();
                (
                    frontend.replay_window_focus_event(),
                    frontend.workspace_state_snapshot(),
                )
            },
        );
        if let Some(window_focus) = window_focus {
            self.window_events.pending.push(window_focus);
        }
        if let Some(server) = &self.notification_server
            && !server.replay()
        {
            warn!("could not queue the notification replay for the new shell");
        }
        for (monitor_id, workspace_id) in workspace_states {
            self.queue_workspace_action(monitor_id, workspace_id);
        }
    }

    const USER_ACTIVITY_THROTTLE: Duration = Duration::from_millis(50);

    /// Whether an output that KMS has at `powered` is lit for its user. What
    /// was last asked for counts before KMS has it. The always-on display
    /// takes a power-off out of the queue while its picture fades in: one the
    /// user asked for counts all the same, while the idle timeout's can still
    /// be called off by a touch.
    pub(super) fn output_lit(&self, output: OutputId, powered: bool) -> bool {
        self.output_power_requests
            .get(&output)
            .copied()
            .unwrap_or(powered)
            && !(self.ambient_display.turning_off(output)
                && self.idle_policy.blanked_by_user(output))
    }

    pub(super) fn output_wake_needed(&self) -> bool {
        let phone = self.idle_policy.phone_output();
        if self
            .output_power_requests
            .iter()
            .any(|(output, powered)| !powered && Some(*output) != phone)
        {
            return true;
        }
        self.wayland.as_ref().is_none_or(|frontend| {
            frontend.any_output_needs_activity_wake(phone, &self.ambient_display)
        })
    }

    pub(super) fn note_user_activity(&mut self) {
        let now = Instant::now();
        let throttled = self
            .last_user_activity
            .is_some_and(|last| now.saturating_duration_since(last) < Self::USER_ACTIVITY_THROTTLE);
        if throttled && !self.output_wake_needed() {
            return;
        }
        let requests = self.idle_policy.note_activity(now);
        let woke_outputs = !requests.is_empty();
        self.queue_idle_power_requests(requests);
        if throttled && !woke_outputs {
            return;
        }
        self.last_user_activity = Some(now);
        crate::cpu_scheduling::note_interaction();
        if let Some(frontend) = self.wayland.as_mut() {
            frontend.note_idle_activity();
        }
    }

    /// What plays or records now, as the audio service reported it.
    pub(super) fn set_audio_activity(&mut self, activity: crate::system_controls::AudioActivity) {
        let held = self.audio_activity.holds_sleep();
        self.audio_activity = activity;
        if held != self.audio_activity.holds_sleep() {
            info!(
                playing = self.audio_activity.playing.len(),
                recording = self.audio_activity.recording.len(),
                "sound changed what keeps the system awake"
            );
        }
        self.update_sleep_hold();
    }

    fn logind_sleep_block_inhibited(&self) -> bool {
        self.system_controls
            .as_ref()
            .is_some_and(system_controls::SystemControls::sleep_block_inhibited)
    }

    /// Sleep waits while an app asked for it, while a logind sleep block
    /// inhibitor is active, while sound plays or records, or during a phone
    /// call, whose voice may not pass the audio service: it would stop what
    /// the user hears or interrupt an inhibited task. A phone or tablet also
    /// stays up while a charger is connected. Its drivers may run the
    /// charging: a sleep would end the fast charging of some, and the checks
    /// of temperature and current of others.
    pub(super) fn update_sleep_hold(&mut self) {
        let app = self.portal_suspend_hold;
        let sound = self.audio_activity.holds_sleep();
        let logind = self.logind_sleep_block_inhibited();
        let call = self.phone_call_ringing() || self.phone_call_under_way();
        let charger = self.charger_holds_sleep();
        if self
            .idle_policy
            .set_suspend_inhibited(app || sound || logind || call || charger, Instant::now())
        {
            info!(
                app,
                sound, logind, call, charger, "what holds sleep off changed"
            );
        }
    }

    fn charger_holds_sleep(&self) -> bool {
        self.charge_hold.charger_connected()
            && self
                .wayland
                .as_ref()
                .is_some_and(wayland_frontend::WaylandFrontend::mobile_shell)
    }

    /// What keeps the system awake without keeping the screen on.
    fn sleep_hold_report(&self) -> Vec<wayland_frontend::SleepHoldReport> {
        let streams = |why, streams: &[crate::system_controls::AudioStreamState]| {
            streams
                .iter()
                .map(move |stream| {
                    let pid = stream.processes.first().copied();
                    // A stream from a program with no window and no app id
                    // (pacat, a music daemon) goes by its process name.
                    let app = Some(stream.app_id.clone())
                        .filter(|app| !app.is_empty())
                        .or_else(|| {
                            let comm = std::fs::read_to_string(format!("/proc/{}/comm", pid?));
                            comm.ok().map(|name| name.trim_end().to_owned())
                        });
                    wayland_frontend::SleepHoldReport { why, app, pid }
                })
                .collect::<Vec<_>>()
        };
        let mut report = streams("sound", &self.audio_activity.playing);
        report.extend(streams("recording", &self.audio_activity.recording));
        if self.portal_suspend_hold {
            report.push(wayland_frontend::SleepHoldReport {
                why: "dbus",
                app: None,
                pid: None,
            });
        }
        if self.logind_sleep_block_inhibited() {
            report.push(wayland_frontend::SleepHoldReport {
                why: "logind",
                app: None,
                pid: None,
            });
        }
        if self.phone_call_ringing() || self.phone_call_under_way() {
            report.push(wayland_frontend::SleepHoldReport {
                why: "call",
                app: None,
                pid: None,
            });
        }
        if self.charger_holds_sleep() {
            report.push(wayland_frontend::SleepHoldReport {
                why: "charger",
                app: None,
                pid: None,
            });
        }
        report
    }

    /// What every app holding an inhibitor through the portal asks for
    /// together, `INHIBIT_*` bits.
    pub(super) fn set_portal_inhibits(&mut self, inhibits: u32) {
        use denial_core::portal_protocol::{INHIBIT_IDLE, INHIBIT_SUSPEND};

        let idle = inhibits & INHIBIT_IDLE != 0;
        let suspend = inhibits & INHIBIT_SUSPEND != 0;
        self.portal_suspend_hold = suspend;
        self.update_sleep_hold();
        if let Some(frontend) = self.wayland.as_mut() {
            frontend.set_portal_idle_inhibit(idle);
        }
        info!(idle, suspend, "apps changed what they hold off");
    }

    /// The "stay awake" tile keeps the screen on, unlocked and the system
    /// awake, or stops. Never saved: a locked session takes no hold.
    pub(super) fn request_stay_awake(&mut self, hold: bool) {
        self.set_stay_awake(hold && !self.secure_session_locked());
    }

    /// The session locked, or the user turned the screen off: what the user
    /// kept the screen on for is over. Without this a dark screen that does
    /// not lock would hold off sleep until the battery is empty.
    pub(super) fn end_stay_awake(&mut self) {
        self.set_stay_awake(false);
    }

    fn set_stay_awake(&mut self, hold: bool) {
        if let Some(frontend) = self.wayland.as_mut()
            && frontend.set_stay_awake(hold)
        {
            if !hold {
                self.idle_policy.note_inhibition_ended(Instant::now());
            }
            info!(hold, "the user's stay awake changed");
        }
    }

    /// An app said the user is active (`SimulateUserActivity`): the idle
    /// timers start again and idle-dark screens wake, as with input.
    pub(super) fn note_portal_user_activity(&mut self) {
        let requests = self.idle_policy.note_activity(Instant::now());
        self.queue_idle_power_requests(requests);
        if let Some(frontend) = self.wayland.as_mut() {
            frontend.note_idle_activity();
        }
    }

    pub(super) fn queue_idle_power_requests(
        &mut self,
        requests: impl IntoIterator<Item = idle_policy::IdlePowerRequest>,
    ) {
        for request in requests {
            self.output_power_requests
                .insert(request.output, request.powered);
        }
    }
}

/// A call's notification, and the desktop entry it names.
pub(super) struct CallNotification {
    pub(super) app: String,
    pub(super) ringing: bool,
}

pub(super) struct PendingShellAction {
    pub(super) action: wire::ShellAction,
    pub(super) monitor_id: Option<i64>,
    pub(super) workspace_id: Option<u8>,
}

impl RuntimeState {
    /// The Wayland frontend, for code that only runs once it exists: Wayland
    /// requests and the work they cause.
    pub(super) fn frontend(&self) -> &wayland_frontend::WaylandFrontend {
        self.wayland.as_ref().expect("missing Wayland frontend")
    }

    pub(super) fn frontend_mut(&mut self) -> &mut wayland_frontend::WaylandFrontend {
        self.wayland.as_mut().expect("missing Wayland frontend")
    }

    pub(super) fn client_activation_permitted(&self) -> bool {
        {
            !self.secure_session_locked()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_rehydration_waits_for_the_first_input_layout() {
        let mut state = RuntimeState {
            replacement_flutter_rehydration_pending: true,
            ..RuntimeState::default()
        };

        state.queue_replacement_flutter_rehydration_if_ready(false);
        assert!(state.replacement_flutter_rehydration_pending);

        state.queue_replacement_flutter_rehydration_if_ready(true);
        assert!(!state.replacement_flutter_rehydration_pending);
    }
}
