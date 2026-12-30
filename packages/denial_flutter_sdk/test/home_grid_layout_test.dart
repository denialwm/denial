import 'dart:io';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:flutter_test/flutter_test.dart';

DesktopApp _app(String id) => DesktopApp(
  id: id,
  name: id,
  exec: id,
  desktopPath: '/usr/share/applications/$id.desktop',
  categories: const <String>[],
);

HomeGridItem _item(String id) => HomeGridItem.app(_app(id));

List<String?> _ids(List<HomeGridItem?> slots) => [
  for (final item in slots) item?.id,
];

void main() {
  const pageSize = 16;

  setUp(() {
    HomeGridLayout.columns = 4;
    HomeGridLayout.rows = 0;
    HomeGridLayout.sharedBottomRow = false;
  });

  group('folders', () {
    test('an app dropped on an app makes a folder in the target cell', () {
      final slots = [_item('a'), null, _item('b')];
      final next = HomeGridLayout.merge(
        slots,
        0,
        2,
        folderId: 'folder:x',
        folderName: 'Games',
      )!;
      expect(next[0], isNull);
      final folder = next[2]!;
      expect(folder.isFolder, isTrue);
      expect(folder.folderName, 'Games');
      expect(folder.folderApps.map((item) => item.id), ['app:b', 'app:a']);
    });

    test('an app dropped on a folder joins it at the end', () {
      final folder = HomeGridItem.folder(
        id: 'folder:x',
        name: 'Tools',
        apps: [_item('a'), _item('b')],
      );
      final next = HomeGridLayout.merge(
        [folder, _item('c')],
        1,
        0,
        folderId: 'folder:unused',
        folderName: 'unused',
      )!;
      expect(next[1], isNull);
      expect(next[0]!.id, 'folder:x');
      expect(next[0]!.folderApps.map((item) => item.id), [
        'app:a',
        'app:b',
        'app:c',
      ]);
    });

    test('widgets and folders never merge into anything', () {
      final folder = HomeGridItem.folder(
        id: 'folder:x',
        name: 'Tools',
        apps: [_item('a'), _item('b')],
      );
      final slots = [HomeGridItem.clock(), null, _item('c'), folder];
      expect(HomeGridLayout.canMerge(slots, 0, 2), isFalse);
      expect(HomeGridLayout.canMerge(slots, 3, 2), isFalse);
      expect(HomeGridLayout.canMerge(slots, 2, 0), isFalse);
      expect(HomeGridLayout.canMerge(slots, 2, 3), isTrue);
    });

    test('a folder left with one app becomes that app', () {
      final folder = HomeGridItem.folder(
        id: 'folder:x',
        name: 'Tools',
        apps: [_item('a'), _item('b')],
      );
      final next = HomeGridLayout.moveOutOfFolder(
        [folder],
        0,
        'app:a',
        5,
        pageSize,
      )!;
      expect(_ids(next), ['app:b', null, null, null, null, 'app:a']);
    });

    test('an app moved out of a folder takes the nearest free cell', () {
      final folder = HomeGridItem.folder(
        id: 'folder:x',
        name: 'Tools',
        apps: [_item('a'), _item('b'), _item('c')],
      );
      final next = HomeGridLayout.moveOutOfFolder(
        [folder, _item('d'), null],
        0,
        'app:c',
        1,
        pageSize,
      )!;
      expect(_ids(next), ['folder:x', 'app:d', 'app:c']);
      expect(next[0]!.folderApps.length, 2);
    });

    test('an app moves from one folder into another', () {
      final first = HomeGridItem.folder(
        id: 'folder:1',
        name: 'One',
        apps: [_item('a'), _item('b'), _item('c')],
      );
      final second = HomeGridItem.folder(
        id: 'folder:2',
        name: 'Two',
        apps: [_item('d'), _item('e')],
      );
      final next = HomeGridLayout.moveFromFolderInto(
        [first, second],
        0,
        'app:a',
        1,
        folderId: 'folder:3',
        folderName: 'Three',
      )!;
      expect(next[0]!.folderApps.map((item) => item.id), ['app:b', 'app:c']);
      expect(next[1]!.folderApps.map((item) => item.id), [
        'app:d',
        'app:e',
        'app:a',
      ]);
    });

    test('reordering keeps every app', () {
      final folder = HomeGridItem.folder(
        id: 'folder:x',
        name: 'Tools',
        apps: [_item('a'), _item('b'), _item('c')],
      );
      final next = HomeGridLayout.reorderFolder([folder], 0, 'app:a', 2)!;
      expect(next[0]!.folderApps.map((item) => item.id), [
        'app:b',
        'app:c',
        'app:a',
      ]);
    });

    test('folder contents count as grid applications', () {
      final folder = HomeGridItem.folder(
        id: 'folder:x',
        name: 'Tools',
        apps: [_item('a'), _item('b')],
      );
      expect(
        HomeGridLayout.appsIn([HomeGridItem.clock(), folder, null, _item('c')])
            .map((item) => item.id),
        ['app:a', 'app:b', 'app:c'],
      );
    });
  });

  group('saved layouts', () {
    test('restore folders, drop missing apps and dissolve a lone app', () {
      final slots = HomeGridLayout.initialSlotsForApps(
        [_app('a'), _app('b'), _app('c'), _app('d')],
        const [],
        const [
          HomeLayoutSlot(id: 'widget:clock', colSpan: 2, rowSpan: 1),
          null,
          HomeLayoutSlot(
            id: 'folder:x',
            name: 'Tools',
            children: ['app:a', 'app:b'],
          ),
          HomeLayoutSlot(
            id: 'folder:y',
            name: 'Gone',
            children: ['app:c', 'app:uninstalled'],
          ),
        ],
      );
      expect(_ids(slots), ['widget:clock', null, 'folder:x', 'app:c', 'app:d']);
      expect(slots[2]!.folderName, 'Tools');
    });

    test('a refresh removes uninstalled apps from folders', () {
      final folder = HomeGridItem.folder(
        id: 'folder:x',
        name: 'Tools',
        apps: [_item('a'), _item('b'), _item('c')],
      );
      final slots = HomeGridLayout.refreshSlotsForApps(
        [folder],
        [_app('a'), _app('c')],
        const [],
      );
      expect(slots.single!.folderApps.map((item) => item.id), [
        'app:a',
        'app:c',
      ]);
    });

    test('apps taken off home stay off it, new apps still arrive', () {
      final slots = HomeGridLayout.initialSlotsForApps(
        [_app('a'), _app('b'), _app('c')],
        const [],
        const [
          HomeLayoutSlot(id: 'widget:clock', colSpan: 2, rowSpan: 1),
          null,
          HomeLayoutSlot(id: 'app:b'),
        ],
        offHome: {'app:b'},
      );
      expect(_ids(slots), ['widget:clock', null, null, 'app:a', 'app:c']);
      final refreshed = HomeGridLayout.refreshSlotsForApps(
        slots,
        [_app('a'), _app('b'), _app('c'), _app('d')],
        const [],
        offHome: {'app:b'},
      );
      expect(_ids(refreshed), [
        'widget:clock',
        null,
        null,
        'app:a',
        'app:c',
        'app:d',
      ]);
    });

    test('unseen apps are those no layout places and none took off', () {
      expect(
        HomeGridLayout.unseenAppIds(
          [_app('a'), _app('b'), _app('c'), _app('d'), _app('e')],
          const [],
          const [
            [HomeLayoutSlot(id: 'app:a'), null],
            [
              HomeLayoutSlot(
                id: 'folder:x',
                name: 'Games',
                children: ['app:b'],
              ),
            ],
          ],
          ['app:c'],
        ),
        ['app:d', 'app:e'],
      );
    });

    test('off-home ids name only installed apps, in their order', () {
      expect(
        HomeGridLayout.appItems(
          ['app:c', 'app:gone', 'app:a'],
          [_app('a'), _app('b'), _app('c')],
          const [],
        ).map((item) => item.id),
        ['app:c', 'app:a'],
      );
    });
  });

  group('orientations', () {
    test('a reflow keeps the order and fits every item in its page', () {
      HomeGridLayout.columns = 6;
      final slots = [
        _item('a'),
        null,
        null,
        null,
        HomeGridItem.clock(colSpan: 4, rowSpan: 3),
        null,
        null,
        null,
        _item('b'),
      ];
      final next = HomeGridLayout.reflowSlots(slots, 18);
      // The widget covers cells 1-4, 7-10 and 13-16 of the first page.
      expect(_ids(next).take(6), [
        'app:a',
        'widget:clock',
        null,
        null,
        null,
        'app:b',
      ]);
      expect(next.skip(6), everyElement(isNull));
      expect([next[1]!.colSpan, next[1]!.rowSpan], [4, 3]);
    });

    test('a reflow shrinks a widget taller than the page', () {
      HomeGridLayout.columns = 6;
      final next = HomeGridLayout.reflowSlots([
        HomeGridItem.clock(colSpan: 2, rowSpan: 3),
      ], 12);
      expect([next[0]!.colSpan, next[0]!.rowSpan], [2, 2]);
    });

    test('a reflow shrinks a widget to fit above the bottom row', () {
      HomeGridLayout.columns = 4;
      HomeGridLayout.rows = 2;
      for (final shared in [false, true]) {
        HomeGridLayout.sharedBottomRow = shared;
        final next = HomeGridLayout.reflowSlots([
          HomeGridItem.clock(colSpan: 2, rowSpan: 2),
          _item('a'),
          _item('b'),
        ], 8);
        expect([next[0]!.colSpan, next[0]!.rowSpan], [2, 1]);
        expect(HomeGridLayout.appsIn(next).map((item) => item.id), [
          'app:a',
          'app:b',
        ]);
      }

      HomeGridLayout.rows = 3;
      HomeGridLayout.sharedBottomRow = false;
      final threeRows = HomeGridLayout.reflowSlots([
        HomeGridItem.clock(colSpan: 2, rowSpan: 3),
      ], 12);
      expect([threeRows[0]!.colSpan, threeRows[0]!.rowSpan], [2, 2]);
    });

    test('restoring and conforming shrink widgets that cannot fit above the bottom row', () {
      HomeGridLayout.columns = 4;
      HomeGridLayout.rows = 2;
      for (final shared in [false, true]) {
        HomeGridLayout.sharedBottomRow = shared;
        final restored = HomeGridLayout.initialSlotsForApps(
          [_app('a'), _app('b')],
          const [],
          const [
            HomeLayoutSlot(id: 'widget:clock', colSpan: 2, rowSpan: 2),
            null,
            HomeLayoutSlot(id: 'app:a'),
          ],
        );
        expect([restored[0]!.colSpan, restored[0]!.rowSpan], [2, 1]);
        expect(HomeGridLayout.appsIn(restored).map((item) => item.id).toSet(), {
          'app:a',
          'app:b',
        });

        final conformed = HomeGridLayout.conform([
          HomeGridItem.clock(colSpan: 2, rowSpan: 2),
          null,
          _item('a'),
        ]);
        expect([conformed[0]!.colSpan, conformed[0]!.rowSpan], [2, 1]);
        expect(identical(HomeGridLayout.conform(conformed), conformed), isTrue);
      }
    });

    test('external widgets with larger min spans still fit a smaller grid', () {
      HomeGridLayout.columns = 4;
      HomeGridLayout.rows = 2;
      HomeGridLayout.sharedBottomRow = true;
      final widget = HomeGridItem.widget(
        instanceId: 'w-1',
        providerId: 'droidloom',
        kind: 'com.example/.Tall',
        colSpan: 5,
        rowSpan: 2,
        minColSpan: 5,
        maxColSpan: 6,
        minRowSpan: 2,
        maxRowSpan: 4,
      );
      final reflowed = HomeGridLayout.reflowSlots([widget, _item('a')], 8);
      expect([reflowed[0]!.colSpan, reflowed[0]!.rowSpan], [4, 1]);
      expect(HomeGridLayout.appsIn(reflowed).single.id, 'app:a');

      final placed = HomeGridLayout.placeItemInFirstFreeSlot(const [], widget);
      expect([placed[0]!.colSpan, placed[0]!.rowSpan], [4, 1]);
    });

    test('placement and reflow stay bounded across grid shapes and degenerate bounds', () {
      for (var cols = 4; cols <= 14; cols += 1) {
        for (var rows = 1; rows <= 16; rows += 1) {
          for (final shared in [false, true]) {
            HomeGridLayout.columns = cols;
            HomeGridLayout.rows = rows;
            HomeGridLayout.sharedBottomRow = shared;
            final pageSize = cols * rows;
            final expectedMaxRows = rows < 2 ? 1 : rows - 1;
            for (var colSpan = 2; colSpan <= 4; colSpan += 1) {
              for (var rowSpan = 1; rowSpan <= 3; rowSpan += 1) {
                final clock = HomeGridItem.clock(
                  colSpan: colSpan,
                  rowSpan: rowSpan,
                );
                final reflowed = HomeGridLayout.reflowSlots([
                  clock,
                  _item('a'),
                ], pageSize);
                expect(reflowed[0]!.colSpan, colSpan <= cols ? colSpan : cols);
                expect(
                  reflowed[0]!.rowSpan,
                  rowSpan <= expectedMaxRows ? rowSpan : expectedMaxRows,
                );
                expect(HomeGridLayout.appsIn(reflowed).single.id, 'app:a');

                final restored = HomeGridLayout.initialSlotsForApps(
                  [_app('a')],
                  const [],
                  [
                    HomeLayoutSlot(
                      id: HomeGridItem.clockId,
                      colSpan: colSpan,
                      rowSpan: rowSpan,
                    ),
                  ],
                );
                expect(
                  restored[0]!.rowSpan,
                  rowSpan <= expectedMaxRows ? rowSpan : expectedMaxRows,
                );
                expect(HomeGridLayout.appsIn(restored).single.id, 'app:a');
              }
            }
          }
        }
      }

      // Pathological 1-column grid where a clock (2 columns at least) cannot legally fit.
      HomeGridLayout.columns = 1;
      HomeGridLayout.rows = 2;
      HomeGridLayout.sharedBottomRow = true;
      final impossibleReflow = HomeGridLayout.reflowSlots([
        HomeGridItem.clock(rowSpan: 2),
        _item('a'),
      ], 2);
      expect(impossibleReflow[0]!.rowSpan, 1);
      expect(HomeGridLayout.appsIn(impossibleReflow).single.id, 'app:a');
      expect(
        identical(HomeGridLayout.conform(impossibleReflow), impossibleReflow),
        isTrue,
      );

      final impossibleRestore = HomeGridLayout.initialSlotsForApps(
        [_app('a')],
        const [],
        const [
          HomeLayoutSlot(id: HomeGridItem.clockId, colSpan: 2, rowSpan: 2),
        ],
      );
      expect(impossibleRestore[0]!.rowSpan, 1);
      expect(HomeGridLayout.appsIn(impossibleRestore).single.id, 'app:a');
    });

    test('each orientation saves its own layout', () async {
      final home = await Directory.systemTemp.createTemp('home-layout');
      addTearDown(() => home.delete(recursive: true));
      final repository = HomeLayoutRepository(
        paths: RuntimePaths(environment: {'HOME': home.path}),
      );
      final folder = HomeGridItem.folder(
        id: 'folder:x',
        name: 'Tools',
        apps: [_item('a'), _item('b')],
      );
      await repository.saveLayouts(
        HomeSavedLayouts(
          layouts: {
            HomeOrientation.portrait: [
              HomeLayoutSlot.of(HomeGridItem.clock(rowSpan: 2)),
              null,
              HomeLayoutSlot.of(folder),
            ],
            HomeOrientation.landscape: [HomeLayoutSlot.of(_item('c'))],
          },
        ),
      );

      final saved = await repository.readSavedLayouts();
      expect(saved.unassigned, isNull);
      final portrait = saved.layouts[HomeOrientation.portrait]!;
      expect([portrait[0]!.id, portrait[0]!.rowSpan], ['widget:clock', 2]);
      expect(portrait[1], isNull);
      expect(portrait[2]!.children, ['app:a', 'app:b']);
      expect(saved.layouts[HomeOrientation.landscape]!.single!.id, 'app:c');
    });

    test('a layout keeps the grid it was made for', () async {
      final home = await Directory.systemTemp.createTemp('home-layout');
      addTearDown(() => home.delete(recursive: true));
      final paths = RuntimePaths(environment: {'HOME': home.path});
      final repository = HomeLayoutRepository(paths: paths);
      await repository.saveLayouts(
        HomeSavedLayouts(
          layouts: {
            HomeOrientation.portrait: [HomeLayoutSlot.of(_item('a'))],
          },
          grids: const {HomeOrientation.portrait: (columns: 5, rows: 6)},
        ),
      );
      expect((await repository.readSavedLayouts()).grids, {
        HomeOrientation.portrait: (columns: 5, rows: 6),
      });

      await (await paths.layoutFile()).writeAsString(
        '{"portrait": ["app:a"], "grids": {"portrait": {"columns": 0}}}',
      );
      expect((await repository.readSavedLayouts()).grids, isEmpty);
    });

    test('changes made at once save the last one, whole', () async {
      final home = await Directory.systemTemp.createTemp('home-layout');
      addTearDown(() => home.delete(recursive: true));
      final paths = RuntimePaths(environment: {'HOME': home.path});
      final repository = HomeLayoutRepository(paths: paths);
      HomeSavedLayouts layout(int apps) => HomeSavedLayouts(
        layouts: {
          HomeOrientation.portrait: [
            for (var index = 0; index < apps; index += 1)
              HomeLayoutSlot.of(_item('$index')),
          ],
        },
      );
      await Future.wait([
        for (var apps = 2000; apps > 0; apps -= 100)
          repository.saveLayouts(layout(apps)),
      ]);

      final saved = await repository.readSavedLayouts();
      expect(saved.loadStatus, HomeLayoutLoadStatus.loaded);
      expect(saved.layouts[HomeOrientation.portrait], hasLength(100));
      final folder = (await paths.layoutFile()).parent;
      expect(folder.listSync(), hasLength(1));

      await repository.saveLayouts(layout(3));
      expect(
        (await repository.readSavedLayouts()).layouts[HomeOrientation.portrait],
        hasLength(3),
      );
    });

    test('a layout from before orientations belongs to none yet', () async {
      final home = await Directory.systemTemp.createTemp('home-layout');
      addTearDown(() => home.delete(recursive: true));
      final paths = RuntimePaths(environment: {'HOME': home.path});
      await (await paths.layoutFile()).writeAsString(
        '{"version": 3, "slots": ["app:a", null]}',
      );

      final saved = await HomeLayoutRepository(paths: paths).readSavedLayouts();
      expect(saved.layouts, isEmpty);
      expect([for (final slot in saved.unassigned!) slot?.id], ['app:a', null]);
    });
  });

  group('icons per row', () {
    // Two pages of 4 x 3: a clock and apps above, apps in the bottom rows.
    List<HomeGridItem?> pages() => [
      HomeGridItem.clock(), null, _item('a'), _item('b'), //
      _item('c'), null, null, _item('d'),
      _item('e'), null, _item('f'), _item('g'),
      _item('h'), _item('i'), _item('j'), _item('k'),
      _item('l'), null, null, null,
      null, _item('m'), null, null,
    ];
    const from = (columns: 4, rows: 3);

    void expectWhole(List<HomeGridItem?> slots) {
      expect([for (final app in HomeGridLayout.appsIn(slots)) app.id]..sort(), [
        for (final id in 'abcdefghijklm'.split('')) 'app:$id',
      ]);
      final covered = <int>{};
      for (final (index, item) in slots.indexed) {
        if (item == null) continue;
        for (final cell in HomeGridLayout.cellsFor(index, item)) {
          expect(covered.add(cell), isTrue, reason: 'cell $cell twice');
        }
      }
      expect(identical(HomeGridLayout.conform(slots), slots), isTrue);
    }

    test('more columns keep each page and its bottom row', () {
      HomeGridLayout.columns = 5;
      HomeGridLayout.rows = 3;
      final slots = HomeGridLayout.regrid(pages(), from);
      expectWhole(slots);
      expect(_ids(slots), [
        'widget:clock', null, 'app:a', 'app:b', 'app:c', //
        'app:d', null, null, null, null,
        'app:e', null, 'app:f', 'app:g', null,
        'app:h', 'app:i', 'app:j', 'app:k', 'app:l',
        null, null, null, null, null,
        null, 'app:m',
      ]);
    });

    test('fewer columns lose no item', () {
      HomeGridLayout.columns = 3;
      HomeGridLayout.rows = 2;
      final slots = HomeGridLayout.regrid(pages(), from);
      expectWhole(slots);
      expect(_ids(slots).sublist(3, 6), ['app:e', 'app:f', 'app:g']);
    });

    test('a shared bottom row stays the only one', () {
      HomeGridLayout.sharedBottomRow = true;
      HomeGridLayout.columns = 6;
      HomeGridLayout.rows = 3;
      final slots = HomeGridLayout.regrid(pages(), from);
      expectWhole(slots);
      expect(_ids(slots).sublist(12, 18), [
        'app:e', null, 'app:f', 'app:g', null, null, //
      ]);
    });

    test('another number of rows leaves the items in their cells', () {
      HomeGridLayout.rows = 4;
      final taller = HomeGridLayout.regrid(pages(), from);
      expectWhole(taller);
      expect(_ids(taller), [
        'widget:clock', null, 'app:a', 'app:b', //
        'app:c', null, null, 'app:d',
        null, null, null, null,
        'app:e', null, 'app:f', 'app:g',
        'app:h', 'app:i', 'app:j', 'app:k',
        'app:l', null, null, null,
        null, null, null, null,
        null, 'app:m',
      ]);
      HomeGridLayout.rows = 3;
      final back = HomeGridLayout.regrid(taller, (columns: 4, rows: 4));
      expect(_ids(back), _ids(pages()).take(22));

      // A row less: its items take the free cells of their page, then the
      // next page's.
      HomeGridLayout.rows = 2;
      final shorter = HomeGridLayout.regrid(pages(), from);
      expectWhole(shorter);
      expect(_ids(shorter).take(8), [
        'widget:clock', null, 'app:a', 'app:b', //
        'app:e', null, 'app:f', 'app:g',
      ]);
    });

    test('a chosen count holds as far as its cells stay wide enough', () {
      expect(HomeGridLayout.columnsForViewport(588), 4);
      expect(HomeGridLayout.columnsForViewport(588, chosen: 3), 3);
      expect(HomeGridLayout.columnsForViewport(588, chosen: 5), 5);
      expect(HomeGridLayout.columnsForViewport(588, chosen: 12), 7);
    });
  });

  group('resizing', () {
    test('a widget grows leftward by moving its anchor', () {
      final slots = [null, HomeGridItem.clock()];
      final next = HomeGridLayout.resizeSlot(slots, 1, 0, 3, 1, pageSize)!;
      expect(next[1], isNull);
      expect(next[0]!.colSpan, 3);
    });

    test('a widget cannot grow over another item or off its page', () {
      final slots = [_item('a'), HomeGridItem.clock()];
      expect(
        HomeGridLayout.canResizeSlot(slots, 1, 0, 3, 1, pageSize),
        isFalse,
      );
      expect(HomeGridLayout.canResizeSlot(slots, 1, 1, 3, 1, pageSize), isTrue);
      expect(
        HomeGridLayout.canResizeSlot(slots, 1, 1, 3, 4, pageSize),
        isFalse,
      );
    });
  });
}
