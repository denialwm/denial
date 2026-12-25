import 'dart:typed_data' show ByteData;

import 'package:flutter/foundation.dart' show visibleForTesting;
import 'package:flutter/gestures.dart';
import 'package:flutter/scheduler.dart' show SchedulerBinding;
import 'package:flutter/services.dart' show ServicesBinding;

/// What moves the shell's own surfaces. The index is the message's byte.
enum ShellMotion { still, animated, dragged }

/// Tells deniald while the shell itself moves, so a platform that lets Denial
/// raise its GPU clock holds it at the top for that motion only: a finger
/// dragging the shade or the overview, or an animation, such as an arriving
/// banner, that no input drives. Input to an application is not shell motion.
///
/// An animation is a ticker that has scheduled the next frame; a one-off frame
/// callback is not, so two consecutive frames are required. A drag is a
/// pointer that is down and has left the touch slop. Only changes are sent,
/// never one message per frame.
class ShellMotionActivity {
  @visibleForTesting
  ShellMotionActivity(this._send);

  static const String _channel = 'denial/animation';

  final void Function(ShellMotion motion) _send;
  final Map<int, Offset> _pressed = <int, Offset>{};
  bool _dragging = false;
  int _animatedFrames = 0;
  ShellMotion _reported = ShellMotion.still;

  static void install() {
    final activity = ShellMotionActivity(
      (motion) => ServicesBinding.instance.defaultBinaryMessenger.send(
        _channel,
        ByteData(1)..setUint8(0, motion.index),
      ),
    );
    SchedulerBinding.instance.addPersistentFrameCallback(
      (_) => activity.frame(
        animating: SchedulerBinding.instance.transientCallbackCount > 0,
      ),
    );
    GestureBinding.instance.pointerRouter.addGlobalRoute(activity.pointer);
  }

  void frame({required bool animating}) {
    _animatedFrames = animating ? _animatedFrames + 1 : 0;
    _report();
  }

  void pointer(PointerEvent event) {
    switch (event) {
      case PointerDownEvent():
        _pressed[event.pointer] = event.position;
      case PointerMoveEvent():
        if (_dragging) return;
        final start = _pressed[event.pointer];
        if (start == null ||
            (event.position - start).distanceSquared <=
                kTouchSlop * kTouchSlop) {
          return;
        }
        _dragging = true;
        _report();
      case PointerUpEvent() || PointerCancelEvent():
        _pressed.remove(event.pointer);
        if (_pressed.isNotEmpty || !_dragging) return;
        _dragging = false;
        _report();
    }
  }

  void _report() {
    final motion = _dragging
        ? ShellMotion.dragged
        : _animatedFrames >= 2
        ? ShellMotion.animated
        : ShellMotion.still;
    if (motion == _reported) return;
    _reported = motion;
    _send(motion);
  }
}
