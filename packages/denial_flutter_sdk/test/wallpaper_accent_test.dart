import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:denial_flutter_sdk/settings.dart';
import 'package:denial_flutter_sdk/src/launcher/runtime_paths.dart';
import 'package:denial_flutter_sdk/wallpaper.dart';
import 'package:flutter/painting.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';

const _red = Color(0xffa62b2b);
const _blue = Color(0xff2b2ba6);
const _green = Color(0xff2ba62b);

ByteData _picture(Map<Color, int> pixels) {
  final bytes = BytesBuilder();
  for (final MapEntry(key: color, value: count) in pixels.entries) {
    final argb = color.toARGB32();
    for (var pixel = 0; pixel < count; pixel += 1) {
      bytes.add(<int>[argb >> 16 & 0xff, argb >> 8 & 0xff, argb & 0xff, 0xff]);
    }
  }
  return ByteData.sublistView(bytes.takeBytes());
}

class _Accent extends WallpaperAccentController {
  @override
  WallpaperAccent build() =>
      const WallpaperAccent(_red, choices: <Color>[_red, _blue]);

  void show(WallpaperAccent accent) => state = accent;
}

class _MemorySettings implements SettingsStore {
  @override
  Future<ShellSettings?> read() async => const ShellSettings(
    appearance: ShellAppearanceSettings(
      accentSource: ShellAccentSource.wallpaper,
      wallpaperAccentColor: _blue,
    ),
  );

  @override
  Future<void> write(ShellSettings settings) async {}
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test('a wallpaper offers its distinct colors, the strongest first', () {
    final colors = vibrantColors(
      _picture(<Color, int>{
        const Color(0xff000000): 800,
        const Color(0xff808080): 100,
        const Color(0xff0000ff): 20,
        // Too close to the red to be a color of its own.
        const Color(0xffff5000): 30,
        const Color(0xffff0000): 50,
      }),
    );
    expect(colors, const <Color>[_red, _blue]);
  });

  test('a wallpaper offers at most six colors, a gray one none', () {
    expect(
      vibrantColors(
        _picture(<Color, int>{
          for (var hue = 7.0; hue < 360.0; hue += 45.0)
            HSVColor.fromAHSV(1, hue, 1, 1).toColor(): 10,
        }),
      ),
      hasLength(6),
    );
    expect(
      vibrantColors(_picture(<Color, int>{const Color(0xff808080): 100})),
      isEmpty,
    );
  });

  test('the picked color holds only while the wallpaper offers it', () async {
    final container = ProviderContainer(
      overrides: [
        settingsStoreProvider.overrideWithValue(_MemorySettings()),
        wallpaperAccentProvider.overrideWith(_Accent.new),
      ],
    );
    addTearDown(container.dispose);
    container.read(shellSettingsProvider);
    await Future<void>.delayed(Duration.zero);
    expect(container.read(shellAccentProvider).color, _blue);

    final wallpaper =
        container.read(wallpaperAccentProvider.notifier) as _Accent;
    // The same picture decoded for another zoom.
    const zoomed = Color(0xff2c2ba4);
    wallpaper.show(const WallpaperAccent(_red, choices: <Color>[_red, zoomed]));
    expect(container.read(shellAccentProvider).color, zoomed);

    const next = WallpaperAccent(_green, choices: <Color>[_green, _red]);
    wallpaper.show(next);
    expect(container.read(shellAccentProvider), next);
  });

  test('the offered colors are kept for Settings', () async {
    final state = await Directory.systemTemp.createTemp('denial-accents-');
    addTearDown(() => state.delete(recursive: true));
    final paths = RuntimePaths(
      environment: <String, String>{'XDG_STATE_HOME': state.path},
    );
    await WallpaperAccentStore(paths).write(const <Color>[_red, _blue]);
    final kept = await (await paths.wallpaperAccentsFile()).readAsString();
    expect(jsonDecode(kept), <String, Object>{
      'version': 1,
      'colors': <int>[0xffa62b2b, 0xff2b2ba6],
    });
  });
}
