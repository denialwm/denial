import 'package:denial_clock_ui/clock_face.dart';
export 'package:denial_clock_ui/clock_face.dart';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/settings.dart';

import '../home_grid_geometry.dart';
import 'home_app_tile.dart';
import 'home_widget_tile.dart';

/// Any home item at its tile's size.
class HomeGridItemCard extends ConsumerWidget {
  const HomeGridItemCard({
    super.key,
    required this.item,
    this.merging = false,
    this.iconHidden = false,
    this.allowMerge = true,
    this.isThumbnail = false,
  });

  final HomeGridItem item;
  final bool merging;
  final bool iconHidden;
  final bool allowMerge;
  final bool isThumbnail;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    return switch (item.type) {
      HomeGridItemType.clock => HomeClockWidget(
        clock: ref.watch(homeClockProvider),
      ),
      HomeGridItemType.widget => HomeWidgetTile(
        item: item,
        isThumbnail: isThumbnail,
      ),
      HomeGridItemType.app || HomeGridItemType.folder => HomeAppTile(
        item: item,
        merging: merging,
        iconHidden: iconHidden,
        allowMerge: allowMerge,
        iconSize: ref.watch(homeIconSizeProvider),
        labelSize: ref.watch(
          shellSettingsProvider.select(
            (settings) => settings.appearance.homeLabelSize,
          ),
        ),
      ),
    };
  }
}
