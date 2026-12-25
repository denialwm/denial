import 'package:flutter/gestures.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/state.dart';

import '../../state/reference_shell_metrics.dart';
import '../back_gesture_layer.dart';
import '../liquid_pill.dart';
import '../sampled_ink.dart';

/// The camera's window over the lock screen, with the gestures that leave
/// it: a swipe up from the pill or in from a side slides it off the top and
/// shows the lock screen again, never home.
///
/// The bottom gesture area and the side strips are the shell's in the input
/// layout; every other touch is the camera's.
class LockCameraLayer extends ConsumerStatefulWidget {
  const LockCameraLayer({required this.window, super.key});

  final DenialWindow window;

  @override
  ConsumerState<LockCameraLayer> createState() => _LockCameraLayerState();
}

class _LockCameraLayerState extends ConsumerState<LockCameraLayer>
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
  bool _leaving = false;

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
    _leaving = true;
    _moveTo(-height).whenCompleteOrCancel(() {
      if (mounted) ref.read(lockCameraProvider.notifier).leave();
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
    return Stack(
      fit: StackFit.expand,
      children: [
        CompositedTranslation(
          translation: _offset,
          devicePixelRatio: MediaQuery.devicePixelRatioOf(context),
          child: WindowContentRect(window: widget.window, active: true),
        ),
        MobileBackGestureLayer(onBack: () => _leave(size.height)),
        Positioned.fromRect(
          rect: ReferenceShellMetrics.gestureRect(size),
          child: Semantics(
            button: true,
            label: context.l10n.lockCameraLeave,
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
  }

  static const double _pillBand = 20;
}
