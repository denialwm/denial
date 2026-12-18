import 'dart:async';

import 'package:dbus/dbus.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

/// Whether the device reads the light around it, as steinerd says; a device
/// without steinerd has no light sensor to follow. Read once per use.
final lightSensorPresentProvider = FutureProvider.autoDispose<bool>((
  ref,
) async {
  final client = DBusClient.system();
  ref.onDispose(() => unawaited(client.close()));
  try {
    final value =
        await DBusRemoteObject(
              client,
              name: 'org.steinerd',
              path: DBusObjectPath('/org/steinerd'),
            )
            .getProperty('org.steinerd.Sensors1', 'HasLight')
            .timeout(const Duration(seconds: 3));
    return value is DBusBoolean && value.value;
  } on Object {
    return false;
  }
});
