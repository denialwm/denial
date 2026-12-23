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

  group('a window dragged out of its snap zone', () {
    // From a zone 400 px wide back to a window 200 px wide.
    Future<void> dragOut(WidgetTester tester) async {
      await tester.pumpWidget(frame(_snapped, dragging: false));
      live.start(_window, _move(1, _start, DenialWindowPlacementPhase.begin));
      await tester.pumpWidget(frame(_start, dragging: true));
    }

    Rect shown(WidgetTester tester) => tester.getRect(find.byKey(child));

    void moveBy(Offset offset, int sequence) => live.update(
      _window,
      _move(sequence, _start.shift(offset), DenialWindowPlacementPhase.update),
    );

    testWidgets('returns to its size over time, held by the pointer', (
      tester,
    ) async {
      await dragOut(tester);
      expect(shown(tester), _snapped);
      await tester.pump(const Duration(milliseconds: 60));
      final still = shown(tester);
      expect(still.width, inExclusiveRange(_start.width, _snapped.width));
      // The drag moves it by whole pointer steps, whatever its scale is.
      moveBy(_drag, 2);
      await tester.pump();
      expect(shown(tester), rectMoreOrLessEquals(still.shift(_drag)));
      await tester.pumpAndSettle();
      expect(shown(tester), _start.shift(_drag));
      moveBy(_drag * 2, 3);
      await tester.pump();
      expect(shown(tester), _start.shift(_drag * 2));
    });

    testWidgets('released on the way, goes on from what is shown', (
      tester,
    ) async {
      for (final target in [_start.shift(_drag), _snapped]) {
        await dragOut(tester);
        await tester.pump(const Duration(milliseconds: 60));
        moveBy(_drag, 2);
        await tester.pump();
        final before = shown(tester);
        live.finish(_window);
        await tester.pumpWidget(frame(target, dragging: false));
        expect(shown(tester), rectMoreOrLessEquals(before));
        await tester.pumpAndSettle();
        expect(shown(tester), target);
      }
    });

    testWidgets('a plain drag does not animate', (tester) async {
      await dragWindow(tester);
      expect(tester.hasRunningAnimations, isFalse);
    });
  });
}
