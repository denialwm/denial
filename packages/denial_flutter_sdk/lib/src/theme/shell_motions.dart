import 'package:flutter/widgets.dart';

import '../launcher/models/desktop_app.dart' show DesktopApp;
import 'motion.dart' show Motion, unit;

/// How far something is from its place, and how it looks there.
@immutable
final class ShellPose {
  const ShellPose({
    this.offset = Offset.zero,
    double scale = 1,
    double? scaleX,
    double? scaleY,
    this.turn = 0,
    this.pivot = Alignment.center,
    this.opacity = 1,
  }) : scaleX = scaleX ?? scale,
       scaleY = scaleY ?? scale;

  /// In its place, as it is.
  static const rest = ShellPose();

  /// Not shown.
  static const hidden = ShellPose(opacity: 0);

  /// In logical pixels, before it is turned or scaled.
  final Offset offset;

  /// Below 1 in one direction only, it seems to turn away; below 0 its back
  /// shows, mirrored.
  final double scaleX;
  final double scaleY;

  /// Clockwise, in radians.
  final double turn;

  /// The point it turns and scales about.
  final Alignment pivot;

  final double opacity;

  /// This pose without its [offset].
  ShellPose get inPlace => offset == Offset.zero
      ? this
      : ShellPose(
          scaleX: scaleX,
          scaleY: scaleY,
          turn: turn,
          pivot: pivot,
          opacity: opacity,
        );

  /// Whether it only moves.
  bool get upright => scaleX == 1 && scaleY == 1 && turn == 0;

  /// The transform for something whose place is [box].
  Matrix4 transformIn(Rect box) {
    final about = pivot.withinRect(box);
    return Matrix4.translationValues(
        about.dx + offset.dx,
        about.dy + offset.dy,
        0,
      )
      ..rotateZ(turn)
      ..scaleByDouble(scaleX, scaleY, 1, 1)
      ..translateByDouble(-about.dx, -about.dy, 0, 1);
  }

  @override
  bool operator ==(Object other) =>
      other is ShellPose &&
      other.offset == offset &&
      other.scaleX == scaleX &&
      other.scaleY == scaleY &&
      other.turn == turn &&
      other.pivot == pivot &&
      other.opacity == opacity;

  @override
  int get hashCode => Object.hash(offset, scaleX, scaleY, turn, pivot, opacity);
}

/// A spring. It goes on with the speed a finger, or the motion before it, has.
@immutable
final class ShellSpring {
  const ShellSpring(this.duration, {this.bounce = 0});

  /// How long it takes to go most of the way, not until it rests.
  final Duration duration;

  /// How far it runs past its end, from 0, not at all, to 1.
  final double bounce;
}

/// The card an app is while it opens or closes.
@immutable
final class AppCard {
  const AppCard(this.rect, {required this.radius, required this.opacity});

  /// On the screen, in logical pixels. The app fills it without being
  /// stretched: what does not fit is cut off.
  final Rect rect;
  final double radius;
  final double opacity;

  AppCard copyWith({Rect? rect, double? radius, double? opacity}) => AppCard(
    rect ?? this.rect,
    radius: radius ?? this.radius,
    opacity: opacity ?? this.opacity,
  );
}

/// Where an app is on its way between its icon and the screen.
@immutable
final class AppFlight {
  const AppFlight({
    required this.opening,
    required this.grown,
    required this.way,
    required this.origin,
    required this.screen,
    required this.cardRadius,
  });

  /// On its way to the screen, not back.
  final bool opening;

  /// 0 at [origin], 1 when it fills the screen.
  final double grown;

  /// From 0 to 1 since it set off in this direction. An app can turn back at
  /// any point, so it may set off from anywhere.
  final double way;

  /// Where it opens from and closes to: its icon, unless
  /// [AppMotion.origin] says otherwise.
  final Rect origin;
  final Size screen;

  /// The corners of a card in recents.
  final double cardRadius;
}

/// How an app opens from home and closes again, on phones and tablets.
///
/// This is Denial's own motion: extend it and change what should differ.
///
/// The shell moves the app on one spring between [origin] and the screen. The
/// user can take the app in mid-flight, turn it round or open another; the
/// shell sees to that whatever the motion, so an app never jumps.
class AppMotion {
  const AppMotion();

  /// Takes an app to the screen. It follows the user's animation speed.
  ///
  /// The little bounce carries the card past the screen's edges, where no one
  /// sees it, and lets it arrive sooner than without. The app takes touches
  /// once it is there, so a slow or lively spring makes the user wait.
  ShellSpring get opening =>
      const ShellSpring(Duration(milliseconds: 400), bounce: 0.06);

  /// Takes it back. A finger often sends it, so its length is as given: a
  /// little slower than opening, with a soft landing.
  ShellSpring get closing =>
      const ShellSpring(Duration(milliseconds: 460), bounce: 0.12);

  /// Where an app opens from and closes to. Null is Denial's place: its
  /// [icon], which turns into the app, or the middle of home without one.
  /// Elsewhere the icon stays where it is and the app comes as a card.
  Rect? origin(Rect? icon, Size screen) => null;

  /// The card at one moment of [flight], given Denial's [own]. It may take any
  /// path and any corners. It leaves and arrives where the spring does: the
  /// shell evens out any difference on the way.
  ///
  /// Runs on every frame.
  AppCard card(AppCard own, AppFlight flight) => own;
}

enum HomeTileKind { app, folder, clock, widget }

/// Something on the home screen that has just been unlocked.
@immutable
final class HomeTile {
  const HomeTile({
    required this.kind,
    required this.rect,
    required this.screen,
    required this.seed,
    this.app,
  });

  final HomeTileKind kind;

  /// Its place on the screen, in logical pixels.
  final Rect rect;
  final Size screen;

  /// A number of its own, the same each time.
  final int seed;

  /// The application, for an app's icon.
  final DesktopApp? app;
}

/// How the lock screen leaves, on phones and tablets.
///
/// This is Denial's own motion: extend it and change what should differ.
///
/// The shell keeps the time, which runs evenly from 0 to 1, and never shows
/// what is behind the lock screen before the device is unlocked. A finger on
/// the fingerprint reader skips this motion: home is there at once.
class UnlockMotion {
  const UnlockMotion();

  /// How long it takes, two seconds at most. What is behind the lock screen
  /// takes touches once it is gone. It follows the user's animation speed.
  Duration get duration => const Duration(milliseconds: 400);

  /// The lock screen at [time]: in its place at 0, out of sight at 1.
  ShellPose lockScreen(double time, Size screen) =>
      ShellPose(offset: Offset(0, -screen.height * _slide(time)));

  /// How far what is behind the lock screen is from its place at [time]: home,
  /// or the app in front. It is in its place at 1.
  Offset behind(double time, Size screen) =>
      Offset(0, screen.height * (1 - _slide(time)));

  static double _slide(double time) =>
      Motion.sessionTransitionCurve.transform(unit(time));
}

/// How what is on home comes to its places after an unlock, on phones and
/// tablets, while the lock screen leaves and also after it has.
///
/// This is Denial's own motion, which moves nothing: extend it and change what
/// should differ.
class HomeArrivalMotion {
  const HomeArrivalMotion();

  /// How long it takes in all, from the moment of the unlock. It follows the
  /// user's animation speed, and a touch on home ends it early.
  Duration get duration => Duration.zero;

  /// One [tile] of home at [time], which runs evenly from 0 to 1: anything at
  /// 0, in its place at 1.
  ///
  /// Runs for every tile on every frame.
  ShellPose tile(HomeTile tile, double time) => ShellPose.rest;
}
