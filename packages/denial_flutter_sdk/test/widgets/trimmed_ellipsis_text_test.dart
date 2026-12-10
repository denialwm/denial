import 'package:denial_flutter_sdk/controls.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('trimEllipsisText strips trailing whitespace before the ellipsis', () {
    // At maxLength 7, "blabla " + "…" would be 8 chars; "blabla…" is 7 chars.
    expect(
      trimEllipsisText('blabla more text', (s) => s.length <= 7),
      'blabla…',
    );
    // Even with maxLength 8 (where "blabla …" would fit), trailing space is stripped.
    expect(
      trimEllipsisText('blabla   more text', (s) => s.length <= 8),
      'blabla…',
    );
    expect(
      trimEllipsisText('first line\nsecond line', (s) => s.length <= 12),
      'first line…',
    );
  });

  test('trimEllipsisText returns text unchanged when it fits', () {
    expect(trimEllipsisText('short', (s) => s.length <= 10), 'short');
    expect(trimEllipsisText('', (s) => true), '');
  });

  test('trimEllipsisText keeps multi-codepoint emoji clusters intact', () {
    const family = '👨‍👩‍👧‍👦';
    const text = 'hi $family there';
    // Allow "hi " + family + "…", but not the next word.
    final withFamily = 'hi $family…';
    expect(
      trimEllipsisText(text, (s) => s.length <= withFamily.length),
      withFamily,
    );
    // Allow fewer code units than "hi " + family + "…": must drop the entire
    // emoji cluster and strip the preceding space rather than splitting it.
    expect(
      trimEllipsisText(text, (s) => s.length <= withFamily.length - 1),
      'hi…',
    );
  });

  test('trimEllipsisText returns null when even ellipsis does not fit', () {
    expect(trimEllipsisText('hello', (s) => false), isNull);
  });
}
