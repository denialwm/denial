import 'package:denial_flutter_sdk/rendering.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

/// The logical size Wayland and X11 give a window: whole pixels.
Size _whole(Size size) =>
    Size(size.width.roundToDouble(), size.height.roundToDouble());

void main() {
  test('a window its place rounds to fills it without a crop (#564)', () {
    // OnePlus Pad 2 Pro, 3392x2400 at 150%.
    const place = Size(3392 / 1.5, 1600);
    expect(_whole(place), const Size(2261, 1600));
    expect(windowCoverSize(_whole(place), place), place);

    for (final output in const [
      Size(3392, 2400),
      Size(2400, 3392),
      Size(1216, 2688),
      Size(1220, 2712),
      Size(2560, 1440),
      Size(3840, 2160),
    ]) {
      for (var scale120 = 120; scale120 <= 480; scale120++) {
        final place = output / (scale120 / 120);
        expect(
          windowCoverSize(_whole(place), place),
          place,
          reason: '$output at ${scale120 / 120}',
        );
      }
    }
  });

  test('a native-size buffer in it is drawn one to one', () {
    const place = Size(3392 / 1.5, 1600);
    final geometry = windowPlaneTextureGeometry(
      texture: const WindowPlaneTexture(
        id: 1,
        bufferSize: Size(3392, 2400),
        source: Rect.fromLTWH(0, 0, 3392, 2400),
      ),
      target: Offset.zero & windowCoverSize(const Size(2261, 1600), place),
      requested: FilterQuality.none,
      presentationScale: 1.5,
      globalOrigin: Offset.zero,
    );
    expect(geometry.filterQuality, FilterQuality.none);
    expect(geometry.bounds.width * 1.5, closeTo(3392, 1e-6));
    expect(geometry.bounds.height * 1.5, closeTo(2400, 1e-6));
  });

  test('a window of another size still covers with its aspect', () {
    // A pixel off on one side is a size of its own, not rounding.
    expect(
      windowCoverSize(const Size(2260, 1600), const Size(2261, 1600)),
      const Size(2260, 1600) * (2261 / 2260),
    );
    // Half the size, and one that waits for a turned output's buffer.
    expect(
      windowCoverSize(const Size(1000, 500), const Size(500, 250)),
      const Size(500, 250),
    );
    expect(
      windowCoverSize(const Size(608, 1344), const Size(1344, 608)),
      const Size(608, 1344) * (1344 / 608),
    );
  });
}
