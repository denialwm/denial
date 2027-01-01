import 'dart:math' as math;

import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:flutter/physics.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/scheduler.dart';
import 'package:flutter/widgets.dart';

/// A black shape that takes the size of [face] on a spring, and lets the face
/// before it fade out in it. Without a face it closes and draws nothing. A card
/// in it can be [glass].
///
/// Its own size, and so what it takes touches on, is the face's from the start.
/// Only the drawing is on its way.
class IslandShape extends StatefulWidget {
  const IslandShape({
    super.key,
    required this.face,
    required this.rest,
    required this.corner,
    required this.still,
    this.lean = 0,
    this.glass,
    this.glazed = false,
  });

  /// What is in the shape. Another key makes it another face.
  final Widget? face;

  /// The height of the shape as a pill. A circle of that height is what closes
  /// towards the middle of the pill, where the camera is.
  final double rest;

  /// The radius of the corners once the shape is tall enough for them.
  final double corner;

  /// Take every size at once.
  final bool still;

  /// How far to the side the shape comes from.
  final double lean;

  /// What the shape can be made of instead of black. It gets the shape's size.
  final Widget? glass;

  /// Turns the black into [glass], and back.
  final bool glazed;

  @override
  State<IslandShape> createState() => _IslandShapeState();
}

class _IslandShapeState extends State<IslandShape>
    with TickerProviderStateMixin {
  late final _Growth _growth = _Growth(this);
  final List<_Face> _faces = [];

  /// How far the black has given way to the glass.
  late final AnimationController _glaze = AnimationController(
    vsync: this,
    value: widget.glazed ? 1 : 0,
  );

  /// Whether the last of [_faces] is there now rather than on its way out.
  bool get _filled => widget.face != null;

  @override
  void initState() {
    super.initState();
    _take(widget.face);
  }

  @override
  void didUpdateWidget(IslandShape oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.still) {
      _glaze.value = widget.glazed ? 1 : 0;
    } else if (widget.glazed != oldWidget.glazed) {
      _glaze.animateTo(
        widget.glazed ? 1 : 0,
        duration: Motion.scaled(
          Duration(milliseconds: widget.glazed ? 260 : 160),
        ),
      );
    }
    final face = widget.face;
    final last = oldWidget.face == null ? null : _faces.lastOrNull;
    if (face != null && last != null && last.child.key == face.key) {
      last.child = face;
      return;
    }
    if (last != null) _leave(last);
    _take(face);
  }

  void _take(Widget? face) {
    if (face == null) return;
    final back = _faces.indexWhere((shown) => shown.child.key == face.key);
    final shown = back < 0
        ? _Face(
            face,
            AnimationController(
              vsync: this,
              duration: Motion.scaled(const Duration(milliseconds: 260)),
            ),
          )
        : (_faces.removeAt(back)..child = face);
    _faces.add(shown);
    if (widget.still) {
      shown.fade.value = 1;
    } else {
      shown.fade.forward();
    }
  }

  void _leave(_Face face) {
    if (widget.still) {
      _faces.remove(face);
      // Its transition still listens during this frame.
      WidgetsBinding.instance.addPostFrameCallback((_) => face.fade.dispose());
      return;
    }
    // Another face needs the place at once. A pill that closes keeps its own
    // until the sides are there.
    final closing = !_filled && _growth.size.height <= widget.rest;
    face.fade.reverseDuration = Motion.scaled(
      Duration(milliseconds: closing ? 220 : 130),
    );
    face.fade.reverse().whenComplete(() {
      if (!mounted) return;
      setState(() => _faces.remove(face));
      WidgetsBinding.instance.addPostFrameCallback((_) => face.fade.dispose());
    });
  }

  @override
  void dispose() {
    for (final face in _faces) {
      face.fade.dispose();
    }
    _glaze.dispose();
    _growth.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => _IslandStack(
    growth: _growth..subtle = liquidMotionSubtleOf(context),
    glaze: _glaze,
    glass: widget.glass != null,
    filled: _filled,
    rest: widget.rest,
    corner: widget.corner,
    still: widget.still,
    lean: widget.lean,
    children: [
      if (widget.glass case final glass?)
        KeyedSubtree(key: const ValueKey('glass'), child: glass),
      for (final face in _faces)
        FadeTransition(
          key: face.child.key,
          opacity: face.opacity,
          child: ScaleTransition(
            scale: face.scale,
            alignment: Alignment.topCenter,
            child: face.child,
          ),
        ),
    ],
  );
}

class _Face {
  _Face(this.child, this.fade);

  Widget child;
  final AnimationController fade;

  /// It waits for the shape to make room.
  late final Animation<double> opacity = CurvedAnimation(
    parent: fade,
    curve: const Interval(0.25, 1, curve: Curves.easeOut),
    reverseCurve: Curves.easeIn,
  );
  late final Animation<double> scale = Tween<double>(begin: 0.9, end: 1)
      .animate(
        CurvedAnimation(
          parent: fade,
          curve: Curves.easeOutCubic,
          reverseCurve: Curves.easeIn,
        ),
      );
}

/// The size of the shape. A new target takes over from where it is, at the
/// speed it has.
///
/// A pill opens and closes sideways: it is a circle that comes out of the camera,
/// and gets wider at the height it has then. A card closes the same way, but opens
/// in both directions at once.
class _Growth extends ChangeNotifier {
  _Growth(TickerProvider vsync) {
    _ticker = vsync.createTicker(_tick);
  }

  late final Ticker _ticker;
  Size size = Size.zero;
  Size _target = Size.zero;

  /// The height is never more than the width.
  bool _sideways = false;

  /// Springs without their bounce.
  bool subtle = false;
  SpringSimulation? _width;
  SpringSimulation? _height;
  Duration _now = Duration.zero;
  Duration _since = Duration.zero;

  bool get moving => _ticker.isActive;

  void aim(Size target, {required double rest, required bool still}) {
    if (target == _target && !(still && moving)) return;
    _target = target;
    if (still) {
      _ticker.stop();
      _width = _height = null;
      size = target;
      return;
    }
    final (wider, taller) = moving ? _speed : (0.0, 0.0);
    SpringSimulation run(
      SpringDescription spring,
      double now,
      double end,
      double speed,
    ) => SpringSimulation(
      Motion.scaledSpring(spring),
      now,
      end,
      speed,
      tolerance: Motion.pixelTolerance,
      snapToEnd: true,
    );
    final closing = target.isEmpty;
    final low = size.height <= rest;
    _sideways =
        closing || low && target.height <= rest && target.width > target.height;
    final across = _springTo(target, low: low);
    _width = run(across, size.width, target.width, wider);
    if (!_sideways) {
      _height = run(across, size.height, target.height, taller);
    } else if (low && size.width <= size.height) {
      // A circle, or nothing yet: the width alone makes its size.
      _height = run(_flatten, rest, rest, 0);
    } else {
      final height = closing ? math.min(rest, size.height) : target.height;
      _height = run(_flatten, size.height, height, taller);
    }
    if (moving) {
      _since = _now;
    } else {
      _now = _since = Duration.zero;
      _ticker.start();
    }
  }

  /// A card that closes is down to the height of the pill before its sides are
  /// at the camera.
  static final SpringDescription _flatten =
      SpringDescription.withDurationAndBounce(
        duration: const Duration(milliseconds: 200),
      );

  /// The speed of the width and of the height.
  (double, double) get _speed {
    final time = _seconds(_now - _since);
    final width = _width!, height = _height!;
    final wider = width.dx(time);
    final round = _sideways && width.x(time) < height.x(time);
    return (wider, round ? wider : height.dx(time));
  }

  /// A pill comes up livelier than a card, whose way is long, and closing must
  /// not run past nothing. A pill closes slower than a card: at a card's pace its
  /// short way is over before anyone sees it.
  SpringDescription _springTo(Size target, {required bool low}) {
    final (milliseconds, bounce) = target.isEmpty
        ? (low ? 520 : 300, 0.0)
        : target.height > size.height + 24
        ? (430, 0.2)
        : (400, 0.3);
    return SpringDescription.withDurationAndBounce(
      duration: Duration(milliseconds: milliseconds),
      bounce: subtle ? 0 : bounce,
    );
  }

  static double _seconds(Duration time) =>
      time.inMicroseconds / Duration.microsecondsPerSecond;

  void _tick(Duration elapsed) {
    _now = elapsed;
    final time = _seconds(elapsed - _since);
    final width = _width!, height = _height!;
    if (width.isDone(time) && height.isDone(time)) {
      size = _target;
      _ticker.stop();
    } else {
      final wide = math.max(0.0, width.x(time));
      final tall = math.max(0.0, height.x(time));
      size = Size(wide, _sideways ? math.min(wide, tall) : tall);
    }
    notifyListeners();
  }

  @override
  void dispose() {
    _ticker.dispose();
    super.dispose();
  }
}

class _IslandStack extends MultiChildRenderObjectWidget {
  const _IslandStack({
    required this.growth,
    required this.glaze,
    required this.glass,
    required this.filled,
    required this.rest,
    required this.corner,
    required this.still,
    required this.lean,
    required super.children,
  });

  final _Growth growth;
  final Animation<double> glaze;

  /// Whether the first of [children] is the glass.
  final bool glass;
  final bool filled;
  final double rest;
  final double corner;
  final bool still;
  final double lean;

  @override
  RenderObject createRenderObject(BuildContext context) => _RenderIsland(
    growth,
    glaze,
    glass: glass,
    filled: filled,
    rest: rest,
    corner: corner,
    still: still,
    lean: lean,
  );

  @override
  void updateRenderObject(BuildContext context, _RenderIsland renderObject) =>
      renderObject.update(
        glass: glass,
        filled: filled,
        rest: rest,
        corner: corner,
        still: still,
        lean: lean,
      );
}

class _IslandParentData extends ContainerBoxParentData<RenderBox> {}

class _RenderIsland extends RenderBox
    with
        ContainerRenderObjectMixin<RenderBox, _IslandParentData>,
        RenderBoxContainerDefaultsMixin<RenderBox, _IslandParentData> {
  _RenderIsland(
    this._growth,
    this._glaze, {
    required this._glass,
    required this._filled,
    required this._rest,
    required this._corner,
    required this._still,
    required this._lean,
  });

  /// The edge parts the shape from something black behind it.
  static const Color _black = Color(0xff000000);
  static const Color _edge = Color(0x24ffffff);

  final _Growth _growth;
  final Animation<double> _glaze;
  final LayerHandle<ClipRRectLayer> _clip = LayerHandle();
  bool _glass;
  bool _filled;
  double _rest;
  double _corner;
  bool _still;
  double _lean;

  void update({
    required bool glass,
    required bool filled,
    required double rest,
    required double corner,
    required bool still,
    required double lean,
  }) {
    if (glass != _glass ||
        filled != _filled ||
        rest != _rest ||
        still != _still) {
      markNeedsLayout();
    } else if (corner != _corner || lean != _lean) {
      markNeedsPaint();
    }
    _glass = glass;
    _filled = filled;
    _rest = rest;
    _corner = corner;
    _still = still;
    _lean = lean;
  }

  RenderBox? get _face => _filled ? lastChild : null;
  RenderBox? get _pane => _glass ? firstChild : null;

  /// The first of the faces.
  RenderBox? get _first => _glass ? childAfter(firstChild!) : firstChild;

  bool get _seeThrough => _glass && _glaze.value > 0;

  void _moved() {
    // The glass has the size the shape has now.
    if (_seeThrough) markNeedsLayout();
    markNeedsPaint();
  }

  @override
  void setupParentData(RenderBox child) {
    if (child.parentData is! _IslandParentData) {
      child.parentData = _IslandParentData();
    }
  }

  @override
  void attach(PipelineOwner owner) {
    super.attach(owner);
    _growth.addListener(_moved);
    _glaze.addListener(_moved);
  }

  @override
  void detach() {
    _growth.removeListener(_moved);
    _glaze.removeListener(_moved);
    super.detach();
  }

  @override
  void dispose() {
    _clip.layer = null;
    super.dispose();
  }

  @override
  void performLayout() {
    final loose = constraints.loosen();
    for (RenderBox? child = _first; child != null;) {
      child.layout(loose, parentUsesSize: true);
      child = childAfter(child);
    }
    size = constraints.constrain(_face?.size ?? Size.zero);
    for (RenderBox? child = _first; child != null;) {
      final data = child.parentData! as _IslandParentData;
      data.offset = Offset((size.width - child.size.width) / 2, 0);
      child = data.nextSibling;
    }
    _growth.aim(size, rest: _rest, still: _still);
    if (_pane case final pane?) {
      pane.layout(BoxConstraints.tight(_growth.size));
      final data = pane.parentData! as _IslandParentData;
      data.offset = _place(Offset.zero).topLeft;
    }
  }

  /// Where the shape is now, for a box at [origin].
  Rect _place(Offset origin) {
    final now = _growth.size;
    return Rect.fromLTWH(
      origin.dx + (size.width - now.width) / 2,
      origin.dy + math.max(0, (_rest - now.height) / 2),
      now.width,
      now.height,
    );
  }

  void _paintFaces(PaintingContext context, Offset origin) {
    for (RenderBox? child = _first; child != null;) {
      final data = child.parentData! as _IslandParentData;
      context.paintChild(child, data.offset + origin);
      child = data.nextSibling;
    }
  }

  @override
  void paint(PaintingContext context, Offset offset) {
    final now = _growth.size;
    if (now.width < 1 || now.height < 1) {
      _clip.layer = null;
      return;
    }
    // One that comes from the side is there once it is as wide as it is tall.
    final away = _lean == 0
        ? 0.0
        : _lean * (1 - (now.width / _rest).clamp(0.0, 1.0));
    final origin = offset.translate(away, 0);
    final rect = _place(origin);
    final shape = RRect.fromRectAndRadius(
      rect,
      Radius.circular(math.min(rect.shortestSide / 2, _corner)),
    );
    final clear = _seeThrough ? Curves.easeInOut.transform(_glaze.value) : 0.0;
    if (clear > 0) context.paintChild(_pane!, rect.topLeft);
    if (clear < 1) {
      context.canvas.drawRRect(
        shape,
        Paint()..color = _black.withValues(alpha: 1 - clear),
      );
    }
    if (!_growth.moving && _first == lastChild) {
      _clip.layer = null;
      _paintFaces(context, origin);
    } else {
      _clip.layer = context.pushClipRRect(
        needsCompositing,
        Offset.zero,
        rect,
        shape,
        (context, _) => _paintFaces(context, origin),
        oldLayer: _clip.layer,
      );
    }
    // Glass has an edge of its own.
    if (clear < 1) {
      context.canvas.drawRRect(
        shape.deflate(0.5),
        Paint()
          ..style = PaintingStyle.stroke
          ..strokeWidth = 1
          ..color = _edge.withValues(alpha: _edge.a * (1 - clear)),
      );
    }
  }

  @override
  bool hitTestChildren(BoxHitTestResult result, {required Offset position}) {
    final face = _face;
    if (face == null) return false;
    return result.addWithPaintOffset(
      offset: (face.parentData! as _IslandParentData).offset,
      position: position,
      hitTest: (result, position) => face.hitTest(result, position: position),
    );
  }

  @override
  void visitChildrenForSemantics(RenderObjectVisitor visitor) {
    if (_face case final face?) visitor(face);
  }
}
