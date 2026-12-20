import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'shell_interaction_registry.dart';
import 'shell_outside_press.dart';

/// Gives the shell the keyboard while one of its text fields has focus.
///
/// deniald sends keys to whatever holds the keyboard: an application window,
/// or the shell while one of its surfaces captures it. A shell field that has
/// focus without a capture receives the on-screen keyboard's text, which the
/// shell types itself, but never a physical keyboard's keys. So for as long
/// as the primary focus is in an [EditableText] whose [ShellInputScope] is
/// enabled, this holds a keyboard capture, on every layout and for every
/// field, a plugin's included. A press on an application window takes the
/// focus out of the field, and with it the capture.
class ShellTextFieldKeyboard extends ConsumerStatefulWidget {
  const ShellTextFieldKeyboard({required this.child, super.key});

  final Widget child;

  @override
  ConsumerState<ShellTextFieldKeyboard> createState() =>
      _ShellTextFieldKeyboardState();
}

class _ShellTextFieldKeyboardState
    extends ConsumerState<ShellTextFieldKeyboard> {
  late final ShellInteractionRegistry _registry;
  late final int _surfaceId;
  var _capturing = false;

  @override
  void initState() {
    super.initState();
    _registry = ref.read(shellInteractionRegistryProvider.notifier);
    _surfaceId = _registry.reserveSurfaceId();
    FocusManager.instance.addListener(_focusChanged);
    _focusChanged();
  }

  @override
  void dispose() {
    FocusManager.instance.removeListener(_focusChanged);
    _registry.removeIfMounted(_surfaceId);
    super.dispose();
  }

  /// Whether the primary focus is in a shell text field that takes input.
  static bool _editing() {
    final context = FocusManager.instance.primaryFocus?.context;
    if (context == null || !context.mounted) return false;
    if (context.findAncestorStateOfType<EditableTextState>() == null) {
      return false;
    }
    // A panel that faded out or stays offstage keeps its widgets; its input
    // scope says it takes nothing.
    return context.getInheritedWidgetOfExactType<ShellInputScope>()?.enabled ??
        true;
  }

  void _focusChanged() {
    final editing = _editing();
    if (editing == _capturing) return;
    _capturing = editing;
    if (editing) {
      _registry.upsert(
        ShellInteractionSurface(
          id: _surfaceId,
          debugLabel: 'Focused shell text field',
          pointerPolicy: ShellPointerPolicy.none,
          keyboardPolicy: ShellKeyboardPolicy.capture,
          compositorPolicy: ShellCompositorPolicy.normal,
          observeClientPointerPresses: true,
        ),
      );
    } else {
      _registry.remove(_surfaceId);
    }
  }

  @override
  Widget build(BuildContext context) {
    ref.listen(shellClientPointerPressesProvider, (_, _) {
      if (_capturing) {
        FocusManager.instance.primaryFocus?.unfocus();
      }
    });
    return widget.child;
  }
}
