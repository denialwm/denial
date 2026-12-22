import 'dart:typed_data';

import '../../input/input_layout.dart';
import '../denial_wire.dart' as wire;
import 'context.dart';

final class BridgeInputClient {
  BridgeInputClient(this._context);

  final BridgeContext _context;
  static const String _cursorPresentedChannel = 'denial/cursor_presented';
  bool publishInputLayout(InputLayoutSnapshot snapshot) {
    final bytes = _context.codec.encodeInputLayout(snapshot);
    if (bytes == null) {
      return false;
    }
    _context.sendWire(bytes);
    return true;
  }

  bool acknowledgeCursorPresented(int epoch) {
    if (epoch <= 0) {
      return false;
    }
    final payload = ByteData(8)..setUint64(0, epoch, Endian.little);
    _context.platform
        .send(_cursorPresentedChannel, payload)
        ?.catchError((Object _) => null);
    return true;
  }

  void sendKeyboardText(String text) {
    if (text.isEmpty) {
      return;
    }

    _context.sendWire(_context.codec.encodeKeyboardText(text));
  }

  void sendKeyboardReplace(String replaced, String text) {
    if (replaced.isEmpty) {
      return;
    }

    _context.sendWire(_context.codec.encodeKeyboardReplace(replaced, text));
  }

  void requestTextPrediction({
    required int serial,
    required String word,
    required List<double> touchX,
    required List<double> touchY,
    bool manualCapital = false,
  }) {
    _context.sendWire(
      _context.codec.encodeTextPredictionRequest(
        serial: serial,
        word: word,
        touchX: touchX,
        touchY: touchY,
        manualCapital: manualCapital,
      ),
    );
  }

  void requestSwipePrediction({
    required int serial,
    required List<double> x,
    required List<double> y,
    required List<int> milliseconds,
  }) {
    if (x.isEmpty) {
      return;
    }

    _context.sendWire(
      _context.codec.encodeSwipePredictionRequest(
        serial: serial,
        x: x,
        y: y,
        milliseconds: milliseconds,
      ),
    );
  }

  void sendKeyboardKey(String key, {bool ctrl = false}) {
    if (key.isEmpty) {
      return;
    }

    _context.sendWire(_context.codec.encodeKeyboardKey(key, ctrl: ctrl));
  }

  void dismissKeyboardPanel(int activationSerial) {
    _context.sendWire(
      _context.codec.encodeKeyboardPanelDismissal(activationSerial),
    );
  }

  void nextKeyboardLayout() {
    _context.sendWire(_context.codec.encodeNextKeyboardLayout());
  }

  void sendKeyboardCopy() {
    _context.sendWire(_context.codec.encodeKeyboardCopy());
  }

  void sendKeyboardCut() {
    _context.sendWire(_context.codec.encodeKeyboardCut());
  }

  void sendKeyboardPaste() {
    _context.sendWire(_context.codec.encodeKeyboardPaste());
  }

  void sendKeyboardSelectAll() {
    _context.sendWire(_context.codec.encodeKeyboardSelectAll());
  }

  void reportKeyboardPanelMotion(int height, Duration duration) {
    _context.sendWire(
      _context.codec.encodeKeyboardPanelMotion(height, duration),
    );
  }

  void pressKeyboardKey(String key) {
    if (key.isEmpty) {
      return;
    }

    _context.sendWire(
      _context.codec.encodeKeyboardKey(
        key,
        phase: wire.DenialKeyboardKeyPhase.pressed,
      ),
    );
  }

  void releaseKeyboardKey(String key) {
    if (key.isEmpty) {
      return;
    }

    _context.sendWire(
      _context.codec.encodeKeyboardKey(
        key,
        phase: wire.DenialKeyboardKeyPhase.released,
      ),
    );
  }
}
