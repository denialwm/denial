import 'package:dbus/dbus.dart';
import 'package:test/test.dart';

import 'package:denial_flutter_sdk/src/services/bluetooth_backend.dart';

const _adapter = '/org/bluez/hci0';

BluetoothDeviceInfo device({String? alias, String? name}) {
  final snapshot = buildBluetoothSnapshot({
    DBusObjectPath(_adapter): {
      'org.bluez.Adapter1': {'Powered': const DBusBoolean(true)},
    },
    DBusObjectPath('$_adapter/dev_AA_BB_CC_DD_EE_FF'): {
      'org.bluez.Device1': {
        'Adapter': DBusObjectPath(_adapter),
        'Address': const DBusString('AA:BB:CC:DD:EE:FF'),
        'Alias': ?alias == null ? null : DBusString(alias),
        'Name': ?name == null ? null : DBusString(name),
      },
    },
  });
  return snapshot.devices.single;
}

void main() {
  test('a device known only by its address is unnamed', () {
    final bare = device(alias: 'AA-BB-CC-DD-EE-FF');
    expect(bare.named, isFalse);
    expect(bare.name, 'AA:BB:CC:DD:EE:FF');
    expect(device(alias: ' aa:bb:cc:dd:ee:ff ').named, isFalse);
    expect(device(alias: '   ').named, isFalse);
    expect(device().named, isFalse);
  });

  test('a readable name wins over an address-shaped alias', () {
    final headset = device(alias: 'AA-BB-CC-DD-EE-FF', name: 'Headset');
    expect(headset.named, isTrue);
    expect(headset.name, 'Headset');
    expect(device(alias: 'Kitchen', name: 'Headset').name, 'Kitchen');
  });
}
