import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'context.dart';

/// XDG activation tokens deniald mints for the shell, so an app the user
/// asks to show itself from the shell (a tray click) may take the focus.
final class BridgeActivationClient {
  BridgeActivationClient(this._context);

  final BridgeContext _context;
  static const String requestChannel = 'denial/activation_token';
  static const String stateChannel = 'denial/activation_token_state';

  /// deniald answers on its next loop turn; past this the app is asked
  /// without a token rather than not at all.
  static const Duration _timeout = Duration(milliseconds: 250);
  final Map<int, Completer<String?>> _pending = {};

  /// A one-shot token, or null where deniald does not hand them out (a
  /// standalone client on the control socket, a locked session).
  Future<String?> requestToken() {
    if (_context.useControlSocket || _context.platform.isDisposed) {
      return Future<String?>.value();
    }
    final id = _context.platform.nextRequestId();
    final completer = Completer<String?>();
    _pending[id] = completer;
    final request = ByteData(8)..setUint64(0, id, Endian.little);
    _context.platform.send(requestChannel, request)?.catchError((Object _) {
      _finish(id, null);
      return null;
    });
    return completer.future.timeout(
      _timeout,
      onTimeout: () {
        _pending.remove(id);
        return null;
      },
    );
  }

  Future<ByteData?> handleState(ByteData? data) async {
    if (data == null || data.lengthInBytes <= 8) return null;
    final id = data.getUint64(0, Endian.little);
    final bytes = data.buffer.asUint8List(
      data.offsetInBytes + 8,
      data.lengthInBytes - 8,
    );
    final String token;
    try {
      token = utf8.decode(bytes);
    } on FormatException {
      _finish(id, null);
      return null;
    }
    _finish(id, token);
    return null;
  }

  void _finish(int id, String? token) {
    final completer = _pending.remove(id);
    if (completer != null && !completer.isCompleted) {
      completer.complete(token);
    }
  }

  void dispose() {
    for (final completer in _pending.values) {
      if (!completer.isCompleted) completer.complete(null);
    }
    _pending.clear();
  }
}
