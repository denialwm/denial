import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart' show Rect;

/// Keeps a minimizing window on the foreground scene plane until it has slid
/// below the desktop, then exposes a separate desktop-widget entrance phase.
///
/// With a target, such as its button in a dock, the window shrinks into that
/// instead and fades out there. It rests below the desktop all the same, still
/// faded out, and grows out of its target when it comes back.
///
/// The compositor publishes the minimized state before Flutter's transition
/// starts. Moving the window to the wallpaper plane in that same frame lets a
/// maximized or fullscreen window cover the entire animation. This controller
/// delays the plane handoff until the foreground exit has completed.
class DesktopMinimizeLayerHandoffController {
  DesktopMinimizeLayerHandoffController({
    required this.handoffDelay,
    required this.desktopEntryDuration,
    required this.onChanged,
  }) : assert(!handoffDelay.isNegative),
       assert(!desktopEntryDuration.isNegative);

  final Duration handoffDelay;
  final Duration desktopEntryDuration;
  final VoidCallback onChanged;
  final Map<int, _DesktopMinimizeLayerTransition> _pending =
      <int, _DesktopMinimizeLayerTransition>{};
  final Set<int> _absorbed = <int>{};
  final Map<int, Rect> _origins = <int, Rect>{};

  bool keepsOnForeground(int objectId) =>
      _pending[objectId]?.phase == _DesktopMinimizeLayerPhase.foreground;

  bool slidesIntoDesktop(int objectId) =>
      _pending[objectId]?.phase == _DesktopMinimizeLayerPhase.desktopEntry;

  /// The frame a window on the foreground shrinks into, or null without a
  /// target.
  Rect? targetOf(int objectId) => _pending[objectId]?.target;

  /// Whether a window went into its target, and is faded out for it.
  bool absorbs(int objectId) => _absorbed.contains(objectId);

  /// The frame a window that was minimized came back out of.
  Rect? originOf(int objectId) => _origins[objectId];

  void begin(int objectId, {required bool animate, Rect? target}) {
    cancel(objectId);
    _origins.remove(objectId);
    if (!animate || handoffDelay == Duration.zero) {
      return;
    }

    if (target != null) {
      _absorbed.add(objectId);
    }
    final transition = _DesktopMinimizeLayerTransition(target);
    _pending[objectId] = transition;
    transition.timers.addAll(<Timer>[
      Timer(handoffDelay, () {
        if (!identical(_pending[objectId], transition)) {
          return;
        }
        transition.phase = _DesktopMinimizeLayerPhase.desktopEntry;
        onChanged();
      }),
      Timer(handoffDelay + desktopEntryDuration, () {
        if (identical(_pending[objectId], transition)) {
          _pending.remove(objectId);
          onChanged();
        }
      }),
    ]);
  }

  /// The window is no longer minimized. With an [origin] it grows out of that.
  void restore(int objectId, {Rect? origin}) {
    cancel(objectId);
    if (origin != null) {
      _origins[objectId] = origin;
    }
  }

  /// Windows that are [shown] while minimized, as in the overview, are no
  /// longer in their targets.
  void reveal(bool Function(int objectId) shown) =>
      _absorbed.removeWhere(shown);

  void cancel(int objectId) {
    _absorbed.remove(objectId);
    final transition = _pending.remove(objectId);
    if (transition == null) {
      return;
    }
    for (final timer in transition.timers) {
      timer.cancel();
    }
  }

  void retainOnly(Set<int> objectIds) {
    final removed = _pending.keys
        .where((objectId) => !objectIds.contains(objectId))
        .toList(growable: false);
    for (final objectId in removed) {
      cancel(objectId);
    }
    _absorbed.removeWhere((objectId) => !objectIds.contains(objectId));
    _origins.removeWhere((objectId, _) => !objectIds.contains(objectId));
  }

  void dispose() {
    for (final objectId in _pending.keys.toList(growable: false)) {
      cancel(objectId);
    }
  }
}

enum _DesktopMinimizeLayerPhase { foreground, desktopEntry }

class _DesktopMinimizeLayerTransition {
  _DesktopMinimizeLayerTransition(this.target);

  final Rect? target;
  _DesktopMinimizeLayerPhase phase = _DesktopMinimizeLayerPhase.foreground;
  final List<Timer> timers = <Timer>[];
}

/// Animates already-minimized windows when their resting placement preference
/// changes between desktop widgets and the off-screen store.
class DesktopMinimizedPlacementTransitionController {
  DesktopMinimizedPlacementTransitionController({
    required this.duration,
    required this.onChanged,
  }) : assert(!duration.isNegative);

  final Duration duration;
  final VoidCallback onChanged;
  final Map<int, _DesktopMinimizedPlacementPhase> _phases =
      <int, _DesktopMinimizedPlacementPhase>{};
  Timer? _timer;

  bool usesDesktopPlacement(int objectId, {required bool configuredDesktop}) {
    return switch (_phases[objectId]) {
      _DesktopMinimizedPlacementPhase.desktopEntry ||
      _DesktopMinimizedPlacementPhase.desktopExit => true,
      _DesktopMinimizedPlacementPhase.offscreenCommitted => false,
      null => configuredDesktop,
    };
  }

  bool entersDesktop(int objectId) =>
      _phases[objectId] == _DesktopMinimizedPlacementPhase.desktopEntry;

  bool exitsDesktop(int objectId) =>
      _phases[objectId] == _DesktopMinimizedPlacementPhase.desktopExit;

  bool commitsOffscreen(int objectId) =>
      _phases[objectId] == _DesktopMinimizedPlacementPhase.offscreenCommitted;

  void begin(
    Iterable<int> objectIds, {
    required bool toDesktop,
    required bool animate,
  }) {
    cancel();
    final ids = objectIds.toSet();
    if (!animate || duration == Duration.zero || ids.isEmpty) {
      return;
    }
    final phase = toDesktop
        ? _DesktopMinimizedPlacementPhase.desktopEntry
        : _DesktopMinimizedPlacementPhase.desktopExit;
    for (final objectId in ids) {
      _phases[objectId] = phase;
    }
    _timer = Timer(duration, () {
      _timer = null;
      if (toDesktop) {
        _phases.clear();
      } else {
        for (final objectId in _phases.keys.toList(growable: false)) {
          _phases[objectId] =
              _DesktopMinimizedPlacementPhase.offscreenCommitted;
        }
      }
      onChanged();
    });
  }

  void retainOnly(Set<int> objectIds) {
    _phases.removeWhere((objectId, _) => !objectIds.contains(objectId));
    if (_phases.isEmpty) {
      _timer?.cancel();
      _timer = null;
    }
  }

  void cancel() {
    _timer?.cancel();
    _timer = null;
    _phases.clear();
  }

  void dispose() => cancel();
}

enum _DesktopMinimizedPlacementPhase {
  desktopEntry,
  desktopExit,
  offscreenCommitted,
}
