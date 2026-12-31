import 'package:denial_flutter_sdk/src/widgets/fade_snapshot.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

// Alone in its file, as fade_snapshot_nested_test.dart says.
void main() {
  testWidgets('pages turned during a fade are seen to turn', (tester) async {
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
                    ColoredBox(color: Color(0xFFFF0000)),
                    ColoredBox(color: Color(0xFF0000FF)),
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

    Future<({int r, int b})> center() async {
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

    bool live() => tester.layers.whereType<OpacityLayer>().isNotEmpty;

    await settle();
    opacity.value = 0.5;
    await tester.pump();
    expect(live(), isFalse, reason: 'the fade starts from a snapshot');

    final gesture = await tester.startGesture(
      tester.getCenter(find.byType(PageView)),
    );
    for (final opaque in const <double>[0.6, 0.7, 0.8]) {
      opacity.value = opaque;
      await gesture.moveBy(const Offset(-35, 0));
      await tester.pump();
      expect(live(), isTrue);
    }
    final turned = await center();
    expect(turned.b, greaterThan(turned.r));
    await gesture.up();

    // The next fade has a snapshot again.
    opacity.value = 1;
    await settle();
    opacity.value = 0.5;
    await tester.pump();
    expect(live(), isFalse);
  });
}
