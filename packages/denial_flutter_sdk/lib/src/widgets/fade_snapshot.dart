import 'dart:async';
import 'dart:ui' as ui;

import 'package:flutter/rendering.dart';
import 'package:flutter/scheduler.dart';
import 'package:flutter/widgets.dart';

/// Fades [child] through a cached snapshot of it.
///
/// Opacity over content with overlapping draws (such as shadowed text) cannot
/// be pushed down to individual draws, so a plain fade would rasterize the
/// subtree into an offscreen layer on every frame. Instead, this pre-captures
/// [child] asynchronously while idle at full opacity and keeps that image warm
/// across fades, so starting a transition draws a single pre-uploaded image
/// with zero synchronous rasterization stall on the animation's first frames.
///
/// At 1 the child paints live; at 0 nothing paints while the cached image is
/// retained for the next fade. If a fade starts before an idle capture is
/// available, it falls back to a live opacity layer rather than blocking the
/// frame on synchronous snapshotting.
class FadeSnapshot extends StatelessWidget {
  const FadeSnapshot({super.key, required this.opacity, required this.child});

  final Animation<double> opacity;
  final Widget child;

  @override
  Widget build(BuildContext context) {
    return _FadeSnapshotHost(
      opacity: opacity,
      devicePixelRatio: MediaQuery.maybeDevicePixelRatioOf(context) ?? 1.0,
      child: _ObservedRepaintBoundary(child: child),
    );
  }
}

class _FadeSnapshotHost extends SingleChildRenderObjectWidget {
  const _FadeSnapshotHost({
    required this.opacity,
    required this.devicePixelRatio,
    required super.child,
  });

  final Animation<double> opacity;
  final double devicePixelRatio;

  @override
  RenderObject createRenderObject(BuildContext context) =>
      _RenderFadeSnapshot(opacity, devicePixelRatio);

  @override
  void updateRenderObject(
    BuildContext context,
    covariant _RenderFadeSnapshot renderObject,
  ) {
    renderObject
      ..opacity = opacity
      ..devicePixelRatio = devicePixelRatio;
  }
}

class _RenderFadeSnapshot extends RenderProxyBox {
  _RenderFadeSnapshot(this._opacity, this._devicePixelRatio);

  static const Duration _settleDelay = Duration(milliseconds: 120);

  // Serialize offscreen boundary.toImage() captures across all FadeSnapshot
  // instances so boot/lock-screen mounts never allocate multiple transient
  // MSAA render targets simultaneously on memory-constrained mobile GPUs.
  static Future<void> _captureChain = Future<void>.value();

  Animation<double> _opacity;
  double _devicePixelRatio;
  RenderRepaintBoundary? _boundary;
  Timer? _timer;
  ui.Image? _snapshot;
  Size? _snapshotSize;
  double? _snapshotDpr;
  double? _paintedOpacity;
  int _repaintsSinceCapture = 0;
  int _generation = 0;
  bool _capturing = false;
  bool _pendingCapture = false;
  bool _urgentScheduled = false;
  bool _disposed = false;
  final LayerHandle<OpacityLayer> _opacityLayer = LayerHandle<OpacityLayer>();
  final Paint _paint = Paint()..filterQuality = FilterQuality.low;

  set opacity(Animation<double> value) {
    if (identical(value, _opacity)) return;
    if (attached) {
      _opacity.removeListener(_onOpacityChanged);
      value.addListener(_onOpacityChanged);
    }
    _opacity = value;
    _onOpacityChanged();
  }

  set devicePixelRatio(double value) {
    if (value == _devicePixelRatio) return;
    _devicePixelRatio = value;
    _generation++;
    _setSnapshot(null);
    markNeedsPaint();
    if (attached && _opacity.value >= 1.0) _scheduleCapture();
  }

  @override
  bool get isRepaintBoundary => true;

  @override
  void attach(PipelineOwner owner) {
    super.attach(owner);
    _opacity.addListener(_onOpacityChanged);
  }

  @override
  void detach() {
    _opacity.removeListener(_onOpacityChanged);
    _timer?.cancel();
    _timer = null;
    super.detach();
  }

  @override
  void dispose() {
    _disposed = true;
    _timer?.cancel();
    _timer = null;
    _snapshot?.dispose();
    _snapshot = null;
    _boundary = null;
    _opacityLayer.layer = null;
    super.dispose();
  }

  void _onOpacityChanged() {
    final value = _opacity.value;
    if (value.clamp(0.0, 1.0).toDouble() != _paintedOpacity) {
      markNeedsPaint();
    }
    if (!attached) return;
    if (value > 0.0 && value < 1.0) {
      _timer?.cancel();
      _timer = null;
      // If a fade starts without a pre-captured snapshot (e.g. a newly mounted
      // folder or a just-swiped home page), capture once after the first
      // painted frame so the rest of the fade avoids repeated live opacity
      // slice fallbacks.
      _maybeScheduleUrgentCapture();
    } else if (value >= 1.0 &&
        (_snapshot == null || _repaintsSinceCapture > 0)) {
      _scheduleCapture();
    }
  }

  void onBoundaryPainted(RenderRepaintBoundary boundary) {
    _boundary = boundary;
    _generation++;
    // A single repaint (such as hiding a launching icon on Frame 1 or a clock
    // minute tick) keeps the cached image usable for an immediate fade;
    // sustained repaints (such as swiping home pages) or a resize invalidate
    // it at once so stale content can never flash.
    if (_snapshot != null &&
        (_snapshotSize != boundary.size || ++_repaintsSinceCapture >= 2)) {
      _setSnapshot(null);
    }
    final value = _opacity.value;
    if (value >= 1.0) {
      _scheduleCapture();
    } else if (value > 0.0) {
      _maybeScheduleUrgentCapture();
    }
  }

  void _scheduleCapture() {
    if (_disposed || !attached) return;
    _timer?.cancel();
    _timer = Timer(_settleDelay, _capture);
  }

  void _maybeScheduleUrgentCapture() {
    if (_disposed ||
        !attached ||
        _snapshot != null ||
        _capturing ||
        _urgentScheduled) {
      return;
    }
    _urgentScheduled = true;
    SchedulerBinding.instance.addPostFrameCallback((_) {
      _urgentScheduled = false;
      if (_disposed || !attached) return;
      final value = _opacity.value;
      if (value > 0.0 && value < 1.0 && _snapshot == null) {
        _capture(urgent: true);
      }
    });
  }

  RenderRepaintBoundary? _readyBoundary(bool urgent) {
    if (_disposed || !attached) return null;
    if (!urgent) {
      if (_opacity.value < 1.0) return null;
      // Wait until all shell animations have settled so idle pre-capture never
      // competes with animated frames on the GPU.
      if (SchedulerBinding.instance.transientCallbackCount > 0) {
        if (_capturing) {
          _pendingCapture = true;
        } else {
          _scheduleCapture();
        }
        return null;
      }
    } else if (_opacity.value <= 0.0) {
      return null;
    }
    final boundary = _boundary;
    if (boundary == null ||
        !boundary.attached ||
        !boundary.hasSize ||
        boundary.size.isEmpty ||
        boundary.debugNeedsPaint) {
      return null;
    }
    return boundary;
  }

  Future<void> _capture({bool urgent = false}) async {
    if (!urgent) _timer = null;
    if (_readyBoundary(urgent) == null) return;
    if (_capturing) {
      if (!urgent) _pendingCapture = true;
      return;
    }
    _capturing = true;
    final previous = _captureChain;
    final done = Completer<void>();
    _captureChain = done.future;
    try {
      await previous;
      final boundary = _readyBoundary(urgent);
      if (boundary == null) return;
      final generation = _generation;
      final size = boundary.size;
      final dpr = _devicePixelRatio;
      final image = await boundary.toImage(pixelRatio: dpr);
      if (_disposed || !attached || generation != _generation) {
        image.dispose();
        return;
      }
      _setSnapshot(image, size, dpr);
    } catch (_) {
      // Leave the live opacity fallback active if capture fails.
    } finally {
      done.complete();
      _capturing = false;
      if (_pendingCapture && !_disposed && attached) {
        _pendingCapture = false;
        if (_opacity.value >= 1.0) _scheduleCapture();
      }
    }
  }

  void _setSnapshot(ui.Image? next, [Size? size, double? dpr]) {
    final previous = _snapshot;
    if (identical(previous, next)) return;
    _snapshot = next;
    _snapshotSize = size;
    _snapshotDpr = dpr;
    _repaintsSinceCapture = 0;
    if (previous != null) {
      SchedulerBinding.instance.addPostFrameCallback((_) => previous.dispose());
    }
    if (next != null) {
      final value = _opacity.value;
      if (value > 0.0 && value < 1.0) markNeedsPaint();
    }
  }

  @override
  void paint(PaintingContext context, Offset offset) {
    final value = _paintedOpacity = _opacity.value.clamp(0.0, 1.0).toDouble();
    if (value <= 0.0) {
      _opacityLayer.layer = null;
      return;
    }
    if (value >= 1.0) {
      _opacityLayer.layer = null;
      if (child != null) {
        context.paintChild(child!, offset);
      }
      return;
    }
    final image = _snapshot;
    if (image != null &&
        _snapshotSize == size &&
        _snapshotDpr == _devicePixelRatio) {
      _opacityLayer.layer = null;
      context.canvas.drawImageRect(
        image,
        Rect.fromLTWH(0, 0, image.width.toDouble(), image.height.toDouble()),
        offset & size,
        _paint..color = Color.fromRGBO(0, 0, 0, value),
      );
      return;
    }
    if (child != null) {
      _opacityLayer.layer = context.pushOpacity(
        offset,
        (value * 255).round(),
        (context, offset) => context.paintChild(child!, offset),
        oldLayer: _opacityLayer.layer,
      );
    }
  }
}

class _ObservedRepaintBoundary extends SingleChildRenderObjectWidget {
  const _ObservedRepaintBoundary({required super.child});

  @override
  RenderObject createRenderObject(BuildContext context) =>
      _RenderObservedRepaintBoundary();
}

class _RenderObservedRepaintBoundary extends RenderRepaintBoundary {
  @override
  void paint(PaintingContext context, Offset offset) {
    super.paint(context, offset);
    final host = parent;
    if (host is _RenderFadeSnapshot) {
      host.onBoundaryPainted(this);
    }
  }
}
