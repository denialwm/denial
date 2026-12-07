import 'dart:ui' as ui;

import 'package:denial_flutter_sdk/src/core/denial_shell_bootstrap.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('adapts sampling offset down for 131 Hz panel on 90 Hz display', () {
    final updates = <Duration>[];
    final tracker = AdaptiveTouchSamplingOffset(
      onOffsetChanged: updates.add,
      frameIntervalUsProvider: () => 11111,
    );

    var ts = 1_000_000;
    tracker.observeSample(
      device: 1,
      change: ui.PointerChange.down,
      timestampUs: ts,
    );
    for (var i = 0; i < 20; i++) {
      ts += 7600;
      tracker.observeSample(
        device: 1,
        change: ui.PointerChange.move,
        timestampUs: ts,
      );
    }

    expect(updates, isNotEmpty);
    expect(tracker.currentOffset.inMicroseconds, -(11111 + 8200));
  });

  test('tightens sampling offset for 240 Hz and 360 Hz panels on 120 Hz display', () {
    final updates = <Duration>[];
    final tracker = AdaptiveTouchSamplingOffset(
      onOffsetChanged: updates.add,
      frameIntervalUsProvider: () => 8333,
    );

    var ts = 1_000_000;
    tracker.observeSample(
      device: 1,
      change: ui.PointerChange.down,
      timestampUs: ts,
    );
    for (var i = 0; i < 20; i++) {
      ts += 4167;
      tracker.observeSample(
        device: 1,
        change: ui.PointerChange.move,
        timestampUs: ts,
      );
    }
    expect(tracker.currentOffset.inMicroseconds, -(8333 + 4767));

    // Switching to 360 Hz clamps touch lag at 4000 us plus one frame interval.
    for (var i = 0; i < 64; i++) {
      ts += 2778;
      tracker.observeSample(
        device: 1,
        change: ui.PointerChange.move,
        timestampUs: ts,
      );
    }
    expect(tracker.currentOffset.inMicroseconds, -(8333 + 4000));
  });

  test('ignores pauses and double-intervals on 180 Hz panel on 90 Hz display', () {
    final updates = <Duration>[];
    final tracker = AdaptiveTouchSamplingOffset(
      onOffsetChanged: updates.add,
      frameIntervalUsProvider: () => 11111,
    );

    var ts = 1_000_000;
    tracker.observeSample(
      device: 1,
      change: ui.PointerChange.down,
      timestampUs: ts,
    );
    for (var i = 0; i < 24; i++) {
      // Mix in occasional 12 ms double-intervals and 45 ms stationary pauses.
      ts += (i % 9 == 0) ? 45000 : ((i % 6 == 0) ? 12000 : 5556);
      tracker.observeSample(
        device: 1,
        change: ui.PointerChange.move,
        timestampUs: ts,
      );
    }

    // Median stays at 5556 us (within 500 us hysteresis of initial 6000 us lag).
    expect(tracker.currentOffset.inMicroseconds, -(11111 + 6000));
  });

  test('recomputes sampling offset when display refresh rate changes', () {
    var frameIntervalUs = 11111;
    final updates = <Duration>[];
    final tracker = AdaptiveTouchSamplingOffset(
      onOffsetChanged: updates.add,
      frameIntervalUsProvider: () => frameIntervalUs,
    );
    expect(tracker.currentOffset.inMicroseconds, -(11111 + 6000));

    tracker.observePacket(const ui.PointerDataPacket());
    frameIntervalUs = 16667;
    tracker.observePacket(const ui.PointerDataPacket());
    expect(tracker.currentOffset.inMicroseconds, -(16667 + 6000));
  });
}
