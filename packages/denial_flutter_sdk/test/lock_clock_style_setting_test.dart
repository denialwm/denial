import 'package:denial_flutter_sdk/settings.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('lock clock style defaults to classic and survives a save', () {
    final defaults = ShellSettings.fromJson(<String, dynamic>{});
    expect(defaults.lockScreen.clockStyle, LockClockStyle.classic);

    for (final style in LockClockStyle.values) {
      final updated = defaults.copyWith(
        lockScreen: defaults.lockScreen.copyWith(clockStyle: style),
      );
      final lockJson = updated.toJson()['lockScreen'] as Map<String, Object?>;
      expect(lockJson['clockStyle'], style.name);
      expect(
        ShellSettings.fromJson(updated.toJson()).lockScreen.clockStyle,
        style,
      );
    }

    final editorial = defaults.copyWith(
      lockScreen: defaults.lockScreen.copyWith(
        clockStyle: LockClockStyle.editorial,
      ),
    );
    expect(editorial.differenceFrom(defaults), <String, Object?>{
      'lockScreen': <String, Object?>{'clockStyle': 'editorial'},
    });

    final fallback = ShellSettings.fromJson(<String, dynamic>{
      'lockScreen': <String, dynamic>{'clockStyle': 'unknown-future-clock'},
    });
    expect(fallback.lockScreen.clockStyle, LockClockStyle.classic);
  });
}
