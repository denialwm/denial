# Flutter test policy

The Flutter suite is deliberately small. It protects failures that can break a
session, cross a privilege or process boundary, corrupt durable state, or make
the compositor and shell disagree about authoritative state.

Keep a test only when it covers at least one of these contracts:

- authentication, lock state, or destructive session actions;
- native protocol framing, validation, versioning, or state authority;
- settings persistence, migration, conflict handling, or fail-safe parsing;
- output geometry and scale invariants;
- cursor archive safety, animation timing, surface arbitration, or native
  cursor authority.

Do not add tests for wording, destination order, credits, visual styling,
minimum-size presentation, ordinary control choreography, or implementation
details already covered by a stronger contract test. Review those concerns in
the running shell instead of encoding the current UI composition as policy.

## Checking a change

A check that is not worth keeping goes in `test/scratch/`, which Git ignores.
`support/shots.dart` joins the frames it takes in one picture:

```dart
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

import '../support/shots.dart';

void main() {
  testWidgets('unlock', (tester) async {
    final shots = await Shots.start(tester, 'unlock', const Size(412, 915));
    await tester.pumpWidget(/* the widget, locked */);
    await shots.take();
    await tester.pumpWidget(/* the same, unlocked */);
    await shots.film(frames: 5, every: const Duration(milliseconds: 80));
    await shots.save();
  });
}
```

Run it from the repository, then open `dart_shell/build/shots/unlock.png`:

```sh
tools/denial-pc flutter-test test/scratch/unlock_test.dart
```

It runs on Denial's own engine, so glass, frozen layers and window planes
work. App windows have no content, and time is the test's own: it proves
order and place, not smoothness.
