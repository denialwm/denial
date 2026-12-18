use super::*;

fn names(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// Nothing covers the panels.
fn open() -> PanelCover {
    PanelCover::default()
}

fn lid_closed() -> PanelCover {
    PanelCover {
        lid_closed: true,
        ..PanelCover::default()
    }
}

/// The phone screen is kept off beside a monitor, and each of `shown` has
/// shown a frame.
fn monitor_covers(shown: &[&str]) -> PanelCover {
    let mut monitors = MonitorChecks::default();
    for name in shown {
        monitors.record(name, MonitorFlip::Timed);
    }
    PanelCover {
        lid_closed: false,
        monitor_covers: true,
        monitors,
    }
}

#[test]
fn unplugging_the_preferred_display_lights_the_disabled_panel() {
    let selection = select_outputs(["DSI-1"], &names(&["DSI-1"]), &open());
    assert_eq!(selection.lit, names(&["DSI-1"]));
    assert_eq!(
        selection.policy,
        OutputPolicy::Fallback {
            output: "DSI-1".to_owned()
        }
    );
}

#[test]
fn a_connected_preferred_display_leaves_disabled_outputs_off() {
    let selection = select_outputs(["DP-1", "DSI-1"], &names(&["DSI-1"]), &open());
    assert_eq!(selection.lit, names(&["DP-1"]));
    assert_eq!(selection.unlit, ["DSI-1"]);
    assert_eq!(selection.policy, OutputPolicy::Preferred);
}

#[test]
fn fallback_prefers_a_visible_panel_over_an_external_display() {
    let selection = select_outputs(
        ["HDMI-A-1", "eDP-1"],
        &names(&["HDMI-A-1", "eDP-1"]),
        &open(),
    );
    assert_eq!(selection.lit, names(&["eDP-1"]));
}

#[test]
fn fallback_uses_an_external_display_when_the_lid_covers_the_panel() {
    let selection = select_outputs(
        ["HDMI-A-1", "eDP-1"],
        &names(&["HDMI-A-1", "eDP-1"]),
        &lid_closed(),
    );
    assert_eq!(selection.lit, names(&["HDMI-A-1"]));
}

#[test]
fn a_covered_panel_is_never_lit_as_a_fallback() {
    let selection = select_outputs(["eDP-1"], &names(&["eDP-1"]), &lid_closed());
    assert!(selection.lit.is_empty());
    assert_eq!(selection.policy, OutputPolicy::Covered);
}

#[test]
fn no_connected_output_is_not_a_policy_override() {
    let selection = select_outputs(std::iter::empty(), &names(&["DSI-1"]), &open());
    assert!(selection.lit.is_empty());
    assert_eq!(selection.policy, OutputPolicy::Preferred);
}

#[test]
fn closing_the_lid_turns_off_the_panel_only_while_another_display_stays_on() {
    let docked = select_outputs(["DP-1", "eDP-1"], &names(&[]), &lid_closed());
    assert_eq!(docked.lit, names(&["DP-1"]));
    assert_eq!(
        docked.policy,
        OutputPolicy::Clamshell {
            covered: vec!["eDP-1".to_owned()],
            reason: CoverReason::Lid,
        }
    );

    let undocked = select_outputs(["eDP-1"], &names(&[]), &lid_closed());
    assert_eq!(undocked.lit, names(&["eDP-1"]));
    assert_eq!(undocked.policy, OutputPolicy::Preferred);

    let external_disabled = select_outputs(["DP-1", "eDP-1"], &names(&["DP-1"]), &lid_closed());
    assert_eq!(external_disabled.lit, names(&["eDP-1"]));
}

#[test]
fn only_the_fallback_and_covered_panels_are_decided_by_policy() {
    let docked = select_outputs(["DP-1", "eDP-1"], &names(&[]), &lid_closed());
    assert!(docked.policy.overrides("eDP-1"));
    assert!(!docked.policy.overrides("DP-1"));

    let fallback = select_outputs(["DSI-1"], &names(&["DSI-1"]), &open());
    assert!(fallback.policy.overrides("DSI-1"));

    let preferred = select_outputs(["DP-1", "DSI-1"], &names(&["DSI-1"]), &open());
    assert!(!preferred.policy.overrides("DSI-1"));
}

#[test]
fn settings_changes_during_a_fallback_keep_the_saved_preference() {
    let saved = names(&["DSI-1"]);
    let reconciled = reconcile_disabled_outputs(&["DSI-1"], &saved, &open(), |_| true);
    assert_eq!(reconciled, saved);
}

#[test]
fn settings_changes_in_clamshell_mode_keep_the_panel_enabled() {
    let reconciled =
        reconcile_disabled_outputs(&["DP-1", "eDP-1"], &names(&[]), &lid_closed(), |name| {
            name == "DP-1"
        });
    assert!(reconciled.is_empty());
}

#[test]
fn enabling_another_display_during_a_fallback_keeps_the_fallback_lit() {
    let reconciled = reconcile_disabled_outputs(
        &["DSI-1", "HDMI-A-1"],
        &names(&["DSI-1", "HDMI-A-1"]),
        &open(),
        |_| true,
    );
    assert!(reconciled.is_empty());
}

#[test]
fn explicit_toggles_become_saved_preferences() {
    let reconciled = reconcile_disabled_outputs(&["DP-1", "DSI-1"], &names(&[]), &open(), |name| {
        name == "DP-1"
    });
    assert_eq!(reconciled, names(&["DSI-1"]));

    let reconciled =
        reconcile_disabled_outputs(&["DP-1", "DSI-1"], &names(&["DSI-1"]), &open(), |_| true);
    assert!(reconciled.is_empty());
}

#[test]
fn a_monitor_covers_the_phone_screen_once_it_has_shown_a_frame() {
    let waiting = monitor_covers(&[]);
    let selection = select_outputs(["DP-1", "DSI-1"], &names(&[]), &waiting);
    assert_eq!(selection.lit, names(&["DP-1", "DSI-1"]));
    assert_eq!(selection.policy, OutputPolicy::Preferred);

    let shown = monitor_covers(&["DP-1"]);
    let selection = select_outputs(["DP-1", "DSI-1"], &names(&[]), &shown);
    assert_eq!(selection.lit, names(&["DP-1"]));
    assert_eq!(selection.dark_panels(), ["DSI-1"]);
    assert_eq!(
        selection.policy,
        OutputPolicy::Clamshell {
            covered: vec!["DSI-1".to_owned()],
            reason: CoverReason::Monitor,
        }
    );
}

#[test]
fn a_monitor_covers_nothing_while_the_phone_screen_stays_on_beside_it() {
    let mut cover = monitor_covers(&["DP-1"]);
    cover.monitor_covers = false;
    let selection = select_outputs(["DP-1", "DSI-1"], &names(&[]), &cover);
    assert_eq!(selection.lit, names(&["DP-1", "DSI-1"]));
}

#[test]
fn a_monitor_that_disabled_turns_off_covers_nothing() {
    let cover = monitor_covers(&["DP-1"]);
    let selection = select_outputs(["DP-1", "DSI-1"], &names(&["DP-1"]), &cover);
    assert_eq!(selection.lit, names(&["DSI-1"]));
    assert_eq!(selection.policy, OutputPolicy::Preferred);

    // Every output disabled: the visible panel is the fallback, not the
    // monitor that was told to stay off.
    let selection = select_outputs(["DP-1", "DSI-1"], &names(&["DP-1", "DSI-1"]), &cover);
    assert_eq!(selection.lit, names(&["DSI-1"]));
}

#[test]
fn unplugging_the_monitor_lights_the_phone_screen() {
    let cover = monitor_covers(&["DP-1"]);
    let selection = select_outputs(["DSI-1"], &names(&[]), &cover);
    assert_eq!(selection.lit, names(&["DSI-1"]));
    assert_eq!(selection.policy, OutputPolicy::Preferred);
}

#[test]
fn settings_changes_beside_a_covering_monitor_keep_the_panel_enabled() {
    let cover = monitor_covers(&["DP-1"]);
    let reconciled = reconcile_disabled_outputs(&["DP-1", "DSI-1"], &names(&[]), &cover, |name| {
        name == "DP-1"
    });
    assert!(reconciled.is_empty());
}

#[test]
fn a_monitor_that_never_shows_a_frame_fails_and_covers_nothing() {
    let mut checks = MonitorChecks::default();
    for _ in 1..UNTIMED_FLIPS_BEFORE_FAILURE {
        assert_eq!(checks.record("DP-1", MonitorFlip::Untimed), None);
    }
    assert_eq!(
        checks.record("DP-1", MonitorFlip::Untimed),
        Some(MonitorChange::Failed)
    );
    // A late frame does not bring it back: only a reconnection does.
    assert_eq!(checks.record("DP-1", MonitorFlip::Timed), None);
    assert!(!checks.shown("DP-1"));

    checks.retain_connected(|_| false);
    assert_eq!(
        checks.record("DP-1", MonitorFlip::Timed),
        Some(MonitorChange::Shown)
    );
}

#[test]
fn a_monitor_whose_frames_stop_fails() {
    let mut checks = MonitorChecks::default();
    assert_eq!(
        checks.record("DP-1", MonitorFlip::Timed),
        Some(MonitorChange::Shown)
    );
    for _ in 1..UNTIMED_FLIPS_BEFORE_FAILURE {
        assert_eq!(checks.record("DP-1", MonitorFlip::Untimed), None);
    }
    assert!(checks.shown("DP-1"));
    assert_eq!(
        checks.record("DP-1", MonitorFlip::Untimed),
        Some(MonitorChange::Failed)
    );
    assert!(!checks.shown("DP-1"));
}

#[test]
fn a_timed_flip_ends_a_run_of_untimed_ones() {
    let mut checks = MonitorChecks::default();
    checks.record("DP-1", MonitorFlip::Timed);
    for _ in 0..3 {
        for _ in 1..UNTIMED_FLIPS_BEFORE_FAILURE {
            checks.record("DP-1", MonitorFlip::Untimed);
        }
        assert_eq!(checks.record("DP-1", MonitorFlip::Timed), None);
    }
    assert!(checks.shown("DP-1"));
}

#[test]
fn a_stall_fails_a_monitor_at_once() {
    let mut checks = MonitorChecks::default();
    checks.record("DP-1", MonitorFlip::Timed);
    assert_eq!(
        checks.record("DP-1", MonitorFlip::Stalled),
        Some(MonitorChange::Failed)
    );
    let cover = PanelCover {
        lid_closed: false,
        monitor_covers: true,
        monitors: checks,
    };
    let selection = select_outputs(["DP-1", "DSI-1"], &names(&[]), &cover);
    assert_eq!(selection.lit, names(&["DP-1", "DSI-1"]));
}

#[test]
fn built_in_panels_are_never_followed_as_monitors() {
    let mut checks = MonitorChecks::default();
    assert_eq!(checks.record("DSI-1", MonitorFlip::Timed), None);
    assert!(!checks.shown("DSI-1"));
}

#[test]
fn only_a_dark_panel_waits_for_the_debounce_and_only_while_a_monitor_may_cover_it() {
    let cover = monitor_covers(&[]);
    assert!(cover.panel_waits_for_debounce("DSI-1", false));
    assert!(!cover.panel_waits_for_debounce("DSI-1", true));
    assert!(!cover.panel_waits_for_debounce("DP-1", false));
    assert!(!open().panel_waits_for_debounce("DSI-1", false));
}
