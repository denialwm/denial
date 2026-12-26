import 'dart:convert';
import 'dart:io';
import 'dart:math' as math;
import 'dart:ui' show Size;

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

/// How round the corners of a phone's screen are. As with the front camera,
/// only the system's builder can say it; docs/hardware/SCREEN_CORNERS.md.
@immutable
final class ScreenCorners {
  const ScreenCorners(this.radius);

  /// The top corners' radius as a fraction of the screen's shorter side.
  final double radius;

  static const path = '/etc/denial/screen-corners.json';

  /// What [text], the file's content, says; null when it says no radius that
  /// fits the panel.
  static ScreenCorners? parse(String text) {
    final Object? corners;
    try {
      corners = jsonDecode(text);
    } on FormatException {
      return null;
    }
    if (corners
        case {'panel_width': final num width, 'radius': final num radius}
        when radius > 0 && radius <= width / 2) {
      return ScreenCorners(radius / width);
    }
    return null;
  }

  /// How far in from a side of a [screen] the glass begins, [y] below its top.
  double insetAt(double y, Size screen) {
    final round = radius * screen.shortestSide;
    final up = round - y;
    if (up <= 0) return 0;
    return round - math.sqrt(math.max(0, round * round - up * up));
  }

  @override
  bool operator ==(Object other) =>
      other is ScreenCorners && other.radius == radius;

  @override
  int get hashCode => radius.hashCode;
}

/// The corners of the phone's screen; null where nothing says that they are
/// round. It is read once.
final screenCornersProvider = Provider<ScreenCorners?>((ref) {
  try {
    return ScreenCorners.parse(File(ScreenCorners.path).readAsStringSync());
  } on FileSystemException {
    return null;
  }
});
