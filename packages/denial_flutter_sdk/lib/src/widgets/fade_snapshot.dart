import 'dart:async';
import 'dart:ui' as ui;

import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:flutter/gestures.dart' show PointerHoverEvent;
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
///
/// A child touched during a fade fades live from there on: it may scroll or
/// open something, which its picture would hide until the fade ends.
class FadeSnapshot extends StatelessWidget {
  const FadeSnapshot({
    super.key,
    required this.opacity,
    required this.child,
    this.snapshotEnabled = true,
    this.cutouts,
  });

  final Animation<double> opacity;
  final Widget child;

  /// What [child] has stopped drawing, in its coordinates. The snapshot may
  /// still show it, with nothing behind it, and is drawn without it. Null when
  /// that is not enough: a fade then takes a new snapshot.
  final ValueListenable<List<Rect>?>? cutouts;

  /// When false, skips offscreen `toImage()` pre-captures and always fades via
  /// live compositing (required when the subtree contains external composer
  /// textures that cannot paint outside a compositor frame).
  final bool snapshotEnabled;

  @override
  Widget build(BuildContext context) {
    return _FadeSnapshotHost(
      opacity: opacity,
      devicePixelRatio: MediaQuery.maybeDevicePixelRatioOf(context) ?? 1.0,
      snapshotEnabled: snapshotEnabled,
      cutouts: cutouts,
      child: _ObservedRepaintBoundary(child: child),
    );
  }
}

class _FadeSnapshotHost extends SingleChildRenderObjectWidget {
  const _FadeSnapshotHost({
    required this.opacity,
    required this.devicePixelRatio,
    required this.snapshotEnabled,
    required this.cutouts,
    required super.child,
  });

  final Animation<double> opacity;
  final double devicePixelRatio;
  final bool snapshotEnabled;
  final ValueListenable<List<Rect>?>? cutouts;

  @override
  RenderObject createRenderObject(BuildContext context) =>
      _RenderFadeSnapshot(opacity, devicePixelRatio, snapshotEnabled, cutouts);

  @override
  void updateRenderObject(
    BuildContext context,
    covariant _RenderFadeSnapshot renderObject,
  ) {
    renderObject
      ..opacity = opacity
      ..devicePixelRatio = devicePixelRatio
      ..snapshotEnabled = snapshotEnabled
      ..cutouts = cutouts;
  }
}

class _RenderFadeSnapshot extends RenderProxyBox {
  _RenderFadeSnapshot(
    this._opacity,
    this._devicePixelRatio,
    this._snapshotEnabled,
    this._cutouts,
  );

  static const Duration _settleDelay = Duration(milliseconds: 120);

  // Serialize offscreen boundary.toImage() captures across all FadeSnapshot
  // instances so boot/lock-screen mounts never allocate multiple transient
  // MSAA render targets simultaneously on memory-constrained mobile GPUs.
  static Future<void> _captureChain = Future<void>.value();

  Animation<double> _opacity;
  double _devicePixelRatio;
  bool _snapshotEnabled;
  ValueListenable<List<Rect>?>? _cutouts;
  Timer? _timer;
  ui.Image? _snapshot;
  Size? _snapshotSize;
  bool _snapshotUrgent = false;
  double? _paintedOpacity;
  int _repaintsSinceCapture = 0;
  int _generation = 0;
  bool _capturing = false;
  bool _urgentScheduled = false;

  /// The child was touched since the running fade began.
  bool _touched = false;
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
    if (_snapshotEnabled && attached && _opacity.value >= 1.0) {
      _scheduleCapture();
    }
  }

  set snapshotEnabled(bool value) {
    if (value == _snapshotEnabled) return;
    _snapshotEnabled = value;
    _generation++;
    if (!value) {
      _cancelTimer();
      _setSnapshot(null);
      markNeedsPaint();
    } else if (attached && _opacity.value >= 1.0) {
      _scheduleCapture();
    }
  }

  set cutouts(ValueListenable<List<Rect>?>? value) {
    if (identical(value, _cutouts)) return;
    if (attached) {
      _cutouts?.removeListener(_onCutoutsChanged);
      value?.addListener(_onCutoutsChanged);
    }
    _cutouts = value;
    _onCutoutsChanged();
  }

  @override
  bool get isRepaintBoundary => true;

  @override
  void attach(PipelineOwner owner) {
    super.attach(owner);
    _opacity.addListener(_onOpacityChanged);
    _cutouts?.addListener(_onCutoutsChanged);
  }

  @override
  void detach() {
    _opacity.removeListener(_onOpacityChanged);
    _cutouts?.removeListener(_onCutoutsChanged);
    _cancelTimer();
    super.detach();
  }

  @override
  void dispose() {
    _cancelTimer();
    _snapshot?.dispose();
    _snapshot = null;
    _opacityLayer.layer = null;
    super.dispose();
  }

  void _cancelTimer() {
    _timer?.cancel();
    _timer = null;
  }

  void _onOpacityChanged() {
    final value = _opacity.value;
    if (value.clamp(0.0, 1.0).toDouble() != _paintedOpacity) {
      markNeedsPaint();
    }
    final fading = value > 0.0 && value < 1.0;
    if (!fading) _touched = false;
    if (!attached) return;
    if (fading) {
      _cancelTimer();
      // If a fade starts without a pre-captured snapshot (e.g. a newly mounted
      // folder or a just-swiped home page), capture once after the first
      // painted frame so the rest of the fade avoids repeated live opacity
      // slice fallbacks.
      _maybeScheduleUrgentCapture();
    } else if (value >= 1.0) {
      if (_snapshotUrgent) {
        _setSnapshot(null);
      }
      if (_snapshot == null || _repaintsSinceCapture > 0) {
        _scheduleCapture();
      }
    }
  }

  void _onCutoutsChanged() {
    if (_snapshot == null || _opacity.value >= 1.0) return;
    // One taken during this fade may lack what is drawn again now.
    if (_snapshotUrgent || _cutouts != null && _cutouts!.value == null) {
      _generation++;
      _setSnapshot(null);
      _maybeScheduleUrgentCapture();
    }
    markNeedsPaint();
  }

  @override
  void handleEvent(PointerEvent event, covariant BoxHitTestEntry entry) {
    if (_touched || event is PointerHoverEvent) return;
    final value = _opacity.value;
    if (value <= 0.0 || value >= 1.0) return;
    _touched = true;
    _generation++;
    _setSnapshot(null);
    markNeedsPaint();
  }

  void onSubtreeChanged() {
    _generation++;
    // A single subtree update (such as hiding a launching icon on Frame 1 or a
    // clock minute tick) keeps the cached image usable for an immediate fade;
    // sustained updates (such as swiping home pages) or a resize invalidate it
    // at once so stale content can never flash.
    if (_snapshot != null &&
        (_snapshotSize != size || ++_repaintsSinceCapture >= 2)) {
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
    if (!attached || !_snapshotEnabled) return;
    _cancelTimer();
    _timer = Timer(_settleDelay, _capture);
  }

  void _maybeScheduleUrgentCapture() {
    if (!attached ||
        !_snapshotEnabled ||
        _touched ||
        _snapshot != null ||
        _capturing ||
        _urgentScheduled) {
      return;
    }
    _urgentScheduled = true;
    SchedulerBinding.instance.addPostFrameCallback((_) {
      _urgentScheduled = false;
      if (!attached) return;
      final value = _opacity.value;
      if (value > 0.0 && value < 1.0 && _snapshot == null && !_touched) {
        _capture(urgent: true);
      }
    });
  }

  _RenderObservedRepaintBoundary? _readyBoundary(bool urgent) {
    if (!attached || !_snapshotEnabled) return null;
    if (!urgent) {
      if (_opacity.value < 1.0) return null;
      // Wait until all shell animations have settled so idle pre-capture never
      // competes with animated frames on the GPU.
      if (SchedulerBinding.instance.transientCallbackCount > 0) {
        _scheduleCapture();
        return null;
      }
    } else if (_opacity.value <= 0.0) {
      return null;
    }
    final boundary = child;
    return boundary is _RenderObservedRepaintBoundary && boundary.ready
        ? boundary
        : null;
  }

  Future<void> _capture({bool urgent = false}) async {
    if (!urgent) _timer = null;
    if (_capturing) {
      if (!urgent && _opacity.value >= 1.0) _scheduleCapture();
      return;
    }
    if (_readyBoundary(urgent) == null) return;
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
      final image = await boundary.captureImage(pixelRatio: _devicePixelRatio);
      if (!attached ||
          generation != _generation ||
          (urgent && (_opacity.value <= 0.0 || _opacity.value >= 1.0))) {
        image.dispose();
        if (attached && _opacity.value >= 1.0) _scheduleCapture();
        return;
      }
      _setSnapshot(image, size: size, urgent: urgent);
    } catch (_) {
      // Leave the live opacity fallback active if capture fails.
    } finally {
      done.complete();
      _capturing = false;
    }
  }

  void _setSnapshot(ui.Image? next, {Size? size, bool urgent = false}) {
    final previous = _snapshot;
    if (identical(previous, next)) return;
    _snapshot = next;
    _snapshotSize = size;
    _snapshotUrgent = next != null && urgent;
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
    if (value <= 0.0 || value >= 1.0) {
      _opacityLayer.layer = null;
      if (value >= 1.0 && child != null) context.paintChild(child!, offset);
      return;
    }
    final image = _snapshot;
    if (image != null && _snapshotSize == size) {
      _opacityLayer.layer = null;
      final cutouts = _cutouts?.value ?? const <Rect>[];
      final canvas = context.canvas;
      if (cutouts.isNotEmpty) canvas.save();
      for (final cutout in cutouts) {
        canvas.clipRect(
          cutout.shift(offset),
          clipOp: ui.ClipOp.difference,
          doAntiAlias: false,
        );
      }
      canvas.drawImageRect(
        image,
        Rect.fromLTWH(0, 0, image.width.toDouble(), image.height.toDouble()),
        offset & size,
        _paint..color = Color.fromRGBO(0, 0, 0, value),
      );
      if (cutouts.isNotEmpty) canvas.restore();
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
  bool get ready =>
      attached && hasSize && !size.isEmpty && layer != null && !debugNeedsPaint;

  @override
  void attach(PipelineOwner owner) {
    super.attach(owner);
    if (layer case final _ObservedOffsetLayer observed) {
      observed.onSubtreeChanged = _onSubtreeChanged;
    }
  }

  @override
  void detach() {
    if (layer case final _ObservedOffsetLayer observed) {
      observed.onSubtreeChanged = null;
    }
    super.detach();
  }

  @override
  OffsetLayer updateCompositedLayer({
    required covariant _ObservedOffsetLayer? oldLayer,
  }) {
    final observed = oldLayer ?? _ObservedOffsetLayer();
    observed.onSubtreeChanged = _onSubtreeChanged;
    return observed;
  }

  @override
  void paint(PaintingContext context, Offset offset) {
    final observed = layer;
    if (observed is _ObservedOffsetLayer) {
      observed.markSubtreeDirty();
    }
    super.paint(context, offset);
  }

  Future<ui.Image> captureImage({required double pixelRatio}) {
    final observed = layer;
    if (observed is _ObservedOffsetLayer) {
      observed.capturing = true;
      try {
        return toImage(pixelRatio: pixelRatio);
      } finally {
        observed.capturing = false;
      }
    }
    return toImage(pixelRatio: pixelRatio);
  }

  void _onSubtreeChanged() {
    final host = parent;
    if (host is _RenderFadeSnapshot) {
      host.onSubtreeChanged();
    }
  }
}

/// Observes layer-tree scene rebuilds across nested repaint boundaries (such
/// as [AnimatedOpacity] and [PageView]'s viewport) so [FadeSnapshot] never
/// keeps a stale snapshot when only a descendant boundary repaints, while
/// ignoring ancestor-driven [addToScene] passes (such as [FadeSnapshot]'s own
/// opacity layer ticking while an urgent capture is in flight).
class _ObservedOffsetLayer extends OffsetLayer {
  VoidCallback? onSubtreeChanged;
  bool capturing = false;
  bool _dirty = true;

  void markSubtreeDirty() {
    _dirty = true;
  }

  @override
  void markNeedsAddToScene() {
    _dirty = true;
    super.markNeedsAddToScene();
  }

  @override
  void addToScene(ui.SceneBuilder builder) {
    super.addToScene(builder);
    // Read after the children: one drawn anew gets a new engine layer, which
    // marks this one from inside the call above, while an unchanged one is
    // retained and marks nothing. Read before, a nested change would only be
    // seen on the next pass, which may never come once the content settles.
    final changed = _dirty;
    _dirty = false;
    if (!capturing && changed) {
      onSubtreeChanged?.call();
    }
  }
}
