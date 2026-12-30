/// Drawing an application's icon again in a chosen shape and colors, on plain
/// pixels so another isolate can do it.
library;

import 'dart:math' as math;
import 'dart:typed_data';

enum IconShape {
  circle,
  squircle,
  rounded,
  square,
  teardrop,
  hexagon,
  flower,
  cookie;

  /// Whether the shape, two units across and centered on the origin, holds a
  /// point. y points down.
  bool holds(double x, double y) {
    final ax = x.abs();
    final ay = y.abs();
    return switch (this) {
      circle => x * x + y * y <= 1,
      squircle => ax * ax * ax * ax + ay * ay * ay * ay <= 1,
      rounded => _box(ax, ay, 0.46),
      square => _box(ax, ay, 0.16),
      teardrop => x > 0 && y > 0 ? _box(ax, ay, 0.22) : x * x + y * y <= 1,
      hexagon => _hexagon(ax, ay),
      flower => _wavy(x, y, petals: 8, depth: 0.075),
      cookie => _wavy(x, y, petals: 12, depth: 0.035),
    };
  }

  static bool _box(double ax, double ay, double corner) {
    final dx = ax - 1 + corner;
    final dy = ay - 1 + corner;
    if (dx <= 0 || dy <= 0) return ax <= 1 && ay <= 1;
    return dx * dx + dy * dy <= corner * corner;
  }

  /// Points up, with rounded corners.
  static bool _hexagon(double ax, double ay) {
    const corner = 0.16;
    const slope = 0.8660254037844386;
    const side = (1 - corner) * slope;
    // How far the point is from a hexagon with sharp corners inside this one.
    final over = 2 * math.min(0.5 * ax - slope * ay, 0.0);
    var along = ay + slope * over;
    final out = ax - 0.5 * over - side;
    along -= along.clamp(-side / slope / 2, side / slope / 2);
    return out <= 0 || along * along + out * out <= corner * corner;
  }

  static bool _wavy(
    double x,
    double y, {
    required int petals,
    required double depth,
  }) {
    final edge = 1 - depth + depth * math.cos(petals * math.atan2(y, x));
    return x * x + y * y <= edge * edge;
  }
}

enum IconColors { accent, tinted, gray, glass }

/// What [restyleIcon] makes of an icon. Colors are 0xAARRGGBB, and 0 where
/// [colors] does not use them, so a new highlight leaves such icons alone.
final class IconStyle {
  const IconStyle({
    this.shape,
    this.colors,
    required this.plate,
    required this.glyph,
    required this.tint,
    required this.purple,
    required this.lavender,
  });

  /// Null keeps the icon's own outline.
  final IconShape? shape;

  /// Null keeps the icon's own colors.
  final IconColors? colors;

  /// The highlight's pair for [IconColors.accent].
  final int plate;
  final int glyph;

  /// The highlight itself, for [IconColors.tinted].
  final int tint;

  /// What takes the place of the strong purple and of the lavender in an icon of
  /// Denial's own apps. The dark icons have no strong purple: 0.
  final int purple;
  final int lavender;

  @override
  bool operator ==(Object other) =>
      other is IconStyle &&
      other.shape == shape &&
      other.colors == colors &&
      other.plate == plate &&
      other.glyph == glyph &&
      other.tint == tint &&
      other.purple == purple &&
      other.lavender == lavender;

  @override
  int get hashCode =>
      Object.hash(shape, colors, plate, glyph, tint, purple, lavender);
}

/// Draws an icon of [side] by [side] pixels again in [style]. Pixels are RGBA
/// with the color multiplied by alpha, before and after.
Uint8List restyleIcon(Uint8List pixels, int side, IconStyle style) {
  final icon = Float32List(side * side * 4);
  for (var i = 0; i < icon.length; i++) {
    icon[i] = pixels[i] / 255;
  }
  if (style.purple != 0) {
    _replacePurples(icon, _Rgba(style.purple), _Rgba(style.lavender));
  } else if (style.lavender != 0) {
    _replaceLavender(icon, _Rgba(style.lavender));
  }
  if (style.shape == null && style.colors == null) return _bytes(icon);
  final art = _Art.of(icon, side);
  if (art == null) return pixels;
  final Float32List drawn;
  switch (style.colors) {
    case IconColors.accent:
      drawn = art.twoColors(_Rgba(style.plate), _Rgba(style.glyph));
    case IconColors.glass:
      drawn = art.twoColors(const _Rgba(0x38FFFFFF), const _Rgba(0xFFFFFFFF));
    case final colors:
      drawn = style.shape == null ? icon : art.tile;
      if (colors != null) {
        _recolor(drawn, colors == IconColors.tinted ? _Rgba(style.tint) : null);
      }
      if (style.shape == null) return _bytes(drawn);
  }
  _cut(drawn, side, style.shape ?? IconShape.rounded);
  return _bytes(drawn);
}

/// An icon taken apart.
final class _Art {
  _Art._(this.side, this.tile, this._glyph);

  /// Null when the icon shows nothing.
  static _Art? of(Float32List icon, int side) {
    var left = side, top = side, right = 0, bottom = 0;
    for (var y = 0; y < side; y++) {
      for (var x = 0; x < side; x++) {
        if (icon[(y * side + x) * 4 + 3] < 0.16) continue;
        left = math.min(left, x);
        right = math.max(right, x + 1);
        top = math.min(top, y);
        bottom = math.max(bottom, y + 1);
      }
    }
    final width = right - left;
    final height = bottom - top;
    if (width <= 0 || height <= 0) return null;
    var solid = 0;
    for (var y = top; y < bottom; y++) {
      for (var x = left; x < right; x++) {
        if (icon[(y * side + x) * 4 + 3] > 0.9) solid++;
      }
    }
    // A picture on a plate, as phones have them, fills an even square but for
    // its corners. Anything else is a thing on its own.
    final onPlate =
        math.min(width, height) >= 0.94 * math.max(width, height) &&
        solid >= 0.74 * width * height;
    final box = _Box(left, top, width, height);
    return onPlate
        ? _Art._plated(icon, side, box)
        : _Art._free(icon, side, box);
  }

  static _Art _plated(Float32List icon, int side, _Box box) {
    final tile = _resample(icon, 4, side, box, 0, 0, side, side);
    _fillCorners(tile, side);
    final plate = _Plate.under(tile, side);
    if (plate != null) {
      final glyph = _centered(plate.lift(tile, side), side);
      if (glyph != null) return _Art._(side, tile, glyph);
    }
    // No glyph to lift out, as in a photo: its light and dark in place of one.
    return _Art._(side, tile, _lightness(tile, figure: false));
  }

  static _Art _free(Float32List icon, int side, _Box box) {
    final glyph = _centered(_lightness(icon, figure: true), side)!;
    // The plate sets the picture off: light under dark and dark under light.
    final mean = _mean(icon);
    final light = _luminance(mean[0], mean[1], mean[2]) < 0.72;
    final tile = Float32List(side * side * 4);
    for (var i = 0; i < tile.length; i += 4) {
      for (var c = 0; c < 3; c++) {
        tile[i + c] = light ? 0.86 + 0.14 * mean[c] : 0.05 + 0.2 * mean[c];
      }
      tile[i + 3] = 1;
    }
    final size = side * 0.68;
    final scale = size / math.max(box.width, box.height);
    final width = (box.width * scale).round();
    final height = (box.height * scale).round();
    final art = _resample(
      icon,
      4,
      side,
      box,
      (side - width) ~/ 2,
      (side - height) ~/ 2,
      width,
      height,
    );
    for (var i = 0; i < tile.length; i += 4) {
      final under = 1 - art[i + 3];
      for (var c = 0; c < 3; c++) {
        tile[i + c] = art[i + c] + tile[i + c] * under;
      }
    }
    return _Art._(side, tile, glyph);
  }

  final int side;

  /// The icon as an opaque square, ready to be cut into any shape.
  final Float32List tile;

  /// How strongly each pixel belongs to what the icon shows.
  final Float32List _glyph;

  Float32List twoColors(_Rgba plate, _Rgba glyph) {
    final drawn = Float32List(side * side * 4);
    for (var i = 0; i < _glyph.length; i++) {
      final strength = _glyph[i];
      final alpha = plate.a + (glyph.a - plate.a) * strength;
      final over = glyph.a * strength;
      final under = plate.a * (1 - strength);
      drawn[i * 4] = glyph.r * over + plate.r * under;
      drawn[i * 4 + 1] = glyph.g * over + plate.g * under;
      drawn[i * 4 + 2] = glyph.b * over + plate.b * under;
      drawn[i * 4 + 3] = alpha;
    }
    return drawn;
  }
}

/// The even background of an icon, which may shade from top to bottom.
final class _Plate {
  _Plate(this._top, this._change);

  /// Null when the icon has none.
  static _Plate? under(Float32List tile, int side) {
    const points = 96;
    final rim = <(double, int)>[
      for (var i = 0; i < points; i++)
        () {
          final angle = 2 * math.pi * i / points;
          final x = (side * (0.5 + 0.46 * math.cos(angle))).floor();
          final y = (side * (0.5 + 0.46 * math.sin(angle))).floor();
          return (y / side, (y * side + x) * 4);
        }(),
    ];
    final middle = [
      for (var c = 0; c < 3; c++)
        ([for (final (_, at) in rim) tile[at + c]]..sort())[points ~/ 2],
    ];
    final even = [
      for (final point in rim)
        if (_far(tile, point.$2, middle) < 0.3) point,
    ];
    if (even.length < 0.6 * points) return null;
    var meanY = 0.0;
    final mean = [0.0, 0.0, 0.0];
    for (final (y, at) in even) {
      meanY += y / even.length;
      for (var c = 0; c < 3; c++) {
        mean[c] += tile[at + c] / even.length;
      }
    }
    var spread = 0.0;
    final change = [0.0, 0.0, 0.0];
    for (final (y, at) in even) {
      spread += (y - meanY) * (y - meanY);
      for (var c = 0; c < 3; c++) {
        change[c] += (y - meanY) * (tile[at + c] - mean[c]);
      }
    }
    for (var c = 0; c < 3; c++) {
      change[c] = spread == 0 ? 0 : change[c] / spread;
      mean[c] -= change[c] * meanY;
    }
    return _Plate(mean, change);
  }

  final List<double> _top;
  final List<double> _change;

  /// What stands out from the plate, faint things less than clear ones.
  Float32List lift(Float32List tile, int side) {
    final far = Float32List(side * side);
    final behind = [0.0, 0.0, 0.0];
    var most = 0.0;
    for (var y = 0; y < side; y++) {
      for (var c = 0; c < 3; c++) {
        behind[c] = _top[c] + _change[c] * y / side;
      }
      for (var x = 0; x < side; x++) {
        // Plates often have a line of light or shadow along their edge.
        if (!IconShape.squircle.holds(
          (x * 2 / side - 1) / 0.86,
          (y * 2 / side - 1) / 0.86,
        )) {
          continue;
        }
        final at = y * side + x;
        far[at] = _far(tile, at * 4, behind);
        most = math.max(most, far[at]);
      }
    }
    // A pale picture on a pale plate still has to show.
    final low = math.max(0.05, 0.22 * most);
    final high = math.max(low + 0.05, 0.62 * most);
    for (var i = 0; i < far.length; i++) {
      far[i] = _smooth((far[i] - low) / (high - low));
    }
    return far;
  }

  static double _far(Float32List tile, int at, List<double> color) {
    final r = tile[at] - color[0];
    final g = tile[at + 1] - color[1];
    final b = tile[at + 2] - color[2];
    return math.sqrt(r * r + g * g + b * b);
  }
}

final class _Box {
  const _Box(this.left, this.top, this.width, this.height);

  final int left;
  final int top;
  final int width;
  final int height;
}

final class _Rgba {
  const _Rgba(this._value);

  final int _value;

  double get a => (_value >> 24 & 0xFF) / 255;
  double get r => (_value >> 16 & 0xFF) / 255;
  double get g => (_value >> 8 & 0xFF) / 255;
  double get b => (_value & 0xFF) / 255;
}

double _luminance(double r, double g, double b) =>
    0.299 * r + 0.587 * g + 0.114 * b;

double _smooth(double value) {
  final t = value.clamp(0.0, 1.0);
  return t * t * (3 - 2 * t);
}

/// Carries the picture out to the corners a round plate leaves open.
void _fillCorners(Float32List tile, int side) {
  final picture = Float32List.fromList(tile);
  final middle = (side - 1) / 2;
  for (var y = 0; y < side; y++) {
    for (var x = 0; x < side; x++) {
      final at = (y * side + x) * 4;
      final open = 1 - tile[at + 3];
      if (open < 0.02) continue;
      final dx = middle - x;
      final dy = middle - y;
      final length = math.max(1.0, math.sqrt(dx * dx + dy * dy));
      // The picture's own edge may be darker or lighter: go a little past it.
      var steps = 0.0;
      while (steps < length &&
          picture[_along(x, y, dx, dy, steps / length, side) + 3] < 0.98) {
        steps += 1;
      }
      steps = math.min(length, steps + side * 0.03);
      final from = _along(x, y, dx, dy, steps / length, side);
      for (var c = 0; c < 4; c++) {
        tile[at + c] += picture[from + c] * open;
      }
    }
  }
  for (var i = 3; i < tile.length; i += 4) {
    tile[i] = 1;
  }
}

int _along(int x, int y, double dx, double dy, double share, int side) =>
    ((y + dy * share).round() * side + (x + dx * share).round()) * 4;

/// The light and dark of an icon, as large as it goes, and nothing where it is
/// transparent. A [figure] without a background keeps its outline: none of it
/// is faint, and most of it is clear, even when it is dark.
Float32List _lightness(Float32List icon, {required bool figure}) {
  final light = Float32List(icon.length ~/ 4);
  final shades = Int32List(256);
  var count = 0;
  for (var i = 0; i < light.length; i++) {
    final alpha = icon[i * 4 + 3];
    if (alpha < 0.02) continue;
    light[i] =
        (_luminance(icon[i * 4], icon[i * 4 + 1], icon[i * 4 + 2]) / alpha)
            .clamp(0.0, 1.0);
    if (alpha < 0.5) continue;
    shades[(light[i] * 255).round()]++;
    count++;
  }
  double shadeAt(double share) {
    var left = count * share;
    for (var shade = 0; shade < 256; shade++) {
      left -= shades[shade];
      if (left < 0) return shade / 255;
    }
    return 1;
  }

  final darkest = shadeAt(0.05);
  final lightest = shadeAt(0.95);
  final flat = lightest - darkest < 0.12;
  final dark = figure && shadeAt(0.5) < (darkest + lightest) / 2;
  for (var i = 0; i < light.length; i++) {
    final alpha = icon[i * 4 + 3];
    final share = flat
        ? 1.0
        : ((light[i] - darkest) / (lightest - darkest)).clamp(0.0, 1.0);
    light[i] =
        alpha * (figure ? 0.45 + 0.55 * (dark ? 1 - share : share) : share);
  }
  return light;
}

/// [glyph] in the middle of the icon at the size symbols have on a plate, or
/// null when there is too little of it to be one.
Float32List? _centered(Float32List glyph, int side) {
  var left = side, top = side, right = 0, bottom = 0;
  for (var y = 0; y < side; y++) {
    for (var x = 0; x < side; x++) {
      if (glyph[y * side + x] < 0.2) continue;
      left = math.min(left, x);
      right = math.max(right, x + 1);
      top = math.min(top, y);
      bottom = math.max(bottom, y + 1);
    }
  }
  final size = math.max(right - left, bottom - top);
  if (size < side * 0.12) return null;
  final scale = side * 0.56 / size;
  final width = math.max(1, ((right - left) * scale).round());
  final height = math.max(1, ((bottom - top) * scale).round());
  return _resample(
    glyph,
    1,
    side,
    _Box(left, top, right - left, bottom - top),
    (side - width) ~/ 2,
    (side - height) ~/ 2,
    width,
    height,
  );
}

/// The part of [source] in [from], drawn [width] by [height] at [left], [top]
/// in an otherwise empty picture of the same size.
Float32List _resample(
  Float32List source,
  int channels,
  int side,
  _Box from,
  int left,
  int top,
  int width,
  int height,
) {
  final drawn = Float32List(source.length);
  final stepX = from.width / width;
  final stepY = from.height / height;
  for (var y = 0; y < height; y++) {
    for (var x = 0; x < width; x++) {
      final to = ((top + y) * side + left + x) * channels;
      // Four samples a pixel, so making it smaller leaves no jagged edges.
      for (var sample = 0; sample < 4; sample++) {
        final fromX =
            from.left + (x + (sample.isEven ? 0.25 : 0.75)) * stepX - 0.5;
        final fromY = from.top + (y + (sample < 2 ? 0.25 : 0.75)) * stepY - 0.5;
        final x0 = fromX.floor();
        final y0 = fromY.floor();
        final shareX = fromX - x0;
        final shareY = fromY - y0;
        for (var corner = 0; corner < 4; corner++) {
          final px = x0 + (corner & 1);
          final py = y0 + (corner >> 1);
          if (px < from.left ||
              py < from.top ||
              px >= from.left + from.width ||
              py >= from.top + from.height) {
            continue;
          }
          final weight =
              0.25 *
              (corner.isEven ? 1 - shareX : shareX) *
              (corner < 2 ? 1 - shareY : shareY);
          final at = (py * side + px) * channels;
          for (var c = 0; c < channels; c++) {
            drawn[to + c] += source[at + c] * weight;
          }
        }
      }
    }
  }
  return drawn;
}

List<double> _mean(Float32List icon) {
  final sum = [0.0, 0.0, 0.0];
  var alpha = 0.0;
  for (var i = 0; i < icon.length; i += 4) {
    alpha += icon[i + 3];
    for (var c = 0; c < 3; c++) {
      sum[c] += icon[i + c];
    }
  }
  return [for (final channel in sum) alpha == 0 ? 0 : channel / alpha];
}

/// Shades of gray, or of [tint] from its dark to its light.
void _recolor(Float32List icon, _Rgba? tint) {
  for (var i = 0; i < icon.length; i += 4) {
    final alpha = icon[i + 3];
    if (alpha == 0) continue;
    final light = (_luminance(icon[i], icon[i + 1], icon[i + 2]) / alpha).clamp(
      0.0,
      1.0,
    );
    if (tint == null) {
      icon[i] = icon[i + 1] = icon[i + 2] = light * alpha;
      continue;
    }
    double shade(double color) => light < 0.5
        ? color * (0.18 + 0.82 * light * 2)
        : color + (1 - color) * (light * 2 - 1);
    icon[i] = shade(tint.r) * alpha;
    icon[i + 1] = shade(tint.g) * alpha;
    icon[i + 2] = shade(tint.b) * alpha;
  }
}

/// Puts [color] in place of the lavender in a dark icon of Denial's own set.
///
/// Such an icon is flat: white and lavender #C7B7FA on a tile of #1D1B27, so
/// each pixel is a mix of the three, and how much of it is lavender comes out
/// of its color. Edges stay as smooth as they are. An icon with any other color
/// in it is not of the set and stays as it is.
void _replaceLavender(Float32List icon, _Rgba color) {
  final shares = Float32List(icon.length ~/ 4);
  var lavender = 0;
  var foreign = 0;
  for (var i = 0; i < icon.length; i += 4) {
    final alpha = icon[i + 3];
    if (alpha == 0) continue;
    final green = icon[i + 1];
    // Counted in 255ths: from green to blue, white adds nothing, the tile 12
    // and lavender 67; the tile is as much as is missing to white in green,
    // 228, less the 72 missing in lavender.
    final missing = alpha - green;
    final share = (icon[i + 2] - green - missing * 12 / 228) * 255 / 63.2;
    final tile = (missing * 255 - share * 72) / 228;
    final red = (icon[i] - green) * 255;
    if ((red - tile * 2 - share * 16).abs() > 8 || share > 1.05) foreign++;
    if (share > 0.95) lavender++;
    shares[i ~/ 4] = share.clamp(0.0, 1.0);
  }
  if (lavender < shares.length / 200 || foreign > shares.length / 1000) return;
  for (var i = 0; i < icon.length; i += 4) {
    final share = shares[i ~/ 4];
    icon[i] += share * (color.r - 0xC7 / 255);
    icon[i + 1] += share * (color.g - 0xB7 / 255);
    icon[i + 2] += share * (color.b - 0xFA / 255);
  }
}

/// Puts [strong] in place of the strong purple and [pale] in place of the
/// lavender in a light icon of Denial's own set.
///
/// Such an icon is flat too: purple #8B6AD6, also in its shadow, and lavender
/// #C7B7FA on a white tile. What a pixel lacks to white is then so much of what
/// each of the two lacks, which the least squares over its three channels find.
void _replacePurples(Float32List icon, _Rgba strong, _Rgba pale) {
  // What the two lack to white, in 255ths, and their products.
  const purple = (116, 149, 41);
  const lavender = (56, 72, 5);
  const pp = 37338, pl = 17429, ll = 8345;
  const scale = 255 / (pp * ll - pl * pl);
  final shares = Float32List(icon.length ~/ 2);
  final pixels = icon.length ~/ 4;
  var purples = 0;
  var lavenders = 0;
  var foreign = 0;
  for (var i = 0; i < icon.length; i += 4) {
    final alpha = icon[i + 3];
    if (alpha == 0) continue;
    final red = alpha - icon[i];
    final green = alpha - icon[i + 1];
    final blue = alpha - icon[i + 2];
    final p = red * purple.$1 + green * purple.$2 + blue * purple.$3;
    final l = red * lavender.$1 + green * lavender.$2 + blue * lavender.$3;
    final inPurple = (p * ll - l * pl) * scale;
    final inLavender = (l * pp - p * pl) * scale;
    bool off(double lacks, int purple, int lavender) =>
        (lacks * 255 - inPurple * purple - inLavender * lavender).abs() > 8;
    if (off(red, purple.$1, lavender.$1) ||
        off(green, purple.$2, lavender.$2) ||
        off(blue, purple.$3, lavender.$3) ||
        inPurple < -0.15 ||
        inLavender < -0.15 ||
        inPurple + inLavender > 1.15) {
      foreign++;
    }
    if (inPurple > 0.9) purples++;
    if (inLavender > 0.9) lavenders++;
    shares[i ~/ 2] = inPurple.clamp(0.0, 1.0);
    shares[i ~/ 2 + 1] = inLavender.clamp(0.0, 1.0);
  }
  if (math.min(purples, lavenders) < pixels / 200 || foreign > pixels / 1000) {
    return;
  }
  for (var i = 0; i < icon.length; i += 4) {
    final alpha = icon[i + 3];
    final inPurple = shares[i ~/ 2];
    final inLavender = shares[i ~/ 2 + 1];
    double mix(double strong, double pale) =>
        alpha - inPurple * (1 - strong) - inLavender * (1 - pale);
    icon[i] = mix(strong.r, pale.r);
    icon[i + 1] = mix(strong.g, pale.g);
    icon[i + 2] = mix(strong.b, pale.b);
  }
}

/// Cuts [icon] into [shape] with smooth edges.
void _cut(Float32List icon, int side, IconShape shape) {
  double place(num pixel) => pixel * 2 / side - 1;
  final corners = Uint8List((side + 1) * (side + 1));
  for (var y = 0; y <= side; y++) {
    for (var x = 0; x <= side; x++) {
      if (shape.holds(place(x), place(y))) corners[y * (side + 1) + x] = 1;
    }
  }
  for (var y = 0; y < side; y++) {
    for (var x = 0; x < side; x++) {
      final corner = y * (side + 1) + x;
      final held =
          corners[corner] +
          corners[corner + 1] +
          corners[corner + side + 1] +
          corners[corner + side + 2];
      if (held == 4) continue;
      var share = 0.0;
      // Only the edge needs a closer look. An outline may still touch a pixel
      // whose corners are all outside, at the very side of the picture.
      final outer = x == 0 || y == 0 || x == side - 1 || y == side - 1;
      if (held > 0 || outer) {
        for (var i = 0; i < 16; i++) {
          final sampleX = place(x + (i % 4 + 0.5) / 4);
          final sampleY = place(y + (i ~/ 4 + 0.5) / 4);
          if (shape.holds(sampleX, sampleY)) share += 1 / 16;
        }
      }
      final at = (y * side + x) * 4;
      for (var c = 0; c < 4; c++) {
        icon[at + c] *= share;
      }
    }
  }
}

Uint8List _bytes(Float32List icon) {
  final pixels = Uint8List(icon.length);
  for (var i = 0; i < pixels.length; i++) {
    pixels[i] = (icon[i].clamp(0.0, 1.0) * 255).round();
  }
  return pixels;
}
