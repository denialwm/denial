import 'package:denial_desktop/src/state/reference_shell_controller.dart';
import 'package:denial_desktop/src/state/reference_shell_profile.dart';

import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/settings.dart';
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
