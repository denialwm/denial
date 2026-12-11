import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../platform/denial_bridge.dart';
import '../platform/denial_bridge_provider.dart';

final flashlightServiceProvider = Provider<FlashlightService>((ref) {
  return FlashlightService(ref.watch(denialBridgeProvider));
});

/// Reads and controls the device's camera flash LED in torch mode through
/// compositor-owned hardware providers.
class FlashlightService {
  const FlashlightService(this._bridge);

  final DenialBridge _bridge;

  Stream<DenialFlashlightState> get states => _bridge.flashlightStates;

  Future<DenialFlashlightState?> read() => _bridge.readFlashlight();

  void toggle() {
    _bridge.toggleFlashlight();
  }

  void apply({required bool on, double? level}) {
    _bridge.setFlashlight(on: on, level: level);
  }
}
