import 'dart:convert';
import 'dart:io';

import '../runtime_paths.dart';
import '../models/home_grid_item.dart';

/// Whether `layout.json` was loaded cleanly, absent on first boot, or failed
/// to read/parse. Only [loaded] and [missing] are authoritative for widget
/// reconciliation; [failed] preserves the corrupt file and sends a
/// non-authoritative sync so providers do not drop widget bindings.
enum HomeLayoutLoadStatus { loaded, missing, failed }

/// The saved home layouts.
class HomeSavedLayouts {
  const HomeSavedLayouts({
    this.layouts = const {},
    this.unassigned,
    this.grids = const {},
    this.pages = const {},
    this.drawer = false,
    this.offHome = const [],
    this.newAppsOnHome = true,
    this.sharedBottomRow = false,
    this.loadStatus = HomeLayoutLoadStatus.loaded,
  });

  final Map<HomeOrientation, List<HomeLayoutSlot?>> layouts;

  /// The grid each orientation's layout was made for. Files from before it
  /// was kept have none.
  final Map<HomeOrientation, HomeGridSize> grids;

  /// Pages the user added in each orientation, empty ones included. Home
  /// shows at least as many pages as its items need.
  final Map<HomeOrientation, int> pages;

  /// A swipe up on home opens every app in a drawer.
  final bool drawer;

  /// The apps taken off home, by item id, in the order they left. Only the
  /// drawer shows them; without the drawer every app is on home.
  final List<String> offHome;

  /// Apps installed later go on home. Off, with the drawer on, only the
  /// drawer shows them until the user puts them on home.
  final bool newAppsOnHome;

  /// The bottom row of the first page shows on every page; the other pages
  /// leave their bottom row free.
  final bool sharedBottomRow;

  /// A layout not yet shown in any orientation, as in files from before
  /// orientations: it belongs to whichever orientation home shows first.
  final List<HomeLayoutSlot?>? unassigned;

  final HomeLayoutLoadStatus loadStatus;

  /// True when the loaded layout is authoritative (clean parse or genuinely
  /// missing on first boot), false when an I/O or JSON parse error occurred.
  bool get isAuthoritative => loadStatus != HomeLayoutLoadStatus.failed;
}

class HomeLayoutRepository {
  HomeLayoutRepository({required this._paths});

  final RuntimePaths _paths;

  /// What to save next, while a save runs: only the newest matters.
  String? _next;
  Future<void>? _saving;

  Future<HomeSavedLayouts> readSavedLayouts() async {
    File? file;
    try {
      file = await _paths.layoutFile();
      if (!await file.exists()) {
        return const HomeSavedLayouts(loadStatus: HomeLayoutLoadStatus.missing);
      }

      final decoded = jsonDecode(await file.readAsString());
      if (decoded is! Map<String, Object?>) {
        await _backupCorruptFile(file);
        return const HomeSavedLayouts(loadStatus: HomeLayoutLoadStatus.failed);
      }

      List<HomeLayoutSlot?>? read(String key) => switch (decoded[key]) {
        final List rawSlots =>
          rawSlots.map(_decodeSlot).toList(growable: false),
        _ => null,
      };
      final pages = decoded['pages'];
      final grids = decoded['grids'];
      return HomeSavedLayouts(
        layouts: {
          for (final orientation in HomeOrientation.values)
            orientation: ?read(orientation.name),
        },
        grids: {
          if (grids is Map)
            for (final orientation in HomeOrientation.values)
              if (grids[orientation.name]
                  case {'columns': final int columns, 'rows': final int rows}
                  when columns > 0 && rows > 0)
                orientation: (columns: columns, rows: rows),
        },
        unassigned: read('slots'),
        pages: {
          if (pages is Map)
            for (final orientation in HomeOrientation.values)
              if (pages[orientation.name] case final int count when count > 0)
                orientation: count,
        },
        drawer: decoded['drawer'] == true,
        offHome: switch (decoded['offHome']) {
          final List ids => [
            for (final id in ids)
              if (id is String && id.isNotEmpty) id,
          ],
          _ => const [],
        },
        newAppsOnHome: decoded['newAppsOnHome'] != false,
        sharedBottomRow: decoded['sharedBottomRow'] == true,
        loadStatus: HomeLayoutLoadStatus.loaded,
      );
    } on Object {
      if (file != null) {
        await _backupCorruptFile(file);
      }
      return const HomeSavedLayouts(loadStatus: HomeLayoutLoadStatus.failed);
    }
  }

  static Future<void> _backupCorruptFile(File file) async {
    try {
      if (await file.exists()) {
        await file.copy('${file.path}.corrupt');
      }
    } on Object {
      // Best-effort backup; never mask the load failure.
    }
  }

  /// Saves [saved] once the save before it is done, whole or not at all: home
  /// changes several times in a moment, and two saves writing one file leave
  /// neither.
  Future<void> saveLayouts(HomeSavedLayouts saved) {
    List<Object?> encode(List<HomeLayoutSlot?> slots) =>
        slots.map(_encodeSlot).toList(growable: false);
    _next = jsonEncode({
      'version': 6,
      for (final MapEntry(:key, :value) in saved.layouts.entries)
        key.name: encode(value),
      if (saved.unassigned case final slots?) 'slots': encode(slots),
      if (saved.grids.isNotEmpty)
        'grids': {
          for (final MapEntry(:key, :value) in saved.grids.entries)
            key.name: {'columns': value.columns, 'rows': value.rows},
        },
      if (saved.pages.isNotEmpty)
        'pages': {
          for (final MapEntry(:key, :value) in saved.pages.entries)
            key.name: value,
        },
      'drawer': saved.drawer,
      if (saved.offHome.isNotEmpty) 'offHome': saved.offHome,
      if (!saved.newAppsOnHome) 'newAppsOnHome': false,
      'sharedBottomRow': saved.sharedBottomRow,
    });
    return _saving ??= _save();
  }

  Future<void> _save() async {
    while (true) {
      final payload = _next;
      if (payload == null) break;
      _next = null;
      try {
        final file = await _paths.layoutFile();
        final temporary = File('${file.path}.tmp');
        await temporary.writeAsString('$payload\n', flush: true);
        await temporary.rename(file.path);
      } on Object {
        // Layout persistence is best effort; the in-memory layout remains
        // valid.
      }
    }
    _saving = null;
  }

  HomeLayoutSlot? _decodeSlot(Object? item) {
    if (item is String && item.isNotEmpty) {
      return HomeLayoutSlot(id: item);
    }

    if (item is Map) {
      final id = item['id'];
      if (id is! String || id.isEmpty) {
        return null;
      }
      final colSpan = item['colSpan'];
      final rowSpan = item['rowSpan'];
      final name = item['name'];
      final apps = item['apps'];
      final instanceId = item['instanceId'];
      final providerId = item['providerId'];
      final widgetKind = item['kind'];
      return HomeLayoutSlot(
        id: id,
        colSpan: colSpan is int ? colSpan : null,
        rowSpan: rowSpan is int ? rowSpan : null,
        name: name is String ? name : null,
        children: apps is List
            ? List<String>.unmodifiable(apps.whereType<String>())
            : null,
        instanceId: instanceId is String && instanceId.isNotEmpty
            ? instanceId
            : null,
        providerId: providerId is String && providerId.isNotEmpty
            ? providerId
            : null,
        widgetKind: widgetKind is String && widgetKind.isNotEmpty
            ? widgetKind
            : null,
      );
    }

    return null;
  }

  Object? _encodeSlot(HomeLayoutSlot? slot) {
    if (slot == null) {
      return null;
    }

    if (slot.instanceId != null &&
        slot.providerId != null &&
        slot.widgetKind != null) {
      return {
        'id': slot.id,
        'instanceId': slot.instanceId,
        'providerId': slot.providerId,
        'kind': slot.widgetKind,
        if (slot.colSpan != null) 'colSpan': slot.colSpan,
        if (slot.rowSpan != null) 'rowSpan': slot.rowSpan,
      };
    }
    if (slot.children case final apps?) {
      return {'id': slot.id, 'name': slot.name, 'apps': apps};
    }
    if (slot.colSpan != null || slot.rowSpan != null) {
      return {'id': slot.id, 'colSpan': slot.colSpan, 'rowSpan': slot.rowSpan};
    }
    return slot.id;
  }
}
