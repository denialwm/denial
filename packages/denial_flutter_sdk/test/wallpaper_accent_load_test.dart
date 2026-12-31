import 'dart:io';

import 'package:denial_flutter_sdk/environment.dart';
import 'package:denial_flutter_sdk/src/launcher/runtime_paths.dart';
import 'package:denial_flutter_sdk/wallpaper.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';

class _MemoryStore extends WallpaperStore {
  _MemoryStore()
    : super(RuntimePaths(environment: const {'HOME': '/nonexistent'}));

  @override
  Future<Stream<FileSystemEvent>> watch() async => const Stream.empty();
}

const _red = WallpaperResource.file('/red.png');
const _gray = WallpaperResource.file('/gray.png');
const _large = WallpaperResource.file('/large.png');

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  late Directory home;

  /// What each picture gives; one that is missing cannot be decoded.
  late Map<WallpaperResource, List<Color>> colors;
  late ProviderContainer container;
  WallpaperAccent shown() => container.read(wallpaperAccentProvider);
  Future<void> load(WallpaperResource resource) =>
      container.read(wallpaperAccentProvider.notifier).load(resource);

  setUp(() {
    home = Directory.systemTemp.createTempSync('denial-accent-');
    colors = {
      _red: const [Color(0xffa63e37), Color(0xff374ba6)],
      _gray: const [],
    };
    container = ProviderContainer(
      overrides: [
        startupEnvironmentProvider.overrideWithValue(
          StartupEnvironment({'XDG_STATE_HOME': home.path}),
        ),
        wallpaperSourcesProvider.overrideWithValue(const []),
        wallpaperStoreProvider.overrideWithValue(_MemoryStore()),
        initialWallpaperAssignmentProvider.overrideWithValue(
          WallpaperAssignment(all: _red),
        ),
        wallpaperAccentExtractorProvider.overrideWithValue(
          (resource) async =>
              colors[resource] ?? (throw Exception('out of memory')),
        ),
      ],
    );
  });
  tearDown(() {
    container.dispose();
    home.deleteSync(recursive: true);
  });

  test('a picture that cannot be decoded keeps the accent there was', () async {
    await load(_red);
    await load(_large);
    expect(shown().color, const Color(0xffa63e37));
    expect(shown().choices, colors[_red]);

    // It was not remembered as a picture without a color.
    colors[_large] = const [Color(0xff37a63e)];
    await load(_large);
    expect(shown().color, const Color(0xff37a63e));
  });

  test('a picture without a color gives the brand accent', () async {
    await load(_red);
    await load(_gray);
    expect(shown(), WallpaperAccent.resolvedFallback);
  });

  test('a start shows the saved accent until a picture is decoded', () async {
    File('${home.path}/denial/accent-color-v1')
      ..createSync(recursive: true)
      ..writeAsBytesSync([...'DENACNT'.codeUnits, 0, 1, 0xa6, 0x3e, 0x37]);
    const saved = WallpaperAccent(Color(0xffa63e37), isResolved: false);
    expect(shown(), saved);
    await load(_large);
    expect(shown(), saved);
    await load(_red);
    expect(shown().isResolved, isTrue);
  });
}
