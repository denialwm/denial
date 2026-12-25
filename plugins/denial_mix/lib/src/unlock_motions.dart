import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/theme_engine.dart';
import 'package:flutter/widgets.dart';

/// Mix's ways for the lock screen to leave. Home stays in its place behind it.
enum UnlockMotions implements ShellComponent {
  curtain('denial_mix.unlockCurtain', _Away(Offset(0, -1))),
  down('denial_mix.unlockDown', _Away(Offset(0, 1))),
  left('denial_mix.unlockLeft', _Away(Offset(-1, 0))),
  right('denial_mix.unlockRight', _Away(Offset(1, 0))),
  shrink('denial_mix.unlockShrink', _Dissolve(0.7)),
  grow('denial_mix.unlockGrow', _Dissolve(1.35)),
  fall('denial_mix.unlockFall', _Fall());

  const UnlockMotions(this.id, this._motion);

  @override
  final String id;
  final UnlockMotion _motion;

  @override
  String name(BuildContext context) => switch (this) {
    curtain => context.l10n.themeMotionCurtain,
    down => context.l10n.themeMotionDown,
    left => context.l10n.themeMotionLeft,
    right => context.l10n.themeMotionRight,
    shrink => context.l10n.themeMotionShrink,
    grow => context.l10n.themeMotionGrow,
    fall => context.l10n.themeMotionFall,
  };

  @override
  ShellChange get change => ShellMotions.unlock.change(_motion);
}

/// The lock screen slides off the screen.
class _Away extends UnlockMotion {
  const _Away(this.to);

  /// In screens.
  final Offset to;

  @override
  ShellPose lockScreen(double time, Size screen) => ShellPose(
    offset:
        to.scale(screen.width, screen.height) *
        Curves.easeInOutCubic.transform(time),
  );

  @override
  Offset behind(double time, Size screen) => Offset.zero;
}

/// The lock screen fades as it grows or shrinks.
class _Dissolve extends UnlockMotion {
  const _Dissolve(this.scale);

  /// Its size when it is gone.
  final double scale;

  @override
  Duration get duration => const Duration(milliseconds: 320);

  @override
  ShellPose lockScreen(double time, Size screen) => ShellPose(
    scale: 1 + (scale - 1) * Curves.easeIn.transform(time),
    opacity: 1 - Curves.easeInOut.transform(time),
  );

  @override
  Offset behind(double time, Size screen) => Offset.zero;
}

/// The lock screen comes loose at one corner, tips over and drops.
class _Fall extends UnlockMotion {
  const _Fall();

  @override
  Duration get duration => const Duration(milliseconds: 620);

  @override
  ShellPose lockScreen(double time, Size screen) => ShellPose(
    offset: Offset(
      0,
      screen.height *
          1.35 *
          const Interval(0.2, 1, curve: Curves.easeInCubic).transform(time),
    ),
    turn: 0.3 * Curves.easeInOut.transform(time),
    pivot: Alignment.topLeft,
  );

  @override
  Offset behind(double time, Size screen) => Offset.zero;
}
