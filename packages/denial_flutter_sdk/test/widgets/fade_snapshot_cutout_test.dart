import 'package:denial_flutter_sdk/src/widgets/fade_snapshot.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

// Alone in its file, as fade_snapshot_nested_test.dart says.
void main() {
  testWidgets('a fade leaves out what its content stopped drawing', (
    tester,
  ) async {
    final opacity = ValueNotifier<double>(1);
    final cutouts = ValueNotifier<List<Rect>?>(const []);
    final probe = GlobalKey();
    addTearDown(opacity.dispose);
    addTearDown(cutouts.dispose);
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
                cutouts: cutouts,
                child: const ColoredBox(color: Color(0xFFFF0000)),
              ),
            ),
          ),
        ),
      ),
    );

    // Lets the capture that waits for the content to settle run and land.
    await tester.pumpAndSettle();
    await tester.pump(const Duration(milliseconds: 250));
    await tester.runAsync(
      () => Future<void>.delayed(const Duration(milliseconds: 200)),
    );
    await tester.pump();

    Future<int> alphaAt(int x, int y) async {
      final alpha = await tester.runAsync(() async {
        final boundary =
            probe.currentContext!.findRenderObject()! as RenderRepaintBoundary;
        final image = await boundary.toImage();
        final bytes = (await image.toByteData())!;
        final at = (y * image.width + x) * 4 + 3;
        image.dispose();
        return bytes.getUint8(at);
      });
      return alpha!;
    }

    bool live() => tester.layers.whereType<OpacityLayer>().isNotEmpty;

    opacity.value = 0.5;
    await tester.pump();
    expect(live(), isFalse, reason: 'the fade starts from a snapshot');
    expect(await alphaAt(30, 30), greaterThan(0));

    cutouts.value = const [Rect.fromLTWH(20, 20, 20, 20)];
    await tester.pump();
    expect(live(), isFalse);
    expect(await alphaAt(30, 30), 0);
    expect(await alphaAt(60, 30), greaterThan(0));

    cutouts.value = const [];
    await tester.pump();
    expect(live(), isFalse);
    expect(await alphaAt(30, 30), greaterThan(0));

    // More than cutting out can show: the snapshot goes.
    cutouts.value = null;
    await tester.pump();
    expect(live(), isTrue);
  });
}
