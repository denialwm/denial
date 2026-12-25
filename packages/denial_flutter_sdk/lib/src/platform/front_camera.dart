import 'dart:convert';
import 'dart:io';
import 'dart:ui' show Offset;

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

/// Where a phone's front camera is in its screen. No interface of the kernel's
/// says it, so the system's builder does, in a file; docs/hardware/FRONT_CAMERA.md.
@immutable
final class FrontCamera {
  const FrontCamera({required this.center, this.underDisplay = false});

  /// The middle of the camera as fractions of the screen's width and height,
  /// with the phone upright.
  final Offset center;

  /// Whether it is behind the pixels, where nothing of it is seen.
  final bool underDisplay;

  static const path = '/etc/denial/front-camera.json';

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
      return FrontCamera(
        center: Offset(x / width, y / height),
        underDisplay: place['under_display'] == true,
      );
    }
    return null;
  }

  @override
  bool operator ==(Object other) =>
      other is FrontCamera &&
      other.center == center &&
      other.underDisplay == underDisplay;

  @override
  int get hashCode => Object.hash(center, underDisplay);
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
