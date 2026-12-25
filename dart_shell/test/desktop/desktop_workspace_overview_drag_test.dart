import 'package:denial_desktop/src/desktop/desktop_workspace.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';

// Three columns fit four workspaces in a 2x2 grid; a fourth one makes 1x4 the
// larger grid.
const viewSize = Size(1524, 1016);
const viewport = Rect.fromLTRB(0, 33, 1524, 1016);
const dragged = 4;

Rect column(int index) => Rect.fromLTWH(10.0 + index * 1360, 43, 1350, 963);

DenialWindow tile(int objectId, Rect geometry, int workspaceId) => DenialWindow(
  objectId: objectId,
  objectKind: 'xdg',
  surfaceId: objectId + 10,
  windowId: objectId + 20,
  textureId: objectId + 30,
  title: 'Tile',
  appId: 'tile',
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
  monitorId: 1,
  workspaceId: workspaceId,
  transform: 0,
  scale120: 120,
);

void main() {
  late ProviderContainer container;
  late DesktopWorkspaceController workspace;

  DesktopOverviewState overview() =>
      container.read(desktopWorkspaceProvider).overview!;
  List<Rect> cards() => [
    for (final card in overview().workspaces!.cards) card.rect,
  ];
  int columns() => cards().map((card) => card.left).toSet().length;

  void preview(int objectId, Rect frame) {
    workspace.applyNativePlacement(
      objectId,
      DenialWindowPlacementEvent(
        sequence: 2,
        windowId: objectId + 20,
        contentRect: frame,
        monitorId: 1,
        workspaceId: 1,
        phase: DenialWindowPlacementPhase.update,
        change: DenialWindowPlacementChange.layoutPreview,
      ),
    );
  }

  // The compositor plans the dragged window between the second and the third
  // column of the first workspace.
  void previewDrop() {
    preview(dragged, column(2));
    preview(3, column(3));
  }

  setUp(() {
    container = ProviderContainer();
    addTearDown(container.dispose);
    workspace = container.read(desktopWorkspaceProvider.notifier)
      ..syncWorkspaceConfiguration(enabled: true, count: 4, monitorIds: [1])
      ..syncWindows(
        [
          for (var index = 0; index < 3; index += 1)
            tile(index + 1, column(index), 1),
          tile(dragged, column(0), 2),
        ],
        viewSize,
        1,
        snapshotSequence: 1,
        windowLayout: DesktopWindowLayout.scrolling,
      )
      ..openWorkspaceOverview(
        monitorId: 1,
        bounds: viewport,
        backgroundBounds: Offset.zero & viewSize,
        viewport: viewport,
        orientation: WorkspaceSwitchingOrientation.horizontal,
      )
      ..beginOverviewDrag(dragged);
  });

  test(
    'a previewed drop keeps the cards and the plan under a still pointer',
    () {
      final before = cards();
      final scale = overview().workspaces!.cards.first.scale;
      expect(columns(), 2);
      for (final point in [
        before.first.topCenter + const Offset(0, 1),
        before.first.center,
        before.first.bottomCenter - const Offset(0, 1),
      ]) {
        workspace.moveOverviewBy(
          dragged,
          point - overview().frames[dragged]!.center,
        );
        final plan = workspace.planOverviewDrop(dragged);
        expect(plan!.workspaceId, 1);
        previewDrop();
        expect(cards(), before);
        expect(workspace.planOverviewDrop(dragged), plan);
        final target = overview().workspaces!.cards.first;
        expect(target.scale, lessThan(scale));
        expect(target.rect.expandToInclude(target.contentRect), target.rect);
        expect(
          target.rect.expandToInclude(overview().workspaces!.dropSlot!),
          target.rect,
        );
      }
    },
  );

  test('a drop chooses the grid for the new layout', () {
    workspace.moveOverviewBy(
      dragged,
      cards().first.center - overview().frames[dragged]!.center,
    );
    workspace.planOverviewDrop(dragged);
    previewDrop();
    expect(workspace.dropOverviewWindowOnWorkspace(dragged, 1), isTrue);
    expect(columns(), 1);
  });

  test('a cancelled drag returns to the grid it began with', () {
    final before = cards();
    workspace.moveOverviewBy(
      dragged,
      before.first.center - overview().frames[dragged]!.center,
    );
    workspace.planOverviewDrop(dragged);
    previewDrop();
    workspace.cancelOverviewDrag(dragged);
    expect(cards(), before);
  });
}
