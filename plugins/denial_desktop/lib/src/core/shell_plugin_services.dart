import 'package:denial_desktop/src/state/reference_shell_controller.dart';

import 'dart:collection' show UnmodifiableListView;
import 'dart:typed_data';

import 'package:denial_flutter_sdk/services.dart';
import 'package:denial_sdk/system.dart';
import 'package:flutter/foundation.dart' show listEquals, setEquals;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show ProviderListenable;

import '../desktop/desktop_workspace.dart';
import '../desktop/system_tray_module.dart';

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/system_services.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:denial_flutter_sdk/state.dart';

import '../state/desktop_visibility.dart';
import '../state/window_emphasis.dart';
import '../state/window_minimize_targets.dart';
import '../state/quick_settings.dart';

import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/wallpaper.dart';

import '../launcher/widgets/app_icon_slot.dart';
import '../widgets/notification_media.dart';
import '../state/phone_desk.dart';

final _monitorBounds = Provider.autoDispose.family<Rect?, int>((ref, id) {
  for (final output in ref.watch(deskDisplayLayoutProvider)?.outputs ?? []) {
    if (output.monitorId == id) return output.logicalRect;
  }
  return null;
});

final _accent = Provider.autoDispose(
  (ref) => ref.watch(shellAccentProvider).color,
);
final _volume = Provider.autoDispose(
  (ref) =>
      ref.watch(quickSettingsProvider.select((state) => state.volume)) ?? 0.0,
);
final _volumeAvailable = Provider.autoDispose(
  (ref) =>
      ref.watch(quickSettingsProvider.select((state) => state.volume != null)),
);
final _connectedWifi = Provider.autoDispose(
  (ref) => ref.watch(
    networkConnectivityProvider.select(
      (state) => state.snapshot.connectedNetwork,
    ),
  ),
);
final _workspacesEnabled = Provider.autoDispose(
  (ref) => ref.watch(
    shellSettingsProvider.select(
      (settings) => settings.layout.workspacesEnabled,
    ),
  ),
);
final _trayVisible = Provider.autoDispose(
  (ref) => ref.watch(systemTrayProvider.select((items) => items.isNotEmpty)),
);

/// Immutable list view with element-wise equality so Riverpod providers and
/// `.select()` suppress notifications when projected lists have identical items.
final class _EqualList<T> extends UnmodifiableListView<T> {
  _EqualList(super.source);

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is _EqualList<T> && listEquals(this, other);

  @override
  int get hashCode => Object.hashAll(this);
}

@immutable
final class _MonitorWorkspaceSlice {
  const _MonitorWorkspaceSlice({required this.active, required this.occupied});

  final int active;
  final Set<int> occupied;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is _MonitorWorkspaceSlice &&
          other.active == active &&
          setEquals(other.occupied, occupied);

  @override
  int get hashCode => Object.hash(active, Object.hashAllUnordered(occupied));
}

String _normalizeDesktopAppId(String value) {
  final lower = value.toLowerCase();
  return lower.endsWith('.desktop')
      ? lower.substring(0, lower.length - 8)
      : lower;
}

final _applicationIconPaths = Provider<Map<String, String?>>((ref) {
  final slots = ref.watch(
    homeGridControllerProvider.select((value) => value.value?.slots),
  );
  if (slots == null) return const <String, String?>{};
  final apps =
      ref.read(homeGridControllerProvider).value?.apps ??
      const <HomeGridItem>[];
  final icons = <String, String?>{};
  for (final item in apps) {
    final app = item.app;
    if (app == null) continue;
    final normalizedId = _normalizeDesktopAppId(app.id);
    if (!icons.containsKey(normalizedId)) {
      icons[normalizedId] = app.iconPath;
    }
    final wmClass = app.startupWmClass?.toLowerCase();
    if (wmClass != null && !icons.containsKey(wmClass)) {
      icons[wmClass] = app.iconPath;
    }
  }
  return Map<String, String?>.unmodifiable(icons);
});

final _trayItemIds = Provider.autoDispose<List<String>>(
  (ref) => ref.watch(
    systemTrayProvider.select(
      (items) => _EqualList<String>([for (final item in items) item.id]),
    ),
  ),
);
final _workspace = Provider.autoDispose.family<WorkspaceStatus, int>((
  ref,
  monitorId,
) {
  final count = ref.watch(
    shellSettingsProvider.select((settings) => settings.layout.workspaceCount),
  );
  final slice = ref.watch(
    desktopWorkspaceProvider.select(
      (desktop) => _MonitorWorkspaceSlice(
        active: desktop.activeWorkspaceFor(monitorId),
        occupied: {
          for (final placement in desktop.placements.values)
            if (!placement.minimized && placement.monitorId == monitorId)
              placement.workspaceId,
        },
      ),
    ),
  );
  final wanting = ref.watch(
    referenceShellProvider.select(
      (shell) => _EqualList<int>([
        for (final window in shell.desk.openAppWindows)
          if (window.wantsAttention &&
              !window.minimized &&
              !window.pinned &&
              window.monitorId == monitorId)
            window.workspaceId,
      ]),
    ),
  );
  return WorkspaceStatus(
    count: count,
    active: slice.active,
    occupied: slice.occupied,
    wantsAttention: wanting.toSet(),
  );
});
final _mediaCommands = Provider<MediaCommands>(
  (ref) => _MediaCommands(ref.watch(mediaPlayerServiceProvider)),
);

final _applications = Provider<List<LaunchableApplication>>((ref) {
  final grid = ref.watch(homeGridControllerProvider).value;
  final launcher = ref.watch(appLauncherProvider);
  final local = ref.watch(localFlutterApplicationRegistryProvider);
  return List.unmodifiable([
    for (final item in grid?.apps ?? const <HomeGridItem>[])
      if (item.app case final app?)
        LaunchableApplication(
          id: desktopApplicationRecentId(app.id),
          appId: app.id,
          name: app.name,
          windowAppIds: launcher.expectedWindowAppIds(app),
        ),
    for (final app in local.applications)
      LaunchableApplication(
        id: localApplicationRecentId(app.id),
        appId: app.id,
        name: app.title,
        windowAppIds: List.unmodifiable([app.id]),
      ),
  ]);
});

final _windows = Provider.autoDispose.family<List<ApplicationWindow>, int>((
  ref,
  monitorId,
) {
  final activeWorkspace = ref.watch(
    desktopWorkspaceProvider.select(
      (desktop) => desktop.activeWorkspaceFor(monitorId),
    ),
  );
  final desktopVisible = ref.watch(desktopVisibleProvider);
  final tiled = ref.watch(
    shellSettingsProvider.select(
      (settings) =>
          settings.layout.windowLayout != DesktopWindowLayout.stacking,
    ),
  );
  return ref.watch(
    referenceShellProvider.select(
      (shell) => _EqualList<ApplicationWindow>([
        for (final window in shell.desk.openAppWindows)
          if (window.monitorId == monitorId &&
              (window.minimized ||
                  window.pinned ||
                  window.workspaceId == activeWorkspace))
            ApplicationWindow(
              id: window.objectId,
              appId: window.appId,
              title: window.title.isEmpty ? window.appId : window.title,
              active:
                  !desktopVisible &&
                  shell.deskForegroundObjectId == window.objectId &&
                  !window.minimized,
              minimized: window.minimized,
              tiled: tiled,
              previewSize: window.presentationCoordinateRect.size,
              wantsAttention: window.wantsAttention,
            ),
      ]),
    ),
  );
});

/// Adapts native-owned shell services to the public plugin boundary.
/// Provider lifetimes and mutations remain owned by their existing controllers.
final class DesktopShellServices implements ShellServices {
  const DesktopShellServices({
    required this.ref,
    required this.onOpenPowerSettings,
    required this.onToggleLauncher,
    required this.onOpenDashboard,
    required this.onToggleDashboard,
  });
  final WidgetRef ref;
  final VoidCallback onOpenPowerSettings;
  final VoidCallback onToggleLauncher;
  final VoidCallback onOpenDashboard;
  final VoidCallback onToggleDashboard;

  // Stateless adapters with the same ref and callbacks are interchangeable;
  // the scene keeps an equal one so its identity survives rebuilds.
  @override
  bool operator ==(Object other) =>
      other is DesktopShellServices &&
      identical(ref, other.ref) &&
      onOpenPowerSettings == other.onOpenPowerSettings &&
      onToggleLauncher == other.onToggleLauncher &&
      onOpenDashboard == other.onOpenDashboard &&
      onToggleDashboard == other.onToggleDashboard;

  @override
  int get hashCode => Object.hash(
    ref,
    onOpenPowerSettings,
    onToggleLauncher,
    onOpenDashboard,
    onToggleDashboard,
  );

  @override
  ProviderListenable<List<ApplicationWindow>> windows(int monitorId) =>
      _windows(monitorId);
  @override
  ProviderListenable<List<LaunchableApplication>> get applications =>
      _applications;

  @override
  Future<bool> launchApplication(String id, {int? monitorId}) async {
    if (ref.read(referenceShellProvider).locked) return false;
    ref.read(windowEmphasisProvider.notifier).clear();
    ref.read(desktopVisibleProvider.notifier).restore();
    bool started = false;
    for (final item
        in ref.read(homeGridControllerProvider).value?.apps ??
            const <HomeGridItem>[]) {
      final app = item.app;
      if (app == null || desktopApplicationRecentId(app.id) != id) continue;
      started = await ref.read(appLauncherProvider).launch(app);
      break;
    }
    if (!started && ref.context.mounted) {
      final layout = ref.read(deskDisplayLayoutProvider);
      final output =
          layout?.outputs
              .where((output) => output.monitorId == monitorId)
              .firstOrNull ??
          layout?.mainOutput;
      for (final app
          in ref.read(localFlutterApplicationRegistryProvider).applications) {
        if (localApplicationRecentId(app.id) != id) continue;
        final size = ref.read(desktopWorkspaceProvider).viewSize;
        started = ref
            .read(localFlutterApplicationLauncherProvider)
            .launch(
              app.id,
              availableBounds: output != null
                  ? layout!.workAreaOf(output)
                  : Offset.zero & (size.isEmpty ? const Size(1280, 720) : size),
              title: app.titleFor(ref.context),
            );
        break;
      }
    }
    if (started && ref.context.mounted) {
      ref.read(applicationRecentsProvider.notifier).record(id);
    }
    return started;
  }

  @override
  void activateWindow(int id) {
    ref.read(windowEmphasisProvider.notifier).clear();
    ref.read(desktopVisibleProvider.notifier).restore();
    for (final window in ref.read(referenceShellProvider).desk.openAppWindows) {
      if (window.objectId != id) continue;
      ref.read(desktopWorkspaceProvider.notifier).activate(id);
      ref.read(referenceShellProvider.notifier).focusWindow(window);
      return;
    }
  }

  @override
  void minimizeWindow(int id) {
    ref.read(windowEmphasisProvider.notifier).clear();
    for (final window in ref.read(referenceShellProvider).desk.openAppWindows) {
      if (window.objectId != id) continue;
      ref.read(denialBridgeProvider).minimizeWindow(window);
      return;
    }
  }

  @override
  VoidCallback addMinimizeTarget(int windowId, Rect? Function() target) =>
      ref.read(windowMinimizeTargetsProvider).add(windowId, target);

  @override
  void moveWindowToWorkspace(
    int id, {
    required int workspaceId,
    int? monitorId,
    bool follow = false,
  }) {
    for (final window in ref.read(referenceShellProvider).desk.openAppWindows) {
      if (window.objectId != id) continue;
      ref
          .read(denialBridgeProvider)
          .moveWindowToWorkspace(
            window,
            workspaceId: workspaceId,
            monitorId: monitorId,
            follow: follow,
          );
      return;
    }
  }

  @override
  void toggleLauncher() => onToggleLauncher();

  @override
  void openDashboard() => onOpenDashboard();
  @override
  void toggleDashboard() => onToggleDashboard();
  @override
  void toggleDesktop() => ref.read(desktopVisibleProvider.notifier).toggle();
  @override
  ProviderListenable<bool> get desktopVisible => desktopVisibleProvider;
  @override
  Widget buildApplicationIcon(BuildContext context, String appId) =>
      _ApplicationIcon(appId: appId);

  @override
  Widget buildWindowPreview(BuildContext context, int windowId) =>
      _WindowPreview(windowId: windowId);
  @override
  VoidCallback emphasizeWindow(int windowId, {required int monitorId}) => ref
      .read(windowEmphasisProvider.notifier)
      .begin(windowId, monitorId: monitorId);
  @override
  ProviderListenable<Rect?> monitorBounds(int monitorId) =>
      _monitorBounds(monitorId);

  @override
  ProviderListenable<BatteryStatus> get battery => batteryProvider;
  @override
  ProviderListenable<double> get volume => _volume;
  @override
  ProviderListenable<bool> get volumeAvailable => _volumeAvailable;
  @override
  ProviderListenable<WifiNetwork?> get connectedWifi => _connectedWifi;
  @override
  ProviderListenable<bool> get muted =>
      quickSettingsProvider.select((state) => state.muted);
  @override
  void setMuted(bool value) =>
      ref.read(quickSettingsProvider.notifier).setMuted(value);
  @override
  void beginVolumeInteraction() =>
      ref.read(quickSettingsProvider.notifier).beginVolumeInteraction();
  @override
  void setVolume(double value) =>
      ref.read(quickSettingsProvider.notifier).setDashboardVolume(value);
  @override
  void commitVolume(double value) =>
      ref.read(quickSettingsProvider.notifier).commitDashboardVolume(value);
  @override
  ProviderListenable<LoadSeries> get cpu => cpuUsageProvider;
  @override
  ProviderListenable<List<GpuLoad>> get gpus => gpuUsageProvider;
  @override
  ProviderListenable<AsyncValue<DateTime>> get clock => clockProvider;
  @override
  ProviderListenable<AsyncValue<MprisPlaybackState>> get media =>
      mediaPlaybackProvider;
  @override
  ProviderListenable<AsyncValue<List<MprisPlaybackState>>> get mediaPlayers =>
      mediaPlayersProvider;
  @override
  ProviderListenable<MediaCommands> get mediaCommands => _mediaCommands;
  @override
  ProviderListenable<Color> get accent => _accent;
  @override
  ProviderListenable<bool> get workspacesEnabled => _workspacesEnabled;
  @override
  ProviderListenable<bool> get trayVisible => _trayVisible;
  @override
  ProviderListenable<List<String>> get trayItemIds => _trayItemIds;
  @override
  ProviderListenable<WorkspaceStatus> workspace(int monitorId) =>
      _workspace(monitorId);
  @override
  ProviderListenable<AsyncValue<Uint8List?>> imageBytes(String path) =>
      notificationStaticImageProvider(path);
  @override
  void switchWorkspace({required int monitorId, required int workspaceId}) =>
      ref
          .read(denialBridgeProvider)
          .switchWorkspace(monitorId: monitorId, workspaceId: workspaceId);
  @override
  void openPowerSettings() => onOpenPowerSettings();
  @override
  MouseCursor get normalCursor => ShellMouseCursors.normal;
  @override
  MouseCursor get linkCursor => ShellMouseCursors.link;
  @override
  ShellStrings strings(BuildContext context) => _Strings(context);
  @override
  Widget buildSystemTray(
    BuildContext context, {
    required bool horizontal,
    bool wrap = false,
    Color? foregroundColor,
    List<String>? itemIds,
  }) => _DesktopSystemTray(
    horizontal: horizontal,
    wrap: wrap,
    foregroundColor: foregroundColor,
    itemIds: itemIds,
  );
}

class _WindowPreview extends ConsumerWidget {
  const _WindowPreview({required this.windowId});
  final int windowId;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final (:locked, :window) = ref.watch(
      referenceShellProvider.select(
        (state) => (
          locked: state.locked,
          window: state.openAppWindowsByObjectId[windowId],
        ),
      ),
    );
    if (locked || window == null) return const SizedBox.shrink();
    final size = window.presentationCoordinateRect.size;
    if (window.isLocalFlutter ||
        size.isEmpty ||
        window.mainVisibleSurfaceIds.isEmpty) {
      return Center(
        child: SizedBox.square(
          dimension: 48,
          child: _ApplicationIcon(appId: window.appId),
        ),
      );
    }
    // Share the actual client textures, including subsurfaces and buffer
    // transforms. DesktopInputLayoutPublisher already keeps active-workspace
    // and minimized client surfaces presentation-visible. No screenshots,
    // client resize, or duplicate local Flutter application host is involved.
    return IgnorePointer(
      child: ExcludeSemantics(
        child: ClipRect(
          child: FittedBox(
            fit: BoxFit.contain,
            child: SizedBox.fromSize(
              size: size,
              child: WindowSurfaceTree(
                window: window,
                filterQuality: FilterQuality.low,
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _ApplicationIcon extends ConsumerWidget {
  const _ApplicationIcon({required this.appId});
  final String appId;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final local = ref.watch(localFlutterApplicationRegistryProvider)[appId];
    if (local != null) {
      return AppIconSlot(
        path: null,
        symbol: local.icon,
        original: Icon(local.icon, size: 28),
      );
    }
    final normalizedId = _normalizeDesktopAppId(appId);
    final path = ref.watch(
      _applicationIconPaths.select((icons) => icons[normalizedId]),
    );
    return AppIconSlot(
      path: path,
      original: AppIconImage(iconPath: path),
    );
  }
}

class _DesktopSystemTray extends ConsumerWidget {
  const _DesktopSystemTray({
    required this.horizontal,
    required this.wrap,
    this.foregroundColor,
    this.itemIds,
  });
  final bool horizontal;
  final bool wrap;
  final Color? foregroundColor;
  final List<String>? itemIds;
  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final items = ref.watch(systemTrayProvider);
    final byId = {for (final item in items) item.id: item};
    return SystemTrayModule(
      wrap: wrap,
      horizontal: horizontal,
      accent: foregroundColor ?? context.shellTheme.accent,
      items: itemIds == null
          ? items
          : [for (final id in itemIds!.toSet()) ?byId[id]],
    );
  }
}

final class _MediaCommands implements MediaCommands {
  const _MediaCommands(this.service);
  final MediaPlayerService service;
  @override
  MprisPlaybackState get current => service.current;
  @override
  Future<void> previous() => service.previous();
  @override
  Future<void> playPause() => service.playPause();
  @override
  Future<void> next() => service.next();
  @override
  Future<void> seek(Duration position) => service.seek(position);
  @override
  Future<void> choosePlayer(String? serviceName) => service.choose(serviceName);
}

// Instances are created during build and not retained by the adapter.
final class _Strings implements ShellStrings {
  const _Strings(this.context);
  final BuildContext context;
  @override
  String time(DateTime value) => localizedTime(context, value);
  @override
  String shortDate(DateTime value) => localizedShortDate(context, value);
  @override
  String batteryLine(String state, int capacity) =>
      localizedBatteryLine(context.l10n, state, capacity);
  @override
  String numberValue(int value) => context.l10n.numberValue(value);
  @override
  String workspaceLabel(int workspace) =>
      context.l10n.workspaceLabel(workspace);
  @override
  String get batteryTitle => context.l10n.batteryTitle;
  @override
  String get volumeTitle => context.l10n.commonVolume;
  @override
  String get wifiTitle => context.l10n.commonWifi;
  @override
  String get notConnected => context.l10n.commonNotConnected;
  @override
  String get openDashboard => context.l10n.settingsShortcutActionOpenDashboard;
  @override
  String get percentSign => context.l10n.percentSign;
  @override
  String get celsiusUnit => context.l10n.celsiusUnit;
  @override
  String get metricCpu => context.l10n.metricCpu;
  @override
  String get mediaControls => context.l10n.mediaControls;
  @override
  String get mediaNowPlaying => context.l10n.mediaNowPlaying;
  @override
  String get mediaPrevious => context.l10n.mediaPrevious;
  @override
  String get mediaNext => context.l10n.mediaNext;
  @override
  String get mediaPlay => context.l10n.mediaPlay;
  @override
  String get mediaPause => context.l10n.mediaPause;
  @override
  String get workspaceOccupied => context.l10n.workspaceOccupied;
  @override
  String get workspaceEmpty => context.l10n.workspaceEmpty;
  @override
  String get workspaceActive => context.l10n.workspaceActive;
}
