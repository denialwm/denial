import 'dart:math' as math;

import 'package:material_ui/material_ui.dart' show IconData, Icons;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:denial_flutter_sdk/surfaces.dart' show ShellScaleViewport;

import '../state/system_level_hud.dart';

import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/theme_engine.dart';
import 'package:denial_flutter_sdk/tokens.dart';
import 'package:denial_flutter_sdk/effects.dart';

import '../state/phone_desk.dart';

class SystemLevelHudLayer extends ConsumerWidget {
  const SystemLevelHudLayer({super.key});

  static const double _height = 74;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final hud = ref.watch(systemLevelHudProvider);
    final layout = ref.watch(deskDisplayLayoutProvider);
    final output = _outputFor(layout, hud);
    if (hud == null || output == null || !showsTransientOverlay(context, ref)) {
      return const SizedBox.shrink();
    }

    final placement = ref.watch(
      shellSettingsProvider.select((settings) => settings.overlays.systemHud),
    );
    // Laid out in the shell's own units, drawn that many times as large.
    final shellScale = layout?.shellScaleOf(output.monitorId) ?? 1.0;
    final origin = output.logicalRect.topLeft;
    final placed = placement.resolve(
      ShellScale.toShell(output.logicalRect, origin, shellScale),
      fixedHeight: _height,
    );
    final rect = ShellScale.toScreen(placed, origin, shellScale);
    if (rect.isEmpty) {
      return const SizedBox.shrink();
    }
    final isBrightness = hud.kind == SystemLevelHudKind.brightness;
    final l10n = context.l10n;
    final (:kind, :label, :icon) = describeLevel(
      l10n,
      brightness: isBrightness,
      target: hud.audioTarget,
      level: hud.level,
      muted: hud.muted,
    );
    final detail = isBrightness ? output.name : null;
    final semanticLabel = switch (kind) {
      LevelOverlayKind.brightness => l10n.outputBrightnessSemantics(
        output.name,
      ),
      LevelOverlayKind.media => l10n.outputVolumeSemantics,
      _ => label,
    };
    // Without animations it ends while the tree builds, which may not change
    // the state it is built from.
    void dismissed() => WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!context.mounted) return;
      ref.read(systemLevelHudProvider.notifier).completeDismissal(hud.revision);
    });
    final card = _SystemLevelHudCard(
      level: hud.level,
      limitReached: hud.limitReached,
      revision: hud.revision,
      visible: hud.visible,
      onDismissed: dismissed,
      icon: icon,
      title: label,
      detail: detail,
      semanticLabel: semanticLabel,
      inactiveColor: isBrightness
          ? context.shellColors.brightnessTrack
          : context.shellColors.volumeTrack,
    );
    // A theme engine may draw it anywhere on the screen.
    final themed = ShellPieceSlot.drawn(ref, ShellPieces.levelOverlay);
    return Positioned.fromRect(
      rect: themed ? output.logicalRect : rect,
      child: IgnorePointer(
        child: ShellScaleViewport(
          scale: shellScale,
          child: !themed
              ? card
              : _ThemedLevel(
                  kind: kind,
                  level: hud.level,
                  muted: hud.muted,
                  limitReached: hud.limitReached,
                  visible: hud.visible,
                  onDismissed: dismissed,
                  icon: icon,
                  label: label,
                  detail: detail,
                  semanticLabel: semanticLabel,
                  place: placed.shift(-origin),
                  original: card,
                ),
        ),
      ),
    );
  }

  DisplayOutput? _outputFor(DisplayLayout? layout, SystemLevelHudState? hud) {
    if (layout == null || hud == null) {
      return null;
    }
    if (hud.kind == SystemLevelHudKind.audio) {
      return layout.mainOutput;
    }
    for (final output in layout.outputs) {
      if (output.monitorId == hud.monitorId) {
        return output;
      }
    }
    return null;
  }
}

/// What a level is the level of, for the overlays that show it.
({LevelOverlayKind kind, String label, IconData icon}) describeLevel(
  AppLocalizations l10n, {
  required bool brightness,
  required SystemLevelAudioTarget target,
  required double level,
  required bool muted,
}) {
  final silent = muted || level <= 0.01;
  if (brightness) {
    return (
      kind: LevelOverlayKind.brightness,
      label: l10n.brightnessTitle,
      icon: Icons.brightness_6_rounded,
    );
  }
  return switch (target) {
    SystemLevelAudioTarget.media => (
      kind: LevelOverlayKind.media,
      label: l10n.volumeTitle,
      icon: silent
          ? Icons.volume_off_rounded
          : level < 0.5
          ? Icons.volume_down_rounded
          : Icons.volume_up_rounded,
    ),
    SystemLevelAudioTarget.call => (
      kind: LevelOverlayKind.call,
      label: l10n.callVolumeTitle,
      icon: Icons.call_rounded,
    ),
    SystemLevelAudioTarget.ring => (
      kind: LevelOverlayKind.ring,
      label: l10n.ringVolumeTitle,
      icon: silent
          ? Icons.notifications_off_rounded
          : Icons.notifications_active_rounded,
    ),
    SystemLevelAudioTarget.alarm => (
      kind: LevelOverlayKind.alarm,
      label: l10n.alarmVolumeTitle,
      icon: Icons.alarm_rounded,
    ),
  };
}

/// The overlay as a theme engine draws it, over the whole screen. It comes and
/// goes in the time Denial's own card does.
class _ThemedLevel extends StatelessWidget {
  const _ThemedLevel({
    required this.kind,
    required this.level,
    required this.muted,
    required this.limitReached,
    required this.visible,
    required this.onDismissed,
    required this.icon,
    required this.label,
    required this.detail,
    required this.semanticLabel,
    required this.place,
    required this.original,
  });

  final LevelOverlayKind kind;
  final double level;
  final bool muted;
  final bool limitReached;
  final bool visible;
  final VoidCallback onDismissed;
  final IconData icon;
  final String label;
  final String? detail;
  final String semanticLabel;
  final Rect place;
  final Widget original;

  @override
  Widget build(BuildContext context) {
    final still = MediaQuery.disableAnimationsOf(context);
    final original = Stack(
      children: [Positioned.fromRect(rect: place, child: this.original)],
    );
    return Semantics(
      container: true,
      role: .status,
      hidden: !visible,
      label: semanticLabel,
      value: context.l10n.percentValue((level * 100).round()),
      excludeSemantics: true,
      child: TweenAnimationBuilder<double>(
        tween: Tween<double>(begin: 0, end: visible ? 1 : 0),
        duration: still ? Duration.zero : Motion.systemLevelHud,
        curve: visible
            ? Motion.md3EmphasizedDecelerate
            : Motion.md3EmphasizedAccelerate,
        onEnd: visible ? null : onDismissed,
        builder: (context, shown, _) => TweenAnimationBuilder<double>(
          tween: Tween<double>(end: level),
          duration: still ? Duration.zero : Motion.systemLevelHudValue,
          curve: Motion.md3EmphasizedDecelerate,
          builder: (context, level, _) => ShellPieceSlot(
            piece: ShellPieces.levelOverlay,
            facts: LevelOverlayFacts(
              kind: kind,
              level: level.clamp(0.0, 1.0).toDouble(),
              muted: muted,
              limitReached: limitReached,
              shown: shown.clamp(0.0, 1.0).toDouble(),
              place: place,
              touch: false,
              label: label,
              detail: detail,
              icon: icon,
            ),
            original: original,
          ),
        ),
      ),
    );
  }
}

class _SystemLevelHudCard extends StatelessWidget {
  const _SystemLevelHudCard({
    required this.level,
    required this.limitReached,
    required this.revision,
    required this.visible,
    required this.onDismissed,
    required this.icon,
    required this.title,
    required this.semanticLabel,
    required this.inactiveColor,
    this.detail,
  });

  final double level;
  final bool limitReached;
  final int revision;
  final bool visible;
  final VoidCallback onDismissed;
  final IconData icon;
  final String title;
  final String? detail;
  final String semanticLabel;
  final Color inactiveColor;

  @override
  Widget build(BuildContext context) {
    final reduceMotion = MediaQuery.disableAnimationsOf(context);
    final duration = reduceMotion ? Duration.zero : Motion.systemLevelHud;
    final percent = (level * 100).round();
    final theme = ShellTheme.of(context);

    return ClipRect(
      child: TweenAnimationBuilder<double>(
        tween: Tween<double>(begin: 0, end: visible ? 1 : 0),
        duration: duration,
        curve: visible
            ? Motion.md3EmphasizedDecelerate
            : Motion.md3EmphasizedAccelerate,
        onEnd: visible ? null : onDismissed,
        builder: (context, progress, child) => FractionalTranslation(
          translation: Offset(0, 1 - progress),
          child: child,
        ),
        child: Semantics(
          container: true,
          role: .status,
          hidden: !visible,
          label: semanticLabel,
          value: context.l10n.percentValue(percent),
          child: RepaintBoundary(
            child: ShellBackdropBlur(
              separateChild: true,
              blur: theme.effectivePanelOpacity < 1.0,
              borderRadius: BorderRadius.circular(theme.panelRadius),
              child: DecoratedBox(
                decoration: BoxDecoration(
                  gradient: theme.panelGradient(
                    context.shellColors.panelBackground,
                    context.shellColors.panelBackgroundBottom,
                  ),
                  borderRadius: BorderRadius.circular(theme.panelRadius),
                  border: Border.all(color: context.shellColors.hairline),
                ),
                child: Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 18),
                  child: Row(
                    children: [
                      _LimitPulse(
                        revision: revision,
                        active: limitReached,
                        child: Icon(icon, size: 22, color: theme.accent),
                      ),
                      const SizedBox(width: 14),
                      Expanded(
                        child: Column(
                          mainAxisAlignment: MainAxisAlignment.center,
                          crossAxisAlignment: CrossAxisAlignment.stretch,
                          children: [
                            Row(
                              children: [
                                Text(title, style: ShellText.cardTitle),
                                const SizedBox(width: 8),
                                if (detail case final detail?)
                                  Expanded(
                                    child: Text(
                                      detail,
                                      maxLines: 1,
                                      overflow: TextOverflow.ellipsis,
                                      style: ShellText.base.copyWith(
                                        color: context.shellColors.textTertiary,
                                        fontSize: 11,
                                      ),
                                    ),
                                  )
                                else
                                  const Spacer(),
                                Text(
                                  context.l10n.percentCompact(percent),
                                  style: ShellText.base.copyWith(
                                    fontWeight: FontWeight.w700,
                                  ),
                                ),
                              ],
                            ),
                            const SizedBox(height: 9),
                            _LevelProgress(
                              level: level,
                              inactiveColor: inactiveColor,
                            ),
                          ],
                        ),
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

class _LimitPulse extends StatelessWidget {
  const _LimitPulse({
    required this.revision,
    required this.active,
    required this.child,
  });

  final int revision;
  final bool active;
  final Widget child;

  @override
  Widget build(BuildContext context) {
    final duration = MediaQuery.disableAnimationsOf(context)
        ? Duration.zero
        : Motion.systemLevelHudLimit;
    return TweenAnimationBuilder<double>(
      key: ValueKey<int?>(active ? revision : null),
      tween: Tween<double>(begin: 0, end: active ? 1 : 0),
      duration: duration,
      curve: Curves.easeInOut,
      builder: (context, progress, child) {
        final pulse = math.sin(progress * math.pi);
        return Transform.scale(scale: 1 + pulse * 0.14, child: child);
      },
      child: child,
    );
  }
}

class _LevelProgress extends StatelessWidget {
  const _LevelProgress({required this.level, required this.inactiveColor});

  final double level;
  final Color inactiveColor;

  @override
  Widget build(BuildContext context) {
    final duration = MediaQuery.disableAnimationsOf(context)
        ? Duration.zero
        : Motion.systemLevelHudValue;
    return TweenAnimationBuilder<double>(
      tween: Tween<double>(end: level),
      duration: duration,
      // Re-targeting this implicit tween starts from its current rendered
      // value, so rapid hardware-key presses form one continuous glide.
      curve: Motion.md3EmphasizedDecelerate,
      builder: (context, value, _) => ClipRRect(
        borderRadius: context.shellTheme.borderRadius(4),
        child: SizedBox(
          height: 7,
          child: Stack(
            fit: StackFit.expand,
            children: [
              ColoredBox(color: inactiveColor),
              FractionallySizedBox(
                alignment: Alignment.centerLeft,
                widthFactor: value.clamp(0.0, 1.0).toDouble(),
                child: ColoredBox(color: ShellTheme.of(context).accent),
              ),
            ],
          ),
        ),
      ),
    );
  }
}
