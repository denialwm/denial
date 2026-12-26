import 'package:denial_desktop/src/state/reference_shell_metrics.dart';
import 'package:denial_desktop/src/state/reference_shell_profile.dart';

import 'dart:async' show StreamSubscription, Timer, unawaited;
import 'dart:convert' show jsonDecode;
import 'dart:io'
    show Directory, File, FileSystemEvent, FileSystemMoveEvent, Platform;
import 'dart:math' as math;
import 'dart:ui' as ui;
import 'dart:ui' show ImageFilter, TileMode;

import 'package:material_ui/material_ui.dart' show Icons;
import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:flutter/gestures.dart'
    show
        Drag,
        GestureDisposition,
        LongPressGestureRecognizer,
        PointerDeviceKind,
        PointerEvent,
        PointerUpEvent,
        TapGestureRecognizer,
        VerticalDragGestureRecognizer;
import 'package:flutter/rendering.dart' show RenderImage, RenderRepaintBoundary;
import 'package:flutter/scheduler.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/input.dart';
import 'package:denial_flutter_sdk/applications.dart';

import 'package:denial_flutter_sdk/lock_screen.dart' show ShellLockWidget;

import '../../features/default_shell/panel_composition.dart';
import '../burn_in_shift.dart';
import '../shade/status_row_place.dart';
import '../../launcher/widgets/home_tiles.dart';

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/platform.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/system_services.dart'
    show
        HapticsService,
        MobileNetworkSnapshot,
        hapticsServiceProvider,
        mediaPlaybackProvider,
        mobileNetworkProvider,
        mobileNetworkServiceProvider;
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/theme_engine.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/theme.dart' show ShellTransparencyMode;
import 'package:denial_flutter_sdk/tokens.dart';
import 'package:denial_flutter_sdk/wallpaper.dart'
    show
        WallpaperResource,
        WallpaperResourceKind,
        lockWallpaper,
        wallpaperControllerProvider,
        wallpaperDepthDirectory,
        wallpaperDepthProvider,
        wallpaperImageProvider,
        wallpaperSourceRect;

import '../../state/notification_groups.dart';
import '../../state/over_lock_window.dart';
import '../edge_panel_layer.dart';
import '../fingerprint_mark.dart';
import '../mobile_ui_metrics.dart';
import '../notification_banner.dart';
import '../notification_gaps.dart';

import 'package:denial_flutter_sdk/effects.dart' show ShellBackdropBlur;
import 'package:denial_flutter_sdk/rendering.dart';

import '../shade/plugin_status_marks.dart';
import '../shade/status_glyphs.dart';

import 'lock_card_edges.dart';
import 'sim_pin_lock.dart';
import '../../features/mobile/mobile_application_scene.dart'
    show mobileWallpaperGlassProvider;
import '../../features/mobile/mobile_wallpaper_client.dart';
import '../../launcher/widgets/app_icon_slot.dart';
import '../../state/phone_desk.dart';
import '../../state/reference_shell_controller.dart';

part 'lock_ambient_picture.dart';
part 'lock_authentication_panels.dart';
part 'lock_pin_stage.dart';
part 'lock_screen_editor.dart';
part 'lock_screen_background.dart';
part 'lock_screen_pane.dart';
part 'lock_shortcuts.dart';
part 'user_verification_sheet.dart';

/// The lock screen's always-on picture on the phone while the session stays
/// unlocked: beside a desk the phone goes dark without locking. It stays
/// built, hidden, while the phone is unlocked beside a desk, so the wallpaper
/// and its subject are ready before the picture fades in.
class UnlockedAmbientDisplay extends ConsumerWidget {
  const UnlockedAmbientDisplay({super.key});

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final locked = ref.watch(
      referenceShellProvider.select((state) => state.locked),
    );
    // A locked session shows the always-on picture on its lock screen.
    if (locked) {
      return const SizedBox.shrink();
    }
    // Without a desk the phone locks before going dark, so LockScreenLayer
    // mounts at the power press: keep the depth mask and its ambient halo
    // warm offstage so they paint on frame 1 of the fade.
    if (ShellPart.of(context) != ShellPart.phone) {
      return const Offstage(
        child: _LockDepthForeground(spread: _ambientHaloSpread, warmOnly: true),
      );
    }
    return const LockScreenLayer(
      unlockProgress: kAlwaysDismissedAnimation,
      animateDesktopEntrance: false,
      ambientOnly: true,
    );
  }
}

class LockScreenLayer extends ConsumerStatefulWidget {
  const LockScreenLayer({
    super.key,
    required this.unlockProgress,
    this.animateDesktopEntrance = true,
    this.ambientOnly = false,
    this.onDarkened,
  });

  /// Transition progress is intentionally a listenable rather than a scalar.
  /// Gesture handlers need its current value, but the lock-screen subtree does
  /// not need to rebuild for each transition tick.
  final Animation<double> unlockProgress;
  final bool animateDesktopEntrance;

  /// Only the always-on picture, over an unlocked phone: hidden until the
  /// phone goes dark, then it fades in whole, already dark, and has no
  /// authentication, gestures or keyboard.
  final bool ambientOnly;

  /// The always-on picture covers everything: what a lock that comes dark
  /// keeps beneath its fade can go, before the frame the panel keeps.
  final VoidCallback? onDarkened;

  @override
  ConsumerState<LockScreenLayer> createState() => _LockScreenLayerState();
}

class _LockScreenLayerState extends ConsumerState<LockScreenLayer>
    with TickerProviderStateMixin {
  late final AnimationController _entrance;

  /// 1 while the panel keeps only the always-on picture lit: the wallpaper
  /// darkens under the face, and the face keeps the time, the date, the
  /// wallpaper's subject and the fingerprint mark.
  late final AnimationController _ambient = MotionController(
    vsync: this,
    duration: Motion.scaled(const Duration(milliseconds: 420)),
  )..addStatusListener(_ambientStatusChanged);

  /// A wallpaper client's share of the lock screen while the always-on
  /// picture keeps the still under it.
  late final Animation<double> _clientShown = ReverseAnimation(_ambient);

  /// Its share where the picture is on black instead: whole until the black
  /// covers it, then nothing, so the panel never holds a frame of it.
  late final Animation<double> _clientUnderBlack = _ambient.drive(
    Animatable<double>.fromCallback((ambient) => ambient < 1.0 ? 1.0 : 0.0),
  );

  /// The [LockScreenLayer.ambientOnly] picture's fade over the phone, and
  /// the lock screen's own when it comes up already dark.
  late final AnimationController _reveal = MotionController(
    vsync: this,
    duration: Motion.scaled(const Duration(milliseconds: 420)),
    value: widget.ambientOnly ? 0.0 : 1.0,
  )..addStatusListener(_revealStatusChanged);

  /// Whether the desktop-only entrance animation has been started.
  bool _desktopEntranceStarted = false;

  /// Whether this layer has been on screen. Until then a request for the
  /// always-on picture is the phone turning off as it locks: the lock
  /// screen comes up already dark over what was shown, and its face shows
  /// only when the phone wakes.
  bool _painted = false;

  /// Whether the [LockScreenLayer.ambientOnly] picture shows at all.
  bool _revealed = false;

  /// Whether any of the always-on look shows, for the parts drawn only then.
  bool _ambientShown = false;

  /// What the always-on picture keeps, chosen as it starts.
  _AmbientLook _look = _AmbientLook.picture;
  StreamSubscription<bool>? _ambientChanges;

  /// Anchors shared frosted wallpaper slices to the mobile lock stack so
  /// sliding the entire lock screen during unlock needs zero live blur passes.
  final GlobalKey _lockFrameKey = GlobalKey(debugLabel: 'lock scene');

  /// How an app's always-on picture is presented (created lazily only when
  /// an ambient app surface is active, avoiding synchronous directory stat and
  /// inotify setup on every normal lock).
  _AmbientPictureTuning? _tuning;

  _AmbientPictureTuning _ensureTuning() {
    final existing = _tuning;
    if (existing != null) return existing;
    final created = _AmbientPictureTuning()..addListener(_tuningChanged);
    return _tuning = created;
  }

  @override
  void initState() {
    super.initState();
    ref.listenManual<int?>(
      shellControllerProvider.select(
        (state) => state.ambientSurface?.ambientFrame,
      ),
      _ambientFrameChanged,
    );
    _entrance = MotionController(
      vsync: this,
      duration: Motion.scaled(const Duration(milliseconds: 360)),
    );
    // The ambient-only picture is always dark, with its subject's halo.
    if (widget.ambientOnly) {
      _ambientShown = true;
      _ambient.value = 1.0;
    }
    SchedulerBinding.instance.addPostFrameCallback((_) => _painted = true);
    final bridge = ref.read(denialBridgeProvider);
    _ambientChanges = bridge.ambientDisplay.listen(_ambientChanged);
    // deniald locks before it asks: the request can come before this layer.
    if (bridge.ambientDisplayActive) {
      // Shown before the controller says so: no setState in initState.
      _ambientShown = true;
      _look = _chooseLook();
      _revealed = widget.ambientOnly;
      _ambientChanged(true);
    }
  }

  void _ambientStatusChanged(AnimationStatus status) {
    final shown = status != AnimationStatus.dismissed;
    if (shown != _ambientShown) {
      setState(() => _ambientShown = shown);
    }
  }

  void _revealStatusChanged(AnimationStatus status) {
    if (!widget.ambientOnly) {
      return;
    }
    final revealed = status != AnimationStatus.dismissed;
    if (revealed != _revealed) {
      setState(() => _revealed = revealed);
    }
  }

  /// deniald says whether only the fingerprint mark stays; else
  /// `lockScreen.alwaysOnContent` says what does, as it is when the phone
  /// goes dark. Without a choice, a moving wallpaper is never kept: over one
  /// the clock stays on black, and so it does under an app's picture. Which
  /// app's picture there is, if any, deniald decides.
  _AmbientLook _chooseLook() {
    if (ref.read(denialBridgeProvider).ambientDisplayFingerprintOnly) {
      return _AmbientLook.fingerprint;
    }
    return switch (ref.read(shellSettingsProvider).lockScreen.alwaysOnContent) {
      AlwaysOnContent.wallpaper => _AmbientLook.picture,
      AlwaysOnContent.clock || AlwaysOnContent.app => _AmbientLook.clock,
      null =>
        ref.read(lockWallpaperClientProvider) != null ||
                ref.read(shellControllerProvider).ambientSurface != null
            ? _AmbientLook.clock
            : _AmbientLook.picture,
    };
  }

  /// deniald turns the output off once the picture is on screen, and lights
  /// it again before it asks for the rest back.
  void _ambientChanged(bool active) {
    final dark = active && !widget.ambientOnly && !_painted;
    final fade = widget.ambientOnly || dark ? _reveal : _ambient;
    if (!active) {
      fade.animateBack(0.0, curve: Curves.easeOutCubic);
      return;
    }
    final look = _chooseLook();
    if (look != _look) {
      if (_painted) {
        setState(() => _look = look);
      } else {
        _look = look;
      }
    }
    if (dark) {
      // The face is never shown on the way down: the dark picture fades in
      // over the phone instead.
      _ambient.value = 1.0;
      _reveal.value = 0.0;
    }
    fade.animateTo(1.0, curve: Curves.easeInOutCubic).then((_) async {
      if (mounted && fade.value == 1.0) {
        widget.onDarkened?.call();
      }
      // If the depth mask cache was still warming (such as on the first lock
      // after a wallpaper change), wait briefly so the panel does not latch
      // the always-on frame without the subject focus.
      if (_look == _AmbientLook.picture) {
        await _LockDepthMaskCache.waitPending();
      }
      // The last fade frame is drawn at the end of this one, and what came
      // off beneath it by the next. deniald waits until both are shown.
      await SchedulerBinding.instance.endOfFrame;
      await SchedulerBinding.instance.endOfFrame;
      final bridge = ref.read(denialBridgeProvider);
      if (mounted && fade.value == 1.0 && bridge.ambientDisplayActive) {
        bridge.ambientDisplayReady();
      }
    });
  }

  bool _desktopPresentation(BuildContext context) {
    final shellProfile = ref.read(effectiveShellPresentationProvider);
    if (shellProfile == ReferenceShellProfile.desktop) {
      return true;
    }
    final outputs = ref
        .read(sceneDisplayLayoutProvider(ShellPart.of(context)))
        ?.outputs;
    return (outputs?.length ?? 0) > 1;
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    if (!_desktopEntranceStarted &&
        widget.animateDesktopEntrance &&
        _desktopPresentation(context) &&
        !MediaQuery.disableAnimationsOf(context)) {
      _desktopEntranceStarted = true;
      _entrance.forward();
    }
  }

  @override
  void didUpdateWidget(covariant LockScreenLayer oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (!oldWidget.animateDesktopEntrance && widget.animateDesktopEntrance) {
      if (_desktopPresentation(context) &&
          !MediaQuery.disableAnimationsOf(context)) {
        _desktopEntranceStarted = true;
        _entrance.forward(from: 0.0);
      }
    } else if (oldWidget.animateDesktopEntrance &&
        !widget.animateDesktopEntrance) {
      _entrance.stop();
    }
  }

  /// A new look on a dark screen goes out at once.
  void _tuningChanged() {
    setState(() {});
    _redrawAmbient();
  }

  /// The always-on app answered a frame: its new picture goes out at once,
  /// unless the always-on display is still fading in, whose READY covers it.
  void _ambientFrameChanged(int? previous, int? next) {
    if (next == null || next == 0 || next == previous) {
      return;
    }
    if (_ambient.isAnimating || _reveal.isAnimating) {
      return;
    }
    _redrawAmbient();
  }

  void _redrawAmbient() {
    final bridge = ref.read(denialBridgeProvider);
    if (!bridge.ambientDisplayActive || _look != _AmbientLook.clock) {
      return;
    }
    // Nothing draws while the output is off: deniald lights it for this,
    // and keeps it lit until READY says the new picture is drawn and on its
    // way to the display, as when the always-on display starts.
    bridge.ambientDisplayRedraw();
    unawaited(() async {
      await SchedulerBinding.instance.endOfFrame;
      await SchedulerBinding.instance.endOfFrame;
      if (mounted && bridge.ambientDisplayActive) {
        bridge.ambientDisplayReady();
      }
    }());
  }

  @override
  void dispose() {
    _tuning?.removeListener(_tuningChanged);
    _tuning?.dispose();
    _ambientChanges?.cancel();
    _ambient.dispose();
    _reveal.dispose();
    _entrance.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final layout = ref.watch(sceneDisplayLayoutProvider(ShellPart.of(context)));
    // The shell as shown: a tablet in desktop view locks like a desktop.
    final shellProfile = ref.watch(effectiveShellPresentationProvider);
    final animateEntrance = ref.watch(
      shellSettingsProvider.select(
        (settings) => settings.animations.animateLockScreen,
      ),
    );
    final ambientOnly = widget.ambientOnly;
    final ambientSurface = ref.watch(
      shellControllerProvider.select((state) => state.ambientSurface),
    );
    return ShellInputRegion(
      debugLabel: ambientOnly
          ? 'unlocked always-on display'
          : 'secure lock screen',
      pointerPolicy: ambientOnly && !_revealed
          ? ShellPointerPolicy.none
          : ShellPointerPolicy.fullScene,
      keyboardPolicy: ambientOnly
          ? ShellKeyboardPolicy.none
          : ShellKeyboardPolicy.capture,
      // Only the phone goes dark: the desk keeps its windows.
      compositorPolicy: ambientOnly
          ? ShellCompositorPolicy.normal
          : ShellCompositorPolicy.exclusive,
      child: LayoutBuilder(
        builder: (context, constraints) {
          final canvas = Offset.zero & constraints.biggest;
          final outputs = (layout?.outputs ?? [])
              .map(
                (output) => (
                  output: output,
                  rect: output.logicalRect.intersect(canvas),
                ),
              )
              .where((entry) => !entry.rect.isEmpty)
              .toList(growable: false);
          // A phone or tablet keeps its own face, with the PIN pad, in
          // either orientation; a desk or a second screen gets the desktop's.
          final desktop =
              shellProfile == ReferenceShellProfile.desktop ||
              outputs.length > 1;
          late final Widget scene;
          if (outputs.length <= 1) {
            scene = Stack(
              key: _lockFrameKey,
              fit: StackFit.expand,
              children: [
                _LockBackdrop(
                  clientShown: _look == _AmbientLook.picture
                      ? _clientShown
                      : _clientUnderBlack,
                ),
                if (!desktop)
                  CustomPaint(
                    painter: _AmbientVeilPainter(
                      _ambient,
                      black: _look != _AmbientLook.picture,
                    ),
                  ),
                if (!desktop && ambientSurface != null)
                  Offstage(
                    offstage: !_ambientShown || _look != _AmbientLook.clock,
                    child: FadeTransition(
                      opacity: _ambient,
                      child: Builder(
                        builder: (_) {
                          final tuning = _ensureTuning();
                          return _AmbientPicture(
                            size: Size(
                              ambientSurface.width.toDouble(),
                              ambientSurface.height.toDouble(),
                            ),
                            picture: WindowSurfaceTree(window: ambientSurface),
                            fade: tuning.fade,
                            corner: tuning.corner,
                            widthShare: tuning.width,
                            brightness: tuning.brightness,
                          );
                        },
                      ),
                    ),
                  ),
                // The scene comes back through the veil near the subject's
                // outline, so the cut meets light rather than black. Its mask
                // is already warmed in _LockDepthMaskCache by
                // UnlockedAmbientDisplay, so only mount the live halo layer
                // while ambient is actually active.
                if (!desktop && _ambientShown && _look == _AmbientLook.picture)
                  _LockDepthForeground(
                    spread: _ambientHaloSpread,
                    ambient: _ambient,
                  ),
                _LockWallpaperBackdropScope(
                  frame: _lockFrameKey,
                  frameSize: constraints.biggest,
                  enabled: !desktop && !ambientOnly && !_ambientShown,
                  child: _LockScreenPane(
                    unlockProgress: widget.unlockProgress,
                    authenticationEnabled: !ambientOnly,
                    ambientOnly: ambientOnly,
                    desktop: desktop,
                    ambient: desktop ? kAlwaysDismissedAnimation : _ambient,
                    fingerprintOnly:
                        !desktop && _look == _AmbientLook.fingerprint,
                    subjectFalloff: !desktop && _look == _AmbientLook.picture,
                  ),
                ),
              ],
            );
          } else {
            final authenticationMonitorId = layout?.mainOutput?.monitorId;
            final hasAtlasGaps = layout?.hasAtlasGaps ?? false;
            scene = Stack(
              fit: StackFit.expand,
              children: [
                if (!hasAtlasGaps)
                  CustomPaint(
                    painter: _LockFillPainter(
                      color: context.shellColors.background,
                    ),
                  ),
                for (final entry in outputs)
                  Positioned.fromRect(
                    rect: entry.rect,
                    child: ClipRect(
                      key: ValueKey<String>(
                        'lock-output-clip-${entry.output.monitorId}',
                      ),
                      child: MediaQuery(
                        data: MediaQuery.of(context).copyWith(
                          size: entry.rect.size,
                          padding: EdgeInsets.zero,
                          viewPadding: EdgeInsets.zero,
                        ),
                        child: Stack(
                          fit: StackFit.expand,
                          children: [
                            _LockBackdrop(output: entry.output),
                            _LockScreenPane(
                              key: ValueKey<int>(entry.output.monitorId),
                              unlockProgress: widget.unlockProgress,
                              authenticationEnabled:
                                  entry.output.monitorId ==
                                  authenticationMonitorId,
                              desktop: true,
                            ),
                          ],
                        ),
                      ),
                    ),
                  ),
              ],
            );
          }
          if (ambientOnly) {
            // Hidden, it is laid out and keeps its images, but neither
            // paints, animates nor takes touches.
            return IgnorePointer(
              ignoring: !_revealed,
              child: TickerMode(
                enabled: _revealed,
                child: FadeSnapshot(opacity: _reveal, child: scene),
              ),
            );
          }
          if (!desktop) {
            return FadeSnapshot(opacity: _reveal, child: scene);
          }
          if (!widget.animateDesktopEntrance ||
              !desktop ||
              !animateEntrance ||
              MediaQuery.disableAnimationsOf(context)) {
            return scene;
          }
          return _DesktopLockEntrance(animation: _entrance, child: scene);
        },
      ),
    );
  }
}

/// Shares the mobile scene's pre-frosted static wallpaper with mobile lock
/// cards and corner shortcuts when the lock screen displays that same
/// wallpaper with uniform dim and no live veil or wallpaper client.
class _LockWallpaperBackdropScope extends ConsumerWidget {
  const _LockWallpaperBackdropScope({
    required this.frame,
    required this.frameSize,
    required this.enabled,
    required this.child,
  });

  final GlobalKey frame;
  final Size frameSize;
  final bool enabled;
  final Widget child;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final settings = ref.watch(
      shellSettingsProvider.select((value) => value.lockScreen),
    );
    final wallpaperState = ref.watch(
      wallpaperControllerProvider.select(
        (state) =>
            (assignment: state.assignment, outgoing: state.outgoingAssignment),
      ),
    );
    final picture = lockWallpaper(settings, wallpaperState.assignment, null);
    final hasClient = ref.watch(lockWallpaperClientProvider) != null;
    final shareFrost =
        enabled &&
        !picture.own &&
        settings.blurRadius <= 0 &&
        wallpaperState.outgoing == null &&
        !hasClient;
    final overlayColor = settings.dimAmount > 0.0
        ? ShellMediaColors.darkness.withValues(alpha: settings.dimAmount)
        : const Color(0x00000000);
    return ValueListenableBuilder<FrostedBackdrop?>(
      valueListenable: ref.watch(mobileWallpaperGlassProvider),
      builder: (context, backdrop, content) {
        final usable =
            shareFrost &&
            backdrop != null &&
            (backdrop.rect.width - frameSize.width).abs() <= 1.0 &&
            (backdrop.rect.height - frameSize.height).abs() <= 1.0;
        return WindowBackdropCache(
          backdrop: usable ? backdrop : null,
          motion: const AlwaysStoppedAnimation<double>(0),
          frame: frame,
          overlayColor: overlayColor,
          child: content!,
        );
      },
      child: child,
    );
  }
}

/// How far the scene stays lit around the subject in the always-on picture.
const double _ambientHaloSpread = 56.0;

/// What the always-on picture keeps.
enum _AmbientLook {
  /// The wallpaper, darkened, with its subject beside the time and the date.
  picture,

  /// The time and the date on black, with the picture of an always-on app
  /// deniald hands over.
  clock,

  /// Nothing but the fingerprint mark, which the shell draws above.
  fingerprint,
}

/// Black over the lock wallpaper while the panel goes to the always-on
/// picture: the scene stays faintly behind the brighter subject.
class _AmbientVeilPainter extends CustomPainter {
  _AmbientVeilPainter(this.ambient, {required this.black})
    : super(repaint: ambient);

  final Animation<double> ambient;

  /// The picture keeps none of the wallpaper: the veil goes all the way.
  final bool black;

  /// How much of the wallpaper's light the veil takes.
  static const double _depth = 0.72;

  @override
  void paint(Canvas canvas, Size size) {
    final alpha = ambient.value * (black ? 1.0 : _depth);
    if (alpha <= 0.0) {
      return;
    }
    // Round-rect geometry, as in _LockFillPainter.
    canvas.drawRRect(
      RRect.fromRectAndRadius(Offset.zero & size, const Radius.circular(0.01)),
      Paint()..color = const Color(0xFF000000).withValues(alpha: alpha),
    );
  }

  @override
  bool shouldRepaint(covariant _AmbientVeilPainter oldDelegate) =>
      oldDelegate.ambient != ambient || oldDelegate.black != black;
}

/// Darkness rising from the bottom over the always-on picture: the subject
/// and the scene behind it, lit beside the clock, melt into the black below
/// instead of ending at the screen's edge.
class _AmbientFalloffPainter extends CustomPainter {
  _AmbientFalloffPainter({required this.ambient, required this.clockBottom})
    : super(repaint: ambient);

  final Animation<double> ambient;

  /// The clock's lower edge, from [_MobileFace.clockBottom].
  final double clockBottom;

  @override
  void paint(Canvas canvas, Size size) {
    final alpha = ambient.value;
    if (alpha <= 0.0) {
      return;
    }
    final start = (clockBottom / size.height).clamp(0.0, 1.0);
    final end = math.max(start, 0.85);
    const black = Color(0xFF000000);
    // Round-rect geometry, as in _LockFillPainter.
    canvas.drawRRect(
      RRect.fromRectAndRadius(Offset.zero & size, const Radius.circular(0.01)),
      Paint()
        ..shader = ui.Gradient.linear(
          Offset.zero,
          Offset(0, size.height),
          [
            for (final shade in const [0.0, 0.0, 0.2, 0.55, 0.85, 1.0, 1.0])
              black.withValues(alpha: shade * alpha),
          ],
          [
            0.0,
            start,
            start + (end - start) * 0.25,
            start + (end - start) * 0.5,
            start + (end - start) * 0.75,
            end,
            1.0,
          ],
        ),
    );
  }

  @override
  bool shouldRepaint(covariant _AmbientFalloffPainter oldDelegate) =>
      oldDelegate.ambient != ambient || oldDelegate.clockBottom != clockBottom;
}
