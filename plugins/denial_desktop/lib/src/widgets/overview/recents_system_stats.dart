import 'dart:async';
import 'dart:collection';
import 'dart:io';
import 'dart:isolate';
import 'dart:math' as math;

import 'package:denial_flutter_sdk/workers.dart';

/// Rolling telemetry snapshot shown in the mobile recents dock.
final class RecentsSystemStats {
  const RecentsSystemStats({
    this.hasSample = false,
    this.ramUsedBytes,
    this.ramTotalBytes,
    this.ramHistory = const <double>[],
    this.cpuTotalUsage,
    this.cpuPerCoreUsage = const <double>[],
    this.cpuCoreCount = 0,
    this.gpuUsage,
    this.gpuUsageHistory = const <double>[],
    this.gpuFreqHz,
    this.gpuMaxFreqHz,
    this.gpuFreqHistory = const <double>[],
    this.cpuTempC,
    this.gpuTempC,
    this.batteryTempC,
    this.cpuTempHistory = const <double>[],
    this.gpuTempHistory = const <double>[],
  });

  static const RecentsSystemStats empty = RecentsSystemStats();

  /// Number of 1-second samples retained for sparklines.
  static const int historyCapacity = 24;

  final bool hasSample;
  final int? ramUsedBytes;
  final int? ramTotalBytes;
  final List<double> ramHistory;

  final double? cpuTotalUsage;
  final List<double> cpuPerCoreUsage;
  final int cpuCoreCount;

  final double? gpuUsage;
  final List<double> gpuUsageHistory;
  final int? gpuFreqHz;
  final int? gpuMaxFreqHz;
  final List<double> gpuFreqHistory;

  final double? cpuTempC;
  final double? gpuTempC;
  final double? batteryTempC;
  final List<double> cpuTempHistory;
  final List<double> gpuTempHistory;

  double? get ramFraction {
    final used = ramUsedBytes;
    final total = ramTotalBytes;
    if (used == null || total == null || total <= 0) {
      return null;
    }
    return (used / total).clamp(0.0, 1.0);
  }

  double? get gpuFreqFraction {
    final cur = gpuFreqHz;
    final max = gpuMaxFreqHz;
    if (cur == null || max == null || max <= 0) {
      return null;
    }
    return (cur / max).clamp(0.0, 1.0);
  }

  RecentsSystemStats append(RecentsStatsSample sample) {
    final ramTotal = sample.ramTotalBytes ?? ramTotalBytes;
    final ramUsed = sample.ramUsedBytes ?? ramUsedBytes;
    final ramFrac = (ramUsed != null && ramTotal != null && ramTotal > 0)
        ? (ramUsed / ramTotal).clamp(0.0, 1.0)
        : null;
    final gpuMax = sample.gpuMaxFreqHz ?? gpuMaxFreqHz;
    final gpuFreq = sample.gpuFreqHz;
    final gpuFreqFrac = (gpuFreq != null && gpuMax != null && gpuMax > 0)
        ? (gpuFreq / gpuMax).clamp(0.0, 1.0)
        : null;
    final nextCoreCount = sample.cpuCoreCount > 0
        ? sample.cpuCoreCount
        : cpuCoreCount;
    final nextPerCore = sample.cpuPerCoreUsage.isNotEmpty
        ? UnmodifiableListView<double>(sample.cpuPerCoreUsage)
        : cpuPerCoreUsage;
    return RecentsSystemStats(
      hasSample: true,
      ramUsedBytes: ramUsed,
      ramTotalBytes: ramTotal,
      ramHistory: ramFrac != null
          ? _appendHistory(ramHistory, ramFrac)
          : ramHistory,
      cpuTotalUsage: sample.cpuTotalUsage ?? cpuTotalUsage,
      cpuPerCoreUsage: nextPerCore,
      cpuCoreCount: nextCoreCount,
      gpuUsage: sample.gpuUsage ?? gpuUsage,
      gpuUsageHistory: sample.gpuUsage != null
          ? _appendHistory(gpuUsageHistory, sample.gpuUsage!)
          : gpuUsageHistory,
      gpuFreqHz: gpuFreq ?? gpuFreqHz,
      gpuMaxFreqHz: gpuMax,
      gpuFreqHistory: gpuFreqFrac != null
          ? _appendHistory(gpuFreqHistory, gpuFreqFrac)
          : gpuFreqHistory,
      cpuTempC: sample.cpuTempC ?? cpuTempC,
      gpuTempC: sample.gpuTempC ?? gpuTempC,
      batteryTempC: sample.batteryTempC ?? batteryTempC,
      cpuTempHistory: sample.cpuTempC != null
          ? _appendHistory(cpuTempHistory, sample.cpuTempC!)
          : cpuTempHistory,
      gpuTempHistory: sample.gpuTempC != null
          ? _appendHistory(gpuTempHistory, sample.gpuTempC!)
          : gpuTempHistory,
    );
  }

  static List<double> _appendHistory(List<double> history, double value) {
    final start = history.length >= historyCapacity
        ? history.length - historyCapacity + 1
        : 0;
    return UnmodifiableListView<double>(<double>[
      ...history.sublist(start),
      value,
    ]);
  }
}

/// One raw sample produced by [RecentsStatsCollector] inside the worker isolate.
final class RecentsStatsSample {
  const RecentsStatsSample({
    this.ramUsedBytes,
    this.ramTotalBytes,
    this.cpuTotalUsage,
    this.cpuPerCoreUsage = const <double>[],
    this.cpuCoreCount = 0,
    this.gpuUsage,
    this.gpuFreqHz,
    this.gpuMaxFreqHz,
    this.cpuTempC,
    this.gpuTempC,
    this.batteryTempC,
  });

  final int? ramUsedBytes;
  final int? ramTotalBytes;
  final double? cpuTotalUsage;
  final List<double> cpuPerCoreUsage;
  final int cpuCoreCount;
  final double? gpuUsage;
  final int? gpuFreqHz;
  final int? gpuMaxFreqHz;
  final double? cpuTempC;
  final double? gpuTempC;
  final double? batteryTempC;

  List<Object?> toWire() => <Object?>[
    ramUsedBytes,
    ramTotalBytes,
    cpuTotalUsage,
    cpuPerCoreUsage,
    cpuCoreCount,
    gpuUsage,
    gpuFreqHz,
    gpuMaxFreqHz,
    cpuTempC,
    gpuTempC,
    batteryTempC,
  ];

  static RecentsStatsSample fromWire(Object? response) {
    if (response is! List<Object?> || response.length != 11) {
      throw const FormatException('Invalid recents stats worker response');
    }
    final rawCores = response[3];
    final cores = rawCores is List<Object?>
        ? <double>[
            for (final item in rawCores)
              if (item is num) item.toDouble(),
          ]
        : const <double>[];
    return RecentsStatsSample(
      ramUsedBytes: response[0] as int?,
      ramTotalBytes: response[1] as int?,
      cpuTotalUsage: (response[2] as num?)?.toDouble(),
      cpuPerCoreUsage: cores,
      cpuCoreCount: (response[4] as int?) ?? cores.length,
      gpuUsage: (response[5] as num?)?.toDouble(),
      gpuFreqHz: response[6] as int?,
      gpuMaxFreqHz: response[7] as int?,
      cpuTempC: (response[8] as num?)?.toDouble(),
      gpuTempC: (response[9] as num?)?.toDouble(),
      batteryTempC: (response[10] as num?)?.toDouble(),
    );
  }
}

/// Manages one background polling lifetime for the mobile recents stats dock.
///
/// Spawns a dedicated [BackgroundWorker] isolate only while started, and closes
/// it immediately on [stop] so zero timers, isolates, or sysfs reads remain
/// active when recents is closed.
final class RecentsStatsSession {
  RecentsStatsSession({
    required this.onStats,
    this.pollInterval = const Duration(seconds: 1),
    this.warmUpDelay = const Duration(milliseconds: 200),
    this.sampleOverride,
    this.onStopOverride,
  });

  final void Function(RecentsSystemStats stats) onStats;
  final Duration pollInterval;
  final Duration warmUpDelay;
  final Future<RecentsStatsSample> Function()? sampleOverride;
  final void Function()? onStopOverride;

  BackgroundWorker? _worker;
  Timer? _warmUpTimer;
  Timer? _pollTimer;
  RecentsSystemStats _stats = RecentsSystemStats.empty;
  int _generation = 0;
  bool _running = false;
  bool _inFlight = false;
  bool _disposed = false;

  bool get running => _running;
  RecentsSystemStats get stats => _stats;

  void start() {
    if (_disposed || _running) {
      return;
    }
    _running = true;
    final generation = ++_generation;
    _stats = RecentsSystemStats.empty;
    if (sampleOverride == null) {
      _worker = BackgroundWorker(
        entrypoint: _recentsStatsWorkerMain,
        debugName: 'denial-recents-stats-worker',
      );
    }
    // Sample immediately for RAM, GPU freq, and temperatures, then take a fast
    // follow-up sample so delta-based per-core CPU and fdinfo GPU appear right
    // away, followed by steady 1-second polling.
    unawaited(_tick(generation, scheduleWarmUp: true));
    _pollTimer = Timer.periodic(
      pollInterval,
      (_) => unawaited(_tick(generation, scheduleWarmUp: false)),
    );
  }

  void stop() {
    if (!_running && _worker == null && _pollTimer == null) {
      return;
    }
    _running = false;
    _generation++;
    _inFlight = false;
    _warmUpTimer?.cancel();
    _warmUpTimer = null;
    _pollTimer?.cancel();
    _pollTimer = null;
    final worker = _worker;
    _worker = null;
    if (worker != null) {
      unawaited(worker.close());
    }
    onStopOverride?.call();
  }

  void dispose() {
    _disposed = true;
    stop();
  }

  Future<void> _tick(int generation, {required bool scheduleWarmUp}) async {
    if (_disposed || !_running || generation != _generation || _inFlight) {
      return;
    }
    _inFlight = true;
    try {
      final sample = await _readSample();
      if (_disposed || !_running || generation != _generation) {
        return;
      }
      _stats = _stats.append(sample);
      onStats(_stats);
      if (scheduleWarmUp &&
          _warmUpTimer == null &&
          warmUpDelay > Duration.zero) {
        _warmUpTimer = Timer(warmUpDelay, () {
          _warmUpTimer = null;
          unawaited(_tick(generation, scheduleWarmUp: false));
        });
      }
    } on Object {
      // Best-effort telemetry: transient worker or read errors never disrupt UI.
    } finally {
      if (generation == _generation) {
        _inFlight = false;
      }
    }
  }

  Future<RecentsStatsSample> _readSample() {
    final override = sampleOverride;
    if (override != null) {
      return override();
    }
    final worker = _worker;
    if (worker == null) {
      return Future<RecentsStatsSample>.value(const RecentsStatsSample());
    }
    return worker.invoke<RecentsStatsSample>(
      operation: _opSample,
      decode: RecentsStatsSample.fromWire,
    );
  }
}

const int _opSample = 1;

@pragma('vm:entry-point')
void _recentsStatsWorkerMain(List<SendPort> bootstrap) {
  final collector = RecentsStatsCollector();
  serveBackgroundWorker(bootstrap, (operation, _) {
    if (operation != _opSample) {
      throw UnsupportedError('Unknown recents stats operation $operation');
    }
    return collector.sample().toWire();
  });
}

/// Synchronous sysfs/procfs collector designed to run strictly inside a
/// background isolate. Performs one-time path discovery on first sample.
final class RecentsStatsCollector {
  RecentsStatsCollector({
    this.procRoot = '/proc',
    this.sysRoot = '/sys',
    DateTime Function()? clock,
  }) : _clock = clock ?? DateTime.now;

  final String procRoot;
  final String sysRoot;
  final DateTime Function() _clock;

  bool _discovered = false;
  _GpuSources? _gpuSources;
  List<File> _cpuTempFiles = const <File>[];
  List<File> _gpuTempFiles = const <File>[];
  File? _batteryTempFile;

  CpuCoreTicks? _prevAggregateCpu;
  Map<int, CpuCoreTicks> _prevCoreTicks = const <int, CpuCoreTicks>{};
  Map<int, int>? _prevDrmClientNs;
  int? _prevDrmTimestampUs;

  RecentsStatsSample sample() {
    if (!_discovered) {
      _discovered = true;
      _discover();
    }

    final mem = _readMemory();
    final cpu = _readCpu();
    final gpu = _readGpu();
    final cpuTemp = _readMaxTemperature(_cpuTempFiles);
    final gpuTemp = _readMaxTemperature(_gpuTempFiles);
    final batteryTemp = _readBatteryTemperature();

    return RecentsStatsSample(
      ramUsedBytes: mem?.usedBytes,
      ramTotalBytes: mem?.totalBytes,
      cpuTotalUsage: cpu.totalUsage,
      cpuPerCoreUsage: cpu.perCoreUsage,
      cpuCoreCount: cpu.coreCount,
      gpuUsage: gpu.usage,
      gpuFreqHz: gpu.freqHz,
      gpuMaxFreqHz: gpu.maxFreqHz,
      cpuTempC: cpuTemp,
      gpuTempC: gpuTemp,
      batteryTempC: batteryTemp,
    );
  }

  void _discover() {
    _gpuSources = _discoverGpuSources();
    _cpuTempFiles = _discoverCpuTempFiles();
    _gpuTempFiles = _discoverGpuTempFiles(_gpuSources?.drmDeviceDir);
    _batteryTempFile = _discoverBatteryTempFile();
  }

  ({int totalBytes, int usedBytes})? _readMemory() {
    final text = _readFileSync('$procRoot/meminfo');
    if (text == null) return null;
    return parseProcMeminfo(text);
  }

  ({double? totalUsage, List<double> perCoreUsage, int coreCount}) _readCpu() {
    final text = _readFileSync('$procRoot/stat');
    if (text == null) {
      return (totalUsage: null, perCoreUsage: const <double>[], coreCount: 0);
    }
    final parsed = parseProcStatCores(text);
    final coreCount = parsed.cores.length;

    double? totalUsage;
    final prevAgg = _prevAggregateCpu;
    final nextAgg = parsed.aggregate;
    if (nextAgg != null) {
      if (prevAgg != null) {
        totalUsage = CpuCoreTicks.usageBetween(prevAgg, nextAgg);
      }
      _prevAggregateCpu = nextAgg;
    }

    final usages = <double>[];
    if (_prevCoreTicks.isNotEmpty && parsed.cores.isNotEmpty) {
      for (final core in parsed.cores) {
        final prev = _prevCoreTicks[core.coreIndex];
        final usage = prev == null
            ? 0.0
            : (CpuCoreTicks.usageBetween(prev, core) ?? 0.0);
        usages.add(usage);
      }
    }
    if (parsed.cores.isNotEmpty) {
      _prevCoreTicks = <int, CpuCoreTicks>{
        for (final core in parsed.cores) core.coreIndex: core,
      };
    }

    if (totalUsage == null && usages.isNotEmpty) {
      var sum = 0.0;
      for (final u in usages) {
        sum += u;
      }
      totalUsage = (sum / usages.length).clamp(0.0, 1.0);
    }

    return (totalUsage: totalUsage, perCoreUsage: usages, coreCount: coreCount);
  }

  ({double? usage, int? freqHz, int? maxFreqHz}) _readGpu() {
    final sources = _gpuSources;
    if (sources == null) {
      return (usage: null, freqHz: null, maxFreqHz: null);
    }

    double? usage;
    final busyFile = sources.busyFile;
    if (busyFile != null) {
      final text = _readFileSync(busyFile.path);
      if (text != null) {
        usage = parseGpuBusyContent(text);
      }
    } else if (sources.useDrmFdinfo) {
      usage = _readDrmFdinfoUsage();
    }

    int? freqHz;
    int? maxFreqHz = sources.maxFreqHz;
    if (sources.curFreqFile != null) {
      final raw = _readIntSync(sources.curFreqFile!.path);
      if (raw != null && raw > 0) {
        freqHz = raw * sources.freqUnitMultiplier;
      }
      if (sources.maxFreqFile != null) {
        final rawMax = _readIntSync(sources.maxFreqFile!.path);
        if (rawMax != null && rawMax > 0) {
          final liveMax = rawMax * sources.freqUnitMultiplier;
          maxFreqHz = maxFreqHz == null
              ? liveMax
              : math.max(maxFreqHz, liveMax);
        }
      }
    } else if (sources.dpmSclkFile != null) {
      final text = _readFileSync(sources.dpmSclkFile!.path);
      if (text != null) {
        final parsed = parseDpmSclkFreq(text);
        if (parsed != null) {
          freqHz = parsed.curHz;
          maxFreqHz = parsed.maxHz;
        }
      }
    }
    if (freqHz != null && maxFreqHz != null && freqHz > maxFreqHz) {
      maxFreqHz = freqHz;
    }

    return (usage: usage, freqHz: freqHz, maxFreqHz: maxFreqHz);
  }

  double? _readDrmFdinfoUsage() {
    final nowUs = _clock().microsecondsSinceEpoch;
    final currentClients = <int, int>{};

    final procDir = Directory(procRoot);
    List<FileSystemEntity> entries;
    try {
      entries = procDir.listSync(followLinks: false);
    } on FileSystemException {
      return null;
    }

    for (final entry in entries) {
      final pidName = _basename(entry.path);
      if (!_isAllDigits(pidName)) continue;
      final fdDir = Directory('${entry.path}/fd');
      List<FileSystemEntity> fds;
      try {
        fds = fdDir.listSync(followLinks: false);
      } on FileSystemException {
        continue;
      }
      for (final fd in fds) {
        String target;
        try {
          target = Link(fd.path).targetSync();
        } on FileSystemException {
          continue;
        }
        if (!target.startsWith('/dev/dri/')) continue;
        final fdName = _basename(fd.path);
        final info = _readFileSync('${entry.path}/fdinfo/$fdName');
        if (info == null) continue;
        final parsed = parseDrmFdinfo(info);
        if (parsed == null) continue;
        final existing = currentClients[parsed.clientId];
        if (existing == null || parsed.engineNs > existing) {
          currentClients[parsed.clientId] = parsed.engineNs;
        }
      }
    }

    final prevClients = _prevDrmClientNs;
    final prevUs = _prevDrmTimestampUs;
    _prevDrmClientNs = currentClients;
    _prevDrmTimestampUs = nowUs;

    if (prevClients == null || prevUs == null || currentClients.isEmpty) {
      return null;
    }
    final elapsedUs = nowUs - prevUs;
    if (elapsedUs <= 0) {
      return null;
    }

    var deltaNs = 0;
    var matchedClients = 0;
    for (final MapEntry(:key, :value) in currentClients.entries) {
      final prev = prevClients[key];
      if (prev == null) continue;
      matchedClients++;
      if (value > prev) {
        deltaNs += value - prev;
      }
    }
    if (matchedClients == 0) {
      return null;
    }
    final elapsedNs = elapsedUs * 1000.0;
    return (deltaNs / elapsedNs).clamp(0.0, 1.0);
  }

  _GpuSources? _discoverGpuSources() {
    File? busyFile;
    File? curFreqFile;
    File? maxFreqFile;
    File? dpmSclkFile;
    String? drmDeviceDir;
    var freqUnitMultiplier = 1;
    int? maxFreqHz;

    // 1. Check /sys/class/devfreq/* for mobile SoC GPUs (Adreno, Mali, etc.).
    final devfreqDir = _findGpuDevfreqDir();
    if (devfreqDir != null) {
      final loadCandidate = _firstExisting(<String>[
        '$devfreqDir/load',
        '$devfreqDir/utilization',
      ]);
      if (loadCandidate != null) {
        busyFile = loadCandidate;
      }
      final cur = File('$devfreqDir/cur_freq');
      if (cur.existsSync()) {
        curFreqFile = cur;
        freqUnitMultiplier = 1;
        final maxF = File('$devfreqDir/max_freq');
        if (maxF.existsSync()) {
          maxFreqFile = maxF;
          maxFreqHz = _readIntSync(maxF.path);
        }
        final availText = _readFileSync('$devfreqDir/available_frequencies');
        if (availText != null) {
          final availMax = _maxIntInWhitespace(availText);
          if (availMax != null && (maxFreqHz == null || availMax > maxFreqHz)) {
            maxFreqHz = availMax;
          }
        }
      }
    }

    // 2. Check KGSL (downstream Adreno kernels).
    final kgslDir = '$sysRoot/class/kgsl/kgsl-3d0';
    if (busyFile == null) {
      final kgslBusy = File('$kgslDir/gpubusy');
      if (kgslBusy.existsSync()) {
        busyFile = kgslBusy;
      }
    }
    if (curFreqFile == null) {
      final kgslClk = _firstExisting(<String>[
        '$kgslDir/gpuclk',
        '$kgslDir/devfreq/cur_freq',
      ]);
      if (kgslClk != null) {
        curFreqFile = kgslClk;
        freqUnitMultiplier = 1;
        final kgslMax = _firstExisting(<String>[
          '$kgslDir/max_gpuclk',
          '$kgslDir/devfreq/max_freq',
        ]);
        if (kgslMax != null) {
          maxFreqFile = kgslMax;
          maxFreqHz = _readIntSync(kgslMax.path);
        }
      }
    }

    // 3. Check /sys/class/drm/card*/device (AMD, Intel, etc.).
    final drmRoot = Directory('$sysRoot/class/drm');
    final drmCards = _sortedChildren(drmRoot);
    for (final card in drmCards) {
      final name = _basename(card.path);
      if (!_cardNamePattern.hasMatch(name)) continue;
      final deviceDir = '${card.path}/device';
      final gpuBusy = File('$deviceDir/gpu_busy_percent');
      if (busyFile == null && gpuBusy.existsSync()) {
        busyFile = gpuBusy;
        drmDeviceDir ??= deviceDir;
      }
      if (curFreqFile == null && dpmSclkFile == null) {
        final sclk = File('$deviceDir/pp_dpm_sclk');
        if (sclk.existsSync()) {
          dpmSclkFile = sclk;
          drmDeviceDir ??= deviceDir;
        } else {
          final intelCur = _firstExisting(<String>[
            '${card.path}/gt_cur_freq_mhz',
            '$deviceDir/gt_cur_freq_mhz',
            '${card.path}/gt/gt0/rps_cur_freq_mhz',
          ]);
          if (intelCur != null) {
            curFreqFile = intelCur;
            freqUnitMultiplier = 1000000;
            maxFreqFile = _firstExisting(<String>[
              '${card.path}/gt_max_freq_mhz',
              '$deviceDir/gt_max_freq_mhz',
              '${card.path}/gt/gt0/rps_max_freq_mhz',
            ]);
            drmDeviceDir ??= deviceDir;
          }
        }
      }
    }

    final useDrmFdinfo = busyFile == null && drmCards.isNotEmpty;
    if (busyFile == null &&
        curFreqFile == null &&
        dpmSclkFile == null &&
        !useDrmFdinfo) {
      return null;
    }

    return _GpuSources(
      busyFile: busyFile,
      useDrmFdinfo: useDrmFdinfo,
      curFreqFile: curFreqFile,
      maxFreqFile: maxFreqFile,
      dpmSclkFile: dpmSclkFile,
      freqUnitMultiplier: freqUnitMultiplier,
      maxFreqHz: maxFreqHz,
      drmDeviceDir: drmDeviceDir,
    );
  }

  String? _findGpuDevfreqDir() {
    final entries = _sortedChildren(Directory('$sysRoot/class/devfreq'));
    for (final entry in entries) {
      final name = _basename(entry.path).toLowerCase();
      if (_isGpuDevfreqName(name)) {
        return entry.path;
      }
      try {
        final driverLink = Link('${entry.path}/device/driver').targetSync();
        final driver = _basename(driverLink).toLowerCase();
        if (_gpuDriverNames.contains(driver)) {
          return entry.path;
        }
      } on FileSystemException {
        // Ignore entries without a driver symlink.
      }
    }
    return null;
  }

  List<File> _discoverCpuTempFiles() {
    final thermalFiles = <File>[];
    final fallbackThermal = <File>[];
    for (final entry in _sortedChildren(Directory('$sysRoot/class/thermal'))) {
      if (!_basename(entry.path).startsWith('thermal_zone')) continue;
      final type = _readFileSync('${entry.path}/type')?.trim().toLowerCase();
      if (type == null || type.isEmpty || type.contains('trip')) continue;
      final tempFile = File('${entry.path}/temp');
      if (!tempFile.existsSync()) continue;
      if (type.startsWith('cpu') ||
          type == 'x86_pkg_temp' ||
          type.contains('cpu_thermal') ||
          type.contains('cpu-thermal')) {
        thermalFiles.add(tempFile);
      } else if (type.startsWith('soc') || type.contains('package')) {
        fallbackThermal.add(tempFile);
      }
    }
    if (thermalFiles.isNotEmpty) {
      return thermalFiles;
    }

    final hwmonFile = _discoverHwmonTempFile(
      '$sysRoot/class/hwmon',
      allowedNames: _cpuHwmonNames,
      scoreLabel: _cpuTempLabelScore,
    );
    if (hwmonFile != null) {
      return <File>[hwmonFile];
    }
    return fallbackThermal;
  }

  List<File> _discoverGpuTempFiles(String? drmDeviceDir) {
    final thermalFiles = <File>[];
    for (final entry in _sortedChildren(Directory('$sysRoot/class/thermal'))) {
      if (!_basename(entry.path).startsWith('thermal_zone')) continue;
      final type = _readFileSync('${entry.path}/type')?.trim().toLowerCase();
      if (type == null || type.isEmpty || type.contains('trip')) continue;
      if (type.startsWith('gpu') ||
          type.contains('gpu_thermal') ||
          type.contains('gpu-thermal')) {
        final tempFile = File('${entry.path}/temp');
        if (tempFile.existsSync()) {
          thermalFiles.add(tempFile);
        }
      }
    }
    if (thermalFiles.isNotEmpty) {
      return thermalFiles;
    }

    if (drmDeviceDir != null) {
      final drmHwmon = _discoverHwmonTempFile(
        '$drmDeviceDir/hwmon',
        scoreLabel: _gpuTempLabelScore,
      );
      if (drmHwmon != null) {
        return <File>[drmHwmon];
      }
    }

    final anyGpuHwmon = _discoverHwmonTempFile(
      '$sysRoot/class/hwmon',
      allowedNames: _gpuHwmonNames,
      scoreLabel: _gpuTempLabelScore,
    );
    if (anyGpuHwmon != null) {
      return <File>[anyGpuHwmon];
    }
    return const <File>[];
  }

  File? _discoverBatteryTempFile() {
    for (final entry in _sortedChildren(
      Directory('$sysRoot/class/power_supply'),
    )) {
      final type = _readFileSync('${entry.path}/type')?.trim();
      if (type != 'Battery') continue;
      final scope = _readFileSync('${entry.path}/scope')?.trim();
      if (scope == 'Device') continue;
      final tempFile = File('${entry.path}/temp');
      if (tempFile.existsSync()) {
        return tempFile;
      }
    }
    return null;
  }

  File? _discoverHwmonTempFile(
    String root, {
    Set<String>? allowedNames,
    required int Function(String label) scoreLabel,
  }) {
    File? best;
    var bestScore = -1;
    for (final hwmon in _sortedChildren(Directory(root))) {
      if (allowedNames != null) {
        final name = _readFileSync('${hwmon.path}/name')?.trim().toLowerCase();
        if (name == null || !allowedNames.contains(name)) continue;
      }
      for (final entry in _sortedChildren(Directory(hwmon.path))) {
        final base = _basename(entry.path);
        if (!_tempInputPattern.hasMatch(base)) continue;
        final labelPath = entry.path.replaceFirst(_tempInputSuffix, '_label');
        final label = _readFileSync(labelPath)?.trim().toLowerCase() ?? '';
        final score = scoreLabel(label);
        if (score > bestScore) {
          best = File(entry.path);
          bestScore = score;
        }
      }
    }
    return best;
  }

  double? _readMaxTemperature(List<File> files) {
    double? hottest;
    for (final file in files) {
      final text = _readFileSync(file.path);
      if (text == null) continue;
      final temp = parseTemperatureC(text);
      if (temp == null) continue;
      if (hottest == null || temp > hottest) {
        hottest = temp;
      }
    }
    return hottest;
  }

  double? _readBatteryTemperature() {
    final file = _batteryTempFile;
    if (file == null) return null;
    final text = _readFileSync(file.path);
    if (text == null) return null;
    return parseTemperatureC(text, decidegrees: true);
  }
}

final class _GpuSources {
  const _GpuSources({
    required this.busyFile,
    required this.useDrmFdinfo,
    required this.curFreqFile,
    required this.maxFreqFile,
    required this.dpmSclkFile,
    required this.freqUnitMultiplier,
    required this.maxFreqHz,
    required this.drmDeviceDir,
  });

  final File? busyFile;
  final bool useDrmFdinfo;
  final File? curFreqFile;
  final File? maxFreqFile;
  final File? dpmSclkFile;
  final int freqUnitMultiplier;
  final int? maxFreqHz;
  final String? drmDeviceDir;
}

/// One CPU counter snapshot (aggregate or a single logical core) from `/proc/stat`.
final class CpuCoreTicks {
  const CpuCoreTicks({
    required this.coreIndex,
    required this.busy,
    required this.total,
  });

  /// `-1` for the aggregate `cpu` line, or `0..N-1` for `cpu<N>`.
  final int coreIndex;
  final int busy;
  final int total;

  static double? usageBetween(CpuCoreTicks previous, CpuCoreTicks next) {
    final totalDelta = next.total - previous.total;
    final busyDelta = next.busy - previous.busy;
    if (totalDelta <= 0 || busyDelta < 0) {
      return null;
    }
    return (busyDelta / totalDelta).clamp(0.0, 1.0);
  }
}

/// Parses `MemTotal` and `MemAvailable` (falling back to `MemFree + Buffers +
/// Cached`) from `/proc/meminfo`, returning bytes.
({int totalBytes, int usedBytes})? parseProcMeminfo(String content) {
  int? totalKb;
  int? availableKb;
  int? freeKb;
  int? buffersKb;
  int? cachedKb;

  var start = 0;
  while (start < content.length) {
    final newline = content.indexOf('\n', start);
    final end = newline < 0 ? content.length : newline;
    final line = content.substring(start, end);
    start = newline < 0 ? content.length : newline + 1;

    if (line.startsWith('MemTotal:')) {
      totalKb = _parseMeminfoKb(line, 9);
    } else if (line.startsWith('MemAvailable:')) {
      availableKb = _parseMeminfoKb(line, 13);
    } else if (line.startsWith('MemFree:')) {
      freeKb = _parseMeminfoKb(line, 8);
    } else if (line.startsWith('Buffers:')) {
      buffersKb = _parseMeminfoKb(line, 8);
    } else if (line.startsWith('Cached:')) {
      cachedKb = _parseMeminfoKb(line, 7);
    }
    if (totalKb != null && availableKb != null) {
      break;
    }
  }

  if (totalKb == null || totalKb <= 0) {
    return null;
  }
  final avail =
      availableKb ?? ((freeKb ?? 0) + (buffersKb ?? 0) + (cachedKb ?? 0));
  final usedKb = math.max(0, totalKb - avail);
  return (totalBytes: totalKb * 1024, usedBytes: usedKb * 1024);
}

int? _parseMeminfoKb(String line, int offset) {
  var i = offset;
  while (i < line.length &&
      (line.codeUnitAt(i) == 0x20 || line.codeUnitAt(i) == 0x09)) {
    i++;
  }
  final numStart = i;
  while (i < line.length) {
    final c = line.codeUnitAt(i);
    if (c < 0x30 || c > 0x39) break;
    i++;
  }
  if (i == numStart) return null;
  return int.tryParse(line.substring(numStart, i));
}

/// Parses both the aggregate `cpu` line and every `cpu<N>` per-core line from
/// `/proc/stat`. Stops as soon as the leading CPU block ends.
({CpuCoreTicks? aggregate, List<CpuCoreTicks> cores}) parseProcStatCores(
  String content,
) {
  CpuCoreTicks? aggregate;
  final cores = <CpuCoreTicks>[];

  var start = 0;
  while (start < content.length) {
    final newline = content.indexOf('\n', start);
    final end = newline < 0 ? content.length : newline;
    if (end - start >= 4 &&
        content.codeUnitAt(start) == 0x63 && // 'c'
        content.codeUnitAt(start + 1) == 0x70 && // 'p'
        content.codeUnitAt(start + 2) == 0x75) {
      // 'u'
      final fourth = content.codeUnitAt(start + 3);
      if (fourth == 0x20) {
        aggregate = _parseCpuLine(content, start + 4, end, -1);
      } else if (fourth >= 0x30 && fourth <= 0x39) {
        var idxEnd = start + 3;
        while (idxEnd < end) {
          final c = content.codeUnitAt(idxEnd);
          if (c < 0x30 || c > 0x39) break;
          idxEnd++;
        }
        final coreIndex = int.tryParse(content.substring(start + 3, idxEnd));
        if (coreIndex != null) {
          final ticks = _parseCpuLine(content, idxEnd, end, coreIndex);
          if (ticks != null) {
            cores.add(ticks);
          }
        }
      }
    } else if (aggregate != null || cores.isNotEmpty) {
      // All cpu lines are contiguous at the top of /proc/stat.
      break;
    }
    start = newline < 0 ? content.length : newline + 1;
  }

  cores.sort((a, b) => a.coreIndex.compareTo(b.coreIndex));
  return (aggregate: aggregate, cores: cores);
}

CpuCoreTicks? _parseCpuLine(String content, int start, int end, int coreIndex) {
  var offset = start;
  var count = 0;
  var total = 0;
  var idle = 0;
  while (offset < end) {
    final c = content.codeUnitAt(offset);
    if (c == 0x20 || c == 0x09) {
      offset++;
      continue;
    }
    final fieldStart = offset;
    while (offset < end) {
      final ch = content.codeUnitAt(offset);
      if (ch == 0x20 || ch == 0x09) break;
      offset++;
    }
    final value = int.tryParse(content.substring(fieldStart, offset));
    if (value == null) return null;
    if (count < 8) total += value;
    if (count == 3 || count == 4) idle += value;
    count++;
    if (count >= 8) break;
  }
  if (count < 4) return null;
  return CpuCoreTicks(coreIndex: coreIndex, busy: total - idle, total: total);
}

/// Parses GPU busy percentage from `gpu_busy_percent` (`"42"`), KGSL `gpubusy`
/// (`"12000 40000"`), or devfreq `load` (`"42@600000000"`).
double? parseGpuBusyContent(String content) {
  final trimmed = content.trim();
  if (trimmed.isEmpty) return null;

  // Devfreq load format: "42@600000000"
  final atIndex = trimmed.indexOf('@');
  if (atIndex > 0) {
    final pct = double.tryParse(trimmed.substring(0, atIndex).trim());
    if (pct != null && pct.isFinite) {
      return (pct / 100.0).clamp(0.0, 1.0);
    }
  }

  // KGSL gpubusy format: "<busy> <total>"
  final parts = trimmed.split(_whitespacePattern);
  if (parts.length == 2) {
    final busy = int.tryParse(parts[0]);
    final total = int.tryParse(parts[1]);
    if (busy != null && total != null) {
      if (total <= 0) return 0.0;
      return (busy / total).clamp(0.0, 1.0);
    }
  }

  // Plain integer/float percentage: "42"
  final single = double.tryParse(trimmed);
  if (single != null && single.isFinite) {
    return (single / 100.0).clamp(0.0, 1.0);
  }
  return null;
}

/// Parses AMD `pp_dpm_sclk` table (`"0: 500Mhz\n1: 1200Mhz *\n2: 2400Mhz"`).
({int curHz, int maxHz})? parseDpmSclkFreq(String content) {
  int? curMhz;
  int? maxMhz;
  for (final rawLine in content.split('\n')) {
    final line = rawLine.trim();
    if (line.isEmpty) continue;
    final match = _dpmFreqPattern.firstMatch(line);
    if (match == null) continue;
    final mhz = int.tryParse(match.group(1)!);
    if (mhz == null || mhz <= 0) continue;
    if (maxMhz == null || mhz > maxMhz) {
      maxMhz = mhz;
    }
    if (line.contains('*')) {
      curMhz = mhz;
    }
  }
  if (curMhz == null || maxMhz == null) {
    return null;
  }
  return (curHz: curMhz * 1000000, maxHz: maxMhz * 1000000);
}

/// Parses `drm-client-id` and GPU engine busy time in nanoseconds from a
/// Linux `/proc/<pid>/fdinfo/<fd>` file.
({int clientId, int engineNs})? parseDrmFdinfo(String content) {
  int? clientId;
  var engineNs = 0;
  var sawEngine = false;

  var start = 0;
  while (start < content.length) {
    final newline = content.indexOf('\n', start);
    final end = newline < 0 ? content.length : newline;
    final line = content.substring(start, end);
    start = newline < 0 ? content.length : newline + 1;

    if (line.startsWith('drm-client-id:')) {
      clientId = int.tryParse(line.substring(14).trim());
    } else if (line.startsWith('drm-engine-')) {
      final colon = line.indexOf(':');
      if (colon < 0) continue;
      final engine = line.substring(11, colon).trim().toLowerCase();
      if (engine == 'gpu' ||
          engine == 'render' ||
          engine == '3d' ||
          engine == 'gfx' ||
          engine == 'fragment' ||
          engine == 'rcs') {
        final parsedNs = _parseDurationNs(line.substring(colon + 1).trim());
        if (parsedNs != null) {
          engineNs += parsedNs;
          sawEngine = true;
        }
      }
    }
  }

  if (clientId == null || !sawEngine) {
    return null;
  }
  return (clientId: clientId, engineNs: engineNs);
}

int? _parseDurationNs(String value) {
  final parts = value.split(_whitespacePattern);
  if (parts.isEmpty) return null;
  final amount = int.tryParse(parts[0]);
  if (amount == null || amount < 0) return null;
  if (parts.length < 2) return amount;
  return switch (parts[1].toLowerCase()) {
    'ns' => amount,
    'us' => amount * 1000,
    'ms' => amount * 1000000,
    _ => amount,
  };
}

/// Parses Linux thermal sysfs temperatures.
///
/// Thermal zones and hwmon report millidegrees Celsius; battery power supplies
/// report tenths of a degree Celsius ([decidegrees] = true).
double? parseTemperatureC(String content, {bool decidegrees = false}) {
  final raw = double.tryParse(content.trim());
  if (raw == null || !raw.isFinite) {
    return null;
  }
  final double tempC;
  if (raw.abs() >= 1000.0) {
    tempC = raw / 1000.0;
  } else if (decidegrees && raw.abs() >= 100.0) {
    tempC = raw / 10.0;
  } else {
    tempC = raw;
  }
  if (tempC < -40.0 || tempC > 150.0) {
    return null;
  }
  return tempC;
}

bool _isGpuDevfreqName(String name) =>
    name.contains('gpu') ||
    name.contains('mali') ||
    name.contains('panfrost') ||
    name.contains('panthor') ||
    name.contains('adreno') ||
    name.contains('kgsl') ||
    name.contains('g3d') ||
    name.contains('pvr');

const Set<String> _gpuDriverNames = <String>{
  'adreno',
  'msm',
  'panfrost',
  'panthor',
  'mali',
  'lima',
  'etnaviv',
  'powervr',
};

const Set<String> _cpuHwmonNames = <String>{
  'coretemp',
  'k10temp',
  'zenpower',
  'cpu_thermal',
  'cpu-thermal',
};

const Set<String> _gpuHwmonNames = <String>{
  'amdgpu',
  'radeon',
  'nouveau',
  'i915',
  'xe',
  'gpuss0_thermal',
  'gpuss1_thermal',
};

int _cpuTempLabelScore(String label) {
  if (label.startsWith('package id')) return 100;
  if (label == 'tctl') return 90;
  if (label == 'tdie') return 80;
  if (label.contains('cpu')) return 70;
  return 0;
}

int _gpuTempLabelScore(String label) {
  return switch (label) {
    'edge' => 100,
    'gpu' => 90,
    'junction' => 80,
    _ => 0,
  };
}

String? _readFileSync(String path) {
  try {
    return File(path).readAsStringSync();
  } on FileSystemException {
    return null;
  }
}

int? _readIntSync(String path) {
  final text = _readFileSync(path);
  if (text == null) return null;
  return int.tryParse(text.trim());
}

int? _maxIntInWhitespace(String text) {
  int? highest;
  for (final token in text.trim().split(_whitespacePattern)) {
    final value = int.tryParse(token);
    if (value != null && (highest == null || value > highest)) {
      highest = value;
    }
  }
  return highest;
}

File? _firstExisting(List<String> paths) {
  for (final path in paths) {
    final file = File(path);
    if (file.existsSync()) return file;
  }
  return null;
}

List<FileSystemEntity> _sortedChildren(Directory directory) {
  try {
    final entries = directory.listSync(followLinks: false);
    entries.sort((a, b) => a.path.compareTo(b.path));
    return entries;
  } on FileSystemException {
    return const <FileSystemEntity>[];
  }
}

String _basename(String path) {
  final slash = path.lastIndexOf('/');
  return slash < 0 ? path : path.substring(slash + 1);
}

bool _isAllDigits(String text) {
  if (text.isEmpty) return false;
  for (var i = 0; i < text.length; i++) {
    final c = text.codeUnitAt(i);
    if (c < 0x30 || c > 0x39) return false;
  }
  return true;
}

final RegExp _cardNamePattern = RegExp(r'^card\d+$');
final RegExp _tempInputPattern = RegExp(r'^temp\d+_input$');
final RegExp _tempInputSuffix = RegExp(r'_input$');
final RegExp _whitespacePattern = RegExp(r'\s+');
final RegExp _dpmFreqPattern = RegExp(r'(\d+)\s*Mhz', caseSensitive: false);
