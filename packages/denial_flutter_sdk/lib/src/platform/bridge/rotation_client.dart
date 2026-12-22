import 'dart:async';
import 'dart:typed_data';

import 'context.dart';

/// The turn a rotation lock keeps back while the device is held another way.
final class BridgeRotationClient {
  BridgeRotationClient(this._context);

  static const offerChannel = 'denial/rotation_offer';
  static const _acceptChannel = 'denial/rotation_accept';

  final BridgeContext _context;
  final _offers = StreamController<int>.broadcast(sync: true);

  Stream<int> get offers => _offers.stream;

  Future<ByteData?> handleOffer(ByteData? packet) async {
    if (packet != null && packet.lengthInBytes == 1 && !_offers.isClosed) {
      _offers.add(packet.getUint8(0) & 3);
    }
    return null;
  }

  void accept(int turns) {
    _context.platform
        .send(_acceptChannel, ByteData(1)..setUint8(0, turns))
        ?.catchError((Object _) => null);
  }

  void dispose() => unawaited(_offers.close());
}
