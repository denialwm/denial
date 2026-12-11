import 'dart:async';
import 'dart:typed_data';

import '../denial_bridge_models.dart';
import '../system_control_protocol.dart';
import 'context.dart';

final class BridgeFlashlightClient {
  BridgeFlashlightClient(this._context);

  final BridgeContext _context;
  static const String _flashlightChannel = 'denial/flashlight';
  final Set<Completer<DenialFlashlightState?>> _pendingReads = {};
  final StreamController<DenialFlashlightState> _states =
      StreamController<DenialFlashlightState>.broadcast(sync: true);

  Stream<DenialFlashlightState> get flashlightStates => _states.stream;

  Future<DenialFlashlightState?> readFlashlight() async {
    if (!_context.useControlSocket) {
      return _readFlashlightFromPlatform();
    }
    try {
      final result = await _context.control.request('flashlight.get');
      final available = result['available'];
      final on = result['on'];
      final value = result['level'];
      if (available is! bool || on is! bool || value is! num) return null;
      final snapshot = DenialFlashlightState(
        available: available,
        on: available && on,
        level: value.toDouble().clamp(0.01, 1.0),
        completesRead: true,
      );
      if (!_states.isClosed) {
        _states.add(snapshot);
      }
      return snapshot;
    } on Object {
      return _readFlashlightFromPlatform();
    }
  }

  Future<DenialFlashlightState?> _readFlashlightFromPlatform() {
    final completer = Completer<DenialFlashlightState?>();
    _pendingReads.add(completer);
    _context.platform
        .send(_flashlightChannel, SystemControlProtocol.readFlashlight())
        ?.catchError((Object _) => null);
    return completer.future.timeout(
      const Duration(seconds: 2),
      onTimeout: () {
        _pendingReads.remove(completer);
        return null;
      },
    );
  }

  bool setFlashlight({required bool on, double? level}) {
    final percent = level == null
        ? null
        : (level.clamp(0.01, 1.0) * 100).round().clamp(1, 100);
    if (!_context.useControlSocket) {
      _sendSetPlatformRequest(on: on, percent: percent);
      return true;
    }
    final params = <String, Object>{'on': on, 'percent': ?percent};
    unawaited(
      _context.control.request('flashlight.set', parameters: params).catchError(
        (Object _) {
          _sendSetPlatformRequest(on: on, percent: percent);
          return <String, Object?>{};
        },
      ),
    );
    return true;
  }

  bool toggleFlashlight() {
    if (!_context.useControlSocket) {
      _sendTogglePlatformRequest();
      return true;
    }
    unawaited(
      _context.control.request('flashlight.toggle').catchError((Object _) {
        _sendTogglePlatformRequest();
        return <String, Object?>{};
      }),
    );
    return true;
  }

  void _sendSetPlatformRequest({required bool on, int? percent}) {
    _context.platform
        .send(
          _flashlightChannel,
          SystemControlProtocol.setFlashlight(on: on, percent: percent),
        )
        ?.catchError((Object _) => null);
  }

  void _sendTogglePlatformRequest() {
    _context.platform
        .send(_flashlightChannel, SystemControlProtocol.toggleFlashlight())
        ?.catchError((Object _) => null);
  }

  Future<ByteData?> handleFlashlightState(ByteData? data) async {
    final decoded = SystemControlProtocol.decodeFlashlight(data);
    if (decoded == null) return null;
    final pending = _pendingReads.toList(growable: false);
    _pendingReads.clear();
    final state = DenialFlashlightState(
      available: decoded.available,
      on: decoded.available && decoded.on,
      level: decoded.level.clamp(0.01, 1.0),
      completesRead: pending.isNotEmpty,
    );
    for (final completer in pending) {
      if (!completer.isCompleted) {
        completer.complete(state);
      }
    }
    if (!_states.isClosed) {
      _states.add(state);
    }
    return null;
  }

  void dispose() {
    final pending = _pendingReads.toList(growable: false);
    _pendingReads.clear();
    for (final completer in pending) {
      if (!completer.isCompleted) {
        completer.complete(null);
      }
    }
    unawaited(_states.close());
  }
}
