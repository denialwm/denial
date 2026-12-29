/// Mobile SoC GPUs (Adreno, Mali, PowerVR and the like) as Linux shows them:
/// a devfreq device for the clock, the DRM clients' `fdinfo` for the busy
/// time, and thermal zones named `gpu*` for the temperature.
///
/// Everything here reads sysfs and procfs synchronously, and the `fdinfo`
/// sweep visits every process: call it on a background isolate only.
library;

import 'dart:io';

import 'linux_cpu_usage.dart' show parseLinuxTemperatureC;

/// The `/sys/class/devfreq` entry of the GPU, or null without one. Found by
/// its name (`3d00000.gpu`, `kgsl-3d0`, `13000000.mali`) or its driver.
String? findGpuDevfreqDir(String sysRoot) {
  for (final entry in _sortedChildren(Directory('$sysRoot/class/devfreq'))) {
    final name = _basename(entry.path).toLowerCase();
    if (_isGpuDevfreqName(name)) {
      return entry.path;
    }
    try {
      final driver = _basename(Link('${entry.path}/device/driver').targetSync())
          .toLowerCase();
      if (_gpuDriverNames.contains(driver)) {
        return entry.path;
      }
    } on FileSystemException {
      // An entry without a driver link is not the GPU.
    }
  }
  return null;
}

/// A file holding the mobile GPU's busy share where the kernel offers one:
/// devfreq `load` or `utilization`, or the downstream Adreno driver's
/// `gpubusy`. Mainline kernels have none; [DrmGpuBusyMeter] measures it there.
File? findMobileGpuBusyFile(String sysRoot, String? devfreqDir) {
  return _firstExisting(<String>[
    if (devfreqDir != null) ...<String>[
      '$devfreqDir/load',
      '$devfreqDir/utilization',
    ],
    '$sysRoot/class/kgsl/kgsl-3d0/gpubusy',
  ]);
}

/// The GPU's thermal zones (`gpuss0-thermal`, `gpu-thermal`), in zone order.
List<File> discoverGpuThermalZones(String sysRoot) {
  final zones = <File>[];
  for (final entry in _sortedChildren(Directory('$sysRoot/class/thermal'))) {
    if (!_basename(entry.path).startsWith('thermal_zone')) continue;
    final type = _readFileSync('${entry.path}/type')?.trim().toLowerCase();
    if (type == null || type.isEmpty || type.contains('trip')) continue;
    if (type.startsWith('gpu') ||
        type.contains('gpu_thermal') ||
        type.contains('gpu-thermal')) {
      final temp = File('${entry.path}/temp');
      if (temp.existsSync()) {
        zones.add(temp);
      }
    }
  }
  return zones;
}

/// The hottest readable zone of [zones] in degrees Celsius.
double? readHottestTemperatureC(List<File> zones) {
  double? hottest;
  for (final zone in zones) {
    final text = _readFileSync(zone.path);
    if (text == null) continue;
    final temperature = parseLinuxTemperatureC(text);
    if (temperature != null && (hottest == null || temperature > hottest)) {
      hottest = temperature;
    }
  }
  return hottest;
}

/// Parses a GPU busy share into a 0-1 fraction: a percentage (`"42"`, as
/// amdgpu's `gpu_busy_percent`), downstream Adreno `gpubusy`
/// (`"12000 40000"`), or devfreq `load` (`"42@600000000"`).
double? parseGpuBusyContent(String content) {
  final trimmed = content.trim();
  if (trimmed.isEmpty) return null;

  final atIndex = trimmed.indexOf('@');
  if (atIndex > 0) {
    final percent = double.tryParse(trimmed.substring(0, atIndex).trim());
    if (percent != null && percent.isFinite) {
      return (percent / 100.0).clamp(0.0, 1.0);
    }
  }

  final parts = trimmed.split(_whitespace);
  if (parts.length == 2) {
    final busy = int.tryParse(parts[0]);
    final total = int.tryParse(parts[1]);
    if (busy != null && total != null) {
      if (total <= 0) return 0.0;
      return (busy / total).clamp(0.0, 1.0);
    }
  }

  final percent = double.tryParse(trimmed);
  if (percent != null && percent.isFinite) {
    return (percent / 100.0).clamp(0.0, 1.0);
  }
  return null;
}

/// GPU busy time measured from the DRM clients' `fdinfo`: the engine time
/// every client added since the previous sample, over the time that passed.
///
/// Only clients this user may read are counted, so apps running as other
/// users are missing from it.
final class DrmGpuBusyMeter {
  DrmGpuBusyMeter({this.procRoot = '/proc', int Function()? clockMicroseconds})
    : _clockMicroseconds = clockMicroseconds ?? _monotonicMicroseconds;

  final String procRoot;
  final int Function() _clockMicroseconds;

  Map<int, int>? _previousClients;
  int? _previousMicroseconds;
  List<({String fdLink, String fdinfoPath})>? _cachedDrmFds;
  int _samplesSinceScan = 0;

  static const int _rescanInterval = 5;

  /// The busy share since the previous sample, or null on the first sample
  /// and when no client lived through both.
  double? sample() {
    final nowUs = _clockMicroseconds();
    final clients = _readClients();
    if (clients == null) return null;

    final previousClients = _previousClients;
    final previousUs = _previousMicroseconds;
    _previousClients = clients;
    _previousMicroseconds = nowUs;
    if (previousClients == null || previousUs == null || clients.isEmpty) {
      return null;
    }
    final elapsedUs = nowUs - previousUs;
    if (elapsedUs <= 0) return null;

    var busyNs = 0;
    var matched = 0;
    for (final MapEntry(:key, :value) in clients.entries) {
      final before = previousClients[key];
      if (before == null) continue;
      matched++;
      if (value > before) {
        busyNs += value - before;
      }
    }
    if (matched == 0) return null;
    return (busyNs / (elapsedUs * 1000.0)).clamp(0.0, 1.0);
  }

  Map<int, int>? _readClients() {
    final cached = _cachedDrmFds;
    if (cached != null &&
        cached.isNotEmpty &&
        _samplesSinceScan < _rescanInterval) {
      final fast = _readCachedClients(cached);
      if (fast != null) {
        _samplesSinceScan++;
        return fast;
      }
    }
    _samplesSinceScan = 1;
    return _scanAllClients();
  }

  Map<int, int>? _readCachedClients(
    List<({String fdLink, String fdinfoPath})> cached,
  ) {
    final clients = <int, int>{};
    for (final entry in cached) {
      try {
        if (!Link(entry.fdLink).targetSync().startsWith('/dev/dri/')) {
          return null;
        }
      } on FileSystemException {
        return null;
      }
      final info = _readFileSync(entry.fdinfoPath);
      if (info == null) return null;
      final client = parseDrmFdinfo(info);
      if (client == null) return null;
      final known = clients[client.clientId];
      if (known == null || client.engineNs > known) {
        clients[client.clientId] = client.engineNs;
      }
    }
    return clients;
  }

  Map<int, int>? _scanAllClients() {
    final List<FileSystemEntity> processes;
    try {
      processes = Directory(procRoot).listSync(followLinks: false);
    } on FileSystemException {
      return null;
    }
    final clients = <int, int>{};
    final discovered = <({String fdLink, String fdinfoPath})>[];
    for (final process in processes) {
      if (!_isAllDigits(_basename(process.path))) continue;
      final List<FileSystemEntity> descriptors;
      try {
        descriptors = Directory('${process.path}/fd')
            .listSync(followLinks: false);
      } on FileSystemException {
        continue;
      }
      for (final descriptor in descriptors) {
        try {
          if (!Link(descriptor.path).targetSync().startsWith('/dev/dri/')) {
            continue;
          }
        } on FileSystemException {
          continue;
        }
        final fdinfoPath =
            '${process.path}/fdinfo/${_basename(descriptor.path)}';
        final info = _readFileSync(fdinfoPath);
        if (info == null) continue;
        final client = parseDrmFdinfo(info);
        if (client == null) continue;
        discovered.add((fdLink: descriptor.path, fdinfoPath: fdinfoPath));
        final known = clients[client.clientId];
        if (known == null || client.engineNs > known) {
          clients[client.clientId] = client.engineNs;
        }
      }
    }
    _cachedDrmFds = discovered;
    return clients;
  }
}

/// Parses `drm-client-id` and the render engine's busy time in nanoseconds
/// from a `/proc/<pid>/fdinfo/<fd>` file.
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
      if (_renderEngines.contains(engine)) {
        final ns = _parseDurationNs(line.substring(colon + 1).trim());
        if (ns != null) {
          engineNs += ns;
          sawEngine = true;
        }
      }
    }
  }

  if (clientId == null || !sawEngine) return null;
  return (clientId: clientId, engineNs: engineNs);
}

/// One reading of a devfreq GPU for the bar's meter.
final class DevfreqGpuReading {
  const DevfreqGpuReading({required this.usage, this.temperatureC});

  final double usage;
  final double? temperatureC;
}

/// The bar's devfreq GPU: busy share and temperature, discovered once.
/// Runs on the worker isolate that owns it.
final class DevfreqGpuSampler {
  DevfreqGpuSampler({
    this.sysRoot = '/sys',
    this.procRoot = '/proc',
    this._clockMicroseconds,
  });

  final String sysRoot;
  final String procRoot;
  final int Function()? _clockMicroseconds;

  bool _discovered = false;
  bool _present = false;
  File? _busyFile;
  DrmGpuBusyMeter? _meter;
  List<File> _thermalZones = const <File>[];

  /// Null when this machine has no devfreq GPU. Usage reads zero until the
  /// busy time has two samples to compare.
  DevfreqGpuReading? read() {
    if (!_discovered) {
      _discovered = true;
      final devfreqDir = findGpuDevfreqDir(sysRoot);
      _busyFile = findMobileGpuBusyFile(sysRoot, devfreqDir);
      _present = devfreqDir != null || _busyFile != null;
      if (_present) {
        if (_busyFile == null) {
          _meter = DrmGpuBusyMeter(
            procRoot: procRoot,
            clockMicroseconds: _clockMicroseconds,
          );
        }
        _thermalZones = discoverGpuThermalZones(sysRoot);
      }
    }
    if (!_present) return null;

    final busyFile = _busyFile;
    final busyText = busyFile == null ? null : _readFileSync(busyFile.path);
    final usage = busyText != null
        ? parseGpuBusyContent(busyText)
        : _meter?.sample();
    return DevfreqGpuReading(
      usage: usage ?? 0.0,
      temperatureC: readHottestTemperatureC(_thermalZones),
    );
  }
}

int? _parseDurationNs(String value) {
  final parts = value.split(_whitespace);
  final amount = int.tryParse(parts[0]);
  if (amount == null || amount < 0) return null;
  if (parts.length < 2) return amount;
  return switch (parts[1].toLowerCase()) {
    'us' => amount * 1000,
    'ms' => amount * 1000000,
    _ => amount,
  };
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

const Set<String> _renderEngines = <String>{
  'gpu',
  'render',
  '3d',
  'gfx',
  'fragment',
  'rcs',
};

final Stopwatch _monotonicClock = Stopwatch()..start();
int _monotonicMicroseconds() => _monotonicClock.elapsedMicroseconds;

String? _readFileSync(String path) {
  try {
    return File(path).readAsStringSync();
  } on FileSystemException {
    return null;
  }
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

final RegExp _whitespace = RegExp(r'\s+');
