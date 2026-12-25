import 'package:material_ui/material_ui.dart';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/shell.dart' show ShellOverlayHost;

import 'desktop_menu_style.dart';

/// The menu of an app in the launcher: the app's own shortcuts, then App
/// info. It covers the launcher's output, which its menu stays inside, and
/// lets every press through while the menu is closed.
class DesktopAppMenu extends StatefulWidget {
  const DesktopAppMenu({
    super.key,
    required this.onLaunchAction,
    required this.onOpenAppInfo,
    required this.onClosed,
  });

  final void Function(DesktopApp app, DesktopAppAction action) onLaunchAction;
  final ValueChanged<DesktopApp> onOpenAppInfo;

  /// The menu has closed, before the chosen row runs.
  final VoidCallback onClosed;

  @override
  State<DesktopAppMenu> createState() => DesktopAppMenuState();
}

class DesktopAppMenuState extends State<DesktopAppMenu> {
  final _menu = MenuController();
  DesktopApp? _app;

  bool get isOpen => _menu.isOpen;

  /// Opens the menu of [app] at [position], in global coordinates.
  Future<void> open(DesktopApp app, Offset position) async {
    setState(() => _app = app);
    // The press may first close the menu of another app.
    await WidgetsBinding.instance.endOfFrame;
    if (!mounted || !identical(_app, app)) return;
    final box = context.findRenderObject()! as RenderBox;
    _menu.open(position: box.globalToLocal(position));
  }

  void close() {
    _app = null;
    _menu.close();
  }

  Widget _row(String label, VoidCallback onPressed) => MenuItemButton(
    style: desktopMenuButtonStyle(context),
    onPressed: onPressed,
    child: DesktopMenuLabel(label),
  );

  @override
  Widget build(BuildContext context) {
    final app = _app;
    return LayoutBuilder(
      builder: (context, constraints) => ShellOverlayHost(
        // The shell has no WidgetsApp, which is what normally moves the focus
        // with the arrow keys and presses a button with Enter.
        child: Shortcuts(
          shortcuts: WidgetsApp.defaultShortcuts,
          child: Actions(
            actions: WidgetsApp.defaultActions,
            child: Align(
              alignment: Alignment.topLeft,
              child: MenuAnchor(
                controller: _menu,
                // The press that closes the menu does not close the launcher.
                consumeOutsideTap: true,
                clipBehavior: Clip.antiAlias,
                style: desktopMenuStyle(
                  context,
                  viewHeight: constraints.maxHeight,
                ),
                onClose: widget.onClosed,
                menuChildren: [
                  if (app != null) ...[
                    for (final action in app.actions)
                      _row(
                        action.name,
                        () => widget.onLaunchAction(app, action),
                      ),
                    if (app.actions.isNotEmpty) const DesktopMenuDivider(),
                    _row(
                      context.l10n.homeAppMenuAppInfo,
                      () => widget.onOpenAppInfo(app),
                    ),
                  ],
                ],
                child: const SizedBox.shrink(),
              ),
            ),
          ),
        ),
      ),
    );
  }
}
