import 'dart:async';
import 'dart:io';
import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:denial_flutter_sdk/theme.dart' show WallpaperAccent;
import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:path/path.dart' as p;

import '../../launcher/launcher_providers.dart';
import '../../launcher/runtime_paths.dart';
import '../../models/display_layout.dart';
import '../../settings/settings_controller.dart';
import '../../settings/shell_settings.dart';
import '../../state/display_layout.dart';
import '../../state/notifier_lifecycle.dart';

import 'package:denial_flutter_sdk/shell_theme.dart';

import '../wallpaper.dart';
import '../widgets/wallpaper_image.dart';
import 'wallpaper_controller.dart';

export 'package:denial_flutter_sdk/theme.dart' show WallpaperAccent;

/// The output whose wallpaper colors the shell chrome: the system bar's,
/// because that is where the themed chrome lives.
DisplayOutput? _accentOutput(DisplayLayout? layout) =>
    layout?.systemBarOutput ?? layout?.mainOutput;

/// The wallpaper resource whose colors theme the shell chrome, or null until
/// the display layout names the output that shows it.
final _accentSourceWallpaperProvider = Provider<WallpaperResource?>((ref) {
  final assignment = ref.watch(
    wallpaperControllerProvider.select((state) => state.assignment),
  );
  final outputName = ref.watch(
    displayLayoutProvider.select((layout) => _accentOutput(layout)?.name),
  );
  return outputName == null ? null : assignment.forOutput(outputName);
});

/// The size [_accentOutput] decodes its wallpaper at.
Size _accentDecodeSize(Ref ref) {
  final output = _accentOutput(ref.read(displayLayoutProvider));
  if (output == null) {
    return Size.zero;
  }
  final assignment = ref.read(wallpaperControllerProvider).assignment;
  return wallpaperDecodeSize(
    output.pixelSize,
    assignment.zoomForOutput(output.name),
  );
}

/// The colors a wallpaper offers as the accent, its own first; empty for an
/// effectively monochrome one.
typedef WallpaperAccentExtractor = Future<List<Color>> Function(
  WallpaperResource resource,
);

final wallpaperAccentExtractorProvider = Provider<WallpaperAccentExtractor>(
  (ref) =>
      (resource) => _extractFromResource(resource, _accentDecodeSize(ref)),
);

final wallpaperAccentProvider =
    NotifierProvider<WallpaperAccentController, WallpaperAccent>(
      WallpaperAccentController.new,
    );

/// Effective shell accent after applying the user's source preference.
///
/// Wallpaper extraction remains independently cached so toggling between a
/// custom color and the wallpaper never decodes the image again. The color
/// picked among the wallpaper's counts only while the wallpaper offers it, so
/// a new wallpaper starts with its own.
final shellAccentProvider = Provider<WallpaperAccent>((ref) {
  final appearance = ref.watch(
    shellSettingsProvider.select((settings) => settings.appearance),
  );
  if (appearance.accentSource == ShellAccentSource.custom) {
    return WallpaperAccent(appearance.customAccentColor);
  }
  final accent = ref.watch(wallpaperAccentProvider);
  final picked = appearance.wallpaperAccentColor;
  if (picked != null) {
    for (final choice in accent.choices) {
      if (_sameChoice(choice, picked)) {
        return WallpaperAccent(choice, choices: accent.choices);
      }
    }
  }
  return accent;
});

/// Whether [a] and [b] are one color of the same picture, which comes out
/// slightly different when it is decoded for another zoom or screen.
bool _sameChoice(Color a, Color b) {
  bool near(double x, double y) => (x - y).abs() < 4.5 / 255.0;
  return near(a.r, b.r) && near(a.g, b.g) && near(a.b, b.b);
}

class WallpaperAccentController extends Notifier<WallpaperAccent>
    with NotifierLifecycle<WallpaperAccent> {
  @override
  WallpaperAccent build() {
    _extract = ref.watch(wallpaperAccentExtractorProvider);
    _cache.clear();
    _loadGeneration = 0;
    _buildGeneration = beginBuildGeneration();
    final generation = _buildGeneration;
    ref.listen<WallpaperResource?>(_accentSourceWallpaperProvider, (
      previous,
      next,
    ) {
      if (next != null && isBuildGenerationActive(generation)) {
        unawaited(_load(next, generation));
      }
    }, fireImmediately: true);
    final saved = _savedAccent(ref.watch(runtimePathsProvider));
    return saved == null
        ? WallpaperAccent.fallback
        : WallpaperAccent(saved, isResolved: false);
  }

  static const int _maxCacheEntries = 8;

  late WallpaperAccentExtractor _extract;
  final Map<String, WallpaperAccent> _cache = <String, WallpaperAccent>{};
  late int _buildGeneration;
  int _loadGeneration = 0;

  Future<void> load(WallpaperResource resource) =>
      _load(resource, _buildGeneration);

  Future<void> _load(WallpaperResource resource, int buildGeneration) async {
    final key = resource.persistenceValue;
    final generation = ++_loadGeneration;
    final cached = _cache[key];
    if (cached != null) {
      state = cached;
      return;
    }
    final List<Color> colors;
    try {
      colors = await _extract(resource);
    } on Object catch (error) {
      // A picture that could not be read says nothing about its color: the
      // accent there is stays, and the next load reads the picture again.
      debugPrint('wallpaper accent: could not read $key: $error');
      return;
    }
    if (!isBuildGenerationActive(buildGeneration) ||
        generation != _loadGeneration) {
      return;
    }
    final accent = colors.isEmpty
        ? WallpaperAccent.resolvedFallback
        : WallpaperAccent(colors.first, choices: colors);
    if (_cache.length >= _maxCacheEntries) {
      _cache.remove(_cache.keys.first);
    }
    _cache[key] = accent;
    state = accent;
  }
}

/// The accent deniald saved last (`ACCENT_STATE_FILE` in its portal_ipc.rs),
/// or null: eight bytes of magic, a version, then red, green and blue.
Color? _savedAccent(RuntimePaths paths) {
  const header = <int>[0x44, 0x45, 0x4e, 0x41, 0x43, 0x4e, 0x54, 0, 1];
  try {
    final bytes = File(p.join(paths.stateHome, 'denial', 'accent-color-v1'))
        .readAsBytesSync();
    if (bytes.length != 12 || !listEquals(bytes.sublist(0, 9), header)) {
      return null;
    }
    return Color.fromARGB(0xff, bytes[9], bytes[10], bytes[11]);
  } on FileSystemException {
    return null;
  }
}

/// Reads the colors from the picture the screen itself decodes at
/// [decodeSize]. A decode takes the whole picture's size in memory the GPU
/// reads, and some cards have no room there for a large one twice.
Future<List<Color>> _extractFromResource(
  WallpaperResource resource,
  Size decodeSize,
) async {
  final provider = wallpaperImageProvider(
    resource,
    targetPixelSize: decodeSize,
  );
  final decoded = Completer<ImageInfo>();
  final listener = ImageStreamListener(
    (image, synchronousCall) {
      if (decoded.isCompleted) {
        image.dispose();
      } else {
        decoded.complete(image);
      }
    },
    onError: (error, stackTrace) {
      if (!decoded.isCompleted) {
        decoded.completeError(error, stackTrace);
      }
    },
  );
  final lease = WallpaperImageCacheLease(provider, ImageConfiguration.empty);
  final stream = provider.resolve(ImageConfiguration.empty)
    ..addListener(listener);
  final ImageInfo picture;
  try {
    picture = await decoded.future;
  } finally {
    stream.removeListener(listener);
    lease.release();
  }
  try {
    return await extractWallpaperAccents(picture.image);
  } finally {
    picture.dispose();
  }
}

/// Draws [picture] at thumbnail size and returns its [vibrantColors].
Future<List<Color>> extractWallpaperAccents(ui.Image picture) async {
  final width = math.min(64, picture.width);
  final height = math.max(1, (picture.height * width / picture.width).round());
  final recorder = ui.PictureRecorder();
  Canvas(recorder).drawImageRect(
    picture,
    Offset.zero & Size(picture.width.toDouble(), picture.height.toDouble()),
    Offset.zero & Size(width.toDouble(), height.toDouble()),
    // Averages the pixels each one stands for instead of picking one.
    Paint()..filterQuality = FilterQuality.medium,
  );
  final drawing = recorder.endRecording();
  final ui.Image thumbnail;
  try {
    thumbnail = await drawing.toImage(width, height);
  } finally {
    drawing.dispose();
  }
  try {
    final data = await thumbnail.toByteData(format: ui.ImageByteFormat.rawRgba);
    return vibrantColors(data!);
  } finally {
    thumbnail.dispose();
  }
}

/// The most colors a wallpaper offers.
const int _maxVibrantColors = 6;

/// Hues closer than this, in degrees, look like one color side by side.
const double _minHueGap = 30.0;

/// Scores 15-degree hue buckets by chroma-weighted frequency over raw RGBA
/// pixels and rebuilds the strongest ones as canonical seeds, the strongest
/// first; a bucket whose hue is close to a stronger one's adds none. The fixed
/// seed tone is not rendered directly; [ShellAccentPalette] chooses suitable
/// role tones for the active brightness. Near-gray and near-black pixels carry
/// no vote; when nothing votes the image has no usable accent.
@visibleForTesting
List<Color> vibrantColors(ByteData rgba) {
  const bucketCount = 24;
  const bucketDegrees = 360.0 / bucketCount;
  final weights = Float64List(bucketCount);
  final hueSin = Float64List(bucketCount);
  final hueCos = Float64List(bucketCount);
  final saturations = Float64List(bucketCount);

  final pixelCount = rgba.lengthInBytes ~/ 4;
  for (var index = 0; index < pixelCount; index += 1) {
    final offset = index * 4;
    final r = rgba.getUint8(offset) / 255.0;
    final g = rgba.getUint8(offset + 1) / 255.0;
    final b = rgba.getUint8(offset + 2) / 255.0;
    final high = math.max(r, math.max(g, b));
    final low = math.min(r, math.min(g, b));
    final chroma = high - low;
    final saturation = high == 0.0 ? 0.0 : chroma / high;
    if (saturation < 0.15 || high < 0.12) {
      continue;
    }

    var hue = 0.0;
    if (chroma > 0.0) {
      if (high == r) {
        hue = 60.0 * (((g - b) / chroma) % 6.0);
      } else if (high == g) {
        hue = 60.0 * (((b - r) / chroma) + 2.0);
      } else {
        hue = 60.0 * (((r - g) / chroma) + 4.0);
      }
    }
    if (hue < 0.0) {
      hue += 360.0;
    }

    final weight = saturation * saturation * high;
    final bucket = (hue / bucketDegrees).floor() % bucketCount;
    final radians = hue * math.pi / 180.0;
    weights[bucket] += weight;
    hueSin[bucket] += math.sin(radians) * weight;
    hueCos[bucket] += math.cos(radians) * weight;
    saturations[bucket] += saturation * weight;
  }

  // A vibrant accent needs a real constituency; a handful of stray colored
  // pixels in a gray image must not theme the whole shell.
  final ranked =
      <int>[
        for (var bucket = 0; bucket < bucketCount; bucket += 1)
          if (weights[bucket] > 0.0 && weights[bucket] >= pixelCount * 0.002)
            bucket,
      ]..sort((a, b) {
        final byWeight = weights[b].compareTo(weights[a]);
        return byWeight != 0 ? byWeight : a.compareTo(b);
      });

  final seeds = <HSVColor>[];
  for (final bucket in ranked) {
    var hue = math.atan2(hueSin[bucket], hueCos[bucket]) * 180.0 / math.pi;
    if (hue < 0.0) {
      hue += 360.0;
    }
    if (seeds.any((seed) => _hueGap(seed.hue, hue) < _minHueGap)) {
      continue;
    }
    final saturation = (saturations[bucket] / weights[bucket])
        // Keep a small quantization margin: HSVColor.toColor() rounds channels,
        // which can otherwise reconstruct just above the canonical 0.75 cap.
        .clamp(0.35, 0.74)
        .toDouble();
    seeds.add(HSVColor.fromAHSV(1.0, hue, saturation, 0.65));
    if (seeds.length == _maxVibrantColors) {
      break;
    }
  }
  return <Color>[for (final seed in seeds) seed.toColor()];
}

double _hueGap(double a, double b) {
  final gap = (a - b).abs();
  return math.min(gap, 360.0 - gap);
}
