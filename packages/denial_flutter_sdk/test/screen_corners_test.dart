import 'dart:ui' show Size;

import 'package:denial_flutter_sdk/environment.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('the corners are a radius on the panel', () {
    expect(
      ScreenCorners.parse('{"panel_width": 1272, "radius": 176, "later": 1}'),
      const ScreenCorners(176 / 1272),
    );
    for (final text in [
      '',
      '[]',
      '{}',
      '{"radius": 176}',
      '{"panel_width": 1272}',
      '{"panel_width": 0, "radius": 0}',
      '{"panel_width": 1272, "radius": 0}',
      '{"panel_width": 1272, "radius": 700}',
      '{"panel_width": "1272", "radius": 176}',
    ]) {
      expect(ScreenCorners.parse(text), isNull, reason: text);
    }
  });

  test('the glass begins further in towards the top', () {
    const corners = ScreenCorners(0.1);
    for (final screen in const [Size(500, 1000), Size(1000, 500)]) {
      expect(corners.insetAt(0, screen), 50);
      // 3, 4, 5: 30 up from the circle's middle is 40 across.
      expect(corners.insetAt(20, screen), closeTo(10, 1e-9));
      expect(corners.insetAt(50, screen), 0);
      expect(corners.insetAt(80, screen), 0);
      expect(corners.insetAt(-10, screen), 50);
    }
  });
}
