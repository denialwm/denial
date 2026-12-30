//! Display-power request collection, idle policy, and atomic KMS transitions.

use super::kms_render::output_plane_state;
use super::*;

pub(super) fn collect_output_power_requests(events: &mut RuntimeState) {
    let requests = events
        .wayland
        .as_mut()
        .map(wayland_frontend::WaylandFrontend::take_output_power_requests)
        .unwrap_or_default();
    for request in requests {
        events
            .idle_policy
            .note_external_power_request(request.output, request.powered);
        events
            .output_power_requests
            .insert(request.output, request.powered);
    }
}

#[derive(Debug, Default)]
pub(super) struct DpmsTopologyGuard {
    parked_outputs: BTreeSet<OutputId>,
    waking_outputs: BTreeSet<OutputId>,
    wake_grace_until: Option<Instant>,
    deferred_removal: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct DeferredDpmsTopology {
    pub(super) missing_outputs: usize,
    pub(super) grace_until: Option<Instant>,
    pub(super) first_observation: bool,
}

impl DpmsTopologyGuard {
    pub(super) fn note_powered_off(&mut self, output: OutputId) {
        self.waking_outputs.remove(&output);
        self.parked_outputs.insert(output);
        if self.waking_outputs.is_empty() {
            self.wake_grace_until = None;
        }
    }

    pub(super) fn note_wake(&mut self, output: OutputId, now: Instant) {
        self.parked_outputs.remove(&output);
        self.waking_outputs.insert(output);
        self.wake_grace_until = Some(now + DPMS_WAKE_TOPOLOGY_GRACE);
    }

    pub(super) fn defer_missing_outputs(
        &mut self,
        now: Instant,
        current: impl IntoIterator<Item = OutputId>,
        observed: impl IntoIterator<Item = OutputId>,
    ) -> Option<DeferredDpmsTopology> {
        self.expire_wake_grace(now);
        let current = current.into_iter().collect::<BTreeSet<_>>();
        let observed = observed.into_iter().collect::<BTreeSet<_>>();
        let missing = current
            .iter()
            .copied()
            .filter(|output| !observed.contains(output))
            .collect::<Vec<_>>();

        if missing.is_empty() {
            // A connector can briefly report connected before another link
            // training event makes it disappear. Keep the output eligible for
            // debounce through the complete wake interval, but cancel any
            // pending removal now that the expected topology was observed.
            self.deferred_removal = false;
            return None;
        }
        if observed.iter().any(|output| !current.contains(output))
            || missing.iter().any(|output| {
                !self.parked_outputs.contains(output) && !self.waking_outputs.contains(output)
            })
        {
            self.cancel();
            return None;
        }

        let grace_until = missing
            .iter()
            .any(|output| self.waking_outputs.contains(output))
            .then_some(self.wake_grace_until)
            .flatten();
        let first_observation = !std::mem::replace(&mut self.deferred_removal, true);
        Some(DeferredDpmsTopology {
            missing_outputs: missing.len(),
            grace_until,
            first_observation,
        })
    }

    pub(super) fn service_deadline(&mut self, now: Instant) -> bool {
        if self.wake_grace_until.is_none_or(|deadline| now < deadline) {
            return false;
        }
        self.waking_outputs.clear();
        self.wake_grace_until = None;
        std::mem::take(&mut self.deferred_removal)
    }

    pub(super) fn limit_dispatch_timeout(&self, now: Instant, timeout: Duration) -> Duration {
        if !self.deferred_removal {
            return timeout;
        }
        self.wake_grace_until.map_or(timeout, |deadline| {
            timeout.min(deadline.saturating_duration_since(now))
        })
    }

    pub(super) fn cancel(&mut self) {
        *self = Self::default();
    }

    fn expire_wake_grace(&mut self, now: Instant) {
        if self
            .wake_grace_until
            .is_some_and(|deadline| now >= deadline)
        {
            self.waking_outputs.clear();
            self.wake_grace_until = None;
            self.deferred_removal = false;
        }
    }
}

/// KEY_WAKEUP, such as a touch controller's double tap, is a key press that
/// also lights the built-in panel, even beside a desk where other keys leave
/// it dark. It never turns a lit panel off and never unlocks.
pub(super) fn synchronize_wake_key(scanouts: &[Scanout], events: &mut RuntimeState) {
    if !std::mem::take(&mut events.wake_key_pressed) {
        return;
    }
    // At the ear during a call the tap is a cheek's.
    if scanouts
        .iter()
        .any(|scanout| events.call_proximity.keeps_dark(scanout.output.id))
    {
        return;
    }
    let panel = scanouts
        .iter()
        .find(|scanout| output_policy::is_internal_panel(&scanout.output.name))
        .filter(|scanout| {
            let output = scanout.output.id;
            let powered = events
                .output_power_requests
                .get(&output)
                .copied()
                .unwrap_or(scanout.powered);
            !powered || events.fingerprint.exclusive_for(output)
        });
    events.note_user_activity();
    let Some(panel) = panel else {
        return;
    };
    events.fingerprint.independent_wake();
    let request = events
        .idle_policy
        .wake_output_now(panel.output.id, Instant::now());
    events.queue_idle_power_requests([request]);
    info!(output = %panel.output.name, "wake key requested display wake");
}

/// Tells the idle policy whether a desk shares the session with the phone,
/// and locks if the phone's panel is left dark and alone.
fn synchronize_phone_with_desk(events: &mut RuntimeState, now: Instant) {
    let phone = events
        .wayland
        .as_ref()
        .and_then(wayland_frontend::WaylandFrontend::phone_beside_desk);
    if !events.idle_policy.set_phone_with_desk(phone, now) {
        return;
    }
    if let Some(authentication) = events.authentication.as_ref() {
        if authentication.lock_automatically() {
            synchronize_authentication_boundary(events);
            info!("locked the session: the desk left and the phone is dark");
        }
    } else {
        warn!("could not lock after the desk left: authentication is unavailable");
    }
}

pub(super) fn synchronize_power_button(scanouts: &[Scanout], events: &mut RuntimeState) {
    if events.power_button.take_screenshot() {
        events.screenshot_requested = true;
    }
    synchronize_phone_with_desk(events, Instant::now());
    let phone = events.idle_policy.phone_output();
    // In the mobile shell a lit screen goes dark on release, so Volume Down
    // can still make the press a screenshot. A dark screen wakes at once.
    let mobile = events
        .wayland
        .as_ref()
        .is_some_and(|frontend| frontend.mobile_shell());
    let lit = power_button_screen_lit(phone, scanouts, events);
    // Holding the button opens the mobile shell's power menu; on the desktop
    // it does what the user chose, nothing unless asked.
    let long_press = if mobile {
        idle_policy::PowerButtonLongPress::PowerMenu
    } else {
        events.idle_policy.power_button_long_press()
    };
    let has_long_press = long_press != idle_policy::PowerButtonLongPress::Nothing;
    if has_long_press && events.power_button.take_long_press(Instant::now()) {
        if let Some(action) = long_press.system_action() {
            if events
                .system_controls
                .as_ref()
                .is_some_and(|controls| controls.power_button_action(action))
            {
                info!(
                    ?action,
                    "power button long press requested system power action"
                );
            } else {
                warn!(?action, "could not request power-button long-press action");
            }
        } else {
            events.power_menu_requested = true;
            info!("power button long press requested the power menu");
        }
        return;
    }
    // A lit screen acts on release while a long press can still come.
    if !events
        .power_button
        .take_toggle(lit && (mobile || has_long_press))
    {
        return;
    }
    let action = events.idle_policy.power_button_action();
    if action != idle_policy::PowerButtonAction::Dpms {
        if events
            .system_controls
            .as_ref()
            .is_some_and(|controls| controls.power_button_action(action))
        {
            info!(?action, "power button requested system power action");
        } else {
            warn!(?action, "could not request power-button system action");
        }
        return;
    }
    toggle_screen(scanouts, events);
    info!("power button requested compositor-owned display power toggle");
}

/// Whether the screen the power button turns off is lit. An output lit only
/// to draw the always-on clock counts as dark. Beside a desk the button
/// belongs to the phone's panel alone.
fn power_button_screen_lit(
    phone: Option<OutputId>,
    scanouts: &[Scanout],
    events: &RuntimeState,
) -> bool {
    scanouts
        .iter()
        .filter(|scanout| phone.is_none_or(|phone| scanout.output.id == phone))
        .any(|scanout| {
            events
                .output_power_requests
                .get(&scanout.output.id)
                .copied()
                .unwrap_or(scanout.powered)
                && !events.ambient_display.refreshing(scanout.output.id)
                && !events.fingerprint.exclusive_for(scanout.output.id)
        })
}

/// Turns the screen off or on as the power button does.
fn toggle_screen(scanouts: &[Scanout], events: &mut RuntimeState) {
    // Queued requests are the effective state until the atomic KMS gate runs.
    let outputs = scanouts
        .iter()
        .map(|scanout| {
            let output = scanout.output.id;
            (
                output,
                events
                    .output_power_requests
                    .get(&output)
                    .copied()
                    .unwrap_or(scanout.powered)
                    && !events.ambient_display.refreshing(output)
                    && !events.fingerprint.exclusive_for(output),
            )
        })
        .collect::<Vec<_>>();
    events.fingerprint.independent_wake();
    let actions = events.idle_policy.toggle_now(outputs, Instant::now());
    if actions.lock {
        if let Some(authentication) = events.authentication.as_ref() {
            // Close the security gate before queuing DPMS off. Waking only
            // restores display power; authentication remains locked.
            if authentication.lock_automatically() {
                synchronize_authentication_boundary(events);
                info!("locked the session before power-button display off");
            }
        } else {
            warn!("could not lock on power button: authentication is unavailable");
        }
    }
    // Beside a desk only the phone's panel goes dark, and the desk goes on.
    if events.idle_policy.phone_output().is_none()
        && actions
            .power_requests
            .iter()
            .any(|request| !request.powered)
    {
        events.end_stay_awake();
    }
    events.queue_idle_power_requests(actions.power_requests);
}

pub(super) fn synchronize_idle_dpms(scanouts: &[Scanout], events: &mut RuntimeState, now: Instant) {
    // Presentation and the always-on clock own bounded wakes and restore
    // the prior power state.
    if events.fingerprint.active() || events.ambient_display.refresh_under_way() {
        return;
    }
    let handheld = events
        .wayland
        .as_ref()
        .is_some_and(wayland_frontend::WaylandFrontend::mobile_shell);
    events.idle_policy.set_handheld(handheld);
    synchronize_phone_with_desk(events, now);
    if let Some(phone) = events.idle_policy.phone_output() {
        let inhibited = events.frontend_mut().phone_idle_inhibited();
        let powered = scanouts
            .iter()
            .any(|scanout| scanout.output.id == phone && scanout.powered);
        if let Some(request) = events.idle_policy.evaluate_phone(now, inhibited, powered) {
            events.queue_idle_power_requests([request]);
            info!("turned the phone's idle panel off beside the desk");
        }
    }
    let inhibited = events.frontend_mut().idle_inhibited();
    // A moving full-screen window holds only while it keeps drawing.
    let motion_lapses = events.frontend().shown_motion(now).map(|(_, until)| until);
    events.idle_policy.inhibition_lapses_at(motion_lapses);
    let sleeps_at = events.idle_policy.quiet_sleep_at();
    events.update_sleep_hold();
    events.idle_policy.follow_network(now, network_bytes);
    events
        .idle_policy
        .recheck_link(now, super::sleep_transition::wireless_link_up);
    let idle_policy::IdlePolicyActions {
        power_requests,
        lock,
        suspend,
    } = events.idle_policy.evaluate(
        now,
        inhibited,
        scanouts.iter().map(|scanout| {
            let output = scanout.output.id;
            let lit = scanout.powered
                && !events.ambient_display.refreshing(output)
                && !events.fingerprint.exclusive_for(output);
            (output, lit)
        }),
    );
    events.idle_policy.follow_network(now, network_bytes);
    if let Some(at) = events.idle_policy.quiet_sleep_at()
        && Some(at) != sleeps_at
    {
        info!(
            in_ms = at.saturating_duration_since(now).as_millis(),
            moved = sleeps_at.is_some(),
            "a dark phone goes to sleep soon"
        );
    }
    events.queue_idle_power_requests(power_requests);
    if lock {
        if let Some(authentication) = events.authentication.as_ref() {
            if authentication.lock_automatically() {
                info!("locked the session after inactivity");
            }
        } else {
            warn!("could not lock the session after inactivity: authentication is unavailable");
        }
    }
    if suspend {
        let sleep = events.idle_policy.idle_sleep();
        if events
            .system_controls
            .as_ref()
            .is_some_and(|controls| controls.sleep(sleep))
        {
            info!(?sleep, "requested system sleep after inactivity");
        } else {
            warn!(?sleep, "could not request system sleep after inactivity");
        }
    }
}

/// How many bytes the network interfaces moved so far, both ways.
fn network_bytes() -> Option<u64> {
    Some(moved_bytes(&std::fs::read_to_string("/proc/net/dev").ok()?))
}

/// The received and sent bytes of every interface in `/proc/net/dev` but the
/// loopback.
fn moved_bytes(table: &str) -> u64 {
    table
        .lines()
        .filter_map(|line| line.split_once(':'))
        .filter(|(interface, _)| interface.trim() != "lo")
        .flat_map(|(_, counters)| {
            let mut counters = counters.split_ascii_whitespace();
            [counters.next(), counters.nth(7)]
        })
        .flatten()
        .filter_map(|bytes| bytes.parse::<u64>().ok())
        .fold(0, u64::wrapping_add)
}

pub(super) fn synchronize_idle_dpms_configuration(
    runtime: &mut flutter_runtime::FlutterRuntime,
    events: &mut RuntimeState,
) {
    let Some(mut configuration) = runtime.take_idle_policy() else {
        return;
    };
    // A phone's power button turns the screen off and on; it is pressed far
    // too often to suspend or power off.
    if events
        .wayland
        .as_ref()
        .is_some_and(|frontend| frontend.mobile_shell())
    {
        configuration.power_button_action = idle_policy::PowerButtonAction::Dpms;
    }
    if events
        .system_controls
        .as_ref()
        .is_none_or(|controls| !controls.set_suspend_mode(configuration.suspend_mode))
    {
        warn!("could not synchronize the selected suspend mode");
    }
    let requests = events.idle_policy.configure(configuration, Instant::now());
    events.queue_idle_power_requests(requests);
    info!(
        lock_timeout_seconds = configuration.lock_timeout.map(|timeout| timeout.as_secs()),
        dpms_timeout_seconds = configuration.dpms_timeout.map(|timeout| timeout.as_secs()),
        suspend_timeout_seconds = configuration
            .suspend_timeout
            .map(|timeout| timeout.as_secs()),
        suspend_mode = configuration
            .suspend_mode
            .kernel_value()
            .unwrap_or("system-default"),
        idle_sleep = ?configuration.idle_sleep,
        power_button_action = ?configuration.power_button_action,
        "configured automatic inactivity policy"
    );
}

pub(super) fn synchronize_requested_display_power(
    runtime: &mut flutter_runtime::FlutterRuntime,
    scanouts: &[Scanout],
    events: &mut RuntimeState,
) -> bool {
    match runtime.take_display_power_request() {
        None => false,
        Some(idle_policy::DisplayPowerRequest::Off) => {
            // A double tap to sleep is the power button pressed on a lit
            // screen: beside a desk it turns off the phone's panel alone.
            synchronize_phone_with_desk(events, Instant::now());
            let phone = events.idle_policy.phone_output();
            if power_button_screen_lit(phone, scanouts, events) {
                toggle_screen(scanouts, events);
                info!("shell turned the screen off as the power button does");
                return !events.output_power_requests.is_empty();
            }
            false
        }
        Some(idle_policy::DisplayPowerRequest::On) => {
            // The idle timer starts again, so the screen stays on for the
            // usual timeout; clients are not told of user activity.
            let requests = events.idle_policy.light_screens(Instant::now());
            events.queue_idle_power_requests(requests);
            info!("requested compositor-owned display power-on");
            !events.output_power_requests.is_empty()
        }
    }
}

pub(super) fn apply_output_power_requests(
    runtime: &mut flutter_runtime::FlutterRuntime,
    scheduler: &mut output_scheduler::OutputScheduler,
    swapchain: &mut RenderSwapchains,
    scanouts: &mut [Scanout],
    events: &mut RuntimeState,
) -> Result<bool, Box<dyn Error>> {
    let requests = std::mem::take(&mut events.output_power_requests);
    let mut deferred = BTreeMap::new();
    let mut power_off = Vec::new();
    let mut power_on = Vec::new();
    let mut power_changed = false;

    for (output, powered) in requests {
        let Some(scanout_index) = scanouts
            .iter()
            .position(|scanout| scanout.output.id == output)
        else {
            events
                .idle_policy
                .note_power_failure(output, Instant::now());
            events.frontend_mut().fail_output_power(output);
            continue;
        };
        let current = scanouts[scanout_index].powered;
        if current == powered {
            if powered {
                scheduler.cancel_power_off(output, scanouts);
            }
            if !powered || !scheduler.power_on_pending(output) {
                let announce = !events.ambient_display.refreshing(output)
                    && !events.fingerprint.exclusive_for(output);
                events
                    .frontend_mut()
                    .output_power_applied(output, powered, announce);
            }
            continue;
        }

        if powered {
            power_on.push((output, scanout_index));
        } else {
            power_off.push((output, scanout_index));
        }
    }

    // Stop every affected pipeline before disabling any CRTC. This is real
    // DRM DPMS: `clear()` turns off the connector, CRTC, and planes. Like
    // Niri, wake does not recommit this parked framebuffer. The output is
    // re-enabled only after Flutter produces a fresh frame below.
    let mut waiting_for_power_off = false;
    for &(output, _) in &power_off {
        waiting_for_power_off |= scheduler.begin_power_off(runtime, output, scanouts)?;
    }
    if waiting_for_power_off {
        deferred.extend(power_off.iter().map(|(output, _)| (*output, false)));
    } else if !power_off.is_empty() {
        let mut targets = Vec::with_capacity(power_off.len());
        for &(output, scanout_index) in &power_off {
            let framebuffer_index = scheduler
                .scanning_framebuffer_index(output, scanouts)
                .ok_or("DPMS power-off output has no scheduler framebuffer")?;
            targets.push((output, scanout_index, framebuffer_index));
        }

        let mut cleared = Vec::with_capacity(targets.len());
        let mut failure = None;
        for &(output, scanout_index, framebuffer_index) in &targets {
            match scanouts[scanout_index].power_off() {
                Ok(()) => {
                    // The wake (or a rollback) commits the user's mode.
                    scanouts[scanout_index].refresh_mode = None;
                    cleared.push((output, scanout_index, framebuffer_index));
                }
                Err(error) => {
                    failure = Some((scanout_index, error.to_string()));
                    break;
                }
            }
        }

        if let Some((failed_index, error)) = failure {
            let mut rollback_failures = Vec::new();
            for &(output, scanout_index, framebuffer_index) in &cleared {
                let pool = swapchain
                    .outputs()
                    .for_output(output)
                    .ok_or("DPMS rollback output has no physical buffer pool")?;
                let framebuffer = pool
                    .buffers
                    .get(framebuffer_index)
                    .ok_or("DPMS rollback framebuffer exceeds its output pool")?
                    .framebuffer();
                let state = output_plane_state(&scanouts[scanout_index], framebuffer, pool.size);
                let restore = scanouts[scanout_index]
                    .surface
                    .test_state([state.clone()], true)
                    .and_then(|()| scanouts[scanout_index].surface.commit([state], false));
                if let Err(rollback_error) = restore {
                    rollback_failures.push(format!(
                        "{}: {rollback_error}",
                        scanouts[scanout_index].output.name
                    ));
                }
            }
            for &(output, _) in &power_off {
                scheduler.cancel_power_off(output, scanouts);
                events
                    .idle_policy
                    .note_power_failure(output, Instant::now());
                events.frontend_mut().fail_output_power(output);
            }
            warn!(
                output = scanouts[failed_index].output.name,
                %error,
                restored_outputs = cleared.len(),
                requested_outputs = power_off.len(),
                "aborted compositor-owned display power-off batch"
            );
            if !rollback_failures.is_empty() {
                events.kms_presentation_recovery_requested = true;
                warn!(
                    failures = rollback_failures.join("; "),
                    "DPMS power-off rollback needs in-session KMS recovery"
                );
            }
        } else {
            for &(output, scanout_index, _) in &targets {
                scheduler.power_off(runtime, output, scanouts)?;
                scanouts[scanout_index].powered = false;
                // Gamma control gives the dark CRTC the identity matrix.
                events.gamma_reapply_requested = true;
                events.dpms_topology.note_powered_off(output);
                power_changed = true;
                events.output_control_dirty = true;
                events.pending.remove(&scanouts[scanout_index].output.crtc);
                info!(
                    output = scanouts[scanout_index].output.name,
                    "powered off KMS output through DRM DPMS"
                );
                let announce = !events.ambient_display.refreshing(output)
                    && !events.fingerprint.exclusive_for(output);
                events
                    .frontend_mut()
                    .output_power_applied(output, false, announce);
            }
        }
    }

    if !power_on.is_empty() {
        // Resume Flutter to build the lock UI, but KMS remains off until a
        // frame tagged after its layout acknowledgement passes the wake gate.
        runtime.prepare_locked_wake()?;
        for &(output, scanout_index) in &power_on {
            let framebuffer_index = scheduler
                .stable_framebuffer_index(output)
                .ok_or("DPMS wake output has no parked framebuffer")?;
            scheduler.power_on(
                runtime,
                scanout_index,
                framebuffer_index,
                scanouts,
                swapchain.outputs(),
            )?;
            scanouts[scanout_index].powered = true;
            events.dpms_topology.note_wake(output, Instant::now());
            events.topology_dirty = true;
            power_changed = true;
            events.output_control_dirty = true;
            info!(
                output = scanouts[scanout_index].output.name,
                "queued a fresh frame to power on the KMS output"
            );
        }
    }

    runtime.set_outputs_visible(scanouts.iter().any(|scanout| scanout.powered))?;
    events.output_power_requests = deferred;
    Ok(power_changed)
}

#[cfg(test)]
#[path = "dpms/tests.rs"]
mod tests;
