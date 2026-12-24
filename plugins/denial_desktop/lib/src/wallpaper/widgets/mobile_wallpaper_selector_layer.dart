import 'package:denial_desktop/src/state/reference_shell_controller.dart';

import 'dart:async';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/input.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/platform.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/tokens.dart';

import '../../widgets/edge_panel_layer.dart';

import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/wallpaper.dart';

import 'mobile_wallpaper_selector_surface.dart';
import '../../state/phone_desk.dart';

/// Presents the shared wallpaper experience above the complete mobile shell.
///
/// The wallpaper plane intentionally covers the running application while the
/// selector is open, matching the desktop experience without changing the
/// mobile application or launcher scene underneath it.
class MobileWallpaperSelectorLayer extends ConsumerStatefulWidget {
  const MobileWallpaperSelectorLayer({super.key});

  @override
  ConsumerState<MobileWallpaperSelectorLayer> createState() =>
      _MobileWallpaperSelectorLayerState();
}

class _MobileWallpaperSelectorLayerState
    extends ConsumerState<MobileWallpaperSelectorLayer> {
  late final StreamSubscription<DenialShellActionEvent> _shellActions;

  @override
  void initState() {
    super.initState();
    _shellActions = ref.read(denialBridgeProvider).shellActions.listen((event) {
      if (event.action == DenialShellAction.wallpaper) {
        unawaited(_openSelector());
      }
    });
  }

  Future<void> _openSelector() async {
    if (ref.read(referenceShellProvider).lockLayerVisible) return;
    var layout = ref.read(sceneDisplayLayoutProvider(ShellPart.of(context)));
    layout ??= await ref.read(displayLayoutProvider.notifier).ensureLoaded();
    // The profile may have changed or the session locked while loading outputs.
    if (!mounted || ref.read(referenceShellProvider).lockLayerVisible) return;
    final fallback =
        MediaQuery.sizeOf(context) * MediaQuery.devicePixelRatioOf(context);
    ref
        .read(wallpaperControllerProvider.notifier)
        .openSelector(
          targetPixelSize: layout?.pixelSize ?? fallback,
          offerPlaces: true,
        );
  }

  @override
  void dispose() {
    unawaited(_shellActions.cancel());
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final visible = ref.watch(
      wallpaperControllerProvider.select((state) => state.selectorVisible),
    );
    final onLock = ref.watch(
      wallpaperControllerProvider.select(
        (state) => state.selectorVisible && state.place == WallpaperPlace.lock,
      ),
    );
    final displayLayout = ref.watch(
      sceneDisplayLayoutProvider(ShellPart.of(context)),
    );
    final reduceMotion = MediaQuery.disableAnimationsOf(context);
    final duration = reduceMotion ? Duration.zero : Motion.wallpaperSelector;
    return TextFieldTapRegion(
      child: Listener(
        // Full-scene ownership must also exist in Flutter's hit-test tree.
        // Otherwise blank selector areas fall through to the shell gestures
        // underneath, which can dismiss the system keyboard.
        behavior: visible
            ? HitTestBehavior.opaque
            : HitTestBehavior.deferToChild,
        child: MobileKeyboardViewport(
          child: LayoutBuilder(
            builder: (context, constraints) {
              final canvas = Offset.zero & constraints.biggest;
              final requestedRect = displayLayout?.mainOutput?.logicalRect
                  .intersect(canvas);
              final displayRect = requestedRect == null || requestedRect.isEmpty
                  ? canvas
                  : requestedRect;
              return ShellInputRegion(
                debugLabel: 'Mobile wallpaper selector',
                active: visible,
                pointerPolicy: ShellPointerPolicy.fullScene,
                keyboardPolicy: ShellKeyboardPolicy.capture,
                compositorPolicy: ShellCompositorPolicy.exclusive,
                child: Stack(
                  fit: StackFit.expand,
                  children: [
                    IgnorePointer(
                      child: AnimatedSwitcher(
                        duration: duration,
                        switchInCurve: Motion.md3EmphasizedDecelerate,
                        switchOutCurve: Motion.md3EmphasizedAccelerate,
                        child: visible
                            ? const ShellWallpaper(
                                key: ValueKey<String>(
                                  'mobile-wallpaper-selector-backdrop',
                                ),
                              )
                            : const SizedBox.expand(
                                key: ValueKey<String>(
                                  'mobile-wallpaper-selector-backdrop-hidden',
                                ),
                              ),
                      ),
                    ),
                    // The lock screen's picture lies over home's, which
                    // stays opaque: the phone never shows between the two.
                    Positioned.fromRect(
                      rect: displayRect,
                      child: IgnorePointer(
                        child: AnimatedSwitcher(
                          duration: duration,
                          switchInCurve: Motion.md3EmphasizedDecelerate,
                          switchOutCurve: Motion.md3EmphasizedAccelerate,
                          child: onLock
                              ? _LockPictureBackdrop(
                                  key: const ValueKey<String>(
                                    'mobile-wallpaper-selector-lock-backdrop',
                                  ),
                                  duration: duration,
                                )
                              : const SizedBox.expand(
                                  key: ValueKey<String>(
                                    'mobile-wallpaper-selector-lock-hidden',
                                  ),
                                ),
                        ),
                      ),
                    ),
                    IgnorePointer(
                      ignoring: !visible,
                      child: AnimatedSwitcher(
                        duration: duration,
                        switchInCurve: Motion.md3EmphasizedDecelerate,
                        switchOutCurve: Motion.md3EmphasizedAccelerate,
                        child: visible
                            ? Stack(
                                key: const ValueKey<String>(
                                  'mobile-wallpaper-selector-visible',
                                ),
                                fit: StackFit.expand,
                                children: [
                                  Positioned.fromRect(
                                    rect: displayRect,
                                    child: MobileWallpaperSelectorSurface(
                                      displaySize: displayRect.size,
                                      onDismiss: ref
                                          .read(
                                            wallpaperControllerProvider
                                                .notifier,
                                          )
                                          .closeSelector,
                                    ),
                                  ),
                                ],
                              )
                            : const SizedBox.expand(
                                key: ValueKey<String>(
                                  'mobile-wallpaper-selector-hidden',
                                ),
                              ),
                      ),
                    ),
                  ],
                ),
              );
            },
          ),
        ),
      ),
    );
  }
}

/// The lock screen's picture where it shows it, under its darkness. While it
/// follows home only the darkness: home's picture is right beneath.
class _LockPictureBackdrop extends ConsumerWidget {
  const _LockPictureBackdrop({super.key, required this.duration});

  final Duration duration;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final (:picture, :darkness) = ref.watch(wallpaperPickerPictureProvider);
    return SizedBox.expand(
      child: Stack(
        fit: StackFit.expand,
        children: [
          AnimatedSwitcher(
            duration: duration,
            switchInCurve: Motion.md3EmphasizedDecelerate,
            // The picture before stays opaque until the new one covers it.
            switchOutCurve: const Threshold(0.0),
            child: SizedBox.expand(
              key: ValueKey<Object?>(picture.own ? picture.resource : null),
              child: picture.own
                  ? LayoutBuilder(
                      builder: (context, constraints) => PlacedWallpaperImage(
                        resource: picture.resource,
                        targetPixelSize:
                            constraints.biggest *
                            MediaQuery.devicePixelRatioOf(context),
                        alignment: picture.alignment,
                        zoom: picture.zoom,
                      ),
                    )
                  : null,
            ),
          ),
          ColoredBox(
            color: ShellMediaColors.darkness.withValues(alpha: darkness),
          ),
        ],
      ),
    );
  }
}
