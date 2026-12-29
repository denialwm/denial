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
}
