import 'dart:collection';
import 'dart:convert';
import 'dart:typed_data';

import '../models/audio.dart';
import 'denial_bridge_models.dart';

/// Decodes native system-control messages independently of transport and state.
/// Records contain only wire data; the bridge determines which reads complete.
abstract final class SystemControlProtocol {
  static ({
    double level,
    int requestSerial,
    bool muted,
    bool limitReached,
    bool fromKey,
    bool startingPoint,
  })?
  decodeAudioState(ByteData? data) {
    if (data == null || data.lengthInBytes < 1) return null;
    return (
      level: _percent(data, 0),
      requestSerial: data.lengthInBytes >= 5
          ? data.getUint32(1, Endian.little)
          : 0,
      muted: data.lengthInBytes >= 6 && data.getUint8(5) != 0,
      limitReached: data.lengthInBytes >= 7 && data.getUint8(6) != 0,
      fromKey: data.lengthInBytes >= 8 && data.getUint8(7) != 0,
      startingPoint: data.lengthInBytes >= 9 && data.getUint8(8) != 0,
    );
  }

  static DenialCallVolume? decodeCallVolume(ByteData? data) {
    if (data == null || data.lengthInBytes != 12) return null;
    final previous = data.getUint32(0, Endian.little);
    final step = data.getUint32(4, Endian.little);
    final maximum = data.getUint32(8, Endian.little);
    if (maximum == 0 || previous > maximum || step > maximum) return null;
    return (previous: previous, step: step, maximum: maximum);
  }

  static ByteData setCallVolume(int step) => ByteData(5)
    ..setUint8(0, 6)
    ..setUint32(1, step.clamp(0, 0xffffffff), Endian.little);

  static DenialCallVolumeSnapshot? decodeCallVolumeSnapshot(ByteData? data) {
    if (data == null || data.lengthInBytes != 9) return null;
    final available = data.getUint8(0) != 0;
    final step = data.getUint32(1, Endian.little);
    final maximum = data.getUint32(5, Endian.little);
    if (!available) return (available: false, step: 0, maximum: 0);
    if (maximum == 0 || step > maximum) return null;
    return (available: true, step: step, maximum: maximum);
  }

  static ByteData readCallVolume() => ByteData(1)..setUint8(0, 13);

  static ByteData setAnyCallVolume(int step) => ByteData(5)
    ..setUint8(0, 14)
    ..setUint32(1, step.clamp(0, 0xffffffff), Endian.little);

  /// The volume of a ringing call or alarm.
  static DenialRingVolume? decodeRingVolume(ByteData? data) {
    if (data == null || data.lengthInBytes != 2) return null;
    final previous = data.getUint8(0);
    final level = data.getUint8(1);
    if (previous > 100 || level > 100) return null;
    return (previous: previous / 100.0, level: level / 100.0);
  }

  static ByteData setRingVolume(int percent) => ByteData(2)
    ..setUint8(0, 12)
    ..setUint8(1, percent.clamp(0, 100));

  static ByteData setAlarmVolume(int percent) => ByteData(2)
    ..setUint8(0, 15)
    ..setUint8(1, percent.clamp(0, 100));

  static List<DenialAudioStream>? decodeAudioStreams(ByteData? data) =>
      data == null ? null : _PacketReader(data).streams();

  static List<DenialAudioDevice>? decodeAudioDevices(ByteData? data) =>
      data == null ? null : _PacketReader(data).devices();

  static AudioInputState? decodeAudioInputs(ByteData? data) {
    if (data == null || data.lengthInBytes < 2) return null;
    final reader = _PacketReader(data)..offset = 2;
    final devices = reader.devices();
    if (devices == null) return null;
    final recordings = reader.streams();
    if (recordings == null) return null;
    return AudioInputState(
      level: _percent(data, 0),
      muted: data.getUint8(1) != 0,
      devices: devices,
      recordings: recordings,
    );
  }

  /// A packet that mutes the output, one app's stream, or the microphone.
  static ByteData setMuted(
    AudioMuteTarget target,
    bool muted, {
    int streamId = 0,
  }) => ByteData(7)
    ..setUint8(0, 7)
    ..setUint8(1, target.index)
    ..setUint8(2, muted ? 1 : 0)
    ..setUint32(3, streamId, Endian.little);

  /// A packet that sends one app's stream to the output called [name].
  static ByteData? setStreamDevice(int streamId, String name) {
    final text = _deviceName(name);
    if (text == null) return null;
    final bytes = Uint8List(5 + text.length)..setAll(5, text);
    return ByteData.sublistView(bytes)
      ..setUint8(0, 8)
      ..setUint32(1, streamId, Endian.little);
  }

  static ByteData requestInputs() => ByteData(1)..setUint8(0, 9);

  static ByteData? setInputDevice(String name) {
    final text = _deviceName(name);
    if (text == null) return null;
    return ByteData.sublistView(
      Uint8List(1 + text.length)
        ..[0] = 10
        ..setAll(1, text),
    );
  }

  static ByteData setInputLevel(int percent) => ByteData(2)
    ..setUint8(0, 11)
    ..setUint8(1, percent.clamp(0, 100));

  static Uint8List? _deviceName(String name) {
    final text = utf8.encode(name);
    return text.isEmpty || text.length > 1024 || text.contains(0) ? null : text;
  }

  static ({int monitorId, double level, bool automatic})? decodeBrightness(
    ByteData? data,
  ) {
    if (data == null || data.lengthInBytes < 9) return null;
    final monitorId = data.getInt64(0, Endian.little);
    if (monitorId < 0) return null;
    return (
      monitorId: monitorId,
      level: _percent(data, 8),
      automatic: data.lengthInBytes > 9 && data.getUint8(9) != 0,
    );
  }

  static ({int monitorId, double level, bool supported})? decodeSoftwareDimming(
    ByteData? data,
  ) {
    if (data == null || data.lengthInBytes < 10) return null;
    final monitorId = data.getInt64(0, Endian.little);
    if (monitorId <= 0) return null;
    return (
      monitorId: monitorId,
      level: _percent(data, 8),
      supported: data.getUint8(9) != 0,
    );
  }

  static ({bool available, bool on, double level})? decodeFlashlight(
    ByteData? data,
  ) {
    if (data == null || data.lengthInBytes < 3) return null;
    return (
      available: data.getUint8(0) != 0,
      on: data.getUint8(1) != 0,
      level: _percent(data, 2),
    );
  }

  static ByteData readFlashlight() => ByteData(1)..setUint8(0, 0);

  static ByteData setFlashlight({required bool on, int? percent}) => ByteData(3)
    ..setUint8(0, 1)
    ..setUint8(1, on ? 1 : 0)
    ..setUint8(2, (percent ?? 0).clamp(0, 100));

  static ByteData toggleFlashlight() => ByteData(1)..setUint8(0, 2);

  static double _percent(ByteData data, int offset) =>
      data.getUint8(offset).clamp(0, 100) / 100.0;
}

/// Reads the audio packets' lists. A packet that ends early yields nothing.
final class _PacketReader {
  _PacketReader(this.data);

  final ByteData data;
  int offset = 0;

  List<DenialAudioStream>? streams() => _list(14, () {
    final start = offset;
    offset += 10;
    final name = _text();
    final appId = name == null ? null : _text();
    if (name == null || appId == null) return null;
    return DenialAudioStream(
      id: data.getUint32(start, Endian.little),
      deviceId: data.getUint32(start + 4, Endian.little),
      level: SystemControlProtocol._percent(data, start + 8),
      muted: data.getUint8(start + 9) != 0,
      name: name,
      appId: appId,
    );
  });

  List<DenialAudioDevice>? devices() => _list(10, () {
    final start = offset;
    offset += 6;
    final name = _text();
    final description = name == null ? null : _text();
    if (name == null || description == null) return null;
    return DenialAudioDevice(
      id: data.getUint32(start, Endian.little),
      active: data.getUint8(start + 4) != 0,
      available: data.getUint8(start + 5) != 0,
      name: name,
      description: description,
    );
  });

  /// Reads a counted list whose entries take at least [minimum] bytes each.
  List<T>? _list<T>(int minimum, T? Function() entry) {
    if (offset + 4 > data.lengthInBytes) return null;
    final count = data.getUint32(offset, Endian.little);
    offset += 4;
    // Reject an impossible count before allocating models.
    if (count > (data.lengthInBytes - offset) ~/ minimum) return null;
    final result = <T>[];
    for (var i = 0; i < count; i++) {
      if (offset + minimum > data.lengthInBytes) return null;
      final value = entry();
      if (value == null) return null;
      result.add(value);
    }
    return UnmodifiableListView(result);
  }

  String? _text() {
    if (offset + 2 > data.lengthInBytes) return null;
    final start = offset + 2;
    final end = start + data.getUint16(offset, Endian.little);
    if (end > data.lengthInBytes) return null;
    offset = end;
    return const Utf8Decoder(allowMalformed: true)
        .convert(Uint8List.sublistView(data, start, end));
  }
}
