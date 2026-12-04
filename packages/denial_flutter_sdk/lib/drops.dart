/// Files, text and pictures dragged out of an application.
library;

import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'src/platform/bridge/shell_drop_client.dart';
import 'src/platform/denial_bridge_provider.dart';

/// What was dropped on an [ApplicationDropTarget].
@immutable
final class ApplicationDrop {
  const ApplicationDrop(this.mimeType, this.data);

  final String mimeType;

  /// Never empty, and at most 32 MiB.
  final Uint8List data;

  String get text => utf8.decode(data, allowMalformed: true);

  /// The dropped files, from a `text/uri-list`.
  List<Uri> get uris => [
    for (final line in const LineSplitter().convert(text))
      if (line.isNotEmpty && !line.startsWith('#')) ?Uri.tryParse(line),
  ];
}

/// Receives what is dragged out of a Wayland application and dropped here.
/// The application keeps what it dragged.
class ApplicationDropTarget extends ConsumerStatefulWidget {
  const ApplicationDropTarget({
    required this.mimeTypes,
    required this.onDrop,
    required this.builder,
    super.key,
  });

  /// Files come as `text/uri-list`. Of the types an application offers, the
  /// first one here is read.
  final List<String> mimeTypes;

  final ValueChanged<ApplicationDrop> onDrop;

  /// Told whether something this target takes is over it.
  final Widget Function(BuildContext context, bool hovered) builder;

  @override
  ConsumerState<ApplicationDropTarget> createState() =>
      _ApplicationDropTargetState();
}

class _ApplicationDropTargetState extends ConsumerState<ApplicationDropTarget> {
  late final BridgeShellDropClient _drops = ref
      .read(denialBridgeProvider)
      .shellDrops;
  bool _hovered = false;

  @override
  void initState() {
    super.initState();
    _drops.drag.addListener(_dragChanged);
  }

  @override
  void dispose() {
    _drops.drag.removeListener(_dragChanged);
    _drops.refuse(this);
    super.dispose();
  }

  void _dragChanged() => _setHovered(false);

  void _setHovered(bool hovered) {
    if (_hovered != hovered) setState(() => _hovered = hovered);
  }

  void _enter() {
    final offered = _drops.drag.value?.mimeTypes;
    if (offered == null) return;
    final mimeType = widget.mimeTypes.where(offered.contains).firstOrNull;
    if (mimeType == null) return;
    _drops.accept(this, mimeType, _dropped);
    _setHovered(true);
  }

  void _exit() {
    _drops.refuse(this);
    _setHovered(false);
  }

  void _dropped(String mimeType, Uint8List data) {
    if (mounted) widget.onDrop(ApplicationDrop(mimeType, data));
  }

  @override
  Widget build(BuildContext context) => MouseRegion(
    opaque: false,
    onEnter: (_) => _enter(),
    onExit: (_) => _exit(),
    child: widget.builder(context, _hovered),
  );
}
