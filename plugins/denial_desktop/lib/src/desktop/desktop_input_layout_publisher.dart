import 'package:denial_desktop/src/state/reference_shell_controller.dart';

import 'dart:math' as math;

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/input.dart';
import 'package:denial_flutter_sdk/models.dart';

import '../features/default_shell/panel_composition.dart';
import '../state/desktop_window_switcher.dart';
import '../state/desktop_visibility.dart';
import '../state/input_deck.dart';
import '../state/osk_shape.dart';
import '../state/reference_shell_metrics.dart';

import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/settings.dart';

import 'desk_keyboard_swipe.dart';
import 'desktop_workspace.dart';
import 'desktop_held_layers.dart';
import 'desktop_input_surface_index.dart';
import '../state/phone_desk.dart';
import '../state/phone_desk_input.dart';

class DesktopInputLayoutPublisher extends ConsumerStatefulWidget {
  const DesktopInputLayoutPublisher({
    required this.child,
    this.softwareKeyboardEnabled = false,
    super.key,
  });

  final Widget child;
  final bool softwareKeyboardEnabled;

  @override
  ConsumerState<DesktopInputLayoutPublisher> createState() =>
      _DesktopInputLayoutPublisherState();
}

class _DesktopInputLayoutPublisherState
    extends ConsumerState<DesktopInputLayoutPublisher> {
  final DesktopWindowConfigureTracker _configureTracker =
      DesktopWindowConfigureTracker();
  bool _scheduled = false;
  int _epoch = 0;
  InputLayoutSnapshot? _lastSnapshot;
  _DesktopInputLayoutSource? _lastSource;
  DesktopInputSurfaceIndex? _surfaceIndex;
  Map<int, DenialWindow>? _configuredAppWindows;
  List<DenialWindow>? _lastSyncedWindows;
  Size? _lastSyncedViewSize;
  double? _lastSyncedDevicePixelRatio;
  DesktopWindowLayout? _lastSyncedWindowLayout;
  int _lastSyncedWorkspaceRevision = -1;

  @override
  Widget build(BuildContext context) {
    ref.watch(
      referenceShellProvider.select(
        (state) => (
          state.desk.windows,
          state.desk.layerSurfaces,
          state.windowSnapshotSequence,
          state.edgePanelVisible,
          state.edgePanelEngaged,
          state.edgePanelDragActive,
          state.oskShortcuts,
          state.launchTransitionActive,
        ),
      ),
    );
    ref.watch(
      desktopWorkspaceProvider.select((state) => state.inputLayoutRevision),
    );
    ref.watch(desktopWindowSwitcherProvider);
    ref.watch(desktopVisibleProvider);
    ref.watch(inputDeckProvider.select((deck) => deck.activeOutput != null));
    ref.watch(
      shellSettingsProvider.select(
        (settings) => (
          settings.layout.workspacesEnabled,
          settings.layout.workspaceCount,
          settings.layout.windowLayout,
        ),
      ),
    );
    ref.watch(
      shellSettingsProvider.select(
        (settings) => (
          settings.overlays.launcher,
          settings.overlays.dashboard,
          settings.overlays.openOverFullscreen,
        ),
      ),
    );
    ref.watch(oskShapeProvider);
    ref.watch(deskKeyboardSwipeProvider);
    ref.watch(desktopLauncherProvider);
    ref.watch(desktopWindowFrameProvider);
    ref.watch(deskDisplayLayoutProvider);
    ref.watch(phoneDeskProvider);
    ref.watch(shellInteractionRegistryProvider);
    _schedulePublish(
      MediaQuery.sizeOf(context),
      MediaQuery.devicePixelRatioOf(context),
    );
    return widget.child;
  }

  void _schedulePublish(Size viewSize, double devicePixelRatio) {
    if (_scheduled) {
      return;
    }
    _scheduled = true;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      _scheduled = false;
      if (!mounted) {
        return;
      }

      final shell = ref.read(referenceShellProvider);
      final windows = shell.desk.windows;
      final settings = ref.read(shellSettingsProvider).layout;
      final displayLayout = ref.read(deskDisplayLayoutProvider);
      ref
          .read(desktopWorkspaceProvider.notifier)
          .syncWorkspaceConfiguration(
            enabled: settings.workspacesEnabled,
            count: settings.workspaceCount,
            authoritativeActiveWorkspaces: <int, int>{
              for (final output
                  in displayLayout?.outputs ?? const <DisplayOutput>[])
                output.monitorId: output.activeWorkspace,
            },
            monitorIds:
                displayLayout?.outputs.map((output) => output.monitorId) ??
                windows
                    .where((window) => window.monitorId >= 0)
                    .map((window) => window.monitorId),
          );
      final desktopBeforeSync = ref.read(desktopWorkspaceProvider);
      final needsWindowSync =
          _lastSyncedWindows == null ||
          desktopBeforeSync.inputLayoutRevision !=
              _lastSyncedWorkspaceRevision ||
          _lastSyncedViewSize != viewSize ||
          _lastSyncedDevicePixelRatio != devicePixelRatio ||
          _lastSyncedWindowLayout != settings.windowLayout ||
          !_windowListsHaveSameRouting(_lastSyncedWindows!, windows);
      if (needsWindowSync) {
        ref
            .read(desktopWorkspaceProvider.notifier)
            .syncWindows(
              windows,
              viewSize,
              devicePixelRatio,
              snapshotSequence: shell.windowSnapshotSequence,
              windowLayout: settings.windowLayout,
            );
        _lastSyncedWindows = windows;
        _lastSyncedViewSize = viewSize;
        _lastSyncedDevicePixelRatio = devicePixelRatio;
        _lastSyncedWindowLayout = settings.windowLayout;
        _lastSyncedWorkspaceRevision = ref
            .read(desktopWorkspaceProvider)
            .inputLayoutRevision;
      } else {
        _lastSyncedWindows = windows;
      }
      final deckActive =
          !shell.locked && ref.read(inputDeckProvider).activeOutput != null;
      final desktop = ref.read(desktopWorkspaceProvider);
      final overlays = ref.read(shellSettingsProvider).overlays;
      final panelOutput = displayLayout?.systemBarOutput;
      // Same rule as the hover strips in DesktopPanelOverlay.
      final edgesResting =
          desktop.overviewActive ||
          (!overlays.openOverFullscreen &&
              desktop.showsFullscreenOn(panelOutput?.monitorId));
      final panelSwipes = edgesResting
          ? (launcher: null, dashboard: null)
          : DesktopMetrics.panelSwipes(
              viewSize,
              outputRect: panelOutput?.logicalRect,
              overlays: overlays,
              hasLauncher: ref.read(desktopLauncherProvider) != null,
            );
      final source = _DesktopInputLayoutSource(
        desktopVisible: ref.read(desktopVisibleProvider),
        viewSize: viewSize,
        devicePixelRatio: devicePixelRatio,
        windows: shell.desk.windows,
        windowsById: shell.desk.openAppWindowsByObjectId,
        popupSurfaces: shell.desk.positionedPopupSurfaces,
        layerSurfaces: shell.desk.layerSurfaces,
        desktop: desktop,
        switcher: ref.read(desktopWindowSwitcherProvider),
        interactions: ref.read(shellInteractionRegistryProvider),
        displayLayout: displayLayout,
        phoneRect: ref.read(phoneDeskProvider)?.phoneRect,
        windowLayout: settings.windowLayout,
        softwareKeyboard: (
          enabled:
              widget.softwareKeyboardEnabled &&
              !shell.launchTransitionActive &&
              !deckActive,
          visible: !deckActive && shell.edgePanelVisible,
          progress: deckActive
              ? 0.0
              : ref.read(referenceShellProvider.notifier).edgePanelProgress,
          shortcuts: shell.oskShortcuts,
          shape: ref.read(oskShapeProvider),
          bar: ref.read(deskKeyboardSwipeProvider).bar,
        ),
        panelSwipes: panelSwipes,
      );
      if (_lastSource?.hasSameInputsAs(source) ?? false) {
        _lastSource = source;
        return;
      }
      if (_publish(source)) {
        _lastSource = source;
      }
    });
  }

  bool _publish(_DesktopInputLayoutSource source) {
    final viewSize = source.viewSize;
    if (viewSize.width <= 0.0 || viewSize.height <= 0.0) {
      return false;
    }
    if (!identical(_surfaceIndex?.source, source.layerSurfaces)) {
      _surfaceIndex = DesktopInputSurfaceIndex(source.layerSurfaces);
    }
    final layerSurfaces = _surfaceIndex!.positioned;
    final backgroundLayerSurfaces = _surfaceIndex!.background;
    final foregroundLayerSurfaces = _surfaceIndex!.foreground;
    final heldLayerSurfaces = _surfaceIndex!.held;
    final desktop = source.desktop;
    final interactions = source.interactions;
    final softwareKeyboardRegions = source.softwareKeyboard.enabled
        ? ReferenceShellMetrics.softwareKeyboardRegions(
            viewSize,
            progress: source.softwareKeyboard.progress,
            scrollStripVisible: source.softwareKeyboard.visible,
            shortcuts: source.softwareKeyboard.shortcuts,
            shape: source.softwareKeyboard.shape,
            bar: source.softwareKeyboard.bar,
          )
        : const <Rect>[];

    final windowsById = source.windowsById;
    final popupSurfaces = source.desktopVisible
        ? const <DenialWindow>[]
        : source.popupSurfaces;
    final switcher = source.switcher;
    final samplesSwitcher =
        interactions.capturesFullScene && (switcher?.isSelecting ?? false);
    final placements =
        desktop.placements.values
            .where(
              (placement) =>
                  !source.desktopVisible &&
                  (!placement.minimized ||
                      desktop.isInOverview(placement.objectId) ||
                      (samplesSwitcher &&
                          switcher!.contains(placement.objectId))) &&
                  (desktop.isPlacementOnActiveWorkspace(placement) ||
                      desktop.isInOverview(placement.objectId)) &&
                  windowsById.containsKey(placement.objectId),
            )
            .toList(growable: false)
          ..sort((a, b) => compareDesktopWindowStack(a, b, windowsById));

    final canvas = Offset.zero & viewSize;
    final outputRects = <int, Rect>{
      for (final output
          in source.displayLayout?.outputs ?? const <DisplayOutput>[])
        output.monitorId: output.logicalRect,
    };
    // A column's menus can cover the bar that the column itself ends at.
    Rect? outputClipFor(
      DesktopWindowPlacement placement, {
      bool popups = false,
    }) {
      // As the window's frame clips what it draws: a window that shows on
      // two outputs takes presses on both.
      return desktopOutputClip(
        activelyDragging: placement.dragging,
        outputRect: outputRects[placement.monitorId],
        restsFree: desktopWindowRestsFree(
          windowLayout: source.windowLayout,
          placement: placement,
          transformed: false,
          workspaceChanging:
              desktop.workspaceTransitions[placement.monitorId] != null,
        ),
        columns: popups
            ? null
            : desktopColumnArea(
                layout: source.displayLayout,
                window: windowsById[placement.objectId]!,
                placement: placement,
                transformed: false,
              ),
      );
    }

    // Beside the phone, the mobile shell routes the phone's panel.
    final phoneRect = source.phoneRect;
    var shellRegions = phoneRect == null
        ? <Rect>[canvas]
        : _subtractFromAll(<Rect>[canvas], phoneRect);
    void subtractSurfaceTree(DenialWindow surface) {
      final geometry = surface.geometry!;
      shellRegions = _subtractFromAll(shellRegions, geometry);
      for (final popup in surface.popupRoots) {
        final popupRect = surface.mapSurfaceRect(popup, geometry);
        if (!popupRect.isEmpty) {
          shellRegions = _subtractFromAll(shellRegions, popupRect);
        }
      }
    }

    // What a plugin's window frames take, window by window from the bottom:
    // each window above takes its own content, popups and pets back.
    var frameRegions = <Rect>[];
    void subtractAbove(Rect rect) {
      shellRegions = _subtractFromAll(shellRegions, rect);
      if (frameRegions.isNotEmpty) {
        frameRegions = _subtractFromAll(frameRegions, rect);
      }
    }

    // Hover panels must not take pointer ownership of the whole scene. Changing
    // ownership while leaving a hot edge can synthesize another edge enter and
    // make the launcher repeatedly open and close over client windows.
    void addChildRegion(Rect region) {
      final clipped = region.intersect(canvas);
      if (clipped.isEmpty) {
        return;
      }
      if (phoneRect == null) {
        shellRegions.add(clipped);
      } else {
        shellRegions.addAll(_subtractFromAll(<Rect>[clipped], phoneRect));
      }
    }

    if (!interactions.capturesFullScene) {
      for (final surface in backgroundLayerSurfaces) {
        subtractSurfaceTree(surface);
      }
      // Bars and the desktop are drawn above background layers and below
      // every window and popup: what covers them takes their presses.
      interactions.childRegionsBelowWindows.forEach(addChildRegion);
      for (final popup in popupSurfaces) {
        shellRegions = _subtractFromAll(shellRegions, popup.geometry!);
      }
      for (final placement in placements) {
        final visualContentRect = placement.contentRect;
        final outputClip = outputClipFor(placement);
        final visibleContentRect = outputClip == null
            ? visualContentRect
            : visualContentRect.intersect(outputClip);
        if (!visibleContentRect.isEmpty) {
          subtractAbove(visibleContentRect);
        }
        if (DesktopMetrics.customWindowFrame &&
            placement.drawsLiveServerFrame) {
          // The frame takes presses on its reach too, outside the window.
          final reached = placement.frameReach.inflateRect(placement.frame);
          final visibleFrame = outputClip == null
              ? reached
              : reached.intersect(outputClip);
          final clipped = visibleFrame.intersect(canvas);
          if (!clipped.isEmpty) {
            frameRegions.addAll(
              _subtractFromAll(<Rect>[clipped], visualContentRect),
            );
          }
        }
        final window = windowsById[placement.objectId]!;
        final popupClip = outputClipFor(placement, popups: true);
        for (final popup in window.popupRoots) {
          final popupRect = window.mapSurfaceRect(popup, visualContentRect);
          final visiblePopupRect = popupClip == null
              ? popupRect
              : popupRect.intersect(popupClip);
          if (!visiblePopupRect.isEmpty) {
            subtractAbove(visiblePopupRect);
          }
        }
        for (final layer
            in heldLayerSurfaces[placement.objectId] ??
                const <DenialWindow>[]) {
          final heldRect = desktopHeldLayerRect(
            layer: layer,
            window: window,
            contentRect: visualContentRect,
            frameMargins: placement.frameMargins,
          );
          if (heldRect == null) {
            continue;
          }
          for (final rect in <Rect>[
            heldRect,
            for (final popup in layer.popupRoots)
              layer.mapSurfaceRect(popup, heldRect),
          ]) {
            final visibleRect = outputClip == null
                ? rect
                : rect.intersect(outputClip);
            if (!visibleRect.isEmpty) {
              subtractAbove(visibleRect);
            }
          }
        }
      }
      // The frames a plugin draws take the pointer where nothing above them
      // does: the windows and popups over them, and the phone's own panel.
      for (final popup in popupSurfaces) {
        frameRegions = _subtractFromAll(frameRegions, popup.geometry!);
      }
      if (phoneRect != null) {
        frameRegions = _subtractFromAll(frameRegions, phoneRect);
      }
      shellRegions.addAll(frameRegions);
    }
    interactions.childRegionsAboveWindows.forEach(addChildRegion);
    if (!interactions.capturesFullScene) {
      // Top and overlay layer surfaces are painted above Flutter's normal
      // desktop controls, so they also outrank child shell hit regions.
      for (final surface in foregroundLayerSurfaces) {
        subtractSurfaceTree(surface);
      }
    }
    // The system keyboard is painted above every desktop surface, including
    // foreground layer clients. Give its whole sheet and scroll strip shell
    // ownership, while preserving the editor as the native text endpoint.
    shellRegions.addAll(softwareKeyboardRegions);

    final inputWindows = <InputWindowRegion>[];
    final visibleSurfaceIds = <int>{};
    if (source.desktopVisible) {
      // Taskbar previews can still sample these live textures. No client input
      // regions or geometry changes are published for the hidden windows.
      for (final window in windowsById.values) {
        visibleSurfaceIds.addAll(window.mainVisibleSurfaceIds);
      }
    }
    for (final surface in layerSurfaces) {
      visibleSurfaceIds.addAll(surface.visibleSurfaceIds);
    }

    inputWindows.addAll(
      desktopLayerInputRegions(
        foregroundLayerSurfaces,
        zBand: 2000000000,
        enabled: !interactions.capturesFullScene,
      ),
    );
    for (final popup in popupSurfaces) {
      visibleSurfaceIds.addAll(popup.visibleSurfaceIds);
      if (!interactions.capturesFullScene) {
        inputWindows.add(
          InputWindowRegion(
            window: popup,
            surfaceId: popup.objectId,
            rect: popup.geometry!,
            sourceRect: popup.contentCoordinateRect,
            z: 1000000000,
            geometryLocked: true,
          ),
        );
      }
    }
    // Desktop widgets still sample their live main-surface textures. Keep
    // those surfaces presentation-visible without adding a client input
    // region or configuring the native window to the widget rectangle.
    for (final placement in desktop.placements.values) {
      if (!placement.minimized) {
        continue;
      }
      final window = windowsById[placement.objectId];
      if (window == null) {
        continue;
      }
      visibleSurfaceIds.addAll(window.mainVisibleSurfaceIds);
    }
    // Each window owns one z block of zStride values. From the bottom up it
    // holds the regions of the pets it holds below itself (one per popup and
    // one per root), its main region, the regions of the pets it holds above
    // itself, and a value per surface layer for its popups: the order its
    // frame draws them in.
    final zStride = placements.fold<int>(2, (stride, placement) {
      final held =
          heldLayerSurfaces[placement.objectId] ?? const <DenialWindow>[];
      final block =
          _heldLayerRegionCount(held, below: true) +
          windowsById[placement.objectId]!.surfaceLayers.length +
          2 +
          _heldLayerRegionCount(held, below: false);
      return math.max(stride, block);
    });
    // The wire hit tester consumes the first matching window. Build this list
    // in its final topmost-first order so the codec normally needs neither a
    // defensive copy nor another sort.
    for (var index = placements.length - 1; index >= 0; index--) {
      final placement = placements[index];
      final held =
          heldLayerSurfaces[placement.objectId] ?? const <DenialWindow>[];
      if (interactions.capturesFullScene) {
        final window = windowsById[placement.objectId]!;
        visibleSurfaceIds.addAll(window.visibleSurfaceIds);
        for (final layer in held) {
          visibleSurfaceIds.addAll(layer.visibleSurfaceIds);
        }
        _configureWindowGeometry(
          window,
          placement.contentRect,
          nativeDragActive: placement.dragging,
        );
        continue;
      }
      final window = windowsById[placement.objectId]!;
      visibleSurfaceIds.addAll(window.visibleSurfaceIds);
      for (final layer in held) {
        visibleSurfaceIds.addAll(layer.visibleSurfaceIds);
      }
      final visualContentRect = placement.contentRect;
      final sourceRect = window.contentCoordinateRect;
      final outputClip = outputClipFor(placement);
      final baseZ = index * zStride;
      final mainZ = baseZ + _heldLayerRegionCount(held, below: true);
      final popupZ = mainZ + _heldLayerRegionCount(held, below: false);
      Rect? heldLayerRect(DenialWindow layer) => desktopHeldLayerRect(
        layer: layer,
        window: window,
        contentRect: visualContentRect,
        frameMargins: placement.frameMargins,
      );
      // Held pets are hit like layer surfaces, but at their window's place
      // and clipped like its regions.
      inputWindows.addAll(
        desktopLayerInputRegions(
          [
            for (final layer in held)
              if (!(layer.pet?.below ?? false)) layer,
          ],
          zBand: mainZ,
          rectOf: heldLayerRect,
          clipRect: outputClip,
        ),
      );
      final popupRoots = window.popupRootsFrontToBack;
      final popupClip = outputClipFor(placement, popups: true);
      for (final popup in popupRoots) {
        final popupRect = window.mapSurfaceRect(popup, visualContentRect);
        final popupGeometry = popupClip == null
            ? (
                rect: popupRect,
                sourceRect: Rect.fromLTWH(
                  0.0,
                  0.0,
                  popup.surfaceWidth,
                  popup.surfaceHeight,
                ),
              )
            : desktopClipInputGeometryToRect(
                rect: popupRect,
                sourceRect: Rect.fromLTWH(
                  0.0,
                  0.0,
                  popup.surfaceWidth,
                  popup.surfaceHeight,
                ),
                clipRect: popupClip,
              );
        if (popupGeometry == null) {
          continue;
        }
        inputWindows.add(
          InputWindowRegion(
            window: window,
            surfaceId: popup.surfaceId,
            rect: popupGeometry.rect,
            sourceRect: popupGeometry.sourceRect,
            z: popupZ + popup.compositionOrder + 1,
            geometryLocked: placement.fullscreen,
          ),
        );
      }
      final contentGeometry = outputClip == null
          ? (rect: visualContentRect, sourceRect: sourceRect)
          : desktopClipInputGeometryToRect(
              rect: visualContentRect,
              sourceRect: sourceRect,
              clipRect: outputClip,
            );
      if (contentGeometry != null) {
        inputWindows.add(
          InputWindowRegion(
            window: window,
            // A logical window region routes through the complete toplevel
            // surface tree. The primary texture may be a full-window child and
            // is a rendering choice, not an input target.
            surfaceId: window.objectId,
            rect: contentGeometry.rect,
            sourceRect: contentGeometry.sourceRect,
            z: mainZ,
            geometryLocked: placement.fullscreen,
          ),
        );
      }
      inputWindows.addAll(
        desktopLayerInputRegions(
          [
            for (final layer in held)
              if (layer.pet?.below ?? false) layer,
          ],
          zBand: baseZ - 1,
          rectOf: heldLayerRect,
          clipRect: outputClip,
        ),
      );
      _configureWindowGeometry(
        window,
        placement.contentRect,
        nativeDragActive: placement.dragging,
      );
    }
    inputWindows.addAll(
      desktopLayerInputRegions(
        backgroundLayerSurfaces,
        zBand: -1000000000,
        enabled: !interactions.capturesFullScene,
      ),
    );

    if (!identical(windowsById, _configuredAppWindows)) {
      _configureTracker.retainWindowIds(windowsById.keys.toSet());
      _configuredAppWindows = windowsById;
    }
    final snapshot = InputLayoutSnapshot(
      epoch: _epoch + 1,
      shellRegions: shellRegions,
      windows: inputWindows,
      softwareKeyboardRegions: softwareKeyboardRegions,
      // A swipe in from a panel's edge over a window is handed to the shell
      // once it moves inward; taps there stay with the window.
      edgeSwipeRegions: <InputEdgeSwipeRegion>[
        for (final swipe in [
          source.panelSwipes.launcher,
          source.panelSwipes.dashboard,
        ])
          if (swipe != null)
            InputEdgeSwipeRegion(rect: swipe.rect, edge: swipe.edge),
      ],
      visibleSurfaceIds: visibleSurfaceIds.toList(growable: false),
      keyboardCapture: source.desktopVisible || interactions.capturesKeyboard,
      exclusiveShellMode: interactions.compositorExclusive,
      observeClientPointerPresses: interactions.observesClientPointerPresses,
      mobilePresentation: false,
    );
    if (_lastSnapshot?.hasSameRoutingAs(snapshot) ?? false) {
      return true;
    }

    final published = phoneRect == null
        ? ref.read(denialBridgeProvider).publishInputLayout(snapshot)
        : ref.read(phoneDeskInputComposerProvider).publishDesk(snapshot);
    if (!published) {
      return false;
    }
    _epoch = snapshot.epoch;
    _lastSnapshot = snapshot;
    return true;
  }

  void _configureWindowGeometry(
    DenialWindow window,
    Rect contentRect, {
    required bool nativeDragActive,
  }) {
    final configuredGeometry = _configureTracker.update(
      window.objectId,
      contentRect,
      nativeDragActive: nativeDragActive,
    );
    if (configuredGeometry == null) {
      return;
    }
    ref.read(denialBridgeProvider).configureWindow(window, configuredGeometry);
  }
}

/// Topmost-first input regions of layer surfaces and their popups, with
/// unique z values just above [zBand]: one per popup and one per root.
///
/// A layer is placed at its own geometry unless [rectOf] gives its rectangle,
/// as for a layer held by a window; a null rectangle leaves the layer out.
/// [clipRect] clips every region, mapping its source rectangle to match.
List<InputWindowRegion> desktopLayerInputRegions(
  List<DenialWindow> surfaces, {
  required int zBand,
  bool enabled = true,
  Rect? Function(DenialWindow surface)? rectOf,
  Rect? clipRect,
}) {
  if (!enabled) {
    return const <InputWindowRegion>[];
  }
  final regions = <InputWindowRegion>[];
  var nextZ =
      zBand +
      surfaces.fold<int>(0, (count, surface) {
        return count + surface.popupRoots.length + 1;
      });
  ({Rect rect, Rect sourceRect})? clipped(Rect rect, Rect sourceRect) =>
      clipRect == null
      ? (rect: rect, sourceRect: sourceRect)
      : desktopClipInputGeometryToRect(
          rect: rect,
          sourceRect: sourceRect,
          clipRect: clipRect,
        );
  for (var index = surfaces.length - 1; index >= 0; index -= 1) {
    final surface = surfaces[index];
    final geometry = rectOf == null ? surface.geometry : rectOf(surface);
    if (geometry == null) {
      continue;
    }
    for (final popup in surface.popupRootsFrontToBack) {
      final popupRect = surface.mapSurfaceRect(popup, geometry);
      if (popupRect.isEmpty) {
        continue;
      }
      final popupGeometry = clipped(
        popupRect,
        Rect.fromLTWH(0.0, 0.0, popup.surfaceWidth, popup.surfaceHeight),
      );
      if (popupGeometry == null) {
        continue;
      }
      regions.add(
        InputWindowRegion(
          window: surface,
          surfaceId: popup.surfaceId,
          rect: popupGeometry.rect,
          sourceRect: popupGeometry.sourceRect,
          z: nextZ--,
          geometryLocked: true,
        ),
      );
    }
    final rootGeometry = clipped(geometry, surface.contentCoordinateRect);
    if (rootGeometry == null) {
      continue;
    }
    regions.add(
      InputWindowRegion(
        window: surface,
        surfaceId: surface.objectId,
        rect: rootGeometry.rect,
        sourceRect: rootGeometry.sourceRect,
        z: nextZ--,
        geometryLocked: true,
      ),
    );
  }
  return regions;
}

/// The z values [desktopLayerInputRegions] takes for the layers of [held]
/// that a window holds on the side [below].
int _heldLayerRegionCount(List<DenialWindow> held, {required bool below}) =>
    held.fold<int>(
      0,
      (count, layer) => (layer.pet?.below ?? false) == below
          ? count + layer.popupRoots.length + 1
          : count,
    );

class _DesktopInputLayoutSource {
  const _DesktopInputLayoutSource({
    required this.desktopVisible,
    required this.viewSize,
    required this.devicePixelRatio,
    required this.windows,
    required this.windowsById,
    required this.popupSurfaces,
    required this.layerSurfaces,
    required this.desktop,
    required this.switcher,
    required this.interactions,
    required this.displayLayout,
    required this.phoneRect,
    required this.windowLayout,
    required this.softwareKeyboard,
    required this.panelSwipes,
  });

  final Size viewSize;
  final bool desktopVisible;
  final double devicePixelRatio;
  final List<DenialWindow> windows;
  final Map<int, DenialWindow> windowsById;
  final List<DenialWindow> popupSurfaces;
  final List<DenialWindow> layerSurfaces;
  final DesktopWorkspaceState desktop;
  final DesktopWindowSwitcherState? switcher;
  final ShellInteractionSnapshot interactions;
  final DisplayLayout? displayLayout;
  final Rect? phoneRect;
  final DesktopWindowLayout windowLayout;
  final ({
    bool enabled,
    bool visible,
    double progress,
    bool shortcuts,
    OskShape shape,
    double bar,
  })
  softwareKeyboard;
  final ({DesktopPanelSwipe? launcher, DesktopPanelSwipe? dashboard})
  panelSwipes;

  bool hasSameInputsAs(_DesktopInputLayoutSource other) {
    return desktopVisible == other.desktopVisible &&
        viewSize == other.viewSize &&
        devicePixelRatio == other.devicePixelRatio &&
        desktop.inputLayoutRevision == other.desktop.inputLayoutRevision &&
        identical(switcher, other.switcher) &&
        identical(interactions, other.interactions) &&
        identical(displayLayout, other.displayLayout) &&
        phoneRect == other.phoneRect &&
        windowLayout == other.windowLayout &&
        softwareKeyboard == other.softwareKeyboard &&
        panelSwipes == other.panelSwipes &&
        _windowListsHaveSameRouting(windows, other.windows) &&
        _windowListsHaveSameRouting(layerSurfaces, other.layerSurfaces);
  }
}

/// Compares only window and surface-layer fields that affect workspace
/// placement sync or native input routing, ignoring title-only and other
/// non-routing metadata updates.
bool _windowListsHaveSameRouting(
  List<DenialWindow> left,
  List<DenialWindow> right,
) {
  if (identical(left, right)) {
    return true;
  }
  if (left.length != right.length) {
    return false;
  }
  for (var index = 0; index < left.length; index += 1) {
    if (!_windowHasSameRouting(left[index], right[index])) {
      return false;
    }
  }
  return true;
}

bool _windowHasSameRouting(DenialWindow a, DenialWindow b) {
  if (identical(a, b)) {
    return true;
  }
  if (a.objectId != b.objectId ||
      a.windowId != b.windowId ||
      a.surfaceId != b.surfaceId ||
      a.contentKind != b.contentKind ||
      a.isUserApp != b.isUserApp ||
      (a.textureId > 0) != (b.textureId > 0) ||
      a.width != b.width ||
      a.height != b.height ||
      a.surfaceX != b.surfaceX ||
      a.surfaceY != b.surfaceY ||
      a.surfaceWidth != b.surfaceWidth ||
      a.surfaceHeight != b.surfaceHeight ||
      a.geometryX != b.geometryX ||
      a.geometryY != b.geometryY ||
      a.geometryWidth != b.geometryWidth ||
      a.geometryHeight != b.geometryHeight ||
      a.contentX != b.contentX ||
      a.contentY != b.contentY ||
      a.contentWidth != b.contentWidth ||
      a.contentHeight != b.contentHeight ||
      a.monitorId != b.monitorId ||
      a.workspaceId != b.workspaceId ||
      a.transientParentObjectId != b.transientParentObjectId ||
      a.minimized != b.minimized ||
      a.maximized != b.maximized ||
      a.fullscreen != b.fullscreen ||
      a.pinned != b.pinned ||
      a.serverSideDecorated != b.serverSideDecorated ||
      a.clientTitleBar != b.clientTitleBar ||
      a.pet != b.pet) {
    return false;
  }
  return _surfaceLayersHaveSameRouting(a.surfaceLayers, b.surfaceLayers);
}

bool _surfaceLayersHaveSameRouting(
  List<DenialSurfaceLayer> left,
  List<DenialSurfaceLayer> right,
) {
  if (identical(left, right)) {
    return true;
  }
  if (left.length != right.length) {
    return false;
  }
  for (var index = 0; index < left.length; index += 1) {
    final a = left[index];
    final b = right[index];
    if (identical(a, b)) {
      continue;
    }
    if (a.surfaceId != b.surfaceId ||
        a.popupRootSurfaceId != b.popupRootSurfaceId ||
        a.role != b.role ||
        (a.textureId > 0) != (b.textureId > 0) ||
        a.surfaceX != b.surfaceX ||
        a.surfaceY != b.surfaceY ||
        a.surfaceWidth != b.surfaceWidth ||
        a.surfaceHeight != b.surfaceHeight ||
        a.compositionOrder != b.compositionOrder ||
        (a.opacity > 0) != (b.opacity > 0) ||
        (a.opacity == 1) != (b.opacity == 1) ||
        a.opaque != b.opaque) {
      return false;
    }
  }
  return true;
}

({Rect rect, Rect sourceRect})? desktopClipInputGeometryToRect({
  required Rect rect,
  required Rect sourceRect,
  required Rect clipRect,
}) {
  final clipped = rect.intersect(clipRect);
  if (clipped.isEmpty || rect.isEmpty || sourceRect.isEmpty) {
    return null;
  }
  final scaleX = sourceRect.width / rect.width;
  final scaleY = sourceRect.height / rect.height;
  return (
    rect: clipped,
    sourceRect: Rect.fromLTRB(
      sourceRect.left + (clipped.left - rect.left) * scaleX,
      sourceRect.top + (clipped.top - rect.top) * scaleY,
      sourceRect.right - (rect.right - clipped.right) * scaleX,
      sourceRect.bottom - (rect.bottom - clipped.bottom) * scaleY,
    ),
  );
}

/// Tracks complete shell-authored window rectangles crossing the native
/// bridge. Location is part of the identity: dropping a position-only update
/// leaves Rust hit testing and Flutter composition on different coordinates.
class DesktopWindowConfigureTracker {
  final Map<int, ({int left, int top, int width, int height})> _configured =
      <int, ({int left, int top, int width, int height})>{};

  Rect? update(
    int objectId,
    Rect contentRect, {
    required bool nativeDragActive,
  }) {
    final geometry = (
      left: contentRect.left.round().clamp(0, 16384),
      top: contentRect.top.round().clamp(0, 16384),
      width: contentRect.width.round().clamp(64, 16384),
      height: contentRect.height.round().clamp(64, 16384),
    );
    final previous = _configured[objectId];
    _configured[objectId] = geometry;
    if (previous == null) {
      // The native compositor owns initial placement and sizing. Seed from
      // the received geometry instead of echoing a newly discovered window.
      return null;
    }
    if (nativeDragActive) {
      // Rust is the sole writer during a native move/resize grab.
      return null;
    }
    if (previous == geometry) {
      return null;
    }
    return Rect.fromLTWH(
      geometry.left.toDouble(),
      geometry.top.toDouble(),
      geometry.width.toDouble(),
      geometry.height.toDouble(),
    );
  }

  void retainWindowIds(Set<int> activeObjectIds) {
    _configured.removeWhere(
      (objectId, _) => !activeObjectIds.contains(objectId),
    );
  }
}

List<Rect> _subtractFromAll(List<Rect> regions, Rect cut) {
  final result = <Rect>[];
  void add(Rect rect) {
    if (rect.width > 0.0 && rect.height > 0.0) {
      result.add(rect);
    }
  }

  // Append fragments directly instead of allocating a list for every source
  // rectangle, most of which often do not intersect this window at all.
  for (final source in regions) {
    final overlap = source.intersect(cut);
    if (overlap.isEmpty) {
      result.add(source);
      continue;
    }
    add(Rect.fromLTRB(source.left, source.top, source.right, overlap.top));
    add(
      Rect.fromLTRB(source.left, overlap.bottom, source.right, source.bottom),
    );
    add(Rect.fromLTRB(source.left, overlap.top, overlap.left, overlap.bottom));
    add(
      Rect.fromLTRB(overlap.right, overlap.top, source.right, overlap.bottom),
    );
  }
  return result;
}
