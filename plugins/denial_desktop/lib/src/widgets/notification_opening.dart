import 'dart:async' show scheduleMicrotask;
import 'dart:ui' show PointerDeviceKind, lerpDouble;

import 'package:flutter/gestures.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/widgets.dart';

import 'package:denial_flutter_sdk/motion.dart';

/// How far open a notification's details or a stacked group are, from closed
/// at 0 to open at 1. Its [NotificationPart]s tell it how much taller they
/// get, so a finger moves it by just as much as the finger moves.
class NotificationOpening {
  NotificationOpening({
    required TickerProvider vsync,
    required this.onChanged,
    bool open = false,
  }) : _open = open,
       _controller = AnimationController(vsync: vsync, value: open ? 1 : 0);

  /// It began to move, came to rest, or turned around.
  final VoidCallback onChanged;
  final AnimationController _controller;

  /// How much taller each part is open than closed.
  final _growth = <Object, double>{};

  Animation<double> get progress => _controller;

  /// Where it rests, or is on its way to. A finger changes it on letting go.
  bool get open => _open;
  bool _open;

  bool get moving => _moving;
  bool _moving = false;

  double _from = 0;
  double _waiting = 0;
  bool _disposed = false;

  double get _travel =>
      _growth.values.fold(0, (total, growth) => total + growth);

  /// Opens or closes it from where it is, at the finger's [velocity].
  void settle({
    required bool open,
    required bool animate,
    double velocity = 0,
  }) {
    if (_disposed) return;
    _open = open;
    if (!animate) {
      _controller.value = open ? 1 : 0;
      _moving = false;
      onChanged();
      return;
    }
    _moving = true;
    final travel = _travel;
    // Never completes once something else moves it, or it is disposed.
    springTo(
      _controller,
      open ? 1 : 0,
      velocity: travel > 0 ? velocity / travel : 0,
      telemetryLabel: 'notification_opening',
    ).then((_) {
      _moving = false;
      onChanged();
    });
    onChanged();
  }

  /// A finger takes hold of it.
  void hold() {
    if (_disposed) return;
    _controller.stop();
    _from = _controller.value;
    _waiting = 0;
    _moving = true;
    onChanged();
  }

  /// The finger moved, down for more. Returns what was left of [distance] once
  /// it was all the way open or closed.
  double slide(double distance) {
    _waiting += distance;
    final travel = _travel;
    // Its parts are laid out in the frame after it was taken.
    if (travel <= 0 || _disposed) return 0;
    final next = _controller.value + _waiting / travel;
    _waiting = 0;
    final reached = next.clamp(0.0, 1.0);
    _controller.value = reached;
    return (next - reached) * travel;
  }

  /// Whether it ends up open if the finger lets go of it now.
  bool opensAt(double velocity) {
    if (velocity.abs() >= _flick) return velocity > 0;
    final travel = _travel;
    final moved = (_controller.value - _from) * travel;
    final enough = travel / 2 < _far ? travel / 2 : _far;
    return moved.abs() >= enough && moved != 0 ? moved > 0 : _open;
  }

  static const _flick = 300.0;
  static const _far = 48.0;

  void dispose() {
    _disposed = true;
    _controller.dispose();
  }
}

/// How a [NotificationPart] gets from closed to open.
enum NotificationPartMotion {
  /// Open it begins as it does closed: it only reaches further down.
  grow,

  /// One look gives way to the other in place.
  fade,

  /// It comes out from behind what is above it in its list.
  emerge,
}

/// A part of a notification or of its group that is another height open than
/// closed: at rest the one it has, and both while [opening] moves it.
class NotificationPart
    extends
        SlottedMultiChildRenderObjectWidget<NotificationPartSide, RenderBox> {
  const NotificationPart({
    required this.id,
    this.opening,
    this.closed,
    this.open,
    this.motion = NotificationPartMotion.grow,
    super.key,
  });

  /// Its own among the parts [opening] moves.
  final Object id;

  /// Only while it moves.
  final NotificationOpening? opening;
  final Widget? closed;
  final Widget? open;
  final NotificationPartMotion motion;

  @override
  Iterable<NotificationPartSide> get slots => NotificationPartSide.values;

  @override
  Widget? childForSlot(NotificationPartSide slot) => switch (slot) {
    NotificationPartSide.closed => closed,
    NotificationPartSide.open => open,
  };

  @override
  SlottedContainerRenderObjectMixin<NotificationPartSide, RenderBox>
  createRenderObject(BuildContext context) =>
      _RenderNotificationPart(id, opening, motion);

  @override
  void updateRenderObject(
    BuildContext context,
    covariant SlottedContainerRenderObjectMixin<NotificationPartSide, RenderBox>
    renderObject,
  ) {
    (renderObject as _RenderNotificationPart)
      ..id = id
      ..opening = opening
      ..motion = motion;
  }
}

/// The two heights of a [NotificationPart].
enum NotificationPartSide { closed, open }

class _RenderNotificationPart extends RenderBox
    with SlottedContainerRenderObjectMixin<NotificationPartSide, RenderBox> {
  _RenderNotificationPart(this._id, this._opening, this._motion);

  final _clip = LayerHandle<ClipRectLayer>();
  final _closedFade = LayerHandle<OpacityLayer>();
  final _openFade = LayerHandle<OpacityLayer>();
  bool _fading = false;

  Object _id;
  set id(Object value) {
    if (value == _id) return;
    _id = value;
    markNeedsLayout();
  }

  NotificationOpening? _opening;
  set opening(NotificationOpening? value) {
    if (identical(value, _opening)) return;
    if (attached) {
      _opening?.progress.removeListener(_moved);
      value?.progress.addListener(_moved);
    }
    _opening = value;
    _moved();
  }

  NotificationPartMotion _motion;
  set motion(NotificationPartMotion value) {
    if (value == _motion) return;
    _motion = value;
    _moved();
  }

  RenderBox? get _closed => childForSlot(NotificationPartSide.closed);
  RenderBox? get _open => childForSlot(NotificationPartSide.open);

  double get _progress => _opening?.progress.value ?? (_open == null ? 0 : 1);

  /// The side that counts for a touch or a screen reader.
  RenderBox? get _current =>
      _progress < 0.5 && _opening != null ? _closed ?? _open : _open ?? _closed;

  @override
  Iterable<RenderBox> get children => [?_closed, ?_open];

  void _moved() {
    final progress = _progress;
    final fading =
        _motion == NotificationPartMotion.fade && progress > 0 && progress < 1;
    if (fading != _fading) {
      _fading = fading;
      markNeedsCompositingBitsUpdate();
    }
    markNeedsLayout();
  }

  @override
  bool get alwaysNeedsCompositing => _fading;

  @override
  void attach(PipelineOwner owner) {
    super.attach(owner);
    _opening?.progress.addListener(_moved);
  }

  @override
  void detach() {
    _opening?.progress.removeListener(_moved);
    super.detach();
  }

  @override
  void dispose() {
    _clip.layer = null;
    _closedFade.layer = null;
    _openFade.layer = null;
    super.dispose();
  }

  @override
  void performLayout() {
    final width = constraints.maxWidth;
    final inner = BoxConstraints.tightFor(width: width);
    double heightOf(RenderBox? side) {
      if (side == null) return 0;
      side.layout(inner, parentUsesSize: true);
      return side.size.height;
    }

    final closed = heightOf(_closed);
    final open = heightOf(_open);
    _opening?._growth[_id] = open - closed;
    final height = lerpDouble(closed, open, _progress)!;
    size = constraints.constrain(Size(width, height));
    if (_open case final side?) {
      (side.parentData! as BoxParentData).offset = Offset(
        0,
        _motion == NotificationPartMotion.emerge ? size.height - open : 0,
      );
    }
  }

  @override
  void paint(PaintingContext context, Offset offset) {
    if (size.height <= 0) return;
    final progress = _progress;
    if (progress <= 0 || progress >= 1) {
      _clip.layer = null;
      _closedFade.layer = null;
      _openFade.layer = null;
      if (progress <= 0 ? _closed : _open case final side?) {
        context.paintChild(side, offset);
      }
      return;
    }
    if (_motion == NotificationPartMotion.emerge) {
      if (_open case final side?) {
        context.paintChild(
          side,
          offset + (side.parentData! as BoxParentData).offset,
        );
      }
      return;
    }
    _clip.layer = context.pushClipRect(
      needsCompositing,
      offset,
      Offset.zero & size,
      _paintSides,
      oldLayer: _clip.layer,
    );
  }

  void _paintSides(PaintingContext context, Offset offset) {
    if (_motion == NotificationPartMotion.grow) {
      if (_open ?? _closed case final side?) context.paintChild(side, offset);
      return;
    }
    void fade(
      RenderBox? side,
      LayerHandle<OpacityLayer> layer,
      double opacity,
    ) {
      if (side == null) return;
      layer.layer = context.pushOpacity(
        offset,
        (opacity * 255).round(),
        (context, offset) => context.paintChild(side, offset),
        oldLayer: layer.layer,
      );
    }

    fade(_closed, _closedFade, 1 - _progress);
    fade(_open, _openFade, _progress);
  }

  @override
  bool hitTestChildren(BoxHitTestResult result, {required Offset position}) {
    final side = _current;
    if (side == null) return false;
    return result.addWithPaintOffset(
      offset: (side.parentData! as BoxParentData).offset,
      position: position,
      hitTest: (result, position) => side.hitTest(result, position: position),
    );
  }

  @override
  void visitChildrenForSemantics(RenderObjectVisitor visitor) {
    if (_current case final side?) visitor(side);
  }
}

/// Where a card shows, as far as a finger that slides it open or closed goes.
class NotificationSliding {
  const NotificationSliding({
    this.opens = _always,
    this.closes = _anywhere,
    this.past,
    this.onHeld,
  });

  static bool _always() => true;
  static bool _anywhere(RenderBox card) => true;

  /// Whether a slide down opens a card now, and is not the list's.
  final bool Function() opens;

  /// Whether a slide up closes the open one at [card], and is not the list's.
  final bool Function(RenderBox card) closes;

  /// What the rest of a slide moves once it has closed what it was on.
  final Drag? Function(DragStartDetails details)? past;

  /// A finger took hold of a card, or let go of it.
  final ValueChanged<bool>? onHeld;
}

/// Lets a finger slide what [hold] gives it open and closed. A slide neither
/// way is left to whatever is behind: the list, the shade, a dismissal.
class NotificationSlide extends StatefulWidget {
  const NotificationSlide({
    required this.sliding,
    required this.isOpen,
    required this.hold,
    required this.onSettle,
    required this.child,
    super.key,
  });

  /// Null where nothing slides.
  final NotificationSliding? sliding;

  final bool isOpen;

  /// Null for what cannot open.
  final NotificationOpening Function()? hold;
  final void Function(NotificationOpening opening, bool open, double velocity)?
  onSettle;
  final Widget child;

  @override
  State<NotificationSlide> createState() => _NotificationSlideState();
}

class _NotificationSlideState extends State<NotificationSlide> {
  NotificationOpening? _opening;
  Drag? _past;

  bool _wants(double distance) {
    final sliding = widget.sliding;
    if (sliding == null || widget.hold == null) return false;
    if (!widget.isOpen) return distance > 0 && sliding.opens();
    return distance < 0 &&
        sliding.closes(context.findRenderObject()! as RenderBox);
  }

  void _start(DragStartDetails details) {
    _opening = widget.hold?.call()?..hold();
    widget.sliding?.onHeld?.call(true);
  }

  void _update(DragUpdateDetails details) {
    final past = _past;
    if (past != null) {
      past.update(details);
      return;
    }
    final rest = _opening?.slide(details.delta.dy) ?? 0;
    if (rest >= 0) return;
    _past = widget.sliding?.past?.call(
      DragStartDetails(
        sourceTimeStamp: details.sourceTimeStamp,
        globalPosition: details.globalPosition,
        localPosition: details.localPosition,
        kind: details.kind,
      ),
    );
    _past?.update(
      DragUpdateDetails(
        sourceTimeStamp: details.sourceTimeStamp,
        delta: Offset(0, rest),
        primaryDelta: rest,
        globalPosition: details.globalPosition,
        localPosition: details.localPosition,
        kind: details.kind,
      ),
    );
  }

  void _end(DragEndDetails details) {
    _past?.end(details);
    _finish(_past == null ? details.primaryVelocity ?? 0 : 0);
  }

  void _cancel() {
    _past?.cancel();
    _finish(0);
  }

  void _finish(double velocity) {
    final opening = _opening;
    final closed = _past != null;
    _past = null;
    _opening = null;
    if (opening == null) return;
    widget.sliding?.onHeld?.call(false);
    widget.onSettle?.call(
      opening,
      !closed && opening.opensAt(velocity),
      velocity,
    );
  }

  @override
  void dispose() {
    _past?.cancel();
    // What it was on went from under the finger.
    if (_opening case final opening?) {
      final onHeld = widget.sliding?.onHeld;
      scheduleMicrotask(() {
        onHeld?.call(false);
        opening.settle(open: opening.open, animate: true);
      });
    }
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => RawGestureDetector(
    behavior: HitTestBehavior.opaque,
    gestures: {
      _SlideRecognizer: GestureRecognizerFactoryWithHandlers<_SlideRecognizer>(
        _SlideRecognizer.new,
        (recognizer) => recognizer
          ..gestureSettings = MediaQuery.maybeGestureSettingsOf(context)
          ..onlyAcceptDragOnThreshold = true
          ..wants = _wants
          ..onStart = _start
          ..onUpdate = _update
          ..onEnd = _end
          ..onCancel = _cancel,
      ),
    },
    child: widget.child,
  );
}

class _SlideRecognizer extends VerticalDragGestureRecognizer {
  bool Function(double distance)? wants;

  @override
  bool hasSufficientGlobalDistanceToAccept(
    PointerDeviceKind pointerDeviceKind,
    double? deviceTouchSlop,
  ) =>
      super.hasSufficientGlobalDistanceToAccept(
        pointerDeviceKind,
        deviceTouchSlop,
      ) &&
      (wants?.call(globalDistanceMoved) ?? false);
}

/// The stacked groups of a list on their way open or closed, by key.
class NotificationGroupOpenings {
  NotificationGroupOpenings({required this.vsync, required this.onChanged});

  final TickerProvider vsync;

  /// One began to move, came to rest or turned around: the list builds again.
  final VoidCallback onChanged;

  final _openings = <String, NotificationOpening>{};

  Iterable<String> get keys => _openings.keys;
  NotificationOpening? operator [](String group) => _openings[group];

  /// [group]'s, which rests [open] when nothing moves it yet.
  NotificationOpening of(String group, {required bool open}) =>
      _openings[group] ??= NotificationOpening(
        vsync: vsync,
        open: open,
        onChanged: () {
          if (!(_openings[group]?.moving ?? true)) {
            _openings.remove(group)!.dispose();
          }
          onChanged();
        },
      );

  /// The user's open groups went from [before] to [after]. Those that
  /// [stacks] no longer names have nothing left to close.
  void follow(
    Set<String> before,
    Set<String> after, {
    required bool Function(String group) stacks,
    required bool animate,
  }) {
    for (final group in {...before, ...after}) {
      final open = after.contains(group);
      if (open == before.contains(group)) continue;
      if (!animate || !stacks(group)) {
        _openings.remove(group)?.dispose();
        continue;
      }
      final opening = of(group, open: !open);
      // One a finger let go of is on its way already.
      if (opening.open != open || !opening.moving) {
        opening.settle(open: open, animate: true);
      }
    }
  }

  void dispose() {
    for (final opening in _openings.values) {
      opening.dispose();
    }
    _openings.clear();
  }
}
