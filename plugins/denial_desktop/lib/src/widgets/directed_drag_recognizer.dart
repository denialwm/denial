import 'package:flutter/gestures.dart';

/// A vertical drag that only takes the finger when [wants] its direction, down
/// for more than zero. Any other is left to what is behind it, so it can be in
/// front of a list.
class DirectedDragRecognizer extends VerticalDragGestureRecognizer {
  DirectedDragRecognizer() {
    onlyAcceptDragOnThreshold = true;
  }

  bool Function(double distance)? wants;

  @override
  bool hasSufficientGlobalDistanceToAccept(
    PointerDeviceKind pointerDeviceKind,
    double? deviceTouchSlop,
  ) =>
      super.hasSufficientGlobalDistanceToAccept(
        pointerDeviceKind,
        deviceTouchSlop,
      ) &&
      (wants?.call(globalDistanceMoved) ?? true);
}
