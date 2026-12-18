import 'package:material_ui/material_ui.dart' show Icons;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/system_services.dart';

import '../../desktop/settings_application.dart';
import '../shade/quick_settings_tiles.dart';
import '../shade/shade_live_scope.dart';

class MobileDataTile extends ConsumerStatefulWidget {
  const MobileDataTile({super.key, this.active = true});

  /// True while the tile is shown in an active shade page. When false, the
  /// tile avoids subscribing to live modem state.
  final bool active;

  @override
  ConsumerState<MobileDataTile> createState() => _MobileDataTileState();
}

class _MobileDataTileState extends ConsumerState<MobileDataTile> {
  bool _busy = false;
  bool _failed = false;
  Widget? _frozen;

  @override
  Widget build(BuildContext context) {
    if (!widget.active || !ShadeLiveScope.of(context)) {
      return _frozen ?? const SizedBox.shrink();
    }
    final state =
        ref.watch(mobileNetworkProvider).value ?? const MobileNetworkSnapshot();
    final l10n = context.l10n;
    final subtitle = _failed
        ? l10n.mobileChangeFailed
        : state.modemPath == null
        ? l10n.mobileUnavailable
        : !state.radioPowered
        ? l10n.commonOff
        : state.locked
        ? l10n.simLocked
        : !state.enabled
        ? l10n.commonOff
        : state.connected
        ? (state.operatorName.isEmpty
              ? l10n.mobileConnected
              : state.operatorName)
        : l10n.mobileDisconnected;
    return _frozen = QuickTile(
      icon: Icons.network_cell_rounded,
      title: l10n.mobileData,
      subtitle: subtitle,
      active: state.enabled && state.radioPowered,
      enabled: state.canToggle && !_busy,
      busy: _busy,
      wide: true,
      onLongPress: () => ConnectionSettingsPage.mobile.open(ref),
      onTap: () async {
        setState(() {
          _busy = true;
          _failed = false;
        });
        try {
          await ref
              .read(mobileNetworkServiceProvider)
              .setEnabled(!state.enabled);
        } on Object {
          if (mounted) setState(() => _failed = true);
        } finally {
          if (mounted) setState(() => _busy = false);
        }
      },
    );
  }
}
