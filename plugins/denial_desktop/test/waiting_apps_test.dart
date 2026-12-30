import 'package:denial_desktop/src/widgets/shade/waiting_apps.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:test/test.dart';

DesktopNotificationRecord _record(
  int id,
  String app, {
  String entry = '',
  bool clearable = true,
}) => DesktopNotificationRecord(
  sequence: id,
  unread: true,
  notification: DesktopNotification(
    id: id,
    sender: ':1.$id',
    appName: app,
    appIcon: '',
    summary: 'Message $id',
    body: '',
    actions: const [],
    urgency: DesktopNotificationUrgency.normal,
    category: '',
    desktopEntry: entry,
    imagePath: '',
    imageData: null,
    resident: false,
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
    expireTimeoutMs: -1,
    clearable: clearable,
  ),
);

List<String> _ids(WaitingApps<WaitingApp> apps) => [
  for (final app in apps.first) app.id,
];

void main() {
  test('each application is there once, the newest first', () {
    final apps = waitingAppsIn([
      _record(5, 'Chat', entry: 'chat'),
      _record(4, 'Mail'),
      _record(3, 'Chat, renamed', entry: 'chat'),
      _record(2, ''),
      _record(1, 'Mail'),
    ]);
    expect(_ids(apps), ['chat', 'Mail', ':1.2']);
    expect(apps.more, isFalse);
  });

  test('what the user cannot clear is not waiting', () {
    final apps = waitingAppsIn([
      _record(3, 'VPN', clearable: false),
      _record(2, 'Player', clearable: false),
      _record(1, 'Player'),
    ]);
    expect(_ids(apps), ['Player']);
  });

  test('another notification of the same applications changes nothing', () {
    final history = [_record(2, 'Chat'), _record(1, 'Mail')];
    final before = waitingAppsIn(history);
    expect(waitingAppsIn([_record(3, 'Chat'), ...history]), before);
    expect(waitingAppsIn([_record(3, 'Mail'), ...history]), isNot(before));
  });

  test('there are more only with an application past the last', () {
    final four = [for (var id = 1; id <= 4; id++) _record(id, 'App $id')];
    expect(waitingAppsIn([...four, _record(5, 'App 1')]).more, isFalse);
    final five = waitingAppsIn([...four, _record(5, 'App 5')]);
    expect(five.more, isTrue);
    expect(five.first, hasLength(4));
  });

  test('icons give way to the dot, and the dot to nothing', () {
    ({int icons, bool dot}) fit(double room, {bool more = false}) =>
        fitWaitingApps(3, more: more, room: room);

    expect(fit(waitingAppsWidth(3)), (icons: 3, dot: false));
    expect(fit(waitingAppsWidth(3), more: true), (icons: 2, dot: true));
    expect(fit(waitingAppsWidth(3, dot: true), more: true), (
      icons: 3,
      dot: true,
    ));
    expect(fit(waitingAppsWidth(3) - 1), (icons: 2, dot: true));
    expect(fit(waitingAppsWidth(1)), (icons: 0, dot: true));
    expect(fit(waitingAppsWidth(0, dot: true)), (icons: 0, dot: true));
    expect(fit(0), (icons: 0, dot: false));
    expect(fitWaitingApps(0, more: false, room: 0), (icons: 0, dot: false));
  });

  test('what is shown is never wider than the room', () {
    for (var icons = 0; icons <= 4; icons++) {
      for (final more in [false, true]) {
        for (var room = 0.0; room < 100; room += 0.5) {
          final shown = fitWaitingApps(icons, more: more, room: room);
          expect(
            waitingAppsWidth(shown.icons, dot: shown.dot),
            lessThanOrEqualTo(room),
          );
        }
      }
    }
  });
}
