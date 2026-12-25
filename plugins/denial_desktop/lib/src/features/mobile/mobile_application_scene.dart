import 'package:denial_desktop/src/state/reference_shell_controller.dart';
import 'package:denial_desktop/src/state/reference_shell_state.dart';
import 'package:denial_desktop/src/state/reference_shell_presentation.dart';

import '../../core/denial_shell.dart';

import 'package:denial_flutter_sdk/theme.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/motion.dart' show SelectedListenable;
import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/settings.dart' show shellSettingsProvider;
import 'package:denial_flutter_sdk/state.dart' show denialBridgeProvider;

import 'dart:math' as math;

import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:flutter/rendering.dart' show RenderRepaintBoundary;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../state/app_presence.dart';
import '../../widgets/app_flight_layer.dart';
import '../../widgets/back_gesture_layer.dart';
import '../../widgets/edge_panel_layer.dart';
import '../../widgets/notification_banner.dart' show TopOverlayLayer;
import '../../widgets/shade/shade_progress.dart';
import '../../widgets/shade/system_shade_layer.dart';
import 'mobile_launcher_layer.dart';
import 'mobile_popup_surface_layer.dart';
import 'mobile_wallpaper_client.dart';
import 'mobile_window_layers.dart';

/// Denial's built-in phone/tablet application scene.
///
/// The mobile scene's wallpaper, frosted once.
///
/// Mobile windows are translucent over a static wallpaper: every window, and
/// the shade above them, draws its slice of this backdrop instead of live
/// glass. The keyboard viewport moves the whole scene, so the backdrop is
/// anchored to the scene frame.
final mobileWallpaperGlassProvider = Provider<FrostedBackdropCapture>((ref) {
  final capture = FrostedBackdropCapture(
    frame: GlobalKey(debugLabel: 'mobile scene'),
    fillsFrame: true,
  );
  ref.onDispose(capture.dispose);
  return capture;
});

/// All compositor lifecycle behavior is supplied by [DenialShell]; this class
/// contains only the visual feature policy of the stock mobile experience.
class MobileApplicationScene extends ConsumerStatefulWidget {
  const MobileApplicationScene({super.key});

  @override
  ConsumerState<MobileApplicationScene> createState() =>
      _MobileApplicationSceneState();
}

class _MobileApplicationSceneState
    extends ConsumerState<MobileApplicationScene> {
  final _overviewPresentationActive = ValueNotifier(false);
  final _overviewProgress = ValueNotifier(0.0);
  late final _wallpaperGlass = ref.read(mobileWallpaperGlassProvider);
  late final _homeContentOpacity = Animation<double>.fromValueListenable(
    _overviewProgress,
    transformer: (progress) => 1.0 - progress,
  );

  @override
  void initState() {
    super.initState();
    // Nothing here animates a window's close, so a closed window's last frame
    // is released at once instead of staying leased until native's watchdog.
    ref.listenManual(referenceShellProvider.select((state) => state.windows), (
      previous,
      next,
    ) {
      if (previous == null) {
        return;
      }
      final remaining = {for (final window in next) window.windowId};
      final bridge = ref.read(denialBridgeProvider);
      for (final window in previous) {
        if (!remaining.contains(window.windowId)) {
          bridge.completeWindowClose(window.windowId);
        }
      }
    });
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _wallpaperGlass.configure(
      theme: context.shellTheme,
      pixelRatio: math.min(MediaQuery.devicePixelRatioOf(context), 1),
    );
  }

  @override
  void dispose() {
    _overviewPresentationActive.dispose();
    _overviewProgress.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final realGlass = ref.watch(
      shellSettingsProvider.select(
        (settings) => settings.appearance.appsRealGlass,
      ),
    );
    return ColoredBox(
      color: context.shellColors.background,
      child: MobileKeyboardViewport(
        appScene: true,
        child: ValueListenableBuilder<FrostedBackdrop?>(
          valueListenable: _wallpaperGlass,
          // Layers that move windows add their motion below. With real glass
          // translucent apps filter the live scene, a moving wallpaper too,
          // instead of drawing the frost taken once.
          builder: (context, backdrop, scene) => WindowBackdropCache(
            backdrop: realGlass ? null : backdrop,
            motion: const AlwaysStoppedAnimation<double>(0),
            child: scene!,
          ),
          child: Stack(
            key: _wallpaperGlass.frame,
            fit: StackFit.expand,
            children: [
              _MobileSceneWallpaper(
                overviewPresentationActive: _overviewPresentationActive,
                onPainted: _wallpaperGlass.painted,
              ),
              RepaintBoundary(
                // Home frosts what is behind an open folder or menu with the
                // wallpaper's frost taken once, with real glass too: the
                // live material is for translucent apps.
                child: ValueListenableBuilder<FrostedBackdrop?>(
                  valueListenable: _wallpaperGlass,
                  builder: (context, backdrop, launcher) => WindowBackdropCache(
                    backdrop: backdrop,
                    motion: const AlwaysStoppedAnimation<double>(0),
                    child: launcher!,
                  ),
                  child: MobileLauncherLayer(
                    contentOpacity: _homeContentOpacity,
                    overviewPresentationActive: _overviewPresentationActive,
                  ),
                ),
              ),
              const MobilePrimaryWindowLayer(),
              const MobilePopupSurfaceLayer(),
              MobileAppDeckLayer(
                backdrop: _wallpaperGlass,
                onPresentationChanged: (active) =>
                    _overviewPresentationActive.value = active,
                onProgressChanged: (progress) =>
                    _overviewProgress.value = progress,
              ),
              // Above recents: a card leaving recents for home keeps
              // flying over the cards that settle away.
              const AppFlightLayer(),
            ],
          ),
        ),
      ),
    );
  }
}

/// The wallpaper, kept mounted but unpainted while a settled opaque app
/// covers the whole stage: every app frame would otherwise also composite
/// the wallpaper's full-output fills and image underneath it. A wallpaper
/// client, such as a video, draws over it, and unpainted draws nothing.
///
/// Both are a little enlarged under an app and settle as it goes home
/// ([AppPresence]), unless the user turned that or animations off.
class _MobileSceneWallpaper extends ConsumerStatefulWidget {
  const _MobileSceneWallpaper({
    required this.overviewPresentationActive,
    required this.onPainted,
  });

  final ValueListenable<bool> overviewPresentationActive;
  final ValueChanged<RenderRepaintBoundary> onPainted;

  @override
  ConsumerState<_MobileSceneWallpaper> createState() =>
      _MobileSceneWallpaperState();
}

class _MobileSceneWallpaperState extends ConsumerState<_MobileSceneWallpaper> {
  late final ValueListenable<bool> _shadeCovers = ref.read(shadeCoversProvider);

  /// Recents shows the wallpaper around its cards. The shade's frost fades
  /// out at the screen's edge, over the wallpaper once the app beneath it is
  /// hidden. Either signal changing can change that.
  late final _exposure = SelectedListenable(
    Listenable.merge([widget.overviewPresentationActive, _shadeCovers]),
    () => widget.overviewPresentationActive.value || _shadeCovers.value,
  );

  late final AppPresence _presence;
  late final SelectedListenable<double> _scale;

  @override
  void initState() {
    super.initState();
    _presence = ref.read(appPresenceProvider);
    _scale = SelectedListenable(_presence, () => _presence.wallpaperScale);
    ref.listenManual(
      referenceShellProvider.select((state) => state.primaryWindow != null),
      (_, _) => _presence.appInFrontChanged(),
    );
  }

  @override
  void dispose() {
    _scale.dispose();
    _exposure.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final covered = ref.watch(
      referenceShellProvider.select((state) {
        if (state.inActiveSplit && state.activeSplitFullscreenWindow == null) {
          return false;
        }
        final window = state.activeSplitFullscreenWindow ?? state.primaryWindow;
        return window != null &&
            window.isOpaque &&
            state.launchRequest == null &&
            state.gesture == GestureDragPhase.idle &&
            !state.overviewVisible &&
            !state.homeTransitionActive;
      }),
    );
    final topInset = ref.watch(mobilePresentationTopInsetProvider);
    final frost = shadeFrostOccludes(context, ref);
    final zooms =
        ref.watch(
          shellSettingsProvider.select(
            (settings) => settings.animations.homeWallpaperZoom,
          ),
        ) &&
        !MediaQuery.disableAnimationsOf(context);
    return ListenableBuilder(
      listenable: _exposure,
      builder: (context, wallpaper) => Offstage(
        offstage:
            covered &&
            topInset == 0 &&
            !widget.overviewPresentationActive.value &&
            !(frost && _shadeCovers.value),
        child: wallpaper,
      ),
      child: CompositedScale(
        scale: zooms ? _scale : const AlwaysStoppedAnimation<double>(1),
        child: Stack(
          fit: StackFit.expand,
          children: [
            ShellWallpaper(onPainted: widget.onPainted),
            const MobileWallpaperClient(),
          ],
        ),
      ),
    );
  }
}

/// Gesture and shade chrome for the stock mobile shell.
class MobileShellChrome extends ConsumerWidget {
  const MobileShellChrome({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final launchActive = ref.watch(
      referenceShellProvider.select((state) => state.launchRequest != null),
    );
    // With real glass the shade filters the live scene too.
    final realGlass = ref.watch(
      shellSettingsProvider.select(
        (settings) => settings.appearance.appsRealGlass,
      ),
    );
    return ValueListenableBuilder<FrostedBackdrop?>(
      valueListenable: ref.watch(mobileWallpaperGlassProvider),
      builder: (context, backdrop, chrome) => WindowBackdropCache(
        backdrop: realGlass ? null : backdrop,
        motion: const AlwaysStoppedAnimation<double>(0),
        child: chrome!,
      ),
      child: Stack(
        fit: StackFit.expand,
        children: [
          SystemShadeLayer(ignoring: launchActive),
          const MobileBackGestureLayer(),
          TopOverlayLayer(ignoring: launchActive),
        ],
      ),
    );
  }
}
