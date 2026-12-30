import 'dart:async';
import 'dart:math' as math;

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/controls.dart' show RangeBar;
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/system_services.dart'
    show hapticsServiceProvider;
import 'package:denial_flutter_sdk/tokens.dart';

import '../../desktop/settings_application.dart';
import '../../state/mobile_quick_tile_layout.dart';
import '../../widgets/shade/quick_settings_tiles.dart';
import '../../widgets/shade/shade_reference_geometry.dart';
import '../home_pager.dart';
import 'home_sheet.dart';

/// Home's menu, opened by a long press on its background: the shade's tiles,
/// as large as they are there, then how many icons share a row and how large
/// they and their names are. The page cards above it follow every change.
class HomeMenu extends StatelessWidget {
  const HomeMenu({
    super.key,
    required this.drawer,
    required this.newAppsOnHome,
    required this.sharedBottomRow,
    required this.onDrawer,
    required this.onNewAppsOnHome,
    required this.onSharedBottomRow,
    required this.onOpenWidgets,
  });

  /// A screen between a phone and a tablet gets more room, not larger tiles.
  static const double _largestScale = 1.6;

  /// Between the tiles and what follows them.
  static const double _sectionGap = 24;

  final bool drawer;
  final bool newAppsOnHome;
  final bool sharedBottomRow;
  final ValueChanged<bool> onDrawer;
  final ValueChanged<bool> onNewAppsOnHome;
  final ValueChanged<bool> onSharedBottomRow;
  final VoidCallback onOpenWidgets;

  @override
  Widget build(BuildContext context) {
    final size = MediaQuery.sizeOf(context);
    final wide = shadeHasColumns(size);
    final sheet = HomeSheetScope.of(context);
    final tiles = _Tiles(menu: this, columns: wide ? 3 : 2);
    final sizes = _Sizes(viewport: size);
    return SingleChildScrollView(
      controller: sheet.scroll,
      physics: sheet.physics,
      padding: const EdgeInsets.only(
        top: 8,
        bottom: HomeSheetScope.endClearance + 12,
      ),
      child: ShadeReferenceBox(
        scale: math.min(colorOsShadeScaleForViewport(size), _largestScale),
        child: Padding(
          // In line with the shade's own tiles.
          padding: const EdgeInsets.symmetric(
            horizontal: ShadeHeaderClock.inset,
          ),
          child: wide
              ? Row(
                  crossAxisAlignment: CrossAxisAlignment.center,
                  children: [
                    Expanded(flex: 64, child: tiles),
                    const SizedBox(width: _sectionGap * 1.5),
                    Expanded(flex: 36, child: sizes),
                  ],
                )
              : Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    tiles,
                    const SizedBox(height: _sectionGap),
                    sizes,
                  ],
                ),
        ),
      ),
    );
  }
}

class _Tiles extends ConsumerWidget {
  const _Tiles({required this.menu, required this.columns});

  final HomeMenu menu;
  final int columns;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final l10n = context.l10n;
    Widget action(
      IconData icon,
      String title,
      String detail,
      VoidCallback go,
    ) => QuickTile(
      wide: true,
      isAction: true,
      active: false,
      icon: icon,
      title: title,
      semanticLabel: l10n.commonTitleAndSubtitle(title, detail),
      onTap: go,
    );
    Widget settings(IconData icon, String title, String page) => Builder(
      builder: (context) => action(
        icon,
        title,
        l10n.settingsShortcutActionOpenSettings,
        () => _openSettings(context, ref, page),
      ),
    );
    // With what it [needs] missing, a switch says so and does nothing.
    Widget toggle(
      IconData icon,
      String title,
      String detail,
      bool on,
      ValueChanged<bool> turn, {
      String? needs,
    }) => AnimatedOpacity(
      opacity: needs == null ? 1 : 0.5,
      duration: Motion.scaled(const Duration(milliseconds: 160)),
      child: QuickTile(
        wide: true,
        icon: icon,
        title: title,
        subtitle: needs ?? (on ? l10n.commonOn : l10n.commonOff),
        semanticLabel: l10n.commonTitleAndSubtitle(title, needs ?? detail),
        active: on && needs == null,
        enabled: needs == null,
        onTap: () {
          ref.read(hapticsServiceProvider).tick();
          turn(!on);
        },
      ),
    );
    final tiles = [
      action(
        Icons.widgets_rounded,
        l10n.homeEditorWidgets,
        l10n.homeEditorWidgetsDetail,
        menu.onOpenWidgets,
      ),
      settings(Icons.wallpaper_rounded, l10n.settingsWallpaperTitle, 'style'),
      toggle(
        Icons.apps_rounded,
        l10n.homeEditorDrawer,
        l10n.homeEditorDrawerDetail,
        menu.drawer,
        menu.onDrawer,
      ),
      // Without the drawer every app is on home.
      toggle(
        Icons.add_to_home_screen_rounded,
        l10n.homeEditorNewApps,
        l10n.homeEditorNewAppsDetail,
        menu.newAppsOnHome,
        menu.onNewAppsOnHome,
        needs: menu.drawer ? null : l10n.homeEditorNewAppsNeedsDrawer,
      ),
      toggle(
        Icons.dock_rounded,
        l10n.homeEditorSharedRow,
        l10n.homeEditorSharedRowDetail,
        menu.sharedBottomRow,
        menu.onSharedBottomRow,
      ),
      settings(
        Icons.settings_rounded,
        l10n.settingsApplicationTitle,
        'display',
      ),
    ];
    return LayoutBuilder(
      builder: (context, constraints) => QuickTileDialogGrid(
        geometry: QuickSettingsGridMetrics.forWidth(constraints.maxWidth, 1),
        child: Column(
          children: [
            for (var row = 0; row * columns < tiles.length; row++) ...[
              if (row > 0)
                const SizedBox(height: QuickSettingsGridMetrics.gutter),
              SizedBox(
                height: QuickSettingsGridMetrics.capsule,
                child: Row(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    for (var column = 0; column < columns; column++) ...[
                      if (column > 0)
                        const SizedBox(width: QuickSettingsGridMetrics.gutter),
                      Expanded(child: tiles[row * columns + column]),
                    ],
                  ],
                ),
              ),
            ],
          ],
        ),
      ),
    );
  }

  /// Opens Settings on [page], growing out of the tile at [context].
  void _openSettings(BuildContext context, WidgetRef ref, String page) {
    final box = context.findRenderObject();
    if (box is! RenderBox || !box.hasSize) return;
    unawaited(
      launchDenialSettingsFrom(
        ref,
        page: page,
        from: MatrixUtils.transformRect(
          box.getTransformTo(null),
          Offset.zero & box.size,
        ),
      ),
    );
  }
}

/// Icons per row, icon size and name size.
class _Sizes extends ConsumerWidget {
  const _Sizes({required this.viewport});

  /// Home's own size, in logical pixels.
  final Size viewport;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final l10n = context.l10n;
    final landscape = viewport.width > viewport.height;
    final chosen = ref.watch(
      shellSettingsProvider.select(
        (settings) => (
          perRow: landscape
              ? settings.appearance.homeColumnsLandscape
              : settings.appearance.homeColumns,
          icons: settings.appearance.homeIconScale,
          names: settings.appearance.homeLabelSize,
        ),
      ),
    );
    final controller = ref.read(shellSettingsProvider.notifier);
    const least = ShellAppearanceSettings.minHomeColumns;
    final most = HomeGridLayout.columnsForViewport(
      viewport.width - HomePager.inset * 2,
      chosen: ShellAppearanceSettings.maxHomeColumns,
    );
    const smallestIcon = ShellAppearanceSettings.minHomeIconScale;
    const smallestName = ShellAppearanceSettings.minHomeLabelSize;
    const largestName = ShellAppearanceSettings.maxHomeLabelSize;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        if (most > least) ...[
          _Label(l10n.homeEditorIconsPerRow),
          _Keys(
            title: l10n.homeEditorIconsPerRow,
            labels: [
              l10n.homeEditorIconsPerRowAuto,
              for (var count = least; count <= most; count++) '$count',
            ],
            selected: chosen.perRow == 0
                ? 0
                : chosen.perRow.clamp(least, most).toInt() - least + 1,
            onSelected: (key) {
              ref.read(hapticsServiceProvider).tick();
              final count = key == 0 ? 0 : least + key - 1;
              controller.setHomeColumns(
                portrait: landscape ? null : count,
                landscape: landscape ? count : null,
              );
            },
          ),
          const SizedBox(height: 18),
        ],
        Row(
          children: [
            Expanded(
              child: _SizeBar(
                label: l10n.homeEditorIconSize,
                reading: (value) =>
                    '${((smallestIcon + value * (1 - smallestIcon)) * 100).round()}%',
                value: (chosen.icons - smallestIcon) / (1 - smallestIcon),
                onChanged: (value) => controller.setHomeIconScale(
                  // Whole percents.
                  ((smallestIcon + value * (1 - smallestIcon)) * 100)
                          .roundToDouble() /
                      100,
                ),
              ),
            ),
            const SizedBox(width: QuickSettingsGridMetrics.gutter),
            Expanded(
              child: _SizeBar(
                label: l10n.homeEditorNameSize,
                reading: (value) =>
                    '${(smallestName + value * (largestName - smallestName)).round()}',
                value:
                    (chosen.names - smallestName) /
                    (largestName - smallestName),
                onChanged: (value) => controller.setHomeLabelSize(
                  (smallestName + value * (largestName - smallestName))
                      .roundToDouble(),
                ),
              ),
            ),
          ],
        ),
      ],
    );
  }
}

class _Label extends StatelessWidget {
  const _Label(this.text, {this.reading});

  final String text;

  /// The value set now, at the end of the line.
  final String? reading;

  @override
  Widget build(BuildContext context) {
    final style = ShellText.base.copyWith(
      color: context.shellColors.panelText,
      fontSize: 16,
      height: 1.2,
      fontWeight: FontWeight.w600,
    );
    return Padding(
      padding: const EdgeInsets.fromLTRB(4, 0, 4, 7),
      child: Row(
        children: [
          Expanded(
            child: Text(
              text,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: style,
            ),
          ),
          if (reading case final reading?)
            Text(
              reading,
              style: style.copyWith(
                color: context.shellColors.textSecondary,
                fontWeight: FontWeight.w500,
              ),
            ),
        ],
      ),
    );
  }
}

/// A row of keys, one of which is down. The accent slides to the pressed
/// one.
class _Keys extends StatelessWidget {
  const _Keys({
    required this.title,
    required this.labels,
    required this.selected,
    required this.onSelected,
  });

  static const double _height = 50;

  /// The first key is a word, and as much wider than a number.
  static const int _wordShare = 8;
  static const int _numberShare = 5;

  final String title;
  final List<String> labels;
  final int selected;
  final ValueChanged<int> onSelected;

  @override
  Widget build(BuildContext context) {
    final theme = context.shellTheme;
    final accent = theme.accentPalette;
    final radius = theme.borderRadius(ShadeReferenceGeometry.cardRadius);
    final duration = MediaQuery.disableAnimationsOf(context)
        ? Duration.zero
        : Motion.tile;
    int share(int index) => index == 0 ? _wordShare : _numberShare;
    final whole = _wordShare + _numberShare * (labels.length - 1);
    final width = share(selected) / whole;
    final left = selected == 0
        ? 0.0
        : (_wordShare + _numberShare * (selected - 1)) / whole;
    return SizedBox(
      height: _height,
      child: DecoratedBox(
        // As a tile that is off.
        decoration: BoxDecoration(
          color: context.shellColors.panelText.withValues(alpha: 0.12),
          borderRadius: radius,
        ),
        child: Stack(
          fit: StackFit.expand,
          children: [
            AnimatedFractionallySizedBox(
              duration: duration,
              curve: Motion.md3EmphasizedDecelerate,
              alignment: Alignment(
                width < 1 ? 2 * left / (1 - width) - 1 : 0,
                0,
              ),
              widthFactor: width,
              heightFactor: 1,
              child: DecoratedBox(
                decoration: BoxDecoration(
                  color: accent.primary,
                  borderRadius: radius,
                ),
              ),
            ),
            Row(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                for (final (index, label) in labels.indexed)
                  Expanded(
                    flex: share(index),
                    child: Semantics(
                      button: true,
                      selected: index == selected,
                      label: context.l10n.commonTitleAndSubtitle(title, label),
                      excludeSemantics: true,
                      child: GestureDetector(
                        behavior: HitTestBehavior.opaque,
                        onTap: index == selected
                            ? null
                            : () => onSelected(index),
                        child: Padding(
                          padding: const EdgeInsets.symmetric(horizontal: 3),
                          child: Center(
                            child: FittedBox(
                              fit: BoxFit.scaleDown,
                              child: AnimatedDefaultTextStyle(
                                duration: duration,
                                // In place of the inherited style, so it
                                // takes the shell's font from it.
                                style: DefaultTextStyle.of(context).style.merge(
                                  ShellText.base.copyWith(
                                    color: index == selected
                                        ? accent.onPrimary
                                        : context.shellColors.panelText,
                                    fontSize: 18,
                                    fontWeight: FontWeight.w600,
                                  ),
                                ),
                                child: Text(label, maxLines: 1),
                              ),
                            ),
                          ),
                        ),
                      ),
                    ),
                  ),
              ],
            ),
          ],
        ),
      ),
    );
  }
}

/// A bar from the smallest size to the largest, 0 to 1.
class _SizeBar extends StatelessWidget {
  const _SizeBar({
    required this.label,
    required this.reading,
    required this.value,
    required this.onChanged,
  });

  /// What an accessibility service moves it by.
  static const double _step = 0.1;

  final String label;

  /// How a value reads.
  final String Function(double value) reading;
  final double value;
  final ValueChanged<double> onChanged;

  @override
  Widget build(BuildContext context) {
    final more = math.min(1.0, value + _step);
    final less = math.max(0.0, value - _step);
    return Semantics(
      slider: true,
      label: label,
      value: reading(value),
      increasedValue: reading(more),
      decreasedValue: reading(less),
      onIncrease: () => onChanged(more),
      onDecrease: () => onChanged(less),
      excludeSemantics: true,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          _Label(label, reading: reading(value)),
          RangeBar(
            value: value,
            height: 38,
            activeColor: context.shellTheme.accentPalette.primary,
            inactiveColor: context.shellColors.panelText.withValues(
              alpha: 0.12,
            ),
            onChanged: onChanged,
            onChangeEnd: onChanged,
          ),
        ],
      ),
    );
  }
}
