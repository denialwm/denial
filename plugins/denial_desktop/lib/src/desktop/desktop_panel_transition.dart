import 'package:material_ui/material_ui.dart';

import 'package:denial_flutter_sdk/input.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/effects.dart';

/// Animates a desktop panel and optionally retains its state while closed.
class DesktopPanelTransition extends StatefulWidget {
  const DesktopPanelTransition({
    super.key,
    required this.inputDebugLabel,
    required this.visible,
    required this.child,
    this.entryDirection = const Offset(-1, 0),
    this.entryDistance = 0,
    this.durationScale = 1,
    this.keyboardPolicy = ShellKeyboardPolicy.none,
    this.maintainState = false,
    this.onOpened,
    this.onClosed,
  });

  final String inputDebugLabel;
  final bool visible;
  final Widget child;
  final Offset entryDirection;
  final double entryDistance;
  final double durationScale;
  final ShellKeyboardPolicy keyboardPolicy;
  final VoidCallback? onOpened;
  final VoidCallback? onClosed;

  /// Keeps the child mounted and offstage after its first completed close.
  ///
  /// The child is still built lazily on the first open. This is useful for
  /// panels whose initial state contains decoded images or other expensive
  /// resources that should survive repeated open/close cycles.
  final bool maintainState;

  @override
  State<DesktopPanelTransition> createState() => _DesktopPanelTransitionState();
}

class _DesktopPanelTransitionState extends State<DesktopPanelTransition>
    with SingleTickerProviderStateMixin {
  late final AnimationController _controller;
  late final CurvedAnimation _progress;
  final ValueNotifier<Offset> _translation = ValueNotifier<Offset>(Offset.zero);
  Offset _travel = Offset.zero;
  late bool _showChild;
  var _offstage = false;

  void _syncTranslation() {
    _translation.value = _travel * (1.0 - _progress.value);
  }

  @override
  void initState() {
    super.initState();
    _showChild = widget.visible;
    _controller = AnimationController(
      vsync: this,
      value: widget.visible ? 1.0 : 0.0,
      duration: _scaledDuration(_openingDuration, widget.durationScale),
      reverseDuration: _scaledDuration(_closingDuration, widget.durationScale),
    );
    _progress = CurvedAnimation(
      parent: _controller,
      curve: Curves.linear,
      reverseCurve: Motion.md3EmphasizedAccelerate,
    )..addListener(_syncTranslation);
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _updateDurations();
  }

  @override
  void didUpdateWidget(covariant DesktopPanelTransition oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.durationScale != oldWidget.durationScale ||
        widget.entryDirection != oldWidget.entryDirection) {
      _updateDurations();
    }
    if (widget.visible == oldWidget.visible) {
      if (!widget.visible &&
          !widget.maintainState &&
          oldWidget.maintainState &&
          _controller.value == 0.0) {
        _showChild = false;
        _offstage = false;
      }
      return;
    }

    if (widget.visible) {
      _showChild = true;
      _offstage = false;
      _controller.forward().whenCompleteOrCancel(() {
        if (mounted && widget.visible && _controller.value == 1.0) {
          widget.onOpened?.call();
        }
      });
      return;
    }

    _controller.reverse().whenCompleteOrCancel(() {
      if (!mounted || widget.visible || _controller.value != 0.0) {
        return;
      }
      setState(() {
        if (widget.maintainState) {
          _offstage = true;
        } else {
          _showChild = false;
        }
      });
      widget.onClosed?.call();
    });
  }

  void _updateDurations() {
    final reduceMotion = MediaQuery.disableAnimationsOf(context);
    _controller
      ..duration = reduceMotion
          ? Duration.zero
          : _scaledDuration(_openingDuration, widget.durationScale)
      ..reverseDuration = reduceMotion
          ? Duration.zero
          : _scaledDuration(_closingDuration, widget.durationScale);
  }

  Duration get _openingDuration => widget.entryDirection == Offset.zero
      ? Motion.desktopPanelFadeOpen
      : Motion.desktopPanelOpen;

  Duration get _closingDuration => widget.entryDirection == Offset.zero
      ? Motion.desktopPanelFadeClose
      : Motion.desktopPanelClose;

  @override
  void dispose() {
    _progress.removeListener(_syncTranslation);
    _progress.dispose();
    _controller.dispose();
    _translation.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    if (!_showChild) {
      return const SizedBox.shrink();
    }
    final theme = ShellTheme.of(context);

    Widget panel = ShellInputRegion(
      active: !_offstage,
      debugLabel: widget.inputDebugLabel,
      keyboardPolicy: widget.visible
          ? widget.keyboardPolicy
          : ShellKeyboardPolicy.none,
      child: IgnorePointer(
        ignoring: !widget.visible,
        child: ExcludeSemantics(
          excluding: !widget.visible,
          child: LayoutBuilder(
            builder: (context, constraints) {
              final direction = widget.entryDirection;
              final fadesInPlace = direction == Offset.zero;
              final travel = Offset(
                direction.dx * (constraints.maxWidth + widget.entryDistance),
                direction.dy * (constraints.maxHeight + widget.entryDistance),
              );
              if (_travel != travel) {
                _travel = travel;
                _syncTranslation();
              }
              final panelRadius = BorderRadius.circular(theme.panelRadius);
              if (fadesInPlace) {
                return RepaintBoundary(
                  child: FadeTransition(
                    opacity: _progress,
                    child: ShellBackdropBlur(
                      // Fade the completed material as one composited panel.
                      // BackdropFilterLayer absorbs the inherited opacity into
                      // its own save-layer, so it still samples the real scene.
                      blur: theme.effectivePanelOpacity < 1.0,
                      borderRadius: panelRadius,
                      blendMode: BlendMode.srcOver,
                      child: widget.child,
                    ),
                  ),
                );
              }
              // Update only the panel's own composited layer while sliding so
              // DesktopPanelOverlay and DesktopScene do not repaint per frame.
              return CompositedTranslation(
                translation: _translation,
                child: ShellBackdropBlur(
                  blur: theme.effectivePanelOpacity < 1.0,
                  borderRadius: panelRadius,
                  child: widget.child,
                ),
              );
            },
          ),
        ),
      ),
    );
    if (widget.maintainState) {
      panel = TickerMode(
        enabled: !_offstage,
        child: Offstage(offstage: _offstage, child: panel),
      );
    }
    return panel;
  }
}

Duration _scaledDuration(Duration duration, double scale) {
  return Duration(microseconds: (duration.inMicroseconds * scale).round());
}
