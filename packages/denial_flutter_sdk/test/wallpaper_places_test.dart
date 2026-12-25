import 'dart:io';

import 'package:denial_flutter_sdk/settings.dart';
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

  @override
  Future<void> write(WallpaperAssignment assignment) async {}
}

class _MemorySettings implements SettingsStore {
  @override
  Future<ShellSettings?> read() async => const ShellSettings();

  @override
  Future<void> write(ShellSettings settings) async {}
}

const _home = WallpaperResource.file('/home.png');
const _next = WallpaperResource.file('/next.png');

final _candidate = WallpaperCandidate(
  id: 'next',
  providerId: 'test',
  label: 'next',
  previewUri: Uri.parse('asset:test'),
  width: 0,
  height: 0,
);

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  late ProviderContainer container;
  late WallpaperController controller;
  ShellLockScreenSettings lock() =>
      container.read(shellSettingsProvider).lockScreen;
  WallpaperExperienceState state() =>
      container.read(wallpaperControllerProvider);
  LockWallpaper shown() => lockWallpaper(lock(), state().assignment, null);
  void open() => controller.openSelector(
    targetPixelSize: const Size(1080, 2400),
    offerPlaces: true,
  );
  void commit(WallpaperPlace? place) => controller.commitCandidate(
    _candidate,
    _next,
    revealOriginFraction: Offset.zero,
    place: place,
  );

  setUp(() async {
    container = ProviderContainer(
      overrides: [
        settingsStoreProvider.overrideWithValue(_MemorySettings()),
        wallpaperSourcesProvider.overrideWithValue(const []),
        wallpaperStoreProvider.overrideWithValue(_MemoryStore()),
        initialWallpaperAssignmentProvider.overrideWithValue(
          WallpaperAssignment(
            all: _home,
            spanAlignment: const WallpaperSpanAlignment.precise(x: 0.5, y: 0),
            zoom: 2,
          ),
        ),
      ],
    );
    container.read(shellSettingsProvider);
    await Future<void>.delayed(Duration.zero);
    controller = container.read(wallpaperControllerProvider.notifier);
  });
  tearDown(() => container.dispose());

  test('the picker starts with both only while the lock screen follows', () {
    open();
    expect(state().place, WallpaperPlace.both);
    commit(WallpaperPlace.lock);
    open();
    expect(state().place, WallpaperPlace.home);
    controller.openSelector(targetPixelSize: const Size(1920, 1080));
    expect(state().place, isNull);
  });

  test('a picture for the lock screen leaves home alone', () {
    open();
    commit(WallpaperPlace.lock);
    expect(state().assignment.all, _home);
    expect(shown().resource, _next);
    expect(shown().zoom, 1);
  });

  test('a picture for home alone leaves the lock screen as it was', () {
    open();
    final before = shown();
    commit(WallpaperPlace.home);
    expect(state().assignment.all, _next);
    expect(before.resource, _home);
    expect(shown(), (
      resource: before.resource,
      own: true,
      alignment: before.alignment,
      zoom: before.zoom,
    ));
  });

  test('both makes the lock screen follow home, same picture or not', () {
    open();
    commit(WallpaperPlace.lock);
    commit(WallpaperPlace.both);
    expect(lock().wallpaper, isEmpty);
    expect(shown().resource, _next);

    commit(WallpaperPlace.lock);
    expect(lock().wallpaper, isNotEmpty);
    commit(WallpaperPlace.both);
    expect(lock().wallpaper, isEmpty);
  });

  test('without places the lock screen keeps following', () {
    controller.openSelector(targetPixelSize: const Size(1920, 1080));
    commit(null);
    expect(lock().wallpaper, isEmpty);
    expect(shown().resource, _next);
  });

  test('on the lock screen the picker moves and darkens its picture', () {
    open();
    commit(WallpaperPlace.lock);
    controller
      ..selectPlace(WallpaperPlace.lock)
      ..commitSpanAlignment(const WallpaperSpanAlignment.precise(x: -1, y: 0.5))
      ..commitDarkness(0.5);
    expect(shown().alignment, const Alignment(-1, 0.5));
    expect(lock().dimAmount, 0.5);
    expect(state().assignment.spanAlignment.x, 0.5);
    expect(state().assignment.allDarkness, 0);
    final picker = container.read(wallpaperPickerPictureProvider);
    expect(picker.picture, shown());
    expect(picker.darkness, 0.5);
  });

  test('touching the position without moving it pins nothing', () {
    open();
    controller
      ..selectPlace(WallpaperPlace.lock)
      ..commitSpanAlignment(state().assignment.spanAlignment);
    expect(lock().wallpaper, isEmpty);
  });
}
