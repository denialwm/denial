import 'dart:ui' as ui;

import 'package:flutter/rendering.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/popups.dart';

/// Opens a dialog of the shade out of the tile or slider that [control] is
/// the context of, and closes it back into that.
void showShadeDialog(
  WidgetRef ref,
  BuildContext control, {
  required String keyName,
  required String debugLabel,
  required ShellPopupBuilder builder,
}) {
  final box = control.findRenderObject();
  final origin = box is RenderBox && box.hasSize
      ? MatrixUtils.transformRect(
          box.getTransformTo(null),
          Offset.zero & box.size,
        )
      : null;
  ref
      .read(shellPopupControllerProvider.notifier)
      .show(
        keyName: keyName,
        debugLabel: debugLabel,
        builder: builder,
        transitionDuration: Motion.scaled(const Duration(milliseconds: 420)),
        reverseTransitionDuration: Motion.scaled(
          const Duration(milliseconds: 280),
        ),
        transitionBuilder: (_, progress, child) =>
            ShadeDialogMotion(progress: progress, origin: origin, child: child),
      );
}

/// How far the shade dialog around it is open, for the parts of it that move.
class ShadeDialogMotion extends StatefulWidget {
  const ShadeDialogMotion({
    required this.progress,
    required this.origin,
    required this.child,
    super.key,
  });

  final Animation<double> progress;

  /// What the dialog comes out of, on the scene. Null when that is unknown:
  /// the dialog then grows from its own middle.
  final Rect? origin;
  final Widget child;

  static ShadeDialogMotionData? maybeOf(BuildContext context) =>
      context.dependOnInheritedWidgetOfExactType<ShadeDialogMotionData>();

  @override
  State<ShadeDialogMotion> createState() => _ShadeDialogMotionState();
}

class _ShadeDialogMotionState extends State<ShadeDialogMotion> {
  // Out of the tile and a hair past its place; back at once, and slowing down
  // into the tile. A curved animation keeps its curve when it
  // turns around half way, so nothing jumps then.
  late final CurvedAnimation _shape = CurvedAnimation(
    parent: widget.progress,
    curve: const Cubic(0.3, 0.5, 0.2, 1.05),
    reverseCurve: const Cubic(0.6, 0, 0.8, 0.35),
  );

  @override
  void dispose() {
    _shape.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => ShadeDialogMotionData(
    shape: _shape,
    origin: widget.origin,
    child: widget.child,
  );
}

class ShadeDialogMotionData extends InheritedWidget {
  const ShadeDialogMotionData({
    required this.shape,
    required this.origin,
    required super.child,
    super.key,
  });

  /// 0 in the tile, 1 in place, and a little more on the way there.
  final Animation<double> shape;
  final Rect? origin;

  @override
  bool updateShouldNotify(ShadeDialogMotionData oldWidget) =>
      shape != oldWidget.shape || origin != oldWidget.origin;
}

/// The panel of a shade dialog. While the dialog opens or closes, the panel's
/// shape is between the tile's and its own, and what is on it stays as large
/// as it is and shows through that shape: text that is scaled is drawn anew
/// each frame.
class ShadeDialogPanel extends StatelessWidget {
  const ShadeDialogPanel({
    required this.color,
    required this.border,
    required this.radius,
    required this.child,
    super.key,
  });

  final Color color;
  final Color border;
  final double radius;
  final Widget child;

  @override
  Widget build(BuildContext context) {
    final motion = ShadeDialogMotion.maybeOf(context);
    return _GrowingPanel(
      shape: motion?.shape ?? kAlwaysCompleteAnimation,
      origin: motion?.origin,
      color: color,
      border: border,
      radius: radius,
      child: child,
    );
  }
}

class _GrowingPanel extends SingleChildRenderObjectWidget {
  const _GrowingPanel({
    required this.shape,
    required this.origin,
    required this.color,
    required this.border,
    required this.radius,
    required super.child,
  });

  final Animation<double> shape;
  final Rect? origin;
  final Color color;
  final Color border;
  final double radius;

  @override
  RenderObject createRenderObject(BuildContext context) =>
      _RenderGrowingPanel(shape, origin, color, border, radius);

  @override
  void updateRenderObject(
    BuildContext context,
    covariant _RenderGrowingPanel renderObject,
  ) => renderObject.update(shape, origin, color, border, radius);
}

class _RenderGrowingPanel extends RenderProxyBox {
  _RenderGrowingPanel(
    this._shape,
    this._origin,
    this._color,
    this._border,
    this._radius,
  );

  Animation<double> _shape;
  Rect? _origin;
  Color _color;
  Color _border;
  double _radius;

  final LayerHandle<ClipRRectLayer> _clip = LayerHandle<ClipRRectLayer>();
  final LayerHandle<OpacityLayer> _fade = LayerHandle<OpacityLayer>();

  void update(
    Animation<double> shape,
    Rect? origin,
    Color color,
    Color border,
    double radius,
  ) {
    if (shape != _shape) {
      if (attached) {
        _shape.removeListener(markNeedsPaint);
        shape.addListener(markNeedsPaint);
      }
      _shape = shape;
    }
    _origin = origin;
    _color = color;
    _border = border;
    _radius = radius;
    markNeedsPaint();
  }

  @override
  void attach(PipelineOwner owner) {
    super.attach(owner);
    _shape.addListener(markNeedsPaint);
  }

  @override
  void detach() {
    _shape.removeListener(markNeedsPaint);
    super.detach();
  }

  @override
  void dispose() {
    _clip.layer = null;
    _fade.layer = null;
    super.dispose();
  }

  @override
  bool get isRepaintBoundary => true;

  // The fade while it moves is a layer.
  @override
  bool get alwaysNeedsCompositing => true;

  Rect _start() {
    final scene = _origin;
    final place = Offset.zero & size;
    if (scene != null) {
      final toLocal = Matrix4.tryInvert(getTransformTo(null));
      if (toLocal != null) return MatrixUtils.transformRect(toLocal, scene);
    }
    return Rect.fromCenter(
      center: place.center,
      width: size.width * 0.8,
      height: size.height * 0.8,
    );
  }

  @override
  void paint(PaintingContext context, Offset offset) {
    final at = _shape.value;
    if (at == 0 && _shape.isDismissed) return;
    final place = Offset.zero & size;
    final moving = _shape.isAnimating;
    final start = moving ? _start() : place;
    final rect = moving ? Rect.lerp(start, place, at)! : place;
    final radius = moving
        ? ui.lerpDouble(
            _radius < start.shortestSide / 2 ? _radius : start.shortestSide / 2,
            _radius,
            at.clamp(0.0, 1.0),
          )!
        : _radius;
    final shape = RRect.fromRectAndRadius(
      rect.shift(offset),
      Radius.circular(radius),
    );
    // Over the tile it comes from, the panel itself comes in first.
    final panel = moving ? (at / 0.2).clamp(0.0, 1.0) : 1.0;
    context.canvas
      ..drawRRect(shape, Paint()..color = _faded(_color, panel))
      ..drawDRRect(
        shape,
        shape.deflate(1),
        Paint()..color = _faded(_border, panel),
      );
    if (!moving) {
      _clip.layer = null;
      _fade.layer = null;
      super.paint(context, offset);
      return;
    }
    final contents = ((at - 0.3) / 0.5).clamp(0.0, 1.0);
    if (contents == 0) return;
    final shift = rect.center - place.center;
    void inner(PaintingContext context, Offset offset) =>
        super.paint(context, offset + shift);
    _clip.layer = context.pushClipRRect(
      needsCompositing,
      offset,
      rect,
      RRect.fromRectAndRadius(rect, Radius.circular(radius)),
      (context, offset) {
        if (contents == 1) {
          _fade.layer = null;
          inner(context, offset);
        } else {
          _fade.layer = context.pushOpacity(
            offset,
            (contents * 255).round(),
            inner,
            oldLayer: _fade.layer,
          );
        }
      },
      oldLayer: _clip.layer,
    );
  }

  static Color _faded(Color color, double by) =>
      by == 1 ? color : color.withValues(alpha: color.a * by);
}

/// A control alone, without a panel: it grows out of the tile as a bead, and
/// becomes one again on its way back.
class ShadeDialogBead extends StatelessWidget {
  const ShadeDialogBead({required this.child, super.key});

  final Widget child;

  @override
  Widget build(BuildContext context) {
    final motion = ShadeDialogMotion.maybeOf(context);
    if (motion == null) return child;
    return Flow(
      delegate: _BeadDelegate(motion.shape, motion.origin, context),
      clipBehavior: Clip.none,
      children: [child],
    );
  }
}

class _BeadDelegate extends FlowDelegate {
  _BeadDelegate(this.shape, this.origin, this.context) : super(repaint: shape);

  /// So small that it is not seen to come from nowhere.
  static const double _smallest = 0.06;

  final Animation<double> shape;
  final Rect? origin;
  final BuildContext context;

  @override
  Size getSize(BoxConstraints constraints) => constraints.biggest;

  @override
  void paintChildren(FlowPaintingContext painting) {
    final at = shape.value;
    final centre = painting.size.center(Offset.zero);
    var from = centre;
    final scene = origin;
    final box = context.findRenderObject();
    if (at != 1 && scene != null && box is RenderBox) {
      from = box.globalToLocal(scene.center);
    }
    final middle = Offset.lerp(from, centre, at)!;
    final scale = _smallest + (1 - _smallest) * at;
    painting.paintChild(
      0,
      transform: Matrix4.identity()
        ..translateByDouble(middle.dx, middle.dy, 0, 1)
        ..scaleByDouble(scale, scale, 1, 1)
        ..translateByDouble(-centre.dx, -centre.dy, 0, 1),
    );
  }

  @override
  bool shouldRepaint(_BeadDelegate oldDelegate) =>
      shape != oldDelegate.shape || origin != oldDelegate.origin;
}
