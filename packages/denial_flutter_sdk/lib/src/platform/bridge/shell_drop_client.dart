import 'dart:convert';

import 'package:flutter/foundation.dart';

import 'context.dart';

/// A drag from an application, anywhere on the desktop.
final class ShellDrag {
  const ShellDrag(this.id, this.mimeTypes);
  final int id;
  final List<String> mimeTypes;
}

typedef ShellDropCallback = void Function(String mimeType, Uint8List data);

/// The native half is `wayland_frontend/shell_drop.rs`.
final class BridgeShellDropClient {
  BridgeShellDropClient(this._context);
  final BridgeContext _context;
  final _drag = ValueNotifier<ShellDrag?>(null);
  final _transfers = <int, (String, ShellDropCallback)>{};
  ({Object target, String mimeType, ShellDropCallback onDrop})? _accepted;

  ValueListenable<ShellDrag?> get drag => _drag;

  /// Takes the current drag as [mimeType] if it is dropped now.
  void accept(Object target, String mimeType, ShellDropCallback onDrop) {
    final drag = _drag.value;
    if (drag == null) return;
    _accepted = (target: target, mimeType: mimeType, onDrop: onDrop);
    _reply(drag, mimeType);
  }

  /// Does nothing once another target accepted the drag.
  void refuse(Object target) {
    final drag = _drag.value;
    if (drag == null || !identical(_accepted?.target, target)) return;
    _accepted = null;
    _reply(drag, null);
  }

  void _reply(ShellDrag drag, String? mimeType) {
    final reply = jsonEncode({'drag': drag.id, 'mime': mimeType});
    _context.platform
        .send(
          'denial/shell_drop',
          ByteData.sublistView(Uint8List.fromList(utf8.encode(reply))),
        )
        ?.catchError((Object _) => null);
  }

  Future<ByteData?> handleEvent(ByteData? packet) async {
    if (packet == null || packet.lengthInBytes < 9) return null;
    final id = packet.getUint64(1, Endian.little);
    final payload = Uint8List.sublistView(packet, 9);
    switch (packet.getUint8(0)) {
      case 1:
        _accepted = null;
        _drag.value = ShellDrag(id, utf8.decode(payload).split('\n'));
      case 2 when _drag.value?.id == id:
        _accepted = null;
        _drag.value = null;
      case 3 when _drag.value?.id == id:
        if (_accepted case final accepted?) {
          _transfers[id] = (accepted.mimeType, accepted.onDrop);
        }
        _accepted = null;
        _drag.value = null;
      case 4:
        final transfer = _transfers.remove(id);
        if (transfer != null && payload.isNotEmpty) {
          // The packet belongs to the engine and ends with this call.
          transfer.$2(transfer.$1, Uint8List.fromList(payload));
        }
    }
    return null;
  }

  void dispose() => _drag.dispose();
}
