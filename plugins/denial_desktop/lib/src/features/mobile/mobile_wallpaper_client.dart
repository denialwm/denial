import 'dart:async';
import 'dart:io';

import 'package:denial_desktop/src/state/reference_shell_controller.dart';
import 'package:denial_desktop/src/state/reference_shell_profile.dart';

import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:denial_flutter_sdk/wallpaper.dart' show WallpaperPlace;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../desktop/desktop_scene_layers.dart';
import '../../state/phone_desk.dart';

/// The phone's wallpaper client, such as Phonewave's `video-wallpaper`: a
/// background layer surface with content. None on the desktop presentation.
///
/// It covers the shell's own wallpaper where the user has it show: see
/// [homeWallpaperClientProvider] and [lockWallpaperClientProvider]. That one
/// stays beneath it, frosted once for the glass of windows and panels: a
/// moving picture is never captured.
final mobileWallpaperClientProvider = Provider<DenialWindow?>((ref) {
  if (ref.watch(effectiveShellPresentationProvider) !=
      ReferenceShellProfile.mobile) {
    return null;
  }
  return ref.watch(
    referenceShellProvider.select((state) {
      for (final surface in state.layerSurfaces.reversed) {
        if (surface.contentKind ==
                DenialWindowContentKind.layerShellBackground &&
            !surface.isHeld &&
            !surface.minimized &&
            surface.geometry != null &&
            surface.surfaceLayers.isNotEmpty) {
          return surface;
        }
      }
      return null;
    }),
  );
});

/// [mobileWallpaperClientProvider] where `appearance.liveWallpaperOn` has it
/// on the home screen. Null, home is as without one.
final homeWallpaperClientProvider = Provider<DenialWindow?>(
  (ref) =>
      ref.watch(
        shellSettingsProvider.select(
          (settings) => settings.appearance.liveWallpaperOn.onHome,
        ),
      )
      ? ref.watch(mobileWallpaperClientProvider)
      : null,
);

/// [mobileWallpaperClientProvider] where `appearance.liveWallpaperOn` has it
/// on the lock screen. Null, the lock screen is as without one.
final lockWallpaperClientProvider = Provider<DenialWindow?>(
  (ref) =>
      ref.watch(
        shellSettingsProvider.select(
          (settings) => settings.appearance.liveWallpaperOn.onLock,
        ),
      )
      ? ref.watch(mobileWallpaperClientProvider)
      : null,
);

/// Where a client that shows on [shown] stays once a picture is picked for
/// [place]; null when that leaves it nowhere.
LiveWallpaperPlaces? liveWallpaperBeside(
  WallpaperPlace place,
  LiveWallpaperPlaces shown,
) => switch ((place, shown)) {
  (WallpaperPlace.both, _) ||
  (WallpaperPlace.home, LiveWallpaperPlaces.home) ||
  (WallpaperPlace.lock, LiveWallpaperPlaces.lock) => null,
  (WallpaperPlace.home, _) => LiveWallpaperPlaces.lock,
  (WallpaperPlace.lock, _) => LiveWallpaperPlaces.home,
};

/// A picture was picked for [place]: a client that covers it there makes
/// room, and a video left nowhere stops, as a pick in Settings has it.
void uncoverPickedWallpaper(WidgetRef ref, WallpaperPlace place) {
  if (ref.read(mobileWallpaperClientProvider) == null) return;
  final settings = ref.read(shellSettingsProvider.notifier);
  final shown = ref.read(shellSettingsProvider).appearance.liveWallpaperOn;
  final left = liveWallpaperBeside(place, shown);
  if (left == null) {
    unawaited(_stopVideo(settings));
  } else if (left != shown) {
    settings.setLiveWallpaperOn(left);
  }
}

/// Phonewave's player forgets its video and stops. Where it showed is put
/// back to its start only then, or it would show for a moment elsewhere.
Future<void> _stopVideo(ShellSettingsController settings) async {
  try {
    final result = await Process.run('video-wallpaper', const ['stop']);
    if (result.exitCode == 0) {
      settings.setLiveWallpaperOn(LiveWallpaperPlaces.both);
    } else {
      debugPrint('video-wallpaper stop: ${result.stderr}');
    }
  } on ProcessException catch (error) {
    // Another program's wallpaper; it is not ours to stop.
    debugPrint('video-wallpaper: $error');
  }
}

/// Draws the wallpaper client's surface over the whole box, on the home
/// screen or, with [onLock], on the lock screen, where it shows there.
///
/// Denial asks the client for frames only while some output shows it, so
/// wherever this is absent, offstage or covered the client decodes nothing.
class MobileWallpaperClient extends ConsumerWidget {
  const MobileWallpaperClient({super.key, this.onLock = false});

  final bool onLock;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final surface = ref.watch(
      onLock ? lockWallpaperClientProvider : homeWallpaperClientProvider,
    );
    if (surface == null) {
      return const SizedBox.shrink();
    }
    final displayLayout = ref.watch(
      sceneDisplayLayoutProvider(ShellPart.of(context)),
    );
    return LayoutBuilder(
      builder: (context, constraints) => Stack(
        fit: StackFit.expand,
        children: [
          DesktopLayerShellSurface(
            key: ValueKey<String>('wallpaper-client-${surface.surfaceId}'),
            surface: surface,
            displayLayout: displayLayout,
            rect: Offset.zero & constraints.biggest,
          ),
        ],
      ),
    );
  }
}
