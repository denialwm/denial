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
