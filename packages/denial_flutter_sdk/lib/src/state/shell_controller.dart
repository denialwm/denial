import 'dart:async';
import 'dart:io' show File;

import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../config/startup_environment.dart';
import '../models/denial_split_divider.dart';
import '../models/denial_window.dart';
import '../models/denial_window_snapshot.dart';
import '../platform/denial_bridge.dart';
import '../platform/denial_bridge_provider.dart';
import 'authentication.dart';
import 'front_after_close.dart';
import 'notifier_lifecycle.dart';
import 'shell_state.dart';

final shellControllerProvider = NotifierProvider<ShellController, ShellState>(
  ShellController.new,
);

/// Owns the shared native window stream and semantic focus/security operations.
/// Presentation policy belongs to the root plugin, which observes this state.
class ShellController extends Notifier<ShellState>
    with NotifierLifecycle<ShellState> {
  late DenialBridge _bridge;
  late AuthenticationController _authentication;
  bool _refreshInProgress = false;
  bool _refreshQueued = false;
  bool _hasLoadedWindowSnapshot = false;

  @override
  ShellState build() {
    _bridge = ref.watch(denialBridgeProvider);
    _authentication = ref.watch(authenticationProvider.notifier);
    _refreshInProgress = false;
    _refreshQueued = false;
    _hasLoadedWindowSnapshot = false;
    final generation = beginBuildGeneration();
    cancelOnDispose(
      _bridge.windowsChanged.listen(
        (_) => unawaited(_refreshWindows(generation)),
      ),
    );
    cancelOnDispose(
      _bridge.windowSnapshots.listen((snapshot) {
        if (isBuildGenerationActive(generation)) _applyWindowSnapshot(snapshot);
      }),
    );
    cancelOnDispose(
      _bridge.windowActivations.listen((windowId) {
        if (!isBuildGenerationActive(generation)) return;
        final window = state.windowByWindowId(windowId);
        if (window == null || !window.isUserApp) return;
        state = state.copyWith(
          foregroundObjectId: window.objectId,
          activationRevision: state.activationRevision + 1,
        );
      }),
    );
    final authentication = ref.read(authenticationProvider);
    ref.listen<AuthenticationState>(authenticationProvider, (_, next) {
      if (isBuildGenerationActive(generation)) handleAuthenticationState(next);
    });
    scheduleMicrotask(() {
      if (!isBuildGenerationActive(generation)) return;
      handleAuthenticationState(authentication);
      unawaited(_refreshWindows(generation));
    });
    return ShellState.initial(
      locked:
          ref.watch(startupEnvironmentProvider).flag('DENIAL_START_LOCKED') &&
          !File(_unlockedRecord).existsSync(),
    );
  }

  /// deniald keeps this file while a session that logged in by itself is
  /// unlocked (`lock_record.rs`), so every shell that starts begins as the
  /// session is.
  static const String _unlockedRecord = '/run/denial/unlocked';

  void lock() => _authentication.lock();
  void requestUnlock() => _authentication.begin();

  /// Turns the screen off as the power button does; the compositor decides
  /// whether that locks.
  void blankDisplays() => _bridge.requestDpmsOff();

  void handleAuthenticationState(AuthenticationState authentication) {
    if (!authentication.synchronized) return;
    if (state.locked != authentication.locked) {
      state = state.copyWith(locked: authentication.locked);
    }
  }

  void closeWindow(DenialWindow window) => _bridge.closeWindow(window);

  void navigateBack(DenialWindow window) => _bridge.navigateBack(window);

  void joinSplitGroup(
    DenialWindow window,
    DenialWindow target, {
    DenialSplitDirection? direction,
  }) => _bridge.joinSplitGroup(window, target, direction: direction);

  void leaveSplitGroup(DenialWindow window) => _bridge.leaveSplitGroup(window);

  void resizeSplitDivider({
    required int groupId,
    required int path,
    required double ratio,
  }) => _bridge.resizeSplitDivider(groupId: groupId, path: path, ratio: ratio);

  void focusWindow(DenialWindow window) {
    if (!window.isUserApp) return;
    state = state.copyWith(foregroundObjectId: window.objectId);
    _bridge.focusWindow(window);
  }

  /// Clears local focus after a minimize; subsequent native activation wins.
  void releaseWindowFocus(DenialWindow window) {
    if (state.foregroundObjectId == window.objectId) {
      state = state.copyWith(clearForegroundObjectId: true);
    }
  }

  Future<void> _refreshWindows(int generation) async {
    if (!isBuildGenerationActive(generation)) return;
    if (_refreshInProgress) {
      _refreshQueued = true;
      return;
    }
    _refreshInProgress = true;
    try {
      do {
        _refreshQueued = false;
        try {
          final snapshot = await _bridge.listWindows([
            ...state.windows,
            ...state.layerSurfaces,
            ?state.ambientSurface,
          ]);
          if (!isBuildGenerationActive(generation)) return;
          _applyWindowSnapshot(snapshot);
        } on Object {
          // An invalidation failure leaves the last known snapshot available.
        }
      } while (_refreshQueued && isBuildGenerationActive(generation));
    } finally {
      if (isBuildGenerationActive(generation)) {
        _refreshInProgress = false;
        if (_refreshQueued) unawaited(_refreshWindows(generation));
      }
    }
  }

  void _applyWindowSnapshot(DenialWindowSnapshot snapshot) {
    if (_hasLoadedWindowSnapshot &&
        snapshot.sequence < state.windowSnapshotSequence) {
      return;
    }
    final windows = <DenialWindow>[];
    final layerSurfaces = <DenialWindow>[];
    DenialWindow? ambientSurface;
    var foregroundStillVisible = false;
    for (final window in snapshot.windows) {
      if (window.isAmbient) {
        // Shown only on the always-on display: no layer list has it.
        ambientSurface = window;
      } else if (window.isLayerShell) {
        layerSurfaces.add(window);
      } else {
        windows.add(window);
        foregroundStillVisible |= window.objectId == state.foregroundObjectId;
      }
    }
    if (_hasLoadedWindowSnapshot &&
        _sameWindows(state.windows, windows) &&
        _sameWindows(state.layerSurfaces, layerSurfaces) &&
        _sameSplitDividers(state.splitDividers, snapshot.splitDividers) &&
        state.ambientSurface == ambientSurface) {
      if (snapshot.sequence > state.windowSnapshotSequence) {
        state = state.copyWith(windowSnapshotSequence: snapshot.sequence);
      }
      return;
    }
    _hasLoadedWindowSnapshot = true;
    final successor = foregroundStillVisible
        ? null
        : frontAfterClose(
            state.windowByObjectId(state.foregroundObjectId),
            windows,
          );
    state = state.copyWith(
      windows: windows,
      layerSurfaces: layerSurfaces,
      splitDividers: snapshot.splitDividers,
      ambientSurface: ambientSurface,
      clearAmbientSurface: ambientSurface == null,
      windowSnapshotSequence: snapshot.sequence,
      foregroundObjectId: successor?.objectId,
      clearForegroundObjectId: !foregroundStillVisible && successor == null,
    );
    if (successor != null) _bridge.focusWindow(successor);
  }
}

bool _sameWindows(List<DenialWindow> a, List<DenialWindow> b) {
  if (identical(a, b)) return true;
  if (a.length != b.length) return false;
  for (var index = 0; index < a.length; index++) {
    if (a[index] != b[index]) return false;
  }
  return true;
}

bool _sameSplitDividers(
  List<DenialSplitDivider> a,
  List<DenialSplitDivider> b,
) {
  if (identical(a, b)) return true;
  if (a.length != b.length) return false;
  for (var index = 0; index < a.length; index++) {
    if (a[index] != b[index]) return false;
  }
  return true;
}
