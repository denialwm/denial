import 'package:flutter/widgets.dart';

/// Orientation of an internal split divider between mobile split tiles.
enum DenialSplitAxis {
  /// Vertical bar separating left and right tiles (horizontal split).
  horizontal,

  /// Horizontal bar separating top and bottom tiles (vertical split).
  vertical,
}

/// Preferred placement when joining a window into a mobile split group.
enum DenialSplitDirection {
  left(1),
  right(2),
  up(3),
  down(4);

  const DenialSplitDirection(this.wireFlags);

  final int wireFlags;
}

/// An internal split gap reported by the compositor for a mobile split group.
@immutable
class DenialSplitDivider {
  const DenialSplitDivider({
    required this.groupId,
    required this.path,
    required this.axis,
    required this.ratio,
    required this.rect,
    required this.bounds,
    required this.firstWindowId,
    required this.secondWindowId,
  });

  final int groupId;
  final int path;
  final DenialSplitAxis axis;
  final double ratio;
  final Rect rect;
  final Rect bounds;
  final int firstWindowId;
  final int secondWindowId;

  DenialSplitDivider copyWith({
    int? groupId,
    int? path,
    DenialSplitAxis? axis,
    double? ratio,
    Rect? rect,
    Rect? bounds,
    int? firstWindowId,
    int? secondWindowId,
  }) => DenialSplitDivider(
    groupId: groupId ?? this.groupId,
    path: path ?? this.path,
    axis: axis ?? this.axis,
    ratio: ratio ?? this.ratio,
    rect: rect ?? this.rect,
    bounds: bounds ?? this.bounds,
    firstWindowId: firstWindowId ?? this.firstWindowId,
    secondWindowId: secondWindowId ?? this.secondWindowId,
  );

  @override
  bool operator ==(Object other) {
    return identical(this, other) ||
        other is DenialSplitDivider &&
            other.groupId == groupId &&
            other.path == path &&
            other.axis == axis &&
            other.ratio == ratio &&
            other.rect == rect &&
            other.bounds == bounds &&
            other.firstWindowId == firstWindowId &&
            other.secondWindowId == secondWindowId;
  }

  @override
  int get hashCode => Object.hash(
    groupId,
    path,
    axis,
    ratio,
    rect,
    bounds,
    firstWindowId,
    secondWindowId,
  );
}
