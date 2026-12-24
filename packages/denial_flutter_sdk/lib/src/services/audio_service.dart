import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../models/audio.dart';
import '../platform/denial_bridge.dart';
import '../platform/denial_bridge_provider.dart';

export '../models/audio.dart';

final audioServiceProvider = Provider<AudioService>((ref) {
  return AudioService(ref.watch(denialBridgeProvider));
});

/// Controls the default output through deniald's persistent native audio
/// bridge. The embedded Dart runtime must never spawn a CLI for this path.
class AudioService {
  const AudioService(this._bridge);

  final DenialBridge _bridge;

  /// Reads the current default-sink volume as a normalized value.
  Future<double?> readLevel() => _bridge.readAudioLevel();

  /// Reads the hardware call volume snapshot without raising the HUD.
  void readCallVolume() => _bridge.readCallVolume();

  Stream<AudioLevelState> get states => _bridge.audioStates;

  Stream<List<AppAudioStream>> get appStreamStates => _bridge.audioStreamStates;

  Stream<List<AudioOutputDevice>> get outputDeviceStates =>
      _bridge.audioDeviceStates;

  void apply(int percent, {required int requestSerial}) {
    _bridge.setAudioLevel(percent, requestSerial: requestSerial);
  }

  void requestAppStreams() => _bridge.requestAudioStreams();

  void requestOutputDevices() => _bridge.requestAudioDevices();

  void applyAppStream(int streamId, int percent) {
    _bridge.setAudioStreamLevel(streamId, percent);
  }

  void selectOutputDevice(String name) => _bridge.setAudioDevice(name);

  void muteOutput(bool muted) =>
      _bridge.setAudioMuted(AudioMuteTarget.output, muted);

  /// Mutes one app's stream and keeps its level.
  void muteAppStream(int streamId, bool muted) =>
      _bridge.setAudioMuted(AudioMuteTarget.stream, muted, streamId: streamId);

  /// Plays one app's stream on the output called [name].
  void sendAppStreamTo(int streamId, String name) =>
      _bridge.setAudioStreamDevice(streamId, name);

  /// The microphones, from the first [requestInputs] on.
  Stream<AudioInputState> get inputStates => _bridge.audioInputs;

  void requestInputs() => _bridge.requestAudioInputs();

  void selectInputDevice(String name) => _bridge.setAudioInputDevice(name);

  void applyInputLevel(int percent) => _bridge.setAudioInputLevel(percent);

  void muteInput(bool muted) =>
      _bridge.setAudioMuted(AudioMuteTarget.input, muted);
}
