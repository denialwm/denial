import 'package:flutter/gestures.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'shell_interaction_registry.dart';

/// Counts pointer presses that went to an application window while a
/// [ShellInputRegion] observed them (`observeClientPointerPresses`).
///
/// The shell bumps it when the compositor reports such a press; listeners
/// only compare against the previous value.
final shellClientPointerPressesProvider =
    NotifierProvider<ShellClientPointerPresses, int>(
      ShellClientPointerPresses.new,
    );

class ShellClientPointerPresses extends Notifier<int> {
  @override
  int build() => 0;

  void notePress() => state += 1;
}

/// Calls [onOutsidePress] for a press anywhere outside the scope while it is
/// [active]: on the shell, on an application window, on any output.
///
/// The press still reaches what it lands on, so one click both dismisses and
/// acts. A press inside counts as inside when it lands on a
/// [ShellInputRegion] under the scope, including those of menus the scope's
/// widgets open in an [Overlay].
class ShellOutsidePressScope extends ConsumerStatefulWidget {
  const ShellOutsidePressScope({
    required this.debugLabel,
    required this.onOutsidePress,
    required this.child,
    this.active = true,
    this.keyboardPolicy = ShellKeyboardPolicy.none,
    super.key,
  });

  final String debugLabel;
  final VoidCallback onOutsidePress;
  final Widget child;
  final bool active;

  /// [ShellKeyboardPolicy.capture] keeps keys such as Escape with the shell
  /// while the scope is active.
  final ShellKeyboardPolicy keyboardPolicy;

  /// Wraps [child] so its presses count as inside the nearest scope.
  /// [ShellInputRegion] does this for its child-bound regions.
  static Widget markInside(BuildContext context, Widget child) {
    final scope = context
        .dependOnInheritedWidgetOfExactType<_OutsidePressScopeData>()
        ?.state;
    if (scope == null) {
      return child;
    }
    return Listener(
      onPointerDown: (event) => scope._noteInside(event.pointer),
      child: child,
    );
  }

  @override
  ConsumerState<ShellOutsidePressScope> createState() =>
      _ShellOutsidePressScopeState();
}

class _ShellOutsidePressScopeState
    extends ConsumerState<ShellOutsidePressScope> {
  final Set<int> _insidePointers = <int>{};
  bool _routed = false;

  void _noteInside(int pointer) {
    if (widget.active) {
      _insidePointers.add(pointer);
    }
  }

  // Global routes run after the press has reached its hit-test targets, so a
  // press inside has been noted by then.
  void _handlePointerEvent(PointerEvent event) {
    if (event is! PointerDownEvent) {
      return;
    }
    if (_insidePointers.remove(event.pointer) || !widget.active) {
      return;
    }
    widget.onOutsidePress();
  }

  void _syncRoute() {
    final route = widget.active;
    if (route == _routed) {
      return;
    }
    _routed = route;
    final router = GestureBinding.instance.pointerRouter;
    if (route) {
      router.addGlobalRoute(_handlePointerEvent);
    } else {
      _insidePointers.clear();
      router.removeGlobalRoute(_handlePointerEvent);
    }
  }

  @override
  void initState() {
    super.initState();
    _syncRoute();
  }

  @override
  void didUpdateWidget(covariant ShellOutsidePressScope oldWidget) {
    super.didUpdateWidget(oldWidget);
    _syncRoute();
  }

  @override
  void dispose() {
    if (_routed) {
      GestureBinding.instance.pointerRouter.removeGlobalRoute(
        _handlePointerEvent,
      );
    }
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    ref.listen(shellClientPointerPressesProvider, (_, _) {
      if (widget.active) {
        widget.onOutsidePress();
      }
    });
    return ShellInputRegion(
      debugLabel: '${widget.debugLabel} outside presses',
      active: widget.active,
      pointerPolicy: ShellPointerPolicy.none,
      keyboardPolicy: widget.keyboardPolicy,
      observeClientPointerPresses: true,
      child: _OutsidePressScopeData(state: this, child: widget.child),
    );
  }
}

class _OutsidePressScopeData extends InheritedWidget {
  const _OutsidePressScopeData({required this.state, required super.child});

  final _ShellOutsidePressScopeState state;

  @override
  bool updateShouldNotify(_OutsidePressScopeData oldWidget) =>
      !identical(state, oldWidget.state);
}
