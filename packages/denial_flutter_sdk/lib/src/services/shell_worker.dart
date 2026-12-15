import 'dart:async';
import 'dart:ffi' as ffi;
import 'dart:isolate';

import 'package:ffi/ffi.dart' as pkg_ffi;
import 'package:meta/meta.dart';

import 'background_worker.dart';
import 'linux_devfreq_gpu.dart';

/// Process-wide facade for work which must never execute on Flutter's UI
/// isolate.
///
/// Public methods remain strongly typed. Each method chooses an appropriate
/// persistent worker lane so future blocking domains do not need to share one
/// isolate merely because they share this facade.
final class ShellWorker {
  ShellWorker._({BackgroundWorker? nvidia, BackgroundWorker? devfreqGpu})
    : _nvidia =
          nvidia ??
          BackgroundWorker(
            entrypoint: _nvidiaWorkerMain,
            debugName: 'denial-nvidia-worker',
          ),
      _devfreqGpu =
          devfreqGpu ??
          BackgroundWorker(
            entrypoint: _devfreqGpuWorkerMain,
            debugName: 'denial-devfreq-gpu-worker',
          );

  @visibleForTesting
  ShellWorker.forTesting({
    BackgroundWorker? nvidia,
    BackgroundWorker? devfreqGpu,
  }) : this._(nvidia: nvidia, devfreqGpu: devfreqGpu);

  static final ShellWorker instance = ShellWorker._();

  final BackgroundWorker _nvidia;
  bool _nvidiaUnavailable = false;
  int _nvidiaInFlight = 0;

  final BackgroundWorker _devfreqGpu;
  bool _devfreqGpuUnavailable = false;
  int _devfreqGpuInFlight = 0;

  /// Null once NVML is unavailable or reports no devices; it stays so.
  Future<List<NvidiaGpuSample>?> readNvidiaGpuSamples() {
    if (_nvidiaUnavailable) {
      return Future<List<NvidiaGpuSample>?>.value(null);
    }
    return _invokeNvidia();
  }

  Future<List<NvidiaGpuSample>?> _invokeNvidia() async {
    _nvidiaInFlight++;
    try {
      final samples = await _nvidia.invoke<List<NvidiaGpuSample>?>(
        operation: _readNvidiaGpuSamples,
        decode: _decodeNvidiaGpuSamples,
      );
      if (samples == null) {
        _nvidiaUnavailable = true;
      }
      return samples;
    } finally {
      _nvidiaInFlight--;
      if (_nvidiaUnavailable && _nvidiaInFlight == 0) {
        unawaited(_nvidia.close());
      }
    }
  }

  /// A mobile SoC GPU's busy share and temperature. Its busy time comes from
  /// a sweep of every process's DRM `fdinfo`, kept off the UI isolate. Null
  /// without a devfreq GPU; it stays so.
  Future<DevfreqGpuReading?> readDevfreqGpu() {
    if (_devfreqGpuUnavailable) {
      return Future<DevfreqGpuReading?>.value(null);
    }
    return _invokeDevfreqGpu();
  }

  Future<DevfreqGpuReading?> _invokeDevfreqGpu() async {
    _devfreqGpuInFlight++;
    try {
      final reading = await _devfreqGpu.invoke<DevfreqGpuReading?>(
        operation: _readDevfreqGpu,
        decode: _decodeDevfreqGpuReading,
      );
      if (reading == null) {
        _devfreqGpuUnavailable = true;
      }
      return reading;
    } finally {
      _devfreqGpuInFlight--;
      if (_devfreqGpuUnavailable && _devfreqGpuInFlight == 0) {
        unawaited(_devfreqGpu.close());
      }
    }
  }
}

const int _readDevfreqGpu = 1;

DevfreqGpuReading? _decodeDevfreqGpuReading(Object? response) {
  if (response == null) return null;
  if (response case [double usage, double? temperatureC]) {
    return DevfreqGpuReading(usage: usage, temperatureC: temperatureC);
  }
  throw const FormatException('Invalid devfreq GPU worker response');
}

@pragma('vm:entry-point')
void _devfreqGpuWorkerMain(List<SendPort> bootstrap) {
  final sampler = DevfreqGpuSampler();
  serveBackgroundWorker(bootstrap, (operation, _) {
    if (operation != _readDevfreqGpu) {
      throw UnsupportedError('Unknown devfreq GPU worker operation $operation');
    }
    final reading = sampler.read();
    if (reading == null) return null;
    return <Object?>[reading.usage, reading.temperatureC];
  });
}

final class const NvidiaGpuSample({
  required final int index,
  required final double usage,
  required final double? temperatureC,
});

const int _readNvidiaGpuSamples = 1;

List<NvidiaGpuSample>? _decodeNvidiaGpuSamples(Object? response) {
  if (response == null) return null;
  if (response is! List<Object?>) {
    throw const FormatException('Invalid NVIDIA worker response');
  }
  return <NvidiaGpuSample>[
    for (final row in response)
      if (row case [int index, double usage, double? temperatureC])
        NvidiaGpuSample(index: index, usage: usage, temperatureC: temperatureC)
      else
        throw const FormatException('Invalid NVIDIA GPU sample'),
  ];
}

@pragma('vm:entry-point')
void _nvidiaWorkerMain(List<SendPort> bootstrap) {
  final reader = _NativeNvmlReader();
  serveBackgroundWorker(bootstrap, (operation, _) {
    if (operation != _readNvidiaGpuSamples) {
      throw UnsupportedError('Unknown NVIDIA worker operation $operation');
    }
    return reader.read();
  });
}

/// NVML is deliberately confined to the NVIDIA worker isolate. No native
/// handles or FFI-backed objects cross the isolate boundary.
final class _NativeNvmlReader {
  bool _unavailable = false;
  ffi.DynamicLibrary? _library;
  List<ffi.Pointer<ffi.Void>> _devices = const <ffi.Pointer<ffi.Void>>[];
  late final int Function(ffi.Pointer<ffi.Void>, ffi.Pointer<_NvmlUtilization>)
  _getUtilization;
  int Function(ffi.Pointer<ffi.Void>, int, ffi.Pointer<ffi.Uint32>)?
  _getTemperature;

  List<Object?>? read() {
    if (_unavailable || (_library == null && !_initialize())) {
      return null;
    }
    if (_devices.isEmpty) return null;
    final utilization = pkg_ffi.calloc<_NvmlUtilization>();
    final temperature = pkg_ffi.calloc<ffi.Uint32>();
    try {
      final samples = <Object?>[];
      for (var index = 0; index < _devices.length; index += 1) {
        final device = _devices[index];
        if (_getUtilization(device, utilization) != 0) {
          continue;
        }
        double? temperatureC;
        final getTemperature = _getTemperature;
        if (getTemperature != null &&
            getTemperature(device, 0, temperature) == 0) {
          temperatureC = temperature.value.toDouble();
        }
        samples.add(<Object?>[
          index,
          (utilization.ref.gpu / 100.0).clamp(0.0, 1.0),
          temperatureC,
        ]);
      }
      return samples;
    } finally {
      pkg_ffi.calloc.free(utilization);
      pkg_ffi.calloc.free(temperature);
    }
  }

  bool _initialize() {
    try {
      final library = ffi.DynamicLibrary.open('libnvidia-ml.so.1');
      final init = library.lookupFunction<ffi.Int32 Function(), int Function()>(
        'nvmlInit_v2',
      );
      if (init() != 0) {
        _unavailable = true;
        return false;
      }
      final getCount = library
          .lookupFunction<
            ffi.Int32 Function(ffi.Pointer<ffi.Uint32>),
            int Function(ffi.Pointer<ffi.Uint32>)
          >('nvmlDeviceGetCount_v2');
      final getHandle = library
          .lookupFunction<
            ffi.Int32 Function(ffi.Uint32, ffi.Pointer<ffi.Pointer<ffi.Void>>),
            int Function(int, ffi.Pointer<ffi.Pointer<ffi.Void>>)
          >('nvmlDeviceGetHandleByIndex_v2');
      _getUtilization = library
          .lookupFunction<
            ffi.Int32 Function(
              ffi.Pointer<ffi.Void>,
              ffi.Pointer<_NvmlUtilization>,
            ),
            int Function(ffi.Pointer<ffi.Void>, ffi.Pointer<_NvmlUtilization>)
          >('nvmlDeviceGetUtilizationRates');
      try {
        _getTemperature = library
            .lookupFunction<
              ffi.Int32 Function(
                ffi.Pointer<ffi.Void>,
                ffi.Int32,
                ffi.Pointer<ffi.Uint32>,
              ),
              int Function(ffi.Pointer<ffi.Void>, int, ffi.Pointer<ffi.Uint32>)
            >('nvmlDeviceGetTemperature');
      } on Object {
        _getTemperature = null;
      }

      final count = pkg_ffi.calloc<ffi.Uint32>();
      final handle = pkg_ffi.calloc<ffi.Pointer<ffi.Void>>();
      try {
        if (getCount(count) != 0) {
          _unavailable = true;
          return false;
        }
        _devices = <ffi.Pointer<ffi.Void>>[
          for (var index = 0; index < count.value; index += 1)
            if (getHandle(index, handle) == 0) handle.value,
        ];
      } finally {
        pkg_ffi.calloc.free(count);
        pkg_ffi.calloc.free(handle);
      }
      _library = library;
      return true;
    } on Object {
      _unavailable = true;
      return false;
    }
  }
}

final class _NvmlUtilization extends ffi.Struct {
  @ffi.Uint32()
  external int gpu;

  @ffi.Uint32()
  external int memory;
}
