import 'package:denial_flutter_sdk/state.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('AirplaneModeState encodes and decodes persisted values', () {
    const original = AirplaneModeState(
      enabled: true,
      busy: true,
      restoreWifi: true,
      restoreBluetooth: false,
    );

    final decoded = AirplaneModeState.decode(original.encode());
    expect(decoded, isNotNull);
    expect(decoded!.enabled, isTrue);
    expect(decoded.busy, isFalse);
    expect(decoded.restoreWifi, isTrue);
    expect(decoded.restoreBluetooth, isFalse);
  });

  test('AirplaneModeState.decode ignores malformed or missing values', () {
    expect(AirplaneModeState.decode(null), isNull);
    expect(AirplaneModeState.decode(''), isNull);
    expect(AirplaneModeState.decode(42), isNull);
    expect(AirplaneModeState.decode('{bad json'), isNull);
    expect(AirplaneModeState.decode('[]'), isNull);
    expect(AirplaneModeState.decode('{}'), isNull);
    expect(AirplaneModeState.decode('{"enabled":"yes"}'), isNull);

    final minimal = AirplaneModeState.decode('{"enabled":false}');
    expect(minimal, isNotNull);
    expect(minimal!.enabled, isFalse);
    expect(minimal.restoreWifi, isFalse);
    expect(minimal.restoreBluetooth, isFalse);
  });
}
