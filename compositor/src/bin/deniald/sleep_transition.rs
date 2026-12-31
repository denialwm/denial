//! Coordinated logind sleep preparation and locked display restoration.

use super::*;

#[derive(Debug, Default)]
pub(super) struct SleepTransitionState {
    restore_outputs: BTreeSet<OutputId>,
    blanking_outputs: BTreeSet<OutputId>,
    preparing: bool,
    delay_release_pending: bool,
    /// How often the system had slept when this sleep was prepared.
    sleeps_before: Option<u64>,
}

impl SleepTransitionState {
    pub(super) fn preparing(&self) -> bool {
        self.preparing
    }

    fn prepare(
        &mut self,
        outputs: impl IntoIterator<Item = (OutputId, bool, Option<bool>)>,
    ) -> Vec<idle_policy::IdlePowerRequest> {
        if self.preparing {
            return Vec::new();
        }
        self.preparing = true;
        self.delay_release_pending = true;
        self.restore_outputs.clear();
        self.blanking_outputs.clear();
        for (output, powered, pending_power) in outputs {
            let restore = pending_power.unwrap_or(powered);
            if restore {
                self.restore_outputs.insert(output);
            }
            if powered || restore {
                self.blanking_outputs.insert(output);
            }
        }
        self.blanking_outputs
            .iter()
            .copied()
            .map(|output| idle_policy::IdlePowerRequest {
                output,
                powered: false,
            })
            .collect()
    }

    fn resume(&mut self, restore_displays: bool) -> Vec<idle_policy::IdlePowerRequest> {
        self.preparing = false;
        self.delay_release_pending = false;
        self.blanking_outputs.clear();
        let restore_outputs = std::mem::take(&mut self.restore_outputs);
        if !restore_displays {
            return Vec::new();
        }
        restore_outputs
            .into_iter()
            .map(|output| idle_policy::IdlePowerRequest {
                output,
                powered: true,
            })
            .collect()
    }

    fn take_delay_release_if_blanked(
        &mut self,
        outputs: impl IntoIterator<Item = (OutputId, bool)>,
    ) -> bool {
        if !self.delay_release_pending {
            return false;
        }
        let powered = outputs
            .into_iter()
            .filter_map(|(output, powered)| powered.then_some(output))
            .collect::<BTreeSet<_>>();
        if self
            .blanking_outputs
            .iter()
            .any(|output| powered.contains(output))
        {
            return false;
        }
        self.delay_release_pending = false;
        true
    }
}

pub(super) fn synchronize_sleep_transition(scanouts: &[Scanout], events: &mut RuntimeState) {
    let transition = events
        .system_controls
        .as_ref()
        .and_then(system_controls::SystemControls::take_sleep_transition);
    let Some(transition) = transition else {
        return;
    };

    match transition {
        system_controls::SleepTransition::Preparing => {
            ensure_session_locked(events);
            events.end_stay_awake();
            events
                .ambient_display
                .on_sleep_prepare(&mut events.output_power_requests);
            let outputs = scanouts
                .iter()
                .map(|scanout| {
                    (
                        scanout.output.id,
                        scanout.powered,
                        events
                            .output_power_requests
                            .get(&scanout.output.id)
                            .copied(),
                    )
                })
                .collect::<Vec<_>>();
            let requests = events.sleep_transition.prepare(outputs);
            events.sleep_transition.sleeps_before = sleeps();
            events.queue_idle_power_requests(requests);
            info!("queued display power-off before system sleep");
        }
        system_controls::SleepTransition::Resumed => {
            // PrepareForSleep(false) can also report a failed sleep. Remaining
            // locked is the fail-closed result when an unlock method exists.
            ensure_session_locked(events);
            // Opening the lid often ends the sleep, and some lid drivers report
            // no toggle on resume.
            events.lid.request_reading();
            let mobile_shell = events
                .wayland
                .as_ref()
                .is_some_and(wayland_frontend::WaylandFrontend::mobile_shell);
            // A phone comes back dark, and the modem or a timer wakes it far
            // more often than its user. A sleep that failed is not tried again
            // so soon.
            let slept = events
                .sleep_transition
                .sleeps_before
                .take()
                .zip(sleeps())
                .is_some_and(|(before, now)| now > before);
            let now = Instant::now();
            events
                .ambient_display
                .on_sleep_resume(now, std::time::SystemTime::now());
            events.idle_policy.note_resume_connected(
                now,
                mobile_shell && slept,
                mobile_shell && slept && wireless_link_up(),
            );
            let requests = events.sleep_transition.resume(!mobile_shell);
            if mobile_shell {
                info!(
                    "skipped display restoration after system sleep in mobile shell; user wake events power the panel on"
                );
            } else {
                events.queue_idle_power_requests(requests);
                info!("queued display restoration after system sleep");
            }
        }
        system_controls::SleepTransition::ShuttingDown => {
            crate::session_end::begin(
                events,
                crate::session_end::SessionEndGoal::ReleaseShutdownDelay,
            );
        }
    }
}

pub(super) fn release_sleep_delay_if_ready(scanouts: &[Scanout], events: &mut RuntimeState) {
    if !events.sleep_transition.take_delay_release_if_blanked(
        scanouts
            .iter()
            .map(|scanout| (scanout.output.id, scanout.powered)),
    ) {
        return;
    }
    let released = events
        .system_controls
        .as_ref()
        .is_some_and(system_controls::SystemControls::release_sleep_delay);
    if released {
        info!("released the logind delay inhibitor after display power-off");
    } else {
        warn!("sleep preparation completed without a logind delay inhibitor");
    }
}

/// How often the system has slept since it started, a failed sleep not
/// counted.
fn sleeps() -> Option<u64> {
    std::fs::read_to_string("/sys/power/suspend_stats/success")
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Whether any Wi-Fi interface is up, as one is that stayed associated across
/// sleep (WoWLAN).
pub(super) fn wireless_link_up() -> bool {
    let Ok(entries) = std::fs::read_dir("/sys/class/net") else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        path.join("wireless").exists()
            && std::fs::read_to_string(path.join("operstate"))
                .is_ok_and(|state| state.trim() == "up")
    })
}

fn ensure_session_locked(events: &mut RuntimeState) {
    if let Some(authentication) = events.authentication.as_ref() {
        if !authentication.locked() {
            authentication.lock_automatically();
        }
        // Close Wayland input routing in this turn, before releasing logind or
        // allowing any later Flutter work to observe the transition.
        synchronize_authentication_boundary(events);
    } else {
        warn!("could not lock for system sleep: authentication is unavailable");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(id: u64) -> OutputId {
        OutputId(id)
    }

    #[test]
    fn preparation_blanks_and_restores_only_effectively_powered_outputs() {
        let mut state = SleepTransitionState::default();
        let requests = state.prepare([
            (output(1), true, None),
            (output(2), false, None),
            (output(3), false, Some(true)),
            (output(4), true, Some(false)),
        ]);
        assert_eq!(
            requests,
            [
                idle_policy::IdlePowerRequest {
                    output: output(1),
                    powered: false,
                },
                idle_policy::IdlePowerRequest {
                    output: output(3),
                    powered: false,
                },
                idle_policy::IdlePowerRequest {
                    output: output(4),
                    powered: false,
                },
            ]
        );
        assert!(!state.take_delay_release_if_blanked([
            (output(1), true),
            (output(3), false),
            (output(4), false),
        ]));
        assert!(state.take_delay_release_if_blanked([
            (output(1), false),
            (output(3), false),
            (output(4), false),
        ]));
        assert_eq!(
            state.resume(true),
            [
                idle_policy::IdlePowerRequest {
                    output: output(1),
                    powered: true,
                },
                idle_policy::IdlePowerRequest {
                    output: output(3),
                    powered: true,
                },
            ]
        );
    }

    #[test]
    fn duplicate_preparation_and_release_are_idempotent() {
        let mut state = SleepTransitionState::default();
        assert_eq!(state.prepare([(output(1), true, None)]).len(), 1);
        assert!(state.prepare([(output(2), true, None)]).is_empty());
        assert!(state.take_delay_release_if_blanked([(output(1), false)]));
        assert!(!state.take_delay_release_if_blanked([(output(1), false)]));
        assert_eq!(
            state.resume(true),
            [idle_policy::IdlePowerRequest {
                output: output(1),
                powered: true,
            }]
        );
    }

    #[test]
    fn resume_without_display_restoration_clears_state_and_keeps_outputs_dark() {
        let mut state = SleepTransitionState::default();
        assert_eq!(
            state.prepare([(output(1), true, None), (output(2), false, Some(true))]),
            [
                idle_policy::IdlePowerRequest {
                    output: output(1),
                    powered: false,
                },
                idle_policy::IdlePowerRequest {
                    output: output(2),
                    powered: false,
                },
            ]
        );
        assert!(state.resume(false).is_empty());
        assert!(!state.take_delay_release_if_blanked([(output(1), false), (output(2), false)]));
        assert!(state.resume(true).is_empty());

        // A subsequent sleep cycle prepares normally after dark resume.
        assert_eq!(
            state.prepare([(output(1), true, None)]),
            [idle_policy::IdlePowerRequest {
                output: output(1),
                powered: false,
            }]
        );
        assert!(state.take_delay_release_if_blanked([(output(1), false)]));
        assert!(state.resume(false).is_empty());
    }
}
