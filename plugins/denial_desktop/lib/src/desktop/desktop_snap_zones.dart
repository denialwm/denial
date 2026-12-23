import 'dart:async';

import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/system_services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../state/phone_desk.dart';
import 'desktop_snap_zone_geometry.dart';
import 'desktop_workspace.dart';

export 'desktop_snap_zone_geometry.dart';

/// Minimum logical pointer travel squared (2 px) before a drag activates a
/// snap zone, preventing a stationary click near a screen edge from snapping.
const double _snapDragActivationDistanceSquared = 4.0;

/// The compositor-resolved preview rectangle for the currently hovered snap
/// zone during a stacking-mode window drag.
@immutable
final class DesktopSnapPreviewState {
  const DesktopSnapPreviewState({
    required this.windowObjectId,
    required this.target,
    required this.frame,
    required this.monitorId,
  });

  final int windowObjectId;
  final DesktopSnapZoneSelection target;
  final Rect frame;
  final int? monitorId;

  @override
  bool operator ==(Object other) =>
      other is DesktopSnapPreviewState &&
      other.windowObjectId == windowObjectId &&
      other.target == target &&
      other.frame == frame &&
      other.monitorId == monitorId;

  @override
  int get hashCode => Object.hash(windowObjectId, target, frame, monitorId);
}

extension DesktopSnapZonePlace on DesktopSnapZoneSelection {
  /// Builds the compositor placement rule for this snap target.
  DenialWindowPlace toWindowPlace() => zone.isMaximize
      ? DenialWindowPlace.maximized(monitorId: monitorId)
      : DenialWindowPlace.area(
          Rect.fromLTWH(
            zone.shareX,
            zone.shareY,
            zone.shareWidth,
            zone.shareHeight,
          ),
          monitorId: monitorId,
        );
}

/// Converts [displayLayout] into per-monitor bounds for snap hit-testing,
/// omitting input-only outputs and falling back to [viewSize] before a display
/// layout arrives.
List<DesktopSnapMonitorRect> desktopSnapMonitorsForLayout(
  DisplayLayout? displayLayout,
  Size viewSize,
) {
  final outputs = displayLayout?.outputs;
  if (outputs != null && outputs.isNotEmpty) {
    final monitors = <DesktopSnapMonitorRect>[
      for (final output in outputs)
        if (!output.inputOnly && !output.logicalRect.isEmpty)
          DesktopSnapMonitorRect(
            monitorId: output.monitorId,
            left: output.logicalRect.left,
            top: output.logicalRect.top,
            width: output.logicalRect.width,
            height: output.logicalRect.height,
            shellScale: displayLayout!.shellScaleOf(output.monitorId),
          ),
    ];
    if (monitors.isNotEmpty) {
      return monitors;
    }
  }
  if (viewSize.isEmpty) {
    return const <DesktopSnapMonitorRect>[];
  }
  return <DesktopSnapMonitorRect>[
    DesktopSnapMonitorRect(
      monitorId: null,
      left: 0.0,
      top: 0.0,
      width: viewSize.width,
      height: viewSize.height,
    ),
  ];
}

final desktopSnapPreviewProvider =
    NotifierProvider<DesktopSnapPreviewController, DesktopSnapPreviewState?>(
      DesktopSnapPreviewController.new,
    );

/// Tracks the active stacking-layout window move, asks the compositor to
/// resolve hovered snap zones via `resolveWindowPlace`, and reports the target
/// to apply via `placeWindow` when the drag releases.
class DesktopSnapPreviewController extends Notifier<DesktopSnapPreviewState?> {
  DenialWindow? _activeWindow;
  Rect? _initialContentRect;
  Offset? _lastCursorPosition;
  Offset? _dragStartCursor;
  bool _moved = false;
  DesktopSnapZoneSelection? _currentTarget;
  bool _currentTargetRefused = false;
  int _resolveGeneration = 0;

  @override
  DesktopSnapPreviewState? build() {
    ref.onDispose(_resetSession);
    return null;
  }

  /// Starts tracking a native move grab for [window].
  void beginMove(DenialWindow window, {required Rect initialContentRect}) {
    if (!_snappingAllowedFor(window.objectId)) {
      cancel();
      return;
    }
    _activeWindow = window;
    _initialContentRect = initialContentRect;
    _dragStartCursor = null;
    _moved = false;
    _currentTarget = null;
    _currentTargetRefused = false;
    _resolveGeneration += 1;
    if (state != null) {
      state = null;
    }
  }

  /// Notes an authoritative native move update so a single large pointer jump
  /// from rest activates snap hit-testing on the same tick.
  void noteMoveUpdate(int objectId, Rect contentRect) {
    final activeWindow = _activeWindow;
    if (activeWindow == null || activeWindow.objectId != objectId) {
      return;
    }
    if (!_snappingAllowedFor(objectId)) {
      cancel();
      return;
    }
    if (_moved) {
      return;
    }
    if (!_movedBeyondThreshold(contentRect)) {
      return;
    }
    _moved = true;
    final cursor = _lastCursorPosition;
    if (cursor != null) {
      _evaluateAt(activeWindow, cursor);
    }
  }

  /// Records the latest scene-space pointer or touch-drag coordinate and
  /// updates the active snap target while a floating move is in progress.
  void updateCursorPosition(Offset position) {
    if (!position.dx.isFinite || !position.dy.isFinite) {
      return;
    }
    _lastCursorPosition = position;
    final activeWindow = _activeWindow;
    if (activeWindow == null) {
      return;
    }
    if (!_snappingAllowedFor(activeWindow.objectId)) {
      cancel();
      return;
    }
    if (!_moved) {
      final start = _dragStartCursor;
      if (start == null) {
        _dragStartCursor = position;
        return;
      }
      if ((position - start).distanceSquared <
          _snapDragActivationDistanceSquared) {
        return;
      }
      _moved = true;
    }
    _evaluateAt(activeWindow, position);
  }

  /// Ends tracking for [objectId] and returns the snap target to apply if the
  /// pointer released inside a valid snap zone.
  ({DenialWindow window, DesktopSnapZoneSelection target})? endMove(
    int objectId, {
    Rect? finalContentRect,
  }) {
    final activeWindow = _activeWindow;
    if (activeWindow == null || activeWindow.objectId != objectId) {
      return null;
    }
    final allowed = _snappingAllowedFor(objectId);
    if (!_moved &&
        allowed &&
        finalContentRect != null &&
        _movedBeyondThreshold(finalContentRect) &&
        _lastCursorPosition != null) {
      _moved = true;
      _currentTarget = _resolveZoneAt(_lastCursorPosition!);
      _currentTargetRefused = false;
    }
    final target = _currentTarget;
    final shouldSnap =
        _moved && target != null && !_currentTargetRefused && allowed;
    _resetSession();
    if (state != null) {
      state = null;
    }
    if (!shouldSnap) {
      return null;
    }
    return (window: activeWindow, target: target);
  }

  /// Re-evaluates the current snap target after display topology or work area
  /// changes during an active drag.
  void reevaluate() {
    final activeWindow = _activeWindow;
    final cursor = _lastCursorPosition;
    if (activeWindow == null || !_moved || cursor == null) {
      return;
    }
    if (!_snappingAllowedFor(activeWindow.objectId)) {
      cancel();
      return;
    }
    _evaluateAt(activeWindow, cursor, forceResolve: true);
  }

  /// Cancels an active snap session if workspace state made it invalid (for
  /// example entering overview or closing/minimizing the dragged window).
  void syncWorkspace(DesktopWorkspaceState workspace) {
    final activeWindow = _activeWindow;
    if (activeWindow == null) {
      return;
    }
    final placement = workspace.placements[activeWindow.objectId];
    if (workspace.overviewActive ||
        placement == null ||
        placement.fullscreen ||
        placement.minimized) {
      cancel();
    }
  }

  /// Cancels any active snap session if [objectId] is the tracked window (or
  /// unconditionally when [objectId] is null).
  void cancel({int? objectId}) {
    if (objectId != null && _activeWindow?.objectId != objectId) {
      return;
    }
    _resetSession();
    if (state != null) {
      state = null;
    }
  }

  bool _movedBeyondThreshold(Rect contentRect) {
    final initial = _initialContentRect;
    if (initial == null) {
      return false;
    }
    return (contentRect.topLeft - initial.topLeft).distanceSquared >=
        _snapDragActivationDistanceSquared;
  }

  bool _snappingAllowedFor(int objectId) {
    final layout = ref.read(shellSettingsProvider).layout;
    if (!layout.snapZones ||
        layout.windowLayout != DesktopWindowLayout.stacking) {
      return false;
    }
    final workspace = ref.read(desktopWorkspaceProvider);
    if (workspace.overviewActive) {
      return false;
    }
    final placement = workspace.placements[objectId];
    return placement != null && !placement.fullscreen && !placement.minimized;
  }

  DesktopSnapZoneSelection? _resolveZoneAt(Offset pointer) {
    final displayLayout = ref.read(deskDisplayLayoutProvider);
    final viewSize = ref.read(desktopWorkspaceProvider).viewSize;
    final monitors = desktopSnapMonitorsForLayout(displayLayout, viewSize);
    return resolveDesktopSnapZone(
      pointerX: pointer.dx,
      pointerY: pointer.dy,
      monitors: monitors,
      current: _currentTarget,
    );
  }

  void _evaluateAt(
    DenialWindow window,
    Offset pointer, {
    bool forceResolve = false,
  }) {
    final next = _resolveZoneAt(pointer);
    if (!forceResolve && next == _currentTarget) {
      return;
    }
    final targetChanged = next != _currentTarget;
    _currentTarget = next;
    _currentTargetRefused = false;
    final generation = ++_resolveGeneration;
    if (next == null) {
      if (state != null) {
        state = null;
      }
      return;
    }
    unawaited(
      _resolvePreview(
        window: window,
        target: next,
        generation: generation,
        haptic: targetChanged,
      ),
    );
  }

  Future<void> _resolvePreview({
    required DenialWindow window,
    required DesktopSnapZoneSelection target,
    required int generation,
    required bool haptic,
  }) async {
    final result = await ref
        .read(denialBridgeProvider)
        .resolveWindowPlace(window, target.toWindowPlace());
    if (!ref.mounted ||
        _activeWindow?.objectId != window.objectId ||
        _resolveGeneration != generation) {
      return;
    }
    if (result.refused || result.frame.isEmpty) {
      _currentTargetRefused = true;
      if (state != null) {
        state = null;
      }
      return;
    }
    if (haptic) {
      ref.read(hapticsServiceProvider).tick();
    }
    state = DesktopSnapPreviewState(
      windowObjectId: window.objectId,
      target: target,
      frame: result.frame,
      monitorId: result.monitorId ?? target.monitorId,
    );
  }

  void _resetSession() {
    _activeWindow = null;
    _initialContentRect = null;
    _dragStartCursor = null;
    _moved = false;
    _currentTarget = null;
    _currentTargetRefused = false;
    _resolveGeneration += 1;
  }
}
