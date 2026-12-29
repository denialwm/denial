use super::*;

fn output(id: u64) -> OutputId {
    OutputId(id)
}

#[test]
fn powered_off_output_removal_is_deferred_until_wake() {
    let now = Instant::now();
    let mut guard = DpmsTopologyGuard::default();
    guard.note_powered_off(output(2));

    assert_eq!(
        guard.defer_missing_outputs(now, [output(1), output(2)], [output(1)],),
        Some(DeferredDpmsTopology {
            missing_outputs: 1,
            grace_until: None,
            first_observation: true,
        })
    );
    assert!(!guard.service_deadline(now + Duration::from_secs(60)));
}

#[test]
fn waking_output_removal_is_bounded_by_the_grace_deadline() {
    let now = Instant::now();
    let deadline = now + DPMS_WAKE_TOPOLOGY_GRACE;
    let mut guard = DpmsTopologyGuard::default();
    guard.note_powered_off(output(2));
    guard.note_wake(output(2), now);

    assert_eq!(
        guard.defer_missing_outputs(now, [output(1), output(2)], [output(1)],),
        Some(DeferredDpmsTopology {
            missing_outputs: 1,
            grace_until: Some(deadline),
            first_observation: true,
        })
    );
    assert_eq!(
        guard.limit_dispatch_timeout(now, Duration::from_secs(30)),
        DPMS_WAKE_TOPOLOGY_GRACE,
    );
    assert!(guard.service_deadline(deadline));
    assert_eq!(
        guard.defer_missing_outputs(deadline, [output(1), output(2)], [output(1)],),
        None,
    );
}

#[test]
fn recovered_connector_cancels_the_pending_removal() {
    let now = Instant::now();
    let mut guard = DpmsTopologyGuard::default();
    guard.note_powered_off(output(2));
    guard.note_wake(output(2), now);
    assert!(
        guard
            .defer_missing_outputs(now, [output(1), output(2)], [output(1)])
            .is_some()
    );

    assert_eq!(
        guard.defer_missing_outputs(
            now + Duration::from_millis(500),
            [output(1), output(2)],
            [output(1), output(2)],
        ),
        None,
    );
    assert!(!guard.service_deadline(now + DPMS_WAKE_TOPOLOGY_GRACE));
}

#[test]
fn genuine_non_dpms_removal_is_never_deferred() {
    let now = Instant::now();
    let mut guard = DpmsTopologyGuard::default();
    guard.note_powered_off(output(2));
    guard.note_wake(output(2), now);

    assert_eq!(
        guard.defer_missing_outputs(now, [output(1), output(2)], [output(2)],),
        None,
    );
}

#[test]
fn recovery_cancellation_removes_all_dpms_exceptions() {
    let now = Instant::now();
    let mut guard = DpmsTopologyGuard::default();
    guard.note_powered_off(output(2));
    guard.note_wake(output(2), now);
    guard.cancel();

    assert_eq!(
        guard.defer_missing_outputs(now, [output(1), output(2)], [output(1)],),
        None,
    );
}

#[test]
fn moved_bytes_adds_both_ways_of_every_interface_but_the_loopback() {
    let table = "\
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 5000      10    0    0    0     0          0         0     5000      10    0    0    0     0       0          0
 wlp1s0:1200      12    1    2    3     4          5         6      300       7    0    0    0     0       0          0
rmnet_ipa0:   40       1    0    0    0     0          0         0        2       1    0    0    0     0       0          0
";
    assert_eq!(super::moved_bytes(table), 1542);
    assert_eq!(super::moved_bytes(""), 0);
}
