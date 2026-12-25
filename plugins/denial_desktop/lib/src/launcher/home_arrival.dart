import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/theme_engine.dart' show HomeArrivalMotion;
import 'package:flutter/foundation.dart';
import 'package:flutter/scheduler.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

final homeArrivalProvider = Provider<HomeArrival>((ref) {
  final arrival = HomeArrival();
  ref.onDispose(arrival.dispose);
  return arrival;
});

/// What is on home coming to its places after an unlock, as a
/// [HomeArrivalMotion] moves it. Listeners hear of every step, and once more
/// when it is over.
class HomeArrival extends ChangeNotifier implements TickerProvider {
  /// The longest it may take, whatever the motion says.
  static const Duration longest = Duration(seconds: 5);

  /// What is left of it once a finger touches home.
  static const Duration _hurried = Duration(milliseconds: 160);

  late final _controller = MotionController(vsync: this, value: 1)
    ..addListener(notifyListeners);
  HomeArrivalMotion? _motion;

  /// The motion while home arrives; null while everything is in its place.
  HomeArrivalMotion? get motion => _motion;

  /// From 0 at the unlock to 1.
  double get time => _controller.value;

  void start(HomeArrivalMotion motion) {
    final duration = motion.duration;
    if (duration <= Duration.zero) return finish();
    _motion = motion;
    _controller
      ..duration = Motion.scaled(duration > longest ? longest : duration)
      ..forward(from: 0).whenComplete(finish);
  }

  /// A finger is on home: what is still on its way is there at once.
  void hurry() {
    final duration = _controller.duration;
    if (_motion == null || duration == null) return;
    final left = duration * (1 - _controller.value);
    if (left <= _hurried) return;
    _controller.animateTo(1, duration: _hurried).whenComplete(finish);
  }

  /// Everything is in its place now.
  void finish() {
    if (_motion == null) return;
    _motion = null;
    _controller.value = 1;
  }

  /// Home's own tickers stand still behind the lock screen.
  @override
  Ticker createTicker(TickerCallback onTick) => Ticker(onTick);

  @override
  void dispose() {
    _controller.dispose();
    super.dispose();
  }
}
