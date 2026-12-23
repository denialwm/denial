import 'package:flutter/widgets.dart';

import 'package:denial_flutter_sdk/applications.dart';

import 'widgets/home_app_tile.dart';

/// An app of the drawer with what a search reads of it, in lowercase.
@immutable
class DrawerApp {
  const DrawerApp({
    required this.item,
    required this.name,
    this.metadata = '',
    this.description = '',
  });

  factory DrawerApp.of(BuildContext context, HomeGridItem item) {
    final desktop = item.app;
    final local = item.localApp;
    return DrawerApp(
      item: item,
      name: HomeAppTile.nameOf(context, item).toLowerCase(),
      metadata:
          desktop?.searchableText ??
          [
            ?local?.id,
            ...?local?.categoriesFor(context),
          ].join(' ').toLowerCase(),
      description: desktop?.description?.toLowerCase() ?? '',
    );
  }

  final HomeGridItem item;
  final String name;

  /// Its ID, categories and keywords, as the desktop launcher searches them.
  final String metadata;
  final String description;

  /// How well the app answers [query], best first, or null when it does not:
  /// its name starts with it, a word of its name does, its name contains it,
  /// its categories or keywords do, its description does.
  int? rank(String query) {
    if (name.startsWith(query)) return 0;
    if (name.contains(' $query')) return 1;
    if (name.contains(query)) return 2;
    if (metadata.contains(query)) return 3;
    if (description.contains(query)) return 4;
    return null;
  }
}

/// What [query] finds in [apps], those it names first; equal answers keep the
/// order of [apps]. An empty query finds them all.
List<HomeGridItem> searchDrawerApps(List<DrawerApp> apps, String query) {
  final wanted = query.trim().toLowerCase();
  if (wanted.isEmpty) return [for (final app in apps) app.item];
  final ranks = List.generate(5, (_) => <HomeGridItem>[]);
  for (final app in apps) {
    if (app.rank(wanted) case final rank?) ranks[rank].add(app.item);
  }
  return [for (final rank in ranks) ...rank];
}
