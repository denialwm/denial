import 'dart:async';

import 'package:dbus/dbus.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'system_status.dart';

/// Whether this computer has a battery of its own, and whether it runs on it
/// now. The idle policy uses its battery timeouts only then.
@immutable
class PowerSource {
  const PowerSource({this.hasBattery = false, this.onBattery = false});

  final bool hasBattery;

  /// True only while a computer with a battery runs on it.
  final bool onBattery;

  @override
  bool operator ==(Object other) =>
      other is PowerSource &&
      other.hasBattery == hasBattery &&
      other.onBattery == onBattery;

  @override
  int get hashCode => Object.hash(hasBattery, onBattery);
}

/// Follows UPower's `OnBattery` through its change signal, so nothing polls:
/// a phone asleep in a pocket is not woken to look. A computer without a
/// battery never asks UPower. Without UPower it counts as plugged in, so
/// the idle policy never sleeps sooner than its plugged-in values say.
final powerSourceProvider =
    NotifierProvider<PowerSourceController, PowerSource>(
      PowerSourceController.new,
    );

class PowerSourceController extends Notifier<PowerSource> {
  static const _busName = 'org.freedesktop.UPower';
  static const _rootInterface = 'org.freedesktop.UPower';

  @override
  PowerSource build() {
    final battery = ref.watch(batteryServiceProvider);
    DBusClient? bus;
    StreamSubscription<DBusPropertiesChangedSignal>? changes;
    var disposed = false;
    ref.onDispose(() {
      disposed = true;
      unawaited(changes?.cancel());
      unawaited(bus?.close());
    });

    Future<void> start() async {
      final hasBattery = (await battery.read()).capacity != null;
      if (disposed || !hasBattery) return;
      state = const PowerSource(hasBattery: true);
      final client = bus = DBusClient.system();
      final root = DBusRemoteObject(
        client,
        name: _busName,
        path: DBusObjectPath('/org/freedesktop/UPower'),
      );
      changes = root.propertiesChanged
          .where((signal) => signal.propertiesInterface == _rootInterface)
          .listen((signal) {
            final value = signal.changedProperties['OnBattery'];
            if (value is DBusBoolean && !disposed) {
              state = PowerSource(hasBattery: true, onBattery: value.value);
            }
          }, onError: (Object _) {});
      try {
        final value = await root.getProperty(_rootInterface, 'OnBattery');
        if (value is DBusBoolean && !disposed) {
          state = PowerSource(hasBattery: true, onBattery: value.value);
        }
      } on Object {
        // No UPower: the plugged-in timeouts stay.
      }
    }

    unawaited(start());
    return const PowerSource();
  }
}
