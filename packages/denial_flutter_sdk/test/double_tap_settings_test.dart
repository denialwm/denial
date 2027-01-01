import 'package:denial_flutter_sdk/src/settings/shell_settings.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('both double taps default on and survive a save', () {
    final settings = ShellSettings.fromJson(<String, dynamic>{});
    expect(settings.power.doubleTapToWake, isTrue);
    expect(settings.power.doubleTapToSleep, isTrue);

    final wakeOff = settings.copyWith(
      power: settings.power.copyWith(doubleTapToWake: false),
    );
    expect(wakeOff.differenceFrom(settings), <String, Object?>{
      'power': <String, Object?>{'doubleTapToWake': false},
    });
    final sleepOff = settings.copyWith(
      power: settings.power.copyWith(doubleTapToSleep: false),
    );
    expect(sleepOff.differenceFrom(settings), <String, Object?>{
      'power': <String, Object?>{'doubleTapToSleep': false},
    });
    final loaded = ShellSettings.fromJson(<String, dynamic>{
      'power': <String, dynamic>{
        'doubleTapToWake': false,
        'doubleTapToSleep': false,
      },
    });
    expect(loaded.power.doubleTapToWake, isFalse);
    expect(loaded.power.doubleTapToSleep, isFalse);
  });
}
