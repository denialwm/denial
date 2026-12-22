import 'dart:math' as math;

import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'desktop_snap_zones.dart';
import 'desktop_workspace.dart';

/// Base visual margin inside a resolved snap rectangle at shell scale 1.0 so
/// the highlight reads clearly against screen and panel edges.
const double _snapPreviewInset = 6.0;

/// Starting scale factor as a snap preview blooms in from rest.
const double _snapPreviewEnterScale = 0.96;

/// Animated destination highlight drawn beneath the actively dragged window
/// while it hovers a per-monitor snap zone in stacking layout.
///
/// Painted directly on a single [CustomPaint] with faded fill and border colors
/// (avoiding offscreen [Opacity] or backdrop blur layers while resizing) and
/// collapses to [SizedBox.shrink] when idle.
class DesktopSnapZoneOverlay extends ConsumerStatefulWidget {
  const DesktopSnapZoneOverlay({super.key});

  @override
  ConsumerState<DesktopSnapZoneOverlay> createState() =>
      _DesktopSnapZoneOverlayState();
}

class _DesktopSnapZoneOverlayState extends ConsumerState<DesktopSnapZoneOverlay>
    with TickerProviderStateMixin {
  late final MotionController _visibility;
  late final MotionController _morph;
  late final Listenable _repaint;

  DesktopSnapPreviewState? _lastPreview;
  bool _lastReduceMotion = false;
  Rect? _fromRect;
  Rect? _toRect;
  double _shellScale = 1.0;
  bool _entering = false;

  @override
  void initState() {
    super.initState();
    _visibility = MotionController(
      vsync: this,
      duration: Motion.layoutTileReflow,
      reverseDuration: Motion.tile,
    )..addStatusListener(_handleVisibilityStatus);
    _morph = MotionController(
      vsync: this,
      value: 1.0,
      duration: Motion.layoutTileReflow,
    );
    _repaint = Listenable.merge(<Listenable>[_visibility, _morph]);
  }

  @override
  void dispose() {
    _visibility.removeStatusListener(_handleVisibilityStatus);
    _visibility.dispose();
    _morph.dispose();
    super.dispose();
  }

  void _handleVisibilityStatus(AnimationStatus status) {
    if (status == AnimationStatus.dismissed &&
        _lastPreview == null &&
        mounted) {
      setState(() {
        _fromRect = null;
        _toRect = null;
        _entering = false;
      });
    }
  }

  Rect? _currentRect() {
    final to = _toRect;
    if (to == null) {
      return null;
    }
    final from = _fromRect;
    if (from == null || _morph.isCompleted) {
      return to;
    }
    final t = Motion.md3EmphasizedDecelerate.transform(_morph.value);
    return Rect.lerp(from, to, t);
  }

  Rect _insetPreviewRect(Rect frame, double scale) {
    final inset = math.min(
      _snapPreviewInset * scale,
      math.min(frame.width, frame.height) * 0.2,
    );
    return inset > 0.0 ? frame.deflate(inset) : frame;
  }

  void _syncPreview(
    DesktopSnapPreviewState? next, {
    required bool reduceMotion,
  }) {
    if (next == null) {
      if (_toRect == null) {
        return;
      }
      _entering = false;
      if (reduceMotion) {
        _visibility.stop();
        _morph.stop();
        _visibility.value = 0.0;
        _morph.value = 1.0;
        _fromRect = null;
        _toRect = null;
      } else if (_visibility.status != AnimationStatus.reverse &&
          _visibility.status != AnimationStatus.dismissed) {
        _visibility.animateBack(
          0.0,
          duration: Motion.tile,
          curve: Motion.standard,
        );
      }
      return;
    }

    final scale = next.monitorId != null
        ? DesktopMetrics.shellScaleOf(next.monitorId!)
        : 1.0;
    final targetRect = _insetPreviewRect(next.frame, scale);
    final wasVisible = _visibility.value > 0.0 && _toRect != null;

    if (reduceMotion) {
      _visibility.stop();
      _morph.stop();
      _shellScale = scale;
      _fromRect = targetRect;
      _toRect = targetRect;
      _entering = false;
      _morph.value = 1.0;
      _visibility.value = 1.0;
      return;
    }

    _shellScale = scale;
    if (!wasVisible) {
      _fromRect = targetRect;
      _toRect = targetRect;
      _entering = true;
      _morph.stop();
      _morph.value = 1.0;
      _visibility.animateTo(
        1.0,
        duration: Motion.layoutTileReflow,
        curve: Motion.md3EmphasizedDecelerate,
      );
      return;
    }

    if (_toRect != targetRect) {
      _fromRect = _currentRect() ?? targetRect;
      _toRect = targetRect;
      _morph.forward(from: 0.0);
    }
    if (_visibility.value < 1.0 &&
        _visibility.status != AnimationStatus.forward) {
      _visibility.animateTo(1.0, duration: Motion.tile, curve: Motion.standard);
    }
  }

  @override
  Widget build(BuildContext context) {
    final preview = ref.watch(desktopSnapPreviewProvider);
    final reduceMotion = MediaQuery.disableAnimationsOf(context);
    if (preview != _lastPreview || reduceMotion != _lastReduceMotion) {
      _lastPreview = preview;
      _lastReduceMotion = reduceMotion;
      _syncPreview(preview, reduceMotion: reduceMotion);
    }

    if (_toRect == null || (_visibility.isDismissed && preview == null)) {
      return const IgnorePointer(child: SizedBox.shrink());
    }

    final theme = context.shellTheme;
    final colors = context.shellColors;
    return IgnorePointer(
      child: ExcludeSemantics(
        child: RepaintBoundary(
          child: CustomPaint(
            size: Size.infinite,
            painter: _DesktopSnapZonePainter(
              repaint: _repaint,
              rectForFrame: _currentRect,
              visibility: _visibility,
              entering: () => _entering,
              accent: theme.accent,
              surface: colors.surfaceContainer,
              windowRadius: theme.windowRadius,
              shellScale: () => _shellScale,
            ),
          ),
        ),
      ),
    );
  }
}

class _DesktopSnapZonePainter extends CustomPainter {
  _DesktopSnapZonePainter({
    required Listenable repaint,
    required this.rectForFrame,
    required this.visibility,
    required this.entering,
    required this.accent,
    required this.surface,
    required this.windowRadius,
    required this.shellScale,
  }) : super(repaint: repaint);

  final Rect? Function() rectForFrame;
  final Animation<double> visibility;
  final bool Function() entering;
  final Color accent;
  final Color surface;
  final double windowRadius;
  final double Function() shellScale;

  @override
  void paint(Canvas canvas, Size size) {
    final opacity = visibility.value.clamp(0.0, 1.0).toDouble();
    if (opacity <= 0.0) {
      return;
    }
    var rect = rectForFrame();
    if (rect == null || rect.isEmpty) {
      return;
    }
    if (entering() && opacity < 1.0) {
      final scale =
          _snapPreviewEnterScale + (1.0 - _snapPreviewEnterScale) * opacity;
      rect = Rect.fromCenter(
        center: rect.center,
        width: rect.width * scale,
        height: rect.height * scale,
      );
    }

    final scale = shellScale();
    final borderWidth = 2.0 * scale;
    final maxRadius = math.min(rect.width, rect.height) * 0.5;
    final radius = math.min(math.max(windowRadius, 0.0), maxRadius);
    final fillColor = Color.lerp(
      surface,
      accent,
      0.45,
    )!.withValues(alpha: 0.24 * opacity);
    final borderColor = accent.withValues(alpha: 0.72 * opacity);

    final outerRRect = RRect.fromRectAndRadius(rect, Radius.circular(radius));
    canvas.drawRRect(outerRRect, Paint()..color = fillColor);

    final halfStroke = borderWidth * 0.5;
    final strokeRect = rect.deflate(halfStroke);
    if (!strokeRect.isEmpty) {
      final strokeRadius = math.max(0.0, radius - halfStroke);
      canvas.drawRRect(
        RRect.fromRectAndRadius(strokeRect, Radius.circular(strokeRadius)),
        Paint()
          ..color = borderColor
          ..style = PaintingStyle.stroke
          ..strokeWidth = borderWidth,
      );
    }
  }

  @override
  bool shouldRepaint(covariant _DesktopSnapZonePainter oldDelegate) =>
      oldDelegate.accent != accent ||
      oldDelegate.surface != surface ||
      oldDelegate.windowRadius != windowRadius;
}
