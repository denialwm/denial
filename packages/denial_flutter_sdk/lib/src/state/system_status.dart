import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../config/startup_environment.dart';

import 'package:denial_sdk/system.dart';

import '../models/shell_clock_info.dart';
import '../models/shell_power_status.dart';
import '../models/system_telemetry.dart';
import '../services/battery_service.dart';
import '../services/cpu_usage_service.dart';
import '../services/gpu_usage_service.dart';
import '../services/power_status_service.dart';
import 'system_telemetry_model.dart';

export '../models/system_telemetry.dart';

final batteryServiceProvider = Provider<BatteryService>((ref) {
  return const BatteryService();
});

final clockLocaleProvider = Provider<String>((ref) {
  return ShellClockInfo.localeFromEnvironment(
    ref.watch(startupEnvironmentProvider).values,
  );
});

/// Emits immediately and then exactly at minute boundaries. Every clock in the
/// shell renders only `HH:mm`, so a per-second rebuild would be invisible work.
final clockProvider = StreamProvider<DateTime>((ref) => _minuteClock());

Stream<DateTime> _minuteClock() async* {
  while (true) {
    final now = DateTime.now();
    yield now;
    final nextMinute = DateTime(
      now.year,
      now.month,
      now.day,
      now.hour,
      now.minute + 1,
    );
    final delay = nextMinute.difference(DateTime.now());
    await Future<void>.delayed(
      delay.isNegative ? const Duration(milliseconds: 20) : delay,
    );
  }
}

final batteryProvider = NotifierProvider<BatteryController, BatteryStatus>(
  BatteryController.new,
  isAutoDispose: true,
);

final _systemTelemetryProvider =
    NotifierProvider<SystemTelemetryController, SystemTelemetrySnapshot>(
      SystemTelemetryController.new,
      isAutoDispose: true,
    );

final powerStatusProvider = Provider<ShellPowerStatus>(
  (ref) => ref.watch(
    _systemTelemetryProvider.select((telemetry) => telemetry.power),
  ),
  isAutoDispose: true,
);

/// Shell power state with battery capacity/state sourced exclusively from the
/// standard Linux power-supply interface. Protocol and thermal metadata remain
/// available from the optional extended status source.
final effectivePowerStatusProvider = Provider<ShellPowerStatus>((ref) {
  return ref
      .watch(powerStatusProvider)
      .withStandardBattery(ref.watch(batteryProvider));
}, isAutoDispose: true);

/// Aggregate CPU load plus a short history window for the bar sparkline.
final cpuUsageProvider = Provider<LoadSeries>(
  (ref) =>
      ref.watch(_systemTelemetryProvider.select((telemetry) => telemetry.cpu)),
  isAutoDispose: true,
);

/// Per-GPU load series for every autodetected GPU, in stable order.
final gpuUsageProvider = Provider<List<GpuLoad>>(
  (ref) =>
      ref.watch(_systemTelemetryProvider.select((telemetry) => telemetry.gpus)),
  isAutoDispose: true,
);

/// False while every output is powered off: deniald then reports Flutter's
/// `hidden` lifecycle. Nobody can see a sample taken in that state.
final _outputsVisibleProvider = NotifierProvider<_OutputsVisible, bool>(
  _OutputsVisible.new,
);

class _OutputsVisible extends Notifier<bool> {
  @override
  bool build() {
    final listener = AppLifecycleListener(
      onStateChange: (lifecycle) => state = _visible(lifecycle),
    );
    ref.onDispose(listener.dispose);
    return _visible(WidgetsBinding.instance.lifecycleState);
  }

  static bool _visible(AppLifecycleState? lifecycle) =>
      lifecycle == null ||
      lifecycle == AppLifecycleState.resumed ||
      lifecycle == AppLifecycleState.inactive;
}

mixin _PeriodicRefresh<StateT> on Notifier<StateT> {
  int _refreshGeneration = 0;
  bool _refreshing = false;

  /// Samples every [interval] while someone can see the result. A [followUp]
  /// adds one sample that long after the first, for values such as a load
  /// that need two samples before they show anything. Returns what samples
  /// at once, for a change heard of; one heard during a sample takes another
  /// after it.
  void Function() startPeriodicRefresh(
    Duration interval,
    Future<void> Function(int generation) refresh, {
    Duration? followUp,
  }) {
    final generation = ++_refreshGeneration;
    _refreshing = false;

    var listened = true;
    var visible = ref.read(_outputsVisibleProvider);
    var again = false;
    Timer? followUpTimer;

    Future<void> run() async {
      if (!isRefreshActive(generation) || !listened || !visible) {
        return;
      }
      if (_refreshing) {
        again = true;
        return;
      }
      _refreshing = true;
      try {
        do {
          again = false;
          await refresh(generation);
        } while (again && isRefreshActive(generation));
      } finally {
        if (generation == _refreshGeneration) {
          _refreshing = false;
        }
      }
    }

    Timer? timer;
    // Sample only while someone can see the result: a provider whose every
    // listener is hidden (TickerMode off) is paused, and powered-off outputs
    // hide everything. Catch up at once when either ends.
    void update() {
      if (!isRefreshActive(generation) || !listened || !visible) {
        timer?.cancel();
        timer = null;
      } else if (timer == null) {
        timer = Timer.periodic(interval, (_) => unawaited(run()));
        // The follow-up counts from the end of the first sample, which may
        // be slow (a first NVML read), so it never meets that one running.
        unawaited(
          run().whenComplete(() {
            if (followUp != null &&
                followUpTimer == null &&
                isRefreshActive(generation)) {
              followUpTimer = Timer(followUp, () => unawaited(run()));
            }
          }),
        );
      }
    }

    scheduleMicrotask(update);
    ref.listen<bool>(_outputsVisibleProvider, (_, next) {
      visible = next;
      update();
    });
    ref.onCancel(() {
      listened = false;
      update();
    });
    ref.onResume(() {
      listened = true;
      update();
    });
    ref.onDispose(() {
      timer?.cancel();
      followUpTimer?.cancel();
      if (generation == _refreshGeneration) {
        _refreshGeneration++;
        _refreshing = false;
      }
    });
    return () => unawaited(run());
  }

  bool isRefreshActive(int generation) =>
      ref.mounted && generation == _refreshGeneration;
}

/// Polls the battery on a fixed interval.
class BatteryController extends Notifier<BatteryStatus>
    with _PeriodicRefresh<BatteryStatus> {
  @override
  BatteryStatus build() {
    _service = ref.watch(batteryServiceProvider);
    final now = startPeriodicRefresh(_interval, _refresh);
    // Denial says when a power supply changes: a plug, a pull, a hold.
    _changes.setMessageHandler((_) async {
      now();
      return ByteData(0);
    });
    ref.onDispose(() => _changes.setMessageHandler(null));
    return BatteryStatus.unknown;
  }

  static const Duration _interval = Duration(seconds: 15);
  static const _changes = BasicMessageChannel<ByteData>(
    'denial/power_supply',
    BinaryCodec(),
  );

  late BatteryService _service;

  Future<void> _refresh(int generation) async {
    final status = await _service.read();
    if (isRefreshActive(generation) && status != state) {
      state = status;
    }
  }
}

/// Samples CPU, GPU, and extended power status on one shared cadence.
///
/// All reads start together and the immutable snapshot is published once, so
/// consumers retain fine-grained selectors without three independent timers
/// or three scheduler bursts landing around the same frame.
class SystemTelemetryController extends Notifier<SystemTelemetrySnapshot>
    with _PeriodicRefresh<SystemTelemetrySnapshot> {
  @override
  SystemTelemetrySnapshot build() {
    _cpuService = ref.watch(cpuUsageServiceProvider);
    _gpuService = ref.watch(gpuUsageServiceProvider);
    _powerService = ref.watch(powerStatusServiceProvider);
    _model = SystemTelemetryModel();
    startPeriodicRefresh(_interval, _refresh, followUp: _firstLoad);
    return const SystemTelemetrySnapshot();
  }

  static const Duration _interval = Duration(seconds: 2);

  /// The CPU load is a difference between two samples: take the second soon
  /// rather than leave the card empty for a whole interval.
  static const Duration _firstLoad = Duration(milliseconds: 250);

  late CpuUsageService _cpuService;
  late GpuUsageService _gpuService;
  late PowerStatusService _powerService;
  late SystemTelemetryModel _model;

  Future<void> _refresh(int generation) async {
    final (cpuSample, gpuSamples, powerStatus) = await (
      _cpuService.read().onError((_, _) => null),
      _gpuService.read().onError((_, _) => const <GpuSample>[]),
      _powerService.read().onError((_, _) => ShellPowerStatus.unknown),
    ).wait;
    if (!isRefreshActive(generation)) {
      return;
    }

    final next = _model.update(
      state,
      cpuSample: cpuSample,
      gpuSamples: gpuSamples,
      powerStatus: powerStatus,
    );
    if (!identical(next, state)) state = next;
  }
}
