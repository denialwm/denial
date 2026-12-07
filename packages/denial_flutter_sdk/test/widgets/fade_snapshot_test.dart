import 'package:denial_flutter_sdk/rendering.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  testWidgets('FadeSnapshot mounts, fades, hides, and disposes cleanly', (
    tester,
  ) async {
    final opacity = ValueNotifier<double>(1.0);
    addTearDown(opacity.dispose);

    await tester.pumpWidget(
      Directionality(
        textDirection: TextDirection.ltr,
        child: FadeSnapshot(
          opacity: Animation<double>.fromValueListenable(opacity),
          child: const SizedBox(
            width: 120,
            height: 80,
            child: ColoredBox(color: Color(0xFF336699)),
          ),
        ),
      ),
    );

    // Let the idle pre-capture timer settle and complete.
    await tester.pump(const Duration(milliseconds: 250));
    await tester.pump();

    // Fade through intermediate values, hide at 0, and return to 1.
    for (final value in [0.85, 0.5, 0.15, 0.0, 0.5, 1.0]) {
      opacity.value = value;
      await tester.pump();
    }

    expect(tester.takeException(), isNull);
  });

  testWidgets('FadeSnapshot cancels pending idle timer on immediate dispose', (
    tester,
  ) async {
    final opacity = ValueNotifier<double>(1.0);
    addTearDown(opacity.dispose);

    await tester.pumpWidget(
      Directionality(
        textDirection: TextDirection.ltr,
        child: FadeSnapshot(
          opacity: Animation<double>.fromValueListenable(opacity),
          child: const SizedBox(width: 64, height: 64),
        ),
      ),
    );

    // Exit immediately without pumping 180 ms: dispose must cancel the timer.
    expect(tester.takeException(), isNull);
  });

  testWidgets(
    'FadeSnapshot invalidates and recaptures across nested repaint boundaries',
    (tester) async {
      final opacity = ValueNotifier<double>(1.0);
      final pages = PageController();
      final probeKey = GlobalKey();
      addTearDown(opacity.dispose);
      addTearDown(pages.dispose);

      Future<({int r, int g, int b})?> sampleCenter() =>
          tester.runAsync(() async {
            final boundary =
                probeKey.currentContext!.findRenderObject()!
                    as RenderRepaintBoundary;
            final image = await boundary.toImage();
            try {
              final bytes = await image.toByteData();
              final offset =
                  ((image.height ~/ 2) * image.width + (image.width ~/ 2)) * 4;
              return (
                r: bytes!.getUint8(offset),
                g: bytes.getUint8(offset + 1),
                b: bytes.getUint8(offset + 2),
              );
            } finally {
              image.dispose();
            }
          });

      await tester.pumpWidget(
        Directionality(
          textDirection: TextDirection.ltr,
          child: Center(
            child: SizedBox(
              width: 120,
              height: 80,
              child: RepaintBoundary(
                key: probeKey,
                child: FadeSnapshot(
                  opacity: Animation<double>.fromValueListenable(opacity),
                  child: AnimatedOpacity(
                    opacity: 1.0,
                    duration: const Duration(milliseconds: 200),
                    child: PageView(
                      controller: pages,
                      children: const [
                        RepaintBoundary(
                          child: ColoredBox(color: Color(0xFFFF0000)),
                        ),
                        RepaintBoundary(
                          child: ColoredBox(color: Color(0xFF0000FF)),
                        ),
                      ],
                    ),
                  ),
                ),
              ),
            ),
          ),
        ),
      );

      // Let the idle pre-capture timer settle and finish on page 0 (red).
      await tester.pump(const Duration(milliseconds: 250));
      await tester.runAsync(
        () => Future<void>.delayed(const Duration(milliseconds: 20)),
      );
      await tester.pump();

      // Slide to page 1 (blue) and let it settle, then recapture.
      await tester.drag(find.byType(PageView), const Offset(-120, 0));
      await tester.pumpAndSettle();
      await tester.pump(const Duration(milliseconds: 250));
      await tester.runAsync(
        () => Future<void>.delayed(const Duration(milliseconds: 20)),
      );
      await tester.pump();

      // Fade after settling: must show page 1 (blue), never stale page 0 (red).
      opacity.value = 0.5;
      await tester.pump();

      final settled = await sampleCenter();
      expect(settled, isNotNull);
      expect(settled!.b, greaterThan(settled.r));

      // Return to full opacity, start sliding back to page 0, and fade mid-slide.
      opacity.value = 1.0;
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 250));
      await tester.runAsync(
        () => Future<void>.delayed(const Duration(milliseconds: 20)),
      );
      await tester.pump();

      final gesture = await tester.startGesture(const Offset(100, 40));
      await gesture.moveBy(const Offset(100, 0));
      await tester.pump();
      await gesture.moveBy(const Offset(10, 0));
      await tester.pump();
      opacity.value = 0.5;
      await tester.pump();

      final sliding = await sampleCenter();
      await gesture.up();
      await tester.pumpAndSettle();

      expect(sliding, isNotNull);
      expect(sliding!.r, greaterThan(sliding.b));
      expect(tester.takeException(), isNull);
    },
  );
}
