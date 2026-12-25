import 'dart:math' as math;

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/theme_engine.dart';
import 'package:flutter/widgets.dart';

/// Mix's ways for what is on home to come to its places after an unlock.
enum HomeArrivals implements ShellComponent {
  pop('denial_mix.arrivePop', _Pop()),
  burst('denial_mix.arriveBurst', _Burst()),
  rise('denial_mix.arriveRise', _Rise()),
  rain('denial_mix.arriveRain', _Rain()),
  sides('denial_mix.arriveSides', _Sides()),
  deal('denial_mix.arriveDeal', _Deal()),
  whirl('denial_mix.arriveWhirl', _Whirl()),
  gather('denial_mix.arriveGather', _Gather()),
  flip('denial_mix.arriveFlip', _Flip());

  const HomeArrivals(this.id, this._motion);

  @override
  final String id;
  final HomeArrivalMotion _motion;

  @override
  String name(BuildContext context) => switch (this) {
    pop => context.l10n.themeMotionPop,
    burst => context.l10n.themeMotionBurst,
    rise => context.l10n.themeMotionRise,
    rain => context.l10n.themeMotionRain,
    sides => context.l10n.themeMotionSides,
    deal => context.l10n.themeMotionDeal,
    whirl => context.l10n.themeMotionWhirl,
    gather => context.l10n.themeMotionGather,
    flip => context.l10n.themeMotionFlip,
  };

  @override
  ShellChange get change => ShellMotions.homeArrival.change(_motion);
}

/// The tiles set off one after another, each on the same way for as long.
abstract class _InTurn extends HomeArrivalMotion {
  const _InTurn(this._milliseconds, {required this.spread});

  final int _milliseconds;

  @override
  Duration get duration => Duration(milliseconds: _milliseconds);

  /// The part of the time in which they set off.
  final double spread;

  /// When [tile] sets off, from 0, the first, to 1, the last.
  double turn(HomeTile tile);

  /// [tile] at [way], from 0 as it sets off to 1 in its place.
  ShellPose pose(HomeTile tile, double way);

  @override
  ShellPose tile(HomeTile tile, double time) {
    final way = (time - spread * turn(tile).clamp(0.0, 1.0)) / (1 - spread);
    if (way <= 0) return time < 1 ? ShellPose.hidden : ShellPose.rest;
    if (way >= 1) return ShellPose.rest;
    return pose(tile, way);
  }
}

/// Each grows out of its own place, in no order.
class _Pop extends _InTurn {
  const _Pop() : super(760, spread: 0.45);

  @override
  double turn(HomeTile tile) => _chance(tile);

  @override
  ShellPose pose(HomeTile tile, double way) =>
      ShellPose(scale: Curves.easeOutBack.transform(way), opacity: _fade(way));
}

/// All come out of the middle of the screen, the nearest first.
class _Burst extends _InTurn {
  const _Burst() : super(720, spread: 0.3);

  @override
  double turn(HomeTile tile) => _fromMiddle(tile);

  @override
  ShellPose pose(HomeTile tile, double way) {
    final out = Curves.easeOutBack.transform(way);
    return ShellPose(
      offset: _toMiddle(tile) * (1 - out),
      scale: 0.2 + 0.8 * out,
      opacity: _fade(way),
    );
  }
}

/// They come up from below, the upper rows first.
class _Rise extends _InTurn {
  const _Rise() : super(760, spread: 0.4);

  @override
  double turn(HomeTile tile) => tile.rect.center.dy / tile.screen.height;

  @override
  ShellPose pose(HomeTile tile, double way) => ShellPose(
    offset: Offset(
      0,
      tile.screen.height * 0.4 * (1 - Curves.easeOutCubic.transform(way)),
    ),
    opacity: _fade(way),
  );
}

/// They drop in from above and bounce, the lower rows first.
class _Rain extends _InTurn {
  const _Rain() : super(1050, spread: 0.45);

  @override
  double turn(HomeTile tile) =>
      0.6 * (1 - tile.rect.center.dy / tile.screen.height) +
      0.4 * _chance(tile);

  @override
  ShellPose pose(HomeTile tile, double way) => ShellPose(
    offset: Offset(
      0,
      -tile.rect.bottom * (1 - Curves.bounceOut.transform(way)),
    ),
  );
}

/// Each half comes in from its own side.
class _Sides extends _InTurn {
  const _Sides() : super(700, spread: 0.35);

  @override
  double turn(HomeTile tile) => tile.rect.center.dy / tile.screen.height;

  @override
  ShellPose pose(HomeTile tile, double way) {
    final left = tile.rect.center.dx <= tile.screen.width / 2;
    final outside = left
        ? -tile.rect.right
        : tile.screen.width - tile.rect.left;
    return ShellPose(
      offset: Offset(outside * (1 - Curves.easeOutCubic.transform(way)), 0),
    );
  }
}

/// Dealt like cards from below the screen, in reading order.
class _Deal extends _InTurn {
  const _Deal() : super(950, spread: 0.6);

  @override
  double turn(HomeTile tile) =>
      0.8 * tile.rect.center.dy / tile.screen.height +
      0.2 * tile.rect.center.dx / tile.screen.width;

  @override
  ShellPose pose(HomeTile tile, double way) {
    final left = 1 - Curves.easeOutCubic.transform(way);
    final hand = Offset(
      tile.screen.width / 2,
      tile.screen.height + tile.rect.height,
    );
    return ShellPose(
      offset: (hand - tile.rect.center) * left,
      turn: _turned(tile, -1.6 * left),
    );
  }
}

/// They circle the middle of the screen as they come in from outside.
class _Whirl extends _InTurn {
  const _Whirl() : super(950, spread: 0.25);

  @override
  double turn(HomeTile tile) => _fromMiddle(tile);

  @override
  ShellPose pose(HomeTile tile, double way) {
    final left = 1 - Curves.easeOutCubic.transform(way);
    final arm = -_toMiddle(tile);
    final angle = -2.4 * left;
    final swung =
        Offset(
          arm.dx * math.cos(angle) - arm.dy * math.sin(angle),
          arm.dx * math.sin(angle) + arm.dy * math.cos(angle),
        ) *
        (1 + 1.4 * left);
    return ShellPose(
      offset: swung - arm,
      scale: 1 - 0.4 * left,
      turn: _turned(tile, angle),
      opacity: _fade(way),
    );
  }
}

/// They come together from all over the screen.
class _Gather extends _InTurn {
  const _Gather() : super(850, spread: 0.2);

  @override
  double turn(HomeTile tile) => _chance(tile, 1);

  @override
  ShellPose pose(HomeTile tile, double way) {
    final left = 1 - Curves.easeInOutCubic.transform(way);
    final from = Offset(
      tile.screen.width * _chance(tile, 2),
      tile.screen.height * _chance(tile, 3),
    );
    return ShellPose(
      offset: (from - tile.rect.center) * left,
      turn: _turned(tile, (_chance(tile, 4) - 0.5) * 5 * left),
      opacity: _fade(way),
    );
  }
}

/// Each turns over in its place, from one corner of the screen to the other.
class _Flip extends _InTurn {
  const _Flip() : super(850, spread: 0.5);

  @override
  double turn(HomeTile tile) =>
      0.5 * tile.rect.center.dx / tile.screen.width +
      0.5 * tile.rect.center.dy / tile.screen.height;

  @override
  ShellPose pose(HomeTile tile, double way) => ShellPose(
    scaleX: math.sin(math.pi / 2 * Curves.easeOutBack.transform(way)),
  );
}

/// Shows a tile soon after it has set off.
double _fade(double way) => math.min(1, way * 4);

/// Wide things stay level.
double _turned(HomeTile tile, double angle) => switch (tile.kind) {
  HomeTileKind.app || HomeTileKind.folder => angle,
  HomeTileKind.clock || HomeTileKind.widget => 0,
};

Offset _toMiddle(HomeTile tile) =>
    tile.screen.center(Offset.zero) - tile.rect.center;

/// How far from the middle of the screen, 1 in its corners.
double _fromMiddle(HomeTile tile) =>
    _toMiddle(tile).distance /
    (tile.screen.bottomRight(Offset.zero).distance / 2);

/// A number of [tile]'s own from 0 to 1, another for each [use].
double _chance(HomeTile tile, [int use = 0]) {
  var bits = (tile.seed + use * 0x9e3779b9) & 0xffffffff;
  bits = ((bits ^ (bits >> 16)) * 0x45d9f3b) & 0xffffffff;
  bits = ((bits ^ (bits >> 16)) * 0x45d9f3b) & 0xffffffff;
  return ((bits ^ (bits >> 16)) & 0xffff) / 0xffff;
}
