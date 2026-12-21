import 'package:denial_desktop/src/desktop/desktop_panel_edges.dart';
import 'package:denial_desktop/src/desktop/desktop_workspace.dart';
import 'package:denial_flutter_sdk/input.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:flutter/gestures.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  const strip = Rect.fromLTWH(0, 100, 14, 600);

  test('a closed strip keeps one pixel above windows at a free edge', () {
    expect(
      DesktopMetrics.triggerOverWindows(
        strip,
        anchor: ShellPopupAnchor.topLeft,
        otherOutputs: const [Rect.fromLTWH(1000, 0, 1000, 800)],
      ),
      const Rect.fromLTWH(0, 100, 1, 600),
    );
    expect(
      DesktopMetrics.triggerOverWindows(
        const Rect.fromLTWH(986, 100, 14, 600),
        anchor: ShellPopupAnchor.topRight,
      ),
      const Rect.fromLTWH(999, 100, 1, 600),
    );
  });

  test('an edge the pointer can cross keeps the whole strip', () {
    expect(
      DesktopMetrics.triggerOverWindows(
        strip,
        anchor: ShellPopupAnchor.topLeft,
        otherOutputs: const [Rect.fromLTWH(-1000, 0, 1000, 800)],
      ),
      strip,
    );
  });

  testWidgets('the strips give way to windows until a panel opens', (
    tester,
  ) async {
    final container = ProviderContainer();
    addTearDown(container.dispose);
    final workspace = container.read(desktopWorkspaceProvider.notifier);
    final pointer = DesktopPanelEdgePointer();
    var opened = 0;
    DesktopPanelEdgeTriggers triggers({required bool overWindows}) =>
        DesktopPanelEdgeTriggers(
          overWindows: overWindows,
          pointer: pointer,
          viewSize: const Size(800, 600),
          shellOutputRect: const Rect.fromLTWH(0, 0, 800, 600),
          shellMonitorId: null,
          onOpenLauncher: () {},
          onOpenDashboard: () {
            opened += 1;
            workspace.showPanel(DesktopPanel.dashboard);
          },
          onSchedulePanelClose: () {},
        );
    await tester.pumpWidget(
      UncontrolledProviderScope(
        container: container,
        child: Directionality(
          textDirection: TextDirection.ltr,
          child: Stack(
            fit: StackFit.expand,
            children: [
              triggers(overWindows: false),
              triggers(overWindows: true),
            ],
          ),
        ),
      ),
    );
    await tester.pump();
    double widthOf({required bool belowWindows}) => container
        .read(shellInteractionRegistryProvider)
        .surfaces
        .values
        .singleWhere(
          (surface) =>
              surface.debugLabel == 'Desktop dashboard edge trigger' &&
              surface.belowWindows == belowWindows,
        )
        .bounds!
        .width;
    expect(widthOf(belowWindows: true), DesktopMetrics.edgeTriggerWidth);
    expect(widthOf(belowWindows: false), 1);

    final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
    addTearDown(mouse.removePointer);
    await mouse.addPointer(location: const Offset(400, 500));
    await mouse.moveTo(const Offset(8, 500));
    expect(opened, greaterThan(0));
    await tester.pump();
    await tester.pump();
    expect(widthOf(belowWindows: false), DesktopMetrics.edgeTriggerWidth);

    // Closed with the pointer at rest in the strip: it stays closed.
    opened = 0;
    workspace.closePanels();
    await tester.pump();
    await tester.pump();
    expect(widthOf(belowWindows: false), 1);
    expect(opened, 0);
    await mouse.moveTo(const Offset(400, 500));
    await mouse.moveTo(const Offset(8, 500));
    expect(opened, greaterThan(0));

    // The settings read has no compositor to answer it: let it time out.
    await tester.pump(const Duration(seconds: 3));
  });
}
