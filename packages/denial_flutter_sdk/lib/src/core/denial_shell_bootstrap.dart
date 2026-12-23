import 'dart:async' show unawaited;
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
import '../state/lock_frame.dart';
import 'encrypted_home.dart';

import 'package:denial_flutter_sdk/motion.dart';

import '../wallpaper/state/wallpaper_controller.dart';
import '../wallpaper/wallpaper.dart';

/// Initial touch-panel lag margin before enough touch move intervals are
/// observed. deniald stamps touch with the panel's own sample time, so at
/// frame start the newest sample is one panel interval plus its delivery old.
const int _initialTouchLagUs = 6000;

/// Fallback frame period when [ui.PlatformDispatcher.displays] has no valid
/// refresh rate (matches 120 Hz).
const int _fallbackFrameIntervalUs = 8333;

/// Adapts [GestureBinding.samplingOffset] to the active display's refresh
/// period and touch panel's real report interval.
///
/// Flutter's [SchedulerBinding.currentSystemFrameTimeStamp] is the frame's
/// presentation target (`frame_start + frame_interval`), not `frame_start`.
/// [GestureBinding.samplingOffset] is added to that presentation timestamp, so
/// it must subtract one display frame interval plus the touch panel's median
/// (p50) interval and delivery headroom; otherwise `sampleTime` lands in the
/// future past all arrived touch samples and resampling breaks down into raw
/// 1/2/3-sample aliasing steps.
@visibleForTesting
class AdaptiveTouchSamplingOffset {
  AdaptiveTouchSamplingOffset({
    required this.onOffsetChanged,
    int Function()? frameIntervalUsProvider,
  }) : _frameIntervalUsProvider =
           frameIntervalUsProvider ?? displayFrameIntervalUs {
    _lastFrameIntervalUs = _frameIntervalUsProvider();
    _appliedUs = -(_lastFrameIntervalUs + _initialTouchLagUs);
  }

  static const int _windowCapacity = 48;
  static const int _minSamples = 16;
  static const int _updateStride = 16;
  static const int _minIntervalUs = 1000;
  static const int _maxIntervalUs = 15000;
  static const int _deliveryHeadroomUs = 600;
  static const int _minTouchLagUs = 4000;
  static const int _maxTouchLagUs = 9000;
  static const int _hysteresisUs = 500;

  static int displayFrameIntervalUs() {
    var bestHz = 0.0;
    for (final display in ui.PlatformDispatcher.instance.displays) {
      final hz = display.refreshRate;
      if (hz.isFinite && hz >= 30.0 && hz <= 480.0 && hz > bestHz) {
        bestHz = hz;
      }
    }
    if (bestHz > 0.0) {
      return (1000000.0 / bestHz).round();
    }
    return _fallbackFrameIntervalUs;
  }

  final void Function(Duration offset) onOffsetChanged;
  final int Function() _frameIntervalUsProvider;
  final Map<int, int> _lastTimestampUs = <int, int>{};
  final List<int> _intervalsUs = List<int>.filled(_windowCapacity, 0);
  final List<int> _scratch = <int>[];
  int _writeIndex = 0;
  int _sampleCount = 0;
  int _samplesSinceUpdate = 0;
  int _lastFrameIntervalUs = 0;
  int _appliedUs = 0;

  Duration get currentOffset => Duration(microseconds: _appliedUs);

  void observePacket(ui.PointerDataPacket packet) {
    final frameIntervalUs = _frameIntervalUsProvider();
    if (frameIntervalUs != _lastFrameIntervalUs) {
      _recompute(frameIntervalUs);
    }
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
          _recompute(_frameIntervalUsProvider());
        }
      case ui.PointerChange.up:
      case ui.PointerChange.cancel:
      case ui.PointerChange.remove:
        _lastTimestampUs.remove(device);
      default:
        break;
    }
  }

  void _recompute(int frameIntervalUs) {
    _lastFrameIntervalUs = frameIntervalUs;
    final int touchLagUs;
    if (_sampleCount >= _minSamples) {
      _scratch
        ..clear()
        ..addAll(_intervalsUs.getRange(0, _sampleCount))
        ..sort();
      final p50 = _scratch[_scratch.length ~/ 2];
      touchLagUs = (p50 + _deliveryHeadroomUs).clamp(
        _minTouchLagUs,
        _maxTouchLagUs,
      );
    } else {
      touchLagUs = _initialTouchLagUs;
    }
    final targetUs = -(frameIntervalUs + touchLagUs);
    if ((targetUs - _appliedUs).abs() >= _hysteresisUs) {
      _appliedUs = targetUs;
      onOffsetChanged(Duration(microseconds: targetUs));
    }
  }

  static void install() {
    final tracker = AdaptiveTouchSamplingOffset(
      onOffsetChanged: (offset) =>
          GestureBinding.instance.samplingOffset = offset,
    );
    GestureBinding.instance.samplingOffset = tracker.currentOffset;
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
  final home = _HomeContent();
  Future<void> readHome() async {
    home.wallpaper =
        await wallpaperStore.read() ?? WallpaperAssignment.initial();
    home.applications =
        localApplications?.call(environment) ??
        const <LocalFlutterApplication>[];
  }

  // The shell has no WidgetsApp, which is what normally brings these: word
  // moves and deletes, select all, copy and paste in every field. deniald
  // types a key into the focused field only when no shortcut took it.
  final root = DefaultTextEditingShortcuts(child: shell);
  // A locked encrypted home shows only the shell's unlock view; the shell
  // starts once the PIN has unlocked the home it reads.
  final unlockView = EncryptedHome.lockedView;
  if (unlockView == null) {
    await readHome();
  }
  // One scope for the whole process, the unlock view's and then the shell's:
  // providers such as authentication own process-wide platform channels, and
  // a second scope's providers would lose theirs when the first one goes.
  runApp(
    ProviderScope(
      overrides: [
        startupEnvironmentProvider.overrideWithValue(environment),
        wallpaperStoreProvider.overrideWithValue(wallpaperStore),
        initialWallpaperAssignmentProvider.overrideWith(
          (ref) => home.wallpaper,
        ),
        localFlutterApplicationsProvider.overrideWith(
          (ref) => home.applications,
        ),
      ],
      child: unlockView == null
          ? root
          : _EncryptedHomeGate(
              unlockView: unlockView,
              readHome: readHome,
              shell: root,
            ),
    ),
  );
}

/// What the shell reads from the home before its first frame. Its providers
/// are read only once the shell is built, after [readHome] filled this.
final class _HomeContent {
  WallpaperAssignment? wallpaper;
  List<LocalFlutterApplication> applications =
      const <LocalFlutterApplication>[];
}

/// Shows the unlock view until the PIN unlocked the home, then reads the
/// home and shows the shell in the same scope.
class _EncryptedHomeGate extends ConsumerStatefulWidget {
  const _EncryptedHomeGate({
    required this.unlockView,
    required this.readHome,
    required this.shell,
  });

  final EncryptedHomeUnlockView unlockView;
  final Future<void> Function() readHome;
  final Widget shell;

  @override
  ConsumerState<_EncryptedHomeGate> createState() => _EncryptedHomeGateState();
}

class _EncryptedHomeGateState extends ConsumerState<_EncryptedHomeGate> {
  bool _unlocked = false;
  bool _reading = false;

  Future<void> _unlock() async {
    if (_reading) return;
    _reading = true;
    await widget.readHome();
    if (mounted) setState(() => _unlocked = true);
  }

  /// deniald keeps the screen off after a wake until the locked picture is
  /// laid out. The shell's secure stage answers that; here it is not built yet.
  void _answerLockFrame(int token) {
    if (token == 0) return;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted && !_unlocked) {
        unawaited(ref.read(lockFrameRequestProvider.notifier).laidOut(token));
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    if (_unlocked) return widget.shell;
    _answerLockFrame(ref.watch(lockFrameRequestProvider));
    return widget.unlockView(() => unawaited(_unlock()));
  }
}
