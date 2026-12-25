import 'dart:math' as math;

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/theme_engine.dart';
import 'package:flutter/widgets.dart';

/// Mix's ways for an app to open and close.
enum AppMotions implements ShellComponent {
  quick(
    'denial_mix.quickApps',
    _Sprung(
      ShellSpring(Duration(milliseconds: 260), bounce: 0.06),
      ShellSpring(Duration(milliseconds: 300)),
    ),
  ),
  calm(
    'denial_mix.calmApps',
    _Sprung(
      ShellSpring(Duration(milliseconds: 620), bounce: 0.06),
      ShellSpring(Duration(milliseconds: 680)),
    ),
  ),
  bouncy(
    'denial_mix.bouncyApps',
    _Sprung(
      ShellSpring(Duration(milliseconds: 420), bounce: 0.2),
      ShellSpring(Duration(milliseconds: 520), bounce: 0.38),
    ),
  ),
  arc('denial_mix.arcApps', _Arc()),
  fromBelow('denial_mix.appsFromBelow', _FromBelow()),
  fromMiddle('denial_mix.appsFromMiddle', _FromMiddle());

  const AppMotions(this.id, this._motion);

  @override
  final String id;
  final AppMotion _motion;

  @override
  String name(BuildContext context) => switch (this) {
    quick => context.l10n.themeMotionQuick,
    calm => context.l10n.themeMotionCalm,
    bouncy => context.l10n.themeMotionBouncy,
    arc => context.l10n.themeMotionArc,
    fromBelow => context.l10n.themeMotionFromBelow,
    fromMiddle => context.l10n.themeMotionFromMiddle,
  };

  @override
  ShellChange get change => ShellMotions.apps.change(_motion);
}

/// Denial's way, with other springs.
class _Sprung extends AppMotion {
  const _Sprung(this.opening, this.closing);

  @override
  final ShellSpring opening;
  @override
  final ShellSpring closing;
}

/// The card swings between its icon and the screen instead of going straight.
class _Arc extends AppMotion {
  const _Arc();

  @override
  ShellSpring get opening =>
      const ShellSpring(Duration(milliseconds: 460), bounce: 0.06);

  @override
  ShellSpring get closing =>
      const ShellSpring(Duration(milliseconds: 520), bounce: 0.1);

  /// How far it swings out, as a part of the straight way.
  static const double _swing = 0.24;

  @override
  AppCard card(AppCard own, AppFlight flight) {
    final way = flight.screen.center(Offset.zero) - flight.origin.center;
    // To the side of the screen the icon is on.
    final side = way.dx * way.dy < 0 ? -1.0 : 1.0;
    final out =
        Offset(-way.dy, way.dx) *
        (side * _swing * math.sin(math.pi * flight.way));
    return own.copyWith(rect: own.rect.shift(out));
  }
}

/// A card that comes up from under the screen and goes down again.
class _FromBelow extends AppMotion {
  const _FromBelow();

  @override
  ShellSpring get opening =>
      const ShellSpring(Duration(milliseconds: 420), bounce: 0.06);

  @override
  ShellSpring get closing => const ShellSpring(Duration(milliseconds: 420));

  @override
  Rect? origin(Rect? icon, Size screen) => Alignment.topCenter.inscribe(
    screen * 0.86,
    Offset(0, screen.height) & screen,
  );

  @override
  AppCard card(AppCard own, AppFlight flight) => own.copyWith(opacity: 1);
}

/// The app comes forward in the middle of the screen, out of nothing.
class _FromMiddle extends AppMotion {
  const _FromMiddle();

  @override
  ShellSpring get opening =>
      const ShellSpring(Duration(milliseconds: 340), bounce: 0.06);

  @override
  ShellSpring get closing => const ShellSpring(Duration(milliseconds: 340));

  @override
  Rect? origin(Rect? icon, Size screen) =>
      Alignment.center.inscribe(screen * 0.72, Offset.zero & screen);

  @override
  AppCard card(AppCard own, AppFlight flight) => own.copyWith(
    opacity: Curves.easeOut.transform(math.min(1, flight.grown / 0.6)),
  );
}
