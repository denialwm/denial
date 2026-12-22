import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';

import '../../launcher/home_icon_locator.dart' show launcherAppIdentity;

/// The application identity shown above a recents card.
typedef _CardApplication = ({String? name, String? iconPath, IconData? icon});

final _cardApplication = Provider.autoDispose.family<_CardApplication, String>((
  ref,
  appId,
) {
  final local = ref.watch(localFlutterApplicationRegistryProvider)[appId];
  if (local != null) {
    return (name: local.title, iconPath: null, icon: local.icon);
  }
  final id = launcherAppIdentity(appId);
  final launcher = ref.watch(appLauncherProvider);
  for (final item
      in ref.watch(homeGridControllerProvider).value?.catalog ??
          const <HomeGridItem>[]) {
    final app = item.app;
    if (app == null) continue;
    if (launcher
        .expectedWindowAppIds(app)
        .any((candidate) => launcherAppIdentity(candidate) == id)) {
      return (name: app.name, iconPath: app.iconPath, icon: null);
    }
  }
  return (name: null, iconPath: null, icon: null);
});

/// The app icon and name above a card, aligned to its start edge.
/// Supports composite multi-app labels for mobile split cards.
class OverviewCardLabel extends ConsumerWidget {
  const OverviewCardLabel({
    super.key,
    required this.window,
    this.splitWindows = const <DenialWindow>[],
    this.trailingSpace = 0,
  });

  static const double height = iconSize;
  static const double iconSize = 48;
  static const double gap = 12;

  final DenialWindow window;

  /// When containing 2+ windows, renders a composite split-group label.
  final List<DenialWindow> splitWindows;

  /// Room kept free at the end of the row, for a button over it.
  final double trailingSpace;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final colors = context.shellColors;
    if (splitWindows.length >= 2) {
      return _buildSplitLabel(context, ref, colors.textPrimary);
    }
    final application = ref.watch(_cardApplication(window.appId));
    final icon = application.icon;
    return SizedBox(
      height: height,
      child: Row(
        children: [
          SizedBox.square(
            dimension: iconSize,
            child: icon != null
                ? FittedBox(child: Icon(icon, color: colors.textPrimary))
                : AppIconImage(iconPath: application.iconPath),
          ),
          const SizedBox(width: 12),
          Flexible(
            child: Text(
              application.name ?? localizedWindowTitle(context, window),
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: TextStyle(
                color: colors.textPrimary,
                fontSize: 17,
                fontWeight: FontWeight.w400,
                height: 1,
                decoration: TextDecoration.none,
              ),
            ),
          ),
          if (trailingSpace > 0) SizedBox(width: trailingSpace),
        ],
      ),
    );
  }

  Widget _buildSplitLabel(
    BuildContext context,
    WidgetRef ref,
    Color textColor,
  ) {
    final shown = splitWindows.take(3).toList(growable: false);
    final titles = <String>[];
    final icons = <Widget>[];
    const compactIcon = 30.0;
    const overlap = 8.0;

    for (final member in shown) {
      final app = ref.watch(_cardApplication(member.appId));
      titles.add(app.name ?? localizedWindowTitle(context, member));
      icons.add(
        SizedBox.square(
          dimension: compactIcon,
          child: app.icon != null
              ? FittedBox(child: Icon(app.icon, color: textColor))
              : AppIconImage(iconPath: app.iconPath),
        ),
      );
    }
    if (splitWindows.length > shown.length) {
      titles.add('+${splitWindows.length - shown.length}');
    }
    final iconClusterWidth =
        compactIcon + (icons.length - 1) * (compactIcon - overlap);

    return SizedBox(
      height: height,
      child: Row(
        children: [
          SizedBox(
            width: iconClusterWidth,
            height: compactIcon,
            child: Stack(
              clipBehavior: Clip.none,
              children: [
                for (var index = 0; index < icons.length; index++)
                  Positioned(
                    left: index * (compactIcon - overlap),
                    top: 0,
                    child: icons[index],
                  ),
              ],
            ),
          ),
          const SizedBox(width: 10),
          Flexible(
            child: Text(
              titles.join(' + '),
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: TextStyle(
                color: textColor,
                fontSize: 16,
                fontWeight: FontWeight.w400,
                height: 1,
                decoration: TextDecoration.none,
              ),
            ),
          ),
          if (trailingSpace > 0) SizedBox(width: trailingSpace),
        ],
      ),
    );
  }
}
