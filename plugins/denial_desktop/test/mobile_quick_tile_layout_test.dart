import 'package:denial_desktop/src/state/mobile_quick_tile_layout.dart';
import 'package:test/test.dart';

void main() {
  const geometry = QuickTileGridGeometry(column: 62, gutter: 14, capsule: 62);

  group('Quick settings grid', () {
    test('a wide tile and two squares fit one shade row at each width', () {
      for (final width in [232.0, 290.0, 350.67, 554.0]) {
        final grid = QuickSettingsGridMetrics.forWidth(width, 1);
        final rowWidth = grid.wide + 2 * grid.gutter + 2 * grid.column;
        expect(rowWidth, closeTo(width, 0.001));
        expect(grid.capsule, closeTo(width < 290 ? 49.6 : 62, 0.001));
        expect(grid.gutter, closeTo(width < 290 ? 11.2 : 14, 0.001));
      }
    });

    test('landscape height grows independently of the column widths', () {
      final portrait = QuickSettingsGridMetrics.forWidth(350, 1);
      final landscape = QuickSettingsGridMetrics.forWidth(350, 1.5);
      expect(landscape.capsule, 93);
      expect(landscape.gutter, portrait.gutter);
      expect(landscape.wide, portrait.wide);
    });
  });

  group('MobileQuickTileLayout persistence', () {
    test('round-trips through JSON and deduplicates entries', () {
      const layout = MobileQuickTileLayout(
        visible: <String>[MobileQuickTileIds.wifi, MobileQuickTileIds.volume],
        hidden: <String>[MobileQuickTileIds.bluetooth, 'com.example.flash'],
      );
      final decoded = MobileQuickTileLayout.decode(layout.encode());
      expect(decoded, layout);

      final deduped = MobileQuickTileLayout.decode(
        '{"visible":["a","a","b",""],"hidden":["b","c","c",42]}',
      );
      expect(
        deduped,
        const MobileQuickTileLayout(
          visible: <String>['a', 'b'],
          hidden: <String>['c'],
        ),
      );
      expect(MobileQuickTileLayout.decode(null), isNull);
      expect(MobileQuickTileLayout.decode('not json'), isNull);
      expect(MobileQuickTileLayout.decode('{}'), isNull);
    });

    test('resolve uses default order when no saved layout exists', () {
      final available = <String>[
        MobileQuickTileIds.wifi,
        MobileQuickTileIds.bluetooth,
        'com.example.tile',
        MobileQuickTileIds.media,
      ];
      final resolved = MobileQuickTileLayout.resolve(
        saved: null,
        availableIds: available,
        defaultHiddenIds: MobileQuickTileIds.defaultHidden,
      );
      expect(resolved.visible, <String>[
        MobileQuickTileIds.wifi,
        MobileQuickTileIds.bluetooth,
        'com.example.tile',
      ]);
      expect(resolved.hidden, <String>[MobileQuickTileIds.media]);
    });

    test('resolve keeps newly added default-hidden tiles hidden for existing saved layouts until enabled', () {
      const saved = MobileQuickTileLayout(
        visible: <String>[MobileQuickTileIds.wifi],
        hidden: <String>[MobileQuickTileIds.bluetooth],
      );
      final resolved = MobileQuickTileLayout.resolve(
        saved: saved,
        availableIds: const <String>[
          MobileQuickTileIds.wifi,
          MobileQuickTileIds.bluetooth,
          MobileQuickTileIds.media,
          MobileQuickTileIds.airplaneMode,
        ],
        defaultHiddenIds: MobileQuickTileIds.defaultHidden,
      );
      expect(resolved.visible, <String>[
        MobileQuickTileIds.wifi,
        MobileQuickTileIds.airplaneMode,
      ]);
      expect(resolved.hidden, <String>[
        MobileQuickTileIds.bluetooth,
        MobileQuickTileIds.media,
      ]);

      const enabledSaved = MobileQuickTileLayout(
        visible: <String>[MobileQuickTileIds.media, MobileQuickTileIds.wifi],
        hidden: <String>[MobileQuickTileIds.bluetooth],
      );
      final resolvedEnabled = MobileQuickTileLayout.resolve(
        saved: enabledSaved,
        availableIds: const <String>[
          MobileQuickTileIds.wifi,
          MobileQuickTileIds.bluetooth,
          MobileQuickTileIds.media,
        ],
        defaultHiddenIds: MobileQuickTileIds.defaultHidden,
      );
      expect(resolvedEnabled.visible, <String>[
        MobileQuickTileIds.media,
        MobileQuickTileIds.wifi,
      ]);
      expect(resolvedEnabled.hidden, <String>[MobileQuickTileIds.bluetooth]);
    });

    test('some tiles start hidden, for new and saved layouts', () {
      const available = <String>[
        MobileQuickTileIds.brightness,
        MobileQuickTileIds.saturation,
        MobileQuickTileIds.stayAwake,
      ];
      for (final saved in <MobileQuickTileLayout?>[
        null,
        const MobileQuickTileLayout(
          visible: <String>[MobileQuickTileIds.brightness],
          hidden: <String>[],
        ),
      ]) {
        final resolved = MobileQuickTileLayout.resolve(
          saved: saved,
          availableIds: available,
          defaultHiddenIds: MobileQuickTileIds.defaultHidden,
        );
        expect(resolved.visible, <String>[MobileQuickTileIds.brightness]);
        expect(resolved.hidden, <String>[
          MobileQuickTileIds.saturation,
          MobileQuickTileIds.stayAwake,
        ]);
      }
    });

    test('resolve appends newly installed plugin tiles to visible and skips removed plugins', () {
      const saved = MobileQuickTileLayout(
        visible: <String>[
          MobileQuickTileIds.brightness,
          'com.example.removed',
          MobileQuickTileIds.wifi,
        ],
        hidden: <String>[
          MobileQuickTileIds.bluetooth,
          'com.example.removed_hidden',
        ],
      );
      final resolved = MobileQuickTileLayout.resolve(
        saved: saved,
        availableIds: const <String>[
          MobileQuickTileIds.wifi,
          MobileQuickTileIds.bluetooth,
          MobileQuickTileIds.brightness,
          'com.example.installed',
        ],
      );
      expect(resolved.visible, <String>[
        MobileQuickTileIds.brightness,
        MobileQuickTileIds.wifi,
        'com.example.installed',
      ]);
      expect(resolved.hidden, <String>[MobileQuickTileIds.bluetooth]);
    });

    test('resolve preserves an intentionally empty visible list', () {
      const saved = MobileQuickTileLayout(
        visible: <String>[],
        hidden: <String>[MobileQuickTileIds.wifi, MobileQuickTileIds.bluetooth],
      );
      final resolved = MobileQuickTileLayout.resolve(
        saved: saved,
        availableIds: const <String>[
          MobileQuickTileIds.wifi,
          MobileQuickTileIds.bluetooth,
        ],
      );
      expect(resolved.visible, isEmpty);
      expect(resolved.hidden, <String>[
        MobileQuickTileIds.wifi,
        MobileQuickTileIds.bluetooth,
      ]);
    });

    test('mergeForSave prunes removed plugins while retaining temporarily inactive registered tiles', () {
      const saved = MobileQuickTileLayout(
        visible: <String>[
          MobileQuickTileIds.wifi,
          'com.example.removed',
          MobileQuickTileIds.desktopMode,
        ],
        hidden: <String>[
          'com.example.temp_inactive',
          'com.example.removed_hidden',
        ],
      );
      final merged = MobileQuickTileLayout.mergeForSave(
        saved: saved,
        draftVisible: const <String>[MobileQuickTileIds.wifi],
        draftHidden: const <String>[MobileQuickTileIds.bluetooth],
        registeredIds: const <String>{
          ...MobileQuickTileIds.all,
          'com.example.temp_inactive',
        },
      );
      expect(merged.visible, <String>[
        MobileQuickTileIds.wifi,
        MobileQuickTileIds.desktopMode,
      ]);
      expect(merged.hidden, <String>[
        MobileQuickTileIds.bluetooth,
        'com.example.temp_inactive',
      ]);
    });
  });

  group('packQuickTileGrid', () {
    test('reproduces the default 4-column quick settings layout', () {
      const entries = <QuickTileGridEntry>[
        QuickTileGridEntry(
          id: MobileQuickTileIds.wifi,
          span: QuickTileSpan.wide,
        ),
        QuickTileGridEntry(
          id: MobileQuickTileIds.bluetooth,
          span: QuickTileSpan.wide,
        ),
        QuickTileGridEntry(
          id: MobileQuickTileIds.brightness,
          span: QuickTileSpan.tall,
        ),
        QuickTileGridEntry(
          id: MobileQuickTileIds.volume,
          span: QuickTileSpan.tall,
        ),
        QuickTileGridEntry(
          id: MobileQuickTileIds.mobileData,
          span: QuickTileSpan.wide,
        ),
        QuickTileGridEntry(
          id: MobileQuickTileIds.powerProfile,
          span: QuickTileSpan.square,
        ),
        QuickTileGridEntry(
          id: MobileQuickTileIds.dnd,
          span: QuickTileSpan.square,
        ),
        QuickTileGridEntry(
          id: MobileQuickTileIds.autoRotate,
          span: QuickTileSpan.square,
        ),
      ];
      final packed = packQuickTileGrid(entries, geometry);
      final byId = {for (final tile in packed.tiles) tile.id: tile};

      expect(
        (
          byId[MobileQuickTileIds.wifi]!.row,
          byId[MobileQuickTileIds.wifi]!.column,
        ),
        (0, 0),
      );
      expect(
        (
          byId[MobileQuickTileIds.bluetooth]!.row,
          byId[MobileQuickTileIds.bluetooth]!.column,
        ),
        (0, 2),
      );
      expect(
        (
          byId[MobileQuickTileIds.brightness]!.row,
          byId[MobileQuickTileIds.brightness]!.column,
        ),
        (1, 0),
      );
      expect(
        (
          byId[MobileQuickTileIds.volume]!.row,
          byId[MobileQuickTileIds.volume]!.column,
        ),
        (1, 1),
      );
      expect(
        (
          byId[MobileQuickTileIds.mobileData]!.row,
          byId[MobileQuickTileIds.mobileData]!.column,
        ),
        (1, 2),
      );
      expect(
        (
          byId[MobileQuickTileIds.powerProfile]!.row,
          byId[MobileQuickTileIds.powerProfile]!.column,
        ),
        (2, 2),
      );
      expect(
        (
          byId[MobileQuickTileIds.dnd]!.row,
          byId[MobileQuickTileIds.dnd]!.column,
        ),
        (2, 3),
      );
      expect(
        (
          byId[MobileQuickTileIds.autoRotate]!.row,
          byId[MobileQuickTileIds.autoRotate]!.column,
        ),
        (3, 0),
      );

      // Brightness bottom aligns with row 2's capsules (76 + 138 == 152 + 62).
      expect(byId[MobileQuickTileIds.brightness]!.box.bottom, 214);
      // An icon-only tile ends at the slider's edge, with one gutter below.
      final square = byId[MobileQuickTileIds.dnd]!.box;
      expect(square.height, geometry.capsule);
      expect(square.bottom, byId[MobileQuickTileIds.brightness]!.box.bottom);
      expect(
        byId[MobileQuickTileIds.autoRotate]!.box.top,
        square.bottom + geometry.gutter,
      );
      expect(packed.totalHeight, 290);
    });

    test('handles moved sliders and wide tiles without overlap', () {
      const entries = <QuickTileGridEntry>[
        QuickTileGridEntry(
          id: MobileQuickTileIds.brightness,
          span: QuickTileSpan.tall,
        ),
        QuickTileGridEntry(
          id: MobileQuickTileIds.wifi,
          span: QuickTileSpan.wide,
        ),
        QuickTileGridEntry(
          id: MobileQuickTileIds.dnd,
          span: QuickTileSpan.square,
        ),
        QuickTileGridEntry(
          id: MobileQuickTileIds.bluetooth,
          span: QuickTileSpan.wide,
        ),
      ];
      final packed = packQuickTileGrid(entries, geometry);
      final byId = {for (final tile in packed.tiles) tile.id: tile};

      expect(
        (
          byId[MobileQuickTileIds.brightness]!.row,
          byId[MobileQuickTileIds.brightness]!.column,
        ),
        (0, 0),
      );
      expect(
        (
          byId[MobileQuickTileIds.wifi]!.row,
          byId[MobileQuickTileIds.wifi]!.column,
        ),
        (0, 1),
      );
      expect(
        (
          byId[MobileQuickTileIds.dnd]!.row,
          byId[MobileQuickTileIds.dnd]!.column,
        ),
        (0, 3),
      );
      expect(
        (
          byId[MobileQuickTileIds.bluetooth]!.row,
          byId[MobileQuickTileIds.bluetooth]!.column,
        ),
        (1, 1),
      );
      // Tall slider aligns flush with bottom of row 1's capsule even with a square on row 0.
      expect(
        byId[MobileQuickTileIds.brightness]!.box.bottom,
        byId[MobileQuickTileIds.bluetooth]!.box.bottom,
      );
    });

    test('packs a 2x2 square media tile beside sliders and wide tiles', () {
      const entries = <QuickTileGridEntry>[
        QuickTileGridEntry(
          id: MobileQuickTileIds.media,
          span: QuickTileSpan.large,
        ),
        QuickTileGridEntry(
          id: MobileQuickTileIds.brightness,
          span: QuickTileSpan.tall,
        ),
        QuickTileGridEntry(
          id: MobileQuickTileIds.volume,
          span: QuickTileSpan.tall,
        ),
        QuickTileGridEntry(
          id: MobileQuickTileIds.airplaneMode,
          span: QuickTileSpan.square,
        ),
      ];
      final packed = packQuickTileGrid(entries, geometry);
      final byId = {for (final tile in packed.tiles) tile.id: tile};

      expect(
        (
          byId[MobileQuickTileIds.media]!.row,
          byId[MobileQuickTileIds.media]!.column,
        ),
        (0, 0),
      );
      expect(byId[MobileQuickTileIds.media]!.box.width, 138);
      expect(byId[MobileQuickTileIds.media]!.box.height, 138);
      expect(
        (
          byId[MobileQuickTileIds.brightness]!.row,
          byId[MobileQuickTileIds.brightness]!.column,
        ),
        (0, 2),
      );
      expect(
        (
          byId[MobileQuickTileIds.volume]!.row,
          byId[MobileQuickTileIds.volume]!.column,
        ),
        (0, 3),
      );
      expect(
        (
          byId[MobileQuickTileIds.airplaneMode]!.row,
          byId[MobileQuickTileIds.airplaneMode]!.column,
        ),
        (2, 0),
      );
    });
  });

  group('findQuickTileDropTarget', () {
    test(
      'moves a visible tile across the divider into an empty hidden section',
      () {
        const visible = <QuickTileGridEntry>[
          QuickTileGridEntry(
            id: MobileQuickTileIds.wifi,
            span: QuickTileSpan.wide,
          ),
          QuickTileGridEntry(
            id: MobileQuickTileIds.bluetooth,
            span: QuickTileSpan.wide,
          ),
        ];
        const hidden = <QuickTileGridEntry>[];
        final target = findQuickTileDropTarget(
          dragId: MobileQuickTileIds.wifi,
          dragSpan: QuickTileSpan.wide,
          centerX: 70,
          centerY: 140,
          visibleEntries: visible,
          hiddenEntries: hidden,
          geometry: geometry,
          dividerHeight: 36,
        );
        expect(target, const QuickTileDropTarget(visible: false, index: 0));
      },
    );

    test('moves a hidden tile back above the divider into an empty visible section', () {
      const visible = <QuickTileGridEntry>[];
      const hidden = <QuickTileGridEntry>[
        QuickTileGridEntry(
          id: MobileQuickTileIds.wifi,
          span: QuickTileSpan.wide,
        ),
      ];
      final target = findQuickTileDropTarget(
        dragId: MobileQuickTileIds.wifi,
        dragSpan: QuickTileSpan.wide,
        centerX: 70,
        centerY: 30,
        visibleEntries: visible,
        hiddenEntries: hidden,
        geometry: geometry,
        dividerHeight: 36,
      );
      expect(target, const QuickTileDropTarget(visible: true, index: 0));
    });

    test('reorders tiles within the visible grid', () {
      const visible = <QuickTileGridEntry>[
        QuickTileGridEntry(
          id: MobileQuickTileIds.wifi,
          span: QuickTileSpan.wide,
        ),
        QuickTileGridEntry(
          id: MobileQuickTileIds.bluetooth,
          span: QuickTileSpan.wide,
        ),
      ];
      // Drag Wi-Fi to the right half (where Bluetooth sits).
      final target = findQuickTileDropTarget(
        dragId: MobileQuickTileIds.wifi,
        dragSpan: QuickTileSpan.wide,
        centerX: 220,
        centerY: 31,
        visibleEntries: visible,
        hiddenEntries: const <QuickTileGridEntry>[],
        geometry: geometry,
        dividerHeight: 36,
      );
      expect(target, const QuickTileDropTarget(visible: true, index: 1));
    });
  });
}
