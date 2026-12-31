import 'dart:async';

import 'package:denial_sdk/composition.dart';
import 'package:flutter/widgets.dart';

/// Launcher presentation selected when the shell application is compiled.
/// The host owns placement, transitions, native input capture and launching.
@ExtensionPoint(cardinality: ContributionCardinality.zeroOrOne)
abstract interface class ShellLauncher {
  Widget build(BuildContext context, {required LauncherContext launcher});
}

/// Adds results to the launcher's search, whichever launcher is selected.
@ExtensionPoint(cardinality: ContributionCardinality.zeroOrMore)
abstract interface class ShellLauncherSource {
  /// Unique, package-qualified identity.
  String get id;

  /// What [query], trimmed and never empty, finds. Called for every change of
  /// the search; an answer that comes after the next change is dropped.
  FutureOr<List<LauncherResult>> search(String query);
}

/// Something a [ShellLauncherSource] found.
@immutable
class LauncherResult {
  const LauncherResult({
    required this.id,
    required this.name,
    required this.buildIcon,
    required this.onActivate,
  });

  /// Unique within the source.
  final String id;
  final String name;
  final WidgetBuilder buildIcon;

  /// Called after the launcher closed.
  final VoidCallback onActivate;
}

/// A launchable application. IDs are opaque and shared with recent history.
@immutable
class LauncherApplication {
  const LauncherApplication({
    required this.id,
    required this.name,
    required this.searchableText,
    this.description = '',
  });

  final String id;
  final String name;

  /// Normalized lowercase application metadata for searching.
  final String searchableText;

  /// What the application says it is, lowercase, for searching after
  /// [searchableText].
  final String description;
}

/// Current host data and actions. Rebuilt when catalog, locale, history or
/// visibility changes. Plugins must not dispose the host's focus node.
@immutable
class LauncherContext {
  const LauncherContext({
    required this.applications,
    required this.recentApplicationIds,
    required this.visible,
    required this.searchFocusNode,
    required this.onEnter,
    required this.onExit,
    required this.onDismiss,
    required this.onLaunch,
    this.onShowMenu,
    required this.buildIcon,
    required this.search,
    required this.strings,
    required this.linkCursor,
    required this.textCursor,
  });

  /// Immutable snapshot; hosts retain its identity until catalog/locale changes.
  final List<LauncherApplication> applications;
  final List<String> recentApplicationIds;
  final bool visible;
  final FocusNode searchFocusNode;
  final VoidCallback onEnter;
  final VoidCallback onExit;

  /// Immediately dismisses the surface and releases keyboard capture.
  final VoidCallback onDismiss;

  /// Launch by opaque ID; the host records history and dismisses the surface.
  final ValueChanged<String> onLaunch;

  /// Opens an application's menu, its own shortcuts and App info, at a
  /// position in global coordinates, for a right click. The host draws it over
  /// the launcher and runs what is chosen. Nothing opens for an ID that is not
  /// an installed application's, such as a search result's.
  final void Function(String applicationId, Offset position)? onShowMenu;
  final Widget Function(BuildContext context, String applicationId) buildIcon;

  /// What the selected [ShellLauncherSource]s find for a query. [onLaunch] and
  /// [buildIcon] take a result's ID until the next search.
  final Future<List<LauncherApplication>> Function(String query) search;
  final LauncherStrings strings;
  final MouseCursor linkCursor;
  final MouseCursor textCursor;
}

abstract interface class LauncherStrings {
  String get suggestionsTitle;
  String get searchApplications;
  String get clearSearch;
  String get noApplicationsFound;
  String get loadingApplications;
  String launchApplication(String name);
}
