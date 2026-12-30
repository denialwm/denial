import 'package:denial_clock_ui/clock_face.dart';
export 'package:denial_clock_ui/clock_face.dart';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:denial_flutter_sdk/state.dart' show nextAlarmProvider;

import '../home_grid_geometry.dart';
import 'home_app_tile.dart';
import 'home_widget_tile.dart';

/// A clock with what its [face] shows, and nothing else: only the classic one
/// follows the battery, and only a face with an alarm asks for it.
class HomeClock extends ConsumerWidget {
  const HomeClock({super.key, required this.face});

  final HomeClockFace face;

  @override
  Widget build(BuildContext context, WidgetRef ref) => HomeClockFaceView(
    face: face,
    clock: ref.watch(
      face == HomeClockFace.classic ? homeClockProvider : homeTimeProvider,
    ),
    alarm: HomeClockFaceView.showsAlarm(face)
        ? ref.watch(nextAlarmProvider)
        : null,
  );
}

/// Any home item at its tile's size.
class HomeGridItemCard extends ConsumerWidget {
  const HomeGridItemCard({
    super.key,
    required this.item,
    this.merging = false,
    this.inFlight = false,
    this.allowMerge = true,
    this.isThumbnail = false,
  });

  final HomeGridItem item;
  final bool merging;
  final bool inFlight;
  final bool allowMerge;
  final bool isThumbnail;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    return switch (item.type) {
      HomeGridItemType.clock => HomeClock(face: item.clockFace!),
      HomeGridItemType.widget => HomeWidgetTile(
        item: item,
        isThumbnail: isThumbnail,
      ),
      HomeGridItemType.app || HomeGridItemType.folder => HomeAppTile(
        item: item,
        merging: merging,
        inFlight: inFlight,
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
