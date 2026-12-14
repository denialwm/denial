import 'package:dbus/dbus.dart';
import 'package:test/test.dart';

import 'package:denial_flutter_sdk/src/models/power_profile.dart';
import 'package:denial_flutter_sdk/src/services/power_profiles_client.dart';

DBusValue _offer(List<String> names) => DBusArray(DBusSignature('a{sv}'), [
  for (final name in names)
    DBusDict.stringVariant({
      'Profile': DBusString(name),
      'Driver': DBusString('placeholder'),
    }),
]);

void main() {
  test('a service offering every profile keeps the full cycle', () {
    const all = [
      PowerProfile.powerSave,
      PowerProfile.balanced,
      PowerProfile.performance,
    ];
    for (final offer in [const <String>[], all]) {
      expect(PowerProfile.next(PowerProfile.powerSave, offer), 'balanced');
      expect(PowerProfile.next(PowerProfile.balanced, offer), 'performance');
      expect(PowerProfile.next(PowerProfile.performance, offer), 'power-save');
    }
  });

  test('the cycle skips a profile the service does not offer', () {
    const offer = [PowerProfile.powerSave, PowerProfile.balanced];
    expect(PowerProfile.next(PowerProfile.balanced, offer), 'power-save');
    expect(PowerProfile.next(PowerProfile.powerSave, offer), 'balanced');
  });

  test('a single offered profile stays put', () {
    expect(
      PowerProfile.next(PowerProfile.balanced, const [PowerProfile.balanced]),
      PowerProfile.balanced,
    );
  });

  test('the offer is read from the Profiles property', () {
    expect(availableProfilesFrom(_offer(['power-saver', 'balanced'])), [
      PowerProfile.powerSave,
      PowerProfile.balanced,
    ]);
    expect(
      availableProfilesFrom(_offer(['power-saver', 'turbo', 'performance'])),
      [PowerProfile.powerSave, PowerProfile.performance],
    );
    expect(availableProfilesFrom(DBusString('balanced')), isEmpty);
  });
}
