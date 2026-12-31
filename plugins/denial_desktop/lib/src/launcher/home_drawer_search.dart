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
}

/// What [query] finds in [apps], as the desktop launcher ranks it.
List<HomeGridItem> searchDrawerApps(List<DrawerApp> apps, String query) => [
  for (final app in searchApplications(
    apps,
    query,
    nameOf: (app) => app.name,
    metadataOf: (app) => app.metadata,
    descriptionOf: (app) => app.description,
  ))
    app.item,
];
