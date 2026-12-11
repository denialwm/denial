import 'dart:async';

import 'package:denial_desktop/src/state/media_tile_artwork.dart';
import 'package:denial_sdk/system.dart';
import 'package:test/test.dart';

MediaTileTrack track(String id, {String title = 'Song', String url = ''}) =>
    mediaTileTrack(
      MprisPlaybackState(
        serviceName: 'player',
        identity: 'Player',
        trackId: id,
        title: title,
        artists: const ['Artist'],
        album: '',
        artUrl: url,
        length: Duration.zero,
        position: Duration.zero,
        observedAt: DateTime(2026),
        status: MprisPlaybackStatus.playing,
        canGoNext: true,
        canGoPrevious: true,
        canPlay: true,
        canPause: true,
      ),
    );

void main() {
  test('track identity ignores artwork and prefers a player track ID', () {
    expect(track('/1'), track('/1', title: 'Updated', url: 'file:///new.jpg'));
    expect(track('/1'), isNot(track('/2')));
    expect(track(''), track('', url: 'file:///new.jpg'));
    expect(track(''), isNot(track('', title: 'Next song')));
  });

  final changes = <(String?, String?, int)>[];
  late MediaTileArtwork<String> artwork;
  setUp(() async {
    changes.clear();
    artwork = MediaTileArtwork((from, to, direction) async {
      changes.add((from, to, direction));
    });
    await artwork.update(track('/1'), false, () async => 'one');
    changes.clear();
  });

  test(
    'previous slides once when metadata arrives ahead of the cover',
    () async {
      final missing = artwork.update(track('/2'), true, () async => null);
      await Future<void>.delayed(Duration.zero);
      expect(changes, isEmpty);
      await artwork.update(track('/2'), true, () async => 'two');
      await artwork.update(track('/2'), true, () async => 'two-hd');
      await missing;
      expect(changes, [('one', 'two', -1), ('two', 'two-hd', 0)]);
    },
  );

  test('an unchanged URL keeps the slide for the actual new cover', () async {
    await artwork.update(track('/2'), false, () async => 'one');
    await artwork.update(track('/2'), false, () async => 'two');
    expect(changes, [('one', 'two', 1)]);
  });

  test(
    'a skipped cover finishing late cannot overwrite the newest song',
    () async {
      final slow = Completer<String>();
      final skipped = artwork.update(track('/2'), false, () => slow.future);
      await artwork.update(track('/3'), false, () async => 'three');
      slow.complete('two');
      await skipped;
      expect(changes, [('one', 'three', 1)]);
    },
  );

  test('only the last request follows a slide already in progress', () async {
    final slide = Completer<void>();
    artwork = MediaTileArtwork((from, to, direction) {
      changes.add((from, to, direction));
      return slide.future;
    });
    await artwork.update(track('/1'), false, () async => 'one');
    final skipped = artwork.update(track('/2'), false, () async => 'two');
    final last = artwork.update(track('/3'), true, () async => 'three');
    await Future<void>.delayed(Duration.zero);
    expect(changes, [(null, 'one', 0)]);
    slide.complete();
    await Future.wait([skipped, last]);
    expect(changes, [(null, 'one', 0), ('one', 'three', -1)]);
  });

  test('closing the tile discards a pending decode', () async {
    final loading = artwork.update(track('/2'), false, () async => 'two');
    artwork.dispose();
    await loading;
    expect(changes, isEmpty);
  });
}
