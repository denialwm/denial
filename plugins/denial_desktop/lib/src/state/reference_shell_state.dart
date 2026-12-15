import 'package:flutter/widgets.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/state.dart' show ShellState;

/// Which way the bottom gesture drags the shell's visuals, if at all.
///
/// The drag itself changes on every frame of a swipe. It lives in
/// `ReferenceShellController.gestureDrag`, which only the moving layers
/// observe; the shell state changes only when this phase does.
enum GestureDragPhase {
  idle,
  up,
  down,
  left,
  right;

  /// The phase of an axis-locked visual drag.
  static GestureDragPhase of(Offset drag) {
    if (drag.dx < 0.0) return left;
    if (drag.dx > 0.0) return right;
    if (drag.dy < 0.0) return up;
    if (drag.dy > 0.0) return down;
    return idle;
  }

  bool get horizontal => this == left || this == right;
}

/// The target of the mobile system Back action. See
/// [ReferenceShellState.backTarget].
enum MobileBackTarget { none, keyboard, systemOverlay, shade, overview, app }

/// Reference UI state over the shared SDK snapshot. Gesture updates reuse its
/// native indexes; presentation focus may differ while home or recents is shown.
class ReferenceShellState {
  ReferenceShellState._({
    required this.platform,
    required this.desk,
    required this.overviewVisible,
    required this.gesture,
    required this.quickSettingsVisible,
    required this.quickSettingsDragged,
    required this.quickSettingsDragActive,
    required this.edgePanelVisible,
    required this.edgePanelDragged,
    required this.edgePanelDragActive,
    required this.edgePanelScrollActive,
    required this.oskShortcuts,
    required this.gesturePillsRevealed,
    required this.lockLayerVisible,
    required this.foregroundObjectId,
    required this.launchingObjectId,
    required this.launchRequest,
    required this.homeTransitionActive,
    required this.appSwitchOrder,
    required this._deckCache,
    required this._behindPrimaryCache,
  });

  factory ReferenceShellState.initial(ShellState platform) {
    return ReferenceShellState._(
      platform: platform,
      desk: platform,
      overviewVisible: false,
      gesture: GestureDragPhase.idle,
      quickSettingsVisible: false,
      quickSettingsDragged: false,
      quickSettingsDragActive: false,
      edgePanelVisible: false,
      edgePanelDragged: false,
      edgePanelDragActive: false,
      edgePanelScrollActive: false,
      oskShortcuts: false,
      gesturePillsRevealed: false,
      lockLayerVisible: platform.locked,
      foregroundObjectId: platform.foregroundObjectId,
      launchingObjectId: null,
      launchRequest: null,
      homeTransitionActive: false,
      appSwitchOrder: const <int>[],
      deckCache: _DeckCache(),
      behindPrimaryCache: _BehindPrimaryCache(),
    );
  }

  final _DeckCache _deckCache;
  final _BehindPrimaryCache _behindPrimaryCache;

  /// The windows the mobile shell shows: all of them, or those on the phone
  /// while a desk shares the session.
  final ShellState platform;

  /// The windows the desktop shell shows: all of them, or those on the desks
  /// while they share the session with the phone. Its foreground is the
  /// native one.
  final ShellState desk;

  /// The window the desktop shell treats as focused.
  int? get deskForegroundObjectId =>
      identical(desk, platform) ? foregroundObjectId : desk.foregroundObjectId;

  /// Every open app, on the phone and on the desks.
  List<DenialWindow> get allOpenAppWindows => identical(desk, platform)
      ? openAppWindows
      : <DenialWindow>[...platform.openAppWindows, ...desk.openAppWindows];

  List<DenialWindow> get windows => platform.windows;
  List<DenialWindow> get openAppWindows => platform.openAppWindows;
  Map<int, DenialWindow> get openAppWindowsByObjectId =>
      platform.openAppWindowsByObjectId;
  List<DenialWindow> get positionedPopupSurfaces =>
      platform.positionedPopupSurfaces;
  List<DenialWindow> get layerSurfaces => platform.layerSurfaces;

  /// Denial's own overlay on top, such as the authentication prompt, which a
  /// phone shows above everything but the keyboard.
  DenialWindow? get systemOverlay {
    for (final surface in layerSurfaces.reversed) {
      if (surface.contentKind == DenialWindowContentKind.layerShellOverlay &&
          surface.appId.startsWith('dev.denial.') &&
          surface.geometry != null &&
          surface.surfaceLayers.isNotEmpty) {
        return surface;
      }
    }
    return null;
  }

  int get windowSnapshotSequence => platform.windowSnapshotSequence;
  bool get locked => platform.locked;

  final bool overviewVisible;
  final GestureDragPhase gesture;
  final bool quickSettingsVisible;

  /// A shade drag holds the shade past closed. The finger's position, which
  /// changes on every frame, is `ReferenceShellController.quickSettingsDrag`.
  final bool quickSettingsDragged;
  final bool quickSettingsDragActive;
  final bool edgePanelVisible;

  /// A keyboard drag holds the panel past closed. The finger's position,
  /// which changes on every frame, is `ReferenceShellController.edgePanelDrag`.
  final bool edgePanelDragged;
  final bool edgePanelDragActive;

  /// True while the user is dragging the keyboard's right-edge scroll strip.
  /// The scroll offset itself lives in
  /// `ReferenceShellController.edgePanelViewportScroll`.
  final bool edgePanelScrollActive;

  /// A portrait keyboard shows its shortcut keys in a row above the others;
  /// a landscape one always has them at its sides.
  final bool oskShortcuts;

  /// A swipe from the bottom edge brought the gesture pills back over a
  /// full-screen app, for a while: see [gesturePillsTucked].
  final bool gesturePillsRevealed;
  final bool lockLayerVisible;
  final int? foregroundObjectId;
  final int? launchingObjectId;
  final AppLaunchRequest? launchRequest;

  /// True while the foreground app is flying away to reveal home, so the
  /// fullscreen primary stage stays hidden until the transition resolves.
  final bool homeTransitionActive;

  /// App object IDs in stacking order, oldest first, frozen while a sequence
  /// of quick switches lasts. Each switch raises its target to the top, so
  /// the live order would only alternate between the two most recent apps.
  final List<int> appSwitchOrder;

  /// The shade is open or held partly open.
  bool get quickSettingsEngaged => quickSettingsVisible || quickSettingsDragged;

  /// The keyboard panel is open or held partly open.
  bool get edgePanelEngaged => edgePanelVisible || edgePanelDragged;

  ReferenceShellState copyWith({
    ShellState? platform,
    ShellState? desk,
    bool? overviewVisible,
    GestureDragPhase? gesture,
    bool? quickSettingsVisible,
    bool? quickSettingsDragged,
    bool? quickSettingsDragActive,
    bool? edgePanelVisible,
    bool? edgePanelDragged,
    bool? edgePanelDragActive,
    bool? edgePanelScrollActive,
    bool? oskShortcuts,
    bool? gesturePillsRevealed,
    bool? lockLayerVisible,
    int? foregroundObjectId,
    bool clearForegroundObjectId = false,
    int? launchingObjectId,
    bool clearLaunchingObjectId = false,
    AppLaunchRequest? launchRequest,
    bool clearLaunchRequest = false,
    bool? homeTransitionActive,
    List<int>? appSwitchOrder,
  }) {
    final nextPlatform = platform ?? this.platform;
    final nextForegroundObjectId = clearForegroundObjectId
        ? null
        : foregroundObjectId ?? this.foregroundObjectId;
    final nextLaunchRequest = clearLaunchRequest
        ? null
        : launchRequest ?? this.launchRequest;
    final sameOpenApps = identical(
      nextPlatform.openAppWindows,
      this.platform.openAppWindows,
    );
    final sameBehindPrimary =
        identical(nextPlatform.windows, this.platform.windows) &&
        nextForegroundObjectId == this.foregroundObjectId &&
        (nextLaunchRequest != null) == (this.launchRequest != null);
    return ReferenceShellState._(
      platform: nextPlatform,
      desk: desk ?? this.desk,
      overviewVisible: overviewVisible ?? this.overviewVisible,
      gesture: gesture ?? this.gesture,
      quickSettingsVisible: quickSettingsVisible ?? this.quickSettingsVisible,
      quickSettingsDragged: quickSettingsDragged ?? this.quickSettingsDragged,
      quickSettingsDragActive:
          quickSettingsDragActive ?? this.quickSettingsDragActive,
      edgePanelVisible: edgePanelVisible ?? this.edgePanelVisible,
      edgePanelDragged: edgePanelDragged ?? this.edgePanelDragged,
      edgePanelDragActive: edgePanelDragActive ?? this.edgePanelDragActive,
      edgePanelScrollActive:
          edgePanelScrollActive ?? this.edgePanelScrollActive,
      oskShortcuts: oskShortcuts ?? this.oskShortcuts,
      gesturePillsRevealed: gesturePillsRevealed ?? this.gesturePillsRevealed,
      lockLayerVisible: lockLayerVisible ?? this.lockLayerVisible,
      foregroundObjectId: nextForegroundObjectId,
      launchingObjectId: clearLaunchingObjectId
          ? null
          : launchingObjectId ?? this.launchingObjectId,
      launchRequest: nextLaunchRequest,
      homeTransitionActive: homeTransitionActive ?? this.homeTransitionActive,
      appSwitchOrder: appSwitchOrder ?? this.appSwitchOrder,
      deckCache: sameOpenApps ? _deckCache : _DeckCache(),
      behindPrimaryCache: sameBehindPrimary
          ? _behindPrimaryCache
          : _BehindPrimaryCache(),
    );
  }

  DenialWindow? get foregroundWindow {
    final window = windowByObjectId(foregroundObjectId);
    return window != null && window.isUserApp ? window : null;
  }

  DenialWindow? get launchingWindow {
    final window = windowByObjectId(launchingObjectId);
    return window != null && window.isUserApp ? window : null;
  }

  bool get launchTransitionActive => launchRequest != null;

  DenialWindow? get primaryWindow {
    if (launchTransitionActive) {
      return null;
    }

    return foregroundWindow;
  }

  /// The open apps the primary window opened over, the farthest first. A
  /// dialog Android runs in a task of its own shows them through its gaps.
  List<DenialWindow> get windowsBehindPrimary {
    final cached = _behindPrimaryCache.value;
    if (cached != null) return cached;
    var parent = primaryWindow?.transientParentObjectId;
    if (parent == null) {
      return _behindPrimaryCache.value = const <DenialWindow>[];
    }
    final behind = <DenialWindow>[];
    // Parents form a tree; the bound only guards a broken one.
    for (var depth = 0; parent != null && depth < 16; depth++) {
      final window = windowByObjectId(parent);
      if (window == null) break;
      if (window.isUserApp && !window.minimized) behind.add(window);
      parent = window.transientParentObjectId;
    }
    return _behindPrimaryCache.value = behind.isEmpty
        ? const <DenialWindow>[]
        : List<DenialWindow>.unmodifiable(behind.reversed);
  }

  /// The foreground app lays itself out around the on-screen keyboard
  /// (denial-insets-v1 keyboard inset), or deniald resizes it above the
  /// keyboard (`osk.resizeApps`), so the shell does not lift it.
  bool get primaryWindowHandlesKeyboard =>
      primaryWindow?.keyboardInset ?? false;

  /// The open keyboard's right-edge scroll strip, which lifts what the
  /// keyboard covers. An app in front that is laid out above the keyboard
  /// (its own insets, or resized with `osk.resizeApps`) has nothing under
  /// it, so the strip, its thumb and its input region are not there.
  bool get keyboardScrollStripVisible =>
      edgePanelVisible &&
      !(inputWindow != null &&
          primaryWindowHandlesKeyboard &&
          !quickSettingsEngaged);

  DenialWindow? get inputWindow {
    if (lockLayerVisible || launchTransitionActive || overviewVisible) {
      return null;
    }

    return primaryWindow;
  }

  /// The app on screen asked for full screen: the status bar steps aside,
  /// and its strip only pulls the shade down from the top edge.
  bool get statusBarHidden => inputWindow?.fullscreen ?? false;

  /// Over a full-screen app the gesture pills step aside with the status
  /// bar, as Android's immersive mode: touches at the bottom go to the app,
  /// a tap included, and a swipe up from the edge only brings the pills back
  /// ([gesturePillsRevealed]). A swipe on them then acts. With the keyboard
  /// open they stay.
  bool get gesturePillsTucked =>
      statusBarHidden && !gesturePillsRevealed && !edgePanelEngaged;

  /// What the system Back action acts on, in Android's order: the keyboard
  /// first, then Denial's own dialog, then the shade, then recents, then the
  /// foreground app.
  MobileBackTarget get backTarget {
    if (locked || lockLayerVisible || launchTransitionActive) {
      return MobileBackTarget.none;
    }
    if (edgePanelVisible) {
      return MobileBackTarget.keyboard;
    }
    if (systemOverlay != null) {
      return MobileBackTarget.systemOverlay;
    }
    if (quickSettingsEngaged) {
      return MobileBackTarget.shade;
    }
    if (overviewVisible) {
      return MobileBackTarget.overview;
    }
    return primaryWindow == null ? MobileBackTarget.none : MobileBackTarget.app;
  }

  int get openAppWindowCount => openAppWindows.length;

  /// The phone's apps as the deck shows them, one card each: a window opened
  /// over an open app, such as a dialog Android runs in a task of its own,
  /// rides on that app's card.
  List<DenialWindow> get deckApps =>
      _deckCache.deckApps(openAppWindows, openAppWindowsByObjectId);

  Map<int, DenialWindow> get deckAppsByObjectId =>
      _deckCache.deckAppsByObjectId(openAppWindows, openAppWindowsByObjectId);

  /// The app whose card shows window [objectId]: its farthest open parent,
  /// or itself.
  int? deckAppOf(int? objectId) =>
      _DeckCache.deckAppOf(openAppWindowsByObjectId, objectId);

  /// The windows riding on app [objectId]'s card, in stacking order.
  List<DenialWindow> deckWindowsOver(int objectId) =>
      deckWindowsByApp[objectId] ?? const <DenialWindow>[];

  /// The windows riding on each app's card, by app; empty while none does.
  Map<int, List<DenialWindow>> get deckWindowsByApp =>
      _deckCache.deckWindowsByApp(openAppWindows, openAppWindowsByObjectId);

  /// The window a card brings to the front: the newest one riding on it, so
  /// an app comes back with its dialog, or the app.
  DenialWindow? deckFocusOf(int objectId) =>
      deckWindowsOver(objectId).lastOrNull ??
      openAppWindowsByObjectId[objectId];

  /// A sideways swipe of the bottom gesture has an app to bring in.
  bool get canSwitchApps {
    // An opening app's flight holds the gesture.
    if (lockLayerVisible ||
        launchTransitionActive ||
        overviewVisible ||
        quickSettingsEngaged) {
      return false;
    }
    return deckApps.length > (foregroundWindow == null ? 0 : 1);
  }

  DenialWindow? adjacentOpenAppWindow(int direction) {
    final foreground = foregroundObjectId;
    final index = foreground == null ? -1 : appSwitchOrder.indexOf(foreground);
    if (index < 0) {
      return platform.adjacentAppWindow(foreground, direction);
    }
    final step = direction.sign;
    if (step == 0) {
      return null;
    }
    for (var i = index + step; i >= 0 && i < appSwitchOrder.length; i += step) {
      final window = openAppWindowsByObjectId[appSwitchOrder[i]];
      if (window != null) {
        return window;
      }
    }
    return null;
  }

  DenialWindow? windowByObjectId(int? objectId) =>
      platform.windowByObjectId(objectId);
  DenialWindow? windowByWindowId(int windowId) =>
      platform.windowByWindowId(windowId);
}

class _DeckCache {
  List<DenialWindow>? _deckApps;
  Map<int, DenialWindow>? _deckAppsByObjectId;
  Map<int, List<DenialWindow>>? _deckWindowsByApp;

  List<DenialWindow> deckApps(
    List<DenialWindow> openAppWindows,
    Map<int, DenialWindow> open,
  ) {
    final cached = _deckApps;
    if (cached != null) return cached;
    var hasRider = false;
    for (final window in openAppWindows) {
      if (open.containsKey(window.transientParentObjectId)) {
        hasRider = true;
        break;
      }
    }
    if (!hasRider) {
      return _deckApps = openAppWindows;
    }
    final apps = <DenialWindow>[];
    for (final window in openAppWindows) {
      if (!open.containsKey(window.transientParentObjectId)) {
        apps.add(window);
      }
    }
    return _deckApps = List<DenialWindow>.unmodifiable(apps);
  }

  Map<int, DenialWindow> deckAppsByObjectId(
    List<DenialWindow> openAppWindows,
    Map<int, DenialWindow> open,
  ) {
    final cached = _deckAppsByObjectId;
    if (cached != null) return cached;
    final apps = deckApps(openAppWindows, open);
    if (identical(apps, openAppWindows)) {
      return _deckAppsByObjectId = open;
    }
    return _deckAppsByObjectId = Map<int, DenialWindow>.unmodifiable({
      for (final window in apps) window.objectId: window,
    });
  }

  Map<int, List<DenialWindow>> deckWindowsByApp(
    List<DenialWindow> openAppWindows,
    Map<int, DenialWindow> open,
  ) {
    final cached = _deckWindowsByApp;
    if (cached != null) return cached;
    final apps = deckApps(openAppWindows, open);
    if (identical(apps, openAppWindows)) {
      return _deckWindowsByApp = const <int, List<DenialWindow>>{};
    }
    final appsById = deckAppsByObjectId(openAppWindows, open);
    final byApp = <int, List<DenialWindow>>{};
    for (final window in openAppWindows) {
      if (!open.containsKey(window.transientParentObjectId)) continue;
      final rootId = deckAppOf(open, window.objectId);
      if (rootId != null &&
          rootId != window.objectId &&
          appsById.containsKey(rootId)) {
        (byApp[rootId] ??= <DenialWindow>[]).add(window);
      }
    }
    if (byApp.isEmpty) {
      return _deckWindowsByApp = const <int, List<DenialWindow>>{};
    }
    return _deckWindowsByApp = Map<int, List<DenialWindow>>.unmodifiable({
      for (final entry in byApp.entries)
        entry.key: List<DenialWindow>.unmodifiable(entry.value),
    });
  }

  static int? deckAppOf(Map<int, DenialWindow> open, int? objectId) {
    if (objectId == null || !open.containsKey(objectId)) return null;
    var id = objectId;
    // Parents form a tree; the bound only guards a broken one.
    for (var depth = 0; depth < 16; depth++) {
      final parent = open[id]?.transientParentObjectId;
      if (parent == null || !open.containsKey(parent)) break;
      id = parent;
    }
    return id;
  }
}

class _BehindPrimaryCache {
  List<DenialWindow>? value;
}
