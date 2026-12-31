import 'dart:async';
import 'dart:math' as math;

import 'package:denial_flutter_sdk/effects.dart';
import 'package:denial_flutter_sdk/environment.dart' show frontCameraProvider;
import 'package:denial_flutter_sdk/input.dart';
import 'package:denial_flutter_sdk/panels.dart';
import 'package:denial_flutter_sdk/services.dart';
import 'package:denial_flutter_sdk/surfaces.dart'
    show ShellSurfaceEnvironment, ShellSurfacePlacement;
import 'package:denial_flutter_sdk/theme.dart';
import 'package:denial_sdk/system.dart';
import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'sparkline_geometry.dart';

part 'desktop_system_bar_components.dart';
part 'desktop_system_bar_media.dart';
part 'desktop_workspace_indicator.dart';

/// The desktop system bar. Its strip is reserved from the window work area,
/// so windows maximize beside it while true fullscreen covers it.
///
/// The strip itself paints nothing: modules float as borderless pill cards
/// over the bare wallpaper, and every card follows the wallpaper's extracted
/// accent. Cards cluster at the trailing edge of the strip and spring in one
/// after another when the bar mounts. [_BarLayout] says where they are when the
/// strip is short or a phone's camera is in it.
const systemBarBatteryButtonKey = ValueKey<String>('system-bar-battery-button');
const systemBarClockButtonKey = ValueKey<String>('system-bar-clock-button');

class _DesktopSystemBarContent extends ConsumerStatefulWidget {
  const _DesktopSystemBarContent({
    required this.environment,
    required this.onOpenPowerSettings,
    required this.onOpenDashboard,
  });

  static const double _edgePadding = 8.0;
  static const double _cardMargin = 5.0;
  static const double _cardGap = 8.0;

  final ShellSurfaceEnvironment environment;
  final VoidCallback onOpenPowerSettings;
  final VoidCallback onOpenDashboard;

  int get monitorId => environment.output.monitorId;
  PanelEdge get side =>
      environment.settings.layout.systemBarSide ?? PanelEdge.top;

  /// What a front camera that makes [hole] in the screen takes along the
  /// inside of the bar, a gap on each side of it included.
  ({double start, double end})? cameraAlong(Rect? hole) {
    if (hole == null) return null;
    final bar = ShellSurfacePlacement.edgeBounds(
      Offset.zero & environment.output.logicalRect.size,
      side,
      environment.settings.layout.systemBarThickness,
    );
    if (!bar.deflate(_cardMargin).overlaps(hole)) return null;
    final (from, to) = side.isHorizontal
        ? (hole.left, hole.right)
        : (hole.top, hole.bottom);
    return (
      start: from - _cardGap - _edgePadding,
      end: to + _cardGap - _edgePadding,
    );
  }

  @override
  ConsumerState<_DesktopSystemBarContent> createState() =>
      _DesktopSystemBarContentState();
}

class _DesktopSystemBarContentState
    extends ConsumerState<_DesktopSystemBarContent> {
  // Keep one stable BackdropKey across rebuilds so overview toggles and
  // telemetry updates do not churn BackdropGroup IDs and invalidate the
  // shared top-bar frost cache.
  final BackdropKey _backdropKey = BackdropKey();

  @override
  Widget build(BuildContext context) {
    final monitorId = widget.monitorId;
    final side = widget.side;
    final onOpenPowerSettings = widget.onOpenPowerSettings;
    final onOpenDashboard = widget.onOpenDashboard;
    final accent = WallpaperAccent(
      ref.watch(context.presentationServices.accent),
    );
    final batteryVisible = ref.watch(
      context.telemetryServices.battery.select(
        (battery) => battery.capacity != null,
      ),
    );
    final cpuVisible = ref.watch(
      context.telemetryServices.cpu.select((cpu) => cpu.current != null),
    );
    final gpuCount = ref.watch(
      context.telemetryServices.gpus.select((gpus) => gpus.length),
    );
    final mediaVisible = ref.watch(
      context.mediaServices.media.select(
        (media) => media.value?.available ?? false,
      ),
    );
    final trayVisible = ref.watch(context.trayServices.trayVisible);
    final horizontal = side.isHorizontal;
    final axis = horizontal ? Axis.horizontal : Axis.vertical;
    final cards = Flex(
      direction: axis,
      mainAxisSize: MainAxisSize.min,
      children: [
        if (mediaVisible)
          _SystemBarEntrance(
            key: const ValueKey('system-bar-media'),
            index:
                (cpuVisible ? 1 : 0) + gpuCount + (batteryVisible ? 1 : 0) + 1,
            horizontal: horizontal,
            child: Padding(
              padding: horizontal
                  ? const EdgeInsets.only(
                      right: _DesktopSystemBarContent._cardGap,
                    )
                  : const EdgeInsets.only(
                      bottom: _DesktopSystemBarContent._cardGap,
                    ),
              child: _SystemBarCard(
                accent: accent,
                child: _MediaStatusProviderModule(accent: accent, side: side),
              ),
            ),
          ),
        if (batteryVisible)
          _SystemBarEntrance(
            key: const ValueKey('system-bar-battery'),
            index: (cpuVisible ? 1 : 0) + gpuCount + 1,
            horizontal: horizontal,
            child: Padding(
              padding: horizontal
                  ? const EdgeInsets.only(
                      right: _DesktopSystemBarContent._cardGap,
                    )
                  : const EdgeInsets.only(
                      bottom: _DesktopSystemBarContent._cardGap,
                    ),
              child: _BatteryStatusCard(
                accent: accent,
                onPressed: onOpenPowerSettings,
              ),
            ),
          ),
        if (gpuCount > 0)
          _GpuStatusCards(
            accent: accent,
            horizontal: horizontal,
            cpuVisible: cpuVisible,
          ),
        if (cpuVisible) _CpuStatusCard(accent: accent, horizontal: horizontal),
        _SystemBarEntrance(
          key: const ValueKey('system-bar-clock'),
          index: 0,
          horizontal: horizontal,
          child: _SystemBarButton(
            key: systemBarClockButtonKey,
            accent: accent,
            label: context.pluginStrings.openDashboard,
            onPressed: onOpenDashboard,
            child: _ClockStatusModule(accent: accent),
          ),
        ),
      ],
    );
    final camera = ref.watch(frontCameraProvider);
    final workspacesEnabled = ref.watch(
      context.workspaceServices.workspacesEnabled,
    );
    return BackdropGroup(
      backdropKey: _backdropKey,
      child: Padding(
        padding: horizontal
            ? const EdgeInsets.symmetric(
                horizontal: _DesktopSystemBarContent._edgePadding,
                vertical: _DesktopSystemBarContent._cardMargin,
              )
            : const EdgeInsets.symmetric(
                horizontal: _DesktopSystemBarContent._cardMargin,
                vertical: _DesktopSystemBarContent._edgePadding,
              ),
        child: CustomMultiChildLayout(
          delegate: _BarLayout(
            horizontal: horizontal,
            camera: widget.cameraAlong(
              camera?.holeIn(widget.environment.output),
            ),
          ),
          children: [
            if (trayVisible)
              LayoutId(
                id: _BarPart.tray,
                child: SingleChildScrollView(
                  scrollDirection: axis,
                  child: _SystemBarEntrance(
                    key: const ValueKey('system-bar-tray'),
                    index: 0,
                    horizontal: horizontal,
                    child: _SystemBarCard(
                      accent: accent,
                      child: _SystemTrayStatusModule(horizontal: horizontal),
                    ),
                  ),
                ),
              ),
            LayoutId(
              id: _BarPart.cards,
              child: SingleChildScrollView(
                scrollDirection: axis,
                reverse: true,
                child: cards,
              ),
            ),
            if (workspacesEnabled)
              LayoutId(
                id: _BarPart.workspaces,
                child: DesktopSystemBarIndicatorSlot(
                  horizontal: horizontal,
                  child: _WorkspaceIndicator(
                    monitorId: monitorId,
                    horizontal: horizontal,
                    accent: accent,
                  ),
                ),
              ),
          ],
        ),
      ),
    );
  }
}

enum _BarPart { tray, workspaces, cards }

/// The tray at the start of the bar, the cards at its end and the workspaces in
/// the middle, none over another and none under a phone's camera.
///
/// Beside a camera in the middle the workspaces are on the tray's side. Where
/// the cards need the middle, the workspaces move towards the tray. What still
/// does not fit scrolls: the cards rest at the clock, the tray at its start.
class _BarLayout extends MultiChildLayoutDelegate {
  _BarLayout({required this.horizontal, required this.camera});

  final bool horizontal;
  final ({double start, double end})? camera;

  @override
  void performLayout(Size size) {
    const gap = _DesktopSystemBarContent._cardGap;
    final length = horizontal ? size.width : size.height;
    var start = 0.0;
    var end = length;
    ({double start, double end})? middle;
    if (camera case final camera?) {
      final along = (camera.start + camera.end) / 2 / length;
      if ((along - 0.5).abs() < 0.1) {
        middle = camera;
      } else if (along < 0.5) {
        start = camera.end;
      } else {
        end = camera.start;
      }
    }

    final workspaces = _lay(_BarPart.workspaces, end - start, size);
    var place = middle == null
        ? (length - workspaces) / 2
        : middle.start - workspaces;
    place = math.max(start, place);
    final beside = workspaces > 0 ? gap : 0.0;
    final tray = _lay(_BarPart.tray, place - beside - start, size);
    final afterTray = tray > 0 ? start + tray + gap : start;
    final taken = workspaces + beside;
    final cards = _lay(
      _BarPart.cards,
      end - (middle?.end ?? afterTray + taken),
      size,
    );
    if (middle == null) {
      place = math.max(afterTray, math.min(place, end - cards - taken));
    }
    _put(_BarPart.tray, start);
    _put(_BarPart.workspaces, place);
    _put(_BarPart.cards, end - cards);
  }

  /// How much of [room] along the bar [part] takes.
  double _lay(_BarPart part, double room, Size bar) {
    if (!hasChild(part)) return 0;
    final along = math.max(0.0, room);
    final size = layoutChild(
      part,
      horizontal
          ? BoxConstraints(maxWidth: along).tighten(height: bar.height)
          : BoxConstraints(maxHeight: along).tighten(width: bar.width),
    );
    return horizontal ? size.width : size.height;
  }

  void _put(_BarPart part, double at) {
    if (hasChild(part)) {
      positionChild(part, horizontal ? Offset(at, 0) : Offset(0, at));
    }
  }

  @override
  bool shouldRelayout(_BarLayout oldDelegate) =>
      oldDelegate.horizontal != horizontal || oldDelegate.camera != camera;
}

/// Shrink-wraps the workspace pill along the bar's main axis.
///
/// System-bar cards intentionally fill the cross axis. Without this flex
/// boundary, the room [_BarLayout] offers also gives the pill a bounded main
/// axis, causing its backdrop-filter clip to cover all of that room.
class DesktopSystemBarIndicatorSlot extends StatelessWidget {
  const DesktopSystemBarIndicatorSlot({
    required this.horizontal,
    required this.child,
    super.key,
  });

  final bool horizontal;
  final Widget child;

  @override
  Widget build(BuildContext context) {
    return Flex(
      direction: horizontal ? Axis.horizontal : Axis.vertical,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[child],
    );
  }
}

/// Keeps changes to tray contents out of the complete system-bar build.
class _SystemTrayStatusModule extends ConsumerWidget {
  const _SystemTrayStatusModule({required this.horizontal});

  final bool horizontal;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    return context.trayServices.buildSystemTray(
      context,
      horizontal: horizontal,
    );
  }
}

/// Default bar presentation, supplied entirely by the plugin package.
class DesktopSystemBar extends StatelessWidget {
  const DesktopSystemBar({
    required this.environment,
    required this.services,
    super.key,
  });
  final ShellSurfaceEnvironment environment;
  final ShellServices services;

  @override
  Widget build(BuildContext context) => ShellServicesScope(
    services: services,
    child: _DesktopSystemBarContent(
      environment: environment,
      onOpenPowerSettings: services.openPowerSettings,
      onOpenDashboard: services.openDashboard,
    ),
  );
}

extension _PluginContext on BuildContext {
  ShellTelemetryServices get telemetryServices => ShellServicesScope.of(this);
  ShellMediaServices get mediaServices => ShellServicesScope.of(this);
  ShellWorkspaceServices get workspaceServices => ShellServicesScope.of(this);
  ShellPresentationServices get presentationServices =>
      ShellServicesScope.of(this);
  ShellTrayServices get trayServices => ShellServicesScope.of(this);
  ShellStrings get pluginStrings => presentationServices.strings(this);
}
