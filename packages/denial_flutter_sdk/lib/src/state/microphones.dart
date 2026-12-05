import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../services/audio_service.dart';

/// The microphones, or null until the audio service reports them. Nothing
/// watches them while nothing listens to this provider.
final microphonesProvider =
    NotifierProvider.autoDispose<MicrophonesController, AudioInputState?>(
      MicrophonesController.new,
    );

class MicrophonesController extends Notifier<AudioInputState?> {
  late AudioService _audio;

  @override
  AudioInputState? build() {
    _audio = ref.watch(audioServiceProvider);
    final subscription = _audio.inputStates.listen((inputs) => state = inputs);
    ref.onDispose(subscription.cancel);
    _audio.requestInputs();
    return null;
  }

  void select(AudioDevice device) => _audio.selectInputDevice(device.name);

  void setLevel(double level) {
    final percent = (level.clamp(0.0, 1.0) * 100).round();
    final current = state;
    if (current == null || (current.level * 100).round() == percent) return;
    state = current.copyWith(level: percent / 100);
    _audio.applyInputLevel(percent);
  }

  void setMuted(bool muted) {
    state = state?.copyWith(muted: muted);
    _audio.muteInput(muted);
  }
}
