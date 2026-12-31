import 'package:denial_desktop/src/state/osk_shape.dart';
import 'package:denial_desktop/src/state/reference_shell_controller.dart';
import 'package:denial_desktop/src/state/reference_shell_metrics.dart';

import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/theme.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../desktop/desktop_scene_layers.dart';
import '../../widgets/back_gesture_layer.dart';
import 'mobile_application_scene.dart' show mobileWallpaperGlassProvider;
import '../../state/phone_desk.dart';
import '../../state/status_bar_height.dart';

/// Denial's own overlay, such as the authentication prompt, above the
/// phone's shell and apps and below its keyboard, over a dimmed screen.
/// Never while the lock screen is up.
///
/// It sits where `ReferenceShellMetrics.systemOverlayRect` says, a sheet on
/// the screen's bottom edge or on the keyboard, and the input layout hands
/// it the touches there but on the home gesture's strip; the dimmed rest
/// belongs to the shell and does nothing.
///
/// On a phone the overlay is its card and nothing more, so the shell gives
/// all of it the glass phone windows have: the wallpaper frosted once.
class MobileSystemOverlayLayer extends ConsumerWidget {
  const MobileSystemOverlayLayer({super.key});

  static const Color _dim = Color(0x73000000);
  static const Duration _fade = Duration(milliseconds: 200);

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    // Never over the lock screen or the ambient display that comes from it:
    // the overlay waits, unseen, until the phone is unlocked. Its touches
    // already go to the lock screen meanwhile.
    final overlay = ref.watch(
      referenceShellProvider.select(
        (state) => state.lockLayerVisible ? null : state.systemOverlay,
      ),
    );
    final (edgePanelVisible, shortcuts) = ref.watch(
      referenceShellProvider.select(
        (state) => (state.edgePanelVisible, state.oskShortcuts),
      ),
    );
    final shape = ref.watch(oskShapeProvider);
    final edgePanelDrag = ref
        .read(referenceShellProvider.notifier)
        .edgePanelDrag;
    final displayLayout = ref.watch(
      sceneDisplayLayoutProvider(ShellPart.of(context)),
    );
    final viewSize = MediaQuery.sizeOf(context);
    final statusBar = statusBarHeightOf(context, ref);
    final theme = ShellTheme.of(context);
    final glass =
        theme.backdropBlurEnabled &&
        (theme.transparencyMode == ShellTransparencyMode.glass ||
            theme.backdropBlurSigma > 0);
    final drawn = IgnorePointer(
      child: ValueListenableBuilder<FrostedBackdrop?>(
        valueListenable: ref.watch(mobileWallpaperGlassProvider),
        builder: (context, backdrop, layer) => WindowBackdropCache(
          backdrop: backdrop,
          motion: const AlwaysStoppedAnimation<double>(0),
          child: layer!,
        ),
        child: Stack(
          fit: StackFit.expand,
          children: [
            AnimatedOpacity(
              opacity: overlay == null ? 0 : 1,
              duration: _fade,
              child: const ColoredBox(color: _dim),
            ),
            if (overlay != null)
              ValueListenableBuilder<double>(
                valueListenable: edgePanelDrag,
                builder: (context, drag, _) {
                  final keyboard = edgePanelVisible ? 1.0 : drag;
                  final rect = ReferenceShellMetrics.systemOverlayRect(
                    viewSize,
                    overlay.geometry!.size,
                    keyboard,
                    statusBar: statusBar,
                    shortcuts: shortcuts,
                    shape: shape,
                  );
                  return TweenAnimationBuilder<double>(
                    key: ValueKey<String>(
                      'system-overlay-${overlay.surfaceId}',
                    ),
                    tween: Tween(begin: 0, end: 1),
                    duration: _fade,
                    // The card settles its size in its first frames; it fades in
                    // meanwhile.
                    builder: (context, shown, layer) =>
                        Opacity(opacity: shown, child: layer),
                    child: Stack(
                      fit: StackFit.expand,
                      children: [
                        if (glass)
                          Positioned.fromRect(
                            rect: rect,
                            child: Builder(
                              builder: (context) {
                                final cache = WindowBackdropCache.maybeOf(
                                  context,
                                );
                                if (cache == null) {
                                  return const SizedBox.shrink();
                                }
                                return WindowBackdropSlice(
                                  cache: cache,
                                  // The prompt rounds its sheet the same way.
                                  borderRadius: BorderRadius.vertical(
                                    top: Radius.circular(
                                      theme.panelRadius.clamp(8.0, 44.0),
                                    ),
                                  ),
                                  glass: theme.windowGlassShading,
                                );
                              },
                            ),
                          ),
                        DesktopLayerShellSurface(
                          surface: overlay,
                          displayLayout: displayLayout,
                          rect: rect,
                          material: false,
                        ),
                      ],
                    ),
                  );
                },
              ),
          ],
        ),
      ),
    );
    if (overlay == null) return drawn;
    // The dialog is modal: around its card the shell takes every touch and
    // passes none to the home screen, the status bar or the app below.
    return Stack(
      fit: StackFit.expand,
      children: [
        _OutsideCard(
          key: ValueKey<int>(overlay.surfaceId),
          // A stray tap would throw away a half-typed password.
          tapDismisses: overlay.appId != 'dev.denial.Polkit',
        ),
        drawn,
        // Back from the screen's edges reaches the dialog first.
        const MobileBackGestureLayer(),
      ],
    );
  }
}

/// Everything around the dialog's card: a tap dismisses the dialog, as the
/// home swipe does in place of going home; nothing else gets through.
class _OutsideCard extends ConsumerStatefulWidget {
  const _OutsideCard({super.key, required this.tapDismisses});

  final bool tapDismisses;

  @override
  ConsumerState<_OutsideCard> createState() => _OutsideCardState();
}

class _OutsideCardState extends ConsumerState<_OutsideCard> {
  /// How far up, or how fast, a swipe from the home area dismisses.
  static const double _homeTravel = 48.0;
  static const double _homeFling = 600.0;

  Offset? _homeStart;
  double _travel = 0;

  void _dismiss() =>
      ref.read(referenceShellProvider.notifier).dismissSystemOverlay();

  @override
  Widget build(BuildContext context) {
    final viewSize = MediaQuery.sizeOf(context);
    return GestureDetector(
      behavior: HitTestBehavior.opaque,
      onTap: widget.tapDismisses ? _dismiss : null,
      onVerticalDragStart: (details) {
        final home = ReferenceShellMetrics.gestureRect(viewSize);
        // The whole bottom strip under the card, not only the pill.
        final area = Rect.fromLTRB(
          0,
          home.top,
          viewSize.width,
          viewSize.height,
        );
        _homeStart = area.contains(details.localPosition)
            ? details.localPosition
            : null;
        _travel = 0;
      },
      onVerticalDragUpdate: (details) {
        if (_homeStart != null) _travel -= details.delta.dy;
      },
      onVerticalDragEnd: (details) {
        final fling = -(details.primaryVelocity ?? 0);
        if (_homeStart != null &&
            (_travel >= _homeTravel || (fling >= _homeFling && _travel > 0))) {
          _dismiss();
        }
        _homeStart = null;
      },
      onVerticalDragCancel: () => _homeStart = null,
    );
  }
}
