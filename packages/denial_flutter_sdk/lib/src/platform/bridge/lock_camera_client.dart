import 'dart:async';
import 'dart:typed_data';

import '../denial_bridge_models.dart';
import 'context.dart';

/// The camera over the phone's lock screen. The shell only asks: Denial
/// decides whether it shows, and says so here.
final class BridgeLockCameraClient {
  BridgeLockCameraClient(this._context);

  static const stateChannel = 'denial/lock_camera_state';
  static const _requestChannel = 'denial/lock_camera';
  static const _open = 1;
  static const _leave = 2;

  final BridgeContext _context;
  final _changes = StreamController<DenialLockCamera>.broadcast(sync: true);

  Stream<DenialLockCamera> get changes => _changes.stream;

  DenialLockCamera get current => _current;
  DenialLockCamera _current = DenialLockCamera.closed;

  /// A phase byte, the number of the request, and the window's id.
  Future<ByteData?> handleState(ByteData? packet) async {
    if (packet == null || packet.lengthInBytes != 10 || _changes.isClosed) {
      return null;
    }
    final phase = packet.getUint8(0);
    if (phase >= DenialLockCameraPhase.values.length) return null;
    _current = DenialLockCamera(
      phase: DenialLockCameraPhase.values[phase],
      request: packet.getUint8(1),
      windowId: packet.getUint64(2, Endian.little),
    );
    _changes.add(_current);
    return null;
  }

  void open() => _send(_open);

  void leave() => _send(_leave);

  void _send(int request) {
    _context.platform
        .send(_requestChannel, ByteData(1)..setUint8(0, request))
        ?.catchError((Object _) => null);
  }

  void dispose() => unawaited(_changes.close());
}
