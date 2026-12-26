import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/models.dart';

import '../state/desktop_visibility.dart';
import '../state/input_deck.dart';
import '../state/phone_desk.dart';
import '../state/reference_shell_controller.dart';
import '../state/reference_shell_metrics.dart';
import 'desktop_workspace.dart';

/// The swipe that opens the software keyboard on the desktop. [pill]: it
/// starts on a touch screen, where a pill marks it. [bar]: how high the bar
/// is that the pill sits on. [tucks]: it steps aside for a full-screen window.
typedef DeskKeyboardSwipe = ({bool pill, double bar, bool tucks});

/// The output the swipe starts on when that is a touch screen, one of
/// [touchOutputs]. The swipe is in the bottom edge's right part of the whole
/// desktop, which other outputs, or none, may hold.
DisplayOutput? deskKeyboardTouchOutput(
  DisplayLayout layout,
  List<String> touchOutputs,
) {
  final desktop = Offset.zero & layout.logicalSize;
  final start = ReferenceShellMetrics.edgePanelGestureRect(desktop.size)
      .intersect(desktop)
      .center;
  for (final output in layout.outputs) {
    if (!output.inputOnly && output.logicalRect.contains(start)) {
      return touchOutputs.contains(output.name) ? output : null;
    }
  }
  return null;
}

/// Without a touch screen the swipe stays at the edge, unmarked: a mouse needs
/// no pill, and the windows over the bar keep their clicks.
final deskKeyboardSwipeProvider = Provider<DeskKeyboardSwipe>((ref) {
  final layout = ref.watch(deskDisplayLayoutProvider);
  final touchOutputs = ref.watch(
    inputDeckProvider.select((deck) => deck.touchOutputs),
  );
  final output = layout == null
      ? null
      : deskKeyboardTouchOutput(layout, touchOutputs);
  if (output == null) return (pill: false, bar: 0, tucks: true);
  // The overview and the shown desktop bring the bars back.
  final covered =
      ref.watch(
        desktopWorkspaceProvider.select(
          (desktop) =>
              !desktop.overviewActive &&
              desktop.showsFullscreenOn(output.monitorId),
        ),
      ) &&
      !ref.watch(desktopVisibleProvider);
  final locked = ref.watch(
    referenceShellProvider.select((state) => state.lockLayerVisible),
  );
  return (
    pill: true,
    bar: covered || locked
        ? 0
        : layout!.barExtentOf(output, SystemBarSide.bottom),
    tucks: covered,
  );
});
