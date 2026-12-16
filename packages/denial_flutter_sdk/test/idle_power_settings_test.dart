// Execution requires explicitly authorized Flutter development-engine testing.
import 'package:denial_flutter_sdk/models.dart' show IdleSleep, SuspendMode;
import 'package:denial_flutter_sdk/settings.dart';
import 'package:test/test.dart';

void main() {
  test('suspend mode defaults to systemDefault so kernel mem_sleep wins', () {
    expect(const ShellPowerSettings().suspendMode, SuspendMode.systemDefault);
    expect(
      ShellSettings.fromJson(<String, dynamic>{}).power.suspendMode,
      SuspendMode.systemDefault,
    );
  });

  test('battery values follow the plugged-in ones until set', () {
    final power = ShellSettings.fromJson({
      'power': {
        'idleDpmsTimeoutSeconds': 300,
        'idleSuspendTimeoutSeconds': 900,
        'idleSleep': 'suspendThenHibernate',
      },
    }).power;
    expect(power.idleSleep, IdleSleep.suspendThenHibernate);
    final ac = power.idleTimeouts(onBattery: false);
    final battery = power.idleTimeouts(onBattery: true);
    expect(battery.dpmsTimeoutSeconds, ac.dpmsTimeoutSeconds);
    expect(battery.suspendTimeoutSeconds, ac.suspendTimeoutSeconds);
    expect(battery.suspendEnabled, ac.suspendEnabled);
  });

  test('battery values apply only on battery and keep the order', () {
    final power = ShellSettings.fromJson({
      'power': {
        'idleLockTimeoutSeconds': 960,
        'idleDpmsTimeoutSeconds': 900,
        'idleSuspendTimeoutSeconds': 1800,
        'onBattery': {
          'idleDpmsTimeoutSeconds': 120,
          'idleSuspendEnabled': true,
          'idleSuspendTimeoutSeconds': 60,
        },
      },
    }).power;
    final battery = power.idleTimeouts(onBattery: true);
    expect(battery.dpmsTimeoutSeconds, 120);
    // Sleep never comes before the screen goes off; the lock never after.
    expect(battery.suspendTimeoutSeconds, 120);
    expect(battery.lockTimeoutSeconds, 120);
    expect(battery.suspendEnabled, isTrue);
    final ac = power.idleTimeouts(onBattery: false);
    expect(ac.dpmsTimeoutSeconds, 900);
    expect(ac.suspendTimeoutSeconds, 1800);
    expect(ac.lockTimeoutSeconds, 960);
  });

  test('battery values round-trip through the document', () {
    final power = ShellSettings.fromJson({
      'power': {
        'onBattery': {'idleDpmsEnabled': false},
      },
    }).power;
    final again = ShellSettings.fromJson({
      'power': const ShellSettings().copyWith(power: power).toJson()['power'],
    }).power;
    expect(again.onBattery, power.onBattery);
    expect(again.onBattery.idleDpmsTimeoutSeconds, isNull);
  });
}
