import 'package:denial_desktop/src/state/reference_shell_controller.dart';
import 'package:denial_desktop/src/state/reference_shell_metrics.dart';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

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
/// A scrollable child wins the vertical gesture arena; [canDrag] also guards
/// against dismissing a long history when its scroll position is at an edge.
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
  final bool Function()? canDrag;
  final bool enabled;

  @override
  ConsumerState<ShadeDismissGesture> createState() =>
      _ShadeDismissGestureState();
}

class _ShadeDismissGestureState extends ConsumerState<ShadeDismissGesture> {
  bool _dragging = false;
  double _distance = 0;

  @override
  Widget build(BuildContext context) {
    final controller = ref.read(referenceShellProvider.notifier);
    final progress = ShadeDragProgress.maybeOf(context) ?? widget.progress;
    return GestureDetector(
      behavior: HitTestBehavior.opaque,
      onTap: widget.enabled ? controller.closeQuickSettings : null,
      onVerticalDragStart: (_) {
        _dragging = widget.enabled && (widget.canDrag?.call() ?? true);
        _distance = 0;
        if (_dragging) {
          controller.startQuickSettingsDrag(progress: progress.value);
        }
      },
      onVerticalDragUpdate: (details) {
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
      },
      onVerticalDragEnd: (details) {
        if (!_dragging) return;
        _dragging = false;
        final velocity = details.primaryVelocity ?? 0;
        if (_distance <= -48 || velocity <= -500) {
          controller.closeQuickSettings(releaseVelocity: velocity);
        } else {
          controller.endQuickSettingsDrag(velocity);
        }
      },
      onVerticalDragCancel: () {
        if (!_dragging) return;
        _dragging = false;
        controller.endQuickSettingsDrag(0);
      },
      child: widget.child,
    );
  }
}
