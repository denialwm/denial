import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/platform.dart' show DenialBridge;
import 'package:denial_flutter_sdk/state.dart';

import 'color_grade.dart';

/// The desktop grade, for the shade's saturation bar. It reads the grade when
/// the bar shows and changes only its saturation, so the rest of the grade
/// (set in Settings) stays as it is. Null until deniald answers.
final desktopSaturationProvider =
    NotifierProvider.autoDispose<DesktopSaturation, ColorGrade?>(
      DesktopSaturation.new,
    );

/// Saturation on the bar: grey at the bottom, unchanged in the middle,
/// double at the top.
double saturationBarValue(ColorGrade grade) =>
    (grade.slider(GradeSlider.saturation) + 1) / 2;

/// The saturation a bar position means; near the middle it is none.
double saturationFromBar(double value) {
  final saturation = value.clamp(0.0, 1.0) * 2 - 1;
  return saturation.abs() < 0.04 ? 0 : saturation;
}

/// Color on the display dialog's bar: grey at the bottom, the picture's own
/// color at the top. A grade that adds saturation reads as the top.
double colorBarValue(ColorGrade grade) =>
    (1 + grade.slider(GradeSlider.saturation)).clamp(0.0, 1.0);

/// The saturation a color bar position means; near the top it is none.
double saturationFromColorBar(double value) {
  final saturation = value.clamp(0.0, 1.0) - 1;
  return saturation > -0.02 ? 0 : saturation;
}

class DesktopSaturation extends Notifier<ColorGrade?> {
  ({ColorGrade grade, bool save})? _queued;
  bool _sending = false;

  @override
  ColorGrade? build() {
    unawaited(_load());
    return null;
  }

  Future<void> _load() async {
    final Map<String, Object?> result;
    try {
      result = await ref.read(denialBridgeProvider).readColorGrade();
    } on Object {
      return;
    }
    if (ref.mounted && state == null) {
      state = ColorGrade.fromJson(result['grade']);
    }
  }

  /// The bar moved to [value]; [save] once it is let go.
  void set(double value, {required bool save}) =>
      setSaturation(saturationFromBar(value), save: save);

  /// The grade's saturation, -1 grey to 1 double; [save] once let go.
  void setSaturation(double saturation, {required bool save}) {
    final grade = state;
    if (grade == null) return;
    final next = grade.withSlider(GradeSlider.saturation, saturation);
    state = next;
    final keepSave = _queued?.save ?? false;
    _queued = (grade: next, save: save || keepSave);
    if (!_sending) unawaited(_drain(ref.read(denialBridgeProvider)));
  }

  /// One request at a time; while one is out, only the newest grade waits.
  /// The bridge is read once, so a release after the shade closed still
  /// saves.
  Future<void> _drain(DenialBridge bridge) async {
    _sending = true;
    for (var next = _queued; next != null; next = _queued) {
      _queued = null;
      try {
        await bridge.writeColorGrade(
          grade: next.grade.toJson(),
          save: next.save,
        );
      } on Object {
        // The bar keeps its level; the next move tries again.
      }
    }
    _sending = false;
  }
}
