import 'dart:async';
import 'dart:isolate';

import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../local_apps/local_flutter_application.dart';
import '../../models/shell_power_status.dart';
import '../../platform/bridge/weather_client.dart';
import '../../platform/denial_bridge_provider.dart';
import '../../settings/settings_controller.dart';
import '../../state/system_status.dart';
import '../launcher_providers.dart';
import '../models/desktop_app.dart';
import '../models/home_clock_info.dart';
import '../models/home_grid_item.dart';
import '../repositories/desktop_apps_repository.dart';
import '../repositories/home_layout_repository.dart';
import '../services/app_launcher.dart';
import 'home_grid_layout.dart';

final desktopAppsRepositoryProvider = Provider<DesktopAppsRepository>((ref) {
  return DesktopAppsRepository(paths: ref.watch(runtimePathsProvider));
});

final homeLayoutRepositoryProvider = Provider<HomeLayoutRepository>((ref) {
  return HomeLayoutRepository(paths: ref.watch(runtimePathsProvider));
});

final appLauncherProvider = Provider<AppLauncher>((ref) {
  return AppLauncher(bridge: ref.watch(denialBridgeProvider));
});

final homeGridControllerProvider =
    AsyncNotifierProvider<HomeGridController, HomeGridState>(
      HomeGridController.new,
    );

final weatherProvider = StreamProvider<ShellWeatherSnapshot>((ref) async* {
  final bridge = ref.watch(denialBridgeProvider);
  yield bridge.currentWeather;
  yield* bridge.weatherStates;
});

final homeClockProvider = Provider<HomeClockInfo>(
  (ref) => _homeClock(ref, ref.watch(effectivePowerStatusProvider)),
  isAutoDispose: true,
);

/// [homeClockProvider] for a clock that shows no battery: nothing samples the
/// power status for it, and it changes no more than once a minute or with the
/// weather.
final homeTimeProvider = Provider<HomeClockInfo>(
  (ref) => _homeClock(ref, ShellPowerStatus.unknown),
  isAutoDispose: true,
);

HomeClockInfo _homeClock(Ref ref, ShellPowerStatus power) {
  final locale = HomeClockInfo.localeFromEnvironment(
    ref.watch(runtimePathsProvider).environment,
  );
  final temperatureUnit = ref.watch(
    shellSettingsProvider.select(
      (settings) => settings.localization.temperatureUnit,
    ),
  );
  final weather =
      ref.watch(weatherProvider).value ?? ShellWeatherSnapshot.unavailable;
  return HomeClockInfo.fromShell(
    now: ref.watch(clockProvider).value ?? DateTime.now(),
    locale: locale,
    power: power,
    weather: weather,
    temperatureUnit: temperatureUnit,
  );
}

class HomeGridState {
  HomeGridState({
    required List<HomeGridItem?> slots,
    this.page = 0,
    this.pages = 0,
    this.drawer = false,
    List<HomeGridItem> offHome = const [],
    this.newAppsOnHome = true,
    this.sharedBottomRow = false,
    this.layoutAuthoritative = true,
  }) : slots = List.unmodifiable(slots),
       offHome = List.unmodifiable(offHome);

  HomeGridState._({
    required this.slots,
    required this.page,
    required this.pages,
    required this.drawer,
    required this.offHome,
    required this.newAppsOnHome,
    required this.sharedBottomRow,
    required this.layoutAuthoritative,
  });

  final List<HomeGridItem?> slots;
  final int page;

  /// Pages the user made in the shown orientation; home shows more when its
  /// items need them ([HomeGridLayout.pageCount]).
  final int pages;

  /// A swipe up on home opens every app in a drawer.
  final bool drawer;

  /// The apps taken off home, which only the drawer shows. Empty without
  /// the drawer.
  final List<HomeGridItem> offHome;

  /// Apps installed later go on home; off, they wait in the drawer. Only
  /// with the drawer on: without it every app is on home.
  final bool newAppsOnHome;

  /// The first page's bottom row shows on every page.
  final bool sharedBottomRow;

  /// False when `layout.json` failed to read or parse on startup so widget
  /// syncs stay non-authoritative and do not orphan provider bindings.
  final bool layoutAuthoritative;

  /// Every application on the grid, folder contents included.
  Iterable<HomeGridItem> get apps => HomeGridLayout.appsIn(slots);

  /// Every installed application home knows: on the grid, and off it in
  /// the drawer.
  Iterable<HomeGridItem> get catalog => apps.followedBy(offHome);

  /// Every placed external widget on the grid.
  Iterable<HomeGridItem> get widgets => HomeGridLayout.widgetsIn(slots);

  HomeGridState copyWith({
    List<HomeGridItem?>? slots,
    int? page,
    int? pages,
    bool? drawer,
    List<HomeGridItem>? offHome,
    bool? newAppsOnHome,
    bool? sharedBottomRow,
    bool? layoutAuthoritative,
  }) {
    return HomeGridState._(
      slots: slots == null ? this.slots : List.unmodifiable(slots),
      page: page ?? this.page,
      pages: pages ?? this.pages,
      drawer: drawer ?? this.drawer,
      offHome: offHome == null ? this.offHome : List.unmodifiable(offHome),
      newAppsOnHome: newAppsOnHome ?? this.newAppsOnHome,
      sharedBottomRow: sharedBottomRow ?? this.sharedBottomRow,
      layoutAuthoritative: layoutAuthoritative ?? this.layoutAuthoritative,
    );
  }
}

/// The app with item id [id] taken off home from the cell [index], and the
/// slots before and after.
typedef HomeGridRemoval = ({
  String id,
  int index,
  List<HomeGridItem?> before,
  List<HomeGridItem?> after,
});

class HomeGridController extends AsyncNotifier<HomeGridState> {
  static const Duration _periodicRefreshInterval = Duration(minutes: 5);
  static const Duration _visibleRefreshMinInterval = Duration(seconds: 45);
  static const Duration _filesystemRefreshDebounce = Duration(
    milliseconds: 200,
  );

  Timer? _desktopRefreshTimer;
  Timer? _activationRefreshTimer;
  Timer? _filesystemRefreshTimer;
  DesktopAppsWatcher? _desktopAppsWatcher;
  DateTime? _lastDesktopRefresh;
  bool _desktopRefreshInFlight = false;
  bool _desktopRefreshTriggersStarted = false;
  bool _desktopAppsDirty = false;
  bool _launcherActive = true;
  int _buildGeneration = 0;

  /// The orientation the slots are laid out for; null while they belong to
  /// whichever orientation the grid shows first.
  HomeOrientation? _orientation;

  /// Every orientation's saved layout, the shown one as of its last save.
  Map<HomeOrientation, List<HomeLayoutSlot?>> _layouts = {};

  /// The grid each orientation's layout is for, the shown one's included.
  Map<HomeOrientation, HomeGridSize> _grids = {};

  /// Layouts left for another grid, until the shell restarts.
  final _left =
      <
        (HomeOrientation, HomeGridSize),
        ({List<HomeLayoutSlot?> slots, HomeGridSize grid, int pages})
      >{};

  /// Pages the user made in each orientation.
  Map<HomeOrientation, int> _pages = {};

  /// The item ids of the apps taken off home that are installed: one
  /// installed again later is back on home.
  List<String> _offHome = const [];

  @override
  Future<HomeGridState> build() async {
    final generation = ++_buildGeneration;
    _desktopRefreshTimer = null;
    _activationRefreshTimer = null;
    _filesystemRefreshTimer = null;
    _desktopAppsWatcher = null;
    _lastDesktopRefresh = null;
    _desktopRefreshInFlight = false;
    _desktopRefreshTriggersStarted = false;
    _desktopAppsDirty = false;
    _launcherActive = true;
    ref.onDispose(() {
      if (_buildGeneration == generation) {
        _buildGeneration++;
      }
      _activationRefreshTimer?.cancel();
      _activationRefreshTimer = null;
      _desktopRefreshTimer?.cancel();
      _desktopRefreshTimer = null;
      _filesystemRefreshTimer?.cancel();
      _filesystemRefreshTimer = null;
      unawaited(_desktopAppsWatcher?.dispose());
      _desktopAppsWatcher = null;
      _desktopRefreshTriggersStarted = false;
    });
    final appsRepository = ref.watch(desktopAppsRepositoryProvider);
    final layoutRepository = ref.watch(homeLayoutRepositoryProvider);
    final localApps = ref
        .watch(localFlutterApplicationRegistryProvider)
        .applications
        .toList(growable: false);
    try {
      final apps = await _loadApplications(appsRepository, reason: 'initial');
      final saved = await layoutRepository.readSavedLayouts();
      // Portrait first, which is where a phone starts.
      final orientation = HomeOrientation.values
          .where(saved.layouts.containsKey)
          .firstOrNull;
      final savedLayout = orientation == null
          ? saved.unassigned
          : saved.layouts[orientation];
      // Without the drawer every app is on home.
      var offHome = saved.drawer ? saved.offHome : const <String>[];
      // Apps installed while the shell was down wait in the drawer when
      // new apps stay off home. Without a saved layout home takes them all.
      final unseen =
          saved.drawer &&
              !saved.newAppsOnHome &&
              saved.loadStatus == HomeLayoutLoadStatus.loaded
          ? HomeGridLayout.unseenAppIds(apps, localApps, [
              ...saved.layouts.values,
              ?saved.unassigned,
            ], offHome)
          : const <String>[];
      offHome = [...offHome, ...unseen];
      // In the grid it was saved in: home moves it into another once shown.
      final slots = HomeGridLayout.inGrid(
        saved.grids[orientation],
        () => HomeGridLayout.initialSlotsForApps(
          apps,
          localApps,
          savedLayout,
          offHome: offHome.toSet(),
        ),
      );
      final offHomeApps = HomeGridLayout.appItems(offHome, apps, localApps);
      final loaded = HomeGridState(
        slots: slots,
        pages: orientation == null ? 0 : saved.pages[orientation] ?? 0,
        drawer: saved.drawer,
        offHome: offHomeApps,
        newAppsOnHome: saved.newAppsOnHome,
        sharedBottomRow: saved.sharedBottomRow,
        layoutAuthoritative: saved.isAuthoritative,
      );
      if (!_isBuildActive(generation)) {
        return loaded;
      }
      _orientation = orientation;
      _layouts = {...saved.layouts};
      _grids = {...saved.grids};
      _left.clear();
      _pages = {...saved.pages};
      _offHome = [for (final app in offHomeApps) app.id];
      _lastDesktopRefresh = DateTime.now();
      if (saved.isAuthoritative &&
          (unseen.isNotEmpty ||
              _savedLayoutNeedsRefresh(
                apps,
                localApps,
                savedLayout,
                slots,
                offHome.toSet(),
              ))) {
        _save(slots, state: loaded);
      }
      unawaited(_startDesktopRefreshTriggers(generation, appsRepository));
      return loaded;
    } on Object catch (error, stackTrace) {
      Error.throwWithStackTrace(error, stackTrace);
    }
  }

  Future<void> refreshDesktopApps({String reason = 'manual'}) async {
    if (state.asData?.value == null) {
      return;
    }

    if (!_launcherActive && reason != 'manual') {
      return;
    }

    final lastRefresh = _lastDesktopRefresh;
    if (reason == 'launcher-visible' &&
        lastRefresh != null &&
        // A complete watcher already reports every top-level change, so
        // returning home spends no isolate rescanning unchanged entries.
        ((_desktopAppsWatcher?.complete ?? false) ||
            DateTime.now().difference(lastRefresh) <
                _visibleRefreshMinInterval)) {
      return;
    }

    if (_desktopRefreshInFlight) {
      return;
    }

    final generation = _buildGeneration;
    _desktopAppsDirty = false;
    _desktopRefreshInFlight = true;
    try {
      final apps = await _loadApplications(
        ref.read(desktopAppsRepositoryProvider),
        reason: reason,
      );
      if (!_isBuildActive(generation)) {
        return;
      }
      _lastDesktopRefresh = DateTime.now();
      final current = state.asData?.value;
      if (current == null) {
        return;
      }

      // Apps off home are known too: they are not new.
      final currentApps = _appsByGridId([...current.apps, ...current.offHome]);
      final refreshedApps = _appsByGridId(apps.map(HomeGridItem.app));

      final addedIds = refreshedApps.keys
          .where((id) => !currentApps.containsKey(id))
          .toList(growable: false);
      final removedIds = currentApps.keys
          .where((id) => !refreshedApps.containsKey(id))
          .toList(growable: false);
      final updatedIds = refreshedApps.keys
          .where(
            (id) =>
                currentApps.containsKey(id) &&
                !_sameDesktopApp(currentApps[id]!, refreshedApps[id]!),
          )
          .toList(growable: false);

      if (addedIds.isEmpty && removedIds.isEmpty && updatedIds.isEmpty) {
        return;
      }

      final localApps = ref
          .read(localFlutterApplicationRegistryProvider)
          .applications;
      if (current.drawer && !current.newAppsOnHome) {
        // New apps wait in the drawer.
        _offHome = [
          ..._offHome,
          for (final id in addedIds)
            if (!_offHome.contains(id)) id,
        ];
      }
      final slots = HomeGridLayout.refreshSlotsForApps(
        current.slots,
        apps,
        localApps,
        offHome: _offHome.toSet(),
      );
      final offHome = HomeGridLayout.appItems(_offHome, apps, localApps);
      _offHome = [for (final app in offHome) app.id];
      state = AsyncData(current.copyWith(slots: slots, offHome: offHome));
      _save(slots);
    } finally {
      if (_isBuildActive(generation)) {
        _desktopRefreshInFlight = false;
        if (_desktopAppsDirty && _launcherActive) {
          _scheduleFilesystemRefresh();
        }
      }
    }
  }

  void setLauncherActive(bool active) {
    if (_launcherActive == active) {
      return;
    }

    _launcherActive = active;
    _activationRefreshTimer?.cancel();
    _activationRefreshTimer = null;
    if (active) {
      if (_desktopAppsDirty) {
        _scheduleFilesystemRefresh();
        return;
      }
      final generation = _buildGeneration;
      _activationRefreshTimer = Timer(const Duration(milliseconds: 750), () {
        if (!_isBuildActive(generation)) {
          return;
        }
        _activationRefreshTimer = null;
        unawaited(refreshDesktopApps(reason: 'launcher-visible'));
      });
    }
  }

  Future<void> _startDesktopRefreshTriggers(
    int generation,
    DesktopAppsRepository repository,
  ) async {
    try {
      if (_desktopRefreshTriggersStarted) {
        return;
      }
      _desktopRefreshTriggersStarted = true;
      _desktopRefreshTimer = Timer.periodic(_periodicRefreshInterval, (_) {
        if (!_isBuildActive(generation) || !_launcherActive) {
          return;
        }
        unawaited(refreshDesktopApps(reason: 'timer'));
      });
      final watcher = await repository.watchApplications(
        onChanged: () {
          if (!_isBuildActive(generation)) {
            return;
          }
          _desktopAppsDirty = true;
          if (_launcherActive) {
            _scheduleFilesystemRefresh();
          }
        },
      );
      if (!_isBuildActive(generation) || !_desktopRefreshTriggersStarted) {
        await watcher.dispose();
        return;
      }
      _desktopAppsWatcher = watcher;
    } on Object {
      // Filesystem notifications are best effort. Keep the periodic timer as
      // the fallback when the platform cannot establish a watcher.
    }
  }

  void _scheduleFilesystemRefresh() {
    _filesystemRefreshTimer?.cancel();
    _filesystemRefreshTimer = Timer(_filesystemRefreshDebounce, () {
      _filesystemRefreshTimer = null;
      unawaited(refreshDesktopApps(reason: 'filesystem'));
    });
  }

  bool _isBuildActive(int generation) =>
      ref.mounted && generation == _buildGeneration;

  Future<List<DesktopApp>> _loadApplications(
    DesktopAppsRepository repository, {
    required String reason,
  }) {
    return Isolate.run(
      repository.loadApplications,
      debugName: 'denia-launcher-desktop-$reason',
    );
  }

  /// The orientation the grid shows, null before it first lays out.
  HomeOrientation? get orientation => _orientation;

  /// Whether the slots are laid out for [orientation] in [grid].
  bool arrangedFor(HomeOrientation orientation, HomeGridSize grid) =>
      orientation == _orientation && grid == (_grids[orientation] ?? grid);

  /// Notes the grid the arranged slots show in: a layout from before grids
  /// were kept is for the first one it shows in.
  void noteGrid(HomeGridSize grid) {
    final orientation = _orientation;
    if (orientation != null) _grids[orientation] = grid;
  }

  /// Lays the grid out for [orientation], in the grid's current columns and
  /// pages of [pageSize]: its saved layout, moved into the new grid when it
  /// was made for another, or the shown one reflowed into the new pages
  /// when it has none.
  void arrange(HomeOrientation orientation, int pageSize) {
    final current = state.asData?.value;
    final shown = _orientation;
    final columns = HomeGridLayout.columns;
    final grid = (columns: columns, rows: pageSize ~/ columns);
    if (current == null || arrangedFor(orientation, grid)) {
      return;
    }
    _orientation = orientation;
    if (shown == null) {
      // The slots are this orientation's layout from now on.
      _grids[orientation] = grid;
      final slots = HomeGridLayout.conform(current.slots);
      if (!identical(slots, current.slots)) {
        state = AsyncData(current.copyWith(slots: slots));
      }
      _save(slots);
      return;
    }

    _layouts[shown] = _layoutOf(current.slots);
    _pages[shown] = current.pages;
    var saved = _layouts[orientation];
    HomeGridSize? from = _grids[orientation];
    if (saved != null && from != null && from != grid) {
      // Another choice of columns, or a height that takes other rows. Going
      // back to one finds its layout as it was left, as each orientation's
      // is.
      _left[(orientation, from)] = (
        slots: saved,
        grid: from,
        pages: _pages[orientation] ?? 0,
      );
      if (_left.remove((orientation, grid)) case final left?) {
        final placed = {
          for (final layout in _layouts.values)
            for (final slot in layout) ?slot?.id,
        };
        saved = [
          for (final slot in left.slots)
            // Clocks and widgets removed since stay removed.
            slot == null || !slot.inBothOrientations || placed.contains(slot.id)
                ? slot
                : null,
        ];
        from = left.grid;
        _pages[orientation] = left.pages;
      }
    }
    _grids[orientation] = grid;
    var slots = saved == null
        ? HomeGridLayout.reflowSlots(current.slots, pageSize)
        : _slotsOf(current, saved, from);
    if (saved != null) {
      // Keep the union of placed clocks and widgets across portrait and
      // landscape: retain any already present in this orientation and add any
      // from the previous orientation that is missing here. Explicit removal
      // always deletes from every orientation in _remove.
      final existingIds = {for (final item in slots) ?item?.id};
      for (final item in current.slots) {
        if (item == null || !item.resizable || !existingIds.add(item.id)) {
          continue;
        }
        final clamped = HomeGridLayout.fitItem(item, pageSize: pageSize);
        slots = HomeGridLayout.placeItemInFirstFreeSlot(slots, clamped);
      }
    }
    state = AsyncData(
      current.copyWith(slots: slots, pages: _pages[orientation] ?? 0),
    );
    _save(slots);
  }

  /// The slots of the layout [saved], made for the grid [from], in the
  /// current grid.
  List<HomeGridItem?> _slotsOf(
    HomeGridState current,
    List<HomeLayoutSlot?> saved,
    HomeGridSize? from,
  ) {
    List<HomeGridItem?> read() => HomeGridLayout.initialSlotsForApps(
      [for (final item in current.apps) ?item.app],
      ref.read(localFlutterApplicationRegistryProvider).applications,
      saved,
      offHome: _offHome.toSet(),
    );
    final shown = (columns: HomeGridLayout.columns, rows: HomeGridLayout.rows);
    if (from == null || from == shown) return read();
    return HomeGridLayout.regrid(HomeGridLayout.inGrid(from, read), from);
  }

  /// Moves items the bottom row's rules leave out, once the grid knows its
  /// rows ([HomeGridLayout.rows]).
  void conform() {
    _update((slots) {
      final next = HomeGridLayout.conform(slots);
      return identical(next, slots) ? null : next;
    });
  }

  /// Adds an empty page after the last.
  void addPage(int pageSize) {
    final current = state.asData?.value;
    if (current == null) return;
    final pages =
        HomeGridLayout.pageCount(current.slots, pageSize, current.pages) + 1;
    state = AsyncData(current.copyWith(pages: pages));
    _save(current.slots);
  }

  /// Removes [page]; its items move to the next free cells.
  void removePage(int page, int pageSize) {
    final current = state.asData?.value;
    if (current == null) return;
    final count = HomeGridLayout.pageCount(
      current.slots,
      pageSize,
      current.pages,
    );
    if (count <= 1 || page < 0 || page >= count) return;
    final slots = HomeGridLayout.removePage(current.slots, page, pageSize);
    state = AsyncData(
      current.copyWith(
        slots: slots,
        pages: count - 1,
        page: current.page.clamp(0, count - 2),
      ),
    );
    _save(slots);
  }

  /// Turning the drawer off puts every app taken off home back on it,
  /// after the last item.
  void setDrawer(bool drawer) {
    final current = state.asData?.value;
    if (current == null || current.drawer == drawer) return;
    var slots = current.slots;
    if (!drawer) {
      for (final app in current.offHome) {
        slots = HomeGridLayout.placeItemAfter(slots, slots.length, app);
      }
      _offHome = const [];
    }
    state = AsyncData(
      current.copyWith(
        slots: slots,
        drawer: drawer,
        offHome: drawer ? null : const [],
      ),
    );
    _save(slots);
  }

  /// Takes the app with item id [id] off home, while the drawer is on: the
  /// drawer keeps it, and dragging it from there puts it back, as does
  /// [undoRemoveFromHome]. Null when there is no such app to take off.
  HomeGridRemoval? removeFromHome(String id) {
    final current = state.asData?.value;
    if (current == null || !current.drawer) return null;
    final index = current.slots.indexWhere((slot) => slot?.id == id);
    final app = index < 0 ? null : current.slots[index];
    if (app == null || !app.isApp) return null;
    final slots = [...current.slots]..[index] = null;
    _offHome = [..._offHome.where((each) => each != id), id];
    final next = current.copyWith(
      slots: slots,
      offHome: [...current.offHome.where((each) => each.id != id), app],
    );
    state = AsyncData(next);
    _save(slots);
    return (id: id, index: index, before: current.slots, after: next.slots);
  }

  /// Puts home back as it was before [removal]. False, and nothing changes,
  /// when something else moved on home since.
  bool undoRemoveFromHome(HomeGridRemoval removal) {
    final current = state.asData?.value;
    if (current == null || !identical(current.slots, removal.after)) {
      return false;
    }
    _offHome = [..._offHome.where((each) => each != removal.id)];
    state = AsyncData(
      current.copyWith(
        slots: removal.before,
        offHome: [...current.offHome.where((each) => each.id != removal.id)],
      ),
    );
    _save(removal.before);
    return true;
  }

  /// Puts the app with item id [id], off home, back on it at [index], or
  /// the first free cell after it.
  void putOnHome(String id, int index) {
    final current = state.asData?.value;
    final app = current?.offHome.where((each) => each.id == id).firstOrNull;
    if (current == null || app == null) return;
    final placed = HomeGridLayout.placeItemAt(current.slots, index, app);
    final slots = identical(placed, current.slots)
        ? HomeGridLayout.placeItemAfter(current.slots, index, app)
        : placed;
    _offHome = [..._offHome.where((each) => each != id)];
    state = AsyncData(
      current.copyWith(
        slots: slots,
        offHome: [...current.offHome.where((each) => each.id != id)],
      ),
    );
    _save(slots);
  }

  /// Whether apps installed later go on home or wait in the drawer. Apps
  /// already off home stay where they are.
  void setNewAppsOnHome(bool onHome) {
    final current = state.asData?.value;
    if (current == null || current.newAppsOnHome == onHome) return;
    state = AsyncData(current.copyWith(newAppsOnHome: onHome));
    _save(current.slots);
  }

  /// Shares the first page's bottom row; items in the other pages' bottom
  /// rows move up to free cells.
  void setSharedBottomRow(bool shared) {
    final current = state.asData?.value;
    if (current == null || current.sharedBottomRow == shared) return;
    HomeGridLayout.sharedBottomRow = shared;
    final slots = HomeGridLayout.conform(current.slots);
    state = AsyncData(current.copyWith(slots: slots, sharedBottomRow: shared));
    _save(slots);
  }

  void setPage(int page) {
    final current = state.asData?.value;
    if (current == null || current.page == page) {
      return;
    }

    state = AsyncData(current.copyWith(page: page));
  }

  bool canMoveSlot(int fromIndex, int toIndex, int pageSize) {
    final slots = state.asData?.value.slots;
    return slots != null &&
        HomeGridLayout.canMoveSlot(slots, fromIndex, toIndex, pageSize);
  }

  void moveSlot(int fromIndex, int toIndex, int pageSize) {
    _update(
      (slots) => HomeGridLayout.moveSlot(slots, fromIndex, toIndex, pageSize),
    );
  }

  bool canResizeSlot(
    int index,
    int anchor,
    int colSpan,
    int rowSpan,
    int pageSize,
  ) {
    final slots = state.asData?.value.slots;
    return slots != null &&
        HomeGridLayout.canResizeSlot(
          slots,
          index,
          anchor,
          colSpan,
          rowSpan,
          pageSize,
        );
  }

  void resizeSlot(
    int index,
    int anchor,
    int colSpan,
    int rowSpan,
    int pageSize,
  ) {
    _update(
      (slots) => HomeGridLayout.resizeSlot(
        slots,
        index,
        anchor,
        colSpan,
        rowSpan,
        pageSize,
      ),
    );
  }

  bool canMerge(int fromIndex, int targetIndex) {
    final slots = state.asData?.value.slots;
    return slots != null &&
        HomeGridLayout.canMerge(slots, fromIndex, targetIndex);
  }

  /// Drops the app at [fromIndex] on the app or folder at [targetIndex]. A
  /// new folder is named [folderName].
  void merge(int fromIndex, int targetIndex, {required String folderName}) {
    _update(
      (slots) => HomeGridLayout.merge(
        slots,
        fromIndex,
        targetIndex,
        folderId: HomeGridLayout.newFolderId(slots),
        folderName: folderName,
      ),
    );
  }

  void moveOutOfFolder(
    int folderIndex,
    String appId,
    int toIndex,
    int pageSize,
  ) {
    _update(
      (slots) => HomeGridLayout.moveOutOfFolder(
        slots,
        folderIndex,
        appId,
        toIndex,
        pageSize,
      ),
    );
  }

  void moveFromFolderInto(
    int folderIndex,
    String appId,
    int targetIndex, {
    required String folderName,
  }) {
    _update(
      (slots) => HomeGridLayout.moveFromFolderInto(
        slots,
        folderIndex,
        appId,
        targetIndex,
        folderId: HomeGridLayout.newFolderId(slots),
        folderName: folderName,
      ),
    );
  }

  void reorderFolder(int folderIndex, String appId, int position) {
    _update(
      (slots) =>
          HomeGridLayout.reorderFolder(slots, folderIndex, appId, position),
    );
  }

  void renameFolder(int folderIndex, String name) {
    _update((slots) => HomeGridLayout.renameFolder(slots, folderIndex, name));
  }

  /// Places a new clock or grid widget [item] on [page] (or the next free
  /// cells) in the active orientation, mirrors it into any already-saved other
  /// orientation layouts so it stays present across orientations, and persists
  /// the result.
  void addWidget(HomeGridItem item, {required int pageSize, int? page}) {
    assert(item.resizable);
    final current = state.asData?.value;
    if (current == null) return;
    final targetPage = page ?? current.page;
    final slots = HomeGridLayout.placeWidgetOnPage(
      current.slots,
      item,
      targetPage,
      pageSize,
    );
    final slot = HomeLayoutSlot.of(item);
    for (final orientation in HomeOrientation.values) {
      if (orientation == _orientation) continue;
      final other = _layouts[orientation];
      if (other == null || other.any((entry) => entry?.id == item.id)) continue;
      // Append after trailing slots so we never overlap any existing
      // multi-cell span in the other orientation; arrange() reflows on
      // rotation if needed.
      _layouts[orientation] = <HomeLayoutSlot?>[...other, slot];
    }
    state = AsyncData(current.copyWith(slots: slots));
    _save(slots);
  }

  /// Returns the union of every placed widget across the active orientation
  /// and all saved orientations, keyed uniquely by `widgetInstanceId`.
  ///
  /// Widgets present in the active orientation carry their active spans;
  /// widgets saved only in another orientation are included so startup syncs
  /// never orphan them and visibility updates freeze them when rotated away.
  List<HomeGridItem> allPlacedWidgets() {
    final current = state.asData?.value;
    if (current == null) return const <HomeGridItem>[];
    final byId = <String, HomeGridItem>{};
    for (final item in current.widgets) {
      final id = item.widgetInstanceId;
      if (id != null) {
        byId[id] = item;
      }
    }
    for (final saved in _layouts.values) {
      for (final slot in saved) {
        if (slot == null) continue;
        final id = slot.instanceId;
        final providerId = slot.providerId;
        final kind = slot.widgetKind;
        if (id == null ||
            providerId == null ||
            kind == null ||
            byId.containsKey(id)) {
          continue;
        }
        byId[id] = HomeGridItem.widget(
          instanceId: id,
          providerId: providerId,
          kind: kind,
          colSpan: slot.colSpan ?? 2,
          rowSpan: slot.rowSpan ?? 2,
        );
      }
    }
    return List<HomeGridItem>.unmodifiable(byId.values);
  }

  /// Removes widget [instanceId] from every orientation's saved layout.
  bool removeWidget(String instanceId) =>
      _remove('${HomeGridItem.widgetIdPrefix}$instanceId');

  /// Removes [clock] from every orientation, unless it is the last.
  bool removeClock(HomeGridItem clock) {
    final slots = state.asData?.value.slots;
    return slots != null &&
        HomeGridLayout.canRemove(slots, clock) &&
        _remove(clock.id);
  }

  bool _remove(String id) {
    final current = state.asData?.value;
    if (current == null) return false;
    var removedOther = false;
    for (final orientation in HomeOrientation.values) {
      final saved = _layouts[orientation];
      if (saved == null || !saved.any((slot) => slot?.id == id)) continue;
      removedOther = true;
      _layouts[orientation] = [
        for (final slot in saved) slot?.id == id ? null : slot,
      ];
    }
    final nextSlots = HomeGridLayout.removeItem(current.slots, id);
    if (nextSlots == null && !removedOther) return false;
    final updated = nextSlots ?? current.slots;
    if (nextSlots != null) {
      state = AsyncData(current.copyWith(slots: updated));
    }
    _save(updated);
    return true;
  }

  /// Updates the dynamic span constraints of placed widget items once
  /// catalog metadata and cell geometry are known.
  void updateWidgetSpanBounds(
    Map<
      String,
      ({int minColSpan, int maxColSpan, int minRowSpan, int maxRowSpan})
    >
    boundsByInstanceId,
  ) {
    final current = state.asData?.value;
    if (current == null || boundsByInstanceId.isEmpty) return;
    var changed = false;
    final next = List<HomeGridItem?>.of(current.slots, growable: false);
    for (var i = 0; i < next.length; i++) {
      final item = next[i];
      if (item == null || !item.isWidget) continue;
      final bounds = boundsByInstanceId[item.widgetInstanceId];
      if (bounds == null) continue;
      if (item.minColSpan == bounds.minColSpan &&
          item.maxColSpan == bounds.maxColSpan &&
          item.minRowSpan == bounds.minRowSpan &&
          item.maxRowSpan == bounds.maxRowSpan) {
        continue;
      }
      changed = true;
      next[i] = item.withWidgetSpanBounds(
        minColSpan: bounds.minColSpan,
        maxColSpan: bounds.maxColSpan,
        minRowSpan: bounds.minRowSpan,
        maxRowSpan: bounds.maxRowSpan,
      );
    }
    if (!changed) return;
    state = AsyncData(current.copyWith(slots: next));
  }

  /// Returns every orientation's saved `(colSpan, rowSpan)` for each placed
  /// widget `instanceId` so the compositor can forward all known orientation
  /// sizes in `denial_widget_v1.sizes`.
  Map<String, Map<HomeOrientation, ({int colSpan, int rowSpan})>>
  widgetSpansByOrientation() {
    final current = state.asData?.value;
    final result =
        <String, Map<HomeOrientation, ({int colSpan, int rowSpan})>>{};
    for (final MapEntry(:key, :value) in _layouts.entries) {
      for (final slot in value) {
        if (slot == null || slot.instanceId == null) continue;
        result.putIfAbsent(slot.instanceId!, () => {})[key] = (
          colSpan: slot.colSpan ?? 2,
          rowSpan: slot.rowSpan ?? 1,
        );
      }
    }
    final activeOrientation = _orientation;
    if (current != null && activeOrientation != null) {
      for (final widget in current.widgets) {
        final id = widget.widgetInstanceId;
        if (id == null) continue;
        result.putIfAbsent(id, () => {})[activeOrientation] = (
          colSpan: widget.colSpan,
          rowSpan: widget.rowSpan,
        );
      }
    }
    return result;
  }

  /// Applies one layout operation and saves its result; a null result is a
  /// change that was not possible.
  void _update(List<HomeGridItem?>? Function(List<HomeGridItem?> slots) edit) {
    final current = state.asData?.value;
    if (current == null) {
      return;
    }
    final slots = edit(current.slots);
    if (slots == null) {
      return;
    }
    state = AsyncData(current.copyWith(slots: slots));
    _save(slots);
  }

  /// Saves [slots] as the shown orientation's layout, beside the others,
  /// with the pages and choices of [state] (the current one by default).
  void _save(List<HomeGridItem?> slots, {HomeGridState? state}) {
    final shown = state ?? this.state.asData?.value;
    final layout = _layoutOf(slots);
    final orientation = _orientation;
    if (orientation != null) {
      _layouts[orientation] = layout;
      if (shown != null) _pages[orientation] = shown.pages;
    }
    unawaited(
      ref
          .read(homeLayoutRepositoryProvider)
          .saveLayouts(
            HomeSavedLayouts(
              layouts: orientation == null ? const {} : {..._layouts},
              grids: orientation == null ? const {} : {..._grids},
              unassigned: orientation == null ? layout : null,
              pages: {
                for (final MapEntry(:key, :value) in _pages.entries)
                  if (value > 0) key: value,
              },
              drawer: shown?.drawer ?? false,
              offHome: _offHome,
              newAppsOnHome: shown?.newAppsOnHome ?? true,
              sharedBottomRow: shown?.sharedBottomRow ?? false,
            ),
          ),
    );
  }
}

List<HomeLayoutSlot?> _layoutOf(List<HomeGridItem?> slots) => [
  for (final slot in slots) slot == null ? null : HomeLayoutSlot.of(slot),
];

Map<String, DesktopApp> _appsByGridId(Iterable<HomeGridItem> items) {
  return <String, DesktopApp>{for (final item in items) item.id: ?item.app};
}

bool _sameDesktopApp(DesktopApp a, DesktopApp b) {
  if (a.id != b.id ||
      a.name != b.name ||
      a.exec != b.exec ||
      a.desktopPath != b.desktopPath ||
      a.icon != b.icon ||
      a.iconPath != b.iconPath ||
      a.startupWmClass != b.startupWmClass ||
      a.description != b.description ||
      a.categories.length != b.categories.length ||
      a.keywords.length != b.keywords.length ||
      a.actions.length != b.actions.length) {
    return false;
  }

  for (var index = 0; index < a.categories.length; index += 1) {
    if (a.categories[index] != b.categories[index]) {
      return false;
    }
  }
  for (var index = 0; index < a.keywords.length; index += 1) {
    if (a.keywords[index] != b.keywords[index]) {
      return false;
    }
  }
  for (var index = 0; index < a.actions.length; index += 1) {
    if (a.actions[index] != b.actions[index]) {
      return false;
    }
  }
  return true;
}

bool _savedLayoutNeedsRefresh(
  List<DesktopApp> apps,
  Iterable<LocalFlutterApplication> localApps,
  List<HomeLayoutSlot?>? savedLayout,
  List<HomeGridItem?> slots,
  Set<String> offHome,
) {
  if (savedLayout == null || savedLayout.length != slots.length) {
    return true;
  }

  final savedIds = <String>{
    for (final slot in savedLayout) ...?slot?.children,
    for (final slot in savedLayout) ?slot?.id,
    ...offHome,
  };
  if (savedIds.contains('widget:frame-time') ||
      savedIds.contains('widget:battery-discharge')) {
    return true;
  }

  final currentAppIds = <String>{
    for (final app in apps) 'app:${app.id}',
    for (final app in localApps) 'local:${app.id}',
  };
  if (!savedIds.containsAll(currentAppIds)) {
    return true;
  }

  return savedIds
      .where((id) => id.startsWith('app:') || id.startsWith('local:'))
      .any((id) => !currentAppIds.contains(id));
}
