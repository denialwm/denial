import 'package:flutter/foundation.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/widgets.dart';

/// Scales a retained child around its center without building on each tick.
/// The render transform also supplies the matching hit-test and semantics map.
class RetainedScale extends SingleChildRenderObjectWidget {
  const RetainedScale({super.key, required this.scale, super.child});

  final ValueListenable<double> scale;

  @override
  RenderObject createRenderObject(BuildContext context) =>
      _RenderRetainedScale(scale);

  @override
  void updateRenderObject(BuildContext context, RenderObject renderObject) {
    (renderObject as _RenderRetainedScale).scaleListenable = scale;
  }
}

class _RenderRetainedScale extends RenderTransform {
  _RenderRetainedScale(this._scale)
    : super(transform: Matrix4.identity(), alignment: Alignment.center);

  ValueListenable<double> _scale;
  double? _applied;

  set scaleListenable(ValueListenable<double> value) {
    if (identical(_scale, value)) return;
    if (attached) _scale.removeListener(_changed);
    _scale = value;
    if (attached) _scale.addListener(_changed);
    _changed();
  }

  void _changed() {
    final value = _scale.value;
    if (_applied == value) return;
    _applied = value;
    transform = Matrix4.diagonal3Values(value, value, 1);
  }

  @override
  void attach(PipelineOwner owner) {
    super.attach(owner);
    _scale.addListener(_changed);
    _changed();
  }

  @override
  void detach() {
    _scale.removeListener(_changed);
    super.detach();
  }
}

/// Scales an already-painted subtree about its centre by updating only its
/// own layer.
///
/// Unlike [RetainedScale], a change neither repaints [child] nor re-records
/// the enclosing repaint boundary: the subtree keeps its pictures and the
/// engine receives a new transform. At exactly 1 there is no layer at all,
/// so a child at rest costs nothing; reaching or leaving 1 records the
/// enclosing boundary once, never the repaint boundaries below. Hit testing
/// follows the scale.
class CompositedScale extends SingleChildRenderObjectWidget {
  const CompositedScale({super.key, required this.scale, super.child});

  final ValueListenable<double> scale;

  @override
  RenderObject createRenderObject(BuildContext context) =>
      _RenderCompositedScale(scale);

  @override
  void updateRenderObject(BuildContext context, RenderObject renderObject) {
    (renderObject as _RenderCompositedScale).scale = scale;
  }
}

class _RenderCompositedScale extends RenderProxyBox {
  _RenderCompositedScale(this._scale) : _applied = _scale.value;

  ValueListenable<double> _scale;
  double _applied;

  set scale(ValueListenable<double> value) {
    if (identical(value, _scale)) return;
    if (attached) _scale.removeListener(_changed);
    _scale = value;
    if (attached) _scale.addListener(_changed);
    _changed();
  }

  @override
  bool get isRepaintBoundary => child != null && _applied != 1;

  @override
  void attach(PipelineOwner owner) {
    super.attach(owner);
    _scale.addListener(_changed);
    _changed();
  }

  @override
  void detach() {
    _scale.removeListener(_changed);
    super.detach();
  }

  void _changed() {
    final value = _scale.value;
    if (value == _applied) return;
    final wasBoundary = isRepaintBoundary;
    _applied = value;
    if (wasBoundary != isRepaintBoundary) markNeedsCompositingBitsUpdate();
    markNeedsCompositedLayerUpdate();
  }

  Matrix4 get _transform => Matrix4.diagonal3Values(_applied, _applied, 1)
    ..setTranslationRaw(
      size.width / 2 * (1 - _applied),
      size.height / 2 * (1 - _applied),
      0,
    );

  @override
  OffsetLayer updateCompositedLayer({
    required covariant TransformLayer? oldLayer,
  }) => (oldLayer ?? TransformLayer())..transform = _transform;

  /// The box's own bounds scale with it: a touch counts where the box shows.
  @override
  bool hitTest(BoxHitTestResult result, {required Offset position}) {
    if (_applied == 1) return super.hitTest(result, position: position);
    return result.addWithPaintTransform(
      transform: _transform,
      position: position,
      hitTest: (result, transformed) =>
          super.hitTest(result, position: transformed),
    );
  }

  @override
  void applyPaintTransform(RenderBox child, Matrix4 transform) {
    if (_applied != 1) transform.multiply(_transform);
    super.applyPaintTransform(child, transform);
  }
}
