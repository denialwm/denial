import 'package:denial_sdk/system.dart';

/// A presentation key only. Droidloom assigns another MPRIS track ID when
/// the album arrives after the title and artist. Keep the real ID for seeks.
typedef MediaTileTrack = (
  String service,
  String id,
  String title,
  String artist,
);

MediaTileTrack mediaTileTrack(MprisPlaybackState playback) {
  final hasTitle =
      playback.title.isNotEmpty && playback.title != playback.identity;
  return (
    playback.serviceName,
    hasTitle ? '' : playback.trackId,
    playback.title,
    playback.artistLabel,
  );
}

/// Keep the displayed cover until its replacement is decoded. Only the newest
/// request may follow an in-flight slide, even if older loads finish later.
class MediaTileArtwork<T extends Object> {
  MediaTileArtwork(this._show);

  final Future<void> Function(T? from, T? to, int direction) _show;
  int _request = 0;
  MediaTileTrack? _track;
  T? _cover;
  Future<void>? _animation;

  Future<void> update(
    MediaTileTrack track,
    bool reverse,
    Future<T?> Function() load,
  ) async {
    final request = ++_request;
    final cover = await load();
    if (request != _request) return;

    // A player can announce the song before it has an artwork URL. Allow
    // that gap to close without sliding a music note between two covers.
    if (cover == null && _cover != null) {
      await Future<void>.delayed(const Duration(milliseconds: 380));
      if (request != _request) return;
    }
    await _animation;
    if (request != _request) return;

    final from = _cover;
    // The first event for a new song may still point at the previous cover.
    // Save the slide for the first image that actually changes.
    if (from == cover) return;
    final slide = _track != null && _track != track;
    _track = track;
    _cover = cover;
    _animation = _show(from, cover, slide ? (reverse ? -1 : 1) : 0);
  }

  void dispose() {
    _request++;
  }
}
