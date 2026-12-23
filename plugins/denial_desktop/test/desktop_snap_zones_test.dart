import 'package:denial_desktop/src/desktop/desktop_snap_zone_geometry.dart';
import 'package:test/test.dart';

void main() {
  const singleMonitor = <DesktopSnapMonitorRect>[
    DesktopSnapMonitorRect(
      monitorId: 1,
      left: 0,
      top: 0,
      width: 1920,
      height: 1080,
    ),
  ];

  group('DesktopSnapZoneKind shares', () {
    test('match halves, maximize, and all four quarters', () {
      expect(
        (
          DesktopSnapZoneKind.leftHalf.shareX,
          DesktopSnapZoneKind.leftHalf.shareY,
          DesktopSnapZoneKind.leftHalf.shareWidth,
          DesktopSnapZoneKind.leftHalf.shareHeight,
          DesktopSnapZoneKind.leftHalf.isMaximize,
        ),
        (0.0, 0.0, 0.5, 1.0, false),
      );
      expect(
        (
          DesktopSnapZoneKind.rightHalf.shareX,
          DesktopSnapZoneKind.rightHalf.shareY,
          DesktopSnapZoneKind.rightHalf.shareWidth,
          DesktopSnapZoneKind.rightHalf.shareHeight,
          DesktopSnapZoneKind.rightHalf.isMaximize,
        ),
        (0.5, 0.0, 0.5, 1.0, false),
      );
      expect(
        (
          DesktopSnapZoneKind.maximize.shareX,
          DesktopSnapZoneKind.maximize.shareY,
          DesktopSnapZoneKind.maximize.shareWidth,
          DesktopSnapZoneKind.maximize.shareHeight,
          DesktopSnapZoneKind.maximize.isMaximize,
        ),
        (0.0, 0.0, 1.0, 1.0, true),
      );
      expect(
        (
          DesktopSnapZoneKind.topLeftQuarter.shareX,
          DesktopSnapZoneKind.topLeftQuarter.shareY,
          DesktopSnapZoneKind.topLeftQuarter.shareWidth,
          DesktopSnapZoneKind.topLeftQuarter.shareHeight,
        ),
        (0.0, 0.0, 0.5, 0.5),
      );
      expect(
        (
          DesktopSnapZoneKind.topRightQuarter.shareX,
          DesktopSnapZoneKind.topRightQuarter.shareY,
          DesktopSnapZoneKind.topRightQuarter.shareWidth,
          DesktopSnapZoneKind.topRightQuarter.shareHeight,
        ),
        (0.5, 0.0, 0.5, 0.5),
      );
      expect(
        (
          DesktopSnapZoneKind.bottomLeftQuarter.shareX,
          DesktopSnapZoneKind.bottomLeftQuarter.shareY,
          DesktopSnapZoneKind.bottomLeftQuarter.shareWidth,
          DesktopSnapZoneKind.bottomLeftQuarter.shareHeight,
        ),
        (0.0, 0.5, 0.5, 0.5),
      );
      expect(
        (
          DesktopSnapZoneKind.bottomRightQuarter.shareX,
          DesktopSnapZoneKind.bottomRightQuarter.shareY,
          DesktopSnapZoneKind.bottomRightQuarter.shareWidth,
          DesktopSnapZoneKind.bottomRightQuarter.shareHeight,
        ),
        (0.5, 0.5, 0.5, 0.5),
      );
    });
  });

  group('resolveDesktopSnapZone single monitor', () {
    test('resolves left, right, and top middle edges', () {
      expect(
        resolveDesktopSnapZone(
          pointerX: 8,
          pointerY: 540,
          monitors: singleMonitor,
        ),
        const DesktopSnapZoneSelection(
          monitorId: 1,
          zone: DesktopSnapZoneKind.leftHalf,
        ),
      );
      expect(
        resolveDesktopSnapZone(
          pointerX: 1912,
          pointerY: 540,
          monitors: singleMonitor,
        ),
        const DesktopSnapZoneSelection(
          monitorId: 1,
          zone: DesktopSnapZoneKind.rightHalf,
        ),
      );
      expect(
        resolveDesktopSnapZone(
          pointerX: 960,
          pointerY: 6,
          monitors: singleMonitor,
        ),
        const DesktopSnapZoneSelection(
          monitorId: 1,
          zone: DesktopSnapZoneKind.maximize,
        ),
      );
    });

    test('resolves all four corners along both L-shaped arms', () {
      // Top-left along left arm and top arm.
      expect(
        resolveDesktopSnapZone(
          pointerX: 10,
          pointerY: 110,
          monitors: singleMonitor,
        )?.zone,
        DesktopSnapZoneKind.topLeftQuarter,
      );
      expect(
        resolveDesktopSnapZone(
          pointerX: 110,
          pointerY: 10,
          monitors: singleMonitor,
        )?.zone,
        DesktopSnapZoneKind.topLeftQuarter,
      );

      // Top-right along right arm and top arm.
      expect(
        resolveDesktopSnapZone(
          pointerX: 1910,
          pointerY: 110,
          monitors: singleMonitor,
        )?.zone,
        DesktopSnapZoneKind.topRightQuarter,
      );
      expect(
        resolveDesktopSnapZone(
          pointerX: 1810,
          pointerY: 10,
          monitors: singleMonitor,
        )?.zone,
        DesktopSnapZoneKind.topRightQuarter,
      );

      // Bottom-left along left arm and bottom arm.
      expect(
        resolveDesktopSnapZone(
          pointerX: 10,
          pointerY: 970,
          monitors: singleMonitor,
        )?.zone,
        DesktopSnapZoneKind.bottomLeftQuarter,
      );
      expect(
        resolveDesktopSnapZone(
          pointerX: 110,
          pointerY: 1070,
          monitors: singleMonitor,
        )?.zone,
        DesktopSnapZoneKind.bottomLeftQuarter,
      );

      // Bottom-right along right arm and bottom arm.
      expect(
        resolveDesktopSnapZone(
          pointerX: 1910,
          pointerY: 970,
          monitors: singleMonitor,
        )?.zone,
        DesktopSnapZoneKind.bottomRightQuarter,
      );
      expect(
        resolveDesktopSnapZone(
          pointerX: 1810,
          pointerY: 1070,
          monitors: singleMonitor,
        )?.zone,
        DesktopSnapZoneKind.bottomRightQuarter,
      );
    });

    test(
      'returns null in the center and along the middle of the bottom edge',
      () {
        expect(
          resolveDesktopSnapZone(
            pointerX: 960,
            pointerY: 540,
            monitors: singleMonitor,
          ),
          isNull,
        );
        expect(
          resolveDesktopSnapZone(
            pointerX: 960,
            pointerY: 1078,
            monitors: singleMonitor,
          ),
          isNull,
        );
        expect(
          resolveDesktopSnapZone(
            pointerX: 200,
            pointerY: 1079,
            monitors: singleMonitor,
          ),
          isNull,
        );
      },
    );

    test('accepts inclusive far right and bottom coordinates', () {
      expect(
        resolveDesktopSnapZone(
          pointerX: 1920,
          pointerY: 540,
          monitors: singleMonitor,
        ),
        const DesktopSnapZoneSelection(
          monitorId: 1,
          zone: DesktopSnapZoneKind.rightHalf,
        ),
      );
      expect(
        resolveDesktopSnapZone(
          pointerX: 1920,
          pointerY: 1080,
          monitors: singleMonitor,
        ),
        const DesktopSnapZoneSelection(
          monitorId: 1,
          zone: DesktopSnapZoneKind.bottomRightQuarter,
        ),
      );
    });
  });

  group('resolveDesktopSnapZone per-monitor independence', () {
    const dualSideBySide = <DesktopSnapMonitorRect>[
      DesktopSnapMonitorRect(
        monitorId: 10,
        left: 0,
        top: 0,
        width: 1920,
        height: 1080,
      ),
      DesktopSnapMonitorRect(
        monitorId: 20,
        left: 1920,
        top: 0,
        width: 2560,
        height: 1440,
        shellScale: 1.5,
      ),
    ];

    test(
      'separates right edge of left monitor from left edge of right monitor',
      () {
        expect(
          resolveDesktopSnapZone(
            pointerX: 1915,
            pointerY: 540,
            monitors: dualSideBySide,
          ),
          const DesktopSnapZoneSelection(
            monitorId: 10,
            zone: DesktopSnapZoneKind.rightHalf,
          ),
        );
        expect(
          resolveDesktopSnapZone(
            pointerX: 1925,
            pointerY: 540,
            monitors: dualSideBySide,
          ),
          const DesktopSnapZoneSelection(
            monitorId: 20,
            zone: DesktopSnapZoneKind.leftHalf,
          ),
        );
      },
    );

    test('scales trigger thresholds with each monitor shellScale', () {
      // Monitor 20 has shellScale 1.5 -> enterEdge = 24 px.
      // 20 px from its left edge (x = 1940) triggers on monitor 20,
      // while 20 px from monitor 10's left edge (x = 20) does not.
      expect(
        resolveDesktopSnapZone(
          pointerX: 20,
          pointerY: 540,
          monitors: dualSideBySide,
        ),
        isNull,
      );
      expect(
        resolveDesktopSnapZone(
          pointerX: 1940,
          pointerY: 720,
          monitors: dualSideBySide,
        ),
        const DesktopSnapZoneSelection(
          monitorId: 20,
          zone: DesktopSnapZoneKind.leftHalf,
        ),
      );
    });

    test('handles stacked monitors and negative-origin coordinates', () {
      const stacked = <DesktopSnapMonitorRect>[
        DesktopSnapMonitorRect(
          monitorId: 3,
          left: -1920,
          top: -1080,
          width: 1920,
          height: 1080,
        ),
        DesktopSnapMonitorRect(
          monitorId: 4,
          left: -1920,
          top: 0,
          width: 1920,
          height: 1080,
        ),
      ];

      expect(
        resolveDesktopSnapZone(
          pointerX: -1860,
          pointerY: -4,
          monitors: stacked,
        ),
        const DesktopSnapZoneSelection(
          monitorId: 3,
          zone: DesktopSnapZoneKind.bottomLeftQuarter,
        ),
      );
      expect(
        resolveDesktopSnapZone(pointerX: -960, pointerY: -4, monitors: stacked),
        isNull,
      );
      expect(
        resolveDesktopSnapZone(pointerX: -960, pointerY: 4, monitors: stacked),
        const DesktopSnapZoneSelection(
          monitorId: 4,
          zone: DesktopSnapZoneKind.maximize,
        ),
      );
      expect(
        resolveDesktopSnapZone(pointerX: -1860, pointerY: 4, monitors: stacked),
        const DesktopSnapZoneSelection(
          monitorId: 4,
          zone: DesktopSnapZoneKind.topLeftQuarter,
        ),
      );
    });

    test('switches immediately across a monitor seam without sticking', () {
      const currentOnLeft = DesktopSnapZoneSelection(
        monitorId: 10,
        zone: DesktopSnapZoneKind.rightHalf,
      );
      expect(
        resolveDesktopSnapZone(
          pointerX: 1925,
          pointerY: 540,
          monitors: dualSideBySide,
          current: currentOnLeft,
        ),
        const DesktopSnapZoneSelection(
          monitorId: 20,
          zone: DesktopSnapZoneKind.leftHalf,
        ),
      );
    });
  });

  group('resolveDesktopSnapZone hysteresis and clamping', () {
    test('retains active zone within exit threshold and clears past it', () {
      const currentLeft = DesktopSnapZoneSelection(
        monitorId: 1,
        zone: DesktopSnapZoneKind.leftHalf,
      );
      // Outside enter threshold (16), inside exit threshold (28).
      expect(
        resolveDesktopSnapZone(
          pointerX: 24,
          pointerY: 540,
          monitors: singleMonitor,
          current: currentLeft,
        ),
        currentLeft,
      );
      // Without an active selection, 24 px does not enter.
      expect(
        resolveDesktopSnapZone(
          pointerX: 24,
          pointerY: 540,
          monitors: singleMonitor,
        ),
        isNull,
      );
      // Past exit threshold (28), selection clears.
      expect(
        resolveDesktopSnapZone(
          pointerX: 30,
          pointerY: 540,
          monitors: singleMonitor,
          current: currentLeft,
        ),
        isNull,
      );
    });

    test('transitions smoothly from an edge into its adjacent corner', () {
      const currentLeft = DesktopSnapZoneSelection(
        monitorId: 1,
        zone: DesktopSnapZoneKind.leftHalf,
      );
      expect(
        resolveDesktopSnapZone(
          pointerX: 22,
          pointerY: 80,
          monitors: singleMonitor,
          current: currentLeft,
        ),
        const DesktopSnapZoneSelection(
          monitorId: 1,
          zone: DesktopSnapZoneKind.topLeftQuarter,
        ),
      );
    });

    test('clamps corner extents on small portrait displays', () {
      const portrait = <DesktopSnapMonitorRect>[
        DesktopSnapMonitorRect(
          monitorId: 7,
          left: 0,
          top: 0,
          width: 360,
          height: 800,
        ),
      ];
      // 22% of 360 is 79.2 px, so x = 180 along top edge stays maximize.
      expect(
        resolveDesktopSnapZone(pointerX: 180, pointerY: 8, monitors: portrait),
        const DesktopSnapZoneSelection(
          monitorId: 7,
          zone: DesktopSnapZoneKind.maximize,
        ),
      );
      expect(
        resolveDesktopSnapZone(pointerX: 60, pointerY: 8, monitors: portrait),
        const DesktopSnapZoneSelection(
          monitorId: 7,
          zone: DesktopSnapZoneKind.topLeftQuarter,
        ),
      );
    });

    test('ignores invalid coordinates and empty monitors', () {
      expect(
        resolveDesktopSnapZone(
          pointerX: double.nan,
          pointerY: 10,
          monitors: singleMonitor,
        ),
        isNull,
      );
      expect(
        resolveDesktopSnapZone(
          pointerX: 10,
          pointerY: double.infinity,
          monitors: singleMonitor,
        ),
        isNull,
      );
      expect(
        resolveDesktopSnapZone(
          pointerX: 10,
          pointerY: 10,
          monitors: const <DesktopSnapMonitorRect>[],
        ),
        isNull,
      );
    });
  });
}
