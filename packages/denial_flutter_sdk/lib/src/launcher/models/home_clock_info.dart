import 'dart:io';

import '../../models/shell_power_status.dart';
import '../../platform/bridge/weather_client.dart';
import '../../settings/shell_settings.dart';

class HomeWeatherInfo {
  const HomeWeatherInfo({
    this.available = false,
    this.temperatureC,
    this.condition = ShellWeatherCondition.unknown,
    this.isDay = true,
    this.location = '',
    this.unit = ShellTemperatureUnit.celsius,
  });

  static const unavailable = HomeWeatherInfo();

  factory HomeWeatherInfo.fromShell(
    ShellWeatherSnapshot snapshot, {
    ShellTemperatureUnit unit = ShellTemperatureUnit.celsius,
  }) {
    if (!snapshot.available || snapshot.temperatureC == null) {
      return HomeWeatherInfo(unit: unit);
    }
    return HomeWeatherInfo(
      available: true,
      temperatureC: snapshot.temperatureC,
      condition: snapshot.condition,
      isDay: snapshot.isDay,
      location: snapshot.location,
      unit: unit,
    );
  }

  final bool available;
  final double? temperatureC;
  final ShellWeatherCondition condition;
  final bool isDay;
  final String location;
  final ShellTemperatureUnit unit;

  String get unitSymbol =>
      unit == ShellTemperatureUnit.fahrenheit ? '°F' : '°C';

  /// Rounded display temperature in the user's chosen unit, or null when
  /// weather is disabled or unavailable.
  int? get displayTemperature {
    final c = temperatureC;
    if (!available || c == null || !c.isFinite) {
      return null;
    }
    final value = unit == ShellTemperatureUnit.fahrenheit
        ? (c * 9 / 5) + 32
        : c;
    return value.round();
  }

  String get temperatureDigits => displayTemperature?.toString() ?? '-';

  String get formattedTemperature => '$temperatureDigits $unitSymbol';

  // Equality uses the rounded displayed temperature so tenths-of-a-degree
  // fluctuations do not trigger invisible clock rebuilds.
  @override
  bool operator ==(Object other) =>
      other is HomeWeatherInfo &&
      other.available == available &&
      other.displayTemperature == displayTemperature &&
      other.condition == condition &&
      other.isDay == isDay &&
      other.location == location &&
      other.unit == unit;

  @override
  int get hashCode => Object.hash(
    available,
    displayTemperature,
    condition,
    isDay,
    location,
    unit,
  );
}

/// The pieces of the clock face, for drawing them on separate layers.
enum HomeClockPart { time, date, status }

class HomeClockInfo {
  const HomeClockInfo({
    required this.now,
    required this.locale,
    required this.power,
    this.weather = HomeWeatherInfo.unavailable,
  });

  factory HomeClockInfo.fromShell({
    required DateTime now,
    required String locale,
    required ShellPowerStatus power,
    ShellWeatherSnapshot weather = ShellWeatherSnapshot.unavailable,
    ShellTemperatureUnit temperatureUnit = ShellTemperatureUnit.celsius,
  }) {
    return HomeClockInfo(
      now: now,
      locale: locale,
      power: HomePowerStatus.fromShell(power),
      weather: HomeWeatherInfo.fromShell(weather, unit: temperatureUnit),
    );
  }

  final DateTime now;
  final String locale;
  final HomePowerStatus power;
  final HomeWeatherInfo weather;

  List<HomeThermalReading> get thermalReadings => power.thermalReadings;

  // Equal snapshots must not rebuild the clock: telemetry is sampled far
  // more often than anything shown here changes.
  @override
  bool operator ==(Object other) =>
      other is HomeClockInfo &&
      other.now == now &&
      other.locale == locale &&
      other.power == power &&
      other.weather == weather;

  @override
  int get hashCode => Object.hash(now, locale, power, weather);

  static String localeFromEnvironment(Map<String, String> environment) {
    final lcTime = _nonEmpty(environment['LC_TIME']);
    if (lcTime != null) {
      return lcTime;
    }

    final lang = _nonEmpty(environment['LANG']);
    if (lang != null) {
      return lang;
    }

    return Platform.localeName;
  }
}

class HomePowerStatus {
  const HomePowerStatus({
    required this.state,
    required this.capacity,
    required this.fastCharge,
    required this.voocCharging,
    required this.ppsCharging,
    required this.pdCharging,
    required this.ppsPower,
    required this.usbPower,
    required this.thermalCpuDeciC,
    required this.thermalSvoocDeciC,
    required this.thermalPmicDeciC,
    required this.thermalExp2DeciC,
  });

  static const unknown = HomePowerStatus(
    state: '',
    capacity: null,
    fastCharge: false,
    voocCharging: false,
    ppsCharging: false,
    pdCharging: false,
    ppsPower: 0,
    usbPower: 0,
    thermalCpuDeciC: null,
    thermalSvoocDeciC: null,
    thermalPmicDeciC: null,
    thermalExp2DeciC: null,
  );

  factory HomePowerStatus.fromShell(ShellPowerStatus power) {
    return HomePowerStatus(
      state: power.state,
      capacity: power.capacity,
      fastCharge: power.fastCharge,
      voocCharging: power.voocCharging,
      ppsCharging: power.ppsCharging,
      pdCharging: power.pdCharging,
      ppsPower: power.ppsPower,
      usbPower: power.usbPower,
      thermalCpuDeciC: _wholeDegrees(power.thermalCpuDeciC),
      thermalSvoocDeciC: _wholeDegrees(power.thermalSvoocDeciC),
      thermalPmicDeciC: _wholeDegrees(power.thermalPmicDeciC),
      thermalExp2DeciC: _wholeDegrees(power.thermalExp2DeciC),
    );
  }

  /// Home shows whole degrees; finer readings would only cause rebuilds.
  static int? _wholeDegrees(int? deciC) =>
      deciC == null ? null : (deciC / 10).round() * 10;

  final String state;
  final int? capacity;
  final bool fastCharge;
  final bool voocCharging;
  final bool ppsCharging;
  final bool pdCharging;
  final int ppsPower;
  final int usbPower;
  final int? thermalCpuDeciC;
  final int? thermalSvoocDeciC;
  final int? thermalPmicDeciC;
  final int? thermalExp2DeciC;

  double get batteryLevel => ((capacity ?? 0) / 100).clamp(0.0, 1.0).toDouble();

  ShellChargeProtocol? get chargeProtocol {
    if (voocCharging) {
      return ShellChargeProtocol.vooc;
    }
    if (ppsCharging) {
      return ShellChargeProtocol.pps;
    }
    if (pdCharging) {
      return ShellChargeProtocol.powerDelivery;
    }
    if (fastCharge) {
      return ShellChargeProtocol.fast;
    }
    return null;
  }

  int? get chargeProtocolWatts {
    if (ppsCharging && ppsPower > 0) {
      return ppsPower;
    }
    if (pdCharging && usbPower > 0) {
      return usbPower;
    }
    return null;
  }

  @override
  bool operator ==(Object other) =>
      other is HomePowerStatus &&
      other.state == state &&
      other.capacity == capacity &&
      other.fastCharge == fastCharge &&
      other.voocCharging == voocCharging &&
      other.ppsCharging == ppsCharging &&
      other.pdCharging == pdCharging &&
      other.ppsPower == ppsPower &&
      other.usbPower == usbPower &&
      other.thermalCpuDeciC == thermalCpuDeciC &&
      other.thermalSvoocDeciC == thermalSvoocDeciC &&
      other.thermalPmicDeciC == thermalPmicDeciC &&
      other.thermalExp2DeciC == thermalExp2DeciC;

  @override
  int get hashCode => Object.hash(
    state,
    capacity,
    fastCharge,
    voocCharging,
    ppsCharging,
    pdCharging,
    ppsPower,
    usbPower,
    thermalCpuDeciC,
    thermalSvoocDeciC,
    thermalPmicDeciC,
    thermalExp2DeciC,
  );

  List<HomeThermalReading> get thermalReadings {
    return [
      if (thermalCpuDeciC != null)
        HomeThermalReading(
          sensor: ShellThermalSensor.cpu,
          deciC: thermalCpuDeciC!,
        ),
      if (thermalSvoocDeciC != null)
        HomeThermalReading(
          sensor: ShellThermalSensor.svooc,
          deciC: thermalSvoocDeciC!,
        ),
      if (thermalPmicDeciC != null)
        HomeThermalReading(
          sensor: ShellThermalSensor.pmic,
          deciC: thermalPmicDeciC!,
        ),
      if (thermalExp2DeciC != null)
        HomeThermalReading(
          sensor: ShellThermalSensor.exp2,
          deciC: thermalExp2DeciC!,
        ),
    ];
  }
}

class HomeThermalReading {
  const HomeThermalReading({required this.sensor, required this.deciC});

  final ShellThermalSensor sensor;
  final int deciC;
}

String? _nonEmpty(String? value) {
  if (value == null || value.isEmpty) {
    return null;
  }
  return value;
}
