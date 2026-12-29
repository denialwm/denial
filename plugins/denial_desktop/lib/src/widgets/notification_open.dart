import 'dart:async';
import 'dart:ui' show Rect;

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
    final invoked = notifications.invokeDefaultAction(notificationId);
    if (invoked && (notification.resident || !notification.clearable)) {
      notifications.hideBanner(notificationId);
    }
    return invoked;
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

/// Opens what the lock screen asked for, once the session is unlocked: a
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
  if (lockOpenApp(key) case final app?) {
    openApplication(ref, app, transition: true);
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

/// Shows the playing media's app. One not on screen grows out of [from], the
/// card in global coordinates, or the shell's launch card. A player that can raise itself
/// picks the screen, such as an Android app's player activity; its open
/// window, when its desktop entry finds one, comes up too. Otherwise the app
/// its desktop entry names comes up or starts.
void openMediaPlayer(WidgetRef ref, {Rect? from}) {
  final service = ref.read(mediaPlayerServiceProvider);
  final playback = service.current;
  if (!playback.available) return;
  final entry = playback.desktopEntry;
  if (!playback.canRaise) {
    if (entry.isNotEmpty) {
      openApplication(ref, entry, transition: true, from: from);
    }
    return;
  }
  unawaited(service.raise());
  if (entry.isNotEmpty) {
    openApplication(ref, entry, launch: false, transition: true, from: from);
  }
}

/// Focuses the app [desktopEntry] names, or starts it unless [launch] is
/// false. With [transition] the app grows out of [from] as from a home icon,
/// unless it is on screen already.
void openApplication(
  WidgetRef ref,
  String desktopEntry, {
  bool launch = true,
  bool transition = false,
  Rect? from,
}) {
  unawaited(
    _openApp(
      desktopEntry,
      launch: launch,
      transition: transition,
      from: from,
      repository: ref.read(desktopAppsRepositoryProvider),
      launcher: ref.read(appLauncherProvider),
      shell: ref.read(referenceShellProvider.notifier),
      windows: ref.read(referenceShellProvider).allOpenAppWindows,
      foreground: ref.read(referenceShellProvider).foregroundObjectId,
    ),
  );
}

Future<void> _openApp(
  String desktopEntry, {
  required bool launch,
  required bool transition,
  required Rect? from,
  required DesktopAppsRepository repository,
  required AppLauncher launcher,
  required ReferenceShellController shell,
  required Iterable<DenialWindow> windows,
  required int? foreground,
}) async {
  final app = await repository.loadApplication(desktopEntry);
  if (app == null) return;
  final running = launcher.findOpenWindow(app, windows);
  if (running != null) {
    // On screen already, it stays as it is; from the background it grows
    // out of [from].
    final flight = transition && running.objectId != foreground
        ? shell.activateAppFromLauncher(
            window: running,
            appName: app.name,
            iconPath: app.iconPath,
            sourceRect: from,
          )
        : null;
    // Another launch in flight or the lock screen: no transition.
    if (flight == null) shell.focusWindow(running);
  } else if (launch) {
    final requestId = transition
        ? shell.beginAppLaunch(
            appName: app.name,
            iconPath: app.iconPath,
            expectedAppIds: launcher.expectedWindowAppIds(app),
            sourceRect: from,
          )
        : null;
    final started = await launcher.launch(app, launchRequestId: requestId);
    if (!started && requestId != null) shell.failAppLaunch(requestId);
  }
}
