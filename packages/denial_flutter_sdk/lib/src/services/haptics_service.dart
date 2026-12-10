import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../platform/denial_bridge.dart';
import '../platform/denial_bridge_provider.dart';

final hapticsServiceProvider = Provider<HapticsService>((ref) {
  final service = HapticsService(ref.watch(denialBridgeProvider));
  ref.onDispose(service.dispose);
  return service;
});

/// How a haptic feels. On an actuator with stored waveforms each plays its
/// own; elsewhere all three are the same short tap.
enum HapticKind {
  /// Light: keys, detents, a limit reached.
  tick(2),

  /// A press or a confirm.
  click(1),

  /// Firm: a long press taking hold, a rejected PIN.
  heavyClick(3);

  const HapticKind(this.code);

  /// Its byte on the `denial/haptics` channel.
  final int code;
}

class HapticsService {
  HapticsService(this._bridge) {
    _clock.start();
  }

  final DenialBridge _bridge;
  final Stopwatch _clock = Stopwatch();
  int _lastPulseUs = -_minGapUs;

  static const int _minGapUs = 18000;

  void prewarm() {
    _bridge.prewarmHaptics();
  }

  /// A click: a press or a confirm.
  void pulse() => play(HapticKind.click);

  /// Light: keys, detents, a limit reached.
  void tick() => play(HapticKind.tick);

  /// Firm: a long press taking hold, a rejected PIN.
  void heavyClick() => play(HapticKind.heavyClick);

  void play(HapticKind kind) {
    final nowUs = _clock.elapsedMicroseconds;
    if (nowUs - _lastPulseUs < _minGapUs) {
      return;
    }

    _lastPulseUs = nowUs;
    _bridge.sendHaptic(kind.code);
  }

  void dispose() {
    // Native deniald owns the haptic transport.
  }
}
