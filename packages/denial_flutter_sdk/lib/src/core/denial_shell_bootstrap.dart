import 'dart:typed_data' show ByteData;
import 'dart:ui' as ui;

import 'package:flutter/gestures.dart' show GestureBinding;
import 'package:flutter/scheduler.dart' show SchedulerBinding;
import 'package:flutter/services.dart' show ServicesBinding;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../config/startup_environment.dart';
import '../desktop/desktop_window_render_telemetry.dart';
import '../launcher/runtime_paths.dart';
import '../local_apps/local_flutter_application.dart';

import 'package:denial_flutter_sdk/motion.dart';

import '../wallpaper/state/wallpaper_controller.dart';
import '../wallpaper/wallpaper.dart';

/// Initial resampling offset before enough touch move intervals are observed.
/// deniald stamps touch with the panel's own sample time, so the newest sample
/// is one panel interval plus its delivery old when a frame starts.
const Duration _initialTouchSamplingOffset = Duration(microseconds: -6000);

/// Adapts [GestureBinding.samplingOffset] to the active touch panel's real
/// report interval.
///
/// A fixed -6 ms offset drops below one interval on 120-131 Hz panels (causing
/// uneven stale-sample steps) while adding unneeded lag on 240-360 Hz panels.
/// Observing raw [ui.PointerData] timestamps before resampling lets the offset
/// track the panel's median (p50) interval plus delivery headroom without
/// inflating on occasional double-intervals or finger-stationary pauses.
@visibleForTesting
class AdaptiveTouchSamplingOffset {
  AdaptiveTouchSamplingOffset({
    required this.onOffsetChanged,
    Duration initialOffset = _initialTouchSamplingOffset,
  }) : _appliedUs = initialOffset.inMicroseconds;

  static const int _windowCapacity = 48;
  static const int _minSamples = 16;
  static const int _updateStride = 16;
  static const int _minIntervalUs = 1000;
  static const int _maxIntervalUs = 15000;
  static const int _deliveryHeadroomUs = 600;
  static const int _minOffsetUs = -9000;
  static const int _maxOffsetUs = -4000;
  static const int _hysteresisUs = 500;

  final void Function(Duration offset) onOffsetChanged;
  final Map<int, int> _lastTimestampUs = <int, int>{};
  final List<int> _intervalsUs = List<int>.filled(_windowCapacity, 0);
  final List<int> _scratch = <int>[];
  int _writeIndex = 0;
  int _sampleCount = 0;
  int _samplesSinceUpdate = 0;
  int _appliedUs;

  Duration get currentOffset => Duration(microseconds: _appliedUs);

  void observePacket(ui.PointerDataPacket packet) {
    for (final data in packet.data) {
      if (data.kind != ui.PointerDeviceKind.touch) continue;
      observeSample(
        device: data.device,
        change: data.change,
        timestampUs: data.timeStamp.inMicroseconds,
      );
    }
  }

  void observeSample({
    required int device,
    required ui.PointerChange change,
    required int timestampUs,
  }) {
    switch (change) {
      case ui.PointerChange.down:
        _lastTimestampUs[device] = timestampUs;
      case ui.PointerChange.move:
        final previous = _lastTimestampUs[device];
        _lastTimestampUs[device] = timestampUs;
        if (previous == null) return;
        final delta = timestampUs - previous;
        if (delta < _minIntervalUs || delta > _maxIntervalUs) return;
        _intervalsUs[_writeIndex] = delta;
        _writeIndex = (_writeIndex + 1) % _windowCapacity;
        if (_sampleCount < _windowCapacity) _sampleCount++;
        _samplesSinceUpdate++;
        if (_sampleCount >= _minSamples &&
            _samplesSinceUpdate >= _updateStride) {
          _samplesSinceUpdate = 0;
          _recompute();
        }
      case ui.PointerChange.up:
      case ui.PointerChange.cancel:
      case ui.PointerChange.remove:
        _lastTimestampUs.remove(device);
      default:
        break;
    }
  }

  void _recompute() {
    _scratch
      ..clear()
      ..addAll(_intervalsUs.getRange(0, _sampleCount))
      ..sort();
    final p50 = _scratch[_scratch.length ~/ 2];
    final targetUs = (-(p50 + _deliveryHeadroomUs)).clamp(
      _minOffsetUs,
      _maxOffsetUs,
    );
    if ((targetUs - _appliedUs).abs() >= _hysteresisUs) {
      _appliedUs = targetUs;
      onOffsetChanged(Duration(microseconds: targetUs));
    }
  }

  static void install() {
    GestureBinding.instance.samplingOffset = _initialTouchSamplingOffset;
    final tracker = AdaptiveTouchSamplingOffset(
      onOffsetChanged: (offset) =>
          GestureBinding.instance.samplingOffset = offset,
    );
    final dispatcher = ui.PlatformDispatcher.instance;
    final next = dispatcher.onPointerDataPacket;
    dispatcher.onPointerDataPacket = (ui.PointerDataPacket packet) {
      tracker.observePacket(packet);
      next?.call(packet);
    };
  }
}

/// Tells deniald while the shell animates, so a platform that lets Denial
/// raise its GPU clock holds it for motion that no input drives, such as an
/// arriving banner. An animation is a ticker that has scheduled the next
/// frame; a one-off frame callback is not, so two consecutive frames are
/// required. Only changes are sent, never one message per frame.
abstract final class _AnimationActivity {
  static const String _channel = 'denial/animation';
  static final ByteData _started = ByteData(1)..setUint8(0, 1);
  static final ByteData _stopped = ByteData(1);
  static int _frames = 0;
  static bool _reported = false;

  static void install() =>
      SchedulerBinding.instance.addPersistentFrameCallback(_frame);

  static void _frame(Duration _) {
    if (SchedulerBinding.instance.transientCallbackCount == 0) {
      _frames = 0;
      if (_reported) _report(false);
      return;
    }
    if (++_frames >= 2 && !_reported) _report(true);
  }

  static void _report(bool animating) {
    _reported = animating;
    ServicesBinding.instance.defaultBinaryMessenger.send(
      _channel,
      animating ? _started : _stopped,
    );
  }
}

typedef DenialLocalApplicationsBuilder = List<LocalFlutterApplication> Function(
  StartupEnvironment environment,
);

/// Starts a Denial shell with the complete required process configuration.
///
/// The generated entry point passes its selected ShellApplication's root here.
/// Startup environment capture, Flutter binding setup, diagnostics, Riverpod
/// ownership, and local application registration are independent of stock UI.
Future<void> runDenialShell({
  required Widget shell,
  DenialLocalApplicationsBuilder? localApplications,
}) async {
  final environment = StartupEnvironment.capture();
  WidgetsFlutterBinding.ensureInitialized();
  AdaptiveTouchSamplingOffset.install();
  _AnimationActivity.install();
  MotionTelemetry.install(enabled: environment.flag('DENIAL_DART_FRAME_TRACE'));
  DesktopWindowRenderTelemetry.install(
    enabled: environment.flag('DENIAL_RENDER_AUDIT'),
  );
  final wallpaperStore = WallpaperStore(
    RuntimePaths(environment: environment.values),
  );
  final initialWallpaper =
      await wallpaperStore.read() ?? WallpaperAssignment.initial();
  runApp(
    ProviderScope(
      overrides: [
        startupEnvironmentProvider.overrideWithValue(environment),
        wallpaperStoreProvider.overrideWithValue(wallpaperStore),
        initialWallpaperAssignmentProvider.overrideWithValue(initialWallpaper),
        localFlutterApplicationsProvider.overrideWithValue(
          localApplications?.call(environment) ??
              const <LocalFlutterApplication>[],
        ),
      ],
      // The shell has no WidgetsApp, which is what normally brings these:
      // word moves and deletes, select all, copy and paste in every field.
      // deniald types a key into the focused field only when no shortcut
      // took it.
      child: DefaultTextEditingShortcuts(child: shell),
    ),
  );
}
