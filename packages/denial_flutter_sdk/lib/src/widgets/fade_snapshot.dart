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
class FadeSnapshot extends StatefulWidget {
  const FadeSnapshot({super.key, required this.opacity, required this.child});

  final Animation<double> opacity;
  final Widget child;

  @override
  State<FadeSnapshot> createState() => _FadeSnapshotState();
}

class _FadeSnapshotState extends State<FadeSnapshot> {
  static const Duration _settleDelay = Duration(milliseconds: 120);

  // Serialize offscreen boundary.toImage() captures across all FadeSnapshot
  // instances so boot/lock-screen mounts never allocate multiple transient
  // MSAA render targets simultaneously on memory-constrained mobile GPUs.
  static Future<void> _captureChain = Future<void>.value();

  RenderRepaintBoundary? _boundary;
  _RenderFadeSnapshot? _host;
  Timer? _timer;
  ui.Image? _snapshot;
  Size? _snapshotSize;
  double? _snapshotDpr;
  bool _snapshotValid = false;
  int _repaintsSinceCapture = 0;
  int _generation = 0;
  bool _capturing = false;
  bool _pendingCapture = false;
  bool _urgentScheduled = false;
  bool _disposed = false;
  double _devicePixelRatio = 1.0;

  @override
  void initState() {
    super.initState();
    widget.opacity.addListener(_onOpacityChanged);
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final dpr = MediaQuery.maybeDevicePixelRatioOf(context) ?? 1.0;
    if (dpr != _devicePixelRatio) {
      _devicePixelRatio = dpr;
      _snapshotValid = false;
      _generation++;
      _syncHost();
      if (widget.opacity.value >= 1.0) {
        _scheduleCapture();
      }
    }
  }

  @override
  void didUpdateWidget(covariant FadeSnapshot oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.opacity != widget.opacity) {
      oldWidget.opacity.removeListener(_onOpacityChanged);
      widget.opacity.addListener(_onOpacityChanged);
      _onOpacityChanged();
    }
  }

  @override
  void dispose() {
    _disposed = true;
    widget.opacity.removeListener(_onOpacityChanged);
    _timer?.cancel();
    _timer = null;
    _snapshot?.dispose();
    _snapshot = null;
    _boundary = null;
    _host = null;
    super.dispose();
  }

  void _onOpacityChanged() {
    final value = widget.opacity.value;
    if (value > 0.0 && value < 1.0) {
      _timer?.cancel();
      _timer = null;
      // If a fade starts without a valid pre-captured snapshot (e.g. a newly
      // mounted folder or a just-swiped home page), capture once after the
      // first painted frame so the rest of the fade avoids repeated live
      // opacity slice fallbacks.
      if ((!_snapshotValid || _snapshot == null) &&
          !_capturing &&
          !_urgentScheduled) {
        _scheduleUrgentCapture();
      }
    } else if (value >= 1.0 &&
        (_snapshot == null || !_snapshotValid || _repaintsSinceCapture > 0)) {
      _scheduleCapture();
    }
  }

  void _onBoundaryPainted(RenderRepaintBoundary boundary) {
    _boundary = boundary;
    _generation++;
    if (_snapshot != null) {
      _repaintsSinceCapture++;
      // A single repaint (such as hiding a launching icon on Frame 1 or a
      // clock minute tick) keeps the cached image usable for an immediate fade;
      // sustained repaints (such as swiping home pages) invalidate it at once
      // so stale content can never flash.
      if (_repaintsSinceCapture >= 2) {
        _snapshotValid = false;
        _syncHost();
      }
    }
    final value = widget.opacity.value;
    if (value >= 1.0) {
      _scheduleCapture();
    } else if (value > 0.0 &&
        (!_snapshotValid || _snapshot == null) &&
        !_capturing &&
        !_urgentScheduled) {
      _scheduleUrgentCapture();
    }
  }

  void _scheduleUrgentCapture() {
    if (_disposed) return;
    _urgentScheduled = true;
    SchedulerBinding.instance.addPostFrameCallback((_) {
      _urgentScheduled = false;
      if (_disposed) return;
      final value = widget.opacity.value;
      if (value > 0.0 &&
          value < 1.0 &&
          (!_snapshotValid || _snapshot == null)) {
        _capture(urgent: true);
      }
    });
  }

  void _onHostAttached(_RenderFadeSnapshot? host) {
    _host = host;
    _syncHost();
  }

  void _syncHost() {
    final host = _host;
    if (host == null) return;
    host.updateSnapshot(
      snapshot: _snapshotValid ? _snapshot : null,
      snapshotSize: _snapshotSize,
      snapshotDpr: _snapshotDpr,
    );
  }

  void _scheduleCapture() {
    if (_disposed) return;
    _timer?.cancel();
    _timer = Timer(_settleDelay, _capture);
  }

  Future<void> _capture({bool urgent = false}) async {
    if (!urgent) _timer = null;
    if (_disposed) return;
    if (!urgent && widget.opacity.value < 1.0) return;
    // Wait until all shell animations have settled so idle pre-capture never
    // competes with animated frames on the GPU.
    if (!urgent && SchedulerBinding.instance.transientCallbackCount > 0) {
      _scheduleCapture();
      return;
    }
    final boundary = _boundary;
    if (boundary == null ||
        !boundary.attached ||
        !boundary.hasSize ||
        boundary.size.isEmpty ||
        boundary.debugNeedsPaint) {
      return;
    }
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
      if (_disposed) return;
      if (!urgent) {
        if (widget.opacity.value < 1.0) return;
        if (SchedulerBinding.instance.transientCallbackCount > 0) {
          _pendingCapture = true;
          return;
        }
      } else if (widget.opacity.value <= 0.0) {
        return;
      }
      final currentBoundary = _boundary;
      if (currentBoundary == null ||
          !currentBoundary.attached ||
          !currentBoundary.hasSize ||
          currentBoundary.size.isEmpty ||
          currentBoundary.debugNeedsPaint) {
        return;
      }
      final generation = _generation;
      final size = currentBoundary.size;
      final dpr = _devicePixelRatio;
      final image = await currentBoundary.toImage(pixelRatio: dpr);
      if (_disposed || generation != _generation) {
        image.dispose();
        return;
      }
      _replaceSnapshot(image, size, dpr);
    } catch (_) {
      // Leave the live opacity fallback active if capture fails.
    } finally {
      done.complete();
      _capturing = false;
      if (_pendingCapture && !_disposed) {
        _pendingCapture = false;
        if (widget.opacity.value >= 1.0) {
          _scheduleCapture();
        }
      }
    }
  }

  void _replaceSnapshot(ui.Image next, Size size, double dpr) {
    final previous = _snapshot;
    _snapshot = next;
    _snapshotSize = size;
    _snapshotDpr = dpr;
    _snapshotValid = true;
    _repaintsSinceCapture = 0;
    _syncHost();
    if (previous != null) {
      SchedulerBinding.instance.addPostFrameCallback((_) => previous.dispose());
    }
  }

  @override
  Widget build(BuildContext context) {
    return _FadeSnapshotHost(
      opacity: widget.opacity,
      devicePixelRatio: _devicePixelRatio,
      onAttach: _onHostAttached,
      child: _ObservedRepaintBoundary(
        onPainted: _onBoundaryPainted,
        child: widget.child,
      ),
    );
  }
}

class _FadeSnapshotHost extends SingleChildRenderObjectWidget {
  const _FadeSnapshotHost({
    required this.opacity,
    required this.devicePixelRatio,
    required this.onAttach,
    required super.child,
  });

  final Animation<double> opacity;
  final double devicePixelRatio;
  final ValueChanged<_RenderFadeSnapshot?> onAttach;

  @override
  RenderObject createRenderObject(BuildContext context) =>
      _RenderFadeSnapshot(opacity, devicePixelRatio, onAttach);

  @override
  void updateRenderObject(
    BuildContext context,
    covariant _RenderFadeSnapshot renderObject,
  ) {
    renderObject
      ..opacity = opacity
      ..devicePixelRatio = devicePixelRatio
      ..onAttach = onAttach;
  }

  @override
  void didUnmountRenderObject(covariant _RenderFadeSnapshot renderObject) {
    onAttach(null);
  }
}

class _RenderFadeSnapshot extends RenderProxyBox {
  _RenderFadeSnapshot(this._opacity, this._devicePixelRatio, this.onAttach);

  Animation<double> _opacity;
  double _devicePixelRatio;
  ValueChanged<_RenderFadeSnapshot?> onAttach;

  ui.Image? _snapshot;
  Size? _snapshotSize;
  double? _snapshotDpr;
  double? _paintedOpacity;
  final LayerHandle<OpacityLayer> _opacityLayer = LayerHandle<OpacityLayer>();
  final Paint _paint = Paint()..filterQuality = FilterQuality.low;

  set opacity(Animation<double> value) {
    if (identical(value, _opacity)) return;
    if (attached) {
      _opacity.removeListener(_onOpacityTick);
      value.addListener(_onOpacityTick);
    }
    _opacity = value;
    _onOpacityTick();
  }

  set devicePixelRatio(double value) {
    if (value == _devicePixelRatio) return;
    _devicePixelRatio = value;
    markNeedsPaint();
  }

  void updateSnapshot({
    required ui.Image? snapshot,
    required Size? snapshotSize,
    required double? snapshotDpr,
  }) {
    if (identical(_snapshot, snapshot) &&
        _snapshotSize == snapshotSize &&
        _snapshotDpr == snapshotDpr) {
      return;
    }
    _snapshot = snapshot;
    _snapshotSize = snapshotSize;
    _snapshotDpr = snapshotDpr;
    final value = _opacity.value;
    if (value > 0.0 && value < 1.0) {
      markNeedsPaint();
    }
  }

  @override
  bool get isRepaintBoundary => true;

  void _onOpacityTick() {
    final value = _opacity.value;
    if (value != _paintedOpacity) {
      markNeedsPaint();
    }
  }

  @override
  void attach(PipelineOwner owner) {
    super.attach(owner);
    _opacity.addListener(_onOpacityTick);
    onAttach(this);
  }

  @override
  void detach() {
    _opacity.removeListener(_onOpacityTick);
    super.detach();
  }

  @override
  void dispose() {
    _opacityLayer.layer = null;
    super.dispose();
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
  const _ObservedRepaintBoundary({
    required this.onPainted,
    required super.child,
  });

  final ValueChanged<RenderRepaintBoundary> onPainted;

  @override
  RenderObject createRenderObject(BuildContext context) =>
      _RenderObservedRepaintBoundary(onPainted);

  @override
  void updateRenderObject(
    BuildContext context,
    covariant _RenderObservedRepaintBoundary renderObject,
  ) {
    renderObject.onPainted = onPainted;
  }
}

class _RenderObservedRepaintBoundary extends RenderRepaintBoundary {
  _RenderObservedRepaintBoundary(this.onPainted);

  ValueChanged<RenderRepaintBoundary> onPainted;

  @override
  void paint(PaintingContext context, Offset offset) {
    super.paint(context, offset);
    onPainted(this);
  }
}
