import 'package:material_ui/material_ui.dart' show Icons;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/tokens.dart';
import 'package:denial_flutter_sdk/motion.dart';

import '../state/over_lock_window.dart';

const double _markOuterRadius = 46.25;
const double _markStroke = 8.0;
const double _scanningScale = 1.35;
const double _lockIconSize = 26.0;

/// How far [FingerprintMark] reaches from its center, scanning included.
double fingerprintMarkReach(Rect? sensor) =>
    sensor != null ? _markOuterRadius * _scanningScale : _lockIconSize / 2;

/// Where [FingerprintMark] draws its mark in a layout of [size]. Sensor
/// fractions follow the output's current rotation, so an under-display ring
/// stays on the sensor when the screen turns; without an under-display sensor
/// the lock icon sits near the bottom edge.
Offset fingerprintMarkCenter(Rect? sensor, Size size) => sensor != null
    ? Offset(sensor.center.dx * size.width, sensor.center.dy * size.height)
    : Offset(size.width / 2, size.height * 0.88);

/// Whether the mark shows: the reader listens for someone, and no window is in
/// front of the lock screen.
final _markShownProvider = Provider<bool>(
  (ref) =>
      ref.watch(
        authenticationProvider.select(
          (state) => state.fingerprintReader && state.fingerprintWanted,
        ),
      ) &&
      !ref.watch(lockFrontWindowProvider.select((window) => window != null)),
);

/// Marks the fingerprint reader whenever it listens for someone: the lock
/// screen, the ambient display or an application that asked for a fingerprint.
/// A window shown over the lock screen, a call's or the camera's, hides it.
/// On an under-display sensor a ring sits on the sensor, turning red while the
/// reader is not listening and scaling up while a scan is in progress. For
/// external sensors a static lock icon sits near the bottom edge instead.
class FingerprintMark extends ConsumerStatefulWidget {
  const FingerprintMark({super.key});

  @override
  ConsumerState<FingerprintMark> createState() => _FingerprintMarkState();
}

class _FingerprintMarkState extends ConsumerState<FingerprintMark>
    with TickerProviderStateMixin {
  late final AnimationController _present = MotionController(
    vsync: this,
    duration: Motion.scaled(const Duration(milliseconds: 180)),
  );

  /// 1 white, 0 red: it turns red at once and back to white gently.
  late final AnimationController _ready = MotionController(
    vsync: this,
    duration: Motion.scaled(const Duration(milliseconds: 260)),
    reverseDuration: Motion.scaled(const Duration(milliseconds: 90)),
  );

  late final AnimationController _scanning = MotionController(
    vsync: this,
    duration: Motion.scaled(const Duration(milliseconds: 180)),
    reverseDuration: Motion.scaled(const Duration(milliseconds: 220)),
  );

  late final Listenable _repaint = Listenable.merge([
    _present,
    _ready,
    _scanning,
  ]);

  @override
  void initState() {
    super.initState();
    final authentication = ref.read(authenticationProvider);
    _present.value = ref.read(_markShownProvider) ? 1.0 : 0.0;
    _ready.value = authentication.fingerprintAvailable ? 1.0 : 0.0;
    _scanning.value = authentication.fingerprintScanning ? 1.0 : 0.0;
  }

  void _animate(AnimationController controller, bool on) {
    if (MediaQuery.disableAnimationsOf(context)) {
      controller.value = on ? 1.0 : 0.0;
    } else if (on) {
      controller.forward();
    } else {
      controller.reverse();
    }
  }

  @override
  void dispose() {
    _present.dispose();
    _ready.dispose();
    _scanning.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    ref.listen<bool>(
      _markShownProvider,
      (_, shown) => _animate(_present, shown),
    );
    ref.listen<AuthenticationState>(authenticationProvider, (previous, next) {
      if (next.fingerprintSensor == null ||
          previous?.fingerprintSensor == null) {
        _ready.value = next.fingerprintAvailable ? 1.0 : 0.0;
        _scanning.value = next.fingerprintScanning ? 1.0 : 0.0;
      } else {
        if (previous?.fingerprintAvailable != next.fingerprintAvailable) {
          _animate(_ready, next.fingerprintAvailable);
        }
        if (previous?.fingerprintScanning != next.fingerprintScanning) {
          _animate(_scanning, next.fingerprintScanning);
        }
      }
    });
    final sensor = ref.watch(
      authenticationProvider.select((state) => state.fingerprintSensor),
    );
    if (sensor == null) {
      return IgnorePointer(
        child: LayoutBuilder(
          builder: (context, constraints) {
            final center = fingerprintMarkCenter(null, constraints.biggest);
            return Stack(
              children: [
                Positioned(
                  left: center.dx - _lockIconSize / 2,
                  top: center.dy - _lockIconSize / 2,
                  width: _lockIconSize,
                  height: _lockIconSize,
                  child: FadeTransition(
                    opacity: _present,
                    child: RepaintBoundary(
                      child: Icon(
                        Icons.lock_rounded,
                        size: _lockIconSize,
                        color: ShellMediaColors.lightForeground.withValues(
                          alpha: 0.92,
                        ),
                      ),
                    ),
                  ),
                ),
              ],
            );
          },
        ),
      );
    }
    return IgnorePointer(
      child: RepaintBoundary(
        child: CustomPaint(
          painter: _FingerprintMarkPainter(
            repaint: _repaint,
            present: _present,
            ready: _ready,
            scanning: _scanning,
            sensor: sensor,
          ),
        ),
      ),
    );
  }
}

class _FingerprintMarkPainter extends CustomPainter {
  const _FingerprintMarkPainter({
    required super.repaint,
    required this.present,
    required this.ready,
    required this.scanning,
    required this.sensor,
  });

  final Animation<double> present;
  final Animation<double> ready;
  final Animation<double> scanning;

  /// Fractions of the output in its current orientation.
  final Rect sensor;

  @override
  void paint(Canvas canvas, Size size) {
    final alpha = present.value;
    if (alpha <= 0.0) {
      return;
    }
    final center = fingerprintMarkCenter(sensor, size);
    final ink = Color.lerp(
      ShellTelemetryColors.danger,
      ShellMediaColors.lightForeground,
      ready.value,
    )!;
    final outerRadius =
        _markOuterRadius * (1.0 + (_scanningScale - 1.0) * scanning.value);
    canvas.drawCircle(
      center,
      outerRadius - _markStroke / 2,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = _markStroke
        ..color = ink.withValues(alpha: 0.55 * alpha),
    );
  }

  @override
  bool shouldRepaint(covariant _FingerprintMarkPainter oldDelegate) =>
      oldDelegate.present != present ||
      oldDelegate.ready != ready ||
      oldDelegate.scanning != scanning ||
      oldDelegate.sensor != sensor;
}
