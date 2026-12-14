import 'package:denial_desktop/src/core/shell_secure_stage.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';

/// Issue 399: a node behind the lock that takes focus must not take the
/// keyboard from the unlock prompt.
void main() {
  Widget host({
    required bool locked,
    required FocusNode desktop,
    required FocusNode prompt,
  }) {
    return Directionality(
      textDirection: TextDirection.ltr,
      child: UnlockTransitionHost(
        locked: locked,
        lockLayerVisible: true,
        onUnlockComplete: () {},
        backdrop: const SizedBox.expand(),
        // The desktop stage mounts with the lock and asks for focus first,
        // as an active window behind it does.
        scene: Focus(
          focusNode: desktop,
          autofocus: true,
          child: const SizedBox.expand(),
        ),
        chrome: const SizedBox.shrink(),
        lockLayerBuilder: (_) => Focus(
          focusNode: prompt,
          autofocus: true,
          child: const SizedBox.expand(),
        ),
      ),
    );
  }

  testWidgets('the prompt keeps focus while locked', (tester) async {
    final desktop = FocusNode(debugLabel: 'desktop');
    final prompt = FocusNode(debugLabel: 'prompt');
    addTearDown(desktop.dispose);
    addTearDown(prompt.dispose);

    await tester.pumpWidget(
      host(locked: true, desktop: desktop, prompt: prompt),
    );
    await tester.pump();
    expect(prompt.hasPrimaryFocus, isTrue);
    expect(desktop.hasFocus, isFalse);

    desktop.requestFocus();
    await tester.pump();
    expect(prompt.hasPrimaryFocus, isTrue);
    expect(desktop.hasFocus, isFalse);
  });

  testWidgets('the desktop can take focus once unlocked', (tester) async {
    final desktop = FocusNode(debugLabel: 'desktop');
    final prompt = FocusNode(debugLabel: 'prompt');
    addTearDown(desktop.dispose);
    addTearDown(prompt.dispose);

    await tester.pumpWidget(
      host(locked: true, desktop: desktop, prompt: prompt),
    );
    await tester.pump();
    await tester.pumpWidget(
      host(locked: false, desktop: desktop, prompt: prompt),
    );
    desktop.requestFocus();
    await tester.pump();
    expect(desktop.hasPrimaryFocus, isTrue);
  });
}
