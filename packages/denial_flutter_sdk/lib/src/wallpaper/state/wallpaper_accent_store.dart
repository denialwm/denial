import 'dart:convert';
import 'dart:io';
import 'dart:ui' show Color;

import 'package:flutter/foundation.dart' show listEquals;
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../launcher/launcher_providers.dart';
import '../../launcher/runtime_paths.dart';

final wallpaperAccentStoreProvider = Provider<WallpaperAccentStore>(
  (ref) => WallpaperAccentStore(ref.watch(runtimePathsProvider)),
);

/// Keeps the colors the wallpaper offers as the accent in the state folder,
/// beside the accent deniald keeps there, for Settings to show.
class WallpaperAccentStore {
  WallpaperAccentStore(this._paths);

  final RuntimePaths _paths;
  List<Color>? _written;
  Future<void> _writeQueue = Future<void>.value();

  /// Writes [colors], ARGB as the settings keep colors, unless they are what
  /// was written last.
  Future<void> write(List<Color> colors) {
    if (!listEquals(colors, _written)) {
      _written = colors;
      _writeQueue = _writeQueue.then((_) => _write(colors));
    }
    return _writeQueue;
  }

  Future<void> _write(List<Color> colors) async {
    try {
      final file = await _paths.wallpaperAccentsFile();
      final temporary = File('${file.path}.tmp');
      final payload = jsonEncode(<String, Object>{
        'version': 1,
        'colors': <int>[for (final color in colors) color.toARGB32()],
      });
      await temporary.writeAsString('$payload\n', flush: true);
      await temporary.rename(file.path);
    } on FileSystemException {
      // The accent itself does not need the file; Settings offers no colors.
    }
  }
}
