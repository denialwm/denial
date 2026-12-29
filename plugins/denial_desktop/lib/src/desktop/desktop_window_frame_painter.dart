import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/rendering.dart' show RenderRepaintBoundary;
import 'package:flutter/widgets.dart';

import 'package:denial_flutter_sdk/settings.dart' show ShellAppearanceSettings;
import 'package:denial_flutter_sdk/shell_theme.dart';

import '../widgets/desktop_visibility_transition.dart';

import 'package:denial_flutter_sdk/diagnostics.dart';

Color desktopWindowBorderColor({
  required bool pinned,
  required bool active,
  required ShellThemeData theme,
  required Color inactiveColor,
}) {
  if (pinned) {
    return theme.accentPalette.container;
  }
  if (active && theme.focusedWindowBorderEnabled) {
    return theme.accent;
  }
  return inactiveColor;
}

/// The border of a window that is not the focused one, in logical pixels.
const double desktopWindowHairline = 1.0;

/// How wide the border the desktop paints outside a framed window is, in
/// logical pixels: the focused window's width from the settings while its
/// border takes the accent, [desktopWindowHairline] otherwise.
///
/// It is a whole number of the screen's pixels, at least one, so its outer
/// edge lies on the pixel grid as the window's does and every pixel of it is
/// solid at every scale.
double desktopWindowBorderWidth({
  required bool active,
  required ShellThemeData theme,
  required double devicePixelRatio,
}) {
  final requested = active && theme.focusedWindowBorderEnabled
      ? theme.focusedWindowBorderWidth
      : desktopWindowHairline;
  final width = requested.isFinite
      ? requested.clamp(
          ShellAppearanceSettings.minFocusedWindowBorderWidth,
          ShellAppearanceSettings.maxFocusedWindowBorderWidth,
        )
      : desktopWindowHairline;
  final ratio = devicePixelRatio.isFinite && devicePixelRatio > 0.0
      ? devicePixelRatio
      : 1.0;
  return math.max(1.0, (width * ratio).roundToDouble()) / ratio;
}

/// The radius of a border [width] wide around a window whose corners have
/// [radius]: the same centre, so the border is as wide in the corners as
/// along the edges. A square window keeps a square border.
double desktopWindowBorderRadius(double radius, double width) =>
    radius > 0.0 ? radius + width : 0.0;

/// Keeps the static server-side decoration isolated from the live client
/// texture and from the stateful focus border.
///
/// Only the shadow picture is marked complex. Applying the hint to a single
/// [CustomPaint] with both a background and foreground painter would also
/// force a full-window cache for the inexpensive focus border.
///
/// When [frameMargins] is zero, the window content (and any compositor-drawn
/// plane border within [shadowHoleOutset]) lies strictly inside the shadow's
/// punched-out hole. Painting the shadow after [child] and before
/// [_DesktopWindowBorderLayer] keeps this window's shadow ahead of higher
/// windows while preventing its own drop shadow from bleeding into its own
/// frosted backdrop, unblocking Stagecraft whole-output frost reuse for the
/// lowest window and keeping each continuation pass tightly scoped.
class DesktopWindowFrameLayers extends StatelessWidget {
  const DesktopWindowFrameLayers({
    required this.windowId,
    required this.devicePixelRatio,
    required this.radius,
    required this.frameColor,
    required this.borderColor,
    required this.child,
    this.frameMargins = EdgeInsets.zero,
    this.borderWidth = 0.0,
    this.shadowHoleOutset = 0.0,
    super.key,
  });

  final int windowId;
  final double devicePixelRatio;

  /// What the frame takes around the content, whose edges lie on the pixel
  /// grid: see [desktopWindowShadowHole].
  final EdgeInsets frameMargins;

  /// The window's corner radius, which its shadow follows.
  final double radius;

  /// What [borderColor] is laid over, so a translucent colour still draws a
  /// solid border.
  final Color frameColor;
  final Color borderColor;
  final Widget child;

  /// How wide a border this paints outside the window, from
  /// [desktopWindowBorderWidth]; none at zero. The desktop's own frame has
  /// its window's plane draw it instead.
  final double borderWidth;

  /// Extra outward inset punched out of the shadow hole when the window's own
  /// compositor plane draws the border outside [child]'s box.
  final double shadowHoleOutset;

  @override
  Widget build(BuildContext context) {
    final shadowAfterChild = frameMargins == EdgeInsets.zero;
    final shadow = DesktopWindowRepaintBoundary(
      outset: DesktopWindowShadowPainter.shadowOutset,
      child: _DesktopWindowShadowLayer(
        windowId: windowId,
        radius: radius,
        frameMargins: frameMargins,
        devicePixelRatio: devicePixelRatio,
        holeOutset: shadowAfterChild ? shadowHoleOutset : 0.0,
      ),
    );
    return Stack(
      fit: StackFit.expand,
      clipBehavior: Clip.none,
      children: [
        if (!shadowAfterChild) shadow,
        child,
        if (shadowAfterChild) shadow,
        if (borderWidth > 0.0)
          _DesktopWindowBorderLayer(
            windowId: windowId,
            devicePixelRatio: devicePixelRatio,
            radius: radius,
            width: borderWidth,
            frameColor: frameColor,
            borderColor: borderColor,
          ),
      ],
    );
  }
}

/// Applies [DesktopPresentationOpacity] directly to [DesktopWindowShadowPainter]
/// color alpha so fading a multi-band shadow never pushes an overlapping
/// `saveLayer`.
class _DesktopWindowShadowLayer extends StatelessWidget {
  const _DesktopWindowShadowLayer({
    required this.windowId,
    required this.radius,
    required this.frameMargins,
    required this.devicePixelRatio,
    this.holeOutset = 0.0,
  });

  final int windowId;
  final double radius;
  final EdgeInsets frameMargins;
  final double devicePixelRatio;
  final double holeOutset;

  @override
  Widget build(BuildContext context) {
    final opacity = DesktopPresentationOpacity.of(context);
    return IgnorePointer(
      child: CustomPaint(
        painter: DesktopWindowShadowPainter(
          windowId: windowId,
          radius: radius,
          shadowColor: context.shellColors.shadow,
          opacity: opacity,
          frameMargins: frameMargins,
          devicePixelRatio: devicePixelRatio,
          holeOutset: holeOutset,
        ),
        isComplex: true,
        willChange: false,
      ),
    );
  }
}

/// Applies [DesktopPresentationOpacity] directly to [DesktopWindowBorderPainter]
/// color alpha instead of wrapping its edge and corner strips in an [Opacity]
/// layer.
class _DesktopWindowBorderLayer extends StatelessWidget {
  const _DesktopWindowBorderLayer({
    required this.windowId,
    required this.devicePixelRatio,
    required this.radius,
    required this.width,
    required this.frameColor,
    required this.borderColor,
  });

  final int windowId;
  final double devicePixelRatio;
  final double radius;
  final double width;
  final Color frameColor;
  final Color borderColor;

  @override
  Widget build(BuildContext context) {
    final opacity = DesktopPresentationOpacity.of(context);
    return IgnorePointer(
      child: CustomPaint(
        painter: DesktopWindowBorderPainter(
          windowId: windowId,
          devicePixelRatio: devicePixelRatio,
          radius: radius,
          width: width,
          frameColor: frameColor,
          borderColor: borderColor,
          opacity: opacity,
        ),
      ),
    );
  }
}

/// A retained layer whose damage bounds include deliberate child overdraw.
///
/// [DesktopWindowShadowPainter] paints its shadow outside the window's layout
/// rectangle. A normal [RepaintBoundary] would advertise only that rectangle,
/// leaving the outsetting shadow outside partial-repaint damage.
class DesktopWindowRepaintBoundary extends RepaintBoundary {
  const DesktopWindowRepaintBoundary({
    required this.outset,
    super.child,
    super.key,
  });

  final double outset;

  @override
  RenderDesktopWindowRepaintBoundary createRenderObject(BuildContext context) {
    return RenderDesktopWindowRepaintBoundary(outset);
  }

  @override
  void updateRenderObject(
    BuildContext context,
    covariant RenderDesktopWindowRepaintBoundary renderObject,
  ) {
    renderObject.outset = outset;
  }
}

class RenderDesktopWindowRepaintBoundary extends RenderRepaintBoundary {
  RenderDesktopWindowRepaintBoundary(this._outset) : assert(_outset >= 0);

  double _outset;

  set outset(double value) {
    assert(value >= 0);
    if (_outset == value) {
      return;
    }
    _outset = value;
    markNeedsPaint();
  }

  @override
  Rect get paintBounds => super.paintBounds.inflate(_outset);
}

/// The part of a window's frame its shadow leaves out, in the frame's own
/// coordinates: the frame, with each edge moved in to the physical pixel
/// line next to it.
///
/// The content of a resting window lies on the pixel grid and the frame ends
/// a margin outside it, which is not a whole number of pixels at every scale:
/// a margin of 1 at scale 1.5 ends on half a pixel. The shadow is clipped
/// with hard edges, and a hard edge through the middle of a pixel row goes to
/// one side or the other depending on how the picture is rasterized. The
/// engine draws the shadow live in some frames and from a cached picture in
/// others, so that row had a shadow in one and none in the next. Without a
/// [devicePixelRatio] the hole is the frame itself.
Rect desktopWindowShadowHole({
  required Size size,
  required EdgeInsets frameMargins,
  required double? devicePixelRatio,
}) {
  final frame = Offset.zero & size;
  final scale = devicePixelRatio;
  if (scale == null || !scale.isFinite || scale <= 0.0) {
    return frame;
  }
  // How far a margin reaches past its last whole pixel.
  double inset(double margin) {
    if (!margin.isFinite || margin <= 0.0) {
      return 0.0;
    }
    final pixels = margin * scale;
    final partial = pixels - (pixels + 1e-3).floorToDouble();
    return partial <= 0.0 ? 0.0 : partial / scale;
  }

  final hole = Rect.fromLTRB(
    inset(frameMargins.left),
    inset(frameMargins.top),
    size.width - inset(frameMargins.right),
    size.height - inset(frameMargins.bottom),
  );
  return hole.isEmpty ? frame : hole;
}

/// Paints the cached shadow behind a decorated client surface.
class DesktopWindowShadowPainter extends CustomPainter {
  const DesktopWindowShadowPainter({
    this.windowId = 0,
    required this.radius,
    required this.shadowColor,
    this.opacity = 1.0,
    this.frameMargins = EdgeInsets.zero,
    this.devicePixelRatio,
    this.holeOutset = 0.0,
  });

  final int windowId;
  final double radius;
  final Color shadowColor;
  final double opacity;
  final EdgeInsets frameMargins;
  final double? devicePixelRatio;
  final double holeOutset;

  static const double shadowOutset = 64;

  @override
  void paint(Canvas canvas, Size size) {
    final effectiveOpacity = opacity.clamp(0.0, 1.0);
    if (size.isEmpty || effectiveOpacity <= 0.0) {
      return;
    }
    DesktopWindowRenderTelemetry.recordShadowPaint(windowId, size);

    final frame = Offset.zero & size;
    // Every hard clip edge next to the frame lies on a pixel line. When the
    // window's plane draws an opaque border outside the content box, expand
    // the punched-out hole by [holeOutset] (already rounded to whole physical
    // pixels) so the shadow never paints over the border.
    final baseHole = desktopWindowShadowHole(
      size: size,
      frameMargins: frameMargins,
      devicePixelRatio: devicePixelRatio,
    );
    final hole = holeOutset > 0.0 ? baseHole.inflate(holeOutset) : baseHole;
    final holeRadius = holeOutset > 0.0
        ? desktopWindowBorderRadius(radius, holeOutset)
        : radius;
    // The blurred shadow (sigma 16.5, shifted +12 y, inflated +2) falls below
    // 0.3/255 beyond 46 logical px from its edges. Tightening the drawn bands
    // inside [shadowOutset] avoids shading pure-zero overdraw while keeping
    // the visible drop shadow bit-identical in 8-bit output.
    final outer = Rect.fromLTRB(
      math.min(frame.left - 48, hole.left),
      math.min(frame.top - 38, hole.top),
      math.max(frame.right + 48, hole.right),
      math.max(frame.bottom + 60, hole.bottom),
    );
    final scale = devicePixelRatio;
    double pixelLine(double origin, double value, {required bool up}) {
      if (scale == null || !scale.isFinite || scale <= 0.0) {
        return value;
      }
      final pixels = (value - origin) * scale;
      final line = up
          ? (pixels - 1e-3).ceilToDouble()
          : (pixels + 1e-3).floorToDouble();
      return origin + line / scale;
    }

    final shadowRect = frame.shift(const Offset(0, 12)).inflate(2);
    final shadow = RRect.fromRectAndRadius(
      shadowRect,
      Radius.circular(radius * 1.25),
    );
    final shadowPaint = Paint()
      ..color = effectiveOpacity >= 1.0
          ? shadowColor
          : shadowColor.withValues(alpha: shadowColor.a * effectiveOpacity)
      ..maskFilter = const MaskFilter.blur(BlurStyle.normal, 16.5);

    // The shadow is visible only outside the window frame. Emit four pure
    // unclipped rectangular strips around [hole] so none of the wide outer
    // shadow pixels evaluate the even-odd path clip, and isolate the path
    // clip to at most four small corner squares where the rounded corners
    // curve inward. Aliased band clips give every pixel to exactly one band.
    final corner = math.min(holeRadius, hole.shortestSide / 2);
    Path? outsideFrame;
    if (corner > 0.0) {
      final frameShape = RRect.fromRectAndRadius(
        hole,
        Radius.circular(holeRadius),
      );
      outsideFrame = Path()
        ..fillType = PathFillType.evenOdd
        ..addRect(outer)
        ..addRRect(frameShape);
    }
    void band(Rect bounds, {required bool corners}) {
      if (bounds.isEmpty) {
        return;
      }
      canvas
        ..save()
        ..clipRect(bounds, doAntiAlias: false);
      if (corners && outsideFrame != null) {
        canvas.clipPath(outsideFrame);
      }
      canvas
        ..drawRRect(shadow, shadowPaint)
        ..restore();
    }

    band(
      Rect.fromLTRB(outer.left, outer.top, outer.right, hole.top),
      corners: false,
    );
    band(
      Rect.fromLTRB(outer.left, hole.bottom, outer.right, outer.bottom),
      corners: false,
    );
    band(
      Rect.fromLTRB(outer.left, hole.top, hole.left, hole.bottom),
      corners: false,
    );
    band(
      Rect.fromLTRB(hole.right, hole.top, outer.right, hole.bottom),
      corners: false,
    );

    if (corner > 0.0) {
      final topCornersEnd = math.min(
        hole.bottom,
        pixelLine(hole.top, hole.top + corner, up: true),
      );
      final bottomCornersStart = math.max(
        hole.top,
        pixelLine(hole.top, hole.bottom - corner, up: false),
      );
      final leftCornersEnd = math.min(
        hole.right,
        pixelLine(hole.left, hole.left + corner, up: true),
      );
      final rightCornersStart = math.max(
        hole.left,
        pixelLine(hole.left, hole.right - corner, up: false),
      );
      if (bottomCornersStart >= topCornersEnd) {
        if (rightCornersStart >= leftCornersEnd) {
          band(
            Rect.fromLTRB(hole.left, hole.top, leftCornersEnd, topCornersEnd),
            corners: true,
          );
          band(
            Rect.fromLTRB(
              rightCornersStart,
              hole.top,
              hole.right,
              topCornersEnd,
            ),
            corners: true,
          );
          band(
            Rect.fromLTRB(
              hole.left,
              bottomCornersStart,
              leftCornersEnd,
              hole.bottom,
            ),
            corners: true,
          );
          band(
            Rect.fromLTRB(
              rightCornersStart,
              bottomCornersStart,
              hole.right,
              hole.bottom,
            ),
            corners: true,
          );
        } else {
          band(
            Rect.fromLTRB(hole.left, hole.top, hole.right, topCornersEnd),
            corners: true,
          );
          band(
            Rect.fromLTRB(
              hole.left,
              bottomCornersStart,
              hole.right,
              hole.bottom,
            ),
            corners: true,
          );
        }
      } else {
        band(hole, corners: true);
      }
    }
  }

  @override
  bool shouldRepaint(covariant DesktopWindowShadowPainter oldDelegate) {
    return windowId != oldDelegate.windowId ||
        radius != oldDelegate.radius ||
        shadowColor != oldDelegate.shadowColor ||
        opacity != oldDelegate.opacity ||
        frameMargins != oldDelegate.frameMargins ||
        devicePixelRatio != oldDelegate.devicePixelRatio ||
        holeOutset != oldDelegate.holeOutset;
  }
}

typedef DesktopRoundedFrameGeometry = ({
  double borderThickness,
  double edgeHalfWidth,
  double frameThickness,
  double innerRadius,
  double outerRadius,
  double shaderRadius,
});

/// Resolves the coverage geometry used by the window frame.
///
/// The frame and its border stay in logical pixels so they retain the same
/// visual weight on every output. Only the antialiasing fringe is expressed in
/// physical pixels. Capping each half at half the frame thickness keeps the
/// inner and outer transitions from crossing when an unusually small frame is
/// requested.
DesktopRoundedFrameGeometry desktopRoundedFrameGeometry({
  required Size size,
  required double radius,
  required double frameThickness,
  required double borderThickness,
  required double devicePixelRatio,
}) {
  final ratio = devicePixelRatio.isFinite && devicePixelRatio > 0.0
      ? devicePixelRatio
      : 1.0;
  final shortestSide = math.max(0.0, math.min(size.width, size.height));
  final resolvedRadius = math.min(math.max(0.0, radius), shortestSide / 2.0);
  final resolvedFrameThickness = math.min(
    math.max(0.0, frameThickness),
    shortestSide / 2.0,
  );
  final resolvedBorderThickness = math.min(
    math.max(0.0, borderThickness),
    resolvedFrameThickness,
  );
  final edgeHalfWidth = math.min(
    resolvedRadius,
    math.min(0.5 / ratio, resolvedFrameThickness / 2.0),
  );
  return (
    borderThickness: resolvedBorderThickness,
    edgeHalfWidth: edgeHalfWidth,
    frameThickness: resolvedFrameThickness,
    innerRadius: math.max(0.0, resolvedRadius - resolvedFrameThickness),
    outerRadius: resolvedRadius,
    shaderRadius: resolvedRadius + edgeHalfWidth,
  );
}

/// Paints a window's border outside it, [width] wide, with an analytic one-
/// physical-pixel coverage fringe.
///
/// Impeller can therefore render the rounded silhouette smoothly even when
/// the external GLES framebuffer is single-sampled. Four narrow edge strips
/// and four radius-sized corner patches are shaded; no save-layer or output-
/// sized attachment is allocated. The fringe extends half a physical pixel
/// beyond both boundaries so fractional-scale pixels are not dropped before
/// the shader can assign their coverage. Nothing is painted over the window.
class DesktopWindowBorderPainter extends CustomPainter {
  const DesktopWindowBorderPainter({
    this.windowId = 0,
    required this.devicePixelRatio,
    required this.radius,
    required this.width,
    required this.frameColor,
    this.borderColor,
    this.opacity = 1.0,
  });

  final int windowId;
  final double devicePixelRatio;

  /// The window's corner radius; the border's outer one is wider by [width].
  final double radius;
  final double width;
  final Color frameColor;
  final Color? borderColor;
  final double opacity;

  @override
  void paint(Canvas canvas, Size size) {
    final effectiveOpacity = opacity.clamp(0.0, 1.0);
    if (size.isEmpty || width <= 0.0 || effectiveOpacity <= 0.0) {
      return;
    }
    DesktopWindowRenderTelemetry.recordBorderPaint(windowId, size);

    _paintRoundedFrame(
      canvas,
      (Offset.zero & size).inflate(width),
      radius: desktopWindowBorderRadius(radius, width),
      frameThickness: width,
      borderThickness: width,
      devicePixelRatio: _resolvedDevicePixelRatio,
      frameColor: frameColor,
      borderColor: borderColor,
      opacity: effectiveOpacity,
    );
  }

  double get _resolvedDevicePixelRatio =>
      devicePixelRatio.isFinite && devicePixelRatio > 0.0
      ? devicePixelRatio
      : 1.0;

  @override
  bool shouldRepaint(covariant DesktopWindowBorderPainter oldDelegate) {
    return windowId != oldDelegate.windowId ||
        devicePixelRatio != oldDelegate.devicePixelRatio ||
        radius != oldDelegate.radius ||
        width != oldDelegate.width ||
        frameColor != oldDelegate.frameColor ||
        borderColor != oldDelegate.borderColor ||
        opacity != oldDelegate.opacity;
  }
}

void _paintRoundedFrame(
  Canvas canvas,
  Rect frame, {
  required double radius,
  required double frameThickness,
  required double borderThickness,
  required double devicePixelRatio,
  required Color frameColor,
  required Color? borderColor,
  double opacity = 1.0,
}) {
  final geometry = desktopRoundedFrameGeometry(
    size: frame.size,
    radius: radius,
    frameThickness: frameThickness,
    borderThickness: borderThickness,
    devicePixelRatio: devicePixelRatio,
  );
  if (geometry.frameThickness <= 0.0) {
    return;
  }

  final blendedBorderColor = borderColor == null
      ? frameColor
      : Color.alphaBlend(borderColor, frameColor);
  final compositeBorderColor = opacity >= 1.0
      ? blendedBorderColor
      : blendedBorderColor.withValues(alpha: blendedBorderColor.a * opacity);
  if (geometry.outerRadius <= 0.0) {
    _paintSquareFrame(
      canvas,
      frame,
      frameThickness: geometry.frameThickness,
      color: compositeBorderColor,
    );
    return;
  }

  _paintFrameStrips(
    canvas,
    frame,
    radius: geometry.outerRadius,
    frameThickness: geometry.frameThickness,
    edgeHalfWidth: geometry.edgeHalfWidth,
    color: compositeBorderColor,
  );
  _paintFrameCorners(
    canvas,
    frame,
    geometry: geometry,
    color: compositeBorderColor,
  );
}

void _paintSquareFrame(
  Canvas canvas,
  Rect frame, {
  required double frameThickness,
  required Color color,
}) {
  canvas.drawDRRect(
    RRect.fromRectAndRadius(frame, Radius.zero),
    RRect.fromRectAndRadius(frame.deflate(frameThickness), Radius.zero),
    Paint()..color = color,
  );
}

void _paintFrameStrips(
  Canvas canvas,
  Rect frame, {
  required double radius,
  required double frameThickness,
  required double edgeHalfWidth,
  required Color color,
}) {
  final horizontalExtent = Rect.fromLTRB(
    frame.left + radius,
    frame.top,
    frame.right - radius,
    frame.bottom,
  );
  final verticalExtent = Rect.fromLTRB(
    frame.left,
    frame.top + radius,
    frame.right,
    frame.bottom - radius,
  );
  _paintFrameStrip(
    canvas,
    Rect.fromLTRB(
      horizontalExtent.left,
      frame.top - edgeHalfWidth,
      horizontalExtent.right,
      frame.top + frameThickness + edgeHalfWidth,
    ),
    shaderStart: Offset(0, frame.top - edgeHalfWidth),
    shaderEnd: Offset(0, frame.top + frameThickness + edgeHalfWidth),
    frameThickness: frameThickness,
    edgeHalfWidth: edgeHalfWidth,
    color: color,
  );
  _paintFrameStrip(
    canvas,
    Rect.fromLTRB(
      horizontalExtent.left,
      frame.bottom - frameThickness - edgeHalfWidth,
      horizontalExtent.right,
      frame.bottom + edgeHalfWidth,
    ),
    shaderStart: Offset(0, frame.bottom - frameThickness - edgeHalfWidth),
    shaderEnd: Offset(0, frame.bottom + edgeHalfWidth),
    frameThickness: frameThickness,
    edgeHalfWidth: edgeHalfWidth,
    color: color,
  );
  _paintFrameStrip(
    canvas,
    Rect.fromLTRB(
      frame.left - edgeHalfWidth,
      verticalExtent.top,
      frame.left + frameThickness + edgeHalfWidth,
      verticalExtent.bottom,
    ),
    shaderStart: Offset(frame.left - edgeHalfWidth, 0),
    shaderEnd: Offset(frame.left + frameThickness + edgeHalfWidth, 0),
    frameThickness: frameThickness,
    edgeHalfWidth: edgeHalfWidth,
    color: color,
  );
  _paintFrameStrip(
    canvas,
    Rect.fromLTRB(
      frame.right - frameThickness - edgeHalfWidth,
      verticalExtent.top,
      frame.right + edgeHalfWidth,
      verticalExtent.bottom,
    ),
    shaderStart: Offset(frame.right - frameThickness - edgeHalfWidth, 0),
    shaderEnd: Offset(frame.right + edgeHalfWidth, 0),
    frameThickness: frameThickness,
    edgeHalfWidth: edgeHalfWidth,
    color: color,
  );
}

void _paintFrameStrip(
  Canvas canvas,
  Rect rect, {
  required Offset shaderStart,
  required Offset shaderEnd,
  required double frameThickness,
  required double edgeHalfWidth,
  required Color color,
}) {
  if (rect.isEmpty) {
    return;
  }
  final extent = frameThickness + 2.0 * edgeHalfWidth;
  final innerRampStart = 2.0 * edgeHalfWidth / extent;
  final innerRampEnd = frameThickness / extent;
  canvas.drawRect(
    rect,
    Paint()
      ..isAntiAlias = false
      ..shader = ui.Gradient.linear(
        shaderStart,
        shaderEnd,
        <Color>[
          color.withValues(alpha: 0.0),
          color,
          color,
          color.withValues(alpha: 0.0),
        ],
        <double>[0.0, innerRampStart, innerRampEnd, 1.0],
      ),
  );
}

void _paintFrameCorners(
  Canvas canvas,
  Rect frame, {
  required DesktopRoundedFrameGeometry geometry,
  required Color color,
}) {
  final centers = <Offset>[
    Offset(frame.left + geometry.outerRadius, frame.top + geometry.outerRadius),
    Offset(
      frame.right - geometry.outerRadius,
      frame.top + geometry.outerRadius,
    ),
    Offset(
      frame.right - geometry.outerRadius,
      frame.bottom - geometry.outerRadius,
    ),
    Offset(
      frame.left + geometry.outerRadius,
      frame.bottom - geometry.outerRadius,
    ),
  ];
  final fringe = geometry.edgeHalfWidth;
  final cornerRects = <Rect>[
    Rect.fromLTRB(
      frame.left - fringe,
      frame.top - fringe,
      centers[0].dx,
      centers[0].dy,
    ),
    Rect.fromLTRB(
      centers[1].dx,
      frame.top - fringe,
      frame.right + fringe,
      centers[1].dy,
    ),
    Rect.fromLTRB(
      centers[2].dx,
      centers[2].dy,
      frame.right + fringe,
      frame.bottom + fringe,
    ),
    Rect.fromLTRB(
      frame.left - fringe,
      centers[3].dy,
      centers[3].dx,
      frame.bottom + fringe,
    ),
  ];
  final profile = _frameCornerProfile(geometry, color: color);
  final paint = Paint()..isAntiAlias = false;
  for (var index = 0; index < centers.length; index++) {
    paint.shader = ui.Gradient.radial(
      centers[index],
      geometry.shaderRadius,
      profile.colors,
      profile.stops,
    );
    canvas.drawRect(cornerRects[index], paint);
  }
}

({List<Color> colors, List<double> stops}) _frameCornerProfile(
  DesktopRoundedFrameGeometry geometry, {
  required Color color,
}) {
  final transparent = color.withValues(alpha: 0.0);
  final shaderRadius = geometry.shaderRadius;
  final innerStart = math.max(
    0.0,
    geometry.innerRadius - geometry.edgeHalfWidth,
  );
  final innerEnd = geometry.innerRadius + geometry.edgeHalfWidth;
  final outerStart = math.max(
    innerEnd,
    geometry.outerRadius - geometry.edgeHalfWidth,
  );
  final fillsCenter = geometry.innerRadius <= 0.0;

  return (
    colors: <Color>[
      fillsCenter ? color : transparent,
      color,
      color,
      transparent,
    ],
    stops: <double>[
      innerStart / shaderRadius,
      innerEnd / shaderRadius,
      outerStart / shaderRadius,
      1.0,
    ],
  );
}
