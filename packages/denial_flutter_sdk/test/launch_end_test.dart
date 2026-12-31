import 'dart:typed_data';

import 'package:denial_flutter_sdk/src/platform/bridge/context.dart';
import 'package:denial_flutter_sdk/src/platform/bridge/platform_transport.dart';
import 'package:denial_flutter_sdk/src/platform/bridge/session_client.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test(
    'a launch end names its request and whether the program failed',
    () async {
      final client = BridgeSessionClient(
        BridgeContext(
          BridgePlatformTransport((_, _) => null, (_, _) {}),
          useControlSocket: false,
        ),
      );
      addTearDown(client.dispose);
      final seen = <({int requestId, bool failed})>[];
      client.launchEnds.listen(seen.add);

      // The first is what deniald's own test packs.
      Future<void> receive(List<int> packet) => client.handleLaunchEnd(
        ByteData.sublistView(Uint8List.fromList(packet)),
      );
      await receive([2, 1, 0, 0, 0, 0, 0, 0, 1]);
      await receive([3, 0, 0, 0, 0, 0, 0, 0, 0]);
      await receive([3, 0, 0, 0]);

      expect(seen, [
        (requestId: 258, failed: true),
        (requestId: 3, failed: false),
      ]);
    },
  );
}
