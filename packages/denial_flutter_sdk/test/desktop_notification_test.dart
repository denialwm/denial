import 'package:denial_flutter_sdk/src/models/desktop_notification.dart';
import 'package:denial_flutter_sdk/src/state/desktop_notification_reducer.dart';
import 'package:denial_flutter_sdk/src/state/desktop_notifications_state.dart';
import 'package:test/test.dart';

DesktopNotification _notification({
  int id = 1,
  DesktopNotificationUrgency urgency = DesktopNotificationUrgency.normal,
  String category = '',
  bool resident = false,
  bool clearable = true,
  int expireTimeoutMs = -1,
}) {
  return DesktopNotification(
    id: id,
    sender: 'test',
    appName: 'Clock',
    appIcon: 'org.denialwm.Clock',
    summary: 'Alarm',
    body: '10:45',
    actions: const [
      DesktopNotificationAction(key: 'snooze', label: 'Snooze'),
      DesktopNotificationAction(key: 'dismiss', label: 'Dismiss'),
      DesktopNotificationAction(key: 'default', label: 'Open'),
    ],
    urgency: urgency,
    category: category,
    desktopEntry: 'org.denialwm.Clock',
    imagePath: '',
    imageData: null,
    resident: resident,
    transient: false,
    suppressSound: false,
    actionIcons: false,
    soundName: '',
    soundFile: '',
    x: 0,
    y: 0,
    hasPosition: false,
    progress: 0,
    hasProgress: false,
    expireTimeoutMs: expireTimeoutMs,
    clearable: clearable,
  );
}

void main() {
  test('critical zero-timeout notifications still raise banners under DND', () {
    final reducer = DesktopNotificationReducer();
    const initial = DesktopNotificationsState(doNotDisturb: true);

    final alarm = _notification(
      id: 1,
      urgency: DesktopNotificationUrgency.critical,
      category: 'alarm.ringing',
      clearable: false,
      expireTimeoutMs: 0,
    );
    expect(alarm.historyOnly, isFalse);
    expect(alarm.bannerDuration, isNull);

    final next = reducer
        .apply(
          initial,
          DesktopNotificationEvent(
            kind: DesktopNotificationEventKind.added,
            notificationId: alarm.id,
            closeReason: 0,
            notification: alarm,
          ),
        )
        .state;

    expect(next.bannerQueue, [1]);
    expect(next.bannerNotifications.map((n) => n.id), [1]);
  });

  test(
    'non-critical zero-timeout and resident notifications stay history-only',
    () {
      final ongoing = _notification(
        id: 2,
        urgency: DesktopNotificationUrgency.normal,
        expireTimeoutMs: 0,
      );
      final residentCritical = _notification(
        id: 3,
        urgency: DesktopNotificationUrgency.critical,
        resident: true,
        expireTimeoutMs: -1,
      );

      expect(ongoing.historyOnly, isTrue);
      expect(residentCritical.historyOnly, isTrue);
    },
  );

  test('what comes while no banner can be seen goes to history alone', () {
    final reducer = DesktopNotificationReducer();
    DesktopNotificationEvent added(DesktopNotification notification) =>
        DesktopNotificationEvent(
          kind: DesktopNotificationEventKind.added,
          notificationId: notification.id,
          closeReason: 0,
          notification: notification,
        );
    var state = const DesktopNotificationsState();
    void post(DesktopNotification notification, {required bool popUp}) {
      state = reducer.apply(state, added(notification), popUp: popUp).state;
    }

    // One on screen when it goes dark, with a call that rings on.
    post(_notification(id: 1), popUp: true);
    post(_notification(id: 2, category: 'call.incoming'), popUp: true);
    state = reducer.endBanners(state);
    expect(state.bannerQueue, [2]);

    post(_notification(id: 3), popUp: false);
    post(
      _notification(id: 4, urgency: DesktopNotificationUrgency.critical),
      popUp: false,
    );
    expect(state.bannerQueue, [2]);
    expect(state.unreadCount, 4);

    // An alarm still rings when the screen is lit, and the next one is new.
    post(_notification(id: 5, category: 'alarm.ringing'), popUp: false);
    expect(state.bannerQueue, [5, 2]);
    post(_notification(id: 6), popUp: true);
    expect(state.bannerQueue, [6, 5, 2]);
  });
}
