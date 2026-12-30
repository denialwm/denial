import 'dart:io';

import 'package:dbus/dbus.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';

/// The Clock app's service, as far as the next alarm goes.
class _Clock extends DBusObject {
  _Clock(this.next) : super(DBusObjectPath('/org/denialwm/Clock1'));

  int next;

  Future<void> move(int seconds) {
    next = seconds;
    return emitPropertiesChanged(
      'org.denialwm.Clock1',
      changedProperties: {'NextAlarm': DBusInt64(seconds)},
    );
  }

  @override
  Future<DBusMethodResponse> getProperty(String interface, String name) async =>
      name == 'NextAlarm'
      ? DBusGetPropertyResponse(DBusInt64(next))
      : DBusMethodErrorResponse.unknownProperty();
}

void main() {
  test('the next alarm follows the Clock service', () async {
    final server = DBusServer();
    final address = await server.listenAddress(
      DBusAddress.unix(dir: Directory.systemTemp),
    );
    addTearDown(server.close);

    Future<(DBusClient, _Clock)> start(int next) async {
      final service = DBusClient(address);
      final clock = _Clock(next);
      await service.registerObject(clock);
      await service.requestName('org.denialwm.Clock1');
      return (service, clock);
    }

    final (service, clock) = await start(1798700400);
    final bus = DBusClient(address);
    addTearDown(bus.close);
    final container = ProviderContainer(
      overrides: [clockServiceBusProvider.overrideWithValue(bus)],
    );
    addTearDown(container.dispose);
    container.listen(nextAlarmProvider, (_, _) {});

    Future<void> shows(int? seconds) async {
      final expected = seconds == null
          ? null
          : DateTime.fromMillisecondsSinceEpoch(seconds * 1000);
      for (var tries = 0; tries < 100; tries += 1) {
        if (container.read(nextAlarmProvider) == expected) return;
        await Future<void>.delayed(const Duration(milliseconds: 10));
      }
      fail('shows ${container.read(nextAlarmProvider)}, not $expected');
    }

    await shows(1798700400);
    await clock.move(1798704000);
    await shows(1798704000);
    await clock.move(0);
    await shows(null);
    await clock.move(1798704000);
    await shows(1798704000);

    // The service goes, and its alarm with it, until one starts again.
    await service.close();
    await shows(null);
    final (restarted, _) = await start(1798707600);
    addTearDown(restarted.close);
    await shows(1798707600);
  });
}
