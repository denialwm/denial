import 'package:denial_desktop/src/state/reference_shell_metrics.dart';

import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/motion.dart' show Motion, springTo;
import 'package:denial_flutter_sdk/rendering.dart';
import 'package:flutter/widgets.dart';

/// The app in front, filling the screen at rest. Whenever the apps move,
/// the app deck draws them instead and this stage stays laid out but
/// transparent, so the app keeps its surface and backdrop.
///
/// A window opened over apps, such as a dialog, draws over them: [behind]
/// holds them, the farthest first.
class MobilePrimaryWindowStage extends StatelessWidget {
  const MobilePrimaryWindowStage({
    super.key,
    required this.currentWindow,
    this.behind = const <DenialWindow>[],
    required this.opacity,
    this.resizeApps = false,
  });

  final DenialWindow currentWindow;
  final List<DenialWindow> behind;
  final double opacity;

  /// `osk.resizeApps`: deniald resizes the app above the keyboard, so an app
  /// it leaves in place is drawn at the screen's width from the top, never
  /// stretched to cover the keys.
  final bool resizeApps;

  @override
  Widget build(BuildContext context) {
    final window = currentWindow;
    // The parent chain stays stable whether the deck or the stage shows the
    // app: rebuilding it would recreate a transparent app's glass.
    return Opacity(
      opacity: opacity,
      child: Stack(
        fit: StackFit.expand,
        children: [
          for (final app in behind)
            WindowContentRect(
              contentPadding: const EdgeInsets.only(
                top: ReferenceShellMetrics.statusBarHeight,
              ),
              key: ValueKey<int>(app.objectId),
              window: app,
              fitWidth: resizeApps && app.keyboardInset,
            ),
          _KeyboardResizeMotion(
            key: ValueKey<int>(window.objectId),
            window: window,
            fitWidth: resizeApps && window.keyboardInset,
            // Glass would hide the apps it opened over.
            applyBackdrop: behind.isEmpty,
          ),
        ],
      ),
    );
  }
}

/// The app in front. An app deniald resizes above the keyboard changes size
/// once; its texture then springs from the height it had to the new one, so
/// the change does not snap. The client is never resized during the motion.
class _KeyboardResizeMotion extends StatefulWidget {
  const _KeyboardResizeMotion({
    super.key,
    required this.window,
    required this.fitWidth,
    required this.applyBackdrop,
  });

  final DenialWindow window;
  final bool fitWidth;
  final bool applyBackdrop;

  @override
  State<_KeyboardResizeMotion> createState() => _KeyboardResizeMotionState();
}

class _KeyboardResizeMotionState extends State<_KeyboardResizeMotion>
    with SingleTickerProviderStateMixin {
  /// The drawn height per width.
  late final AnimationController _aspect = AnimationController.unbounded(
    vsync: this,
    value: _aspectOf(widget.window),
  );

  static double _aspectOf(DenialWindow window) =>
      window.surfaceWidth > 0 && window.surfaceHeight > 0
      ? window.surfaceHeight / window.surfaceWidth
      : window.width > 0 && window.height > 0
      ? window.height / window.width
      : 0.0;

  @override
  void didUpdateWidget(_KeyboardResizeMotion oldWidget) {
    super.didUpdateWidget(oldWidget);
    final target = _aspectOf(widget.window);
    if (target == _aspectOf(oldWidget.window)) return;
    if (!widget.fitWidth || !oldWidget.fitWidth || target == 0.0) {
      _aspect
        ..stop()
        ..value = target;
      return;
    }
    springTo(
      _aspect,
      target,
      spring: Motion.gentle,
      telemetryLabel: 'keyboard_resize',
    );
  }

  @override
  void dispose() {
    _aspect.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    // The rect is always built here, so the app's parent chain does not
    // change when the setting does.
    return AnimatedBuilder(
      animation: _aspect,
      builder: (context, _) => WindowContentRect(
        contentPadding: const EdgeInsets.only(
          top: ReferenceShellMetrics.statusBarHeight,
        ),
        window: widget.window,
        fitWidth: widget.fitWidth,
        heightPerWidth: widget.fitWidth && _aspect.value > 0.0
            ? _aspect.value
            : null,
        active: true,
        applyBackdrop: widget.applyBackdrop,
      ),
    );
  }
}
