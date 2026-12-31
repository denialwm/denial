import 'dart:convert';
import 'dart:io';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';

/// Home as the shell starts it, over the saved layout in [home].
Future<ProviderContainer> _start(Directory home) async {
  final container = ProviderContainer(
    overrides: [runtimePathsProvider.overrideWithValue(_paths(home))],
  );
  addTearDown(container.dispose);
  container.listen(homeGridControllerProvider, (_, _) {});
  await container.read(homeGridControllerProvider.future);
  return container;
}

RuntimePaths _paths(Directory home) => RuntimePaths(
  environment: {
    'HOME': home.path,
    'XDG_DATA_HOME': '${home.path}/data',
    'XDG_DATA_DIRS': '${home.path}/data',
  },
);

/// Shows home in [columns] by [rows], as its pager does.
List<String?> _show(
  ProviderContainer container,
  int columns, {
  int rows = 4,
  HomeOrientation orientation = HomeOrientation.portrait,
}) {
  HomeGridLayout.columns = columns;
  HomeGridLayout.rows = rows;
  container
      .read(homeGridControllerProvider.notifier)
      .arrange(orientation, columns * rows);
  return [
    for (final item in container.read(homeGridControllerProvider).value!.slots)
      item?.id.replaceFirst('.desktop', ''),
  ];
}

void main() {
  late Directory home;

  setUp(() async {
    HomeGridLayout.columns = 4;
    HomeGridLayout.rows = 0;
    HomeGridLayout.sharedBottomRow = false;
    home = await Directory.systemTemp.createTemp('home-grid');
    addTearDown(() => home.delete(recursive: true));
    final applications = Directory('${home.path}/data/applications');
    await applications.create(recursive: true);
    for (final id in ['a', 'b', 'c', 'd', 'e', 'f']) {
      await File('${applications.path}/$id.desktop').writeAsString(
        '[Desktop Entry]\nType=Application\nName=$id\nExec=$id\n',
      );
    }
    await (await _paths(home).layoutFile()).writeAsString(
      '{"portrait": ['
      '"app:a.desktop", null, null, "app:b.desktop",'
      ' null, {"id": "widget:clock", "colSpan": 3, "rowSpan": 1}, null, null,'
      ' "app:c.desktop", null, null, null,'
      ' "app:d.desktop", "app:e.desktop", null, "app:f.desktop"],'
      ' "grids": {"portrait": {"columns": 4, "rows": 4}}}',
    );
  });

  test('going back to a choice of columns finds its layout as left', () async {
    final container = await _start(home);
    final four = _show(container, 4);
    expect(four.take(6), ['app:a', null, null, 'app:b', null, 'widget:clock']);

    final five = _show(container, 5);
    expect(five.take(3), ['app:a', 'app:b', 'widget:clock']);
    expect(five.sublist(15), ['app:d', 'app:e', null, 'app:f']);

    final three = _show(container, 3);
    expect(three.whereType<String>().toSet(), four.whereType<String>().toSet());

    expect(_show(container, 4), four);
    expect(_show(container, 5), five);
  });

  test(
    'a height for another number of rows moves the bottom row alone',
    () async {
      final container = await _start(home);
      final four = _show(container, 4);
      final five = _show(container, 4, rows: 5);
      expect(five.take(12), four.take(12));
      expect(five.sublist(12), [
        null, null, null, null, //
        'app:d', 'app:e', null, 'app:f',
      ]);
      expect(_show(container, 4), four);
    },
  );

  test('a layout saved for other columns moves when home starts', () async {
    // The pager may lay out before the applications load.
    HomeGridLayout.columns = 5;
    HomeGridLayout.rows = 4;
    final container = await _start(home);
    expect(_show(container, 5).sublist(15), ['app:d', 'app:e', null, 'app:f']);

    // The save runs on its own.
    final repository = HomeLayoutRepository(paths: _paths(home));
    var saved = await repository.readSavedLayouts();
    for (
      var tries = 0;
      saved.grids[HomeOrientation.portrait]?.columns != 5 && tries < 50;
      tries += 1
    ) {
      await Future<void>.delayed(const Duration(milliseconds: 10));
      saved = await repository.readSavedLayouts();
    }
    expect(saved.grids[HomeOrientation.portrait], (columns: 5, rows: 4));
  });

  test('a widget removed in other columns stays removed', () async {
    final container = await _start(home);
    _show(container, 4);
    final controller = container.read(homeGridControllerProvider.notifier);
    controller.addWidget(
      HomeGridItem.widget(instanceId: 'w', providerId: 'p', kind: 'k'),
      pageSize: 16,
    );
    expect(_show(container, 4), contains('extwidget:w'));
    expect(_show(container, 5), contains('extwidget:w'));
    expect(controller.removeWidget('w'), isTrue);
    expect(_show(container, 4), isNot(contains('extwidget:w')));
  });

  test('undo puts an app taken off home back while home is as left', () async {
    final container = await _start(home);
    final before = _show(container, 4);
    final controller = container.read(homeGridControllerProvider.notifier);
    HomeGridState grid() => container.read(homeGridControllerProvider).value!;
    controller.setDrawer(true);

    final removal = controller.removeFromHome('app:b.desktop')!;
    expect(_show(container, 4), isNot(contains('app:b')));
    // Turning the page leaves home as it is.
    controller.setPage(1);
    expect(controller.undoRemoveFromHome(removal), isTrue);
    expect(_show(container, 4), before);
    expect(grid().offHome, isEmpty);
    expect(controller.undoRemoveFromHome(removal), isFalse);

    final again = controller.removeFromHome('app:b.desktop')!;
    controller.moveSlot(0, 1, 16);
    final moved = _show(container, 4);
    expect(controller.undoRemoveFromHome(again), isFalse);
    expect(_show(container, 4), moved);
    expect(grid().offHome.single.id, 'app:b.desktop');
  });

  group('clocks', () {
    HomeGridItem clock(HomeClockFace face, String part) => HomeGridItem.clock(
      id: '${HomeGridItem.clockIdPrefix}${face.name}:$part',
      face: face,
      colSpan: face.maxColSpan,
      rowSpan: face.maxRowSpan,
    );

    List<HomeGridItem> clocks(ProviderContainer container) => [
      ...HomeGridLayout.clocksIn(
        container.read(homeGridControllerProvider).value!.slots,
      ),
    ];

    /// The layout a restart finds, saved once the saves of the changes before
    /// it are through.
    Future<Map<String, dynamic>> save(ProviderContainer container) async {
      final file = await _paths(home).layoutFile();
      await Future<void>.delayed(const Duration(milliseconds: 100));
      container.read(homeGridControllerProvider.notifier).setDrawer(true);
      for (var tries = 0; tries < 100; tries += 1) {
        await Future<void>.delayed(const Duration(milliseconds: 10));
        try {
          final layout = jsonDecode(await file.readAsString()) as Map;
          if (layout['drawer'] == true) return layout.cast();
        } on FormatException {
          // Not whole yet.
        }
      }
      fail('the layout was not saved');
    }

    test('a home saved with the one clock loads and saves unchanged', () async {
      final file = await _paths(home).layoutFile();
      final before = jsonDecode(await file.readAsString()) as Map;
      final container = await _start(home);
      _show(container, 4);
      final standing = clocks(container).single;
      expect(standing.id, HomeGridItem.clockId);
      expect(standing.clockFace, HomeClockFace.classic);
      expect((standing.colSpan, standing.rowSpan), (3, 1));

      expect((await save(container))['portrait'], before['portrait']);
    });

    test('added clocks keep face, size and place over a restart', () async {
      var container = await _start(home);
      _show(container, 4, rows: 6);
      final controller = container.read(homeGridControllerProvider.notifier);
      for (final face in HomeClockFace.values) {
        controller.addWidget(clock(face, 'x'), pageSize: 24);
      }
      final before = _show(container, 4, rows: 6);
      final sizes = [
        for (final item in clocks(container))
          (item.id, item.clockFace, item.colSpan, item.rowSpan),
      ];
      expect(sizes, hasLength(HomeClockFace.values.length + 1));
      await save(container);

      container = await _start(home);
      expect(_show(container, 4, rows: 6), before);
      expect([
        for (final item in clocks(container))
          (item.id, item.clockFace, item.colSpan, item.rowSpan),
      ], sizes);
    });

    test('a face this shell lacks leaves the rest of home alone', () async {
      final file = await _paths(home).layoutFile();
      await file.writeAsString(
        (await file.readAsString()).replaceFirst(
          '"app:a.desktop", null',
          '{"id": "clock:sundial:x", "colSpan": 1, "rowSpan": 1}, null',
        ),
      );
      final container = await _start(home);
      final shown = _show(container, 4);
      expect(clocks(container).single.id, HomeGridItem.clockId);
      expect(shown.sublist(1, 6), [null, null, 'app:b', null, 'widget:clock']);
      expect(shown, containsAll(['app:a', 'app:c', 'app:d', 'app:e']));
    });

    test(
      'a clock comes and goes in every orientation, the last stays',
      () async {
        final container = await _start(home);
        _show(container, 4);
        _show(container, 7, orientation: HomeOrientation.landscape);
        final controller = container.read(homeGridControllerProvider.notifier);
        expect(controller.removeClock(clocks(container).single), isFalse);

        controller.addWidget(clock(HomeClockFace.dial, 'x'), pageSize: 28);
        expect(_show(container, 4), contains('clock:dial:x'));
        expect(
          controller.removeClock(
            clocks(container).firstWhere((it) => it.id == HomeGridItem.clockId),
          ),
          isTrue,
        );
        for (final orientation in HomeOrientation.values) {
          final columns = orientation == HomeOrientation.portrait ? 4 : 7;
          _show(container, columns, orientation: orientation);
          expect(clocks(container).single.id, 'clock:dial:x');
        }
        // Nor does a layout left for other columns bring it back.
        _show(container, 5, orientation: HomeOrientation.landscape);
        _show(container, 7, orientation: HomeOrientation.landscape);
        expect(clocks(container).single.id, 'clock:dial:x');
        expect(controller.removeClock(clocks(container).single), isFalse);

        await save(container);
        final restarted = await _start(home);
        _show(restarted, 4);
        expect(clocks(restarted).single.id, 'clock:dial:x');
      },
    );
  });
}
