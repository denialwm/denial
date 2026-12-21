import 'package:denial_desktop/src/state/mobile_split_state.dart';
import 'package:denial_desktop/src/state/reference_shell_state.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

DenialWindow _window(
  int id, {
  int splitGroupId = 0,
  Rect geometry = const Rect.fromLTWH(0, 0, 400, 800),
  DenialWindowContentKind contentKind = DenialWindowContentKind.surfaceTree,
}) => DenialWindow(
  objectId: id,
  objectKind: 'root_surface',
  surfaceId: id,
  windowId: id,
  textureId: contentKind == DenialWindowContentKind.localFlutter ? 0 : id,
  title: 'App $id',
  appId: 'app.$id',
  width: geometry.width.round(),
  height: geometry.height.round(),
  surfaceX: 0,
  surfaceY: 0,
  surfaceWidth: geometry.width,
  surfaceHeight: geometry.height,
  textureSourceX: 0,
  textureSourceY: 0,
  textureSourceWidth: geometry.width,
  textureSourceHeight: geometry.height,
  geometryX: geometry.left,
  geometryY: geometry.top,
  geometryWidth: geometry.width,
  geometryHeight: geometry.height,
  monitorId: 0,
  splitGroupId: splitGroupId,
  transform: 0,
  scale120: 120,
  contentKind: contentKind,
);

void main() {
  group('Multi-split policy', () {
    test('allows 3+ pane splits only in landscape with enough real estate', () {
      expect(mobileAllowsMultiSplit(const Size(412, 915)), isFalse);
      expect(mobileAllowsMultiSplit(const Size(915, 412)), isFalse);
      expect(mobileAllowsMultiSplit(const Size(800, 1280)), isFalse);
      expect(mobileAllowsMultiSplit(const Size(960, 720)), isFalse);
      expect(mobileAllowsMultiSplit(const Size(1280, 720)), isTrue);
      expect(mobileAllowsMultiSplit(const Size(1280, 800)), isTrue);
    });

    test('enforces minimum resulting tile dimensions for multi-way splits', () {
      expect(
        canSplitMobileTile(
          const Rect.fromLTWH(0, 0, 620, 700),
          DenialSplitDirection.right,
        ),
        isTrue,
      );
      expect(
        canSplitMobileTile(
          const Rect.fromLTWH(0, 0, 400, 700),
          DenialSplitDirection.right,
        ),
        isFalse,
      );
      expect(
        canSplitMobileTile(
          const Rect.fromLTWH(0, 0, 400, 500),
          DenialSplitDirection.down,
        ),
        isTrue,
      );
      expect(
        canSplitMobileTile(
          const Rect.fromLTWH(0, 0, 400, 380),
          DenialSplitDirection.down,
        ),
        isFalse,
      );
    });
  });

  group('Smooth divider projection', () {
    test('projects 2-pane vertical split smoothly and preserves gap', () {
      const bounds = Rect.fromLTWH(8, 56, 396, 827);
      const top = Rect.fromLTWH(8, 56, 396, 407);
      const bottom = Rect.fromLTWH(8, 475, 396, 408);
      const divider = DenialSplitDivider(
        groupId: 1,
        path: 0,
        axis: DenialSplitAxis.vertical,
        ratio: 0.5,
        rect: Rect.fromLTWH(8, 463, 396, 12),
        bounds: bounds,
        firstWindowId: 1,
        secondWindowId: 2,
      );

      final projected = projectSplitDividerDrag(
        tileRects: const {1: top, 2: bottom},
        dividers: const [divider],
        dragged: divider,
        ratio: 0.7,
      );

      final newTop = projected.tileRects[1]!;
      final newBottom = projected.tileRects[2]!;
      final newDivider = projected.dividers.single;
      expect(newTop.top, closeTo(bounds.top, 0.01));
      expect(newTop.bottom, closeTo(newDivider.rect.top, 0.01));
      expect(newDivider.rect.height, closeTo(12, 0.01));
      expect(newBottom.top, closeTo(newDivider.rect.bottom, 0.01));
      expect(newBottom.bottom, closeTo(bounds.bottom, 0.01));
      expect(newTop.height / (bounds.height - 12), closeTo(0.7, 0.01));
    });

    test('projects 3-pane Dwindle splits and isolates sibling subtrees', () {
      const rootBounds = Rect.fromLTWH(8, 56, 1264, 712);
      const rightBounds = Rect.fromLTWH(646, 56, 626, 712);
      const tileA = Rect.fromLTWH(8, 56, 626, 712);
      const tileB = Rect.fromLTWH(646, 56, 626, 350);
      const tileC = Rect.fromLTWH(646, 418, 626, 350);
      const rootDivider = DenialSplitDivider(
        groupId: 2,
        path: 0,
        axis: DenialSplitAxis.horizontal,
        ratio: 0.5,
        rect: Rect.fromLTWH(634, 56, 12, 712),
        bounds: rootBounds,
        firstWindowId: 1,
        secondWindowId: 2,
      );
      const nestedDivider = DenialSplitDivider(
        groupId: 2,
        path: 65,
        axis: DenialSplitAxis.vertical,
        ratio: 0.5,
        rect: Rect.fromLTWH(646, 406, 626, 12),
        bounds: rightBounds,
        firstWindowId: 2,
        secondWindowId: 3,
      );

      // Dragging root horizontal divider moves A, B, C and nestedDivider X.
      final rootDrag = projectSplitDividerDrag(
        tileRects: const {1: tileA, 2: tileB, 3: tileC},
        dividers: const [rootDivider, nestedDivider],
        dragged: rootDivider,
        ratio: 0.35,
      );
      expect(rootDrag.tileRects[1]!.width, lessThan(tileA.width));
      expect(
        rootDrag.tileRects[2]!.left,
        closeTo(rootDrag.dividers[0].rect.right, 0.01),
      );
      expect(
        rootDrag.tileRects[3]!.left,
        closeTo(rootDrag.dividers[0].rect.right, 0.01),
      );
      expect(
        rootDrag.dividers[1].rect.left,
        closeTo(rootDrag.tileRects[2]!.left, 0.01),
      );
      expect(
        rootDrag.dividers[1].rect.right,
        closeTo(rootDrag.tileRects[2]!.right, 0.01),
      );

      // Dragging nested vertical divider leaves tile A completely unchanged.
      final nestedDrag = projectSplitDividerDrag(
        tileRects: const {1: tileA, 2: tileB, 3: tileC},
        dividers: const [rootDivider, nestedDivider],
        dragged: nestedDivider,
        ratio: 0.65,
      );
      expect(nestedDrag.tileRects[1], equals(tileA));
      expect(nestedDrag.tileRects[2]!.height, greaterThan(tileB.height));
      expect(nestedDrag.tileRects[3]!.height, lessThan(tileC.height));
      expect(nestedDrag.dividers[0], equals(rootDivider));
    });

    test('snaps divider drag cleanly to 0.5 near center', () {
      const divider = DenialSplitDivider(
        groupId: 1,
        path: 0,
        axis: DenialSplitAxis.horizontal,
        ratio: 0.3,
        rect: Rect.fromLTWH(300, 56, 12, 700),
        bounds: Rect.fromLTWH(8, 56, 1012, 700),
        firstWindowId: 1,
        secondWindowId: 2,
      );
      final nearHalf = splitRatioFromPointer(divider, const Offset(510, 400));
      expect(nearHalf.snappedHalf, isTrue);
      expect(nearHalf.ratio, 0.5);

      final offCenter = splitRatioFromPointer(divider, const Offset(750, 400));
      expect(offCenter.snappedHalf, isFalse);
      expect(offCenter.ratio, greaterThan(0.7));
    });
  });

  group('Recents hold-drag drop resolution', () {
    test('joins two standalone cards in portrait and blocks 3-way split', () {
      const portrait = Size(412, 915);
      final w1 = _window(1);
      final w2 = _window(2);
      final w3 = _window(
        3,
        splitGroupId: 5,
        geometry: const Rect.fromLTWH(8, 56, 396, 400),
      );
      final w4 = _window(
        4,
        splitGroupId: 5,
        geometry: const Rect.fromLTWH(8, 468, 396, 400),
      );

      final card1 = MobileDeckCard.single(w1);
      final card2 = MobileDeckCard.single(w2);
      final splitCard = MobileDeckCard.split(
        groupId: 5,
        windows: [w3, w4],
        dividers: const [],
      );

      final cardsById = {
        card1.id: card1,
        card2.id: card2,
        splitCard.id: splitCard,
      };
      final rects = {
        card1.id: const Rect.fromLTWH(76, 170, 260, 575),
        card2.id: const Rect.fromLTWH(352, 170, 260, 575),
        splitCard.id: const Rect.fromLTWH(-200, 170, 260, 575),
      };

      // Dropping card1 onto lower half of card2 creates a Down split.
      final joinTarget = resolveRecentsDropTarget(
        pointer: const Offset(480, 600),
        sourceCard: card1,
        draggedWindow: w1,
        deckOrder: [splitCard.id, card1.id, card2.id],
        drawnOrder: [splitCard.id, card1.id, card2.id],
        cardsById: cardsById,
        cardRects: rects,
        viewSize: portrait,
        sceneOrigin: Offset.zero,
        ltr: true,
      );
      expect(joinTarget, isA<RecentsDropJoinSplit>());
      final join = joinTarget as RecentsDropJoinSplit;
      expect(join.targetWindow.objectId, 2);
      expect(join.direction, DenialSplitDirection.down);

      // Dropping card1 onto an already-split card in portrait is blocked.
      final blocked = resolveRecentsDropTarget(
        pointer: const Offset(-70, 300),
        sourceCard: card1,
        draggedWindow: w1,
        deckOrder: [splitCard.id, card1.id, card2.id],
        drawnOrder: [splitCard.id, card1.id, card2.id],
        cardsById: cardsById,
        cardRects: rects,
        viewSize: portrait,
        sceneOrigin: Offset.zero,
        ltr: true,
      );
      expect(blocked, isNot(isA<RecentsDropJoinSplit>()));
    });

    test('allows Dwindle 3-way split on landscape tablet and separates tiles', () {
      const tabletLandscape = Size(1280, 800);
      final w1 = _window(
        1,
        splitGroupId: 9,
        geometry: const Rect.fromLTWH(8, 56, 626, 712),
      );
      final w2 = _window(
        2,
        splitGroupId: 9,
        geometry: const Rect.fromLTWH(646, 56, 626, 712),
      );
      final w3 = _window(3, geometry: const Rect.fromLTWH(0, 0, 1280, 800));

      final splitCard = MobileDeckCard.split(
        groupId: 9,
        windows: [w1, w2],
        dividers: const [],
      );
      final singleCard = MobileDeckCard.single(w3);

      final cardsById = {splitCard.id: splitCard, singleCard.id: singleCard};
      final rects = {
        splitCard.id: const Rect.fromLTWH(240, 150, 800, 500),
        singleCard.id: const Rect.fromLTWH(860, 150, 800, 500),
      };

      // Dragging w3 onto bottom edge of w2 (right half of splitCard) splits w2!
      final dwindle = resolveRecentsDropTarget(
        pointer: const Offset(760, 620),
        sourceCard: singleCard,
        draggedWindow: w3,
        deckOrder: [splitCard.id, singleCard.id],
        drawnOrder: [splitCard.id, singleCard.id],
        cardsById: cardsById,
        cardRects: rects,
        viewSize: tabletLandscape,
        sceneOrigin: Offset.zero,
        ltr: true,
      );
      expect(dwindle, isA<RecentsDropJoinSplit>());
      final join = dwindle as RecentsDropJoinSplit;
      expect(join.targetWindow.objectId, 2);
      expect(join.direction, DenialSplitDirection.down);

      // Dragging w1 out of splitCard into left empty margin separates it.
      final separate = resolveRecentsDropTarget(
        pointer: const Offset(80, 400),
        sourceCard: splitCard,
        draggedWindow: w1,
        deckOrder: [splitCard.id, singleCard.id],
        drawnOrder: [splitCard.id, singleCard.id],
        cardsById: cardsById,
        cardRects: rects,
        viewSize: tabletLandscape,
        sceneOrigin: Offset.zero,
        ltr: true,
      );
      expect(separate, isA<RecentsDropSeparate>());
      expect((separate as RecentsDropSeparate).insertIndex, 0);

      // Releasing w1 back inside its own splitCard cancels separation when
      // not live-detached.
      final stay = resolveRecentsDropTarget(
        pointer: const Offset(400, 400),
        sourceCard: splitCard,
        draggedWindow: w1,
        deckOrder: [splitCard.id, singleCard.id],
        drawnOrder: [splitCard.id, singleCard.id],
        cardsById: cardsById,
        cardRects: rects,
        viewSize: tabletLandscape,
        sceneOrigin: Offset.zero,
        ltr: true,
      );
      expect(stay, isA<RecentsDropNone>());
    });

    test(
      'rearranges tiles inside a split card once live-detached while held',
      () {
        const tabletLandscape = Size(1280, 800);
        final w1 = _window(1, geometry: const Rect.fromLTWH(0, 0, 1280, 800));
        final w2 = _window(2, geometry: const Rect.fromLTWH(0, 0, 1280, 800));
        final oldSplitCard = MobileDeckCard.split(
          groupId: 9,
          windows: [
            _window(
              1,
              splitGroupId: 9,
              geometry: const Rect.fromLTWH(8, 56, 626, 712),
            ),
            _window(
              2,
              splitGroupId: 9,
              geometry: const Rect.fromLTWH(646, 56, 626, 712),
            ),
          ],
          dividers: const [],
        );
        // After picking up w1, w2 is now a standalone card in place while w1 is
        // held under the finger and hidden from deckOrder.
        final survivorCard = MobileDeckCard.single(w2);
        final liftedCard = MobileDeckCard.single(w1);
        final cardsById = {
          survivorCard.id: survivorCard,
          liftedCard.id: liftedCard,
        };
        final rects = {
          survivorCard.id: const Rect.fromLTWH(240, 150, 800, 500),
        };

        // Dropping w1 onto the right edge of survivor w2 swaps their order.
        final swapRight = resolveRecentsDropTarget(
          pointer: const Offset(900, 400),
          sourceCard: oldSplitCard,
          draggedWindow: w1,
          deckOrder: [survivorCard.id],
          drawnOrder: [survivorCard.id],
          cardsById: cardsById,
          cardRects: rects,
          viewSize: tabletLandscape,
          sceneOrigin: Offset.zero,
          ltr: true,
          detachedFromSplit: true,
        );
        expect(swapRight, isA<RecentsDropJoinSplit>());
        final joinRight = swapRight as RecentsDropJoinSplit;
        expect(joinRight.targetWindow.objectId, 2);
        expect(joinRight.direction, DenialSplitDirection.right);

        // Dropping w1 onto the top edge of w2 rotates the split vertically.
        final rotateTop = resolveRecentsDropTarget(
          pointer: const Offset(640, 190),
          sourceCard: oldSplitCard,
          draggedWindow: w1,
          deckOrder: [survivorCard.id],
          drawnOrder: [survivorCard.id],
          cardsById: cardsById,
          cardRects: rects,
          viewSize: tabletLandscape,
          sceneOrigin: Offset.zero,
          ltr: true,
          detachedFromSplit: true,
        );
        expect(rotateTop, isA<RecentsDropJoinSplit>());
        expect(
          (rotateTop as RecentsDropJoinSplit).direction,
          DenialSplitDirection.up,
        );

        // Dropping w1 outside the card separates it into a standalone slot.
        final separate = resolveRecentsDropTarget(
          pointer: const Offset(80, 400),
          sourceCard: oldSplitCard,
          draggedWindow: w1,
          deckOrder: [survivorCard.id],
          drawnOrder: [survivorCard.id],
          cardsById: cardsById,
          cardRects: rects,
          viewSize: tabletLandscape,
          sceneOrigin: Offset.zero,
          ltr: true,
          detachedFromSplit: true,
        );
        expect(separate, isA<RecentsDropSeparate>());
        expect((separate as RecentsDropSeparate).insertIndex, 0);

        // In a 3-pane split where picking up w1 leaves 2-pane [w2, w3] in the
        // SAME card id (-9), dropping w1 back onto w3 rearranges inside -9.
        final w2Reflow = _window(
          2,
          splitGroupId: 9,
          geometry: const Rect.fromLTWH(8, 56, 626, 712),
        );
        final w3Reflow = _window(
          3,
          splitGroupId: 9,
          geometry: const Rect.fromLTWH(646, 56, 626, 712),
        );
        final reflowedSplit = MobileDeckCard.split(
          groupId: 9,
          windows: [w2Reflow, w3Reflow],
          dividers: const [],
        );
        final rejoinSameGroup = resolveRecentsDropTarget(
          pointer: const Offset(760, 620),
          sourceCard: oldSplitCard,
          draggedWindow: w1,
          deckOrder: [reflowedSplit.id],
          drawnOrder: [reflowedSplit.id],
          cardsById: {
            reflowedSplit.id: reflowedSplit,
            liftedCard.id: liftedCard,
          },
          cardRects: {
            reflowedSplit.id: const Rect.fromLTWH(240, 150, 800, 500),
          },
          viewSize: tabletLandscape,
          sceneOrigin: Offset.zero,
          ltr: true,
          detachedFromSplit: true,
        );
        expect(rejoinSameGroup, isA<RecentsDropJoinSplit>());
        final rejoin = rejoinSameGroup as RecentsDropJoinSplit;
        expect(rejoin.targetWindow.objectId, 3);
        expect(rejoin.direction, DenialSplitDirection.down);
      },
    );
  });

  group('ReferenceShellState split deck cards', () {
    test('groups split windows into one composite card and keeps standalone unchanged', () {
      final w1 = _window(
        10,
        splitGroupId: 4,
        geometry: const Rect.fromLTWH(8, 56, 396, 400),
      );
      final w2 = _window(
        20,
        splitGroupId: 4,
        geometry: const Rect.fromLTWH(8, 468, 396, 400),
      );
      final w3 = _window(30, splitGroupId: 0);
      const divider = DenialSplitDivider(
        groupId: 4,
        path: 0,
        axis: DenialSplitAxis.vertical,
        ratio: 0.5,
        rect: Rect.fromLTWH(8, 456, 396, 12),
        bounds: Rect.fromLTWH(8, 56, 396, 812),
        firstWindowId: 10,
        secondWindowId: 20,
      );

      final shell = ShellState(
        windows: [w2, w1, w3],
        splitDividers: const [divider],
        windowSnapshotSequence: 1,
        locked: false,
        foregroundObjectId: 20,
      );
      final state = ReferenceShellState.initial(shell);

      expect(state.deckCards, hasLength(2));
      expect(state.inActiveSplit, isTrue);
      expect(state.activeSplitGroupId, 4);
      // Spatially ordered top-to-bottom regardless of z-order.
      expect(state.activeSplitWindows.map((w) => w.objectId).toList(), [
        10,
        20,
      ]);
      expect(state.activeSplitDividers, [divider]);
      expect(state.deckCardIdOf(10), -4);
      expect(state.deckCardIdOf(20), -4);
      expect(state.deckCardIdOf(30), 30);
      expect(state.canSwitchApps, isTrue);

      // When only the split card exists, there is no second card to switch to.
      final onlySplit = ReferenceShellState.initial(
        ShellState(
          windows: [w1, w2],
          splitDividers: const [divider],
          windowSnapshotSequence: 2,
          locked: false,
          foregroundObjectId: 10,
        ),
      );
      expect(onlySplit.deckCards, hasLength(1));
      expect(onlySplit.canSwitchApps, isFalse);
    });
  });
}
