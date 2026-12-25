import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';

import '../../launcher/home_icon_locator.dart' show launcherAppIdentity;
import '../../launcher/widgets/app_icon_slot.dart';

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
    this.opacity,
    this.opacityMultiplier = 1.0,
  });

  static const double height = iconSize;
  static const double iconSize = 48;
  static const double gap = 12;

  final DenialWindow window;

  /// When containing 2+ windows, renders a composite split-group label.
  final List<DenialWindow> splitWindows;

  /// Room kept free at the end of the row, for a button over it.
  final double trailingSpace;

  /// Optional animated fade applied per element so overlapping split icons
  /// and label chrome never trigger a `saveLayer-overlap` fallback.
  final Animation<double>? opacity;

  /// Extra static fade multiplier (for example while a card is dimmed or
  /// hidden behind a drop flight).
  final double opacityMultiplier;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final baseColor = context.shellColors.textPrimary;
    final split = splitWindows.length >= 2;
    // Resolve all Riverpod subscriptions in ConsumerWidget.build rather than
    // inside AnimatedBuilder.builder so animation ticks never re-subscribe.
    final List<({String title, String? iconPath, IconData? icon})> items;
    final String? overflowLabel;
    if (split) {
      final shown = splitWindows.take(3).toList(growable: false);
      items = [
        for (final member in shown)
          _resolveItem(
            context,
            ref.watch(_cardApplication(member.appId)),
            member,
          ),
      ];
      overflowLabel = splitWindows.length > shown.length
          ? '+${splitWindows.length - shown.length}'
          : null;
    } else {
      items = [
        _resolveItem(
          context,
          ref.watch(_cardApplication(window.appId)),
          window,
        ),
      ];
      overflowLabel = null;
    }

    Widget buildLabel(double effectiveOpacity) {
      if (effectiveOpacity <= 0.0) {
        return const SizedBox(height: height);
      }
      final textColor = effectiveOpacity >= 1.0
          ? baseColor
          : baseColor.withValues(alpha: baseColor.a * effectiveOpacity);
      if (split) {
        return _buildSplitLabel(
          items: items,
          overflowLabel: overflowLabel,
          textColor: textColor,
          symbolColor: baseColor,
          effectiveOpacity: effectiveOpacity,
        );
      }
      final item = items.single;
      return SizedBox(
        height: height,
        child: Row(
          children: [
            SizedBox.square(
              dimension: iconSize,
              child: _icon(item, baseColor, effectiveOpacity),
            ),
            const SizedBox(width: 12),
            Flexible(
              child: Text(
                item.title,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(
                  color: textColor,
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

    final animation = opacity;
    if (animation == null) {
      return buildLabel(opacityMultiplier.clamp(0.0, 1.0));
    }
    return AnimatedBuilder(
      animation: animation,
      builder: (context, _) =>
          buildLabel((animation.value * opacityMultiplier).clamp(0.0, 1.0)),
    );
  }

  ({String title, String? iconPath, IconData? icon}) _resolveItem(
    BuildContext context,
    _CardApplication application,
    DenialWindow target,
  ) => (
    title: application.name ?? localizedWindowTitle(context, target),
    iconPath: application.iconPath,
    icon: application.icon,
  );

  /// The fade goes around the slot, so a theme's icon fades like Denial's.
  Widget _icon(
    ({String title, String? iconPath, IconData? icon}) item,
    Color symbolColor,
    double effectiveOpacity,
  ) {
    final image = AppIconSlot(
      path: item.iconPath,
      symbol: item.icon,
      original: item.icon != null
          ? FittedBox(child: Icon(item.icon, color: symbolColor))
          : AppIconImage(iconPath: item.iconPath),
    );
    if (effectiveOpacity >= 1.0) {
      return image;
    }
    // Each icon paints a single raster drawImageRect or glyph, so per-icon
    // Opacity stays on Stagecraft direct-draw alpha pushdown even when split
    // icons overlap in a Stack.
    return Opacity(opacity: effectiveOpacity, child: image);
  }

  Widget _buildSplitLabel({
    required List<({String title, String? iconPath, IconData? icon})> items,
    required String? overflowLabel,
    required Color textColor,
    required Color symbolColor,
    required double effectiveOpacity,
  }) {
    const compactIcon = 30.0;
    const overlap = 8.0;
    final titles = <String>[
      for (final item in items) item.title,
      ?overflowLabel,
    ];
    final icons = <Widget>[
      for (final item in items)
        SizedBox.square(
          dimension: compactIcon,
          child: _icon(item, symbolColor, effectiveOpacity),
        ),
    ];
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
