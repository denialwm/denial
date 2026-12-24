import 'dart:async';
import 'dart:math' as math;

import 'package:material_ui/material_ui.dart' show Icons;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/platform.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/state.dart' show denialBridgeProvider;
import 'package:denial_flutter_sdk/tokens.dart';

import '../../desktop/settings_application.dart';
import '../../state/mobile_quick_tile_layout.dart';
import '../../state/quick_settings.dart';
import '../connectivity/mobile_connection_dialog.dart';
import 'liquid_range_bar.dart';
import 'quick_settings_tiles.dart';
import 'shade_reference_geometry.dart';

/// The sound dialog, opened by a long press on the shade's volume bar:
/// Call (on devices with call audio), Ringtone, Notification, Alarm and Media
/// volume side by side, plus a shortcut to the Sound settings page.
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

class _VolumeControls extends ConsumerStatefulWidget {
  const _VolumeControls({required this.grid, required this.onMoreSettings});

  final QuickTileGridGeometry grid;
  final VoidCallback onMoreSettings;

  @override
  ConsumerState<_VolumeControls> createState() => _VolumeControlsState();
}

class _VolumeControlsState extends ConsumerState<_VolumeControls> {
  StreamSubscription<DenialCallVolumeSnapshot>? _callSubscription;
  DenialCallVolumeSnapshot? _callVolume;
  bool _draggingCall = false;
  int? _lastSentCallStep;
  int? _pendingCallStep;
  Timer? _callSettleTimer;

  @override
  void initState() {
    super.initState();
    final bridge = ref.read(denialBridgeProvider);
    _callVolume = bridge.currentCallVolume;
    _callSubscription = bridge.callVolumeSnapshots.listen((snapshot) {
      if (!mounted) return;
      if (!snapshot.available) {
        _pendingCallStep = null;
        _callSettleTimer?.cancel();
        setState(() => _callVolume = snapshot);
        return;
      }
      if (_draggingCall) return;
      if (_pendingCallStep != null) {
        if (snapshot.step != _pendingCallStep) return;
        _pendingCallStep = null;
        _callSettleTimer?.cancel();
      }
      setState(() => _callVolume = snapshot);
    });
    bridge.readCallVolume();
  }

  @override
  void dispose() {
    _callSettleTimer?.cancel();
    unawaited(_callSubscription?.cancel());
    super.dispose();
  }

  void _beginCallDrag(DenialCallVolumeSnapshot call) {
    _draggingCall = true;
    _lastSentCallStep = call.step;
    _pendingCallStep = null;
    _callSettleTimer?.cancel();
  }

  void _updateCallVolume(DenialCallVolumeSnapshot call, double value) {
    final step = (value * call.maximum).round().clamp(0, call.maximum);
    if (_lastSentCallStep != step) {
      _lastSentCallStep = step;
      ref.read(denialBridgeProvider).setAnyCallVolume(step);
    }
  }

  void _commitCallVolume(DenialCallVolumeSnapshot call, double value) {
    final step = (value * call.maximum).round().clamp(0, call.maximum);
    _draggingCall = false;
    _lastSentCallStep = step;
    _pendingCallStep = step;
    _callSettleTimer?.cancel();
    _callSettleTimer = Timer(const Duration(milliseconds: 400), () {
      if (!mounted || _pendingCallStep == null) return;
      _pendingCallStep = null;
      ref.read(denialBridgeProvider).readCallVolume();
    });
    ref.read(denialBridgeProvider).setAnyCallVolume(step);
    setState(() {
      _callVolume = (available: true, step: step, maximum: call.maximum);
    });
  }

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final grid = widget.grid;
    final media = ref.watch(
      quickSettingsProvider.select(
        (state) => (volume: state.volume, muted: state.muted),
      ),
    );
    final (ringVolume, notificationVolume, alarmVolume) = ref.watch(
      shellSettingsProvider.select(
        (settings) => (
          settings.sound.ringVolume,
          settings.sound.notificationVolume,
          settings.sound.alarmVolume,
        ),
      ),
    );
    final quickController = ref.read(quickSettingsProvider.notifier);
    final settingsController = ref.read(shellSettingsProvider.notifier);
    final iconScale = ShadeReferenceGeometry.tileIconScaleOf(context);
    final track = context.shellColors.volumeTrack;
    final call = _callVolume;

    final bars = <({String label, Widget bar})>[
      if (call != null && call.available && call.maximum > 0)
        (
          label: l10n.quickSettingsCall,
          bar: LiquidRangeBar(
            iconScale: iconScale,
            icon: Icons.call_rounded,
            value: call.step / call.maximum,
            trackColor: track,
            onChangeStart: () => _beginCallDrag(call),
            onChanged: (value) => _updateCallVolume(call, value),
            onChangeEnd: (value) => _commitCallVolume(call, value),
          ),
        ),
      (
        label: l10n.quickSettingsRing,
        bar: LiquidRangeBar(
          iconScale: iconScale,
          icon: ringVolume <= 0.005
              ? Icons.phone_disabled_rounded
              : Icons.ring_volume_rounded,
          value: ringVolume,
          trackColor: track,
          onChanged: settingsController.setRingVolume,
          onChangeEnd: settingsController.setRingVolume,
        ),
      ),
      (
        label: l10n.quickSettingsNotificationVolume,
        bar: LiquidRangeBar(
          iconScale: iconScale,
          icon: notificationVolume <= 0.005
              ? Icons.notifications_off_rounded
              : Icons.notifications_rounded,
          value: notificationVolume,
          trackColor: track,
          onChanged: settingsController.setNotificationVolume,
          onChangeEnd: settingsController.setNotificationVolume,
        ),
      ),
      (
        label: l10n.quickSettingsAlarm,
        bar: LiquidRangeBar(
          iconScale: iconScale,
          icon: Icons.alarm_rounded,
          value: alarmVolume,
          least: alarmVolumeMinimum,
          trackColor: track,
          onChanged: settingsController.setAlarmVolume,
          onChangeEnd: settingsController.setAlarmVolume,
        ),
      ),
      (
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
          child: LayoutBuilder(
            builder: (context, constraints) {
              // As wide as a tile, or what fits when there are more of them.
              final cell = math.min(
                grid.pitch,
                constraints.maxWidth / bars.length,
              );
              final gap = grid.gutter * cell / grid.pitch;
              return Row(
                mainAxisAlignment: MainAxisAlignment.center,
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  for (final bar in bars)
                    SizedBox(
                      width: cell,
                      child: _LabeledVolumeBar(
                        label: bar.label,
                        bar: Padding(
                          padding: EdgeInsets.symmetric(horizontal: gap / 2),
                          child: bar.bar,
                        ),
                      ),
                    ),
                ],
              );
            },
          ),
        ),
        ShadeDialogMoreSettings(onPressed: widget.onMoreSettings),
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
          fontSize: 13,
          fontWeight: FontWeight.w500,
          color: context.shellColors.textSecondary,
        ),
      ),
    ],
  );
}
