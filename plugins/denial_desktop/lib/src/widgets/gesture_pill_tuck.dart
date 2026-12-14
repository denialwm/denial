import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:flutter/widgets.dart';
import 'package:motor/motor.dart' as motor;

import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/rendering.dart' show CompositedTranslation;

/// Moves a gesture pill below the bottom edge while [tucked], over a
/// full-screen app, and slides it back in when a swipe brings it back, on
/// the status bar's spring. Only the pill's layer moves.
class GesturePillTuck extends StatefulWidget {
  const GesturePillTuck({
    required this.tucked,
    required this.child,
    this.lift,
    super.key,
  });

  /// Far enough to clear the pill's line and the burn-in shift.
  static const double distance = 28.0;

  final bool tucked;

  /// Another translation the pill follows as well: the home pill's lift
  /// under the finger. One layer carries both.
  final ValueListenable<Offset>? lift;
  final Widget child;

  @override
  State<GesturePillTuck> createState() => _GesturePillTuckState();
}

class _GesturePillTuckState extends State<GesturePillTuck>
    with SingleTickerProviderStateMixin {
  /// 0 in place, 1 below the edge.
  late final motor.SingleMotionController _slide;
  final _translation = ValueNotifier(Offset.zero);

  @override
  void initState() {
    super.initState();
    _slide = motor.SingleMotionController(
      motion: ShellSprings.statusBar,
      vsync: this,
      initialValue: widget.tucked ? 1 : 0,
    )..addListener(_moved);
    widget.lift?.addListener(_moved);
    _moved();
  }

  @override
  void didUpdateWidget(covariant GesturePillTuck oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.tucked != oldWidget.tucked) {
      _slide.animateTo(widget.tucked ? 1 : 0);
    }
    if (widget.lift != oldWidget.lift) {
      oldWidget.lift?.removeListener(_moved);
      widget.lift?.addListener(_moved);
      _moved();
    }
  }

  void _moved() {
    final lift = widget.lift?.value ?? Offset.zero;
    _translation.value =
        lift + Offset(0, GesturePillTuck.distance * unit(_slide.value));
  }

  @override
  void dispose() {
    widget.lift?.removeListener(_moved);
    _slide.dispose();
    _translation.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return CompositedTranslation(
      translation: _translation,
      devicePixelRatio: MediaQuery.devicePixelRatioOf(context),
      child: widget.child,
    );
  }
}
