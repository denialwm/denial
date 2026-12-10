import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('weather settings default to off and round-trip cleanly', () {
    final defaults = ShellSettings.fromJson(<String, dynamic>{});
    expect(defaults.weather.mode, ShellWeatherMode.off);
    expect(defaults.weather.country, isEmpty);
    expect(defaults.weather.city, isEmpty);
    expect(
      defaults.localization.temperatureUnit,
      ShellTemperatureUnit.celsius,
    );

    final updated = defaults.copyWith(
      localization: defaults.localization.copyWith(
        temperatureUnit: ShellTemperatureUnit.fahrenheit,
      ),
      weather: const ShellWeatherSettings(
        mode: ShellWeatherMode.manual,
        country: 'IT',
        city: 'Rome',
      ),
    );
    expect(updated.differenceFrom(defaults), <String, Object?>{
      'localization': <String, Object?>{'temperatureUnit': 'fahrenheit'},
      'weather': <String, Object?>{
        'mode': 'manual',
        'country': 'IT',
        'city': 'Rome',
      },
    });

    final decoded = ShellSettings.fromJson(updated.toJson());
    expect(decoded.localization.temperatureUnit, ShellTemperatureUnit.fahrenheit);
    expect(decoded.weather.mode, ShellWeatherMode.manual);
    expect(decoded.weather.country, 'IT');
    expect(decoded.weather.city, 'Rome');
  });

  test('HomeWeatherInfo converts units and formats dashes when off', () {
    final snapshot = ShellWeatherSnapshot.fromJson(<String, dynamic>{
      'available': true,
      'temperature_c': 20.4,
      'condition': 'partly-cloudy',
      'is_day': false,
      'location': 'Rome',
      'updated_at': 1796000000,
      'provider_name': 'Open-Meteo',
    });
    expect(snapshot.available, isTrue);
    expect(snapshot.condition, ShellWeatherCondition.partlyCloudy);
    expect(snapshot.isDay, isFalse);

    final celsius = HomeWeatherInfo.fromShell(
      snapshot,
      unit: ShellTemperatureUnit.celsius,
    );
    expect(celsius.temperatureDigits, '20');
    expect(celsius.formattedTemperature, '20 °C');
    expect(celsius.location, 'Rome');

    final fahrenheit = HomeWeatherInfo.fromShell(
      snapshot,
      unit: ShellTemperatureUnit.fahrenheit,
    );
    expect(fahrenheit.temperatureDigits, '69');
    expect(fahrenheit.formattedTemperature, '69 °F');

    final offF = HomeWeatherInfo.fromShell(
      ShellWeatherSnapshot.unavailable,
      unit: ShellTemperatureUnit.fahrenheit,
    );
    expect(offF.available, isFalse);
    expect(offF.temperatureDigits, '-');
    expect(offF.formattedTemperature, '- °F');
  });
}
