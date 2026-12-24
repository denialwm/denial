import 'package:material_ui/material_ui.dart' show Icons;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart';

import '../../desktop/settings_application.dart';
import '../../state/mobile_quick_tile_layout.dart';
import '../../state/quick_settings.dart';
import '../connectivity/mobile_connection_dialog.dart';
import 'liquid_range_bar.dart';
import 'quick_settings_tiles.dart';
import 'shade_reference_geometry.dart';

/// The sound dialog, opened by a long press on the shade's volume bar:
/// Media volume and incoming-call Ring volume side by side, plus a shortcut
/// to the Sound settings page.
class VolumeDetailSurface extends ConsumerWidget {
  const VolumeDetailSurface({required this.onClose, super.key});

  final VoidCallback onClose;

  @override
  Widget build(BuildContext context, WidgetRef ref) => ShadeDialogFrame(
    height: 420,
    builder: (context, constraints) {
      final view = MediaQuery.sizeOf(context);
      final grid = QuickSettingsGridMetrics.forWidth(
        constraints.maxWidth,
        view.width > view.height ? ShadeReferenceGeometry.landscapeGrowth : 1,
      );
      return QuickTileDialogGrid(
        geometry: grid,
        child: _VolumeControls(
          grid: grid,
          onMoreSettings: () {
            onClose();
            openDenialSettingsPage(ref, 'sound');
          },
        ),
      );
    },
  );
}

class _VolumeControls extends ConsumerWidget {
  const _VolumeControls({required this.grid, required this.onMoreSettings});

  final QuickTileGridGeometry grid;
  final VoidCallback onMoreSettings;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final l10n = context.l10n;
    final media = ref.watch(
      quickSettingsProvider.select(
        (state) => (volume: state.volume, muted: state.muted),
      ),
    );
    final ringVolume = ref.watch(
      shellSettingsProvider.select((settings) => settings.sound.ringVolume),
    );
    final quickController = ref.read(quickSettingsProvider.notifier);
    final settingsController = ref.read(shellSettingsProvider.notifier);
    final iconScale = ShadeReferenceGeometry.tileIconScaleOf(context);
    final track = context.shellColors.volumeTrack;

    final bars = <Widget>[
      _LabeledVolumeBar(
        label: l10n.quickSettingsMedia,
        bar: LiquidRangeBar(
          iconScale: iconScale,
          icon: media.muted || (media.volume != null && media.volume! <= 0.005)
              ? Icons.volume_off_rounded
              : Icons.volume_up_rounded,
          value: media.volume,
          trackColor: track,
          onChangeStart: quickController.beginVolumeInteraction,
          onChanged: quickController.setDashboardVolume,
          onChangeEnd: quickController.commitDashboardVolume,
        ),
      ),
      _LabeledVolumeBar(
        label: l10n.quickSettingsRing,
        bar: LiquidRangeBar(
          iconScale: iconScale,
          icon: ringVolume <= 0.005
              ? Icons.notifications_off_rounded
              : Icons.notifications_active_rounded,
          value: ringVolume,
          trackColor: track,
          onChanged: settingsController.setRingVolume,
          onChangeEnd: settingsController.setRingVolume,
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
              child: ShadeDialogTitle(l10n.quickSettingsSound),
            ),
          ),
        ),
        SizedBox(height: grid.gutter),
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
        ShadeDialogMoreSettings(onPressed: onMoreSettings),
      ],
    );
  }
}

class _LabeledVolumeBar extends StatelessWidget {
  const _LabeledVolumeBar({required this.label, required this.bar});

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
