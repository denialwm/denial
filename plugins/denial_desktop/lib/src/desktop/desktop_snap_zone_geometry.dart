import 'dart:math' as math;

/// The seven snapping zones available on each monitor in stacking layout:
/// left and right halves, top maximize, and the four quarters in the corners.
enum DesktopSnapZoneKind {
  leftHalf,
  rightHalf,
  maximize,
  topLeftQuarter,
  topRightQuarter,
  bottomLeftQuarter,
  bottomRightQuarter;

  double get shareX => switch (this) {
    DesktopSnapZoneKind.leftHalf ||
    DesktopSnapZoneKind.maximize ||
    DesktopSnapZoneKind.topLeftQuarter ||
    DesktopSnapZoneKind.bottomLeftQuarter => 0.0,
    DesktopSnapZoneKind.rightHalf ||
    DesktopSnapZoneKind.topRightQuarter ||
    DesktopSnapZoneKind.bottomRightQuarter => 0.5,
  };

  double get shareY => switch (this) {
    DesktopSnapZoneKind.leftHalf ||
    DesktopSnapZoneKind.rightHalf ||
    DesktopSnapZoneKind.maximize ||
    DesktopSnapZoneKind.topLeftQuarter ||
    DesktopSnapZoneKind.topRightQuarter => 0.0,
    DesktopSnapZoneKind.bottomLeftQuarter ||
    DesktopSnapZoneKind.bottomRightQuarter => 0.5,
  };

  double get shareWidth => switch (this) {
    DesktopSnapZoneKind.maximize => 1.0,
    DesktopSnapZoneKind.leftHalf ||
    DesktopSnapZoneKind.rightHalf ||
    DesktopSnapZoneKind.topLeftQuarter ||
    DesktopSnapZoneKind.topRightQuarter ||
    DesktopSnapZoneKind.bottomLeftQuarter ||
    DesktopSnapZoneKind.bottomRightQuarter => 0.5,
  };

  double get shareHeight => switch (this) {
    DesktopSnapZoneKind.leftHalf ||
    DesktopSnapZoneKind.rightHalf ||
    DesktopSnapZoneKind.maximize => 1.0,
    DesktopSnapZoneKind.topLeftQuarter ||
    DesktopSnapZoneKind.topRightQuarter ||
    DesktopSnapZoneKind.bottomLeftQuarter ||
    DesktopSnapZoneKind.bottomRightQuarter => 0.5,
  };

  bool get isMaximize => this == DesktopSnapZoneKind.maximize;

  bool get touchesLeft =>
      this == DesktopSnapZoneKind.leftHalf ||
      this == DesktopSnapZoneKind.topLeftQuarter ||
      this == DesktopSnapZoneKind.bottomLeftQuarter;

  bool get touchesRight =>
      this == DesktopSnapZoneKind.rightHalf ||
      this == DesktopSnapZoneKind.topRightQuarter ||
      this == DesktopSnapZoneKind.bottomRightQuarter;

  bool get touchesTop =>
      this == DesktopSnapZoneKind.maximize ||
      this == DesktopSnapZoneKind.topLeftQuarter ||
      this == DesktopSnapZoneKind.topRightQuarter;

  bool get touchesBottom =>
      this == DesktopSnapZoneKind.bottomLeftQuarter ||
      this == DesktopSnapZoneKind.bottomRightQuarter;
}

/// One physical output's logical rectangle and shell scale in scene coordinates.
final class DesktopSnapMonitorRect {
  const DesktopSnapMonitorRect({
    required this.monitorId,
    required this.left,
    required this.top,
    required this.width,
    required this.height,
    this.shellScale = 1.0,
  });

  final int? monitorId;
  final double left;
  final double top;
  final double width;
  final double height;
  final double shellScale;

  double get right => left + width;
  double get bottom => top + height;
  bool get isEmpty =>
      !left.isFinite ||
      !top.isFinite ||
      !width.isFinite ||
      !height.isFinite ||
      width <= 0.0 ||
      height <= 0.0;

  bool contains(double x, double y) =>
      x >= left && x < right && y >= top && y < bottom;

  bool containsInclusive(double x, double y) =>
      x >= left && x <= right && y >= top && y <= bottom;
}

/// One resolved snap target: a zone on a specific monitor.
final class DesktopSnapZoneSelection {
  const DesktopSnapZoneSelection({required this.monitorId, required this.zone});

  /// Owning monitor ID, or null when no display layout has loaded yet.
  final int? monitorId;
  final DesktopSnapZoneKind zone;

  @override
  bool operator ==(Object other) =>
      other is DesktopSnapZoneSelection &&
      other.monitorId == monitorId &&
      other.zone == zone;

  @override
  int get hashCode => Object.hash(monitorId, zone);

  @override
  String toString() =>
      'DesktopSnapZoneSelection(monitorId: $monitorId, zone: $zone)';
}

/// Logical edge threshold for entering a snap zone at shell scale 1.0.
const double desktopSnapEdgeEnterThreshold = 16.0;

/// Logical edge threshold for staying in an already active snap zone on the
/// same monitor at shell scale 1.0, absorbing small pointer jitter on release.
const double desktopSnapEdgeExitThreshold = 28.0;

/// Logical arm length of each L-shaped corner trigger along its adjacent edges
/// at shell scale 1.0.
const double desktopSnapCornerExtent = 120.0;

/// Maximum fraction of a monitor's width or height that a single corner trigger
/// may occupy, ensuring opposite corners never meet on small or portrait screens.
const double desktopSnapCornerMaxFraction = 0.22;

/// Resolves the per-monitor snap zone under `(pointerX, pointerY)`, or null
/// when the pointer is outside every monitor's snap zones.
///
/// Each monitor owns its own edges and corners independently:
/// - Left and right edges snap to the left or right half.
/// - Top edge snaps to maximize.
/// - All four corners snap to their respective quarters.
/// - The middle of the bottom edge is not a snap zone.
DesktopSnapZoneSelection? resolveDesktopSnapZone({
  required double pointerX,
  required double pointerY,
  required List<DesktopSnapMonitorRect> monitors,
  DesktopSnapZoneSelection? current,
}) {
  if (!pointerX.isFinite || !pointerY.isFinite || monitors.isEmpty) {
    return null;
  }

  DesktopSnapMonitorRect? monitor;
  for (final candidate in monitors) {
    if (!candidate.isEmpty && candidate.contains(pointerX, pointerY)) {
      monitor = candidate;
      break;
    }
  }
  if (monitor == null) {
    for (final candidate in monitors) {
      if (!candidate.isEmpty &&
          candidate.containsInclusive(pointerX, pointerY)) {
        monitor = candidate;
        break;
      }
    }
  }
  if (monitor == null) {
    return null;
  }

  final scale = monitor.shellScale.isFinite && monitor.shellScale > 0.0
      ? monitor.shellScale
      : 1.0;
  final maxEdge = math.min(monitor.width, monitor.height) / 6.0;
  final enterEdge = math.min(desktopSnapEdgeEnterThreshold * scale, maxEdge);
  final exitEdge = math.min(desktopSnapEdgeExitThreshold * scale, maxEdge);
  final cornerWidth = math.min(
    desktopSnapCornerExtent * scale,
    monitor.width * desktopSnapCornerMaxFraction,
  );
  final cornerHeight = math.min(
    desktopSnapCornerExtent * scale,
    monitor.height * desktopSnapCornerMaxFraction,
  );

  final sameMonitor = current != null && current.monitorId == monitor.monitorId;
  final leftThreshold = sameMonitor && current.zone.touchesLeft
      ? exitEdge
      : enterEdge;
  final rightThreshold = sameMonitor && current.zone.touchesRight
      ? exitEdge
      : enterEdge;
  final topThreshold = sameMonitor && current.zone.touchesTop
      ? exitEdge
      : enterEdge;
  final bottomThreshold = sameMonitor && current.zone.touchesBottom
      ? exitEdge
      : enterEdge;

  final fromLeft = pointerX - monitor.left;
  final fromRight = monitor.right - pointerX;
  final fromTop = pointerY - monitor.top;
  final fromBottom = monitor.bottom - pointerY;

  final nearLeft = fromLeft <= leftThreshold;
  final nearRight = fromRight <= rightThreshold;
  final nearTop = fromTop <= topThreshold;
  final nearBottom = fromBottom <= bottomThreshold;

  final inLeftCorner = fromLeft <= cornerWidth;
  final inRightCorner = fromRight <= cornerWidth;
  final inTopCorner = fromTop <= cornerHeight;
  final inBottomCorner = fromBottom <= cornerHeight;

  final DesktopSnapZoneKind? zone;
  if ((nearLeft && inTopCorner) || (nearTop && inLeftCorner)) {
    zone = DesktopSnapZoneKind.topLeftQuarter;
  } else if ((nearRight && inTopCorner) || (nearTop && inRightCorner)) {
    zone = DesktopSnapZoneKind.topRightQuarter;
  } else if ((nearLeft && inBottomCorner) || (nearBottom && inLeftCorner)) {
    zone = DesktopSnapZoneKind.bottomLeftQuarter;
  } else if ((nearRight && inBottomCorner) || (nearBottom && inRightCorner)) {
    zone = DesktopSnapZoneKind.bottomRightQuarter;
  } else if (nearLeft) {
    zone = DesktopSnapZoneKind.leftHalf;
  } else if (nearRight) {
    zone = DesktopSnapZoneKind.rightHalf;
  } else if (nearTop) {
    zone = DesktopSnapZoneKind.maximize;
  } else {
    zone = null;
  }

  if (zone == null) {
    return null;
  }
  return DesktopSnapZoneSelection(monitorId: monitor.monitorId, zone: zone);
}
