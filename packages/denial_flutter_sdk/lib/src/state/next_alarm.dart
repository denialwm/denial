import 'dart:async';

import 'package:dbus/dbus.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

/// The session bus, where the Clock app's service is.
final clockServiceBusProvider = Provider<DBusClient>((ref) {
  final bus = DBusClient.session();
  ref.onDispose(() => unawaited(bus.close()));
  return bus;
}, isAutoDispose: true);

/// When the next alarm rings, snoozed ones included; null without one.
///
/// The Clock app's service keeps the alarms, runs while the app is closed and
/// tells when its `NextAlarm` property changes, so nothing polls. Without the
/// service, or with one from before that property, there is no next alarm; it
/// is never started to ask.
final nextAlarmProvider = NotifierProvider<NextAlarmController, DateTime?>(
  NextAlarmController.new,
  isAutoDispose: true,
);

class NextAlarmController extends Notifier<DateTime?> {
  static const _service = 'org.denialwm.Clock1';
  static const _property = 'NextAlarm';

  @override
  DateTime? build() {
    final bus = ref.watch(clockServiceBusProvider);
    final clock = DBusRemoteObject(
      bus,
      name: _service,
      path: DBusObjectPath('/org/denialwm/Clock1'),
    );
    // A value the service sent since the read began is the newer one.
    var heard = 0;

    void show(DBusValue? value) {
      if (!ref.mounted) return;
      heard += 1;
      final seconds = value is DBusInt64 ? value.value : 0;
      state = seconds > 0
          ? DateTime.fromMillisecondsSinceEpoch(seconds * 1000)
          : null;
    }

    Future<void> read() async {
      final before = heard;
      DBusValue? value;
      try {
        final reply = await clock.callMethod(
          'org.freedesktop.DBus.Properties',
          'Get',
          const [DBusString(_service), DBusString(_property)],
          replySignature: DBusSignature('v'),
          noAutoStart: true,
        );
        value = reply.returnValues.single.asVariant();
      } on Object {
        // No service, or one without the property.
      }
      if (heard == before) show(value);
    }

    final changes = clock.propertiesChanged
        .where((signal) => signal.propertiesInterface == _service)
        .listen((signal) {
          final value = signal.changedProperties[_property];
          if (value != null) show(value);
        }, onError: (Object _) {});
    final owners = bus.nameOwnerChanged
        .where((event) => event.name == _service)
        .listen(
          (event) => event.newOwner == null ? show(null) : unawaited(read()),
          onError: (Object _) {},
        );
    ref.onDispose(() {
      unawaited(changes.cancel());
      unawaited(owners.cancel());
    });
    unawaited(read());
    return null;
  }
}
