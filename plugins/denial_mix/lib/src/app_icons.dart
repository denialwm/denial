import 'dart:async';
import 'dart:collection';
import 'dart:io';
import 'dart:isolate';
import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/plugin_settings.dart';
import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/settings.dart' show shellSettingsProvider;
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/theme_engine.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_svg/flutter_svg.dart';

import 'icon_pack.dart';
import 'icon_pixels.dart';

/// Application icons cut into one shape.
final class ShapedAppIcon implements ShellComponent {
  const ShapedAppIcon(this.shape);

  final IconShape shape;

  static const List<ShapedAppIcon> all = [
    ShapedAppIcon(IconShape.circle),
    ShapedAppIcon(IconShape.squircle),
    ShapedAppIcon(IconShape.rounded),
    ShapedAppIcon(IconShape.square),
    ShapedAppIcon(IconShape.teardrop),
    ShapedAppIcon(IconShape.hexagon),
    ShapedAppIcon(IconShape.flower),
    ShapedAppIcon(IconShape.cookie),
  ];

  @override
  String get id => 'denial_mix.${shape.name}';

  @override
  String name(BuildContext context) => switch (shape) {
    IconShape.circle => context.l10n.themeShapeCircle,
    IconShape.squircle => context.l10n.themeShapeSquircle,
    IconShape.rounded => context.l10n.themeShapeRounded,
    IconShape.square => context.l10n.themeShapeSquare,
    IconShape.teardrop => context.l10n.themeShapeTeardrop,
    IconShape.hexagon => context.l10n.themeShapeHexagon,
    IconShape.flower => context.l10n.themeShapeFlower,
    IconShape.cookie => context.l10n.themeShapeCookie,
  };

  @override
  ShellChange get change => ShellPieces.appIcon.draw(_build);

  Widget _build(BuildContext context, ShellPieceContext<AppIconFacts> piece) =>
      _StyledAppIcon(shape: shape, piece: piece);
}

/// What Mix can do to application icons besides their shape: another pack's
/// pictures and other colors. Both also work on Denial's own shape, and a pack
/// also under another plugin's drawing.
abstract final class AppIcons {
  static const String _own = 'denial';

  static const _colors = ChoiceOption(
    'denial_mix.appIconColors',
    initial: _own,
  );
  static const _pack = ChoiceOption('denial_mix.appIconPack', initial: _own);
  static const _denials = ChoiceOption(
    'denial_mix.denialIcons',
    initial: _light,
  );
  static const _denialsInAccent = SwitchOption(
    'denial_mix.denialIconsAccent',
    initial: true,
  );

  static const String _light = 'light';
  static const String _dark = 'dark';

  static IconColors? _readColors(Object? name) =>
      IconColors.values.where((colors) => colors.name == name).firstOrNull;

  /// The drawing of an icon when the user picked [shape]; null for Denial's.
  static ShellChange? change(Ref ref, ShellChange? shape) {
    final (colors, pack, denialsChange) = ref.watch(
      shellSettingsProvider.select(
        (settings) => (
          _readColors(_colors.read(settings)),
          _pack.read(settings),
          _denials.read(settings) == _dark || _denialsInAccent.read(settings),
        ),
      ),
    );
    final change = shape == null && (colors != null || denialsChange)
        ? ShellPieces.appIcon.draw(_recolored)
        : shape as ShellChange<ShellDrawing<AppIconFacts>>?;
    if (pack == _own) return change;
    return ShellPieces.appIcon.draw(
      (context, piece) =>
          _PackedAppIcon(pack: pack, piece: piece, drawing: change?.to.builder),
    );
  }

  static Widget _recolored(
    BuildContext context,
    ShellPieceContext<AppIconFacts> piece,
  ) => _StyledAppIcon(shape: null, piece: piece);

  /// Whether [path] is an icon of one of Denial's own apps, not a pack's
  /// picture for one.
  static bool _isDenials(String? path) =>
      path != null &&
      path.contains('/hicolor/') &&
      path.startsWith('org.denialwm.', path.lastIndexOf('/') + 1);

  /// The dark icon beside one of Denial's own at [path].
  static String _darkOf(String path) {
    final end = path.lastIndexOf('.');
    return '${path.substring(0, end)}-dark${path.substring(end)}';
  }

  /// [accent] as it stands out both on the tile of Denial's icons and beside
  /// their other color, which are white and near black: lighter or darker where
  /// it would be lost in one of them.
  static Color _onTile(Color accent, {required bool dark}) {
    if (_adjusted case (final from, final on, final to)
        when from == accent && on == dark) {
      return to;
    }
    const ink = Color(0xFF1D1B27);
    // The contrast to each. The tile counts more than the color beside it.
    final (toInk, toWhite) = dark ? (4.5, 1.3) : (2.5, 1.7);
    final darkest = toInk * (ink.computeLuminance() + 0.05);
    final lightest = 1.05 / toWhite;
    var hsl = HSLColor.fromColor(accent.withValues(alpha: 1));
    double light() => hsl.toColor().computeLuminance() + 0.05;
    while (light() < darkest && hsl.lightness < 1) {
      hsl = hsl.withLightness(math.min(1, hsl.lightness + 0.01));
    }
    while (light() > lightest) {
      hsl = hsl.withLightness(hsl.lightness - 0.01);
    }
    final color = hsl.toColor();
    _adjusted = (accent, dark, color);
    return color;
  }

  static (Color, bool, Color)? _adjusted;

  static List<SettingsRow> rows(BuildContext context) {
    final l10n = context.l10n;
    final packs = IconPack.installed(context);
    return [
      SettingsRow(
        _colors,
        label: l10n.themeAppIconColors,
        choices: {
          _own: l10n.themeColorsOriginal,
          for (final colors in IconColors.values)
            colors.name: switch (colors) {
              IconColors.accent => l10n.themeColorsAccent,
              IconColors.tinted => l10n.themeColorsTinted,
              IconColors.gray => l10n.themeColorsGray,
              IconColors.glass => l10n.themeColorsGlass,
            },
        },
      ),
      SettingsRow(
        _denials,
        label: l10n.themeDenialIcons,
        choices: {
          _light: l10n.themeDenialIconsLight,
          _dark: l10n.themeDenialIconsDark,
        },
      ),
      SettingsRow(
        _denialsInAccent,
        label: l10n.themeDenialIconsAccent,
        description: l10n.themeDenialIconsAccentDescription,
      ),
      if (packs.isNotEmpty)
        SettingsRow(
          _pack,
          label: l10n.themeAppIconPack,
          choices: {_own: l10n.themeColorsOriginal, ...packs},
        ),
    ];
  }
}

/// An icon with the picture a pack has for its application.
class _PackedAppIcon extends ConsumerWidget {
  const _PackedAppIcon({
    required this.pack,
    required this.piece,
    required this.drawing,
  });

  final String pack;
  final ShellPieceContext<AppIconFacts> piece;

  /// Draws the picture; null shows it as it is.
  final ShellPieceBuilder<AppIconFacts>? drawing;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final AppIconFacts(:app, :symbol) = piece.facts;
    final pictures = ref.watch(iconPackProvider(pack));
    // Nothing for a moment is better than the icon it is about to replace.
    if (pictures.isLoading && !pictures.hasValue) {
      return const SizedBox.expand();
    }
    final path = pictures.value?[app?.id];
    final shown = path == null
        ? piece
        : ShellPieceContext(
            facts: AppIconFacts(app: app, path: path, symbol: symbol),
            original: AppIconImage(iconPath: path),
          );
    return drawing?.call(context, shown) ?? shown.original;
  }
}

/// An icon Mix drew again in the user's shape and colors, or as it was where
/// neither changes it.
class _StyledAppIcon extends ConsumerWidget {
  const _StyledAppIcon({required this.shape, required this.piece});

  final IconShape? shape;
  final ShellPieceContext<AppIconFacts> piece;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final colors = AppIcons._readColors(AppIcons._colors.watch(ref));
    final AppIconFacts(:path, :symbol) = piece.facts;
    final denials = AppIcons._isDenials(path);
    final dark = denials && AppIcons._denials.watch(ref) == AppIcons._dark;
    final inAccent =
        denials && colors == null && AppIcons._denialsInAccent.watch(ref);
    if (shape == null && colors == null && !dark && !inAccent) {
      return piece.original;
    }
    // The shell fades from one theme to the next. An icon goes straight to the
    // colors it ends on, or every step of the fade would draw it again.
    final faded = context.shellTheme;
    final theme =
        context.findAncestorWidgetOfExactType<AnimatedShellTheme>()?.data ??
        faded;
    final accent = theme.accentPalette;
    Widget draw(String? path, Widget otherwise) => Image(
      image: _StyledIcon(
        path: path,
        symbol: symbol,
        ink: symbol == null ? theme.colors.fallbackAppIcon : accent.primary,
        style: IconStyle(
          shape: shape,
          colors: colors,
          plate: colors == IconColors.accent ? accent.container.toARGB32() : 0,
          glyph: colors == IconColors.accent
              ? accent.onContainer.toARGB32()
              : 0,
          tint: colors == IconColors.tinted ? accent.primary.toARGB32() : 0,
          lavender: inAccent
              ? AppIcons._onTile(accent.primary, dark: dark).toARGB32()
              : 0,
        ),
      ),
      fit: BoxFit.contain,
      filterQuality: FilterQuality.medium,
      gaplessPlayback: true,
      excludeFromSemantics: true,
      errorBuilder: (_, _, _) => otherwise,
    );

    final icon = draw(path, piece.original);
    // One without a dark icon beside it stays light.
    return dark ? draw(AppIcons._darkOf(path!), icon) : icon;
  }
}

/// An icon drawn again, made once for every place that shows it. They all use
/// one size, so an icon that moves from one to another is always there.
@immutable
final class _StyledIcon extends ImageProvider<_StyledIcon> {
  const _StyledIcon({
    required this.path,
    required this.symbol,
    required this.ink,
    required this.style,
  });

  /// Enough for the largest icon on home at the sharpest screen's scale.
  static const int _side = 256;

  /// The share of its square a symbol fills, as on home.
  static const double _symbolSize = 72 / 85;

  final String? path;
  final IconData? symbol;

  /// The color of [symbol], or of an SVG's parts that leave it open.
  final Color ink;
  final IconStyle style;

  @override
  Future<_StyledIcon> obtainKey(ImageConfiguration configuration) =>
      SynchronousFuture(this);

  @override
  ImageStreamCompleter loadImage(
    _StyledIcon key,
    ImageDecoderCallback decode,
  ) => OneFrameImageStreamCompleter(
    key._load().catchError((Object error, StackTrace stack) {
      debugPrint('Mix: the icon ${key.path} keeps its look: $error');
      // A file that cannot be read now may be readable the next time.
      scheduleMicrotask(() => PaintingBinding.instance.imageCache.evict(key));
      Error.throwWithStackTrace(error, stack);
    }),
  );

  Future<ImageInfo> _load() => _oneOfFew(() async {
    final picture = await _pixels();
    final side = _side;
    final style = this.style;
    final pixels = await Isolate.run(() => restyleIcon(picture, side, style));
    final buffer = await ui.ImmutableBuffer.fromUint8List(pixels);
    final descriptor = ui.ImageDescriptor.raw(
      buffer,
      width: _side,
      height: _side,
      pixelFormat: ui.PixelFormat.rgba8888,
    );
    try {
      final codec = await descriptor.instantiateCodec();
      try {
        return ImageInfo(image: (await codec.getNextFrame()).image);
      } finally {
        codec.dispose();
      }
    } finally {
      descriptor.dispose();
      buffer.dispose();
    }
  });

  /// The icon as it is, in the middle of a square.
  Future<Uint8List> _pixels() async {
    final recorder = ui.PictureRecorder();
    final canvas = Canvas(recorder);
    final symbol = this.symbol;
    final path = this.path;
    if (symbol != null) {
      final text = TextPainter(
        textDirection: TextDirection.ltr,
        text: TextSpan(
          text: String.fromCharCode(symbol.codePoint),
          style: TextStyle(
            inherit: false,
            color: ink,
            fontSize: _side * _symbolSize,
            fontFamily: symbol.fontFamily,
            package: symbol.fontPackage,
            fontFamilyFallback: symbol.fontFamilyFallback,
            height: 1,
          ),
        ),
      )..layout();
      text.paint(
        canvas,
        Offset((_side - text.width) / 2, (_side - text.height) / 2),
      );
      text.dispose();
    } else if (path == null || path.toLowerCase().endsWith('.svg')) {
      final drawing = await vg.loadPicture(
        path == null
            ? SvgAssetLoader(
                AppIconImage.fallbackAsset,
                theme: SvgTheme(currentColor: ink),
              )
            : DesktopAppSvgLoader(path, ink),
        null,
      );
      final scale = _side / drawing.size.longestSide;
      canvas
        ..translate(
          (_side - drawing.size.width * scale) / 2,
          (_side - drawing.size.height * scale) / 2,
        )
        ..scale(scale)
        ..drawPicture(drawing.picture);
      drawing.picture.dispose();
    } else {
      final image = await _decode(await File(path).readAsBytes());
      final size = Size(image.width.toDouble(), image.height.toDouble());
      canvas.drawImageRect(
        image,
        Offset.zero & size,
        Alignment.center.inscribe(
          size * (_side / size.longestSide),
          Offset.zero & const Size.square(1.0 * _side),
        ),
        Paint()..filterQuality = FilterQuality.medium,
      );
      image.dispose();
    }
    final picture = recorder.endRecording();
    try {
      final image = await picture.toImage(_side, _side);
      try {
        // Only raw RGBA has its color multiplied by alpha, as drawing needs.
        final data = await image.toByteData(format: ui.ImageByteFormat.rawRgba);
        return data!.buffer.asUint8List(data.offsetInBytes, data.lengthInBytes);
      } finally {
        image.dispose();
      }
    } finally {
      picture.dispose();
    }
  }

  static Future<ui.Image> _decode(Uint8List bytes) async {
    final buffer = await ui.ImmutableBuffer.fromUint8List(bytes);
    final codec = await ui.instantiateImageCodecWithSize(
      buffer,
      getTargetSize: (width, height) => width > height
          ? ui.TargetImageSize(width: _side < width ? _side : width)
          : ui.TargetImageSize(height: _side < height ? _side : height),
    );
    try {
      return (await codec.getNextFrame()).image;
    } finally {
      codec.dispose();
    }
  }

  /// Runs [make] when at most one other is at work, so a page of icons does
  /// not take every core from what is moving on screen.
  static Future<ImageInfo> _oneOfFew(Future<ImageInfo> Function() make) async {
    if (_working == 2) {
      final turn = Completer<void>();
      _waiting.add(turn);
      await turn.future;
    } else {
      _working++;
    }
    try {
      return await make();
    } finally {
      if (_waiting.isEmpty) {
        _working--;
      } else {
        _waiting.removeFirst().complete();
      }
    }
  }

  static int _working = 0;
  static final Queue<Completer<void>> _waiting = Queue();

  @override
  bool operator ==(Object other) =>
      other is _StyledIcon &&
      other.path == path &&
      other.symbol == symbol &&
      other.ink == ink &&
      other.style == style;

  @override
  int get hashCode => Object.hash(path, symbol, ink, style);
}
