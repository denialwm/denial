import 'dart:typed_data';

import 'package:denial_sdk/system.dart';
import 'package:flutter/foundation.dart' show setEquals;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show ProviderListenable;

import 'system_services.dart' show WifiNetwork;

/// Public read-only workspace projection, without desktop-controller exposure.
class WorkspaceStatus {
  WorkspaceStatus({
    required this.count,
    required this.active,
    required Set<int> occupied,
    Set<int> wantsAttention = const {},
  }) : occupied = Set.unmodifiable(occupied),
       wantsAttention = Set.unmodifiable(wantsAttention);

  final int count;
  final int active;
  final Set<int> occupied;

  /// The workspaces with a window that wants attention
  /// ([ApplicationWindow.wantsAttention]). [ShellWindowServices.windows] leaves
  /// out the windows of other workspaces; the minimized and the pinned ones it
  /// always has, so they are not counted here.
  final Set<int> wantsAttention;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is WorkspaceStatus &&
          other.count == count &&
          other.active == active &&
          setEquals(other.occupied, occupied) &&
          setEquals(other.wantsAttention, wantsAttention);

  @override
  int get hashCode => Object.hash(
    count,
    active,
    Object.hashAllUnordered(occupied),
    Object.hashAllUnordered(wantsAttention),
  );
}

/// A user application window, without native surfaces or controller access.
class ApplicationWindow {
  const ApplicationWindow({
    required this.id,
    required this.appId,
    required this.title,
    required this.active,
    required this.minimized,
    this.tiled = false,
    this.previewSize = Size.zero,
    this.wantsAttention = false,
  });
  final int id;
  final String appId;
  final String title;
  final bool active;
  final bool minimized;

  /// The app asked for the user and the window has not had the focus since.
  final bool wantsAttention;

  /// The desktop layout manages this window as a tile.
  final bool tiled;

  /// Logical bounds of the content rendered by [ShellWindowServices.buildWindowPreview].
  /// Zero means the window has not supplied usable dimensions yet.
  final Size previewSize;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is ApplicationWindow &&
          other.id == id &&
          other.appId == appId &&
          other.title == title &&
          other.active == active &&
          other.minimized == minimized &&
          other.wantsAttention == wantsAttention &&
          other.tiled == tiled &&
          other.previewSize == previewSize;

  @override
  int get hashCode => Object.hash(
    id,
    appId,
    title,
    active,
    minimized,
    wantsAttention,
    tiled,
    previewSize,
  );
}

/// A catalog entry that can be retained by panels even when no window exists.
/// [id] is the opaque, persistent launch identity; [appId] is used for icons.
class LaunchableApplication {
  const LaunchableApplication({
    required this.id,
    required this.appId,
    required this.name,
    required this.windowAppIds,
  });
  final String id;
  final String appId;
  final String name;
  final List<String> windowAppIds;
}

abstract interface class MediaCommands {
  MprisPlaybackState get current;
  Future<void> previous();
  Future<void> playPause();
  Future<void> next();

  /// Moves the current track to [position]; nothing happens unless the player
  /// is [MprisPlaybackState.seekable].
  Future<void> seek(Duration position);

  /// Controls the player with this [MprisPlaybackState.serviceName] for as long
  /// as it runs. With null, the player that plays.
  Future<void> choosePlayer(String? serviceName);
}

/// Window projections and presentation actions supplied by the host.
abstract interface class ShellWindowServices {
  ProviderListenable<List<ApplicationWindow>> windows(int monitorId);
  void activateWindow(int id);

  /// Minimizes through the compositor, including removal from the tile layout.
  void minimizeWindow(int id);

  /// Makes a window minimize into [target] and come back out of it, such as its
  /// button in a dock. [target] is asked when a motion begins, for a rectangle
  /// in the shell scene's coordinate space; null leaves the motion as without
  /// one. The newest target of a window that gives a rectangle counts. Call the
  /// returned release once the button is gone.
  ///
  /// [ShellMinimizeTarget] does all of this for a widget.
  VoidCallback addMinimizeTarget(int windowId, Rect? Function() target);

  /// Moves a window to [workspaceId], 1 to [WorkspaceStatus.count], on its own
  /// monitor or on [monitorId]. With [follow] the monitor shows that workspace
  /// and the window keeps the focus; without it the user stays where they are.
  /// Nothing happens without workspaces, see
  /// [ShellWorkspaceServices.workspacesEnabled].
  void moveWindowToWorkspace(
    int id, {
    required int workspaceId,
    int? monitorId,
    bool follow = false,
  });

  /// Live client content, fitted without resizing the window or forwarding input.
  /// Unavailable content uses an icon; the host owns the underlying textures.
  Widget buildWindowPreview(BuildContext context, int windowId);

  /// Temporarily fades other windows on the monitor's current workspace.
  /// Does not activate, raise or restore the target. Release on hover exit,
  /// dismissal and disposal; releasing an old request cannot cancel a newer one.
  VoidCallback emphasizeWindow(int windowId, {required int monitorId});
}

/// Catalog identities, application icons and native-backed launching.
abstract interface class ShellApplicationServices {
  ProviderListenable<List<LaunchableApplication>> get applications;

  /// False means unavailable or rejected. Never execute persisted command lines.
  Future<bool> launchApplication(String id, {int? monitorId});
  Widget buildApplicationIcon(BuildContext context, String appId);
}

/// Host-owned desktop presentation and navigation.
abstract interface class ShellDesktopServices {
  /// Reveals the desktop across outputs while preserving native window state.
  void toggleDesktop();
  ProviderListenable<bool> get desktopVisible;
  void toggleLauncher();

  /// Opens the host's dashboard, including from touch-only desktop controls.
  void openDashboard();
  void toggleDashboard();
  void openPowerSettings();
}

/// Output geometry and workspace projections/actions.
abstract interface class ShellWorkspaceServices {
  /// Logical bounds in the shell scene's coordinate space.
  ProviderListenable<Rect?> monitorBounds(int monitorId);
  ProviderListenable<bool> get workspacesEnabled;
  ProviderListenable<WorkspaceStatus> workspace(int monitorId);
  void switchWorkspace({required int monitorId, required int workspaceId});
}

/// Read-only system status. Providers retain their host-owned lifetimes.
abstract interface class ShellTelemetryServices {
  ProviderListenable<BatteryStatus> get battery;
  ProviderListenable<LoadSeries> get cpu;
  ProviderListenable<List<GpuLoad>> get gpus;
  ProviderListenable<AsyncValue<DateTime>> get clock;
}

/// Output volume shares the host's state and interaction reconciliation.
abstract interface class ShellAudioServices {
  /// The output volume, 0 while [volumeAvailable] is false.
  ProviderListenable<double> get volume;

  /// Whether an audio service has reported the volume. Until it has, show the
  /// volume as unavailable: interactions are ignored.
  ProviderListenable<bool> get volumeAvailable;

  /// Whether the output is muted. Muting keeps [volume] as it is.
  ProviderListenable<bool> get muted;
  void setMuted(bool value);
  void beginVolumeInteraction();
  void setVolume(double value);
  void commitVolume(double value);
}

/// The connected Wi-Fi network, including its current signal strength.
abstract interface class ShellConnectivityServices {
  ProviderListenable<WifiNetwork?> get connectedWifi;
}

/// Media playback state and semantic controls.
abstract interface class ShellMediaServices {
  ProviderListenable<AsyncValue<MprisPlaybackState>> get media;

  /// Every player there is, for [MediaCommands.choosePlayer].
  ProviderListenable<AsyncValue<List<MprisPlaybackState>>> get mediaPlayers;
  ProviderListenable<MediaCommands> get mediaCommands;
}

/// Shared visual resources and locale-dependent labels.
abstract interface class ShellPresentationServices {
  ProviderListenable<Color> get accent;
  ProviderListenable<AsyncValue<Uint8List?>> imageBytes(String path);
  MouseCursor get normalCursor;
  MouseCursor get linkCursor;
  ShellStrings strings(BuildContext context);
}

/// StatusNotifier identities and the host's menu/input renderer.
abstract interface class ShellTrayServices {
  ProviderListenable<bool> get trayVisible;
  ProviderListenable<List<String>> get trayItemIds;

  /// Null renders all items; a subset renders these IDs in order, ignoring
  /// removed IDs. Native activation and menu ownership remain host-side.
  Widget buildSystemTray(
    BuildContext context, {
    required bool horizontal,
    bool wrap = false,
    Color? foregroundColor,
    List<String>? itemIds,
  });
}

/// The complete host bundle supplied to composed surfaces and actions.
/// Feature widgets/helpers should request the focused capability they need.
/// Existing plugin calls remain available through this aggregate interface.
abstract interface class ShellServices
    implements
        ShellWindowServices,
        ShellApplicationServices,
        ShellDesktopServices,
        ShellWorkspaceServices,
        ShellTelemetryServices,
        ShellAudioServices,
        ShellConnectivityServices,
        ShellMediaServices,
        ShellPresentationServices,
        ShellTrayServices {}

/// Localized platform labels/formatters; implementations depend on the locale.
abstract interface class ShellStrings {
  String time(DateTime value);
  String shortDate(DateTime value);
  String batteryLine(String state, int capacity);
  String numberValue(int value);
  String workspaceLabel(int workspace);
  String get batteryTitle;
  String get volumeTitle;
  String get wifiTitle;
  String get notConnected;
  String get openDashboard;
  String get percentSign;
  String get celsiusUnit;
  String get metricCpu;
  String get mediaControls;
  String get mediaNowPlaying;
  String get mediaPrevious;
  String get mediaNext;
  String get mediaPlay;
  String get mediaPause;
  String get workspaceOccupied;
  String get workspaceEmpty;
  String get workspaceActive;
}

/// Makes explicitly supplied services available below one composed component.
class ShellServicesScope extends InheritedWidget {
  const ShellServicesScope({
    required this.services,
    required super.child,
    super.key,
  });
  final ShellServices services;

  static ShellServices of(BuildContext context) {
    final scope = context
        .dependOnInheritedWidgetOfExactType<ShellServicesScope>();
    if (scope == null) throw StateError('ShellServicesScope is missing.');
    return scope.services;
  }

  @override
  bool updateShouldNotify(ShellServicesScope oldWidget) =>
      !identical(services, oldWidget.services);
}

/// Makes windows minimize into [child] and come back out of it.
class ShellMinimizeTarget extends StatefulWidget {
  const ShellMinimizeTarget({
    required this.windowIds,
    required this.child,
    super.key,
  });

  final Iterable<int> windowIds;
  final Widget child;

  @override
  State<ShellMinimizeTarget> createState() => _ShellMinimizeTargetState();
}

class _ShellMinimizeTargetState extends State<ShellMinimizeTarget> {
  final Map<int, VoidCallback> _releases = <int, VoidCallback>{};
  ShellServices? _services;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final services = ShellServicesScope.of(context);
    if (identical(services, _services)) return;
    _releaseAll();
    _services = services;
    _addNew();
  }

  @override
  void didUpdateWidget(ShellMinimizeTarget oldWidget) {
    super.didUpdateWidget(oldWidget);
    final ids = widget.windowIds.toSet();
    _releases.removeWhere((id, release) {
      if (ids.contains(id)) return false;
      release();
      return true;
    });
    _addNew();
  }

  void _addNew() {
    for (final id in widget.windowIds) {
      _releases[id] ??= _services!.addMinimizeTarget(id, _place);
    }
  }

  void _releaseAll() {
    for (final release in _releases.values) {
      release();
    }
    _releases.clear();
  }

  Rect? _place() {
    final box = mounted ? context.findRenderObject() : null;
    return box is RenderBox && box.attached && box.hasSize
        ? MatrixUtils.transformRect(
            box.getTransformTo(null),
            Offset.zero & box.size,
          )
        : null;
  }

  @override
  void dispose() {
    _releaseAll();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => widget.child;
}
