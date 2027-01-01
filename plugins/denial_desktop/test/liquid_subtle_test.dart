import 'package:denial_desktop/src/widgets/liquid/liquid.dart';
import 'package:test/test.dart';

/// How far a spring goes on its way from 0 to 1, and where it ends.
(double, double) _run(LiquidSpring spring) {
  spring.target = 1;
  var highest = 0.0;
  for (var frame = 0; frame < 240; frame += 1) {
    spring.step(1 / 120);
    if (spring.value > highest) highest = spring.value;
  }
  return (highest, spring.value);
}

void main() {
  LiquidSpring bouncy({double? subtleAt}) =>
      LiquidSpring(0, stiffness: 300, dampingRatio: 0.3, subtleAt: subtleAt);

  test('a level overshoots as liquid, and not when subtle', () {
    final (liquid, _) = _run(bouncy());
    expect(liquid, greaterThan(1.2));

    final (subtle, end) = _run(bouncy()..subtle = true);
    expect(subtle, lessThanOrEqualTo(1));
    expect(end, closeTo(1, 0.001));
  });

  test('a slosh stays flat and a bead stays whole when subtle', () {
    for (final at in [0.0, 1.0]) {
      final spring = bouncy(subtleAt: at)..subtle = true;
      spring.velocity += 500;
      spring.value = 7;
      expect(spring.value, at);
      _run(spring);
      expect(spring.value, at);
      expect(spring.resting(0.001), isTrue);
    }
  });

  test('back to liquid, a spring moves again from where it was kept', () {
    final spring = bouncy(subtleAt: 0)
      ..value = 5
      ..subtle = true
      ..subtle = false;
    expect(spring.value, 0);
    expect(_run(spring).$1, greaterThan(1.2));
  });
}
