import 'package:flutter/painting.dart' show Alignment;

import '../settings/shell_settings.dart';
import 'wallpaper.dart';

/// A lock screen's picture; [own] when it does not follow home.
typedef LockWallpaper = ({
  WallpaperResource resource,
  bool own,
  Alignment alignment,
  double zoom,
});

/// The picture the lock screen shows, and where it sits: its own, placed by
/// `lockScreen.wallpaperPlacement`, or the wallpaper it follows as
/// [outputName] has it. Whatever draws that picture, lays the depth cut over
/// it or edits it takes it from here.
LockWallpaper lockWallpaper(
  ShellLockScreenSettings settings,
  WallpaperAssignment assignment,
  String? outputName,
) {
  final own = WallpaperResource.fromPersistenceValue(settings.wallpaper);
  if (own != null) {
    final placement = settings.wallpaperPlacement;
    return (
      resource: own,
      own: true,
      alignment: Alignment(placement.x, placement.y),
      zoom: placement.zoom,
    );
  }
  final target = outputName == null
      ? const WallpaperTarget.all()
      : WallpaperTarget.output(outputName);
  final alignment = assignment.alignmentForTarget(target);
  return (
    resource: assignment.forTarget(target),
    own: false,
    alignment: Alignment(alignment.x, alignment.y),
    zoom: assignment.zoomForTarget(target),
  );
}
