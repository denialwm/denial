import 'package:flutter/gestures.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/state.dart';

import '../../state/over_lock_window.dart';
import '../../state/reference_shell_metrics.dart';
import '../back_gesture_layer.dart';
import '../liquid_pill.dart';
import '../sampled_ink.dart';

/// The window over the lock screen, with the gestures that leave it: a swipe
/// up from the pill slides it off the top.
///
/// The camera ends there and the lock screen shows again, never home; a swipe
/// in from a side does the same. A call or a ringing alarm goes on: its window
/// waits off the top while the PIN page shows, and slides back as that closes
/// ([overLockAsideProvider]).
///
/// The bottom gesture area, and over the camera the side strips, are the
/// shell's in the input layout; every other touch is the window's.
class OverLockLayer extends ConsumerStatefulWidget {
  const OverLockLayer({required this.window, required this.camera, super.key});

  final DenialWindow window;

  /// It is the lock screen's camera.
  final bool camera;

  @override
  ConsumerState<OverLockLayer> createState() => _OverLockLayerState();
}

class _OverLockLayerState extends ConsumerState<OverLockLayer>
    with TickerProviderStateMixin {
  static const double _leaveTravel = 0.14;
  static const double _flingVelocity = 700.0;

  final _offset = ValueNotifier<Offset>(Offset.zero);
  late final PillLiquid _liquid = PillLiquid(this);

  /// Carries the window home or off the top once the finger lets go.
  late final AnimationController _settle = MotionController(
    vsync: this,
    duration: Motion.scaled(const Duration(milliseconds: 240)),
  )..addListener(_syncSettle);
  double _from = 0;
  double _to = 0;
  late bool _leaving = ref.read(overLockAsideProvider);

  /// Put aside and off the top: nothing of it is drawn.
  late bool _away = _leaving;

  @override
  void dispose() {
    _settle.dispose();
    _liquid.dispose();
    _offset.dispose();
    super.dispose();
  }

  void _syncSettle() {
    final progress = Curves.easeOutCubic.transform(_settle.value);
    _offset.value = Offset(0, _from + (_to - _from) * progress);
  }

  void _start(DragStartDetails details) {
    if (!_leaving) _settle.stop();
  }

  void _update(DragUpdateDetails details, double height) {
    if (_leaving) return;
    _offset.value = Offset(
      0,
      (_offset.value.dy + details.delta.dy).clamp(-height, 0.0),
    );
  }

  void _end(double velocity, double height) {
    if (_leaving) return;
    final travel = -_offset.value.dy;
    if (velocity <= -_flingVelocity ||
        (travel >= height * _leaveTravel && velocity < _flingVelocity)) {
      _leave(height);
    } else {
      _moveTo(0);
    }
  }

  void _leave(double height) {
    if (_leaving) return;
    if (!widget.camera) {
      ref.read(overLockAsideProvider.notifier).putAside();
      return;
    }
    _leaving = true;
    _moveTo(-height).whenCompleteOrCancel(() {
      if (mounted) ref.read(lockCameraProvider.notifier).leave();
    });
  }

  void _asideChanged(bool aside, double height) {
    _leaving = aside;
    if (!aside) {
      setState(() => _away = false);
      _moveTo(0);
      return;
    }
    _moveTo(-height).whenCompleteOrCancel(() {
      if (mounted && _leaving) setState(() => _away = true);
    });
  }

  TickerFuture _moveTo(double target) {
    _from = _offset.value.dy;
    _to = target;
    if (MediaQuery.disableAnimationsOf(context)) {
      _settle.value = 1;
      _syncSettle();
      return TickerFuture.complete();
    }
    return _settle.forward(from: 0);
  }

  @override
  Widget build(BuildContext context) {
    final size = MediaQuery.sizeOf(context);
    ref.listen<bool>(
      overLockAsideProvider,
      (_, aside) => _asideChanged(aside, size.height),
    );
    final layer = Stack(
      fit: StackFit.expand,
      children: [
        CompositedTranslation(
          translation: _offset,
          devicePixelRatio: MediaQuery.devicePixelRatioOf(context),
          child: WindowContentRect(window: widget.window, active: true),
        ),
        if (widget.camera)
          MobileBackGestureLayer(onBack: () => _leave(size.height)),
        Positioned.fromRect(
          rect: ReferenceShellMetrics.gestureRect(size),
          child: Semantics(
            button: true,
            label: widget.camera
                ? context.l10n.lockCameraLeave
                : context.l10n.lockUnlock,
            onTap: () => _leave(size.height),
            child: GestureDetector(
              behavior: HitTestBehavior.opaque,
              excludeFromSemantics: true,
              dragStartBehavior: DragStartBehavior.down,
              onVerticalDragStart: _start,
              onVerticalDragUpdate: (details) => _update(details, size.height),
              onVerticalDragEnd: (details) =>
                  _end(details.velocity.pixelsPerSecond.dy, size.height),
              onVerticalDragCancel: () => _end(0, size.height),
              child: Align(
                alignment: Alignment.bottomCenter,
                child: Padding(
                  padding: const EdgeInsets.only(
                    bottom:
                        ReferenceShellMetrics.gesturePillCentre -
                        ReferenceShellMetrics.gestureBottomInset -
                        _pillBand / 2,
                  ),
                  child: SizedBox(
                    width: PillLiquid.restWidth,
                    height: _pillBand,
                    child: SampledInk(
                      columns: 3,
                      fallback: context.shellColors.gesturePill,
                      builder: (context, ink, _) => Center(
                        child: LiquidPill(liquid: _liquid, body: ink),
                      ),
                    ),
                  ),
                ),
              ),
            ),
          ),
        ),
      ],
    );
    // The PIN page has the touches as soon as the window starts to leave.
    return Offstage(
      offstage: _away,
      child: IgnorePointer(
        ignoring: ref.watch(overLockAsideProvider),
        child: layer,
      ),
    );
  }

  static const double _pillBand = 20;
}
