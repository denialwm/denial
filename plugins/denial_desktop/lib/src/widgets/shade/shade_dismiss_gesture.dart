import 'package:denial_desktop/src/state/reference_shell_controller.dart';
import 'package:denial_desktop/src/state/reference_shell_metrics.dart';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../directed_drag_recognizer.dart';

/// Whether a drag this way moves the shade from inside the list at [scroll]:
/// one the list has nothing more to show for.
bool shadeDragPastList(ScrollController scroll, double distance) {
  if (!scroll.hasClients || !scroll.position.hasContentDimensions) return true;
  final position = scroll.position;
  return position.maxScrollExtent <= position.minScrollExtent ||
      distance < 0 && position.extentAfter < 1;
}

/// The shade's own open fraction where its contents see another one: a sheet
/// shade shows them whole while the sheet slides. A drag on them continues
/// from where the shade is.
class ShadeDragProgress extends InheritedWidget {
  const ShadeDragProgress({
    super.key,
    required this.progress,
    required super.child,
  });

  final Animation<double> progress;

  static Animation<double>? maybeOf(BuildContext context) =>
      context.dependOnInheritedWidgetOfExactType<ShadeDragProgress>()?.progress;

  @override
  bool updateShouldNotify(ShadeDragProgress oldWidget) =>
      oldWidget.progress != progress;
}

/// Shares the handle's interactive panel motion with the space below it.
/// Inside a list, between its viewport and what that shows, [canDrag] says
/// which drags are not the list's.
class ShadeDismissGesture extends ConsumerStatefulWidget {
  const ShadeDismissGesture({
    required this.progress,
    required this.child,
    this.canDrag,
    this.enabled = true,
    super.key,
  });

  final Animation<double> progress;
  final Widget child;

  /// Whether a drag this way, down for more than zero, moves the shade.
  final bool Function(double distance)? canDrag;
  final bool enabled;

  @override
  ConsumerState<ShadeDismissGesture> createState() =>
      _ShadeDismissGestureState();
}

class _ShadeDismissGestureState extends ConsumerState<ShadeDismissGesture> {
  bool _dragging = false;
  double _distance = 0;

  bool _wants(double distance) =>
      widget.enabled && (widget.canDrag?.call(distance) ?? true);

  @override
  Widget build(BuildContext context) {
    final controller = ref.read(referenceShellProvider.notifier);
    final progress = ShadeDragProgress.maybeOf(context) ?? widget.progress;
    return RawGestureDetector(
      gestures: {
        DirectedDragRecognizer:
            GestureRecognizerFactoryWithHandlers<DirectedDragRecognizer>(
              DirectedDragRecognizer.new,
              (recognizer) => recognizer
                ..gestureSettings = MediaQuery.maybeGestureSettingsOf(context)
                ..wants = _wants
                ..onStart = (_) {
                  _dragging = true;
                  _distance = 0;
                  controller.startQuickSettingsDrag(progress: progress.value);
                }
                ..onUpdate = (details) {
                  if (!_dragging) return;
                  _distance += details.delta.dy;
                  controller.updateQuickSettingsDrag(
                    Offset(
                      0,
                      details.delta.dy *
                          ReferenceShellMetrics.quickSettingsDragScale(
                            MediaQuery.sizeOf(context),
                          ),
                    ),
                  );
                }
                ..onEnd = (details) {
                  if (!_dragging) return;
                  _dragging = false;
                  final velocity = details.primaryVelocity ?? 0;
                  if (_distance <= -48 || velocity <= -500) {
                    controller.closeQuickSettings(releaseVelocity: velocity);
                  } else {
                    controller.endQuickSettingsDrag(velocity);
                  }
                }
                ..onCancel = () {
                  if (!_dragging) return;
                  _dragging = false;
                  controller.endQuickSettingsDrag(0);
                },
            ),
      },
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: widget.enabled ? controller.closeQuickSettings : null,
        child: widget.child,
      ),
    );
  }
}
