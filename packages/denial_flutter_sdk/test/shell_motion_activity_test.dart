import 'package:denial_flutter_sdk/src/core/shell_motion_activity.dart';
import 'package:flutter/gestures.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  late List<ShellMotion> sent;
  late ShellMotionActivity activity;
  setUp(() {
    sent = <ShellMotion>[];
    activity = ShellMotionActivity(sent.add);
  });

  test('one animated frame is not an animation, two are', () {
    activity.frame(animating: true);
    activity.frame(animating: false);
    expect(sent, isEmpty);
    activity.frame(animating: true);
    activity.frame(animating: true);
    activity.frame(animating: true);
    activity.frame(animating: false);
    expect(sent, [ShellMotion.animated, ShellMotion.still]);
  });

  test('a drag begins past the slop and gives way to its animation', () {
    activity.pointer(const PointerDownEvent(pointer: 1));
    activity.pointer(
      const PointerMoveEvent(pointer: 1, position: Offset(0, 9)),
    );
    expect(sent, isEmpty);
    activity.pointer(
      const PointerMoveEvent(pointer: 1, position: Offset(0, 40)),
    );
    activity.frame(animating: true);
    activity.frame(animating: true);
    activity.pointer(const PointerUpEvent(pointer: 1));
    activity.frame(animating: false);
    expect(sent, [
      ShellMotion.dragged,
      ShellMotion.animated,
      ShellMotion.still,
    ]);
  });

  test('a tap is no drag, and a cancelled drag ends', () {
    activity.pointer(const PointerDownEvent(pointer: 1));
    activity.pointer(const PointerUpEvent(pointer: 1));
    expect(sent, isEmpty);
    activity.pointer(const PointerDownEvent(pointer: 2));
    activity.pointer(
      const PointerMoveEvent(pointer: 2, position: Offset(40, 0)),
    );
    activity.pointer(const PointerCancelEvent(pointer: 2));
    expect(sent, [ShellMotion.dragged, ShellMotion.still]);
  });
}
