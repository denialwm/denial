import 'package:denial_desktop/src/state/status_bar_height.dart';
import 'package:denial_desktop/src/widgets/shade/status_glyphs.dart'
    show StatusRowMetrics;
import 'package:denial_desktop/src/widgets/shade/status_row_place.dart';
import 'package:denial_flutter_sdk/environment.dart';
import 'package:flutter/widgets.dart';
import 'package:test/test.dart';

/// Half the height of the marks.
final double _reach = const StatusRowMetrics().iconHeight / 2;

StatusRowPlace _on(
  Size screen, {
  FrontCamera? camera,
  ScreenCorners? corners,
  double bar = StatusBarHeight.usual,
}) => StatusRowPlace.on(
  screen,
  centerY: 25,
  inset: 20,
  bar: bar,
  camera: camera,
  corners: corners,
);

void main() {
  const plain = StatusRowPlace(centerY: 25, left: 20, right: 20);
  const upright = Size(500, 1000);
  const turned = Size(1000, 500);

  test('a screen that says nothing keeps the usual row', () {
    expect(_on(upright), plain);
    expect(_on(turned), plain);
  });

  test('the row is level with a camera, within the bar', () {
    // As near to an end of the bar as the marks may come.
    final near = _reach + 4;
    const bar = StatusBarHeight.usual;
    for (final (down, center) in [
      (0.032, 32.0),
      (0.001, near),
      (0.2, bar - near),
    ]) {
      final place = _on(
        upright,
        camera: FrontCamera(center: Offset(0.5, down), radius: 0.03),
      );
      expect(place.centerY, closeTo(center, 1e-9));
      expect((place.left, place.right), (20, 20));
      expect(place.centerY - _reach, greaterThan(0));
      expect(place.centerY + _reach, lessThan(bar));
    }
  });

  test('a taller bar lets the row follow a camera further down', () {
    // A Pixel 5 at scale 2.
    const camera = FrontCamera(
      center: Offset(81 / 1080, 77 / 2340),
      radius: 40 / 1080,
    );
    const screen = Size(540, 1170);
    expect(_on(screen, camera: camera).centerY, lessThan(38));
    expect(_on(screen, camera: camera, bar: 60).centerY, closeTo(38.5, 1e-9));
  });

  test('a camera nothing is seen of beside the row changes nothing', () {
    const center = Offset(0.1, 0.032);
    expect(
      _on(
        upright,
        camera: const FrontCamera(
          center: center,
          radius: 0.03,
          underDisplay: true,
        ),
      ),
      plain,
    );
    expect(
      _on(turned, camera: const FrontCamera(center: center, radius: 0.03)),
      plain,
    );
  });

  test('a camera in the middle keeps its place in the row free', () {
    for (final (radius, reach) in [(0.03, 15.0), (null, 20.0)]) {
      final hole = _on(
        upright,
        camera: FrontCamera(center: const Offset(0.5, 0.032), radius: radius),
      ).hole!;
      expect(hole.left, closeTo(250 - reach - 12, 1e-9));
      expect(hole.right, closeTo(250 + reach + 12, 1e-9));
    }
  });

  test('the row begins after a camera in a corner', () {
    final left = _on(
      upright,
      camera: const FrontCamera(center: Offset(0.1, 0.032), radius: 0.03),
    );
    expect(left.left, closeTo(50 + 15 + 12, 1e-9));
    expect(left.right, 20);
    expect(left.hole, isNull);
    expect(left.start(TextDirection.ltr), left.left);
    expect(left.start(TextDirection.rtl), left.right);
    final right = _on(
      upright,
      camera: const FrontCamera(center: Offset(0.9, 0.032), radius: 0.03),
    );
    expect(right.left, 20);
    expect(right.right, closeTo(50 + 15 + 12, 1e-9));
    // One whose size the phone does not say.
    final usual = _on(
      upright,
      camera: const FrontCamera(center: Offset(0.1, 0.032)),
    );
    expect(usual.left, closeTo(50 + 20 + 12, 1e-9));
  });

  test('the marks are on the glass whatever the corners are', () {
    for (final screen in [upright, turned]) {
      for (final radius in [0.02, 0.1, 0.14, 0.2, 0.5]) {
        for (final camera in [
          null,
          const FrontCamera(center: Offset(0.5, 0.01)),
          const FrontCamera(center: Offset(0.5, 0.04)),
        ]) {
          final corners = ScreenCorners(radius);
          final place = _on(screen, camera: camera, corners: corners);
          final glass = corners.insetAt(place.centerY - _reach, screen);
          expect(place.left, greaterThanOrEqualTo(glass + 12));
          expect(place.left, greaterThanOrEqualTo(20));
          expect(place.right, place.left);
        }
      }
    }
  });
}
