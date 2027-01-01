import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/src/settings/shell_settings.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('liquid animations default on and survive a save', () {
    final settings = ShellSettings.fromJson(<String, dynamic>{});
    expect(settings.appearance.liquidAnimations, isTrue);

    final off = settings.copyWith(
      appearance: settings.appearance.copyWith(liquidAnimations: false),
    );
    final appearance = off.toJson()['appearance'] as Map<String, Object?>;
    expect(appearance['liquidAnimations'], isFalse);
    expect(off.differenceFrom(settings), <String, Object?>{
      'appearance': <String, Object?>{'liquidAnimations': false},
    });
    final loaded = ShellSettings.fromJson(<String, dynamic>{
      'appearance': <String, dynamic>{'liquidAnimations': false},
    });
    expect(loaded.appearance.liquidAnimations, isFalse);
  });

  test('the style is liquid by default and survives a save', () {
    final settings = ShellSettings.fromJson(<String, dynamic>{});
    expect(settings.appearance.liquidStyle, LiquidStyle.liquid);

    final subtle = settings.copyWith(
      appearance: settings.appearance.copyWith(liquidStyle: LiquidStyle.subtle),
    );
    expect(subtle.differenceFrom(settings), <String, Object?>{
      'appearance': <String, Object?>{'liquidStyle': 'subtle'},
    });
    for (final (word, style) in [
      ('subtle', LiquidStyle.subtle),
      ('no such style', LiquidStyle.liquid),
    ]) {
      final loaded = ShellSettings.fromJson(<String, dynamic>{
        'appearance': <String, dynamic>{'liquidStyle': word},
      });
      expect(loaded.appearance.liquidStyle, style);
    }
  });

  testWidgets('motion is subtle only while it moves at all', (tester) async {
    Future<bool> subtleWith({required bool liquid, bool still = false}) async {
      late bool subtle;
      await tester.pumpWidget(
        MediaQuery(
          data: MediaQueryData(disableAnimations: still),
          child: ShellTheme(
            data: ShellThemeData(
              liquidAnimations: liquid,
              liquidStyle: LiquidStyle.subtle,
            ),
            child: Builder(
              builder: (context) {
                subtle = liquidMotionSubtleOf(context);
                return const SizedBox();
              },
            ),
          ),
        ),
      );
      return subtle;
    }

    expect(await subtleWith(liquid: true), isTrue);
    expect(await subtleWith(liquid: false), isFalse);
    expect(await subtleWith(liquid: true, still: true), isFalse);
  });

  testWidgets('liquid motion is reduced by the switch or reduced motion', (
    tester,
  ) async {
    Future<bool> reducedWith({
      required bool liquid,
      required bool disableAnimations,
    }) async {
      late bool reduced;
      await tester.pumpWidget(
        MediaQuery(
          data: MediaQueryData(disableAnimations: disableAnimations),
          child: ShellTheme(
            data: ShellThemeData(liquidAnimations: liquid),
            child: Builder(
              builder: (context) {
                reduced = liquidMotionReducedOf(context);
                return const SizedBox();
              },
            ),
          ),
        ),
      );
      return reduced;
    }

    expect(await reducedWith(liquid: true, disableAnimations: false), isFalse);
    expect(await reducedWith(liquid: false, disableAnimations: false), isTrue);
    expect(await reducedWith(liquid: true, disableAnimations: true), isTrue);
  });
}
