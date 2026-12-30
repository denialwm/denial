import 'package:denial_flutter_sdk/src/widgets/fade_snapshot.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

// Alone in its file: captures of every FadeSnapshot queue behind one another,
// and a test that ends during one leaves the next without a snapshot to test.
void main() {
  testWidgets('a fade shows the page it is on, not the one before', (
    tester,
  ) async {
    final opacity = ValueNotifier<double>(1);
    final probe = GlobalKey();
    addTearDown(opacity.dispose);
    await tester.pumpWidget(
      Directionality(
        textDirection: TextDirection.ltr,
        child: Center(
          child: SizedBox(
            width: 120,
            height: 80,
            child: RepaintBoundary(
              key: probe,
              child: FadeSnapshot(
                opacity: Animation<double>.fromValueListenable(opacity),
                child: PageView(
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
    );

    // Lets the capture that waits for the content to settle run and land.
    Future<void> settle() async {
      await tester.pumpAndSettle();
      await tester.pump(const Duration(milliseconds: 250));
      await tester.runAsync(
        () => Future<void>.delayed(const Duration(milliseconds: 200)),
      );
      await tester.pump();
    }

    Future<({int r, int b})> fade() async {
      opacity.value = 0.5;
      await tester.pump();
      final color = await tester.runAsync(() async {
        final boundary =
            probe.currentContext!.findRenderObject()! as RenderRepaintBoundary;
        final image = await boundary.toImage();
        final bytes = (await image.toByteData())!;
        final center =
            ((image.height ~/ 2) * image.width + image.width ~/ 2) * 4;
        image.dispose();
        return (r: bytes.getUint8(center), b: bytes.getUint8(center + 2));
      });
      return color!;
    }

    // Without a snapshot the fade is drawn live, and proves nothing here.
    bool live() => tester.layers.whereType<OpacityLayer>().isNotEmpty;

    await settle();
    final first = await fade();
    expect(live(), isFalse);
    expect(first.r, greaterThan(first.b));

    opacity.value = 1;
    await settle();
    await tester.drag(find.byType(PageView), const Offset(-120, 0));
    await settle();
    final second = await fade();
    expect(live(), isFalse);
    expect(second.b, greaterThan(second.r));

    // A fade that starts while the pages move has them where they are.
    opacity.value = 1;
    await settle();
    final gesture = await tester.startGesture(
      tester.getCenter(find.byType(PageView)),
    );
    for (final step in const <double>[20, 45, 45]) {
      await gesture.moveBy(Offset(step, 0));
      await tester.pump();
    }
    final moving = await fade();
    await gesture.up();
    await tester.pumpAndSettle();
    expect(moving.r, greaterThan(moving.b));
  });
}
