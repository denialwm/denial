/// Cards in the desktop's dashboard and tiles in the phone's quick settings.
library;

import 'package:denial_sdk/composition.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart' show WidgetRef;

/// A card below the dashboard's own. The host draws the card around it.
@ExtensionPoint(cardinality: ContributionCardinality.zeroOrMore)
abstract interface class ShellDashboardCard {
  /// Unique, package-qualified identity.
  String get id;

  /// The card's content, as wide as the dashboard and as tall as it wants. The
  /// dashboard builds it only while it is open.
  Widget build(BuildContext context);
}

/// A tile after the phone's own in quick settings.
@ExtensionPoint(cardinality: ContributionCardinality.zeroOrMore)
abstract interface class ShellQuickTile {
  /// Unique, package-qualified identity.
  String get id;

  /// What the tile shows now, from the providers it watches through [ref]. Null
  /// leaves the tile out.
  QuickTileState? watch(BuildContext context, WidgetRef ref);

  void activate(WidgetRef ref);
}

@immutable
final class QuickTileState {
  const QuickTileState({
    required this.icon,
    required this.title,
    this.subtitle,
    this.active = false,
    this.enabled = true,
    this.busy = false,
  });

  final IconData icon;
  final String title;
  final String? subtitle;
  final bool active;
  final bool enabled;
  final bool busy;
}
