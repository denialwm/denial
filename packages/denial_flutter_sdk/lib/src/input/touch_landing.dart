import 'dart:ui' as ui;

import 'package:flutter/gestures.dart' show PointerEvent;

/// Where each finger really came down.
///
/// Flutter resamples touches to the frame, and starts a touch at the place its
/// first frame shows: a fast swipe can be a finger's width on its way by then.
/// A control that asks where a swipe began, rather than where it is, asks here.
abstract final class TouchLanding {
  /// More than the fingers of two hands: a finger can be up again before its
  /// resampled press arrives, so a place outlives its touch.
  static const int _kept = 16;
  static final Map<int, ui.Offset> _places = <int, ui.Offset>{};

  /// Notes the presses in [packet], before Flutter takes it.
  static void observePacket(
    ui.PointerDataPacket packet, {
    double? Function(int viewId) devicePixelRatio = _devicePixelRatio,
  }) {
    for (final data in packet.data) {
      if (data.change != ui.PointerChange.down ||
          data.kind != ui.PointerDeviceKind.touch) {
        continue;
      }
      final ratio = devicePixelRatio(data.viewId);
      if (ratio == null || ratio <= 0.0) continue;
      _places.remove(data.pointerIdentifier);
      if (_places.length >= _kept) _places.remove(_places.keys.first);
      _places[data.pointerIdentifier] =
          ui.Offset(data.physicalX, data.physicalY) / ratio;
    }
  }

  static double? _devicePixelRatio(int viewId) =>
      ui.PlatformDispatcher.instance.view(id: viewId)?.devicePixelRatio;

  /// Where the touch of [event] came down, in the coordinates of its
  /// [PointerEvent.localPosition]; that position itself where nothing was
  /// resampled, as for a mouse.
  static ui.Offset localPosition(PointerEvent event) {
    final place = _places[event.pointer];
    return place == null
        ? event.localPosition
        : PointerEvent.transformPosition(event.transform, place);
  }
}
