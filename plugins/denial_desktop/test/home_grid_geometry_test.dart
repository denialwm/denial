import 'package:denial_desktop/src/launcher/home_grid_geometry.dart';
import 'package:denial_desktop/src/launcher/home_pager.dart';
import 'package:flutter/widgets.dart';
import 'package:test/test.dart';

/// Home on an upright panel of [width] by [height] pixels at scale 2, less
/// the status bar above and the edge below.
HomeGridGeometry _home(double width, double height) =>
    HomeGridGeometry.forViewport(
      Size(width / 2, height / 2 - 70),
      inset: HomePager.inset,
      rowGap: HomePager.dotsReservedHeight,
    );

void main() {
  test('phones of about one shape show the same rows, evenly apart', () {
    // The first is three pixels short of a seventh row at the tuned aspect.
    for (final (width, height) in [
      (1220.0, 2656.0),
      (1216.0, 2688.0),
      (1220.0, 2712.0),
      (1264.0, 2780.0),
    ]) {
      final home = _home(width, height);
      expect((home.columns, home.rows), (4, 7), reason: '$width x $height');
      final aspect = home.tileSize.width / HomeTileMetrics.cellAspectRatio;
      expect(home.tileSize.height, closeTo(aspect, aspect * 0.05));
      expect(home.height, closeTo(height / 2 - 70, 1e-6));
      expect(
        home.bottomRowTop - (home.upperRows - 1) * home.stepY,
        closeTo(home.stepY + HomePager.dotsReservedHeight, 1e-6),
      );
    }
  });
}
