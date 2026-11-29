import 'dart:async';

import 'package:flutter/foundation.dart' show debugPrint;
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/models.dart' show DenialWindow;
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/system_services.dart'
    show mediaPlayerServiceProvider;

import '../state/notification_groups.dart';
import '../state/reference_shell_controller.dart';

/// Opens what a notification belongs to. Its default action asks the app
/// itself; without one, the app its desktop entry names is focused or
/// started, and the notification closes as a default action would close it.
bool openNotification(WidgetRef ref, int notificationId) {
  final notifications = ref.read(desktopNotificationsProvider.notifier);
  final notification = ref
      .read(desktopNotificationsProvider)
      .active[notificationId];
  if (notification == null) return false;
  if (notification.actions.any((action) => action.key == 'default')) {
    return notifications.invokeDefaultAction(notificationId);
  }
  if (notification.desktopEntry.isEmpty) return false;
  openApplication(ref, notification.desktopEntry);
  if (notification.resident) {
    notifications.hideBanner(notificationId);
  } else {
    notifications.dismiss(notificationId);
  }
  return true;
}

/// Opens what a lock-screen tap asked for, once the session is unlocked: a
/// stacked group opens the shade with the group expanded, anything else its
/// app.
void openLockNotification(WidgetRef ref) {
  final key = ref.read(lockNotificationOpenProvider);
  if (key == null) return;
  ref.read(lockNotificationOpenProvider.notifier).clear();
  if (key == mediaPlayerOpenKey) {
    openMediaPlayer(ref);
    return;
  }
  final group = ref
      .read(desktopNotificationsProvider)
      .groups
      .where((candidate) => candidate.key == key)
      .firstOrNull;
  if (group == null) return;
  if (group.stacked) {
    ref.read(expandedNotificationGroupsProvider.notifier).expand(key);
    ref.read(referenceShellProvider.notifier).openNotificationShade();
  } else {
    openNotification(ref, group.newest.notification.id);
  }
}

/// Shows the playing media's app. A player that can raise itself picks the
/// screen, such as an Android app's player activity; its open window, when
/// its desktop entry finds one, is focused too. Otherwise the app its desktop
/// entry names is focused or started.
void openMediaPlayer(WidgetRef ref) {
  final service = ref.read(mediaPlayerServiceProvider);
  final playback = service.current;
  if (!playback.available) return;
  final entry = playback.desktopEntry;
  debugPrint(
    'MEDIA-OPEN-PROBE entry=$entry canRaise=${playback.canRaise} '
    'windows=${ref.read(referenceShellProvider).allOpenAppWindows.map((w) => '${w.appId}/${w.isUserApp}').join(',')}',
  );
  if (!playback.canRaise) {
    if (entry.isNotEmpty) openApplication(ref, entry);
    return;
  }
  unawaited(service.raise());
  if (entry.isNotEmpty) openApplication(ref, entry, launch: false);
}

/// Focuses the app [desktopEntry] names, or starts it unless [launch] is
/// false.
void openApplication(WidgetRef ref, String desktopEntry, {bool launch = true}) {
  unawaited(
    _openApp(
      desktopEntry,
      launch: launch,
      repository: ref.read(desktopAppsRepositoryProvider),
      launcher: ref.read(appLauncherProvider),
      shell: ref.read(referenceShellProvider.notifier),
      windows: ref.read(referenceShellProvider).allOpenAppWindows,
    ),
  );
}

Future<void> _openApp(
  String desktopEntry, {
  required bool launch,
  required DesktopAppsRepository repository,
  required AppLauncher launcher,
  required ReferenceShellController shell,
  required Iterable<DenialWindow> windows,
}) async {
  final app = await repository.loadApplication(desktopEntry);
  debugPrint('MEDIA-OPEN-PROBE app=${app?.id} wmClass=${app?.startupWmClass}');
  if (app == null) return;
  final running = launcher.findOpenWindow(app, windows);
  debugPrint('MEDIA-OPEN-PROBE running=${running?.appId} launch=$launch');
  if (running != null) {
    shell.focusWindow(running);
  } else if (launch) {
    await launcher.launch(app);
  }
}
