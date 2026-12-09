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

/// Emits immediately and then exactly at minute boundaries while any output is
/// visible. Every clock in the shell renders only `HH:mm`, so a per-second
/// rebuild would be invisible work.
final clockProvider = StreamProvider<DateTime>((ref) {
  final controller = StreamController<DateTime>();
  Timer? timer;
  var visible = ref.read(_outputsVisibleProvider);
  var listened = true;
  DateTime? lastEmitted;

  bool sameMinute(DateTime a, DateTime b) =>
      a.year == b.year &&
      a.month == b.month &&
      a.day == b.day &&
      a.hour == b.hour &&
      a.minute == b.minute;

  void tick() {
    timer = null;
    if (controller.isClosed || !visible || !listened) {
      return;
    }
    final now = DateTime.now();
    // Emit only when the minute changed (or on the first tick). Re-emitting
    // on a synchronous Riverpod pause/resume within the same minute would
    // invalidate sole dependents (such as homeClockProvider) in a tight loop.
    if (lastEmitted == null || !sameMinute(lastEmitted!, now)) {
      lastEmitted = now;
      controller.add(now);
    }
    final nextMinute = DateTime(
      now.year,
      now.month,
      now.day,
      now.hour,
      now.minute + 1,
    );
    final delay = nextMinute.difference(DateTime.now());
    timer = Timer(
      delay.isNegative ? const Duration(milliseconds: 20) : delay,
      tick,
    );
  }

  void update() {
    if (controller.isClosed) {
      return;
    }
    if (!visible || !listened) {
      timer?.cancel();
      timer = null;
      return;
    }
    if (timer == null) {
      tick();
    }
  }

  if (visible) {
    tick();
  }

  ref.listen<bool>(_outputsVisibleProvider, (_, next) {
    if (visible == next) {
      return;
    }
    visible = next;
    update();
  });
  ref.onCancel(() {
    listened = false;
    // Riverpod briefly pauses a provider's subscriptions while rebuilding a
    // sole dependent and resumes them synchronously in the same call stack.
    scheduleMicrotask(() {
      if (!listened) {
        update();
      }
    });
  });
  ref.onResume(() {
    listened = true;
    update();
  });
  ref.onDispose(() {
    listened = false;
    timer?.cancel();
    timer = null;
    unawaited(controller.close());
  });

  return controller.stream;
});

final batteryProvider = NotifierProvider<BatteryController, BatteryStatus>(
  BatteryController.new,
  isAutoDispose: true,
);

final _telemetryInterestProvider = Provider<_TelemetryInterest>(
  (_) => _TelemetryInterest(),
);

final class _TelemetryInterest {
  bool anyBound = false;
  bool cpu = false;
  bool gpu = false;
  bool power = false;
  void Function()? onActivated;
  void Function()? onCpuDeactivated;
}

final _powerInterestProvider = Provider<void>((ref) {
  final interest = ref.read(_telemetryInterestProvider);
  interest.anyBound = true;
  var subscribed = true;
  var disposed = false;
  void setActive(bool active) {
    if (interest.power == active) {
      return;
    }
    interest.power = active;
    if (active) {
      interest.onActivated?.call();
    }
  }

  setActive(true);
  ref.onCancel(() {
    subscribed = false;
    scheduleMicrotask(() {
      if (!subscribed && !disposed) {
        setActive(false);
      }
    });
  });
  ref.onResume(() {
    subscribed = true;
    if (!disposed) {
      setActive(true);
    }
  });
  ref.onDispose(() {
    subscribed = false;
    disposed = true;
    setActive(false);
  });
}, isAutoDispose: true);

final _cpuInterestProvider = Provider<void>((ref) {
  final interest = ref.read(_telemetryInterestProvider);
  interest.anyBound = true;
  var subscribed = true;
  var disposed = false;
  void setActive(bool active) {
    if (interest.cpu == active) {
      return;
    }
    interest.cpu = active;
    if (active) {
      interest.onActivated?.call();
    } else {
      interest.onCpuDeactivated?.call();
    }
  }

  setActive(true);
  ref.onCancel(() {
    subscribed = false;
    scheduleMicrotask(() {
      if (!subscribed && !disposed) {
        setActive(false);
      }
    });
  });
  ref.onResume(() {
    subscribed = true;
    if (!disposed) {
      setActive(true);
    }
  });
  ref.onDispose(() {
    subscribed = false;
    disposed = true;
    setActive(false);
  });
}, isAutoDispose: true);

final _gpuInterestProvider = Provider<void>((ref) {
  final interest = ref.read(_telemetryInterestProvider);
  interest.anyBound = true;
  var subscribed = true;
  var disposed = false;
  void setActive(bool active) {
    if (interest.gpu == active) {
      return;
    }
    interest.gpu = active;
    if (active) {
      interest.onActivated?.call();
    }
  }

  setActive(true);
  ref.onCancel(() {
    subscribed = false;
    scheduleMicrotask(() {
      if (!subscribed && !disposed) {
        setActive(false);
      }
    });
  });
  ref.onResume(() {
    subscribed = true;
    if (!disposed) {
      setActive(true);
    }
  });
  ref.onDispose(() {
    subscribed = false;
    disposed = true;
    setActive(false);
  });
}, isAutoDispose: true);

final _systemTelemetryProvider =
    NotifierProvider<SystemTelemetryController, SystemTelemetrySnapshot>(
      SystemTelemetryController.new,
      isAutoDispose: true,
    );

final powerStatusProvider = Provider<ShellPowerStatus>((ref) {
  ref.watch(_powerInterestProvider);
  return ref.watch(
    _systemTelemetryProvider.select((telemetry) => telemetry.power),
  );
}, isAutoDispose: true);

/// Shell power state with battery capacity/state sourced exclusively from the
/// standard Linux power-supply interface. Protocol and thermal metadata remain
/// available from the optional extended status source.
final effectivePowerStatusProvider = Provider<ShellPowerStatus>((ref) {
  return ref
      .watch(powerStatusProvider)
      .withStandardBattery(ref.watch(batteryProvider));
}, isAutoDispose: true);

/// Aggregate CPU load plus a short history window for the bar sparkline.
final cpuUsageProvider = Provider<LoadSeries>((ref) {
  ref.watch(_cpuInterestProvider);
  return ref.watch(
    _systemTelemetryProvider.select((telemetry) => telemetry.cpu),
  );
}, isAutoDispose: true);

/// Per-GPU load series for every autodetected GPU, in stable order.
final gpuUsageProvider = Provider<List<GpuLoad>>((ref) {
  ref.watch(_gpuInterestProvider);
  return ref.watch(
    _systemTelemetryProvider.select((telemetry) => telemetry.gpus),
  );
}, isAutoDispose: true);

/// False while every output is powered off: deniald then reports Flutter's
/// `hidden` lifecycle. Nobody can see a sample taken in that state.
final _outputsVisibleProvider = NotifierProvider<_OutputsVisible, bool>(
  _OutputsVisible.new,
);

class _OutputsVisible extends Notifier<bool> {
  @override
  bool build() {
    final WidgetsBinding binding;
    try {
      binding = WidgetsBinding.instance;
    } on FlutterError {
      return true;
    }
    final listener = AppLifecycleListener(
      onStateChange: (lifecycle) => state = _visible(lifecycle),
    );
    ref.onDispose(listener.dispose);
    return _visible(binding.lifecycleState);
  }

  static bool _visible(AppLifecycleState? lifecycle) =>
      lifecycle == null ||
      lifecycle == AppLifecycleState.resumed ||
      lifecycle == AppLifecycleState.inactive;
}

mixin _PeriodicRefresh<StateT> on Notifier<StateT> {
  int _refreshGeneration = 0;
  bool _refreshing = false;

  /// Samples every [interval] while someone can see the result. Returns what
  /// samples at once, for a change heard of; one heard during a sample takes
  /// another after it.
  void Function() startPeriodicRefresh(
    Duration interval,
    Future<void> Function(int generation) refresh,
  ) {
    final generation = ++_refreshGeneration;
    _refreshing = false;

    var listened = true;
    var visible = ref.read(_outputsVisibleProvider);
    var again = false;
    final sinceLastSample = Stopwatch();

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
          sinceLastSample
            ..start()
            ..reset();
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
    // hide everything. Catch up at once when either ends, without hammering
    // the sample source across brief pause/resume cycles.
    void update() {
      if (!isRefreshActive(generation) || !listened || !visible) {
        timer?.cancel();
        timer = null;
      } else if (timer == null) {
        if (!sinceLastSample.isRunning || sinceLastSample.elapsed >= interval) {
          timer = Timer.periodic(interval, (_) => unawaited(run()));
          unawaited(run());
        } else {
          final remaining = interval - sinceLastSample.elapsed;
          timer = Timer(remaining, () {
            timer = null;
            if (!isRefreshActive(generation) || !listened || !visible) {
              return;
            }
            timer = Timer.periodic(interval, (_) => unawaited(run()));
            unawaited(run());
          });
        }
      }
    }

    scheduleMicrotask(update);
    ref.listen<bool>(_outputsVisibleProvider, (_, next) {
      visible = next;
      update();
    });
    ref.onCancel(() {
      listened = false;
      scheduleMicrotask(() {
        if (!listened) {
          update();
        }
      });
    });
    ref.onResume(() {
      listened = true;
      update();
    });
    ref.onDispose(() {
      listened = false;
      timer?.cancel();
      timer = null;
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
/// Only channels with active listeners are read on each tick, while active
/// reads still start together and publish one immutable snapshot so consumers
/// retain fine-grained selectors without independent timers.
class SystemTelemetryController extends Notifier<SystemTelemetrySnapshot>
    with _PeriodicRefresh<SystemTelemetrySnapshot> {
  @override
  SystemTelemetrySnapshot build() {
    _cpuService = ref.watch(cpuUsageServiceProvider);
    _gpuService = ref.watch(gpuUsageServiceProvider);
    _powerService = ref.watch(powerStatusServiceProvider);
    _interest = ref.read(_telemetryInterestProvider);
    _model = SystemTelemetryModel();
    _cpuAnchored = false;
    _started = false;
    _cpuFollowUp = null;
    final refreshNow = startPeriodicRefresh(_interval, _refresh);
    _refreshNow = refreshNow;
    void onActivated() {
      if (_started) {
        refreshNow();
      }
    }

    void onCpuDeactivated() {
      _cpuFollowUp?.cancel();
      _cpuFollowUp = null;
      _cpuAnchored = false;
      _model = SystemTelemetryModel();
    }

    _interest.onActivated = onActivated;
    _interest.onCpuDeactivated = onCpuDeactivated;
    scheduleMicrotask(() => _started = true);
    ref.onDispose(() {
      _cpuFollowUp?.cancel();
      _cpuFollowUp = null;
      if (identical(_interest.onActivated, onActivated)) {
        _interest.onActivated = null;
      }
      if (identical(_interest.onCpuDeactivated, onCpuDeactivated)) {
        _interest.onCpuDeactivated = null;
      }
    });
    return const SystemTelemetrySnapshot();
  }

  static const Duration _interval = Duration(seconds: 2);

  /// The CPU load is a difference between two samples: take the second soon
  /// rather than leave the card empty for a whole interval.
  static const Duration _firstLoad = Duration(milliseconds: 250);

  late CpuUsageService _cpuService;
  late GpuUsageService _gpuService;
  late PowerStatusService _powerService;
  late _TelemetryInterest _interest;
  late SystemTelemetryModel _model;
  void Function()? _refreshNow;
  Timer? _cpuFollowUp;
  bool _cpuAnchored = false;
  bool _started = false;

  Future<void> _refresh(int generation) async {
    final readCpu = !_interest.anyBound || _interest.cpu;
    final readGpu = !_interest.anyBound || _interest.gpu;
    final readPower = !_interest.anyBound || _interest.power;
    if (!readCpu && !readGpu && !readPower) {
      return;
    }

    final needsCpuFollowUp = readCpu && !_cpuAnchored;
    final (cpuSample, gpuSamples, powerStatus) = await (
      readCpu
          ? _cpuService.read().onError((_, _) => null)
          : Future<CpuSample?>.value(null),
      readGpu
          ? _gpuService.read().onError((_, _) => const <GpuSample>[])
          : Future<List<GpuSample>>.value(const <GpuSample>[]),
      readPower
          ? _powerService.read().onError((_, _) => ShellPowerStatus.unknown)
          : Future<ShellPowerStatus>.value(ShellPowerStatus.unknown),
    ).wait;
    if (!isRefreshActive(generation)) {
      return;
    }

    if (readCpu && cpuSample != null) {
      _cpuAnchored = true;
    }

    final next = _model.update(
      state,
      cpuSample: readCpu ? cpuSample : null,
      gpuSamples: readGpu ? gpuSamples : const <GpuSample>[],
      powerStatus: readPower ? powerStatus : state.power,
    );
    if (!identical(next, state)) state = next;

    // The follow-up counts from the end of the first CPU sample, which may
    // share a tick with a slow GPU read, so it never overlaps a running poll.
    if (needsCpuFollowUp &&
        _cpuAnchored &&
        _cpuFollowUp == null &&
        (!_interest.anyBound || _interest.cpu)) {
      _cpuFollowUp = Timer(_firstLoad, () {
        _cpuFollowUp = null;
        if (isRefreshActive(generation) &&
            (!_interest.anyBound || _interest.cpu)) {
          _refreshNow?.call();
        }
      });
    }
  }
}
