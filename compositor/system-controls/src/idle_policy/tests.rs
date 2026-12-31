use super::*;

fn output(id: u64) -> OutputId {
    OutputId(id)
}

fn configuration(
    lock_timeout: Option<Duration>,
    dpms_timeout: Option<Duration>,
    suspend_timeout: Option<Duration>,
) -> IdlePolicyConfiguration {
    IdlePolicyConfiguration {
        lock_timeout,
        dpms_timeout,
        suspend_timeout,
        suspend_mode: SuspendMode::SystemDefault,
        idle_sleep: IdleSleep::Suspend,
        power_button_action: PowerButtonAction::Dpms,
        power_button_long_press: PowerButtonLongPress::Nothing,
        lock_after_screen_off: None,
    }
}

fn packet(flags: u8, lock_ms: u64, dpms_ms: u64, suspend_ms: u64) -> [u8; PACKET_BYTES] {
    let mut packet = [0; PACKET_BYTES];
    packet[0] = PACKET_VERSION;
    packet[1] = flags;
    packet[8..16].copy_from_slice(&lock_ms.to_le_bytes());
    packet[16..24].copy_from_slice(&dpms_ms.to_le_bytes());
    packet[24..32].copy_from_slice(&suspend_ms.to_le_bytes());
    packet
}

#[test]
fn packet_is_versioned_bounded_ordered_and_preserves_optional_actions() {
    assert_eq!(
        decode_configuration(&packet(
            LOCK_ENABLED | DPMS_ENABLED,
            60_000,
            120_000,
            180_000
        ))
        .unwrap(),
        configuration(
            Some(Duration::from_secs(60)),
            Some(Duration::from_secs(120)),
            None,
        )
    );
    assert_eq!(
        decode_configuration(&0u64.to_le_bytes()).unwrap(),
        IdlePolicyConfiguration::default()
    );
    assert_eq!(
        decode_configuration(&60_000u64.to_le_bytes()).unwrap(),
        configuration(None, Some(Duration::from_secs(60)), None)
    );
    assert!(matches!(
        decode_configuration(&[0; 7]),
        Err(IdlePolicyPacketError::InvalidSize(7))
    ));
    assert!(matches!(
        decode_configuration(&packet(0x80, 1, 1, 1)),
        Err(IdlePolicyPacketError::InvalidFlags(0x80))
    ));
    let mut selected_mode = packet(0, 1, 1, 1);
    selected_mode[2] = SuspendMode::Deep as u8;
    assert_eq!(
        decode_configuration(&selected_mode).unwrap().suspend_mode,
        SuspendMode::Deep
    );
    selected_mode[3] = PowerButtonAction::Hibernate as u8;
    assert_eq!(
        decode_configuration(&selected_mode)
            .unwrap()
            .power_button_action,
        PowerButtonAction::Hibernate
    );
    let mut suspend_mode_configuration = selected_mode;
    suspend_mode_configuration[0] = SUSPEND_MODE_CONFIGURATION_PACKET_VERSION;
    suspend_mode_configuration[3] = 0;
    assert_eq!(
        decode_configuration(&suspend_mode_configuration)
            .unwrap()
            .power_button_action,
        PowerButtonAction::Dpms
    );
    let mut legacy_configuration = selected_mode;
    legacy_configuration[0] = LEGACY_CONFIGURATION_PACKET_VERSION;
    legacy_configuration[2] = 0;
    legacy_configuration[3] = 0;
    assert_eq!(
        decode_configuration(&legacy_configuration)
            .unwrap()
            .suspend_mode,
        SuspendMode::SystemDefault
    );
    selected_mode[2] = 9;
    assert!(matches!(
        decode_configuration(&selected_mode),
        Err(IdlePolicyPacketError::InvalidSuspendMode(9))
    ));
    selected_mode[2] = 0x63;
    assert!(matches!(
        decode_configuration(&selected_mode),
        Err(IdlePolicyPacketError::InvalidIdleSleep(6))
    ));
    selected_mode[2] = SuspendMode::SystemDefault as u8;
    selected_mode[3] = 9;
    assert!(matches!(
        decode_configuration(&selected_mode),
        Err(IdlePolicyPacketError::InvalidPowerButtonAction(9))
    ));
    assert!(matches!(
        decode_configuration(&packet(0, 0, 1, 1)),
        Err(IdlePolicyPacketError::ZeroTimeout("lock"))
    ));
    assert!(matches!(
        decode_configuration(&packet(0, 2, 1, 1)),
        Err(IdlePolicyPacketError::TimeoutAfterSuspend("lock"))
    ));
    let too_large = u64::try_from(MAX_TIMEOUT.as_millis()).unwrap() + 1;
    assert!(matches!(
        decode_configuration(&packet(0, 1, 1, too_large)),
        Err(IdlePolicyPacketError::TimeoutTooLarge {
            action: "suspend",
            milliseconds,
        }) if milliseconds == too_large
    ));
}

#[test]
fn version_five_packs_the_long_press_over_the_power_button_action() {
    let mut packet = packet(0, 1, 1, 1);
    packet[3] = (PowerButtonLongPress::PowerMenu as u8) << 4 | PowerButtonAction::Suspend as u8;
    let configuration = decode_configuration(&packet).unwrap();
    assert_eq!(
        configuration.power_button_action,
        PowerButtonAction::Suspend
    );
    assert_eq!(
        configuration.power_button_long_press,
        PowerButtonLongPress::PowerMenu
    );
    packet[3] = 5 << 4;
    assert!(matches!(
        decode_configuration(&packet),
        Err(IdlePolicyPacketError::InvalidPowerButtonLongPress(5))
    ));
    // Version 4 has no long press: its high nibble is the action's.
    packet[0] = SCREEN_OFF_LOCK_PACKET_VERSION;
    packet[3] = 1 << 4;
    assert!(matches!(
        decode_configuration(&packet),
        Err(IdlePolicyPacketError::InvalidPowerButtonAction(0x10))
    ));
    packet[3] = PowerButtonAction::PowerOff as u8;
    assert_eq!(
        decode_configuration(&packet)
            .unwrap()
            .power_button_long_press,
        PowerButtonLongPress::Nothing
    );
}

#[test]
fn held_power_button_is_a_long_press_only_while_its_toggle_waits() {
    let start = Instant::now();
    let mut button = PowerButton::default();
    button.note_key("pmic", true, true, start);
    assert!(!button.take_toggle(true));
    assert!(!button.take_long_press(start + LONG_PRESS / 2));
    assert_eq!(
        button.limit_dispatch_timeout(start, Duration::from_secs(1)),
        LONG_PRESS
    );
    assert!(button.take_long_press(start + LONG_PRESS));
    button.note_key("pmic", false, true, start + LONG_PRESS * 2);
    assert!(!button.take_toggle(true), "the long press took the release");

    // A short press still toggles on release.
    button.note_key("pmic", true, true, start);
    button.note_key("pmic", false, true, start + LONG_PRESS / 2);
    assert!(!button.take_long_press(start + LONG_PRESS));
    assert!(button.take_toggle(true));

    // A press that acted at once, as on a dark screen, holds no long press.
    button.note_key("pmic", true, false, start);
    assert!(button.take_toggle(false));
    assert!(!button.take_long_press(start + LONG_PRESS));
    assert_eq!(
        button.limit_dispatch_timeout(start, Duration::from_secs(1)),
        Duration::from_secs(1)
    );

    // Volume Down makes it a screenshot, never a long press.
    button.note_key("pmic", false, false, start);
    button.note_key("pmic", true, true, start);
    assert_eq!(button.note_volume_down(true, true), VolumeDownRoute::Take);
    assert!(!button.take_long_press(start + LONG_PRESS));
}

#[test]
fn stay_awake_packet_is_one_known_byte() {
    assert_eq!(decode_stay_awake(&[0]), Some(false));
    assert_eq!(decode_stay_awake(&[1]), Some(true));
    for packet in [&[][..], &[2], &[1, 0]] {
        assert_eq!(decode_stay_awake(packet), None);
    }
}

#[test]
fn display_power_packet_is_one_known_byte() {
    assert_eq!(decode_display_power(&[1]), Ok(DisplayPowerRequest::Off));
    assert_eq!(decode_display_power(&[2]), Ok(DisplayPowerRequest::On));
    for packet in [&[][..], &[0], &[3], &[1, 0]] {
        assert_eq!(
            decode_display_power(packet),
            Err(DisplayPowerPacketError::InvalidPacket)
        );
    }
}

#[test]
fn power_button_system_actions_map_to_logind_methods() {
    assert_eq!(PowerButtonAction::Dpms.logind_method(), None);
    assert_eq!(PowerButtonAction::Suspend.logind_method(), Some("Suspend"));
    assert_eq!(
        PowerButtonAction::Hibernate.logind_method(),
        Some("Hibernate")
    );
    assert_eq!(
        PowerButtonAction::PowerOff.logind_method(),
        Some("PowerOff")
    );
}

#[test]
fn power_button_toggles_once_per_press_and_consumes_release() {
    let mut button = PowerButton::default();
    button.note_key("pmic", true, false, Instant::now());
    assert!(button.take_toggle(false));
    button.note_key("pmic", true, false, Instant::now());
    button.note_key("pmic", false, false, Instant::now());
    assert!(!button.take_toggle(false));
    button.note_key("pmic", true, false, Instant::now());
    assert!(button.take_toggle(false));
    button.remove_device("pmic");
    button.note_key("pmic", true, false, Instant::now());
    assert!(button.take_toggle(false));
}

#[test]
fn two_power_presses_in_one_dispatch_leave_power_unchanged() {
    let mut button = PowerButton::default();
    for _ in 0..2 {
        button.note_key("pmic", true, false, Instant::now());
        button.note_key("pmic", false, false, Instant::now());
    }
    assert!(!button.take_toggle(false));
}

#[test]
fn power_then_volume_down_takes_a_screenshot_instead_of_the_toggle() {
    let mut button = PowerButton::default();
    button.note_key("pmic", true, true, Instant::now());
    assert!(!button.take_toggle(true), "waits for the release");
    assert_eq!(button.note_volume_down(true, true), VolumeDownRoute::Take);
    assert!(button.take_screenshot());
    button.note_key("pmic", false, true, Instant::now());
    assert!(!button.take_toggle(true));
    assert_eq!(button.note_volume_down(false, true), VolumeDownRoute::Take);
    assert!(!button.take_screenshot());
}

#[test]
fn volume_down_then_power_takes_a_screenshot_and_no_volume_step() {
    let mut button = PowerButton::default();
    assert_eq!(
        button.note_volume_down(true, true),
        VolumeDownRoute::HoldBack
    );
    button.note_key("pmic", true, true, Instant::now());
    assert!(button.take_screenshot());
    assert!(
        !button.take_held_volume_down(),
        "the press never reaches the seat"
    );
    button.note_key("pmic", false, true, Instant::now());
    assert!(!button.take_toggle(true));
    assert_eq!(button.note_volume_down(false, true), VolumeDownRoute::Take);
}

#[test]
fn held_back_volume_down_is_delivered_when_power_does_not_follow() {
    let mut button = PowerButton::default();
    assert_eq!(
        button.note_volume_down(true, true),
        VolumeDownRoute::HoldBack
    );
    assert!(button.take_held_volume_down());
    assert_eq!(
        button.note_volume_down(false, true),
        VolumeDownRoute::Deliver
    );

    // A quick tap releases before the wait ends.
    assert_eq!(
        button.note_volume_down(true, true),
        VolumeDownRoute::HoldBack
    );
    assert_eq!(
        button.note_volume_down(false, true),
        VolumeDownRoute::DeliverHeldPress
    );
    assert!(!button.take_held_volume_down());

    // Power after the press went through: a screenshot, the keys stay volume.
    assert_eq!(
        button.note_volume_down(true, true),
        VolumeDownRoute::HoldBack
    );
    assert!(button.take_held_volume_down());
    button.note_key("pmic", true, true, Instant::now());
    assert!(button.take_screenshot());
    button.note_key("pmic", false, true, Instant::now());
    assert_eq!(
        button.note_volume_down(false, true),
        VolumeDownRoute::Deliver
    );
}

#[test]
fn power_alone_toggles_on_release_with_chords_and_volume_stays_volume() {
    let mut button = PowerButton::default();
    button.note_key("pmic", true, true, Instant::now());
    button.note_key("pmic", false, true, Instant::now());
    assert!(button.take_toggle(true));
    assert!(!button.take_screenshot());

    // Without chords, Volume Down never waits or joins Power.
    button.note_key("pmic", true, false, Instant::now());
    assert_eq!(
        button.note_volume_down(true, false),
        VolumeDownRoute::Deliver
    );
    assert!(button.take_toggle(false));
    assert!(!button.take_screenshot());
    assert_eq!(
        button.note_volume_down(false, false),
        VolumeDownRoute::Deliver
    );
}

#[test]
fn power_button_wakes_double_tap_and_external_blank_and_resets_idle() {
    let now = Instant::now();
    let mut policy = IdlePolicy::default();
    policy.blank_now([(output(1), true)]);
    assert_eq!(
        policy.toggle_now([(output(1), false)], now).power_requests,
        [IdlePowerRequest {
            output: output(1),
            powered: true,
        }]
    );
    assert!(policy.note_activity(now).is_empty());
    assert_eq!(
        policy.toggle_now([(output(1), true)], now).power_requests,
        [IdlePowerRequest {
            output: output(1),
            powered: false,
        }]
    );
    policy.note_external_power_request(output(1), false);
    assert_eq!(
        policy.toggle_now([(output(1), false)], now).power_requests,
        [IdlePowerRequest {
            output: output(1),
            powered: true,
        }]
    );
    assert_eq!(policy.last_activity, now);
}

#[test]
fn idle_inhibitor_cannot_undo_a_power_button_blank() {
    let now = Instant::now();
    let mut policy = IdlePolicy::default();
    policy.toggle_now([(output(1), true)], now);
    assert!(
        policy
            .evaluate(now, true, [(output(1), false)])
            .power_requests
            .is_empty()
    );
    assert_eq!(
        policy.toggle_now([(output(1), false)], now).power_requests,
        [IdlePowerRequest {
            output: output(1),
            powered: true,
        }]
    );
}

#[test]
fn a_screen_off_is_the_users_only_when_they_asked_for_it() {
    let now = Instant::now();
    let timeout = Duration::from_secs(30);
    let lit = [(output(1), true)];
    let mut policy = IdlePolicy::default();
    policy.configure(configuration(None, Some(timeout), None), now);

    policy.toggle_now(lit, now);
    assert!(policy.blanked_by_user(output(1)));
    assert!(!policy.blanked_by_user(output(2)));
    // Pressed again before the screen is dark: it stays lit.
    assert!(policy.toggle_now([(output(1), false)], now).power_requests[0].powered);
    assert!(!policy.blanked_by_user(output(1)));

    let due = now + timeout;
    assert!(!policy.evaluate(due, false, lit).power_requests[0].powered);
    assert!(!policy.blanked_by_user(output(1)));
    // The button makes a screen that is timing out the user's.
    policy.toggle_now(lit, due);
    assert!(policy.blanked_by_user(output(1)));
    policy.note_activity(due);
    assert!(!policy.blanked_by_user(output(1)));
}

#[test]
fn a_hold_that_ends_on_a_dark_screen_still_lets_the_system_sleep() {
    let now = Instant::now();
    let timeout = Duration::from_secs(300);
    let mut policy = IdlePolicy::default();
    policy.configure(configuration(None, None, Some(timeout)), now);
    policy.evaluate(now, true, [(output(1), true)]);
    policy.toggle_now([(output(1), true)], now);
    assert_eq!(policy.next_deadline(), None);

    policy.note_inhibition_ended(now);
    let due = now + timeout;
    assert_eq!(policy.next_deadline(), Some(due));
    // An app that still inhibits is asked when the sleep is due.
    assert!(!policy.evaluate(due, true, [(output(1), false)]).suspend);
    policy.note_inhibition_ended(due);
    let due = due + timeout;
    assert!(policy.evaluate(due, false, [(output(1), false)]).suspend);
}

#[test]
fn power_button_locks_when_blanking_but_does_not_relock_on_wake() {
    let now = Instant::now();
    let mut policy = IdlePolicy::default();
    policy.configure(
        configuration(Some(Duration::from_secs(300)), None, None),
        now,
    );
    let sleep = policy.toggle_now([(output(1), true)], now);
    assert!(sleep.lock);
    assert!(!sleep.suspend);
    assert!(!sleep.power_requests[0].powered);

    let wake = policy.toggle_now([(output(1), false)], now);
    assert!(!wake.lock);
    assert!(!wake.suspend);
    assert!(wake.power_requests[0].powered);
    assert!(!policy.toggle_now([], now).lock);
}

#[test]
fn power_button_does_not_lock_when_locking_is_off() {
    let now = Instant::now();
    let mut policy = IdlePolicy::default();
    policy.configure(configuration(None, None, None), now);
    let sleep = policy.toggle_now([(output(1), true)], now);
    assert!(!sleep.lock);
    assert!(!sleep.power_requests[0].powered);
}

#[test]
fn explicit_blank_uses_native_input_to_wake_without_an_idle_timeout() {
    let started = Instant::now();
    let mut policy = IdlePolicy::default();
    assert_eq!(
        policy.blank_now([(output(1), true), (output(2), false)]),
        [IdlePowerRequest {
            output: output(1),
            powered: false,
        }]
    );
    assert_eq!(
        policy.note_activity(started),
        [IdlePowerRequest {
            output: output(1),
            powered: true,
        }]
    );
}

#[test]
fn inactivity_triggers_lock_dpms_and_suspend_once_in_threshold_order() {
    let started = Instant::now();
    let mut policy = IdlePolicy::default();
    policy.configure(
        configuration(
            Some(Duration::from_secs(5)),
            Some(Duration::from_secs(10)),
            Some(Duration::from_secs(15)),
        ),
        started,
    );

    let lock = policy.evaluate(
        started + Duration::from_secs(5),
        false,
        [(output(1), true), (output(2), false)],
    );
    assert!(lock.lock);
    assert!(!lock.suspend);
    assert!(lock.power_requests.is_empty());

    let dpms = policy.evaluate(
        started + Duration::from_secs(10),
        false,
        [(output(1), true), (output(2), false)],
    );
    assert!(!dpms.lock);
    assert!(!dpms.suspend);
    assert_eq!(
        dpms.power_requests,
        [IdlePowerRequest {
            output: output(1),
            powered: false,
        }]
    );

    let suspend = policy.evaluate(
        started + Duration::from_secs(15),
        false,
        [(output(1), false), (output(2), false)],
    );
    assert!(!suspend.lock);
    assert!(suspend.suspend);
    assert!(suspend.power_requests.is_empty());
    assert!(
        policy
            .evaluate(
                started + Duration::from_secs(20),
                false,
                [(output(1), false)],
            )
            .eq(&IdlePolicyActions::default())
    );

    assert_eq!(
        policy.note_activity(started + Duration::from_secs(21)),
        [IdlePowerRequest {
            output: output(1),
            powered: true,
        }]
    );
    assert!(
        policy
            .evaluate(
                started + Duration::from_secs(26),
                false,
                [(output(1), true)],
            )
            .lock
    );
}

#[test]
fn resume_without_input_suspends_again_after_a_fresh_interval() {
    let started = Instant::now();
    let mut policy = IdlePolicy::default();
    policy.configure(
        configuration(
            Some(Duration::from_secs(5)),
            Some(Duration::from_secs(10)),
            Some(Duration::from_secs(15)),
        ),
        started,
    );
    policy.evaluate(started + Duration::from_secs(5), false, [(output(1), true)]);
    policy.evaluate(
        started + Duration::from_secs(10),
        false,
        [(output(1), true)],
    );
    assert!(
        policy
            .evaluate(
                started + Duration::from_secs(15),
                false,
                [(output(1), false)]
            )
            .suspend
    );
    assert_eq!(policy.next_deadline(), None);

    // An alarm wakes the system; `Instant` did not advance during sleep.
    let resumed = started + Duration::from_secs(16);
    policy.note_resume(resumed, false);
    assert_eq!(
        policy.next_deadline(),
        Some(resumed + Duration::from_secs(5))
    );
    let early = policy.evaluate(
        resumed + Duration::from_secs(1),
        false,
        [(output(1), false)],
    );
    assert!(!early.suspend);
    assert!(early.power_requests.is_empty());

    // The dark screen stays dark and the locked session stays locked.
    let display_off = policy.evaluate(
        resumed + Duration::from_secs(10),
        false,
        [(output(1), false)],
    );
    assert!(display_off.power_requests.is_empty());
    assert!(!display_off.suspend);
    let suspend = policy.evaluate(
        resumed + Duration::from_secs(15),
        false,
        [(output(1), false)],
    );
    assert!(suspend.suspend);
    assert!(suspend.power_requests.is_empty());

    // A touch still lights the screen the idle policy blanked.
    assert_eq!(
        policy.note_activity(resumed + Duration::from_secs(20)),
        [IdlePowerRequest {
            output: output(1),
            powered: true,
        }]
    );
}

#[test]
fn equal_dpms_and_suspend_thresholds_commit_display_off_first() {
    let started = Instant::now();
    let mut policy = IdlePolicy::default();
    policy.configure(
        configuration(
            None,
            Some(Duration::from_secs(10)),
            Some(Duration::from_secs(10)),
        ),
        started,
    );

    let first = policy.evaluate(
        started + Duration::from_secs(10),
        false,
        [(output(1), true)],
    );
    assert!(!first.suspend);
    assert_eq!(first.power_requests.len(), 1);
    assert_eq!(
        policy.next_deadline(),
        Some(started + Duration::from_secs(10))
    );

    let second = policy.evaluate(
        started + Duration::from_secs(10),
        false,
        [(output(1), false)],
    );
    assert!(second.suspend);
    assert!(second.power_requests.is_empty());
}

#[test]
fn equal_lock_and_dpms_thresholds_delay_lock_until_after_display_off() {
    let started = Instant::now();
    let mut policy = IdlePolicy::default();
    policy.configure(
        configuration(
            Some(Duration::from_secs(10)),
            Some(Duration::from_secs(10)),
            None,
        ),
        started,
    );

    let display_off = policy.evaluate(
        started + Duration::from_secs(10),
        false,
        [(output(1), true)],
    );
    assert!(!display_off.lock);
    assert_eq!(
        display_off.power_requests,
        [IdlePowerRequest {
            output: output(1),
            powered: false,
        }]
    );
    assert_eq!(
        policy.next_deadline(),
        Some(started + Duration::from_secs(15))
    );
    assert!(
        policy
            .evaluate(
                started + Duration::from_secs(14),
                false,
                [(output(1), false)],
            )
            .eq(&IdlePolicyActions::default())
    );

    let lock = policy.evaluate(
        started + Duration::from_secs(15),
        false,
        [(output(1), false)],
    );
    assert!(lock.lock);
    assert!(lock.power_requests.is_empty());
}

#[test]
fn equal_suspend_threshold_waits_for_the_delayed_lock() {
    let started = Instant::now();
    let mut policy = IdlePolicy::default();
    policy.configure(
        configuration(
            Some(Duration::from_secs(10)),
            Some(Duration::from_secs(10)),
            Some(Duration::from_secs(10)),
        ),
        started,
    );

    let display_off = policy.evaluate(
        started + Duration::from_secs(10),
        false,
        [(output(1), true)],
    );
    assert!(!display_off.lock);
    assert!(!display_off.suspend);
    assert_eq!(display_off.power_requests.len(), 1);
    assert_eq!(
        policy.next_deadline(),
        Some(started + Duration::from_secs(15))
    );

    let lock_and_suspend = policy.evaluate(
        started + Duration::from_secs(15),
        false,
        [(output(1), false)],
    );
    assert!(lock_and_suspend.lock);
    assert!(lock_and_suspend.suspend);
    assert!(lock_and_suspend.power_requests.is_empty());
}

#[test]
fn disabled_dpms_does_not_delay_an_equal_configured_lock_timeout() {
    let started = Instant::now();
    let mut policy = IdlePolicy::default();
    policy.configure(
        configuration(Some(Duration::from_secs(10)), None, None),
        started,
    );

    assert!(
        policy
            .evaluate(
                started + Duration::from_secs(10),
                false,
                [(output(1), true)],
            )
            .lock
    );
}

#[test]
fn inhibition_resets_every_action_and_can_wake_a_blanked_output() {
    let started = Instant::now();
    let mut policy = IdlePolicy::default();
    policy.configure(
        configuration(
            Some(Duration::from_secs(5)),
            Some(Duration::from_secs(10)),
            Some(Duration::from_secs(15)),
        ),
        started,
    );
    assert!(
        !policy
            .evaluate(
                started + Duration::from_secs(10),
                false,
                [(output(7), true)],
            )
            .power_requests[0]
            .powered
    );
    assert_eq!(
        policy
            .evaluate(
                started + Duration::from_secs(11),
                true,
                [(output(7), false)],
            )
            .power_requests,
        [IdlePowerRequest {
            output: output(7),
            powered: true,
        }]
    );
    assert!(
        policy
            .evaluate(started + Duration::from_secs(50), true, [(output(7), true)],)
            .eq(&IdlePolicyActions::default())
    );
    assert!(
        policy
            .evaluate(
                started + Duration::from_secs(51),
                false,
                [(output(7), true)],
            )
            .eq(&IdlePolicyActions::default())
    );
    assert!(
        policy
            .evaluate(
                started + Duration::from_secs(56),
                false,
                [(output(7), true)],
            )
            .lock
    );
}

#[test]
fn manual_power_request_is_not_undone_by_activity() {
    let started = Instant::now();
    let mut policy = IdlePolicy::default();
    policy.configure(
        configuration(None, Some(Duration::from_secs(1)), None),
        started,
    );
    policy.evaluate(started + Duration::from_secs(1), false, [(output(3), true)]);
    policy.note_external_power_request(output(3), false);
    assert!(
        policy
            .note_activity(started + Duration::from_secs(2))
            .is_empty()
    );
}

#[test]
fn hardware_wake_is_one_way_targets_one_output_and_resets_idle() {
    let now = Instant::now();
    let mut policy = IdlePolicy::default();
    policy.configure(configuration(None, Some(Duration::from_secs(1)), None), now);
    policy.blank_now([(output(1), true), (output(2), true)]);
    policy.note_external_power_request(output(1), false);
    let request = policy.wake_output_now(output(1), now + Duration::from_secs(2));
    assert_eq!(
        request,
        IdlePowerRequest {
            output: output(1),
            powered: true
        }
    );
    assert!(policy.blanked_outputs.contains(&output(2)));
    assert_eq!(
        policy.wake_output_now(output(1), now + Duration::from_secs(2)),
        request
    );
    assert!(
        policy
            .evaluate(
                now + Duration::from_millis(2500),
                false,
                [(output(1), true), (output(2), false)]
            )
            .power_requests
            .is_empty()
    );
}

#[test]
fn screen_off_lock_delay_is_a_version_four_flag() {
    let mut delayed = packet(
        DPMS_ENABLED | SCREEN_OFF_LOCK_ENABLED,
        60_000,
        30_000,
        60_000,
    );
    delayed[4..8].copy_from_slice(&5_000u32.to_le_bytes());
    assert_eq!(
        decode_configuration(&delayed)
            .unwrap()
            .lock_after_screen_off,
        Some(Duration::from_secs(5))
    );
    let mut at_once = delayed;
    at_once[4..8].fill(0);
    assert_eq!(
        decode_configuration(&at_once)
            .unwrap()
            .lock_after_screen_off,
        Some(Duration::ZERO)
    );
    let mut stray = delayed;
    stray[1] = DPMS_ENABLED;
    assert_eq!(
        decode_configuration(&stray),
        Err(IdlePolicyPacketError::NonZeroReservedBytes)
    );
    let mut older = at_once;
    older[0] = POWER_BUTTON_CONFIGURATION_PACKET_VERSION;
    assert_eq!(
        decode_configuration(&older),
        Err(IdlePolicyPacketError::InvalidFlags(
            DPMS_ENABLED | SCREEN_OFF_LOCK_ENABLED
        ))
    );
}

#[test]
fn power_button_locks_after_the_screen_off_delay_unless_woken() {
    let now = Instant::now();
    let mut policy = IdlePolicy::default();
    policy.configure(
        IdlePolicyConfiguration {
            lock_after_screen_off: Some(Duration::from_secs(5)),
            ..configuration(None, None, None)
        },
        now,
    );
    let sleep = policy.toggle_now([(output(1), true)], now);
    assert!(!sleep.lock);
    assert_eq!(policy.next_deadline(), Some(now + Duration::from_secs(5)));
    // Playback holds idling off, not the lock of a screen turned off.
    assert!(
        !policy
            .evaluate(now + Duration::from_secs(4), true, [(output(1), false)])
            .lock
    );
    assert!(
        policy
            .evaluate(now + Duration::from_secs(5), true, [(output(1), false)])
            .lock
    );
    assert_eq!(policy.next_deadline(), None);

    policy.toggle_now([(output(1), false)], now);
    policy.toggle_now([(output(1), true)], now);
    policy.toggle_now([(output(1), false)], now + Duration::from_secs(1));
    assert_eq!(policy.next_deadline(), None);
    assert!(
        !policy
            .evaluate(now + Duration::from_secs(9), false, [(output(1), true)])
            .lock
    );
}

#[test]
fn idle_screen_off_starts_the_lock_delay_and_zero_locks_with_it() {
    let now = Instant::now();
    let dpms = Duration::from_secs(30);
    let mut policy = IdlePolicy::default();
    policy.configure(
        IdlePolicyConfiguration {
            lock_after_screen_off: Some(Duration::from_secs(10)),
            ..configuration(None, Some(dpms), None)
        },
        now,
    );
    let off = policy.evaluate(now + dpms, false, [(output(1), true)]);
    assert!(!off.power_requests[0].powered);
    assert!(!off.lock);
    assert_eq!(
        policy.next_deadline(),
        Some(now + dpms + Duration::from_secs(10))
    );
    assert!(
        policy
            .evaluate(
                now + dpms + Duration::from_secs(10),
                false,
                [(output(1), false)]
            )
            .lock
    );

    let mut policy = IdlePolicy::default();
    policy.configure(
        IdlePolicyConfiguration {
            lock_after_screen_off: Some(Duration::ZERO),
            ..configuration(None, Some(dpms), None)
        },
        now,
    );
    assert!(policy.evaluate(now + dpms, false, [(output(1), true)]).lock);
    let mut policy = IdlePolicy::default();
    policy.configure(
        IdlePolicyConfiguration {
            lock_after_screen_off: Some(Duration::ZERO),
            ..configuration(None, None, None)
        },
        now,
    );
    assert!(policy.toggle_now([(output(1), true)], now).lock);
}

fn phone_beside_desk(now: Instant) -> IdlePolicy {
    let mut policy = IdlePolicy::default();
    policy.configure(
        configuration(
            Some(Duration::from_secs(300)),
            Some(Duration::from_secs(30)),
            Some(Duration::from_secs(600)),
        ),
        now,
    );
    assert!(!policy.set_phone_with_desk(Some(output(1)), now));
    policy
}

#[test]
fn power_button_beside_a_desk_toggles_only_the_phone_and_never_locks() {
    let now = Instant::now();
    let mut policy = phone_beside_desk(now);
    let off = policy.toggle_now([(output(1), true), (output(2), true)], now);
    assert_eq!(
        off.power_requests,
        vec![IdlePowerRequest {
            output: output(1),
            powered: false,
        }]
    );
    assert!(!off.lock);
    // Typing at the desk does not light the phone again.
    assert!(
        policy
            .note_activity(now + Duration::from_secs(1))
            .is_empty()
    );
    let on = policy.toggle_now([(output(1), false), (output(2), true)], now);
    assert_eq!(
        on.power_requests,
        vec![IdlePowerRequest {
            output: output(1),
            powered: true,
        }]
    );
}

#[test]
fn phone_panel_idles_on_its_own_clock_beside_a_desk() {
    let now = Instant::now();
    let mut policy = phone_beside_desk(now);
    let later = now + Duration::from_secs(31);
    // The desk was in use the whole time; the phone was not touched.
    policy.note_activity(later - Duration::from_secs(1));
    assert_eq!(
        policy.evaluate_phone(later, false, true),
        Some(IdlePowerRequest {
            output: output(1),
            powered: false,
        })
    );
    let actions = policy.evaluate(later, false, [(output(1), true), (output(2), true)]);
    assert!(actions.power_requests.is_empty());
    assert!(!actions.lock && !actions.suspend);
    // A phone video holds its panel lit.
    let mut policy = phone_beside_desk(now);
    assert_eq!(policy.evaluate_phone(later, true, true), None);
}

#[test]
fn desk_idle_leaves_the_phone_to_its_own_clock_and_never_suspends_while_lit() {
    let now = Instant::now();
    let mut policy = phone_beside_desk(now);
    policy.note_phone_touch(now + Duration::from_secs(29));
    let actions = policy.evaluate(
        now + Duration::from_secs(31),
        false,
        [(output(1), true), (output(2), true)],
    );
    assert_eq!(
        actions.power_requests,
        vec![IdlePowerRequest {
            output: output(2),
            powered: false,
        }]
    );
    let actions = policy.evaluate(
        now + Duration::from_secs(700),
        false,
        [(output(1), true), (output(2), false)],
    );
    assert!(!actions.suspend);
}

#[test]
fn desk_leaving_a_dark_phone_locks_it() {
    let now = Instant::now();
    let mut policy = phone_beside_desk(now);
    policy.toggle_now([(output(1), true), (output(2), true)], now);
    assert!(policy.set_phone_with_desk(None, now));
    let mut policy = phone_beside_desk(now);
    assert!(!policy.set_phone_with_desk(None, now));
}

#[test]
fn the_idle_sleep_rides_in_the_high_nibble_of_the_suspend_mode_byte() {
    let mut sleep = packet(SUSPEND_ENABLED, 60_000, 60_000, 60_000);
    sleep[2] = (IdleSleep::SuspendThenHibernate as u8) << 4 | SuspendMode::Deep as u8;
    let decoded = decode_configuration(&sleep).unwrap();
    assert_eq!(decoded.idle_sleep, IdleSleep::SuspendThenHibernate);
    assert_eq!(decoded.suspend_mode, SuspendMode::Deep);
    assert_eq!(
        decoded.idle_sleep.power_action().logind_method(),
        Some("SuspendThenHibernate")
    );

    sleep[2] = 3 << 4;
    assert_eq!(
        decode_configuration(&sleep),
        Err(IdlePolicyPacketError::InvalidIdleSleep(3))
    );
}

#[test]
fn a_version_5_packet_still_suspends() {
    let mut older = packet(SUSPEND_ENABLED, 60_000, 60_000, 60_000);
    older[0] = LONG_PRESS_PACKET_VERSION;
    older[2] = SuspendMode::S2Idle as u8;
    let decoded = decode_configuration(&older).unwrap();
    assert_eq!(decoded.idle_sleep, IdleSleep::Suspend);
    assert_eq!(decoded.suspend_mode, SuspendMode::S2Idle);

    // Before version 6 the high nibble was never sent: it is no sleep.
    older[2] = 1 << 4;
    assert_eq!(
        decode_configuration(&older),
        Err(IdlePolicyPacketError::InvalidSuspendMode(1 << 4))
    );
}

#[test]
fn the_power_button_never_asks_for_suspend_then_hibernate() {
    assert_eq!(PowerButtonAction::decode(4), None);
}

#[test]
fn a_suspend_inhibitor_lets_the_screen_go_dark_but_holds_sleep() {
    let started = Instant::now();
    let mut policy = IdlePolicy::default();
    policy.configure(
        configuration(
            Some(Duration::from_secs(5)),
            Some(Duration::from_secs(10)),
            Some(Duration::from_secs(15)),
        ),
        started,
    );
    policy.set_suspend_inhibited(true, started);

    assert!(
        policy
            .evaluate(started + Duration::from_secs(5), false, [(output(1), true)])
            .lock
    );
    assert_eq!(
        policy
            .evaluate(
                started + Duration::from_secs(10),
                false,
                [(output(1), true)]
            )
            .power_requests,
        [IdlePowerRequest {
            output: output(1),
            powered: false,
        }]
    );
    assert_eq!(policy.next_deadline(), None);
    assert!(
        !policy
            .evaluate(
                started + Duration::from_secs(60),
                false,
                [(output(1), false)]
            )
            .suspend
    );

    // The sleep the inactivity earned comes once nothing holds it.
    policy.set_suspend_inhibited(false, started);
    assert!(
        policy
            .evaluate(
                started + Duration::from_secs(61),
                false,
                [(output(1), false)]
            )
            .suspend
    );
}

#[test]
fn an_inhibition_that_lapses_is_looked_at_again_when_it_does() {
    let started = Instant::now();
    let mut policy = IdlePolicy::default();
    policy.configure(
        configuration(
            Some(Duration::from_secs(5)),
            Some(Duration::from_secs(10)),
            None,
        ),
        started,
    );
    assert!(
        policy
            .evaluate(started + Duration::from_secs(1), true, [(output(1), true)])
            .power_requests
            .is_empty()
    );
    // A held policy has no deadline of its own: the lapse is the only one.
    assert_eq!(policy.next_deadline(), None);
    let lapse = started + Duration::from_secs(3);
    policy.inhibition_lapses_at(Some(lapse));
    assert_eq!(policy.next_deadline(), Some(lapse));
    policy.inhibition_lapses_at(None);
    assert_eq!(policy.next_deadline(), None);
}

#[test]
fn suspend_without_dpms_blanks_first_and_stays_dark_across_resume() {
    let started = Instant::now();
    let suspend_timeout = Duration::from_secs(300);
    let mut policy = IdlePolicy::default();
    policy.configure(configuration(None, None, Some(suspend_timeout)), started);
    assert_eq!(policy.next_deadline(), Some(started + suspend_timeout));

    let blank = policy.evaluate(started + suspend_timeout, false, [(output(1), true)]);
    assert!(!blank.suspend);
    assert!(!blank.lock);
    assert_eq!(
        blank.power_requests,
        [IdlePowerRequest {
            output: output(1),
            powered: false,
        }]
    );
    assert_eq!(policy.next_deadline(), Some(started + suspend_timeout));

    let suspend = policy.evaluate(started + suspend_timeout, false, [(output(1), false)]);
    assert!(suspend.suspend);
    assert!(suspend.power_requests.is_empty());
    assert_eq!(policy.next_deadline(), None);

    // An alarm wakes the SoC from s2idle without user input: the display stays
    // dark and the next idle interval suspends immediately without re-blanking.
    let resumed = started + Duration::from_secs(305);
    policy.note_resume(resumed, false);
    assert_eq!(policy.next_deadline(), Some(resumed + suspend_timeout));

    let mid_wake = policy.evaluate(
        resumed + Duration::from_secs(60),
        false,
        [(output(1), false)],
    );
    assert_eq!(mid_wake, IdlePolicyActions::default());

    let resleep = policy.evaluate(resumed + suspend_timeout, false, [(output(1), false)]);
    assert!(resleep.suspend);
    assert!(resleep.power_requests.is_empty());
    assert_eq!(policy.next_deadline(), None);

    // Real user activity wakes the output blanked before suspend.
    assert_eq!(
        policy.note_activity(resumed + Duration::from_secs(310)),
        [IdlePowerRequest {
            output: output(1),
            powered: true,
        }]
    );
}

#[test]
fn suspend_without_dpms_triggers_screen_off_lock_when_configured() {
    let started = Instant::now();
    let suspend_timeout = Duration::from_secs(60);

    let mut immediate = IdlePolicy::default();
    immediate.configure(
        IdlePolicyConfiguration {
            lock_after_screen_off: Some(Duration::ZERO),
            ..configuration(None, None, Some(suspend_timeout))
        },
        started,
    );
    let blank = immediate.evaluate(started + suspend_timeout, false, [(output(1), true)]);
    assert!(blank.lock);
    assert!(!blank.suspend);
    assert_eq!(
        blank.power_requests,
        [IdlePowerRequest {
            output: output(1),
            powered: false,
        }]
    );
    let suspend = immediate.evaluate(started + suspend_timeout, false, [(output(1), false)]);
    assert!(!suspend.lock);
    assert!(suspend.suspend);

    let mut delayed = IdlePolicy::default();
    delayed.configure(
        IdlePolicyConfiguration {
            lock_after_screen_off: Some(Duration::from_secs(5)),
            ..configuration(None, None, Some(suspend_timeout))
        },
        started,
    );
    let blank = delayed.evaluate(started + suspend_timeout, false, [(output(1), true)]);
    assert!(!blank.lock);
    assert!(!blank.suspend);
    assert_eq!(blank.power_requests.len(), 1);
    assert_eq!(delayed.next_deadline(), Some(started + suspend_timeout));
    let suspend = delayed.evaluate(started + suspend_timeout, false, [(output(1), false)]);
    assert!(suspend.suspend);
    assert_eq!(
        delayed.next_deadline(),
        Some(started + suspend_timeout + Duration::from_secs(5))
    );
}

#[test]
fn suspend_without_dpms_resumes_after_suspend_inhibitor_releases() {
    let started = Instant::now();
    let suspend_timeout = Duration::from_secs(15);
    let mut policy = IdlePolicy::default();
    policy.configure(configuration(None, None, Some(suspend_timeout)), started);
    policy.set_suspend_inhibited(true, started);

    assert_eq!(policy.next_deadline(), None);
    assert_eq!(
        policy.evaluate(
            started + Duration::from_secs(30),
            false,
            [(output(1), true)]
        ),
        IdlePolicyActions::default()
    );

    // Releasing the sleep hold lets the overdue idle suspend blank first, then
    // suspend on the next evaluation.
    policy.set_suspend_inhibited(false, started);
    assert_eq!(policy.next_deadline(), Some(started + suspend_timeout));

    let blank = policy.evaluate(
        started + Duration::from_secs(31),
        false,
        [(output(1), true)],
    );
    assert!(!blank.suspend);
    assert_eq!(
        blank.power_requests,
        [IdlePowerRequest {
            output: output(1),
            powered: false,
        }]
    );

    let suspend = policy.evaluate(
        started + Duration::from_secs(31),
        false,
        [(output(1), false)],
    );
    assert!(suspend.suspend);
    assert!(suspend.power_requests.is_empty());
}

#[test]
fn suspend_without_dpms_beside_a_desk_waits_for_phone_panel_then_blanks_desk() {
    let started = Instant::now();
    let suspend_timeout = Duration::from_secs(600);
    let mut policy = IdlePolicy::default();
    policy.configure(configuration(None, None, Some(suspend_timeout)), started);
    assert!(!policy.set_phone_with_desk(Some(output(1)), started));

    // While the phone panel is lit, neither blanking nor suspend happens.
    let while_lit = policy.evaluate(
        started + suspend_timeout,
        false,
        [(output(1), true), (output(2), true)],
    );
    assert_eq!(while_lit, IdlePolicyActions::default());

    // Once the phone panel is off, the desk output blanks first and suspend
    // follows on the next dispatch boundary.
    let blank_desk = policy.evaluate(
        started + suspend_timeout,
        false,
        [(output(1), false), (output(2), true)],
    );
    assert!(!blank_desk.suspend);
    assert_eq!(
        blank_desk.power_requests,
        [IdlePowerRequest {
            output: output(2),
            powered: false,
        }]
    );

    let suspend = policy.evaluate(
        started + suspend_timeout,
        false,
        [(output(1), false), (output(2), false)],
    );
    assert!(suspend.suspend);
    assert!(suspend.power_requests.is_empty());
}

/// A phone that slept with its screen dark: 30 s to dark, 300 s to sleep.
fn phone_asleep(started: Instant) -> IdlePolicy {
    let mut policy = IdlePolicy::default();
    policy.configure(
        configuration(
            None,
            Some(Duration::from_secs(30)),
            Some(Duration::from_secs(300)),
        ),
        started,
    );
    policy.evaluate(
        started + Duration::from_secs(30),
        false,
        [(output(1), true)],
    );
    assert!(
        policy
            .evaluate(
                started + Duration::from_secs(300),
                false,
                [(output(1), false)]
            )
            .suspend
    );
    policy
}

#[test]
fn an_unattended_wake_sleeps_again_soon_unless_used_or_held() {
    let started = Instant::now();
    let woke = started + Duration::from_secs(301);
    let at = |seconds| woke + Duration::from_secs(seconds);
    let dark = [(output(1), false)];

    let mut alone = phone_asleep(started);
    alone.note_resume(woke, true);
    assert_eq!(alone.next_deadline(), Some(at(20)));
    assert!(!alone.evaluate(at(19), false, dark).suspend);
    assert!(alone.evaluate(at(20), false, dark).suspend);
    assert!(!alone.evaluate(at(21), false, dark).suspend);

    // When Wi-Fi stayed associated across sleep (WoWLAN), no reconnect window
    // is needed and the unattended wake sleeps sooner.
    let mut connected = phone_asleep(started);
    connected.note_resume_connected(woke, true, true);
    assert_eq!(connected.next_deadline(), Some(at(6)));
    assert!(!connected.evaluate(at(5), false, dark).suspend);
    assert!(connected.evaluate(at(6), false, dark).suspend);

    // Sound or an app holds sleep off; the delay counts again from its end.
    let mut held = phone_asleep(started);
    held.note_resume(woke, true);
    held.set_suspend_inhibited(true, at(5));
    assert!(!held.evaluate(at(35), false, dark).suspend);
    held.set_suspend_inhibited(false, at(40));
    assert_eq!(held.next_deadline(), Some(at(60)));
    assert!(!held.evaluate(at(59), false, dark).suspend);
    assert!(held.evaluate(at(60), false, dark).suspend);

    // Used: the usual timeouts.
    let mut used = phone_asleep(started);
    used.note_resume(woke, true);
    used.note_activity(at(5));
    used.evaluate(at(35), false, [(output(1), true)]);
    assert_eq!(used.next_deadline(), Some(at(305)));
    assert!(!used.evaluate(at(304), false, dark).suspend);

    // Automatic sleep off.
    let mut never = phone_asleep(started);
    never.note_resume(woke, true);
    never.configure(
        configuration(None, Some(Duration::from_secs(30)), None),
        at(1),
    );
    never.evaluate(at(31), false, dark);
    assert_eq!(never.next_deadline(), None);
    assert!(!never.evaluate(at(400), false, dark).suspend);
}

#[test]
fn a_link_lost_after_the_wake_gets_the_time_to_reconnect() {
    let started = Instant::now();
    let woke = started + Duration::from_secs(301);
    let at = |seconds| woke + Duration::from_secs(seconds);
    let dark = [(output(1), false)];
    let not_yet = || -> bool { panic!("looked at the link before the hold was over") };

    // The access point was gone, though the link still counted as up.
    let mut away = phone_asleep(started);
    away.note_resume_connected(woke, true, true);
    away.recheck_link(at(5), not_yet);
    assert!(!away.evaluate(at(5), false, dark).suspend);
    away.recheck_link(at(6), || false);
    assert!(!away.evaluate(at(6), false, dark).suspend);
    assert_eq!(away.next_deadline(), Some(at(20)));
    away.recheck_link(at(20), not_yet);
    assert!(away.evaluate(at(20), false, dark).suspend);

    // Still there: asleep on time.
    let mut home = phone_asleep(started);
    home.note_resume_connected(woke, true, true);
    home.recheck_link(at(6), || true);
    assert!(home.evaluate(at(6), false, dark).suspend);

    // A phone that woke without a link has the time already.
    let mut offline = phone_asleep(started);
    offline.note_resume(woke, true);
    offline.recheck_link(at(20), not_yet);
    assert!(offline.evaluate(at(20), false, dark).suspend);
}

#[test]
fn a_notification_lights_an_unattended_phone_for_the_screen_timeout() {
    let started = Instant::now();
    let woke = started + Duration::from_secs(301);
    let at = |seconds| woke + Duration::from_secs(seconds);
    let mut policy = phone_asleep(started);
    policy.note_resume(woke, true);

    assert_eq!(
        policy.light_screens(at(19)),
        [IdlePowerRequest {
            output: output(1),
            powered: true,
        }]
    );
    // The panel is still on its way up when the first delay would end.
    assert!(!policy.evaluate(at(20), false, [(output(1), false)]).suspend);
    let lit = policy.evaluate(at(48), false, [(output(1), true)]);
    assert_eq!(lit, IdlePolicyActions::default());

    let off = policy.evaluate(at(49), false, [(output(1), true)]);
    assert!(!off.suspend);
    assert_eq!(
        off.power_requests,
        [IdlePowerRequest {
            output: output(1),
            powered: false,
        }]
    );
    assert_eq!(policy.next_deadline(), Some(at(69)));
    assert!(!policy.evaluate(at(68), false, [(output(1), false)]).suspend);
    assert!(policy.evaluate(at(69), false, [(output(1), false)]).suspend);
}

/// A phone in use: 60 s to dark, 300 s to sleep, locking `lock` after dark.
fn handheld(started: Instant, lock: Duration) -> IdlePolicy {
    let mut policy = IdlePolicy::default();
    policy.configure(
        IdlePolicyConfiguration {
            lock_after_screen_off: Some(lock),
            ..configuration(
                None,
                Some(Duration::from_secs(60)),
                Some(Duration::from_secs(300)),
            )
        },
        started,
    );
    policy.set_handheld(true);
    policy
}

#[test]
fn a_phone_sleeps_soon_after_its_screen_goes_dark() {
    let started = Instant::now();
    let at = |seconds| started + Duration::from_secs(seconds);
    let dark = [(output(1), false)];
    let lit = [(output(1), true)];

    // The power button, before the panel is off and after.
    let mut button = handheld(started, Duration::ZERO);
    button.toggle_now(lit, at(10));
    assert!(!button.evaluate(at(10), false, lit).suspend);
    assert_eq!(button.next_deadline(), Some(at(40)));
    assert!(!button.evaluate(at(39), false, dark).suspend);
    assert!(button.evaluate(at(40), false, dark).suspend);
    assert!(!button.evaluate(at(41), false, dark).suspend);

    // The screen's own timeout.
    let mut idle = handheld(started, Duration::ZERO);
    assert_eq!(idle.evaluate(at(60), false, lit).power_requests.len(), 1);
    assert_eq!(idle.next_deadline(), Some(at(90)));
    assert!(idle.evaluate(at(90), false, dark).suspend);

    // Woken just before: the panel is still dark on its way up.
    let mut woken = handheld(started, Duration::ZERO);
    woken.toggle_now(lit, at(10));
    woken.evaluate(at(10), false, dark);
    woken.toggle_now(dark, at(39));
    assert!(!woken.evaluate(at(40), false, dark).suspend);
    assert!(!woken.evaluate(at(41), false, lit).suspend);
    assert_eq!(woken.next_deadline(), Some(at(99)));

    // Sound holds sleep off; the delay counts again from its end.
    let mut held = handheld(started, Duration::ZERO);
    held.set_suspend_inhibited(true, at(5));
    held.toggle_now(lit, at(10));
    assert!(!held.evaluate(at(100), false, dark).suspend);
    assert!(held.set_suspend_inhibited(false, at(120)));
    assert!(!held.evaluate(at(149), false, dark).suspend);
    assert!(held.evaluate(at(150), false, dark).suspend);

    // A sleep that failed waits for the timeout.
    let mut failed = handheld(started, Duration::ZERO);
    failed.toggle_now(lit, at(10));
    failed.evaluate(at(10), false, dark);
    assert!(failed.evaluate(at(40), false, dark).suspend);
    failed.note_resume(at(41), false);
    assert!(!failed.evaluate(at(340), false, dark).suspend);
    assert!(failed.evaluate(at(341), false, dark).suspend);

    // Automatic sleep off.
    let mut never = handheld(started, Duration::ZERO);
    never.configure(
        configuration(None, Some(Duration::from_secs(60)), None),
        started,
    );
    never.toggle_now(lit, at(10));
    assert!(!never.evaluate(at(1000), false, dark).suspend);

    // A PC waits for the timeout.
    let mut computer = handheld(started, Duration::ZERO);
    computer.set_handheld(false);
    computer.toggle_now(lit, at(10));
    assert!(!computer.evaluate(at(309), false, dark).suspend);
    assert!(computer.evaluate(at(310), false, dark).suspend);
}

#[test]
fn a_dark_phone_does_not_sleep_before_its_lock_delay() {
    let started = Instant::now();
    let at = |seconds| started + Duration::from_secs(seconds);
    let dark = [(output(1), false)];
    let mut policy = handheld(started, Duration::from_secs(120));
    policy.toggle_now([(output(1), true)], started);
    policy.evaluate(started, false, dark);
    assert_eq!(
        policy.evaluate(at(119), false, dark),
        IdlePolicyActions::default()
    );
    let due = policy.evaluate(at(120), false, dark);
    assert!(due.lock);
    assert!(due.suspend);
}

#[test]
fn a_dark_phone_beside_a_desk_sleeps_with_the_timeout() {
    let started = Instant::now();
    let at = |seconds| started + Duration::from_secs(seconds);
    let mut policy = phone_beside_desk(started);
    policy.set_handheld(true);
    let dark = [(output(1), false), (output(2), false)];
    assert!(!policy.evaluate(at(599), false, dark).suspend);
    assert!(policy.evaluate(at(600), false, dark).suspend);
}

#[test]
fn a_dark_phone_stays_up_while_the_network_is_busy_until_the_timeout() {
    let started = Instant::now();
    let at = |seconds| started + Duration::from_secs(seconds);
    let dark = [(output(1), false)];
    let sleeps_at = |bytes_per_second: u64| {
        let mut policy = handheld(started, Duration::ZERO);
        let reads = std::cell::Cell::new(0);
        policy.toggle_now([(output(1), true)], started);
        for second in 0..=400 {
            let now = at(second);
            let count = || {
                reads.set(reads.get() + 1);
                Some(second * bytes_per_second)
            };
            policy.follow_network(now, count);
            let suspend = policy.evaluate(now, false, dark).suspend;
            policy.follow_network(now, count);
            if suspend {
                return (second, reads.get());
            }
        }
        panic!("the phone never slept");
    };
    assert_eq!(sleeps_at(0), (30, 2));
    assert_eq!(sleeps_at(20_000), (30, 2));
    let (second, reads) = sleeps_at(100_000);
    assert_eq!(second, 300);
    assert!(reads <= 11, "{reads}");
}

#[test]
fn a_phone_unplugged_after_hours_sleeps_after_the_usual_delay() {
    let started = Instant::now();
    let at = |seconds| started + Duration::from_secs(seconds);
    let dark = [(output(1), false)];

    let mut policy = handheld(started, Duration::ZERO);
    policy.set_suspend_inhibited(true, at(5));
    policy.toggle_now([(output(1), true)], at(10));
    assert!(!policy.evaluate(at(7200), false, dark).suspend);
    assert_eq!(policy.quiet_sleep_at(), None);
    assert!(policy.set_suspend_inhibited(false, at(7200)));
    assert_eq!(policy.quiet_sleep_at(), Some(at(7230)));
    assert_eq!(policy.next_deadline(), Some(at(7230)));
    assert!(!policy.evaluate(at(7229), false, dark).suspend);
    assert!(policy.evaluate(at(7230), false, dark).suspend);

    // A PC sleeps as soon as nothing holds it off any more.
    let mut computer = handheld(started, Duration::ZERO);
    computer.set_handheld(false);
    computer.set_suspend_inhibited(true, at(5));
    computer.toggle_now([(output(1), true)], at(10));
    assert!(!computer.evaluate(at(7200), false, dark).suspend);
    computer.set_suspend_inhibited(false, at(7200));
    assert!(computer.evaluate(at(7200), false, dark).suspend);
}
