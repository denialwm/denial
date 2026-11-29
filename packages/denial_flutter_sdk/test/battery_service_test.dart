import 'dart:io';

import 'package:test/test.dart';

import 'package:denial_flutter_sdk/src/services/battery_service.dart';

void main() {
  late Directory root;

  setUp(() => root = Directory.systemTemp.createTempSync('power_supply'));
  tearDown(() => root.deleteSync(recursive: true));

  void supply(String name, Map<String, String> attributes) {
    final directory = Directory('${root.path}/$name')..createSync();
    for (final MapEntry(:key, :value) in attributes.entries) {
      File('${directory.path}/$key').writeAsStringSync('$value\n');
    }
  }

  BatteryService service() => BatteryService(powerSupplyRoot: root.path);

  test('a mouse battery alone is no system battery', () async {
    supply('hidpp_battery_0', {
      'type': 'Battery',
      'scope': 'Device',
      'capacity': '40',
    });

    expect((await service().read()).capacity, isNull);
  });

  test('a mouse battery does not mix into the system battery', () async {
    supply('BAT0', {'type': 'Battery', 'capacity': '80', 'present': '1'});
    supply('hidpp_battery_0', {
      'type': 'Battery',
      'scope': 'Device',
      'capacity': '10',
    });

    expect((await service().read()).capacity, 80);
  });

  test('a battery with scope System counts', () async {
    supply('BAT1', {'type': 'Battery', 'scope': 'System', 'capacity': '55'});

    expect((await service().read()).capacity, 55);
  });

  test('a battery plugged in and not charging is held', () async {
    supply('battery', {
      'type': 'Battery',
      'capacity': '45',
      'status': 'Not charging',
    });

    final status = await service().read();
    expect(status.held, isTrue);
    expect(status.charging, isFalse);
  });

  test('a battery charging is not held', () async {
    supply('battery', {
      'type': 'Battery',
      'capacity': '45',
      'status': 'Charging',
    });

    expect((await service().read()).held, isFalse);
  });
}
