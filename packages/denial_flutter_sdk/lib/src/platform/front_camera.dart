import 'dart:convert';
import 'dart:io';
import 'dart:ui' show Offset, Rect;

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../models/display_layout.dart' show DisplayOutput;

/// Where a phone's front camera is in its screen. No interface of the kernel's
/// says it, so the system's builder does, in a file; docs/hardware/FRONT_CAMERA.md.
@immutable
final class FrontCamera {
  const FrontCamera({
    required this.center,
    this.radius,
    this.underDisplay = false,
  });

  /// The middle of the camera as fractions of the screen's width and height,
  /// with the phone upright.
  final Offset center;

  /// How far it reaches from there, as a fraction of the screen's width; null
  /// where the file leaves it out.
  final double? radius;

  /// Whether it is behind the pixels, where nothing of it is seen.
  final bool underDisplay;

  static const path = '/etc/denial/front-camera.json';

  /// How far it reaches: [radius], or the usual where the file leaves it out.
  double get reach => radius ?? 0.04;

  /// The hole it makes in [output], from its top left and however the phone is
  /// turned. Null on a monitor, and where nothing of the camera is seen.
  Rect? holeIn(DisplayOutput output) {
    if (underDisplay || !output.builtIn) return null;
    final screen = output.logicalRect.size;
    final turn = output.transform;
    final upright = turn.swapsAxes ? screen.flipped : screen;
    final hole = turn.nativeRectToLogical(
      Rect.fromCenter(
        center: center,
        width: 2 * reach,
        height: 2 * reach * upright.width / upright.height,
      ),
    );
    return Rect.fromLTRB(
      hole.left * screen.width,
      hole.top * screen.height,
      hole.right * screen.width,
      hole.bottom * screen.height,
    );
  }

  /// Whether it is in the middle of the screen's width, not towards a side.
  bool get centered => (center.dx - 0.5).abs() < 0.1;

  /// What [text], the file's content, says; null when it says no place on the
  /// panel.
  static FrontCamera? parse(String text) {
    final Object? place;
    try {
      place = jsonDecode(text);
    } on FormatException {
      return null;
    }
    if (place
        case {
          'panel_width': final num width,
          'panel_height': final num height,
          'center_x': final num x,
          'center_y': final num y,
        }
        when x > 0 && y > 0 && x < width && y < height) {
      final radius = place['radius'];
      return FrontCamera(
        center: Offset(x / width, y / height),
        radius: radius is num && radius > 0 && radius < width / 2
            ? radius / width
            : null,
        underDisplay: place['under_display'] == true,
      );
    }
    return null;
  }

  @override
  bool operator ==(Object other) =>
      other is FrontCamera &&
      other.center == center &&
      other.radius == radius &&
      other.underDisplay == underDisplay;

  @override
  int get hashCode => Object.hash(center, radius, underDisplay);
}

/// The phone's front camera; null where nothing says that there is one in the
/// screen. It is read once.
final frontCameraProvider = Provider<FrontCamera?>((ref) {
  try {
    return FrontCamera.parse(File(FrontCamera.path).readAsStringSync());
  } on FileSystemException {
    return null;
  }
});
