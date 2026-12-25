import 'package:flutter/foundation.dart';
import 'package:flutter/painting.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../theme_engine.dart';

/// How apps open and close now.
final appMotionProvider = Provider<AppMotion>((ref) {
  final motion = ref.watch(
    shellLookProvider.select((look) => look.of(ShellMotions.apps)),
  );
  return motion == null ? const AppMotion() : _EngineAppMotion(motion);
}, dependencies: [shellLookProvider]);

/// How the lock screen leaves now.
final unlockMotionProvider = Provider<UnlockMotion>((ref) {
  final motion = ref.watch(
    shellLookProvider.select((look) => look.of(ShellMotions.unlock)),
  );
  return motion == null ? const UnlockMotion() : _EngineUnlockMotion(motion);
}, dependencies: [shellLookProvider]);

/// How what is on home comes to its places now.
final homeArrivalMotionProvider = Provider<HomeArrivalMotion>((ref) {
  final motion = ref.watch(
    shellLookProvider.select((look) => look.of(ShellMotions.homeArrival)),
  );
  return motion == null
      ? const HomeArrivalMotion()
      : _EngineHomeArrivalMotion(motion);
}, dependencies: [shellLookProvider]);

/// Asks a theme engine's motion, and Denial's from the first time it fails.
class _Asked<M extends Object> {
  _Asked(this.part, this._motion, this._own);

  final ThemePart<M> part;
  final M _own;
  M _motion;

  T ask<T>(T Function(M motion) question) {
    try {
      return question(_motion);
    } catch (error, stack) {
      if (identical(_motion, _own)) rethrow;
      _motion = _own;
      FlutterError.reportError(
        FlutterErrorDetails(
          exception: error,
          stack: stack,
          library: 'denial theme engine',
          context: ErrorDescription("in the engine's ${part.id}"),
        ),
      );
      return question(_own);
    }
  }
}

class _EngineAppMotion extends AppMotion {
  _EngineAppMotion(AppMotion motion)
    : _asked = _Asked(ShellMotions.apps, motion, const AppMotion());

  final _Asked<AppMotion> _asked;

  @override
  ShellSpring get opening => _asked.ask((motion) => _springy(motion.opening));

  @override
  ShellSpring get closing => _asked.ask((motion) => _springy(motion.closing));

  @override
  Rect? origin(Rect? icon, Size screen) => _asked.ask((motion) {
    final origin = motion.origin(icon, screen);
    if (origin != null) _check(origin.isFinite && !origin.isEmpty, origin);
    return origin;
  });

  @override
  AppCard card(AppCard own, AppFlight flight) => _asked.ask((motion) {
    final card = motion.card(own, flight);
    if (!identical(card, own)) {
      _check(card.rect.isFinite && !card.rect.isEmpty, card.rect);
      _check(card.radius.isFinite && card.radius >= 0, card.radius);
      _check(card.opacity.isFinite, card.opacity);
    }
    return card;
  });
}

class _EngineUnlockMotion extends UnlockMotion {
  _EngineUnlockMotion(UnlockMotion motion)
    : _asked = _Asked(ShellMotions.unlock, motion, const UnlockMotion());

  final _Asked<UnlockMotion> _asked;

  @override
  Duration get duration => _asked.ask((motion) => motion.duration);

  @override
  ShellPose lockScreen(double time, Size screen) =>
      _asked.ask((motion) => _sound(motion.lockScreen(time, screen)));

  @override
  Offset behind(double time, Size screen) => _asked.ask((motion) {
    final offset = motion.behind(time, screen);
    _check(offset.isFinite, offset);
    return offset;
  });
}

class _EngineHomeArrivalMotion extends HomeArrivalMotion {
  _EngineHomeArrivalMotion(HomeArrivalMotion motion)
    : _asked = _Asked(
        ShellMotions.homeArrival,
        motion,
        const HomeArrivalMotion(),
      );

  final _Asked<HomeArrivalMotion> _asked;

  @override
  Duration get duration => _asked.ask((motion) => motion.duration);

  @override
  ShellPose tile(HomeTile tile, double time) =>
      _asked.ask((motion) => _sound(motion.tile(tile, time)));
}

ShellPose _sound(ShellPose pose) {
  _check(
    pose.offset.isFinite &&
        pose.scaleX.isFinite &&
        pose.scaleY.isFinite &&
        pose.turn.isFinite &&
        pose.opacity.isFinite,
    pose,
  );
  return pose;
}

ShellSpring _springy(ShellSpring spring) {
  _check(spring.bounce.isFinite, spring);
  return spring;
}

/// A number that is none, or a card without a size, would fail later and
/// elsewhere, as the shell draws it.
void _check(bool usable, Object answer) {
  if (!usable) throw StateError('Nothing can be drawn at $answer');
}
