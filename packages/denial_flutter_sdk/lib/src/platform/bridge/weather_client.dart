import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';

/// Canonical weather condition reported by `org.denialwm.Weather1` via
/// `deniald`'s `denial/weather_state` channel.
enum ShellWeatherCondition {
  clear,
  partlyCloudy,
  cloudy,
  fog,
  drizzle,
  rain,
  snow,
  storm,
  unknown;

  static ShellWeatherCondition parse(Object? raw) {
    return switch (raw) {
      'clear' => ShellWeatherCondition.clear,
      'partly-cloudy' => ShellWeatherCondition.partlyCloudy,
      'cloudy' => ShellWeatherCondition.cloudy,
      'fog' => ShellWeatherCondition.fog,
      'drizzle' => ShellWeatherCondition.drizzle,
      'rain' => ShellWeatherCondition.rain,
      'snow' => ShellWeatherCondition.snow,
      'storm' => ShellWeatherCondition.storm,
      _ => ShellWeatherCondition.unknown,
    };
  }
}

/// Validated weather snapshot pushed by `deniald`.
@immutable
class ShellWeatherSnapshot {
  const ShellWeatherSnapshot({
    this.available = false,
    this.temperatureC,
    this.condition = ShellWeatherCondition.unknown,
    this.isDay = true,
    this.location = '',
    this.updatedAt = 0,
    this.providerName = '',
  });

  static const unavailable = ShellWeatherSnapshot();

  final bool available;
  final double? temperatureC;
  final ShellWeatherCondition condition;
  final bool isDay;
  final String location;
  final int updatedAt;
  final String providerName;

  factory ShellWeatherSnapshot.fromJson(Map<String, dynamic> json) {
    final available = json['available'] == true;
    final rawTemp = json['temperature_c'];
    final temperatureC = rawTemp is num && rawTemp.isFinite
        ? rawTemp.toDouble()
        : null;
    final providerName = json['provider_name'] is String
        ? (json['provider_name'] as String).trim()
        : '';
    if (!available || temperatureC == null) {
      return ShellWeatherSnapshot(providerName: providerName);
    }
    return ShellWeatherSnapshot(
      available: true,
      temperatureC: temperatureC,
      condition: ShellWeatherCondition.parse(json['condition']),
      isDay: json['is_day'] != false,
      location: json['location'] is String
          ? (json['location'] as String).trim()
          : '',
      updatedAt: json['updated_at'] is num
          ? (json['updated_at'] as num).toInt()
          : 0,
      providerName: providerName,
    );
  }

  @override
  bool operator ==(Object other) {
    return other is ShellWeatherSnapshot &&
        other.available == available &&
        other.temperatureC == temperatureC &&
        other.condition == condition &&
        other.isDay == isDay &&
        other.location == location &&
        other.updatedAt == updatedAt &&
        other.providerName == providerName;
  }

  @override
  int get hashCode => Object.hash(
    available,
    temperatureC,
    condition,
    isDay,
    location,
    updatedAt,
    providerName,
  );
}

final class BridgeWeatherClient {
  final _states = StreamController<ShellWeatherSnapshot>.broadcast(sync: true);
  ShellWeatherSnapshot _current = ShellWeatherSnapshot.unavailable;

  ShellWeatherSnapshot get current => _current;
  Stream<ShellWeatherSnapshot> get states => _states.stream;

  Future<ByteData?> handleState(ByteData? packet) async {
    if (packet == null || _states.isClosed) return null;
    try {
      final decoded = jsonDecode(
        utf8.decode(
          packet.buffer.asUint8List(packet.offsetInBytes, packet.lengthInBytes),
        ),
      );
      if (decoded is Map<String, dynamic>) {
        final next = ShellWeatherSnapshot.fromJson(decoded);
        if (next != _current) {
          _current = next;
          _states.add(next);
        }
      }
    } on Object {
      // Malformed packets never overwrite known state.
    }
    return null;
  }

  void dispose() => unawaited(_states.close());
}
