import 'package:denial_desktop/src/state/reference_shell_controller.dart';
import 'package:denial_desktop/src/state/reference_shell_profile.dart';

import 'dart:async' show Timer;

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/settings.dart';
import 'package:denial_flutter_sdk/state.dart';

import '../state/over_lock_window.dart';
import '../state/phone_desk.dart';
import '../widgets/lock/lock_camera_layer.dart';
import '../widgets/lock/sim_pin_lock.dart';

import 'package:denial_flutter_sdk/motion.dart';

import '../widgets/lock/lock_screen_layer.dart';

import 'package:denial_flutter_sdk/rendering.dart';

/// Applies Denial's secure lock surface and transition to a feature scene.
///
/// Feature code supplies ordinary [scene] and [chrome] widgets. Lock state,
/// input isolation, and compositor acknowledgement remain core concerns.
class ShellSecureStage extends ConsumerWidget {
  const ShellSecureStage({
    super.key,
    required this.scene,
    this.chrome = const SizedBox.shrink(),
    this.useConfiguredLockAnimation = false,
  });

  final Widget scene;
  final Widget chrome;
  final bool useConfiguredLockAnimation;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final lock = ref.watch(
      referenceShellProvider.select(
        (state) => (locked: state.locked, visible: state.lockLayerVisible),
      ),
    );
    final animateLock = useConfiguredLockAnimation
        ? ref.watch(
            shellSettingsProvider.select(
              (settings) => settings.animations.animateLockScreen,
            ),
          )
        : false;
    final fingerprint = ref.watch(fingerprintSceneProvider);
    final overLockWindow = ref.watch(overLockWindowProvider);
    final stage = UnlockTransitionHost(
      // deniald locks a phone that turns off before it asks for the
      // always-on picture, and that request comes first.
      lockingDark: ref.read(denialBridgeProvider).ambientDisplayActive,
      fingerprintBlack: fingerprint.black || fingerprint.reveal,
      lockFrameToken: ref.watch(lockFrameRequestProvider),
      onLockFrameLaidOut: ref.read(lockFrameRequestProvider.notifier).laidOut,
      locked: lock.locked,
      lockLayerVisible: lock.visible,
      animateLock: animateLock,
      onUnlockComplete: ref
          .read(referenceShellProvider.notifier)
          .completeUnlockTransition,
      scene: scene,
      chrome: chrome,
      overLock: overLockWindow == null
          ? null
          : overLockWindow == ref.watch(lockCameraWindowProvider)
          // The phone's alone: a desk beside it keeps its lock screen.
          ? ShellPart.of(context) == ShellPart.desk
                ? null
                : LockCameraLayer(
                    key: ValueKey<int>(overLockWindow.objectId),
                    window: overLockWindow,
                  )
          : WindowContentRect(
              key: ValueKey<int>(overLockWindow.objectId),
              window: overLockWindow,
              active: true,
            ),
    );
    return ref.watch(referenceShellProfileProvider) ==
            ReferenceShellProfile.mobile
        ? MobileSimLockGuard(child: stage)
        : stage;
  }
}

/// Owns the secure-lock transition without ever reparenting [scene].
///
/// Existing desktop window surfaces carry one-shot entrance state, so keeping
/// this topology stable is a correctness requirement rather than merely an
/// animation detail.
class UnlockTransitionHost extends StatefulWidget {
  const UnlockTransitionHost({
    super.key,
    required this.locked,
    required this.lockLayerVisible,
    required this.onUnlockComplete,
    required this.scene,
    required this.chrome,
    this.backdrop = const ShellWallpaper(),
    this.lockLayerBuilder,
    this.animateLock = false,
    this.fingerprintBlack = false,
    this.lockingDark = false,
    this.lockFrameToken = 0,
    this.onLockFrameLaidOut,
    this.overLock,
  });

  /// The lock comes as the phone turns off: its dark picture fades in over
  /// the scene as it was, which stays in place beneath it for that fade.
  final bool lockingDark;

  /// The longest the scene stays beneath a lock that comes dark. The lock
  /// screen ends it as its always-on picture covers everything, so the frame
  /// the panel keeps has nothing of the scene, a video under it least of all.
  static const Duration darkLockFade = Duration(milliseconds: 520);

  final bool locked;
  final bool lockLayerVisible;
  final VoidCallback onUnlockComplete;
  final Widget scene;
  final Widget chrome;
  final Widget backdrop;
  final Widget Function(Animation<double> progress)? lockLayerBuilder;
  final bool animateLock;
  final bool fingerprintBlack;
  final int lockFrameToken;
  final ValueChanged<int>? onLockFrameLaidOut;

  /// The window shown over the lock screen, drawn above it.
  final Widget? overLock;

  @override
  State<UnlockTransitionHost> createState() => _UnlockTransitionHostState();
}

class _UnlockTransitionHostState extends State<UnlockTransitionHost>
    with SingleTickerProviderStateMixin {
  late final AnimationController _controller;
  var _unlockCompletionScheduled = false;
  var _preparedLockFrame = false;
  Timer? _darkLock;

  @override
  void initState() {
    super.initState();
    _controller = MotionController(
      vsync: this,
      duration: Motion.unlock,
      value: widget.lockLayerVisible ? 0.0 : 1.0,
      animationBehavior: AnimationBehavior.preserve,
    )..addStatusListener(_handleStatus);
    _prepareLockFrame();
  }

  @override
  void didUpdateWidget(covariant UnlockTransitionHost oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (!oldWidget.lockLayerVisible &&
        widget.lockLayerVisible &&
        widget.lockingDark) {
      _darkLock?.cancel();
      _darkLock = Timer(UnlockTransitionHost.darkLockFade, () {
        if (mounted) setState(() => _darkLock = null);
      });
    }
    if (widget.lockFrameToken != 0 &&
        widget.locked &&
        (oldWidget.lockFrameToken != widget.lockFrameToken ||
            !oldWidget.locked)) {
      _prepareLockFrame();
      return;
    }
    if (!oldWidget.locked && widget.locked) {
      _startLock();
      return;
    }

    if (oldWidget.locked && !widget.locked && widget.lockLayerVisible) {
      if (oldWidget.fingerprintBlack || widget.fingerprintBlack) {
        _controller
          ..stop()
          ..value = 1.0;
        _scheduleUnlockCompletion();
      } else {
        _startUnlock();
      }
    }

    if (oldWidget.lockLayerVisible && !widget.lockLayerVisible) {
      _controller
        ..stop()
        ..value = 1.0;
    }
  }

  @override
  void dispose() {
    _darkLock?.cancel();
    _controller
      ..removeStatusListener(_handleStatus)
      ..dispose();
    super.dispose();
  }

  void _darkened() {
    if (_darkLock == null) return;
    _darkLock?.cancel();
    setState(() => _darkLock = null);
  }

  @override
  Widget build(BuildContext context) {
    final lockLayer = widget.lockLayerVisible
        ? widget.lockLayerBuilder?.call(_controller) ??
              LockScreenLayer(
                unlockProgress: _controller,
                animateDesktopEntrance:
                    !_preparedLockFrame && !widget.animateLock,
                onDarkened: _darkened,
              )
        : null;
    return AnimatedBuilder(
      animation: _controller,
      child: lockLayer,
      builder: (context, child) {
        final rawProgress = _controller.value;
        final progress = widget.lockLayerVisible ? rawProgress : 1.0;
        return _UnlockVerticalStack(
          progress: progress,
          backdrop: widget.backdrop,
          scene: widget.scene,
          chrome: widget.chrome,
          lockLayer: child,
          overLock: widget.overLock,
          locked: widget.locked,
          lockingDark: _darkLock != null && widget.lockLayerVisible,
        );
      },
    );
  }

  void _startLock() {
    _preparedLockFrame = false;
    if (!widget.animateLock || MediaQuery.disableAnimationsOf(context)) {
      _controller
        ..stop()
        ..value = 0.0;
      return;
    }
    if (_controller.value <= 0.0) {
      return;
    }
    MotionTelemetry.observe(
      _controller,
      _controller.reverse(),
      'session_lock',
      target: 0.0,
    );
  }

  void _prepareLockFrame() {
    final token = widget.lockFrameToken;
    if (token == 0 || !widget.locked || !widget.lockLayerVisible) return;
    _preparedLockFrame = true;
    _controller
      ..stop()
      ..value = 0.0;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted &&
          widget.locked &&
          widget.lockLayerVisible &&
          widget.lockFrameToken == token &&
          _controller.value == 0.0) {
        widget.onLockFrameLaidOut?.call(token);
      }
    });
  }

  void _startUnlock() {
    if (_controller.value >= 1.0) {
      _scheduleUnlockCompletion();
      return;
    }
    if (MediaQuery.disableAnimationsOf(context)) {
      _controller
        ..stop()
        ..value = 1.0;
      _scheduleUnlockCompletion();
      return;
    }
    final transition = MotionTelemetry.observe(
      _controller,
      _controller.forward(),
      'session_unlock',
      target: 1.0,
    );
    transition.whenCompleteOrCancel(_completeUnlockIfSettled);
  }

  void _completeUnlockIfSettled() {
    if (!mounted || widget.locked || !widget.lockLayerVisible) {
      return;
    }
    if (_controller.value >= 1.0) {
      widget.onUnlockComplete();
    }
  }

  void _scheduleUnlockCompletion() {
    if (_unlockCompletionScheduled) {
      return;
    }
    _unlockCompletionScheduled = true;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      _unlockCompletionScheduled = false;
      _completeUnlockIfSettled();
    });
  }

  void _handleStatus(AnimationStatus status) {
    if (status == AnimationStatus.completed) {
      _scheduleUnlockCompletion();
    }
  }
}

class _UnlockVerticalStack extends StatelessWidget {
  const _UnlockVerticalStack({
    required this.progress,
    required this.backdrop,
    required this.scene,
    required this.chrome,
    required this.lockLayer,
    required this.overLock,
    required this.locked,
    this.lockingDark = false,
  });

  final double progress;

  /// While locked nothing behind the lock may hold or take keyboard focus.
  final bool locked;

  /// [UnlockTransitionHost.lockingDark]: the stage stays where it was.
  final bool lockingDark;
  final Widget backdrop;
  final Widget scene;
  final Widget chrome;
  final Widget? lockLayer;
  final Widget? overLock;

  @override
  Widget build(BuildContext context) {
    return LayoutBuilder(
      builder: (context, constraints) {
        final slide = Motion.sessionTransitionCurve.transform(unit(progress));
        final currentLockLayer = lockLayer;
        final offstage = currentLockLayer != null && slide <= 0 && !lockingDark;
        return ClipRect(
          child: Stack(
            fit: StackFit.expand,
            clipBehavior: Clip.none,
            children: [
              OutputRelativeTranslation(
                key: const ValueKey<String>('unlock-desktop-stage'),
                offsetFactor: lockingDark ? Offset.zero : Offset(0, 1 - slide),
                fallbackSize: constraints.biggest,
                child: IgnorePointer(
                  ignoring: currentLockLayer != null,
                  // A window or panel behind the lock that asks for focus
                  // would otherwise take the keyboard from the unlock prompt,
                  // and the keys deniald hands the shell would reach it.
                  child: ExcludeFocus(
                    excluding: locked && currentLockLayer != null,
                    // At rest behind the lock the stage is a full output
                    // below the screen. Keep its state and layout, but do not
                    // paint or tick the wallpaper, scene and chrome nobody
                    // can see.
                    child: Offstage(
                      offstage: offstage,
                      child: TickerMode(
                        enabled: !offstage,
                        child: Stack(
                          fit: StackFit.expand,
                          children: [
                            if (currentLockLayer != null) backdrop,
                            scene,
                            chrome,
                          ],
                        ),
                      ),
                    ),
                  ),
                ),
              ),
              if (currentLockLayer != null)
                OutputRelativeTranslation(
                  key: const ValueKey<String>('unlock-lock-stage'),
                  offsetFactor: Offset(0, -slide),
                  fallbackSize: constraints.biggest,
                  // Its own scope, so the prompt's autofocus applies even
                  // when the desktop scope already holds a focused node.
                  child: FocusScope(
                    debugLabel: 'lock-screen',
                    child: currentLockLayer,
                  ),
                ),
              if (currentLockLayer != null && overLock != null) overLock!,
            ],
          ),
        );
      },
    );
  }
}
