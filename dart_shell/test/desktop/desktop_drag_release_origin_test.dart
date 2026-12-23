import 'package:denial_desktop/src/desktop/desktop_live_window_placements.dart';
import 'package:denial_desktop/src/desktop/desktop_window_frame.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';

const _window = 7;
const _start = Rect.fromLTWH(300, 200, 200, 100);
const _drag = Offset(-250, 60);
const _snapped = Rect.fromLTWH(0, 0, 400, 600);

DenialWindowPlacementEvent _move(
  int sequence,
  Rect rect,
  DenialWindowPlacementPhase phase,
) => DenialWindowPlacementEvent(
  sequence: sequence,
  windowId: _window,
  contentRect: rect,
  monitorId: 1,
  workspaceId: 1,
  phase: phase,
  change: DenialWindowPlacementChange.move,
);

void main() {
  late DesktopLiveWindowPlacements live;
  const child = Key('window');

  Widget frame(Rect rect, {required bool dragging}) => ProviderScope(
    overrides: [desktopLiveWindowPlacementsProvider.overrideWithValue(live)],
    child: MediaQuery(
      data: const MediaQueryData(),
      child: Directionality(
        textDirection: TextDirection.ltr,
        child: Stack(
          children: [
            DesktopAnimatedWindowPosition(
              duration: dragging
                  ? Duration.zero
                  : const Duration(milliseconds: 200),
              rect: rect,
              placementObjectId: _window,
              overview: false,
              switching: false,
              dragging: dragging,
              resizing: false,
              layoutPreviewing: false,
              child: const SizedBox.expand(key: child),
            ),
          ],
        ),
      ),
    ),
  );

  setUp(() => live = DesktopLiveWindowPlacements());
  tearDown(() => live.dispose());

  Future<void> dragWindow(WidgetTester tester) async {
    await tester.pumpWidget(frame(_start, dragging: false));
    live.start(_window, _move(1, _start, DenialWindowPlacementPhase.begin));
    await tester.pumpWidget(frame(_start, dragging: true));
    live.update(
      _window,
      _move(2, _start.shift(_drag), DenialWindowPlacementPhase.update),
    );
    await tester.pump();
    expect(tester.getRect(find.byKey(child)), _start.shift(_drag));
  }

  testWidgets('a snap answered in the release frame settles from the release', (
    tester,
  ) async {
    await dragWindow(tester);
    // The move ends, and the place the snap asked for answers before a frame
    // is drawn: both are boundaries, and both finish the live placement.
    live.finish(_window);
    live.finish(_window);
    await tester.pumpWidget(frame(_snapped, dragging: false));
    expect(tester.getRect(find.byKey(child)), _start.shift(_drag));
    await tester.pumpAndSettle();
    expect(tester.getRect(find.byKey(child)), _snapped);
  });

  testWidgets('the release origin describes the release frame only', (
    tester,
  ) async {
    await dragWindow(tester);
    live.finish(_window);
    expect(live.settleTranslation(_window), _drag);
    await tester.pumpWidget(frame(_snapped, dragging: false));
    expect(live.settleTranslation(_window), isNull);
    await tester.pumpAndSettle();
  });
}
