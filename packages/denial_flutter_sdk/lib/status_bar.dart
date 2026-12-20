/// Marks in the phone's status bar.
library;

import 'package:denial_sdk/composition.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart' show WidgetRef;

/// A mark before the connectivity marks in the phone's status bar, for a
/// state the user turned on and left on: a mode, a hold, a recording. The
/// host draws it in the status bar, in the open shade's header and on the
/// lock screen, at the height and in the color of its own marks.
@ExtensionPoint(cardinality: ContributionCardinality.zeroOrMore)
abstract interface class ShellStatusMark {
  /// Unique, package-qualified identity.
  String get id;

  /// What the mark shows now, from the providers it watches through [ref].
  /// Null leaves it out: most marks show only while their state is on.
  StatusMarkState? watch(BuildContext context, WidgetRef ref);
}

@immutable
final class StatusMarkState {
  const StatusMarkState({
    required this.icon,
    required this.label,
    this.private = false,
  });

  /// A single-color symbol; the host sizes it so its drawn part is as tall
  /// as the built-in marks, and colors it as they are.
  final IconData icon;

  /// What a screen reader says for the mark.
  final String label;

  /// A private mark stays off the lock screen.
  final bool private;
}
