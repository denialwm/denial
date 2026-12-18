import 'package:denial_flutter_sdk/environment.dart';
import 'package:denial_flutter_sdk/state.dart' show denialBridgeProvider;
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../state/reference_shell_controller.dart';

/// Settings is a program of its own, `denial-settings`: the GPUI application
/// from denial-apps, which the `denial` package installs on the desktop and
/// the phones. The shell starts it and knows its windows by this name, its
/// desktop entry and Wayland application id.
const denialSettingsApplication = 'org.denialwm.Settings';

bool isDenialSettingsApplicationId(String appId) =>
    appId.trim().toLowerCase() == denialSettingsApplication.toLowerCase();

/// A running Settings instance receives the requested page from the new
/// process. Focusing its window alone would leave the previous page open.
void launchDenialSettings(WidgetRef ref, {String? page}) {
  final binary = ref
      .read(startupEnvironmentProvider)['DENIAL_SETTINGS_BINARY']
      ?.trim();
  ref.read(denialBridgeProvider).launchApplication(<String>[
    binary == null || binary.isEmpty ? 'denial-settings' : binary,
    if (page != null) '--page=$page',
  ]);
}

/// Catalog ids understood by Settings. SIM controls live on Mobile network.
enum ConnectionSettingsPage {
  wifi,
  bluetooth,
  mobile;

  void open(WidgetRef ref) => openDenialSettingsPage(ref, name);
}

/// Opens Settings on [page] from the shade: the shade closes and a running
/// Settings window comes forward. Nothing opens under the lock screen.
void openDenialSettingsPage(WidgetRef ref, String page) {
  final state = ref.read(referenceShellProvider);
  if (state.lockLayerVisible) return;
  final shell = ref.read(referenceShellProvider.notifier);
  shell.closeQuickSettings();
  for (final window in state.allOpenAppWindows) {
    if (isDenialSettingsApplicationId(window.appId)) {
      shell.focusWindow(window);
      break;
    }
  }
  launchDenialSettings(ref, page: page);
}
