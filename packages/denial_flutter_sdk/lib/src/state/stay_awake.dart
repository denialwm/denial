import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../platform/denial_bridge_provider.dart';

/// Whether the user keeps the screen on, unlocked and the system awake, as
/// Denial last said. It ends when the session locks or the user turns the
/// screen off, and is never saved.
final stayAwakeProvider = NotifierProvider<StayAwakeController, bool>(
  StayAwakeController.new,
);

class StayAwakeController extends Notifier<bool> {
  @override
  bool build() {
    final bridge = ref.watch(denialBridgeProvider);
    final changes = bridge.stayAwakeChanges.listen((next) => state = next);
    ref.onDispose(changes.cancel);
    return bridge.stayAwake;
  }

  void toggle() => ref.read(denialBridgeProvider).requestStayAwake(!state);
}
