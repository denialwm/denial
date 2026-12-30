import 'package:material_ui/material_ui.dart';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/tokens.dart';

import '../home_grid_geometry.dart';
import 'home_item_icon.dart';

import 'package:denial_flutter_sdk/motion.dart';

/// An app or folder as home shows it: its icon over its name.
class HomeAppTile extends StatelessWidget {
  const HomeAppTile({
    super.key,
    required this.item,
    required this.iconSize,
    required this.labelSize,
    this.merging = false,
    this.inFlight = false,
    this.allowMerge = true,
  });

  final HomeGridItem item;

  /// The size of its icon, centered in [HomeTileMetrics.iconBox].
  final double iconSize;

  /// The text size of its name.
  final double labelSize;

  /// A dragged app rests on this one: a folder plate grows behind it.
  final bool merging;

  /// A window transition draws its icon and name in its place.
  final bool inFlight;

  /// Whether this tile can receive a dragged app to form a folder.
  final bool allowMerge;

  static String nameOf(BuildContext context, HomeGridItem item) =>
      item.folderName ??
      item.localApp?.titleFor(context) ??
      item.app?.name ??
      '';

  /// Keeps white labels legible over any wallpaper.
  static const List<Shadow> labelShadows = [
    Shadow(color: ShellMediaColors.shadow, blurRadius: 8, offset: Offset(0, 1)),
  ];

  static const TextStyle labelStyle = TextStyle(
    color: ShellMediaColors.lightForeground,
    height: 1.06,
    fontWeight: FontWeight.w600,
    letterSpacing: 0,
    shadows: labelShadows,
  );

  @override
  Widget build(BuildContext context) {
    final name = nameOf(context, item);
    return Semantics(
      button: true,
      label: item.isFolder
          ? context.l10n.homeFolderApps(name, item.folderApps.length)
          : name,
      excludeSemantics: true,
      child: Column(
        children: [
          SizedBox.square(
            dimension: HomeTileMetrics.iconBox,
            child: Stack(
              alignment: Alignment.center,
              children: [
                if (allowMerge && item.isApp)
                  _MergePlate(visible: merging, iconSize: iconSize),
                if (!inFlight)
                  SizedBox.square(
                    dimension: iconSize,
                    child: allowMerge && item.isFolder
                        ? AnimatedScale(
                            // A folder about to take an app swells to receive it.
                            scale: merging ? 1.1 : 1,
                            duration: Motion.scaled(
                              const Duration(milliseconds: 160),
                            ),
                            curve: Curves.easeOutCubic,
                            child: HomeItemIcon(item: item),
                          )
                        : HomeItemIcon(item: item),
                  ),
              ],
            ),
          ),
          const SizedBox(height: HomeTileMetrics.labelGap),
          SizedBox(
            height: HomeTileMetrics.label,
            child: inFlight ? null : HomeTileName(name, size: labelSize),
          ),
        ],
      ),
    );
  }
}

/// A tile's name, in [HomeTileMetrics.labelRectIn] of its cell.
class HomeTileName extends StatelessWidget {
  const HomeTileName(this.name, {super.key, required this.size});

  final String name;
  final double size;

  /// The height of a name on two lines, the most it gets.
  static double heightAt(double size) =>
      size * HomeAppTile.labelStyle.height! * 2;

  @override
  Widget build(BuildContext context) {
    // Larger names reach into the gap below; the grid stays.
    return OverflowBox(
      alignment: Alignment.topCenter,
      minWidth: 0,
      maxHeight: double.infinity,
      child: Text(
        name,
        maxLines: 2,
        overflow: TextOverflow.ellipsis,
        textAlign: TextAlign.center,
        style: HomeAppTile.labelStyle.copyWith(fontSize: size),
      ),
    );
  }
}

/// The folder plate that grows behind an app a dragged app rests on.
class _MergePlate extends StatelessWidget {
  const _MergePlate({required this.visible, required this.iconSize});

  final bool visible;
  final double iconSize;

  @override
  Widget build(BuildContext context) {
    return AnimatedOpacity(
      opacity: visible ? 1 : 0,
      duration: Motion.scaled(const Duration(milliseconds: 140)),
      child: AnimatedScale(
        scale: visible ? 1 : 0.86,
        duration: Motion.scaled(const Duration(milliseconds: 200)),
        curve: Curves.easeOutBack,
        child: SizedBox.square(
          dimension: iconSize * 1.18,
          child: const HomeFolderPlate(),
        ),
      ),
    );
  }
}
