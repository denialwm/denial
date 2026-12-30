import 'package:flutter/widgets.dart';

import 'package:denial_flutter_sdk/dashboard.dart' show ShellQuickTilePanel;

import '../../state/mobile_quick_tile_layout.dart';
import '../connectivity/mobile_connection_dialog.dart';

/// The panel of a plugin's quick tile, opened by a long press on the tile. It
/// is as tall as its content, up to the height of the Wi-Fi panel; from there
/// the content scrolls below the title.
class PluginTilePanelSurface extends StatelessWidget {
  const PluginTilePanelSurface({
    required this.panel,
    required this.onClose,
    super.key,
  });

  /// The Wi-Fi panel's 518 without the inset and border of the frame.
  static const double _maxContentHeight =
      518 - 2 * (QuickSettingsGridMetrics.gutter + 1);

  final ShellQuickTilePanel panel;
  final VoidCallback onClose;

  @override
  Widget build(BuildContext context) {
    // Made here, so the keyboard changing the panel's room on every frame does
    // not build the plugin's content again.
    final content = Builder(
      builder: (context) => panel.buildPanel(context, close: onClose),
    );
    return ShadeDialogFrame(
      height: null,
      builder: (context, _) => ConstrainedBox(
        constraints: const BoxConstraints(maxHeight: _maxContentHeight),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Padding(
              padding: const EdgeInsetsDirectional.fromSTEB(8, 2, 8, 0),
              child: ShadeDialogTitle(panel.panelTitle(context)),
            ),
            const SizedBox(height: QuickSettingsGridMetrics.gutter),
            Flexible(
              child: SingleChildScrollView(primary: false, child: content),
            ),
          ],
        ),
      ),
    );
  }
}
