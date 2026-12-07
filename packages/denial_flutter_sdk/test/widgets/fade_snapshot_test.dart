import 'package:denial_flutter_sdk/rendering.dart';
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
}
