import 'dart:async';

import 'package:flutter/widgets.dart';
import 'package:denial_flutter_sdk/rendering.dart' show CompositedTranslation;

/// OLED burn-in protection for chrome that stays lit in one place, such as
/// the status row and the gesture pill.
///
/// Every [step] the child moves to the next of nine spots on a spiral, two
/// physical pixels apart, as Android moves its own bars. Each instance
/// follows the wall clock, so everything wrapped moves together. Only the
/// child's layer moves: nothing repaints, and a timer wakes the shell once
/// per step.
class BurnInShift extends StatefulWidget {
  const BurnInShift({super.key, required this.child});

  final Widget child;

  static const Duration step = Duration(minutes: 2);

  /// Distance between neighbouring spots, in physical pixels.
  static const double pixels = 2;

  static const List<Offset> _spiral = <Offset>[
    Offset(0, 0),
    Offset(1, 0),
    Offset(1, 1),
    Offset(0, 1),
    Offset(-1, 1),
    Offset(-1, 0),
    Offset(-1, -1),
    Offset(0, -1),
    Offset(1, -1),
  ];

  /// Where the chrome sits at [time], in physical pixels.
  static Offset at(DateTime time) {
    final index =
        (time.millisecondsSinceEpoch ~/ step.inMilliseconds) % _spiral.length;
    return _spiral[index] * pixels;
  }

  @override
  State<BurnInShift> createState() => _BurnInShiftState();
}

class _BurnInShiftState extends State<BurnInShift> {
  final ValueNotifier<Offset> _translation = ValueNotifier(Offset.zero);
  Timer? _timer;
  double _devicePixelRatio = 1;

  @override
  void initState() {
    super.initState();
    _schedule();
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _devicePixelRatio = MediaQuery.devicePixelRatioOf(context);
    _move();
  }

  void _move() {
    _translation.value = BurnInShift.at(DateTime.now()) / _devicePixelRatio;
  }

  void _schedule() {
    final period = BurnInShift.step.inMilliseconds;
    final left = period - DateTime.now().millisecondsSinceEpoch % period;
    _timer = Timer(Duration(milliseconds: left), () {
      _move();
      _schedule();
    });
  }

  @override
  void dispose() {
    _timer?.cancel();
    _translation.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return CompositedTranslation(
      translation: _translation,
      devicePixelRatio: _devicePixelRatio,
      child: widget.child,
    );
  }
}
