import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:denial_flutter_sdk/src/platform/system_control_protocol.dart';
import 'package:denial_flutter_sdk/src/platform/bridge/control_client.dart';
import 'package:denial_flutter_sdk/src/platform/bridge/platform_transport.dart';
import 'package:test/test.dart';

void main() {
  test('flashlight packets carry availability, power, and brightness', () {
    expect(SystemControlProtocol.readFlashlight().buffer.asUint8List(), [0]);
    expect(
      SystemControlProtocol.setFlashlight(
        on: true,
        percent: 65,
      ).buffer.asUint8List(),
      [1, 1, 65],
    );
    expect(
      SystemControlProtocol.setFlashlight(on: false).buffer.asUint8List(),
      [1, 0, 0],
    );
    expect(SystemControlProtocol.toggleFlashlight().buffer.asUint8List(), [2]);
    final packet = ByteData(3)
      ..setUint8(0, 1)
      ..setUint8(1, 1)
      ..setUint8(2, 40);
    expect(SystemControlProtocol.decodeFlashlight(packet), (
      available: true,
      on: true,
      level: 0.4,
    ));
    expect(SystemControlProtocol.decodeFlashlight(ByteData(2)), isNull);
  });

  test('call volume packets carry the actual hardware steps', () {
    final packet = ByteData(12)
      ..setUint32(0, 4, Endian.little)
      ..setUint32(4, 5, Endian.little)
      ..setUint32(8, 9, Endian.little);
    expect(SystemControlProtocol.decodeCallVolume(packet), (
      previous: 4,
      step: 5,
      maximum: 9,
    ));
    expect(SystemControlProtocol.decodeCallVolume(ByteData(11)), isNull);
    expect(SystemControlProtocol.decodeCallVolume(ByteData(12)), isNull);
    packet.setUint32(4, 10, Endian.little);
    expect(SystemControlProtocol.decodeCallVolume(packet), isNull);
    expect(SystemControlProtocol.setCallVolume(257).buffer.asUint8List(), [
      6,
      1,
      1,
      0,
      0,
    ]);
    final snapshot = ByteData(9)
      ..setUint8(0, 1)
      ..setUint32(1, 5, Endian.little)
      ..setUint32(5, 9, Endian.little);
    expect(SystemControlProtocol.decodeCallVolumeSnapshot(snapshot), (
      available: true,
      step: 5,
      maximum: 9,
    ));
    expect(SystemControlProtocol.decodeCallVolumeSnapshot(ByteData(9)), (
      available: false,
      step: 0,
      maximum: 0,
    ));
    expect(SystemControlProtocol.decodeCallVolumeSnapshot(ByteData(8)), isNull);
    snapshot.setUint32(1, 10, Endian.little);
    expect(SystemControlProtocol.decodeCallVolumeSnapshot(snapshot), isNull);
    expect(SystemControlProtocol.readCallVolume().buffer.asUint8List(), [13]);
    expect(SystemControlProtocol.setAnyCallVolume(257).buffer.asUint8List(), [
      14,
      1,
      1,
      0,
      0,
    ]);
  });

  test('ring volume packets carry previous and applied percents', () {
    final packet = ByteData(2)
      ..setUint8(0, 80)
      ..setUint8(1, 65);
    expect(SystemControlProtocol.decodeRingVolume(packet), (
      previous: 0.8,
      level: 0.65,
    ));
    expect(SystemControlProtocol.decodeRingVolume(ByteData(1)), isNull);
    expect(
      SystemControlProtocol.decodeRingVolume(
        ByteData(2)
          ..setUint8(0, 80)
          ..setUint8(1, 101),
      ),
      isNull,
    );
    expect(SystemControlProtocol.setRingVolume(75).buffer.asUint8List(), [
      12,
      75,
    ]);
    expect(SystemControlProtocol.setRingVolume(150).buffer.asUint8List(), [
      12,
      100,
    ]);
    expect(SystemControlProtocol.setAlarmVolume(40).buffer.asUint8List(), [
      15,
      40,
    ]);
  });

  test('native replies are available without a window subscription', () async {
    final handlers = <String, BridgeMessageHandler?>{};
    final reply = Completer<int>();
    final transport = BridgePlatformTransport((_, packet) async {
      await handlers['native/replies']!(packet);
      return null;
    }, (channel, handler) => handlers[channel] = handler);
    addTearDown(transport.dispose);
    transport.bind({
      'native/replies': (packet) async {
        reply.complete(packet!.getUint32(0));
        return null;
      },
    });

    final id = transport.nextRequestId();
    await transport.send('native/requests', ByteData(4)..setUint32(0, id));
    expect(await reply.future, id);
  });

  test(
    'disposal detaches channels and blocks retained native callbacks',
    () async {
      final handlers = <String, BridgeMessageHandler?>{};
      final detached = <String>[];
      var sent = 0;
      var received = 0;
      final transport = BridgePlatformTransport(
        (_, _) async {
          sent++;
          return null;
        },
        (channel, handler) {
          handlers[channel] = handler;
          if (handler == null) detached.add(channel);
        },
      );
      transport.bind({
        for (final channel in ['wire', 'audio'])
          channel: (_) async {
            received++;
            return null;
          },
      });
      final queuedCallback = handlers['wire']!;
      await queuedCallback(null);
      await transport.send('requests', null);

      transport.dispose();
      transport.dispose();
      await queuedCallback(null);
      await transport.send('requests', null);
      expect(detached, ['wire', 'audio']);
      expect(handlers.values, everyElement(isNull));
      expect(received, 1);
      expect(sent, 1);
      expect(transport.nextRequestId, throwsStateError);
    },
  );

  test(
    'socket RPC shares request IDs and rejects mismatched responses',
    () async {
      final directory = await Directory.systemTemp.createTemp('denial-bridge-');
      addTearDown(() => directory.delete(recursive: true));
      final path = '${directory.path}/control.sock';
      final server = await ServerSocket.bind(
        InternetAddress(path, type: InternetAddressType.unix),
        0,
      );
      addTearDown(server.close);
      final requests = <Map<String, dynamic>>[];
      final handlers = <Future<void>>[];
      final subscription = server.listen((socket) {
        handlers.add(() async {
          try {
            final line = await socket
                .cast<List<int>>()
                .transform(utf8.decoder)
                .transform(const LineSplitter())
                .first;
            final request = jsonDecode(line) as Map<String, dynamic>;
            requests.add(request);
            socket.write(
              jsonEncode({
                'version': 1,
                'id': request['id'] + (requests.length == 2 ? 1 : 0),
                'ok': true,
                'result': {'serial': 9},
              }),
            );
            await socket.flush();
          } finally {
            await socket.close();
          }
        }());
      });
      addTearDown(() async {
        await subscription.cancel();
        await Future.wait(handlers);
      });
      final transport = BridgePlatformTransport(
        (_, _) async => null,
        (_, _) {},
      );
      addTearDown(transport.dispose);
      final control = BridgeControlClient(transport, controlSocketPath: path);
      final platformId = transport.nextRequestId();

      expect(await control.request('outputs.get'), {'serial': 9});
      expect(requests.single['id'], platformId + 1);
      expect(requests.single['method'], 'outputs.get');
      await expectLater(
        control.request('outputs.get'),
        throwsA(
          isA<DenialOutputControlException>().having(
            (error) => error.code,
            'code',
            'invalid_response',
          ),
        ),
      );
      expect(transport.nextRequestId(), platformId + 3);
    },
  );
}
