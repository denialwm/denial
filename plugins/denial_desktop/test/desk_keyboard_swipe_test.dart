import 'package:denial_desktop/src/desktop/desk_keyboard_swipe.dart';
import 'package:denial_desktop/src/state/reference_shell_metrics.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:flutter/widgets.dart';
import 'package:test/test.dart';

DisplayOutput _output(int id, String name, Rect rect) => DisplayOutput(
  monitorId: id,
  name: name,
  logicalRect: rect,
  pixelSize: rect.size,
  scale: 1,
  refreshRate: 60,
);

DisplayLayout _layout(
  List<DisplayOutput> outputs, {
  SystemBarSide side = SystemBarSide.hidden,
  List<EdgeReservation> reservations = const [],
}) {
  final size = outputs
      .map((output) => output.logicalRect)
      .reduce((a, b) => a.expandToInclude(b))
      .size;
  return DisplayLayout(
    epoch: 1,
    globalOrigin: Offset.zero,
    logicalSize: size,
    pixelSize: size,
    engineScale: 1,
    tickerMonitorId: 1,
    systemBarMonitorId: 1,
    systemBarSide: side,
    systemBarThickness: 40,
    maximizePadding: 10,
    outputs: outputs,
    edgeReservations: reservations,
  );
}

void main() {
  final panel = _output(1, 'DSI-1', const Rect.fromLTWH(0, 0, 1200, 800));
  final monitor = _output(2, 'DP-1', const Rect.fromLTWH(1200, 0, 1920, 1080));

  test('the pill needs a touch screen under the swipe', () {
    final alone = _layout([panel]);
    expect(deskKeyboardTouchOutput(alone, ['DSI-1']), panel);
    expect(deskKeyboardTouchOutput(alone, []), isNull);
    final both = _layout([panel, monitor]);
    expect(deskKeyboardTouchOutput(both, ['DSI-1']), isNull);
    expect(deskKeyboardTouchOutput(both, ['DP-1']), monitor);
  });

  test('only a bar along the edge counts, not the padding of windows', () {
    double bottom(DisplayLayout layout) =>
        layout.barExtentOf(panel, SystemBarSide.bottom);
    EdgeReservation taskbar(int monitorId) => EdgeReservation(
      side: SystemBarSide.bottom,
      thickness: 62,
      monitorIds: [monitorId],
    );
    expect(bottom(_layout([panel])), 0);
    expect(bottom(_layout([panel], side: SystemBarSide.top)), 0);
    expect(bottom(_layout([panel], side: SystemBarSide.bottom)), 40);
    expect(bottom(_layout([panel], reservations: [taskbar(1)])), 62);
    expect(bottom(_layout([panel, monitor], reservations: [taskbar(2)])), 0);
  });

  test('over a bar the swipe starts above it and still at the edge', () {
    const size = Size(1200, 800);
    final edge = ReferenceShellMetrics.edgePanelGestureRect(size);
    final raised = ReferenceShellMetrics.edgePanelGestureRect(size, bar: 62);
    expect(
      raised,
      Rect.fromLTRB(edge.left, edge.top - 62, edge.right, edge.bottom),
    );
  });
}
