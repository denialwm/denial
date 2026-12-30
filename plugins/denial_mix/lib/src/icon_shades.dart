import 'dart:math' as math;

import 'package:flutter/painting.dart';

/// A highlight color, the accent or one the user picked, as icons show it.
abstract final class IconShades {
  /// On the white tile of Denial's own apps: the color itself for the main
  /// pieces and a pale tint of it for the others. One too light to read on white
  /// goes darker, and more colorful with it, or it would turn gray.
  static ({Color strong, Color pale}) onWhite(Color highlight) {
    if (_onWhite case (final from, final shades) when from == highlight) {
      return shades;
    }
    final source = _Oklch.of(highlight);
    var strong = highlight.withValues(alpha: 1);
    for (
      var darker = 0.01;
      _light(strong) > 1.05 / 4 && darker < 1;
      darker += 0.01
    ) {
      final chroma = math.min(0.16, source.chroma * (1 + 4 * darker));
      strong = _Oklch(
        source.lightness - darker,
        math.max(source.chroma, chroma),
        source.hue,
      ).color;
    }
    final pale = _Oklch(0.83, math.min(source.chroma, 0.085), source.hue).color;
    final shades = (strong: strong, pale: pale);
    _onWhite = (highlight, shades);
    return shades;
  }

  static (Color, ({Color strong, Color pale}))? _onWhite;

  /// On their dark tile, beside white: lighter or darker where it would be lost
  /// in one of them.
  static Color onDark(Color highlight) {
    if (_onDark case (final from, final shade) when from == highlight) {
      return shade;
    }
    final darkest = 4.5 * _light(const Color(0xFF1D1B27));
    var hsl = HSLColor.fromColor(highlight.withValues(alpha: 1));
    while (_light(hsl.toColor()) < darkest && hsl.lightness < 1) {
      hsl = hsl.withLightness(math.min(1, hsl.lightness + 0.01));
    }
    while (_light(hsl.toColor()) > 1.05 / 1.3) {
      hsl = hsl.withLightness(hsl.lightness - 0.01);
    }
    final shade = hsl.toColor();
    _onDark = (highlight, shade);
    return shade;
  }

  static (Color, Color)? _onDark;

  /// Black or white, whichever stands out more on a plate of [color].
  static Color over(Color color) => _light(color) * _light(color) > 1.05 * 0.05
      ? const Color(0xFF000000)
      : const Color(0xFFFFFFFF);

  /// The brightness contrast is counted in; white has 1.05.
  static double _light(Color color) => color.computeLuminance() + 0.05;
}

/// A color in OKLCH, where a hue stays the same as it gets lighter or darker.
final class _Oklch {
  const _Oklch(this.lightness, this.chroma, this.hue);

  factory _Oklch.of(Color color) {
    double linear(double c) => c <= 0.04045
        ? c / 12.92
        : math.pow((c + 0.055) / 1.055, 2.4).toDouble();
    final r = linear(color.r), g = linear(color.g), b = linear(color.b);
    double root(double value) => math.pow(value, 1 / 3).toDouble();
    final l = root(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
    final m = root(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
    final s = root(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
    final a = 1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s;
    final c = 0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s;
    return _Oklch(
      0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
      math.sqrt(a * a + c * c),
      math.atan2(c, a),
    );
  }

  final double lightness;
  final double chroma;
  final double hue;

  /// The nearest color the screen has: a chroma beyond it is lowered.
  Color get color {
    for (var chroma = this.chroma; ; chroma -= 0.002) {
      final parts = _linear(math.max(0, chroma));
      if (chroma < 0.002 || parts.every((c) => c > -0.001 && c < 1.001)) {
        double part(double c) => c <= 0.0031308
            ? math.max(0, 12.92 * c)
            : math.min(1, 1.055 * math.pow(c, 1 / 2.4) - 0.055);
        return Color.from(
          alpha: 1,
          red: part(parts[0]),
          green: part(parts[1]),
          blue: part(parts[2]),
        );
      }
    }
  }

  List<double> _linear(double chroma) {
    final a = chroma * math.cos(hue), b = chroma * math.sin(hue);
    double cube(double value) => value * value * value;
    final l = cube(lightness + 0.3963377774 * a + 0.2158037573 * b);
    final m = cube(lightness - 0.1055613458 * a - 0.0638541728 * b);
    final s = cube(lightness - 0.0894841775 * a - 1.2914855480 * b);
    return [
      4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
      -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
      -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s,
    ];
  }
}
