import 'dart:math' as math;

import 'package:denial_flutter_sdk/models.dart';
import 'package:flutter/foundation.dart' show immutable, listEquals;
import 'package:flutter/widgets.dart';

/// Outer breathing room around a mobile split layout, matching `mobile_splits.rs`.
const double mobileSplitOuterInset = 8.0;

/// Internal gap between adjacent split tiles, matching `mobile_splits.rs`.
const double mobileSplitGap = 12.0;

/// Bounds for user-resizable split divider ratios.
const double mobileSplitMinRatio = 0.15;
const double mobileSplitMaxRatio = 0.85;

/// Snap-to-center detent half-width in ratio units while dragging a handle.
const double mobileSplitSnapHalfTolerance = 0.024;

/// Screen-size threshold for multi-way Dwindle splitting beyond two panes.
const double mobileMultiSplitMinShortestSide = 720.0;
const double mobileMultiSplitMinWidth = 1000.0;

/// Minimum dimensions each resulting half must keep for 3+ pane splits.
const double mobileMultiSplitMinTileWidth = 260.0;
const double mobileMultiSplitMinTileHeight = 220.0;

/// Touch target thickness across the divider gap so handles are easy to grab.
const double mobileSplitHandleHitThickness = 32.0;

/// Visual pill dimensions centered inside each split gap.
const double mobileSplitHandlePillThickness = 5.0;
const double mobileSplitHandlePillLength = 42.0;

/// Whether a mobile display of [viewSize] has landscape orientation and enough
/// real estate for 3+ pane Dwindle splits. Portrait and narrow displays are
/// capped at two panes per split group.
bool mobileAllowsMultiSplit(Size viewSize) =>
    viewSize.width > viewSize.height &&
    viewSize.shortestSide >= mobileMultiSplitMinShortestSide &&
    viewSize.width >= mobileMultiSplitMinWidth;

/// Whether splitting [tileRect] along [direction] leaves both resulting halves
/// large enough for multi-way tablet splits.
bool canSplitMobileTile(Rect tileRect, DenialSplitDirection direction) {
  final horizontal =
      direction == DenialSplitDirection.left ||
      direction == DenialSplitDirection.right;
  if (horizontal) {
    return (tileRect.width - mobileSplitGap) / 2.0 >=
            mobileMultiSplitMinTileWidth &&
        tileRect.height >= mobileMultiSplitMinTileHeight;
  }
  return tileRect.width >= mobileMultiSplitMinTileWidth &&
      (tileRect.height - mobileSplitGap) / 2.0 >= mobileMultiSplitMinTileHeight;
}

/// Whether [dragged] can join a mobile split group with [target].
/// Local Flutter windows do not have compositor surfaces and remain standalone.
bool canJoinMobileSplitWindows(DenialWindow dragged, DenialWindow target) =>
    dragged.objectId != target.objectId &&
    dragged.isUserApp &&
    target.isUserApp &&
    !dragged.isLocalFlutter &&
    !target.isLocalFlutter;

/// Converts a positive [splitGroupId] into its negative deck card identifier,
/// guaranteed disjoint from positive window object IDs.
int splitCardIdForGroup(int splitGroupId) => -splitGroupId;

/// Extracts the positive split group ID from a negative deck card ID, or null
/// for standalone cards.
int? splitGroupIdFromCardId(int cardId) => cardId < 0 ? -cardId : null;

/// One card in the mobile app deck: either a standalone app (positive [id])
/// or a composite mobile split group (negative [id] = `-splitGroupId`).
@immutable
class MobileDeckCard {
  const MobileDeckCard({
    required this.id,
    required this.splitGroupId,
    required this.windows,
    this.dividers = const <DenialSplitDivider>[],
  });

  factory MobileDeckCard.single(DenialWindow window) => MobileDeckCard(
    id: window.objectId,
    splitGroupId: 0,
    windows: List<DenialWindow>.unmodifiable(<DenialWindow>[window]),
  );

  factory MobileDeckCard.split({
    required int groupId,
    required List<DenialWindow> windows,
    required List<DenialSplitDivider> dividers,
  }) => MobileDeckCard(
    id: splitCardIdForGroup(groupId),
    splitGroupId: groupId,
    windows: List<DenialWindow>.unmodifiable(windows),
    dividers: List<DenialSplitDivider>.unmodifiable(dividers),
  );

  final int id;
  final int splitGroupId;
  final List<DenialWindow> windows;
  final List<DenialSplitDivider> dividers;

  bool get isSplit => splitGroupId > 0 && windows.length >= 2;
  DenialWindow get primaryWindow => windows.first;

  bool containsWindow(int objectId) {
    for (final window in windows) {
      if (window.objectId == objectId) return true;
    }
    return false;
  }

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is MobileDeckCard &&
          other.id == id &&
          other.splitGroupId == splitGroupId &&
          listEquals(other.windows, windows) &&
          listEquals(other.dividers, dividers);

  @override
  int get hashCode => Object.hash(
    id,
    splitGroupId,
    Object.hashAll(windows),
    Object.hashAll(dividers),
  );
}

/// Live 120 Hz visual override while the user drags (or just released) a mobile
/// split divider handle. Zero compositor configures are sent until release.
@immutable
class MobileSplitDividerPreview {
  const MobileSplitDividerPreview({
    required this.groupId,
    required this.path,
    required this.ratio,
    this.dragging = true,
    this.settling = false,
  });

  final int groupId;
  final int path;
  final double ratio;
  final bool dragging;
  final bool settling;

  MobileSplitDividerPreview copyWith({
    double? ratio,
    bool? dragging,
    bool? settling,
  }) => MobileSplitDividerPreview(
    groupId: groupId,
    path: path,
    ratio: ratio ?? this.ratio,
    dragging: dragging ?? this.dragging,
    settling: settling ?? this.settling,
  );

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is MobileSplitDividerPreview &&
          other.groupId == groupId &&
          other.path == path &&
          other.ratio == ratio &&
          other.dragging == dragging &&
          other.settling == settling;

  @override
  int get hashCode => Object.hash(groupId, path, ratio, dragging, settling);
}

/// Result of projecting a split group's tiles and nested dividers for a live
/// divider ratio.
@immutable
class MobileSplitProjectedLayout {
  const MobileSplitProjectedLayout({
    required this.tileRects,
    required this.dividers,
  });

  final Map<int, Rect> tileRects;
  final List<DenialSplitDivider> dividers;
}

/// Converts compositor window geometries into phone-local tile rectangles.
Map<int, Rect> localSplitTileRects(
  List<DenialWindow> windows,
  Offset sceneOrigin,
  Size viewSize,
) {
  final rects = <int, Rect>{};
  final fallback = Offset.zero & viewSize;
  for (final window in windows) {
    final geometry = window.geometry;
    rects[window.objectId] = geometry == null
        ? fallback
        : geometry.shift(-sceneOrigin);
  }
  return rects;
}

/// Converts compositor divider coordinates into phone-local rectangles.
List<DenialSplitDivider> localSplitDividers(
  List<DenialSplitDivider> dividers,
  Offset sceneOrigin,
) {
  if (dividers.isEmpty || sceneOrigin == Offset.zero) return dividers;
  return <DenialSplitDivider>[
    for (final divider in dividers)
      divider.copyWith(
        rect: divider.rect.shift(-sceneOrigin),
        bounds: divider.bounds.shift(-sceneOrigin),
      ),
  ];
}

/// Computes the touch hit-test rectangle for a phone-local [divider], inset
/// slightly at both ends so perpendicular handles at T-junctions never collide.
Rect mobileSplitHandleHitRect(DenialSplitDivider divider, Size viewSize) {
  final rect = divider.rect;
  final bounds = Offset.zero & viewSize;
  if (divider.axis == DenialSplitAxis.horizontal) {
    final length = rect.height;
    final inset = math.min(16.0, length * 0.18);
    final hitHeight = math.max(24.0, length - inset * 2.0);
    return Rect.fromCenter(
      center: rect.center,
      width: math.max(rect.width, mobileSplitHandleHitThickness),
      height: math.min(hitHeight, math.max(24.0, length)),
    ).intersect(bounds);
  }
  final length = rect.width;
  final inset = math.min(16.0, length * 0.18);
  final hitWidth = math.max(24.0, length - inset * 2.0);
  return Rect.fromCenter(
    center: rect.center,
    width: math.min(hitWidth, math.max(24.0, length)),
    height: math.max(rect.height, mobileSplitHandleHitThickness),
  ).intersect(bounds);
}

/// Projects every tile and nested divider inside [dragged]'s subtree bounds to
/// reflect a live [ratio] change without sending compositor configures mid-drag.
MobileSplitProjectedLayout projectSplitDividerDrag({
  required Map<int, Rect> tileRects,
  required List<DenialSplitDivider> dividers,
  required DenialSplitDivider dragged,
  required double ratio,
}) {
  final clamped = ratio.clamp(mobileSplitMinRatio, mobileSplitMaxRatio);
  final bounds = dragged.bounds;
  final horizontal = dragged.axis == DenialSplitAxis.horizontal;
  final gap = horizontal ? dragged.rect.width : dragged.rect.height;
  final totalSpan = horizontal ? bounds.width : bounds.height;
  final available = math.max(2.0, totalSpan - gap);

  final oldFirstStart = horizontal ? bounds.left : bounds.top;
  final oldFirstEnd = horizontal ? dragged.rect.left : dragged.rect.top;
  final oldSecondStart = horizontal ? dragged.rect.right : dragged.rect.bottom;
  final oldSecondEnd = horizontal ? bounds.right : bounds.bottom;
  final oldFirstSpan = math.max(1.0, oldFirstEnd - oldFirstStart);
  final oldSecondSpan = math.max(1.0, oldSecondEnd - oldSecondStart);

  final newFirstSpan = (available * clamped).clamp(1.0, available - 1.0);
  final newSecondSpan = math.max(1.0, available - newFirstSpan);
  final newDividerStart = oldFirstStart + newFirstSpan;
  final newSecondStart = newDividerStart + gap;
  final splitCenter = horizontal
      ? dragged.rect.center.dx
      : dragged.rect.center.dy;
  final inflatedBounds = bounds.inflate(1.5);

  double mapCoord(double value, bool inFirst) {
    if (inFirst) {
      return oldFirstStart +
          ((value - oldFirstStart) / oldFirstSpan) * newFirstSpan;
    }
    return newSecondStart +
        ((value - oldSecondStart) / oldSecondSpan) * newSecondSpan;
  }

  Rect mapRect(Rect rect, bool inFirst) {
    if (horizontal) {
      final left = mapCoord(rect.left, inFirst);
      final right = mapCoord(rect.right, inFirst);
      return Rect.fromLTRB(
        left,
        rect.top,
        math.max(left + 1.0, right),
        rect.bottom,
      );
    }
    final top = mapCoord(rect.top, inFirst);
    final bottom = mapCoord(rect.bottom, inFirst);
    return Rect.fromLTRB(
      rect.left,
      top,
      rect.right,
      math.max(top + 1.0, bottom),
    );
  }

  final projectedTiles = <int, Rect>{};
  for (final entry in tileRects.entries) {
    final rect = entry.value;
    if (!inflatedBounds.contains(rect.center)) {
      projectedTiles[entry.key] = rect;
      continue;
    }
    final centerCoord = horizontal ? rect.center.dx : rect.center.dy;
    projectedTiles[entry.key] = mapRect(rect, centerCoord < splitCenter);
  }

  final projectedDividers = <DenialSplitDivider>[];
  for (final divider in dividers) {
    if (divider.groupId == dragged.groupId && divider.path == dragged.path) {
      final newRect = horizontal
          ? Rect.fromLTWH(
              newDividerStart,
              divider.rect.top,
              gap,
              divider.rect.height,
            )
          : Rect.fromLTWH(
              divider.rect.left,
              newDividerStart,
              divider.rect.width,
              gap,
            );
      projectedDividers.add(divider.copyWith(rect: newRect, ratio: clamped));
      continue;
    }
    if (!inflatedBounds.contains(divider.rect.center)) {
      projectedDividers.add(divider);
      continue;
    }
    final centerCoord = horizontal
        ? divider.rect.center.dx
        : divider.rect.center.dy;
    final inFirst = centerCoord < splitCenter;
    final mappedBounds = mapRect(divider.bounds, inFirst);
    final mappedRect = divider.axis == dragged.axis
        ? (horizontal
              ? Rect.fromCenter(
                  center: Offset(
                    mapCoord(divider.rect.center.dx, inFirst),
                    divider.rect.center.dy,
                  ),
                  width: divider.rect.width,
                  height: divider.rect.height,
                )
              : Rect.fromCenter(
                  center: Offset(
                    divider.rect.center.dx,
                    mapCoord(divider.rect.center.dy, inFirst),
                  ),
                  width: divider.rect.width,
                  height: divider.rect.height,
                ))
        : mapRect(divider.rect, inFirst);
    projectedDividers.add(
      divider.copyWith(rect: mappedRect, bounds: mappedBounds),
    );
  }

  return MobileSplitProjectedLayout(
    tileRects: projectedTiles,
    dividers: projectedDividers,
  );
}

/// Converts a drag position along [divider.bounds] into a clamped split ratio,
/// applying a gentle snap detent near 0.5.
({double ratio, bool snappedHalf}) splitRatioFromPointer(
  DenialSplitDivider divider,
  Offset localPosition,
) {
  final bounds = divider.bounds;
  final horizontal = divider.axis == DenialSplitAxis.horizontal;
  final gap = horizontal ? divider.rect.width : divider.rect.height;
  final available = math.max(
    1.0,
    (horizontal ? bounds.width : bounds.height) - gap,
  );
  final rawPosition = horizontal
      ? localPosition.dx - bounds.left - gap / 2.0
      : localPosition.dy - bounds.top - gap / 2.0;
  var ratio = (rawPosition / available).clamp(
    mobileSplitMinRatio,
    mobileSplitMaxRatio,
  );
  final snappedHalf = (ratio - 0.5).abs() <= mobileSplitSnapHalfTolerance;
  if (snappedHalf) {
    ratio = 0.5;
  }
  return (ratio: ratio, snappedHalf: snappedHalf);
}

/// Maps a point in screen coordinates onto a tile inside a Recents split [card]
/// currently drawn at [cardRect].
DenialWindow? mobileSplitTileAtCardPoint({
  required MobileDeckCard card,
  required Rect cardRect,
  required Offset pointer,
  required Size viewSize,
  required Offset sceneOrigin,
}) {
  if (!card.isSplit ||
      cardRect.width <= 0 ||
      cardRect.height <= 0 ||
      viewSize.width <= 0 ||
      viewSize.height <= 0) {
    return card.windows.firstOrNull;
  }
  final screenPoint = Offset(
    ((pointer.dx - cardRect.left) / cardRect.width) * viewSize.width,
    ((pointer.dy - cardRect.top) / cardRect.height) * viewSize.height,
  );
  final tiles = localSplitTileRects(card.windows, sceneOrigin, viewSize);
  for (final window in card.windows) {
    final rect = tiles[window.objectId];
    if (rect != null &&
        rect.inflate(mobileSplitGap / 2.0).contains(screenPoint)) {
      return window;
    }
  }
  // Fallback to nearest tile center if pointer landed right in a corner gap.
  DenialWindow? closest;
  var bestDistance = double.infinity;
  for (final window in card.windows) {
    final rect = tiles[window.objectId];
    if (rect == null) continue;
    final distance = (rect.center - screenPoint).distanceSquared;
    if (distance < bestDistance) {
      bestDistance = distance;
      closest = window;
    }
  }
  return closest ?? card.primaryWindow;
}

/// Maps a tile's local phone rectangle into the Recents card's screen rectangle.
Rect projectScreenRectToCard(Rect screenRect, Rect cardRect, Size viewSize) {
  if (viewSize.width <= 0 || viewSize.height <= 0) return cardRect;
  final sx = cardRect.width / viewSize.width;
  final sy = cardRect.height / viewSize.height;
  return Rect.fromLTWH(
    cardRect.left + screenRect.left * sx,
    cardRect.top + screenRect.top * sy,
    screenRect.width * sx,
    screenRect.height * sy,
  );
}

/// Returns the half of [rect] corresponding to [direction], for visual drop
/// previews in Recents.
Rect splitHalfRect(Rect rect, DenialSplitDirection direction) =>
    switch (direction) {
      DenialSplitDirection.left => Rect.fromLTWH(
        rect.left,
        rect.top,
        rect.width / 2.0,
        rect.height,
      ),
      DenialSplitDirection.right => Rect.fromLTWH(
        rect.left + rect.width / 2.0,
        rect.top,
        rect.width / 2.0,
        rect.height,
      ),
      DenialSplitDirection.up => Rect.fromLTWH(
        rect.left,
        rect.top,
        rect.width,
        rect.height / 2.0,
      ),
      DenialSplitDirection.down => Rect.fromLTWH(
        rect.left,
        rect.top + rect.height / 2.0,
        rect.width,
        rect.height / 2.0,
      ),
    };

/// Chooses the split direction for a drop at [pointer] inside [targetRect].
DenialSplitDirection splitDirectionForDrop({
  required Rect targetRect,
  required Offset pointer,
  required Size viewSize,
  required bool allowFourWay,
}) {
  final relX = targetRect.width <= 0
      ? 0.5
      : ((pointer.dx - targetRect.left) / targetRect.width).clamp(0.0, 1.0);
  final relY = targetRect.height <= 0
      ? 0.5
      : ((pointer.dy - targetRect.top) / targetRect.height).clamp(0.0, 1.0);
  if (!allowFourWay) {
    if (viewSize.height >= viewSize.width) {
      return relY < 0.5 ? DenialSplitDirection.up : DenialSplitDirection.down;
    }
    return relX < 0.5 ? DenialSplitDirection.left : DenialSplitDirection.right;
  }
  final distLeft = relX;
  final distRight = 1.0 - relX;
  final distTop = relY;
  final distBottom = 1.0 - relY;
  final minDist = math.min(
    math.min(distLeft, distRight),
    math.min(distTop, distBottom),
  );
  if (minDist == distLeft) return DenialSplitDirection.left;
  if (minDist == distRight) return DenialSplitDirection.right;
  if (minDist == distTop) return DenialSplitDirection.up;
  return DenialSplitDirection.down;
}

/// Drop target resolved during a 500ms hold-drag gesture in Recents.
sealed class RecentsDropTarget {
  const RecentsDropTarget();
}

class RecentsDropNone extends RecentsDropTarget {
  const RecentsDropNone();
}

class RecentsDropJoinSplit extends RecentsDropTarget {
  const RecentsDropJoinSplit({
    required this.targetCard,
    required this.targetWindow,
    required this.direction,
    required this.highlightRect,
  });

  final MobileDeckCard targetCard;
  final DenialWindow targetWindow;
  final DenialSplitDirection direction;
  final Rect highlightRect;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is RecentsDropJoinSplit &&
          other.targetCard.id == targetCard.id &&
          other.targetWindow.objectId == targetWindow.objectId &&
          other.direction == direction &&
          other.highlightRect == highlightRect;

  @override
  int get hashCode => Object.hash(
    targetCard.id,
    targetWindow.objectId,
    direction,
    highlightRect,
  );
}

class RecentsDropSeparate extends RecentsDropTarget {
  const RecentsDropSeparate({
    required this.insertIndex,
    required this.indicatorX,
    required this.indicatorTop,
    required this.indicatorHeight,
  });

  final int insertIndex;
  final double indicatorX;
  final double indicatorTop;
  final double indicatorHeight;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is RecentsDropSeparate &&
          other.insertIndex == insertIndex &&
          (other.indicatorX - indicatorX).abs() < 0.5;

  @override
  int get hashCode => Object.hash(insertIndex, indicatorX.round());
}

class RecentsDropReorder extends RecentsDropTarget {
  const RecentsDropReorder({
    required this.insertIndex,
    required this.indicatorX,
    required this.indicatorTop,
    required this.indicatorHeight,
  });

  final int insertIndex;
  final double indicatorX;
  final double indicatorTop;
  final double indicatorHeight;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is RecentsDropReorder &&
          other.insertIndex == insertIndex &&
          (other.indicatorX - indicatorX).abs() < 0.5;

  @override
  int get hashCode => Object.hash(insertIndex, indicatorX.round());
}

/// Resolves what releasing a held preview at [pointer] in Recents will do:
/// join a split, add a Dwindle pane on landscape tablets, rearrange a lifted
/// tile back into its split card, separate a tile into its own card, or
/// reorder cards in the row.
RecentsDropTarget resolveRecentsDropTarget({
  required Offset pointer,
  required MobileDeckCard sourceCard,
  required DenialWindow draggedWindow,
  required List<int> deckOrder,
  required List<int> drawnOrder,
  required Map<int, MobileDeckCard> cardsById,
  required Map<int, Rect> cardRects,
  required Size viewSize,
  required Offset sceneOrigin,
  required bool ltr,
  bool detachedFromSplit = false,
}) {
  final multiSplit = mobileAllowsMultiSplit(viewSize);
  final sourceRect = cardRects[sourceCard.id];
  final stillInSourceSplit =
      detachedFromSplit &&
      cardsById.values.any(
        (card) => card.isSplit && card.containsWindow(draggedWindow.objectId),
      );

  // 1. Check whether the finger hovers over a card's interior join zone.
  for (final id in drawnOrder.reversed) {
    if (!detachedFromSplit && id == sourceCard.id) continue;
    final targetCard = cardsById[id];
    final targetRect = cardRects[id];
    if (targetCard == null || targetRect == null) continue;
    // Wait out the brief frame before the compositor finishes detaching the
    // lifted tile so we never target the pre-detach card containing itself.
    if (detachedFromSplit &&
        targetCard.containsWindow(draggedWindow.objectId)) {
      continue;
    }
    // Leave a slim outer horizontal seam (~11%) for dropping between cards to
    // reorder or separate, while keeping the bulk of the card an effortless
    // split target.
    final edgeInset = math.min(24.0, targetRect.width * 0.11);
    final joinZone = Rect.fromLTRB(
      targetRect.left + edgeInset,
      targetRect.top,
      targetRect.right - edgeInset,
      targetRect.bottom,
    );
    if (!joinZone.contains(pointer)) continue;

    if (!targetCard.isSplit) {
      final targetWindow = targetCard.primaryWindow;
      if (!canJoinMobileSplitWindows(draggedWindow, targetWindow)) {
        continue;
      }
      final direction = splitDirectionForDrop(
        targetRect: targetRect,
        pointer: pointer,
        viewSize: viewSize,
        allowFourWay: multiSplit,
      );
      return RecentsDropJoinSplit(
        targetCard: targetCard,
        targetWindow: targetWindow,
        direction: direction,
        highlightRect: splitHalfRect(targetRect, direction),
      );
    }

    // Target is already a split card: allow further Dwindle splitting only on
    // landscape displays with enough real estate.
    if (!multiSplit) continue;
    final targetTile = mobileSplitTileAtCardPoint(
      card: targetCard,
      cardRect: targetRect,
      pointer: pointer,
      viewSize: viewSize,
      sceneOrigin: sceneOrigin,
    );
    if (targetTile == null ||
        !canJoinMobileSplitWindows(draggedWindow, targetTile)) {
      continue;
    }
    final tiles = localSplitTileRects(
      targetCard.windows,
      sceneOrigin,
      viewSize,
    );
    final tileScreenRect = tiles[targetTile.objectId];
    if (tileScreenRect == null) continue;
    final tileCardRect = projectScreenRectToCard(
      tileScreenRect,
      targetRect,
      viewSize,
    );
    final direction = splitDirectionForDrop(
      targetRect: tileCardRect,
      pointer: pointer,
      viewSize: viewSize,
      allowFourWay: true,
    );
    if (!canSplitMobileTile(tileScreenRect, direction)) continue;
    return RecentsDropJoinSplit(
      targetCard: targetCard,
      targetWindow: targetTile,
      direction: direction,
      highlightRect: splitHalfRect(tileCardRect, direction),
    );
  }

  // 2. If dragging a tile picked up out of a split card: releasing outside any
  // join zone places it as its own standalone card in the nearest slot.
  if (detachedFromSplit || sourceCard.isSplit) {
    if ((!detachedFromSplit || stillInSourceSplit) &&
        sourceRect != null &&
        sourceRect.inflate(8.0).contains(pointer)) {
      return const RecentsDropNone();
    }
    final slot = _nearestInsertionSlot(
      pointer: pointer,
      deckOrder: deckOrder,
      cardRects: cardRects,
      excludeCardId: null,
      viewSize: viewSize,
      ltr: ltr,
    );
    return RecentsDropSeparate(
      insertIndex: slot.insertIndex,
      indicatorX: slot.indicatorX,
      indicatorTop: slot.indicatorTop,
      indicatorHeight: slot.indicatorHeight,
    );
  }

  // 3. Dragging a standalone card between cards or past the ends reorders it.
  if (deckOrder.length < 2) {
    return const RecentsDropNone();
  }
  final sourceIndex = deckOrder.indexOf(sourceCard.id);
  if (sourceIndex < 0) return const RecentsDropNone();
  final slot = _nearestInsertionSlot(
    pointer: pointer,
    deckOrder: deckOrder,
    cardRects: cardRects,
    excludeCardId: sourceCard.id,
    viewSize: viewSize,
    ltr: ltr,
  );
  if (slot.insertIndex == sourceIndex) {
    return const RecentsDropNone();
  }
  return RecentsDropReorder(
    insertIndex: slot.insertIndex,
    indicatorX: slot.indicatorX,
    indicatorTop: slot.indicatorTop,
    indicatorHeight: slot.indicatorHeight,
  );
}

({
  int insertIndex,
  double indicatorX,
  double indicatorTop,
  double indicatorHeight,
})
_nearestInsertionSlot({
  required Offset pointer,
  required List<int> deckOrder,
  required Map<int, Rect> cardRects,
  required int? excludeCardId,
  required Size viewSize,
  required bool ltr,
}) {
  final remaining = <int>[
    for (final id in deckOrder)
      if (id != excludeCardId) id,
  ];
  var bestIndex = remaining.length;
  var indicatorX = viewSize.width / 2.0;
  var indicatorTop = viewSize.height * 0.2;
  var indicatorHeight = viewSize.height * 0.6;

  final visible = <(int index, Rect rect)>[];
  for (var i = 0; i < remaining.length; i++) {
    final rect = cardRects[remaining[i]];
    if (rect != null) {
      visible.add((i, rect));
    }
  }
  if (visible.isEmpty) {
    return (
      insertIndex: 0,
      indicatorX: pointer.dx.clamp(16.0, math.max(16.0, viewSize.width - 16.0)),
      indicatorTop: indicatorTop,
      indicatorHeight: indicatorHeight,
    );
  }

  // Sort visible slots left-to-right visually on screen.
  visible.sort((a, b) => a.$2.center.dx.compareTo(b.$2.center.dx));
  final sample = visible.first.$2;
  indicatorTop = sample.top;
  indicatorHeight = sample.height;

  // Candidate gaps: before first visible, between consecutive visible cards,
  // and after last visible.
  var bestDist = double.infinity;
  void consider(int insertIndex, double x) {
    final dist = (pointer.dx - x).abs();
    if (dist < bestDist) {
      bestDist = dist;
      bestIndex = insertIndex;
      indicatorX = x.clamp(12.0, math.max(12.0, viewSize.width - 12.0));
    }
  }

  for (var i = 0; i <= visible.length; i++) {
    if (i == 0) {
      final (slotIdx, rect) = visible.first;
      consider(ltr ? slotIdx : slotIdx + 1, rect.left - 10.0);
    } else if (i == visible.length) {
      final (slotIdx, rect) = visible.last;
      consider(ltr ? slotIdx + 1 : slotIdx, rect.right + 10.0);
    } else {
      final (leftIdx, leftRect) = visible[i - 1];
      final (rightIdx, rightRect) = visible[i];
      final midX = (leftRect.right + rightRect.left) / 2.0;
      consider(ltr ? rightIdx : leftIdx + 1, midX);
    }
  }

  return (
    insertIndex: bestIndex.clamp(0, remaining.length),
    indicatorX: indicatorX,
    indicatorTop: indicatorTop,
    indicatorHeight: indicatorHeight,
  );
}
