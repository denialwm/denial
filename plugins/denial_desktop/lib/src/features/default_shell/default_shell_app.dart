import 'package:denial_flutter_sdk/actions.dart';
import 'package:denial_flutter_sdk/surfaces.dart';
import 'package:denial_flutter_sdk/dashboard.dart';
import 'package:denial_flutter_sdk/status_bar.dart';
import 'package:denial_flutter_sdk/launcher.dart';
import 'package:denial_flutter_sdk/lock_screen.dart';
import 'package:denial_flutter_sdk/pets.dart';
import 'package:denial_flutter_sdk/plugin_settings.dart';
import 'package:denial_flutter_sdk/theme_engine.dart';
import 'package:denial_flutter_sdk/window_frames.dart';
import 'package:denial_flutter_sdk/window_rules.dart';

import '../../core/denial_shell.dart';

import 'package:denial_flutter_sdk/shell.dart';
import 'package:denial_flutter_sdk/environment.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../desktop/desktop_shell.dart';
import '../../desktop/desktop_workspace.dart';
import '../../diagnostics/glass_benchmark.dart';
import '../../state/desktop_window_switcher.dart';

import 'package:denial_flutter_sdk/wallpaper.dart';

import '../../wallpaper/widgets/mobile_wallpaper_selector_layer.dart';
import '../../widgets/connectivity/bluetooth_detail_surface.dart';
import '../../widgets/lock/lock_screen_layer.dart' show LockScreenEditorLayer;
import '../../widgets/notification_banner.dart';
import '../../widgets/phone_trigger_points_layer.dart';
import '../../widgets/system_level_hud.dart';
import '../mobile/mobile_application_scene.dart';
import '../mobile/mobile_frame_timing_overlay.dart';
import 'panel_composition.dart';

/// The reference plugin's desktop/mobile assembly. Alternative ShellApplication
/// providers compose SDK primitives directly; this is not a platform API.
class DenialShellApp extends StatelessWidget {
  const DenialShellApp({
    this.desktopSurfaces = const [],
    this.desktopWorkAreas = const [],
    this.desktopLauncher,
    this.actions = const [],
    this.launcherSources = const [],
    this.dashboardCards = const [],
    this.quickTiles = const [],
    this.statusMarks = const [],
    this.lockWidgets = const [],
    this.settingsPages = const [],
    this.windowRules = const [],
    this.desktopPetHolds,
    this.desktopPetShadows,
    this.desktopWindowFrame,
    this.themeEngine,
    super.key,
  });

  final List<ShellSurface> desktopSurfaces;
  final List<ShellWorkArea> desktopWorkAreas;
  final ShellLauncher? desktopLauncher;
  final List<ShellAction> actions;
  final List<ShellLauncherSource> launcherSources;
  final List<ShellDashboardCard> dashboardCards;
  final List<ShellQuickTile> quickTiles;
  final List<ShellStatusMark> statusMarks;
  final List<ShellLockWidget> lockWidgets;
  final List<ShellSettingsPage> settingsPages;
  final List<ShellWindowRules> windowRules;
  final ShellPetHolds? desktopPetHolds;
  final ShellPetShadows? desktopPetShadows;
  final ShellWindowFrame? desktopWindowFrame;
  final ShellThemeEngine? themeEngine;

  @override
  Widget build(BuildContext context) {
    return ProviderScope(
      overrides: [
        desktopSurfacesProvider.overrideWithValue(desktopSurfaces),
        desktopLauncherProvider.overrideWithValue(desktopLauncher),
        desktopActionsProvider.overrideWithValue(actions),
        launcherSourcesProvider.overrideWithValue(launcherSources),
        dashboardCardsProvider.overrideWithValue(dashboardCards),
        quickTilesProvider.overrideWithValue(quickTiles),
        statusMarksProvider.overrideWithValue(statusMarks),
        lockWidgetsProvider.overrideWithValue(lockWidgets),
        desktopPetHoldsProvider.overrideWithValue(desktopPetHolds),
        desktopPetShadowsProvider.overrideWithValue(desktopPetShadows),
        pluginWindowFrameProvider.overrideWithValue(desktopWindowFrame),
        shellThemeEngineProvider.overrideWithValue(themeEngine),
      ],
      child: DenialShell(
        settingsPages: settingsPages,
        windowRules: windowRules,
        desktopWorkAreas: desktopWorkAreas,
        mobile: const DenialShellScene(
          content: MobileApplicationScene(),
          chrome: MobileShellChrome(),
          overlays: <Widget>[
            NotificationBannerLayer(mobile: true),
            MobileWallpaperSelectorLayer(),
            LockScreenEditorLayer(),
            PhoneTriggerPointsLayer(),
            MobileFrameTimingOverlay(),
            GlassBenchmarkLayer(),
          ],
        ),
        desktop: const DenialShellScene(
          content: DesktopShell(),
          overlays: desktopWindowsOnly
              ? <Widget>[]
              : <Widget>[SystemLevelHudLayer(), NotificationBannerLayer()],
        ),
        pairingSurfaceBuilder: _buildPairingSurface,
        onLocked: _closeFeatureSurfaces,
      ),
    );
  }
}

Widget _buildPairingSurface(BuildContext context, VoidCallback close) {
  return BluetoothDetailSurface(onClose: close);
}

void _closeFeatureSurfaces(WidgetRef ref) {
  ref.read(desktopWindowSwitcherProvider.notifier).cancel();
  ref.read(desktopWorkspaceProvider.notifier).closeOverview();
  ref.read(wallpaperControllerProvider.notifier).closeSelector();
}
