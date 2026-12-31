import 'package:denial_desktop/src/state/over_lock_window.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';

import '../support/notification_fixture.dart';

const _callsApp = 'calls';

void main() {
  late ProviderContainer container;
  late _Notifications notifications;

  setUp(() {
    container = ProviderContainer.test(
      overrides: [
        overLockWindowProvider.overrideWith((ref) => ref.watch(_window)),
        desktopNotificationsProvider.overrideWith(_Notifications.new),
      ],
    );
    container.listen(lockFrontWindowProvider, (_, _) {});
    notifications =
        container.read(desktopNotificationsProvider.notifier) as _Notifications;
    notifications.show([_call(1, ringing: false)]);
  });

  int? front() => container.read(lockFrontWindowProvider)?.objectId;
  void putAside() => container.read(overLockAsideProvider.notifier).putAside();

  test('a call put aside for the PIN stays over the lock screen', () {
    expect(front(), 7);
    putAside();
    expect(front(), isNull);
    expect(container.read(overLockWindowProvider)?.objectId, 7);

    container.read(overLockAsideProvider.notifier).bringBack();
    expect(front(), 7);
  });

  test('a second call that rings comes to the front, answering does not', () {
    putAside();
    notifications.show([_call(1, ringing: false), _call(2, ringing: true)]);
    expect(front(), 7);

    putAside();
    notifications.show([_call(1, ringing: false), _call(2, ringing: false)]);
    expect(front(), isNull);
  });

  test('another window over the lock screen starts in front', () {
    putAside();
    container.read(_window.notifier).show(_overLock(8));
    expect(front(), 8);
  });
}

final _window = NotifierProvider<_Window, DenialWindow?>(_Window.new);

class _Window extends Notifier<DenialWindow?> {
  @override
  DenialWindow? build() => _overLock(7);

  void show(DenialWindow window) => state = window;
}

class _Notifications extends DesktopNotificationsController {
  @override
  DesktopNotificationsState build() => const DesktopNotificationsState();

  void show(List<DesktopNotification> notifications) =>
      state = DesktopNotificationsState(
        active: {
          for (final notification in notifications)
            notification.id: notification,
        },
      );
}

DesktopNotification _call(int id, {required bool ringing}) =>
    notificationFixture(
      id: id,
      category: ringing ? 'call.incoming' : 'call',
      desktopEntry: _callsApp,
    );

DenialWindow _overLock(int objectId) => DenialWindow(
  objectId: objectId,
  objectKind: 'root_surface',
  surfaceId: objectId,
  windowId: objectId,
  textureId: objectId,
  title: 'Phone',
  appId: _callsApp,
  width: 400,
  height: 800,
  surfaceX: 0,
  surfaceY: 0,
  surfaceWidth: 400,
  surfaceHeight: 800,
  textureSourceX: 0,
  textureSourceY: 0,
  textureSourceWidth: 400,
  textureSourceHeight: 800,
  geometryX: 0,
  geometryY: 0,
  geometryWidth: 400,
  geometryHeight: 800,
  monitorId: 0,
  transform: 0,
  scale120: 120,
);
