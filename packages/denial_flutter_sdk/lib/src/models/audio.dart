class AudioLevelState {
  const AudioLevelState({
    required this.level,
    required this.requestSerial,
    this.muted = false,
    this.limitReached = false,
    this.fromKey = false,
    this.startingPoint = false,
    this.completesRead = false,
  });

  final double level;
  final int requestSerial;
  final bool muted;
  final bool limitReached;
  final bool fromKey;

  /// Whether the level came with the audio service or with an output that just
  /// took over, so nobody changed it.
  final bool startingPoint;

  /// Whether this update satisfied an explicit state read from Dart.
  ///
  /// Reconciliation reads update controls but should not look like a fresh
  /// hardware-key interaction to transient shell surfaces.
  final bool completesRead;
}

/// What one app plays, or records from a microphone.
class AppAudioStream {
  const AppAudioStream({
    required this.id,
    required this.name,
    required this.level,
    required this.muted,
    this.appId = '',
    this.deviceId = 0,
  });

  final int id;
  final String name;

  /// The app id of the app's window, or what the app calls itself when it has
  /// no window; empty when neither is known.
  final String appId;

  /// The [AudioDevice.id] the stream plays on or records from.
  final int deviceId;
  final double level;
  final bool muted;

  AppAudioStream copyWith({double? level, bool? muted}) {
    if ((level == null || level == this.level) &&
        (muted == null || muted == this.muted)) {
      return this;
    }
    return AppAudioStream(
      id: id,
      name: name,
      level: level ?? this.level,
      muted: muted ?? this.muted,
      appId: appId,
      deviceId: deviceId,
    );
  }
}

/// An output or a microphone.
typedef AudioDevice = AudioOutputDevice;

class AudioOutputDevice {
  const AudioOutputDevice({
    required this.name,
    required this.description,
    required this.active,
    required this.available,
    this.id = 0,
  });

  final int id;
  final String name;
  final String description;
  final bool active;
  final bool available;
}

/// The microphones, the level of the one in use, and what records from them.
class AudioInputState {
  const AudioInputState({
    required this.level,
    required this.muted,
    required this.devices,
    required this.recordings,
  });

  final double level;
  final bool muted;
  final List<AudioDevice> devices;

  /// One entry per app that records from a microphone right now.
  final List<AppAudioStream> recordings;

  AudioInputState copyWith({
    double? level,
    bool? muted,
    List<AudioDevice>? devices,
  }) => AudioInputState(
    level: level ?? this.level,
    muted: muted ?? this.muted,
    devices: devices ?? this.devices,
    recordings: recordings,
  );
}

/// What a mute applies to: the output in use, one app's stream, or the
/// microphone in use.
enum AudioMuteTarget { output, stream, input }
