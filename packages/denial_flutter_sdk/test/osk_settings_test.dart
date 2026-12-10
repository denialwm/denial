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
}
