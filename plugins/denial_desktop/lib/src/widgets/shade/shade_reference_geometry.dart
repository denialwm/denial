import 'dart:math' as math;

import 'package:flutter/widgets.dart';

import '../../state/reference_shell_metrics.dart';

// The reference device renders its 1220 px-wide panel at Android's configured
// 480 dpi density, which is exactly 406 2/3 dp.
const double colorOsReferenceShortSide = 1220 / 3;

/// The largest scale of a shade in columns: they stay phone-sized beside
/// Denial's native text however large the screen is.
const double colorOsLandscapeMaxScale = 1.25;

/// An upright screen at least this wide, in logical pixels, has room for the
/// shade's two columns: a tablet, never a phone.
const double shadeColumnsMinWidth = 1000;

/// Whether the shade of a viewport of [size] logical pixels shows its two
/// pages side by side. Inside the shade, where sizes are in reference units,
/// ask [ShadeReferenceGeometry.columnsOf].
bool shadeHasColumns(Size size) =>
    size.width > size.height || size.width >= shadeColumnsMinWidth;

/// Maps a viewport to the shared shade reference geometry. A phone's upright
/// shade spans the width; a landscape or tablet one is two phone-wide columns.
double colorOsShadeScaleForViewport(Size size) {
  final shortSide = size.shortestSide;
  if (!shortSide.isFinite || shortSide <= 0) return 1;
  final scale = shortSide / colorOsReferenceShortSide;
  return shadeHasColumns(size)
      ? (scale < colorOsLandscapeMaxScale ? scale : colorOsLandscapeMaxScale)
      : scale;
}

/// Separates ColorOS layout geometry from Denial's native text and glyph size.
///
/// Tile frames and spacing use [scale]. Text and icons use [inverseScale] so
/// the enclosing geometry transform does not enlarge their painted content.
class ShadeReferenceGeometry extends InheritedWidget {
  const ShadeReferenceGeometry({
    super.key,
    required this.scale,
    required this.columns,
    required super.child,
  });

  final double scale;

  /// Whether the shade shows its two pages side by side.
  final bool columns;

  /// The columns and tiles of a shade in columns against a phone's.
  static const double columnGrowth = 1.5;

  /// Both pages use the same corners in reference units, before the
  /// viewport scales the grid and notification cards together.
  static const double cardRadius = 20;

  static double scaleOf(BuildContext context) =>
      context
          .dependOnInheritedWidgetOfExactType<ShadeReferenceGeometry>()
          ?.scale ??
      1;

  static bool columnsOf(BuildContext context) =>
      context
          .dependOnInheritedWidgetOfExactType<ShadeReferenceGeometry>()
          ?.columns ??
      false;

  /// [columnGrowth] in columns, else 1.
  static double growthOf(BuildContext context) =>
      columnsOf(context) ? columnGrowth : 1;

  static double inverseScaleOf(BuildContext context) => 1 / scaleOf(context);

  static double tileIconScaleOf(BuildContext context) =>
      1.25 * inverseScaleOf(context);

  @override
  bool updateShouldNotify(ShadeReferenceGeometry oldWidget) =>
      scale != oldWidget.scale || columns != oldWidget.columns;
}

/// The status-bar clock grows into the open shade's header and carries the
/// date beneath it. Sizes are logical pixels; both shade pages reserve the
/// same block below the status row.
abstract final class ShadeHeaderClock {
  /// The status-bar clock's font size; its line height is the font size.
  static const double fontSize = 18.15 * ReferenceShellMetrics.statusRowScale;

  /// The clock's font size in the open shade's header.
  static const double expandedFontSize = 66;
  static const double expandedScale = expandedFontSize / fontSize;
  static const double dateGap = 12;
  static const double dateFontSize = 26;
  static const double blockHeight = expandedFontSize + dateGap + dateFontSize;

  /// Start edge of the expanded block, in reference units, so the clock
  /// lines up with the quick-settings tiles.
  static const double inset = 28;

  /// Reference-unit gap between the status row and the header block.
  static const double statusGap = 12;

  /// The room the grown clock and the date have in a shade [width] logical
  /// pixels wide: up to the buttons at the end of the block, or in columns to
  /// the end of their own column, as the buttons are in the other one.
  static double roomFor(
    double width, {
    required double scale,
    required bool columns,
  }) {
    final end = columns
        ? math.min(
                colorOsReferenceShortSide * ShadeReferenceGeometry.columnGrowth,
                width / scale / 2,
              ) -
              inset
        : width / scale - inset - actionsWidth - actionsGap;
    return math.max(0, (end - inset) * scale);
  }

  /// The header's three buttons and the gap before them, in reference units.
  static const double actionSize = 36;
  static const double actionGap = 12;
  static const double actionsWidth = actionSize * 3 + actionGap * 2;
  static const double actionsGap = 12;
}

EdgeInsets _divideInsets(EdgeInsets insets, double divisor) => EdgeInsets.only(
  left: insets.left / divisor,
  top: insets.top / divisor,
  right: insets.right / divisor,
  bottom: insets.bottom / divisor,
);

/// [media] for a viewport of [size] reference units drawn [scale] times as
/// large: text and glyphs keep their native size in it.
MediaQueryData _referenceMedia(MediaQueryData media, Size size, double scale) =>
    media.copyWith(
      size: size,
      devicePixelRatio: media.devicePixelRatio * scale,
      textScaler: TextScaler.linear(media.textScaler.scale(1) / scale),
      padding: _divideInsets(media.padding, scale),
      viewPadding: _divideInsets(media.viewPadding, scale),
      viewInsets: _divideInsets(media.viewInsets, scale),
      systemGestureInsets: _divideInsets(media.systemGestureInsets, scale),
    );

/// The shade and its dialogs live in separate overlay layers. Give both the
/// same reference units while keeping text and glyphs at their native size.
class ShadeReferenceViewport extends StatelessWidget {
  const ShadeReferenceViewport({required this.child, super.key});

  final Widget child;

  @override
  Widget build(BuildContext context) {
    return LayoutBuilder(
      builder: (context, constraints) {
        final viewport = Size(constraints.maxWidth, constraints.maxHeight);
        final scale = colorOsShadeScaleForViewport(viewport);
        final referenceSize = Size(
          viewport.width / scale,
          viewport.height / scale,
        );
        final referenceMedia = _referenceMedia(
          MediaQuery.of(context),
          referenceSize,
          scale,
        );
        return ClipRect(
          child: Align(
            alignment: Alignment.topLeft,
            child: Transform.scale(
              scale: scale,
              alignment: Alignment.topLeft,
              child: SizedBox.fromSize(
                size: referenceSize,
                child: MediaQuery(
                  data: referenceMedia,
                  child: ShadeReferenceGeometry(
                    scale: scale,
                    columns: shadeHasColumns(viewport),
                    child: child,
                  ),
                ),
              ),
            ),
          ),
        );
      },
    );
  }
}

/// Lays [child] out in the shade's reference units, as wide as this is and
/// as high as it needs, so the shade's controls are as large elsewhere on
/// the phone as they are in the shade.
class ShadeReferenceBox extends StatelessWidget {
  const ShadeReferenceBox({
    required this.scale,
    required this.child,
    super.key,
  });

  /// Logical pixels in a reference unit.
  final double scale;
  final Widget child;

  @override
  Widget build(BuildContext context) {
    final media = MediaQuery.of(context);
    return LayoutBuilder(
      builder: (context, constraints) => FittedBox(
        fit: BoxFit.fitWidth,
        alignment: Alignment.topLeft,
        child: SizedBox(
          width: constraints.maxWidth / scale,
          child: MediaQuery(
            data: _referenceMedia(media, media.size / scale, scale),
            child: ShadeReferenceGeometry(
              scale: scale,
              columns: false,
              child: child,
            ),
          ),
        ),
      ),
    );
  }
}
