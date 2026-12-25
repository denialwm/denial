import 'package:denial_flutter_sdk/theme_engine.dart' show ShellPose;
import 'package:flutter/rendering.dart';
import 'package:flutter/widgets.dart';

/// Shows [child] in [pose]. At rest it adds no layer.
class ShellPosed extends SingleChildRenderObjectWidget {
  const ShellPosed({super.key, required this.pose, super.child});

  final ShellPose pose;

  @override
  RenderObject createRenderObject(BuildContext context) =>
      _RenderShellPosed(pose);

  @override
  void updateRenderObject(BuildContext context, RenderObject renderObject) =>
      (renderObject as _RenderShellPosed).pose = pose;
}

class _RenderShellPosed extends RenderProxyBox {
  _RenderShellPosed(this._pose);

  ShellPose _pose;
  set pose(ShellPose value) {
    if (value == _pose) return;
    final faded = alwaysNeedsCompositing;
    _pose = value;
    if (faded != alwaysNeedsCompositing) markNeedsCompositingBitsUpdate();
    markNeedsPaint();
    markNeedsSemanticsUpdate();
  }

  final _transform = LayerHandle<TransformLayer>();
  final _opacity = LayerHandle<OpacityLayer>();

  int get _alpha => (_pose.opacity.clamp(0.0, 1.0) * 255).round();

  @override
  bool get alwaysNeedsCompositing =>
      child != null && _alpha > 0 && _alpha < 255;

  bool get _moved => !_pose.upright || _pose.offset != Offset.zero;

  @override
  void paint(PaintingContext context, Offset offset) {
    final alpha = _alpha;
    if (alpha == 0) {
      _transform.layer = null;
      _opacity.layer = null;
      return;
    }
    if (alpha == 255) {
      _opacity.layer = null;
      _paintPosed(context, offset);
      return;
    }
    _opacity.layer = context.pushOpacity(
      offset,
      alpha,
      _paintPosed,
      oldLayer: _opacity.layer,
    );
  }

  void _paintPosed(PaintingContext context, Offset offset) {
    if (!_moved) {
      _transform.layer = null;
      super.paint(context, offset);
      return;
    }
    _transform.layer = context.pushTransform(
      needsCompositing,
      offset,
      _pose.transformIn(Offset.zero & size),
      super.paint,
      oldLayer: _transform.layer,
    );
  }

  @override
  void applyPaintTransform(RenderBox child, Matrix4 transform) {
    if (_moved) transform.multiply(_pose.transformIn(Offset.zero & size));
  }

  @override
  void dispose() {
    _transform.layer = null;
    _opacity.layer = null;
    super.dispose();
  }
}
