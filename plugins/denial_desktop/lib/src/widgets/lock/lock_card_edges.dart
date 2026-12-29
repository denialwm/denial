import 'dart:math' as math;

import 'package:flutter/rendering.dart';
import 'package:flutter/widgets.dart';

/// A list whose [LockCard]s leave at its ends instead of being cut there: past
/// where the list rests, a card slows down, shrinks a little and fades, glass
/// and text together, and is gone before it reaches the viewport's edge.
///
/// The viewport is [room] longer than the list at both ends.
class LockCardList extends StatelessWidget {
  const LockCardList({
    required this.controller,
    required this.room,
    required this.delegate,
    this.physics,
    this.reverse = false,
    this.onCardsMoved,
    super.key,
  });

  final ScrollController controller;
  final double room;

  /// Without repaint boundaries, keep-alives or semantic indexes: a card is the
  /// sliver's own child.
  final SliverChildDelegate delegate;
  final ScrollPhysics? physics;
  final bool reverse;

  /// Called after each layout: cards move without painting again.
  final VoidCallback? onCardsMoved;

  @override
  Widget build(BuildContext context) => Scrollable(
    controller: controller,
    physics: physics,
    axisDirection: reverse ? AxisDirection.up : AxisDirection.down,
    viewportBuilder: (context, offset) => Viewport(
      axisDirection: reverse ? AxisDirection.up : AxisDirection.down,
      offset: offset,
      slivers: [
        SliverPadding(
          padding: EdgeInsets.symmetric(vertical: room),
          sliver: _LockCardSliver(
            delegate: delegate,
            offset: offset,
            room: room,
            onCardsMoved: onCardsMoved,
          ),
        ),
      ],
    ),
  );
}

class _LockCardSliver extends SliverMultiBoxAdaptorWidget {
  const _LockCardSliver({
    required super.delegate,
    required this.offset,
    required this.room,
    required this.onCardsMoved,
  });

  final ViewportOffset offset;
  final double room;
  final VoidCallback? onCardsMoved;

  @override
  _RenderLockCardSliver createRenderObject(BuildContext context) =>
      _RenderLockCardSliver(
        childManager: context as SliverMultiBoxAdaptorElement,
        offset: offset,
        room: room,
        onCardsMoved: onCardsMoved,
      );

  @override
  void updateRenderObject(
    BuildContext context,
    _RenderLockCardSliver renderObject,
  ) {
    renderObject
      ..offset = offset
      ..room = room
      ..onCardsMoved = onCardsMoved;
  }
}

class _RenderLockCardSliver extends RenderSliverList {
  _RenderLockCardSliver({
    required super.childManager,
    required this._offset,
    required this._room,
    required this.onCardsMoved,
  });

  VoidCallback? onCardsMoved;

  // The viewport lays out again when it scrolls.
  ViewportOffset _offset;
  set offset(ViewportOffset value) {
    if (value == _offset) return;
    _offset = value;
    markNeedsLayout();
  }

  double _room;
  set room(double value) {
    if (value == _room) return;
    _room = value;
    markNeedsLayout();
  }

  @override
  void performLayout() {
    super.performLayout();
    final start = _offset.pixels;
    final end = start + constraints.viewportMainAxisExtent - 2.0 * _room;
    final up = axisDirectionIsReversed(constraints.axisDirection);
    for (var child = firstChild; child != null; child = childAfter(child)) {
      if (child is! _RenderLockCard) continue;
      final top = childScrollOffset(child)!;
      // One taller than the list is whole while it fills it.
      final over = math.max(0.0, child.size.height - (end - start));
      final before = start - top - over;
      final after = top + child.size.height - over - end;
      final past = math.max(before, after);
      child.place(past, atTop: (before >= after) != up, room: _room);
    }
    onCardsMoved?.call();
  }
}

/// A child of [LockCardList]: a card and the space below it.
class LockCard extends StatefulWidget {
  const LockCard({required this.builder, super.key});

  /// Given how much of the card shows. A layer around live glass would leave
  /// its blur nothing to read, so the card fades itself.
  final Widget Function(BuildContext context, Animation<double> shown) builder;

  @override
  State<LockCard> createState() => _LockCardState();
}

class _LockCardState extends State<LockCard> {
  final _amount = ValueNotifier(1.0);
  late final _shown = Animation.fromValueListenable(_amount);

  @override
  void dispose() {
    _amount.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => _LockCardBox(
    shown: _amount,
    child: Builder(builder: (context) => widget.builder(context, _shown)),
  );
}

class _LockCardBox extends SingleChildRenderObjectWidget {
  const _LockCardBox({required this.shown, required super.child});

  final ValueNotifier<double> shown;

  @override
  _RenderLockCard createRenderObject(BuildContext context) =>
      _RenderLockCard(shown);
}

class _RenderLockCard extends RenderProxyBox {
  _RenderLockCard(this._shown);

  final ValueNotifier<double> _shown;

  static const _leftScale = 0.9;

  double _shift = 0.0;
  double _scale = 1.0;
  bool _atTop = true;

  /// The card has scrolled [past] pixels over an end of the list. It takes
  /// `2 * room` of them to go [room] far and vanish: it starts at the list's
  /// speed and slows to a stop.
  void place(double past, {required bool atTop, required double room}) {
    final gone = room <= 0.0 ? 0.0 : (past / (2.0 * room)).clamp(0.0, 1.0);
    final shift = past <= 0.0 || room <= 0.0
        ? 0.0
        : past - room * gone * (2.0 - gone);
    final signed = atTop ? shift : -shift;
    final scale = 1.0 - (1.0 - _leftScale) * gone;
    if (signed != _shift || scale != _scale) {
      _shift = signed;
      _scale = scale;
      _atTop = atTop;
      markNeedsPaint();
      markNeedsSemanticsUpdate();
    }
    _shown.value = 1.0 - Curves.easeInOut.transform(gone);
  }

  Matrix4? get _transform {
    if (_shift == 0.0) return null;
    final x = size.width / 2.0;
    final y = _atTop ? 0.0 : size.height;
    return Matrix4.translationValues(x, y + _shift, 0.0)
      ..scaleByDouble(_scale, _scale, 1.0, 1.0)
      ..translateByDouble(-x, -y, 0.0, 1.0);
  }

  @override
  void applyPaintTransform(RenderBox child, Matrix4 transform) {
    final own = _transform;
    if (own != null) transform.multiply(own);
  }

  @override
  bool hitTestChildren(BoxHitTestResult result, {required Offset position}) =>
      _shown.value > 0.0 &&
      result.addWithPaintTransform(
        transform: _transform,
        position: position,
        hitTest: (result, position) =>
            super.hitTestChildren(result, position: position),
      );

  @override
  void paint(PaintingContext context, Offset offset) {
    if (_shown.value == 0.0) return;
    final own = _transform;
    if (own == null) {
      layer = null;
      super.paint(context, offset);
      return;
    }
    layer = context.pushTransform(
      needsCompositing,
      offset,
      own,
      super.paint,
      oldLayer: layer is TransformLayer ? layer! as TransformLayer : null,
    );
  }
}
