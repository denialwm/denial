import 'dart:async';
import 'dart:typed_data';

import 'package:denial_flutter_sdk/platform.dart';
import 'package:denial_flutter_sdk/src/platform/system_control_protocol.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/system_services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';

class _FakeFlashlightService implements FlashlightService {
  _FakeFlashlightService(this._initial);

  final DenialFlashlightState? _initial;
  final StreamController<DenialFlashlightState> _states =
      StreamController<DenialFlashlightState>.broadcast();
  final List<({bool on, double? level})> applied =
      <({bool on, double? level})>[];
  int toggleCalls = 0;

  @override
  Stream<DenialFlashlightState> get states => _states.stream;

  @override
  Future<DenialFlashlightState?> read() async => _initial;

  @override
  void toggle() {
    toggleCalls += 1;
  }

  @override
  void apply({required bool on, double? level}) {
    applied.add((on: on, level: level));
  }

  void emit(DenialFlashlightState state) => _states.add(state);

  Future<void> dispose() => _states.close();
}

void main() {
  test('SystemControlProtocol encodes and decodes flashlight packets', () {
    final readPacket = SystemControlProtocol.readFlashlight();
    expect(readPacket.buffer.asUint8List(), equals(<int>[0]));

    final setPacket = SystemControlProtocol.setFlashlight(
      on: true,
      percent: 65,
    );
    expect(setPacket.buffer.asUint8List(), equals(<int>[1, 1, 65]));

    final offPacket = SystemControlProtocol.setFlashlight(on: false);
    expect(offPacket.buffer.asUint8List(), equals(<int>[1, 0, 0]));

    final togglePacket = SystemControlProtocol.toggleFlashlight();
    expect(togglePacket.buffer.asUint8List(), equals(<int>[2]));

    final stateBytes = ByteData(3)
      ..setUint8(0, 1)
      ..setUint8(1, 1)
      ..setUint8(2, 40);
    final decoded = SystemControlProtocol.decodeFlashlight(stateBytes);
    expect(decoded, isNotNull);
    expect(decoded!.available, isTrue);
    expect(decoded.on, isTrue);
    expect(decoded.level, closeTo(0.4, 0.001));

    expect(SystemControlProtocol.decodeFlashlight(ByteData(2)), isNull);
  });

  test('FlashlightController toggles and commits brightness levels', () async {
    final service = _FakeFlashlightService(
      const DenialFlashlightState(available: true, on: false, level: 0.5),
    );
    final container = ProviderContainer(
      overrides: [flashlightServiceProvider.overrideWithValue(service)],
    );
    addTearDown(() async {
      container.dispose();
      await service.dispose();
    });

    // Trigger build and initial read.
    container.read(flashlightProvider);
    await Future<void>.delayed(Duration.zero);

    var state = container.read(flashlightProvider);
    expect(state.loaded, isTrue);
    expect(state.available, isTrue);
    expect(state.on, isFalse);
    expect(state.level, closeTo(0.5, 0.001));

    final controller = container.read(flashlightProvider.notifier);
    controller.toggle();
    state = container.read(flashlightProvider);
    expect(state.on, isTrue);
    expect(service.applied.last.on, isTrue);
    expect(service.applied.last.level, closeTo(0.5, 0.001));

    controller.commitLevel(0.8);
    state = container.read(flashlightProvider);
    expect(state.on, isTrue);
    expect(state.level, closeTo(0.8, 0.001));
    expect(service.applied.last.on, isTrue);
    expect(service.applied.last.level, closeTo(0.8, 0.001));

    // Dragging down to 0 turns off while keeping the last lit brightness.
    controller.commitLevel(0.0);
    state = container.read(flashlightProvider);
    expect(state.on, isFalse);
    expect(state.level, closeTo(0.8, 0.001));
    expect(service.applied.last.on, isFalse);
    expect(service.applied.last.level, isNull);
  });
}
