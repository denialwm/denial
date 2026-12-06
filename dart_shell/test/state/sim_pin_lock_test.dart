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

  test('simPinPendingProvider is true for a locked SIM on mobile by default', () {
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
  });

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
}
