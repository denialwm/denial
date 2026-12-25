import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/input.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../features/default_shell/panel_composition.dart';
import 'desktop_app_menu.dart';
import 'desktop_application_launcher.dart';
import 'desktop_dashboard.dart';
import 'desktop_panel_edges.dart';
import 'desktop_panel_transition.dart';
import 'desktop_workspace.dart';

class DesktopPanelOverlay extends ConsumerStatefulWidget {
  const DesktopPanelOverlay({
    super.key,
    required this.viewSize,
    required this.shellOutputRect,
    required this.shellMonitorId,
    required this.otherOutputs,
    required this.edgePointer,
    required this.panelTravel,
    required this.applicationSearchFocusNode,
    required this.onOpenLauncher,
    required this.onDismissPanel,
    required this.onOpenDashboard,
    required this.onOpenSettings,
    required this.onCancelPanelClose,
    required this.onSchedulePanelClose,
    required this.onPanelOpened,
    required this.onLaunchApp,
    required this.onLaunchLocalApp,
    required this.onLaunchAppAction,
    required this.onOpenAppInfo,
  });

  final Size viewSize;
  final Rect? shellOutputRect;

  /// The output that holds the panels; null before the display layout.
  final int? shellMonitorId;

  /// The other outputs the pointer can cross to, in [shellOutputRect]'s units.
  final List<Rect> otherOutputs;
  final DesktopPanelEdgePointer edgePointer;
  final double panelTravel;
  final FocusNode applicationSearchFocusNode;
  final VoidCallback onOpenLauncher;
  final VoidCallback onDismissPanel;
  final VoidCallback onOpenDashboard;
  final VoidCallback onOpenSettings;
  final VoidCallback onCancelPanelClose;
  final VoidCallback onSchedulePanelClose;
  final VoidCallback onPanelOpened;
  final ValueChanged<DesktopApp> onLaunchApp;
  final ValueChanged<LocalFlutterApplication> onLaunchLocalApp;
  final void Function(DesktopApp app, DesktopAppAction action)
  onLaunchAppAction;
  final ValueChanged<DesktopApp> onOpenAppInfo;

  @override
  ConsumerState<DesktopPanelOverlay> createState() =>
      _DesktopPanelOverlayState();
}

class _DesktopPanelOverlayState extends ConsumerState<DesktopPanelOverlay> {
  DesktopApplicationLauncher? _applicationLauncher;
  DesktopDashboard? _dashboard;
  bool _launcherActive = false;
  bool _dashboardActive = false;
  final _appMenu = GlobalKey<DesktopAppMenuState>();

  void _showAppMenu(DesktopApp app, Offset position) =>
      _appMenu.currentState?.open(app, position);

  /// An app's menu reaches past the launcher, which stays open under it.
  void _schedulePanelClose() {
    if (_appMenu.currentState?.isOpen ?? false) return;
    widget.onSchedulePanelClose();
  }

  void _handleAppMenuClosed() {
    if (ref.read(desktopWorkspaceProvider).launcherOpen) {
      widget.applicationSearchFocusNode.requestFocus();
    }
  }

  void _handleLauncherClosed() {
    if (!mounted || !_launcherActive) {
      return;
    }
    if (ref.read(desktopWorkspaceProvider).panel == DesktopPanel.launcher) {
      return;
    }
    setState(() => _launcherActive = false);
  }

  void _handleDashboardClosed() {
    if (!mounted || !_dashboardActive) {
      return;
    }
    if (ref.read(desktopWorkspaceProvider).panel == DesktopPanel.dashboard) {
      return;
    }
    setState(() => _dashboardActive = false);
  }

  DesktopApplicationLauncher _cachedApplicationLauncher({
    required bool active,
  }) {
    final cached = _applicationLauncher;
    if (cached != null &&
        cached.active == active &&
        identical(cached.searchFocusNode, widget.applicationSearchFocusNode) &&
        cached.onEnter == widget.onCancelPanelClose &&
        cached.onExit == _schedulePanelClose &&
        cached.onDismiss == widget.onDismissPanel &&
        cached.onLaunch == widget.onLaunchApp &&
        cached.onLaunchLocal == widget.onLaunchLocalApp) {
      return cached;
    }
    return _applicationLauncher = DesktopApplicationLauncher(
      active: active,
      searchFocusNode: widget.applicationSearchFocusNode,
      onEnter: widget.onCancelPanelClose,
      onExit: _schedulePanelClose,
      onDismiss: widget.onDismissPanel,
      onLaunch: widget.onLaunchApp,
      onLaunchLocal: widget.onLaunchLocalApp,
      onShowMenu: _showAppMenu,
    );
  }

  DesktopDashboard _cachedDashboard({required bool active}) {
    final cached = _dashboard;
    if (cached != null &&
        cached.active == active &&
        cached.onEnter == widget.onCancelPanelClose &&
        cached.onExit == widget.onSchedulePanelClose &&
        cached.onOpenSettings == widget.onOpenSettings) {
      return cached;
    }
    return _dashboard = DesktopDashboard(
      active: active,
      onEnter: widget.onCancelPanelClose,
      onExit: widget.onSchedulePanelClose,
      onOpenSettings: widget.onOpenSettings,
    );
  }

  @override
  Widget build(BuildContext context) {
    final overlaySettings = ref.watch(
      shellSettingsProvider.select((settings) => settings.overlays),
    );
    final quietEdges = !overlaySettings.openOverFullscreen;
    final shellMonitorId = widget.shellMonitorId;
    final panelState = ref.watch(
      desktopWorkspaceProvider.select(
        (state) => (
          panel: state.panel,
          overviewActive: state.overviewActive,
          edgesResting:
              state.overviewActive ||
              (quietEdges && state.showsFullscreenOn(shellMonitorId)),
        ),
      ),
    );
    ref.listen(desktopWorkspaceProvider.select((state) => state.launcherOpen), (
      _,
      open,
    ) {
      if (!open) _appMenu.currentState?.close();
    });
    final launcherRect = DesktopMetrics.launcherRect(
      widget.viewSize,
      outputRect: widget.shellOutputRect,
      placement: overlaySettings.launcher,
    );
    final dashboardRect = DesktopMetrics.dashboardRect(
      widget.viewSize,
      outputRect: widget.shellOutputRect,
      placement: overlaySettings.dashboard,
    );
    final hasLauncher = ref.watch(desktopLauncherProvider) != null;
    final swipes = DesktopMetrics.panelSwipes(
      widget.viewSize,
      outputRect: widget.shellOutputRect,
      overlays: overlaySettings,
      hasLauncher: hasLauncher,
    );
    final launcherOpen =
        hasLauncher && panelState.panel == DesktopPanel.launcher;
    if (launcherOpen) {
      _launcherActive = true;
    } else if (!hasLauncher) {
      _launcherActive = false;
    }
    final launcherActive = launcherOpen || _launcherActive;
    final dashboardOpen = panelState.panel == DesktopPanel.dashboard;
    if (dashboardOpen) {
      _dashboardActive = true;
    }
    final dashboardActive = dashboardOpen || _dashboardActive;
    final panelOpen = launcherOpen || dashboardOpen;

    return Stack(
      fit: StackFit.expand,
      children: <Widget>[
        Positioned.fill(
          key: const ValueKey<String>('desktop-panel-dismiss-barrier'),
          child: ShellInputRegion(
            debugLabel: 'Desktop panel dismiss barrier',
            active: panelOpen,
            pointerPolicy: ShellPointerPolicy.fullScene,
            keyboardPolicy: ShellKeyboardPolicy.none,
            child: IgnorePointer(
              ignoring: !panelOpen,
              child: GestureDetector(
                behavior: HitTestBehavior.opaque,
                onTap: widget.onDismissPanel,
              ),
            ),
          ),
        ),
        if (hasLauncher && !launcherRect.isEmpty)
          Positioned.fromRect(
            key: const ValueKey<String>('desktop-launcher-position'),
            rect: launcherRect,
            child: DesktopPanelTransition(
              key: const ValueKey<String>('desktop-launcher-panel'),
              inputDebugLabel: 'Desktop application launcher',
              keyboardPolicy: ShellKeyboardPolicy.capture,
              maintainState: true,
              visible: launcherOpen,
              entryDirection: desktopPanelEntryDirection(
                overlaySettings.launcher.anchor.horizontal,
                overlaySettings.launcher.anchor.vertical,
              ),
              entryDistance: widget.panelTravel,
              onOpened: widget.onPanelOpened,
              onClosed: _handleLauncherClosed,
              child: _cachedApplicationLauncher(active: launcherActive),
            ),
          ),
        if (!dashboardRect.isEmpty)
          Positioned.fromRect(
            key: const ValueKey<String>('desktop-dashboard-position'),
            rect: dashboardRect,
            child: DesktopPanelTransition(
              key: const ValueKey<String>('desktop-dashboard-panel'),
              inputDebugLabel: 'Desktop dashboard',
              keyboardPolicy: ShellKeyboardPolicy.capture,
              maintainState: true,
              visible: dashboardOpen,
              entryDirection: desktopPanelEntryDirection(
                overlaySettings.dashboard.anchor.horizontal,
                overlaySettings.dashboard.anchor.vertical,
              ),
              entryDistance: widget.panelTravel,
              onOpened: widget.onPanelOpened,
              onClosed: _handleDashboardClosed,
              child: _cachedDashboard(active: dashboardActive),
            ),
          ),
        DesktopPanelEdgeTriggers(
          overWindows: true,
          pointer: widget.edgePointer,
          viewSize: widget.viewSize,
          shellOutputRect: widget.shellOutputRect,
          shellMonitorId: shellMonitorId,
          otherOutputs: widget.otherOutputs,
          onOpenLauncher: widget.onOpenLauncher,
          onOpenDashboard: widget.onOpenDashboard,
          onSchedulePanelClose: _schedulePanelClose,
        ),
        // Above the hover triggers: a finger has no hover. The compositor
        // hands a swipe over a window to the shell once it moves inward.
        if (!panelState.edgesResting) ...[
          if (swipes.launcher case final swipe?)
            Positioned.fromRect(
              rect: swipe.rect,
              child: DesktopPanelEdgeSwipe(
                edge: swipe.edge,
                onSwipe: widget.onOpenLauncher,
              ),
            ),
          if (swipes.dashboard case final swipe?)
            Positioned.fromRect(
              rect: swipe.rect,
              child: DesktopPanelEdgeSwipe(
                edge: swipe.edge,
                onSwipe: widget.onOpenDashboard,
              ),
            ),
        ],
        if (hasLauncher)
          Positioned.fromRect(
            rect: widget.shellOutputRect ?? Offset.zero & widget.viewSize,
            child: DesktopAppMenu(
              key: _appMenu,
              onLaunchAction: widget.onLaunchAppAction,
              onOpenAppInfo: widget.onOpenAppInfo,
              onClosed: _handleAppMenuClosed,
            ),
          ),
      ],
    );
  }
}
