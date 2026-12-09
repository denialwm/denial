import 'package:denial_sdk/system.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';

import 'package:denial_flutter_sdk/src/models/shell_power_status.dart';
import 'package:denial_flutter_sdk/src/services/battery_service.dart';
import 'package:denial_flutter_sdk/src/services/power_status_service.dart';
import 'package:denial_flutter_sdk/src/state/system_status.dart';

class _CountingPowerStatusService extends PowerStatusService {
  int reads = 0;

  @override
  Future<ShellPowerStatus> read() async {
    reads++;
    return ShellPowerStatus.unknown;
  }
}

class _CountingBatteryService extends BatteryService {
  int reads = 0;

  @override
  Future<BatteryStatus> read() async {
    reads++;
    return BatteryStatus.unknown;
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test(
    'rebuilding a sole dependent of clockProvider and powerStatusProvider does not spin',
    () async {
      final powerService = _CountingPowerStatusService();
      final batteryService = _CountingBatteryService();
      var builds = 0;

      final soleDependent = Provider<String>((ref) {
        builds++;
        final now = ref.watch(clockProvider).value;
        final power = ref.watch(effectivePowerStatusProvider);
        return '${now?.minute}:${power.capacity}';
      }, isAutoDispose: true);

      final container = ProviderContainer(
        overrides: [
          powerStatusServiceProvider.overrideWithValue(powerService),
          batteryServiceProvider.overrideWithValue(batteryService),
        ],
      );
      addTearDown(container.dispose);

      final sub = container.listen(soleDependent, (_, _) {});
      addTearDown(sub.close);

      // Let the initial clock emission and first telemetry poll settle.
      await Future<void>.delayed(const Duration(milliseconds: 50));
      final initialBuilds = builds;
      final initialPowerReads = powerService.reads;
      expect(initialBuilds, lessThanOrEqualTo(3));
      expect(initialPowerReads, 1);

      // Force a rebuild while soleDependent is the only active listener:
      // Riverpod briefly pauses and resumes its dependencies synchronously.
      container.invalidate(soleDependent);
      container.read(soleDependent);
      await Future<void>.delayed(const Duration(milliseconds: 50));

      expect(builds, initialBuilds + 1);
      expect(powerService.reads, initialPowerReads);

      // Explicit brief pause/resume within the same minute and polling interval.
      sub.pause();
      await Future<void>.delayed(const Duration(milliseconds: 20));
      sub.resume();
      await Future<void>.delayed(const Duration(milliseconds: 50));

      expect(builds, initialBuilds + 1);
      expect(powerService.reads, initialPowerReads);
    },
  );
}
