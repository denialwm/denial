import 'package:flutter/material.dart' show Icons;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/effects.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/system_services.dart';
import 'package:denial_flutter_sdk/tokens.dart';

import 'liquid_range_bar.dart';

/// Popup detail card for adjusting the torch brightness level.
class FlashlightDetailSurface extends ConsumerWidget {
  const FlashlightDetailSurface({required this.onClose, super.key});

  final VoidCallback onClose;

  static const List<double> _presets = <double>[0.25, 0.50, 0.75, 1.0];

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final flashlight = ref.watch(flashlightProvider);
    final controller = ref.read(flashlightProvider.notifier);
    final haptics = ref.read(hapticsServiceProvider);
    final theme = ShellTheme.of(context);
    final l10n = context.l10n;
    final activePercent = (flashlight.level * 100).round().clamp(1, 100);
    final statusText = flashlight.on ? '$activePercent%' : l10n.commonOff;
    final sliderValue = flashlight.available
        ? (flashlight.on ? flashlight.level : 0.0)
        : null;

    return SafeArea(
      minimum: const EdgeInsets.all(16),
      child: Center(
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 320),
          child: ShellBackdropBlur(
            separateChild: true,
            blur: theme.effectivePanelOpacity < 1.0,
            borderRadius: BorderRadius.circular(theme.panelRadius),
            child: DecoratedBox(
              decoration: BoxDecoration(
                color: theme.panelColor(context.shellColors.panelBackground),
                borderRadius: BorderRadius.circular(theme.panelRadius),
                border: Border.all(color: context.shellColors.hairline),
              ),
              child: Padding(
                padding: const EdgeInsets.fromLTRB(18, 16, 18, 18),
                child: FocusTraversalGroup(
                  child: Column(
                    mainAxisSize: MainAxisSize.min,
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      Row(
                        children: [
                          Icon(
                            Icons.flashlight_on_rounded,
                            size: 23,
                            color: flashlight.on
                                ? theme.accent
                                : context.shellColors.textSecondary,
                          ),
                          const SizedBox(width: 10),
                          Expanded(
                            child: Column(
                              crossAxisAlignment: CrossAxisAlignment.start,
                              children: [
                                Text(
                                  'Flashlight',
                                  style: ShellText.statusClock.copyWith(
                                    fontSize: 20,
                                  ),
                                ),
                                const SizedBox(height: 2),
                                Text(
                                  statusText,
                                  maxLines: 1,
                                  overflow: TextOverflow.ellipsis,
                                  style: ShellText.base.copyWith(
                                    color: context.shellColors.textTertiary,
                                    fontSize: 11.5,
                                    fontWeight: FontWeight.w600,
                                  ),
                                ),
                              ],
                            ),
                          ),
                          _FlashlightHeaderButton(
                            label: flashlight.on
                                ? l10n.commonOff
                                : l10n.commonOn,
                            icon: Icons.power_settings_new_rounded,
                            active: flashlight.on,
                            enabled: flashlight.available,
                            onPressed: () {
                              haptics.pulse();
                              controller.toggle();
                            },
                          ),
                          const SizedBox(width: 7),
                          _FlashlightHeaderButton(
                            label: l10n.quickSettingsClose,
                            icon: Icons.close_rounded,
                            onPressed: onClose,
                          ),
                        ],
                      ),
                      const SizedBox(height: 20),
                      Center(
                        child: SizedBox(
                          width: 96,
                          height: 220,
                          child: LiquidRangeBar(
                            icon: Icons.flashlight_on_rounded,
                            value: sliderValue,
                            trackColor: context.shellColors.brightnessTrack,
                            onChanged: controller.setLevel,
                            onChangeEnd: controller.commitLevel,
                          ),
                        ),
                      ),
                      const SizedBox(height: 18),
                      Row(
                        children: [
                          for (var i = 0; i < _presets.length; i++) ...[
                            if (i > 0) const SizedBox(width: 8),
                            Expanded(
                              child: _FlashlightPresetButton(
                                label: '${(_presets[i] * 100).round()}%',
                                selected:
                                    flashlight.on &&
                                    (flashlight.level - _presets[i]).abs() <
                                        0.04,
                                enabled: flashlight.available,
                                onPressed: () {
                                  haptics.tick();
                                  controller.commitLevel(_presets[i]);
                                },
                              ),
                            ),
                          ],
                        ],
                      ),
                    ],
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _FlashlightHeaderButton extends StatelessWidget {
  const _FlashlightHeaderButton({
    required this.label,
    required this.icon,
    required this.onPressed,
    this.active = false,
    this.enabled = true,
  });

  final String label;
  final IconData icon;
  final VoidCallback onPressed;
  final bool active;
  final bool enabled;

  @override
  Widget build(BuildContext context) {
    final theme = ShellTheme.of(context);
    final accent = theme.accentPalette;
    return Semantics(
      button: true,
      enabled: enabled,
      toggled: active,
      label: label,
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: enabled ? onPressed : null,
        child: Container(
          width: 34,
          height: 34,
          decoration: BoxDecoration(
            color: active
                ? accent.primary
                : theme.cardColor(context.shellColors.tileOff),
            borderRadius: BorderRadius.circular(theme.scaledRadius(12)),
            border: Border.all(
              color: active ? accent.primary : context.shellColors.hairlineSoft,
            ),
          ),
          child: Center(
            child: Icon(
              icon,
              size: 18,
              color: active
                  ? accent.onPrimary
                  : context.shellColors.panelText.withValues(
                      alpha: enabled ? 1.0 : 0.45,
                    ),
            ),
          ),
        ),
      ),
    );
  }
}

class _FlashlightPresetButton extends StatelessWidget {
  const _FlashlightPresetButton({
    required this.label,
    required this.selected,
    required this.enabled,
    required this.onPressed,
  });

  final String label;
  final bool selected;
  final bool enabled;
  final VoidCallback onPressed;

  @override
  Widget build(BuildContext context) {
    final theme = ShellTheme.of(context);
    final accent = theme.accentPalette;
    return Semantics(
      button: true,
      enabled: enabled,
      selected: selected,
      label: label,
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: enabled ? onPressed : null,
        child: Container(
          height: 36,
          decoration: BoxDecoration(
            color: selected
                ? accent.primary
                : theme.cardColor(context.shellColors.tileOff),
            borderRadius: BorderRadius.circular(theme.scaledRadius(12)),
            border: Border.all(
              color: selected
                  ? accent.primary
                  : context.shellColors.hairlineSoft,
            ),
          ),
          child: Center(
            child: Text(
              label,
              style: ShellText.base.copyWith(
                fontSize: 12,
                fontWeight: FontWeight.w600,
                color: selected
                    ? accent.onPrimary
                    : context.shellColors.panelText.withValues(
                        alpha: enabled ? 1.0 : 0.45,
                      ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}
