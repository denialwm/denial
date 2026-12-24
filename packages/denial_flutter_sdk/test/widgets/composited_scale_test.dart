import 'package:denial_flutter_sdk/src/widgets/retained_scale.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

class _Counted extends CustomPainter {
  _Counted(this.onPaint);

  final VoidCallback onPaint;

  @override
  void paint(Canvas canvas, Size size) {
    onPaint();
    canvas.drawRect(Offset.zero & size, Paint());
  }

  @override
  bool shouldRepaint(_Counted oldDelegate) => false;
}

void main() {
  testWidgets('scales about the centre without painting the child again', (
    tester,
  ) async {
    final scale = ValueNotifier<double>(1);
    addTearDown(scale.dispose);
    var paints = 0;
    await tester.pumpWidget(
      CompositedScale(
        scale: scale,
        child: RepaintBoundary(
          child: CustomPaint(
            painter: _Counted(() => paints++),
            child: const SizedBox.expand(),
          ),
        ),
      ),
    );
    final box = tester.renderObject<RenderBox>(find.byType(CompositedScale));
    final child = tester.renderObject<RenderBox>(find.byType(CustomPaint));
    final screen = Offset.zero & box.size;
    Rect shown() => MatrixUtils.transformRect(
      child.getTransformTo(null),
      Offset.zero & child.size,
    );

    expect(paints, 1);
    expect(box.isRepaintBoundary, isFalse);
    expect(tester.layers.whereType<TransformLayer>(), hasLength(1));

    for (final value in [1.02, 1.08, 1.05]) {
      scale.value = value;
      await tester.pump();
      expect(shown().center, offsetMoreOrLessEquals(screen.center));
      expect(shown().width, moreOrLessEquals(screen.width * value));
      expect(
        tester.layers.whereType<TransformLayer>().last.transform!.storage[0],
        value,
      );
    }

    // At rest no layer of its own is left.
    scale.value = 1;
    await tester.pump();
    expect(shown(), screen);
    expect(box.isRepaintBoundary, isFalse);
    expect(tester.layers.whereType<TransformLayer>(), hasLength(1));
    expect(paints, 1);
  });

  testWidgets('a new listenable takes over at its own scale', (tester) async {
    final scale = ValueNotifier<double>(1.08);
    addTearDown(scale.dispose);
    const child = SizedBox.expand();
    await tester.pumpWidget(CompositedScale(scale: scale, child: child));
    final box = tester.renderObject<RenderBox>(find.byType(CompositedScale));
    expect(box.isRepaintBoundary, isTrue);
    await tester.pumpWidget(
      const CompositedScale(
        scale: AlwaysStoppedAnimation<double>(1),
        child: child,
      ),
    );
    expect(box.isRepaintBoundary, isFalse);
    scale.value = 1.02;
    await tester.pump();
    expect(box.isRepaintBoundary, isFalse);
  });
}
