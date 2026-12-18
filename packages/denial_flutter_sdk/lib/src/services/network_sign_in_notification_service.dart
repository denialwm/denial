import 'dart:async';

import 'package:dbus/dbus.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

final networkSignInNotificationSinkProvider =
    Provider<NetworkSignInNotificationSink>((ref) {
      final sink = FreedesktopNetworkSignInNotificationSink();
      ref.onDispose(() => unawaited(sink.close()));
      return sink;
    });

@immutable
class NetworkSignInNotification {
  const NetworkSignInNotification({
    required this.summary,
    required this.body,
    required this.actionLabel,
  });

  final String summary;
  final String body;
  final String actionLabel;
}

/// One notification that asks the user to sign in to the network they are
/// connected to, for as long as its captive portal holds them.
abstract interface class NetworkSignInNotificationSink {
  /// Fires when the user taps the notification or its sign-in action.
  Stream<void> get signInRequests;

  /// Fires when the notification closes for any reason other than
  /// [dismiss]: the user swiped it away or cleared the list.
  Stream<void> get closedByUser;

  Future<void> show(NetworkSignInNotification notification);

  Future<void> dismiss();

  Future<void> close();
}

/// Sends the sign-in request through Denial's freedesktop notification
/// service, so it shares banners, history and the lock screen with every
/// other notification.
class FreedesktopNetworkSignInNotificationSink
    implements NetworkSignInNotificationSink {
  FreedesktopNetworkSignInNotificationSink({DBusClient? bus})
    : _bus = bus ?? DBusClient.session() {
    _object = DBusRemoteObject(
      _bus,
      name: _serviceName,
      path: DBusObjectPath(_objectPath),
    );
    _actionSubscription = DBusSignalStream(
      _bus,
      interface: _interface,
      name: 'ActionInvoked',
      path: DBusObjectPath(_objectPath),
      signature: DBusSignature('us'),
    ).listen(_handleAction, onError: (Object _) {});
    _closedSubscription = DBusSignalStream(
      _bus,
      interface: _interface,
      name: 'NotificationClosed',
      path: DBusObjectPath(_objectPath),
      signature: DBusSignature('uu'),
    ).listen(_handleClosed, onError: (Object _) {});
  }

  static const String _interface = 'org.freedesktop.Notifications';
  static const String _serviceName = 'org.freedesktop.Notifications';
  static const String _objectPath = '/org/freedesktop/Notifications';
  static const String _signInAction = 'sign-in';

  final DBusClient _bus;
  late final DBusRemoteObject _object;
  late final StreamSubscription<DBusSignal> _actionSubscription;
  late final StreamSubscription<DBusSignal> _closedSubscription;
  final StreamController<void> _signInRequests =
      StreamController<void>.broadcast();
  final StreamController<void> _closedByUser =
      StreamController<void>.broadcast();
  Future<void> _queue = Future<void>.value();
  int _activeNotificationId = 0;

  @override
  Stream<void> get signInRequests => _signInRequests.stream;

  @override
  Stream<void> get closedByUser => _closedByUser.stream;

  @override
  Future<void> show(NetworkSignInNotification notification) {
    return _enqueue(() async {
      final response = await _object.callMethod(
        _interface,
        'Notify',
        <DBusValue>[
          const DBusString('Denial'),
          DBusUint32(_activeNotificationId),
          const DBusString('network-wireless-acquiring-symbolic'),
          DBusString(notification.summary),
          DBusString(notification.body),
          DBusArray.string(<String>[
            'default',
            notification.actionLabel,
            _signInAction,
            notification.actionLabel,
          ]),
          DBusDict.stringVariant(<String, DBusValue>{
            'urgency': const DBusByte(1),
            'category': const DBusString('network'),
            'desktop-entry': const DBusString('denial'),
            'resident': const DBusBoolean(true),
          }),
          // It stays until the portal lets the network through.
          const DBusInt32(0),
        ],
        replySignature: DBusSignature('u'),
      );
      _activeNotificationId = response.returnValues.single.asUint32();
    });
  }

  @override
  Future<void> dismiss() {
    return _enqueue(() async {
      final notificationId = _activeNotificationId;
      if (notificationId == 0) {
        return;
      }
      _activeNotificationId = 0;
      try {
        await _object.callMethod(_interface, 'CloseNotification', <DBusValue>[
          DBusUint32(notificationId),
        ], replySignature: DBusSignature(''));
      } on DBusMethodResponseException {
        // The user may already have closed it.
      }
    });
  }

  void _handleAction(DBusSignal signal) {
    final id = signal.values[0].asUint32();
    final key = signal.values[1].asString();
    if (id == 0 || id != _activeNotificationId) {
      return;
    }
    if (key == 'default' || key == _signInAction) {
      _signInRequests.add(null);
    }
  }

  void _handleClosed(DBusSignal signal) {
    final id = signal.values[0].asUint32();
    if (id == 0 || id != _activeNotificationId) {
      return;
    }
    _activeNotificationId = 0;
    _closedByUser.add(null);
  }

  @override
  Future<void> close() async {
    await _queue;
    await _actionSubscription.cancel();
    await _closedSubscription.cancel();
    await _signInRequests.close();
    await _closedByUser.close();
    await _bus.close();
  }

  Future<T> _enqueue<T>(Future<T> Function() operation) {
    final completer = Completer<T>();
    _queue = _queue.then((_) async {
      try {
        completer.complete(await operation());
      } on Object catch (error, stackTrace) {
        completer.completeError(error, stackTrace);
      }
    });
    return completer.future;
  }
}
