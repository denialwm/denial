import 'dart:math' as math;

import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:flutter/gestures.dart';
import 'package:flutter/scheduler.dart';
import 'package:flutter/widgets.dart';

import 'package:denial_flutter_sdk/effects.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';

import '../liquid/liquid.dart';
import '../liquid/water_reveal.dart' show LiquidRevealScope;
import 'shade_reference_geometry.dart';

/// The shade's vertical brightness and volume slider, filled with liquid
/// as the volume indicator is (`docs/LIQUID_MOTION.md`).
///
/// A finger moves the level from where it was, directly; a tap pours it to
/// the tapped height. Past either end the bar stretches like rubber. A
/// change from elsewhere pours in and tugs the bar toward it, and when the
/// shade reveals the bar the level pours up from empty.
///
/// Without a [value], nothing reports the level: the bar shows empty and
/// dimmed, reads as unavailable and takes no input but a long press.
///
/// A finger held still on the bar is a long press: [onLongPress] runs and
/// the level stays where it was.
class LiquidRangeBar extends StatefulWidget {
  const LiquidRangeBar({
    super.key,
    required this.icon,
    required this.value,
    required this.trackColor,
    required this.onChanged,
    required this.onChangeEnd,
    this.onChangeStart,
    this.onLongPress,
    this.iconScale = 1,
    this.least = 0,
    this.valueText,
  });

  final IconData icon;
  final double? value;
  final Color trackColor;
  final ValueChanged<double> onChanged;
  final ValueChanged<double> onChangeEnd;
  final VoidCallback? onChangeStart;
  final VoidCallback? onLongPress;
  final double iconScale;

  /// The lowest level that can be set.
  final double least;

  /// What a level reads as to a screen reader; a percentage without it.
  final String Function(double value)? valueText;

  @override
  State<LiquidRangeBar> createState() => _LiquidRangeBarState();
}

class _LiquidRangeBarState extends State<LiquidRangeBar>
    with SingleTickerProviderStateMixin {
  static const double _step = 0.05;

  /// A drag starts after this much travel; the travel before it counts.
  static const double _touchSlop = 4;

  /// Rubber reach inside the grid, where the gutter is narrow.
  static const double _reach = 12;

  late final _LiquidBarMotion _motion = _LiquidBarMotion(
    this,
    widget.value ?? 0,
  );
  ValueListenable<double>? _reveal;
  double _revealValue = 0;
  double _dragStart = 0;
  double _dragTravel = 0;
  bool _dragging = false;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _motion
      ..reduced = liquidMotionReducedOf(context)
      ..subtle = liquidMotionSubtleOf(context);
    final reveal = LiquidRevealScope.maybeOf(context);
    if (reveal != _reveal) {
      _reveal?.removeListener(_revealChanged);
      _reveal = reveal?..addListener(_revealChanged);
      _revealValue = reveal?.value ?? 1;
    }
  }

  @override
  void didUpdateWidget(covariant LiquidRangeBar oldWidget) {
    super.didUpdateWidget(oldWidget);
    // While the finger holds the bar, the value coming back is its own.
    if (!_dragging) _motion.pour(widget.value ?? 0, tug: true);
  }

  @override
  void dispose() {
    _reveal?.removeListener(_revealChanged);
    _motion.dispose();
    super.dispose();
  }

  void _revealChanged() {
    final value = _reveal!.value;
    // Once the bead has stretched into the bar, the level pours up.
    if (_revealValue < 0.6 && value >= 0.6 && !_dragging) {
      _motion.pourFromEmpty(widget.value ?? 0);
    }
    _revealValue = value;
  }

  void _dragStarted(DragStartDetails details) {
    _dragging = true;
    _dragStart = _motion.target;
    _dragTravel = 0;
    widget.onChangeStart?.call();
    _motion.grab(true);
  }

  void _dragUpdated(DragUpdateDetails details, double height) {
    _dragTravel += details.delta.dy;
    final raw = _dragStart - _dragTravel / math.max(1.0, height);
    _motion.follow(raw, height, _reach, widget.least);
    widget.onChanged(raw.clamp(widget.least, 1.0).toDouble());
  }

  void _dragEnded() {
    if (!_dragging) return;
    _dragging = false;
    _motion.release();
    widget.onChangeEnd(_motion.target);
  }

  void _tapped(TapUpDetails details, double height) {
    if (height <= 0) return;
    final value = (1 - details.localPosition.dy / height)
        .clamp(widget.least, 1.0)
        .toDouble();
    widget.onChangeStart?.call();
    _motion.pour(value, tug: true);
    widget.onChanged(value);
    widget.onChangeEnd(value);
  }

  void _adjust(double delta) {
    final next = (_motion.target + delta).clamp(widget.least, 1.0).toDouble();
    if (next == _motion.target) return;
    widget.onChangeStart?.call();
    _motion.pour(next, tug: true);
    widget.onChanged(next);
    widget.onChangeEnd(next);
  }

  void _handlePointerSignal(PointerSignalEvent event) {
    if (event is! PointerScrollEvent || event.scrollDelta.dy == 0) return;
    GestureBinding.instance.pointerSignalResolver.register(
      event,
      (_) => _adjust(-event.scrollDelta.dy.sign * _step),
    );
  }

  @override
  Widget build(BuildContext context) {
    final theme = ShellTheme.of(context);
    final colors = context.shellColors;
    final available = widget.value != null;
    Color dim(Color color) =>
        available ? color : color.withValues(alpha: color.a * 0.45);
    final palette = _LiquidBarColors(
      track: dim(theme.cardColor(widget.trackColor)),
      rim: dim(colors.hairlineSoft),
      fill: dim(theme.accent),
      ink: dim(colors.panelText),
      inkOnFill: dim(theme.accentPalette.onPrimary),
    );
    String read(double value) =>
        widget.valueText?.call(value) ?? '${(value * 100).round()}%';
    final level = _motion.target;
    final media = MediaQuery.of(context);
    final bar = LayoutBuilder(
      builder: (context, constraints) {
        final height = constraints.maxHeight;
        final radius = theme.scaledRadius(ShadeReferenceGeometry.cardRadius);
        return Listener(
          onPointerSignal: _handlePointerSignal,
          // A short slop: the bar answers almost at once, and the travel
          // before the drag starts still counts.
          child: MediaQuery(
            data: media.copyWith(
              gestureSettings: const DeviceGestureSettings(
                touchSlop: _touchSlop,
              ),
            ),
            child: GestureDetector(
              behavior: HitTestBehavior.opaque,
              dragStartBehavior: DragStartBehavior.down,
              onTapUp: (details) => _tapped(details, height),
              onLongPress: widget.onLongPress,
              onVerticalDragStart: _dragStarted,
              onVerticalDragUpdate: (details) => _dragUpdated(details, height),
              onVerticalDragEnd: (_) => _dragEnded(),
              onVerticalDragCancel: _dragEnded,
              child: RepaintBoundary(
                child: Stack(
                  clipBehavior: Clip.none,
                  fit: StackFit.expand,
                  children: [
                    _LiquidBarOuter(
                      motion: _motion,
                      boxSize: constraints.biggest,
                      grouped: BackdropGroup.of(context) != null,
                      canBlur: theme.effectivePanelOpacity < 1,
                      radius: radius,
                      child: RepaintBoundary(
                        child: CustomPaint(
                          painter: _LiquidBarPainter(
                            motion: _motion,
                            colors: palette,
                            radius: radius,
                            icon: widget.icon,
                            iconSize: 24 * widget.iconScale,
                            textDirection: Directionality.of(context),
                          ),
                        ),
                      ),
                    ),
                  ],
                ),
              ),
            ),
          ),
        );
      },
    );
    if (!available) {
      final dimmed = IgnorePointer(child: bar);
      return Semantics(
        slider: true,
        enabled: false,
        value: context.l10n.commonUnavailable,
        child: widget.onLongPress == null
            ? dimmed
            : GestureDetector(
                behavior: HitTestBehavior.opaque,
                onLongPress: widget.onLongPress,
                child: dimmed,
              ),
      );
    }
    return Semantics(
      slider: true,
      value: read(level),
      increasedValue: read((level + _step).clamp(0.0, 1.0)),
      decreasedValue: read((level - _step).clamp(0.0, 1.0)),
      onIncrease: () => _adjust(_step),
      onDecrease: () => _adjust(-_step),
      child: bar,
    );
  }
}

class _LiquidBarOuter extends StatefulWidget {
  const _LiquidBarOuter({
    required this.motion,
    required this.boxSize,
    required this.grouped,
    required this.canBlur,
    required this.radius,
    required this.child,
  });

  final _LiquidBarMotion motion;
  final Size boxSize;
  final bool grouped;
  final bool canBlur;
  final double radius;
  final Widget child;

  @override
  State<_LiquidBarOuter> createState() => _LiquidBarOuterState();
}

class _LiquidBarOuterState extends State<_LiquidBarOuter> {
  late Rect _shape = widget.motion.shape(widget.boxSize);
  late bool _full = widget.motion.level >= 1;

  @override
  void initState() {
    super.initState();
    widget.motion.addListener(_onMotion);
  }

  @override
  void didUpdateWidget(covariant _LiquidBarOuter oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.motion != widget.motion) {
      oldWidget.motion.removeListener(_onMotion);
      widget.motion.addListener(_onMotion);
    }
    if (oldWidget.motion != widget.motion ||
        oldWidget.boxSize != widget.boxSize) {
      _shape = widget.motion.shape(widget.boxSize);
      _full = widget.motion.level >= 1;
    }
  }

  @override
  void dispose() {
    widget.motion.removeListener(_onMotion);
    super.dispose();
  }

  void _onMotion() {
    final nextShape = widget.motion.shape(widget.boxSize);
    final nextFull = widget.motion.level >= 1;
    if (nextShape != _shape || nextFull != _full) {
      setState(() {
        _shape = nextShape;
        _full = nextFull;
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    return Positioned.fromRect(
      rect: _shape,
      // The bar paints above its glass, as the tiles do,
      // not inside the blur's own pass.
      child: ShellBackdropBlur(
        grouped: widget.grouped,
        blur: !_full && widget.canBlur,
        borderRadius: BorderRadius.circular(
          math.min(widget.radius, _shape.shortestSide / 2),
        ),
        child: widget.child,
      ),
    );
  }
}

@immutable
class _LiquidBarColors {
  const _LiquidBarColors({
    required this.track,
    required this.rim,
    required this.fill,
    required this.ink,
    required this.inkOnFill,
  });

  final Color track;
  final Color rim;
  final Color fill;
  final Color ink;
  final Color inkOnFill;

  @override
  bool operator ==(Object other) =>
      other is _LiquidBarColors &&
      other.track == track &&
      other.rim == rim &&
      other.fill == fill &&
      other.ink == ink &&
      other.inkOnFill == inkOnFill;

  @override
  int get hashCode => Object.hash(track, rim, fill, ink, inkOnFill);
}

class _LiquidBarMotion extends ChangeNotifier {
  _LiquidBarMotion(TickerProvider vsync, double value)
    : _level = LiquidTuning.level(value.clamp(0.0, 1.0).toDouble()) {
    _ticker = vsync.createTicker(_tick);
  }

  late final Ticker _ticker;
  Duration _last = Duration.zero;
  final LiquidSpring _level;
  final LiquidSpring _surface = LiquidTuning.surface();
  final LiquidSpring _stretch = LiquidTuning.stretch();
  final LiquidSpring _grabbed = LiquidTuning.grab();
  double _time = 0;
  double _frameDt = 1 / 120;
  double _height = 140;
  bool _dragging = false;
  bool reduced = false;
  set subtle(bool next) => _springs.makeSubtle(next);

  double get level => _level.value.clamp(0.0, 1.0).toDouble();
  double get target => _level.target.clamp(0.0, 1.0).toDouble();
  double get surface => _surface.value;
  double get grabbed => _grabbed.value;
  double get time => _time;

  void pour(double value, {bool tug = false}) {
    final next = value.clamp(0.0, 1.0).toDouble();
    final change = next - _level.target;
    if (change.abs() < 0.001) return;
    _level.target = next;
    if (tug) _stretch.velocity += change.sign * LiquidTuning.stepKick;
    _start();
  }

  void pourFromEmpty(double value) {
    _level.set(0);
    _level.target = value.clamp(0.0, 1.0).toDouble();
    _stretch.velocity += LiquidTuning.stepKick;
    _start();
  }

  void grab(bool down) {
    _dragging = down;
    _grabbed.target = down ? 1 : 0;
    _start();
  }

  void follow(double raw, double height, double reach, double least) {
    _height = height;
    final value = raw.clamp(least, 1.0).toDouble();
    final dt = math.max(_frameDt, 1 / 240);
    _level.velocity = LiquidTuning.fingerVelocity(
      _level.velocity,
      (value - _level.value) / dt,
    );
    _level.value = value;
    _level.target = value;
    final over = raw > 1 ? raw - 1 : (raw < least ? raw - least : 0.0);
    final rubber = LiquidTuning.rubber(over * height, reach: reach);
    _stretch
      ..value = rubber
      ..target = rubber
      ..velocity = 0;
    _start();
  }

  void release() {
    _dragging = false;
    _grabbed.target = 0;
    _stretch.target = 0;
    _start();
  }

  List<LiquidSpring> get _springs => [_level, _surface, _stretch, _grabbed];

  void _start() {
    if (reduced) {
      for (final spring in _springs) {
        spring.settle();
      }
      _surface.set(0);
      if (!_dragging) _stretch.set(0);
      notifyListeners();
      return;
    }
    if (!_ticker.isActive) {
      _last = Duration.zero;
      _ticker.start();
    }
  }

  void _tick(Duration elapsed) {
    final dt = _last == Duration.zero
        ? 1 / 120
        : ((elapsed - _last).inMicroseconds / 1e6).clamp(0.0, 1 / 30);
    _last = elapsed;
    _frameDt = dt;
    _time += dt;
    if (!_dragging) {
      _level.step(dt);
      _stretch.step(dt);
    }
    _surface.target = LiquidTuning.surfaceTarget(_level.velocity * _height);
    _surface.step(dt);
    _grabbed.step(dt);
    if (_dragging) _level.velocity *= LiquidTuning.fingerDecay(dt);
    notifyListeners();
    final resting =
        !_dragging &&
        _level.resting(0.0005) &&
        _surface.resting(0.05) &&
        _stretch.resting(0.05) &&
        _grabbed.resting(0.001);
    if (resting) {
      for (final spring in _springs) {
        spring.settle();
      }
      _ticker.stop();
      notifyListeners();
    }
  }

  /// The bar now, in its own box: it swells a little under the finger and
  /// stretches past the end it is pulled at, thinning as it does.
  Rect shape(Size size) {
    _height = size.height;
    final stretch = _stretch.value;
    final swell = 3 * _grabbed.value;
    final thin = size.width * 0.03 * (stretch.abs() / 10).clamp(0.0, 1.5);
    return Rect.fromLTRB(
      -swell + thin / 2,
      -swell - math.max(0.0, stretch),
      size.width + swell - thin / 2,
      size.height + swell + math.max(0.0, -stretch),
    );
  }

  @override
  void dispose() {
    _ticker.dispose();
    super.dispose();
  }
}

class _LiquidBarPainter extends CustomPainter {
  _LiquidBarPainter({
    required this.motion,
    required this.colors,
    required this.radius,
    required this.icon,
    required this.iconSize,
    required this.textDirection,
  }) : super(repaint: motion);

  final _LiquidBarMotion motion;
  final _LiquidBarColors colors;
  final double radius;
  final IconData icon;
  final double iconSize;
  final TextDirection textDirection;

  /// Laid-out glyphs by text, size and base ink; fades modulate opacity at
  /// paint time so they do not thrash this cache.
  static final Map<(String, double, int), TextPainter> _glyphs = {};

  @override
  void paint(Canvas canvas, Size size) {
    final rect = Offset.zero & size;
    final shape = RRect.fromRectAndRadius(
      rect,
      Radius.circular(math.min(radius, size.shortestSide / 2)),
    );
    final level = motion.level;
    final bulge = motion.surface;
    final calm = bulge.abs() < 1e-3;
    final fillY = size.height * (1 - level);
    Path? fillPath;

    if (calm && level >= 1) {
      canvas.drawRRect(shape, Paint()..color = colors.fill);
    } else {
      canvas.drawRRect(shape, Paint()..color = colors.track);
      if (calm) {
        if (level > 0) {
          canvas.save();
          canvas.clipRRect(shape);
          canvas.drawRect(
            Rect.fromLTRB(0, fillY, size.width, size.height),
            Paint()..color = colors.fill,
          );
          canvas.restore();
        }
      } else if (level > 0 || bulge.abs() > 0.5) {
        fillPath = liquidFillPath(
          size,
          level: level,
          bulge: bulge,
          time: motion.time,
        );
        canvas.save();
        canvas.clipRRect(shape);
        canvas.drawPath(fillPath, Paint()..color = colors.fill);
        canvas.restore();
      }
    }
    canvas.drawRRect(
      shape.deflate(0.5),
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1
        ..color = colors.rim,
    );

    // The glyph and, under the finger, the number: in ink over the track
    // and in the fill's ink where the liquid covers them.
    final grabbed = motion.grabbed.clamp(0.0, 1.0);
    final glyph = String.fromCharCode(icon.codePoint);
    final iconCentre = Offset(
      size.width / 2,
      size.height - math.max(22.0, 5 + iconSize / 2),
    );
    final number = '${(level * 100).round()}';
    final numberCentre = Offset(size.width / 2, 22);

    // Convex hull bound of the liquid surface curve: outside [waveMinY, waveMaxY]
    // a glyph lies wholly in dry ink or wholly in fill ink and needs no clip.
    final wavePad = calm ? 0.0 : bulge.abs() + 1.0;
    final waveMinY = fillY - wavePad;
    final waveMaxY = fillY + wavePad;

    Path? dryPath;
    void paintSplit(
      TextPainter dryPainter,
      TextPainter wetPainter,
      Offset topLeft,
      double height,
    ) {
      final top = topLeft.dy;
      final bottom = top + height;
      if (bottom <= waveMinY) {
        dryPainter.paint(canvas, topLeft);
        return;
      }
      if (top >= waveMaxY) {
        wetPainter.paint(canvas, topLeft);
        return;
      }
      if (calm) {
        canvas.save();
        canvas.clipRect(Rect.fromLTRB(0, 0, size.width, fillY));
        dryPainter.paint(canvas, topLeft);
        canvas.restore();
        canvas.save();
        canvas.clipRect(Rect.fromLTRB(0, fillY, size.width, size.height));
        wetPainter.paint(canvas, topLeft);
        canvas.restore();
        return;
      }
      final fill = fillPath ??= liquidFillPath(
        size,
        level: level,
        bulge: bulge,
        time: motion.time,
      );
      dryPath ??= Path()
        ..fillType = PathFillType.evenOdd
        ..addRect(rect)
        ..addPath(fill, Offset.zero);
      canvas.save();
      canvas.clipPath(dryPath!);
      dryPainter.paint(canvas, topLeft);
      canvas.restore();
      canvas.save();
      canvas.clipPath(fill);
      wetPainter.paint(canvas, topLeft);
      canvas.restore();
    }

    final iconDry = _text(glyph, iconSize, colors.ink, icon: icon);
    final iconWet = _text(glyph, iconSize, colors.inkOnFill, icon: icon);
    paintSplit(
      iconDry,
      iconWet,
      iconCentre - Offset(iconDry.width, iconDry.height) / 2,
      iconDry.height,
    );

    if (grabbed > 0.02) {
      // Quantize fade alpha to keep the glyph cache bounded while avoiding
      // saveLayer-overlap direct-draw fallbacks.
      final alpha = grabbed >= 1
          ? 1.0
          : (grabbed * 16).round().clamp(1, 16) / 16.0;
      Color fade(Color ink) =>
          alpha >= 1.0 ? ink : ink.withValues(alpha: ink.a * alpha);
      final labelDry = _text(number, 14, fade(colors.ink));
      final labelWet = _text(number, 14, fade(colors.inkOnFill));
      paintSplit(
        labelDry,
        labelWet,
        numberCentre - Offset(labelDry.width, labelDry.height) / 2,
        labelDry.height,
      );
    }
  }

  TextPainter _text(String text, double size, Color color, {IconData? icon}) {
    final key = (text, size, color.toARGB32());
    final cached = _glyphs[key];
    if (cached != null) return cached;
    if (_glyphs.length >= 96) {
      for (final painter in _glyphs.values) {
        painter.dispose();
      }
      _glyphs.clear();
    }
    return _glyphs[key] = TextPainter(
      text: TextSpan(
        text: text,
        style: TextStyle(
          fontSize: size,
          color: color,
          fontFamily: icon?.fontFamily,
          package: icon?.fontPackage,
          fontWeight: icon == null ? FontWeight.w600 : null,
          fontFeatures: icon == null
              ? const [FontFeature.tabularFigures()]
              : null,
          height: icon == null ? null : 1,
        ),
      ),
      textDirection: textDirection,
    )..layout();
  }

  @override
  bool shouldRepaint(_LiquidBarPainter oldDelegate) =>
      oldDelegate.motion != motion ||
      oldDelegate.colors != colors ||
      oldDelegate.radius != radius ||
      oldDelegate.icon != icon ||
      oldDelegate.iconSize != iconSize ||
      oldDelegate.textDirection != textDirection;
}
