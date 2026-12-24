import 'dart:typed_data';

import 'package:denial_flutter_sdk/platform.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:denial_flutter_sdk/src/platform/bridge/context.dart';
import 'package:denial_flutter_sdk/src/platform/bridge/lock_camera_client.dart';
import 'package:denial_flutter_sdk/src/platform/bridge/platform_transport.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('the lock screen\'s buttons keep what the settings say', () {
    final defaults = ShellSettings.fromJson(const {}).lockScreen;
    expect(defaults.shortcutLeft, LockShortcut.flashlight);
    expect(defaults.shortcutRight, LockShortcut.camera);
    expect(defaults.cameraApp, 'org.denialwm.Camera');

    final chosen = ShellSettings.fromJson(const {
      'lockScreen': {
        'shortcutLeft': 'app:org.example.Notes',
        'shortcutRight': 'none',
        'cameraApp': 'org.example.Camera',
      },
    }).lockScreen;
    expect(chosen.shortcutLeft.app, 'org.example.Notes');
    expect(chosen.shortcutLeft, const LockShortcut.app('org.example.Notes'));
    expect(chosen.shortcutRight, LockShortcut.none);
    expect(chosen.shortcutRight.app, isNull);
    expect(chosen.toJson()['shortcutLeft'], 'app:org.example.Notes');
    expect(chosen.toJson()['shortcutRight'], 'none');
    expect(chosen.toJson()['cameraApp'], 'org.example.Camera');

    // An unknown value is the default, not an empty corner.
    final unknown = ShellSettings.fromJson(const {
      'lockScreen': {'shortcutLeft': 'app:', 'shortcutRight': 7},
    }).lockScreen;
    expect(unknown.shortcutLeft, LockShortcut.flashlight);
    expect(unknown.shortcutRight, LockShortcut.camera);
  });

  test('the camera over the lock follows Denial\'s packets', () async {
    final sent = <(String, List<int>)>[];
    final client = BridgeLockCameraClient(
      BridgeContext(
        BridgePlatformTransport((channel, message) {
          sent.add((channel, message!.buffer.asUint8List()));
          return null;
        }, (_, _) {}),
        useControlSocket: false,
      ),
    );
    addTearDown(client.dispose);
    expect(client.current, DenialLockCamera.closed);

    final seen = <DenialLockCamera>[];
    client.changes.listen(seen.add);
    await client.handleState(
      ByteData(10)
        ..setUint8(0, 2)
        ..setUint8(1, 3)
        ..setUint64(2, 70000, Endian.little),
    );
    expect(client.current.phase, DenialLockCameraPhase.showing);
    expect(client.current.request, 3);
    expect(client.current.windowId, 70000);
    // What it does not know changes nothing.
    await client.handleState(null);
    await client.handleState(ByteData(9));
    await client.handleState(ByteData(10)..setUint8(0, 9));
    expect(seen, [client.current]);

    client
      ..open()
      ..leave();
    expect(sent, [
      ('denial/lock_camera', [1]),
      ('denial/lock_camera', [2]),
    ]);
  });
}
