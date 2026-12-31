import 'package:denial_flutter_sdk/lifecycle.dart' show NotifierLifecycle;

import 'dart:async';
import 'dart:collection';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/platform.dart';
import 'package:denial_flutter_sdk/settings.dart' show alarmVolumeMinimum;
import 'package:denial_flutter_sdk/state.dart';

final systemLevelHudVisibleDurationProvider = Provider<Duration>(
  (ref) => const Duration(milliseconds: 1200),
);

typedef SystemLevelHudSignals = ({
  Stream<DenialAudioState> audio,
  Stream<DenialCallVolume> calls,
  Stream<DenialRingVolume> ring,
  Stream<DenialRingVolume> alarm,
  Stream<DenialBrightnessState> brightness,
});

final systemLevelHudSignalsProvider = Provider<SystemLevelHudSignals>((ref) {
  final bridge = ref.watch(denialBridgeProvider);
  return (
    audio: bridge.audioStates,
    calls: bridge.callVolumes,
    ring: bridge.ringVolumes,
    alarm: bridge.alarmVolumes,
    brightness: bridge.brightnessStates,
  );
});

final systemLevelHudAudioSuppressionProvider =
    Provider<SystemLevelHudAudioSuppression>(
      (ref) => SystemLevelHudAudioSuppression(),
    );

/// Tracks native audio acknowledgements that should update controls without
/// presenting the system-level HUD.
class SystemLevelHudAudioSuppression {
  static const int _maximumPendingRequests = 64;

  final LinkedHashSet<int> _pendingRequests = LinkedHashSet<int>();

  void suppress(int requestSerial) {
    if (requestSerial == 0) {
      return;
    }
    _pendingRequests
      ..remove(requestSerial)
      ..add(requestSerial);
    if (_pendingRequests.length > _maximumPendingRequests) {
      _pendingRequests.remove(_pendingRequests.first);
    }
  }

  bool consume(int requestSerial) =>
      requestSerial != 0 && _pendingRequests.remove(requestSerial);
}

final systemLevelHudProvider =
    NotifierProvider<SystemLevelHudController, SystemLevelHudState?>(
      SystemLevelHudController.new,
    );

enum SystemLevelHudKind { brightness, audio }

enum SystemLevelAudioTarget { media, call, ring, alarm }

@immutable
class SystemLevelHudState {
  const SystemLevelHudState({
    required this.kind,
    required this.level,
    required this.muted,
    required this.limitReached,
    required this.visible,
    required this.revision,
    this.monitorId,
    this.callVolumeMax,
    this.audioTarget = SystemLevelAudioTarget.media,
    double? previousLevel,
  }) : previousLevel = previousLevel ?? level;

  final SystemLevelHudKind kind;
  final int? monitorId;
  final int? callVolumeMax;
  final SystemLevelAudioTarget audioTarget;
  final double level;
  final bool muted;
  final bool limitReached;
  final bool visible;

  /// The level before this change, so the HUD can move from it.
  final double previousLevel;

  /// Changes every time a native update is presented in the HUD.
  final int revision;

  SystemLevelHudState copyWith({bool? visible}) {
    return SystemLevelHudState(
      kind: kind,
      monitorId: monitorId,
      callVolumeMax: callVolumeMax,
      audioTarget: audioTarget,
      level: level,
      muted: muted,
      limitReached: limitReached,
      visible: visible ?? this.visible,
      revision: revision,
      previousLevel: previousLevel,
    );
  }
}

/// Presents the most recent native brightness update or output-volume change.
///
/// Keeping both signals in one controller ensures that rapid changes across
/// the two controls replace one another instead of painting overlapping HUDs.
class SystemLevelHudController extends Notifier<SystemLevelHudState?>
    with NotifierLifecycle<SystemLevelHudState?> {
  @override
  SystemLevelHudState? build() {
    final signals = ref.watch(systemLevelHudSignalsProvider);
    _audioSuppression = ref.watch(systemLevelHudAudioSuppressionProvider);
    _visibleDuration = ref.watch(systemLevelHudVisibleDurationProvider);
    _hideTimer = null;
    _revision = 0;
    _lastAudioLevel = null;
    _lastAudioMuted = null;
    _buildGeneration = beginBuildGeneration();
    final generation = _buildGeneration;
    final brightnessSubscription = signals.brightness.listen(
      (update) => _handleBrightnessState(update, generation),
    );
    final audioSubscription = signals.audio.listen(
      (update) => _handleAudioState(update, generation),
    );
    cancelOnDispose(brightnessSubscription);
    cancelOnDispose(audioSubscription);
    cancelOnDispose(
      signals.calls.listen((call) {
        if (!isBuildGenerationActive(generation)) return;
        _show(
          kind: SystemLevelHudKind.audio,
          audioTarget: SystemLevelAudioTarget.call,
          level: call.step / call.maximum,
          previousLevel: call.previous / call.maximum,
          muted: false,
          limitReached: call.step == 0 || call.step == call.maximum,
          callVolumeMax: call.maximum,
        );
      }),
    );
    for (final (volumes, target, lowest) in [
      (signals.ring, SystemLevelAudioTarget.ring, 0.0),
      (signals.alarm, SystemLevelAudioTarget.alarm, alarmVolumeMinimum),
    ]) {
      cancelOnDispose(
        volumes.listen((volume) {
          if (!isBuildGenerationActive(generation)) return;
          final level = volume.level.clamp(0.0, 1.0).toDouble();
          _show(
            kind: SystemLevelHudKind.audio,
            audioTarget: target,
            level: level,
            previousLevel: volume.previous.clamp(0.0, 1.0).toDouble(),
            muted: level <= 0,
            limitReached: level <= lowest || level >= 1,
          );
        }),
      );
    }
    ref.onDispose(() {
      _hideTimer?.cancel();
      _hideTimer = null;
    });
    return null;
  }

  late Duration _visibleDuration;
  late SystemLevelHudAudioSuppression _audioSuppression;
  late int _buildGeneration;
  Timer? _hideTimer;
  int _revision = 0;
  double? _lastAudioLevel;
  bool? _lastAudioMuted;

  void _handleBrightnessState(DenialBrightnessState update, int generation) {
    if (!isBuildGenerationActive(generation) ||
        update.completesRead ||
        update.automatic) {
      return;
    }
    _show(
      kind: SystemLevelHudKind.brightness,
      monitorId: update.monitorId,
      level: update.level,
      muted: false,
      limitReached: update.level <= 0 || update.level >= 1,
    );
  }

  void _handleAudioState(DenialAudioState update, int generation) {
    if (!isBuildGenerationActive(generation)) {
      return;
    }
    final level = update.level.clamp(0.0, 1.0).toDouble();
    final previousLevel = _lastAudioLevel;
    final previousMuted = _lastAudioMuted;
    _lastAudioLevel = level;
    _lastAudioMuted = update.muted;
    final suppressed = _audioSuppression.consume(update.requestSerial);
    // PulseAudio republishes the sink level for stream lifecycle events.
    // Reconciliation reads, and the level a new audio service or output comes
    // with, establish the baseline without presenting the HUD.
    // A Pulse notification (including a profile switch or ringtone boost) must
    // not replace the call, ring or alarm slider. The first media key after hangup
    // can replace it.
    final showingNonMedia =
        state != null &&
        state!.visible &&
        state!.kind == SystemLevelHudKind.audio &&
        state!.audioTarget != SystemLevelAudioTarget.media;
    if (showingNonMedia && !update.fromKey) return;
    if (!showingNonMedia &&
        (update.completesRead ||
            update.startingPoint ||
            (previousLevel == level &&
                previousMuted == update.muted &&
                !update.limitReached) ||
            suppressed)) {
      return;
    }
    _show(
      kind: SystemLevelHudKind.audio,
      audioTarget: SystemLevelAudioTarget.media,
      level: level,
      previousLevel: previousLevel,
      muted: update.muted,
      limitReached: update.limitReached,
    );
  }

  void _show({
    required SystemLevelHudKind kind,
    required double level,
    required bool muted,
    required bool limitReached,
    int? monitorId,
    int? callVolumeMax,
    SystemLevelAudioTarget audioTarget = SystemLevelAudioTarget.media,
    double? previousLevel,
  }) {
    _hideTimer?.cancel();
    _revision += 1;
    state = SystemLevelHudState(
      kind: kind,
      monitorId: monitorId,
      callVolumeMax: callVolumeMax,
      audioTarget: audioTarget,
      level: level.clamp(0.0, 1.0).toDouble(),
      muted: muted,
      limitReached: limitReached,
      visible: true,
      revision: _revision,
      previousLevel: previousLevel?.clamp(0.0, 1.0).toDouble(),
    );
    final generation = _buildGeneration;
    _hideTimer = Timer(_visibleDuration, () {
      if (!isBuildGenerationActive(generation)) {
        return;
      }
      final current = state;
      if (current != null) {
        state = current.copyWith(visible: false);
      }
    });
  }

  void completeDismissal(int revision) {
    final current = state;
    if (current == null || current.revision != revision || current.visible) {
      return;
    }
    state = null;
  }
}
