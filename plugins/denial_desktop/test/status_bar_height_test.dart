import 'package:denial_desktop/src/state/status_bar_height.dart';
import 'package:flutter/widgets.dart';
import 'package:test/test.dart';

void main() {
  const pixel5 = '{"panel_width": 1080, "height": 120}';

  // deniald's status_bar.rs has the same numbers: both must agree on where
  // applications begin.
  test('a height in panel pixels holds at every scale', () {
    final bar = StatusBarHeight.parse(pixel5);
    for (final (scale, height) in [
      (1.0, 120.0),
      (1.75, 69.0),
      (2.0, 60.0),
      (2.25, 54.0),
      (2.4, 50.0),
      (2.5, 48.0),
      // The marks need their room where the camera no longer does.
      (3.0, 48.0),
    ]) {
      expect(bar.on(const Size(1080, 2340) / scale), height, reason: '$scale');
    }
    // The same glass at a lower resolution.
    expect(bar.on(const Size(720, 1560) / (160 / 120)), 60);
  });

  test('a phone on its side keeps the usual height', () {
    expect(StatusBarHeight.parse(pixel5).on(const Size(1170, 540)), 48);
  });

  test('a height that cannot be is the usual one', () {
    for (final text in [
      '',
      '{}',
      '{"height": 120}',
      '{"panel_width": 1080, "height": 0}',
      '{"panel_width": 1080, "height": -120}',
      '{"panel_width": 1080, "height": 120.5}',
      '{"panel_width": 1080, "height": "120"}',
      '{"panel_width": 1080, "height": 271}',
      '{"panel_width": 0, "height": 120}',
    ]) {
      expect(
        StatusBarHeight.parse(text),
        const StatusBarHeight(),
        reason: text,
      );
    }
    expect(const StatusBarHeight().on(const Size(540, 1170)), 48);
  });
}
