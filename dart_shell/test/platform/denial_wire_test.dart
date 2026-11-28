import 'dart:io';
import 'dart:typed_data';

import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:denial_flutter_sdk/input.dart';
import 'package:denial_flutter_sdk/models.dart' as model;
import 'package:denial_flutter_sdk/models.dart'
    show
        DenialWindow,
        DenialWindowContentKind,
        DenialWindowOpacityClass,
        DenialWindowPlacementPhase,
        DenialWindowPlacementChange,
        DenialInputDeviceCapabilities;
import 'package:denial_flutter_sdk/wire.dart' hide InputWindowRegion;

void main() {
  test('notification text survives validation without losing UTF-8 fields', () {
    final values = List.generate(10, (index) => 'Field $index: café 日本語');
    final bytes = DesktopNotificationEventObjectBuilder(
      kind: DesktopNotificationEventKind.Added,
      notificationId: 42,
      notification: DesktopNotificationObjectBuilder(
        id: 42,
        sender: values[0],
        appName: values[1],
        appIcon: values[2],
        summary: values[3],
        body: values[4],
        category: values[5],
        desktopEntry: values[6],
        imagePath: values[7],
        soundName: values[8],
        soundFile: values[9],
      ),
    ).toBytes();
    final notification = DenialWireCodec()
        .decodeNotificationEvent(DesktopNotificationEvent(bytes))!
        .notification!;
    expect([
      notification.sender,
      notification.appName,
      notification.appIcon,
      notification.summary,
      notification.body,
      notification.category,
      notification.desktopEntry,
      notification.imagePath,
      notification.soundName,
      notification.soundFile,
    ], values);
  });

  test(
    'materialized window and surface geometry retains finite validation',
    () {
      for (final invalidWindow in [false, true]) {
        final bytes = WindowSnapshotObjectBuilder(
          windows: [
            WindowObjectBuilder(
              objectId: 1,
              windowId: 2,
              surfaceId: 3,
              width: 100,
              height: 100,
              contentWidth: 100,
              contentHeight: 100,
              geometryX: invalidWindow ? double.nan : 0,
              surfaces: [
                SurfaceLayerObjectBuilder(
                  surfaceId: 3,
                  surfaceX: invalidWindow ? 0 : double.infinity,
                  surfaceWidth: 100,
                  surfaceHeight: 100,
                ),
              ],
            ),
          ],
        ).toBytes();
        final codec = DenialWireCodec();
        expect(codec.decodeWindows(WindowSnapshot(bytes)), isNull);
        expect(codec.rejectedStructuredMessages, 1);
      }
    },
  );

  test('mouse speed request is bounded and independently encoded', () {
    final codec = DenialWireCodec();
    const capabilities = DenialInputDeviceCapabilities(
      revision: 7,
      hasMouse: true,
      mouseSpeed: 0.35,
      mouseAccelerationEnabled: false,
      mouseNaturalScrollEnabled: true,
      hasTouchpad: true,
      tapToClickEnabled: true,
      naturalScrollEnabled: false,
      scrollSpeedFactor: 1,
      scrollingLayoutSwipeSpeedFactor: 1,
    );

    final bytes = codec.encodeMouseConfiguration(
      requestId: 19,
      capabilities: capabilities,
    );

    expect(bytes, isNotNull);
    final envelope = Envelope(bytes!);
    final request = envelope.payload as SettingsRequest;
    expect(envelope.requestId, 19);
    expect(request.kind, SettingsRequestKind.ConfigureMouse);
    expect(request.expectedRevision, 7);
    expect(request.mouse!.speed, closeTo(0.35, 0.0001));
    expect(request.mouse!.accelerationEnabled, isFalse);
    expect(request.mouse!.naturalScrollEnabled, isTrue);
    expect(request.touchpad, isNull);
    expect(
      codec.encodeMouseConfiguration(
        requestId: 20,
        capabilities: capabilities.copyWith(mouseSpeed: 1.001),
      ),
      isNull,
    );
    expect(
      codec.encodeMouseConfiguration(
        requestId: 21,
        capabilities: capabilities.copyWith(mouseSpeed: double.nan),
      ),
      isNull,
    );
  });

  test('touchpad request carries and bounds scrolling layout swipe speed', () {
    final codec = DenialWireCodec();
    const capabilities = DenialInputDeviceCapabilities(
      revision: 7,
      hasMouse: true,
      mouseSpeed: 0.35,
      mouseAccelerationEnabled: false,
      mouseNaturalScrollEnabled: false,
      hasTouchpad: true,
      tapToClickEnabled: true,
      naturalScrollEnabled: false,
      scrollSpeedFactor: 1.5,
      scrollingLayoutSwipeSpeedFactor: 2.25,
    );

    final bytes = codec.encodeTouchpadConfiguration(
      requestId: 22,
      capabilities: capabilities,
    );

    expect(bytes, isNotNull);
    final envelope = Envelope(bytes!);
    final request = envelope.payload as SettingsRequest;
    expect(envelope.requestId, 22);
    expect(request.kind, SettingsRequestKind.ConfigureTouchpad);
    expect(request.expectedRevision, 7);
    expect(request.touchpad!.scrollSpeedFactor, closeTo(1.5, 0.0001));
    expect(
      request.touchpad!.scrollingLayoutSwipeSpeedFactor,
      closeTo(2.25, 0.0001),
    );
    expect(request.mouse, isNull);
    expect(
      codec.encodeTouchpadConfiguration(
        requestId: 23,
        capabilities: capabilities.copyWith(
          scrollingLayoutSwipeSpeedFactor: 4.001,
        ),
      ),
      isNull,
    );
    expect(
      codec.encodeTouchpadConfiguration(
        requestId: 24,
        capabilities: capabilities.copyWith(
          scrollingLayoutSwipeSpeedFactor: double.nan,
        ),
      ),
      isNull,
    );
  });

  test(
    'input capability response carries mouse and touchpad settings apart',
    () {
      final bytes = EnvelopeObjectBuilder(
        protocolVersion: 1,
        sequence: 1,
        requestId: 23,
        payloadType: PayloadTypeId.SettingsResponse,
        payload: SettingsResponseObjectBuilder(
          kind: SettingsResponseKind.InputDevices,
          success: true,
          revision: 9,
          inputDevices: InputDeviceCapabilitiesObjectBuilder(
            hasMouse: true,
            mouse: MouseConfigurationObjectBuilder(
              speed: -0.4,
              accelerationEnabled: false,
              naturalScrollEnabled: true,
            ),
            hasTouchpad: true,
            touchpad: TouchpadConfigurationObjectBuilder(
              tapToClickEnabled: false,
              naturalScrollEnabled: false,
              scrollSpeedFactor: 2.25,
              scrollingLayoutSwipeSpeedFactor: 1.75,
            ),
          ),
        ),
      ).toBytes('DENW');
      final codec = DenialWireCodec();
      final envelope = codec.decodeStructured(ByteData.sublistView(bytes));

      expect(envelope, isNotNull);
      final capabilities = codec.decodeInputDeviceCapabilities(
        envelope!.payload as SettingsResponse,
      );
      expect(capabilities, isNotNull);
      expect(capabilities!.revision, 9);
      expect(capabilities.hasMouse, isTrue);
      expect(capabilities.mouseSpeed, closeTo(-0.4, 0.0001));
      expect(capabilities.mouseAccelerationEnabled, isFalse);
      expect(capabilities.mouseNaturalScrollEnabled, isTrue);
      expect(capabilities.hasTouchpad, isTrue);
      expect(capabilities.tapToClickEnabled, isFalse);
      expect(capabilities.naturalScrollEnabled, isFalse);
      expect(capabilities.scrollSpeedFactor, closeTo(2.25, 0.0001));
      expect(
        capabilities.scrollingLayoutSwipeSpeedFactor,
        closeTo(1.75, 0.0001),
      );
    },
  );

  test('theme accent is encoded as opaque packed sRGB', () {
    final bytes = DenialWireCodec().encodeThemeAccent(0x7f123456);

    expect(bytes, isNotNull);
    final envelope = Envelope(bytes!);
    final theme = envelope.payload as ThemeState;
    expect(envelope.requestId, 0);
    expect(theme.accentSrgb, 0x123456);
  });

  test('a place is a rule, and its bytes are the ones native verifies', () {
    final codec = DenialWireCodec();
    final bytes = codec.encodeWindowPlace(
      requestId: 77,
      windowId: 0x100000042,
      place: const model.DenialWindowPlace.area(
        Rect.fromLTWH(0.5, 0, 0.5, 1),
        monitorId: 7,
      ),
      apply: true,
    );

    expect(
      bytes,
      File('../protocol/golden/dart_window_place.denw').readAsBytesSync(),
    );
    final resolve = Envelope(
      codec.encodeWindowPlace(
        requestId: 78,
        windowId: 42,
        place: const model.DenialWindowPlace.free(
          Rect.fromLTWH(100.4, 200.6, 800, 30),
        ),
        apply: false,
      )!,
    );
    final request = resolve.payload as WindowRequest;
    expect(resolve.requestId, 78);
    expect(request.kind, WindowRequestKind.ResolveWindowPlace);
    expect(request.placeKind, WindowPlaceKind.Free);
    expect(request.geometry!.x, 100);
    expect(request.geometry!.y, 201);
    expect(request.geometry!.height, 64);

    Uint8List? place(model.DenialWindowPlace place, {int requestId = 1}) =>
        codec.encodeWindowPlace(
          requestId: requestId,
          windowId: 42,
          place: place,
          apply: true,
        );
    expect(place(const model.DenialWindowPlace.restore()), isNotNull);
    expect(place(const model.DenialWindowPlace.maximized()), isNotNull);
    // An answer needs a request to come back under.
    expect(
      place(const model.DenialWindowPlace.restore(), requestId: 0),
      isNull,
    );
    // A share never leaves the work area.
    expect(
      place(const model.DenialWindowPlace.area(Rect.fromLTWH(0.6, 0, 0.5, 1))),
      isNull,
    );
    expect(
      place(const model.DenialWindowPlace.fullscreen(monitorId: -2)),
      isNull,
    );
  });

  test('a place answer carries the rectangle the window got', () {
    final codec = DenialWireCodec();
    WindowResponse response({
      required WindowPlaceStatus status,
      bool success = true,
    }) => WindowResponse(
      WindowResponseObjectBuilder(
        kind: WindowResponseKind.Place,
        success: success,
        windowId: 42,
        placeStatus: status,
        frame: WireRectObjectBuilder(x: 960, y: 46, width: 960, height: 1034),
        geometry: WireRectObjectBuilder(x: 961, y: 80, width: 958, height: 999),
        monitorId: 7,
      ).toBytes(),
    );

    final adjusted = codec.decodeWindowPlaceResult(
      response(status: WindowPlaceStatus.Adjusted),
    )!;
    expect(adjusted.status, model.DenialWindowPlaceStatus.adjusted);
    expect(adjusted.windowId, 42);
    expect(adjusted.frame, const Rect.fromLTWH(960, 46, 960, 1034));
    expect(adjusted.contentRect, const Rect.fromLTWH(961, 80, 958, 999));
    expect(adjusted.monitorId, 7);

    final refused = codec.decodeWindowPlaceResult(
      response(status: WindowPlaceStatus.Refused, success: false),
    )!;
    expect(refused, const model.DenialWindowPlaceResult.refused(42));
    expect(refused.refused, isTrue);
  });

  test('the shell declares its frame and starts drags by window', () {
    final codec = DenialWireCodec();
    final frame = codec.encodeWindowFrame(
      const model.DenialWindowFrameMargins(
        left: 1,
        top: 34,
        right: 1,
        bottom: 1,
      ),
      maximized: const model.DenialWindowFrameMargins(top: 34),
    );
    expect(
      frame,
      File('../protocol/golden/dart_window_frame.denw').readAsBytesSync(),
    );
    expect(
      codec.encodeWindowFrame(const model.DenialWindowFrameMargins.all(257)),
      isNull,
    );

    final move = Envelope(codec.encodeWindowDrag(42)!).payload as WindowRequest;
    expect(move.kind, WindowRequestKind.BeginWindowMove);
    expect(move.windowId, 42);
    expect(move.flags, 0);
    final resize =
        Envelope(
              codec.encodeWindowDrag(
                42,
                resize: model.DenialWindowResizeEdge.bottomRight,
              )!,
            ).payload
            as WindowRequest;
    expect(resize.kind, WindowRequestKind.BeginWindowResize);
    expect(resize.flags, 2 | 8);
    expect(codec.encodeWindowDrag(0), isNull);
  });

  test('overview layout drops use a distinct configure flag', () {
    final bytes = DenialWireCodec().encodeWindowRequest(
      WindowRequestKind.ConfigureWindow,
      windowId: 42,
      geometry: const Rect.fromLTWH(100, 200, 800, 600),
      flags: 1 << 1,
    );

    final envelope = Envelope(bytes);
    final request = envelope.payload as WindowRequest;
    expect(request.kind, WindowRequestKind.ConfigureWindow);
    expect(request.windowId, 42);
    expect(request.flags, 2);
  });

  test('workspace requests preserve monitor and workspace targets', () {
    final bytes = DenialWireCodec().encodeWindowRequest(
      WindowRequestKind.MoveWindowToWorkspace,
      windowId: 42,
      monitorId: 7,
      workspaceId: 3,
      flags: 1,
    );

    final envelope = Envelope(bytes);
    final request = envelope.payload as WindowRequest;
    expect(request.kind, WindowRequestKind.MoveWindowToWorkspace);
    expect(request.windowId, 42);
    expect(request.monitorId, 7);
    expect(request.workspaceId, 3);
    expect(request.flags, 1);
  });

  test('keyboard key lifecycle preserves tap, press, and release', () {
    final codec = DenialWireCodec();
    for (final expectation in <(DenialKeyboardKeyPhase, int)>[
      (DenialKeyboardKeyPhase.tap, 0),
      (DenialKeyboardKeyPhase.pressed, 1 << 1),
      (DenialKeyboardKeyPhase.released, 1 << 2),
    ]) {
      final bytes = codec.encodeKeyboardKey('BackSpace', phase: expectation.$1);
      final envelope = Envelope(bytes);
      final command = envelope.payload as KeyboardCommand;
      expect(command.kind, KeyboardCommandKind.Key);
      expect(command.key, 'BackSpace');
      expect(command.flags, expectation.$2);
    }
  });

  test('panel dismissal carries activation identity without a key or text', () {
    final codec = DenialWireCodec();
    final envelope = Envelope(codec.encodeKeyboardPanelDismissal(123));
    final command = envelope.payload as KeyboardCommand;
    expect(command.kind, KeyboardCommandKind.DismissPanel);
    expect(command.activationSerial, 123);
    expect(command.flags, 0);
    expect(command.text, isNull);
    expect(command.key, isNull);
  });

  test('panel motion carries where the keyboard settles and when', () {
    final codec = DenialWireCodec();
    final envelope = Envelope(
      codec.encodeKeyboardPanelMotion(368, const Duration(milliseconds: 456)),
    );
    final command = envelope.payload as KeyboardCommand;
    expect(command.kind, KeyboardCommandKind.PanelMotion);
    expect(command.panelHeight, 368);
    expect(command.panelDurationMs, 456);
    expect(command.flags, 0);
    expect(command.text, isNull);
    expect(command.key, isNull);
  });

  test('keyboard replacement carries the old and the new text', () {
    final codec = DenialWireCodec();
    final envelope = Envelope(codec.encodeKeyboardReplace('perche', 'perché'));
    final command = envelope.payload as KeyboardCommand;
    expect(command.kind, KeyboardCommandKind.Replace);
    expect(command.replaced, 'perche');
    expect(command.text, 'perché');
    expect(command.flags, 0);
  });

  test('word suggestions cross the bridge both ways', () {
    final codec = DenialWireCodec();
    final request = Envelope(
      codec.encodeTextPredictionRequest(
        serial: 9,
        word: 'teh',
        touchX: const [0.1, double.nan, -0.2],
        touchY: const [0.0, double.nan, 0.3],
        manualCapital: false,
      ),
    );
    expect(request.requestId, 0);
    final word = request.payload as TextPredictionRequest;
    expect(word.serial, 9);
    expect(word.word, 'teh');
    expect(word.touchX![0], closeTo(0.1, 1e-6));
    expect(word.touchX![1].isNaN, isTrue);
    expect(word.touchY![2], closeTo(0.3, 1e-6));

    final answer = EnvelopeObjectBuilder(
      protocolVersion: denialWireVersion,
      sequence: 4,
      payloadType: PayloadTypeId.TextPrediction,
      payload: TextPredictionObjectBuilder(
        serial: 9,
        word: 'teh',
        correction: 'the',
        suggestions: const ['they', 'then'],
        languages: const ['en', 'it'],
      ),
    ).toBytes('DENW');
    final decoded = codec.decodeStructured(ByteData.sublistView(answer));
    final prediction = decoded!.payload as TextPrediction;
    expect(prediction.correction, 'the');
    expect(prediction.suggestions, ['they', 'then']);
    expect(prediction.languages, ['en', 'it']);
  });

  test('work-area reservations travel beside the system bar', () {
    final codec = DenialWireCodec();
    final bytes = codec.encodeSystemBarConfiguration(
      requestId: 45,
      side: model.SystemBarSide.top,
      monitorIds: const <int>[9],
      systemBarThickness: 32,
      maximizePadding: 8,
      reservations: const [
        model.EdgeReservation(
          side: model.SystemBarSide.bottom,
          thickness: 64,
          monitorIds: <int>[9, 7],
        ),
      ],
    );
    final request = Envelope(bytes!).payload as WindowRequest;
    final reservation = request.workAreaReservations!.single;
    expect(reservation.side, SystemBarSide.Bottom);
    expect(reservation.thickness, 64);
    expect(reservation.monitorIds, <int>[9, 7]);
    expect(
      bytes,
      File('../protocol/golden/dart_work_area_reservations.denw')
          .readAsBytesSync(),
    );
    expect(
      codec.encodeSystemBarConfiguration(
        requestId: 46,
        side: model.SystemBarSide.top,
        monitorIds: const <int>[9],
        systemBarThickness: 32,
        maximizePadding: 8,
        reservations: const [
          model.EdgeReservation(
            side: model.SystemBarSide.hidden,
            thickness: 64,
            monitorIds: <int>[9],
          ),
        ],
      ),
      isNull,
    );

    final perOutput = codec.encodeOutputWorkArea(
      requestId: 47,
      monitorId: 7,
      systemBarThickness: 40,
      maximizePadding: 12,
      reservationThicknesses: const <double>[96],
    );
    final outputRequest = Envelope(perOutput!).payload as WindowRequest;
    expect(outputRequest.monitorId, 7);
    expect(outputRequest.reservationThicknesses, <double>[96]);
  });

  test('system bar configuration encodes its edge and selected outputs', () {
    final codec = DenialWireCodec();
    final bytes = codec.encodeSystemBarConfiguration(
      requestId: 41,
      side: model.SystemBarSide.right,
      monitorIds: const <int>[7, 9],
      systemBarThickness: 46,
      maximizePadding: 18,
    );

    expect(bytes, isNotNull);
    final envelope = Envelope(bytes!);
    final request = envelope.payload as WindowRequest;
    expect(envelope.requestId, 41);
    expect(request.kind, WindowRequestKind.ConfigureSystemBar);
    expect(request.systemBarSide, SystemBarSide.Right);
    expect(request.systemBarMonitorIds, <int>[7, 9]);
    expect(request.systemBarThickness, 46);
    expect(request.maximizePadding, 18);
    expect(
      bytes,
      File('../protocol/golden/dart_system_bar.denw').readAsBytesSync(),
    );
    expect(
      codec.encodeSystemBarConfiguration(
        requestId: 42,
        side: model.SystemBarSide.hidden,
        monitorIds: const <int>[7],
        systemBarThickness: 32,
        maximizePadding: 10,
      ),
      isNull,
    );
    expect(
      codec.encodeSystemBarConfiguration(
        requestId: 43,
        side: model.SystemBarSide.top,
        monitorIds: const <int>[7],
        systemBarThickness: double.nan,
        maximizePadding: 10,
      ),
      isNull,
    );
    expect(
      codec.encodeSystemBarConfiguration(
        requestId: 44,
        side: model.SystemBarSide.top,
        monitorIds: const <int>[7],
        systemBarThickness: 32,
        maximizePadding: -1,
      ),
      isNull,
    );
  });

  test('work-area configuration can remove the panel and set padding independently', () {
    final codec = DenialWireCodec();
    for (final padding in [0.0, 12.0]) {
      final bytes = codec.encodeSystemBarConfiguration(
        requestId: 45,
        side: model.SystemBarSide.hidden,
        monitorIds: const [],
        systemBarThickness: 0,
        maximizePadding: padding,
      );
      expect(bytes, isNotNull);
      final request = Envelope(bytes!).payload as WindowRequest;
      expect(request.systemBarSide, SystemBarSide.Hidden);
      expect(request.systemBarMonitorIds, isEmpty);
      expect(request.systemBarThickness, 0);
      expect(request.maximizePadding, padding);
    }
  });

  test(
    'routing comparison is allocation-free and includes surface identity',
    () {
      final original = _inputLayout(1);
      final sameRouting = _inputLayout(1, epoch: original.epoch + 1);
      expect(original.hasSameRoutingAs(sameRouting), isTrue);

      final source = original.windows.single;
      final changedSurface = InputLayoutSnapshot(
        epoch: original.epoch + 1,
        shellRegions: original.shellRegions,
        windows: <InputWindowRegion>[
          InputWindowRegion(
            window: _window(0, surfaceId: source.window.surfaceId + 1),
            rect: source.rect,
            sourceRect: source.sourceRect,
            z: source.z,
            visible: source.visible,
            hitTest: source.hitTest,
            geometryLocked: source.geometryLocked,
          ),
        ],
        keyboardCapture: original.keyboardCapture,
        exclusiveShellMode: original.exclusiveShellMode,
      );
      expect(original.hasSameRoutingAs(changedSurface), isFalse);
    },
  );

  test('routing comparison includes software keyboard regions', () {
    const original = InputLayoutSnapshot(
      epoch: 1,
      shellRegions: <Rect>[],
      windows: <InputWindowRegion>[],
    );
    const withKeyboard = InputLayoutSnapshot(
      epoch: 2,
      shellRegions: <Rect>[],
      softwareKeyboardRegions: <Rect>[
        Rect.fromLTWH(0, 700, 400, 300),
        Rect.fromLTWH(382, 0, 18, 700),
      ],
      windows: <InputWindowRegion>[],
    );

    expect(original.hasSameRoutingAs(withKeyboard), isFalse);
  });

  test('input layout carries passive client pointer press observation', () {
    const original = InputLayoutSnapshot(
      epoch: 1,
      shellRegions: <Rect>[],
      windows: <InputWindowRegion>[],
    );
    const observing = InputLayoutSnapshot(
      epoch: 2,
      shellRegions: <Rect>[],
      windows: <InputWindowRegion>[],
      observeClientPointerPresses: true,
    );

    expect(original.hasSameRoutingAs(observing), isFalse);
    final bytes = DenialWireCodec().encodeInputLayout(observing);
    expect(bytes, isNotNull);
    expect((Envelope(bytes!).payload as InputLayout).flags, 1 << 2);
  });

  test('input layout selects native presentation even with no windows', () {
    const legacy = InputLayoutSnapshot(
      epoch: 1,
      shellRegions: <Rect>[],
      windows: <InputWindowRegion>[],
    );
    for (final mobile in <bool>[false, true]) {
      final selected = InputLayoutSnapshot(
        epoch: 2,
        shellRegions: const <Rect>[],
        windows: const <InputWindowRegion>[],
        mobilePresentation: mobile,
      );
      expect(legacy.hasSameRoutingAs(selected), isFalse);
      final bytes = DenialWireCodec().encodeInputLayout(selected)!;
      expect(
        (Envelope(bytes).payload as InputLayout).flags,
        (1 << 3) | (mobile ? 1 << 4 : 0),
      );
    }
  });

  test('Dart input goldens are current and decode in Dart', () {
    for (final count in <int>[0, 1, 8, 32]) {
      final codec = DenialWireCodec();
      final bytes = codec.encodeInputLayout(_inputLayout(count));
      expect(bytes, isNotNull);
      final label = switch (count) {
        0 => 'empty',
        1 => 'one',
        8 => 'eight',
        _ => 'many',
      };
      expect(
        bytes,
        orderedEquals(
          File('../protocol/golden/dart_input_$label.denw').readAsBytesSync(),
        ),
      );
      final root = Envelope(bytes!);
      expect(root.protocolVersion, denialWireVersion);
      expect(root.payloadType, PayloadTypeId.InputLayout);
      final layout = root.payload as InputLayout;
      expect(layout.windows, hasLength(count));
      if (count > 1) {
        final windows = layout.windows!;
        for (var index = 1; index < windows.length; index += 1) {
          expect(windows[index - 1].z, greaterThanOrEqualTo(windows[index].z));
        }
      }
    }
  });

  test('input layout preserves positive subpixel routing rectangles', () {
    final codec = DenialWireCodec();
    final bytes = codec.encodeInputLayout(
      InputLayoutSnapshot(
        epoch: 1,
        shellRegions: const <Rect>[Rect.fromLTWH(10, 20, 0.25, 0.5)],
        windows: const <InputWindowRegion>[],
      ),
    );

    expect(bytes, isNotNull);
    final layout = Envelope(bytes!).payload as InputLayout;
    expect(layout.shellRegions, hasLength(1));
    expect(layout.shellRegions!.single.width, 0.25);
    expect(layout.shellRegions!.single.height, 0.5);
  });

  test('input layout carries software keyboard preservation regions', () {
    final codec = DenialWireCodec();
    final bytes = codec.encodeInputLayout(
      const InputLayoutSnapshot(
        epoch: 1,
        shellRegions: <Rect>[Rect.fromLTWH(0, 700, 400, 300)],
        softwareKeyboardRegions: <Rect>[Rect.fromLTWH(0, 700, 400, 300)],
        windows: <InputWindowRegion>[],
      ),
    );

    expect(bytes, isNotNull);
    final layout = Envelope(bytes!).payload as InputLayout;
    expect(layout.softwareKeyboardRegions, hasLength(1));
    expect(layout.softwareKeyboardRegions!.single.y, 700);
    expect(layout.softwareKeyboardRegions!.single.height, 300);
  });

  test('input layout preserves hit testing as the missing-bit default', () {
    final codec = DenialWireCodec();
    final bytes = codec.encodeInputLayout(
      InputLayoutSnapshot(
        epoch: 1,
        shellRegions: const <Rect>[],
        windows: <InputWindowRegion>[
          InputWindowRegion(
            window: _window(0),
            rect: const Rect.fromLTWH(0, 0, 100, 100),
            sourceRect: const Rect.fromLTWH(0, 0, 100, 100),
            z: 1,
          ),
          InputWindowRegion(
            window: _window(1),
            rect: const Rect.fromLTWH(100, 0, 100, 100),
            sourceRect: const Rect.fromLTWH(0, 0, 100, 100),
            z: 0,
            hitTest: false,
          ),
        ],
      ),
    );

    expect(bytes, isNotNull);
    final windows = (Envelope(bytes!).payload as InputLayout).windows!;
    expect(windows.map((window) => window.flags).toList(), <int>[1, 3]);
  });

  test('input layout carries popup targets and independent visibility', () {
    final codec = DenialWireCodec();
    final window = _window(0);
    final bytes = codec.encodeInputLayout(
      InputLayoutSnapshot(
        epoch: 1,
        shellRegions: const <Rect>[],
        windows: <InputWindowRegion>[
          InputWindowRegion(
            window: window,
            surfaceId: 0x400000000,
            rect: const Rect.fromLTWH(40, 50, 320, 240),
            sourceRect: const Rect.fromLTWH(0, 0, 320, 240),
            z: 2,
          ),
        ],
        visibleSurfaceIds: const <int>[0x200000000, 0x400000000],
      ),
    );

    expect(bytes, isNotNull);
    final layout = Envelope(bytes!).payload as InputLayout;
    expect(layout.windows!.single.surfaceId, 0x400000000);
    expect(layout.visibleSurfaceIds, <int>[0x200000000, 0x400000000]);
  });

  test('input layout can route a logical window through its root surface', () {
    final codec = DenialWireCodec();
    final window = _window(0);
    final bytes = codec.encodeInputLayout(
      InputLayoutSnapshot(
        epoch: 1,
        shellRegions: const <Rect>[],
        windows: <InputWindowRegion>[
          InputWindowRegion(
            window: window,
            surfaceId: window.objectId,
            rect: const Rect.fromLTWH(0, 0, 640, 480),
            sourceRect: const Rect.fromLTWH(0, 0, 1280, 960),
            z: 0,
          ),
        ],
      ),
    );

    expect(bytes, isNotNull);
    final layout = Envelope(bytes!).payload as InputLayout;
    expect(window.objectId, isNot(window.surfaceId));
    expect(layout.windows!.single.surfaceId, window.objectId);
  });

  test('input layout still rejects empty routing rectangles', () {
    final codec = DenialWireCodec();
    final bytes = codec.encodeInputLayout(
      InputLayoutSnapshot(
        epoch: 1,
        shellRegions: const <Rect>[Rect.fromLTWH(10, 20, 0, 0.5)],
        windows: const <InputWindowRegion>[],
      ),
    );

    expect(bytes, isNull);
  });

  test('native window goldens decode to Dart models', () {
    for (final count in <int>[0, 1, 8, 32]) {
      final label = switch (count) {
        0 => 'empty',
        1 => 'one',
        8 => 'eight',
        _ => 'many',
      };
      final bytes = File('../protocol/golden/native_windows_$label.denw')
          .readAsBytesSync();
      final codec = DenialWireCodec();
      final decoded = codec.decodeStructured(ByteData.sublistView(bytes));
      expect(decoded, isNotNull);
      expect(decoded!.requestId, 77);
      expect(decoded.payload, isA<WindowResponse>());
      final response = decoded.payload as WindowResponse;
      expect(response.kind, WindowResponseKind.Windows);
      final windows = codec.decodeWindows(response.windows!);
      expect(windows, hasLength(count));
      if (count > 0) {
        expect(windows!.first.objectId, 0x100000000);
        expect(windows.first.title, 'Golden café 🐒 0');
        expect(windows.first.geometryX, -12.5);
        expect(windows.first.statusColorArgb, 0xff123456);
        expect(windows.first.pinned, isFalse);
        expect(windows.first.suppressAnimations, isFalse);
        expect(windows.first.restoredAcrossFlutterRestart, isFalse);
        expect(windows.first.shouldAnimateEntrance, isTrue);
        expect(windows.first.serverSideDecorated, isTrue);
        expect(windows.first.opacity, 1.0);
        expect(
          windows.first.contentCoordinateRect,
          const Rect.fromLTWH(0.25, 1.5, 1280.5, 960.25),
        );
        expect(windows.first.surfaceLayers, hasLength(2));
        expect(windows.first.surfaceLayers.first.opacity, 1.0);
        expect(windows.first.popupRoots.single.surfaceId, 0x400000000);
        expect(
          windows.first.mapSurfaceRect(
            windows.first.popupRoots.single,
            const Rect.fromLTWH(10, 20, 640.25, 480.125),
          ),
          const Rect.fromLTWH(60, 59.5, 160, 120),
        );
      }
    }
  });

  test('window appearance policy crosses the structured bridge', () {
    final bytes = EnvelopeObjectBuilder(
      protocolVersion: 1,
      sequence: 1,
      payloadType: PayloadTypeId.WindowSnapshot,
      payload: WindowSnapshotObjectBuilder(
        windows: <WindowObjectBuilder>[
          WindowObjectBuilder(
            objectId: 1,
            surfaceId: 2,
            windowId: 3,
            textureId: 4,
            width: 100,
            height: 80,
            contentWidth: 100,
            contentHeight: 80,
            surfaces: <SurfaceLayerObjectBuilder>[
              SurfaceLayerObjectBuilder(
                surfaceId: 5,
                textureId: 6,
                width: 100,
                height: 80,
                surfaceWidth: 100,
                surfaceHeight: 80,
                textureSourceWidth: 100,
                textureSourceHeight: 80,
                opacity: 0.5,
                opaque: true,
              ),
            ],
            suppressAnimations: true,
            serverSideDecorated: false,
            opacity: 0.75,
            opacityClass: WindowOpacityClass.BorderAlphaOnly,
            transientParentId: 99,
          ),
        ],
      ),
    ).toBytes('DENW');
    final codec = DenialWireCodec();
    final decoded = codec.decodeStructured(ByteData.sublistView(bytes));

    expect(decoded, isNotNull);
    final windows = codec.decodeWindows(decoded!.payload as WindowSnapshot);
    expect(windows, hasLength(1));
    expect(windows!.single.suppressAnimations, isTrue);
    expect(windows.single.transientParentObjectId, 99);
    expect(windows.single.serverSideDecorated, isFalse);
    expect(windows.single.opacity, closeTo(0.75, 0.0001));
    expect(windows.single.surfaceLayers.single.opacity, closeTo(0.5, 0.0001));
    expect(windows.single.surfaceLayers.single.opaque, isTrue);
    expect(windows.single.isOpaque, isFalse);
    expect(
      windows.single.opacityClass,
      DenialWindowOpacityClass.borderAlphaOnly,
    );
  });

  test('runtime-restored windows suppress only their entrance', () {
    Uint8List snapshot({required int restoredWindowId}) =>
        EnvelopeObjectBuilder(
          protocolVersion: 1,
          sequence: 1,
          payloadType: PayloadTypeId.WindowSnapshot,
          payload: WindowSnapshotObjectBuilder(
            windows: <WindowObjectBuilder>[
              WindowObjectBuilder(
                objectId: 1,
                surfaceId: 2,
                windowId: 3,
                textureId: 0,
                title: 'Settings',
                appId: 'org.denialwm.Settings',
                width: 100,
                height: 80,
                surfaceWidth: 100,
                surfaceHeight: 80,
                geometryWidth: 100,
                geometryHeight: 80,
                contentWidth: 100,
                contentHeight: 80,
                contentKind: WindowContentKind.LocalFlutter,
              ),
            ],
            restoredWindowIds: <int>[restoredWindowId],
          ),
        ).toBytes('DENW');

    final codec = DenialWireCodec();
    final decoded = codec.decodeStructured(
      ByteData.sublistView(snapshot(restoredWindowId: 3)),
    );
    final window = codec
        .decodeWindows(decoded!.payload as WindowSnapshot)!
        .single;

    expect(window.suppressAnimations, isFalse);
    expect(window.restoredAcrossFlutterRestart, isTrue);
    expect(window.shouldAnimateEntrance, isFalse);

    final invalidCodec = DenialWireCodec();
    final invalid = invalidCodec.decodeStructured(
      ByteData.sublistView(snapshot(restoredWindowId: 99)),
    );
    expect(
      invalidCodec.decodeWindows(invalid!.payload as WindowSnapshot),
      isNull,
    );
  });

  test('local Flutter window creation carries a generic app identity', () {
    final codec = DenialWireCodec();
    final bytes = codec.encodeCreateLocalWindow(
      appId: 'dev.denial.notes',
      title: 'Notes',
      geometry: const Rect.fromLTWH(120, 80, 900, 640),
    );

    expect(bytes, isNotNull);
    final envelope = Envelope(bytes!);
    expect(envelope.requestId, 0);
    expect(envelope.payloadType, PayloadTypeId.WindowRequest);
    final request = envelope.payload as WindowRequest;
    expect(request.kind, WindowRequestKind.CreateLocalWindow);
    expect(request.windowId, 0);
    expect(request.appId, 'dev.denial.notes');
    expect(request.title, 'Notes');
    expect(request.geometry!.x, 120);
    expect(request.geometry!.width, 900);

    expect(
      codec.encodeCreateLocalWindow(
        appId: '',
        title: 'Notes',
        geometry: const Rect.fromLTWH(120, 80, 900, 640),
      ),
      isNull,
    );
    expect(
      codec.encodeCreateLocalWindow(
        appId: 'dev.denial.notes',
        title: 'Notes',
        geometry: const Rect.fromLTWH(120, 80, 32, 640),
      ),
      isNull,
    );
  });

  test('local Flutter content decodes without a sampled surface tree', () {
    Uint8List snapshot({int textureId = 0}) => EnvelopeObjectBuilder(
      protocolVersion: 1,
      sequence: 1,
      payloadType: PayloadTypeId.WindowSnapshot,
      payload: WindowSnapshotObjectBuilder(
        windows: <WindowObjectBuilder>[
          WindowObjectBuilder(
            objectId: 91,
            surfaceId: 91,
            windowId: 91,
            textureId: textureId,
            title: 'Notes',
            appId: 'dev.denial.notes',
            width: 900,
            height: 640,
            surfaceWidth: 900,
            surfaceHeight: 640,
            geometryX: 120,
            geometryY: 80,
            geometryWidth: 900,
            geometryHeight: 640,
            contentWidth: 900,
            contentHeight: 640,
            contentKind: WindowContentKind.LocalFlutter,
          ),
        ],
      ),
    ).toBytes('DENW');

    final codec = DenialWireCodec();
    final valid = codec.decodeStructured(ByteData.sublistView(snapshot()));
    final windows = codec.decodeWindows(valid!.payload as WindowSnapshot);
    expect(windows, hasLength(1));
    expect(windows!.single.isLocalFlutter, isTrue);
    expect(windows.single.visibleSurfaceIds, isEmpty);

    final invalid = codec.decodeStructured(
      ByteData.sublistView(snapshot(textureId: 7)),
    );
    expect(codec.decodeWindows(invalid!.payload as WindowSnapshot), isNull);
  });

  test('taskbar minimize targets a window without changing geometry', () {
    final bytes = DenialWireCodec().encodeWindowRequest(
      WindowRequestKind.MinimizeWindow,
      windowId: 42,
    );
    final request = Envelope(bytes).payload as WindowRequest;
    expect(request.kind, WindowRequestKind.MinimizeWindow);
    expect(request.windowId, 42);
    expect(request.geometry, isNull);
    expect(request.flags, 0);
  });

  test('popup surfaces decode as focus-inert non-application content', () {
    final bytes = EnvelopeObjectBuilder(
      protocolVersion: 1,
      sequence: 1,
      payloadType: PayloadTypeId.WindowSnapshot,
      payload: WindowSnapshotObjectBuilder(
        windows: <WindowObjectBuilder>[
          WindowObjectBuilder(
            objectId: 101,
            surfaceId: 101,
            windowId: 101,
            textureId: 102,
            title: 'Fcitx5 Input Window',
            appId: 'fcitx',
            width: 320,
            height: 72,
            surfaceWidth: 320,
            surfaceHeight: 72,
            geometryX: 240,
            geometryY: 180,
            geometryWidth: 320,
            geometryHeight: 72,
            contentWidth: 320,
            contentHeight: 72,
            contentKind: WindowContentKind.PopupSurface,
          ),
        ],
      ),
    ).toBytes('DENW');

    final codec = DenialWireCodec();
    final decoded = codec.decodeStructured(ByteData.sublistView(bytes));
    final window = codec
        .decodeWindows(decoded!.payload as WindowSnapshot)!
        .single;

    expect(window.contentKind, DenialWindowContentKind.popupSurface);
    expect(window.isPopupSurface, isTrue);
    expect(window.isUserApp, isFalse);
  });

  test('window business validation rejects opacity outside the unit range', () {
    final invalid = EnvelopeObjectBuilder(
      protocolVersion: 1,
      sequence: 1,
      payloadType: PayloadTypeId.WindowSnapshot,
      payload: WindowSnapshotObjectBuilder(
        windows: <WindowObjectBuilder>[
          WindowObjectBuilder(
            objectId: 1,
            surfaceId: 2,
            windowId: 3,
            textureId: 4,
            width: 100,
            height: 100,
            opacity: 1.1,
          ),
        ],
      ),
    ).toBytes('DENW');
    final codec = DenialWireCodec();
    final decoded = codec.decodeStructured(ByteData.sublistView(invalid));

    expect(decoded, isNotNull);
    expect(codec.decodeWindows(decoded!.payload as WindowSnapshot), isNull);
  });

  test('structured decoder rejects bad buffers and direction', () {
    final codec = DenialWireCodec();
    expect(codec.decodeStructured(null), isNull);
    expect(codec.decodeStructured(ByteData(7)), isNull);
    expect(codec.decodeStructured(ByteData(denialWireMaxBytes + 1)), isNull);

    final outbound = codec.encodeWindowRequest(
      WindowRequestKind.ListWindows,
      requestId: 1,
    );
    expect(codec.decodeStructured(ByteData.sublistView(outbound)), isNull);

    final wrongIdentifier = Uint8List.fromList(
      File('../protocol/golden/native_windows_one.denw').readAsBytesSync(),
    )..[4] = 0;
    expect(
      codec.decodeStructured(ByteData.sublistView(wrongIdentifier)),
      isNull,
    );

    final wrongVersion = EnvelopeObjectBuilder(
      protocolVersion: 2,
      sequence: 1,
      payloadType: PayloadTypeId.WindowEvent,
      payload: WindowEventObjectBuilder(kind: WindowEventKind.WindowsChanged),
    ).toBytes('DENW');
    expect(codec.decodeStructured(ByteData.sublistView(wrongVersion)), isNull);

    final zeroSequence = EnvelopeObjectBuilder(
      protocolVersion: 1,
      sequence: 0,
      payloadType: PayloadTypeId.WindowEvent,
      payload: WindowEventObjectBuilder(kind: WindowEventKind.WindowsChanged),
    ).toBytes('DENW');
    expect(codec.decodeStructured(ByteData.sublistView(zeroSequence)), isNull);
    expect(codec.rejectedStructuredMessages, 7);
  });

  test('window business validation rejects missing identity and NaN', () {
    final invalid = EnvelopeObjectBuilder(
      protocolVersion: 1,
      sequence: 1,
      payloadType: PayloadTypeId.WindowSnapshot,
      payload: WindowSnapshotObjectBuilder(
        windows: <WindowObjectBuilder>[
          WindowObjectBuilder(
            objectId: 0,
            surfaceId: 2,
            windowId: 3,
            textureId: 4,
            width: 100,
            height: 100,
            surfaceX: double.nan,
          ),
        ],
      ),
    ).toBytes('DENW');
    final codec = DenialWireCodec();
    final decoded = codec.decodeStructured(ByteData.sublistView(invalid));
    expect(decoded, isNotNull);
    expect(codec.decodeWindows(decoded!.payload as WindowSnapshot), isNull);
  });

  test('fixed placement packet validates ownership and ordering', () {
    final codec = DenialWireCodec();
    final packet = _placementPacket(
      sequence: 9,
      phase: DenialWindowPlacementPhase.end,
      change: DenialWindowPlacementChange.move,
    );
    final decoded = codec.decodePlacement(packet);
    expect(decoded, isNotNull);
    expect(decoded!.windowId, 0x100000002);
    expect(decoded.monitorId, 4);
    expect(decoded.workspaceId, 7);
    expect(decoded.phase, DenialWindowPlacementPhase.end);
    expect(decoded.change, DenialWindowPlacementChange.move);
    expect(
      decoded.contentRect,
      const Rect.fromLTWH(-12.5, 4.75, 640.5, 480.25),
    );

    expect(codec.decodePlacement(packet), isNull, reason: 'duplicate sequence');
    final badMagic = _copy(packet)..setUint8(0, 0);
    expect(codec.decodePlacement(badMagic), isNull);
    final badPhase = _copy(packet)..setUint8(44, 9);
    expect(codec.decodePlacement(badPhase), isNull);
    final badChange = _copy(packet)
      ..setUint64(12, 10, Endian.little)
      ..setUint8(45, 9);
    expect(codec.decodePlacement(badChange), isNull);
    final badReserved = _copy(packet)..setUint16(46, 1, Endian.little);
    expect(codec.decodePlacement(badReserved), isNull);
    final nanWidth = _copy(packet)
      ..setUint64(12, 10, Endian.little)
      ..setFloat64(64, double.nan, Endian.little);
    expect(codec.decodePlacement(nanWidth), isNull);
    final preview = codec.decodePlacement(
      _placementPacket(
        sequence: 10,
        phase: DenialWindowPlacementPhase.begin,
        change: DenialWindowPlacementChange.layoutPreview,
      ),
    );
    expect(preview?.change, DenialWindowPlacementChange.layoutPreview);
    expect(codec.decodePlacement(ByteData(79)), isNull);
  });

  test('fixed drag-icon packet validates texture metadata and ordering', () {
    final codec = DenialWireCodec();
    final active = _dragIconPacket(sequence: 9);
    expect(isDenialDragIconPacket(active), isTrue);

    final decoded = codec.decodeDragIcon(active);
    expect(decoded, isNotNull);
    expect(decoded!.sequence, 9);
    expect(decoded.icon, isNotNull);
    expect(decoded.icon!.surfaceId, 0x200000004);
    expect(decoded.icon!.layer.textureId, 7);
    expect(decoded.icon!.offset, const Offset(-12.5, 8.25));
    expect(decoded.icon!.size, const Size(160, 120));
    expect(decoded.icon!.layer.textureSourceWidth, 319);

    final inactive = codec.decodeDragIcon(
      _dragIconPacket(sequence: 10, active: false),
    );
    expect(inactive, isNotNull);
    expect(inactive!.icon, isNull);
    expect(codec.decodeDragIcon(_dragIconPacket(sequence: 10)), isNull);

    final malformedCodec = DenialWireCodec();
    expect(
      malformedCodec.decodeDragIcon(_copy(active)..setUint8(0, 0)),
      isNull,
    );
    expect(
      malformedCodec.decodeDragIcon(_copy(active)..setUint32(24, 1)),
      isNull,
    );
    expect(
      malformedCodec.decodeDragIcon(_copy(active)..setUint32(20, 2)),
      isNull,
    );
    expect(
      malformedCodec.decodeDragIcon(_copy(active)..setUint32(52, 8)),
      isNull,
    );
    expect(
      malformedCodec.decodeDragIcon(
        _copy(active)..setFloat64(64, double.nan, Endian.little),
      ),
      isNull,
    );
    expect(
      malformedCodec.decodeDragIcon(
        _copy(active)..setUint32(44, 10, Endian.little),
      ),
      isNull,
    );
    expect(malformedCodec.decodeDragIcon(ByteData(127)), isNull);
    expect(malformedCodec.rejectedDragIconPackets, 7);

    expect(
      malformedCodec.decodeDragIcon(_dragIconPacket(sequence: 9)),
      isNotNull,
      reason: 'malformed packets must not consume sequence numbers',
    );
  });
}

InputLayoutSnapshot _inputLayout(int count, {int? epoch}) {
  return InputLayoutSnapshot(
    epoch: epoch ?? 0x100000000 + count,
    shellRegions: count == 0
        ? const <Rect>[]
        : const <Rect>[Rect.fromLTWH(-0.5, 0.25, 177.75, 72.5)],
    windows: <InputWindowRegion>[
      for (var index = 0; index < count; index += 1)
        InputWindowRegion(
          window: _window(index),
          rect: Rect.fromLTWH(
            -12.5 + index * 3.25,
            4.75 + index,
            640.5,
            480.25,
          ),
          sourceRect: const Rect.fromLTWH(0.25, 1.5, 1280.5, 960.25),
          z: index % 5,
          visible: index % 7 != 0 || index == 0,
          hitTest: index % 3 != 0 || index == 0,
          geometryLocked: index.isEven,
        ),
    ],
    keyboardCapture: count.isOdd,
    exclusiveShellMode: count == 32,
  );
}

DenialWindow _window(int index, {int? surfaceId}) {
  return DenialWindow(
    objectId: 0x100000000 + index,
    objectKind: index.isEven ? 'root_surface' : 'surface',
    surfaceId: surfaceId ?? 0x200000000 + index,
    windowId: 0x300000000 + index,
    textureId: index + 1,
    title: 'Golden café 🐒 $index',
    appId: 'dev.denial.golden.$index',
    width: 1280,
    height: 960,
    surfaceX: 0.25,
    surfaceY: 1.5,
    surfaceWidth: 1280.5,
    surfaceHeight: 960.25,
    textureSourceX: 2.5,
    textureSourceY: 3.75,
    textureSourceWidth: 1275.5,
    textureSourceHeight: 955.25,
    geometryX: -12.5,
    geometryY: 4.75,
    geometryWidth: 640.5,
    geometryHeight: 480.25,
    monitorId: index % 2,
    transform: index % 8,
    scale120: 120,
  );
}

ByteData _placementPacket({
  required int sequence,
  required DenialWindowPlacementPhase phase,
  required DenialWindowPlacementChange change,
}) {
  return ByteData(80)
    ..setUint8(0, 0x44)
    ..setUint8(1, 0x45)
    ..setUint8(2, 0x4e)
    ..setUint8(3, 0x50)
    ..setUint16(4, 1, Endian.little)
    ..setUint16(6, 2, Endian.little)
    ..setUint32(8, 80, Endian.little)
    ..setUint64(12, sequence, Endian.little)
    ..setUint64(20, 0x100000002, Endian.little)
    ..setInt64(28, 4, Endian.little)
    ..setInt64(36, 7, Endian.little)
    ..setUint8(44, phase.index)
    ..setUint8(45, change.index)
    ..setFloat64(48, -12.5, Endian.little)
    ..setFloat64(56, 4.75, Endian.little)
    ..setFloat64(64, 640.5, Endian.little)
    ..setFloat64(72, 480.25, Endian.little);
}

ByteData _dragIconPacket({required int sequence, bool active = true}) {
  return ByteData(128)
    ..setUint8(0, 0x44)
    ..setUint8(1, 0x45)
    ..setUint8(2, 0x4e)
    ..setUint8(3, 0x44)
    ..setUint16(4, 1, Endian.little)
    ..setUint16(6, 3, Endian.little)
    ..setUint32(8, 128, Endian.little)
    ..setUint64(12, sequence, Endian.little)
    ..setUint32(20, active ? 1 : 0, Endian.little)
    ..setUint64(28, 0x200000004, Endian.little)
    ..setUint64(36, 7, Endian.little)
    ..setUint32(44, 320, Endian.little)
    ..setUint32(48, 240, Endian.little)
    ..setUint32(52, 0, Endian.little)
    ..setUint32(56, 120, Endian.little)
    ..setFloat64(64, -12.5, Endian.little)
    ..setFloat64(72, 8.25, Endian.little)
    ..setFloat64(80, 160, Endian.little)
    ..setFloat64(88, 120, Endian.little)
    ..setFloat64(96, 1, Endian.little)
    ..setFloat64(104, 2, Endian.little)
    ..setFloat64(112, 319, Endian.little)
    ..setFloat64(120, 238, Endian.little);
}

ByteData _copy(ByteData source) {
  final bytes = Uint8List.fromList(
    source.buffer.asUint8List(source.offsetInBytes, source.lengthInBytes),
  );
  return ByteData.sublistView(bytes);
}
