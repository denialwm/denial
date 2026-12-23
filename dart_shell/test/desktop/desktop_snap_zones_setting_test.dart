import 'package:denial_desktop/src/desktop/desktop_snap_zones.dart';
import 'package:denial_desktop/src/desktop/desktop_workspace.dart';
import 'package:denial_desktop/src/state/phone_desk.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';

const _frame = Rect.fromLTWH(300, 200, 200, 100);

const _window = DenialWindow(
  objectId: 7,
  objectKind: 'toplevel',
  surfaceId: 7,
  windowId: 7,
  textureId: 7,
  title: 'window',
  appId: 'window',
  width: 200,
  height: 100,
  surfaceX: 0,
  surfaceY: 0,
  surfaceWidth: 200,
  surfaceHeight: 100,
  textureSourceX: 0,
  textureSourceY: 0,
  textureSourceWidth: 200,
  textureSourceHeight: 100,
  geometryX: 300,
  geometryY: 200,
  geometryWidth: 200,
  geometryHeight: 100,
  monitorId: 1,
  transform: 0,
  scale120: 120,
);

class _Settings extends ShellSettingsController {
  _Settings(this.snapZones);

  final bool snapZones;

  @override
  ShellSettings build() =>
      ShellSettings(layout: ShellLayoutSettings(snapZones: snapZones));
}

class _Workspace extends DesktopWorkspaceController {
  @override
  DesktopWorkspaceState build() => DesktopWorkspaceState(
    placements: {
      7: const DesktopWindowPlacement(
        objectId: 7,
        frame: _frame,
        z: 1,
        monitorId: 1,
      ),
    },
    nextZ: 2,
    viewSize: const Size(1920, 1080),
  );
}

void main() {
  DesktopSnapZoneKind? zoneOfDragToLeftEdge({required bool snapZones}) {
    final container = ProviderContainer(
      overrides: [
        shellSettingsProvider.overrideWith(() => _Settings(snapZones)),
        desktopWorkspaceProvider.overrideWith(_Workspace.new),
        deskDisplayLayoutProvider.overrideWithValue(null),
      ],
    );
    addTearDown(container.dispose);
    final snap = container.read(desktopSnapPreviewProvider.notifier)
      ..beginMove(_window, initialContentRect: _frame)
      ..updateCursorPosition(const Offset(1, 540));
    return snap
        .endMove(7, finalContentRect: _frame.shift(const Offset(-300, 340)))
        ?.target
        .zone;
  }

  test('a window let go at an edge snaps while snap zones are on', () {
    expect(zoneOfDragToLeftEdge(snapZones: true), DesktopSnapZoneKind.leftHalf);
  });

  test('it stays where it is let go when snap zones are off', () {
    expect(zoneOfDragToLeftEdge(snapZones: false), isNull);
  });

  test('snap zones are on unless the document turns them off', () {
    bool read(Map<String, Object?> layout) =>
        ShellSettings.fromJson({'layout': layout}).layout.snapZones;
    expect(const ShellSettings().layout.snapZones, isTrue);
    expect(read({}), isTrue);
    expect(read({'snapZones': 'no'}), isTrue);
    expect(read({'snapZones': false}), isFalse);
    const on = ShellSettings();
    final off = on.copyWith(layout: on.layout.copyWith(snapZones: false));
    expect(off.differenceFrom(on), {
      'layout': {'snapZones': false},
    });
  });
}
