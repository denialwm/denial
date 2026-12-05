/// Widgets on the lock screen.
library;

import 'package:denial_sdk/composition.dart';
import 'package:flutter/widgets.dart';

/// A widget on the lock screen of the main output.
///
/// Anyone can read it: show nothing the user would not leave on a table. It
/// takes no touches, clicks or keys, and an always-on picture leaves it out.
@ExtensionPoint(cardinality: ContributionCardinality.zeroOrMore)
abstract interface class ShellLockWidget {
  /// Unique, package-qualified identity.
  String get id;

  /// Where the widget goes between the screen's edges. Widgets in the same
  /// place stack from top to bottom. Null leaves it out: on a [phone] the clock,
  /// the notifications and the fingerprint mark leave little room.
  Alignment? alignment({required bool phone});

  Widget build(BuildContext context);
}
