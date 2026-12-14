import 'package:denial_flutter_sdk/input.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

Widget _field(FocusNode focus, {required bool wrapped}) {
  final field = EditableText(
    controller: TextEditingController(),
    focusNode: focus,
    style: const TextStyle(fontSize: 16),
    cursorColor: const Color(0xff000000),
    backgroundCursorColor: const Color(0xff808080),
    obscureText: true,
  );
  return Directionality(
    textDirection: TextDirection.ltr,
    child: Center(
      child: SizedBox(
        width: 200,
        child: wrapped ? KeyboardOnTap(focusNode: focus, child: field) : field,
      ),
    ),
  );
}

Future<bool> _tapFocusedShows(
  WidgetTester tester, {
  required bool wrapped,
}) async {
  final focus = FocusNode();
  addTearDown(focus.dispose);
  await tester.pumpWidget(_field(focus, wrapped: wrapped));
  await tester.tap(find.byType(EditableText));
  await tester.pump();
  expect(focus.hasFocus, isTrue);
  // The user closes the keyboard; the field keeps focus.
  tester.testTextInput.log.clear();
  await tester.tap(find.byType(EditableText));
  await tester.pump();
  return tester.testTextInput.log.any(
    (call) => call.method == 'TextInput.show',
  );
}

void main() {
  testWidgets('a bare field asks for nothing when the caret stays', (
    tester,
  ) async {
    expect(await _tapFocusedShows(tester, wrapped: false), isFalse);
  });

  testWidgets('a tap on a focused field asks for the keyboard', (tester) async {
    expect(await _tapFocusedShows(tester, wrapped: true), isTrue);
  });

  testWidgets('a drag over a focused field does not', (tester) async {
    final focus = FocusNode();
    addTearDown(focus.dispose);
    await tester.pumpWidget(_field(focus, wrapped: true));
    await tester.tap(find.byType(EditableText));
    await tester.pump();
    tester.testTextInput.log.clear();
    await tester.drag(find.byType(EditableText), const Offset(0, 80));
    await tester.pump();
    expect(
      tester.testTextInput.log.where((call) => call.method == 'TextInput.show'),
      isEmpty,
    );
  });
}
