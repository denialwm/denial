import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/platform.dart' show DenialLockCameraPhase;
import 'package:denial_flutter_sdk/settings.dart';
import 'package:denial_flutter_sdk/state.dart';

import 'reference_shell_controller.dart';
import 'reference_shell_profile.dart';

/// The window shown over the phone's lock screen: the calls or clock app's
/// while one rings, otherwise the camera's ([lockCameraWindowProvider]).
///
/// It shows above the lock screen and takes its touches; the keyboard stays
/// with the lock screen. Denial applies the same rule natively: it keeps the
/// window running and routes touch to it only then.
final overLockWindowProvider = Provider<DenialWindow?>(
  (ref) =>
      ref.watch(_ringingWindowProvider) ?? ref.watch(lockCameraWindowProvider),
);

/// Whether the person swiped a call's or an alarm's window aside for the lock
/// screen's PIN page. Denial keeps it over the lock screen, so its app runs
/// on and hears nothing of it; the window comes back as the page closes.
final overLockAsideProvider = NotifierProvider<OverLockAside, bool>(
  OverLockAside.new,
);

class OverLockAside extends Notifier<bool> {
  @override
  bool build() {
    // Another window starts in front, and what rings anew comes back there.
    final app = ref
        .watch(
          overLockWindowProvider.select(
            (window) => (window?.objectId, window?.appId),
          ),
        )
        .$2;
    ref.listen<int?>(
      desktopNotificationsProvider.select(
        (notifications) => notifications.active.values
            .where(
              (notification) =>
                  (notification.incomingCall || notification.ringingAlarm) &&
                  notification.desktopEntry == app,
            )
            .lastOrNull
            ?.id,
      ),
      (_, ringing) {
        if (ringing != null) state = false;
      },
    );
    return false;
  }

  void putAside() => state = true;

  void bringBack() => state = false;
}

/// [overLockWindowProvider] while it is in front of the lock screen and takes
/// its touches: not once it is put aside.
final lockFrontWindowProvider = Provider<DenialWindow?>(
  (ref) => ref.watch(overLockAsideProvider)
      ? null
      : ref.watch(overLockWindowProvider),
);

/// The camera's window while Denial lets it over the lock screen. An unlock
/// under it leaves it in place until the lock screen has gone, so that the
/// view never blinks.
final lockCameraWindowProvider = Provider<DenialWindow?>((ref) {
  if (ref.watch(referenceShellProfileProvider) !=
      ReferenceShellProfile.mobile) {
    return null;
  }
  final camera = ref.watch(lockCameraProvider);
  return ref.watch(
    referenceShellProvider.select((state) {
      final shown = switch (camera.phase) {
        DenialLockCameraPhase.showing => true,
        // A new lock covers it at once, whatever Denial has said since.
        DenialLockCameraPhase.unlocked => !state.locked,
        _ => false,
      };
      if (!shown || !state.lockLayerVisible) return null;
      return state.windows
          .where((window) => window.windowId == camera.windowId)
          .firstOrNull;
    }),
  );
});

/// The calls app's window while a call notification of it stands, or the
/// clock app's while a ringing alarm notification of it does; calls take
/// priority.
final _ringingWindowProvider = Provider<DenialWindow?>((ref) {
  if (ref.watch(referenceShellProfileProvider) !=
      ReferenceShellProfile.mobile) {
    return null;
  }
  if (!ref.watch(referenceShellProvider.select((state) => state.locked))) {
    return null;
  }
  final callsApp = ref.watch(
    shellSettingsProvider.select((settings) => settings.lockScreen.callsApp),
  );
  final clockApp = ref.watch(
    shellSettingsProvider.select((settings) => settings.lockScreen.clockApp),
  );
  final overAppId = ref.watch(
    desktopNotificationsProvider.select((notifications) {
      final hasCall = notifications.active.values.any(
        (notification) =>
            notification.call && notification.desktopEntry == callsApp,
      );
      if (hasCall) return callsApp;
      final hasAlarm = notifications.active.values.any(
        (notification) =>
            notification.ringingAlarm && notification.desktopEntry == clockApp,
      );
      if (hasAlarm) return clockApp;
      return null;
    }),
  );
  if (overAppId == null) return null;
  return ref.watch(
    referenceShellProvider.select((state) {
      for (final window in state.windows) {
        if (window.appId == overAppId &&
            window.isUserApp &&
            !window.isLocalFlutter) {
          return window;
        }
      }
      return null;
    }),
  );
});
