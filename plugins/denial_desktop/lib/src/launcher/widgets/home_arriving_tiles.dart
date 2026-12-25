import 'dart:ui' as ui;

import 'package:flutter/rendering.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/theme_engine.dart';

import '../home_arrival.dart';
import '../home_interactions.dart';
import 'home_grid_page.dart';

/// The tiles of one page, each where the [HomeArrival] has it while home
/// arrives, and in its place otherwise.
class HomeArrivingTiles extends ConsumerWidget {
  const HomeArrivingTiles({super.key, required this.tiles});

  final List<HomeSlidingTile> tiles;

  @override
  Widget build(BuildContext context, WidgetRef ref) => _TileStack(
    arrival: ref.watch(homeArrivalProvider),
    restingPlace: HomeInteractionScope.of(context).restingPlace,
    screen: MediaQuery.sizeOf(context),
    devicePixelRatio: MediaQuery.devicePixelRatioOf(context),
    tiles: tiles,
  );
}

class _TileStack extends Stack {
  const _TileStack({
    required this.arrival,
    required this.restingPlace,
    required this.screen,
    required this.devicePixelRatio,
    required this.tiles,
  }) : super(clipBehavior: Clip.none, children: tiles);

  final HomeArrival arrival;
  final Offset Function(RenderBox box) restingPlace;
  final Size screen;
  final double devicePixelRatio;
  final List<HomeSlidingTile> tiles;

  List<HomeGridItem> get _items => [for (final tile in tiles) tile.item];

  @override
  RenderStack createRenderObject(BuildContext context) => _RenderTileStack(
    arrival,
    restingPlace,
    screen,
    devicePixelRatio,
    _items,
    textDirection: Directionality.maybeOf(context),
  );

  @override
  void updateRenderObject(
    BuildContext context,
    covariant _RenderTileStack renderObject,
  ) {
    super.updateRenderObject(context, renderObject);
    renderObject
      ..arrival = arrival
      ..restingPlace = restingPlace
      ..screen = screen
      ..devicePixelRatio = devicePixelRatio
      ..items = _items;
  }
}

/// While home arrives, the tiles are drawn from one picture of the page made
/// as it sets off: names have soft shadows, and drawing two dozen of them
/// turned and scaled on every frame is more than a phone's GPU has time for.
/// Widgets have surfaces of their own, which no picture can hold; they are
/// drawn live, each in a layer.
class _RenderTileStack extends RenderStack {
  _RenderTileStack(
    this._arrival,
    this.restingPlace,
    this.screen,
    this._devicePixelRatio,
    this.items, {
    super.textDirection,
  }) : super(clipBehavior: Clip.none);

  HomeArrival _arrival;
  set arrival(HomeArrival value) {
    if (identical(value, _arrival)) return;
    if (attached) {
      _arrival.removeListener(_step);
      value.addListener(_step);
    }
    _arrival = value;
    _step();
  }

  Offset Function(RenderBox box) restingPlace;
  Size screen;

  double _devicePixelRatio;
  set devicePixelRatio(double value) {
    if (value == _devicePixelRatio) return;
    _devicePixelRatio = value;
    markNeedsPaint();
  }

  /// What the children show, in their order.
  List<HomeGridItem> items;

  /// How far around its place a tile may draw: half the gap to the next.
  static const double _reach = HomeGridLayout.gridGap / 2;

  /// Whether the last frame was one of the arrival, with layers of its own.
  bool _arriving = false;

  @override
  bool get alwaysNeedsCompositing => _arriving;

  ui.Image? _picture;

  /// What of the page [_picture] shows.
  Rect _pictured = Rect.zero;
  bool _stepping = false;

  void _step() {
    final arriving = _arrival.motion != null;
    if (arriving != _arriving) {
      _arriving = arriving;
      markNeedsCompositingBitsUpdate();
    }
    if (!arriving) _dropPicture();
    _stepping = true;
    markNeedsPaint();
    _stepping = false;
  }

  /// Any repaint but the arrival's own means a tile looks different.
  @override
  void markNeedsPaint() {
    if (!_stepping) _dropPicture();
    super.markNeedsPaint();
  }

  void _dropPicture() {
    _picture?.dispose();
    _picture = null;
  }

  @override
  void attach(PipelineOwner owner) {
    super.attach(owner);
    _arrival.addListener(_step);
    _step();
  }

  @override
  void detach() {
    _arrival.removeListener(_step);
    super.detach();
  }

  @override
  void dispose() {
    _dropPicture();
    super.dispose();
  }

  Iterable<(HomeGridItem, RenderBox, Rect)> get _placed sync* {
    var child = firstChild;
    for (final item in items) {
      if (child == null) return;
      final place = child.parentData! as StackParentData;
      yield (item, child, place.offset & child.size);
      child = place.nextSibling;
    }
  }

  @override
  void paint(PaintingContext context, Offset offset) {
    final motion = _arrival.motion;
    if (motion == null) return super.paint(context, offset);
    final time = _arrival.time;
    final origin = restingPlace(this);
    final picture = _picture ??= _takePicture(origin);
    final paint = Paint()..filterQuality = FilterQuality.low;
    for (final (item, child, rect) in _placed) {
      final pose = motion.tile(
        HomeTile(
          kind: switch (item.type) {
            HomeGridItemType.app => HomeTileKind.app,
            HomeGridItemType.folder => HomeTileKind.folder,
            HomeGridItemType.clock => HomeTileKind.clock,
            HomeGridItemType.widget => HomeTileKind.widget,
          },
          rect: rect.shift(origin),
          screen: screen,
          seed: item.id.hashCode,
          app: item.app,
        ),
        time,
      );
      final opacity = pose.opacity.clamp(0.0, 1.0);
      if (opacity == 0) continue;
      if (item.isWidget || picture == null) {
        void live(PaintingContext context, Offset offset) =>
            context.pushTransform(
              child.needsCompositing,
              offset,
              pose.transformIn(rect),
              (context, offset) =>
                  context.paintChild(child, offset + rect.topLeft),
            );
        if (opacity == 1) {
          live(context, offset);
        } else {
          context.pushOpacity(offset, (opacity * 255).round(), live);
        }
        continue;
      }
      final shown = rect.inflate(_reach).intersect(_pictured);
      context.canvas
        ..save()
        ..translate(offset.dx, offset.dy)
        ..transform(pose.transformIn(rect).storage)
        ..drawImageRect(
          picture,
          Rect.fromLTRB(
            (shown.left - _pictured.left) * _devicePixelRatio,
            (shown.top - _pictured.top) * _devicePixelRatio,
            (shown.right - _pictured.left) * _devicePixelRatio,
            (shown.bottom - _pictured.top) * _devicePixelRatio,
          ),
          shown,
          paint..color = Color.fromRGBO(0, 0, 0, opacity),
        )
        ..restore();
    }
  }

  /// The tiles in their places, on the screen's pixels as they will land.
  /// Null when there is nothing but widgets, or no picture can be made.
  ui.Image? _takePicture(Offset origin) {
    Rect? all;
    for (final (item, _, rect) in _placed) {
      if (item.isWidget) continue;
      final reach = rect.inflate(_reach);
      all = all?.expandToInclude(reach) ?? reach;
    }
    if (all == null) return null;
    double onPixel(double place, double origin) =>
        ((place + origin) * _devicePixelRatio).floorToDouble() /
            _devicePixelRatio -
        origin;
    _pictured = Rect.fromLTRB(
      onPixel(all.left, origin.dx),
      onPixel(all.top, origin.dy),
      all.right,
      all.bottom,
    );
    final layer = OffsetLayer();
    try {
      final context = _PictureContext(layer, _pictured);
      for (final (item, child, rect) in _placed) {
        if (!item.isWidget) context.paintChild(child, rect.topLeft);
      }
      context.done();
      if (!layer.supportsRasterization()) return null;
      return layer.toImageSync(_pictured, pixelRatio: _devicePixelRatio);
    } finally {
      layer.dispose();
    }
  }
}

class _PictureContext extends PaintingContext {
  _PictureContext(super.containerLayer, super.estimatedBounds);

  void done() => stopRecordingIfNeeded();
}
