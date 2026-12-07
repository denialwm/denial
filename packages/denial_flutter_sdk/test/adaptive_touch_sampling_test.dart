import 'dart:ui' as ui;

import 'package:denial_flutter_sdk/src/core/denial_shell_bootstrap.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('adapts sampling offset down for 131 Hz panel', () {
    final updates = <Duration>[];
    final tracker = AdaptiveTouchSamplingOffset(onOffsetChanged: updates.add);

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
    expect(tracker.currentOffset.inMicroseconds, -8200);
  });

  test('tightens sampling offset for 240 Hz and 360 Hz panels', () {
    final updates = <Duration>[];
    final tracker = AdaptiveTouchSamplingOffset(onOffsetChanged: updates.add);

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
    expect(tracker.currentOffset.inMicroseconds, -4767);

    // Switching to 360 Hz clamps at -4000 us.
    for (var i = 0; i < 64; i++) {
      ts += 2778;
      tracker.observeSample(
        device: 1,
        change: ui.PointerChange.move,
        timestampUs: ts,
      );
    }
    expect(tracker.currentOffset.inMicroseconds, -4000);
  });

  test('ignores pauses and double-intervals on 180 Hz panel', () {
    final updates = <Duration>[];
    final tracker = AdaptiveTouchSamplingOffset(onOffsetChanged: updates.add);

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

    // Median stays at 5556 us (within 500 us hysteresis of initial -6000 us).
    expect(tracker.currentOffset.inMicroseconds, -6000);
  });
}
