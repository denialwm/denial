import 'package:denial_desktop/src/state/reference_shell_controller.dart';
import 'package:denial_desktop/src/state/reference_shell_state.dart';
import 'package:denial_desktop/src/state/reference_shell_metrics.dart';

import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:flutter/gestures.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/rendering.dart' show BackdropSampler;
import 'package:denial_flutter_sdk/settings.dart' show shellSettingsProvider;
import 'package:denial_flutter_sdk/shell_theme.dart'
    show ShellThemeBuildContext, liquidMotionReducedOf;
import 'package:denial_flutter_sdk/system_services.dart'
    show hapticsServiceProvider;

import '../features/setup/first_user_account.dart' show firstUserHelperProvider;
import 'burn_in_shift.dart';
import 'gesture_pill_tuck.dart';
import 'liquid_pill.dart';
import 'lock/lock_screen_layer.dart' show userVerificationVisibleProvider;
import 'shade/shade_progress.dart'
    show shadeProgressProvider, shadeSheetProvider;

/// The home pill at the bottom of the screen. An upward pull arms recents,
/// with a tap of the haptic motor, and opens it on release; a fast flick
/// sends an app home or opens recents from home. A downward swipe
/// closes recents, and a horizontal swipe moves the row of apps, whose
/// release sends it to the adjacent app or back. A swipe that starts while
/// the apps still move takes them from where they are: sideways it holds
/// the row, upward it lifts the app in front as the row settles.
class BottomGestureHandle extends ConsumerStatefulWidget {
  const BottomGestureHandle({super.key});

  @override
  ConsumerState<BottomGestureHandle> createState() =>
      _BottomGestureHandleState();
}

class _BottomGestureHandleState extends ConsumerState<BottomGestureHandle>
    with SingleTickerProviderStateMixin {
  static const double _closeDistance = 72.0;
  static const double _switchDistance = 82.0;
  static const double _flickVelocity = 650.0;
  static const double _switchFlickVelocity = 720.0;
  static const double _axisLockRatio = 1.18;

  /// A faster upward fling sends an app home or opens recents from home. A
  /// slower pull arms recents after [_recentsArmFraction] of the screen and
  /// stays armed until it comes back below [_recentsDisarmFraction], so a
  /// finger resting at the threshold does not flicker it.
  static const double _homeFlickVelocity = 1100.0;
  static const double _recentsArmFraction = 0.06;
  static const double _recentsDisarmFraction = 0.045;

  /// Minimum finger travel on the pill that counts as a gesture and closes
  /// an open keyboard, even before the pan recognizer crosses its slop.
  static const double _keyboardDismissDistance = 8.0;

  // The pill follows the drag without rebuilding: its lift moves a retained
  // layer, and only a change of [_armed] rebuilds it.
  late final ValueListenable<Offset> _drag;
  final _lift = ValueNotifier(Offset.zero);
  final _armed = ValueNotifier(false);

  /// How the pill looks: liquid that follows the finger. It never decides
  /// anything about the gesture.
  late final PillLiquid _liquid = PillLiquid(this);
  bool _overviewVisible = false;
  bool _hasSwitchTarget = false;
  double _recentsArmTravel = double.infinity;
  double _recentsDisarmTravel = double.infinity;
  bool _recentsArmed = false;

  // Keep an independent velocity estimate for compositor-generated pointer
  // streams, where event coalescing can otherwise under-report a short flick.
  final Stopwatch _panClock = Stopwatch();
  VelocityTracker _panVelocity = VelocityTracker.withKind(
    PointerDeviceKind.touch,
  );
  Offset _panTravel = Offset.zero;
  int? _pointerDownId;
  Offset _pointerDownPosition = Offset.zero;
  bool _pointerDismissedKeyboard = false;

  /// The finger came down while the pill was tucked away for a full-screen
  /// app; its swipe only brings the pill back ([_revealPan]).
  bool _tuckedTouch = false;
  bool _revealPan = false;

  /// The pill's subtree, kept with its backdrop sample while the shade's
  /// fade wraps it in an [Opacity] and back out.
  final _pill = GlobalKey();

  @override
  void initState() {
    super.initState();
    _drag = ref.read(referenceShellProvider.notifier).gestureDrag
      ..addListener(_dragged);
    ref.read(hapticsServiceProvider).prewarm();
  }

  @override
  void dispose() {
    _liquid.dispose();
    _drag.removeListener(_dragged);
    _lift.dispose();
    _armed.dispose();
    super.dispose();
  }

  void _dragged() {
    final armed = _recentsArmed;
    _syncPill();
    if (_recentsArmed != armed) {
      ref.read(referenceShellProvider.notifier).armRecents(_recentsArmed);
    }
  }

  void _syncPill() {
    final drag = _drag.value;
    final lift = (-drag.dy / ReferenceShellMetrics.gesturePillLiftTravel).clamp(
      0.0,
      1.0,
    );
    _lift.value = Offset(0, -lift * 8.0);
    final up = -drag.dy;
    final recents =
        !_overviewVisible &&
        up > (_recentsArmed ? _recentsDisarmTravel : _recentsArmTravel);
    if (recents != _recentsArmed) {
      _recentsArmed = recents;
      if (recents) ref.read(hapticsServiceProvider).pulse();
    }
    _armed.value = _overviewVisible
        ? drag.dy > _closeDistance
        : recents || _horizontalSwitchArmed(drag, hasTarget: _hasSwitchTarget);
    final progress = _overviewVisible
        ? drag.dy / _closeDistance
        : [
            up / _recentsArmTravel,
            if (_hasSwitchTarget) drag.dx.abs() / _switchDistance,
          ].reduce((a, b) => a > b ? a : b);
    _liquid.arm(progress, armed: _armed.value);
  }

  @override
  Widget build(BuildContext context) {
    ref.listen<bool>(
      referenceShellProvider.select(
        (state) =>
            state.quickSettingsVisible ||
            state.lockLayerVisible ||
            state.systemOverlay != null,
      ),
      (_, hidden) {
        if (hidden) _liquid.settleNow();
      },
    );
    ref.listen<bool>(userVerificationVisibleProvider, (_, visible) {
      if (visible) _liquid.settleNow();
    });
    final shell = ref.watch(
      referenceShellProvider.select(
        (state) => (
          overviewVisible: state.overviewVisible,
          hasSwitchTarget: state.canSwitchApps,
          keyboardOpen: state.edgePanelEngaged,
          quickSettingsActive:
              state.quickSettingsEngaged || state.quickSettingsDragActive,
          covered: state.lockLayerVisible || state.systemOverlay != null,
          tucked: state.gesturePillsTucked,
        ),
      ),
    );
    final covered =
        shell.covered ||
        ref.watch(firstUserHelperProvider) != null ||
        ref.watch(userVerificationVisibleProvider);
    if (covered) {
      _tuckedTouch = false;
      _revealPan = false;
      _pointerDownId = null;
      _pointerDismissedKeyboard = false;
      return const SizedBox.shrink();
    }
    // Hidden, the pill keeps its gestures and its liquid stays still: the
    // ticker never starts for a pill nobody sees.
    final pillHidden = ref.watch(
      shellSettingsProvider.select(
        (settings) => settings.appearance.hideGesturePills,
      ),
    );
    _liquid.reduced = pillHidden || liquidMotionReducedOf(context);
    _overviewVisible = shell.overviewVisible;
    _hasSwitchTarget = shell.hasSwitchTarget;
    final size = MediaQuery.sizeOf(context);
    _recentsArmTravel = size.height * _recentsArmFraction;
    _recentsDisarmTravel = size.height * _recentsDisarmFraction;
    _syncPill();
    final controller = ref.read(referenceShellProvider.notifier);
    final shadeProgress = ref.watch(shadeProgressProvider);
    final sheet = ref.watch(shadeSheetProvider);
    final hitHeight = shell.keyboardOpen
        ? ReferenceShellMetrics.gestureKeyboardHitHeight
        : ReferenceShellMetrics.gestureHitHeight;

    return Positioned(
      left: 0,
      right: 0,
      bottom: ReferenceShellMetrics.gestureBottomInset,
      child: AnimatedBuilder(
        animation: shadeProgress,
        builder: (context, child) {
          final progress = shadeProgress.value;
          final opacity = progress <= 0.0
              ? 1.0
              : sheet
              ? (1.0 - ((progress - 0.90) / 0.08).clamp(0.0, 1.0))
              : (1.0 - (progress * 3.0).clamp(0.0, 1.0));
          // Hidden under the shade, the pill stays mounted and keeps
          // sampling what lies behind it: it comes back in that ink, not
          // the theme's colour a new sampler starts from.
          final painted = opacity >= 1.0
              ? child!
              : Opacity(opacity: opacity, child: child);
          return IgnorePointer(
            ignoring: shell.quickSettingsActive || progress > 0.05,
            child: painted,
          );
        },
        child: Center(
          key: _pill,
          child: RepaintBoundary(
            child: Listener(
              onPointerDown: (event) {
                if (ref.read(referenceShellProvider).gesturePillsTucked) {
                  _tuckedTouch = true;
                  return;
                }
                controller.holdGesturePills(true);
                if (_pointerDownId == null) {
                  _pointerDownId = event.pointer;
                  _pointerDownPosition = event.position;
                  _pointerDismissedKeyboard = false;
                }
                _liquid.touch(
                  event.localPosition.dx -
                      ReferenceShellMetrics.gestureHitWidth / 2,
                );
              },
              onPointerMove: (event) {
                if (_tuckedTouch) return;
                if (event.pointer == _pointerDownId &&
                    !_pointerDismissedKeyboard &&
                    (event.position - _pointerDownPosition).distance >=
                        _keyboardDismissDistance) {
                  _pointerDismissedKeyboard = true;
                  controller.dismissEdgePanel();
                }
              },
              // A tap, or a swipe the pan has not settled yet.
              onPointerUp: (event) {
                controller.holdGesturePills(false);
                if (_tuckedTouch) {
                  _tuckedTouch = false;
                  return;
                }
                if (event.pointer == _pointerDownId) {
                  if (!_pointerDismissedKeyboard &&
                      (event.position - _pointerDownPosition).distance >=
                          _keyboardDismissDistance) {
                    controller.dismissEdgePanel();
                  }
                  _pointerDownId = null;
                  _pointerDismissedKeyboard = false;
                }
                _liquid.release(PillRelease.settle);
              },
              onPointerCancel: (event) {
                controller.holdGesturePills(false);
                if (_tuckedTouch) {
                  _tuckedTouch = false;
                  return;
                }
                if (event.pointer == _pointerDownId) {
                  _pointerDownId = null;
                  _pointerDismissedKeyboard = false;
                }
                _liquid.release(PillRelease.settle);
              },
              child: GestureDetector(
                behavior: HitTestBehavior.opaque,
                onPanStart: (_) {
                  if (_tuckedTouch) {
                    _revealPan = true;
                    controller.revealGesturePills();
                    return;
                  }
                  _pointerDismissedKeyboard = true;
                  controller.dismissEdgePanel();
                  _beginPanTracking();
                  controller.resetGestureDrag();
                },
                onPanUpdate: (details) {
                  if (_revealPan) return;
                  _trackPan(details.delta);
                  controller.updateGestureDrag(details.delta);
                  _liquid.drag(
                    _panTravel,
                    _panVelocity.getVelocity().pixelsPerSecond.dx,
                  );
                },
                onPanCancel: () {
                  if (_revealPan) {
                    _revealPan = false;
                    return;
                  }
                  controller.resetGestureDrag();
                  _liquid.release(PillRelease.settle);
                },
                onPanEnd: (details) {
                  if (_revealPan) {
                    _revealPan = false;
                    return;
                  }
                  _handlePanEnd(controller, details);
                },
                child: SizedBox(
                  width: ReferenceShellMetrics.gestureHitWidth,
                  height: hitHeight,
                  child: pillHidden
                      ? null
                      : Align(
                          alignment: Alignment.bottomCenter,
                          child: Padding(
                            padding: const EdgeInsets.only(
                              bottom:
                                  ReferenceShellMetrics.gesturePillCentre -
                                  ReferenceShellMetrics.gestureBottomInset -
                                  _PillOverBackdrop.sampleHeight / 2,
                            ),
                            child: _PillOverBackdrop(
                              liquid: _liquid,
                              tucked: shell.tucked,
                              lift: _lift,
                            ),
                          ),
                        ),
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }

  void _handlePanEnd(
    ReferenceShellController controller,
    DragEndDetails details,
  ) {
    _panClock.stop();
    // Raw travel (not the axis-locked visual drag, which is zeroed for short
    // gestures) and the stronger of our / Flutter's velocity estimate.
    final drag = _panTravel;
    final velocity = _strongerVelocity(
      _panVelocity.getVelocity().pixelsPerSecond,
      details.velocity.pixelsPerSecond,
    );
    final acted = _resolvePan(controller, drag, velocity);
    _liquid.release(
      acted ? PillRelease.launch : PillRelease.settle,
      velocity: velocity,
    );
  }

  /// Whether the swipe did something: closed recents, moved the row, went
  /// home or opened recents.
  bool _resolvePan(
    ReferenceShellController controller,
    Offset drag,
    Offset velocity,
  ) {
    final currentState = ref.read(referenceShellProvider);

    if (currentState.overviewVisible) {
      if (drag.dy > _closeDistance || velocity.dy > _flickVelocity) {
        controller.closeOverview();
        return true;
      }
      controller.resetGestureDrag(releaseVelocity: velocity.dy);
      return false;
    }

    if (controller.holdsRow || _horizontalFlick(currentState, drag, velocity)) {
      controller.releaseRow(velocity.dx);
      return drag.dx.abs() > _switchDistance ||
          velocity.dx.abs() > _switchFlickVelocity;
    }

    // A fast up-flick sends an app home or opens recents when already home.
    // A longer pull also opens recents; smaller gestures cancel.
    final hasForeground = currentState.foregroundWindow != null;
    final armed = _recentsArmed || -drag.dy > _recentsArmTravel;
    if (currentState.launchTransitionActive) {
      if (velocity.dy < -_homeFlickVelocity || armed) {
        controller.goHome(releaseVelocity: velocity.dy);
        return true;
      }
      controller.resetGestureDrag(releaseVelocity: velocity.dy);
      return false;
    }
    if (velocity.dy < -_homeFlickVelocity) {
      if (hasForeground) {
        controller.goHome(releaseVelocity: velocity.dy);
      } else {
        controller.openOverview(releaseVelocity: velocity.dy);
      }
      return true;
    } else if (armed) {
      controller.openOverview(releaseVelocity: velocity.dy);
      return true;
    }
    controller.resetGestureDrag(releaseVelocity: velocity.dy);
    return false;
  }

  void _beginPanTracking() {
    _panTravel = Offset.zero;
    _panVelocity = VelocityTracker.withKind(PointerDeviceKind.touch);
    _panClock
      ..reset()
      ..start();
    _panVelocity.addPosition(Duration.zero, _panTravel);
  }

  void _trackPan(Offset delta) {
    _panTravel += delta;
    _panVelocity.addPosition(_panClock.elapsed, _panTravel);
  }

  /// Per-axis, keeps whichever source reports the larger magnitude, so a usable
  /// fling survives even if one estimator under-reports.
  Offset _strongerVelocity(Offset a, Offset b) {
    return Offset(
      a.dx.abs() >= b.dx.abs() ? a.dx : b.dx,
      a.dy.abs() >= b.dy.abs() ? a.dy : b.dy,
    );
  }

  bool _horizontalSwitchArmed(Offset drag, {required bool hasTarget}) {
    if (!hasTarget) {
      return false;
    }
    return drag.dx.abs() > _switchDistance &&
        drag.dx.abs() > drag.dy.abs() * _axisLockRatio;
  }

  /// A short sideways flick, too quick for the axis to lock, still switches.
  bool _horizontalFlick(
    ReferenceShellState state,
    Offset drag,
    Offset velocity,
  ) {
    if (state.launchTransitionActive ||
        velocity.dx.abs() <= _switchFlickVelocity) {
      return false;
    }
    return drag.dx.abs() > drag.dy.abs() * _axisLockRatio ||
        velocity.dx.abs() > velocity.dy.abs() * _axisLockRatio;
  }
}

/// The pill, light over a dark backdrop and dark over a bright one, by what
/// Denial composites behind it (`BackdropSampler`): the windows and the
/// wallpaper below it, never itself. It keeps the theme's colour until a
/// sample comes, and where nothing lies behind it. The sampled band is the
/// pill's resting place, a little taller than the pill, in three parts, so
/// the worst of them sets the colour.
class _PillOverBackdrop extends StatefulWidget {
  const _PillOverBackdrop({
    required this.liquid,
    required this.tucked,
    required this.lift,
  });

  /// The sampled band's height, centred on the pill.
  static const double sampleHeight = 20;

  static const Color _light = Color(0xeef4f4f6);
  static const Color _dark = Color(0xdf1b1b21);

  final PillLiquid liquid;
  final bool tucked;
  final ValueListenable<Offset> lift;

  @override
  State<_PillOverBackdrop> createState() => _PillOverBackdropState();
}

class _PillOverBackdropState extends State<_PillOverBackdrop> {
  /// The ink picked last, so a backdrop near the middle keeps it.
  Color? _ink;

  @override
  Widget build(BuildContext context) {
    return SizedBox(
      width: PillLiquid.restWidth,
      height: _PillOverBackdrop.sampleHeight,
      child: BackdropSampler(
        columns: 3,
        builder: (context, sample, pill) {
          final ink = sample?.inkFor(
            light: _PillOverBackdrop._light,
            dark: _PillOverBackdrop._dark,
            current: _ink,
          );
          _ink = ink;
          // The tween needs a colour to end on: the theme's without a sample.
          return TweenAnimationBuilder<Color?>(
            tween: ColorTween(end: ink ?? context.shellColors.gesturePill),
            duration: const Duration(milliseconds: 220),
            curve: Curves.easeOut,
            builder: (context, body, _) => Center(
              child: BurnInShift(
                child: GesturePillTuck(
                  tucked: widget.tucked,
                  lift: widget.lift,
                  child: LiquidPill(liquid: widget.liquid, body: body),
                ),
              ),
            ),
          );
        },
      ),
    );
  }
}
