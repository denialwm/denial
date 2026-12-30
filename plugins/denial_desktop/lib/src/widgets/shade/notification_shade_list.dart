import 'dart:math' as math;

import 'package:flutter/rendering.dart';
import 'package:flutter/widgets.dart';

import '../notification_banner.dart' show NotificationReveal;
import 'shade_backdrop_scene.dart';

/// A normal, lazily laid-out list with expansion-aware vertical positions.
/// [progress] compresses vertical spacing without cropping the cards;
/// [entrance] invalidates the cached silhouettes while descendant rows run
/// their ColorOS alpha/scale/spacing reveal. Neither animation rebuilds or
/// resizes notification cards or scroll extent.
///
/// Rows that overlap while the stack compresses stack by direction: opening
/// from closed, each row lies over the ones below it; closing from open, the
/// last row lies on top, so the stack gathers upward under it. The order only
/// changes at rest, fully closed, or open, where no rows overlap but a group's
/// cards as they come out from behind its first.
///
/// Scrolled, a card goes away beneath the list's top edge and stays clear of
/// the header above it: it keeps its rounded top there while what it says
/// moves on under it, and the last [fadeExtent] of it fades ([NotificationShadeRow]).
class NotificationShadeList extends SliverList {
  const NotificationShadeList({
    required super.delegate,
    required this.progress,
    required this.entrance,
    required this.fadeExtent,
    this.opaqueRows = false,
    this.onRowsMoved,
    super.key,
  });

  final Animation<double> progress;
  final Animation<double> entrance;
  final double fadeExtent;

  /// The rows paint opaque material. Once [entrance] has revealed them they
  /// hide one another by paint order alone, without per-row clips.
  final bool opaqueRows;

  /// Called whenever rows may have moved without this list repainting them:
  /// after a layout, and for a descendant transform such as a dismissal.
  /// Retained glass slices in the rows follow through it.
  final VoidCallback? onRowsMoved;

  /// Descendant paint transforms (for example a sideways dismissal) also move
  /// the silhouette, even when a retained row does not repaint this sliver.
  static void invalidateOcclusion(BuildContext context) {
    final list = context
        .findAncestorRenderObjectOfType<_RenderNotificationShadeList>();
    list?.markNeedsPaint();
    list?.onRowsMoved?.call();
  }

  @override
  RenderSliverList createRenderObject(BuildContext context) =>
      _RenderNotificationShadeList(
          progress,
          entrance,
          childManager: context as SliverMultiBoxAdaptorElement,
        )
        ..fadeExtent = fadeExtent
        ..opaqueRows = opaqueRows
        ..onRowsMoved = onRowsMoved;

  @override
  void updateRenderObject(
    BuildContext context,
    covariant RenderSliverList renderObject,
  ) {
    (renderObject as _RenderNotificationShadeList)
      ..progress = progress
      ..entrance = entrance
      ..fadeExtent = fadeExtent
      ..opaqueRows = opaqueRows
      ..onRowsMoved = onRowsMoved;
  }
}

class _RenderNotificationShadeList extends RenderSliverList {
  _RenderNotificationShadeList(
    this._progress,
    this._entrance, {
    required super.childManager,
  });

  /// The list [inside] is in, and the row of it.
  static (_RenderNotificationShadeList?, RenderObject) of(RenderObject inside) {
    var row = inside;
    var ancestor = inside.parent;
    while (ancestor != null && ancestor is! _RenderNotificationShadeList) {
      row = ancestor;
      ancestor = ancestor.parent;
    }
    return (ancestor as _RenderNotificationShadeList?, row);
  }

  Animation<double> _progress;
  Animation<double> _entrance;
  VoidCallback? onRowsMoved;
  bool _opaqueRows = false;
  set opaqueRows(bool value) {
    if (value == _opaqueRows) return;
    _opaqueRows = value;
    markNeedsPaint();
  }

  double _fadeExtent = 0;
  set fadeExtent(double value) {
    if (value == _fadeExtent) return;
    _fadeExtent = value;
    markNeedsLayout();
  }

  final _surfaces = <_RenderNotificationShadeSurface>{};
  final _shown = <RenderObject, ValueNotifier<double>>{};
  final _clips = <RenderBox, LayerHandle<ClipPathLayer>>{};
  final _edges = <RenderBox, LayerHandle<ClipRRectLayer>>{};
  List<_NotificationPaintRow>? _cachedRows;
  RenderShadeBackdropScene? _scene;
  double _exitExtent = 0;
  double _restingOpen = 0;
  bool _closing = false;

  @override
  void markNeedsPaint() {
    _cachedRows = null;
    super.markNeedsPaint();
    if (_scene?.attached ?? false) _scene!.markNeedsPaint();
  }

  @override
  void performLayout() {
    super.performLayout();
    _exitExtent = 0;
    final live = <RenderBox>{};
    for (var child = firstChild; child != null; child = childAfter(child)) {
      live.add(child);
      final y = super.childMainAxisPosition(child);
      if (y < constraints.remainingPaintExtent &&
          y + child.size.height > 0 &&
          child.size.height > _exitExtent) {
        _exitExtent = child.size.height;
      }
      final left = y + child.size.height;
      final fade = math.min(_fadeExtent, child.size.height);
      _shown[child]?.value = y >= 0 || left >= fade
          ? 1.0
          : Curves.easeInOut.transform(math.max(0.0, left / fade));
    }
    _dropLayers((child) => !live.contains(child));
    _cachedRows = null;
    onRowsMoved?.call();
  }

  @override
  bool paintsChild(RenderBox child) {
    if (!super.paintsChild(child) || !child.hasSize) return false;
    final y = super.childMainAxisPosition(child);
    return y < constraints.remainingPaintExtent && y + child.size.height > 0;
  }

  @override
  void dispose() {
    _dropLayers((_) => true);
    super.dispose();
  }

  void _dropLayers(bool Function(RenderBox child) gone) {
    for (final layers in [_clips, _edges]) {
      layers.removeWhere((child, layer) {
        if (!gone(child)) return false;
        layer.layer = null;
        return true;
      });
    }
  }

  set progress(Animation<double> value) {
    if (identical(value, _progress)) return;
    if (attached) _progress.removeListener(_motionChanged);
    _progress = value;
    if (attached) _progress.addListener(_motionChanged);
    _motionChanged();
  }

  set entrance(Animation<double> value) {
    if (identical(value, _entrance)) return;
    if (attached) _entrance.removeListener(_motionChanged);
    _entrance = value;
    if (attached) _entrance.addListener(_motionChanged);
    _motionChanged();
  }

  double get _open => _progress.value.clamp(0.0, 1.0);

  /// Open, only the cards of a group that opens or closes overlap: they come
  /// out from behind its first.
  bool get _lastOnTop => _closing && _open < 1;

  // Complete the row exit before the shade itself reaches zero. Stopping at
  // exactly one row height leaves a visible strip pinned to the screen edge
  // until the enclosing shade is removed.
  static const double _exitTravel = 1.2;

  /// How far a closed row sits above its list: past the top of the screen,
  /// so rows leave over the header rather than stopping below it. It is the
  /// list's live distance from the screen top, so the shade's own motion
  /// cannot leave a row on screen.
  double get _exitDistance {
    final toScreen = Matrix4.tryInvert(getTransformTo(null));
    final screenTop = toScreen == null
        ? 0.0
        : MatrixUtils.transformPoint(toScreen, Offset.zero).dy;
    return math.max(0.0, -screenTop) + _exitExtent * _exitTravel;
  }

  @override
  void attach(PipelineOwner owner) {
    super.attach(owner);
    RenderObject? ancestor = parent;
    while (ancestor != null && ancestor is! RenderShadeBackdropScene) {
      ancestor = ancestor.parent;
    }
    _scene = ancestor as RenderShadeBackdropScene?;
    _restingOpen = _open;
    _progress.addListener(_motionChanged);
    _entrance.addListener(_motionChanged);
  }

  @override
  void detach() {
    _progress.removeListener(_motionChanged);
    _entrance.removeListener(_motionChanged);
    _scene = null;
    super.detach();
  }

  void _motionChanged() {
    final open = _open;
    if (_restingOpen >= 1 && open < 1) {
      _closing = true;
    } else if (_restingOpen <= 0 && open > 0) {
      _closing = false;
    }
    _restingOpen = open;
    markNeedsPaint();
    markNeedsSemanticsUpdate();
  }

  double _mainAxisPosition(double baseY, double open, double exitDistance) {
    final base = baseY * open;
    return open >= 1 ? base : base - exitDistance * (1 - open);
  }

  @override
  double childMainAxisPosition(RenderBox child) {
    final open = _open;
    return _mainAxisPosition(
      super.childMainAxisPosition(child),
      open,
      open >= 1 ? 0.0 : _exitDistance,
    );
  }

  @override
  double childCrossAxisPosition(RenderBox child) => 0;

  List<_NotificationPaintRow> _paintRows() {
    // This shell list always runs downward. Keep the standard sliver's layout,
    // scroll extent and visible-child selection; only its paint regions differ.
    assert(constraints.axisDirection == AxisDirection.down);
    assert(constraints.growthDirection == GrowthDirection.forward);
    if (_cachedRows != null) return _cachedRows!;
    final open = _open;
    final exitDistance = open >= 1 ? 0.0 : _exitDistance;
    // Even the last row is still above the screen. They all but coincide
    // there, which leaves no shape to cut from another.
    if (open < 1 &&
        open * (constraints.remainingPaintExtent + exitDistance) <=
            _exitExtent * (_exitTravel - 1)) {
      return _cachedRows = const [];
    }
    final rows = <_NotificationPaintRow>[];
    final byChild = <RenderObject, _NotificationPaintRow>{};
    for (var child = firstChild; child != null; child = childAfter(child)) {
      final baseY = super.childMainAxisPosition(child);
      if (baseY >= constraints.remainingPaintExtent ||
          baseY + child.size.height <= 0) {
        continue;
      }
      final row = _NotificationPaintRow(
        child,
        Offset(
          childCrossAxisPosition(child),
          _mainAxisPosition(baseY, open, exitDistance),
        ),
      );
      rows.add(row);
      byChild[child] = row;
    }
    if (constraints.scrollOffset > 0) {
      // The edge moves with the rows as the shade closes.
      _cutAtEdge(byChild, _mainAxisPosition(0, open, exitDistance));
    }
    // Opaque rows need no silhouettes once fully revealed: each one covers
    // whatever it overlaps, and only scene occluders still cut them.
    final rowsOcclude = !_opaqueRows || _entrance.value < 1;
    for (final surface
        in rowsOcclude
            ? _surfaces
            : const <_RenderNotificationShadeSurface>{}) {
      final row = byChild[surface._row];
      if (row == null || !surface.hasSize || surface.size.isEmpty) continue;
      row.silhouettes.add(
        surface.shape.transform(surface.getTransformTo(this).storage),
      );
    }
    // From the top of the stack down, each row subtracts only the silhouettes
    // above it that reach it, usually just its neighbor while the stack
    // compresses, so the boolean work stays linear in the row count. Non-zero
    // winding represents their union. A row that nothing reaches paints
    // without a clip.
    final covers = <(Path, Rect)>[
      for (final path in _scene?.occludersFor(this) ?? const <Path>[])
        (path, path.getBounds()),
    ];
    for (final row in _lastOnTop ? rows.reversed : rows) {
      final bounds = row.bounds;
      Path? covering;
      for (final (path, coverBounds) in covers) {
        if (!coverBounds.overlaps(bounds)) continue;
        (covering ??= Path()).addPath(path, Offset.zero);
      }
      if (covering != null) {
        row.visible = Path.combine(
          PathOperation.difference,
          Path()..addRect(bounds),
          covering,
        );
      }
      for (final silhouette in row.silhouettes) {
        covers.add((silhouette, silhouette.getBounds()));
      }
    }
    _cachedRows = rows;
    return rows;
  }

  /// Gives the rows that reach above [top] what shows of them below it, a card
  /// with its rounded corners.
  void _cutAtEdge(
    Map<RenderObject, _NotificationPaintRow> byChild,
    double top,
  ) {
    for (final row in byChild.values) {
      if (row.offset.dy < top) {
        row.edge = RRect.fromRectAndRadius(
          Rect.fromLTRB(
            0,
            top,
            constraints.crossAxisExtent,
            math.max(top, row.bounds.bottom),
          ),
          Radius.zero,
        );
      }
    }
    for (final surface in _surfaces) {
      final row = byChild[surface._row];
      if (row == null || !surface.hasSize || surface.size.isEmpty) continue;
      final card = MatrixUtils.transformRect(
        surface.getTransformTo(this),
        Offset.zero & surface.size,
      );
      if (card.top >= top) continue;
      final radius = surface.radius;
      row.edge = RRect.fromRectAndCorners(
        Rect.fromLTRB(
          card.left,
          top,
          card.right,
          math.max(top, row.bounds.bottom),
        ),
        topLeft: radius.topLeft,
        topRight: radius.topRight,
      );
    }
  }

  @override
  void paint(PaintingContext context, Offset offset) {
    if (_open <= 0) return;
    final rows = _paintRows();
    for (final row in _lastOnTop ? rows : rows.reversed) {
      final edge = row.edge;
      if (edge == null) {
        _paintRow(context, offset, row);
        continue;
      }
      if (edge.height <= 0) continue;
      final layer = _edges.putIfAbsent(
        row.child,
        () => LayerHandle<ClipRRectLayer>(),
      );
      layer.layer = context.pushClipRRect(
        needsCompositing,
        offset,
        edge.outerRect,
        edge,
        (context, offset) => _paintRow(context, offset, row),
        oldLayer: layer.layer,
      );
    }
  }

  void _paintRow(
    PaintingContext context,
    Offset offset,
    _NotificationPaintRow row,
  ) {
    final visible = row.visible;
    if (visible == null) {
      context.paintChild(row.child, offset + row.offset);
    } else if (!visible.getBounds().isEmpty) {
      final clip = _clips.putIfAbsent(
        row.child,
        () => LayerHandle<ClipPathLayer>(),
      );
      clip.layer = context.pushClipPath(
        needsCompositing,
        offset,
        row.bounds,
        visible,
        (context, offset) => context.paintChild(row.child, offset + row.offset),
        oldLayer: clip.layer,
      );
    }
  }

  @override
  bool hitTestChildren(
    SliverHitTestResult result, {
    required double mainAxisPosition,
    required double crossAxisPosition,
  }) {
    if (_open <= 0) return false;
    final point = Offset(crossAxisPosition, mainAxisPosition);
    final boxResult = BoxHitTestResult.wrap(result);
    final rows = _paintRows();
    for (final row in _lastOnTop ? rows.reversed : rows) {
      if (row.visible != null && !row.visible!.contains(point)) continue;
      if (hitTestBoxChild(
        boxResult,
        row.child,
        mainAxisPosition: mainAxisPosition,
        crossAxisPosition: crossAxisPosition,
      )) {
        return true;
      }
    }
    return false;
  }
}

class _NotificationPaintRow {
  _NotificationPaintRow(this.child, this.offset);

  final RenderBox child;
  final Offset offset;
  final silhouettes = <Path>[];
  Path? visible;

  /// What of it is below the top edge, where it reaches above that.
  RRect? edge;
  Rect get bounds {
    var bounds = child.paintBounds.shift(offset);
    for (final silhouette in silhouettes) {
      bounds = bounds.expandToInclude(silhouette.getBounds());
    }
    return bounds;
  }
}

/// A row of a [NotificationShadeList]: [reveal] brings it in, and the list's top
/// edge fades it as it goes away there.
class NotificationShadeRow extends StatefulWidget {
  const NotificationShadeRow({
    required this.reveal,
    required this.child,
    super.key,
  });

  final Animation<double> reveal;
  final Widget child;

  @override
  State<NotificationShadeRow> createState() => _NotificationShadeRowState();
}

class _NotificationShadeRowState extends State<NotificationShadeRow> {
  final _shown = ValueNotifier(1.0);
  late Animation<double> _reveal = _revealed();

  Animation<double> _revealed() =>
      AnimationMin(widget.reveal, Animation.fromValueListenable(_shown));

  @override
  void didUpdateWidget(NotificationShadeRow oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (!identical(oldWidget.reveal, widget.reveal)) _reveal = _revealed();
  }

  @override
  void dispose() {
    _shown.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => _NotificationShadeRowBox(
    shown: _shown,
    child: NotificationReveal(reveal: _reveal, child: widget.child),
  );
}

class _NotificationShadeRowBox extends SingleChildRenderObjectWidget {
  const _NotificationShadeRowBox({required this.shown, required super.child});

  final ValueNotifier<double> shown;

  @override
  RenderObject createRenderObject(BuildContext context) =>
      _RenderNotificationShadeRow(shown);
}

/// The list lays the row out and sets [shown], as nothing inside it knows how
/// far it has scrolled.
class _RenderNotificationShadeRow extends RenderProxyBox {
  _RenderNotificationShadeRow(this.shown);

  final ValueNotifier<double> shown;
  _RenderNotificationShadeList? _owner;
  RenderObject? _row;

  @override
  void attach(PipelineOwner owner) {
    super.attach(owner);
    final (list, row) = _RenderNotificationShadeList.of(this);
    _owner = list;
    _row = row;
    list?._shown[row] = shown;
  }

  @override
  void detach() {
    if (_owner?._shown[_row] == shown) _owner?._shown.remove(_row);
    _owner = null;
    _row = null;
    super.detach();
  }
}

/// Marks the actual rounded card, excluding row gutters and external controls.
/// Its transform includes both the stack motion and a sideways dismissal.
class NotificationShadeSurface extends SingleChildRenderObjectWidget {
  const NotificationShadeSurface({
    required super.child,
    required this.borderRadius,
    super.key,
  });

  final BorderRadius borderRadius;

  @override
  RenderObject createRenderObject(BuildContext context) =>
      _RenderNotificationShadeSurface(borderRadius);

  @override
  void updateRenderObject(
    BuildContext context,
    covariant RenderObject renderObject,
  ) {
    (renderObject as _RenderNotificationShadeSurface).radius = borderRadius;
  }
}

class _RenderNotificationShadeSurface extends RenderProxyBox {
  _RenderNotificationShadeSurface(this._radius);

  BorderRadius _radius;
  _RenderNotificationShadeList? _owner;
  RenderObject? _row;
  Path? _shape;
  Path get shape =>
      _shape ??= Path()..addRRect(radius.toRRect(Offset.zero & size));

  @override
  void performLayout() {
    super.performLayout();
    _shape = null;
    _owner?.markNeedsPaint();
  }

  BorderRadius get radius => _radius;
  set radius(BorderRadius value) {
    if (_radius == value) return;
    _radius = value;
    _shape = null;
    _owner?.markNeedsPaint();
  }

  @override
  void attach(PipelineOwner owner) {
    super.attach(owner);
    final (list, row) = _RenderNotificationShadeList.of(this);
    _owner = list;
    _row = row;
    _owner?._surfaces.add(this);
    _owner?.markNeedsPaint();
  }

  @override
  void detach() {
    final owner = _owner;
    owner?._surfaces.remove(this);
    if (owner?.attached ?? false) owner!.markNeedsPaint();
    _owner = null;
    _row = null;
    super.detach();
  }
}
