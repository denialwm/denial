import 'dart:math' as math;

import 'package:material_ui/material_ui.dart' show Icons;
import 'package:flutter/rendering.dart';

import '../../state/reference_shell_metrics.dart';
import 'shade_live_scope.dart';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/system_services.dart';
import 'package:denial_flutter_sdk/theme_engine.dart';

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart';

/// The status row's one set of sizes, shared by the status bar, the shade
/// header and the lock screen.
///
/// Every mark is drawn [iconHeight] tall in a box the size of its ink, and
/// every label is placed by the centre of its capitals ([StatusCapCentred]),
/// so the whole row shares one centre line and the gaps between the boxes are
/// the gaps the eye sees.
@immutable
class StatusRowMetrics {
  const StatusRowMetrics([this.scale = 1]);

  final double scale;

  double get _scale => ReferenceShellMetrics.statusRowScale * scale;

  /// The height of every mark: the status clock's capitals.
  double get iconHeight => _grid * _scale;

  /// Labels beside marks ("5G", "52%").
  double get labelSize => 14 * _scale;

  /// Between a label and its mark.
  double get labelGap => 3.5 * _scale;

  /// Between groups: cellular, Wi-Fi, battery.
  double get groupGap => 8 * _scale;

  double get signalWidth => _signalWidth * _scale;
  double get wifiWidth => _wifiWidth * _scale;
  double get batteryWidth => _batteryWidth * _scale;
}

/// The marks are designed on a grid this many units tall.
const double _grid = 13;

/// Unlit bars and arcs, still visible so the scale reads at a glance.
const double _dimAlpha = 0.3;

/// The battery's outline and nub.
const double _outlineAlpha = 0.5;

/// Capital height over font size. Sans faces the shell falls back to keep
/// theirs between 0.69 (Ubuntu, Cantarell) and 0.73 (DejaVu, Source Han
/// Sans), a few hundredths of a pixel at status sizes.
const double statusCapHeightRatio = 0.71;

/// Places one line of text so the centre of its capitals and figures sits at
/// the middle of a box [extent] tall.
///
/// A line box keeps room for descenders below the baseline, so centring the
/// box puts capitals and figures above the centre of the marks beside them.
/// This box reads the laid out text's own baseline instead, so it holds for
/// whichever font the text resolves to.
class StatusCapCentred extends SingleChildRenderObjectWidget {
  const StatusCapCentred({
    super.key,
    required this.extent,
    required this.fontSize,
    required Widget super.child,
  });

  final double extent;

  /// The text's unscaled font size; the text scaler applies as it does to
  /// the text.
  final double fontSize;

  double _capHeight(BuildContext context) =>
      MediaQuery.textScalerOf(context).scale(fontSize) * statusCapHeightRatio;

  @override
  RenderObject createRenderObject(BuildContext context) =>
      _RenderCapCentred(extent, _capHeight(context));

  @override
  void updateRenderObject(BuildContext context, RenderObject renderObject) {
    (renderObject as _RenderCapCentred)
      ..extent = extent
      ..capHeight = _capHeight(context);
  }
}

class _RenderCapCentred extends RenderShiftedBox {
  _RenderCapCentred(this._extent, this._capHeight) : super(null);

  double _extent;
  set extent(double value) {
    if (value == _extent) return;
    _extent = value;
    markNeedsLayout();
  }

  double _capHeight;
  set capHeight(double value) {
    if (value == _capHeight) return;
    _capHeight = value;
    markNeedsLayout();
  }

  BoxConstraints _childConstraints(BoxConstraints constraints) =>
      BoxConstraints(maxWidth: constraints.maxWidth);

  /// The text engine draws a line's glyphs on its baseline rounded to a
  /// whole logical pixel, so the rounded baseline is the one to centre.
  double _top(double baseline) =>
      _extent / 2 + _capHeight / 2 - baseline.roundToDouble();

  @override
  double computeMinIntrinsicHeight(double width) => _extent;

  @override
  double computeMaxIntrinsicHeight(double width) => _extent;

  @override
  Size computeDryLayout(covariant BoxConstraints constraints) {
    final width =
        child?.getDryLayout(_childConstraints(constraints)).width ?? 0;
    return constraints.constrain(Size(width, _extent));
  }

  @override
  double? computeDryBaseline(
    covariant BoxConstraints constraints,
    TextBaseline baseline,
  ) {
    final child = this.child;
    if (child == null) return null;
    final childConstraints = _childConstraints(constraints);
    final childBaseline = child.getDryBaseline(childConstraints, baseline);
    if (childBaseline == null) return null;
    final alphabetic =
        child.getDryBaseline(childConstraints, TextBaseline.alphabetic) ??
        child.getDryLayout(childConstraints).height;
    return childBaseline + _top(alphabetic);
  }

  @override
  void performLayout() {
    final child = this.child;
    if (child == null) {
      size = constraints.constrain(Size(0, _extent));
      return;
    }
    child.layout(_childConstraints(constraints), parentUsesSize: true);
    final baseline =
        child.getDistanceToBaseline(TextBaseline.alphabetic) ??
        child.size.height;
    size = constraints.constrain(Size(child.size.width, _extent));
    (child.parentData! as BoxParentData).offset = Offset(0, _top(baseline));
  }
}

/// A label in the status row: bold, tabular figures, cap-centred on the
/// marks.
class _StatusLabel extends StatelessWidget {
  const _StatusLabel({
    required this.text,
    required this.metrics,
    required this.color,
  });

  final String text;
  final StatusRowMetrics metrics;
  final Color color;

  @override
  Widget build(BuildContext context) {
    return StatusCapCentred(
      extent: metrics.iconHeight,
      fontSize: metrics.labelSize,
      child: Text(
        text,
        maxLines: 1,
        softWrap: false,
        style: ShellText.base.copyWith(
          color: color,
          fontSize: metrics.labelSize,
          height: 1,
          fontWeight: FontWeight.w700,
          letterSpacing: 0,
          fontFeatures: const [FontFeature.tabularFigures()],
        ),
      ),
    );
  }
}

/// Builds a closed round-capped stadium path along the segment [a]..[b].
Path _capsulePath(Offset a, Offset b, double width) {
  final r = width / 2;
  final delta = b - a;
  final len = delta.distance;
  if (len < 1e-6) {
    return Path()..addOval(Rect.fromCircle(center: a, radius: r));
  }
  final ux = delta.dx / len;
  final uy = delta.dy / len;
  final nx = uy * r;
  final ny = -ux * r;
  final radius = Radius.circular(r);
  return Path()
    ..moveTo(a.dx + nx, a.dy + ny)
    ..lineTo(b.dx + nx, b.dy + ny)
    ..arcToPoint(Offset(b.dx - nx, b.dy - ny), radius: radius)
    ..lineTo(a.dx - nx, a.dy - ny)
    ..arcToPoint(Offset(a.dx + nx, a.dy + ny), radius: radius)
    ..close();
}

/// Builds a closed filled path equivalent to stroking a circular arc with
/// [StrokeCap.round] and [strokeWidth].
Path _roundedArcPath(
  Offset center,
  double radius,
  double startAngle,
  double sweepAngle,
  double strokeWidth,
) {
  final half = strokeWidth / 2;
  final rOut = radius + half;
  final rIn = radius - half;
  final endAngle = startAngle + sweepAngle;
  final c0 = math.cos(startAngle);
  final s0 = math.sin(startAngle);
  final c1 = math.cos(endAngle);
  final s1 = math.sin(endAngle);
  final out0 = Offset(center.dx + rOut * c0, center.dy + rOut * s0);
  final out1 = Offset(center.dx + rOut * c1, center.dy + rOut * s1);
  final in1 = Offset(center.dx + rIn * c1, center.dy + rIn * s1);
  final in0 = Offset(center.dx + rIn * c0, center.dy + rIn * s0);
  final cap = Radius.circular(half);
  final largeArc = sweepAngle.abs() > math.pi;
  return Path()
    ..moveTo(out0.dx, out0.dy)
    ..arcToPoint(out1, radius: Radius.circular(rOut), largeArc: largeArc)
    ..arcToPoint(in1, radius: cap)
    ..arcToPoint(
      in0,
      radius: Radius.circular(rIn),
      largeArc: largeArc,
      clockwise: false,
    )
    ..arcToPoint(out0, radius: cap)
    ..close();
}

/// Builds a closed filled path equivalent to filling a circular sector and
/// stroking it with [StrokeJoin.round] and [joinWidth].
Path _roundedWedgePath(
  Offset origin,
  double radius,
  double startAngle,
  double sweepAngle,
  double joinWidth,
) {
  final r = joinWidth / 2;
  final endAngle = startAngle + sweepAngle;
  final u0 = Offset(math.cos(startAngle), math.sin(startAngle));
  final u1 = Offset(math.cos(endAngle), math.sin(endAngle));
  final n0 = Offset(u0.dy, -u0.dx);
  final n1 = Offset(-u1.dy, u1.dx);
  final cLeft = origin + u0 * radius;
  final cRight = origin + u1 * radius;
  final pLeftIn = cLeft + n0 * r;
  final pLeftOut = origin + u0 * (radius + r);
  final pRightIn = origin + u1 * (radius + r);
  final pRightOut = cRight + n1 * r;
  final pApexIn = origin + n1 * r;
  final pApexOut = origin + n0 * r;
  final corner = Radius.circular(r);
  return Path()
    ..moveTo(pLeftIn.dx, pLeftIn.dy)
    ..arcToPoint(pLeftOut, radius: corner)
    ..arcToPoint(
      pRightIn,
      radius: Radius.circular(radius + r),
      largeArc: sweepAngle > math.pi,
    )
    ..arcToPoint(pRightOut, radius: corner)
    ..lineTo(pApexIn.dx, pApexIn.dy)
    ..arcToPoint(pApexOut, radius: corner)
    ..close();
}

/// Expands a simple counter-clockwise polygon (in Y-down coordinates) outward
/// by [radius], rounding convex corners and intersecting concave notches, so
/// it draws as one filled path equivalent to fill + round-joined stroke.
Path _offsetRoundedCcwPolygon(List<Offset> vertices, double radius) {
  final n = vertices.length;
  final dirs = List<Offset>.generate(n, (i) {
    final d = vertices[(i + 1) % n] - vertices[i];
    return d / d.distance;
  });
  final normals = List<Offset>.generate(
    n,
    (i) => Offset(-dirs[i].dy, dirs[i].dx),
  );
  final path = Path();
  final corner = Radius.circular(radius);
  for (var i = 0; i < n; i++) {
    final prev = (i + n - 1) % n;
    final v = vertices[i];
    final uPrev = dirs[prev];
    final uNext = dirs[i];
    final nPrev = normals[prev];
    final nNext = normals[i];
    final cross = uPrev.dx * uNext.dy - uPrev.dy * uNext.dx;
    if (cross < 0) {
      final start = v + nPrev * radius;
      final end = v + nNext * radius;
      if (i == 0) {
        path.moveTo(start.dx, start.dy);
      } else {
        path.lineTo(start.dx, start.dy);
      }
      path.arcToPoint(end, radius: corner, clockwise: false);
    } else {
      final denom = 1.0 + nPrev.dx * nNext.dx + nPrev.dy * nNext.dy;
      final miter = v + (nPrev + nNext) * (radius / denom);
      if (i == 0) {
        path.moveTo(miter.dx, miter.dy);
      } else {
        path.lineTo(miter.dx, miter.dy);
      }
    }
  }
  return path..close();
}

// Cellular signal --------------------------------------------------------

const double _barWidth = 3;
const double _barGap = 1.5;
const double _barRadius = 1;
const double _signalWidth = 4 * _barWidth + 3 * _barGap;

/// Bar heights over the grid, rising evenly; the first stays a bar, not a
/// dot.
const List<double> _barHeights = [0.38, 0.5867, 0.7933, 1];

/// What the cellular mark says besides the number of bars.
enum CellularMark {
  /// Registered: the lit bars are the signal, none lit is no signal.
  bars,

  /// The SIM is there but no network took it: searching, or no service.
  noService,

  /// The SIM waits for its PIN or PUK.
  locked,

  /// The modem or its manager cannot say: starting, or gone.
  unavailable,
}

/// Four rising bars, lit up to [level], the rest dimmed. A state without a
/// signal dims every bar and marks the empty corner above the short ones.
class SignalGlyph extends StatelessWidget {
  const SignalGlyph({
    super.key,
    this.mark = CellularMark.bars,
    this.level = 0,
    this.height = _grid,
    this.color,
  });

  final CellularMark mark;

  /// Lit bars, 0 to 4.
  final int level;
  final double height;
  final Color? color;

  /// Quarters of a strength percentage, as Wi-Fi rounds its own.
  static int levelOf(int strength) => (strength.clamp(0, 100) / 25).ceil();

  bool get active => mark == CellularMark.bars;

  @override
  Widget build(BuildContext context) {
    final foreground = color ?? context.shellColors.textPrimary;
    return CustomPaint(
      size: Size(height * _signalWidth / _grid, height),
      painter: _SignalPainter(
        mark: mark,
        level: active ? level.clamp(0, 4) : 0,
        color: foreground,
      ),
    );
  }
}

class _SignalPainter extends CustomPainter {
  const _SignalPainter({
    required this.mark,
    required this.level,
    required this.color,
  });

  final CellularMark mark;
  final int level;
  final Color color;

  /// A state without a signal marks the corner the short bars leave empty,
  /// in a box this many units square.
  static const double _badge = 5;

  /// Bars keep this clear of the badge.
  static const double _badgeClearance = 1.1;

  static final Path _badgedClipPath = Path.combine(
    PathOperation.difference,
    Path()..addRect(const Rect.fromLTRB(0, 0, _signalWidth, _grid)),
    Path()..addRRect(
      RRect.fromLTRBR(
        -_badgeClearance,
        -_badgeClearance,
        _badge + _badgeClearance,
        _badge + _badgeClearance,
        const Radius.circular(_badgeClearance + 1),
      ),
    ),
  );

  static final Path _noServicePath = Path.combine(
    PathOperation.union,
    _capsulePath(const Offset(0.75, 0.75), const Offset(4.25, 4.25), 1.45),
    _capsulePath(const Offset(4.25, 0.75), const Offset(0.75, 4.25), 1.45),
  );

  static final Path _lockedPath = Path.combine(
    PathOperation.union,
    Path()
      ..moveTo(0.8, 2.6)
      ..lineTo(0.8, 1.7)
      ..arcToPoint(const Offset(4.2, 1.7), radius: const Radius.circular(1.7))
      ..lineTo(4.2, 2.6)
      ..lineTo(3.2, 2.6)
      ..lineTo(3.2, 1.7)
      ..arcToPoint(
        const Offset(1.8, 1.7),
        radius: const Radius.circular(0.7),
        clockwise: false,
      )
      ..lineTo(1.8, 2.6)
      ..close(),
    Path()
      ..addRRect(RRect.fromLTRBR(0.3, 2.3, 4.7, 5, const Radius.circular(0.7))),
  );

  static final RRect _unavailableStem = RRect.fromLTRBR(
    2.5 - 0.725,
    0.75 - 0.725,
    2.5 + 0.725,
    2.5 + 0.725,
    const Radius.circular(0.725),
  );

  @override
  void paint(Canvas canvas, Size size) {
    canvas.scale(size.height / _grid);
    final lit = Paint()..color = color;
    final dim = Paint()..color = color.withValues(alpha: _dimAlpha);
    final badged = mark != CellularMark.bars;
    canvas.save();
    if (badged) {
      canvas.clipPath(_badgedClipPath);
    }
    for (var i = 0; i < 4; i++) {
      final left = i * (_barWidth + _barGap);
      canvas.drawRRect(
        RRect.fromLTRBR(
          left,
          _grid * (1 - _barHeights[i]),
          left + _barWidth,
          _grid,
          const Radius.circular(_barRadius),
        ),
        i < level ? lit : dim,
      );
    }
    canvas.restore();
    if (!badged) return;
    switch (mark) {
      case CellularMark.bars:
        break;
      case CellularMark.noService:
        canvas.drawPath(_noServicePath, lit);
      case CellularMark.unavailable:
        canvas
          ..drawRRect(_unavailableStem, lit)
          ..drawCircle(const Offset(2.5, 4.25), 0.75, lit);
      case CellularMark.locked:
        // A padlock: a shackle over its body.
        canvas.drawPath(_lockedPath, lit);
    }
  }

  @override
  bool shouldRepaint(_SignalPainter old) =>
      old.mark != mark || old.level != level || old.color != color;
}

// Wi-Fi ------------------------------------------------------------------

/// The fan opens 45 degrees either side of straight up.
const double _wifiHalfAngle = math.pi / 4;

/// Corner rounding of the fan's base wedge.
const double _wifiJoin = 1.6;
const double _wifiArc = 2.4;
const double _wifiGap = 1.5;

/// The fan's point, its ink touching the bottom of the grid.
const double _wifiOriginY = _grid - _wifiJoin / 2;

/// Centre lines of the two arcs: the outer one's ink touches the top.
const double _wifiOuter = _wifiOriginY - _wifiArc / 2;
const double _wifiInner = _wifiOuter - _wifiArc - _wifiGap;

/// The wedge's path radius; its rounded ink reaches [_wifiJoin] / 2 further.
const double _wifiWedge = _wifiInner - _wifiArc / 2 - _wifiGap - _wifiJoin / 2;

/// The outer arc's round caps set the width.
final double _wifiHalfWidth =
    _wifiOuter * math.sin(_wifiHalfAngle) + _wifiArc / 2;
final double _wifiWidth = 2 * _wifiHalfWidth;

/// A Wi-Fi fan of a base wedge and two arcs, lit by signal, the rest dimmed;
/// all dimmed while no network is connected. Drawn rather than an icon so
/// every level has the same ink box as the other marks.
class WifiGlyph extends StatelessWidget {
  const WifiGlyph({
    super.key,
    required this.active,
    this.strength = 0,
    this.level,
    this.height = _grid,
    this.color,
  });

  final bool active;
  final int strength;

  /// Explicit lit segments, 1 to 3, when already quantized by the caller.
  /// When omitted, derived from [strength] via [levelOf].
  final int? level;
  final double height;
  final Color? color;

  /// Lit segments, 1 to 3, while connected.
  static int levelOf(int strength) =>
      (strength.clamp(0, 100) * 3 / 100).ceil().clamp(1, 3);

  @override
  Widget build(BuildContext context) {
    final foreground = color ?? context.shellColors.textPrimary;
    final resolvedLevel = active
        ? (level?.clamp(1, 3) ?? levelOf(strength))
        : 0;
    return CustomPaint(
      size: Size(height * _wifiWidth / _grid, height),
      painter: _WifiPainter(level: resolvedLevel, color: foreground),
    );
  }
}

class _WifiPainter extends CustomPainter {
  const _WifiPainter({required this.level, required this.color});

  final int level;
  final Color color;

  static const double _start = -math.pi / 2 - _wifiHalfAngle;
  static const double _sweep = 2 * _wifiHalfAngle;
  static final Offset _origin = Offset(_wifiHalfWidth, _wifiOriginY);
  static final Path _wedgePath = _roundedWedgePath(
    _origin,
    _wifiWedge,
    _start,
    _sweep,
    _wifiJoin,
  );
  static final Path _innerArcPath = _roundedArcPath(
    _origin,
    _wifiInner,
    _start,
    _sweep,
    _wifiArc,
  );
  static final Path _outerArcPath = _roundedArcPath(
    _origin,
    _wifiOuter,
    _start,
    _sweep,
    _wifiArc,
  );

  @override
  void paint(Canvas canvas, Size size) {
    canvas.scale(size.height / _grid);
    Color tone(int segment) =>
        segment < level ? color : color.withValues(alpha: _dimAlpha);
    // Filled paths avoid stroked drawPath/drawArc and saveLayer so the status
    // bar stays on Stagecraft's direct-draw path without full-screen fallback.
    canvas
      ..drawPath(_wedgePath, Paint()..color = tone(0))
      ..drawPath(_innerArcPath, Paint()..color = tone(1))
      ..drawPath(_outerArcPath, Paint()..color = tone(2));
  }

  @override
  bool shouldRepaint(_WifiPainter old) =>
      old.level != level || old.color != color;
}

// Battery ----------------------------------------------------------------

const double _batteryBody = 22.5;
const double _batteryStroke = 1.3;
const double _batteryInset = 2.4;
const double _batteryNubGap = 1;
const double _batteryNubWidth = 1.6;
const double _batteryNubHeight = 4.6;
const double _batteryWidth = _batteryBody + _batteryNubGap + _batteryNubWidth;

enum _BatteryBadge { none, bolt, plug }

/// A rounded battery with its charge nub, filled to its level: a bolt while
/// charging, a plug while the device runs from the charger and the battery
/// is held.
class _BatteryGlyph extends StatelessWidget {
  const _BatteryGlyph({
    required this.level,
    required this.fill,
    required this.badge,
    required this.height,
    required this.foreground,
  });

  final double level;
  final Color fill;
  final _BatteryBadge badge;
  final double height;
  final Color foreground;

  @override
  Widget build(BuildContext context) {
    return CustomPaint(
      size: Size(height * _batteryWidth / _grid, height),
      painter: _BatteryPainter(
        level: level,
        fill: fill,
        badge: badge,
        outline: foreground.withValues(alpha: _outlineAlpha),
        foreground: foreground,
        onFill: fill.computeLuminance() > 0.4
            ? ShellMediaColors.darkness
            : ShellMediaColors.contrastLight,
      ),
    );
  }
}

class _BatteryPainter extends CustomPainter {
  const _BatteryPainter({
    required this.level,
    required this.fill,
    required this.badge,
    required this.outline,
    required this.foreground,
    required this.onFill,
  });

  final double level;
  final Color fill;
  final _BatteryBadge badge;
  final Color outline;
  final Color foreground;
  final Color onFill;

  @override
  void paint(Canvas canvas, Size size) {
    canvas.scale(size.height / _grid);
    const half = _batteryStroke / 2;
    canvas.drawRRect(
      RRect.fromLTRBR(
        half,
        half,
        _batteryBody - half,
        _grid - half,
        const Radius.circular(_grid / 2 - half),
      ),
      Paint()
        ..color = outline
        ..style = PaintingStyle.stroke
        ..strokeWidth = _batteryStroke,
    );
    const nubLeft = _batteryBody + _batteryNubGap;
    canvas.drawRRect(
      RRect.fromLTRBAndCorners(
        nubLeft,
        (_grid - _batteryNubHeight) / 2,
        nubLeft + _batteryNubWidth,
        (_grid + _batteryNubHeight) / 2,
        topRight: const Radius.circular(_batteryNubWidth / 2),
        bottomRight: const Radius.circular(_batteryNubWidth / 2),
      ),
      Paint()..color = outline,
    );
    // The charge is the inner pill cut at its level, so a low charge keeps
    // its height instead of shrinking to a dot.
    const inner = Rect.fromLTRB(
      _batteryInset,
      _batteryInset,
      _batteryBody - _batteryInset,
      _grid - _batteryInset,
    );
    final charge = level.clamp(0.0, 1.0);
    if (charge > 0) {
      canvas
        ..save()
        ..clipRect(Rect.fromLTWH(inner.left, 0, inner.width * charge, _grid))
        ..drawRRect(
          RRect.fromRectAndRadius(inner, Radius.circular(inner.height / 2)),
          Paint()..color = fill,
        )
        ..restore();
    }
    // The badge takes a colour that reads on the charge where it crosses
    // it, and the foreground over the empty rest.
    final centre = Offset(_batteryBody / 2, _grid / 2);
    final edge = inner.left + inner.width * charge;
    void paintBadge(Rect clip, Color color) {
      canvas
        ..save()
        ..clipRect(clip);
      switch (badge) {
        case _BatteryBadge.none:
          break;
        case _BatteryBadge.bolt:
          _paintBolt(canvas, centre, color);
        case _BatteryBadge.plug:
          _paintPlug(canvas, centre, color);
      }
      canvas.restore();
    }

    if (badge != _BatteryBadge.none) {
      paintBadge(Rect.fromLTRB(0, 0, edge, _grid), onFill);
      paintBadge(Rect.fromLTRB(edge, 0, _batteryWidth, _grid), foreground);
    }
  }

  static final Path _boltPath = () {
    const width = 5.8;
    const height = 9.0;
    Offset at(double x, double y) =>
        Offset((x - 0.5) * width, (y - 0.5) * height);
    return _offsetRoundedCcwPolygon([
      at(0.64, 0),
      at(0.06, 0.58),
      at(0.47, 0.58),
      at(0.36, 1),
      at(0.94, 0.42),
      at(0.53, 0.42),
    ], 0.3);
  }();

  /// A lightning bolt 9 tall, its corners softened.
  static void _paintBolt(Canvas canvas, Offset centre, Color color) {
    canvas
      ..save()
      ..translate(centre.dx, centre.dy)
      ..drawPath(_boltPath, Paint()..color = color)
      ..restore();
  }

  /// A plug lying along the battery, its prongs toward the nub, in a box
  /// 9 wide and 6.5 high.
  static void _paintPlug(Canvas canvas, Offset centre, Color color) {
    const x = 9 / 11;
    const y = 6.5 / 8;
    final origin = centre - const Offset(4.5, 3.25);
    final paint = Paint()..color = color;
    RRect part(
      double left,
      double top,
      double right,
      double bottom,
      double r,
    ) => RRect.fromLTRBR(
      origin.dx + left * x,
      origin.dy + top * y,
      origin.dx + right * x,
      origin.dy + bottom * y,
      Radius.circular(r * x),
    );
    canvas
      ..drawRRect(part(0, 3.4, 3.4, 4.6, 0.4), paint)
      ..drawRRect(part(2.6, 1.2, 7.2, 6.8, 1.4), paint)
      ..drawRRect(part(6.6, 2.1, 10.2, 3.3, 0.5), paint)
      ..drawRRect(part(6.6, 4.7, 10.2, 5.9, 0.5), paint);
  }

  @override
  bool shouldRepaint(_BatteryPainter old) =>
      old.level != level ||
      old.fill != fill ||
      old.badge != badge ||
      old.outline != outline ||
      old.foreground != foreground ||
      old.onFill != onFill;
}

Color _batteryFill(BatteryStatus status, Color foreground) {
  if (status.charging) {
    return ShellTelemetryColors.chargingVooc;
  }
  // The plug is drawn light, as the bolt is: it needs a fill of its own.
  if (status.held) {
    return ShellTelemetryColors.held;
  }
  final capacity = status.capacity;
  if (capacity != null && capacity <= 15) {
    return ShellTelemetryColors.danger;
  }
  return foreground;
}

bool _batteryLow(BatteryStatus status) =>
    !status.charging && status.capacity != null && status.capacity! <= 15;

Widget _batteryGlyph(
  BatteryStatus status,
  StatusRowMetrics metrics,
  Color foreground,
) => _BatteryGlyph(
  level: ((status.capacity ?? 64) / 100.0).clamp(0.0, 1.0),
  fill: _batteryFill(status, foreground),
  badge: status.charging
      ? _BatteryBadge.bolt
      : status.held
      ? _BatteryBadge.plug
      : _BatteryBadge.none,
  height: metrics.iconHeight,
  foreground: foreground,
);

/// The battery, which a theme engine may draw.
Widget _batterySlot(
  BatteryStatus status,
  StatusRowMetrics metrics,
  Color foreground, {
  required bool showPercent,
  required Widget original,
}) => ShellPieceSlot(
  piece: ShellPieces.battery,
  facts: BatteryFacts(
    status: status,
    low: _batteryLow(status),
    showPercent: showPercent,
    height: metrics.iconHeight,
    color: foreground,
  ),
  original: original,
);

/// Battery percentage label before the battery.
class BatteryMark extends StatelessWidget {
  const BatteryMark({
    super.key,
    required this.status,
    this.scale = 1.0,
    this.color,
  });

  final BatteryStatus status;
  final double scale;
  final Color? color;

  @override
  Widget build(BuildContext context) {
    final metrics = StatusRowMetrics(scale);
    final foreground = color ?? context.shellColors.textPrimary;
    final original = Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        _StatusLabel(
          text: status.capacity == null
              ? context.l10n.batteryCapacityUnavailable
              : context.l10n.percentCompact(status.capacity!),
          metrics: metrics,
          color: _batteryLow(status) ? ShellTelemetryColors.danger : foreground,
        ),
        SizedBox(width: metrics.labelGap),
        _batteryGlyph(status, metrics, foreground),
      ],
    );
    return _batterySlot(
      status,
      metrics,
      foreground,
      showPercent: true,
      original: original,
    );
  }
}

/// The battery alone, without its percentage.
class BatteryIconMark extends StatelessWidget {
  const BatteryIconMark({
    super.key,
    required this.status,
    this.scale = 1.0,
    this.color,
  });

  final BatteryStatus status;
  final double scale;
  final Color? color;

  @override
  Widget build(BuildContext context) {
    final foreground = color ?? context.shellColors.textPrimary;
    final metrics = StatusRowMetrics(scale);
    return _batterySlot(
      status,
      metrics,
      foreground,
      showPercent: false,
      original: _batteryGlyph(status, metrics, foreground),
    );
  }
}

// Rows -------------------------------------------------------------------

/// The compact status cluster (signal · wifi · battery) shared by the status
/// bar and the shade header. The connectivity marks bring the gap after them:
/// with neither a SIM nor Wi-Fi there is none.
class StatusCluster extends StatelessWidget {
  const StatusCluster({
    super.key,
    required this.battery,
    this.color,
    this.scale = 1,
  });

  final BatteryStatus battery;
  final Color? color;
  final double scale;

  @override
  Widget build(BuildContext context) {
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        MobileConnectivityMarks(color: color, scale: scale),
        BatteryMark(status: battery, scale: scale, color: color),
      ],
    );
  }
}

/// The status cluster without the battery percentage, for the lock screen.
class StatusIconCluster extends StatelessWidget {
  const StatusIconCluster({
    super.key,
    required this.battery,
    this.color,
    this.scale = 1,
  });

  final BatteryStatus battery;
  final Color? color;
  final double scale;

  @override
  Widget build(BuildContext context) {
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        MobileConnectivityMarks(color: color, scale: scale),
        BatteryIconMark(status: battery, scale: scale, color: color),
      ],
    );
  }
}

/// The cellular mark a snapshot shows, and its lit bars.
({CellularMark mark, int level}) cellularMarkOf(MobileNetworkSnapshot mobile) {
  // The bars show the network's signal whenever the SIM is registered, with
  // or without mobile data.
  final present = mobile.simPresence == MobileSimPresence.present;
  if (present && mobile.radioPowered && mobile.registered && !mobile.locked) {
    return (
      mark: CellularMark.bars,
      level: SignalGlyph.levelOf(mobile.strength),
    );
  }
  if (present && mobile.locked) {
    return (mark: CellularMark.locked, level: 0);
  }
  if (present && mobile.managerAvailable && mobile.radioPowered) {
    return (mark: CellularMark.noService, level: 0);
  }
  return (mark: CellularMark.unavailable, level: 0);
}

enum _CellularSemanticState { connected, locked, unavailable, disconnected }

/// The airplane or the cellular mark, then Wi-Fi while it is connected, each
/// with the gap to what follows.
class MobileConnectivityMarks extends LiveGatedConsumerWidget {
  const MobileConnectivityMarks({super.key, this.color, this.scale = 1});
  final Color? color;
  final double scale;

  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    final wifiLevel = ref.watch(
      networkConnectivityProvider.select((state) {
        final connected = state.snapshot.connectedNetwork;
        return connected == null ? null : WifiGlyph.levelOf(connected.strength);
      }),
    );
    final cellular = ref.watch(
      mobileNetworkProvider.select((discovery) {
        final lastMobile = discovery.value ?? const MobileNetworkSnapshot();
        final mobile = discovery.isLoading || discovery.hasError
            ? lastMobile.unavailable()
            : lastMobile;
        final radioOffline = mobile.modemPath != null && !mobile.radioPowered;
        if (radioOffline || !mobile.showCellular) {
          return (
            radioOffline: radioOffline,
            showCellular: false,
            mark: CellularMark.unavailable,
            level: 0,
            technology: '',
            semanticState: _CellularSemanticState.unavailable,
          );
        }
        final mark = cellularMarkOf(mobile);
        // The technology shows, before the bars, while data runs over it.
        final technology = mobile.cellularWorking ? mobile.technology : '';
        final semanticState = mobile.cellularWorking
            ? _CellularSemanticState.connected
            : mark.mark == CellularMark.locked
            ? _CellularSemanticState.locked
            : mobile.simPresence == MobileSimPresence.unknown ||
                  !mobile.managerAvailable
            ? _CellularSemanticState.unavailable
            : _CellularSemanticState.disconnected;
        return (
          radioOffline: false,
          showCellular: true,
          mark: mark.mark,
          level: mark.level,
          technology: technology,
          semanticState: semanticState,
        );
      }),
    );
    final airplaneMode =
        ref.watch(airplaneModeProvider.select((state) => state.enabled)) ||
        cellular.radioOffline;
    final foreground = color ?? context.shellColors.textPrimary;
    final metrics = StatusRowMetrics(scale);
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        if (airplaneMode) ...[
          Semantics(
            label: 'Airplane mode',
            child: _AirplaneGlyph(metrics: metrics, color: foreground),
          ),
          SizedBox(width: metrics.groupGap),
        ] else if (cellular.showCellular) ...[
          Semantics(
            // The technology is the value, not text merged into the label.
            excludeSemantics: true,
            value: cellular.technology,
            label: switch (cellular.semanticState) {
              _CellularSemanticState.connected => context.l10n.mobileConnected,
              _CellularSemanticState.locked => context.l10n.simLocked,
              _CellularSemanticState.unavailable =>
                context.l10n.mobileUnavailable,
              _CellularSemanticState.disconnected =>
                context.l10n.mobileDisconnected,
            },
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                if (cellular.technology.isNotEmpty) ...[
                  _StatusLabel(
                    text: cellular.technology,
                    metrics: metrics,
                    color: foreground,
                  ),
                  SizedBox(width: metrics.labelGap),
                ],
                SignalGlyph(
                  mark: cellular.mark,
                  level: cellular.level,
                  height: metrics.iconHeight,
                  color: foreground,
                ),
              ],
            ),
          ),
          SizedBox(width: metrics.groupGap),
        ],
        if (wifiLevel != null) ...[
          WifiGlyph(
            active: true,
            level: wifiLevel,
            height: metrics.iconHeight,
            color: foreground,
          ),
          SizedBox(width: metrics.groupGap),
        ],
      ],
    );
  }
}

/// The airplane, its ink as tall as the other marks.
class _AirplaneGlyph extends StatelessWidget {
  const _AirplaneGlyph({required this.metrics, required this.color});

  final StatusRowMetrics metrics;
  final Color color;

  /// The rounded airplane's ink spans this much of its icon box.
  static const double _ink = 20 / 24;

  @override
  Widget build(BuildContext context) {
    final height = metrics.iconHeight;
    return SizedBox.square(
      dimension: height,
      child: OverflowBox(
        maxWidth: height / _ink,
        maxHeight: height / _ink,
        child: Icon(
          Icons.airplanemode_active_rounded,
          size: height / _ink,
          color: color,
        ),
      ),
    );
  }
}
