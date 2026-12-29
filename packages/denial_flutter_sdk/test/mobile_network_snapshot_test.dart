import 'package:test/test.dart';

import 'package:denial_flutter_sdk/src/services/mobile_network_snapshot.dart';

MobileNetworkSnapshot snapshot({
  MobileSimPresence presence = MobileSimPresence.present,
  String path = '/modem/0',
  bool connected = false,
  bool registered = false,
  bool manager = true,
  bool enabled = true,
  bool hardware = true,
  int lock = 1,
}) => MobileNetworkSnapshot(
  modemPath: path,
  simPresence: presence,
  connected: connected,
  registered: registered,
  managerAvailable: manager,
  enabled: enabled,
  hardwareEnabled: hardware,
  unlockRequired: lock,
);

void main() {
  MobileSimPresence presence({
    String? sim = '/',
    List<String>? slots,
    int lock = 1,
    int state = 3,
    int failure = 0,
    MobileSimPresence previous = MobileSimPresence.unknown,
  }) => mobileSimPresence(
    simPath: sim,
    simSlots: slots,
    unlockRequired: lock,
    state: state,
    failedReason: failure,
    previous: previous,
  );

  test(
    'loading/default and discovery failure are unknown, visible unavailable',
    () {
      const initial = MobileNetworkSnapshot();
      expect(initial.simPresence, MobileSimPresence.unknown);
      // No modem seen yet: a device without one never shows cellular.
      expect(initial.showCellular, isFalse);
      expect(initial.unavailable().showCellular, isFalse);
      expect(
        snapshot(presence: MobileSimPresence.unknown).showCellular,
        isTrue,
      );
      expect(
        snapshot(presence: MobileSimPresence.unknown)
            .unavailable()
            .showCellular,
        isTrue,
      );
      expect(initial.cellularWorking, isFalse);
      expect(initial.unavailable().simPresence, MobileSimPresence.unknown);
      expect(presence(sim: null, state: 0, lock: 0), MobileSimPresence.unknown);
      expect(presence(), MobileSimPresence.unknown);
      expect(presence(slots: []), MobileSimPresence.unknown);
    },
  );

  test(
    'confirmed absent hides only with explicit missing/settled slot evidence',
    () {
      expect(presence(slots: ['/', '/']), MobileSimPresence.absent);
      expect(presence(state: -1, failure: 2), MobileSimPresence.absent);
      final absent = snapshot(presence: MobileSimPresence.absent);
      expect(absent.showCellular, isFalse);
      expect(absent.cellularWorking, isFalse);
      // An outage is no longer a current absence report.
      expect(absent.unavailable().showCellular, isTrue);
    },
  );

  test('initializing empty slots cannot erase a known SIM', () {
    expect(presence(slots: ['/'], state: 1), MobileSimPresence.unknown);
    expect(presence(slots: ['/'], state: 0), MobileSimPresence.unknown);
    expect(
      presence(slots: ['/'], state: 1, previous: MobileSimPresence.present),
      MobileSimPresence.present,
    );
  });

  test(
    'active or inactive slot is presence, including primary slot missing',
    () {
      expect(presence(sim: '/sim/0'), MobileSimPresence.present);
      expect(presence(slots: ['/', '/sim/1']), MobileSimPresence.present);
      expect(
        presence(slots: ['/', '/sim/1'], state: -1, failure: 2),
        MobileSimPresence.present,
      );
    },
  );

  test('PIN/PUK locked SIM stays present without an accessible SIM object', () {
    for (final lock in [2, 3, 4, 5]) {
      expect(
        presence(sim: null, slots: ['/'], lock: lock, state: 2),
        MobileSimPresence.present,
      );
    }
    for (final lock in [2, 4, 6, 8, 10]) {
      final locked = snapshot(lock: lock, connected: true, registered: true);
      expect(locked.showCellular, isTrue);
      expect(locked.cellularWorking, isFalse);
    }
  });

  test(
    'SIM_ERROR means present unusable; unrelated failures are not absence',
    () {
      expect(presence(state: -1, failure: 3), MobileSimPresence.present);
      for (final failure in [0, 1, 4, 5]) {
        expect(
          presence(state: -1, failure: failure),
          MobileSimPresence.unknown,
        );
      }
    },
  );

  test('disconnected, registered-only, disabled or unavailable use !', () {
    for (final value in [
      snapshot(),
      snapshot(registered: true),
      snapshot(connected: true),
      snapshot(connected: true, registered: true, manager: false),
      snapshot(connected: true, registered: true, enabled: false),
      snapshot(connected: true, registered: true, hardware: false),
      snapshot(
        presence: MobileSimPresence.unknown,
        connected: true,
        registered: true,
      ),
    ]) {
      expect(value.showCellular, isTrue);
      expect(value.cellularWorking, isFalse);
    }
  });

  test('normal icon requires reported cellular connection, not Wi-Fi', () {
    expect(snapshot(connected: true, registered: true).cellularWorking, isTrue);
    // PIN2 and PUK2 protect supplementary functions, not the connection.
    for (final lock in [3, 5]) {
      expect(
        snapshot(connected: true, registered: true, lock: lock).cellularWorking,
        isTrue,
      );
    }
  });

  test(
    'service loss/reprobe retains presence, disables actions, then recovers',
    () {
      final working = snapshot(connected: true, registered: true);
      final lost = working.unavailable();
      expect(lost.simPresence, MobileSimPresence.present);
      expect(lost.showCellular, isTrue);
      expect(lost.cellularWorking, isFalse);
      expect(lost.canToggle, isFalse);
      expect(lost.pinRequired, isFalse);
      expect(lost.simPath, isNull);
      expect(lost.modemPath, working.modemPath);
      expect(
        selectMobileNetworkSnapshot([], previous: lost).simPresence,
        MobileSimPresence.present,
      );
      expect(
        presence(state: 1, previous: lost.simPresence),
        MobileSimPresence.present,
      );
      final recovered = selectMobileNetworkSnapshot([working], previous: lost);
      expect(recovered.cellularWorking, isTrue);
      final removed = snapshot(presence: presence(slots: ['/']));
      expect(
        selectMobileNetworkSnapshot([
          removed,
        ], previous: recovered).showCellular,
        isFalse,
      );
    },
  );

  test(
    'multi-modem status prefers present SIM then locked SIM; stable ordering',
    () {
      const previous = MobileNetworkSnapshot();
      final absent = snapshot(
        path: '/modem/0',
        presence: MobileSimPresence.absent,
      );
      final unknown = snapshot(
        path: '/modem/1',
        presence: MobileSimPresence.unknown,
      );
      final working = snapshot(
        path: '/modem/2',
        connected: true,
        registered: true,
      );
      final locked = snapshot(path: '/modem/3', lock: 2);
      expect(
        selectMobileNetworkSnapshot([absent, unknown], previous: previous),
        unknown,
      );
      expect(
        selectMobileNetworkSnapshot([
          absent,
          unknown,
          working,
        ], previous: previous),
        working,
      );
      expect(
        selectMobileNetworkSnapshot([working, locked], previous: previous),
        locked,
      );
      final same = snapshot(path: '/modem/4', lock: 2);
      expect(
        selectMobileNetworkSnapshot([same, locked], previous: previous),
        locked,
      );
      expect(
        selectMobileNetworkSnapshot([
          absent,
        ], previous: snapshot()).showCellular,
        isFalse,
      );
    },
  );
  test('a disappearing modem is not removal evidence from another modem', () {
    final working = snapshot(
      path: '/modem/0',
      connected: true,
      registered: true,
    );
    final otherEmpty = snapshot(
      path: '/modem/1',
      presence: MobileSimPresence.absent,
    );
    final reprobe = selectMobileNetworkSnapshot([
      otherEmpty,
    ], previous: working);
    expect(reprobe.simPresence, MobileSimPresence.present);
    expect(reprobe.cellularWorking, isFalse);
    final replacement = snapshot(
      path: '/modem/2',
      connected: true,
      registered: true,
    );
    expect(
      selectMobileNetworkSnapshot([otherEmpty, replacement], previous: reprobe),
      replacement,
    );
  });

  group('dmail', () {
    MobileNetworkSnapshot dmail(
      String state, {
      int retries = 3,
      String data = 'connected',
      MobileSimPresence previous = MobileSimPresence.unknown,
      List<DmailSim> sims = const [],
    }) => dmailNetworkSnapshot(
      state: state,
      technology: '4g',
      signal: 73,
      operatorName: 'Iliad',
      pinRetries: retries,
      dataEnabled: true,
      dataState: data,
      sims: sims,
      previous: previous,
    );

    test('registered with data is working, with operator and generation', () {
      final registered = dmail('registered');
      expect(registered.cellularWorking, isTrue);
      expect(registered.operatorName, 'Iliad');
      expect(registered.technology, '4G');
      expect(registered.canToggle, isTrue);
    });

    test('a locked SIM asks for the PIN, a blocked one for the PUK', () {
      final locked = dmail('locked', data: 'connecting');
      expect(locked.pinRequired, isTrue);
      expect(locked.simPath, dmailPath);
      expect(locked.pinRetries, 3);
      final blocked = dmail('locked', retries: 0, data: 'connecting');
      expect(blocked.locked, isTrue);
      expect(blocked.pinRequired, isFalse);
    });

    DmailSim sim(int slot, String state, {bool main = false, int tries = 3}) =>
        (slot: slot, main: main, state: state, pinRetries: tries);

    test(
      'each locked SIM of two waits for its own PIN, the main one first',
      () {
        final both = dmail(
          'locked',
          sims: [sim(1, 'locked'), sim(2, 'locked', main: true)],
        );
        expect(both.simLocks.map((lock) => lock.slot), [2, 1]);
        expect(both.simLocks.every((lock) => lock.pinRequired), isTrue);

        // As the Xiaomi 17 reported on 2026-12-29, its main SIM unlocked.
        final second = dmail(
          'registered',
          sims: [sim(1, 'registered', main: true), sim(2, 'locked')],
        );
        expect(second.locked, isFalse);
        expect(second.cellularWorking, isTrue);
        expect(second.simLocks.single.slot, 2);
        expect(second.simLocks.single.pinRetries, 3);
        expect(second, isNot(dmail('registered')));

        final blocked = dmail(
          'registered',
          sims: [sim(1, 'registered', main: true), sim(2, 'locked', tries: 0)],
        );
        expect(blocked.simLocks.single.pinRequired, isFalse);
        expect(second.unavailable().simLocks, isEmpty);
      },
    );

    test('a SIM alone, or beside an unused one, goes without a slot', () {
      expect(dmail('locked').simLocks.single.slot, isNull);
      final unused = dmail(
        'locked',
        sims: [sim(1, 'locked', main: true), sim(2, 'disabled')],
      );
      expect(unused.simLocks.single.slot, isNull);
      expect(dmail('registered').simLocks, isEmpty);
    });

    test('no SIM hides cellular; starting keeps what was known', () {
      expect(dmail('no-sim').showCellular, isFalse);
      expect(dmail('starting').simPresence, MobileSimPresence.unknown);
      expect(
        dmail('starting', previous: MobileSimPresence.present).simPresence,
        MobileSimPresence.present,
      );
      expect(dmail('failed').canToggle, isFalse);
    });

    test('radio off marks modem unpowered and disables mobile data toggle', () {
      final off = dmailNetworkSnapshot(
        state: 'off',
        technology: '5g',
        signal: 80,
        operatorName: 'Iliad',
        pinRetries: 3,
        dataEnabled: true,
        dataState: 'off',
        radioPowered: false,
        previous: MobileSimPresence.present,
      );
      expect(off.modemPath, dmailPath);
      expect(off.radioPowered, isFalse);
      expect(off.registered, isFalse);
      expect(off.connected, isFalse);
      expect(off.cellularWorking, isFalse);
      expect(off.canToggle, isFalse);
      expect(off.strength, 0);
      expect(off.technology, '');
      expect(off.operatorName, '');
      expect(off.simPresence, MobileSimPresence.present);
    });
  });

  test('ModemManager access technologies map to generations', () {
    expect(mobileTechnologyFromModemManager(0), '');
    expect(mobileTechnologyFromModemManager(1 << 4), '2G');
    expect(mobileTechnologyFromModemManager(1 << 9 | 1 << 4), '3G');
    expect(mobileTechnologyFromModemManager(1 << 14), '4G');
    expect(mobileTechnologyFromModemManager(1 << 15 | 1 << 14), '5G');
  });
}
