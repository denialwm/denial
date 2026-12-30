import 'dart:math' as math;

import 'package:flutter/widgets.dart';

import 'package:denial_flutter_sdk/applications.dart'
    show HomeWidgetRegionsSnapshot;
import 'package:denial_flutter_sdk/input.dart';

import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/platform.dart';
import 'package:denial_flutter_sdk/rendering.dart' show windowCoverSize;

import 'mobile_split_state.dart';
import 'phone_desk_input.dart';
import 'reference_shell_state.dart';
import 'reference_shell_metrics.dart';

/// Publishes the mobile shell's immutable native input-routing snapshot.
class ReferenceInputLayoutCoordinator {
  ReferenceInputLayoutCoordinator(this._bridge);

  final DenialBridge _bridge;
  int _inputLayoutEpoch = 0;

  /// Beside a desk the phone's layout goes to the composer, from the phone's
  /// origin in the scene.
  Offset _sceneOrigin = Offset.zero;
  PhoneDeskInputComposer? _composer;
  InputLayoutSnapshot? _lastInputLayoutSnapshot;

  void invalidate() {
    _lastInputLayoutSnapshot = null;
  }

  void publish({
    required ReferenceShellState state,
    required Size viewSize,
    required ShellInteractionSnapshot interactions,
    required double statusBar,
    double edgePanelProgress = 0.0,
    double edgePanelViewportScroll = 0.0,
    double topInset = 0.0,
    bool appsMoving = false,
    bool resizeApps = false,
    required OskShape keyboardShape,
    DenialWindow? lockFrontWindow,
    DenialWindow? lockCameraWindow,
    HomeWidgetRegionsSnapshot homeWidgetRegions =
        HomeWidgetRegionsSnapshot.empty,
    Offset sceneOrigin = Offset.zero,
    PhoneDeskInputComposer? composer,
  }) {
    if (viewSize.width <= 0 || viewSize.height <= 0) {
      return;
    }
    _sceneOrigin = sceneOrigin;
    _composer = composer;

    final quickSettingsActive = state.quickSettingsEngaged;
    final resolvedEdgePanelProgress = state.edgePanelVisible
        ? 1.0
        : edgePanelProgress.clamp(0.0, 1.0).toDouble();
    final edgePanelActive =
        state.edgePanelEngaged || resolvedEdgePanelProgress > 0.0;
    final shortcuts = state.oskShortcuts;
    final edgePanelRect = ReferenceShellMetrics.edgePanelRect(
      viewSize,
      resolvedEdgePanelProgress,
      shortcuts: shortcuts,
      shape: keyboardShape,
    );
    List<Rect> softwareKeyboardRegions({required bool scrollStripVisible}) =>
        <Rect>[
          ...ReferenceShellMetrics.softwareKeyboardRegions(
            viewSize,
            progress: resolvedEdgePanelProgress,
            scrollStripVisible: scrollStripVisible,
            shortcuts: shortcuts,
            shape: keyboardShape,
          ),
          for (final region in interactions.keepEditorFocusRegions)
            if (!region
                .shift(-_sceneOrigin)
                .intersect(Offset.zero & viewSize)
                .isEmpty)
              region.shift(-_sceneOrigin).intersect(Offset.zero & viewSize),
        ];
    // The window over the lock screen takes its touches; the keyboard stays
    // with the lock screen. The swipe up that leaves it is the shell's, and
    // over the camera so are those from the sides.
    if (state.lockLayerVisible && lockFrontWindow != null) {
      _publishInputLayout(
        viewSize: viewSize,
        shellRegions: <Rect>[ReferenceShellMetrics.gestureRect(viewSize)],
        edgeSwipeRegions: lockFrontWindow == lockCameraWindow
            ? _backGestureRegions(viewSize, statusBar, viewSize.height)
            : const <InputEdgeSwipeRegion>[],
        windows: _inputRegionsForWindow(
          window: lockFrontWindow,
          viewSize: viewSize,
          fitWidth: resizeApps && lockFrontWindow.keyboardInset,
          contentOffset: 0.0,
          inputBottom: viewSize.height,
          topInset: 0.0,
        ),
        keyboardCapture: true,
      );
      return;
    }
    if (state.lockLayerVisible) {
      final lockBackgroundWindow = state.primaryWindow;
      _publishInputLayout(
        viewSize: viewSize,
        shellRegions: <Rect>[Offset.zero & viewSize],
        windows: <InputWindowRegion>[
          if (lockBackgroundWindow != null)
            InputWindowRegion(
              window: lockBackgroundWindow,
              rect: Offset.zero & viewSize,
              sourceRect: Offset.zero & viewSize,
              z: 0,
              hitTest: false,
            ),
        ],
        softwareKeyboardRegions: softwareKeyboardRegions(
          scrollStripVisible: state.edgePanelVisible,
        ),
        keyboardCapture: true,
        exclusiveShellMode: true,
      );
      return;
    }

    // Denial's own overlay is modal: it takes the touches inside its card's
    // canvas, the shell those around it, and the app none.
    final overlay = state.systemOverlay;
    if (overlay != null) {
      final rect = ReferenceShellMetrics.systemOverlayInputRect(
        viewSize,
        ReferenceShellMetrics.systemOverlayRect(
          viewSize,
          overlay.geometry!.size,
          resolvedEdgePanelProgress,
          statusBar: statusBar,
          shortcuts: shortcuts,
          shape: keyboardShape,
        ),
        keyboardTop: ReferenceShellMetrics.edgePanelRect(
          viewSize,
          resolvedEdgePanelProgress,
          shortcuts: shortcuts,
          shape: keyboardShape,
        ).top,
      );
      _publishInputLayout(
        viewSize: viewSize,
        shellRegions: <Rect>[
          Rect.fromLTRB(0, 0, viewSize.width, rect.top),
          Rect.fromLTRB(0, rect.bottom, viewSize.width, viewSize.height),
          Rect.fromLTRB(0, rect.top, rect.left, rect.bottom),
          Rect.fromLTRB(rect.right, rect.top, viewSize.width, rect.bottom),
        ].where((region) => !region.isEmpty).toList(growable: false),
        windows: <InputWindowRegion>[
          InputWindowRegion(
            window: overlay,
            rect: rect,
            sourceRect: Offset.zero & rect.size,
            z: 0,
            geometryLocked: true,
          ),
        ],
        softwareKeyboardRegions: softwareKeyboardRegions(
          scrollStripVisible: state.keyboardScrollStripVisible,
        ),
      );
      return;
    }

    // An app laid out around the keyboard stays in place, so its input
    // regions do too, and there is no lifted scene for the strip to pan.
    final appLifted = !state.primaryWindowHandlesKeyboard;
    final contentOffset = edgePanelActive && appLifted
        ? edgePanelViewportScroll.clamp(0.0, edgePanelRect.height).toDouble()
        : 0.0;
    final inputBottom = edgePanelActive
        ? edgePanelRect.top.clamp(0.0, viewSize.height).toDouble()
        : viewSize.height;
    final inputWindow = state.inputWindow;
    final splitFullscreen = state.activeSplitFullscreenWindow;
    final activeSplit =
        inputWindow != null && state.inActiveSplit && splitFullscreen == null;
    final activeSplitDividers = activeSplit
        ? localSplitDividers(state.activeSplitDividers, _sceneOrigin)
        : const <DenialSplitDivider>[];
    final canvas = Offset.zero & viewSize;
    final shellOwnsCanvas =
        inputWindow == null ||
        state.overviewVisible ||
        // While the apps move no app takes a touch, as in Launcher3's
        // recents animation: the shell holds them until they rest.
        appsMoving ||
        state.launchTransitionActive ||
        quickSettingsActive ||
        interactions.capturesFullScene;
    final homeWidgetsInteractive =
        inputWindow == null &&
        !state.overviewVisible &&
        !appsMoving &&
        !state.launchTransitionActive &&
        !quickSettingsActive &&
        !interactions.capturesFullScene &&
        homeWidgetRegions.interactiveRegions.isNotEmpty;
    final scrollStripVisible = state.keyboardScrollStripVisible;
    // Over a full-screen app the status strip lets touches through and
    // claims only a pull down from the top edge, the tucked gesture pills'
    // strip only a swipe up from the bottom edge: they bring them back.
    final statusEdge = state.statusBarTucked;
    final pillsEdge = state.gesturePillsTucked;
    final splitInputClip = Rect.fromLTRB(0, 0, viewSize.width, inputBottom);
    final shellRegions = <Rect>[
      if (shellOwnsCanvas && !homeWidgetsInteractive)
        canvas
      else if (homeWidgetsInteractive) ...[
        if (!statusEdge) ReferenceShellMetrics.statusRect(viewSize, statusBar),
        if (!pillsEdge) ...[
          ReferenceShellMetrics.gestureRect(viewSize),
          ReferenceShellMetrics.edgePanelGestureRect(viewSize),
        ],
      ] else if (edgePanelActive) ...[
        if (!statusEdge) ReferenceShellMetrics.statusRect(viewSize, statusBar),
        if (edgePanelRect.height > 0.0) edgePanelRect,
        if (edgePanelRect.top >
            ReferenceShellMetrics.gestureKeyboardRect(viewSize).top)
          ReferenceShellMetrics.gestureKeyboardRect(viewSize),
        if (scrollStripVisible)
          ReferenceShellMetrics.edgePanelScrollStripRect(
            viewSize,
            shortcuts: shortcuts,
            shape: keyboardShape,
          ),
      ] else ...[
        if (!statusEdge) ReferenceShellMetrics.statusRect(viewSize, statusBar),
        if (!pillsEdge) ...[
          ReferenceShellMetrics.gestureRect(viewSize),
          ReferenceShellMetrics.edgePanelGestureRect(viewSize),
        ],
      ],
      if (activeSplit && !shellOwnsCanvas)
        for (final divider in activeSplitDividers)
          if (!mobileSplitHandleHitRect(
            divider,
            viewSize,
          ).intersect(splitInputClip).isEmpty)
            mobileSplitHandleHitRect(
              divider,
              viewSize,
            ).intersect(splitInputClip),
      // Child regions are in scene coordinates.
      for (final region in interactions.childRegions)
        if (!region.shift(-_sceneOrigin).intersect(canvas).isEmpty)
          region.shift(-_sceneOrigin).intersect(canvas),
    ];

    // Back swipes and full-screen pull-downs start over the app and are handed
    // to the shell's strips once they move inward. Elsewhere (including home
    // with interactive widgets) the shell owns edge gestures directly.
    final edgeSwipeRegions = shellOwnsCanvas
        ? const <InputEdgeSwipeRegion>[]
        : <InputEdgeSwipeRegion>[
            ..._backGestureRegions(viewSize, statusBar, inputBottom),
            if (statusEdge)
              InputEdgeSwipeRegion(
                rect: ReferenceShellMetrics.statusRect(viewSize, statusBar),
                edge: InputEdge.top,
              ),
            if (pillsEdge && !edgePanelActive)
              InputEdgeSwipeRegion(
                rect: ReferenceShellMetrics.tuckedPillsRect(viewSize),
                edge: InputEdge.bottom,
              ),
          ];

    final inputRegions = inputWindow == null
        ? const <InputWindowRegion>[]
        : activeSplit
        ? _inputRegionsForSplit(
            state: state,
            viewSize: viewSize,
            contentOffset: contentOffset,
            inputBottom: inputBottom,
            topInset: topInset,
          )
        : _inputRegionsForWindow(
            window: splitFullscreen ?? inputWindow,
            viewSize: viewSize,
            fitWidth:
                resizeApps && (splitFullscreen ?? inputWindow).keyboardInset,
            contentOffset: contentOffset,
            inputBottom: inputBottom,
            topInset: topInset,
          );

    _publishInputLayout(
      viewSize: viewSize,
      shellRegions: shellRegions,
      windows: <InputWindowRegion>[
        // Clear of the apps' own popups, as on the desktop.
        for (final popup in state.mobilePopupSurfaces)
          InputWindowRegion(
            window: popup,
            surfaceId: popup.objectId,
            rect: popup.geometry!.shift(
              -_sceneOrigin - Offset(0, contentOffset),
            ),
            sourceRect: popup.contentCoordinateRect,
            z: 1000000000,
            hitTest: !appsMoving,
            geometryLocked: true,
          ),
        ...inputRegions,
      ],
      sharedWidgetRegions: homeWidgetsInteractive
          ? homeWidgetRegions.interactiveRegions
          : const <InputWidgetRegion>[],
      extraVisibleSurfaceIds: homeWidgetRegions.visibleSurfaceIds,
      softwareKeyboardRegions: softwareKeyboardRegions(
        scrollStripVisible: scrollStripVisible,
      ),
      edgeSwipeRegions: edgeSwipeRegions,
      keyboardCapture: quickSettingsActive || interactions.capturesKeyboard,
      exclusiveShellMode: interactions.compositorExclusive,
      observeClientPointerPresses: interactions.observesClientPointerPresses,
    );
  }

  static List<InputEdgeSwipeRegion> _backGestureRegions(
    Size viewSize,
    double statusBar,
    double bottom,
  ) {
    final strips = ReferenceShellMetrics.backGestureRects(
      viewSize,
      statusBar: statusBar,
      bottom: bottom,
    );
    return <InputEdgeSwipeRegion>[
      if (!strips.left.isEmpty)
        InputEdgeSwipeRegion(rect: strips.left, edge: InputEdge.left),
      if (!strips.right.isEmpty)
        InputEdgeSwipeRegion(rect: strips.right, edge: InputEdge.right),
    ];
  }

  List<InputWindowRegion> _inputRegionsForSplit({
    required ReferenceShellState state,
    required Size viewSize,
    required double contentOffset,
    required double inputBottom,
    required double topInset,
  }) {
    final tiles = state.activeSplitWindows;
    final rects = localSplitTileRects(tiles, _sceneOrigin, viewSize);
    final focusedRoot = state.deckAppOf(state.foregroundObjectId);
    final regions = <InputWindowRegion>[];
    var zBase = 0;
    // Publish focused tile last with higher z so its overflowing popups sit
    // above neighbor tiles.
    final ordered = <DenialWindow>[
      for (final tile in tiles)
        if (tile.objectId != focusedRoot) tile,
      for (final tile in tiles)
        if (tile.objectId == focusedRoot) tile,
    ];
    for (final tile in ordered) {
      final baseRect = rects[tile.objectId];
      if (baseRect == null || baseRect.isEmpty) continue;
      final shiftedRect = baseRect.shift(Offset(0, topInset - contentOffset));
      final clip = Rect.fromLTRB(
        math.max(0.0, shiftedRect.left),
        math.max(topInset, shiftedRect.top),
        math.min(viewSize.width, shiftedRect.right),
        math.min(inputBottom, shiftedRect.bottom),
      );
      if (clip.isEmpty) continue;
      final stack = <DenialWindow>[
        tile,
        ...state.deckWindowsOver(tile.objectId),
      ];
      for (final window in stack) {
        regions.addAll(
          _inputRegionsInRect(
            window: window,
            targetRect: shiftedRect,
            clipRect: clip,
            popupClipRect: Rect.fromLTRB(
              0.0,
              topInset,
              viewSize.width,
              inputBottom,
            ),
            zBase: zBase,
          ),
        );
        zBase += 16;
      }
    }
    return regions;
  }

  List<InputWindowRegion> _inputRegionsInRect({
    required DenialWindow window,
    required Rect targetRect,
    required Rect clipRect,
    required Rect popupClipRect,
    required int zBase,
  }) {
    final frame = window.presentationCoordinateRect;
    final content = window.contentCoordinateRect;
    if (frame.isEmpty ||
        content.isEmpty ||
        targetRect.isEmpty ||
        clipRect.isEmpty) {
      return const <InputWindowRegion>[];
    }
    final drawn = windowCoverSize(frame.size, targetRect.size);
    final scaleX = drawn.width / frame.width;
    final scaleY = drawn.height / frame.height;
    final frameLeft = targetRect.left + (targetRect.width - drawn.width) / 2.0;
    final frameTop = targetRect.top;
    final fullContentRect = Rect.fromLTWH(
      frameLeft,
      frameTop,
      drawn.width,
      drawn.height,
    );
    final clientRect = Rect.fromLTWH(
      frameLeft + (content.left - frame.left) * scaleX,
      frameTop + (content.top - frame.top) * scaleY,
      content.width * scaleX,
      content.height * scaleY,
    );
    final rect = clientRect.intersect(clipRect);
    if (rect.isEmpty) {
      return const <InputWindowRegion>[];
    }
    final sourceRect = Rect.fromLTWH(
      content.left + (rect.left - clientRect.left) / scaleX,
      content.top + (rect.top - clientRect.top) / scaleY,
      rect.width / scaleX,
      rect.height / scaleY,
    );
    final regions = <InputWindowRegion>[];
    for (final popup in window.popupRootsFrontToBack) {
      final popupRect = window.mapSurfaceRect(popup, fullContentRect);
      final clipped = popupRect.intersect(popupClipRect);
      if (clipped.isEmpty ||
          popupRect.width <= 0.0 ||
          popupRect.height <= 0.0) {
        continue;
      }
      final popupScaleX = popup.surfaceWidth / popupRect.width;
      final popupScaleY = popup.surfaceHeight / popupRect.height;
      regions.add(
        InputWindowRegion(
          window: window,
          surfaceId: popup.surfaceId,
          rect: clipped,
          sourceRect: Rect.fromLTWH(
            (clipped.left - popupRect.left) * popupScaleX,
            (clipped.top - popupRect.top) * popupScaleY,
            clipped.width * popupScaleX,
            clipped.height * popupScaleY,
          ),
          z: zBase + popup.compositionOrder + 1,
          geometryLocked: true,
        ),
      );
    }
    regions.add(
      InputWindowRegion(
        window: window,
        surfaceId: window.objectId,
        rect: rect,
        sourceRect: sourceRect,
        z: zBase,
        geometryLocked: true,
      ),
    );
    return regions;
  }

  List<InputWindowRegion> _inputRegionsForWindow({
    required DenialWindow window,
    required Size viewSize,
    required bool fitWidth,
    required double contentOffset,
    required double inputBottom,
    required double topInset,
  }) {
    final frame = window.presentationCoordinateRect;
    final content = window.contentCoordinateRect;
    if (frame.isEmpty || content.isEmpty) {
      return const <InputWindowRegion>[];
    }
    // Match the texture's top-centred BoxFit.cover, including the interval
    // between an output configure and the client's replacement buffer, or
    // its width fit for an app resized above the keyboard.
    final drawn = fitWidth
        ? frame.size * (viewSize.width / frame.width)
        : windowCoverSize(
            frame.size,
            Size(
              viewSize.width,
              (viewSize.height - topInset).clamp(0.0, viewSize.height),
            ),
          );
    final scaleX = drawn.width / frame.width;
    final scaleY = drawn.height / frame.height;
    final frameLeft = (viewSize.width - drawn.width) / 2.0;
    final frameTop = topInset - contentOffset;
    final fullContentRect = Rect.fromLTWH(
      frameLeft,
      frameTop,
      drawn.width,
      drawn.height,
    );
    final clientRect = Rect.fromLTWH(
      frameLeft + (content.left - frame.left) * scaleX,
      frameTop + (content.top - frame.top) * scaleY,
      content.width * scaleX,
      content.height * scaleY,
    );
    final clip = Rect.fromLTRB(0, topInset, viewSize.width, inputBottom);
    final rect = clientRect.intersect(clip);
    if (rect.isEmpty) {
      return const <InputWindowRegion>[];
    }
    final sourceRect = Rect.fromLTWH(
      content.left + (rect.left - clientRect.left) / scaleX,
      content.top + (rect.top - clientRect.top) / scaleY,
      rect.width / scaleX,
      rect.height / scaleY,
    );
    final regions = <InputWindowRegion>[];
    for (final popup in window.popupRootsFrontToBack) {
      final popupRect = window.mapSurfaceRect(popup, fullContentRect);
      final clipped = popupRect.intersect(rect);
      if (clipped.isEmpty ||
          popupRect.width <= 0.0 ||
          popupRect.height <= 0.0) {
        continue;
      }
      final popupScaleX = popup.surfaceWidth / popupRect.width;
      final popupScaleY = popup.surfaceHeight / popupRect.height;
      regions.add(
        InputWindowRegion(
          window: window,
          surfaceId: popup.surfaceId,
          rect: clipped,
          sourceRect: Rect.fromLTWH(
            (clipped.left - popupRect.left) * popupScaleX,
            (clipped.top - popupRect.top) * popupScaleY,
            clipped.width * popupScaleX,
            clipped.height * popupScaleY,
          ),
          z: popup.compositionOrder + 1,
          geometryLocked: true,
        ),
      );
    }
    regions.add(
      InputWindowRegion(
        window: window,
        // Route through the toplevel root so native hit testing can select an
        // input-capable subsurface rather than the current primary texture.
        surfaceId: window.objectId,
        rect: rect,
        sourceRect: sourceRect,
        z: 0,
        geometryLocked: true,
      ),
    );
    return regions;
  }

  void _publishInputLayout({
    required Size viewSize,
    required List<Rect> shellRegions,
    required List<InputWindowRegion> windows,
    List<InputWidgetRegion> sharedWidgetRegions = const <InputWidgetRegion>[],
    List<int> extraVisibleSurfaceIds = const <int>[],
    List<Rect> softwareKeyboardRegions = const <Rect>[],
    List<InputEdgeSwipeRegion> edgeSwipeRegions =
        const <InputEdgeSwipeRegion>[],
    bool keyboardCapture = false,
    bool exclusiveShellMode = false,
    bool observeClientPointerPresses = false,
  }) {
    if (viewSize.width <= 0 || viewSize.height <= 0) {
      return;
    }

    final visibleSurfaceIds = <int>{...extraVisibleSurfaceIds};
    DenialWindow? previousWindow;
    for (final region in windows) {
      // Popup regions share their toplevel's complete surface tree. Traverse
      // it once for adjacent regions instead of once per popup.
      if (!identical(region.window, previousWindow)) {
        visibleSurfaceIds.addAll(region.window.visibleSurfaceIds);
        previousWindow = region.window;
      }
    }
    final snapshot = InputLayoutSnapshot(
      epoch: _inputLayoutEpoch + 1,
      shellRegions: shellRegions,
      windows: windows,
      sharedWidgetRegions: sharedWidgetRegions,
      softwareKeyboardRegions: softwareKeyboardRegions,
      edgeSwipeRegions: edgeSwipeRegions,
      visibleSurfaceIds: visibleSurfaceIds.toList(growable: false),
      keyboardCapture: keyboardCapture,
      exclusiveShellMode: exclusiveShellMode,
      observeClientPointerPresses: observeClientPointerPresses,
      mobilePresentation: true,
    );
    if (_lastInputLayoutSnapshot?.hasSameRoutingAs(snapshot) ?? false) {
      return;
    }

    final composer = _composer;
    if (!(composer?.publishPhone(snapshot, _sceneOrigin) ??
        _bridge.publishInputLayout(snapshot))) {
      return;
    }
    _inputLayoutEpoch = snapshot.epoch;
    _lastInputLayoutSnapshot = snapshot;
  }
}
