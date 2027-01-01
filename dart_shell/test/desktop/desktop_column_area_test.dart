import 'package:denial_desktop/src/desktop/desktop_workspace.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

DisplayLayout _layout(
  SystemBarSide side, {
  List<EdgeReservation> reserved = const [],
}) => DisplayLayout(
  epoch: 1,
  globalOrigin: Offset.zero,
  logicalSize: const Size(3840, 1080),
  pixelSize: const Size(3840, 1080),
  engineScale: 1,
  tickerMonitorId: 1,
  systemBarMonitorId: 1,
  systemBarMonitorIds: const [1],
  systemBarSide: side,
  systemBarThickness: 40,
  maximizePadding: 8,
  edgeReservations: reserved,
  outputs: const [
    DisplayOutput(
      monitorId: 1,
      name: 'A',
      logicalRect: Rect.fromLTWH(0, 0, 1920, 1080),
      pixelSize: Size(1920, 1080),
      scale: 1,
      refreshRate: 60,
      activeWorkspace: 1,
    ),
    DisplayOutput(
      monitorId: 2,
      name: 'B',
      logicalRect: Rect.fromLTWH(1920, 0, 1920, 1080),
      pixelSize: Size(1920, 1080),
      scale: 1,
      refreshRate: 60,
      activeWorkspace: 1,
    ),
  ],
);

DenialWindow _window(Axis? axis) => DenialWindow(
  objectId: 7,
  objectKind: 'xdg_toplevel',
  surfaceId: 7,
  windowId: 7,
  textureId: 1,
  title: '',
  appId: 'a',
  width: 10,
  height: 10,
  surfaceX: 0,
  surfaceY: 0,
  surfaceWidth: 10,
  surfaceHeight: 10,
  textureSourceX: 0,
  textureSourceY: 0,
  textureSourceWidth: 10,
  textureSourceHeight: 10,
  geometryX: 0,
  geometryY: 0,
  geometryWidth: 10,
  geometryHeight: 10,
  monitorId: 1,
  transform: 0,
  scale120: 120,
  scrollAxis: axis,
);

DesktopWindowPlacement _at(
  int monitor, {
  bool full = false,
  bool min = false,
}) => DesktopWindowPlacement(
  objectId: 7,
  frame: const Rect.fromLTWH(-500, 40, 900, 900),
  z: 1,
  monitorId: monitor,
  workspaceId: 1,
  fullscreen: full,
  minimized: min,
);

void main() {
  Rect? area(
    SystemBarSide side,
    Axis? axis, {
    int on = 1,
    bool full = false,
    bool min = false,
    bool moved = false,
    List<EdgeReservation> reserved = const [],
  }) => desktopColumnArea(
    layout: _layout(side, reserved: reserved),
    window: _window(axis),
    placement: _at(on, full: full, min: min),
    transformed: moved,
  );
  test('scrolled columns end at the bar, not at the output edge', () {
    const all = Rect.fromLTWH(0, 0, 1920, 1080);
    expect(
      area(SystemBarSide.left, Axis.horizontal),
      const Rect.fromLTRB(40, 0, 1920, 1080),
    );
    expect(
      area(SystemBarSide.right, Axis.horizontal),
      const Rect.fromLTRB(0, 0, 1880, 1080),
    );
    expect(area(SystemBarSide.top, Axis.horizontal), all);
    expect(
      area(SystemBarSide.top, Axis.vertical),
      const Rect.fromLTRB(0, 40, 1920, 1080),
    );
    expect(
      area(SystemBarSide.left, Axis.horizontal, on: 2),
      const Rect.fromLTWH(1920, 0, 1920, 1080),
    );
    expect(area(SystemBarSide.left, null), isNull);
    expect(area(SystemBarSide.left, Axis.horizontal, full: true), isNull);
    expect(area(SystemBarSide.left, Axis.horizontal, min: true), isNull);
    expect(area(SystemBarSide.left, Axis.horizontal, moved: true), isNull);
    // A plugin's own bar, as Flex Bar reserves it.
    expect(
      area(
        SystemBarSide.top,
        Axis.horizontal,
        reserved: const [
          EdgeReservation(
            side: SystemBarSide.left,
            thickness: 60,
            monitorIds: [1],
          ),
        ],
      ),
      const Rect.fromLTRB(60, 0, 1920, 1080),
    );
    expect(
      desktopOutputClip(
        activelyDragging: true,
        outputRect: all,
        columns: const Rect.fromLTRB(40, 0, 1920, 1080),
      ),
      isNull,
    );
    expect(desktopOutputClip(activelyDragging: false, outputRect: all), all);
  });
}
