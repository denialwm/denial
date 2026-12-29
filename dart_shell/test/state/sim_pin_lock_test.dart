import 'package:denial_desktop/src/state/reference_shell_profile.dart';
import 'package:denial_desktop/src/widgets/lock/sim_pin_lock.dart';
import 'package:denial_flutter_sdk/environment.dart';
import 'package:denial_flutter_sdk/system_services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  const lockedSim = MobileNetworkSnapshot(
    modemPath: '/org/dmail/Modem0',
    simPath: '/org/dmail/Sim0',
    simPresence: MobileSimPresence.present,
    unlockRequired: 2,
    pinRetries: 3,
    managerAvailable: true,
  );

  test(
    'simPinPendingProvider is true for a locked SIM on mobile by default',
    () {
      final container = ProviderContainer.test(
        overrides: [
          referenceShellProfileProvider.overrideWithValue(
            ReferenceShellProfile.mobile,
          ),
          startupEnvironmentProvider.overrideWithValue(
            StartupEnvironment(<String, String>{}),
          ),
          mobileNetworkProvider.overrideWithValue(const AsyncData(lockedSim)),
        ],
      );

      expect(container.read(simPinPendingProvider), isTrue);
    },
  );

  test('DENIAL_NO_SIM_PIN suppresses simPinPendingProvider on mobile', () {
    final container = ProviderContainer.test(
      overrides: [
        referenceShellProfileProvider.overrideWithValue(
          ReferenceShellProfile.mobile,
        ),
        startupEnvironmentProvider.overrideWithValue(
          StartupEnvironment(<String, String>{'DENIAL_NO_SIM_PIN': '1'}),
        ),
        mobileNetworkProvider.overrideWithValue(const AsyncData(lockedSim)),
      ],
    );

    expect(container.read(simPinPendingProvider), isFalse);
  });

  test('two locked SIMs are asked for in turn, and Later defers one', () {
    MobileSimLock lock(int slot) => MobileSimLock(
      simPath: '/org/dmail',
      unlockRequired: 2,
      slot: slot,
      pinRetries: 3,
    );
    MobileNetworkSnapshot network({required bool mainLocked}) =>
        MobileNetworkSnapshot(
          modemPath: '/org/dmail',
          simPath: '/org/dmail',
          simSlot: 1,
          simPresence: MobileSimPresence.present,
          unlockRequired: mainLocked ? 2 : 1,
          pinRetries: mainLocked ? 3 : null,
          secondSimLock: lock(2),
          managerAvailable: true,
        );
    final container = ProviderContainer.test(
      overrides: [
        referenceShellProfileProvider.overrideWithValue(
          ReferenceShellProfile.mobile,
        ),
        startupEnvironmentProvider.overrideWithValue(
          StartupEnvironment(<String, String>{}),
        ),
        mobileNetworkProvider.overrideWithValue(
          AsyncData(network(mainLocked: true)),
        ),
      ],
    );
    void networkIs(MobileNetworkSnapshot snapshot) =>
        container.updateOverrides([
          referenceShellProfileProvider.overrideWithValue(
            ReferenceShellProfile.mobile,
          ),
          startupEnvironmentProvider.overrideWithValue(
            StartupEnvironment(<String, String>{}),
          ),
          mobileNetworkProvider.overrideWithValue(AsyncData(snapshot)),
        ]);
    container.listen(pendingSimLockProvider, (_, _) {});

    expect(container.read(pendingSimLockProvider), lock(1));
    container.read(simPinDeferralProvider.notifier).defer(lock(1));
    expect(container.read(pendingSimLockProvider), lock(2));
    container.read(simPinDeferralProvider.notifier).defer(lock(2));
    expect(container.read(simPinPendingProvider), isFalse);

    // Unlocked and locked again, by a modem restart: asked for once more,
    // while the other SIM stays deferred.
    networkIs(network(mainLocked: false));
    expect(container.read(pendingSimLockProvider), isNull);
    networkIs(network(mainLocked: true));
    expect(container.read(pendingSimLockProvider), lock(1));
  });
}
