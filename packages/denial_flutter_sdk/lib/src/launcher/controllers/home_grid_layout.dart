import 'dart:math' as math;
import 'dart:ui';

import '../../local_apps/local_flutter_application.dart';
import '../models/desktop_app.dart';
import '../models/home_grid_item.dart';

/// Pure operations on the home grid's slot list.
///
/// Slots are a row-major list of cells, [columns] wide and paged every
/// `pageSize` cells. An item occupies the cell at its index (its anchor) and
/// the cells its span covers; covered cells stay null. Every operation returns
/// a new list, or null when the change is not possible.
class HomeGridLayout {
  const HomeGridLayout._();

  /// Column count for the current viewport. 4 is the phone-tuned baseline;
  /// [columnsForViewport] raises it on wide panels (set once per layout pass
  /// by the home surface) so pages stay full-bleed instead of overflowing rows.
  static int columns = 4;

  /// Row count of the shown layout, set with [columns]; 0 before the first
  /// layout, when the bottom row keeps no rules yet.
  static int rows = 0;

  /// The first page's bottom row shows on every page, so the other pages
  /// keep theirs free.
  static bool sharedBottomRow = false;

  static const double gridGap = 22;
  static const int minPages = 1;

  /// Tile content is fixed-size (92px icon + label ~= 131 tall), so cells
  /// gain nothing from growing: cap their footprint and let wide panels get
  /// more columns/rows instead. Phone-width viewports stay at 4 columns
  /// with uncapped-equivalent sizes.
  static const double maxTileWidth = 224;

  /// Cells a phone's aspect would make taller than this are tablet cells:
  /// they take the icon and label's height and the panel gets more rows.
  static const double maxTileHeight = 240;

  /// A cell never gets shorter than its icon and label.
  static const double minTileHeight = 131;
  static const int minRows = 3;
  static const int maxRows = 16;

  /// The narrowest cell a chosen column count makes: an icon shrinks to it
  /// and stays easy to hit.
  static const double minTileWidth = 64;

  /// Column count so tiles stay at or under [maxTileWidth], or [chosen] as
  /// far as its tiles stay at or above [minTileWidth]; 0 chooses none.
  static int columnsForViewport(double width, {int chosen = 0}) {
    if (chosen > 0) {
      final fitting = (width + gridGap) ~/ (minTileWidth + gridGap);
      return math.min(chosen, math.max(1, fitting));
    }
    final cols = ((width + gridGap) / (maxTileWidth + gridGap)).ceil();
    return cols.clamp(4, 14).toInt();
  }

  /// The rows of [tileHeight] that fit in [height]: never more than fit,
  /// and at least one.
  static int rowsForHeight(double height, double tileHeight) {
    // Cells sized to fill the height exactly must not lose a row to rounding.
    final rows = ((height + gridGap) / (tileHeight + gridGap) + 1e-6).floor();
    return rows.clamp(1, maxRows).toInt();
  }

  /// The pages home shows: those its items need, and at least the [pages]
  /// the user made.
  static int pageCount(List<HomeGridItem?> slots, int pageSize, int pages) =>
      math.max(pageCountForSlots(slots, pageSize), pages);

  static int pageCountForSlots(List<HomeGridItem?> slots, int pageSize) {
    if (pageSize <= 0) {
      return minPages;
    }
    // Pages run to the last cell an item covers: empty slots after it make
    // no page of their own.
    var end = 0;
    for (var index = 0; index < slots.length; index += 1) {
      final item = slots[index];
      if (item != null) end = math.max(end, cellsFor(index, item).last + 1);
    }
    return math.max(minPages, (end / pageSize).ceil());
  }

  /// Every application on the grid, folder contents included, in slot order.
  static Iterable<HomeGridItem> appsIn(List<HomeGridItem?> slots) sync* {
    for (final item in slots) {
      if (item != null) yield* item.apps;
    }
  }

  // Catalog ------------------------------------------------------------------

  static List<HomeGridItem?> initialSlotsForApps(
    List<DesktopApp> apps,
    Iterable<LocalFlutterApplication> localApps,
    List<HomeLayoutSlot?>? savedLayout, {
    Set<String> offHome = const {},
  }) {
    final appsById = _appItemsById(apps, localApps);
    // Apps off home stay off it, wherever the saved layout had them.
    final used = <String>{...offHome};
    var slots = <HomeGridItem?>[];

    for (var index = 0; index < (savedLayout?.length ?? 0); index += 1) {
      final slot = savedLayout![index];
      if (slot == null || used.contains(slot.id)) {
        continue;
      }
      final clock = HomeGridItem.savedClock(slot);
      final HomeGridItem? item;
      if (clock != null) {
        item = clock;
      } else if (slot.id.startsWith(HomeGridItem.widgetIdPrefix) &&
          slot.instanceId != null &&
          slot.providerId != null &&
          slot.widgetKind != null) {
        item = HomeGridItem.widget(
          instanceId: slot.instanceId!,
          providerId: slot.providerId!,
          kind: slot.widgetKind!,
          colSpan: slot.colSpan ?? 2,
          rowSpan: slot.rowSpan ?? 1,
        );
      } else if (slot.id.startsWith(HomeGridItem.folderIdPrefix)) {
        item = _folderOrSingleApp(slot.id, slot.name ?? '', [
          for (final id in {...?slot.children})
            if (!used.contains(id)) ?appsById[id],
        ]);
      } else {
        item = appsById[slot.id];
      }
      if (item == null) {
        continue;
      }

      final fitted = fitItem(item);
      final placed = placeItemAt(slots, index, fitted);
      // A cell the bottom row's rules or another item take: the next free
      // one, so a folder keeps its apps.
      slots = identical(placed, slots)
          ? placeItemAfter(slots, index, fitted)
          : placed;
      used
        ..add(item.id)
        ..addAll(item.apps.map((app) => app.id));
    }

    // Home always has a clock.
    if (clocksIn(slots).isEmpty) {
      slots = placeItemInFirstFreeSlot(slots, HomeGridItem.clock());
    }
    for (final item in appsById.values) {
      if (used.contains(item.id)) {
        continue;
      }
      slots = placeItemAfter(slots, savedLayout?.length ?? 0, item);
    }
    return slots;
  }

  static List<HomeGridItem?> refreshSlotsForApps(
    List<HomeGridItem?> currentSlots,
    List<DesktopApp> apps,
    Iterable<LocalFlutterApplication> localApps, {
    Set<String> offHome = const {},
  }) {
    final appsById = _appItemsById(apps, localApps);
    final placedIds = <String>{};
    var next = <HomeGridItem?>[];

    for (var index = 0; index < currentSlots.length; index += 1) {
      final current = currentSlots[index];
      if (current == null || placedIds.contains(current.id)) {
        continue;
      }

      final item = switch (current.type) {
        HomeGridItemType.clock || HomeGridItemType.widget => current,
        HomeGridItemType.app => appsById[current.id],
        HomeGridItemType.folder => _folderOrSingleApp(
          current.id,
          current.folderName!,
          [
            for (final app in current.folderApps)
              if (!placedIds.contains(app.id)) ?appsById[app.id],
          ],
        ),
      };
      if (item == null) {
        continue;
      }

      final fitted = fitItem(item);
      final placed = placeItemAt(next, index, fitted);
      next = identical(placed, next)
          ? placeItemInFirstFreeSlot(next, fitted)
          : placed;
      placedIds
        ..add(item.id)
        ..addAll(item.apps.map((app) => app.id));
    }

    for (final item in appsById.values) {
      if (placedIds.contains(item.id) || offHome.contains(item.id)) {
        continue;
      }
      next = placeItemAfter(next, currentSlots.length, item);
      placedIds.add(item.id);
    }
    return next;
  }

  /// The item ids of the installed apps that none of [layouts] places, in
  /// a folder or not, and [offHome] does not hold: apps home has not seen.
  static List<String> unseenAppIds(
    List<DesktopApp> apps,
    Iterable<LocalFlutterApplication> localApps,
    Iterable<List<HomeLayoutSlot?>> layouts,
    Iterable<String> offHome,
  ) {
    final seen = <String>{...offHome};
    for (final layout in layouts) {
      for (final slot in layout) {
        if (slot == null) continue;
        seen
          ..add(slot.id)
          ..addAll(slot.children ?? const []);
      }
    }
    return [
      for (final id in _appItemsById(apps, localApps).keys)
        if (!seen.contains(id)) id,
    ];
  }

  /// The apps with item ids [ids] that are installed, in that order.
  static List<HomeGridItem> appItems(
    Iterable<String> ids,
    List<DesktopApp> apps,
    Iterable<LocalFlutterApplication> localApps,
  ) {
    final appsById = _appItemsById(apps, localApps);
    return [for (final id in ids) ?appsById[id]];
  }

  static Map<String, HomeGridItem> _appItemsById(
    List<DesktopApp> apps,
    Iterable<LocalFlutterApplication> localApps,
  ) {
    return <String, HomeGridItem>{
      for (final app in apps) 'app:${app.id}': HomeGridItem.app(app),
      for (final app in localApps)
        'local:${app.id}': HomeGridItem.localApp(app),
    };
  }

  /// A folder needs two apps; with one left it becomes that app.
  static HomeGridItem? _folderOrSingleApp(
    String id,
    String name,
    List<HomeGridItem> apps,
  ) {
    return switch (apps.length) {
      0 => null,
      1 => apps.single,
      _ => HomeGridItem.folder(id: id, name: name, apps: apps),
    };
  }

  /// Maximum rows an item may span in the current grid (above the bottom row
  /// when one exists), or null before [rows] is known and without [pageSize].
  static int? maxRowSpan({int? pageSize}) {
    final cols = math.max(1, columns);
    int? limit;
    if (rows >= 2) {
      limit = rows - 1;
    } else if (rows == 1) {
      limit = 1;
    }
    if (pageSize != null && pageSize > 0) {
      final pageRows = math.max(1, pageSize ~/ cols);
      limit = limit == null ? pageRows : math.min(limit, pageRows);
    }
    return limit;
  }

  /// [item] shrunk to the current grid's columns and usable rows (above the
  /// bottom row when one exists), or [item] itself when it already fits.
  static HomeGridItem fitItem(HomeGridItem item, {int? pageSize}) {
    if (!item.resizable) return item;
    final maxCols = math.max(1, columns);
    final maxRows = maxRowSpan(pageSize: pageSize);
    final targetCols = math.min(item.colSpan, maxCols);
    final targetRows = maxRows == null
        ? item.rowSpan
        : math.min(item.rowSpan, maxRows);
    if (item.isWidget &&
        (targetCols < item.minColSpan || targetRows < item.minRowSpan)) {
      final minCols = math.min(item.minColSpan, targetCols);
      final minRows = math.min(item.minRowSpan, targetRows);
      return item
          .withWidgetSpanBounds(
            minColSpan: minCols,
            maxColSpan: math.max(minCols, math.min(item.maxColSpan, maxCols)),
            minRowSpan: minRows,
            maxRowSpan: maxRows == null
                ? item.maxRowSpan
                : math.max(minRows, math.min(item.maxRowSpan, maxRows)),
          )
          .resize(colSpan: targetCols, rowSpan: targetRows);
    }
    if (targetCols == item.colSpan && targetRows == item.rowSpan) {
      return item;
    }
    return item.resize(colSpan: targetCols, rowSpan: targetRows);
  }

  /// [slots] placed one after another, in order, into the current columns
  /// and pages of [pageSize]: the first layout of an orientation, from the
  /// other's. A widget wider or taller than the usable grid shrinks to fit it.
  static List<HomeGridItem?> reflowSlots(
    List<HomeGridItem?> slots,
    int pageSize,
  ) {
    var next = <HomeGridItem?>[];
    var index = 0;
    for (final slot in slots) {
      if (slot == null) continue;
      final item = fitItem(slot, pageSize: pageSize);
      final target =
          _findReflowSlot(next, index, item, pageSize) ??
          math.max(index, _occupiedEnd(next));
      next = ensureListLength(next, cellsFor(target, item).last + 1);
      next[target] = item;
      index = target + 1;
    }
    return next;
  }

  /// What [action] returns with the grid as [grid], which slots laid out for
  /// other columns than the shown ones need.
  static T inGrid<T>(HomeGridSize? grid, T Function() action) {
    if (grid == null) return action();
    final shown = (columns: columns, rows: rows);
    columns = grid.columns;
    rows = grid.rows;
    try {
      return action();
    } finally {
      columns = shown.columns;
      rows = shown.rows;
    }
  }

  /// [slots], laid out for [from], moved into the current grid. Every page
  /// keeps its items: those of its bottom row stay there, closing up when it
  /// got too short, and the others follow each other in order above it, or
  /// stay in their cells when only the rows changed. Items that no longer fit
  /// go before the next page's.
  static List<HomeGridItem?> regrid(
    List<HomeGridItem?> slots,
    HomeGridSize from,
  ) {
    final pageRows = math.max(1, rows);
    final upperRows = pageRows < 2 ? pageRows : pageRows - 1;
    final pageSize = columns * pageRows;
    final fromPageSize = from.columns * from.rows;
    final keepsCells = from.columns == columns;
    final kept = <int, HomeGridItem>{};
    final pages = <({List<HomeGridItem> above, Map<int, HomeGridItem> bottom})>[
      for (var start = 0; start < slots.length; start += fromPageSize)
        (above: [], bottom: {}),
    ];
    for (final (index, slot) in slots.indexed) {
      if (slot == null) continue;
      final page = pages[index ~/ fromPageSize];
      final item = fitItem(slot, pageSize: pageSize);
      final row = index % fromPageSize ~/ from.columns;
      if (rows >= 2 && from.rows >= 2 && row == from.rows - 1) {
        page.bottom[index % from.columns] = item;
      } else if (keepsCells && row < upperRows) {
        kept[index ~/ fromPageSize * pageSize + index % fromPageSize] = item;
      } else {
        page.above.add(item);
      }
    }

    var next = <HomeGridItem?>[];
    void put(int index, HomeGridItem item) {
      next = ensureListLength(next, cellsFor(index, item).last + 1);
      next[index] = item;
    }

    for (final (page, (:above, :bottom)) in pages.indexed) {
      final start = (page + 1) * pageSize - columns;
      final short = bottom.entries.any(
        (entry) => entry.key + entry.value.colSpan > columns,
      );
      var free = 0;
      for (final MapEntry(key: column, value: item) in bottom.entries) {
        final index = start + (short ? free : column);
        if (canPlaceAt(next, index, item, pageSize, ignoreAnchors: const {})) {
          put(index, item);
          free += item.colSpan;
        } else {
          above.add(item);
        }
      }
    }
    for (final MapEntry(key: index, value: item) in kept.entries) {
      if (canPlaceAt(next, index, item, pageSize, ignoreAnchors: const {})) {
        put(index, item);
      } else {
        pages[index ~/ pageSize].above.add(item);
      }
    }
    var index = 0;
    for (final (page, (:above, bottom: _)) in pages.indexed) {
      index = math.max(index, page * pageSize);
      for (final item in above) {
        final target =
            _findReflowSlot(
              next,
              index,
              item,
              pageSize,
              aboveBottomRow: true,
            ) ??
            math.max(index, _occupiedEnd(next));
        put(target, item);
        index = target + 1;
      }
    }
    return next;
  }

  // Placement ----------------------------------------------------------------

  static List<HomeGridItem?> placeItemAt(
    List<HomeGridItem?> slots,
    int index,
    HomeGridItem item,
  ) {
    if (!itemFitsAtColumn(item, index) || !_allowed(index, item)) {
      return slots;
    }

    final cells = cellsFor(index, item);
    final blocked = cells.any((cell) => anchorForCell(cell, slots) != null);
    if (blocked) {
      return slots;
    }

    final next = ensureListLength([...slots], cells.last + 1);
    next[index] = item;
    return next;
  }

  /// Places [item] on [preferredPage] when a free span exists there, otherwise
  /// on the next free slot after [preferredPage].
  static List<HomeGridItem?> placeWidgetOnPage(
    List<HomeGridItem?> slots,
    HomeGridItem item,
    int preferredPage,
    int pageSize,
  ) {
    final safePage = math.max(0, preferredPage);
    final start = pageSize > 0 ? safePage * pageSize : 0;
    return placeItemAfter(slots, start, fitItem(item, pageSize: pageSize));
  }

  /// Removes every slot with item [id]. Returns null if absent.
  static List<HomeGridItem?>? removeItem(List<HomeGridItem?> slots, String id) {
    if (!slots.any((item) => item?.id == id)) return null;
    return [for (final item in slots) item?.id == id ? null : item];
  }

  /// Whether [item] can be removed: a widget, or a clock beside another. Home
  /// keeps its last clock.
  static bool canRemove(List<HomeGridItem?> slots, HomeGridItem item) =>
      item.isWidget || item.isClock && clocksIn(slots).length > 1;

  /// Every clock on [slots], in slot order.
  static Iterable<HomeGridItem> clocksIn(List<HomeGridItem?> slots) =>
      slots.nonNulls.where((item) => item.isClock);

  /// Every placed widget on [slots], in slot order.
  static Iterable<HomeGridItem> widgetsIn(List<HomeGridItem?> slots) sync* {
    for (final item in slots) {
      if (item != null && item.isWidget) yield item;
    }
  }

  static List<HomeGridItem?> placeItemInFirstFreeSlot(
    List<HomeGridItem?> slots,
    HomeGridItem item,
  ) {
    return placeItemAfter(slots, 0, item);
  }

  static List<HomeGridItem?> placeItemAfter(
    List<HomeGridItem?> slots,
    int startIndex,
    HomeGridItem item,
  ) {
    final fitted = fitItem(item);
    final start = math.max(0, startIndex);
    final target =
        _findLegalSlot(slots, start, fitted) ??
        math.max(start, _occupiedEnd(slots));
    final next = ensureListLength([
      ...slots,
    ], cellsFor(target, fitted).last + 1);
    next[target] = fitted;
    return next;
  }

  static int? _findReflowSlot(
    List<HomeGridItem?> slots,
    int startIndex,
    HomeGridItem item,
    int pageSize, {
    bool aboveBottomRow = false,
  }) {
    if (columns <= 0 || pageSize <= 0) return null;
    final start = math.max(0, startIndex);
    final end = _occupiedEnd(slots);
    final gridPageSize = rows >= 2 ? columns * rows : 0;
    final cycle = gridPageSize > 0 ? _lcm(pageSize, gridPageSize) : pageSize;
    final limit = math.max(math.max(start, end), gridPageSize) + cycle;
    for (var index = start; index < limit; index += 1) {
      if (aboveBottomRow && inBottomRow(index)) continue;
      if (canPlaceAt(slots, index, item, pageSize, ignoreAnchors: const {})) {
        return index;
      }
    }
    return null;
  }

  static int? _findLegalSlot(
    List<HomeGridItem?> slots,
    int startIndex,
    HomeGridItem item,
  ) {
    if (columns <= 0) return null;
    final start = math.max(0, startIndex);
    final end = _occupiedEnd(slots);
    final gridPageSize = rows >= 2 ? columns * rows : 0;
    final cycle = gridPageSize > 0 ? gridPageSize : columns;
    final limit = math.max(math.max(start, end), gridPageSize) + cycle;
    for (var index = start; index < limit; index += 1) {
      if (!itemFitsAtColumn(item, index) || !_allowed(index, item)) {
        continue;
      }
      final cells = cellsFor(index, item);
      if (cells.any((cell) => anchorForCell(cell, slots) != null)) {
        continue;
      }
      return index;
    }
    return null;
  }

  static int _occupiedEnd(List<HomeGridItem?> slots) {
    var end = slots.length;
    if (columns <= 0) return end;
    for (var index = 0; index < slots.length; index += 1) {
      final item = slots[index];
      if (item != null) {
        end = math.max(end, cellsFor(index, item).last + 1);
      }
    }
    return end;
  }

  static int _gcd(int a, int b) {
    var x = a.abs();
    var y = b.abs();
    while (y != 0) {
      final next = x % y;
      x = y;
      y = next;
    }
    return x == 0 ? 1 : x;
  }

  static int _lcm(int a, int b) => (a ~/ _gcd(a, b)) * b;

  /// The first free cell for a single-cell item at or after [index] on its
  /// page, else anywhere after it.
  static int freeCellNear(List<HomeGridItem?> slots, int index, int pageSize) {
    bool free(int cell) =>
        anchorForCell(cell, slots) == null && _singleAllowed(cell);
    final pageStart = index - index % pageSize;
    for (var cell = index; cell < pageStart + pageSize; cell += 1) {
      if (free(cell)) return cell;
    }
    for (var cell = pageStart; cell < index; cell += 1) {
      if (free(cell)) return cell;
    }
    for (var cell = pageStart + pageSize; ; cell += 1) {
      if (free(cell)) return cell;
    }
  }

  /// Whether [cell] is in a bottom row, which sits apart at the bottom of
  /// the screen.
  static bool inBottomRow(int cell) =>
      rows >= 2 && (cell % (columns * rows)) ~/ columns == rows - 1;

  /// Whether a single-cell item may take [cell]: with [sharedBottomRow],
  /// only the first page's bottom row takes items.
  static bool _singleAllowed(int cell) =>
      !sharedBottomRow || cell < columns * rows || !inBottomRow(cell);

  /// Whether [item] anchored at [index] keeps the bottom row's rules: only
  /// single-row items go there.
  static bool _allowed(int index, HomeGridItem item) {
    if (rows < 2) return true;
    for (final cell in cellsFor(index, item)) {
      if (inBottomRow(cell) && (item.rowSpan > 1 || !_singleAllowed(cell))) {
        return false;
      }
    }
    return true;
  }

  /// [slots] with each item the grid's columns or bottom row's rules leave out
  /// shrunk to fit and moved to the next cell that takes it; [slots] itself
  /// when every item already fits and keeps them.
  static List<HomeGridItem?> conform(List<HomeGridItem?> slots) {
    var next = slots;
    for (var index = 0; index < slots.length; index += 1) {
      final item = slots[index];
      if (item == null) continue;
      final fitted = fitItem(item);
      final resized =
          fitted.colSpan != item.colSpan || fitted.rowSpan != item.rowSpan;
      final legalHere =
          itemFitsAtColumn(fitted, index) && _allowed(index, fitted);
      if (!resized && legalHere) continue;

      final cleared = [...next]..[index] = null;
      if (legalHere) {
        final placed = placeItemAt(cleared, index, fitted);
        if (!identical(placed, cleared)) {
          next = placed;
          continue;
        }
      }
      final target = _findLegalSlot(cleared, index, fitted);
      if (target != null) {
        next = ensureListLength(cleared, cellsFor(target, fitted).last + 1);
        next[target] = fitted;
      } else if (resized) {
        next = ensureListLength(cleared, cellsFor(index, fitted).last + 1);
        next[index] = fitted;
      }
    }
    return next;
  }

  /// [slots] without [page]: later pages move back one, and the page's
  /// items go to the next free cells from where it was. With
  /// [sharedBottomRow] the first page's bottom row stays.
  static List<HomeGridItem?> removePage(
    List<HomeGridItem?> slots,
    int page,
    int pageSize,
  ) {
    final start = page * pageSize;
    final end = math.min(start + pageSize, slots.length);
    if (start >= slots.length) return slots;
    final kept = <int, HomeGridItem>{};
    final displaced = <HomeGridItem>[];
    for (var index = start; index < end; index += 1) {
      final item = slots[index];
      if (item == null) continue;
      if (sharedBottomRow && page == 0 && inBottomRow(index)) {
        kept[index] = item;
      } else {
        displaced.add(item);
      }
    }
    var next = [...slots.sublist(0, start), ...slots.sublist(end)];
    for (final MapEntry(key: index, value: item) in kept.entries) {
      final fitted = fitItem(item);
      final placed = placeItemAt(next, index, fitted);
      next = identical(placed, next)
          ? placeItemAfter(next, start, fitted)
          : placed;
    }
    for (final item in displaced) {
      next = placeItemAfter(next, start, item);
    }
    return next;
  }

  static bool itemFitsAtColumn(HomeGridItem item, int index) {
    final column = index % columns;
    return column + item.colSpan <= columns;
  }

  static bool itemFitsInPage(
    int index,
    HomeGridItem item,
    int pageSize, {
    int? columns,
  }) {
    final columnCount = columns ?? HomeGridLayout.columns;
    if (index < 0 ||
        pageSize <= 0 ||
        index % columnCount + item.colSpan > columnCount) {
      return false;
    }
    final lastCell =
        index + (item.rowSpan - 1) * columnCount + item.colSpan - 1;
    return index ~/ pageSize == lastCell ~/ pageSize;
  }

  static List<int> cellsFor(int index, HomeGridItem item, {int? columns}) {
    columns ??= HomeGridLayout.columns;
    final baseRow = index ~/ columns;
    final baseColumn = index % columns;
    return [
      for (var row = 0; row < item.rowSpan; row += 1)
        for (var column = 0; column < item.colSpan; column += 1)
          (baseRow + row) * columns + baseColumn + column,
    ];
  }

  static int? anchorForCell(int cell, List<HomeGridItem?> slots) {
    if (cell < 0) return null;
    final row = cell ~/ columns;
    final column = cell % columns;
    // Only anchors in the largest item's footprint can cover this cell.
    // Hit testing and drag placement allocate no temporary cell lists.
    final firstRow = math.max(0, row - HomeGridItem.largestRowSpan + 1);
    final firstColumn = math.max(0, column - HomeGridItem.largestColSpan + 1);
    for (var anchorRow = firstRow; anchorRow <= row; anchorRow++) {
      for (
        var anchorColumn = firstColumn;
        anchorColumn <= column;
        anchorColumn++
      ) {
        final index = anchorRow * columns + anchorColumn;
        if (index >= slots.length) break;
        final item = slots[index];
        if (item != null &&
            row - anchorRow < item.rowSpan &&
            column - anchorColumn < item.colSpan) {
          return index;
        }
      }
    }
    return null;
  }

  static List<HomeGridItem?> ensureListLength(
    List<HomeGridItem?> slots,
    int length,
  ) {
    if (slots.length >= length) {
      return slots;
    }
    return [...slots, for (var i = slots.length; i < length; i += 1) null];
  }

  static bool canPlaceAt(
    List<HomeGridItem?> slots,
    int index,
    HomeGridItem item,
    int pageSize, {
    required Set<int> ignoreAnchors,
  }) {
    if (!itemFitsInPage(index, item, pageSize) || !_allowed(index, item)) {
      return false;
    }

    for (final cell in cellsFor(index, item)) {
      final occupant = anchorForCell(cell, slots);
      if (occupant != null && !ignoreAnchors.contains(occupant)) {
        return false;
      }
    }
    return true;
  }

  // Moving -------------------------------------------------------------------

  /// Moves the item at [fromIndex] so its anchor lands on [toIndex]. An item
  /// already there trades places with it.
  static bool canMoveSlot(
    List<HomeGridItem?> slots,
    int fromIndex,
    int toIndex,
    int pageSize,
  ) {
    if (fromIndex == toIndex ||
        fromIndex < 0 ||
        toIndex < 0 ||
        fromIndex >= slots.length) {
      return false;
    }

    final source = slots[fromIndex];
    if (source == null) {
      return false;
    }

    final targetAnchor = anchorForCell(toIndex, slots) ?? toIndex;
    if (targetAnchor == fromIndex) {
      return false;
    }
    final target = targetAnchor < slots.length ? slots[targetAnchor] : null;
    if (target == null) {
      return canPlaceAt(
        slots,
        toIndex,
        source,
        pageSize,
        ignoreAnchors: {fromIndex},
      );
    }

    return canPlaceAt(
          slots,
          targetAnchor,
          source,
          pageSize,
          ignoreAnchors: {fromIndex, targetAnchor},
        ) &&
        canPlaceAt(
          slots,
          fromIndex,
          target,
          pageSize,
          ignoreAnchors: {fromIndex, targetAnchor},
        );
  }

  /// The anchor an item displaced by a move from [fromIndex] to [toIndex]
  /// had, or null when that cell is empty.
  static int? swapPartner(
    List<HomeGridItem?> slots,
    int fromIndex,
    int toIndex,
  ) {
    final anchor = anchorForCell(toIndex, slots);
    return anchor == fromIndex ? null : anchor;
  }

  static List<HomeGridItem?>? moveSlot(
    List<HomeGridItem?> slots,
    int fromIndex,
    int toIndex,
    int pageSize,
  ) {
    if (!canMoveSlot(slots, fromIndex, toIndex, pageSize)) {
      return null;
    }

    final source = slots[fromIndex]!;
    final targetAnchor = anchorForCell(toIndex, slots) ?? toIndex;
    final target = targetAnchor < slots.length ? slots[targetAnchor] : null;
    final requiredLength = [
      ...cellsFor(targetAnchor, source),
      if (target != null) ...cellsFor(fromIndex, target),
    ].reduce(math.max);

    final next = ensureListLength([...slots], requiredLength + 1);
    next[fromIndex] = target;
    next[targetAnchor] = source;
    return next;
  }

  // Resizing -----------------------------------------------------------------

  /// Whether the item at [index] can take [colSpan] x [rowSpan] with its
  /// anchor moved to [anchor]: a widget grows from its left or top edge by
  /// moving its anchor. The anchor stays on the item's page.
  static bool canResizeSlot(
    List<HomeGridItem?> slots,
    int index,
    int anchor,
    int colSpan,
    int rowSpan,
    int pageSize,
  ) {
    if (index < 0 || index >= slots.length || anchor < 0) {
      return false;
    }

    final source = slots[index];
    if (source == null || !source.resizable) {
      return false;
    }
    if (anchor ~/ pageSize != index ~/ pageSize ||
        colSpan < source.minColSpan ||
        colSpan > source.maxColSpan ||
        rowSpan < source.minRowSpan ||
        rowSpan > source.maxRowSpan) {
      return false;
    }

    final resized = source.resize(colSpan: colSpan, rowSpan: rowSpan);
    return canPlaceAt(slots, anchor, resized, pageSize, ignoreAnchors: {index});
  }

  static List<HomeGridItem?>? resizeSlot(
    List<HomeGridItem?> slots,
    int index,
    int anchor,
    int colSpan,
    int rowSpan,
    int pageSize,
  ) {
    if (!canResizeSlot(slots, index, anchor, colSpan, rowSpan, pageSize)) {
      return null;
    }

    final resized = slots[index]!.resize(colSpan: colSpan, rowSpan: rowSpan);
    final next = ensureListLength([
      ...slots,
    ], cellsFor(anchor, resized).last + 1);
    next[index] = null;
    next[anchor] = resized;
    return next;
  }

  // Folders ------------------------------------------------------------------

  /// Whether dropping the item at [fromIndex] on [targetIndex] makes or fills
  /// a folder: an app dropped on another app or on a folder.
  static bool canMerge(
    List<HomeGridItem?> slots,
    int fromIndex,
    int targetIndex,
  ) {
    if (fromIndex == targetIndex ||
        fromIndex < 0 ||
        fromIndex >= slots.length ||
        targetIndex < 0 ||
        targetIndex >= slots.length) {
      return false;
    }
    final source = slots[fromIndex];
    final target = slots[targetIndex];
    return source != null &&
        source.isApp &&
        target != null &&
        (target.isApp || target.isFolder);
  }

  /// Drops the app at [fromIndex] on [targetIndex]. Two apps become a new
  /// folder [folderId] named [folderName] in the target's cell; a folder
  /// takes the app as its last entry.
  static List<HomeGridItem?>? merge(
    List<HomeGridItem?> slots,
    int fromIndex,
    int targetIndex, {
    required String folderId,
    required String folderName,
  }) {
    if (!canMerge(slots, fromIndex, targetIndex)) {
      return null;
    }
    final next = [...slots];
    next[targetIndex] = _withApp(
      slots[targetIndex]!,
      slots[fromIndex]!,
      folderId: folderId,
      folderName: folderName,
    );
    next[fromIndex] = null;
    return next;
  }

  static HomeGridItem _withApp(
    HomeGridItem target,
    HomeGridItem app, {
    required String folderId,
    required String folderName,
  }) {
    return target.isFolder
        ? target.withFolder(apps: [...target.folderApps, app])
        : HomeGridItem.folder(
            id: folderId,
            name: folderName,
            apps: [target, app],
          );
  }

  /// Takes [appId] out of the folder at [folderIndex]. A folder left with
  /// one app becomes that app, in the folder's cell.
  static ({List<HomeGridItem?> slots, HomeGridItem app})? takeFromFolder(
    List<HomeGridItem?> slots,
    int folderIndex,
    String appId,
  ) {
    final folder = folderIndex >= 0 && folderIndex < slots.length
        ? slots[folderIndex]
        : null;
    if (folder == null || !folder.isFolder) {
      return null;
    }
    final app = folder.folderApps.where((item) => item.id == appId).firstOrNull;
    if (app == null) {
      return null;
    }
    final next = [...slots];
    next[folderIndex] = _folderOrSingleApp(folder.id, folder.folderName!, [
      for (final item in folder.folderApps)
        if (item.id != appId) item,
    ]);
    return (slots: next, app: app);
  }

  /// Moves [appId] out of the folder at [folderIndex] to the grid. It lands
  /// on [toIndex] when that cell is free, else in the nearest free cell.
  static List<HomeGridItem?>? moveOutOfFolder(
    List<HomeGridItem?> slots,
    int folderIndex,
    String appId,
    int toIndex,
    int pageSize,
  ) {
    final taken = takeFromFolder(slots, folderIndex, appId);
    if (taken == null) {
      return null;
    }
    final cell = freeCellNear(taken.slots, toIndex, pageSize);
    final next = ensureListLength([...taken.slots], cell + 1);
    next[cell] = taken.app;
    return next;
  }

  /// Moves [appId] from the folder at [folderIndex] into the app or folder
  /// at [targetIndex].
  static List<HomeGridItem?>? moveFromFolderInto(
    List<HomeGridItem?> slots,
    int folderIndex,
    String appId,
    int targetIndex, {
    required String folderId,
    required String folderName,
  }) {
    if (folderIndex == targetIndex) {
      return null;
    }
    final target = targetIndex >= 0 && targetIndex < slots.length
        ? slots[targetIndex]
        : null;
    if (target == null || !(target.isApp || target.isFolder)) {
      return null;
    }
    final taken = takeFromFolder(slots, folderIndex, appId);
    if (taken == null) {
      return null;
    }
    final next = [...taken.slots];
    next[targetIndex] = _withApp(
      target,
      taken.app,
      folderId: folderId,
      folderName: folderName,
    );
    return next;
  }

  /// Moves [appId] to [position] within the folder at [folderIndex].
  static List<HomeGridItem?>? reorderFolder(
    List<HomeGridItem?> slots,
    int folderIndex,
    String appId,
    int position,
  ) {
    final folder = slots[folderIndex];
    if (folder == null || !folder.isFolder) {
      return null;
    }
    final apps = [...folder.folderApps];
    final from = apps.indexWhere((item) => item.id == appId);
    if (from < 0) {
      return null;
    }
    final to = position.clamp(0, apps.length - 1).toInt();
    if (from == to) {
      return null;
    }
    apps.insert(to, apps.removeAt(from));
    return [...slots]..[folderIndex] = folder.withFolder(apps: apps);
  }

  static List<HomeGridItem?>? renameFolder(
    List<HomeGridItem?> slots,
    int folderIndex,
    String name,
  ) {
    final folder = slots[folderIndex];
    if (folder == null || !folder.isFolder || folder.folderName == name) {
      return null;
    }
    return [...slots]..[folderIndex] = folder.withFolder(name: name);
  }

  /// A folder id no slot uses yet.
  static String newFolderId(List<HomeGridItem?> slots) =>
      _newId(HomeGridItem.folderIdPrefix, slots);

  static String newClockId(HomeClockFace face, List<HomeGridItem?> slots) =>
      _newId('${HomeGridItem.clockIdPrefix}${face.name}:', slots);

  static String _newId(String prefix, List<HomeGridItem?> slots) {
    final used = {for (final item in slots) ?item?.id};
    var seed = DateTime.now().microsecondsSinceEpoch;
    while (used.contains('$prefix${seed.toRadixString(36)}')) {
      seed += 1;
    }
    return '$prefix${seed.toRadixString(36)}';
  }

  static double rectOverlapArea(Rect a, Rect b) {
    final left = math.max(a.left, b.left);
    final right = math.min(a.right, b.right);
    final top = math.max(a.top, b.top);
    final bottom = math.min(a.bottom, b.bottom);
    if (right <= left || bottom <= top) {
      return 0;
    }
    return (right - left) * (bottom - top);
  }
}
