import 'dart:ui' show Offset, Size;

import 'package:denial_flutter_sdk/environment.dart';
import 'package:denial_flutter_sdk/models.dart' show DenialOutputTransform;
import 'package:denial_flutter_sdk/surfaces.dart' show DisplayOutput;
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('a camera is a place on the panel', () {
    expect(
      FrontCamera.parse(
        '{"panel_width": 1264, "panel_height": 2780, '
        '"center_x": 632, "center_y": 79}',
      ),
      const FrontCamera(center: Offset(0.5, 79 / 2780)),
    );
    expect(
      FrontCamera.parse(
        '{"panel_width": 1000, "panel_height": 2000, "center_x": 500, '
        '"center_y": 80.5, "under_display": true, "later": 1}',
      ),
      const FrontCamera(center: Offset(0.5, 0.04025), underDisplay: true),
    );
    expect(
      FrontCamera.parse(
        '{"panel_width": 1000, "panel_height": 2000, "center_x": 100, '
        '"center_y": 80, "radius": 30}',
      ),
      const FrontCamera(center: Offset(0.1, 0.04), radius: 0.03),
    );
    expect(
      FrontCamera.parse(
        '{"panel_width": 1000, "panel_height": 2000, "center_x": 100, '
        '"center_y": 80, "radius": "30"}',
      ),
      const FrontCamera(center: Offset(0.1, 0.04)),
    );
  });

  test('its hole is where the turned screen has it', () {
    const camera = FrontCamera(center: Offset(0.1, 0.04), radius: 0.03);
    // The camera 50 across and 40 down, and 15 in reach.
    for (final (transform, size, x, y) in [
      (DenialOutputTransform.normal, const Size(500, 1000), 50, 40),
      (DenialOutputTransform.rotate90, const Size(1000, 500), 960, 50),
      (DenialOutputTransform.rotate180, const Size(500, 1000), 450, 960),
      (DenialOutputTransform.rotate270, const Size(1000, 500), 40, 450),
    ]) {
      final hole = camera.holeIn(_screen(size, transform: transform))!;
      final reason = transform.name;
      expect(hole.center.dx, closeTo(x, 1e-9), reason: reason);
      expect(hole.center.dy, closeTo(y, 1e-9), reason: reason);
      expect(hole.width, closeTo(30, 1e-9), reason: reason);
      expect(hole.height, closeTo(30, 1e-9), reason: reason);
    }
  });

  test('a monitor has no hole, nor a camera behind the pixels', () {
    const size = Size(500, 1000);
    const center = Offset(0.1, 0.04);
    const camera = FrontCamera(center: center);
    expect(camera.holeIn(_screen(size))!.width, closeTo(40, 1e-9));
    expect(camera.holeIn(_screen(size, name: 'DP-1')), isNull);
    expect(
      const FrontCamera(
        center: center,
        underDisplay: true,
      ).holeIn(_screen(size)),
      isNull,
    );
  });

  test('anything else is no camera', () {
    for (final text in [
      '',
      '[]',
      '{}',
      '{"panel_width": 1000, "panel_height": 2000, "center_x": 500}',
      '{"panel_width": 0, "panel_height": 0, "center_x": 0, "center_y": 0}',
      '{"panel_width": 1000, "panel_height": 2000, "center_x": 500, '
          '"center_y": 2000}',
      '{"panel_width": "1000", "panel_height": 2000, "center_x": 500, '
          '"center_y": 80}',
    ]) {
      expect(FrontCamera.parse(text), isNull, reason: text);
    }
  });
}

DisplayOutput _screen(
  Size size, {
  String name = 'DSI-1',
  DenialOutputTransform transform = DenialOutputTransform.normal,
}) => DisplayOutput(
  monitorId: 1,
  name: name,
  logicalRect: const Offset(300, 200) & size,
  pixelSize: size * 2,
  scale: 2,
  refreshRate: 60,
  transform: transform,
);
