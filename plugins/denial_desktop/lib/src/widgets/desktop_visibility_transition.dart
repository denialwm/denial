import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../state/desktop_visibility.dart';

import 'package:denial_flutter_sdk/motion.dart';

/// Retains live window content while animating Show Desktop. A fixed logical
/// translation keeps popups moving with their parent, regardless of their size.
class DesktopVisibilityTransition extends ConsumerWidget {
  const DesktopVisibilityTransition({
    required this.child,
    this.separateSurfaceOpacity = false,
    super.key,
  });
  final Widget child;

  /// Decorated windows fade the surface and shadow independently. Grouping
  /// their overlapping paint bounds isolates glass in a transparent saveLayer.
  final bool separateSurfaceOpacity;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final hidden = ref.watch(desktopVisibleProvider);
    final duration = MediaQuery.disableAnimationsOf(context)
        ? Duration.zero
        : hidden
        ? Motion.showDesktopHide
        : Motion.showDesktopRestore;
    final target = hidden ? 1.0 : 0.0;
    return IgnorePointer(
      ignoring: hidden,
      child: ExcludeFocus(
        excluding: hidden,
        child: ExcludeSemantics(
          excluding: hidden,
          child: TweenAnimationBuilder<double>(
            // Initially mounted windows start at the current presentation;
            // subsequent targets retarget from the in-flight value, without jumps.
            tween: Tween(begin: target, end: target),
            duration: duration,
            curve: hidden
                ? Motion.md3EmphasizedAccelerate
                : Motion.md3EmphasizedDecelerate,
            child: child,
            builder: (context, progress, child) => Offstage(
              offstage: progress >= 1,
              child: Transform.translate(
                offset: Offset(0, 20 * progress),
                child: separateSurfaceOpacity
                    ? DesktopPresentationOpacity(
                        opacity: 1 - progress,
                        child: child!,
                      )
                    : Opacity(opacity: 1 - progress, child: child),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// Combines independent presentation fades before applying them separately to
/// the window surface and decorations. No offscreen opacity group is created.
class DesktopPresentationOpacity extends StatelessWidget {
  const DesktopPresentationOpacity({
    required this.opacity,
    required this.child,
    super.key,
  });

  /// The inherited presentation opacity at [context], or 1.0 outside a fade.
  ///
  /// Multi-band decoration painters (window shadows, borders, overview
  /// selection rings) read this directly into their paint colors rather than
  /// wrapping overlapping draws in an [Opacity] layer.
  static double of(BuildContext context) =>
      context
          .dependOnInheritedWidgetOfExactType<_DesktopVisibilityOpacity>()
          ?.opacity ??
      1.0;

  final double opacity;
  final Widget child;

  @override
  Widget build(BuildContext context) => _DesktopVisibilityOpacity(
    opacity: opacity * DesktopPresentationOpacity.of(context),
    child: child,
  );
}

/// Animates [DesktopPresentationOpacity] the way [AnimatedOpacity] animates an
/// opacity group.
///
/// An opacity group around a moving or scaling window allocates a new
/// offscreen layer on every frame. The leaves of this subtree apply the fade
/// individually through [DesktopVisibilityFade] instead.
class AnimatedDesktopPresentationOpacity extends ImplicitlyAnimatedWidget {
  const AnimatedDesktopPresentationOpacity({
    required this.opacity,
    required super.duration,
    required super.curve,
    required this.child,
    super.key,
  });

  final double opacity;
  final Widget child;

  @override
  AnimatedWidgetBaseState<AnimatedDesktopPresentationOpacity> createState() =>
      _AnimatedDesktopPresentationOpacityState();
}

class _AnimatedDesktopPresentationOpacityState
    extends AnimatedWidgetBaseState<AnimatedDesktopPresentationOpacity> {
  Tween<double>? _opacity;

  @override
  void didUpdateWidget(AnimatedDesktopPresentationOpacity oldWidget) {
    if (widget.opacity != oldWidget.opacity) {
      // A new target starts from the value in flight. Take it before the new
      // curve is in place, which would read another one off the same moment.
      final shown = _opacity?.evaluate(animation) ?? oldWidget.opacity;
      _opacity = Tween<double>(begin: shown, end: shown);
    }
    super.didUpdateWidget(oldWidget);
  }

  @override
  void forEachTween(TweenVisitor<dynamic> visitor) {
    _opacity = visitor(
      _opacity,
      widget.opacity,
      (value) => Tween<double>(begin: value as double),
    ) as Tween<double>?;
  }

  @override
  Widget build(BuildContext context) {
    final value = _opacity?.evaluate(animation) ?? widget.opacity;
    return ExcludeSemantics(
      excluding: value == 0,
      child: DesktopPresentationOpacity(opacity: value, child: widget.child),
    );
  }
}

/// Apply the presentation fade at a single window surface or decoration.
/// WindowSurfaceLayer can absorb opacity after evaluating its glass material;
/// it must not share an opacity group with its overlapping shadow picture.
class DesktopVisibilityFade extends StatelessWidget {
  const DesktopVisibilityFade({required this.child, super.key});

  final Widget child;

  @override
  Widget build(BuildContext context) {
    return Opacity(
      opacity: DesktopPresentationOpacity.of(context),
      child: _DesktopVisibilityOpacity(opacity: 1, child: child),
    );
  }
}

class _DesktopVisibilityOpacity extends InheritedWidget {
  const _DesktopVisibilityOpacity({
    required this.opacity,
    required super.child,
  });

  final double opacity;

  @override
  bool updateShouldNotify(_DesktopVisibilityOpacity oldWidget) =>
      opacity != oldWidget.opacity;
}
