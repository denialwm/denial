import 'package:material_ui/material_ui.dart' show Icons;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/tokens.dart';

import '../../color_tuning/desktop_saturation.dart';
import '../../desktop/settings_application.dart';
import '../../state/mobile_quick_tile_layout.dart';
import '../../state/phone_desk.dart';
import '../connectivity/mobile_connection_dialog.dart';
import 'liquid_range_bar.dart';
import 'quick_settings_tiles.dart';
import 'shade_reference_geometry.dart';

/// The deepest extra dim: the gamma ramp at a quarter, as Settings' own
/// Software dimming slider goes. Darker reads as an unlit screen.
const double _extraDimFloor = 0.25;

/// Extra dim on its bar: none at the bottom, the floor at the top.
double _extraDimBarValue(double dimming) =>
    ((1 - dimming) / (1 - _extraDimFloor)).clamp(0.0, 1.0);

double _dimmingFromBar(double value) =>
    1 - value.clamp(0.0, 1.0) * (1 - _extraDimFloor);

/// The display dialog, opened by a long press on the shade's brightness bar:
/// the backlight, the picture's color (grey to full), extra dim below the
/// backlight's floor, and automatic brightness where a light sensor is.
/// [part] is the part of the shell the bar belongs to: the dialog changes
/// that part's main output.
class DisplayDetailSurface extends ConsumerWidget {
  const DisplayDetailSurface({
    required this.part,
    required this.onClose,
    super.key,
  });

  final ShellPart part;
  final VoidCallback onClose;

  @override
  Widget build(BuildContext context, WidgetRef ref) => ShadeDialogFrame(
    height: 518,
    builder: (context, constraints) {
      final view = MediaQuery.sizeOf(context);
      final grid = QuickSettingsGridMetrics.forWidth(
        constraints.maxWidth,
        view.width > view.height ? ShadeReferenceGeometry.landscapeGrowth : 1,
      );
      return QuickTileDialogGrid(
        geometry: grid,
        child: _DisplayControls(
          part: part,
          grid: grid,
          onMoreSettings: () {
            onClose();
            openDenialSettingsPage(ref, 'display');
          },
        ),
      );
    },
  );
}

class _DisplayControls extends ConsumerWidget {
  const _DisplayControls({
    required this.part,
    required this.grid,
    required this.onMoreSettings,
  });

  final ShellPart part;
  final QuickTileGridGeometry grid;
  final VoidCallback onMoreSettings;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final l10n = context.l10n;
    final output = ref.watch(
      sceneDisplayLayoutProvider(part).select((layout) => layout?.mainOutput),
    );
    final monitor = output?.monitorId;
    final brightness = ref.watch(
      displayBrightnessProvider.select((state) => state.levels[monitor]),
    );
    final dimming = ref.watch(
      displaySoftwareDimmingProvider.select(
        (state) => (
          level: state.levels[monitor],
          loading: state.loading.contains(monitor),
        ),
      ),
    );
    final grade = ref.watch(desktopSaturationProvider);
    final automatic = ref.watch(
      shellSettingsProvider.select(
        (settings) => settings.display.automaticBrightness,
      ),
    );
    final lightSensor = ref.watch(lightSensorPresentProvider).value ?? false;
    final brightnessController = ref.read(displayBrightnessProvider.notifier);
    final dimmingController = ref.read(displaySoftwareDimmingProvider.notifier);
    final saturation = ref.read(desktopSaturationProvider.notifier);
    final iconScale = ShadeReferenceGeometry.tileIconScaleOf(context);
    final track = context.shellColors.brightnessTrack;
    String percent(double value) => '${(value * 100).round()}%';

    final bars = <Widget>[
      _LabeledBar(
        label: l10n.brightnessTitle,
        bar: LiquidRangeBar(
          iconScale: iconScale,
          icon: automatic
              ? Icons.brightness_auto_rounded
              : Icons.brightness_6_rounded,
          value: brightness,
          trackColor: track,
          onChanged: (value) {
            if (output != null) brightnessController.setLevel(output, value);
          },
          onChangeEnd: (value) {
            if (output != null) brightnessController.commitLevel(output, value);
          },
        ),
      ),
      _LabeledBar(
        label: l10n.quickSettingsColor,
        bar: LiquidRangeBar(
          iconScale: iconScale,
          icon: Icons.palette_rounded,
          value: grade == null ? null : colorBarValue(grade),
          trackColor: track,
          valueText: percent,
          onChanged: (value) => saturation.setSaturation(
            saturationFromColorBar(value),
            save: false,
          ),
          onChangeEnd: (value) => saturation.setSaturation(
            saturationFromColorBar(value),
            save: true,
          ),
        ),
      ),
      // An output whose gamma ramp cannot dim has no extra dim.
      if (dimming.level != null || dimming.loading)
        _LabeledBar(
          label: l10n.quickSettingsExtraDim,
          bar: LiquidRangeBar(
            iconScale: iconScale,
            icon: Icons.dark_mode_rounded,
            value: switch (dimming.level) {
              final level? => _extraDimBarValue(level),
              null => null,
            },
            trackColor: track,
            valueText: percent,
            onChanged: (value) {
              if (output != null) {
                dimmingController.setLevel(output, _dimmingFromBar(value));
              }
            },
            onChangeEnd: (value) {
              if (output != null) {
                dimmingController.commitLevel(output, _dimmingFromBar(value));
              }
            },
          ),
        ),
    ];

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Padding(
          padding: const EdgeInsetsDirectional.fromSTEB(8, 2, 8, 0),
          child: SizedBox(
            height: 40,
            child: Align(
              alignment: AlignmentDirectional.centerStart,
              child: ShadeDialogTitle(l10n.quickSettingsDisplay),
            ),
          ),
        ),
        SizedBox(height: grid.gutter),
        // Each bar is one column of the grid wide, as the shade's own are.
        Expanded(
          child: Row(
            mainAxisAlignment: MainAxisAlignment.center,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              for (final bar in bars)
                SizedBox(
                  width: grid.pitch,
                  child: Padding(
                    padding: EdgeInsets.symmetric(horizontal: grid.gutter / 2),
                    child: bar,
                  ),
                ),
            ],
          ),
        ),
        if (lightSensor) ...[
          SizedBox(height: grid.gutter * 2),
          SizedBox(
            height: grid.capsule,
            child: QuickTile(
              wide: true,
              icon: Icons.brightness_auto_rounded,
              title: l10n.quickSettingsAutomaticBrightness,
              subtitle: automatic ? l10n.commonOn : l10n.commonOff,
              active: automatic,
              onTap: () => ref
                  .read(shellSettingsProvider.notifier)
                  .setAutomaticBrightness(!automatic),
            ),
          ),
        ],
        ShadeDialogMoreSettings(onPressed: onMoreSettings),
      ],
    );
  }
}

class _LabeledBar extends StatelessWidget {
  const _LabeledBar({required this.label, required this.bar});

  final String label;
  final Widget bar;

  @override
  Widget build(BuildContext context) => Column(
    crossAxisAlignment: CrossAxisAlignment.stretch,
    children: [
      Expanded(child: bar),
      const SizedBox(height: 8),
      Text(
        label,
        maxLines: 1,
        overflow: TextOverflow.ellipsis,
        textAlign: TextAlign.center,
        style: ShellText.base.copyWith(
          fontSize: 14,
          fontWeight: FontWeight.w500,
          color: context.shellColors.textSecondary,
        ),
      ),
    ],
  );
}
