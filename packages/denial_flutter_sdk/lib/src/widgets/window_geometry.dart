import 'dart:math' as math;
import 'dart:ui' show Size;

import '../models/denial_window.dart';

/// Default tablet aspect (width / height) used when neither a window nor the
/// current view has reported a usable size.
const double kPreviewAspect = 16.0 / 10.0;
const double kMinPreviewAspect = 0.35;
const double kMaxPreviewAspect = 3.20;

/// Aspect ratio (width / height) for a window preview. The wide clamp only
/// guards against transient bogus geometry; real portrait and landscape device
/// ratios pass through unchanged.
double windowAspect(
  DenialWindow window, {
  double fallback = kPreviewAspect,
  double min = kMinPreviewAspect,
  double max = kMaxPreviewAspect,
}) {
  final fallbackAspect = fallback.clamp(min, max).toDouble();
  if (window.width <= 0 || window.height <= 0) {
    return fallbackAspect;
  }
  final frame = window.presentationCoordinateRect;
  final frameHeight = frame.height;
  if (frameHeight <= 0.0) {
    return fallbackAspect;
  }
  return (frame.width / frameHeight).clamp(min, max).toDouble();
}

/// The size [window] is drawn at to cover [place] with its aspect kept.
///
/// A window's size is whole logical pixels, its place need not be: 3392
/// pixels at 150% are 2261.33 logical ones, and the window filling them is
/// 2261 wide. Both sides within that rounding fill the place as they are.
/// Covering would enlarge the window over the third of a pixel, crop the
/// other side and scale a buffer that has the place's exact pixels (#564).
Size windowCoverSize(Size window, Size place) {
  // Half a pixel, and room for the place's own floating-point error.
  const rounding = 0.5 + 1e-6;
  if ((window.width - place.width).abs() <= rounding &&
      (window.height - place.height).abs() <= rounding) {
    return place;
  }
  return window *
      math.max(place.width / window.width, place.height / window.height);
}
