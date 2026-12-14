import 'package:flutter/gestures.dart' show kTouchSlop;
import 'package:flutter/widgets.dart';

/// Asks for the software keyboard again when the user taps a field that
/// already has focus, as Material's text field does.
///
/// A bare [EditableText] asks for the keyboard on a tap only when the tap
/// moves the caret. On an empty or obscured field the caret stays where it
/// was, so a keyboard the user closed stays closed. A tap on an unfocused
/// field is left to the field, which focuses itself and asks on its own.
class KeyboardOnTap extends StatefulWidget {
  const KeyboardOnTap({
    required this.focusNode,
    required this.child,
    super.key,
  });

  /// The focus node of the [EditableText] in [child].
  final FocusNode focusNode;
  final Widget child;

  @override
  State<KeyboardOnTap> createState() => _KeyboardOnTapState();
}

class _KeyboardOnTapState extends State<KeyboardOnTap> {
  int? _pointer;
  Offset _down = Offset.zero;

  void _pointerDown(PointerDownEvent event) {
    if (_pointer != null) return;
    _pointer = event.pointer;
    _down = event.position;
  }

  void _pointerMove(PointerMoveEvent event) {
    if (event.pointer == _pointer &&
        (event.position - _down).distance > kTouchSlop) {
      _pointer = null;
    }
  }

  void _pointerCancel(PointerCancelEvent event) {
    if (event.pointer == _pointer) _pointer = null;
  }

  // Runs before the field's own tap, which waits for the gesture arena, so
  // focus here is still what it was when the finger landed.
  void _pointerUp(PointerUpEvent event) {
    if (event.pointer != _pointer) return;
    _pointer = null;
    if (!widget.focusNode.hasFocus) return;
    widget.focusNode.context
        ?.findAncestorStateOfType<EditableTextState>()
        ?.requestKeyboard();
  }

  @override
  Widget build(BuildContext context) => Listener(
    onPointerDown: _pointerDown,
    onPointerMove: _pointerMove,
    onPointerCancel: _pointerCancel,
    onPointerUp: _pointerUp,
    child: widget.child,
  );
}
