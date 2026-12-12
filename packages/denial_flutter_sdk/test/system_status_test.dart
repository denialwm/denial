import 'package:denial_sdk/system.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';

import 'package:denial_flutter_sdk/src/models/shell_power_status.dart';
import 'package:denial_flutter_sdk/src/services/battery_service.dart';
import 'package:denial_flutter_sdk/src/services/cpu_usage_service.dart';
import 'package:denial_flutter_sdk/src/services/gpu_usage_service.dart';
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

/// Reports a load that changes on every read, as amdgpu's gpu_busy_percent.
class _ChangingGpuUsageService extends GpuUsageService {
  int reads = 0;

  @override
  Future<List<GpuSample>> read() async {
    reads++;
    return [GpuSample(id: 'card1', label: 'AMD', usage: (reads % 50) / 100)];
  }
}

/// Ten percent busy between any two reads.
class _CountingCpuUsageService extends CpuUsageService {
  int reads = 0;

  @override
  Future<CpuSample?> read() async {
    reads++;
    return CpuSample(busy: reads * 10, total: reads * 100);
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test('a new sample does not restart sampling (issue 394)', () async {
    final gpu = _ChangingGpuUsageService();
    final cpu = _CountingCpuUsageService();
    final power = _CountingPowerStatusService();
    final container = ProviderContainer(
      overrides: [
        gpuUsageServiceProvider.overrideWithValue(gpu),
        cpuUsageServiceProvider.overrideWithValue(cpu),
        powerStatusServiceProvider.overrideWithValue(power),
      ],
    );
    addTearDown(container.dispose);

    // The desktop bar's CPU and GPU cards.
    final cpuSub = container.listen(cpuUsageProvider, (_, _) {});
    final gpuSub = container.listen(gpuUsageProvider, (_, _) {});
    addTearDown(cpuSub.close);
    addTearDown(gpuSub.close);

    await Future<void>.delayed(const Duration(milliseconds: 1000));
    // One read at once and the CPU follow-up 250 ms later; the next tick
    // comes at 2 s.
    expect(gpu.reads, 2);
    expect(cpu.reads, 2);
    expect(power.reads, 0);
    expect(container.read(cpuUsageProvider).current, closeTo(0.1, 1e-9));

    // A card that goes away stops its channel at the next tick, which comes
    // an interval after the last sample (the follow-up at 250 ms).
    gpuSub.close();
    await Future<void>.delayed(const Duration(milliseconds: 1500));
    expect(gpu.reads, 2);
    expect(cpu.reads, 3);
    expect(container.read(cpuUsageProvider).history.length, 2);
  });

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
