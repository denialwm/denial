import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:flutter/gestures.dart'
    show DragStartBehavior, LongPressGestureRecognizer;
import 'package:material_ui/material_ui.dart';
import 'package:flutter/scheduler.dart' show Ticker, TickerCallback;
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/input.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:denial_flutter_sdk/system_services.dart'
    show hapticsServiceProvider;

import '../desktop/settings_application.dart';
import '../state/phone_desk.dart';
import '../state/reference_shell_controller.dart';
import '../state/reference_shell_metrics.dart';
import '../state/status_bar_height.dart';
import '../widgets/shade/shade_progress.dart' show homeDrawerProgressProvider;
import 'home_arrival.dart';
import 'home_drag_controller.dart';
import 'home_grid_geometry.dart';
import 'home_icon_locator.dart';
import 'home_interactions.dart';
import 'home_launch.dart';
import 'home_pager.dart';
import 'home_resize_controller.dart';
import 'home_undo.dart';
import 'widgets/home_app_drawer.dart';
import 'widgets/home_app_menu_layer.dart';
import 'widgets/home_app_tile.dart' show HomeTileName;
import 'widgets/home_backdrop.dart';
import 'widgets/home_drag_layer.dart';
import 'widgets/home_folder_panel.dart';
import 'widgets/home_grid_page.dart';
import 'widgets/home_menu.dart';
import 'widgets/home_page_editor.dart';
import 'widgets/home_remove_pill.dart';
import 'widgets/home_resize_frame.dart';
import 'widgets/home_sheet.dart';
import 'widgets/home_widget_picker.dart';

import 'package:denial_flutter_sdk/motion.dart';

/// The mobile home screen: paged apps, folders and widgets over the
/// wallpaper.
class HomeSurface extends ConsumerStatefulWidget {
  const HomeSurface({
    super.key,
    this.active = true,
    this.interactive = true,
    this.contentOpacity,
  });

  /// Whether home is part of the visible shell scene. Its laid-out subtree
  /// is retained offstage while inactive, avoiding a cold grid and icon
  /// rebuild on the first frame of a swipe back to home.
  final bool active;

  /// Whether pointer events may reach home. Home can stay visible behind
  /// shell-owned transitions without accepting accidental taps.
  final bool interactive;

  /// Fades icons, widgets and page indicators independently of the backdrop.
  /// The animation updates composited opacity without rebuilding the grid.
  final Animation<double>? contentOpacity;

  @override
  ConsumerState<HomeSurface> createState() => _HomeSurfaceState();
}

class _HomeSurfaceState extends ConsumerState<HomeSurface>
    implements HomeGridHost, HomeInteractions {
  /// Between the status bar and the first row.
  static const double _topGap = 18;
  static const double _bottomGap = 4;

  /// A widget held in its resize frame starts moving past this distance.
  static const double _widgetDragSlop = 28;

  final _pages = PageController();
  final _viewportKey = GlobalKey();
  final _surfaceKey = GlobalKey();
  late final HomeIconLocator _locator = ref.read(homeIconLocatorProvider);
  late final _taps = _BackgroundTaps(onDoubleTap: _sleepFromDoubleTap);

  @override
  final folders = HomeFolderController();
  @override
  late final drag = HomeDragController(this);
  @override
  late final resize = HomeResizeController(this);
  @override
  final undo = HomeUndoController();

  HomeGridGeometry? _geometry;
  final Map<HomeOrientation, HomeGridGeometry> _geometryByOrientation =
      <HomeOrientation, HomeGridGeometry>{};
  int? _pointer;
  int? _touchedWidgetId;
  bool _pagerScrolling = false;
  bool _widgetSyncScheduled = false;

  /// A widget whose long press opened its resize frame; moving the finger
  /// on lifts it instead.
  ({HomeGridItem item, int index, Rect rect, Offset start})? _heldWidget;

  /// The press that dismissed a resize frame or an app's menu does nothing
  /// else.
  bool _swallowTap = false;

  /// The press outside an app's menu that closed it.
  int? _menuDismissedBy;

  /// A press took the app resting under its menu again: let go where it
  /// is, it opens the app.
  bool _regripped = false;

  /// Without a second page to scroll to, the vertical drag would win on
  /// pointer down unless the background hold also joined the gesture arena.
  LongPressGestureRecognizer? _backgroundHold;

  /// What the sheet over home holds; null while it is closed.
  HomeSheetPage? _sheet;

  /// 0 closed, 1 open: the drawer follows the finger between. Its ticks
  /// outlast home's muted tickers, so it slides away under recents.
  final _drawer = MotionController(
    vsync: const _UnmutedTickers(),
    duration: Motion.scaled(const Duration(milliseconds: 320)),
  );

  /// A swipe up on home moves the drawer.
  bool _drawerDragging = false;

  /// Where a vertical drag on home began, until its first move says which
  /// way it goes. Down pulls the shade even when starting over an icon.
  Offset? _verticalStart;
  bool _shadeDragging = false;

  /// Opening or closing faster than this decides on release.
  static const double _drawerFlick = 600;

  /// Read while mounted: dispose clears the regions, where `ref` throws.
  late final HomeWidgetRegionsNotifier _widgetRegions;
  late final ProxyAnimation _sharedDrawer;

  @override
  void initState() {
    super.initState();
    _widgetRegions = ref.read(homeWidgetRegionsProvider.notifier);
    _sharedDrawer = ref.read(homeDrawerProgressProvider)..parent = _drawer;
    _locator.attach(_iconFor, item: _iconOf);
    _locator.hidden.addListener(_hiddenIconsChanged);
    _pages.addListener(_reportPages);
    drag.drag.addListener(_scheduleWidgetSync);
    resize.target.addListener(_scheduleWidgetSync);
    folders.open.addListener(_scheduleWidgetSync);
    _drawer.addStatusListener(_drawerStatusChanged);
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      ref
          .read(homeGridControllerProvider.notifier)
          .setLauncherActive(widget.active && widget.interactive);
      _syncWidgetsNow();
    });
  }

  @override
  void didUpdateWidget(covariant HomeSurface oldWidget) {
    super.didUpdateWidget(oldWidget);
    final wasVisible = oldWidget.active && oldWidget.interactive;
    final visible = widget.active && widget.interactive;
    if (wasVisible != visible) {
      ref.read(homeGridControllerProvider.notifier).setLauncherActive(visible);
    }
    if (wasVisible && !visible) _cancelInteraction();
    if (oldWidget.active != widget.active ||
        oldWidget.interactive != widget.interactive) {
      _scheduleWidgetSync();
    }
  }

  @override
  void dispose() {
    _locator.detach(_iconFor);
    _locator.hidden.removeListener(_hiddenIconsChanged);
    _hiddenIcons.dispose();
    Future.microtask(_widgetRegions.clear);
    drag.drag.removeListener(_scheduleWidgetSync);
    resize.target.removeListener(_scheduleWidgetSync);
    folders.open.removeListener(_scheduleWidgetSync);
    _drawer.removeStatusListener(_drawerStatusChanged);
    if (identical(_sharedDrawer.parent, _drawer)) {
      _sharedDrawer.parent = const AlwaysStoppedAnimation(0.0);
    }
    _backgroundHold?.dispose();
    _drawer.dispose();
    drag.dispose();
    resize.dispose();
    folders.dispose();
    undo.dispose();
    _pages.dispose();
    super.dispose();
  }

  void _drawerStatusChanged(AnimationStatus _) => _scheduleWidgetSync();

  void _cancelInteraction() {
    _pointer = null;
    _touchedWidgetId = null;
    _heldWidget = null;
    _menuDismissedBy = null;
    _regripped = false;
    _taps.reset();
    _backgroundHold?.dispose();
    _backgroundHold = null;
    _drawerDragging = false;
    // Still on screen, as under the recents gesture: the drawer slides away.
    if (widget.active) {
      _animateDrawer(0);
    } else {
      _drawer.value = 0;
    }
    if (_sheet != null) setState(() => _sheet = null);
    resize.exit();
    undo.end();
    drag.abandon();
    _scheduleWidgetSync();
  }

  // HomeGridHost -------------------------------------------------------------

  @override
  HomeGridState? get grid => ref.read(homeGridControllerProvider).asData?.value;

  @override
  HomeGridController get gridController =>
      ref.read(homeGridControllerProvider.notifier);

  @override
  HomeGridGeometry? get geometry => _geometry;

  @override
  double get iconSize => ref.read(homeIconSizeProvider);

  RenderBox? _boxOf(GlobalKey key) {
    final box = key.currentContext?.findRenderObject();
    return box is RenderBox && box.hasSize ? box : null;
  }

  @override
  Offset restingPlace(RenderBox box) =>
      box.localToGlobal(Offset.zero, ancestor: _boxOf(_surfaceKey));

  @override
  Offset globalToGrid(Offset global) =>
      _boxOf(_viewportKey)?.globalToLocal(global) ?? global;

  @override
  Rect gridToGlobal(Rect rect) {
    final box = _boxOf(_viewportKey);
    return box == null ? rect : rect.shift(box.localToGlobal(Offset.zero));
  }

  Rect _gridToSurface(Rect rect) {
    final surface = _boxOf(_surfaceKey);
    final global = gridToGlobal(rect);
    return surface == null
        ? global
        : global.shift(surface.globalToLocal(Offset.zero));
  }

  @override
  void turnPage(int direction) {
    final page = grid?.page ?? 0;
    final target = page + direction;
    if (target < 0) return;
    _glideToPage(target);
  }

  void _reportPages() {
    if (_pagesPassed case final passed?) _locator.reportPages(passed);
  }

  /// [HomeIconLocator.pagesPassed] now, or null before the pages are laid out.
  /// From the raw position: the controller's page leaves out the overscroll.
  double? get _pagesPassed {
    if (!_pages.hasClients) return null;
    final position = _pages.position;
    if (!position.hasPixels || !position.hasViewportDimension) return null;
    final width = position.viewportDimension;
    if (width <= 0) return null;
    final passed = position.pixels / width;
    return axisDirectionIsReversed(position.axisDirection) ? -passed : passed;
  }

  /// How far the settled place of [page] is from where the pages are now.
  Offset _pagesAwayFrom(int page) {
    final passed = _pagesPassed;
    if (passed == null) return Offset.zero;
    final position = _pages.position;
    final settled = axisDirectionIsReversed(position.axisDirection)
        ? -page
        : page;
    return Offset((settled - passed) * position.viewportDimension, 0);
  }

  void _glideToPage(int page) {
    unawaited(
      _pages.animateToPage(
        page,
        duration: Motion.scaled(const Duration(milliseconds: 320)),
        curve: Curves.easeOutCubic,
      ),
    );
  }

  @override
  String folderNameFor(List<HomeGridItem> apps) {
    final l10n = context.l10n;
    Set<String> categoriesOf(HomeGridItem app) => {
      for (final category in [
        ...?app.app?.categories,
        ...?app.localApp?.categories,
      ])
        category.toLowerCase(),
    };
    final shared = apps.map(categoriesOf).reduce((a, b) => a.intersection(b));
    // Freedesktop main categories, most specific first.
    final names = <String, String>{
      'game': l10n.homeFolderGames,
      'development': l10n.homeFolderDevelopment,
      'graphics': l10n.homeFolderGraphics,
      'audiovideo': l10n.homeFolderMedia,
      'audio': l10n.homeFolderMedia,
      'video': l10n.homeFolderMedia,
      'office': l10n.homeFolderOffice,
      'network': l10n.homeFolderInternet,
      'education': l10n.homeFolderEducation,
      'science': l10n.homeFolderScience,
      'settings': l10n.homeFolderSettings,
      'system': l10n.homeFolderSystem,
      'utility': l10n.homeFolderUtilities,
    };
    for (final MapEntry(key: category, value: name) in names.entries) {
      if (shared.contains(category)) return name;
    }
    return l10n.homeFolderDefaultName;
  }

  @override
  void takeOffHome(String id) {
    final removal = gridController.removeFromHome(id);
    if (removal != null) undo.show(removal);
  }

  @override
  void onWidgetResizeCommitted(HomeGridItem item) {
    final instanceId = item.widgetInstanceId;
    final geometry = _geometry;
    if (instanceId == null || geometry == null) return;
    final rect = geometry.rectAt(
      0,
      colSpan: item.colSpan,
      rowSpan: item.rowSpan,
    );
    final width = math.max(1, rect.width.round());
    final height = math.max(1, rect.height.round());
    final spansByOrientation = gridController.widgetSpansByOrientation();
    final orientationSpans = spansByOrientation[instanceId];
    final sizes = <DenialWidgetSize>[
      DenialWidgetSize(width: width, height: height),
      if (orientationSpans != null)
        for (final MapEntry(:key, :value) in orientationSpans.entries)
          if (_geometryByOrientation[key] case final g?)
            (() {
              final r = g.rectAt(
                0,
                colSpan: value.colSpan,
                rowSpan: value.rowSpan,
              );
              return DenialWidgetSize(
                width: math.max(1, r.width.round()),
                height: math.max(1, r.height.round()),
              );
            })(),
    ];
    final uniqueSizes = <DenialWidgetSize>[];
    for (final s in sizes) {
      if (!uniqueSizes.contains(s)) uniqueSizes.add(s);
    }
    ref
        .read(homeWidgetsControllerProvider)
        .configureWidget(
          instanceId: instanceId,
          width: width,
          height: height,
          sizes: uniqueSizes,
          monitorId: _activeMonitorId(),
        );
    _scheduleWidgetSync();
  }

  int? _activeMonitorId() {
    final split = ref.read(phoneDeskProvider);
    if (split != null) return split.phone.monitorId;
    return null;
  }

  int? _liveWidgetIdAt(Offset global) {
    final grid = this.grid;
    final geometry = _geometry;
    if (grid == null || geometry == null) return null;
    final point = globalToGrid(global);
    final cell = geometry.cellAt(point, grid.page);
    if (cell == null) return null;
    final anchor = HomeGridLayout.anchorForCell(cell, grid.slots);
    if (anchor == null) return null;
    final item = grid.slots[anchor];
    if (item == null ||
        !item.isWidget ||
        !geometry.itemRect(anchor, item).contains(point)) {
      return null;
    }
    final instanceId = item.widgetInstanceId;
    if (instanceId == null) return null;
    final live = ref.read(denialWidgetsProvider).asData?.value[instanceId];
    return live != null && live.liveSurface ? live.widgetId : null;
  }

  void _claimTouchedWidget([int? explicitWidgetId]) {
    final id = explicitWidgetId ?? _touchedWidgetId;
    _touchedWidgetId = null;
    if (id != null && id > 0) {
      ref.read(homeWidgetsControllerProvider).claimTouch(id);
    }
  }

  void _scheduleWidgetSync() {
    if (_widgetSyncScheduled || !mounted) return;
    _widgetSyncScheduled = true;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      _widgetSyncScheduled = false;
      if (!mounted) return;
      _syncWidgetsNow();
    });
  }

  void _syncWidgetsNow() {
    final grid = this.grid;
    final geometry = _geometry;
    if (grid == null || geometry == null) {
      if (!widget.active) {
        ref.read(homeWidgetRegionsProvider.notifier).clear();
      }
      return;
    }
    _geometryByOrientation[geometry.orientation] = geometry;

    // Update widget span bounds from catalog + current cell geometry.
    final catalog = ref.read(widgetCatalogProvider).asData?.value.snapshot;
    final currentWidgets = grid.widgets.toList(growable: false);
    final allPlacedWidgets = gridController.allPlacedWidgets();
    if (catalog != null &&
        currentWidgets.isNotEmpty &&
        (gridController.orientation == null ||
            gridController.arrangedFor(
              geometry.orientation,
              geometry.gridSize,
            ))) {
      final bounds =
          <
            String,
            ({int minColSpan, int maxColSpan, int minRowSpan, int maxRowSpan})
          >{};
      for (final item in currentWidgets) {
        final instanceId = item.widgetInstanceId;
        final providerId = item.widgetProviderId;
        final kind = item.widgetKind;
        if (instanceId == null || providerId == null || kind == null) continue;
        final entry = catalog.entryFor(providerId, kind);
        if (entry == null) continue;
        final metrics = computeWidgetSpanMetrics(
          entry,
          tileSize: geometry.tileSize,
          gap: geometry.gap,
          columns: geometry.columns,
          upperRows: geometry.upperRows,
        );
        bounds[instanceId] = (
          minColSpan: metrics.minColSpan,
          maxColSpan: metrics.maxColSpan,
          minRowSpan: metrics.minRowSpan,
          maxRowSpan: metrics.maxRowSpan,
        );
      }
      if (bounds.isNotEmpty) {
        gridController.updateWidgetSpanBounds(bounds);
      }
    }

    final liveMap =
        ref.read(denialWidgetsProvider).asData?.value ??
        const <String, DenialWidget>{};
    final visiblePageInstanceIds = <String>{};
    final visibleSurfaceIds = <int>[];
    final interactiveRegions = <InputWidgetRegion>[];
    final shellState = ref.read(referenceShellProvider);
    final shellCoveringHome =
        shellState.lockLayerVisible ||
        shellState.quickSettingsEngaged ||
        shellState.overviewVisible;
    final homeShowingTexture = widget.active && _sheet == null;
    final homeVisible =
        homeShowingTexture && !shellCoveringHome && _drawer.value == 0;
    final settledInteractive =
        homeVisible &&
        widget.interactive &&
        !_pagerScrolling &&
        !drag.active &&
        !resize.active &&
        folders.open.value == null;
    final monitorId = _activeMonitorId();

    for (var index = 0; index < grid.slots.length; index += 1) {
      final item = grid.slots[index];
      if (item == null || !item.isWidget) continue;
      final instanceId = item.widgetInstanceId;
      if (instanceId == null) continue;
      if (!geometry.shows(index, grid.page)) continue;
      visiblePageInstanceIds.add(instanceId);
      final live = liveMap[instanceId];
      if (live == null) continue;
      if (homeShowingTexture && live.hasVisualTexture && live.surfaceId > 0) {
        if (live.surfaceLayers.isNotEmpty) {
          for (final layer in live.surfaceLayers) {
            if (layer.surfaceId > 0) {
              visibleSurfaceIds.add(layer.surfaceId);
            }
          }
        } else {
          visibleSurfaceIds.add(live.surfaceId);
        }
      }
      if (settledInteractive &&
          live.liveSurface &&
          live.widgetId > 0 &&
          live.surfaceId > 0) {
        final rect = _gridToSurface(geometry.itemRect(index, item));
        if (!rect.isEmpty) {
          final sourceW = live.surfaceWidth > 0
              ? live.surfaceWidth
              : rect.width;
          final sourceH = live.surfaceHeight > 0
              ? live.surfaceHeight
              : rect.height;
          interactiveRegions.add(
            InputWidgetRegion(
              widgetId: live.widgetId,
              surfaceId: live.surfaceId,
              rect: rect,
              sourceRect: Rect.fromLTWH(0, 0, sourceW, sourceH),
            ),
          );
        }
      }
    }

    final widgetsController = ref.read(homeWidgetsControllerProvider);
    final calculators =
        <HomeOrientation, Size Function(int colSpan, int rowSpan)>{
          for (final MapEntry(:key, :value) in _geometryByOrientation.entries)
            key: (c, r) => value.rectAt(0, colSpan: c, rowSpan: r).size,
        };
    widgetsController.syncPlacedWidgets(
      placedWidgets: allPlacedWidgets,
      sizeForSpan: (c, r) => geometry.rectAt(0, colSpan: c, rowSpan: r).size,
      spansByOrientation: gridController.widgetSpansByOrientation(),
      sizeCalculatorsByOrientation: calculators,
      liveInstanceIds: homeVisible ? visiblePageInstanceIds : const <String>{},
      authoritative: grid.layoutAuthoritative,
      monitorId: monitorId,
    );
    widgetsController.updateVisibility(
      homeVisible: homeVisible,
      allInstanceIds: allPlacedWidgets
          .map((item) => item.widgetInstanceId)
          .whereType<String>(),
      visibleOnActivePage: visiblePageInstanceIds,
      monitorId: monitorId,
    );

    ref
        .read(homeWidgetRegionsProvider.notifier)
        .update(
          HomeWidgetRegionsSnapshot(
            interactiveRegions: List<InputWidgetRegion>.unmodifiable(
              interactiveRegions,
            ),
            visibleSurfaceIds: visibleSurfaceIds.toSet().toList(
              growable: false,
            ),
          ),
        );
  }

  // HomeInteractions ---------------------------------------------------------

  @override
  ValueListenable<Set<String>> get hiddenItems => _locator.hidden;

  @override
  void launch(HomeGridItem app, Rect iconRect) {
    if (_swallowTap || drag.active) return;
    _reportPages();
    unawaited(launchHomeApp(context, ref, app, iconRect));
  }

  void _launchFromDrawer(HomeGridItem app, Rect iconRect) {
    launch(app, iconRect);
    _drawer.value = 0;
  }

  /// A hold on an app in the drawer: the drawer goes, and the finger
  /// carries the app onto home. One already there moves from its place.
  void _holdFromDrawer(HomeGridItem app, Rect tileRect, Offset global) {
    final grid = this.grid;
    if (drag.active || grid == null) return;
    var source = -1;
    var inFolder = false;
    for (var index = 0; index < grid.slots.length; index += 1) {
      final slot = grid.slots[index];
      if (slot == null) continue;
      if (slot.id == app.id) {
        source = index;
        break;
      }
      if (slot.isFolder && slot.folderApps.any((each) => each.id == app.id)) {
        source = index;
        inFolder = true;
        break;
      }
    }
    ref.read(hapticsServiceProvider).tick();
    _drawerDragging = false;
    _drawer.stop();
    _drawer.value = 0;
    drag.start(
      item: app,
      source: source,
      inFolder: inFolder,
      tileRect: tileRect,
      global: global,
      fromDrawer: true,
    );
  }

  @override
  void openFolder(HomeGridItem folder, Rect iconRect) {
    if (_swallowTap || drag.active) return;
    folders.show(folder.id, iconRect);
  }

  @override
  void openClock(Rect from) {
    if (_swallowTap || drag.active || resize.active) return;
    _reportPages();
    unawaited(launchHomeClock(ref, from));
  }

  @override
  void launchAction(HomeGridItem app, DesktopAppAction action) {
    final current = drag.drag.value;
    if (!drag.held || current?.item.id != app.id) return;
    final icon = HomeDragController.visualRectFor(current!, current.anchor);
    drag.abandon();
    unawaited(launchHomeAppAction(ref, app, action, icon));
  }

  @override
  void dismissAppMenu(int pointer) {
    if (!drag.held) return;
    _menuDismissedBy = pointer;
    drag.end(cancelled: true);
  }

  @override
  bool get drawerEnabled => grid?.drawer ?? false;

  /// The held tile under its menu, when it is [app].
  HomeDrag? _heldUnderMenu(HomeGridItem app) {
    final current = drag.drag.value;
    return drag.held && current?.item.id == app.id ? current : null;
  }

  @override
  void openAppInfo(HomeGridItem app) {
    final current = _heldUnderMenu(app);
    final desktop = app.app;
    if (current == null || desktop == null) return;
    final icon = HomeDragController.visualRectFor(current, current.anchor);
    drag.abandon();
    unawaited(
      launchDenialSettingsFrom(ref, page: 'app:${desktop.id}', from: icon),
    );
  }

  @override
  void removeFromHome(HomeGridItem app) {
    final current = _heldUnderMenu(app);
    if (current == null || current.inFolder) return;
    drag.abandon();
    takeOffHome(app.id);
  }

  @override
  void undoRemoval() {
    final removal = undo.offer.value;
    if (removal == null || _swallowTap || drag.active) return;
    undo.end();
    if (!gridController.undoRemoveFromHome(removal)) return;
    ref.read(hapticsServiceProvider).tick();
    final geometry = _geometry;
    if (geometry == null || geometry.shows(removal.index, grid?.page ?? 0)) {
      return;
    }
    // A page the app left empty is back with the next frame.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted && _pages.hasClients) {
        _glideToPage(removal.index ~/ geometry.pageSize);
      }
    });
  }

  @override
  void removeFromFolder(HomeGridItem app) {
    final current = _heldUnderMenu(app);
    final grid = this.grid;
    final geometry = _geometry;
    if (current == null || !current.inFolder || grid == null) return;
    if (geometry == null) return;
    // Over its open folder, the app goes back to its place there first.
    drag.abandon();
    folders.close();
    gridController.moveOutOfFolder(
      current.source,
      app.id,
      grid.page * geometry.pageSize,
      geometry.pageSize,
    );
  }

  @override
  void hold(
    HomeGridItem item,
    int index,
    Rect tileRect,
    Offset pointer, {
    bool inFolder = false,
  }) {
    if (drag.active) return;
    if (item.isWidget) {
      final instanceId = item.widgetInstanceId;
      final live = instanceId == null
          ? null
          : ref.read(denialWidgetsProvider).asData?.value[instanceId];
      _claimTouchedWidget(
        live != null && live.liveSurface ? live.widgetId : null,
      );
    }
    if (item.resizable) {
      resize.enter(index);
      _heldWidget = (item: item, index: index, rect: tileRect, start: pointer);
      return;
    }
    resize.exit();
    drag.start(
      item: item,
      source: index,
      inFolder: inFolder,
      tileRect: tileRect,
      global: pointer,
      // An app shows its menu first.
      held: HomeAppMenuLayer.hasMenu(
        item,
        inFolder: inFolder,
        drawer: drawerEnabled,
      ),
    );
  }

  @override
  void removeWidget(HomeGridItem item) {
    if (item.isClock) {
      resize.exit();
      gridController.removeClock(item);
      return;
    }
    final instanceId = item.widgetInstanceId;
    if (instanceId == null) return;
    resize.exit();
    ref.read(homeWidgetsControllerProvider).removeWidget(instanceId);
    _scheduleWidgetSync();
  }

  @override
  void reconfigureWidget(HomeGridItem item) {
    final instanceId = item.widgetInstanceId;
    if (instanceId == null) return;
    resize.exit();
    ref.read(homeWidgetsControllerProvider).reconfigureWidget(instanceId);
  }

  // Input --------------------------------------------------------------------

  void _pointerDown(PointerDownEvent event) {
    if (_pointer != null) return;
    _pointer = event.pointer;
    ref.read(homeArrivalProvider).hurry();
    _touchedWidgetId = _liveWidgetIdAt(event.position);
    _swallowTap = false;
    _regripped = false;
    if (event.pointer == _menuDismissedBy) {
      // It closed an app's menu.
      _menuDismissedBy = null;
      _swallowTap = true;
      _taps.reset();
      return;
    }
    final current = drag.drag.value;
    if (drag.held && current != null) {
      // Under an app's menu: only the app itself takes a press here.
      _taps.reset();
      if (current.resting &&
          HomeDragController.heldIconRect(current).contains(event.position)) {
        drag.regrip(event.position);
        _regripped = true;
      }
      return;
    }
    if (resize.active && !_onResizeFrame(event.position)) {
      resize.exit();
      _swallowTap = true;
    }
    final onUndo = undo.takes(event.position);
    // The pill takes the press alone, not the widget beneath it too.
    if (onUndo) _claimTouchedWidget();
    final onBackground =
        !onUndo &&
        !_swallowTap &&
        _sheet == null &&
        _drawer.value == 0 &&
        !resize.active &&
        folders.open.value == null &&
        !_onItem(event.position);
    _taps.down(event, onBackground: onBackground);
    if (onBackground) {
      _backgroundHold ??= LongPressGestureRecognizer(
        duration: HomeSlidingTile.holdDuration,
      )..onLongPress = _openEditor;
      _backgroundHold!.addPointer(event);
    }
  }

  void _openEditor() {
    if (!mounted || grid == null || _geometry == null) return;
    ref.read(hapticsServiceProvider).heavyClick();
    _taps.reset();
    undo.end();
    setState(() => _sheet = HomeSheetPage.menu);
    _scheduleWidgetSync();
  }

  void _pointerMove(PointerMoveEvent event) {
    if (event.pointer != _pointer) return;
    _taps.move(event);
    final held = _heldWidget;
    if (held != null &&
        !drag.active &&
        (event.position - held.start).distance > _widgetDragSlop) {
      _heldWidget = null;
      resize.exit();
      drag.start(
        item: held.item,
        source: held.index,
        inFolder: false,
        tileRect: held.rect,
        global: held.start,
      );
    }
    drag.move(event.position);
  }

  void _pointerUp(PointerEvent event) {
    if (event.pointer != _pointer) return;
    _pointer = null;
    _touchedWidgetId = null;
    _heldWidget = null;
    final current = drag.drag.value;
    if (drag.held && current != null) {
      final regripped = _regripped;
      _regripped = false;
      _taps.reset();
      if (event is PointerCancelEvent) {
        drag.end(cancelled: true);
      } else if (regripped) {
        // A tap on the app under its menu opens it.
        final icon = HomeDragController.visualRectFor(current, current.anchor);
        drag.abandon();
        unawaited(launchHomeApp(context, ref, current.item, icon));
      } else {
        // The hold ends: the menu stays for a choice.
        drag.rest();
      }
      return;
    }
    _regripped = false;
    if (drag.active) {
      drag.move(event.position);
      drag.end(cancelled: event is PointerCancelEvent);
    }
    if (event is PointerUpEvent) {
      _taps.up(event);
    } else {
      _taps.reset();
    }
  }

  bool _onItem(Offset global) {
    final grid = this.grid;
    final geometry = _geometry;
    if (grid == null || geometry == null) return false;
    final point = globalToGrid(global);
    final cell = geometry.cellAt(point, grid.page);
    if (cell == null) return false;
    // Drop targets include half the gap around each cell. A press between
    // tiles belongs to the background, even on a full page.
    final anchor = HomeGridLayout.anchorForCell(cell, grid.slots);
    return anchor != null &&
        geometry.itemRect(anchor, grid.slots[anchor]!).contains(point);
  }

  bool _onResizeFrame(Offset global) {
    final index = resize.target.value;
    final grid = this.grid;
    final geometry = _geometry;
    final item = index == null || grid == null || index >= grid.slots.length
        ? null
        : grid.slots[index];
    if (geometry == null || item == null) return false;
    final rect = gridToGlobal(geometry.itemRect(index!, item));
    if (rect.inflate(HomeResizeFrame.handleExtent / 2).contains(global)) {
      return true;
    }
    if (HomeGridLayout.canRemove(grid!.slots, item)) {
      final surface = _boxOf(_surfaceKey);
      if (surface != null) {
        final local = surface.globalToLocal(global);
        final frame = _gridToSurface(geometry.itemRect(index, item));
        if (HomeResizeFrame.actionBarRect(
          frame,
          surface.size,
          wide: true,
        ).inflate(6).contains(local)) {
          return true;
        }
      }
    }
    return false;
  }

  void _sleepFromDoubleTap() {
    if (!ref.read(shellSettingsProvider).power.doubleTapToSleep) return;
    ref.read(referenceShellProvider.notifier).blankDisplays();
  }

  void _pageChanged(int page) {
    resize.exit();
    gridController.setPage(page);
    drag.refresh();
    _scheduleWidgetSync();
  }

  void _onPagerScrollStateChanged(bool scrolling, bool userDrag) {
    if (userDrag) {
      _claimTouchedWidget();
    }
    if (_pagerScrolling != scrolling) {
      _pagerScrolling = scrolling;
      _scheduleWidgetSync();
    }
  }

  void _layout(HomeGridGeometry geometry) {
    final changed = _geometry != geometry;
    _geometry = geometry;
    _geometryByOrientation[geometry.orientation] = geometry;
    if (changed) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted) return;
        ref.read(homeTileWidthProvider.notifier).show(geometry.tileSize.width);
        // The page cards show the new grid.
        if (_sheet != null) setState(() {});
      });
    }
    final grid = this.grid;
    if (grid == null || drag.active) return;
    if (changed || !ref.read(homeWidgetsControllerProvider).initialSyncSent) {
      _scheduleWidgetSync();
    }
    if (!gridController.arrangedFor(geometry.orientation, geometry.gridSize)) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) {
          gridController.arrange(geometry.orientation, geometry.pageSize);
        }
      });
      return;
    }
    gridController.noteGrid(geometry.gridSize);
    final last =
        HomeGridLayout.pageCount(grid.slots, geometry.pageSize, grid.pages) - 1;
    if (grid.page > last) {
      // The last page emptied: return to the one before it.
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) gridController.setPage(last);
      });
    }
    // Rows are known now: items the bottom row cannot take move up.
    if (!identical(HomeGridLayout.conform(grid.slots), grid.slots)) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) gridController.conform();
      });
    }
  }

  // Drawer -------------------------------------------------------------------

  bool get _drawerAllowed =>
      (grid?.drawer ?? false) &&
      !_swallowTap &&
      _sheet == null &&
      !drag.active &&
      !resize.active &&
      folders.open.value == null;

  // Shade --------------------------------------------------------------------

  bool get _shadeAllowed =>
      !_swallowTap &&
      _sheet == null &&
      !drag.active &&
      !resize.active &&
      folders.open.value == null &&
      _drawer.value == 0;

  void _verticalDragStart(DragStartDetails details) {
    _claimTouchedWidget();
    _verticalStart = details.globalPosition;
    _drawerDragging = _drawerAllowed;
    if (_drawerDragging) _drawer.stop();
  }

  void _verticalDragUpdate(DragUpdateDetails details) {
    final start = _verticalStart;
    _verticalStart = null;
    if (start != null && details.delta.dy > 0 && _shadeAllowed) {
      // Choose the shade page from the side where the swipe began.
      _drawerDragging = false;
      _shadeDragging = true;
      final width = context.size?.width ?? 0;
      final box = context.findRenderObject();
      final x = box is RenderBox ? box.globalToLocal(start).dx : start.dx;
      final quickSettingsOnRight =
          Directionality.of(context) == TextDirection.ltr;
      final shell = ref.read(referenceShellProvider.notifier)
        ..requestShadePage(
          notifications: (x >= width / 2) != quickSettingsOnRight,
        )
        ..startQuickSettingsDrag(progress: 0);
      shell.updateQuickSettingsDrag(_shadeDelta(details.delta.dy));
      return;
    }
    if (_shadeDragging) {
      ref
          .read(referenceShellProvider.notifier)
          .updateQuickSettingsDrag(_shadeDelta(details.delta.dy));
      return;
    }
    _drawerDragUpdate(details);
  }

  Offset _shadeDelta(double dy) => Offset(
    0,
    dy *
        ReferenceShellMetrics.quickSettingsDragScale(
          MediaQuery.sizeOf(context),
        ),
  );

  void _verticalDragEnd(DragEndDetails details) {
    _verticalStart = null;
    if (_shadeDragging) {
      _shadeDragging = false;
      ref
          .read(referenceShellProvider.notifier)
          .endQuickSettingsDrag(details.primaryVelocity ?? 0);
      return;
    }
    _drawerDragEnd(details);
  }

  void _verticalDragCancel() {
    _verticalStart = null;
    _drawerDragging = false;
    if (_shadeDragging) {
      _shadeDragging = false;
      ref.read(referenceShellProvider.notifier).endQuickSettingsDrag(0);
    }
  }

  void _drawerDragUpdate(DragUpdateDetails details) {
    if (!_drawerDragging) return;
    _moveDrawer(details.delta.dy);
  }

  void _drawerDragEnd(DragEndDetails details) {
    if (!_drawerDragging) return;
    _drawerDragging = false;
    _settleDrawer(details.velocity.pixelsPerSecond.dy);
  }

  /// Moves the drawer [down] logical pixels.
  void _moveDrawer(double down) {
    final height = context.size?.height ?? 0;
    if (height <= 0) return;
    _drawer.value -= down / height;
  }

  void _settleDrawer(double downVelocity) {
    final open = downVelocity < -_drawerFlick
        ? true
        : downVelocity > _drawerFlick
        ? false
        : _drawer.value > 0.4;
    _animateDrawer(open ? 1 : 0);
  }

  void _animateDrawer(double target) {
    if (_drawer.value == target) return;
    unawaited(
      _drawer.animateTo(
        target,
        curve: Curves.easeOutCubic,
        duration: MediaQuery.disableAnimationsOf(context)
            ? Duration.zero
            : _drawer.duration,
      ),
    );
  }

  // Menu and widget list -----------------------------------------------------

  void _closeSheet() {
    if (_sheet == null) return;
    setState(() => _sheet = null);
    _scheduleWidgetSync();
  }

  void _openWidgetPicker() {
    if (!mounted || _geometry == null) return;
    setState(() => _sheet = HomeSheetPage.widgets);
  }

  void _placePickedClock(HomeClockFace face) {
    final geometry = _geometry;
    final grid = this.grid;
    if (geometry == null || grid == null) return;
    final clock = HomeGridItem.clock(
      id: HomeGridLayout.newClockId(face, grid.slots),
      face: face,
      colSpan: face.colSpanIn(geometry.tileSize.width, geometry.gap),
      rowSpan: face.rowSpan,
    );
    gridController.addWidget(
      clock,
      pageSize: geometry.pageSize,
      page: grid.page,
    );
    _showPlaced(geometry, clock.id);
  }

  void _placePickedWidget(WidgetCatalogEntry entry) {
    final geometry = _geometry;
    final grid = this.grid;
    if (geometry == null || grid == null) return;
    final calculators =
        <HomeOrientation, Size Function(int colSpan, int rowSpan)>{
          for (final MapEntry(:key, :value) in _geometryByOrientation.entries)
            key: (c, r) => value.rectAt(0, colSpan: c, rowSpan: r).size,
        };
    final instanceId = ref
        .read(homeWidgetsControllerProvider)
        .createAndPlaceWidget(
          entry: entry,
          tileSize: geometry.tileSize,
          gap: geometry.gap,
          columns: geometry.columns,
          upperRows: geometry.upperRows,
          pageSize: geometry.pageSize,
          page: grid.page,
          sizeCalculatorsByOrientation: calculators,
          monitorId: _activeMonitorId(),
        );
    _showPlaced(geometry, '${HomeGridItem.widgetIdPrefix}$instanceId');
  }

  /// Closes the sheet and jumps to the page where the new item [id] landed,
  /// in case the current one was full.
  void _showPlaced(HomeGridGeometry geometry, String id) {
    setState(() => _sheet = null);
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      final updated = grid;
      if (updated != null && _pages.hasClients) {
        final slotIndex = updated.slots.indexWhere((item) => item?.id == id);
        if (slotIndex >= 0) {
          final targetPage = slotIndex ~/ geometry.pageSize;
          if (targetPage != updated.page) {
            _pages.jumpToPage(targetPage);
          }
        }
      }
      _syncWidgetsNow();
    });
  }

  void _openPage(int page) {
    _closeSheet();
    if (_pages.hasClients) _pages.jumpToPage(page);
  }

  void _removePage(int page) {
    final geometry = _geometry;
    if (geometry == null) return;
    gridController.removePage(page, geometry.pageSize);
    WidgetsBinding.instance.addPostFrameCallback((_) {
      final shown = grid?.page;
      if (mounted && shown != null && _pages.hasClients) {
        _pages.jumpToPage(shown);
      }
    });
  }

  Widget _pageCards(BuildContext context) {
    final grid = this.grid;
    final geometry = _geometry;
    if (grid == null || geometry == null) return const SizedBox.shrink();
    return HomePageEditor(
      slots: grid.slots,
      geometry: geometry,
      pageCount: HomeGridLayout.pageCount(
        grid.slots,
        geometry.pageSize,
        grid.pages,
      ),
      page: grid.page,
      onOpenPage: _openPage,
      onAddPage: () => gridController.addPage(geometry.pageSize),
      onRemovePage: _removePage,
      onDone: _closeSheet,
    );
  }

  Widget _sheetPage(BuildContext context, HomeSheetPage page) {
    final grid = this.grid;
    final geometry = _geometry;
    if (grid == null || geometry == null) return const SizedBox.shrink();
    return switch (page) {
      HomeSheetPage.menu => HomeMenu(
        drawer: grid.drawer,
        newAppsOnHome: grid.newAppsOnHome,
        sharedBottomRow: grid.sharedBottomRow,
        onDrawer: gridController.setDrawer,
        onNewAppsOnHome: gridController.setNewAppsOnHome,
        onSharedBottomRow: gridController.setSharedBottomRow,
        onOpenWidgets: _openWidgetPicker,
      ),
      HomeSheetPage.widgets => HomeWidgetPicker(
        geometry: geometry,
        onSelect: _placePickedWidget,
        onSelectClock: _placePickedClock,
      ),
    };
  }

  /// The icon a window transition ends on: its app's, or that of the closed
  /// folder that holds it.
  HomeIconTarget? _iconFor(DenialWindow window) {
    final launcher = ref.read(appLauncherProvider);
    return _iconWhere((app) => launcherAppShowsWindow(app, window, launcher));
  }

  /// The icon [itemId] opens from.
  HomeIconTarget? _iconOf(String itemId) {
    if (_drawer.value != 0) return null;
    final icon = _iconWhere((app) => app.id == itemId);
    return icon?.item.id == itemId ? icon : null;
  }

  /// Looks in the open folder, then on the current page.
  HomeIconTarget? _iconWhere(bool Function(HomeGridItem app) shows) {
    final grid = this.grid;
    final geometry = _geometry;
    if (grid == null || geometry == null) return null;
    _reportPages();

    final open = folders.open.value;
    final layout = folders.layout;
    if (open != null && layout != null) {
      final folder = grid.slots
          .where((item) => item?.id == open.id)
          .firstOrNull;
      final apps = folder?.folderApps ?? const <HomeGridItem>[];
      final position = apps.indexWhere(shows);
      if (position >= 0) {
        final tile = layout.tileRect(position);
        return HomeIconTarget(
          item: apps[position],
          rect: HomeTileMetrics.iconRectIn(tile, iconSize),
          tile: tile,
          paged: false,
        );
      }
    }

    for (var index = 0; index < grid.slots.length; index++) {
      final item = grid.slots[index];
      if (item == null || !geometry.shows(index, grid.page)) continue;
      if ((item.isApp && shows(item)) ||
          (item.isFolder && item.folderApps.any(shows))) {
        final paged = geometry.onPage(index);
        final settled = gridToGlobal(geometry.rectAt(index));
        final tile = paged ? settled.shift(_pagesAwayFrom(grid.page)) : settled;
        return HomeIconTarget(
          item: item,
          rect: HomeTileMetrics.iconRectIn(tile, iconSize),
          tile: tile,
          paged: paged,
        );
      }
    }
    return null;
  }

  /// Where the icons and names transitions draw in home's place would be: a
  /// fade's picture of home may still show them. Null with a folder open, whose
  /// glass is behind them.
  final _hiddenIcons = ValueNotifier<List<Rect>?>(const []);

  void _hiddenIconsChanged() {
    final hidden = _locator.hidden.value;
    final grid = this.grid;
    final geometry = _geometry;
    if (hidden.isEmpty || grid == null || geometry == null) {
      _hiddenIcons.value = const [];
      return;
    }
    _hiddenIcons.value = folders.open.value != null
        ? null
        : [
            for (var index = 0; index < grid.slots.length; index++)
              if (hidden.contains(grid.slots[index]?.id) &&
                  geometry.shows(index, grid.page))
                _gridToSurface(_tileInk(geometry.rectAt(index))),
          ];
  }

  /// All a tile anchored in [cell] draws, its name's shadow included.
  Rect _tileInk(Rect cell) {
    final name = HomeTileMetrics.labelRectIn(cell);
    final lines = HomeTileName.heightAt(
      ref.read(shellSettingsProvider).appearance.homeLabelSize,
    );
    return HomeTileMetrics.iconRectIn(cell, iconSize)
        .inflate(1)
        .expandToInclude(
          Rect.fromLTRB(
            name.left,
            name.top,
            name.right,
            name.top + math.max(name.height, lines),
          ).inflate(HomeGridLayout.gridGap / 2),
        );
  }

  // Building -----------------------------------------------------------------

  Widget? _content;
  List<HomeGridItem?>? _contentSlots;
  bool? _contentError;
  ({int pages, bool shared, HomeIconsPerRow perRow, double top})? _contentPages;

  /// The same grid widget while its slots hold: visibility, interactivity and
  /// opacity changes then rebuild only the wrappers above it, not each tile.
  Widget _contentFor(
    List<HomeGridItem?>? slots,
    bool hasError,
    ({int pages, bool shared, HomeIconsPerRow perRow, double top}) pages,
  ) {
    if (_content == null ||
        !identical(slots, _contentSlots) ||
        hasError != _contentError ||
        pages != _contentPages) {
      _contentSlots = slots;
      _contentError = hasError;
      _contentPages = pages;
      _content = HomeInteractionScope(
        interactions: this,
        child: Stack(
          fit: StackFit.expand,
          children: [
            Padding(
              padding: EdgeInsets.only(top: pages.top, bottom: _bottomGap),
              child: HomePager(
                slots: slots,
                hasError: hasError,
                pages: pages.pages,
                sharedBottomRow: pages.shared,
                iconsPerRow: pages.perRow,
                controller: _pages,
                viewportKey: _viewportKey,
                onLayout: _layout,
                onPageChanged: _pageChanged,
                onScrollStateChanged: _onPagerScrollStateChanged,
              ),
            ),
            Positioned.fill(
              child: HomeResizeFrame(
                geometry: () => _geometry,
                gridToLocal: _gridToSurface,
              ),
            ),
            const Positioned.fill(child: HomeFolderPanel()),
            const Positioned.fill(child: HomeAppMenuLayer()),
            const Positioned.fill(child: HomeRemovePill()),
            const Positioned.fill(child: HomeDragLayer()),
          ],
        ),
      );
    }
    return _content!;
  }

  @override
  Widget build(BuildContext context) {
    final contents = ref.watch(
      homeGridControllerProvider.select(
        (value) => (
          slots: value.asData?.value.slots,
          hasError: value.hasError,
          pages: value.asData?.value.pages ?? 0,
          shared: value.asData?.value.sharedBottomRow ?? false,
          drawer: value.asData?.value.drawer ?? false,
          offHome: value.asData?.value.offHome ?? const <HomeGridItem>[],
        ),
      ),
    );
    final iconsPerRow = ref.watch(
      shellSettingsProvider.select(
        (settings) => (
          portrait: settings.appearance.homeColumns,
          landscape: settings.appearance.homeColumnsLandscape,
        ),
      ),
    );
    // The sheet and the page cards read the whole grid while they are open.
    if (_sheet != null) ref.watch(homeGridControllerProvider);
    // Republish widget regions and visibility whenever compositor widgets,
    // catalog entries, home layout, or shell occlusion state change.
    ref.listen(denialWidgetsProvider, (_, _) => _scheduleWidgetSync());
    ref.listen(widgetCatalogProvider, (_, _) => _scheduleWidgetSync());
    ref.listen(homeGridControllerProvider, (_, next) {
      undo.slotsChanged(next.asData?.value.slots);
      _scheduleWidgetSync();
    });
    ref.listen(
      referenceShellProvider.select(
        (state) => (
          state.lockLayerVisible,
          state.quickSettingsEngaged,
          state.overviewVisible,
        ),
      ),
      (_, _) => _scheduleWidgetSync(),
    );
    final opacity = widget.contentOpacity;
    final grid = _contentFor(contents.slots, contents.hasError, (
      pages: contents.pages,
      shared: contents.shared,
      perRow: iconsPerRow,
      top: statusBarHeightOf(context, ref) + _topGap,
    ));
    // Above the menu home's pages are cards.
    final shown = AnimatedOpacity(
      opacity: _sheet == HomeSheetPage.menu ? 0 : 1,
      duration: Motion.scaled(const Duration(milliseconds: 200)),
      child: IgnorePointer(ignoring: _sheet != null, child: grid),
    );
    // Include the movement that won the drag when deciding up or down.
    final content = GestureDetector(
      behavior: HitTestBehavior.translucent,
      dragStartBehavior: DragStartBehavior.down,
      onVerticalDragStart: _verticalDragStart,
      onVerticalDragUpdate: _verticalDragUpdate,
      onVerticalDragEnd: _verticalDragEnd,
      onVerticalDragCancel: _verticalDragCancel,
      child: shown,
    );
    return Offstage(
      offstage: !widget.active,
      child: TickerMode(
        enabled: widget.active,
        child: IgnorePointer(
          ignoring: !widget.interactive,
          child: Listener(
            behavior: HitTestBehavior.opaque,
            onPointerDown: _pointerDown,
            onPointerMove: _pointerMove,
            onPointerUp: _pointerUp,
            onPointerCancel: _pointerUp,
            child: Stack(
              key: _surfaceKey,
              fit: StackFit.expand,
              children: [
                CustomPaint(painter: HomeBackdropPainter(opacity: opacity)),
                if (opacity == null)
                  content
                else
                  FadeSnapshot(
                    opacity: opacity,
                    cutouts: _hiddenIcons,
                    snapshotEnabled:
                        !(contents.slots?.any(
                              (item) => item != null && item.isWidget,
                            ) ??
                            false),
                    child: content,
                  ),
                if (contents.drawer &&
                    contents.slots != null &&
                    _geometry != null)
                  HomeAppDrawer(
                    openness: _drawer,
                    slots: contents.slots!,
                    offHome: contents.offHome,
                    columns: _geometry!.columns,
                    onLaunch: _launchFromDrawer,
                    onHold: _holdFromDrawer,
                    onDrag: _moveDrawer,
                    onDragEnd: _settleDrawer,
                  ),
                HomeInteractionScope(
                  interactions: this,
                  child: HomeSheet(
                    page: _sheet,
                    active: widget.active,
                    builder: _sheetPage,
                    aboveMenu: _pageCards,
                    onClose: _closeSheet,
                  ),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}

/// Tickers that run whatever [TickerMode] says.
class _UnmutedTickers implements TickerProvider {
  const _UnmutedTickers();

  @override
  Ticker createTicker(TickerCallback onTick) => Ticker(onTick);
}

/// A double tap on home's empty background locks the device and blanks the
/// screen.
class _BackgroundTaps {
  _BackgroundTaps({required this.onDoubleTap});

  final VoidCallback onDoubleTap;

  static const Duration _maxTapDuration = Duration(milliseconds: 260);
  static const Duration _maxInterval = Duration(milliseconds: 360);
  static const double _moveTolerance = 18;
  static const double _distanceTolerance = 72;

  Offset? _start;
  Duration? _startTime;
  bool _valid = false;
  Offset? _lastTap;
  Duration? _lastTapTime;
  DateTime _lastFired = DateTime.fromMillisecondsSinceEpoch(0);

  void down(PointerDownEvent event, {required bool onBackground}) {
    _start = event.position;
    _startTime = event.timeStamp;
    _valid = onBackground;
  }

  void move(PointerMoveEvent event) {
    final start = _start;
    if (start != null && (event.position - start).distance > _moveTolerance) {
      _valid = false;
    }
  }

  void up(PointerUpEvent event) {
    final startTime = _startTime;
    final isTap =
        _valid &&
        startTime != null &&
        event.timeStamp - startTime <= _maxTapDuration;
    _start = null;
    _startTime = null;
    _valid = false;
    if (!isTap) {
      _lastTap = null;
      _lastTapTime = null;
      return;
    }
    final lastTap = _lastTap;
    final lastTime = _lastTapTime;
    if (lastTap != null &&
        lastTime != null &&
        event.timeStamp - lastTime <= _maxInterval &&
        (event.position - lastTap).distance <= _distanceTolerance) {
      _lastTap = null;
      _lastTapTime = null;
      final now = DateTime.now();
      if (now.difference(_lastFired) >= const Duration(seconds: 1)) {
        _lastFired = now;
        onDoubleTap();
      }
      return;
    }
    _lastTap = event.position;
    _lastTapTime = event.timeStamp;
  }

  void reset() {
    _start = null;
    _startTime = null;
    _valid = false;
  }
}
