import 'dart:convert';
import 'dart:math' as math;

/// Stable identifiers for Denial's built-in mobile quick-settings tiles.
///
/// Plugin tiles use their own package-qualified `ShellQuickTile.id`.
abstract final class MobileQuickTileIds {
  static const String wifi = 'builtin:wifi';
  static const String bluetooth = 'builtin:bluetooth';
  static const String brightness = 'builtin:brightness';
  static const String volume = 'builtin:volume';
  static const String mobileData = 'builtin:mobile_data';
  static const String powerProfile = 'builtin:power_profile';
  static const String dnd = 'builtin:dnd';
  static const String autoRotate = 'builtin:auto_rotate';
  static const String screenRecording = 'builtin:screen_recording';
  static const String desktopMode = 'builtin:desktop_mode';
  static const String triggerPoints = 'builtin:trigger_points';
  static const String airplaneMode = 'builtin:airplane_mode';
  static const String flashlight = 'builtin:flashlight';
  static const String media = 'builtin:media';
  static const String saturation = 'builtin:saturation';

  static const Set<String> all = <String>{
    wifi,
    bluetooth,
    brightness,
    volume,
    mobileData,
    powerProfile,
    dnd,
    autoRotate,
    screenRecording,
    desktopMode,
    triggerPoints,
    airplaneMode,
    flashlight,
    media,
    saturation,
  };

  /// Built-in tiles that start disabled (below the edit divider) until the
  /// user moves them into the visible section.
  static const Set<String> defaultHidden = <String>{media, saturation};
}

/// Grid footprint of a quick-settings tile in the 4-column mobile shade.
enum QuickTileSpan {
  square(columns: 1, rows: 1),
  wide(columns: 2, rows: 1),
  tall(columns: 1, rows: 2),
  large(columns: 2, rows: 2);

  const QuickTileSpan({required this.columns, required this.rows});

  final int columns;
  final int rows;

  bool get hasExternalLabel => this == QuickTileSpan.square;
}

/// Persisted order and visibility of mobile quick-settings tiles.
///
/// Both [visible] and [hidden] keep tile identifiers in user order so newly
/// installed plugins appear in [visible] by default, removed plugins are
/// skipped cleanly, and temporarily unavailable tiles keep their saved place.
class MobileQuickTileLayout {
  const MobileQuickTileLayout({required this.visible, required this.hidden});

  /// Key under `ShellSettings.plugins` in `settings.json`.
  static const String settingsOptionId = 'denial_desktop.mobile_quick_tiles';

  final List<String> visible;
  final List<String> hidden;

  /// Parses the serialized JSON string stored in `ShellSettings.plugins`.
  /// Returns null when unset or malformed.
  static MobileQuickTileLayout? decode(Object? raw) {
    if (raw is! String || raw.isEmpty) {
      return null;
    }
    try {
      final decoded = jsonDecode(raw);
      if (decoded is! Map<String, Object?>) {
        return null;
      }
      final rawVisible = decoded['visible'];
      final rawHidden = decoded['hidden'];
      if (rawVisible is! List || rawHidden is! List) {
        return null;
      }
      final seen = <String>{};
      final visible = <String>[];
      for (final entry in rawVisible) {
        if (entry is String && entry.isNotEmpty && seen.add(entry)) {
          visible.add(entry);
        }
      }
      final hidden = <String>[];
      for (final entry in rawHidden) {
        if (entry is String && entry.isNotEmpty && seen.add(entry)) {
          hidden.add(entry);
        }
      }
      return MobileQuickTileLayout(
        visible: List<String>.unmodifiable(visible),
        hidden: List<String>.unmodifiable(hidden),
      );
    } on Object {
      return null;
    }
  }

  String encode() =>
      jsonEncode(<String, Object>{'visible': visible, 'hidden': hidden});

  /// Reconciles [saved] against the tiles currently available on screen.
  ///
  /// Without a saved layout, available tiles outside [defaultHiddenIds] are
  /// shown in [availableIds] order and those in [defaultHiddenIds] start in
  /// [hidden]. With one, unknown tiles (such as newly installed plugin tiles)
  /// are appended to [visible] unless listed in [defaultHiddenIds], and tiles
  /// absent from [availableIds] (removed plugins or unsupported hardware) are
  /// omitted.
  static MobileQuickTileLayout resolve({
    required MobileQuickTileLayout? saved,
    required List<String> availableIds,
    Set<String> defaultHiddenIds = const <String>{},
  }) {
    final dedupedAvailable = <String>[];
    final availableSet = <String>{};
    for (final id in availableIds) {
      if (id.isNotEmpty && availableSet.add(id)) {
        dedupedAvailable.add(id);
      }
    }
    if (saved == null) {
      return MobileQuickTileLayout(
        visible: List<String>.unmodifiable([
          for (final id in dedupedAvailable)
            if (!defaultHiddenIds.contains(id)) id,
        ]),
        hidden: List<String>.unmodifiable([
          for (final id in dedupedAvailable)
            if (defaultHiddenIds.contains(id)) id,
        ]),
      );
    }
    final seen = <String>{};
    final visible = <String>[];
    final hidden = <String>[];
    for (final id in saved.visible) {
      if (availableSet.contains(id) && seen.add(id)) {
        visible.add(id);
      }
    }
    for (final id in saved.hidden) {
      if (availableSet.contains(id) && seen.add(id)) {
        hidden.add(id);
      }
    }
    for (final id in dedupedAvailable) {
      if (seen.add(id)) {
        if (defaultHiddenIds.contains(id)) {
          hidden.add(id);
        } else {
          visible.add(id);
        }
      }
    }
    return MobileQuickTileLayout(
      visible: List<String>.unmodifiable(visible),
      hidden: List<String>.unmodifiable(hidden),
    );
  }

  /// Builds the layout to persist when saving an edit session.
  ///
  /// Keeps any tile from [saved] that is still registered (for example, a
  /// built-in or plugin tile temporarily inactive during editing) while
  /// dropping IDs from plugins that have been removed.
  static MobileQuickTileLayout mergeForSave({
    required MobileQuickTileLayout? saved,
    required List<String> draftVisible,
    required List<String> draftHidden,
    required Set<String> registeredIds,
  }) {
    final seen = <String>{};
    final visible = <String>[];
    final hidden = <String>[];
    for (final id in draftVisible) {
      if (registeredIds.contains(id) && seen.add(id)) {
        visible.add(id);
      }
    }
    for (final id in draftHidden) {
      if (registeredIds.contains(id) && seen.add(id)) {
        hidden.add(id);
      }
    }
    if (saved != null) {
      for (final id in saved.visible) {
        if (registeredIds.contains(id) && seen.add(id)) {
          visible.add(id);
        }
      }
      for (final id in saved.hidden) {
        if (registeredIds.contains(id) && seen.add(id)) {
          hidden.add(id);
        }
      }
    }
    return MobileQuickTileLayout(
      visible: List<String>.unmodifiable(visible),
      hidden: List<String>.unmodifiable(hidden),
    );
  }

  @override
  bool operator ==(Object other) {
    if (identical(this, other)) return true;
    if (other is! MobileQuickTileLayout) return false;
    if (visible.length != other.visible.length ||
        hidden.length != other.hidden.length) {
      return false;
    }
    for (var i = 0; i < visible.length; i++) {
      if (visible[i] != other.visible[i]) return false;
    }
    for (var i = 0; i < hidden.length; i++) {
      if (hidden[i] != other.hidden[i]) return false;
    }
    return true;
  }

  @override
  int get hashCode =>
      Object.hash(Object.hashAll(visible), Object.hashAll(hidden));
}

/// Descriptor for a tile being packed into the 4-column grid.
class QuickTileGridEntry {
  const QuickTileGridEntry({required this.id, required this.span});

  final String id;
  final QuickTileSpan span;
}

/// Geometry parameters for packing the 4-column quick-settings grid.
class QuickTileGridGeometry {
  const QuickTileGridGeometry({
    required this.column,
    required this.gutter,
    required this.capsule,
    required this.row,
  });

  static const int columns = 4;

  final double column;
  final double gutter;
  final double capsule;
  final double row;

  double get pitch => column + gutter;
  double get wide => column * 2 + gutter;
}

/// Axis-aligned rectangle in grid coordinates (pure Dart, independent of UI).
class QuickTileBox {
  const QuickTileBox({
    required this.left,
    required this.top,
    required this.width,
    required this.height,
  });

  final double left;
  final double top;
  final double width;
  final double height;

  double get right => left + width;
  double get bottom => top + height;
  double get centerX => left + width / 2;
  double get centerY => top + height / 2;

  bool contains(double x, double y) =>
      x >= left && x <= right && y >= top && y <= bottom;

  QuickTileBox translateY(double dy) =>
      QuickTileBox(left: left, top: top + dy, width: width, height: height);
}

/// A tile's computed placement in the 4-column grid.
class PlacedQuickTile {
  const PlacedQuickTile({
    required this.id,
    required this.span,
    required this.row,
    required this.column,
    required this.box,
  });

  final String id;
  final QuickTileSpan span;
  final int row;
  final int column;
  final QuickTileBox box;
}

/// Result of packing an ordered list of quick tiles into 4 columns.
class PackedQuickTileGrid {
  const PackedQuickTileGrid({required this.tiles, required this.totalHeight});

  static const PackedQuickTileGrid empty = PackedQuickTileGrid(
    tiles: <PlacedQuickTile>[],
    totalHeight: 0,
  );

  final List<PlacedQuickTile> tiles;
  final double totalHeight;
}

/// Packs [entries] left-to-right, top-to-bottom into a 4-column grid without
/// letting later tiles jump into earlier rows above preceding tiles.
///
/// Rows containing square (`1x1`) tiles include extra vertical clearance under
/// their labels so the next row's capsules never touch the text. Tall (`1x2`)
/// sliders span two rows and align flush with the bottom of the second row's
/// capsules.
PackedQuickTileGrid packQuickTileGrid(
  List<QuickTileGridEntry> entries,
  QuickTileGridGeometry geometry,
) {
  if (entries.isEmpty) {
    return PackedQuickTileGrid.empty;
  }
  const cols = QuickTileGridGeometry.columns;
  final occupied = <List<bool>>[];
  final rowHasSquare = <bool>[];

  void ensureRows(int count) {
    while (occupied.length < count) {
      occupied.add(List<bool>.filled(cols, false));
      rowHasSquare.add(false);
    }
  }

  bool canPlace(int r, int c, QuickTileSpan span) {
    if (c + span.columns > cols) return false;
    ensureRows(r + span.rows);
    for (var dr = 0; dr < span.rows; dr++) {
      for (var dc = 0; dc < span.columns; dc++) {
        if (occupied[r + dr][c + dc]) return false;
      }
    }
    return true;
  }

  void mark(int r, int c, QuickTileSpan span) {
    ensureRows(r + span.rows);
    for (var dr = 0; dr < span.rows; dr++) {
      for (var dc = 0; dc < span.columns; dc++) {
        occupied[r + dr][c + dc] = true;
      }
    }
    if (span.hasExternalLabel) {
      rowHasSquare[r] = true;
    }
  }

  final cells = <({QuickTileGridEntry entry, int row, int column})>[];
  var minRow = 0;
  var minCol = 0;
  var maxRow = 0;

  for (final entry in entries) {
    var r = minRow;
    var c = minCol;
    while (!canPlace(r, c, entry.span)) {
      c += 1;
      if (c >= cols) {
        r += 1;
        c = 0;
      }
    }
    mark(r, c, entry.span);
    cells.add((entry: entry, row: r, column: c));
    minRow = r;
    minCol = c + entry.span.columns;
    if (minCol >= cols) {
      minRow += 1;
      minCol = 0;
    }
    maxRow = math.max(maxRow, r + entry.span.rows - 1);
  }

  final rowCount = maxRow + 1;
  ensureRows(rowCount);
  final rowTops = List<double>.filled(rowCount, 0);
  for (var r = 1; r < rowCount; r++) {
    rowTops[r] =
        rowTops[r - 1] +
        geometry.row +
        (rowHasSquare[r - 1] ? geometry.gutter : 0);
  }

  final placed = <PlacedQuickTile>[];
  for (final cell in cells) {
    final span = cell.entry.span;
    final top = rowTops[cell.row];
    final left = geometry.pitch * cell.column;
    final width = span.columns == 2 ? geometry.wide : geometry.column;
    final double height;
    if (span.rows == 2) {
      height = (rowTops[cell.row + 1] + geometry.capsule) - top;
    } else if (span.hasExternalLabel) {
      height = geometry.row;
    } else {
      height = geometry.capsule;
    }
    placed.add(
      PlacedQuickTile(
        id: cell.entry.id,
        span: span,
        row: cell.row,
        column: cell.column,
        box: QuickTileBox(left: left, top: top, width: width, height: height),
      ),
    );
  }

  final lastRow = rowCount - 1;
  final totalHeight =
      rowTops[lastRow] +
      (rowHasSquare[lastRow] ? geometry.row : geometry.capsule);
  return PackedQuickTileGrid(tiles: placed, totalHeight: totalHeight);
}

/// Target section and insertion index for a dragged tile.
class QuickTileDropTarget {
  const QuickTileDropTarget({required this.visible, required this.index});

  final bool visible;
  final int index;

  @override
  bool operator ==(Object other) =>
      other is QuickTileDropTarget &&
      other.visible == visible &&
      other.index == index;

  @override
  int get hashCode => Object.hash(visible, index);
}

/// Finds the best section (above or below the horizontal separator line) and
/// insertion index for the tile currently dragged at ([centerX], [centerY]).
///
/// Simulates packing each candidate slot so non-uniform (`1x1`, `2x1`, `1x2`)
/// tiles snap directly to the packed slot nearest the dragged tile's center
/// without oscillating across row wraps.
QuickTileDropTarget findQuickTileDropTarget({
  required String dragId,
  required QuickTileSpan dragSpan,
  required double centerX,
  required double centerY,
  required List<QuickTileGridEntry> visibleEntries,
  required List<QuickTileGridEntry> hiddenEntries,
  required QuickTileGridGeometry geometry,
  required double dividerHeight,
}) {
  final currentVisibleIndex = visibleEntries.indexWhere((e) => e.id == dragId);
  final currentHiddenIndex = hiddenEntries.indexWhere((e) => e.id == dragId);
  final currentlyVisible = currentVisibleIndex >= 0;

  final currentVisiblePacked = packQuickTileGrid(visibleEntries, geometry);
  final currentVisibleHeight = visibleEntries.isEmpty
      ? geometry.row
      : currentVisiblePacked.totalHeight;
  final dividerY = currentVisibleHeight + dividerHeight / 2;
  final targetVisible = centerY < dividerY;

  final visibleWithoutDrag = [
    for (final entry in visibleEntries)
      if (entry.id != dragId) entry,
  ];
  final hiddenWithoutDrag = [
    for (final entry in hiddenEntries)
      if (entry.id != dragId) entry,
  ];

  final targetBase = targetVisible ? visibleWithoutDrag : hiddenWithoutDrag;
  final double sectionTop;
  if (targetVisible) {
    sectionTop = 0;
  } else {
    final visHeight = visibleWithoutDrag.isEmpty
        ? geometry.row
        : packQuickTileGrid(visibleWithoutDrag, geometry).totalHeight;
    sectionTop = visHeight + dividerHeight;
  }

  final currentIndexInTarget = targetVisible == currentlyVisible
      ? (currentlyVisible ? currentVisibleIndex : currentHiddenIndex)
      : -1;

  final dragEntry = QuickTileGridEntry(id: dragId, span: dragSpan);
  var bestIndex = currentIndexInTarget >= 0 ? currentIndexInTarget : 0;
  var bestDistanceSq = double.infinity;
  var bestContains = false;
  var currentDistanceSq = double.infinity;
  var currentContains = false;

  for (var candidate = 0; candidate <= targetBase.length; candidate++) {
    final trial = <QuickTileGridEntry>[
      ...targetBase.sublist(0, candidate),
      dragEntry,
      ...targetBase.sublist(candidate),
    ];
    final packed = packQuickTileGrid(trial, geometry);
    final placed = packed.tiles[candidate];
    final box = placed.box.translateY(sectionTop);
    final dx = centerX - box.centerX;
    final dy = centerY - box.centerY;
    final distSq = dx * dx + dy * dy;
    final contains = box.contains(centerX, centerY);

    if (candidate == currentIndexInTarget) {
      currentDistanceSq = distSq;
      currentContains = contains;
    }

    if ((contains && !bestContains) ||
        (contains == bestContains && distSq < bestDistanceSq)) {
      bestContains = contains;
      bestDistanceSq = distSq;
      bestIndex = candidate;
    }
  }

  // Keep the current slot when a rival is barely closer, avoiding flicker
  // right on the midpoint between two cells.
  if (currentIndexInTarget >= 0 &&
      bestIndex != currentIndexInTarget &&
      !(bestContains && !currentContains) &&
      bestDistanceSq > currentDistanceSq * 0.85) {
    bestIndex = currentIndexInTarget;
  }

  return QuickTileDropTarget(visible: targetVisible, index: bestIndex);
}
