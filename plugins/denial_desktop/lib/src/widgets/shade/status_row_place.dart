import 'dart:math' as math;

import 'package:flutter/foundation.dart' show clampDouble, immutable;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_desktop/src/state/status_bar_height.dart';
import 'package:denial_flutter_sdk/environment.dart'
    show FrontCamera, ScreenCorners, frontCameraProvider, screenCornersProvider;

import 'status_glyphs.dart' show StatusRowMetrics;

/// Where a row of status marks at the top of a screen sits on its glass: level
/// with the front camera and clear of it, and clear of the round corners.
@immutable
class StatusRowPlace {
  const StatusRowPlace({
    required this.centerY,
    required this.left,
    required this.right,
    this.hole,
  });

  /// [centerY] and [inset] are the row's on a screen with neither: how far down
  /// its middle is, and how far in from the sides it stays at least. The
  /// status bar is [bar] high.
  factory StatusRowPlace.on(
    Size screen, {
    required double centerY,
    required double inset,
    required double bar,
    double topPadding = 0,
    FrontCamera? camera,
    ScreenCorners? corners,
  }) {
    final reach = const StatusRowMetrics().iconHeight / 2;
    // Nothing is seen of a camera behind the pixels, and one of a phone on its
    // side is not at the top.
    final hole =
        camera != null && !camera.underDisplay && screen.height >= screen.width
        ? camera
        : null;
    if (hole != null) {
      centerY = clampDouble(
        hole.center.dy * screen.height,
        topPadding + reach + _barGap,
        topPadding + bar - reach - _barGap,
      );
    }
    final curve = corners?.insetAt(centerY - reach, screen) ?? 0;
    var left = math.max(inset, curve + _glassGap);
    var right = left;
    if (hole != null && !hole.centered) {
      if (hole.radius case final radius?) {
        final side = math.min(hole.center.dx, 1 - hole.center.dx);
        final clear = (side + radius) * screen.width + _glassGap;
        if (hole.center.dx < 0.5) {
          left = math.max(left, clear);
        } else {
          right = math.max(right, clear);
        }
      }
    }
    ({double left, double right})? middle;
    if (hole != null && hole.centered) {
      final center = hole.center.dx * screen.width;
      final clear = (hole.radius ?? _usualRadius) * screen.width + _glassGap;
      middle = (left: center - clear, right: center + clear);
    }
    return StatusRowPlace(
      centerY: centerY,
      left: left,
      right: right,
      hole: middle,
    );
  }

  /// The place on the screen of [context].
  factory StatusRowPlace.watch(
    BuildContext context,
    WidgetRef ref, {
    required double centerY,
    required double inset,
  }) => StatusRowPlace.on(
    MediaQuery.sizeOf(context),
    topPadding: MediaQuery.paddingOf(context).top,
    centerY: centerY,
    inset: inset,
    bar: statusBarHeightOf(context, ref),
    camera: ref.watch(frontCameraProvider),
    corners: ref.watch(screenCornersProvider),
  );

  /// Between the marks and the edge of the glass, or a camera beside them.
  static const double _glassGap = 12;

  /// Between the marks and the end of the bar, where the application begins: a
  /// camera further down does not pull them closer to it.
  static const double _barGap = 4;

  /// How far a camera in the middle reaches where nothing says it, as a
  /// fraction of the screen's width.
  static const double _usualRadius = 0.04;

  final double centerY;
  final double left;
  final double right;

  /// What a camera in the middle keeps free of the row, on the screen.
  final ({double left, double right})? hole;

  double start(TextDirection direction) =>
      direction == TextDirection.ltr ? left : right;

  double end(TextDirection direction) =>
      direction == TextDirection.ltr ? right : left;

  @override
  bool operator ==(Object other) =>
      other is StatusRowPlace &&
      other.centerY == centerY &&
      other.left == left &&
      other.right == right &&
      other.hole == hole;

  @override
  int get hashCode => Object.hash(centerY, left, right, hole);
}
