import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../models/display_layout.dart';
import '../platform/denial_bridge.dart';
import '../services/brightness_service.dart';
import 'display_brightness_model.dart';
import 'display_layout.dart';
import 'notifier_lifecycle.dart';

/// Each output's software dimming, the level deniald scales the gamma ramp
/// to at scanout: 1 is none. An output whose gamma ramp cannot dim has no
/// level. It follows every change, the shell's own and Settings', as
/// [displayBrightnessProvider] follows the backlight.
final displaySoftwareDimmingProvider =
    NotifierProvider<DisplaySoftwareDimmingController, DisplayBrightnessState>(
      DisplaySoftwareDimmingController.new,
    );

class DisplaySoftwareDimmingController extends Notifier<DisplayBrightnessState>
    with NotifierLifecycle<DisplayBrightnessState> {
  static const Duration _commitInterval = Duration(milliseconds: 90);

  final Map<int, Timer> _commitTimers = <int, Timer>{};
  late BrightnessService _service;
  late DisplayBrightnessModel _model;

  @override
  DisplayBrightnessState build() {
    _service = ref.watch(brightnessServiceProvider);
    final outputs = List<DisplayOutput>.unmodifiable(
      ref.watch(displayLayoutProvider)?.outputs ?? const <DisplayOutput>[],
    );
    _model = DisplayBrightnessModel(outputs.map((output) => output.monitorId));
    final generation = beginBuildGeneration();
    cancelOnDispose(
      _service.softwareDimmingStates.listen(
        (update) => _handleNativeUpdate(update, generation),
      ),
    );
    ref.onDispose(() {
      for (final timer in _commitTimers.values) {
        timer.cancel();
      }
      _commitTimers.clear();
    });
    scheduleMicrotask(() {
      if (!isBuildGenerationActive(generation)) return;
      for (final output in outputs) {
        unawaited(_refreshOutput(output, generation));
      }
    });
    return _model.state;
  }

  void setLevel(DisplayOutput output, double value) {
    if (!_recordLevel(output, value)) return;
    _commitTimers[output.monitorId] ??= Timer(
      _commitInterval,
      () => _flush(output),
    );
  }

  void commitLevel(DisplayOutput output, double value) {
    if (!_recordLevel(output, value)) return;
    _flush(output);
  }

  bool _recordLevel(DisplayOutput output, double value) {
    if (!state.levels.containsKey(output.monitorId)) return false;
    _publish(_model.setLevel(output.monitorId, value));
    return true;
  }

  void _flush(DisplayOutput output) {
    _commitTimers.remove(output.monitorId)?.cancel();
    final level = state.levels[output.monitorId];
    if (level == null) return;
    _service.applySoftwareDimming((level * 100).round(), output);
  }

  Future<void> _refreshOutput(DisplayOutput output, int generation) async {
    final model = _model;
    final token = model.beginRead(output.monitorId);
    if (token == null) return;
    double? level;
    try {
      level = await _service.readSoftwareDimming(output);
    } on Object {
      // An output that cannot answer has no level, and stops loading.
    }
    if (!isBuildGenerationActive(generation)) return;
    _publish(model.completeRead(output.monitorId, token, level));
  }

  void _handleNativeUpdate(DenialSoftwareDimmingState update, int generation) {
    // An unsupported output's read completes with no level instead.
    if (!isBuildGenerationActive(generation) || !update.supported) return;
    _publish(
      _model.nativeLevel(
        update.monitorId,
        update.level,
        completesRead: update.completesRead,
      ),
    );
  }

  void _publish(DisplayBrightnessState next) {
    if (!identical(state, next)) state = next;
  }
}
