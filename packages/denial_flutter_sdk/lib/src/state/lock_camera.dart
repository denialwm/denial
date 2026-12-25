import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../platform/denial_bridge_models.dart';
import '../platform/denial_bridge_provider.dart';

/// The camera over the phone's lock screen, as Denial last said.
final lockCameraProvider =
    NotifierProvider<LockCameraController, DenialLockCamera>(
      LockCameraController.new,
    );

class LockCameraController extends Notifier<DenialLockCamera> {
  @override
  DenialLockCamera build() {
    final bridge = ref.watch(denialBridgeProvider);
    final changes = bridge.lockCameraChanges.listen((next) => state = next);
    ref.onDispose(changes.cancel);
    return bridge.lockCamera;
  }

  void open() => ref.read(denialBridgeProvider).openLockCamera();

  void leave() => ref.read(denialBridgeProvider).leaveLockCamera();
}
