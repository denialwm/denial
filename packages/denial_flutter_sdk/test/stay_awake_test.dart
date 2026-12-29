import 'dart:typed_data';

import 'package:denial_flutter_sdk/src/platform/bridge/context.dart';
import 'package:denial_flutter_sdk/src/platform/bridge/platform_transport.dart';
import 'package:denial_flutter_sdk/src/platform/bridge/session_client.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('stay awake is what Denial says, not what the shell asked', () async {
    final sent = <List<Object>>[];
    final client = BridgeSessionClient(
      BridgeContext(
        BridgePlatformTransport((channel, message) {
          sent.add([channel, ...message!.buffer.asUint8List()]);
          return null;
        }, (_, _) {}),
        useControlSocket: false,
      ),
    );
    addTearDown(client.dispose);
    final seen = <bool>[];
    client.stayAwakeChanges.listen(seen.add);

    client.requestStayAwake(true);
    expect(client.stayAwake, isFalse);
    await client.handleStayAwake(ByteData(1)..setUint8(0, 1));
    expect(client.stayAwake, isTrue);
    // The session locked.
    await client.handleStayAwake(ByteData(1));
    expect(client.stayAwake, isFalse);
    client.requestStayAwake(false);

    expect(seen, [true, false]);
    expect(sent, [
      ['denial/stay_awake', 1],
      ['denial/stay_awake', 0],
    ]);
  });
}
