import 'dart:async';
import 'dart:math' as math;

import 'package:denial_desktop/src/state/reference_shell_controller.dart';
import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/environment.dart';
import 'package:denial_flutter_sdk/input.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:denial_flutter_sdk/surface_hosting.dart';
import 'package:denial_flutter_sdk/services.dart' show ShellServicesScope;
import 'package:denial_flutter_sdk/surfaces.dart';
import 'package:flutter/foundation.dart';
import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../core/shell_plugin_services.dart';
import '../features/default_shell/panel_composition.dart';
import '../state/clipboard_tray.dart';
import '../state/desktop_visibility.dart';
import '../state/desktop_window_switcher.dart';
import '../state/window_minimize_targets.dart';
import '../wallpaper/widgets/wallpaper_selector_surface.dart';
import '../widgets/clipboard_tray_layer.dart';
import '../widgets/desktop_visibility_transition.dart';
import '../widgets/desktop_window_reveal.dart';
import '../widgets/desktop_window_switcher.dart';
import '../widgets/shell_frame_time_overlay.dart';
import 'desktop_covered_outputs.dart';
import 'desktop_held_layers.dart';
import 'desktop_home_layout.dart';
import 'desktop_minimize_layer_handoff.dart';
import 'desktop_panel_edges.dart';
import 'desktop_panel_overlay.dart';
import 'desktop_pixel_alignment.dart';
import 'desktop_scene_layers.dart';
import 'desktop_snap_zone_overlay.dart';
import 'desktop_window_frame.dart';
import 'desktop_window_layers.dart';
import 'desktop_window_switcher_bounds.dart';
import 'desktop_windows_only_scene.dart';
import 'desktop_workspace.dart';
import 'desktop_workspace_overview_deck.dart';
import '../color_tuning/color_tuning_panel.dart';
import 'retained_animated_positioned.dart';
import 'system_tray_module.dart';

typedef _DesktopSceneTopology = ({
  Map<int, DenialWindow> windowsById,
  List<DenialWindow> popupSurfaces,
  List<DesktopWindowPlacement> placements,
  int topZ,
});

class _DesktopSceneTopologyCache {
  const _DesktopSceneTopologyCache({
    required this.windows,
    required this.placementMap,
    required this.windowSwitcher,
    required this.topology,
  });

  final List<DenialWindow> windows;
  final Map<int, DesktopWindowPlacement> placementMap;
  final DesktopWindowSwitcherState? windowSwitcher;
  final _DesktopSceneTopology topology;

  bool matches(
    List<DenialWindow> windows,
    Map<int, DesktopWindowPlacement> placementMap,
    DesktopWindowSwitcherState? windowSwitcher,
  ) {
    return identical(this.windows, windows) &&
        identical(this.placementMap, placementMap) &&
        identical(this.windowSwitcher, windowSwitcher);
  }
}

typedef _DesktopHomeSceneLayout = ({Map<int, Rect> windowFrames});

typedef _DesktopHomePlacementSignature = ({
  Rect frame,
  int monitorId,
  int z,
  bool fullscreen,
  bool serverSideDecorated,
});

class _DesktopHomeLayoutCache {
  _DesktopHomeLayoutCache({
    required this.viewSize,
    required this.displayLayout,
    required this.minimizedWindowPlacement,
    required Iterable<DesktopWindowPlacement> placements,
    required List<Rect> occupiedBounds,
    required this.layout,
  }) : minimizedPlacements = <int, _DesktopHomePlacementSignature>{
         for (final placement in placements)
           if (placement.minimized)
             placement.objectId: (
               frame: placement.frame,
               monitorId: placement.monitorId,
               z: placement.z,
               fullscreen: placement.fullscreen,
               serverSideDecorated: placement.serverSideDecorated,
             ),
       },
       occupiedBounds = List.unmodifiable(occupiedBounds);

  final Size viewSize;
  final DisplayLayout? displayLayout;
  final MinimizedWindowPlacement minimizedWindowPlacement;
  final Map<int, _DesktopHomePlacementSignature> minimizedPlacements;
  final List<Rect> occupiedBounds;
  final _DesktopHomeSceneLayout layout;

  bool matches({
    required Size viewSize,
    required DisplayLayout? displayLayout,
    required MinimizedWindowPlacement minimizedWindowPlacement,
    required Iterable<DesktopWindowPlacement> placements,
    required List<Rect> occupiedBounds,
  }) {
    if (this.viewSize != viewSize ||
        !identical(this.displayLayout, displayLayout) ||
        this.minimizedWindowPlacement != minimizedWindowPlacement) {
      return false;
    }

    var minimizedCount = 0;
    for (final placement in placements) {
      if (!placement.minimized) {
        continue;
      }
      minimizedCount += 1;
      final cached = minimizedPlacements[placement.objectId];
      if (cached == null ||
          cached.frame != placement.frame ||
          cached.monitorId != placement.monitorId ||
          cached.z != placement.z ||
          cached.fullscreen != placement.fullscreen ||
          cached.serverSideDecorated != placement.serverSideDecorated) {
        return false;
      }
    }
    if (minimizedCount != minimizedPlacements.length) {
      return false;
    }

    return listEquals(this.occupiedBounds, occupiedBounds);
  }
}

String _desktopHomeWindowKey(int objectId) => 'home-window:$objectId';

_DesktopHomeSceneLayout _layoutDesktopHome({
  required Size viewSize,
  required DisplayLayout? displayLayout,
  required MinimizedWindowPlacement minimizedWindowPlacement,
  required Iterable<DesktopWindowPlacement> placements,
  required List<Rect> occupiedBounds,
}) {
  final canvas = Offset.zero & viewSize;
  if (canvas.isEmpty) {
    return (windowFrames: const <int, Rect>{});
  }

  final minimized =
      placements
          .where((placement) => placement.minimized)
          .toList(growable: false)
        ..sort((left, right) {
          final zOrder = left.z.compareTo(right.z);
          return zOrder != 0 ? zOrder : left.objectId.compareTo(right.objectId);
        });
  final nativeOutputs = displayLayout?.outputs ?? const <DisplayOutput>[];
  final outputAreas = <({int monitorId, Rect bounds})>[
    for (final output in nativeOutputs)
      if ((displayLayout?.workAreaOf(output) ?? output.logicalRect).intersect(
            canvas,
          )
          case final bounds when !bounds.isEmpty)
        (monitorId: output.monitorId, bounds: bounds),
  ];
  if (outputAreas.isEmpty) {
    outputAreas.add((
      monitorId: minimized.isEmpty ? 0 : minimized.first.monitorId,
      bounds: canvas,
    ));
  }
  final mainMonitorId =
      displayLayout?.mainOutput?.monitorId ?? outputAreas.first.monitorId;
  final fallbackArea = outputAreas.firstWhere(
    (area) => area.monitorId == mainMonitorId,
    orElse: () => outputAreas.first,
  );
  final placementsByMonitor = <int, List<DesktopWindowPlacement>>{};
  for (final placement in minimized) {
    ({int monitorId, Rect bounds})? area;
    for (final candidate in outputAreas) {
      if (candidate.monitorId == placement.monitorId) {
        area = candidate;
        break;
      }
    }
    if (area == null) {
      for (final candidate in outputAreas) {
        if (candidate.bounds.contains(placement.frame.center)) {
          area = candidate;
          break;
        }
      }
    }
    area ??= fallbackArea;
    placementsByMonitor
        .putIfAbsent(area.monitorId, () => <DesktopWindowPlacement>[])
        .add(placement);
  }

  final windowFrames = <int, Rect>{};
  final showMinimizedWindowsOnDesktop =
      minimizedWindowPlacement == MinimizedWindowPlacement.desktop;
  for (final area in outputAreas) {
    final outputWindows = showMinimizedWindowsOnDesktop
        ? placementsByMonitor[area.monitorId] ??
              const <DesktopWindowPlacement>[]
        : const <DesktopWindowPlacement>[];
    final denseWindowMode = DesktopHomeLayout.usesDenseWindowMode(
      outputWindows.length,
    );
    final frames = DesktopHomeLayout.arrange(
      bounds: _unoccupiedDesktopArea(area.bounds, occupiedBounds),
      dense: denseWindowMode,
      items: <DesktopHomeLayoutItem>[
        for (final placement in outputWindows)
          // A plugin's frame is scaled with its window as one picture, so
          // the whole frame keeps its shape. The desktop's own frame takes
          // nothing inside the window: it is all content.
          if (DesktopMetrics.customWindowFrame)
            DesktopHomeLayoutItem(
              id: _desktopHomeWindowKey(placement.objectId),
              preferredAspectRatio:
                  placement.frame.width / placement.frame.height,
            )
          else
            DesktopHomeLayoutItem(
              id: _desktopHomeWindowKey(placement.objectId),
              contentAspectRatio:
                  placement.contentRect.width / placement.contentRect.height,
            ),
      ],
    );
    for (final placement in outputWindows) {
      final frame = frames[_desktopHomeWindowKey(placement.objectId)];
      if (frame != null) {
        windowFrames[placement.objectId] = frame;
      }
    }
  }
  if (!showMinimizedWindowsOnDesktop) {
    for (final placement in minimized) {
      windowFrames[placement.objectId] = DesktopHomeLayout.offscreenFrame(
        bounds: canvas,
        source: placement.frame,
      );
    }
  }
  return (windowFrames: Map<int, Rect>.unmodifiable(windowFrames));
}

class DesktopScene extends ConsumerStatefulWidget {
  const DesktopScene({
    super.key,
    required this.viewSize,
    required this.windows,
    required this.layerSurfaces,
    required this.desktop,
    required this.closeEffect,
    required this.minimizedWindowPlacement,
    required this.panelTravel,
    required this.windowSwitcher,
    required this.displayLayout,
    required this.showFrameTimingOverlay,
    required this.wallpaperSelectorVisible,
    required this.shellOutputRect,
    required this.mainOutputRect,
    required this.applicationSearchFocusNode,
    required this.onOpenLauncher,
    required this.onDismissPanel,
    required this.onOpenDashboard,
    required this.onToggleDashboard,
    required this.onCloseWallpaperSelector,
    required this.onOpenSettings,
    required this.onOpenPowerSettings,
    required this.onToggleLauncher,
    required this.onCancelPanelClose,
    required this.onSchedulePanelClose,
    required this.onPanelOpened,
    required this.onLaunchApp,
    required this.onLaunchLocalApp,
    required this.onLaunchAppAction,
    required this.onOpenAppInfo,
    required this.onActivateWindow,
    required this.onCloseWindow,
    required this.onOverviewBarrierTap,
    required this.onSelectOverviewWorkspace,
    required this.onBeginOverviewDrag,
    required this.onUpdateOverviewDrag,
    required this.onEndOverviewDrag,
    required this.onCancelOverviewDrag,
    required this.onCloseLeaseComplete,
  });

  final Size viewSize;
  final List<DenialWindow> windows;
  final List<DenialWindow> layerSurfaces;
  final DesktopWorkspaceState desktop;
  final DesktopWindowCloseEffect closeEffect;
  final MinimizedWindowPlacement minimizedWindowPlacement;
  final double panelTravel;
  final DesktopWindowSwitcherState? windowSwitcher;
  final DisplayLayout? displayLayout;
  final bool showFrameTimingOverlay;
  final bool wallpaperSelectorVisible;
  final Rect? shellOutputRect;
  final Rect? mainOutputRect;
  final FocusNode applicationSearchFocusNode;
  final VoidCallback onOpenLauncher;
  final VoidCallback onDismissPanel;
  final VoidCallback onOpenDashboard;
  final VoidCallback onToggleDashboard;
  final VoidCallback onCloseWallpaperSelector;
  final VoidCallback onOpenSettings;
  final VoidCallback onOpenPowerSettings;
  final VoidCallback onToggleLauncher;
  final VoidCallback onCancelPanelClose;
  final VoidCallback onSchedulePanelClose;
  final VoidCallback onPanelOpened;
  final ValueChanged<DesktopApp> onLaunchApp;
  final ValueChanged<LocalFlutterApplication> onLaunchLocalApp;
  final void Function(DesktopApp app, DesktopAppAction action)
  onLaunchAppAction;
  final ValueChanged<DesktopApp> onOpenAppInfo;
  final ValueChanged<DenialWindow> onActivateWindow;
  final ValueChanged<DenialWindow> onCloseWindow;
  final ValueChanged<Offset> onOverviewBarrierTap;
  final void Function(int monitorId, int workspaceId) onSelectOverviewWorkspace;
  final ValueChanged<DenialWindow> onBeginOverviewDrag;
  final void Function(DenialWindow window, Offset delta) onUpdateOverviewDrag;
  final ValueChanged<DenialWindow> onEndOverviewDrag;
  final ValueChanged<DenialWindow> onCancelOverviewDrag;
  final ValueChanged<int> onCloseLeaseComplete;

  @override
  ConsumerState<DesktopScene> createState() => _DesktopSceneState();
}

class _DesktopSurfaceResolutionCache {
  const _DesktopSurfaceResolutionCache({
    required this.surfaces,
    required this.surfaceLayout,
    required this.overview,
    required this.desktopVisible,
    required this.wallpaperSelectorVisible,
    required this.locked,
    required this.layoutSettings,
    required this.durationScale,
    required this.environments,
    required this.environmentsByMonitor,
    required this.entries,
    required this.occupiedBounds,
  });

  final List<ShellSurface> surfaces;
  final DisplayLayout surfaceLayout;
  final bool overview;
  final bool desktopVisible;
  final bool wallpaperSelectorVisible;
  final bool locked;
  final ShellLayoutSettings layoutSettings;
  final double durationScale;
  final List<ShellSurfaceEnvironment> environments;
  final Map<int, ShellSurfaceEnvironment> environmentsByMonitor;
  final List<ShellSurfaceEntry> entries;
  final List<Rect> occupiedBounds;
}

class _DesktopSceneState extends ConsumerState<DesktopScene> {
  final Map<int, ClosingDesktopWindow> _closingWindows =
      <int, ClosingDesktopWindow>{};
  final Map<int, Rect> _minimizedPlacementExitFrames = <int, Rect>{};
  // Overview and restore move minimized windows between sibling scene planes.
  // Retain the whole frame subtree so its position and opacity tweens survive.
  final Map<int, GlobalKey> _windowFrameKeys = <int, GlobalKey>{};
  final GlobalKey _snapZoneOverlayKey = GlobalKey();
  int? _snapZoneAnchorObjectId;
  final DesktopPanelEdgePointer _panelEdgePointer = DesktopPanelEdgePointer();
  final DesktopWindowRevealMountRegistry _windowRevealRegistry =
      DesktopWindowRevealMountRegistry();
  late final DesktopMinimizeLayerHandoffController _minimizeLayerHandoff;
  late final DesktopMinimizedPlacementTransitionController
  _minimizedPlacementTransition;
  int _nextCloseId = 1;
  _DesktopHomeLayoutCache? _homeLayoutCache;
  _DesktopSceneTopologyCache? _topologyCache;
  DesktopShellServices? _surfaceServices;
  Size? _fallbackLayoutSize;
  double? _fallbackLayoutScale;
  DisplayLayout? _fallbackDisplayLayout;
  _DesktopSurfaceResolutionCache? _surfaceResolutionCache;
  List<ShellSurfaceEntry>? _surfacePlanesEntries;
  DesktopShellServices? _surfacePlanesServices;
  Map<ShellSurfaceLayer, Widget> _surfacePlanes =
      const <ShellSurfaceLayer, Widget>{};
  // A workspace overview behaves like a camera over every workspace. Windows
  // of other workspaces enter from beside the screen and leave the same way,
  // so they need a frame outside the scene's ordinary presented set.
  Map<int, Rect> _overviewEntryFrames = const <int, Rect>{};
  Map<int, Rect> _overviewDepartingFrames = const <int, Rect>{};
  Timer? _overviewDepartureTimer;
  List<DenialWindow>? _heldLayersSource;
  Map<int, List<DenialWindow>> _heldLayers = const <int, List<DenialWindow>>{};

  @override
  void initState() {
    super.initState();
    _minimizeLayerHandoff = DesktopMinimizeLayerHandoffController(
      handoffDelay: Motion.desktopWindowLayerHandoff,
      desktopEntryDuration: Motion.desktopWindowWidgetEnter,
      onChanged: () {
        if (mounted) {
          setState(() {});
        }
      },
    );
    _minimizedPlacementTransition =
        DesktopMinimizedPlacementTransitionController(
          duration: Motion.desktopWindowPlacementTransition,
          onChanged: () {
            if (!mounted) {
              return;
            }
            _minimizedPlacementExitFrames.removeWhere(
              (objectId, _) =>
                  !_minimizedPlacementTransition.exitsDesktop(objectId),
            );
            setState(() {});
          },
        );
  }

  List<DenialWindow>? _coveredOutputsSurfaces;
  DisplayLayout? _coveredOutputsLayout;
  Set<String> _coveredOutputs = const <String>{};

  /// Where [placement]'s window goes when it minimizes, if a plugin says so.
  Rect? _minimizeTargetFrame(DesktopWindowPlacement placement) {
    final target = ref
        .read(windowMinimizeTargetsProvider)
        .of(placement.objectId);
    return target == null || placement.frame.isEmpty
        ? null
        : DesktopHomeLayout.frameInTarget(
            target: target,
            source: placement.frame,
          );
  }

  /// Whether the overview or the window switcher of [scene] shows a window,
  /// minimized or not.
  static bool _shows(DesktopScene scene, int objectId) =>
      scene.desktop.isInOverview(objectId) ||
      DesktopWindowSwitcherLayout.contains(scene.windowSwitcher, objectId);

  /// Whether a window minimized in [scene] was out of sight, not on its way
  /// there.
  bool _restsOffscreen(DesktopScene scene, DesktopWindowPlacement placement) =>
      scene.minimizedWindowPlacement == MinimizedWindowPlacement.offscreen &&
      !_minimizeLayerHandoff.keepsOnForeground(placement.objectId) &&
      !_shows(scene, placement.objectId);

  /// Outputs whose wallpaper a client's background surface covers.
  Set<String> _cachedCoveredOutputs(
    List<DenialWindow> layerSurfaces,
    DisplayLayout? displayLayout,
  ) {
    if (!identical(_coveredOutputsSurfaces, layerSurfaces) ||
        !identical(_coveredOutputsLayout, displayLayout)) {
      _coveredOutputsSurfaces = layerSurfaces;
      _coveredOutputsLayout = displayLayout;
      final covered = desktopOutputsCoveredByBackground(
        layerSurfaces,
        displayLayout,
      );
      // The same set keeps the wallpaper from rebuilding.
      if (!setEquals(covered, _coveredOutputs)) {
        _coveredOutputs = covered;
      }
    }
    return _coveredOutputs;
  }

  /// Layer surfaces held by windows, which are drawn in their window's slot
  /// instead of in their layer plane.
  Map<int, List<DenialWindow>> _cachedHeldLayers(
    List<DenialWindow> layerSurfaces,
  ) {
    if (!identical(_heldLayersSource, layerSurfaces)) {
      _heldLayersSource = layerSurfaces;
      _heldLayers = desktopHeldLayersByWindow(layerSurfaces);
    }
    return _heldLayers;
  }

  _DesktopSceneTopology _cachedTopology({
    required List<DenialWindow> windows,
    required Map<int, DesktopWindowPlacement> placementMap,
    required DesktopWindowSwitcherState? windowSwitcher,
  }) {
    final cached = _topologyCache;
    if (cached != null &&
        cached.matches(windows, placementMap, windowSwitcher)) {
      return cached.topology;
    }
    final windowsById = <int, DenialWindow>{
      for (final window in windows) window.objectId: window,
    };
    final popupSurfaces = windows
        .where((window) => window.isPopupSurface)
        .toList(growable: false);
    final placements =
        placementMap.values
            .where((placement) => windowsById.containsKey(placement.objectId))
            .toList(growable: false)
          ..sort(
            (a, b) => DesktopWindowSwitcherLayout.compare(
              a,
              b,
              windowsById,
              windowSwitcher,
            ),
          );
    final topology = (
      windowsById: windowsById,
      popupSurfaces: popupSurfaces,
      placements: placements,
      topZ: placements
          .where((placement) => !placement.minimized)
          .fold<int>(0, (value, placement) => math.max(value, placement.z)),
    );
    _topologyCache = _DesktopSceneTopologyCache(
      windows: windows,
      placementMap: placementMap,
      windowSwitcher: windowSwitcher,
      topology: topology,
    );
    return topology;
  }

  void _updateWorkspaceOverviewMotion(
    DesktopWorkspaceState previous,
    DesktopWorkspaceState next,
  ) {
    final before = previous.overview;
    final after = next.overview;
    if (identical(before, after)) {
      return;
    }
    final reduceMotion = MediaQuery.disableAnimationsOf(context);
    final opened = after?.workspaces;
    if (opened != null && before?.workspaces == null) {
      final departing = _overviewDepartingFrames;
      _overviewDepartureTimer?.cancel();
      _overviewDepartingFrames = const <int, Rect>{};
      if (reduceMotion) {
        return;
      }
      final camera = next.activeWorkspaceFor(after!.monitorId);
      final entries = <int, Rect>{
        for (final entry in after.frames.entries)
          if (next.placements[entry.key] case final placement?)
            if (!placement.minimized &&
                !departing.containsKey(entry.key) &&
                !previous.isPlacementPresented(placement))
              entry.key: opened.cameraRect(entry.value, camera),
      };
      if (entries.isEmpty) {
        return;
      }
      _overviewEntryFrames = entries;
      // Mount at the camera position for one frame, then travel to the card.
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted && identical(_overviewEntryFrames, entries)) {
          setState(() => _overviewEntryFrames = const <int, Rect>{});
        }
      });
      return;
    }
    final closed = before?.workspaces;
    if (closed == null || after?.workspaces != null) {
      return;
    }
    _overviewEntryFrames = const <int, Rect>{};
    _overviewDepartureTimer?.cancel();
    if (reduceMotion) {
      _overviewDepartingFrames = const <int, Rect>{};
      return;
    }
    final camera = next.activeWorkspaceFor(before!.monitorId);
    _overviewDepartingFrames = <int, Rect>{
      for (final entry in before.frames.entries)
        if (next.placements[entry.key] case final placement?)
          if (!placement.minimized &&
              !next.isInOverview(entry.key) &&
              !next.isPlacementPresented(placement))
            entry.key: closed.cameraRect(entry.value, camera),
    };
    if (_overviewDepartingFrames.isEmpty) {
      return;
    }
    _overviewDepartureTimer = Timer(Motion.overviewClose, () {
      if (mounted) {
        setState(() => _overviewDepartingFrames = const <int, Rect>{});
      }
    });
  }

  @override
  void didUpdateWidget(covariant DesktopScene oldWidget) {
    super.didUpdateWidget(oldWidget);
    _updateWorkspaceOverviewMotion(oldWidget.desktop, widget.desktop);

    final activeObjectIds = <int>{
      for (final window in widget.windows) window.objectId,
    };
    _windowRevealRegistry.retainOnly(activeObjectIds);
    _windowFrameKeys.removeWhere(
      (objectId, _) => !activeObjectIds.contains(objectId),
    );
    for (final placement in widget.desktop.placements.values) {
      if (placement.dragging && activeObjectIds.contains(placement.objectId)) {
        _snapZoneAnchorObjectId = placement.objectId;
        break;
      }
    }
    if (_snapZoneAnchorObjectId != null &&
        !activeObjectIds.contains(_snapZoneAnchorObjectId)) {
      _snapZoneAnchorObjectId = null;
    }
    _minimizeLayerHandoff.retainOnly(activeObjectIds);
    final animateMinimize = !MediaQuery.disableAnimationsOf(context);
    for (final placement in widget.desktop.placements.values) {
      final previous = oldWidget.desktop.placements[placement.objectId];
      if (previous?.minimized == true && !placement.minimized) {
        _minimizeLayerHandoff.restore(
          placement.objectId,
          origin: animateMinimize && _restsOffscreen(oldWidget, placement)
              ? _minimizeTargetFrame(placement)
              : null,
        );
      } else if (previous?.minimized == false && placement.minimized) {
        _minimizeLayerHandoff.begin(
          placement.objectId,
          animate: animateMinimize,
          target: animateMinimize ? _minimizeTargetFrame(placement) : null,
        );
      } else if (!placement.minimized) {
        _minimizeLayerHandoff.cancel(placement.objectId);
      }
    }
    _minimizeLayerHandoff.reveal((objectId) => _shows(widget, objectId));
    final minimizedObjectIds = <int>{
      for (final placement in widget.desktop.placements.values)
        if (placement.minimized && activeObjectIds.contains(placement.objectId))
          placement.objectId,
    };
    _minimizedPlacementTransition.retainOnly(minimizedObjectIds);
    _minimizedPlacementExitFrames.removeWhere(
      (objectId, _) => !minimizedObjectIds.contains(objectId),
    );
    if (oldWidget.minimizedWindowPlacement != widget.minimizedWindowPlacement) {
      final settledObjectIds = minimizedObjectIds
          .where(
            (objectId) => !_minimizeLayerHandoff.keepsOnForeground(objectId),
          )
          .toSet();
      final toDesktop =
          widget.minimizedWindowPlacement == MinimizedWindowPlacement.desktop;
      if (toDesktop) {
        _minimizedPlacementExitFrames.clear();
        _minimizedPlacementTransition.begin(
          settledObjectIds,
          toDesktop: true,
          animate: animateMinimize,
        );
      } else if (animateMinimize) {
        final previousFrames =
            _homeLayoutCache?.layout.windowFrames ?? const <int, Rect>{};
        _minimizedPlacementExitFrames
          ..clear()
          ..addEntries(
            settledObjectIds
                .where(previousFrames.containsKey)
                .map(
                  (objectId) => MapEntry(objectId, previousFrames[objectId]!),
                ),
          );
        _minimizedPlacementTransition.begin(
          _minimizedPlacementExitFrames.keys,
          toDesktop: false,
          animate: true,
        );
      } else {
        _minimizedPlacementExitFrames.clear();
        _minimizedPlacementTransition.begin(
          const <int>[],
          toDesktop: false,
          animate: false,
        );
      }
    }
    for (final window in oldWidget.windows.where(
      (window) => window.isUserApp,
    )) {
      if (activeObjectIds.contains(window.objectId)) {
        continue;
      }
      final placement = oldWidget.desktop.placements[window.objectId];
      if (widget.closeEffect == DesktopWindowCloseEffect.none ||
          !window.isUserApp ||
          window.suppressAnimations ||
          placement == null ||
          placement.minimized) {
        widget.onCloseLeaseComplete(window.windowId);
        continue;
      }
      final frame = oldWidget.desktop.visualFrame(placement);
      if (frame.isEmpty) {
        widget.onCloseLeaseComplete(window.windowId);
        continue;
      }
      final closeId = _nextCloseId++;
      // A window closes on the outputs it was shown on.
      final outputClip = desktopOutputClip(
        activelyDragging: placement.dragging,
        outputRect: desktopOutputPixelGridForMonitor(
          oldWidget.displayLayout,
          placement.monitorId,
        )?.logicalRect,
        restsFree: desktopWindowRestsFree(
          windowLayout: ref.read(shellSettingsProvider).layout.windowLayout,
          placement: placement,
          transformed:
              oldWidget.desktop.isInOverview(window.objectId) ||
              DesktopWindowSwitcherLayout.contains(
                oldWidget.windowSwitcher,
                window.objectId,
              ),
          workspaceChanging:
              oldWidget.desktop.workspaceTransitions[placement.monitorId] !=
              null,
        ),
        columns: desktopColumnArea(
          layout: oldWidget.displayLayout,
          window: window,
          placement: placement,
          transformed:
              oldWidget.desktop.overviewActive ||
              DesktopWindowSwitcherLayout.contains(
                oldWidget.windowSwitcher,
                window.objectId,
              ),
        ),
      );
      final closesInOverview = oldWidget.desktop.isInOverview(window.objectId);
      _closingWindows[closeId] = ClosingDesktopWindow(
        id: closeId,
        window: window,
        frame: frame,
        framed:
            !(placement.fullscreen && !closesInOverview) &&
            placement.drawsServerFrame(transformed: true),
        frameMargins: placement.frameMargins,
        maximized: placement.maximized,
        effect: widget.closeEffect,
        outputClip: outputClip,
      );
    }
  }

  void _completeCloseAnimation(int closeId) {
    if (!mounted) {
      return;
    }
    final closing = _closingWindows[closeId];
    if (closing == null) {
      return;
    }
    setState(() => _closingWindows.remove(closeId));
    widget.onCloseLeaseComplete(closing.window.windowId);
  }

  DisplayLayout _cachedFallbackLayout(Size viewSize, double devicePixelRatio) {
    final cached = _fallbackDisplayLayout;
    if (cached != null &&
        _fallbackLayoutSize == viewSize &&
        _fallbackLayoutScale == devicePixelRatio) {
      return cached;
    }
    _fallbackLayoutSize = viewSize;
    _fallbackLayoutScale = devicePixelRatio;
    return _fallbackDisplayLayout = DisplayLayout.fallback(
      viewSize,
      devicePixelRatio,
    );
  }

  _DesktopSurfaceResolutionCache _cachedSurfaceResolution({
    required List<ShellSurface> surfaces,
    required DisplayLayout surfaceLayout,
    required DesktopWorkspaceState desktop,
    required Set<int> fullscreenMonitorIds,
    required bool desktopVisible,
    required bool wallpaperSelectorVisible,
    required bool locked,
    required ShellLayoutSettings layoutSettings,
    required double durationScale,
    required ShellSettings surfaceSettings,
  }) {
    final cached = _surfaceResolutionCache;
    final overview = desktop.overviewActive;
    final sameSurfaces =
        cached != null &&
        (identical(cached.surfaces, surfaces) ||
            listEquals(cached.surfaces, surfaces));
    final sameShared =
        cached != null &&
        identical(cached.surfaceLayout, surfaceLayout) &&
        cached.overview == overview &&
        cached.desktopVisible == desktopVisible &&
        cached.wallpaperSelectorVisible == wallpaperSelectorVisible &&
        cached.locked == locked &&
        cached.layoutSettings == layoutSettings &&
        cached.durationScale == durationScale;
    final outputs = surfaceLayout.outputs;
    if (cached != null &&
        sameSurfaces &&
        sameShared &&
        cached.environments.length == outputs.length) {
      var allOutputsMatch = true;
      for (var index = 0; index < outputs.length; index += 1) {
        final output = outputs[index];
        final env = cached.environments[index];
        if (env.workspaceId != desktop.activeWorkspaceFor(output.monitorId) ||
            env.fullscreen != fullscreenMonitorIds.contains(output.monitorId)) {
          allOutputsMatch = false;
          break;
        }
      }
      if (allOutputsMatch) {
        return cached;
      }
    }

    final inputOnlyOutputNames = List<String>.unmodifiable(<String>[
      for (final entry in outputs)
        if (entry.inputOnly) entry.name,
    ]);
    final mainMonitorId = surfaceLayout.mainOutput?.monitorId;
    final environments = <ShellSurfaceEnvironment>[];
    final environmentsByMonitor = <int, ShellSurfaceEnvironment>{};
    var allEnvironmentsIdentical =
        cached != null && cached.environments.length == outputs.length;
    for (var index = 0; index < outputs.length; index += 1) {
      final output = outputs[index];
      final workspaceId = desktop.activeWorkspaceFor(output.monitorId);
      final fullscreen = fullscreenMonitorIds.contains(output.monitorId);
      final previous = cached?.environmentsByMonitor[output.monitorId];
      final ShellSurfaceEnvironment resolved;
      if (sameShared &&
          previous != null &&
          previous.workspaceId == workspaceId &&
          previous.fullscreen == fullscreen) {
        resolved = previous;
      } else {
        // The shell's surfaces are laid out in its own units.
        final candidate = ShellSurfaceEnvironment.scaled(
          ShellSurfaceEnvironment(
            output: output,
            inputOnlyOutputNames: inputOnlyOutputNames,
            workArea: surfaceLayout.workAreaOf(output),
            isMainOutput: output.monitorId == mainMonitorId,
            defaultOutputSelected: surfaceLayout.hostsDefaultShellSurface(
              output,
            ),
            workspaceId: workspaceId,
            fullscreen: fullscreen,
            overview: overview,
            desktopVisible: desktopVisible,
            wallpaperSelectorVisible: wallpaperSelectorVisible,
            locked: locked,
            settings: surfaceSettings,
          ),
          surfaceLayout.shellScaleOf(output.monitorId),
        );
        resolved = previous != null && previous == candidate
            ? previous
            : candidate;
      }
      environments.add(resolved);
      environmentsByMonitor[output.monitorId] = resolved;
      if (cached != null &&
          allEnvironmentsIdentical &&
          !identical(resolved, cached.environments[index])) {
        allEnvironmentsIdentical = false;
      }
    }

    final List<ShellSurfaceEntry> entries;
    final List<Rect> occupiedBounds;
    if (cached != null && sameSurfaces && allEnvironmentsIdentical) {
      entries = cached.entries;
      occupiedBounds = cached.occupiedBounds;
    } else {
      entries = resolveShellSurfaces(surfaces, environments);
      occupiedBounds = List<Rect>.unmodifiable(<Rect>[
        for (final entry in entries)
          if (entry.placement.occupiesDesktop && entry.placement.visible)
            entry.environment.toScreen(entry.placement.bounds),
      ]);
    }
    return _surfaceResolutionCache = _DesktopSurfaceResolutionCache(
      surfaces: surfaces,
      surfaceLayout: surfaceLayout,
      overview: overview,
      desktopVisible: desktopVisible,
      wallpaperSelectorVisible: wallpaperSelectorVisible,
      locked: locked,
      layoutSettings: layoutSettings,
      durationScale: durationScale,
      environments: List<ShellSurfaceEnvironment>.unmodifiable(environments),
      environmentsByMonitor: environmentsByMonitor,
      entries: entries,
      occupiedBounds: occupiedBounds,
    );
  }

  _DesktopHomeSceneLayout _cachedDesktopHomeLayout({
    required Size viewSize,
    required DisplayLayout? displayLayout,
    required MinimizedWindowPlacement minimizedWindowPlacement,
    required Iterable<DesktopWindowPlacement> placements,
    required List<Rect> occupiedBounds,
  }) {
    final cached = _homeLayoutCache;
    if (cached != null &&
        cached.matches(
          viewSize: viewSize,
          displayLayout: displayLayout,
          minimizedWindowPlacement: minimizedWindowPlacement,
          placements: placements,
          occupiedBounds: occupiedBounds,
        )) {
      return cached.layout;
    }
    final layout = _layoutDesktopHome(
      viewSize: viewSize,
      displayLayout: displayLayout,
      minimizedWindowPlacement: minimizedWindowPlacement,
      placements: placements,
      occupiedBounds: occupiedBounds,
    );
    _homeLayoutCache = _DesktopHomeLayoutCache(
      viewSize: viewSize,
      displayLayout: displayLayout,
      minimizedWindowPlacement: minimizedWindowPlacement,
      placements: placements,
      occupiedBounds: occupiedBounds,
      layout: layout,
    );
    return layout;
  }

  @override
  void dispose() {
    _overviewDepartureTimer?.cancel();
    _minimizeLayerHandoff.dispose();
    _minimizedPlacementTransition.dispose();
    _minimizedPlacementExitFrames.clear();
    for (final closing in _closingWindows.values) {
      widget.onCloseLeaseComplete(closing.window.windowId);
    }
    _closingWindows.clear();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final viewSize = widget.viewSize;
    final windows = widget.windows;
    final layerSurfaces = widget.layerSurfaces;
    final heldLayers = _cachedHeldLayers(layerSurfaces);
    final desktop = widget.desktop;
    final windowSwitcher = widget.windowSwitcher;
    final displayLayout = widget.displayLayout;
    final minimizedWindowPlacement = widget.minimizedWindowPlacement;
    final showFrameTimingOverlay = widget.showFrameTimingOverlay;
    final wallpaperSelectorVisible = widget.wallpaperSelectorVisible;
    final shellOutputRect = widget.shellOutputRect;
    final mainOutputRect = widget.mainOutputRect;
    final applicationSearchFocusNode = widget.applicationSearchFocusNode;
    final onOpenLauncher = widget.onOpenLauncher;
    final onDismissPanel = widget.onDismissPanel;
    final onOpenDashboard = widget.onOpenDashboard;
    final onOpenSettings = widget.onOpenSettings;
    final onOpenPowerSettings = widget.onOpenPowerSettings;
    final onCloseWallpaperSelector = widget.onCloseWallpaperSelector;
    final onCancelPanelClose = widget.onCancelPanelClose;
    final onSchedulePanelClose = widget.onSchedulePanelClose;
    final onCloseWindow = widget.onCloseWindow;
    final onLaunchApp = widget.onLaunchApp;
    final onLaunchLocalApp = widget.onLaunchLocalApp;
    final onActivateWindow = widget.onActivateWindow;
    final onOverviewBarrierTap = widget.onOverviewBarrierTap;
    final onBeginOverviewDrag = widget.onBeginOverviewDrag;
    final onUpdateOverviewDrag = widget.onUpdateOverviewDrag;
    final onEndOverviewDrag = widget.onEndOverviewDrag;
    final onCancelOverviewDrag = widget.onCancelOverviewDrag;
    final topology = _cachedTopology(
      windows: windows,
      placementMap: desktop.placements,
      windowSwitcher: windowSwitcher,
    );
    final windowsById = topology.windowsById;
    final desktopVisible = ref.watch(desktopVisibleProvider);
    // The frame decides how windows are framed and laid out on the desktop.
    ref.watch(desktopWindowFrameProvider);
    final popupSurfaces = topology.popupSurfaces;
    final placements = topology.placements
        .where(
          (placement) =>
              placement.minimized ||
              desktop.isPlacementPresented(placement) ||
              _overviewDepartingFrames.containsKey(placement.objectId),
        )
        .toList(growable: false);
    final topZ = placements
        .where(
          (placement) =>
              !placement.minimized &&
              desktop.isPlacementOnActiveWorkspace(placement),
        )
        .fold<int>(0, (value, placement) => math.max(value, placement.z));
    if (desktopWindowsOnly) {
      return buildDesktopWindowsOnlyScene(
        context: context,
        viewSize: viewSize,
        displayLayout: displayLayout,
        layerSurfaces: layerSurfaces,
        heldLayers: heldLayers,
        desktop: desktop,
        desktopVisible: desktopVisible,
        minimizedWindowPlacement: minimizedWindowPlacement,
        switcher: windowSwitcher,
        minimizeLayerHandoff: _minimizeLayerHandoff,
        minimizedPlacementTransition: _minimizedPlacementTransition,
        minimizedPlacementExitFrames: _minimizedPlacementExitFrames,
        windowRevealRegistry: _windowRevealRegistry,
        windowFrameKeys: _windowFrameKeys,
        snapZoneOverlay: Positioned.fill(
          key: _snapZoneOverlayKey,
          child: const DesktopSnapZoneOverlay(),
        ),
        snapZoneAnchorObjectId: _snapZoneAnchorObjectId,
        onActivateWindow: onActivateWindow,
        onCloseWindow: onCloseWindow,
        onBeginOverviewDrag: onBeginOverviewDrag,
        onUpdateOverviewDrag: onUpdateOverviewDrag,
        onEndOverviewDrag: onEndOverviewDrag,
        onCancelOverviewDrag: onCancelOverviewDrag,
        placements: placements,
        windowsById: windowsById,
        popupSurfaces: popupSurfaces,
        topZ: topZ,
      );
    }
    final devicePixelRatio = MediaQuery.devicePixelRatioOf(context);
    final surfaceLayout =
        displayLayout ?? _cachedFallbackLayout(viewSize, devicePixelRatio);
    final watchedSurfaceSettings = ref.watch(
      shellSettingsProvider.select(
        (settings) => (
          layout: settings.layout,
          durationScale: settings.animations.durationScale,
        ),
      ),
    );
    final surfaceSettings = ref.read(shellSettingsProvider);
    final locked = ref.watch(
      referenceShellProvider.select((state) => state.lockLayerVisible),
    );
    final fullscreenMonitorIds = <int>{
      for (final placement in placements)
        if (placement.fullscreen &&
            !placement.minimized &&
            desktop.isPlacementOnActiveWorkspace(placement))
          placement.monitorId,
    };
    final surfaceResolution = _cachedSurfaceResolution(
      surfaces: ref.watch(desktopSurfacesProvider),
      surfaceLayout: surfaceLayout,
      desktop: desktop,
      fullscreenMonitorIds: fullscreenMonitorIds,
      desktopVisible: desktopVisible,
      wallpaperSelectorVisible: wallpaperSelectorVisible,
      locked: locked,
      layoutSettings: watchedSurfaceSettings.layout,
      durationScale: watchedSurfaceSettings.durationScale,
      surfaceSettings: surfaceSettings,
    );
    final surfaceEntries = surfaceResolution.entries;
    final nextSurfaceServices = DesktopShellServices(
      ref: ref,
      onOpenPowerSettings: onOpenPowerSettings,
      onToggleLauncher: widget.onToggleLauncher,
      onOpenDashboard: onOpenDashboard,
      onToggleDashboard: widget.onToggleDashboard,
    );
    // Overview toggles and other scene changes rebuild every surface. Keeping
    // an equal adapter's identity stops ShellServicesScope from notifying and
    // lets a surface hand back its unchanged widget, so Flutter skips it.
    final surfaceServices = _surfaceServices == nextSurfaceServices
        ? _surfaceServices!
        : _surfaceServices = nextSurfaceServices;
    if (!identical(_surfacePlanesEntries, surfaceEntries) ||
        !identical(_surfacePlanesServices, surfaceServices)) {
      _surfacePlanesEntries = surfaceEntries;
      _surfacePlanesServices = surfaceServices;
      _surfacePlanes = <ShellSurfaceLayer, Widget>{
        for (final layer in ShellSurfaceLayer.values)
          layer: ShellSurfacePlane(
            key: ValueKey(layer),
            entries: surfaceEntries,
            layer: layer,
            services: surfaceServices,
          ),
      };
    }
    Widget surfacePlane(ShellSurfaceLayer layer) => _surfacePlanes[layer]!;
    final homeLayout = _cachedDesktopHomeLayout(
      viewSize: viewSize,
      displayLayout: displayLayout,
      minimizedWindowPlacement: minimizedWindowPlacement,
      placements: placements,
      occupiedBounds: surfaceResolution.occupiedBounds,
    );
    final canvas = Offset.zero & viewSize;
    final requestedDisplayRect = mainOutputRect?.intersect(canvas);
    final mainDisplayRect =
        requestedDisplayRect == null || requestedDisplayRect.isEmpty
        ? canvas
        : requestedDisplayRect;
    final reduceMotion = MediaQuery.disableAnimationsOf(context);
    final selectorMotionDuration = reduceMotion
        ? Duration.zero
        : Motion.wallpaperSelector;
    final switcherStageBounds = windowSwitcher == null
        ? Rect.zero
        : desktopWindowSwitcherStageBounds(
            viewSize: viewSize,
            displayLayout: displayLayout,
            desktop: desktop,
            switcher: windowSwitcher,
          );

    Widget popupSurface(DenialWindow popup, Rect geometry) {
      return RetainedAnimatedPositioned(
        key: ValueKey<String>('desktop-popup-surface-${popup.objectId}'),
        duration: reduceMotion ? Duration.zero : Motion.inputMethodPopup,
        curve: Motion.standard,
        rect: geometry,
        child: DesktopVisibilityTransition(
          child: IgnorePointer(
            child: WindowSurfaceTree(
              window: popup,
              includePopups: true,
              presentationScale: desktopOutputPixelGridForMonitor(
                displayLayout,
                popup.monitorId,
              )?.scale,
              pixelGridOrigin:
                  desktopOutputPixelGridForMonitor(
                    displayLayout,
                    popup.monitorId,
                  )?.logicalRect.topLeft ??
                  Offset.zero,
            ),
          ),
        ),
      );
    }

    final planes = Stack(
      fit: StackFit.expand,
      children: [
        ShellWallpaper(
          coveredOutputs: _cachedCoveredOutputs(layerSurfaces, displayLayout),
        ),
        // A held layer is drawn in its window's slot instead.
        for (final surface in layerSurfaces)
          if (!surface.isHeld &&
              (surface.contentKind ==
                      DenialWindowContentKind.layerShellBackground ||
                  surface.contentKind ==
                      DenialWindowContentKind.layerShellBottom))
            DesktopLayerShellSurface(
              key: ValueKey<String>('layer-shell-${surface.surfaceId}'),
              surface: surface,
              displayLayout: displayLayout,
            ),
        Positioned.fill(
          child: Stack(
            fit: StackFit.expand,
            children: [
              surfacePlane(ShellSurfaceLayer.desktop),
              Positioned.fill(
                child: IgnorePointer(
                  ignoring: wallpaperSelectorVisible,
                  child: AnimatedOpacity(
                    opacity: wallpaperSelectorVisible ? 0 : 1,
                    duration: selectorMotionDuration,
                    curve: Motion.md3EmphasizedAccelerate,
                    child: Stack(
                      fit: StackFit.expand,
                      children: buildDesktopWindowLayers(
                        desktopVisible: desktopVisible,
                        placements: placements,
                        windowsById: windowsById,
                        desktop: desktop,
                        desktopPlane: true,
                        minimizeLayerHandoff: _minimizeLayerHandoff,
                        minimizedPlacementTransition:
                            _minimizedPlacementTransition,
                        minimizedPlacementExitFrames:
                            _minimizedPlacementExitFrames,
                        minimizeOffscreenBounds: canvas,
                        minimizedWindowPlacement: minimizedWindowPlacement,
                        desktopWidgetFrames: homeLayout.windowFrames,
                        switcher: windowSwitcher,
                        switcherStageBounds: switcherStageBounds,
                        topZ: topZ,
                        reduceMotion: reduceMotion,
                        displayLayout: displayLayout,
                        devicePixelRatio: devicePixelRatio,
                        windowRevealRegistry: _windowRevealRegistry,
                        windowFrameKeys: _windowFrameKeys,
                        onActivateWindow: onActivateWindow,
                        onCloseWindow: onCloseWindow,
                        onBeginOverviewDrag: onBeginOverviewDrag,
                        onUpdateOverviewDrag: onUpdateOverviewDrag,
                        onEndOverviewDrag: onEndOverviewDrag,
                        onCancelOverviewDrag: onCancelOverviewDrag,
                        overviewEntryFrames: _overviewEntryFrames,
                        overviewDepartingFrames: _overviewDepartingFrames,
                        heldLayers: heldLayers,
                      ),
                    ),
                  ),
                ),
              ),
              DesktopOverviewInputLayer(
                // Minimized windows move between the sibling scene planes.
                // Preserve the bar's state when that changes this index.
                key: const ValueKey<String>('desktop-overview-input-layer'),
                active: desktop.overviewActive,
                onBarrierTap: onOverviewBarrierTap,
                decoration: DesktopWorkspaceOverviewDeck(
                  desktop: desktop,
                  onSelectWorkspace: widget.onSelectOverviewWorkspace,
                ),
                foregroundControls: <Widget>[
                  surfacePlane(ShellSurfaceLayer.desktopControls),
                ],
              ),
              // Above the bars and below the windows, which cover it.
              _ShellOutputScale(
                key: const ValueKey<String>('desktop-panel-edge-triggers'),
                viewSize: viewSize,
                displayLayout: displayLayout,
                outputRect: shellOutputRect,
                builder: (viewSize, shellOutputRect, _) =>
                    DesktopPanelEdgeTriggers(
                      overWindows: false,
                      pointer: _panelEdgePointer,
                      viewSize: viewSize,
                      shellOutputRect: shellOutputRect,
                      shellMonitorId: displayLayout?.systemBarOutput?.monitorId,
                      onOpenLauncher: onOpenLauncher,
                      onOpenDashboard: onOpenDashboard,
                      onSchedulePanelClose: onSchedulePanelClose,
                    ),
              ),
              if (windowSwitcher != null)
                DesktopWindowSwitcherBackdrop(
                  switcher: windowSwitcher,
                  bounds: switcherStageBounds,
                ),
              Positioned.fill(
                child: IgnorePointer(
                  ignoring: wallpaperSelectorVisible,
                  child: AnimatedOpacity(
                    opacity: wallpaperSelectorVisible ? 0 : 1,
                    duration: selectorMotionDuration,
                    curve: Motion.md3EmphasizedAccelerate,
                    child: Stack(
                      fit: StackFit.expand,
                      children: buildDesktopWindowLayers(
                        desktopVisible: desktopVisible,
                        placements: placements,
                        windowsById: windowsById,
                        desktop: desktop,
                        desktopPlane: false,
                        minimizeLayerHandoff: _minimizeLayerHandoff,
                        minimizedPlacementTransition:
                            _minimizedPlacementTransition,
                        minimizedPlacementExitFrames:
                            _minimizedPlacementExitFrames,
                        minimizeOffscreenBounds: canvas,
                        minimizedWindowPlacement: minimizedWindowPlacement,
                        desktopWidgetFrames: homeLayout.windowFrames,
                        switcher: windowSwitcher,
                        switcherStageBounds: switcherStageBounds,
                        topZ: topZ,
                        reduceMotion: reduceMotion,
                        displayLayout: displayLayout,
                        devicePixelRatio: devicePixelRatio,
                        windowRevealRegistry: _windowRevealRegistry,
                        windowFrameKeys: _windowFrameKeys,
                        onActivateWindow: onActivateWindow,
                        onCloseWindow: onCloseWindow,
                        onBeginOverviewDrag: onBeginOverviewDrag,
                        onUpdateOverviewDrag: onUpdateOverviewDrag,
                        onEndOverviewDrag: onEndOverviewDrag,
                        onCancelOverviewDrag: onCancelOverviewDrag,
                        overviewEntryFrames: _overviewEntryFrames,
                        overviewDepartingFrames: _overviewDepartingFrames,
                        heldLayers: heldLayers,
                        snapZoneOverlay: Positioned.fill(
                          key: _snapZoneOverlayKey,
                          child: const DesktopSnapZoneOverlay(),
                        ),
                        snapZoneAnchorObjectId: _snapZoneAnchorObjectId,
                      ),
                    ),
                  ),
                ),
              ),
              for (final closing in _closingWindows.values)
                Positioned.fromRect(
                  key: ValueKey<String>('desktop-closing-window-${closing.id}'),
                  rect: closing.frame,
                  child: DesktopVisibilityTransition(
                    separateSurfaceOpacity: true,
                    child: DesktopClosingWindowFrame(
                      closing: closing,
                      onCompleted: () => _completeCloseAnimation(closing.id),
                    ),
                  ),
                ),
              if (windowSwitcher != null)
                DesktopWindowSwitcherLayer(
                  key: ValueKey<String>(
                    'desktop-window-switcher-${windowSwitcher.sessionId}',
                  ),
                  switcher: windowSwitcher,
                  selectedWindow: windowsById[windowSwitcher.selectedObjectId],
                  stageBounds: switcherStageBounds,
                ),
              const Positioned.fill(child: SystemTrayMenuDismissLayer()),
              _ShellOutputScale(
                viewSize: viewSize,
                displayLayout: displayLayout,
                outputRect: shellOutputRect,
                builder: (viewSize, shellOutputRect, otherOutputs) =>
                    DesktopPanelOverlay(
                      viewSize: viewSize,
                      shellOutputRect: shellOutputRect,
                      shellMonitorId: displayLayout?.systemBarOutput?.monitorId,
                      otherOutputs: otherOutputs,
                      edgePointer: _panelEdgePointer,
                      panelTravel: widget.panelTravel,
                      applicationSearchFocusNode: applicationSearchFocusNode,
                      onOpenLauncher: onOpenLauncher,
                      onDismissPanel: onDismissPanel,
                      onOpenDashboard: onOpenDashboard,
                      onOpenSettings: onOpenSettings,
                      onCancelPanelClose: onCancelPanelClose,
                      onSchedulePanelClose: onSchedulePanelClose,
                      onPanelOpened: widget.onPanelOpened,
                      onLaunchApp: onLaunchApp,
                      onLaunchLocalApp: onLaunchLocalApp,
                      onLaunchAppAction: widget.onLaunchAppAction,
                      onOpenAppInfo: widget.onOpenAppInfo,
                    ),
              ),
              // Input method popups come after the top and overlay layers.
              for (final popup in popupSurfaces)
                if (!popup.isInputMethodPopup)
                  if (popup.geometry case final geometry?)
                    popupSurface(popup, geometry),
              if (showFrameTimingOverlay)
                const Positioned(
                  top: 12,
                  right: 12,
                  child: ShellFrameTimeOverlay(),
                ),
            ],
          ),
        ),
        surfacePlane(ShellSurfaceLayer.aboveWindows),
        for (final surface in layerSurfaces)
          if (!surface.isHeld &&
              (surface.contentKind == DenialWindowContentKind.layerShellTop ||
                  surface.contentKind ==
                      DenialWindowContentKind.layerShellOverlay))
            DesktopLayerShellSurface(
              key: ValueKey<String>('layer-shell-${surface.surfaceId}'),
              surface: surface,
              displayLayout: displayLayout,
            ),
        // A candidate list serves the focused editor, which may sit in a
        // top or overlay layer surface such as a launcher.
        for (final popup in popupSurfaces)
          if (popup.isInputMethodPopup)
            if (popup.geometry case final geometry?)
              popupSurface(popup, geometry),
        const ClipboardTrayLayer(),
        Positioned.fill(
          child: ShellInputRegion(
            debugLabel: 'Wallpaper selector',
            active: wallpaperSelectorVisible,
            pointerPolicy: ShellPointerPolicy.fullScene,
            keyboardPolicy: ShellKeyboardPolicy.capture,
            compositorPolicy: ShellCompositorPolicy.exclusive,
            child: WallpaperSelectorOverlay(
              visible: wallpaperSelectorVisible,
              displayRect: mainDisplayRect,
              onDismiss: onCloseWallpaperSelector,
            ),
          ),
        ),
        Positioned.fill(child: ColorTuningLayer(displayRect: mainDisplayRect)),
      ],
    );
    // A plugin's window frame reads the services as a surface does.
    return ShellServicesScope(services: surfaceServices, child: planes);
  }
}

/// Builds a layer that spans the scene in the shell's own units on the output
/// [outputRect], where its scale is not 1: the layer is laid out over that
/// output alone, [scale] times smaller, and drawn that many times as large.
/// Elsewhere it spans the whole scene as it is.
class _ShellOutputScale extends StatelessWidget {
  const _ShellOutputScale({
    super.key,
    required this.viewSize,
    required this.displayLayout,
    required this.outputRect,
    required this.builder,
  });

  final Size viewSize;
  final DisplayLayout? displayLayout;
  final Rect? outputRect;

  /// The layer, given the size of the scene, the output's rectangle in it and
  /// those of the other outputs the pointer can cross to.
  final Widget Function(
    Size viewSize,
    Rect? outputRect,
    List<Rect> otherOutputs,
  )
  builder;

  @override
  Widget build(BuildContext context) {
    final outputRect = this.outputRect;
    final layout = displayLayout;
    var scale = 1.0;
    if (outputRect != null && layout != null) {
      for (final output in layout.outputs) {
        if (output.logicalRect == outputRect) {
          scale = layout.shellScaleOf(output.monitorId);
          break;
        }
      }
    }
    final otherOutputs = <Rect>[
      for (final output in layout?.outputs ?? const <DisplayOutput>[])
        if (output.logicalRect != outputRect && !output.inputOnly)
          output.logicalRect,
    ];
    if (scale == 1.0 || outputRect == null) {
      return builder(viewSize, outputRect, otherOutputs);
    }
    final size = outputRect.size / scale;
    return Positioned.fromRect(
      rect: outputRect,
      child: ShellScaleViewport(
        scale: scale,
        child: Stack(
          fit: StackFit.expand,
          children: [
            builder(size, Offset.zero & size, [
              for (final other in otherOutputs)
                (other.topLeft - outputRect.topLeft) / scale &
                    other.size / scale,
            ]),
          ],
        ),
      ),
    );
  }
}

Rect _unoccupiedDesktopArea(Rect bounds, List<Rect> occupied) {
  var free = <Rect>[bounds];
  for (final obstruction in occupied) {
    final next = <Rect>[];
    for (final area in free) {
      final overlap = area.intersect(obstruction.inflate(14));
      if (overlap.isEmpty) {
        next.add(area);
        continue;
      }
      next.addAll(
        [
          Rect.fromLTRB(area.left, area.top, area.right, overlap.top),
          Rect.fromLTRB(area.left, overlap.bottom, area.right, area.bottom),
          Rect.fromLTRB(area.left, area.top, overlap.left, area.bottom),
          Rect.fromLTRB(overlap.right, area.top, area.right, area.bottom),
        ].where((rect) => !rect.isEmpty),
      );
    }
    free = next;
  }
  if (free.isEmpty) return Rect.zero;
  return free.reduce(
    (a, b) => a.width * a.height >= b.width * b.height ? a : b,
  );
}
