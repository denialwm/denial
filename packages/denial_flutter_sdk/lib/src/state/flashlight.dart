import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../platform/denial_bridge.dart';
import '../services/flashlight_service.dart';
import 'notifier_lifecycle.dart';

@immutable
class FlashlightState {
  const FlashlightState({
    required this.available,
    required this.on,
    required this.level,
    required this.loaded,
  });

  factory FlashlightState.initial() => const FlashlightState(
    available: false,
    on: false,
    level: 0.5,
    loaded: false,
  );

  final bool available;
  final bool on;

  /// Active (or remembered) torch brightness in `[0.01, 1.0]`.
  final double level;
  final bool loaded;

  FlashlightState copyWith({
    bool? available,
    bool? on,
    double? level,
    bool? loaded,
  }) {
    return FlashlightState(
      available: available ?? this.available,
      on: on ?? this.on,
      level: level ?? this.level,
      loaded: loaded ?? this.loaded,
    );
  }
}

final flashlightProvider =
    NotifierProvider<FlashlightController, FlashlightState>(
      FlashlightController.new,
    );

class FlashlightController extends Notifier<FlashlightState>
    with NotifierLifecycle<FlashlightState> {
  static const Duration _commitInterval = Duration(milliseconds: 70);

  Timer? _commitTimer;
  double? _pendingLevel;
  bool _pendingOn = false;
  late FlashlightService _service;
  late int _buildGeneration;

  @override
  FlashlightState build() {
    _service = ref.watch(flashlightServiceProvider);
    _commitTimer = null;
    _pendingLevel = null;
    _pendingOn = false;
    _buildGeneration = beginBuildGeneration();
    final generation = _buildGeneration;
    final subscription = _service.states.listen(
      (update) => _handleNativeUpdate(update, generation),
    );
    cancelOnDispose(subscription);
    ref.onDispose(() {
      _commitTimer?.cancel();
      _commitTimer = null;
    });
    scheduleMicrotask(() {
      if (isBuildGenerationActive(generation)) {
        unawaited(_refresh(generation));
      }
    });
    return FlashlightState.initial();
  }

  void toggle() {
    if (!state.available) return;
    _commitTimer?.cancel();
    _commitTimer = null;
    _pendingLevel = null;
    final nextOn = !state.on;
    state = state.copyWith(on: nextOn);
    _service.apply(on: nextOn, level: nextOn ? state.level : null);
  }

  void setOn(bool on) {
    if (!state.available) return;
    _commitTimer?.cancel();
    _commitTimer = null;
    _pendingLevel = null;
    state = state.copyWith(on: on);
    _service.apply(on: on, level: on ? state.level : null);
  }

  /// Updates the torch brightness while dragging. Dragging down to zero turns
  /// the torch off while keeping the last lit level for the next tap.
  void setLevel(double value) {
    if (!state.available) return;
    final clamped = value.clamp(0.0, 1.0).toDouble();
    final turnOn = clamped >= 0.01;
    final nextLevel = turnOn ? clamped : state.level;
    state = state.copyWith(on: turnOn, level: nextLevel);
    _pendingOn = turnOn;
    _pendingLevel = turnOn ? nextLevel : null;
    _commitTimer ??= Timer(_commitInterval, _flushPending);
  }

  void commitLevel(double value) {
    if (!state.available) return;
    final clamped = value.clamp(0.0, 1.0).toDouble();
    final turnOn = clamped >= 0.01;
    final nextLevel = turnOn ? clamped : state.level;
    state = state.copyWith(on: turnOn, level: nextLevel);
    _commitTimer?.cancel();
    _commitTimer = null;
    _pendingOn = turnOn;
    _pendingLevel = turnOn ? nextLevel : null;
    _flushPending();
  }

  void _flushPending() {
    _commitTimer?.cancel();
    _commitTimer = null;
    final on = _pendingOn;
    final level = _pendingLevel;
    _pendingLevel = null;
    _service.apply(on: on, level: level);
  }

  Future<void> _refresh(int generation) async {
    DenialFlashlightState? snapshot;
    try {
      snapshot = await _service.read();
    } on Object {
      // Unreadable or unsupported backend leaves flashlight unavailable.
    }
    if (!isBuildGenerationActive(generation)) return;
    if (snapshot == null) {
      if (!state.loaded) {
        state = state.copyWith(loaded: true);
      }
      return;
    }
    _accept(snapshot);
  }

  void _handleNativeUpdate(DenialFlashlightState update, int generation) {
    if (!isBuildGenerationActive(generation)) return;
    if (_commitTimer != null) return;
    _accept(update);
  }

  void _accept(DenialFlashlightState snapshot) {
    state = FlashlightState(
      available: snapshot.available,
      on: snapshot.available && snapshot.on,
      level: snapshot.level.clamp(0.01, 1.0),
      loaded: true,
    );
  }
}
