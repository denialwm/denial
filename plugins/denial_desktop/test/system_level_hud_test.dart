import 'dart:async';

import 'package:denial_desktop/src/state/system_level_hud.dart';
import 'package:denial_flutter_sdk/platform.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:test/test.dart';

void main() {
  test('only a level someone changed shows the slider', () {
    final audio = StreamController<DenialAudioState>.broadcast(sync: true);
    final container = ProviderContainer(
      overrides: [
        systemLevelHudSignalsProvider.overrideWithValue((
          audio: audio.stream,
          calls: const Stream.empty(),
          ring: const Stream.empty(),
          alarm: const Stream.empty(),
          brightness: const Stream.empty(),
        )),
      ],
    );
    addTearDown(container.dispose);
    addTearDown(audio.close);
    container.listen(systemLevelHudProvider, (_, _) {});
    SystemLevelHudState? hud() => container.read(systemLevelHudProvider);

    // The audio service starts again and puts the saved level back.
    for (final level in [0.4, 1.0, 0.0]) {
      audio.add(
        DenialAudioState(level: level, requestSerial: 0, startingPoint: true),
      );
      expect(hud(), isNull);
    }
    audio.add(const DenialAudioState(level: 0, requestSerial: 0));
    expect(hud(), isNull);

    // Another program or a headset's own button.
    audio.add(const DenialAudioState(level: 0.3, requestSerial: 0));
    expect(hud()?.level, 0.3);
    expect(hud()?.previousLevel, 0);
  });
}
