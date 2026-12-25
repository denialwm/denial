import 'package:denial_desktop/src/widgets/osk/osk_layouts.dart';
import 'package:test/test.dart';

void main() {
  test('Shift finds another letter for every Thai key', () {
    final thai = oskLetterLayout('th', '');
    expect(thai.hasCapitals, isFalse);
    final typed = <String>{};
    for (final (row, keys) in thai.keys.indexed) {
      for (final (column, key) in keys.indexed) {
        expect(key, isNotEmpty);
        expect(typed.add(key), isTrue, reason: key);
        expect(typed.add(thai.shiftOf(row, column)!), isTrue);
      }
    }
    expect(typed, hasLength(92));
    // Every letter, vowel, tone mark and digit of the script.
    for (var code = 0x0E01; code <= 0x0E59; code++) {
      if (code > 0x0E3A && code < 0x0E3F) continue;
      // Yamakkan and fongman are on none of the keyboard's keys.
      if (code == 0x0E4E || code == 0x0E4F) continue;
      expect(
        typed.contains(String.fromCharCode(code)),
        isTrue,
        reason: code.toRadixString(16),
      );
    }
  });

  test('every Arabic letter and vowel mark has a key', () {
    final arabic = oskLetterLayout('ara', '');
    expect(arabic.hasCapitals, isFalse);
    final typed = <String>{};
    for (final (row, keys) in arabic.keys.indexed) {
      expect(arabic.shifted[row].split(' '), hasLength(keys.length));
      for (final (column, key) in keys.indexed) {
        expect(typed.add(key), isTrue, reason: key);
        expect(typed.add(arabic.shiftOf(row, column)!), isTrue);
      }
    }
    // Hamza to ghain, then tatweel to sukun.
    for (var code = 0x0621; code <= 0x0652; code++) {
      if (code > 0x063A && code < 0x0640) continue;
      expect(
        typed.contains(String.fromCharCode(code)),
        isTrue,
        reason: code.toRadixString(16),
      );
    }
  });

  test('capitals stay with the scripts that have them', () {
    expect(oskLetterLayout('ru', '').hasCapitals, isTrue);
    expect(oskLetterLayout('il', '').hasCapitals, isFalse);
    final turkish = oskLetterLayout('tr', '');
    expect(turkish.shiftOf(1, 10), 'İ');
    expect(turkish.shiftOf(0, 0), isNull);
  });
}
