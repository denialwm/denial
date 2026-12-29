import 'package:denial_flutter_sdk/settings.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('cycles prediction languages from combined through each single language', () {
    const start = ShellOskSettings(predictionLanguages: ['it', 'en']);
    expect(start.canCyclePredictionLanguage, isTrue);
    expect(start.predictionLanguageLabel, 'IT + EN');

    final first = start.cyclePredictionLanguage();
    expect(first.activePredictionLanguage, 'it');
    expect(first.predictionLanguageLabel, 'IT');

    final second = first.cyclePredictionLanguage();
    expect(second.activePredictionLanguage, 'en');
    expect(second.predictionLanguageLabel, 'EN');

    final back = second.cyclePredictionLanguage();
    expect(back.activePredictionLanguage, isNull);
    expect(back.predictionLanguageLabel, 'IT + EN');
  });

  test('disables cycling and label when fewer than two languages are enabled', () {
    const single = ShellOskSettings(predictionLanguages: ['en']);
    expect(single.canCyclePredictionLanguage, isFalse);
    expect(single.predictionLanguageLabel, isNull);
    expect(single.cyclePredictionLanguage().activePredictionLanguage, isNull);

    final orphaned = ShellOskSettings.fromJson({
      'predictionLanguages': ['en'],
      'activePredictionLanguage': 'it',
    });
    expect(orphaned.activePredictionLanguage, isNull);
  });

  test('serializes activePredictionLanguage changes including reset to null', () {
    const combined = ShellSettings(
      osk: ShellOskSettings(predictionLanguages: ['it', 'en']),
    );
    final single = combined.copyWith(
      osk: combined.osk.cyclePredictionLanguage(),
    );
    expect(single.differenceFrom(combined), {
      'osk': {'activePredictionLanguage': 'it'},
    });

    final reset = combined.copyWith(
      osk: single.osk.cyclePredictionLanguage().cyclePredictionLanguage(),
    );
    expect(reset.differenceFrom(single), {
      'osk': {'activePredictionLanguage': null},
    });
  });

  test('resizeApps is off by default and survives a save', () {
    expect(const ShellOskSettings().resizeApps, isFalse);
    expect(ShellOskSettings.fromJson({'resizeApps': 'yes'}).resizeApps, isFalse);

    final enabled = ShellOskSettings.fromJson({'resizeApps': true});
    expect(enabled.resizeApps, isTrue);
    expect(enabled.toJson()['resizeApps'], isTrue);
    expect(enabled.cyclePredictionLanguage().resizeApps, isTrue);

    const off = ShellSettings();
    final on = off.copyWith(osk: off.osk.copyWith(resizeApps: true));
    expect(on.differenceFrom(off), {
      'osk': {'resizeApps': true},
    });
  });

  test('autoCapitals is on by default and survives a save', () {
    expect(const ShellOskSettings().autoCapitals, isTrue);
    expect(ShellOskSettings.fromJson({'autoCapitals': 0}).autoCapitals, isTrue);

    final none = ShellOskSettings.fromJson({'autoCapitals': false});
    expect(none.autoCapitals, isFalse);
    expect(none.toJson()['autoCapitals'], isFalse);
    expect(none.cyclePredictionLanguage().autoCapitals, isFalse);

    const on = ShellSettings();
    final off = on.copyWith(osk: on.osk.copyWith(autoCapitals: false));
    expect(off.differenceFrom(on), {
      'osk': {'autoCapitals': false},
    });
  });

  test('split is on by default and survives a save', () {
    expect(const ShellOskSettings().split, isTrue);
    expect(ShellOskSettings.fromJson({'split': 'no'}).split, isTrue);

    final whole = ShellOskSettings.fromJson({'split': false});
    expect(whole.split, isFalse);
    expect(whole.toJson()['split'], isFalse);
    expect(whole.cyclePredictionLanguage().split, isFalse);

    const on = ShellSettings();
    final off = on.copyWith(osk: on.osk.copyWith(split: false));
    expect(off.differenceFrom(on), {
      'osk': {'split': false},
    });
  });

  test(
    'height starts at the tuned one, stays in range and survives a save',
    () {
      expect(const ShellOskSettings().height, 1.0);
      expect(ShellOskSettings.fromJson({'height': 'tall'}).height, 1.0);
      expect(ShellOskSettings.fromJson({'height': 9}).height, 1.3);
      expect(ShellOskSettings.fromJson({'height': 0}).height, 0.8);

      final tall = ShellOskSettings.fromJson({'height': 1.2});
      expect(tall.toJson()['height'], 1.2);
      expect(tall.cyclePredictionLanguage().height, 1.2);

      const tuned = ShellSettings();
      final changed = tuned.copyWith(osk: tuned.osk.copyWith(height: 1.2));
      expect(changed.differenceFrom(tuned), {
        'osk': {'height': 1.2},
      });
    },
  );
}
