import 'package:dbus/dbus.dart';
import 'package:test/test.dart';

import 'package:denial_flutter_sdk/src/services/mpris_playback_protocol.dart';
import 'package:denial_sdk/system.dart' show MprisPlaybackState;

void main() {
  final now = DateTime.utc(2026);

  Duration? lengthOf(DBusValue length) => parseMprisPlaybackState(
    'org.mpris.MediaPlayer2.test',
    {
      'PlaybackStatus': const DBusString('Paused'),
      'Metadata': DBusDict.stringVariant({'mpris:length': length}),
    },
    const {},
    now,
  )?.length;

  test('reads length sent as any integer or floating type', () {
    const micros = 180000000;
    for (final value in <DBusValue>[
      const DBusInt64(micros),
      const DBusUint64(micros),
      const DBusInt32(micros),
      const DBusUint32(micros),
      const DBusDouble(180000000.4),
    ]) {
      expect(
        lengthOf(value),
        const Duration(microseconds: micros),
        reason: value.signature.value,
      );
    }
  });

  test('reads position sent as int32', () {
    final state = parseMprisPlaybackState(
      'org.mpris.MediaPlayer2.test',
      {
        'PlaybackStatus': const DBusString('Paused'),
        'Metadata': DBusDict.stringVariant({
          'mpris:length': const DBusInt64(180000000),
        }),
        'Position': const DBusInt32(42000000),
      },
      const {},
      now,
    );
    expect(state?.position, const Duration(seconds: 42));
  });

  test('a non-finite or out of range double stays in range', () {
    expect(lengthOf(const DBusDouble(double.nan)), Duration.zero);
    expect(
      lengthOf(const DBusDouble(double.infinity)),
      const Duration(days: 7),
    );
    expect(lengthOf(const DBusDouble(-5)), Duration.zero);
  });

  MprisPlaybackState? parse(
    Map<String, DBusValue> metadata, {
    Map<String, DBusValue> player = const {},
    Map<String, DBusValue> root = const {},
  }) => parseMprisPlaybackState(
    'org.mpris.MediaPlayer2.test',
    {
      'PlaybackStatus': const DBusString('Playing'),
      'Metadata': DBusDict.stringVariant({
        'mpris:length': const DBusInt64(180000000),
        ...metadata,
      }),
      ...player,
    },
    root,
    now,
  );

  test('a seekable track has its ID, a length and CanSeek', () {
    final state = parse(
      {'mpris:trackid': DBusObjectPath('/org/droidloom/track/3')},
      player: {'CanSeek': const DBusBoolean(true)},
      root: {
        'CanRaise': const DBusBoolean(true),
        'DesktopEntry': const DBusString('droidloom-com.example.music'),
      },
    )!;
    expect(state.trackId, '/org/droidloom/track/3');
    expect(state.seekable, isTrue);
    expect(state.canRaise, isTrue);
    expect(state.desktopEntry, 'droidloom-com.example.music');
  });

  test('a track ID sent as a string is checked as an object path', () {
    expect(
      parse({'mpris:trackid': const DBusString('/org/example/1')})!.trackId,
      '/org/example/1',
    );
    expect(
      parse({'mpris:trackid': const DBusString('not a path')})!.trackId,
      '',
    );
    expect(
      parse({
        'mpris:trackid': DBusObjectPath(
          '/org/mpris/MediaPlayer2/TrackList/NoTrack',
        ),
      })!.trackId,
      '',
    );
  });

  test('without a track ID or CanSeek the position stays put', () {
    expect(parse(const {})!.seekable, isFalse);
    expect(parse({'mpris:trackid': DBusObjectPath('/t/1')})!.seekable, isFalse);
  });

  test('a desktop entry names a file', () {
    String entry(String value) => parse(
      const {},
      root: {'DesktopEntry': DBusString(value)},
    )!.desktopEntry;
    expect(entry('org.example.Player.desktop'), 'org.example.Player');
    expect(entry('../evil'), '');
    expect(entry('a\u0000b'), '');
  });

  test('CanSeek and a new track ID change the state', () {
    final state = parse(
      {'mpris:trackid': DBusObjectPath('/t/1')},
      player: {'CanSeek': const DBusBoolean(true)},
    )!;
    final next = applyMprisPlayerProperties(state, {
      'Metadata': DBusDict.stringVariant({
        'mpris:length': const DBusInt64(200000000),
        'mpris:trackid': DBusObjectPath('/t/2'),
      }),
    }, now)!;
    expect(next.trackId, '/t/2');
    expect(next.canSeek, isTrue);
    final unseekable = applyMprisPlayerProperties(next, {
      'CanSeek': const DBusBoolean(false),
    }, now)!;
    expect(unseekable.seekable, isFalse);
  });
}
