import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/foundation.dart' show ValueListenable, listEquals;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:denial_flutter_sdk/applications.dart'
    show homeWidgetRegionsProvider;
import 'package:denial_flutter_sdk/input.dart';
import 'package:denial_flutter_sdk/lifecycle.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/motion.dart' show ShellSprings;
import 'package:denial_flutter_sdk/platform.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/settings.dart' show shellSettingsProvider;

import 'app_deck.dart';
import 'mobile_split_state.dart';
import 'reference_shell_state.dart';
import 'input_deck.dart';
import 'left_app.dart';
import 'osk_shape.dart';
import 'over_lock_window.dart';
import 'phone_desk.dart';
import 'phone_desk_input.dart';
import 'reference_shell_metrics.dart';
import 'reference_shell_profile.dart';
import 'reference_input_layout_coordinator.dart';
import 'status_bar_height.dart';

final referenceShellProvider =
    NotifierProvider<ReferenceShellController, ReferenceShellState>(
      ReferenceShellController.new,
    );

/// Owns the reference desktop/mobile presentation over the shared native state.
/// It never registers another native window callback or creates another bridge.
class ReferenceShellController extends Notifier<ReferenceShellState>
    with NotifierLifecycle<ReferenceShellState> {
  late ShellController _platform;

  /// The bottom gesture's visual drag, axis-locked. It changes on every frame
  /// of a swipe, so the layers it moves listen to it directly and the shell
  /// state carries only its [ReferenceShellState.gesture] phase.
  ValueListenable<Offset> get gestureDrag => _gestureDrag;
  final _gestureDrag = ValueNotifier(Offset.zero);

  @override
  ReferenceShellState get state => super.state;

  /// The shade's position under the finger, from 0 closed to 1 open, while
  /// [ReferenceShellState.quickSettingsDragActive]. The shell state carries
  /// only [ReferenceShellState.quickSettingsDragged].
  ValueListenable<double> get quickSettingsDrag => _quickSettingsDrag;
  final _quickSettingsDrag = ValueNotifier(0.0);

  /// The keyboard panel's position under the finger, from 0 closed to 1 open,
  /// while [ReferenceShellState.edgePanelDragActive]. The shell state carries
  /// only [ReferenceShellState.edgePanelDragged].
  ValueListenable<double> get edgePanelDrag => _edgePanelDrag;
  final _edgePanelDrag = ValueNotifier(0.0);

  /// How far the keyboard stands above the view's bottom edge as it is drawn,
  /// in logical pixels: under the finger, and while its spring runs. What
  /// rides on the keyboard follows this. [edgePanelSink] is not in it.
  ValueListenable<double> get edgePanelExtent => _edgePanelExtent;
  final _edgePanelExtent = ValueNotifier(0.0);

  /// The keyboard panel's own layer reports [edgePanelExtent] here.
  void reportEdgePanelExtent(double extent) => _edgePanelExtent.value = extent;

  /// How far a sheet that slides away takes the keyboard down with it, in
  /// logical pixels. The keyboard counts as open until the sheet lets it go
  /// or [dismissEdgePanel] closes it; it goes back to 0 once it is closed.
  ValueListenable<double> get edgePanelSink => _edgePanelSink;
  final _edgePanelSink = ValueNotifier(0.0);

  void sinkEdgePanel(double pixels) => _edgePanelSink.value = pixels;

  /// How far the mobile viewport is lifted above the open keyboard by the
  /// right-edge scroll strip, in logical pixels. Moving layers listen to it
  /// directly; the shell state carries only
  /// [ReferenceShellState.edgePanelScrollActive].
  ValueListenable<double> get edgePanelViewportScroll =>
      _edgePanelViewportScroll;
  final _edgePanelViewportScroll = ValueNotifier(0.0);

  /// The keyboard panel's current open fraction, from 0 closed to 1 open.
  double get edgePanelProgress =>
      state.edgePanelVisible ? 1.0 : _edgePanelDrag.value;

  /// Live visual divider drag/settle state for mobile split views. Moving a
  /// split handle updates this notifier at 120 Hz and sends a single ratio
  /// update to the compositor on release.
  ValueListenable<MobileSplitDividerPreview?> get splitDividerPreview =>
      _splitDividerPreview;
  final _splitDividerPreview = ValueNotifier<MobileSplitDividerPreview?>(null);
  Timer? _splitDividerSettleTimer;

  /// The open apps as the bottom gesture, switching and recents move them.
  AppDeck get deck => _deck;
  late AppDeck _deck;

  /// A sideways swipe holds the row of apps.
  bool get holdsRow => _hold == _DeckHold.row;

  @override
  set state(ReferenceShellState value) {
    final previous = stateOrNull;
    final mobile =
        ref.read(effectiveShellPresentationProvider) ==
        ReferenceShellProfile.mobile;
    if (mobile) {
      _noteRecent(value);
    }
    super.state = value;
    if (mobile) {
      // However recents is left, its cards leave with it: whatever closes it
      // without moving the deck sends them home.
      if ((previous?.overviewVisible ?? false) &&
          !value.overviewVisible &&
          _deck.open.target > 0 &&
          !_deck.open.held) {
        _deck.homeward.settle(1, ShellSprings.appStrip);
      }
      _arrangeDeck();
      _minimizeLeftApp(previous, value);
    }
    // However a transition ends the gesture, an idle phase has no drag. The
    // drag follows the state, as its moving layers expect.
    if (value.gesture == GestureDragPhase.idle) {
      _gestureDrag.value = Offset.zero;
    }
    if (!value.quickSettingsDragged) {
      _quickSettingsDrag.value = 0.0;
    }
    if (!value.edgePanelDragged) {
      _edgePanelDrag.value = 0.0;
    }
  }

  /// Open deck cards from the one longest out of front to the one in front,
  /// or last there. Positive IDs are standalone windows; negative IDs are
  /// split groups (`-splitGroupId`).
  final List<int> _recent = <int>[];

  /// Last focused window objectId inside each split group, so reopening a
  /// split card restores focus to the pane the user last interacted with.
  final Map<int, int> _lastFocusedInSplit = <int, int>{};

  /// Returns the objectId of the pane the user last focused inside [groupId].
  int? lastFocusedWindowInSplit(int groupId) => _lastFocusedInSplit[groupId];

  ({
    int targetCardId,
    int targetFallbackCardId,
    int draggedCardId,
    int targetWindowId,
    int draggedWindowId,
    bool hideDraggedWhilePending,
    int? liftedSourceGroupId,
    int? liftedSurvivorId,
  })?
  _pendingJoinAnchor;

  Timer? _pendingJoinTimeout;

  /// Tile picked up out of a split card in Recents and detached live so the
  /// remaining card preview updates under the finger while held.
  ({int windowId, int sourceGroupId, int? survivorWindowId})? _liftedSplit;

  void _clearLiftedSplit() {
    _liftedSplit = null;
    if (_pendingJoinAnchor?.hideDraggedWhilePending == true) {
      _pendingJoinAnchor = null;
      _pendingJoinTimeout?.cancel();
      _pendingJoinTimeout = null;
    }
  }

  ({int windowId, int insertIndex, int sourceGroupId})?
  _pendingSeparatePlacement;

  void _noteRecent(ReferenceShellState next) {
    final open = next.deckCardsById;
    _recent.removeWhere((id) => !open.containsKey(id));
    final activeGroups = <int>{
      for (final card in next.deckCards)
        if (card.isSplit) card.splitGroupId,
    };
    _lastFocusedInSplit.removeWhere(
      (groupId, objectId) =>
          !activeGroups.contains(groupId) ||
          !next.openAppWindowsByObjectId.containsKey(objectId),
    );
    final frontCardId = next.deckCardIdOf(next.foregroundObjectId);
    if (frontCardId != null &&
        frontCardId < 0 &&
        next.foregroundObjectId != null) {
      final groupId = splitGroupIdFromCardId(frontCardId);
      if (groupId != null) {
        _lastFocusedInSplit[groupId] = next.foregroundObjectId!;
      }
    }
    if (frontCardId != null &&
        open.containsKey(frontCardId) &&
        _recent.lastOrNull != frontCardId) {
      _recent
        ..remove(frontCardId)
        ..add(frontCardId);
    }
  }

  /// The open deck cards from least to most recently in front. Cards never in
  /// front come first, in the compositor's order.
  List<int> _recencyOrder() {
    final rank = {for (final (index, id) in _recent.indexed) id: index};
    final cards = [for (final card in state.deckCards) card.id];
    return [
      for (final id in cards)
        if (!rank.containsKey(id)) id,
      for (final id in _recent)
        if (state.deckCardsById.containsKey(id)) id,
    ];
  }

  /// Apps kept running behind a window opened over them, such as their
  /// dialog; see [leaveApps].
  Set<int> _heldBehind = const <int>{};

  /// On the phone, an app (or split group) the user left, by going home or for
  /// another card, is minimized: Denial suspends it, stops its frames and keeps
  /// showing its last one. Siblings inside the active split group stay live
  /// together; leaving the split pauses every pane in it.
  void _minimizeLeftApp(
    ReferenceShellState? previous,
    ReferenceShellState next,
  ) {
    if (ref.read(effectiveShellPresentationProvider) !=
        ReferenceShellProfile.mobile) {
      _heldBehind = const <int>{};
      return;
    }
    final windows = next.openAppWindowsByObjectId;
    final previousSplit =
        previous?.activeSplitWindows ?? const <DenialWindow>[];
    final nextSplit = next.activeSplitWindows;
    if (_liftedSplit != null ||
        _pendingJoinAnchor?.hideDraggedWhilePending == true) {
      if (previousSplit.isNotEmpty) {
        _heldBehind = <int>{
          ..._heldBehind,
          for (final window in previousSplit) window.objectId,
        };
      }
      return;
    }
    if (previousSplit.isEmpty && nextSplit.isEmpty) {
      final left = leaveApps(
        previous: previous?.foregroundObjectId,
        front: next.foregroundObjectId,
        held: _heldBehind,
        parentOf: (id) => windows[id]?.transientParentObjectId,
      );
      _heldBehind = left.held;
      for (final id in left.minimize) {
        final window = windows[id];
        if (window == null || window.minimized) continue;
        _bridge.minimizeWindow(window);
      }
      return;
    }

    final activeIds = <int>{
      for (final window in nextSplit) window.objectId,
      ?next.foregroundObjectId,
    };
    final ancestors = <int>{};
    var parent = next.foregroundObjectId == null
        ? null
        : windows[next.foregroundObjectId]?.transientParentObjectId;
    for (var depth = 0; parent != null && depth < 16; depth++) {
      activeIds.add(parent);
      ancestors.add(parent);
      parent = windows[parent]?.transientParentObjectId;
    }
    final candidates = <int>{
      for (final window in previousSplit) window.objectId,
      ?previous?.foregroundObjectId,
      ..._heldBehind,
    };
    final nextHeld = <int>{};
    for (final id in candidates) {
      if (activeIds.contains(id)) {
        if (ancestors.contains(id) && id != next.foregroundObjectId) {
          nextHeld.add(id);
        }
        continue;
      }
      final window = windows[id];
      if (window == null || window.minimized) continue;
      _bridge.minimizeWindow(window);
    }
    _heldBehind = nextHeld;
  }

  @override
  ReferenceShellState build() {
    _bridge = ref.watch(denialBridgeProvider);
    final platform = ref.read(shellControllerProvider);
    _platform = ref.read(shellControllerProvider.notifier);
    _deck = ref.read(appDeckProvider);
    _deck.presenting.addListener(_deckPresentingChanged);
    _resetBuildFields();
    _buildGeneration = beginBuildGeneration();
    final generation = _buildGeneration;
    ref.listen<bool>(
      inputDeckProvider.select((deck) => deck.activeOutput != null),
      (_, active) {
        if (active && !state.locked) closeEdgePanel();
      },
    );
    ref.listen<ShellState>(shellControllerProvider, (_, next) {
      if (isBuildGenerationActive(generation)) _synchronizePlatform(next);
    });
    ref.listen<PhoneDeskLayout?>(phoneDeskProvider, (_, _) {
      if (isBuildGenerationActive(generation)) {
        _inputLayoutCoordinator.invalidate();
        _synchronizePlatform(ref.read(shellControllerProvider));
      }
    });
    ref.listen<ReferenceShellProfile>(effectiveShellPresentationProvider, (
      _,
      next,
    ) {
      if (!isBuildGenerationActive(generation)) return;
      if (next == ReferenceShellProfile.mobile) {
        _noteRecent(state);
        _arrangeDeck();
      } else {
        _heldBehind = const <int>{};
      }
    });
    _textInputStateSubscription = _bridge.textInputStates.listen((input) {
      if (isBuildGenerationActive(generation)) _handleTextInputState(input);
    });
    cancelOnDispose(
      _bridge.launchEnds.listen((end) {
        if (isBuildGenerationActive(generation)) {
          _launchEnded(end.requestId, failed: end.failed);
        }
      }),
    );
    ref.onDispose(() {
      _deck.presenting.removeListener(_deckPresentingChanged);
      _automaticSoftwareKeyboardCloseTimer?.cancel();
      _automaticSoftwareKeyboardCloseTimer = null;
      _launchRequestTimer?.cancel();
      _launchRequestTimer = null;
      _appSwitchOrderTimer?.cancel();
      _appSwitchOrderTimer = null;
      _gesturePillsTuckTimer?.cancel();
      _gesturePillsTuckTimer = null;
      _statusBarTuckTimer?.cancel();
      _statusBarTuckTimer = null;
      _splitDividerSettleTimer?.cancel();
      _splitDividerSettleTimer = null;
      _splitDividerPreview.dispose();
      unawaited(_textInputStateSubscription?.cancel());
      _textInputStateSubscription = null;
    });
    final initial = ReferenceShellState.initial(platform);
    final (phone, desk) = _splitByScreen(
      platform,
      previousPhone: platform,
      previousDesk: platform,
    );
    return initial.copyWith(platform: phone, desk: desk);
  }

  /// Splits the native windows between the phone and the desks while they
  /// share the session; otherwise both see them all. The phone keeps its own
  /// foreground while a desk window has the native focus, and a desk shows
  /// none while the phone has it.
  (ShellState, ShellState) _splitByScreen(
    ShellState next, {
    required ShellState previousPhone,
    required ShellState previousDesk,
  }) {
    final split = ref.read(phoneDeskProvider);
    if (split == null) return (next, next);
    final phoneWindows = <DenialWindow>[];
    final deskWindows = <DenialWindow>[];
    for (final window in next.windows) {
      (split.onDesk(window) ? deskWindows : phoneWindows).add(window);
    }
    final phoneLayers = <DenialWindow>[];
    final deskLayers = <DenialWindow>[];
    for (final surface in next.layerSurfaces) {
      (split.onDesk(surface) ? deskLayers : phoneLayers).add(surface);
    }
    final foreground = next.windowByObjectId(next.foregroundObjectId);
    final foregroundOnDesk = foreground != null && split.onDesk(foreground);
    // The phone's own app, while it is still on the phone.
    final phoneForeground =
        phoneWindows.any(
          (window) => window.objectId == previousPhone.foregroundObjectId,
        )
        ? previousPhone.foregroundObjectId
        : null;
    final phoneGroupIds = <int>{
      for (final window in phoneWindows)
        if (window.inSplitGroup) window.splitGroupId,
    };
    final phoneDividers = next.splitDividers.isEmpty
        ? const <DenialSplitDivider>[]
        : <DenialSplitDivider>[
            for (final divider in next.splitDividers)
              if (phoneGroupIds.contains(divider.groupId)) divider,
          ];
    final phone = next.copyWith(
      windows: _sameWindows(previousPhone.windows, phoneWindows),
      layerSurfaces: _sameWindows(previousPhone.layerSurfaces, phoneLayers),
      splitDividers: _sameSplitDividers(
        previousPhone.splitDividers,
        phoneDividers,
      ),
      foregroundObjectId: foregroundOnDesk
          ? phoneForeground
          : next.foregroundObjectId,
      clearForegroundObjectId: foregroundOnDesk && phoneForeground == null,
      // A desk window's activation is not the phone's.
      activationRevision: foregroundOnDesk
          ? previousPhone.activationRevision
          : next.activationRevision,
    );
    final desk = next.copyWith(
      windows: _sameWindows(previousDesk.windows, deskWindows),
      layerSurfaces: _sameWindows(previousDesk.layerSurfaces, deskLayers),
      splitDividers: previousDesk.splitDividers.isEmpty
          ? previousDesk.splitDividers
          : const <DenialSplitDivider>[],
      clearForegroundObjectId: !foregroundOnDesk,
    );
    return (phone, desk);
  }

  static List<DenialSplitDivider> _sameSplitDividers(
    List<DenialSplitDivider> previous,
    List<DenialSplitDivider> next,
  ) {
    if (previous.length != next.length) return next;
    for (var index = 0; index < next.length; index++) {
      if (previous[index] != next[index]) return next;
    }
    return previous;
  }

  /// [next], or [previous] when it holds the same windows, so listeners
  /// comparing identity see no change.
  static List<DenialWindow> _sameWindows(
    List<DenialWindow> previous,
    List<DenialWindow> next,
  ) {
    if (previous.length != next.length) return next;
    for (var index = 0; index < next.length; index++) {
      if (!identical(previous[index], next[index])) return next;
    }
    return previous;
  }

  /// Whether [window] sits on a desk beside the phone.
  bool _onDesk(DenialWindow window) =>
      ref.read(phoneDeskProvider)?.onDesk(window) ?? false;

  // Large enough that the vertical swipe tracks the finger across the whole
  // screen (the home/recents hero needs the real travel, not a capped value).
  static const double _gestureVisualDistance = 1600.0;
  static const double _gestureHorizontalVisualDistance = 4096.0;
  static const double _gestureAxisLockDistance = 14.0;
  static const double _gestureAxisLockRatio = 1.18;
  static const double _switchDistance = 82.0;
  static const double _switchFlickVelocity = 720.0;
  static const double _quickSettingsOpenDistance = 126.0;
  static const double _quickSettingsFlickVelocity = 520.0;
  static const double _edgePanelFlickVelocity = 400.0;
  static const Duration _launchRequestTimeout = Duration(seconds: 15);

  /// How long a launch whose program ended well waits for an instance that
  /// ran before to open the window.
  static const Duration _launchEndGrace = Duration(seconds: 3);

  /// How long a quick-switch order outlives its last switch, as on Android.
  static const Duration _appSwitchOrderHold = Duration(seconds: 5);
  static const Duration _automaticSoftwareKeyboardCloseGrace = Duration(
    milliseconds: 24,
  );

  late DenialBridge _bridge;
  late int _buildGeneration;
  late ReferenceInputLayoutCoordinator _inputLayoutCoordinator;
  Offset _rawGestureDrag = Offset.zero;
  Offset _gestureLockOrigin = Offset.zero;
  _GestureAxis _gestureAxis = _GestureAxis.undecided;

  /// What the bottom gesture's finger holds of the deck.
  _DeckHold _hold = _DeckHold.none;

  /// The held lift began on an app, not on home.
  bool _holdFromApp = false;

  /// The row's ends for the finger that holds it.
  double _rowLow = 0;
  double _rowHigh = 0;

  /// The held lift caught the apps in visible motion, such as a card still
  /// opening or a switch still sliding: recents then opens around the app
  /// they were heading for.
  bool _liftCaught = false;

  /// Apps dismissed from recents whose windows have not closed yet.
  final Set<int> _dismissedIds = <int>{};
  bool _quickSettingsDragStartedOpen = false;
  bool _quickSettingsDragMoved = false;
  double _quickSettingsReleaseVelocity = 0;

  /// Vertical velocity, in logical pixels per second, with which the last
  /// open or close of the shade was released; zero when nothing was flung.
  /// The shade continues its settle spring from it.
  double get quickSettingsReleaseVelocity => _quickSettingsReleaseVelocity;

  bool _shadeOpensNotifications = false;

  bool? _shadeDragPage;

  /// The page a drag about to open the shade asks for: its notifications
  /// when [notifications], else its quick settings.
  void requestShadePage({required bool notifications}) =>
      _shadeDragPage = notifications;

  /// [requestShadePage]'s request, true for notifications, if one waits;
  /// asking clears it.
  bool? takeShadePageRequest() {
    final requested = _shadeDragPage;
    _shadeDragPage = null;
    return requested;
  }

  /// Whether the shade opening now asked for its notification page; asking
  /// clears it.
  bool takeNotificationPageRequest() {
    final requested = _shadeOpensNotifications;
    _shadeOpensNotifications = false;
    return requested;
  }

  double _gestureReleaseVelocity = 0;

  /// Vertical velocity, in logical pixels per second, with which the bottom
  /// gesture last opened recents or was cancelled; zero for other changes.
  /// Recents continues its settle spring from it.
  double get gestureReleaseVelocity => _gestureReleaseVelocity;
  bool _edgePanelDragStartedOpen = false;
  bool _edgePanelDragMoved = false;

  /// A finger moves the keyboard. It lets go when the keyboard closes under
  /// it: what the finger still does then moves nothing.
  bool _edgePanelDragHeld = false;
  int? _edgePanelDismissalSerial;
  DenialTextInputState? _lastTextInput;
  int _nextLaunchRequestId = 1;
  Timer? _launchRequestTimer;
  Timer? _appSwitchOrderTimer;

  /// A phone or tablet opens the keyboard for a text field by itself, and so
  /// does any device while it shows the phone's shell.
  bool get _automaticSoftwareKeyboard =>
      ref.read(referenceShellProfileProvider) == ReferenceShellProfile.mobile ||
      ref.read(effectiveShellPresentationProvider) ==
          ReferenceShellProfile.mobile;

  /// The keyboard's own Super moves the focus: alone it opens the
  /// applications, with Tab it switches windows. The keyboard stays open
  /// across that, while it holds Super and this long after it lets go.
  static const Duration _keyboardSuperFocusHold = Duration(milliseconds: 500);
  bool _keyboardSuperHeld = false;
  final Stopwatch _keyboardSuperReleased = Stopwatch();

  void noteKeyboardSuper(bool held) {
    _keyboardSuperHeld = held;
    _keyboardSuperReleased.reset();
    if (held) {
      _keyboardSuperReleased.stop();
    } else {
      _keyboardSuperReleased.start();
    }
  }

  bool get _keyboardSuperMovesFocus =>
      _keyboardSuperHeld ||
      (_keyboardSuperReleased.isRunning &&
          _keyboardSuperReleased.elapsed < _keyboardSuperFocusHold);
  final Set<String> _legacyTextInputAppIds = <String>{};
  final Set<String> _backgroundLaunchAppIds = <String>{};
  Timer? _automaticSoftwareKeyboardCloseTimer;
  StreamSubscription<DenialTextInputState>? _textInputStateSubscription;

  /// How long gesture pills or a status bar brought back over a full-screen
  /// app wait, untouched, before they step aside again.
  static const Duration _fullscreenRevealTime = Duration(seconds: 3);
  Timer? _gesturePillsTuckTimer;
  Timer? _statusBarTuckTimer;

  void _resetBuildFields() {
    _lastTextInput = null;
    _edgePanelDismissalSerial = null;
    _automaticSoftwareKeyboardCloseTimer?.cancel();
    _automaticSoftwareKeyboardCloseTimer = null;
    unawaited(_textInputStateSubscription?.cancel());
    _textInputStateSubscription = null;
    _inputLayoutCoordinator = ReferenceInputLayoutCoordinator(_bridge);
    _rawGestureDrag = Offset.zero;
    _gestureLockOrigin = Offset.zero;
    _gestureAxis = _GestureAxis.undecided;
    _hold = _DeckHold.none;
    _liftCaught = false;
    _dismissedIds.clear();
    _recent.clear();
    _lastFocusedInSplit.clear();
    _pendingJoinAnchor = null;
    _pendingJoinTimeout?.cancel();
    _pendingJoinTimeout = null;
    _liftedSplit = null;
    _pendingSeparatePlacement = null;
    _splitDividerSettleTimer?.cancel();
    _splitDividerSettleTimer = null;
    _splitDividerPreview.value = null;
    _heldBehind = const <int>{};
    _quickSettingsDragStartedOpen = false;
    _quickSettingsDragMoved = false;
    _edgePanelDragStartedOpen = false;
    _edgePanelDragMoved = false;
    _edgePanelDragHeld = false;
    _edgePanelDrag.value = 0.0;
    _edgePanelViewportScroll.value = 0.0;
    _nextLaunchRequestId = 1;
    _launchRequestTimer = null;
    _appSwitchOrderTimer?.cancel();
    _appSwitchOrderTimer = null;
    _gesturePillsTuckTimer?.cancel();
    _gesturePillsTuckTimer = null;
    _statusBarTuckTimer?.cancel();
    _statusBarTuckTimer = null;
    _legacyTextInputAppIds.clear();
    _backgroundLaunchAppIds.clear();
  }

  void _handleTextInputState(DenialTextInputState input) {
    final previous = _lastTextInput;
    _lastTextInput = input;
    if (previous != null &&
        previous.active == input.active &&
        previous.inputPanelVisible == input.inputPanelVisible &&
        previous.legacy == input.legacy &&
        previous.activationSerial == input.activationSerial) {
      return;
    }
    if (!_automaticSoftwareKeyboard) {
      return;
    }
    // Text fields on a desk take the desk's keyboard, never the phone's.
    if (state.desk.foregroundObjectId != null &&
        ref.read(phoneDeskProvider) != null) {
      return;
    }
    if (input.inputPanelVisible) {
      final foregroundAppId = AppLaunchRequest.normalizeAppId(
        state.foregroundWindow?.appId ?? '',
      );
      if (input.legacy && !_legacyTextInputAppIds.contains(foregroundAppId)) {
        closeEdgePanel();
        return;
      }
      _automaticSoftwareKeyboardCloseTimer?.cancel();
      _automaticSoftwareKeyboardCloseTimer = null;
      openEdgePanel();
    } else {
      // Flutter retires the old TextInputClient just before registering the
      // next one during a field-to-field focus transfer. Preserve the panel
      // across that short protocol gap; a replacement editor cancels this
      // close before any visible keyboard motion begins.
      _automaticSoftwareKeyboardCloseTimer?.cancel();
      _automaticSoftwareKeyboardCloseTimer = null;
      if (_keyboardSuperMovesFocus) {
        return;
      }
      final generation = _buildGeneration;
      _automaticSoftwareKeyboardCloseTimer = Timer(
        _automaticSoftwareKeyboardCloseGrace,
        () {
          _automaticSoftwareKeyboardCloseTimer = null;
          if (isBuildGenerationActive(generation) &&
              !_keyboardSuperMovesFocus) {
            closeEdgePanel();
          }
        },
      );
    }
  }

  void registerLegacyTextInputAppIds(Iterable<String> appIds) {
    _legacyTextInputAppIds.addAll(
      appIds
          .map(AppLaunchRequest.normalizeAppId)
          .where((identity) => identity.isNotEmpty),
    );
  }

  void lock() {
    _platform.lock();
  }

  /// Turns the screen off as the power button does: the compositor locks
  /// as it would for the button, and beside a desk only the phone goes dark.
  void blankDisplays() {
    _platform.blankDisplays();
  }

  void requestUnlock() {
    _platform.requestUnlock();
  }

  /// Moves an app from the phone to the first desk. It leaves the phone's
  /// deck; recents stays open for the next one.
  void moveToDesk(DenialWindow window) {
    final split = ref.read(phoneDeskProvider);
    if (split == null) return;
    _bridge.moveWindowToOutput(window, monitorId: split.desks.first.monitorId);
  }

  /// Brings an app from a desk to the phone, in front.
  void sendToPhone(DenialWindow window) {
    final split = ref.read(phoneDeskProvider);
    if (split == null) return;
    _bridge.moveWindowToOutput(window, monitorId: split.phone.monitorId);
  }

  void completeUnlockTransition() {
    if (state.locked || !state.lockLayerVisible) {
      return;
    }

    _inputLayoutCoordinator.invalidate();
    state = state.copyWith(lockLayerVisible: false);
  }

  ReferenceShellState _resetSecurePresentationState(
    ReferenceShellState current,
  ) {
    _endFingerGesture();
    _deck.halt();
    _quickSettingsDragStartedOpen = false;
    _quickSettingsDragMoved = false;
    _edgePanelDragStartedOpen = false;
    _edgePanelDragMoved = false;
    _edgePanelDragHeld = false;
    _edgePanelDrag.value = 0.0;
    _edgePanelViewportScroll.value = 0.0;
    _launchRequestTimer?.cancel();
    _launchRequestTimer = null;
    _appSwitchOrderTimer?.cancel();
    _appSwitchOrderTimer = null;
    _pendingJoinTimeout?.cancel();
    _pendingJoinTimeout = null;
    _pendingJoinAnchor = null;
    _liftedSplit = null;
    _pendingSeparatePlacement = null;
    cancelSplitDividerPreview();

    return current.copyWith(
      lockLayerVisible: true,
      appSwitchOrder: const <int>[],
      overviewVisible: false,
      gesture: GestureDragPhase.idle,
      quickSettingsVisible: false,
      quickSettingsDragged: false,
      quickSettingsDragActive: false,
      edgePanelVisible: false,
      edgePanelDragged: false,
      edgePanelDragActive: false,
      edgePanelScrollActive: false,
      homeTransitionActive: false,
      clearLaunchingObjectId: true,
      clearLaunchRequest: true,
    );
  }

  void _synchronizePlatform(ShellState native) {
    final previous = state.platform;
    final (platform, desk) = _splitByScreen(
      native,
      previousPhone: previous,
      previousDesk: state.desk,
    );
    final windowsChanged =
        !identical(previous.windows, platform.windows) ||
        !identical(previous.layerSurfaces, platform.layerSurfaces) ||
        !identical(previous.splitDividers, platform.splitDividers);
    var next = state.copyWith(platform: platform, desk: desk);
    _reconcileSplitDividerPreview(platform.splitDividers);
    if (previous.locked != platform.locked) {
      next = _resetSecurePresentationState(next);
    }
    DenialWindow? launchWindowToFocus;
    if (windowsChanged) {
      (next, launchWindowToFocus) = _reconcileWindowSnapshotState(next);
    }
    if (previous.activationRevision != platform.activationRevision) {
      final window = platform.foregroundWindow;
      if (window != null) {
        next = _applyNativeWindowActivated(next, window.windowId);
      }
    }
    state = next;
    if (launchWindowToFocus != null) {
      _platform.focusWindow(launchWindowToFocus);
    }
  }

  (ReferenceShellState, DenialWindow?) _reconcileWindowSnapshotState(
    ReferenceShellState current,
  ) {
    var next = current;
    final open = next.openAppWindowsByObjectId;
    final openCards = next.deckCardsById;
    if (_liftedSplit case final lifted?
        when !open.containsKey(lifted.windowId)) {
      _liftedSplit = null;
    }
    _dismissedIds.removeWhere((id) {
      if (open.containsKey(id) || openCards.containsKey(id)) return false;
      _deck.left(id);
      return true;
    });
    if (_deck.presenting.value) {
      final (order, focusCardId) = _presentedOrderWithFocus(next);
      _deck.reorder(order, ShellSprings.appStrip);
      if (focusCardId != null && !_deck.row.held) {
        final focusIndex = _deck.indexOf(focusCardId);
        if (focusIndex != null) {
          _deck.row.settle(focusIndex.toDouble(), ShellSprings.appStrip);
        }
      }
    }
    if (!_appSwitchOrderMatchesOpenApps(next)) {
      _appSwitchOrderTimer?.cancel();
      _appSwitchOrderTimer = null;
      if (next.appSwitchOrder.isNotEmpty) {
        next = next.copyWith(appSwitchOrder: const <int>[]);
      }
    }
    final request = next.launchRequest;
    final launchWindow = request == null
        ? null
        : _matchingLaunchWindow(next, next.windows, request);
    if (launchWindow != null) {
      final shouldActivate = next.launchingObjectId != launchWindow.objectId;
      // A gesture holding the opening card keeps holding it.
      next = next.copyWith(
        overviewVisible: false,
        quickSettingsDragActive: false,
        edgePanelVisible: false,
        edgePanelDragged: false,
        edgePanelDragActive: false,
        edgePanelScrollActive: false,
        foregroundObjectId: launchWindow.objectId,
        launchingObjectId: launchWindow.objectId,
      );
      return (next, shouldActivate ? launchWindow : null);
    }
    final clearForeground =
        next.foregroundObjectId != null &&
        next.windowByObjectId(next.foregroundObjectId) == null;
    final clearLaunching =
        next.launchingObjectId != null &&
        next.windowByObjectId(next.launchingObjectId) == null;
    if (clearForeground || clearLaunching) {
      next = next.copyWith(
        clearForegroundObjectId: clearForeground,
        clearLaunchingObjectId: clearLaunching,
      );
    }
    return (next, null);
  }

  DenialWindow? _matchingLaunchWindow(
    ReferenceShellState current,
    List<DenialWindow> windows,
    AppLaunchRequest request,
  ) {
    final boundObjectId = current.launchingObjectId;
    if (boundObjectId != null) {
      for (final window in windows) {
        if (window.objectId == boundObjectId && request.matchesWindow(window)) {
          return window;
        }
      }
    }

    for (final window in windows) {
      if (request.matchesWindow(window)) {
        return window;
      }
    }
    return null;
  }

  int? beginAppLaunch({
    required String appName,
    required String? iconPath,
    required Iterable<String> expectedAppIds,
    Rect? sourceRect,
    String? sourceItemId,
  }) {
    return _beginLauncherTransition(
      appName: appName,
      iconPath: iconPath,
      expectedAppIds: expectedAppIds,
      sourceRect: sourceRect,
      sourceItemId: sourceItemId,
    );
  }

  /// Focuses an already-open application through the same coherent launcher
  /// transition used for a newly-created application window, including apps
  /// living inside a mobile split group.
  int? activateAppFromLauncher({
    required DenialWindow window,
    required String appName,
    required String? iconPath,
    Rect? sourceRect,
    String? sourceItemId,
  }) {
    if (!window.isUserApp) {
      return null;
    }
    return _beginLauncherTransition(
      appName: appName,
      iconPath: iconPath,
      expectedAppIds: <String>[window.appId],
      targetWindow: window,
      sourceRect: sourceRect,
      sourceItemId: sourceItemId,
    );
  }

  int? _beginLauncherTransition({
    required String appName,
    required String? iconPath,
    required Iterable<String> expectedAppIds,
    DenialWindow? targetWindow,
    Rect? sourceRect,
    String? sourceItemId,
  }) {
    if (state.lockLayerVisible || state.launchRequest != null) {
      return null;
    }

    final requestId = _nextLaunchRequestId++;
    final request = AppLaunchRequest(
      requestId: requestId,
      appName: appName,
      iconPath: iconPath,
      expectedAppIds: expectedAppIds,
      existingObjectIds: state.openAppWindows.map((window) => window.objectId),
      targetObjectId: targetWindow?.objectId,
      sourceRect: sourceRect,
      sourceItemId: sourceItemId,
    );

    _endFingerGesture();
    _releaseAppSwitchOrder();
    _limitLaunch(requestId, _launchRequestTimeout);

    state = state.copyWith(
      launchRequest: request,
      foregroundObjectId: targetWindow?.objectId,
      launchingObjectId: targetWindow?.objectId,
      clearLaunchingObjectId: targetWindow == null,
      overviewVisible: false,
      gesture: GestureDragPhase.idle,
      quickSettingsVisible: false,
      quickSettingsDragged: false,
      quickSettingsDragActive: false,
      edgePanelVisible: false,
      edgePanelDragged: false,
      edgePanelDragActive: false,
      edgePanelScrollActive: false,
      homeTransitionActive: false,
    );
    if (targetWindow != null) {
      _clearLiftedSplit();
      _backgroundLaunchAppIds.remove(
        AppLaunchRequest.normalizeAppId(targetWindow.appId),
      );
      _platform.focusWindow(targetWindow);
    }
    return requestId;
  }

  void _limitLaunch(int requestId, Duration limit) {
    _launchRequestTimer?.cancel();
    final generation = _buildGeneration;
    _launchRequestTimer = Timer(limit, () {
      if (isBuildGenerationActive(generation)) {
        failAppLaunch(requestId);
      }
    });
  }

  /// The program of launch [requestId] ended: see [DenialBridge.launchEnds].
  void _launchEnded(int requestId, {required bool failed}) {
    if (state.launchRequest?.requestId != requestId) {
      return;
    }
    if (failed) {
      failAppLaunch(requestId);
    } else {
      _limitLaunch(requestId, _launchEndGrace);
    }
  }

  void failAppLaunch(int requestId) {
    if (state.launchRequest?.requestId != requestId) {
      return;
    }
    _launchRequestTimer?.cancel();
    _launchRequestTimer = null;
    state = state.copyWith(
      clearLaunchRequest: true,
      clearLaunchingObjectId: true,
    );
  }

  /// Opens recents, continuing [releaseVelocity] (logical pixels per second,
  /// negative upward). Out of an app, the app settles into its card and the
  /// previous app comes to the centre; from home, the cards slide in from
  /// beside the screen.
  void openOverview({double releaseVelocity = 0}) {
    _releaseAppSwitchOrder();
    if (state.overviewVisible) {
      resetGestureDrag(releaseVelocity: releaseVelocity);
    } else {
      _gestureReleaseVelocity = releaseVelocity;
      final rate = _openRate(releaseVelocity);
      if (_hold == _DeckHold.none) _finishNearRest();
      final caught = _hold == _DeckHold.open
          ? _liftCaught
          : _deck.presenting.value;
      final front = _deck.indexOf(state.deckCardIdOf(state.foregroundObjectId));
      _endFingerGesture();
      if (front == null) _takeFromHome(lift: true);
      if (front == null && !_deck.presenting.value) _deck.enterFromHome();
      // Velocity away from the target would first carry the cards back.
      final toward = rate > 0 ? rate : 0.0;
      // From home recents slides in; out of an app the app shrinks into it.
      final slides = _deck.homeward.value > 0;
      _deck.open.settle(
        1,
        ShellSprings.recentsOpen,
        velocity: slides ? 0 : toward,
      );
      _deck.homeward.settle(
        0,
        ShellSprings.recentsOpen,
        velocity: slides ? -toward : 0,
      );
      _deck.attached.settle(1, ShellSprings.appStrip);
      // Out of an app the previous app comes to the middle; otherwise the
      // row settles on the card nearest, never on home.
      final last = _deck.length - 1;
      final row = _deck.row;
      final target = front != null && !caught
          ? (front > 0 ? front - 1 : math.min(last, front + 1))
          : row.target.round().clamp(0, math.max(0, last));
      if (last >= 0 && row.target != target) {
        row.settle(target.toDouble(), ShellSprings.recentsOpen);
      }
      state = state.copyWith(
        overviewVisible: true,
        homeTransitionActive: false,
        gesture: GestureDragPhase.idle,
        quickSettingsVisible: false,
        quickSettingsDragged: false,
        quickSettingsDragActive: false,
        edgePanelVisible: false,
        edgePanelDragged: false,
        edgePanelDragActive: false,
        edgePanelScrollActive: false,
      );
    }
  }

  /// Begins the transition home. The app in front flies from wherever the
  /// deck has it into its home icon, continuing [releaseVelocity] (logical
  /// pixels per second, negative upward), and the flight then calls
  /// [completeHomeTransition]. A launch still in progress shrinks back into
  /// its icon instead.
  void goHome({double releaseVelocity = 0}) {
    if (state.homeTransitionActive) {
      resetGestureDrag(releaseVelocity: releaseVelocity);
      return;
    }
    _gestureReleaseVelocity = releaseVelocity;
    _releaseAppSwitchOrder();
    // A flick too quick for the deck to follow still leaves at its speed.
    final rate = _hold == _DeckHold.open || !_deck.open.moving
        ? _openRate(releaseVelocity)
        : _deck.open.velocity;
    _endFingerGesture();
    final launchRequest = state.launchRequest;
    if (launchRequest != null) {
      _launchRequestTimer?.cancel();
      _launchRequestTimer = null;
      _backgroundLaunchAppIds.addAll(launchRequest.expectedAppIds);
      state = state.copyWith(
        clearLaunchRequest: true,
        clearLaunchingObjectId: true,
        clearForegroundObjectId: true,
        homeTransitionActive: false,
        overviewVisible: false,
        gesture: GestureDragPhase.idle,
        quickSettingsVisible: false,
        quickSettingsDragged: false,
        quickSettingsDragActive: false,
        edgePanelVisible: false,
        edgePanelDragged: false,
        edgePanelDragActive: false,
        edgePanelScrollActive: false,
      );
      return;
    }
    // The app (or split group) in front flies into its icon from wherever the
    // deck has it, with any window riding on its card; the rest of the deck
    // settles away.
    final frontCardId = state.deckCardIdOf(state.foregroundObjectId);
    if (frontCardId != null) _deck.sendHome(frontCardId, openRate: rate);
    _deck.open.settle(
      0,
      ShellSprings.recentsClose,
      velocity: rate < 0 ? rate : 0,
    );
    // Clear the foreground now so home shows immediately beneath the flying
    // app.
    state = state.copyWith(
      homeTransitionActive: true,
      overviewVisible: false,
      gesture: GestureDragPhase.idle,
      quickSettingsVisible: false,
      quickSettingsDragged: false,
      quickSettingsDragActive: false,
      edgePanelVisible: false,
      edgePanelDragged: false,
      edgePanelDragActive: false,
      edgePanelScrollActive: false,
      clearForegroundObjectId: true,
    );
  }

  void completeHomeTransition() {
    if (!state.homeTransitionActive) {
      return;
    }
    state = state.copyWith(homeTransitionActive: false);
  }

  /// Closes recents for home: the cards slide out beside the screen.
  void closeOverview() {
    _clearLiftedSplit();
    if (state.overviewVisible) {
      _endFingerGesture();
      _deck.homeward.settle(1, ShellSprings.appStrip);
      state = state.copyWith(
        overviewVisible: false,
        gesture: GestureDragPhase.idle,
        quickSettingsDragActive: false,
        edgePanelVisible: false,
        edgePanelDragged: false,
        edgePanelDragActive: false,
        edgePanelScrollActive: false,
        clearForegroundObjectId: true,
      );
    }
  }

  /// Performs the system Back action on [ReferenceShellState.backTarget].
  /// Returns false when nothing can go back.
  bool navigateBack() {
    switch (state.backTarget) {
      case MobileBackTarget.none:
        return false;
      case MobileBackTarget.keyboard:
        // A user dismissal, as when the keyboard is dragged closed: the
        // application learns its editor's panel was dismissed.
        dismissEdgePanel();
      case MobileBackTarget.systemOverlay:
        return dismissSystemOverlay();
      case MobileBackTarget.launch:
        if (state.launchingObjectId != null) {
          // Its window is here already and would stay in front.
          goHome();
        } else if (state.launchRequest case final request?) {
          failAppLaunch(request.requestId);
        }
      case MobileBackTarget.shade:
        closeQuickSettings();
      case MobileBackTarget.overview:
        closeOverview();
      case MobileBackTarget.app:
        final window = state.primaryWindow;
        if (window == null) return false;
        _platform.navigateBack(window);
    }
    return true;
  }

  /// Sends Back to Denial's own dialog, which cancels it. Returns false when
  /// none is up.
  bool dismissSystemOverlay() {
    final overlay = state.systemOverlay;
    if (overlay == null || state.lockLayerVisible) return false;
    _platform.navigateBack(overlay);
    return true;
  }

  void closeWindow(DenialWindow window) {
    if (state.overviewVisible && state.openAppWindowCount <= 1) {
      closeOverview();
    }
    _platform.closeWindow(window);
  }

  /// A card thrown away in recents, still on its way out: the row closes
  /// its gap at once, so the next app comes to the centre while the card
  /// leaves. [dismissCardFromRecents] follows once the card is gone.
  void leaveCardFromRecents(MobileDeckCard card) {
    _dismissedIds.add(card.id);
    for (final window in card.windows) {
      _dismissedIds.add(window.objectId);
    }
    _deck.leave(card.id, ShellSprings.appStrip);
  }

  /// A card swiped away in recents has left the screen: every app in the card
  /// closes with any windows riding on it. Recents with no card left closes
  /// for home.
  void dismissCardFromRecents(MobileDeckCard card) {
    _dismissedIds.add(card.id);
    final riding = <DenialWindow>[];
    for (final window in card.windows) {
      _dismissedIds.add(window.objectId);
      riding.addAll(state.deckWindowsOver(window.objectId));
    }
    _deck.left(card.id);
    _deck.reorder(_presentedOrder(), ShellSprings.appStrip);
    if (_deck.length == 0) closeOverview();
    for (final over in riding.reversed) {
      _platform.closeWindow(over);
    }
    for (final window in card.windows.reversed) {
      _platform.closeWindow(window);
    }
  }

  /// A card tapped in recents: recents closes around it as the row brings it
  /// to the centre, each continuing whatever motion it has.
  void openCardFromRecents(MobileDeckCard card, {DenialWindow? tappedWindow}) {
    final index = _deck.indexOf(card.id);
    if (index == null || card.windows.isEmpty) return;
    final chosen = _focusTargetForCard(card, preferred: tappedWindow);
    if (chosen == null || !chosen.isUserApp) return;
    focusWindow(chosen);
  }

  DenialWindow? _focusTargetForCard(
    MobileDeckCard card, {
    DenialWindow? preferred,
  }) {
    if (preferred != null && card.containsWindow(preferred.objectId)) {
      return state.deckWindowsOver(preferred.objectId).lastOrNull ?? preferred;
    }
    if (card.isSplit) {
      final rememberedId = _lastFocusedInSplit[card.splitGroupId];
      if (rememberedId != null) {
        final remembered = state.windowByObjectId(rememberedId);
        if (remembered != null &&
            remembered.isUserApp &&
            card.containsWindow(state.deckAppOf(remembered.objectId) ?? -1)) {
          return state.deckWindowsOver(remembered.objectId).lastOrNull ??
              remembered;
        }
      }
    }
    return state.deckFocusOf(card.id);
  }

  /// Immediately detaches [window] from its mobile split group when picked up
  /// in Recents so the remaining card preview updates live under the finger,
  /// while keeping [window] out of the deck row until dropped.
  void beginLiftFromSplit(DenialWindow window) {
    if (!window.inSplitGroup) return;
    final sourceGroupId = window.splitGroupId;
    final sourceCard = state.deckCardsById[splitCardIdForGroup(sourceGroupId)];
    int? survivorWindowId;
    if (sourceCard != null && sourceCard.windows.length == 2) {
      for (final tile in sourceCard.windows) {
        if (tile.objectId != window.objectId) {
          survivorWindowId = tile.objectId;
          break;
        }
      }
    }
    _liftedSplit = (
      windowId: window.objectId,
      sourceGroupId: sourceGroupId,
      survivorWindowId: survivorWindowId,
    );
    _pendingJoinAnchor = null;
    _pendingJoinTimeout?.cancel();
    _pendingJoinTimeout = null;
    _pendingSeparatePlacement = null;
    _platform.leaveSplitGroup(window);
  }

  /// Joins [window] into a mobile split group with [target].
  void joinSplitGroup(
    DenialWindow window,
    DenialWindow target, {
    DenialSplitDirection? direction,
  }) {
    if (!canJoinMobileSplitWindows(window, target)) return;
    final wasLifted = _liftedSplit?.windowId == window.objectId;
    final liftedSourceGroupId = wasLifted ? _liftedSplit?.sourceGroupId : null;
    final liftedSurvivorId = wasLifted ? _liftedSplit?.survivorWindowId : null;
    if (wasLifted) {
      _liftedSplit = null;
    }
    final latestWindow = state.windowByObjectId(window.objectId) ?? window;
    final latestTarget = state.windowByObjectId(target.objectId) ?? target;
    final targetCardId = state.deckCardIdOf(latestTarget.objectId);
    final draggedCardId = state.deckCardIdOf(latestWindow.objectId);
    _pendingJoinTimeout?.cancel();
    _pendingJoinTimeout = null;
    if (targetCardId != null && draggedCardId != null) {
      _pendingJoinAnchor = (
        targetCardId: targetCardId,
        targetFallbackCardId: latestTarget.objectId,
        draggedCardId: draggedCardId,
        targetWindowId: latestTarget.objectId,
        draggedWindowId: latestWindow.objectId,
        hideDraggedWhilePending: wasLifted,
        liftedSourceGroupId: liftedSourceGroupId,
        liftedSurvivorId: liftedSurvivorId,
      );
      if (wasLifted) {
        final generation = _buildGeneration;
        _pendingJoinTimeout = Timer(const Duration(milliseconds: 450), () {
          _pendingJoinTimeout = null;
          if (!isBuildGenerationActive(generation)) return;
          if (_pendingJoinAnchor?.hideDraggedWhilePending == true) {
            _pendingJoinAnchor = null;
            if (_deck.presenting.value) {
              _deck.reorder(_presentedOrder(), ShellSprings.appStrip);
            }
          }
        });
      }
    }
    _pendingSeparatePlacement = null;
    _platform.joinSplitGroup(latestWindow, latestTarget, direction: direction);
  }

  /// Separates [window] out of its mobile split group, placing its resulting
  /// standalone card at [insertIndex] in Recents when provided.
  void leaveSplitGroup(DenialWindow window, {int? insertIndex}) {
    final wasLifted = _liftedSplit?.windowId == window.objectId;
    final liftedSourceGroupId = wasLifted ? _liftedSplit?.sourceGroupId : null;
    if (wasLifted) {
      _liftedSplit = null;
    }
    final latest = state.windowByObjectId(window.objectId) ?? window;
    if (latest.inSplitGroup) {
      if (insertIndex != null) {
        _pendingSeparatePlacement = (
          windowId: latest.objectId,
          insertIndex: insertIndex,
          sourceGroupId: latest.splitGroupId,
        );
      } else if (wasLifted) {
        final anchorIdx = _deck.indexOf(
          splitCardIdForGroup(liftedSourceGroupId ?? latest.splitGroupId),
        );
        _pendingSeparatePlacement = (
          windowId: latest.objectId,
          insertIndex: (anchorIdx ?? _deck.length) + 1,
          sourceGroupId: latest.splitGroupId,
        );
      }
      _pendingJoinAnchor = null;
      _pendingJoinTimeout?.cancel();
      _pendingJoinTimeout = null;
      if (!wasLifted) {
        _platform.leaveSplitGroup(latest);
      }
      return;
    }
    if (!wasLifted) return;
    // Already detached live by beginLiftFromSplit: insert the standalone card
    // into the Recents row right where the user released it.
    _pendingJoinAnchor = null;
    _pendingJoinTimeout?.cancel();
    _pendingJoinTimeout = null;
    _pendingSeparatePlacement = null;
    if (!state.deckCardsById.containsKey(latest.objectId) ||
        _dismissedIds.contains(latest.objectId)) {
      return;
    }
    final current = List<int>.of(_deck.order)..remove(latest.objectId);
    final target = (insertIndex ?? current.length).clamp(0, current.length);
    current.insert(target, latest.objectId);
    _recent
      ..clear()
      ..addAll(current);
    _deck.reorder(current, ShellSprings.appStrip);
    if (!_deck.row.held) {
      _deck.row.settle(target.toDouble(), ShellSprings.appStrip);
    }
  }

  /// Reorders a card in Recents to [insertIndex] (index in the list with
  /// [cardId] removed) and updates recency ordering so the move persists.
  void reorderDeckCard(int cardId, int insertIndex) {
    final current = List<int>.of(_deck.order);
    final from = current.indexOf(cardId);
    if (from < 0) return;
    current.removeAt(from);
    final target = insertIndex.clamp(0, current.length);
    current.insert(target, cardId);
    if (listEquals(current, _deck.order)) return;
    _recent
      ..clear()
      ..addAll(current);
    _deck.reorder(current, ShellSprings.appStrip);
  }

  /// Updates the local 120 Hz visual divider ratio while dragging a split handle.
  void updateSplitDividerPreview(MobileSplitDividerPreview preview) {
    _splitDividerSettleTimer?.cancel();
    _splitDividerSettleTimer = null;
    _splitDividerPreview.value = preview;
  }

  /// Commits a split divider resize once on finger-up, keeping the preview
  /// pinned until the compositor publishes the matching divider ratio.
  void commitSplitDividerResize(MobileSplitDividerPreview preview) {
    final clamped = preview.ratio.clamp(
      mobileSplitMinRatio,
      mobileSplitMaxRatio,
    );
    final committed = preview.copyWith(
      ratio: clamped,
      dragging: false,
      settling: true,
    );
    _splitDividerPreview.value = committed;
    _platform.resizeSplitDivider(
      groupId: committed.groupId,
      path: committed.path,
      ratio: clamped,
    );
    _splitDividerSettleTimer?.cancel();
    final generation = _buildGeneration;
    _splitDividerSettleTimer = Timer(const Duration(milliseconds: 350), () {
      _splitDividerSettleTimer = null;
      if (isBuildGenerationActive(generation) &&
          _splitDividerPreview.value?.settling == true) {
        _splitDividerPreview.value = null;
      }
    });
  }

  /// Resets a split divider back to 50/50 without pinning a preview, so
  /// [MobileSplitWindowStage] smoothly springs the panes to equal halves.
  void resetSplitDividerRatio(int groupId, int path) {
    cancelSplitDividerPreview();
    _platform.resizeSplitDivider(groupId: groupId, path: path, ratio: 0.5);
  }

  void cancelSplitDividerPreview() {
    _splitDividerSettleTimer?.cancel();
    _splitDividerSettleTimer = null;
    if (_splitDividerPreview.value != null) {
      _splitDividerPreview.value = null;
    }
  }

  void _reconcileSplitDividerPreview(List<DenialSplitDivider> dividers) {
    final preview = _splitDividerPreview.value;
    if (preview == null || !preview.settling) return;
    final matching = dividers
        .where(
          (divider) =>
              divider.groupId == preview.groupId &&
              divider.path == preview.path,
        )
        .firstOrNull;
    if (matching == null || (matching.ratio - preview.ratio).abs() < 0.015) {
      cancelSplitDividerPreview();
    }
  }

  /// Compatibility single-window Recents entry points.
  void leaveRecents(DenialWindow window) => leaveCardFromRecents(
    state.deckCardOf(window.objectId) ?? MobileDeckCard.single(window),
  );

  void dismissFromRecents(DenialWindow window) => dismissCardFromRecents(
    state.deckCardOf(window.objectId) ?? MobileDeckCard.single(window),
  );

  void openFromRecents(DenialWindow window) => openCardFromRecents(
    state.deckCardOf(window.objectId) ?? MobileDeckCard.single(window),
    tappedWindow: window,
  );

  void focusWindow(DenialWindow window) {
    if (!window.isUserApp) {
      return;
    }
    // A desk window takes the native focus; the phone shows what it showed.
    if (_onDesk(window)) {
      _platform.focusWindow(window);
      return;
    }

    _clearLiftedSplit();
    _backgroundLaunchAppIds.remove(
      AppLaunchRequest.normalizeAppId(window.appId),
    );
    _appSwitchOrderTimer?.cancel();
    _appSwitchOrderTimer = null;
    final next = _activateWindowState(state, window);
    state = next.appSwitchOrder.isNotEmpty
        ? next.copyWith(appSwitchOrder: const <int>[])
        : next;
    _platform.focusWindow(window);
  }

  /// Mirrors the compositor dropping keyboard focus after this window is
  /// minimized. A later native activation remains authoritative.
  void releaseWindowFocus(DenialWindow window) {
    _platform.releaseWindowFocus(window);
    if (state.foregroundObjectId != window.objectId) {
      return;
    }
    state = state.copyWith(clearForegroundObjectId: true);
  }

  ReferenceShellState _activateWindowState(
    ReferenceShellState current,
    DenialWindow window,
  ) {
    _endFingerGesture();
    // A deck in motion brings the card to fill the screen from where it is.
    final index = _deck.indexOf(current.deckCardIdOf(window.objectId));
    if (_deck.presenting.value && index != null) {
      _deck.row.settle(index.toDouble(), ShellSprings.appStrip);
      _deck.open.settle(0, ShellSprings.recentsClose);
      _deck.homeward.settle(0, ShellSprings.appStrip);
    }
    return current.copyWith(
      foregroundObjectId: window.objectId,
      homeTransitionActive: false,
      overviewVisible: false,
      gesture: GestureDragPhase.idle,
      quickSettingsVisible: false,
      quickSettingsDragged: false,
      quickSettingsDragActive: false,
      edgePanelVisible: false,
      edgePanelDragged: false,
      edgePanelDragActive: false,
      edgePanelScrollActive: false,
    );
  }

  ReferenceShellState _applyNativeWindowActivated(
    ReferenceShellState current,
    int windowId,
  ) {
    // Closing the native focused window can activate its neighbor. Recents
    // keeps ownership of presentation until the user selects a card or leaves;
    // an automatic focus fallback must not interrupt the removal reflow.
    if (current.overviewVisible) {
      return current;
    }
    for (final window in current.windows) {
      if (window.windowId == windowId && window.isUserApp) {
        final appId = AppLaunchRequest.normalizeAppId(window.appId);
        if (_backgroundLaunchAppIds.remove(appId)) {
          return current;
        }
        // Activation of the switch target confirms it and changes nothing
        // on screen, even while a swipe moves it. Any other app taking focus
        // ends the switch sequence.
        if (window.objectId != current.foregroundObjectId) {
          _appSwitchOrderTimer?.cancel();
          _appSwitchOrderTimer = null;
          final next = current.appSwitchOrder.isNotEmpty
              ? current.copyWith(appSwitchOrder: const <int>[])
              : current;
          return _activateWindowState(next, window);
        }
        return current;
      }
    }
    return current;
  }

  /// Lets go of the row of apps, continuing [velocity] in logical pixels per
  /// second, rightward positive. A flick goes on to the next app in its
  /// direction; a slower release goes to the app it was pulled toward far
  /// enough, or back. The app it settles on comes to the front at once.
  void releaseRow(double velocity) {
    final geometry = _deck.geometry;
    final row = _deck.row;
    final holding = _hold == _DeckHold.row;
    // The row is let go below. A lift the swipe began with, before it
    // turned into a sideways flick, falls back with the gesture's end.
    if (holding) _hold = _DeckHold.none;
    if (_deck.length == 0 || geometry.isEmpty) {
      resetGestureDrag();
      return;
    }
    if (!holding) _takeRowEnds();
    final start = (holding ? row.grabbedAt : row.target).roundToDouble();
    final position = row.value;
    final rate = geometry.rowDelta(velocity, _deck.open.value);
    var target = velocity.abs() > _switchFlickVelocity
        ? (rate > 0
              ? position.floorToDouble() + 1
              : position.ceilToDouble() - 1)
        : (geometry.rowTravel(position - start, _deck.open.value)).abs() >
              _switchDistance
        ? start + (position - start).sign
        : start;
    target = target.clamp(_rowLow, _rowHigh);
    row.settle(target, ShellSprings.appStrip, velocity: rate);
    resetGestureDrag();
    _showRowApp(target.round());
  }

  /// The finger takes the deck where it is, along the axis it moves on: a
  /// lift takes how far recents is open, a sideways swipe the row.
  void _takeDeck() {
    final current = state;
    if (current.launchTransitionActive ||
        current.overviewVisible ||
        current.lockLayerVisible ||
        _deck.geometry.isEmpty) {
      return;
    }
    final fromApp = current.foregroundWindow != null;
    final lift = _gestureAxis == _GestureAxis.vertical;
    _finishNearRest();
    if (!fromApp) _takeFromHome(lift: lift);
    if (lift) {
      _holdFromApp = fromApp;
      _liftCaught = _deck.presenting.value;
      if (fromApp && !_deck.presenting.value) {
        // A lift takes the apps in the order they were last used, not in
        // a quick switch's; the others wait aside until recents arms.
        _releaseAppSwitchOrder();
        _deck.attached.jump(0);
      }
      if (!fromApp && !_deck.presenting.value) _deck.enterFromHome();
      // From home the finger slides recents in, or catches it sliding out;
      // otherwise it shrinks the apps into recents.
      if (!fromApp && _deck.homeward.value > 0) {
        _deck.homeward.grab();
        _hold = _DeckHold.homeward;
      } else {
        _deck.open.grab();
        _hold = _DeckHold.open;
      }
    } else if (_deck.length > 0) {
      _deck.attached.settle(1, ShellSprings.appStrip);
      _deck.row.grab();
      _takeRowEnds();
      _hold = _DeckHold.row;
    }
  }

  /// A motion that looks finished is: a new gesture starts from rest, with
  /// the apps in the order they were last used.
  void _finishNearRest() {
    if (_deck.presenting.value && _deck.nearRest) _deck.finish();
  }

  /// The lift has pulled far enough to open recents on release: the other
  /// apps come in beside the lifted one, and leave again if it drops back.
  void armRecents(bool armed) {
    if (_hold != _DeckHold.open || !_holdFromApp) return;
    _deck.attached.settle(armed ? 1 : 0, ShellSprings.appStrip);
  }

  /// Home takes the deck back from an app still flying into its icon, or a
  /// sideways swipe takes it from recents leaving for home: the flight ends
  /// where it is, and the deck starts over from home. A lift catches
  /// leaving recents and brings it back.
  void _takeFromHome({required bool lift}) {
    final leaving = _deck.homeward.target == 1;
    final flew = _deck.flying != null || _deck.hidden != null;
    if (!flew && (lift || !leaving)) return;
    _deck.recallFlight();
    // At rest the deck lays itself out on home again.
    _deck.finish();
  }

  /// One app either way from where the row was, and home past the newest
  /// app only from home.
  void _takeRowEnds() {
    final start = _deck.row.target.roundToDouble();
    if (state.foregroundWindow == null) _deck.homeInRow = true;
    final last = _deck.homeInRow ? _deck.length.toDouble() : _deck.length - 1.0;
    _rowLow = math.max(0.0, start - 1);
    _rowHigh = math.max(_rowLow, math.min(last, start + 1));
  }

  void _moveDeck(Offset visualDrag) {
    final geometry = _deck.geometry;
    switch (_hold) {
      case _DeckHold.none:
        return;
      case _DeckHold.open:
        final lift =
            -visualDrag.dy / geometry.liftTravel(fromApp: _holdFromApp);
        _deck.open.hold((_deck.open.grabbedAt + lift).clamp(0.0, 1.0));
      case _DeckHold.homeward:
        final lift = -visualDrag.dy / geometry.liftTravel(fromApp: false);
        _deck.homeward.hold((_deck.homeward.grabbedAt - lift).clamp(0.0, 1.0));
      case _DeckHold.row:
        final open = _deck.open.value;
        final position =
            _deck.row.grabbedAt + geometry.rowDelta(visualDrag.dx, open);
        _deck.row.hold(_stretchRow(position, geometry.strideAt(open)));
    }
  }

  /// Past its ends the row stretches elastically: ever smaller steps toward
  /// one more screen width.
  double _stretchRow(double position, double stride) {
    final edge = position.clamp(_rowLow, _rowHigh).toDouble();
    final past = (position - edge) * stride;
    final extent = _deck.geometry.size.width;
    if (past == 0 || extent <= 0 || stride <= 0) return edge;
    const resistance = 0.55;
    final stretch = 1 - 1 / (past.abs() * resistance / extent + 1);
    return edge + past.sign * stretch * extent / stride;
  }

  /// Progress per second toward recents for a finger released at
  /// [velocity], in logical pixels per second, negative upward.
  double _openRate(double velocity) {
    final fromApp = switch (_hold) {
      _DeckHold.open => _holdFromApp,
      _DeckHold.homeward => false,
      _ => state.foregroundWindow != null,
    };
    return (-velocity / _deck.geometry.liftTravel(fromApp: fromApp)).clamp(
      -6.0,
      6.0,
    );
  }

  /// The row heads for the card at [index], or home one past the newest card:
  /// it comes to the front now, while the row is still on its way.
  void _showRowApp(int index) {
    final id = index >= 0 && index < _deck.length ? _deck.order[index] : null;
    if (id == state.deckCardIdOf(state.foregroundObjectId)) return;
    if (id == null) {
      state = state.copyWith(clearForegroundObjectId: true);
      return;
    }
    final card = state.deckCardsById[id];
    final window = card == null ? null : _focusTargetForCard(card);
    if (window == null) return;
    _clearLiftedSplit();
    _backgroundLaunchAppIds.remove(
      AppLaunchRequest.normalizeAppId(window.appId),
    );
    final order = _deck.order;
    final open = state.deckCardsById;
    state = state.copyWith(
      // Raising each card the row reaches must not reorder the row.
      appSwitchOrder:
          order.length == open.length && order.every(open.containsKey)
          ? order
          : null,
      foregroundObjectId: window.objectId,
      clearLaunchingObjectId: true,
    );
    _holdAppSwitchOrder();
    _platform.focusWindow(window);
  }

  /// The deck at rest: the row is the frozen switch order while it lasts,
  /// else the stacking order, and the screen is on the card in front, or on
  /// home past the newest card.
  void _arrangeDeck() {
    if (ref.read(effectiveShellPresentationProvider) !=
            ReferenceShellProfile.mobile ||
        _deck.presenting.value) {
      return;
    }
    final current = state;
    final open = current.deckCardsById;
    final source =
        _appSwitchOrderMatchesOpenApps(current) &&
            current.appSwitchOrder.isNotEmpty
        ? current.appSwitchOrder
        : _recencyOrder();
    final order = [
      for (final id in source)
        if (open.containsKey(id) && !_dismissedIds.contains(id)) id,
    ];
    final front = order.indexOf(
      current.deckCardIdOf(current.foregroundObjectId) ?? -1,
    );
    _deck.arrange(order, rowAt: (front < 0 ? order.length : front).toDouble());
  }

  /// The row while the deck presents: its own order, without cards that
  /// closed, anchoring newly created or separated split cards right where the
  /// user dropped them, and appending brand-new apps at the end.
  List<int> _presentedOrder([ReferenceShellState? target]) =>
      _presentedOrderWithFocus(target).$1;

  (List<int>, int?) _presentedOrderWithFocus([ReferenceShellState? target]) {
    final current = target ?? state;
    final open = current.deckCardsById;
    final previous = _deck.order;
    final result = <int>[];

    final join = _pendingJoinAnchor;
    int? joinedCardId;
    int? dissolvedJoinSourceCardId;
    int? dissolvedJoinSurvivorId;
    if (join != null) {
      final candidate = current.deckCardOf(join.targetWindowId);
      if (candidate != null &&
          candidate.isSplit &&
          candidate.containsWindow(join.draggedWindowId)) {
        joinedCardId = candidate.id;
        if (join.draggedCardId < 0 && !open.containsKey(join.draggedCardId)) {
          dissolvedJoinSourceCardId = join.draggedCardId;
          for (final card in current.deckCards) {
            if (!card.isSplit &&
                !previous.contains(card.id) &&
                !_dismissedIds.contains(card.id)) {
              dissolvedJoinSurvivorId = card.id;
              break;
            }
          }
        }
        _pendingJoinAnchor = null;
        _pendingJoinTimeout?.cancel();
        _pendingJoinTimeout = null;
      }
    }

    final lifted = _liftedSplit;
    final int? hiddenLiftedWindowId = lifted != null
        ? lifted.windowId
        : (join != null && joinedCardId == null && join.hideDraggedWhilePending)
        ? join.draggedWindowId
        : null;
    final int? activeLiftSourceGroupId = lifted != null
        ? lifted.sourceGroupId
        : (join != null && joinedCardId == null && join.hideDraggedWhilePending)
        ? join.liftedSourceGroupId
        : null;
    final int? activeLiftSurvivorHint = lifted != null
        ? lifted.survivorWindowId
        : (join != null && joinedCardId == null && join.hideDraggedWhilePending)
        ? join.liftedSurvivorId
        : null;
    int? dissolvedLiftSourceCardId;
    int? dissolvedLiftSurvivorId;
    if (activeLiftSourceGroupId != null) {
      final oldCardId = splitCardIdForGroup(activeLiftSourceGroupId);
      if (!open.containsKey(oldCardId) && previous.contains(oldCardId)) {
        dissolvedLiftSourceCardId = oldCardId;
        if (activeLiftSurvivorHint != null &&
            activeLiftSurvivorHint != hiddenLiftedWindowId &&
            open.containsKey(activeLiftSurvivorHint) &&
            !_dismissedIds.contains(activeLiftSurvivorHint)) {
          dissolvedLiftSurvivorId = activeLiftSurvivorHint;
        } else {
          for (final card in current.deckCards) {
            if (!card.isSplit &&
                card.id != hiddenLiftedWindowId &&
                !previous.contains(card.id) &&
                !_dismissedIds.contains(card.id)) {
              dissolvedLiftSurvivorId = card.id;
              break;
            }
          }
        }
      }
    }

    final separate = _pendingSeparatePlacement;
    int? separatedWindowId;
    int? separatedInsertIndex;
    int? dissolvedSourceCardId;
    int? dissolvedSurvivorId;
    if (separate != null) {
      final detached = current.deckCardsById[separate.windowId];
      if (detached != null && !detached.isSplit) {
        separatedWindowId = separate.windowId;
        separatedInsertIndex = separate.insertIndex;
        final oldCardId = splitCardIdForGroup(separate.sourceGroupId);
        if (!open.containsKey(oldCardId)) {
          dissolvedSourceCardId = oldCardId;
          // Find the remaining standalone window from the dissolved split.
          for (final card in current.deckCards) {
            if (!card.isSplit &&
                card.id != separatedWindowId &&
                !previous.contains(card.id) &&
                !_dismissedIds.contains(card.id)) {
              dissolvedSurvivorId = card.id;
              break;
            }
          }
        }
        _pendingSeparatePlacement = null;
      }
    }

    for (final id in previous) {
      if (join != null &&
          joinedCardId != null &&
          (id == join.targetCardId || id == join.targetFallbackCardId) &&
          !result.contains(joinedCardId) &&
          open.containsKey(joinedCardId) &&
          !_dismissedIds.contains(joinedCardId)) {
        result.add(joinedCardId);
        continue;
      }
      if (dissolvedJoinSourceCardId != null &&
          dissolvedJoinSurvivorId != null &&
          id == dissolvedJoinSourceCardId &&
          !result.contains(dissolvedJoinSurvivorId) &&
          open.containsKey(dissolvedJoinSurvivorId)) {
        result.add(dissolvedJoinSurvivorId);
        continue;
      }
      if (dissolvedLiftSourceCardId != null &&
          dissolvedLiftSurvivorId != null &&
          id == dissolvedLiftSourceCardId &&
          !result.contains(dissolvedLiftSurvivorId) &&
          open.containsKey(dissolvedLiftSurvivorId)) {
        result.add(dissolvedLiftSurvivorId);
        continue;
      }
      if (dissolvedSourceCardId != null &&
          dissolvedSurvivorId != null &&
          id == dissolvedSourceCardId &&
          !result.contains(dissolvedSurvivorId) &&
          open.containsKey(dissolvedSurvivorId)) {
        result.add(dissolvedSurvivorId);
        continue;
      }
      if (id == separatedWindowId || id == hiddenLiftedWindowId) continue;
      if (open.containsKey(id) &&
          !_dismissedIds.contains(id) &&
          !result.contains(id)) {
        result.add(id);
      }
    }

    if (separatedWindowId != null &&
        separatedInsertIndex != null &&
        open.containsKey(separatedWindowId) &&
        !_dismissedIds.contains(separatedWindowId) &&
        !result.contains(separatedWindowId)) {
      final clamped = separatedInsertIndex.clamp(0, result.length);
      result.insert(clamped, separatedWindowId);
    }

    for (final card in current.deckCards) {
      if (card.id != hiddenLiftedWindowId &&
          !result.contains(card.id) &&
          !_dismissedIds.contains(card.id)) {
        result.add(card.id);
      }
    }

    if (joinedCardId != null ||
        separatedWindowId != null ||
        dissolvedLiftSurvivorId != null) {
      _recent
        ..clear()
        ..addAll(result);
    }
    return (result, joinedCardId ?? separatedWindowId);
  }

  void _deckPresentingChanged() {
    if (_deck.presenting.value) return;
    _arrangeDeck();
  }

  /// Keeps the frozen order while switches follow one another. Input to the
  /// app does not pass through the shell, so only a quiet period ends the
  /// sequence; the current app then counts as the most recent.
  void _holdAppSwitchOrder() {
    _appSwitchOrderTimer?.cancel();
    final generation = _buildGeneration;
    _appSwitchOrderTimer = Timer(_appSwitchOrderHold, () {
      _appSwitchOrderTimer = null;
      if (!isBuildGenerationActive(generation)) return;
      // A swipe in progress keeps the order its target came from.
      if (state.gesture != GestureDragPhase.idle ||
          _hold != _DeckHold.none ||
          _deck.presenting.value) {
        _holdAppSwitchOrder();
      } else {
        _releaseAppSwitchOrder();
      }
    });
  }

  void _releaseAppSwitchOrder() {
    _appSwitchOrderTimer?.cancel();
    _appSwitchOrderTimer = null;
    if (state.appSwitchOrder.isNotEmpty) {
      state = state.copyWith(appSwitchOrder: const <int>[]);
    }
  }

  bool _appSwitchOrderMatchesOpenApps([ReferenceShellState? target]) {
    final current = target ?? state;
    final order = current.appSwitchOrder;
    final open = current.deckCardsById;
    return order.length == open.length && order.every(open.containsKey);
  }

  void completeLaunchTransition(int requestId, int objectId) {
    if (state.launchRequest?.requestId != requestId ||
        state.launchingObjectId != objectId) {
      return;
    }

    _launchRequestTimer?.cancel();
    _launchRequestTimer = null;
    state = state.copyWith(
      clearLaunchRequest: true,
      clearLaunchingObjectId: true,
    );
  }

  void updateGestureDrag(Offset delta) {
    if (delta == Offset.zero) {
      return;
    }

    _rawGestureDrag += delta;
    final undecided = _gestureAxis == _GestureAxis.undecided;
    _lockGestureAxis();
    if (undecided && _gestureAxis != _GestureAxis.undecided) _takeDeck();
    final visual = _visualGestureDrag(_rawGestureDrag);
    _moveDeck(visual);
    _moveGesture(visual);
  }

  /// Ends the bottom gesture without a decision: whatever its finger holds
  /// returns, continuing [releaseVelocity] (logical pixels per second).
  void resetGestureDrag({double releaseVelocity = 0}) {
    _gestureReleaseVelocity = releaseVelocity;
    _endFingerGesture(releaseVelocity: releaseVelocity);
    _moveGesture(Offset.zero);
  }

  /// Forgets the finger. A lift it still holds closes back into the app, a
  /// row it holds settles back on the app it came from. This is the only
  /// place a hold ends: whatever the gesture became, nothing stays held.
  void _endFingerGesture({double releaseVelocity = 0}) {
    switch (_hold) {
      case _DeckHold.none:
        break;
      case _DeckHold.open:
        final rate = _openRate(releaseVelocity);
        _deck.open.settle(
          0,
          ShellSprings.recentsClose,
          velocity: rate < 0 ? rate : 0,
        );
      case _DeckHold.homeward:
        final rate = _openRate(releaseVelocity);
        _deck.homeward.settle(
          1,
          ShellSprings.recentsClose,
          velocity: rate < 0 ? -rate : 0,
        );
      case _DeckHold.row:
        _deck.row.settle(
          _deck.row.grabbedAt.roundToDouble(),
          ShellSprings.appStrip,
        );
    }
    _hold = _DeckHold.none;
    _rawGestureDrag = Offset.zero;
    _gestureLockOrigin = Offset.zero;
    _gestureAxis = _GestureAxis.undecided;
  }

  /// Commits a phase change to the state before moving the layers, so a
  /// layer that a new phase mounts starts from the new drag.
  void _moveGesture(Offset visualDrag) {
    final phase = GestureDragPhase.of(visualDrag);
    if (phase != state.gesture) {
      state = state.copyWith(gesture: phase);
    }
    _gestureDrag.value = visualDrag;
  }

  void openQuickSettings({double releaseVelocity = 0}) {
    if (state.quickSettingsVisible &&
        !state.quickSettingsDragged &&
        !state.quickSettingsDragActive) {
      return;
    }

    _quickSettingsReleaseVelocity = releaseVelocity;
    _endFingerGesture();
    // Recents stays open beneath the shade, as on Android.
    state = state.copyWith(
      quickSettingsVisible: true,
      quickSettingsDragged: false,
      quickSettingsDragActive: false,
      gesture: GestureDragPhase.idle,
      edgePanelVisible: false,
      edgePanelDragged: false,
      edgePanelDragActive: false,
      edgePanelScrollActive: false,
    );
  }

  /// Opens the shade on its notification page.
  void openNotificationShade() {
    _shadeOpensNotifications = true;
    openQuickSettings();
  }

  void closeQuickSettings({double releaseVelocity = 0}) {
    if (!state.quickSettingsVisible &&
        !state.quickSettingsDragged &&
        !state.quickSettingsDragActive) {
      return;
    }

    _quickSettingsReleaseVelocity = releaseVelocity;
    state = state.copyWith(
      quickSettingsVisible: false,
      quickSettingsDragged: false,
      quickSettingsDragActive: false,
    );
  }

  void startQuickSettingsDrag({double? progress}) {
    // A drag can interrupt the settling spring. Continue from the painted
    // position supplied by the shade rather than jumping to its target state.
    final initialProgress =
        (progress ??
                (state.quickSettingsVisible ? 1.0 : _quickSettingsDrag.value))
            .clamp(0.0, 1.0)
            .toDouble();
    _quickSettingsDragStartedOpen = initialProgress >= 1.0;
    _quickSettingsDragMoved = false;
    // The shade follows the drag from its first frame.
    _quickSettingsDrag.value = initialProgress;
    state = state.copyWith(
      quickSettingsDragged: initialProgress > 0.0,
      quickSettingsVisible: false,
      quickSettingsDragActive: true,
    );
  }

  void updateQuickSettingsDrag(Offset delta) {
    if (delta == Offset.zero) {
      return;
    }

    _quickSettingsDragMoved = true;
    const distance = ReferenceShellMetrics.quickSettingsDragDistance;
    final current = state.quickSettingsVisible
        ? distance
        : _quickSettingsDrag.value * distance;
    final dy = (current + delta.dy).clamp(0.0, distance).toDouble();
    if (dy == current && !state.quickSettingsVisible) {
      return;
    }

    _quickSettingsDrag.value = dy / distance;
    // The shell state changes only when the drag takes over or crosses
    // closed, never on every frame of it.
    final dragged = dy > 0.0;
    final shell = state;
    if (shell.quickSettingsVisible ||
        shell.quickSettingsDragged != dragged ||
        !shell.quickSettingsDragActive ||
        shell.gesture != GestureDragPhase.idle ||
        shell.edgePanelVisible ||
        shell.edgePanelDragged ||
        shell.edgePanelDragActive ||
        shell.edgePanelScrollActive) {
      state = shell.copyWith(
        quickSettingsVisible: false,
        quickSettingsDragged: dragged,
        quickSettingsDragActive: true,
        gesture: GestureDragPhase.idle,
        edgePanelVisible: false,
        edgePanelDragged: false,
        edgePanelDragActive: false,
        edgePanelScrollActive: false,
      );
    }
  }

  void endQuickSettingsDrag(double velocity) {
    final drag = state.quickSettingsVisible && !_quickSettingsDragMoved
        ? ReferenceShellMetrics.quickSettingsDragDistance
        : _quickSettingsDrag.value *
              ReferenceShellMetrics.quickSettingsDragDistance;
    final flickOpen = velocity >= _quickSettingsFlickVelocity;
    final flickClose = velocity <= -_quickSettingsFlickVelocity;
    final shouldOpen =
        !flickClose &&
        ((_quickSettingsDragStartedOpen && !_quickSettingsDragMoved) ||
            drag >= _quickSettingsOpenDistance ||
            flickOpen);
    _quickSettingsDragStartedOpen = false;
    _quickSettingsDragMoved = false;
    if (shouldOpen) {
      openQuickSettings(releaseVelocity: velocity);
    } else {
      closeQuickSettings(releaseVelocity: velocity);
    }
  }

  /// The lock screen has the keyboard only while its password is typed into
  /// the field that asks for it, and a dark screen never.
  bool get _keyboardAllowed =>
      !_bridge.ambientDisplayActive &&
      (!state.locked ||
          ((_lastTextInput?.active ?? false) &&
              (ref.read(authenticationProvider).prompt?.requiresResponse ??
                  false)));

  void openEdgePanel() {
    if (!state.locked && ref.read(inputDeckProvider).activeOutput != null) {
      return;
    }
    if (!_keyboardAllowed) {
      closeEdgePanel();
      return;
    }
    if (state.edgePanelVisible &&
        !state.edgePanelDragged &&
        !state.edgePanelDragActive) {
      return;
    }

    _endFingerGesture();
    // A sheet that still slides away holds only the keyboard it brought.
    _edgePanelSink.value = 0.0;
    state = state.copyWith(
      edgePanelVisible: true,
      edgePanelDragged: false,
      edgePanelDragActive: false,
      overviewVisible: false,
      gesture: GestureDragPhase.idle,
      quickSettingsVisible: false,
      quickSettingsDragged: false,
      quickSettingsDragActive: false,
    );
  }

  /// Dismisses the software keyboard as a user action, informing any active
  /// editor that its panel was dismissed.
  void dismissEdgePanel() {
    if (!state.edgePanelVisible &&
        !state.edgePanelDragged &&
        !state.edgePanelDragActive &&
        !state.edgePanelScrollActive) {
      return;
    }
    final input = _lastTextInput;
    if (input != null && input.active) {
      _dismissKeyboard(input.activationSerial);
    }
    closeEdgePanel();
  }

  /// The user closed the keyboard over an editor. A shell field lets go of
  /// focus, as a field with no keyboard cannot be typed into on a phone; a
  /// tap focuses it and brings the keyboard back. An application's editor
  /// decides for itself.
  void _dismissKeyboard(int activationSerial) {
    _bridge.dismissKeyboardPanel(activationSerial);
    final focus = FocusManager.instance.primaryFocus;
    if (focus?.context?.findAncestorStateOfType<EditableTextState>() != null) {
      // Back to what had focus before the field, such as the lock screen
      // that takes Enter.
      focus!.unfocus(disposition: UnfocusDisposition.previouslyFocusedChild);
    }
  }

  void closeEdgePanel() {
    _edgePanelDragHeld = false;
    if (!state.edgePanelVisible &&
        !state.edgePanelDragged &&
        !state.edgePanelDragActive &&
        !state.edgePanelScrollActive) {
      return;
    }

    state = state.copyWith(
      edgePanelVisible: false,
      edgePanelDragged: false,
      edgePanelDragActive: false,
      edgePanelScrollActive: false,
    );
  }

  void startEdgePanelViewportScroll() {
    if (!state.edgePanelVisible || state.edgePanelScrollActive) {
      return;
    }
    state = state.copyWith(edgePanelScrollActive: true);
  }

  void updateEdgePanelViewportScroll(double delta, double maxScroll) {
    if (!state.edgePanelVisible || delta == 0.0 || maxScroll <= 0.0) {
      return;
    }

    final next = (_edgePanelViewportScroll.value + delta)
        .clamp(0.0, maxScroll)
        .toDouble();
    if (next == _edgePanelViewportScroll.value) {
      return;
    }

    _edgePanelViewportScroll.value = next;
  }

  void endEdgePanelViewportScroll() {
    if (!state.edgePanelScrollActive) {
      return;
    }
    state = state.copyWith(edgePanelScrollActive: false);
  }

  /// A swipe from the bottom edge over a full-screen app brings the tucked
  /// gesture pills back without acting; they step aside again unless a
  /// finger takes them in time.
  void revealGesturePills() {
    if (!state.gesturePillsTucked) return;
    state = state.copyWith(gesturePillsRevealed: true);
    _scheduleGesturePillsTuck();
  }

  /// A finger on revealed pills keeps them; lifting it starts the wait again.
  void holdGesturePills(bool held) {
    if (!state.gesturePillsRevealed) return;
    _gesturePillsTuckTimer?.cancel();
    _gesturePillsTuckTimer = null;
    if (!held) _scheduleGesturePillsTuck();
  }

  void _scheduleGesturePillsTuck() {
    _gesturePillsTuckTimer?.cancel();
    _gesturePillsTuckTimer = Timer(_fullscreenRevealTime, () {
      _gesturePillsTuckTimer = null;
      if (state.gesturePillsRevealed) {
        state = state.copyWith(gesturePillsRevealed: false);
      }
    });
  }

  /// A swipe from the top edge over a full-screen app brings the status bar
  /// back without opening the shade; it steps aside again unless a finger
  /// takes it in time.
  void revealStatusBar() {
    if (!state.statusBarTucked) return;
    state = state.copyWith(statusBarRevealed: true);
    _scheduleStatusBarTuck();
  }

  /// A finger on the revealed bar keeps it; lifting it starts the wait again.
  void holdStatusBar(bool held) {
    if (!state.statusBarRevealed) return;
    _statusBarTuckTimer?.cancel();
    _statusBarTuckTimer = null;
    if (!held) _scheduleStatusBarTuck();
  }

  /// A swipe up on the revealed bar sends it away at once.
  void tuckStatusBar() {
    _statusBarTuckTimer?.cancel();
    _statusBarTuckTimer = null;
    if (state.statusBarRevealed) {
      state = state.copyWith(statusBarRevealed: false);
    }
  }

  void _scheduleStatusBarTuck() {
    _statusBarTuckTimer?.cancel();
    _statusBarTuckTimer = Timer(_fullscreenRevealTime, tuckStatusBar);
  }

  /// The shell's focused field rides on the keyboard: see
  /// [ReferenceShellState.keyboardFieldRides].
  void setKeyboardFieldRides(bool rides) {
    // A field that leaves with the whole shell reports after it.
    if (!ref.mounted || state.keyboardFieldRides == rides) {
      return;
    }
    state = state.copyWith(keyboardFieldRides: rides);
  }

  void setOskShortcuts(bool shown) {
    if (state.oskShortcuts == shown) {
      return;
    }
    state = state.copyWith(oskShortcuts: shown);
  }

  void startEdgePanelDrag() {
    if (!state.edgePanelEngaged && !_keyboardAllowed) return;
    _edgePanelDragHeld = true;
    _edgePanelDismissalSerial = _lastTextInput?.active == true
        ? _lastTextInput!.activationSerial
        : null;
    final initialProgress = state.edgePanelVisible ? 1.0 : _edgePanelDrag.value;
    _edgePanelDragStartedOpen = initialProgress >= 1.0;
    _edgePanelDragMoved = false;
    _edgePanelDrag.value = initialProgress;
    state = state.copyWith(
      edgePanelDragged: initialProgress > 0.0,
      edgePanelVisible: state.edgePanelVisible,
      edgePanelDragActive: true,
    );
  }

  void updateEdgePanelDrag(Offset delta) {
    if (delta == Offset.zero || !_edgePanelDragHeld) {
      return;
    }

    _edgePanelDragMoved = true;
    const distance = ReferenceShellMetrics.edgePanelDragDistance;
    final current = state.edgePanelVisible
        ? distance
        : _edgePanelDrag.value * distance;
    final dy = (current - delta.dy).clamp(0.0, distance).toDouble();
    if (dy == current && !state.edgePanelVisible) {
      return;
    }

    _edgePanelDrag.value = dy / distance;
    // The shell state changes only when the drag takes over or crosses
    // closed, never on every frame of it.
    final dragged = dy > 0.0;
    final shell = state;
    if (shell.edgePanelVisible ||
        shell.edgePanelDragged != dragged ||
        !shell.edgePanelDragActive ||
        shell.edgePanelScrollActive ||
        shell.overviewVisible ||
        shell.gesture != GestureDragPhase.idle ||
        shell.quickSettingsVisible ||
        shell.quickSettingsDragged ||
        shell.quickSettingsDragActive) {
      state = shell.copyWith(
        edgePanelVisible: false,
        edgePanelDragged: dragged,
        edgePanelDragActive: true,
        edgePanelScrollActive: false,
        overviewVisible: false,
        gesture: GestureDragPhase.idle,
        quickSettingsVisible: false,
        quickSettingsDragged: false,
        quickSettingsDragActive: false,
      );
    }
  }

  void endEdgePanelDrag(double velocity) {
    if (!_edgePanelDragHeld) return;
    _edgePanelDragHeld = false;
    final drag = state.edgePanelVisible && !_edgePanelDragMoved
        ? ReferenceShellMetrics.edgePanelDragDistance
        : _edgePanelDrag.value * ReferenceShellMetrics.edgePanelDragDistance;
    final flickOpen = velocity <= -_edgePanelFlickVelocity;
    final flickClose = velocity >= _edgePanelFlickVelocity;
    final shouldOpen =
        !flickClose &&
        (flickOpen ||
            (_edgePanelDragStartedOpen
                ? !_edgePanelDragMoved ||
                      ReferenceShellMetrics.edgePanelDragDistance - drag <
                          ReferenceShellMetrics.edgePanelOpenDistance
                : drag >= ReferenceShellMetrics.edgePanelOpenDistance));
    // Only a completed user dismissal sends feedback. Automatic hides and
    // animation frames must not ask the application to dismiss another editor.
    if (!shouldOpen &&
        _edgePanelDragStartedOpen &&
        _edgePanelDismissalSerial != null) {
      _dismissKeyboard(_edgePanelDismissalSerial!);
    }
    _edgePanelDismissalSerial = null;
    _edgePanelDragStartedOpen = false;
    _edgePanelDragMoved = false;
    if (shouldOpen) {
      openEdgePanel();
    } else {
      closeEdgePanel();
    }
  }

  Offset _visualGestureDrag(Offset rawDrag) {
    return switch (_gestureAxis) {
      _GestureAxis.horizontal => Offset(
        (rawDrag.dx - _gestureLockOrigin.dx)
            .clamp(
              -_gestureHorizontalVisualDistance,
              _gestureHorizontalVisualDistance,
            )
            .toDouble(),
        0.0,
      ),
      _GestureAxis.vertical => Offset(
        0.0,
        rawDrag.dy
            .clamp(-_gestureVisualDistance, _gestureVisualDistance)
            .toDouble(),
      ),
      _GestureAxis.undecided => Offset.zero,
    };
  }

  void _lockGestureAxis() {
    if (_gestureAxis != _GestureAxis.undecided) {
      return;
    }

    if (state.overviewVisible) {
      _gestureAxis = _GestureAxis.vertical;
      return;
    }

    final dx = _rawGestureDrag.dx.abs();
    final dy = _rawGestureDrag.dy.abs();
    if (dx < _gestureAxisLockDistance && dy < _gestureAxisLockDistance) {
      return;
    }

    if (dx > dy * _gestureAxisLockRatio) {
      _gestureAxis = _GestureAxis.horizontal;
      _gestureLockOrigin = _rawGestureDrag;
    } else if (dy > dx * _gestureAxisLockRatio) {
      _gestureAxis = _GestureAxis.vertical;
    }
  }

  void publishInputLayout(
    Size viewSize,
    ShellInteractionSnapshot interactions, {
    double topInset = 0.0,
    bool force = false,
  }) {
    if (force) _inputLayoutCoordinator.invalidate();
    final split = ref.read(phoneDeskProvider);
    _inputLayoutCoordinator.publish(
      state: state,
      viewSize: viewSize,
      interactions: interactions,
      statusBar: ref.read(statusBarHeightProvider).on(viewSize),
      edgePanelProgress: edgePanelProgress,
      edgePanelViewportScroll: _edgePanelViewportScroll.value,
      topInset: topInset,
      appsMoving: _deck.presenting.value,
      resizeApps: ref.read(shellSettingsProvider).osk.resizeApps,
      keyboardShape: ref.read(oskShapeProvider),
      lockFrontWindow: ref.read(lockFrontWindowProvider),
      lockCameraWindow: ref.read(lockCameraWindowProvider),
      homeWidgetRegions: ref.read(homeWidgetRegionsProvider),
      sceneOrigin: split?.phoneRect.topLeft ?? Offset.zero,
      composer: split == null ? null : ref.read(phoneDeskInputComposerProvider),
    );
  }
}

enum _GestureAxis { undecided, horizontal, vertical }

enum _DeckHold { none, open, homeward, row }
