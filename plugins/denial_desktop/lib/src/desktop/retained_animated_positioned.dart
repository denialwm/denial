import 'package:flutter/widgets.dart';
import 'package:flutter/rendering.dart';

/// Animates a positioned rectangle while retaining its child layout.
///
/// By default the child adopts the destination layout once. Supplying
/// [layoutRect] keeps a stable canonical layout instead, which lets callers
/// move and scale expensive retained layers without resizing them. A paint
/// transform maps that layout onto the interpolated visual rectangle and hit
/// testing follows the transform. Set [layoutDuringAnimation] when the child
/// really must be laid out at every intermediate rectangle.
class RetainedAnimatedPositioned extends ImplicitlyAnimatedWidget {
  const RetainedAnimatedPositioned({
    required this.rect,
    required this.child,
    this.layoutRect,
    this.animationOrigin,
    this.globalClipRect,
    this.layoutDuringAnimation = false,
    required super.duration,
    super.curve,
    super.onEnd,
    super.key,
  });

  final Rect rect;
  final Widget child;
  final Rect? layoutRect;

  /// Overrides the visual begin rectangle when [rect] changes.
  ///
  /// This is useful when a retained child had a temporary paint transform:
  /// the transform can be removed while its absolute visual rectangle becomes
  /// the position tween's origin, avoiding a one-frame snap.
  final Rect? animationOrigin;

  /// Keeps the retained child inside a stationary scene-space viewport.
  ///
  /// The clip sits on an outer render object in scene coordinates so it stays
  /// fixed while the inner repaint boundary translates or scales underneath it.
  final Rect? globalClipRect;
  final bool layoutDuringAnimation;

  @override
  AnimatedWidgetBaseState<RetainedAnimatedPositioned> createState() =>
      _RetainedAnimatedPositionedState();
}

class _RetainedAnimatedPositionedState
    extends AnimatedWidgetBaseState<RetainedAnimatedPositioned> {
  RectTween? _rect;

  @override
  void didUpdateWidget(covariant RetainedAnimatedPositioned oldWidget) {
    final origin = widget.animationOrigin;
    if (origin != null && origin != oldWidget.animationOrigin) {
      // Make the presentation origin the tween's current value. This also
      // starts a return animation when the authoritative destination equals
      // the pre-drag rectangle.
      _rect = RectTween(begin: origin, end: origin);
    }
    super.didUpdateWidget(oldWidget);
    if (widget.duration == Duration.zero) {
      // A pointer grab can interrupt an animation without changing its target.
      // Finish that tween immediately, even when no new tween was started.
      controller.value = 1.0;
    }
  }

  @override
  void forEachTween(TweenVisitor<dynamic> visitor) {
    _rect = visitor(
      _rect,
      widget.rect,
      (value) => RectTween(begin: value as Rect),
    ) as RectTween?;
  }

  @override
  Widget build(BuildContext context) {
    final destinationRect = widget.rect;
    final visualRect = _rect?.evaluate(animation) ?? destinationRect;
    final retainedRect = widget.layoutRect ?? destinationRect;
    final layoutRect = widget.layoutDuringAnimation ? visualRect : retainedRect;
    return Positioned.fill(
      child: _GlobalClipBox(
        clipRect: widget.globalClipRect,
        child: _RetainedTransformBox(
          retainedSize: layoutRect.size,
          visualRect: visualRect,
          child: widget.child,
        ),
      ),
    );
  }
}

/// Applies a stationary scene-space clip above [_RetainedTransformBox] while
/// retaining its [ClipRectLayer] across frames.
///
/// Kept unconditionally in the widget tree so toggling [clipRect] between null
/// and non-null never unmounts the retained child subtree.
class _GlobalClipBox extends SingleChildRenderObjectWidget {
  const _GlobalClipBox({required this.clipRect, required super.child});

  final Rect? clipRect;

  @override
  _RenderGlobalClipBox createRenderObject(BuildContext context) =>
      _RenderGlobalClipBox(clipRect);

  @override
  void updateRenderObject(
    BuildContext context,
    _RenderGlobalClipBox renderObject,
  ) {
    renderObject.clipRect = clipRect;
  }
}

class _RenderGlobalClipBox extends RenderProxyBox {
  _RenderGlobalClipBox(this._clipRect);

  Rect? _clipRect;
  final LayerHandle<ClipRectLayer> _clipLayer = LayerHandle<ClipRectLayer>();

  set clipRect(Rect? value) {
    if (_clipRect == value) {
      return;
    }
    _clipRect = value;
    markNeedsPaint();
    markNeedsSemanticsUpdate();
  }

  @override
  void dispose() {
    _clipLayer.layer = null;
    super.dispose();
  }

  @override
  bool hitTest(BoxHitTestResult result, {required Offset position}) {
    final clip = _clipRect;
    if (clip != null && !clip.contains(position)) {
      return false;
    }
    return super.hitTest(result, position: position);
  }

  @override
  void paint(PaintingContext context, Offset offset) {
    if (child == null) {
      _clipLayer.layer = null;
      return;
    }
    final clip = _clipRect;
    if (clip == null) {
      _clipLayer.layer = null;
      super.paint(context, offset);
      return;
    }
    _clipLayer.layer = context.pushClipRect(
      needsCompositing,
      offset,
      clip,
      super.paint,
      clipBehavior: Clip.hardEdge,
      oldLayer: _clipLayer.layer,
    );
  }

  @override
  Rect? describeApproximatePaintClip(RenderObject child) => _clipRect;
}

/// Gives a retained child stable layout without constraining its painted or
/// interactive bounds to the old layout rectangle.
///
/// A normal [Transform] can paint outside its box, but ancestors reject hit
/// tests before the inverse transform is reached. Overview previews regularly
/// move outside their desktop rectangles, especially after a resize. This
/// scene-sized proxy owns the complete hit-test area, then applies one shared
/// transform to painting, hit testing, and semantics.
class _RetainedTransformBox extends SingleChildRenderObjectWidget {
  const _RetainedTransformBox({
    required this.retainedSize,
    required this.visualRect,
    required super.child,
  });

  final Size retainedSize;
  final Rect visualRect;

  @override
  _RenderRetainedTransformBox createRenderObject(BuildContext context) =>
      _RenderRetainedTransformBox(
        retainedSize: retainedSize,
        visualRect: visualRect,
      );

  @override
  void updateRenderObject(
    BuildContext context,
    _RenderRetainedTransformBox renderObject,
  ) {
    renderObject
      ..retainedSize = retainedSize
      ..visualRect = visualRect;
  }
}

class _RenderRetainedTransformBox extends RenderProxyBox {
  _RenderRetainedTransformBox({
    required this._retainedSize,
    required this._visualRect,
  });

  Size _retainedSize;

  set retainedSize(Size value) {
    if (_retainedSize == value) {
      return;
    }
    _retainedSize = value;
    markNeedsLayout();
  }

  Rect _visualRect;

  set visualRect(Rect value) {
    if (_visualRect == value) {
      return;
    }
    _visualRect = value;
    markNeedsCompositedLayerUpdate();
    markNeedsSemanticsUpdate();
  }

  /// The visual transform is always a property of this box's own composited
  /// layer, so moving or scaling the retained child updates its [TransformLayer]
  /// in place without repainting the child, the outer clip, or the scene.
  @override
  bool get isRepaintBoundary => true;

  @override
  OffsetLayer updateCompositedLayer({
    required covariant TransformLayer? oldLayer,
  }) => (oldLayer ?? TransformLayer())..transform = _visualTransform;

  Matrix4 get _visualTransform {
    final scaleX = _retainedSize.width > 0
        ? _visualRect.width / _retainedSize.width
        : 1.0;
    final scaleY = _retainedSize.height > 0
        ? _visualRect.height / _retainedSize.height
        : 1.0;
    return Matrix4.diagonal3Values(scaleX, scaleY, 1)
      ..setTranslationRaw(_visualRect.left, _visualRect.top, 0);
  }

  @override
  void performLayout() {
    assert(constraints.hasBoundedWidth && constraints.hasBoundedHeight);
    size = constraints.biggest;
    child?.layout(BoxConstraints.tight(_retainedSize), parentUsesSize: true);
  }

  @override
  bool hitTestChildren(BoxHitTestResult result, {required Offset position}) {
    final child = this.child;
    if (child == null) {
      return false;
    }
    return result.addWithPaintTransform(
      transform: _visualTransform,
      position: position,
      hitTest: (result, transformed) =>
          child.hitTest(result, position: transformed),
    );
  }

  @override
  void paint(PaintingContext context, Offset offset) {
    if (child == null) {
      return;
    }
    // The composited TransformLayer applies _visualTransform.
    super.paint(context, offset);
  }

  @override
  void applyPaintTransform(RenderBox child, Matrix4 transform) {
    transform.multiply(_visualTransform);
  }
}
